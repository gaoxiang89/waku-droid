//! Daemon backend for terminals, workspace operations, and project storage.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use uuid::Uuid;

use crate::protocol::{Command, Request, ResponsePayload};
use crate::{Backend, EventSink};

fn default_remote_cli_bin_dir() -> Option<PathBuf> {
    let server_subdir = if cfg!(debug_assertions) {
        ".cache/narel-dev/server"
    } else {
        ".cache/narel/server"
    };
    let dir = dirs::home_dir()?.join(server_subdir).join("bin");
    dir.is_dir().then_some(dir)
}

fn ensure_shell_environment() {
    static REFRESHED: AtomicBool = AtomicBool::new(false);
    static REFRESH_LOCK: Mutex<()> = Mutex::new(());
    if REFRESHED.load(Ordering::Acquire) {
        return;
    }
    let _guard = REFRESH_LOCK.lock();
    if !REFRESHED.load(Ordering::Acquire) && crate::command_env::refresh_from_default_shell() {
        REFRESHED.store(true, Ordering::Release);
    }
}

fn local_terminal_layouts(path: &Path) -> Vec<serde_json::Value> {
    use std::io::Read;

    // The desktop journal also contains this user's connections to other
    // machines. Only this daemon's local workspaces belong on the wire.
    const MAX_LAYOUT_BYTES: u64 = 2 * 1024 * 1024;
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_LAYOUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_LAYOUT_BYTES
    {
        return Vec::new();
    }
    serde_json::from_slice::<Vec<serde_json::Value>>(&bytes)
        .unwrap_or_default()
        .into_iter()
        .filter(|layout| layout["scope"]["host"] == "Local")
        .collect()
}

pub struct WakuBackend {
    agents: crate::agent::Agents,
    terminals: Mutex<HashMap<Uuid, (Uuid, PathBuf, crate::terminal::DaemonTerminal)>>,
    #[cfg(all(test, unix))]
    terminal_shell: Option<alacritty_terminal::tty::Shell>,
    projects: crate::project_store::ProjectStore,
    cli_bin_dir: Option<PathBuf>,
}

impl WakuBackend {
    pub fn new(project_store: crate::project_store::ProjectStore) -> anyhow::Result<Self> {
        Ok(Self {
            agents: crate::agent::Agents::new(
                project_store.path().with_file_name("mobile-chats.sqlite3"),
            ),
            terminals: Mutex::new(HashMap::new()),
            #[cfg(all(test, unix))]
            terminal_shell: None,
            projects: project_store,
            cli_bin_dir: None,
        })
    }

    /// Optional directory containing the `narel` CLI shim, prepended to `PATH`
    /// in daemon-owned PTYs (for bridge-managed remote daemons).
    pub fn with_cli_bin_dir(mut self, cli_bin_dir: Option<PathBuf>) -> Self {
        self.cli_bin_dir = cli_bin_dir;
        self
    }

    #[cfg(all(test, unix))]
    pub(crate) fn with_terminal_shell(mut self, shell: alacritty_terminal::tty::Shell) -> Self {
        self.terminal_shell = Some(shell);
        self
    }

    #[cfg(test)]
    pub(crate) fn terminal_pid(&self, id: Uuid) -> Option<u32> {
        self.terminals.lock().get(&id)?.2.shell_pid()
    }

    fn terminal_scope_for_client(&self, client_kind: crate::ClientKind) -> (Option<PathBuf>, bool) {
        match client_kind {
            crate::ClientKind::Desktop => (None, false),
            crate::ClientKind::RemoteDesktop => (
                self.cli_bin_dir.clone().or_else(default_remote_cli_bin_dir),
                true,
            ),
            _ => (self.cli_bin_dir.clone(), false),
        }
    }

    fn open_terminal(
        &self,
        cwd: &Path,
        cols: u16,
        rows: u16,
        colors: Option<waku_protocol::TerminalThemeColors>,
        events: EventSink,
    ) -> anyhow::Result<crate::terminal::DaemonTerminal> {
        let (cli_bin_dir, remote_scope) = self.terminal_scope_for_client(events.client_kind());
        #[cfg(all(test, unix))]
        if let Some(shell) = &self.terminal_shell {
            return crate::terminal::DaemonTerminal::open_with_shell_and_scope_and_colors(
                cwd,
                cols,
                rows,
                events,
                shell.clone(),
                cli_bin_dir.as_deref(),
                remote_scope,
                colors,
            );
        }
        ensure_shell_environment();
        crate::terminal::DaemonTerminal::open_with_scope_and_colors(
            cwd,
            cols,
            rows,
            events,
            cli_bin_dir.as_deref(),
            remote_scope,
            colors,
        )
    }
}

fn sanitize_paste_component(name: &str) -> anyhow::Result<PathBuf> {
    let candidate = Path::new(name);
    let mut components = candidate.components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(part)), None) if !part.is_empty() => {
            Ok(PathBuf::from(part))
        }
        _ => anyhow::bail!("invalid pasted file name: {name}"),
    }
}

fn sanitize_paste_relative_path(path: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(!path.is_empty(), "pasted file path is empty");
    let mut result = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            std::path::Component::Normal(part) if !part.is_empty() => result.push(part),
            _ => anyhow::bail!("invalid pasted file path: {path}"),
        }
    }
    anyhow::ensure!(!result.as_os_str().is_empty(), "pasted file path is empty");
    Ok(result)
}

impl Backend for WakuBackend {
    fn handle(&self, request: Request, events: EventSink) -> anyhow::Result<ResponsePayload> {
        let terminal_id = request.session_id;
        let runtime_id = request.runtime_id;
        match request.command {
            Command::Agent {
                owner,
                root,
                action,
            } => {
                if matches!(
                    action,
                    waku_protocol::protocol::AgentAction::Send { .. }
                        | waku_protocol::protocol::AgentAction::Project { .. }
                ) {
                    ensure_shell_environment();
                }
                Ok(ResponsePayload::Agent {
                    result: self.agents.handle(owner, root, action)?,
                })
            }
            Command::LoadProjects => Ok(ResponsePayload::Projects {
                projects: self.projects.load()?,
            }),
            Command::SaveProjects { projects } => {
                if self.projects.save(&projects)? {
                    events.notify_projects_changed();
                }
                Ok(ResponsePayload::Ack)
            }
            Command::Workspace { operation } => Ok(ResponsePayload::Workspace {
                result: crate::workspace::execute(operation)?,
            }),
            Command::StagePastedFile {
                batch_id,
                name,
                relative_path,
                bytes,
            } => {
                anyhow::ensure!(
                    bytes.len() <= 64 * 1024 * 1024,
                    "pasted file is larger than 64 MB"
                );
                let clean_name = sanitize_paste_component(&name)?;
                let clean_relative = sanitize_paste_relative_path(&relative_path)?;
                anyhow::ensure!(
                    clean_relative
                        .components()
                        .next()
                        .is_some_and(|first| first.as_os_str() == clean_name.as_os_str()),
                    "pasted file path escapes its staged entry"
                );
                let batch_dir = std::env::temp_dir()
                    .join("narel-paste")
                    .join(batch_id.to_string());
                let destination = batch_dir.join(&clean_relative);
                if let Some(parent) = destination.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&destination, bytes)?;
                Ok(ResponsePayload::PastedFile {
                    path: batch_dir.join(&clean_name),
                })
            }
            Command::OpenWorkspace { .. } => {
                anyhow::bail!("openWorkspace must be handled by the daemon server hub")
            }
            Command::OpenTerminal {
                cwd,
                cols,
                rows,
                colors,
            } => {
                anyhow::ensure!(
                    (2..=4000).contains(&cols) && (1..=2000).contains(&rows),
                    "terminal dimensions out of range"
                );
                // A retried create must never replace a live shell, while an
                // exited terminal record may be replaced even across cwd/runtime changes.
                {
                    let mut terminals = self.terminals.lock();
                    if let Some((owner, directory, existing)) = terminals.get(&terminal_id) {
                        if !existing.exited() {
                            anyhow::ensure!(
                                *owner == runtime_id && *directory == cwd,
                                "terminal identity already exists"
                            );
                            if let Some(colors) = colors {
                                existing.set_colors(colors);
                            }
                            return Ok(ResponsePayload::Ack);
                        }
                        terminals.remove(&terminal_id);
                    }
                    if terminals.len() >= 256 {
                        terminals.retain(|id, (_, _, terminal)| {
                            *id == terminal_id || !terminal.exited()
                        });
                    }
                    anyhow::ensure!(
                        terminals.len() < 256,
                        "too many terminal sessions; end unused sessions first"
                    );
                }
                let terminal = self.open_terminal(&cwd, cols, rows, colors, events)?;
                self.terminals
                    .lock()
                    .insert(terminal_id, (runtime_id, cwd, terminal));
                Ok(ResponsePayload::Ack)
            }
            Command::ListTerminals => {
                let terminals: Vec<_> = self
                    .terminals
                    .lock()
                    .iter()
                    .map(
                        |(id, (runtime, cwd, terminal))| waku_protocol::TerminalInfo {
                            session_id: *id,
                            runtime_id: *runtime,
                            cwd: cwd.clone(),
                            exited: terminal.exited(),
                        },
                    )
                    .collect();
                let local_layouts = if events.client_kind() == crate::ClientKind::RemoteDesktop
                    && terminals.iter().any(|terminal| !terminal.exited)
                {
                    local_terminal_layouts(
                        &self.projects.path().with_file_name("terminal-layouts.json"),
                    )
                } else {
                    Vec::new()
                };
                Ok(ResponsePayload::Terminals {
                    terminals,
                    local_layouts,
                })
            }
            Command::AttachTerminal { after, colors } => {
                let terminals = self.terminals.lock();
                let (owner, _, terminal) = terminals.get(&terminal_id).ok_or_else(|| {
                    anyhow::anyhow!("terminal session is no longer available; start a new terminal")
                })?;
                anyhow::ensure!(*owner == runtime_id, "terminal runtime does not match");
                // Subscribe before snapshotting: bytes arriving between those
                // operations are deduplicated by offset, never lost at a quiet prompt.
                events.subscribe_terminal();
                if let Some(colors) = colors
                    && !events.mirrors_desktop()
                {
                    terminal.set_colors(colors);
                }
                Ok(ResponsePayload::TerminalOutput {
                    snapshot: terminal.snapshot(after),
                })
            }
            Command::WriteTerminal { data } => {
                let terminals = self.terminals.lock();
                let (active_runtime_id, _, terminal) =
                    terminals.get(&terminal_id).ok_or_else(|| {
                        anyhow::anyhow!("daemon terminal {terminal_id} is not running")
                    })?;
                if *active_runtime_id != runtime_id {
                    anyhow::bail!(
                        "daemon terminal {terminal_id} belongs to runtime {active_runtime_id}, not {runtime_id}"
                    );
                }
                terminal.write(data)?;
                Ok(ResponsePayload::Ack)
            }
            Command::ResizeTerminal { cols, rows } => {
                anyhow::ensure!(
                    (2..=4000).contains(&cols) && (1..=2000).contains(&rows),
                    "terminal dimensions out of range"
                );
                let terminals = self.terminals.lock();
                let (active_runtime_id, _, terminal) =
                    terminals.get(&terminal_id).ok_or_else(|| {
                        anyhow::anyhow!("daemon terminal {terminal_id} is not running")
                    })?;
                if *active_runtime_id != runtime_id {
                    anyhow::bail!(
                        "daemon terminal {terminal_id} belongs to runtime {active_runtime_id}, not {runtime_id}"
                    );
                }
                // A second screen must not reflow the owner's running TUI.
                if !events.mirrors_desktop() {
                    terminal.resize(cols, rows);
                }
                Ok(ResponsePayload::Ack)
            }
            Command::SetTerminalColors { colors } => {
                let terminals = self.terminals.lock();
                let (active_runtime_id, _, terminal) =
                    terminals.get(&terminal_id).ok_or_else(|| {
                        anyhow::anyhow!("daemon terminal {terminal_id} is not running")
                    })?;
                if *active_runtime_id != runtime_id {
                    anyhow::bail!(
                        "daemon terminal {terminal_id} belongs to runtime {active_runtime_id}, not {runtime_id}"
                    );
                }
                if !events.mirrors_desktop() {
                    terminal.set_colors(colors);
                }
                Ok(ResponsePayload::Ack)
            }
            Command::CloseTerminal => {
                let removed = {
                    let mut terminals = self.terminals.lock();
                    if let Some((active_runtime_id, _, _)) = terminals.get(&terminal_id) {
                        if *active_runtime_id != runtime_id {
                            anyhow::bail!(
                                "daemon terminal {terminal_id} belongs to runtime {active_runtime_id}, not {runtime_id}"
                            );
                        }
                    }
                    terminals.remove(&terminal_id)
                };
                drop(removed);
                Ok(ResponsePayload::Ack)
            }
        }
    }

    fn has_busy_terminals(&self) -> bool {
        let shell_pids: Vec<u32> = self
            .terminals
            .lock()
            .values()
            .filter_map(|(_, _, terminal)| terminal.shell_pid())
            .collect();
        crate::terminal::any_shell_has_children(&shell_pids)
    }

    fn is_runtime_live(&self, session_id: Uuid, runtime_id: Uuid) -> bool {
        self.terminals
            .lock()
            .get(&session_id)
            .is_some_and(|(active_runtime_id, _, _)| *active_runtime_id == runtime_id)
    }

    fn shutdown(&self) {
        let terminals = std::mem::take(&mut *self.terminals.lock());
        drop(terminals);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_file_names_reject_traversal() {
        assert!(sanitize_paste_component("notes.txt").is_ok());
        assert!(sanitize_paste_component("../notes.txt").is_err());
        assert!(sanitize_paste_component("a/b").is_err());
        assert!(sanitize_paste_component("").is_err());
        assert_eq!(
            sanitize_paste_relative_path("dir/nested.txt").unwrap(),
            PathBuf::from("dir").join("nested.txt")
        );
        assert!(sanitize_paste_relative_path("../escape.txt").is_err());
        assert!(sanitize_paste_relative_path("/abs.txt").is_err());
    }
}
