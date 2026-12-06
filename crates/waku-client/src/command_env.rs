//! Client-host shell selection for the desktop's local terminal surface.

use std::collections::HashSet;
use std::ffi::OsString;

#[cfg(unix)]
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::ffi::CStr;
#[cfg(unix)]
use std::mem::MaybeUninit;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

pub fn executable_search_path() -> Option<OsString> {
    let mut directories = std::env::var_os("PATH")
        .as_deref()
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    if let Some(home) = dirs::home_dir() {
        directories.extend(user_tool_directories(&home));
    }
    directories.extend(system_tool_directories());
    let mut seen = HashSet::new();
    directories.retain(|directory| seen.insert(directory.clone()));
    std::env::join_paths(directories).ok()
}

/// Where per-user package managers put the provider CLIs, in case the
/// inherited `PATH` predates the install.
#[cfg(not(windows))]
fn user_tool_directories(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".local/bin"),
        home.join(".bun/bin"),
        home.join(".cargo/bin"),
        home.join(".local/share/mise/shims"),
        home.join(".volta/bin"),
    ]
}

#[cfg(windows)]
fn user_tool_directories(home: &Path) -> Vec<PathBuf> {
    vec![
        // npm's global prefix, where a `claude.cmd` shim lands.
        home.join("AppData/Roaming/npm"),
        home.join(".bun/bin"),
        home.join(".cargo/bin"),
        home.join("scoop/shims"),
        home.join("AppData/Local/Microsoft/WindowsApps"),
    ]
}

#[cfg(not(windows))]
fn system_tool_directories() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
        PathBuf::from("/usr/sbin"),
        PathBuf::from("/sbin"),
    ]
}

#[cfg(windows)]
fn system_tool_directories() -> Vec<PathBuf> {
    windows_system_tool_directories(
        std::env::var_os("ProgramFiles").as_deref(),
        std::env::var_os("SystemRoot").as_deref(),
    )
}

#[cfg(windows)]
fn windows_system_tool_directories(
    program_files: Option<&std::ffi::OsStr>,
    system_root: Option<&std::ffi::OsStr>,
) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(program_files) = program_files.filter(|value| !value.is_empty()) {
        directories.push(PathBuf::from(program_files).join("nodejs"));
    }
    if let Some(system_root) = system_root.filter(|value| !value.is_empty()) {
        let system32 = PathBuf::from(system_root).join("System32");
        directories.push(system32.join("OpenSSH"));
        directories.push(system32.join("WindowsPowerShell/v1.0"));
        directories.push(system32);
    }
    directories
}

pub fn default_terminal_shell() -> PathBuf {
    #[cfg(unix)]
    let candidates = unix_terminal_shell_candidates(
        account_default_shell(),
        std::env::var_os("SHELL").as_deref(),
    );
    // `SHELL` is a POSIX convention. On Windows it is set only by ported
    // toolchains such as Git Bash, and usually to an MSYS path that Win32
    // cannot open, so the native shells are resolved instead.
    #[cfg(windows)]
    let candidates = windows_shell_candidates();

    candidates
        .into_iter()
        .find(|shell| shell.is_file())
        .unwrap_or_else(default_terminal_shell_fallback)
}

/// The account's login shell first, then `SHELL`.
///
/// `SHELL` describes whatever launched Waku — a desktop session, the dev
/// watcher, a terminal profile pinned to a different shell — and on macOS it
/// keeps the value the login session started with, so it goes stale the moment
/// someone runs `chsh`. The passwd entry is the shell the user actually chose,
/// which is what a terminal opened inside the app should be. `SHELL` still
/// wins over the platform fallback, so an explicitly exported one is honored
/// when the passwd entry is missing or points at something unusable.
#[cfg(unix)]
fn unix_terminal_shell_candidates(
    account_shell: Option<PathBuf>,
    shell_environment: Option<&OsStr>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    candidates.extend(account_shell);
    candidates.extend(
        shell_environment
            .filter(|shell| !shell.is_empty())
            .map(PathBuf::from),
    );
    #[cfg(target_os = "macos")]
    candidates.push(PathBuf::from("/bin/zsh"));
    #[cfg(target_os = "linux")]
    candidates.extend([PathBuf::from("/bin/bash"), PathBuf::from("/bin/sh")]);
    candidates
}

/// PowerShell 7 first, then the in-box Windows PowerShell, then whatever
/// `COMSPEC` names — the same order a Windows Terminal profile list uses.
#[cfg(windows)]
fn windows_shell_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let search_path = executable_search_path();
    let directories = search_path
        .as_deref()
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    for shell in ["pwsh.exe", "powershell.exe"] {
        candidates.extend(
            directories
                .iter()
                .map(|directory| directory.join(shell))
                .find(|candidate| candidate.is_file()),
        );
    }
    candidates.extend(
        std::env::var_os("COMSPEC")
            .filter(|comspec| !comspec.is_empty())
            .map(PathBuf::from),
    );
    candidates
}

#[cfg(not(windows))]
fn default_terminal_shell_fallback() -> PathBuf {
    PathBuf::from("/bin/sh")
}

#[cfg(windows)]
fn default_terminal_shell_fallback() -> PathBuf {
    PathBuf::from("cmd.exe")
}

/// The arguments that open `shell` the way the user's own terminal would.
///
/// A POSIX shell needs `-l` so the login files that set `PATH` are read.
/// Windows applies the environment before the process starts, so there is no
/// login mode to ask for — PowerShell's `-Login` exists on Unix hosts only,
/// and passing it here is an error. Suppressing its banner is the one thing
/// worth saying.
pub fn default_terminal_shell_args(shell: &Path) -> Vec<String> {
    #[cfg(not(windows))]
    {
        let _ = shell;
        vec!["-l".to_owned()]
    }
    #[cfg(windows)]
    {
        let is_powershell = shell
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| {
                stem.eq_ignore_ascii_case("pwsh") || stem.eq_ignore_ascii_case("powershell")
            });
        if is_powershell {
            vec!["-NoLogo".to_owned()]
        } else {
            Vec::new()
        }
    }
}

#[cfg(unix)]
static SHELL_SHIM_WRITE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(unix)]
fn materialize_shell_shim_dir(subdir: &str, files: &[(&str, &str)]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;

    let base = dirs::cache_dir().or_else(|| dirs::home_dir().map(|home| home.join(".cache")))?;
    let app_dir = if cfg!(debug_assertions) {
        "narel-dev"
    } else {
        "narel"
    };
    let dir = base.join(app_dir).join("shell-integration").join(subdir);
    std::fs::create_dir_all(&dir).ok()?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    for &(name, content) in files {
        let path = dir.join(name);
        if std::fs::read(&path).ok().as_deref() == Some(content.as_bytes()) {
            continue;
        }
        let seq = SHELL_SHIM_WRITE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.join(format!(".{name}.tmp.{}.{seq}", std::process::id()));
        if std::fs::write(&tmp, content.as_bytes()).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
    }
    Some(dir)
}

pub fn prepare_terminal_shell_integration(
    shell: &Path,
    default_args: Vec<String>,
    existing_zdotdir: Option<&str>,
) -> waku_protocol::shell_integration::ShellLaunchPlan {
    use waku_protocol::shell_integration::build_launch_plan;
    #[cfg(unix)]
    use waku_protocol::shell_integration::{
        BASH_RC, ShellIntegrationKind, ZSH_ENV, ZSH_LOGIN, ZSH_PROFILE, ZSH_RC, classify_shell,
    };

    #[cfg(unix)]
    let shim_dir = match classify_shell(shell) {
        Some(ShellIntegrationKind::Zsh) => materialize_shell_shim_dir(
            "zsh",
            &[
                (".zshenv", ZSH_ENV),
                (".zprofile", ZSH_PROFILE),
                (".zshrc", ZSH_RC),
                (".zlogin", ZSH_LOGIN),
            ],
        ),
        Some(ShellIntegrationKind::Bash) => {
            materialize_shell_shim_dir("bash", &[("bashrc", BASH_RC)])
        }
        Some(ShellIntegrationKind::PowerShell) | None => None,
    };
    #[cfg(not(unix))]
    let shim_dir: Option<PathBuf> = None;

    build_launch_plan(
        shell,
        default_args,
        cfg!(not(windows)),
        shim_dir.as_deref(),
        existing_zdotdir,
    )
}

#[cfg(unix)]
fn account_default_shell() -> Option<PathBuf> {
    let suggested_size = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut buffer_size = if suggested_size > 0 {
        suggested_size as usize
    } else {
        16 * 1024
    };
    loop {
        let mut passwd = MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        let mut buffer = vec![0_u8; buffer_size];
        let status = unsafe {
            libc::getpwuid_r(
                libc::geteuid(),
                passwd.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE && buffer_size < 1024 * 1024 {
            buffer_size *= 2;
            continue;
        }
        if status != 0 || result.is_null() {
            return None;
        }
        let shell = unsafe { (*result).pw_shell };
        if shell.is_null() {
            return None;
        }
        let bytes = unsafe { CStr::from_ptr(shell) }.to_bytes();
        return (!bytes.is_empty()).then(|| PathBuf::from(OsString::from_vec(bytes.to_vec())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_accounts_login_shell_outranks_an_inherited_shell_variable() {
        let candidates = unix_terminal_shell_candidates(
            Some(PathBuf::from("/opt/homebrew/bin/fish")),
            Some(OsStr::new("/bin/zsh")),
        );

        assert_eq!(candidates[0], PathBuf::from("/opt/homebrew/bin/fish"));
        assert_eq!(candidates[1], PathBuf::from("/bin/zsh"));
    }

    #[cfg(unix)]
    #[test]
    fn an_exported_shell_is_still_used_when_the_account_has_none() {
        let candidates = unix_terminal_shell_candidates(None, Some(OsStr::new("/bin/bash")));

        assert_eq!(candidates[0], PathBuf::from("/bin/bash"));
    }

    #[cfg(unix)]
    #[test]
    fn an_empty_shell_variable_is_ignored_and_a_platform_shell_remains() {
        let candidates = unix_terminal_shell_candidates(None, Some(OsStr::new("")));

        assert!(!candidates.is_empty());
        assert!(!candidates.contains(&PathBuf::new()));
    }

    #[test]
    fn executable_search_path_includes_system_tool_directories_without_duplicates() {
        let search_path = executable_search_path().expect("executable search path");
        let entries: Vec<PathBuf> = std::env::split_paths(&search_path).collect();
        let mut seen = HashSet::new();
        for entry in &entries {
            assert!(
                seen.insert(entry.clone()),
                "duplicate PATH entry: {entry:?}"
            );
        }
        for directory in system_tool_directories() {
            assert!(
                entries.contains(&directory),
                "missing system tool directory {directory:?} in {entries:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_system_tool_directories_place_openssh_before_system32() {
        use std::ffi::OsStr;

        let directories = windows_system_tool_directories(
            Some(OsStr::new(r"C:\Program Files")),
            Some(OsStr::new(r"C:\Windows")),
        );
        let openssh = PathBuf::from(r"C:\Windows\System32\OpenSSH");
        let system32 = PathBuf::from(r"C:\Windows\System32");
        let openssh_index = directories
            .iter()
            .position(|directory| directory == &openssh)
            .expect("OpenSSH directory missing");
        let system32_index = directories
            .iter()
            .position(|directory| directory == &system32)
            .expect("System32 directory missing");
        assert!(openssh_index < system32_index);

        if let Some(system_root) = std::env::var_os("SystemRoot").filter(|value| !value.is_empty())
        {
            let live_directories = system_tool_directories();
            let live_system32 = PathBuf::from(system_root).join("System32");
            let live_openssh = live_system32.join("OpenSSH");
            let live_openssh_index = live_directories
                .iter()
                .position(|directory| directory == &live_openssh)
                .expect("live OpenSSH directory missing");
            let live_system32_index = live_directories
                .iter()
                .position(|directory| directory == &live_system32)
                .expect("live System32 directory missing");
            assert!(live_openssh_index < live_system32_index);
        }
    }
}
