//! Daemon-owned pseudoterminals for remote clients.
//!
//! The daemon owns the shell, cwd, and PTY. Clients only render the byte
//! stream and send input/resize controls, so a browser can operate against a
//! daemon on another machine without interpreting any daemon-side paths.

#[cfg(unix)]
mod platform {
    use std::io::{Read as _, Write as _};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use alacritty_terminal::event::{OnResize as _, WindowSize};
    use alacritty_terminal::tty::{self, EventedPty as _, EventedReadWrite as _, Shell};
    use anyhow::{Context as _, bail};
    use crossbeam_channel::{Sender, unbounded};
    use parking_lot::Mutex;
    use polling::{Event as PollEvent, Events, PollMode, Poller};

    use crate::{EventSink, WireDriverEvent};

    const CELL_WIDTH: u16 = 8;
    const CELL_HEIGHT: u16 = 16;
    const MIN_COLUMNS: u16 = 2;
    const MIN_ROWS: u16 = 1;
    const SHELL_SHUTDOWN_GRACE: Duration = Duration::from_millis(250);

    enum DaemonTerminalInput {
        Write(Vec<u8>),
        Resize(WindowSize),
        Shutdown,
    }

    enum DaemonShellSpec {
        Custom(Shell),
        Default {
            path: std::path::PathBuf,
            args: Vec<String>,
        },
    }

    pub struct DaemonTerminal {
        output: crate::terminal_state::TerminalEvents,
        pty: Arc<Mutex<tty::Pty>>,
        shell_pid: u32,
        stopped: Arc<AtomicBool>,
        reader_poller: Arc<Poller>,
        writer_poller: Arc<Poller>,
        input_tx: Option<Sender<DaemonTerminalInput>>,
        reader: Option<JoinHandle<()>>,
        writer: Option<JoinHandle<()>>,
    }

    impl DaemonTerminal {
        pub fn open(
            cwd: &std::path::Path,
            cols: u16,
            rows: u16,
            events: EventSink,
        ) -> anyhow::Result<Self> {
            Self::open_with_cli_bin_dir(cwd, cols, rows, events, None)
        }

        pub fn open_with_cli_bin_dir(
            cwd: &std::path::Path,
            cols: u16,
            rows: u16,
            events: EventSink,
            cli_bin_dir: Option<&std::path::Path>,
        ) -> anyhow::Result<Self> {
            Self::open_with_scope(cwd, cols, rows, events, cli_bin_dir, false)
        }

        pub fn open_with_scope(
            cwd: &std::path::Path,
            cols: u16,
            rows: u16,
            events: EventSink,
            cli_bin_dir: Option<&std::path::Path>,
            remote_scope: bool,
        ) -> anyhow::Result<Self> {
            Self::open_with_scope_and_colors(
                cwd,
                cols,
                rows,
                events,
                cli_bin_dir,
                remote_scope,
                None,
            )
        }

        pub fn open_with_scope_and_colors(
            cwd: &std::path::Path,
            cols: u16,
            rows: u16,
            events: EventSink,
            cli_bin_dir: Option<&std::path::Path>,
            remote_scope: bool,
            colors: Option<waku_protocol::TerminalThemeColors>,
        ) -> anyhow::Result<Self> {
            let shell = crate::command_env::default_terminal_shell();
            let shell_args = crate::command_env::default_terminal_shell_args(&shell);
            Self::open_with_shell_spec(
                cwd,
                cols,
                rows,
                events,
                DaemonShellSpec::Default {
                    path: shell,
                    args: shell_args,
                },
                cli_bin_dir,
                remote_scope,
                colors,
            )
        }

        #[allow(dead_code)]
        pub(crate) fn open_with_shell(
            cwd: &std::path::Path,
            cols: u16,
            rows: u16,
            events: EventSink,
            shell: Shell,
        ) -> anyhow::Result<Self> {
            Self::open_with_shell_and_scope(cwd, cols, rows, events, shell, None, false)
        }

        #[allow(dead_code)]
        pub(crate) fn open_with_shell_and_cli_bin_dir(
            cwd: &std::path::Path,
            cols: u16,
            rows: u16,
            events: EventSink,
            shell: Shell,
            cli_bin_dir: Option<&std::path::Path>,
        ) -> anyhow::Result<Self> {
            Self::open_with_shell_and_scope(cwd, cols, rows, events, shell, cli_bin_dir, false)
        }

        #[allow(dead_code)]
        pub(crate) fn open_with_shell_and_scope(
            cwd: &std::path::Path,
            cols: u16,
            rows: u16,
            events: EventSink,
            shell: Shell,
            cli_bin_dir: Option<&std::path::Path>,
            remote_scope: bool,
        ) -> anyhow::Result<Self> {
            Self::open_with_shell_and_scope_and_colors(
                cwd,
                cols,
                rows,
                events,
                shell,
                cli_bin_dir,
                remote_scope,
                None,
            )
        }

        #[allow(clippy::too_many_arguments)]
        pub(crate) fn open_with_shell_and_scope_and_colors(
            cwd: &std::path::Path,
            cols: u16,
            rows: u16,
            events: EventSink,
            shell: Shell,
            cli_bin_dir: Option<&std::path::Path>,
            remote_scope: bool,
            colors: Option<waku_protocol::TerminalThemeColors>,
        ) -> anyhow::Result<Self> {
            Self::open_with_shell_spec(
                cwd,
                cols,
                rows,
                events,
                DaemonShellSpec::Custom(shell),
                cli_bin_dir,
                remote_scope,
                colors,
            )
        }

        #[allow(clippy::too_many_arguments)]
        fn open_with_shell_spec(
            cwd: &std::path::Path,
            cols: u16,
            rows: u16,
            events: EventSink,
            shell_spec: DaemonShellSpec,
            cli_bin_dir: Option<&std::path::Path>,
            remote_scope: bool,
            colors: Option<waku_protocol::TerminalThemeColors>,
        ) -> anyhow::Result<Self> {
            let events = crate::terminal_state::TerminalEvents::new_with_colors(
                events,
                cols,
                rows,
                colors.unwrap_or_default(),
            );
            if !cwd.is_dir() {
                bail!(
                    "terminal working directory does not exist: {}",
                    cwd.display()
                );
            }

            let mut options = tty::Options {
                shell: None,
                working_directory: Some(cwd.to_owned()),
                drain_on_exit: false,
                ..Default::default()
            };
            let mut env_path: Option<std::ffi::OsString> = None;
            for (name, value) in crate::command_env::shell_environment() {
                if name == crate::OPEN_SCOPE_ENV {
                    continue;
                }
                if name == "PATH" {
                    env_path = Some(value);
                    continue;
                }
                options.env.insert(
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                );
            }
            if let Some(cli_bin_dir) = cli_bin_dir {
                let existing = env_path.or_else(|| std::env::var_os("PATH"));
                let merged = super::prepend_path_dir(existing.as_deref(), cli_bin_dir);
                options
                    .env
                    .insert("PATH".into(), merged.to_string_lossy().into_owned());
            } else if let Some(path) = env_path {
                options
                    .env
                    .insert("PATH".into(), path.to_string_lossy().into_owned());
            }
            if remote_scope {
                options.env.insert(
                    crate::OPEN_SCOPE_ENV.into(),
                    crate::OPEN_SCOPE_REMOTE.into(),
                );
            } else {
                options.env.remove(crate::OPEN_SCOPE_ENV);
            }
            options.shell = Some(match shell_spec {
                DaemonShellSpec::Custom(shell) => shell,
                DaemonShellSpec::Default { path, args } => {
                    let existing_zdotdir = options.env.get("ZDOTDIR").cloned();
                    let plan = crate::command_env::prepare_terminal_shell_integration(
                        &path,
                        args,
                        existing_zdotdir.as_deref(),
                    );
                    for key in plan.remove_env {
                        options.env.remove(&key);
                    }
                    for (key, value) in plan.set_env {
                        options.env.insert(key, value);
                    }
                    Shell::new(path.to_string_lossy().into_owned(), plan.args)
                }
            });
            options.env.insert("TERM".into(), "xterm-256color".into());
            options.env.insert("COLORTERM".into(), "truecolor".into());
            // Same identity as a local terminal: the app's own emulator
            // renders this PTY, so programs may rely on its features.
            options.env.insert("TERM_PROGRAM".into(), "waku".into());
            options.env.insert(
                "TERM_PROGRAM_VERSION".into(),
                env!("CARGO_PKG_VERSION").into(),
            );

            let size = window_size(cols, rows);
            let pty = tty::new(&options, size, 0)
                .with_context(|| format!("spawn terminal in {}", cwd.display()))?;
            let shell_pid = pty.child().id();
            let pty = Arc::new(Mutex::new(pty));
            let stopped = Arc::new(AtomicBool::new(false));

            let reader_poller = Arc::new(Poller::new().context("create terminal reader poller")?);
            unsafe {
                pty.lock().register(
                    &reader_poller,
                    PollEvent::readable(0).with_interrupt(),
                    PollMode::Level,
                )
            }
            .context("register terminal reader")?;

            // The input thread starts first so no fallible setup remains after
            // the output thread is running; an error there would otherwise
            // leave the reader polling a PTY nobody owns.
            let mut input = pty
                .lock()
                .writer()
                .try_clone()
                .context("clone terminal input")?;
            let writer_poller = Arc::new(Poller::new().context("create terminal writer poller")?);
            unsafe {
                writer_poller.add_with_mode(
                    &input,
                    PollEvent::writable(0).with_interrupt(),
                    PollMode::Level,
                )
            }
            .context("register terminal writer")?;
            let (input_tx, input_rx) = unbounded::<DaemonTerminalInput>();
            let writer_stopped = stopped.clone();
            let writer_events = events.clone();
            let writer_poller_thread = writer_poller.clone();
            let writer_pty = pty.clone();
            let writer = std::thread::Builder::new()
                .name("waku-daemon-terminal-input".into())
                .spawn(move || {
                    while let Ok(command) = input_rx.recv() {
                        if writer_stopped.load(Ordering::Acquire) {
                            break;
                        }
                        let result = match command {
                            DaemonTerminalInput::Write(data) => write_all_evented(
                                &mut input,
                                &writer_poller_thread,
                                &data,
                                &writer_stopped,
                            ),
                            DaemonTerminalInput::Resize(size) => {
                                writer_pty.lock().on_resize(size);
                                Ok(())
                            }
                            DaemonTerminalInput::Shutdown => break,
                        };
                        if let Err(error) = result {
                            if !writer_stopped.load(Ordering::Acquire) {
                                let _ = writer_events.send_ephemeral(WireDriverEvent::new(
                                    "terminalError",
                                    serde_json::Value::String(error.to_string()),
                                ));
                            }
                            break;
                        }
                    }
                    let _ = writer_poller_thread.delete(&input);
                })
                .context("start terminal input thread")?;

            let reader_pty = pty.clone();
            let reader_stopped = stopped.clone();
            let reader_events = events.clone();
            let reader_poller_thread = reader_poller.clone();
            let reader_writer_poller = writer_poller.clone();
            let reply_tx = input_tx.clone();
            let reader = match std::thread::Builder::new()
                .name("waku-daemon-terminal-output".into())
                .spawn(move || {
                    let mut buffer = [0_u8; 32 * 1024];
                    let mut events = Events::new();
                    while !reader_stopped.load(Ordering::Acquire) {
                        events.clear();
                        if let Err(error) = reader_poller_thread.wait(&mut events, None) {
                            if error.kind() == std::io::ErrorKind::Interrupted
                                && !reader_stopped.load(Ordering::Acquire)
                            {
                                continue;
                            }
                            if !reader_stopped.load(Ordering::Acquire) {
                                let _ = reader_events.send_ephemeral(WireDriverEvent::new(
                                    "terminalError",
                                    serde_json::Value::String(error.to_string()),
                                ));
                            }
                            break;
                        }

                        loop {
                            let read_result = {
                                let mut pty = reader_pty.lock();
                                pty.reader().read(&mut buffer)
                            };
                            match read_result {
                                Ok(0) => {
                                    let _ = reader_events.send_ephemeral(WireDriverEvent::new(
                                        "terminalExited",
                                        serde_json::Value::Null,
                                    ));
                                    reader_stopped.store(true, Ordering::Release);
                                    break;
                                }
                                Ok(read) => {
                                    let _ = reader_events.send_output(&buffer[..read]);
                                    let replies = reader_events.state.lock().take_replies();
                                    if !replies.is_empty() {
                                        let _ = reply_tx.send(DaemonTerminalInput::Write(replies));
                                    }
                                }
                                Err(error)
                                    if matches!(
                                        error.kind(),
                                        std::io::ErrorKind::WouldBlock
                                            | std::io::ErrorKind::TimedOut
                                    ) =>
                                {
                                    break;
                                }
                                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                                    continue;
                                }
                                Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                                    // A PTY master may report EIO while the child is
                                    // attaching or exiting. The registered SIGCHLD
                                    // pipe wakes the poller when the exit is known.
                                    if reader_pty.lock().next_child_event().is_some() {
                                        let _ = reader_events.send_ephemeral(WireDriverEvent::new(
                                            "terminalExited",
                                            serde_json::Value::Null,
                                        ));
                                        reader_stopped.store(true, Ordering::Release);
                                    } else {
                                        // Level-triggered polling would otherwise
                                        // spin on the EIO fd until SIGCHLD lands.
                                        std::thread::sleep(Duration::from_millis(1));
                                    }
                                    break;
                                }
                                Err(error) => {
                                    let _ = reader_events.send_ephemeral(WireDriverEvent::new(
                                        "terminalError",
                                        serde_json::Value::String(error.to_string()),
                                    ));
                                    reader_stopped.store(true, Ordering::Release);
                                    break;
                                }
                            }
                        }

                        if !reader_stopped.load(Ordering::Acquire)
                            && reader_pty.lock().next_child_event().is_some()
                        {
                            let _ = reader_events.send_ephemeral(WireDriverEvent::new(
                                "terminalExited",
                                serde_json::Value::Null,
                            ));
                            reader_stopped.store(true, Ordering::Release);
                        }
                    }
                    let _ = reader_pty.lock().deregister(&reader_poller_thread);
                    // A naturally exited shell leaves the daemon terminal record
                    // alive for snapshots. Explicitly wake both possible writer
                    // waits so that record does not pin the input OS thread.
                    let _ = reply_tx.send(DaemonTerminalInput::Shutdown);
                    let _ = reader_writer_poller.notify();
                }) {
                Ok(reader) => reader,
                Err(error) => {
                    stopped.store(true, Ordering::Release);
                    drop(input_tx);
                    let _ = writer_poller.notify();
                    let _ = writer.join();
                    return Err(anyhow::Error::from(error).context("start terminal output thread"));
                }
            };

            Ok(Self {
                output: events,
                pty,
                shell_pid,
                stopped,
                reader_poller,
                writer_poller,
                input_tx: Some(input_tx),
                reader: Some(reader),
                writer: Some(writer),
            })
        }

        pub fn write(&self, data: Vec<u8>) -> anyhow::Result<()> {
            if data.is_empty() {
                return Ok(());
            }
            self.input_tx
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("terminal input writer is not running"))?
                .send(DaemonTerminalInput::Write(data))
                .context("terminal input writer is not running")
        }

        pub fn snapshot(&self, after: Option<u64>) -> waku_protocol::TerminalOutput {
            self.output.state.lock().snapshot(after)
        }
        pub fn exited(&self) -> bool {
            self.output.state.lock().exited()
        }

        pub fn shell_pid(&self) -> Option<u32> {
            (!self.exited()).then_some(self.shell_pid)
        }

        pub fn resize(&self, cols: u16, rows: u16) {
            self.output.state.lock().resize(cols, rows);
            if let Some(input_tx) = &self.input_tx {
                let _ = input_tx.send(DaemonTerminalInput::Resize(window_size(cols, rows)));
            }
        }

        pub fn set_colors(&self, colors: waku_protocol::TerminalThemeColors) {
            self.output.state.lock().set_colors(colors);
        }
    }

    impl Drop for DaemonTerminal {
        fn drop(&mut self) {
            self.stopped.store(true, Ordering::Release);
            drop(self.input_tx.take());
            let _ = self.writer_poller.notify();
            let _ = self.reader_poller.notify();

            // Alacritty's PTY destructor sends SIGHUP and then waits for the
            // child without a timeout. A shell can ignore or defer SIGHUP,
            // so bound its grace period before either join or PTY drop.
            // Hold the lock so the reader cannot reap the child between our
            // exit check and signal delivery.
            terminate_shell(&self.pty.lock());
            if let Some(writer) = self.writer.take() {
                let _ = writer.join();
            }
            if let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
        }
    }

    fn write_all_evented<W: std::io::Write + ?Sized>(
        writer: &mut W,
        poller: &Poller,
        data: &[u8],
        stopped: &AtomicBool,
    ) -> std::io::Result<()> {
        let mut written = 0;
        let mut events = Events::new();
        while written < data.len() {
            if stopped.load(Ordering::Acquire) {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            match writer.write(&data[written..]) {
                Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
                Ok(count) => written += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    loop {
                        if stopped.load(Ordering::Acquire) {
                            return Err(std::io::ErrorKind::BrokenPipe.into());
                        }
                        events.clear();
                        match poller.wait(&mut events, None) {
                            Ok(_) if !events.is_empty() => break,
                            Ok(_) => {}
                            Err(error)
                                if error.kind() == std::io::ErrorKind::Interrupted
                                    && !stopped.load(Ordering::Acquire) => {}
                            Err(error) => return Err(error),
                        }
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn terminate_shell(pty: &tty::Pty) {
        let child_pid = pty.child().id() as libc::pid_t;
        if child_has_exited(child_pid) {
            return;
        }
        unsafe {
            libc::kill(-child_pid, libc::SIGHUP);
            libc::kill(child_pid, libc::SIGHUP);
        }
        let deadline = Instant::now() + SHELL_SHUTDOWN_GRACE;
        while !child_has_exited(child_pid) {
            if Instant::now() >= deadline {
                unsafe {
                    libc::kill(-child_pid, libc::SIGKILL);
                    libc::kill(child_pid, libc::SIGKILL);
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    fn child_has_exited(child_pid: libc::pid_t) -> bool {
        // WNOWAIT leaves reaping to Alacritty's Child, keeping the PID owned
        // until its destructor has finished sending signals and waiting.
        let mut status: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                child_pid as libc::id_t,
                &mut status,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            unsafe { status.si_pid() != 0 }
        } else {
            // The output reader may already have reaped a naturally exited
            // shell via next_child_event before shutdown began.
            std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
        }
    }

    fn window_size(cols: u16, rows: u16) -> WindowSize {
        WindowSize {
            num_lines: rows.max(MIN_ROWS),
            num_cols: cols.max(MIN_COLUMNS),
            cell_width: CELL_WIDTH,
            cell_height: CELL_HEIGHT,
        }
    }

    #[cfg(test)]
    mod tests {
        use std::os::unix::net::UnixStream;

        use super::*;

        #[test]
        fn evented_write_completes_after_backpressure() {
            let (mut read_end, mut write_end) = UnixStream::pair().unwrap();
            // Only the writer is non-blocking; `read_to_end` on a non-blocking
            // stream fails with WouldBlock as soon as it catches up.
            write_end.set_nonblocking(true).unwrap();

            let poller = Poller::new().unwrap();
            unsafe {
                poller.add_with_mode(
                    &write_end,
                    PollEvent::writable(0).with_interrupt(),
                    PollMode::Level,
                )
            }
            .unwrap();

            let filler = [b'x'; 1024];
            let mut filler_len = 0;
            while let Ok(count) = write_end.write(&filler) {
                if count == 0 {
                    break;
                }
                filler_len += count;
            }

            let payload = vec![b'y'; 64 * 1024];
            let reader = std::thread::spawn(move || {
                let mut received = Vec::new();
                read_end.read_to_end(&mut received).unwrap();
                received
            });

            let stopped = AtomicBool::new(false);
            write_all_evented(&mut write_end, &poller, &payload, &stopped).unwrap();
            drop(write_end);
            drop(poller);

            let received = reader.join().unwrap();
            assert_eq!(received.len(), filler_len + payload.len());
            assert!(received[..filler_len].iter().all(|byte| *byte == b'x'));
            assert!(received.ends_with(&payload));
        }
    }
}

#[cfg(unix)]
pub use platform::DaemonTerminal;

#[cfg(not(unix))]
mod windows;
#[cfg(not(unix))]
pub use windows::DaemonTerminal;

pub(crate) fn any_shell_has_children(shell_pids: &[u32]) -> bool {
    if shell_pids.is_empty() {
        return false;
    }
    #[cfg(windows)]
    {
        windows_any_shell_has_children(shell_pids)
    }
    #[cfg(target_os = "linux")]
    {
        linux_any_shell_has_children(shell_pids)
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        unix_any_shell_has_children(shell_pids)
    }
}

#[cfg(windows)]
fn windows_any_shell_has_children(shell_pids: &[u32]) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    fn win32_pid_is_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        unsafe {
            let handle = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            );
            if handle.is_null() {
                return std::io::Error::last_os_error().raw_os_error()
                    == Some(ERROR_ACCESS_DENIED as i32);
            }
            let wait = WaitForSingleObject(handle, 0);
            CloseHandle(handle);
            wait != WAIT_OBJECT_0
        }
    }

    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        if Process32FirstW(snapshot, &raw mut entry) != 0 {
            loop {
                if entry.th32ProcessID != 0
                    && entry.th32ProcessID != entry.th32ParentProcessID
                    && shell_pids.contains(&entry.th32ParentProcessID)
                    && win32_pid_is_alive(entry.th32ProcessID)
                {
                    found = true;
                    break;
                }
                if Process32NextW(snapshot, &raw mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        found
    }
}

#[cfg(target_os = "linux")]
fn linux_any_shell_has_children(shell_pids: &[u32]) -> bool {
    fn proc_stat_state_and_ppid(pid: u32) -> Option<(char, u32)> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let close = stat.rfind(')')?;
        let mut fields = stat.get(close + 1..)?.split_whitespace();
        let state = fields.next()?.chars().next()?;
        let ppid = fields.next()?.parse::<u32>().ok()?;
        Some((state, ppid))
    }

    fn is_live_state(state: char) -> bool {
        !matches!(state, 'Z' | 'X')
    }

    let mut fast_path_complete = true;
    for &pid in shell_pids {
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            fast_path_complete = false;
            continue;
        };
        let mut saw_children_file = false;
        for task in tasks.flatten() {
            let children_path = task.path().join("children");
            let Ok(text) = std::fs::read_to_string(&children_path) else {
                continue;
            };
            saw_children_file = true;
            for token in text.split_whitespace() {
                let Ok(child_pid) = token.parse::<u32>() else {
                    continue;
                };
                if child_pid != pid
                    && proc_stat_state_and_ppid(child_pid)
                        .is_some_and(|(state, _)| is_live_state(state))
                {
                    return true;
                }
            }
        }
        if !saw_children_file {
            fast_path_complete = false;
        }
    }
    if fast_path_complete {
        return false;
    }

    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if let Some((state, ppid)) = proc_stat_state_and_ppid(pid)
            && pid != ppid
            && is_live_state(state)
            && shell_pids.contains(&ppid)
        {
            return true;
        }
    }
    false
}

#[cfg(all(unix, not(target_os = "linux")))]
fn unix_any_shell_has_children(shell_pids: &[u32]) -> bool {
    let Ok(output) = std::process::Command::new("ps")
        .args(["-ax", "-o", "pid=,ppid=,stat="])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    String::from_utf8_lossy(&output.stdout).lines().any(|line| {
        let mut parts = line.split_whitespace();
        let Some(pid) = parts.next().and_then(|value| value.parse::<u32>().ok()) else {
            return false;
        };
        let Some(ppid) = parts.next().and_then(|value| value.parse::<u32>().ok()) else {
            return false;
        };
        let Some(stat) = parts.next() else {
            return false;
        };
        pid != ppid && !stat.starts_with('Z') && shell_pids.contains(&ppid)
    })
}

pub(crate) fn prepend_path_dir(
    existing: Option<&std::ffi::OsStr>,
    dir: &std::path::Path,
) -> std::ffi::OsString {
    let mut entries = vec![dir.to_path_buf()];
    if let Some(existing) = existing {
        for entry in std::env::split_paths(existing) {
            if entry.as_os_str().is_empty() {
                continue;
            }
            #[cfg(windows)]
            let same = entry
                .to_string_lossy()
                .eq_ignore_ascii_case(&dir.to_string_lossy());
            #[cfg(not(windows))]
            let same = entry == dir;
            if !same {
                entries.push(entry);
            }
        }
    }
    std::env::join_paths(&entries).unwrap_or_else(|_| {
        let mut fallback = dir.as_os_str().to_os_string();
        if let Some(existing) = existing
            && !existing.is_empty()
        {
            fallback.push(if cfg!(windows) { ";" } else { ":" });
            fallback.push(existing);
        }
        fallback
    })
}

#[cfg(test)]
mod path_tests {
    use super::prepend_path_dir;
    use std::path::{Path, PathBuf};

    #[test]
    fn prepend_path_dir_places_cli_bin_first_without_duplicating() {
        let dir = if cfg!(windows) {
            Path::new(r"C:\Users\me\.cache\waku\server\bin")
        } else {
            Path::new("/home/me/.cache/waku/server/bin")
        };
        let other = if cfg!(windows) {
            Path::new(r"C:\Windows\System32")
        } else {
            Path::new("/usr/bin")
        };
        let existing = std::env::join_paths([other, dir]).unwrap();
        let merged = prepend_path_dir(Some(existing.as_os_str()), dir);
        let parts: Vec<PathBuf> = std::env::split_paths(&merged).collect();
        assert_eq!(parts, vec![dir.to_path_buf(), other.to_path_buf()]);

        let alone = prepend_path_dir(None, dir);
        let alone_parts: Vec<PathBuf> = std::env::split_paths(&alone).collect();
        assert_eq!(alone_parts, vec![dir.to_path_buf()]);
    }

    #[test]
    fn any_shell_has_children_tracks_live_descendant_and_ignores_idle_parent() {
        assert!(!super::any_shell_has_children(&[]));

        // Use a dedicated parent process instead of `std::process::id()` so
        // concurrent tests spawning their own children never pollute the check.
        #[cfg(windows)]
        let mut parent = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "ping -n 2 127.0.0.1 >nul & set /p _="])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(unix)]
        let mut parent = std::process::Command::new("sh")
            .args(["-c", "sleep 0.3; read _"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();

        let parent_pid = parent.id();
        let busy_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !super::any_shell_has_children(&[parent_pid]) {
            assert!(
                std::time::Instant::now() < busy_deadline,
                "parent shell running child command never reported children"
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        let idle_deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while super::any_shell_has_children(&[parent_pid]) {
            assert!(
                std::time::Instant::now() < idle_deadline,
                "parent shell kept reporting children after child exited"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let _ = parent.kill();
        let _ = parent.wait();
    }
}
