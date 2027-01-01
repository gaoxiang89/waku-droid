//! Content-addressed installation of `waku-daemon` on WSL and SSH hosts.
//!
//! An installed daemon is reused only when `waku-daemon --fingerprint`
//! matches the binary this desktop carries. Otherwise the binary is copied
//! (WSL) or streamed over ssh's stdin (SSH) into a temporary file, verified,
//! and atomically moved into place, so concurrent installers and interrupted
//! uploads can never leave a half-written daemon behind.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, anyhow, bail};
use parking_lot::Mutex;
use waku_protocol::bridge::Fingerprint;

use super::connection::{Connection, ConnectionKind};
use super::process_util::{
    ChildJob, StderrTail, adopt_child_into_kill_job, output_with_timeout, wait_with_deadline,
    with_detail,
};
use super::{ssh, wsl};

/// Install directory below the remote `$HOME`. Development builds keep their
/// own so they never replace a production daemon a released app relies on.
pub const REMOTE_DIRECTORY: &str = if cfg!(debug_assertions) {
    ".cache/narel-dev/server"
} else {
    ".cache/narel/server"
};
const DAEMON_NAME: &str = "narel-daemon";
const REMOTE_DEV_DIRECTORY: &str = "remote-dev";
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const WSL_DEPLOY_TIMEOUT: Duration = Duration::from_secs(60);
const SSH_STATUS_TIMEOUT: Duration = Duration::from_secs(30);
const SSH_INSTALL_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RemoteOs {
    Linux,
    Darwin,
    Windows,
}

impl RemoteOs {
    fn executable_suffix(self) -> &'static str {
        match self {
            Self::Windows => ".exe",
            Self::Linux | Self::Darwin => "",
        }
    }

    fn daemon_binary_name(self) -> &'static str {
        match self {
            Self::Windows => "narel-daemon.exe",
            Self::Linux | Self::Darwin => DAEMON_NAME,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RemoteArch {
    X86_64,
    Aarch64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WindowsShell {
    #[default]
    Cmd,
    CmdSystemRoot,
    PowerShell,
    Posix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RemoteTarget {
    pub os: RemoteOs,
    pub arch: RemoteArch,
    pub windows_shell: WindowsShell,
}

impl RemoteTarget {
    pub const fn new(os: RemoteOs, arch: RemoteArch) -> Self {
        Self {
            os,
            arch,
            windows_shell: WindowsShell::Cmd,
        }
    }

    fn matches_platform(self, other: Self) -> bool {
        self.os == other.os && self.arch == other.arch
    }

    fn os_name(self) -> &'static str {
        match self.os {
            RemoteOs::Linux => "linux",
            RemoteOs::Darwin => "darwin",
            RemoteOs::Windows => "windows",
        }
    }

    fn arch_name(self) -> &'static str {
        match self.arch {
            RemoteArch::X86_64 => "x86_64",
            RemoteArch::Aarch64 => "aarch64",
        }
    }

    fn executable_suffix(self) -> &'static str {
        self.os.executable_suffix()
    }

    fn daemon_binary_name(self) -> &'static str {
        self.os.daemon_binary_name()
    }

    /// Bundled artifact name, e.g. `waku-daemon-linux-x86_64` or
    /// `waku-daemon-windows-x86_64.exe`.
    pub fn artifact_name(self) -> String {
        format!(
            "{DAEMON_NAME}-{}-{}{}",
            self.os_name(),
            self.arch_name(),
            self.executable_suffix()
        )
    }

    fn rust_triples(self) -> &'static [&'static str] {
        match (self.os, self.arch) {
            (RemoteOs::Linux, RemoteArch::X86_64) => {
                &["x86_64-unknown-linux-musl", "x86_64-unknown-linux-gnu"]
            }
            (RemoteOs::Linux, RemoteArch::Aarch64) => {
                &["aarch64-unknown-linux-musl", "aarch64-unknown-linux-gnu"]
            }
            (RemoteOs::Darwin, RemoteArch::X86_64) => &["x86_64-apple-darwin"],
            (RemoteOs::Darwin, RemoteArch::Aarch64) => &["aarch64-apple-darwin"],
            (RemoteOs::Windows, RemoteArch::X86_64) => {
                &["x86_64-pc-windows-msvc", "x86_64-pc-windows-gnu"]
            }
            (RemoteOs::Windows, RemoteArch::Aarch64) => {
                &["aarch64-pc-windows-msvc", "aarch64-pc-windows-gnullvm"]
            }
        }
    }

    fn host() -> Option<Self> {
        let os = if cfg!(target_os = "linux") {
            RemoteOs::Linux
        } else if cfg!(target_os = "macos") {
            RemoteOs::Darwin
        } else if cfg!(target_os = "windows") {
            RemoteOs::Windows
        } else {
            return None;
        };
        let arch = parse_arch(std::env::consts::ARCH).ok()?;
        Some(Self::new(os, arch))
    }
}

fn parse_arch(arch: &str) -> anyhow::Result<RemoteArch> {
    match arch.trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" | "x64" => Ok(RemoteArch::X86_64),
        "aarch64" | "arm64" => Ok(RemoteArch::Aarch64),
        other => bail!("remote architecture {other:?} is not supported"),
    }
}

/// Parse `uname -s<TAB>uname -m` or the Windows PowerShell probe line
/// (`Windows<TAB>AMD64<TAB>cmd|ps`).
pub fn parse_target_probe(output: &[u8]) -> anyhow::Result<RemoteTarget> {
    let output = String::from_utf8_lossy(output);
    let line = output
        .lines()
        .map(str::trim)
        .rfind(|line| line.contains('\t'))
        .ok_or_else(|| anyhow!("invalid platform probe response {:?}", output.trim()))?;
    let mut parts = line.split('\t');
    let os_raw = parts.next().unwrap_or_default();
    let arch_raw = parts.next().unwrap_or_default();
    let shell_raw = parts.next().unwrap_or_default();
    let os_lower = os_raw.trim().to_ascii_lowercase();
    let is_posix_windows = os_lower.starts_with("mingw")
        || os_lower.starts_with("msys")
        || os_lower.starts_with("cygwin");
    let os = match os_lower.as_str() {
        "linux" => RemoteOs::Linux,
        "darwin" => RemoteOs::Darwin,
        "windows" | "windows_nt" => RemoteOs::Windows,
        _ if is_posix_windows => RemoteOs::Windows,
        other => bail!("remote operating system {other:?} is not supported"),
    };
    let arch = parse_arch(arch_raw)?;
    let windows_shell = if os != RemoteOs::Windows {
        WindowsShell::Cmd
    } else {
        match shell_raw.trim().to_ascii_lowercase().as_str() {
            "ps" | "pwsh" | "powershell" => WindowsShell::PowerShell,
            "cmd_sysroot" => WindowsShell::CmdSystemRoot,
            "posix" => WindowsShell::Posix,
            "" if is_posix_windows => WindowsShell::Posix,
            _ => WindowsShell::Cmd,
        }
    };
    Ok(RemoteTarget {
        os,
        arch,
        windows_shell,
    })
}

const PROBE_SCRIPT: &str = "printf '%s\\t%s\\n' \"$(uname -s)\" \"$(uname -m)\"";
const WINDOWS_PROBE_SCRIPT: &str = "\
$ProgressPreference='SilentlyContinue';\
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }; \
$sh = 'cmd'; \
try { \
  $mo = [wmi]\"Win32_Process.Handle='$PID'\"; \
  if ([Diagnostics.Process]::GetProcessById([int]$mo.ParentProcessId).ProcessName -match '^(pwsh|powershell)$') { $sh = 'ps' } \
} catch {}; \
[Console]::Out.WriteLine(\"Windows`t$arch`t$sh\")";
const WINDOWS_IN_PROCESS_PROBE_SCRIPT: &str = "\
$ProgressPreference='SilentlyContinue';\
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }; \
[Console]::Out.WriteLine(\"Windows`t$arch`tps\")";
const WINDOWS_CMD_SYSROOT_PROBE_SCRIPT: &str = "\
$ProgressPreference='SilentlyContinue';\
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }; \
[Console]::Out.WriteLine(\"Windows`t$arch`tcmd_sysroot\")";

pub fn probe(connection: &Connection) -> anyhow::Result<RemoteTarget> {
    match &connection.kind {
        ConnectionKind::Local => bail!("the local connection needs no probe"),
        ConnectionKind::Wsl { distro } => {
            let command = wsl::command(distro, PROBE_SCRIPT, &[]);
            let output = output_with_timeout(command, PROBE_TIMEOUT, "the platform probe")?;
            if !output.status.success() {
                bail!(
                    "{}",
                    with_detail(
                        &format!("could not reach {}", connection.name),
                        &stderr_text(connection, &output.stderr),
                    )
                );
            }
            let target = parse_target_probe(&output.stdout)?;
            if target.os != RemoteOs::Linux {
                bail!("the WSL distribution did not report Linux");
            }
            Ok(target)
        }
        ConnectionKind::Ssh { .. } => probe_ssh(connection),
    }
}

fn has_tab_line(output: &[u8]) -> bool {
    String::from_utf8_lossy(output)
        .lines()
        .map(str::trim)
        .any(|line| line.contains('\t'))
}

fn combine_probe_details<'a>(
    connection: &Connection,
    posix_error: Option<String>,
    stderrs: impl IntoIterator<Item = &'a [u8]>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut push_unique = |text: String| {
        let trimmed = text.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing| existing == trimmed) {
            parts.push(trimmed.to_owned());
        }
    };
    if let Some(error) = posix_error {
        push_unique(error);
    }
    for stderr in stderrs {
        push_unique(stderr_text(connection, stderr));
    }
    ssh::append_auth_hint(connection, parts.join("\n"))
}

fn probe_ssh(connection: &Connection) -> anyhow::Result<RemoteTarget> {
    let mut command = ssh::command(connection)?;
    command.arg(ssh::wrap_posix_script(PROBE_SCRIPT));
    let output = output_with_timeout(command, PROBE_TIMEOUT, "the platform probe")?;
    let mut posix_error = None;
    if output.status.success() {
        match parse_target_probe(&output.stdout) {
            Ok(target) => return Ok(target),
            Err(error) => {
                // If `uname` produced a tab-separated line and parsing still
                // rejected the OS or architecture, this is an unsupported
                // POSIX host — do not burn 3 more PowerShell roundtrips.
                if has_tab_line(&output.stdout) {
                    return Err(error);
                }
                posix_error = Some(error.to_string());
            }
        }
    }
    // OpenSSH exits 255 on transport, DNS, auth, or host-key failures; do not
    // waste another timeout or prompt cycle retrying PowerShell against a dead link.
    if output.status.code() == Some(255) {
        let detail = ssh::append_auth_hint(connection, stderr_text(connection, &output.stderr));
        bail!(
            "{}",
            with_detail(&format!("could not reach {}", connection.name), &detail)
        );
    }
    let mut win_command = ssh::command(connection)?;
    win_command.arg(ssh::wrap_powershell_script(WINDOWS_PROBE_SCRIPT));
    let win_output = output_with_timeout(win_command, PROBE_TIMEOUT, "the platform probe")?;
    if win_output.status.success() {
        return parse_target_probe(&win_output.stdout);
    }
    let mut fallback_stderrs: Vec<Vec<u8>> = Vec::new();
    if win_output.status.code() != Some(255) {
        // Recover when a Windows host omits `WindowsPowerShell\v1.0` from
        // `PATH`: try in-process PowerShell first (covers `pwsh.exe` /
        // `powershell.exe` `DefaultShell`), then `%SystemRoot%` under `cmd.exe`.
        for wrapped in [
            ssh::wrap_powershell_in_process(WINDOWS_IN_PROCESS_PROBE_SCRIPT),
            ssh::wrap_cmd_systemroot_powershell_script(WINDOWS_CMD_SYSROOT_PROBE_SCRIPT),
        ] {
            let mut fallback = ssh::command(connection)?;
            fallback.arg(wrapped);
            let fallback_output =
                output_with_timeout(fallback, PROBE_TIMEOUT, "the platform probe")?;
            if fallback_output.status.success() {
                return parse_target_probe(&fallback_output.stdout);
            }
            let exit_255 = fallback_output.status.code() == Some(255);
            fallback_stderrs.push(fallback_output.stderr);
            if exit_255 {
                break;
            }
        }
    }
    let detail = combine_probe_details(
        connection,
        posix_error,
        [output.stderr.as_slice(), win_output.stderr.as_slice()]
            .into_iter()
            .chain(fallback_stderrs.iter().map(Vec::as_slice)),
    );
    bail!(
        "{}",
        with_detail(&format!("could not reach {}", connection.name), &detail)
    );
}

fn stderr_text(connection: &Connection, stderr: &[u8]) -> String {
    match connection.kind {
        ConnectionKind::Wsl { .. } => wsl::decode_wsl_text(stderr).trim().to_owned(),
        _ => ssh::stderr_without_askpass_diagnostics(stderr)
            .trim()
            .to_owned(),
    }
}

/// Rewrite the install script's machine markers into sentences, so a failed
/// connection says why the uploaded daemon could not run — a loader error
/// such as a too-old glibc — instead of reducing it to a fingerprint
/// mismatch.
fn explain_install_stderr(stderr: &str) -> String {
    const RUN_MARKER: &str = "daemon_failed_to_run\t";
    const MISMATCH_MARKER: &str = "fingerprint_mismatch\t";
    stderr
        .split_inclusive('\n')
        .map(|line| {
            if let Some((prefix, reason)) = line.split_once(RUN_MARKER) {
                if prefix.is_empty() {
                    format!("the uploaded daemon could not run: {reason}")
                } else {
                    format!("{prefix}\nthe uploaded daemon could not run: {reason}")
                }
            } else if let Some((prefix, detail)) = line.split_once(MISMATCH_MARKER) {
                if prefix.is_empty() {
                    format!("the uploaded daemon did not match this build: {detail}")
                } else {
                    format!("{prefix}\nthe uploaded daemon did not match this build: {detail}")
                }
            } else {
                line.to_owned()
            }
        })
        .collect()
}

/// A daemon build for one remote target.
#[derive(Clone, Debug)]
pub struct Artifact {
    pub path: PathBuf,
    pub fingerprint: String,
    pub size: u64,
}

/// Fingerprints by path, size, and modification time, so an unchanged binary
/// is hashed once per process while a rebuilt one is hashed again.
type FingerprintCache = Mutex<HashMap<(PathBuf, u64, Option<SystemTime>), String>>;

/// Find the daemon binary for `target`, in order: an explicit override, the
/// package's `remote/` resources, `target/remote-dev` and Cargo's target
/// directories in development, and finally this host's own daemon when the
/// platforms match.
pub fn artifact(target: RemoteTarget) -> anyhow::Result<Artifact> {
    let path = artifact_path(target)?;
    let metadata = std::fs::metadata(&path)
        .with_context(|| format!("could not inspect {}", path.display()))?;
    let key = (path.clone(), metadata.len(), metadata.modified().ok());
    static CACHE: OnceLock<FingerprintCache> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(fingerprint) = cache.lock().get(&key).cloned() {
        return Ok(Artifact {
            path,
            fingerprint,
            size: metadata.len(),
        });
    }
    let fingerprint = file_fingerprint(&path)?;
    cache.lock().insert(key, fingerprint.clone());
    Ok(Artifact {
        path,
        fingerprint,
        size: metadata.len(),
    })
}

fn file_fingerprint(path: &Path) -> anyhow::Result<String> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("could not open {}", path.display()))?;
    let mut fingerprint = Fingerprint::default();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(fingerprint.finish());
        }
        fingerprint.update(&buffer[..read]);
    }
}

fn artifact_path(target: RemoteTarget) -> anyhow::Result<PathBuf> {
    let name = target.artifact_name();
    let override_variable = format!(
        "WAKU_REMOTE_DAEMON_{}_{}",
        target.os_name().to_ascii_uppercase(),
        target.arch_name().to_ascii_uppercase()
    );
    if let Some(path) = std::env::var_os(&override_variable).filter(|path| !path.is_empty()) {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        bail!(
            "{override_variable} points to a missing file: {}",
            path.display()
        );
    }
    let mut candidates = Vec::new();
    if let Ok(executable) = std::env::current_exe()
        && let Some(directory) = executable.parent()
    {
        candidates.push(directory.join("remote").join(&name));
        candidates.push(directory.join("../Resources/remote").join(&name));
        // The Linux archive keeps executables in bin/ and data in share/narel.
        candidates.push(directory.join("../share/narel/remote").join(&name));
        if cfg!(debug_assertions)
            && let Some(target_directory) = directory
                .ancestors()
                .find(|candidate| candidate.file_name().is_some_and(|name| name == "target"))
        {
            // Where `scripts/dev.ts` keeps a daemon built for a host this
            // desktop cannot compile for itself, such as WSL from Windows.
            candidates.push(target_directory.join(REMOTE_DEV_DIRECTORY).join(&name));
            for triple in target.rust_triples() {
                for profile in ["debug", "release"] {
                    candidates.push(
                        target_directory
                            .join(triple)
                            .join(profile)
                            .join(target.daemon_binary_name()),
                    );
                }
            }
            if RemoteTarget::host().is_some_and(|host| host.matches_platform(target)) {
                push_host_daemon_candidates(
                    &mut candidates,
                    &target_directory.join("debug"),
                    &executable,
                    target,
                );
            }
        }
        if RemoteTarget::host().is_some_and(|host| host.matches_platform(target)) {
            if cfg!(debug_assertions) {
                push_host_daemon_candidates(&mut candidates, directory, &executable, target);
            } else {
                #[cfg(windows)]
                let directory = waku_protocol::identity::windows_daemon_dir(directory);
                candidates.push(directory.join(target.daemon_binary_name()));
            }
        }
    }
    candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            anyhow!(
                "this Waku build carries no daemon for {} {}; set {override_variable} to a {name} binary",
                target.os_name(),
                target.arch_name()
            )
        })
}

/// Push `waku-debug-daemon` and `waku-daemon` from `directory`, preferring
/// whichever binary was built more recently so `cargo build -p waku-daemon`
/// never deploys a stale `waku-debug-daemon` left behind by an earlier dev run.
fn push_host_daemon_candidates(
    candidates: &mut Vec<PathBuf>,
    directory: &Path,
    executable: &Path,
    target: RemoteTarget,
) {
    let debug_daemon = directory.join(format!("narel-debug-daemon{}", target.executable_suffix()));
    let standard_daemon = directory.join(target.daemon_binary_name());
    let debug_mtime = std::fs::metadata(&debug_daemon)
        .and_then(|metadata| metadata.modified())
        .ok();
    let standard_mtime = std::fs::metadata(&standard_daemon)
        .and_then(|metadata| metadata.modified())
        .ok();
    let prefer_debug_on_tie = executable
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem.starts_with("narel-debug"));
    let standard_first = match (debug_mtime, standard_mtime) {
        (Some(debug_time), Some(standard_time)) => {
            standard_time > debug_time || (standard_time == debug_time && !prefer_debug_on_tie)
        }
        _ => !prefer_debug_on_tie,
    };
    if standard_first {
        candidates.push(standard_daemon);
        candidates.push(debug_daemon);
    } else {
        candidates.push(debug_daemon);
        candidates.push(standard_daemon);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeployOutcome {
    /// The installed daemon already matched.
    Reused,
    Installed,
}

/// Shell script shared by both installers. `$1` is the WSL-visible source
/// for WSL; SSH streams the binary on stdin after printing `upload`.
fn install_script(fingerprint: &str, force: bool, source: InstallSource) -> String {
    let fetch = match source {
        InstallSource::WslPath => {
            "src=$(wslpath -u \"$1\"); [ -f \"$src\" ] || { printf 'source_missing\\t%s\\n' \"$src\" >&2; exit 44; }; cp -- \"$src\" \"$tmp\""
        }
        InstallSource::Stdin => "printf 'upload\\n'; cat > \"$tmp\"",
    };
    format!(
        "set -e; dst=\"$HOME/{REMOTE_DIRECTORY}/{DAEMON_NAME}\"; expected=\"{fingerprint}\"; force={force}; \
         actual=$(\"$dst\" --fingerprint 2>/dev/null || true); \
         if [ \"$force\" = \"false\" ] && [ \"$actual\" = \"$expected\" ]; then printf 'ready\\n'; exit 0; fi; \
         mkdir -p \"$(dirname \"$dst\")\"; chmod 700 \"$(dirname \"$dst\")\"; tmp=\"$dst.tmp.$$\"; err=\"$tmp.err\"; \
         trap 'rm -f \"$tmp\" \"$err\"' EXIT; \
         {fetch}; chmod 700 \"$tmp\"; \
         actual=$(\"$tmp\" --fingerprint 2>\"$err\" || true); \
         if [ -z \"$actual\" ] && [ -s \"$err\" ]; then \
             reason=$(tr '\\n' ' ' < \"$err\" | cut -c1-400); \
             printf 'daemon_failed_to_run\\t%s\\n' \"$reason\" >&2; exit 43; \
         fi; \
         [ \"$actual\" = \"$expected\" ] || {{ printf 'fingerprint_mismatch\\texpected %s, got %s\\n' \"$expected\" \"${{actual:-no output}}\" >&2; exit 43; }}; \
         mv -f \"$tmp\" \"$dst\"; rm -f \"$err\"; trap - EXIT; printf 'installed\\n'"
    )
}

fn windows_remote_directory() -> String {
    REMOTE_DIRECTORY.replace('/', "\\")
}

pub fn wrap_windows_script(shell: WindowsShell, script: &str) -> String {
    match shell {
        WindowsShell::Cmd => ssh::wrap_powershell_script(script),
        WindowsShell::CmdSystemRoot => ssh::wrap_cmd_systemroot_powershell_script(script),
        WindowsShell::PowerShell => ssh::wrap_powershell_in_process(script),
        WindowsShell::Posix => ssh::wrap_posix_powershell_script(script),
    }
}

const WINDOWS_OPEN_STDIN_FN: &str = "\
function Stdin{\
  $t=[int].Assembly.GetType('Microsoft.Win32.Win32Native');\
  if(-not $t){$t=[Console].Assembly.GetType('Interop+Kernel32')};\
  $m=if($t){$t.GetMethod('GetStdHandle',[Reflection.BindingFlags]40)};\
  $s=if($m){$m.Invoke($null,@(-10))}else{(('W.K'-as[type])-or(Add-Type '[DllImport(\"kernel32\")]public static extern IntPtr GetStdHandle(int n);' -Name K -Namespace W -Pass))>$null;[W.K]::GetStdHandle(-10)};\
  $f=[Microsoft.Win32.SafeHandles.SafeFileHandle]::new($s,$false);\
  try{[IO.FileStream]::new($f,1,65536,$true)}catch{[IO.FileStream]::new($f,1,65536,$false)}\
};";

/// PowerShell 5.1+ / .NET 4.x installer matching [`install_script`].
/// Reads the exact expected byte count from redirected stdin via a raw
/// `SafeFileHandle`-backed `FileStream` (async first, synchronous fallback)
/// because Windows OpenSSH `sshd` opens child stdio pipes with
/// `FILE_FLAG_OVERLAPPED` (where `[Console]::OpenStandardInput()` hangs) and
/// does not reliably propagate channel EOF to child pipes.
fn windows_install_script(fingerprint: &str, size: u64, force: bool) -> String {
    let dir_rel = windows_remote_directory();
    let daemon_exe = RemoteOs::Windows.daemon_binary_name();
    let frc = if force { 1 } else { 0 };
    format!(
        "Set-StrictMode -Off;$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue';\
         $O=[Console]::Out;$E=[Console]::Error;$m=$null;\
         function _d($p){{if($p){{try{{[IO.File]::Delete($p)}}catch{{}}}}}};\
         function _q([int]$c){{_d $m;$O.Flush();$E.Flush();[Environment]::Exit($c)}};\
         try{{\
           $h=if($env:USERPROFILE){{$env:USERPROFILE}}else{{$HOME}};\
           $d=\"$h\\{dir_rel}\";$dst=\"$d\\{daemon_exe}\";$exp='{fingerprint}';\
           {WINDOWS_OPEN_STDIN_FN}\
           function _f($p){{\
             $i=[Diagnostics.ProcessStartInfo]::new($p,'--fingerprint');\
             $i.UseShellExecute=$false;$i.RedirectStandardOutput=$true;$i.RedirectStandardError=$true;$i.CreateNoWindow=$true;\
             $x=[Diagnostics.Process]::Start($i);\
             $t=$x.StandardError.ReadToEndAsync();\
             $o=$x.StandardOutput.ReadToEnd().Trim();\
             $e=$t.Result.Trim();$x.WaitForExit();\
             @($o,$e,$x.ExitCode)\
           }};\
           if(-not {frc} -and [IO.File]::Exists($dst)){{\
             try{{if((_f $dst)[0] -eq $exp){{$O.WriteLine('ready');_q 0}}}}catch{{}}\
           }};\
           [void][IO.Directory]::CreateDirectory($d);\
           $g=\"$PID.$([guid]::NewGuid().Guid)\";$m=\"$d\\t.$g.tmp\";\
           $O.WriteLine('upload');$O.Flush();\
           $fs=[IO.File]::Create($m);$in=$null;$rem=[int64]{size};\
           try{{\
             $in=Stdin;$buf=[byte[]]::new(65536);\
             while($rem -gt 0){{\
               $n=$in.Read($buf,0,[Math]::Min(65536,$rem));\
               if($n -le 0){{break}};\
               $fs.Write($buf,0,$n);$rem-=$n\
             }}\
           }}finally{{if($in){{$in.Dispose()}};$fs.Dispose()}};\
           if($rem -gt 0){{throw \"incomplete ($rem B left)\"}};\
           $a='';$er='';\
           try{{\
             $v=_f $m;$a=$v[0];$er=$v[1];\
             if(-not $a -and -not $er -and $v[2] -ne 0){{$er=\"exit $($v[2])\"}}\
           }}catch{{$er=$_.Exception.Message}};\
           if(-not $a -and $er){{\
             $s=($er -replace \"[\\r\\n]+\",' ').Trim();\
             if($s.Length -gt 400){{$s=$s.Substring(0,400)}};\
             $E.WriteLine(\"daemon_failed_to_run`t$s\");_q 43\
           }};\
           if($a -ne $exp){{\
             $w=if($a){{$a}}else{{'no output'}};\
             $E.WriteLine(\"fingerprint_mismatch`texpected $exp, got $w\");_q 43\
           }};\
           $lp=\"$d\\install.lock\";$lk=$null;\
           for($n=0;$n -lt 100;$n++){{try{{$lk=[IO.File]::Open($lp,'OpenOrCreate','ReadWrite','None');break}}catch{{Start-Sleep -m 50}}}};\
           if(-not $lk){{throw 'lock timeout'}};\
           try{{\
             foreach($f in [IO.Directory]::GetFiles($d,'{daemon_exe}.old.*')){{_d $f}};\
             if([IO.File]::Exists($dst)){{$old=\"$dst.old.$g\";[IO.File]::Move($dst,$old);_d $old}};\
             [IO.File]::Move($m,$dst)\
           }}finally{{$lk.Dispose()}};\
           $O.WriteLine('installed');_q 0\
         }}catch{{$E.WriteLine($_.Exception.Message);_q 1}}"
    )
}

const WINDOWS_CONPTY_DLL: &str = "conpty.dll";
const WINDOWS_OPEN_CONSOLE: &str = "OpenConsole.exe";

#[derive(Clone, Debug)]
struct WindowsSidecars {
    dll: PathBuf,
    open_console: PathBuf,
}

impl WindowsSidecars {
    /// Look for the Microsoft ConPTY sidecar in `directory`.
    fn in_directory(directory: &Path) -> Option<Self> {
        let dll = directory.join(WINDOWS_CONPTY_DLL);
        let open_console = directory.join(WINDOWS_OPEN_CONSOLE);
        (dll.is_file() && open_console.is_file()).then_some(Self { dll, open_console })
    }

    /// The daemon's own directory holds the sidecar Microsoft ConPTY files in
    /// the Windows package and debug target. Cross-desktop builds can stage
    /// them beside a manually supplied Windows daemon artifact; a matching
    /// Windows host can also reuse the sidecar next to its own executable.
    fn for_artifact(artifact: &Path, target: RemoteTarget) -> Option<Self> {
        if let Some(sidecars) = artifact.parent().and_then(Self::in_directory) {
            return Some(sidecars);
        }
        if RemoteTarget::host().is_some_and(|host| host.matches_platform(target))
            && let Ok(executable) = std::env::current_exe()
            && let Some(directory) = executable.parent()
        {
            #[cfg(windows)]
            if let Some(sidecars) =
                Self::in_directory(&waku_protocol::identity::windows_daemon_dir(directory))
            {
                return Some(sidecars);
            }
            return Self::in_directory(directory);
        }
        None
    }

    fn sizes(&self) -> anyhow::Result<WindowsSidecarSizes> {
        Ok(WindowsSidecarSizes {
            dll: std::fs::metadata(&self.dll)
                .with_context(|| format!("could not inspect {}", self.dll.display()))?
                .len(),
            open_console: std::fs::metadata(&self.open_console)
                .with_context(|| format!("could not inspect {}", self.open_console.display()))?
                .len(),
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct WindowsSidecarSizes {
    dll: u64,
    open_console: u64,
}

/// Installs the Microsoft ConPTY sidecar next to the remote Windows daemon.
/// Kept separate from [`windows_install_script`] so the PowerShell payload
/// stays under the cmd.exe/OpenSSH command-line limit. Reuses the files when
/// both sizes already match; otherwise streams them after printing `upload`.
fn windows_sidecars_install_script(sizes: WindowsSidecarSizes) -> String {
    let dir_rel = windows_remote_directory();
    let dll_size = sizes.dll;
    let open_console_size = sizes.open_console;
    format!(
        "Set-StrictMode -Off;$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue';\
         $O=[Console]::Out;$E=[Console]::Error;$m1=$null;$m2=$null;\
         function _d($p){{if($p){{try{{[IO.File]::Delete($p)}}catch{{}}}}}};\
         function _q([int]$c){{_d $m1;_d $m2;$O.Flush();$E.Flush();[Environment]::Exit($c)}};\
         try{{\
           $h=if($env:USERPROFILE){{$env:USERPROFILE}}else{{$HOME}};\
           $d=\"$h\\{dir_rel}\";\
           $sd1='{WINDOWS_CONPTY_DLL}';$sz1=[int64]{dll_size};$sd2='{WINDOWS_OPEN_CONSOLE}';$sz2=[int64]{open_console_size};\
           $p1=\"$d\\$sd1\";$p2=\"$d\\$sd2\";\
           $ok=[IO.File]::Exists($p1) -and [IO.FileInfo]::new($p1).Length -eq $sz1 -and [IO.File]::Exists($p2) -and [IO.FileInfo]::new($p2).Length -eq $sz2;\
           if($ok){{$O.WriteLine('ready');_q 0}};\
           [void][IO.Directory]::CreateDirectory($d);\
           {WINDOWS_OPEN_STDIN_FN}\
           $g=\"$PID.$([guid]::NewGuid().Guid)\";$m1=\"$p1.$g.tmp\";$m2=\"$p2.$g.tmp\";\
           $O.WriteLine('upload');$O.Flush();\
           $in=Stdin;\
           try{{\
             function _r($path,[int64]$count){{\
               $fs=[IO.File]::Create($path);\
               try{{\
                 $buf=[byte[]]::new(65536);$rem=$count;\
                 while($rem -gt 0){{\
                   $n=$in.Read($buf,0,[Math]::Min(65536,$rem));\
                   if($n -le 0){{break}};\
                   $fs.Write($buf,0,$n);$rem-=$n\
                 }}\
                 if($rem -gt 0){{throw \"incomplete ($rem B left)\"}}\
               }}finally{{$fs.Dispose()}}\
             }};\
             _r $m1 $sz1;_r $m2 $sz2\
           }}finally{{if($in){{$in.Dispose()}}}};\
           $lp=\"$d\\install.lock\";$lk=$null;\
           for($n=0;$n -lt 100;$n++){{try{{$lk=[IO.File]::Open($lp,'OpenOrCreate','ReadWrite','None');break}}catch{{Start-Sleep -m 50}}}};\
           if(-not $lk){{throw 'lock timeout'}};\
           try{{\
             foreach($f in [IO.Directory]::GetFiles($d,'*.old.*')){{_d $f}};\
             if([IO.File]::Exists($p1)){{$old=\"$p1.old.$g\";[IO.File]::Move($p1,$old);_d $old}};[IO.File]::Move($m1,$p1);\
             if([IO.File]::Exists($p2)){{$old=\"$p2.old.$g\";[IO.File]::Move($p2,$old);_d $old}};[IO.File]::Move($m2,$p2)\
           }}finally{{$lk.Dispose()}};\
           $O.WriteLine('installed');_q 0\
         }}catch{{$E.WriteLine($_.Exception.Message);_q 1}}"
    )
}

#[derive(Clone, Copy)]
enum InstallSource {
    WslPath,
    Stdin,
}

pub fn deploy(
    connection: &Connection,
    target: RemoteTarget,
    force: bool,
) -> anyhow::Result<DeployOutcome> {
    let artifact = artifact(target)?;
    match &connection.kind {
        ConnectionKind::Local => bail!("the local connection needs no deployment"),
        ConnectionKind::Wsl { distro } => deploy_wsl(distro, &artifact, force),
        ConnectionKind::Ssh { .. } => deploy_ssh(connection, target, &artifact, force),
    }
}

fn deploy_wsl(distro: &str, artifact: &Artifact, force: bool) -> anyhow::Result<DeployOutcome> {
    let source = wsl::normalize_windows_path(&artifact.path.to_string_lossy());
    let script = install_script(&artifact.fingerprint, force, InstallSource::WslPath);
    let command = wsl::command(distro, &script, &["waku-deploy", &source]);
    let output = output_with_timeout(command, WSL_DEPLOY_TIMEOUT, "the WSL daemon install")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    match (output.status.success(), stdout.trim()) {
        (true, "ready") => Ok(DeployOutcome::Reused),
        (true, "installed") => Ok(DeployOutcome::Installed),
        _ => bail!(
            "{}",
            with_detail(
                &format!("could not install narel-daemon in WSL {distro}"),
                explain_install_stderr(&wsl::decode_wsl_text(&output.stderr)).trim(),
            )
        ),
    }
}

enum StatusWaitError {
    Timeout,
    Disconnected(Option<String>),
}

fn wait_for_status_line(
    lines: &crossbeam_channel::Receiver<String>,
    expected: &[&str],
    timeout: Duration,
) -> Result<String, StatusWaitError> {
    let deadline = std::time::Instant::now() + timeout;
    let mut unexpected_line = None;
    loop {
        let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
            return Err(StatusWaitError::Timeout);
        };
        match lines.recv_timeout(remaining) {
            Ok(line) => {
                let trimmed = line.trim();
                if expected.contains(&trimmed) {
                    return Ok(trimmed.to_owned());
                }
                if !trimmed.is_empty() {
                    unexpected_line = Some(trimmed.to_owned());
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                return Err(StatusWaitError::Timeout);
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(StatusWaitError::Disconnected(unexpected_line));
            }
        }
    }
}

fn deploy_ssh(
    connection: &Connection,
    target: RemoteTarget,
    artifact: &Artifact,
    force: bool,
) -> anyhow::Result<DeployOutcome> {
    let windows_sidecars = (target.os == RemoteOs::Windows)
        .then(|| WindowsSidecars::for_artifact(&artifact.path, target))
        .flatten();
    let sidecar_sizes = windows_sidecars
        .as_ref()
        .map(WindowsSidecars::sizes)
        .transpose()?
        .unwrap_or_default();
    let remote_command = match target.os {
        RemoteOs::Linux | RemoteOs::Darwin => {
            let script = install_script(&artifact.fingerprint, force, InstallSource::Stdin);
            ssh::wrap_posix_script(&script)
        }
        RemoteOs::Windows => {
            let script = windows_install_script(&artifact.fingerprint, artifact.size, force);
            wrap_windows_script(target.windows_shell, &script)
        }
    };
    let mut command = ssh::upload_command(connection)?;
    command
        .arg(remote_command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().context("could not run ssh")?;
    let mut job = adopt_child_into_kill_job(&child);
    let mut stdin = child.stdin.take().context("ssh stdin is unavailable")?;
    let stdout = child.stdout.take().context("ssh stdout is unavailable")?;
    let stderr = StderrTail::capture(child.stderr.take().context("ssh stderr is unavailable")?);
    let (lines_tx, lines) = crossbeam_channel::unbounded();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let format_stderr = || {
        ssh::append_auth_hint(
            connection,
            explain_install_stderr(&stderr.finish_and_text()),
        )
    };
    let finish_child = |child: &mut std::process::Child, job: &mut Option<ChildJob>| {
        if wait_with_deadline(child, Duration::from_secs(5)).is_none() {
            let _ = child.kill();
            drop(job.take());
            let _ = child.wait();
        } else {
            drop(job.take());
        }
    };
    let failure = |child: &mut std::process::Child, job: &mut Option<ChildJob>, message: &str| {
        let _ = child.kill();
        drop(job.take());
        let _ = child.wait();
        anyhow!("{}", with_detail(message, &format_stderr()))
    };

    let status_line = match wait_for_status_line(&lines, &["ready", "upload"], SSH_STATUS_TIMEOUT) {
        Ok(line) => line,
        Err(StatusWaitError::Timeout) => {
            return Err(failure(
                &mut child,
                &mut job,
                "timed out preparing the remote daemon",
            ));
        }
        Err(StatusWaitError::Disconnected(Some(unexpected))) => {
            drop(stdin);
            finish_child(&mut child, &mut job);
            let message = format!("unexpected remote install status {unexpected:?}");
            return Err(anyhow!("{}", with_detail(&message, &format_stderr())));
        }
        Err(StatusWaitError::Disconnected(None)) => {
            drop(stdin);
            finish_child(&mut child, &mut job);
            return Err(anyhow!(
                "{}",
                with_detail(
                    &format!("could not prepare the daemon on {}", connection.name),
                    &format_stderr()
                )
            ));
        }
    };
    match status_line.as_str() {
        "ready" => {
            drop(stdin);
            let status = wait_with_deadline(&mut child, Duration::from_secs(10));
            if status.is_some_and(|status| status.success()) {
                drop(job.take());
                if let Some(sidecars) = &windows_sidecars {
                    deploy_windows_sidecars_ssh(connection, target, sidecars, &sidecar_sizes)?;
                }
                return Ok(DeployOutcome::Reused);
            }
            if status.is_none() {
                return Err(failure(
                    &mut child,
                    &mut job,
                    "could not reuse the remote daemon",
                ));
            }
            drop(job.take());
            return Err(anyhow!(
                "{}",
                with_detail("could not reuse the remote daemon", &format_stderr())
            ));
        }
        "upload" => {}
        other => {
            let message = format!("unexpected remote install status {other:?}");
            return Err(failure(&mut child, &mut job, &message));
        }
    }

    let install_deadline = std::time::Instant::now() + SSH_INSTALL_TIMEOUT;
    let (upload_tx, upload_rx) = crossbeam_channel::bounded(1);
    let upload_paths = vec![artifact.path.clone()];
    let expected_upload_size = artifact.size;
    std::thread::Builder::new()
        .name("waku-ssh-upload".into())
        .spawn(move || {
            let result = (|| -> std::io::Result<u64> {
                let mut copied = 0_u64;
                for path in upload_paths {
                    let mut source = std::fs::File::open(&path)?;
                    copied += std::io::copy(&mut source, &mut stdin)?;
                }
                stdin.flush()?;
                Ok(copied)
            })();
            drop(stdin);
            let _ = upload_tx.send(result);
        })
        .context("could not start the daemon uploader")?;
    let upload_timeout = install_deadline.saturating_duration_since(std::time::Instant::now());
    let uploaded = match upload_rx.recv_timeout(upload_timeout) {
        Ok(result) => result,
        Err(_) => {
            return Err(failure(
                &mut child,
                &mut job,
                "timed out uploading narel-daemon",
            ));
        }
    };
    match uploaded {
        Ok(copied) if copied == expected_upload_size => {}
        Ok(copied) => {
            let message = format!(
                "daemon upload was truncated: wrote {copied} of {expected_upload_size} bytes"
            );
            return Err(failure(&mut child, &mut job, &message));
        }
        Err(error) => {
            let message = format!("could not upload narel-daemon: {error}");
            return Err(failure(&mut child, &mut job, &message));
        }
    }
    let install_timeout = install_deadline.saturating_duration_since(std::time::Instant::now());
    let installed = wait_for_status_line(&lines, &["installed"], install_timeout);
    if let Err(StatusWaitError::Timeout) = installed {
        return Err(failure(
            &mut child,
            &mut job,
            "timed out installing narel-daemon",
        ));
    }
    let status = wait_with_deadline(&mut child, Duration::from_secs(10));
    if installed.is_ok() && status.is_some_and(|status| status.success()) {
        drop(job.take());
        if let Some(sidecars) = &windows_sidecars {
            deploy_windows_sidecars_ssh(connection, target, sidecars, &sidecar_sizes)?;
        }
        return Ok(DeployOutcome::Installed);
    }
    if status.is_none() {
        let _ = child.kill();
        drop(job.take());
        let _ = child.wait();
    } else {
        drop(job.take());
    }
    Err(anyhow!(
        "{}",
        with_detail("could not install narel-daemon", &format_stderr())
    ))
}

fn deploy_windows_sidecars_ssh(
    connection: &Connection,
    target: RemoteTarget,
    sidecars: &WindowsSidecars,
    sizes: &WindowsSidecarSizes,
) -> anyhow::Result<()> {
    let script = windows_sidecars_install_script(*sizes);
    let remote_command = wrap_windows_script(target.windows_shell, &script);
    let mut command = ssh::upload_command(connection)?;
    command
        .arg(remote_command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().context("could not run ssh")?;
    let mut job = adopt_child_into_kill_job(&child);
    let mut stdin = child.stdin.take().context("ssh stdin is unavailable")?;
    let stdout = child.stdout.take().context("ssh stdout is unavailable")?;
    let stderr = StderrTail::capture(child.stderr.take().context("ssh stderr is unavailable")?);
    let (lines_tx, lines) = crossbeam_channel::unbounded();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let fail = |child: &mut std::process::Child, job: &mut Option<ChildJob>, message: &str| {
        let _ = child.kill();
        drop(job.take());
        let _ = child.wait();
        anyhow!(
            "{}",
            with_detail(
                message,
                &ssh::append_auth_hint(connection, stderr.finish_and_text())
            )
        )
    };
    let status_line = match wait_for_status_line(&lines, &["ready", "upload"], SSH_STATUS_TIMEOUT) {
        Ok(line) => line,
        Err(StatusWaitError::Timeout) => {
            return Err(fail(
                &mut child,
                &mut job,
                "timed out preparing the Windows ConPTY sidecar",
            ));
        }
        Err(StatusWaitError::Disconnected(unexpected)) => {
            drop(stdin);
            let _ = wait_with_deadline(&mut child, Duration::from_secs(5));
            drop(job.take());
            let message = match unexpected {
                Some(line) => format!("unexpected Windows ConPTY sidecar status {line:?}"),
                None => format!(
                    "could not prepare the Windows ConPTY sidecar on {}",
                    connection.name
                ),
            };
            return Err(anyhow!(
                "{}",
                with_detail(
                    &message,
                    &ssh::append_auth_hint(connection, stderr.finish_and_text())
                )
            ));
        }
    };
    if status_line == "ready" {
        drop(stdin);
        let status = wait_with_deadline(&mut child, Duration::from_secs(10));
        if status.is_some_and(|status| status.success()) {
            drop(job.take());
            return Ok(());
        }
        return Err(fail(
            &mut child,
            &mut job,
            "could not reuse the Windows ConPTY sidecar",
        ));
    }
    let dll = sidecars.dll.clone();
    let open_console = sidecars.open_console.clone();
    let expected = sizes.dll + sizes.open_console;
    let (upload_tx, upload_rx) = crossbeam_channel::bounded(1);
    std::thread::Builder::new()
        .name("waku-ssh-conpty-upload".into())
        .spawn(move || {
            let result = (|| -> std::io::Result<u64> {
                let mut copied = 0_u64;
                for path in [dll, open_console] {
                    let mut source = std::fs::File::open(&path)?;
                    copied += std::io::copy(&mut source, &mut stdin)?;
                }
                stdin.flush()?;
                Ok(copied)
            })();
            drop(stdin);
            let _ = upload_tx.send(result);
        })
        .context("could not start the ConPTY sidecar uploader")?;
    let uploaded = match upload_rx.recv_timeout(SSH_INSTALL_TIMEOUT) {
        Ok(result) => result,
        Err(_) => {
            return Err(fail(
                &mut child,
                &mut job,
                "timed out uploading the Windows ConPTY sidecar",
            ));
        }
    };
    match uploaded {
        Ok(copied) if copied == expected => {}
        Ok(copied) => {
            let message = format!(
                "Windows ConPTY sidecar upload was truncated: wrote {copied} of {expected} bytes"
            );
            return Err(fail(&mut child, &mut job, &message));
        }
        Err(error) => {
            let message = format!("could not upload the Windows ConPTY sidecar: {error}");
            return Err(fail(&mut child, &mut job, &message));
        }
    }
    let installed = wait_for_status_line(&lines, &["installed"], SSH_INSTALL_TIMEOUT);
    if let Err(StatusWaitError::Timeout) = installed {
        return Err(fail(
            &mut child,
            &mut job,
            "timed out installing the Windows ConPTY sidecar",
        ));
    }
    let status = wait_with_deadline(&mut child, Duration::from_secs(10));
    if installed.is_ok() && status.is_some_and(|status| status.success()) {
        drop(job.take());
        return Ok(());
    }
    if status.is_none() {
        let _ = child.kill();
        drop(job.take());
        let _ = child.wait();
    } else {
        drop(job.take());
    }
    Err(anyhow!(
        "{}",
        with_detail(
            "could not install the Windows ConPTY sidecar",
            &ssh::append_auth_hint(connection, stderr.finish_and_text())
        )
    ))
}

/// Remote script that starts or reuses the host's daemon and relays it.
/// `replace_incompatible` lets it end a daemon speaking another protocol.
pub fn bridge_script(replace_incompatible: bool) -> String {
    let mut script = format!(
        "exec \"$HOME/{REMOTE_DIRECTORY}/{DAEMON_NAME}\" {}",
        waku_protocol::bridge::BRIDGE_SUBCOMMAND
    );
    if replace_incompatible {
        script.push(' ');
        script.push_str(waku_protocol::bridge::REPLACE_INCOMPATIBLE_FLAG);
    }
    script
}

fn windows_bridge_script(replace_incompatible: bool) -> String {
    let dir_rel = windows_remote_directory();
    let daemon_exe = RemoteOs::Windows.daemon_binary_name();
    let mut args = vec![waku_protocol::bridge::BRIDGE_SUBCOMMAND];
    if replace_incompatible {
        args.push(waku_protocol::bridge::REPLACE_INCOMPATIBLE_FLAG);
    }
    format!(
        "Set-StrictMode -Off;$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue';\
         {WINDOWS_OPEN_STDIN_FN}\
         $h=if($env:USERPROFILE){{$env:USERPROFILE}}else{{$HOME}};\
         $dst=[IO.Path]::Combine($h,'{dir_rel}','{daemon_exe}');\
         $i=[Diagnostics.ProcessStartInfo]::new($dst,'{}');\
         $i.UseShellExecute=$false;$i.RedirectStandardInput=$true;$i.CreateNoWindow=$true;\
         $p=[Diagnostics.Process]::Start($i);\
         $in=$null;$wh=$null;\
         try{{\
           $wh=[Threading.ManualResetEvent]::new($false);\
           $wh.SafeWaitHandle=[Microsoft.Win32.SafeHandles.SafeWaitHandle]::new($p.Handle,$false);\
           $in=Stdin;$out=$p.StandardInput.BaseStream;\
           $buf=[byte[]]::new(65536);\
           $rt=$in.ReadAsync($buf,0,$buf.Length);\
           while([Threading.WaitHandle]::WaitAny(@(([IAsyncResult]$rt).AsyncWaitHandle,$wh)) -eq 0){{\
             $n=$rt.GetAwaiter().GetResult();\
             if($n -le 0){{break}};\
             $out.Write($buf,0,$n);$out.Flush();\
             $rt=$in.ReadAsync($buf,0,$buf.Length)\
           }}\
         }}catch{{}}finally{{if($wh){{try{{$wh.Dispose()}}catch{{}}}};if($in){{try{{$in.Dispose()}}catch{{}}}};try{{$p.StandardInput.Close()}}catch{{}}}};\
         $p.WaitForExit();\
         [Console]::Out.Flush();[Console]::Error.Flush();\
         [Environment]::Exit($p.ExitCode)",
        args.join(" ")
    )
}

/// Remote command string passed to `ssh` for starting `waku-daemon bridge`.
pub fn ssh_bridge_command(target: RemoteTarget, replace_incompatible: bool) -> String {
    match target.os {
        RemoteOs::Linux | RemoteOs::Darwin => {
            ssh::wrap_posix_script(&bridge_script(replace_incompatible))
        }
        RemoteOs::Windows => wrap_windows_script(
            target.windows_shell,
            &windows_bridge_script(replace_incompatible),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_parsing_accepts_linux_darwin_and_windows() {
        assert_eq!(
            parse_target_probe(b"Linux\tx86_64\n").unwrap(),
            RemoteTarget::new(RemoteOs::Linux, RemoteArch::X86_64)
        );
        assert_eq!(
            parse_target_probe(b"motd noise\nDarwin\tarm64\n").unwrap(),
            RemoteTarget::new(RemoteOs::Darwin, RemoteArch::Aarch64)
        );
        assert_eq!(
            parse_target_probe(b"Windows\tAMD64\n").unwrap(),
            RemoteTarget::new(RemoteOs::Windows, RemoteArch::X86_64)
        );
        assert_eq!(
            parse_target_probe(b"Windows\tAMD64\tcmd\r\n").unwrap(),
            RemoteTarget::new(RemoteOs::Windows, RemoteArch::X86_64)
        );
        assert_eq!(
            parse_target_probe(b"Windows\tAMD64\tps\r\n").unwrap(),
            RemoteTarget {
                os: RemoteOs::Windows,
                arch: RemoteArch::X86_64,
                windows_shell: WindowsShell::PowerShell,
            }
        );
        assert_eq!(
            parse_target_probe(b"profile banner\r\nWindows\tARM64\r\n").unwrap(),
            RemoteTarget::new(RemoteOs::Windows, RemoteArch::Aarch64)
        );
        assert_eq!(
            parse_target_probe(b"MINGW64_NT-10.0-22631\tx86_64\n").unwrap(),
            RemoteTarget {
                os: RemoteOs::Windows,
                arch: RemoteArch::X86_64,
                windows_shell: WindowsShell::Posix,
            }
        );
        assert_eq!(
            parse_target_probe(b"MSYS_NT-10.0\tx86_64\n").unwrap(),
            RemoteTarget {
                os: RemoteOs::Windows,
                arch: RemoteArch::X86_64,
                windows_shell: WindowsShell::Posix,
            }
        );
        assert_eq!(
            parse_target_probe(b"CYGWIN_NT-10.0\tx86_64\n").unwrap(),
            RemoteTarget {
                os: RemoteOs::Windows,
                arch: RemoteArch::X86_64,
                windows_shell: WindowsShell::Posix,
            }
        );
        assert_eq!(
            parse_target_probe(b"Windows\tAMD64\tcmd_sysroot\r\n").unwrap(),
            RemoteTarget {
                os: RemoteOs::Windows,
                arch: RemoteArch::X86_64,
                windows_shell: WindowsShell::CmdSystemRoot,
            }
        );
        assert!(parse_target_probe(b"FreeBSD\tamd64\n").is_err());
        assert!(parse_target_probe(b"Linux\triscv64\n").is_err());
        assert!(parse_target_probe(b"garbage").is_err());
    }

    #[test]
    fn artifact_names_follow_the_bundle_layout() {
        assert_eq!(
            RemoteTarget::new(RemoteOs::Linux, RemoteArch::Aarch64).artifact_name(),
            "narel-daemon-linux-aarch64"
        );
        assert_eq!(
            RemoteTarget::new(RemoteOs::Windows, RemoteArch::X86_64).artifact_name(),
            "narel-daemon-windows-x86_64.exe"
        );
    }

    #[test]
    fn windows_bridge_command_targets_the_installed_daemon() {
        let script = windows_bridge_script(false);
        assert!(script.contains("narel-daemon.exe"));
        assert!(script.contains("bridge"));
        assert!(script.contains("ProcessStartInfo"));
        assert!(!script.contains(waku_protocol::bridge::REPLACE_INCOMPATIBLE_FLAG));

        let replacing = windows_bridge_script(true);
        assert!(replacing.contains(waku_protocol::bridge::REPLACE_INCOMPATIBLE_FLAG));

        let cmd_command = ssh_bridge_command(
            RemoteTarget::new(RemoteOs::Windows, RemoteArch::X86_64),
            false,
        );
        assert!(cmd_command.starts_with("powershell.exe "));
        assert!(cmd_command.contains("-EncodedCommand "));
        assert!(cmd_command.len() < 8191);

        let ps_command = ssh_bridge_command(
            RemoteTarget {
                os: RemoteOs::Windows,
                arch: RemoteArch::X86_64,
                windows_shell: WindowsShell::PowerShell,
            },
            false,
        );
        assert!(
            ps_command
                .starts_with("$ProgressPreference='SilentlyContinue'; & ([scriptblock]::Create(")
        );
        assert!(ps_command.len() < 8191);
    }

    #[test]
    fn windows_install_command_fits_cmd_length_limit() {
        let script = windows_install_script("0123456789abcdef", 28_922_880, false);
        let sidecars = windows_sidecars_install_script(WindowsSidecarSizes {
            dll: 110_112,
            open_console: 1_066_528,
        });
        assert!(sidecars.contains(WINDOWS_CONPTY_DLL));
        assert!(sidecars.contains(WINDOWS_OPEN_CONSOLE));
        for (label, wrapped, limit) in [
            ("powershell", ssh::wrap_powershell_script(&sidecars), 7500),
            (
                "cmd_sysroot",
                ssh::wrap_cmd_systemroot_powershell_script(&sidecars),
                8000,
            ),
            ("posix", ssh::wrap_posix_powershell_script(&sidecars), 8000),
            (
                "in_process",
                ssh::wrap_powershell_in_process(&sidecars),
                8000,
            ),
        ] {
            assert!(
                wrapped.len() < limit,
                "wrapped sidecar {label} command length {} exceeded {limit}",
                wrapped.len()
            );
        }
        let wrapped = ssh::wrap_powershell_script(&script);
        assert!(
            wrapped.len() < 7500,
            "wrapped powershell command length {} exceeded 7500",
            wrapped.len()
        );
        let cmd_sysroot = ssh::wrap_cmd_systemroot_powershell_script(&script);
        assert!(
            cmd_sysroot.len() < 8000,
            "wrapped cmd_sysroot command length {} exceeded 8000",
            cmd_sysroot.len()
        );
        let posix = ssh::wrap_posix_powershell_script(&script);
        assert!(
            posix.len() < 8000,
            "wrapped posix powershell command length {} exceeded 8000",
            posix.len()
        );
        let in_process = ssh::wrap_powershell_in_process(&script);
        assert!(
            in_process.len() < 8000,
            "wrapped in-process powershell command length {} exceeded 8000",
            in_process.len()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_install_script_uploads_reuses_and_replaces_running_exe() {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let root = std::env::temp_dir().join(format!("waku-win-deploy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let src_exe = root.join("sample-daemon.exe");
        let fp = "0123456789abcdef";
        let csharp = format!(
            "using System;\nusing System.Threading;\npublic class P {{\n  public static void Main(string[] args) {{\n    if (args.Length > 0 && args[0] == \"--fingerprint\") {{ Console.WriteLine(\"{fp}\"); return; }}\n    Thread.Sleep(60000);\n  }}\n}}"
        );
        let compile_cmd = format!(
            "Add-Type -TypeDefinition '{}' -OutputAssembly '{}' -OutputType ConsoleApplication",
            csharp.replace('\'', "''"),
            src_exe.to_string_lossy().replace('\'', "''"),
        );
        let compiled = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-NoLogo",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &compile_cmd,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "Add-Type failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let bytes = std::fs::read(&src_exe).unwrap();

        let run_installer = |force: bool, send_bytes: bool| -> (String, String, bool) {
            let script = windows_install_script(fp, bytes.len() as u64, force);
            let wrapped = ssh::wrap_powershell_script(&script);
            let encoded = wrapped.split_whitespace().last().unwrap();
            let mut child = std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-NoLogo",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-EncodedCommand",
                    encoded,
                ])
                .env("USERPROFILE", &root)
                .env("HOME", &root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let mut stdout = BufReader::new(child.stdout.take().unwrap());
            let mut first = String::new();
            stdout.read_line(&mut first).unwrap();
            if send_bytes {
                assert_eq!(first.trim(), "upload");
                stdin.write_all(&bytes).unwrap();
                stdin.flush().unwrap();
            }
            drop(stdin);
            let mut rest = String::new();
            stdout.read_to_string(&mut rest).unwrap();
            let status = child.wait().unwrap();
            let mut err = String::new();
            if let Some(mut se) = child.stderr {
                let _ = se.read_to_string(&mut err);
            }
            (
                format!("{first}{rest}").trim().to_owned(),
                err,
                status.success(),
            )
        };

        // 1. Fresh upload -> upload + installed
        let (out1, err1, ok1) = run_installer(false, true);
        assert!(ok1, "fresh install failed: out={out1:?} err={err1:?}");
        assert_eq!(
            out1.lines().map(str::trim).collect::<Vec<_>>(),
            ["upload", "installed"]
        );

        let dst = root
            .join(windows_remote_directory())
            .join(RemoteOs::Windows.daemon_binary_name());
        assert!(dst.is_file());

        // 2. Reuse existing -> ready
        let (out2, err2, ok2) = run_installer(false, false);
        assert!(ok2, "reuse failed: out={out2:?} err={err2:?}");
        assert_eq!(out2.trim(), "ready");

        // 3. Force replace while destination .exe is actively running -> upload + installed
        struct KillOnDrop(std::process::Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let running = KillOnDrop(
            std::process::Command::new(&dst)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap(),
        );
        std::thread::sleep(Duration::from_millis(200));
        let (out3, err3, ok3) = run_installer(true, true);
        drop(running);
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            ok3,
            "forced replace while running failed: out={out3:?} err={err3:?}"
        );
        assert_eq!(
            out3.lines().map(str::trim).collect::<Vec<_>>(),
            ["upload", "installed"]
        );
    }

    #[test]
    fn windows_sidecars_are_discovered_beside_the_daemon_artifact() {
        let root = std::env::temp_dir().join(format!("waku-conpty-files-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let daemon = root.join("narel-daemon.exe");
        std::fs::write(&daemon, b"daemon").unwrap();
        assert!(WindowsSidecars::in_directory(&root).is_none());
        std::fs::write(root.join(WINDOWS_CONPTY_DLL), b"dll").unwrap();
        std::fs::write(root.join(WINDOWS_OPEN_CONSOLE), b"console").unwrap();
        let sidecars = WindowsSidecars::for_artifact(
            &daemon,
            RemoteTarget::new(RemoteOs::Windows, RemoteArch::X86_64),
        )
        .unwrap();
        let sizes = sidecars.sizes().unwrap();
        assert_eq!(sizes.dll, 3);
        assert_eq!(sizes.open_console, 7);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn windows_sidecar_script_uploads_reuses_and_repairs_missing_files() {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let root = std::env::temp_dir().join(format!("waku-win-conpty-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let dll_bytes = b"conpty-dll-bytes";
        let open_console_bytes = b"open-console-bytes";
        let sizes = WindowsSidecarSizes {
            dll: dll_bytes.len() as u64,
            open_console: open_console_bytes.len() as u64,
        };
        let run_installer = |send_bytes: bool| -> (String, String, bool) {
            let script = windows_sidecars_install_script(sizes);
            let wrapped = ssh::wrap_powershell_script(&script);
            let encoded = wrapped.split_whitespace().last().unwrap();
            let mut child = std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-NoLogo",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-EncodedCommand",
                    encoded,
                ])
                .env("USERPROFILE", &root)
                .env("HOME", &root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let mut stdout = BufReader::new(child.stdout.take().unwrap());
            let mut first = String::new();
            stdout.read_line(&mut first).unwrap();
            if send_bytes {
                assert_eq!(first.trim(), "upload");
                stdin.write_all(dll_bytes).unwrap();
                stdin.write_all(open_console_bytes).unwrap();
                stdin.flush().unwrap();
            }
            drop(stdin);
            let mut rest = String::new();
            stdout.read_to_string(&mut rest).unwrap();
            let status = child.wait().unwrap();
            let mut err = String::new();
            if let Some(mut se) = child.stderr {
                let _ = se.read_to_string(&mut err);
            }
            (
                format!("{first}{rest}").trim().to_owned(),
                err,
                status.success(),
            )
        };

        let (out1, err1, ok1) = run_installer(true);
        assert!(
            ok1,
            "fresh sidecar install failed: out={out1:?} err={err1:?}"
        );
        assert_eq!(
            out1.lines().map(str::trim).collect::<Vec<_>>(),
            ["upload", "installed"]
        );
        let remote_dir = root.join(windows_remote_directory());
        let dll = remote_dir.join(WINDOWS_CONPTY_DLL);
        let open_console = remote_dir.join(WINDOWS_OPEN_CONSOLE);
        assert_eq!(std::fs::read(&dll).unwrap(), dll_bytes);
        assert_eq!(std::fs::read(&open_console).unwrap(), open_console_bytes);

        let (out2, err2, ok2) = run_installer(false);
        assert!(ok2, "sidecar reuse failed: out={out2:?} err={err2:?}");
        assert_eq!(out2.trim(), "ready");

        std::fs::remove_file(&dll).unwrap();
        let (out3, err3, ok3) = run_installer(true);
        assert!(ok3, "sidecar repair failed: out={out3:?} err={err3:?}");
        assert_eq!(
            out3.lines().map(str::trim).collect::<Vec<_>>(),
            ["upload", "installed"]
        );
        assert_eq!(std::fs::read(&dll).unwrap(), dll_bytes);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn windows_install_script_uploads_over_overlapped_pipe() {
        use std::ffi::c_void;
        use std::os::windows::io::{FromRawHandle as _, OwnedHandle};
        use std::os::windows::process::CommandExt as _;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const PIPE_ACCESS_OUTBOUND: u32 = 0x0000_0002;
        const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
        const PIPE_WAIT: u32 = 0x0000_0000;
        const GENERIC_READ: u32 = 0x8000_0000;
        const OPEN_EXISTING: u32 = 3;
        const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
        const INVALID_HANDLE_VALUE: *mut c_void = (-1_isize) as *mut c_void;

        #[repr(C)]
        struct SecurityAttributes {
            n_length: u32,
            lp_security_descriptor: *mut c_void,
            b_inherit_handle: i32,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateNamedPipeW(
                lp_name: *const u16,
                dw_open_mode: u32,
                dw_pipe_mode: u32,
                n_max_instances: u32,
                n_out_buffer_size: u32,
                n_in_buffer_size: u32,
                n_default_time_out: u32,
                lp_security_attributes: *const SecurityAttributes,
            ) -> *mut c_void;
            fn CreateFileW(
                lp_file_name: *const u16,
                dw_desired_access: u32,
                dw_share_mode: u32,
                lp_security_attributes: *const SecurityAttributes,
                dw_creation_disposition: u32,
                dw_flags_and_attributes: u32,
                h_template_file: *mut c_void,
            ) -> *mut c_void;
        }

        let root = std::env::temp_dir().join(format!("waku-win-ovl-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let src_exe = root.join("sample-daemon.exe");
        let fp = "0123456789abcdef";
        let csharp = format!(
            "using System;\npublic class P {{\n  public static void Main(string[] args) {{\n    if (args.Length > 0 && args[0] == \"--fingerprint\") {{ Console.WriteLine(\"{fp}\"); return; }}\n    if (args.Length > 0 && args[0] == \"bridge\") {{ Console.Out.WriteLine(\"ready_bridge\"); Console.Out.Flush(); string line = Console.In.ReadLine(); Console.Out.WriteLine(\"relayed:\" + (line ?? \"eof\")); Console.Out.Flush(); }}\n  }}\n}}"
        );
        let compile_cmd = format!(
            "Add-Type -TypeDefinition '{}' -OutputAssembly '{}' -OutputType ConsoleApplication",
            csharp.replace('\'', "''"),
            src_exe.to_string_lossy().replace('\'', "''"),
        );
        let compiled = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-NoLogo",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &compile_cmd,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .unwrap();
        assert!(compiled.status.success());
        let bytes = std::fs::read(&src_exe).unwrap();

        let pipe_name: Vec<u16> = format!(r"\\.\pipe\waku-ovl-{}", uuid::Uuid::new_v4())
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let server_raw = unsafe {
            CreateNamedPipeW(
                pipe_name.as_ptr(),
                PIPE_ACCESS_OUTBOUND,
                PIPE_TYPE_BYTE | PIPE_WAIT,
                1,
                65536,
                65536,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(server_raw, INVALID_HANDLE_VALUE);
        let server_handle = unsafe { OwnedHandle::from_raw_handle(server_raw as _) };
        let sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: std::ptr::null_mut(),
            b_inherit_handle: 1,
        };
        let client_raw = unsafe {
            CreateFileW(
                pipe_name.as_ptr(),
                GENERIC_READ,
                0,
                &sa,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(client_raw, INVALID_HANDLE_VALUE);
        let client_handle = unsafe { OwnedHandle::from_raw_handle(client_raw as _) };
        let mut writer = std::fs::File::from(server_handle);

        let script = windows_install_script(fp, bytes.len() as u64, false);
        let wrapped = ssh::wrap_powershell_script(&script);
        let encoded = wrapped.split_whitespace().last().unwrap();
        let mut child = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-NoLogo",
                "-OutputFormat",
                "Text",
                "-ExecutionPolicy",
                "Bypass",
                "-EncodedCommand",
                encoded,
            ])
            .env("USERPROFILE", &root)
            .env("HOME", &root)
            .stdin(Stdio::from(client_handle))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();

        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut first = String::new();
        stdout.read_line(&mut first).unwrap();
        assert_eq!(first.trim(), "upload");
        writer.write_all(&bytes).unwrap();
        writer.flush().unwrap();
        // Keep the pipe open briefly after writing, matching sshd not sending
        // an immediate EOF, before closing cleanly.
        let mut rest = String::new();
        stdout.read_to_string(&mut rest).unwrap();
        drop(writer);
        let status = wait_with_deadline(&mut child, Duration::from_secs(15)).expect("timed out");
        assert!(status.success(), "overlapped upload failed");
        assert_eq!(rest.trim(), "installed");

        // Verify `windows_bridge_script` relays bytes from an overlapped pipe
        // without closing stdin early, then exits promptly when the bridge
        // child exits even if the outer pipe writer stays open.
        let bridge_pipe_name: Vec<u16> =
            format!(r"\\.\pipe\waku-ovl-bridge-{}", uuid::Uuid::new_v4())
                .encode_utf16()
                .chain(Some(0))
                .collect();
        let bridge_server_raw = unsafe {
            CreateNamedPipeW(
                bridge_pipe_name.as_ptr(),
                PIPE_ACCESS_OUTBOUND,
                PIPE_TYPE_BYTE | PIPE_WAIT,
                1,
                65536,
                65536,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(bridge_server_raw, INVALID_HANDLE_VALUE);
        let bridge_server = unsafe { OwnedHandle::from_raw_handle(bridge_server_raw as _) };
        let bridge_client_raw = unsafe {
            CreateFileW(
                bridge_pipe_name.as_ptr(),
                GENERIC_READ,
                0,
                &sa,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(bridge_client_raw, INVALID_HANDLE_VALUE);
        let bridge_client = unsafe { OwnedHandle::from_raw_handle(bridge_client_raw as _) };
        let mut bridge_writer = std::fs::File::from(bridge_server);

        let bridge_wrapped = ssh::wrap_powershell_script(&windows_bridge_script(false));
        let bridge_encoded = bridge_wrapped.split_whitespace().last().unwrap();
        let mut bridge_child = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-NoLogo",
                "-OutputFormat",
                "Text",
                "-ExecutionPolicy",
                "Bypass",
                "-EncodedCommand",
                bridge_encoded,
            ])
            .env("USERPROFILE", &root)
            .env("HOME", &root)
            .stdin(Stdio::from(bridge_client))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let mut bridge_stdout = BufReader::new(bridge_child.stdout.take().unwrap());
        let mut ready_line = String::new();
        bridge_stdout.read_line(&mut ready_line).unwrap();
        assert_eq!(ready_line.trim(), "ready_bridge");
        bridge_writer.write_all(b"ping_payload\n").unwrap();
        bridge_writer.flush().unwrap();
        let mut relayed_line = String::new();
        bridge_stdout.read_line(&mut relayed_line).unwrap();
        assert_eq!(relayed_line.trim(), "relayed:ping_payload");
        let bridge_status = wait_with_deadline(&mut bridge_child, Duration::from_secs(10))
            .expect("bridge relay hung after child exited");
        drop(bridge_writer);
        let _ = std::fs::remove_dir_all(&root);
        assert!(bridge_status.success(), "overlapped bridge relay failed");
    }

    #[test]
    fn install_scripts_verify_before_replacing() {
        for source in [InstallSource::WslPath, InstallSource::Stdin] {
            let script = install_script("0123456789abcdef", false, source);
            let verify = script.find("fingerprint_mismatch").unwrap();
            let replace = script.find("mv -f").unwrap();
            assert!(verify < replace);
            assert!(script.contains("expected=\"0123456789abcdef\""));
        }
        assert!(install_script("x", false, InstallSource::Stdin).contains("printf 'upload\\n'"));
    }

    #[test]
    fn install_scripts_report_why_a_daemon_cannot_run() {
        let script = install_script("0123456789abcdef", false, InstallSource::Stdin);
        // A binary that cannot execute — an old glibc host, say — must surface
        // the loader's message rather than being reported as a mismatch.
        let cannot_run = script.find("daemon_failed_to_run").unwrap();
        let mismatch = script.find("fingerprint_mismatch").unwrap();
        assert!(cannot_run < mismatch);
        assert!(script.contains("2>\"$err\""));
        assert!(script.contains("trap 'rm -f \"$tmp\" \"$err\"' EXIT"));
    }

    #[test]
    fn install_markers_are_explained_in_errors() {
        assert_eq!(
            explain_install_stderr(
                "daemon_failed_to_run\t/tmp/x: /lib/libc.so.6: version `GLIBC_2.38' not found\n"
            ),
            "the uploaded daemon could not run: /tmp/x: /lib/libc.so.6: version `GLIBC_2.38' not found\n"
        );
        assert_eq!(
            explain_install_stderr("fingerprint_mismatch\texpected abc, got no output\n"),
            "the uploaded daemon did not match this build: expected abc, got no output\n"
        );
        assert_eq!(
            explain_install_stderr("Permission denied\n"),
            "Permission denied\n"
        );
        assert_eq!(
            explain_install_stderr("profile warningdaemon_failed_to_run\tbad dll\n"),
            "profile warning\nthe uploaded daemon could not run: bad dll\n"
        );
    }

    #[test]
    fn host_daemon_candidates_prefer_newer_binary_over_stale_debug_daemon() {
        let dir = std::env::temp_dir().join(format!(
            "waku-daemon-candidates-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = RemoteTarget::new(RemoteOs::Windows, RemoteArch::X86_64);
        let debug_bin = dir.join("narel-debug-daemon.exe");
        let standard_bin = dir.join("narel-daemon.exe");
        std::fs::write(&debug_bin, b"stale-debug").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(&standard_bin, b"fresh-standard").unwrap();

        let mut candidates = Vec::new();
        push_host_daemon_candidates(&mut candidates, &dir, &dir.join("narel-debug.exe"), target);
        assert_eq!(candidates, vec![standard_bin.clone(), debug_bin.clone()]);

        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(&debug_bin, b"fresh-debug").unwrap();
        candidates.clear();
        push_host_daemon_candidates(
            &mut candidates,
            &dir,
            &dir.join("remote_connect.exe"),
            target,
        );
        assert_eq!(candidates, vec![debug_bin, standard_bin]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_fingerprint_hashes_empty_small_and_multichunk_files() {
        let dir =
            std::env::temp_dir().join(format!("waku-fingerprint-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = dir.join("empty.bin");
        let small = dir.join("small.bin");
        let large = dir.join("large.bin");
        std::fs::write(&empty, b"").unwrap();
        std::fs::write(&small, b"waku-daemon-payload").unwrap();
        // Exceeds the 64 KiB read buffer in `file_fingerprint` to exercise multi-chunk hashing.
        let large_bytes: Vec<u8> = (0..(150 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&large, &large_bytes).unwrap();

        let empty_expected = Fingerprint::default().finish();
        assert_eq!(file_fingerprint(&empty).unwrap(), empty_expected);

        let mut small_fp = Fingerprint::default();
        small_fp.update(b"waku-daemon-payload");
        assert_eq!(file_fingerprint(&small).unwrap(), small_fp.finish());

        let mut large_fp = Fingerprint::default();
        large_fp.update(&large_bytes);
        assert_eq!(file_fingerprint(&large).unwrap(), large_fp.finish());
        assert!(file_fingerprint(&dir.join("missing.bin")).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_helpers_short_circuit_tab_errors_and_deduplicate_stderr() {
        assert!(has_tab_line(b"FreeBSD\tamd64\n"));
        assert!(parse_target_probe(b"FreeBSD\tamd64\n").is_err());
        assert!(!has_tab_line(b"Welcome banner\n"));

        let conn = Connection {
            id: "test-ssh".into(),
            name: "host".into(),
            kind: super::super::connection::ConnectionKind::Ssh {
                target: super::super::connection::SshTarget::Direct {
                    hostname: "example.invalid".into(),
                    port: None,
                    user: Some("alice".into()),
                    identity_file: None,
                    auth_method: super::super::connection::SshAuthMethod::Agent,
                    proxy_jump: None,
                },
            },
        };
        let combined = combine_probe_details(
            &conn,
            Some("invalid platform probe response \"\"".into()),
            [
                b"first probe error\n".as_slice(),
                b"   \n".as_slice(),
                b"first probe error\n".as_slice(),
                b"second fallback error\n".as_slice(),
            ],
        );
        assert_eq!(
            combined,
            "invalid platform probe response \"\"\nfirst probe error\nsecond fallback error"
        );
    }
}
