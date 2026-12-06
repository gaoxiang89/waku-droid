//! Pure shell-integration scripts and launch plans for OSC 133 marks.
//!
//! Kept in `waku-protocol` without filesystem I/O so both `waku-core` (daemon
//! terminals) and `waku-client` / desktop (local fallback terminals) share one
//! source of truth.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellIntegrationKind {
    Zsh,
    Bash,
    PowerShell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellLaunchPlan {
    pub args: Vec<String>,
    pub set_env: Vec<(String, String)>,
    pub remove_env: Vec<String>,
}

pub const ZSH_ENV: &str = r#"if [[ -n "${WAKU_ORIG_ZDOTDIR_SET:-}" ]]; then
  export ZDOTDIR="$WAKU_ORIG_ZDOTDIR"
else
  unset ZDOTDIR
fi
unset WAKU_ORIG_ZDOTDIR WAKU_ORIG_ZDOTDIR_SET

if [[ -r "${ZDOTDIR:-$HOME}/.zshenv" ]]; then
  builtin source -- "${ZDOTDIR:-$HOME}/.zshenv"
fi

if [[ -o interactive && -n "${WAKU_ZSH_SHIM_DIR:-}" ]]; then
  if [[ -n "${ZDOTDIR+x}" ]]; then
    WAKU_USER_ZDOTDIR="$ZDOTDIR"
    WAKU_USER_ZDOTDIR_SET=1
  else
    unset WAKU_USER_ZDOTDIR WAKU_USER_ZDOTDIR_SET
  fi
  ZDOTDIR="$WAKU_ZSH_SHIM_DIR"
else
  unset WAKU_ZSH_SHIM_DIR
fi
"#;

pub const ZSH_PROFILE: &str = r#"if [[ -n "${WAKU_USER_ZDOTDIR_SET:-}" ]]; then
  ZDOTDIR="$WAKU_USER_ZDOTDIR"
else
  unset ZDOTDIR
fi

if [[ -r "${ZDOTDIR:-$HOME}/.zprofile" ]]; then
  builtin source -- "${ZDOTDIR:-$HOME}/.zprofile"
fi

if [[ -n "${WAKU_ZSH_SHIM_DIR:-}" ]]; then
  if [[ -n "${ZDOTDIR+x}" ]]; then
    WAKU_USER_ZDOTDIR="$ZDOTDIR"
    WAKU_USER_ZDOTDIR_SET=1
  else
    unset WAKU_USER_ZDOTDIR WAKU_USER_ZDOTDIR_SET
  fi
  ZDOTDIR="$WAKU_ZSH_SHIM_DIR"
fi
"#;

pub const ZSH_RC: &str = r#"if [[ -n "${WAKU_USER_ZDOTDIR_SET:-}" ]]; then
  ZDOTDIR="$WAKU_USER_ZDOTDIR"
else
  unset ZDOTDIR
fi
unset WAKU_USER_ZDOTDIR WAKU_USER_ZDOTDIR_SET WAKU_ZSH_SHIM_DIR

if [[ -r "${ZDOTDIR:-$HOME}/.zshrc" ]]; then
  builtin source -- "${ZDOTDIR:-$HOME}/.zshrc"
fi

if [[ -o interactive ]]; then
  typeset -gi _waku_cmd_executed=0

  _waku_precmd() {
    local _waku_status=$?
    if (( _waku_cmd_executed )); then
      builtin printf '\e]133;D;%d\a' "$_waku_status"
      _waku_cmd_executed=0
    fi
    builtin printf '\e]133;A\a'
    return "$_waku_status"
  }

  _waku_preexec() {
    _waku_cmd_executed=1
    builtin printf '\e]133;C\a'
  }

  typeset -ga precmd_functions preexec_functions
  if (( ! ${precmd_functions[(Ie)_waku_precmd]} )); then
    precmd_functions=(_waku_precmd "${precmd_functions[@]}")
  fi
  if (( ! ${preexec_functions[(Ie)_waku_preexec]} )); then
    preexec_functions+=(_waku_preexec)
  fi
fi
"#;

pub const ZSH_LOGIN: &str = r#"if [[ -n "${WAKU_ZSH_SHIM_DIR:-}" ]]; then
  if [[ -n "${WAKU_USER_ZDOTDIR_SET:-}" ]]; then
    ZDOTDIR="$WAKU_USER_ZDOTDIR"
  else
    unset ZDOTDIR
  fi
  unset WAKU_USER_ZDOTDIR WAKU_USER_ZDOTDIR_SET WAKU_ZSH_SHIM_DIR
  if [[ -r "${ZDOTDIR:-$HOME}/.zlogin" ]]; then
    builtin source -- "${ZDOTDIR:-$HOME}/.zlogin"
  fi
fi
"#;

pub const BASH_RC: &str = r#"if [[ -n "${WAKU_BASH_LOGIN:-}" ]]; then
  unset WAKU_BASH_LOGIN
  [[ -r /etc/profile ]] && builtin source /etc/profile
  if [[ -r ~/.bash_profile ]]; then
    builtin source ~/.bash_profile
  elif [[ -r ~/.bash_login ]]; then
    builtin source ~/.bash_login
  elif [[ -r ~/.profile ]]; then
    builtin source ~/.profile
  fi
else
  [[ -r /etc/bash.bashrc ]] && builtin source /etc/bash.bashrc
  [[ -r ~/.bashrc ]] && builtin source ~/.bashrc
fi

if [[ $- == *i* && -z "${__waku_bash_integrated:-}" ]]; then
  __waku_bash_integrated=1

  __waku_prompt_cmd() {
    local status=$?
    __waku_armed=""
    builtin printf '\e]133;D;%d\a\e]133;A\a' "$status"
    return "$status"
  }

  if (( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4) )); then
    PS0="${PS0:-}"$'\e]133;C\a'
    if [[ "$(builtin declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
      PROMPT_COMMAND=(__waku_prompt_cmd "${PROMPT_COMMAND[@]}")
    else
      PROMPT_COMMAND="__waku_prompt_cmd${PROMPT_COMMAND:+;${PROMPT_COMMAND#;}}"
    fi
  else
    __waku_prompt_end() {
      local status=$?
      __waku_armed=1
      return "$status"
    }
    if [[ -z "$(trap -p DEBUG)" ]]; then
      __waku_debug_trap() {
        if [[ -n "${__waku_armed:-}" ]]; then
          __waku_armed=""
          builtin printf '\e]133;C\a'
        fi
      }
      trap '__waku_debug_trap' DEBUG
    fi
    PROMPT_COMMAND="__waku_prompt_cmd${PROMPT_COMMAND:+;${PROMPT_COMMAND#;}};__waku_prompt_end"
  fi
fi
"#;

pub const POWERSHELL_INIT: &str = r#"$Global:__WakuOrigPrompt = $Function:Global:prompt
$Global:__WakuLastHistoryId = -1
$__wakuHist = Microsoft.PowerShell.Core\Get-History -Count 1
if ($null -ne $__wakuHist) { $Global:__WakuLastHistoryId = $__wakuHist.Id }
Remove-Variable __wakuHist -ErrorAction SilentlyContinue
function Global:prompt {
  $__wakuOk = $?
  $__wakuCode = $global:LASTEXITCODE
  $__wakuSeq = ""
  $__wakuHist = Microsoft.PowerShell.Core\Get-History -Count 1
  if ($null -ne $__wakuHist -and $__wakuHist.Id -ne $Global:__WakuLastHistoryId) {
    $Global:__WakuLastHistoryId = $__wakuHist.Id
    $__wakuExit = if (-not $__wakuOk) { if ($__wakuCode) { $__wakuCode } else { 1 } } else { 0 }
    $__wakuSeq = "$([char]27)]133;D;$__wakuExit$([char]7)"
  }
  $__wakuPrompt = if ($null -ne $Global:__WakuOrigPrompt) { & $Global:__WakuOrigPrompt } else { "PS $($executionContext.SessionState.Path.CurrentLocation)$('>' * ($nestedPromptLevel + 1)) " }
  $global:LASTEXITCODE = $__wakuCode
  return "$__wakuSeq$([char]27)]133;A$([char]7)$__wakuPrompt"
}
if (Microsoft.PowerShell.Management\Test-Path Function:\PSConsoleHostReadLine) {
  $Global:__WakuOrigReadLine = $Function:Global:PSConsoleHostReadLine
  function Global:PSConsoleHostReadLine {
    $__wakuLine = & $Global:__WakuOrigReadLine
    if (-not [string]::IsNullOrWhiteSpace($__wakuLine)) {
      [Console]::Write("$([char]27)]133;C$([char]7)")
    }
    return $__wakuLine
  }
}"#;

pub fn classify_shell(shell: &Path) -> Option<ShellIntegrationKind> {
    // Classify both separator styles so a Windows path resolves on Unix too,
    // where `Path` treats `\` as an ordinary character.
    let raw = shell.to_str()?;
    let name = raw
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()?;
    let stem = Path::new(name).file_stem()?.to_str()?;
    if stem.eq_ignore_ascii_case("zsh") {
        Some(ShellIntegrationKind::Zsh)
    } else if stem.eq_ignore_ascii_case("bash") {
        Some(ShellIntegrationKind::Bash)
    } else if stem.eq_ignore_ascii_case("pwsh") || stem.eq_ignore_ascii_case("powershell") {
        Some(ShellIntegrationKind::PowerShell)
    } else {
        None
    }
}

pub fn build_launch_plan(
    shell: &Path,
    default_args: Vec<String>,
    login: bool,
    shim_dir: Option<&Path>,
    existing_zdotdir: Option<&str>,
) -> ShellLaunchPlan {
    match classify_shell(shell) {
        Some(ShellIntegrationKind::Zsh) => {
            let Some(shim_dir) = shim_dir else {
                return ShellLaunchPlan {
                    args: default_args,
                    set_env: Vec::new(),
                    remove_env: Vec::new(),
                };
            };
            let shim_str = shim_dir.to_string_lossy().into_owned();
            let mut set_env = vec![
                ("ZDOTDIR".to_owned(), shim_str.clone()),
                ("WAKU_ZSH_SHIM_DIR".to_owned(), shim_str),
            ];
            let mut remove_env = Vec::new();
            if let Some(orig) = existing_zdotdir {
                set_env.push(("WAKU_ORIG_ZDOTDIR".to_owned(), orig.to_owned()));
                set_env.push(("WAKU_ORIG_ZDOTDIR_SET".to_owned(), "1".to_owned()));
            } else {
                remove_env.push("WAKU_ORIG_ZDOTDIR".to_owned());
                remove_env.push("WAKU_ORIG_ZDOTDIR_SET".to_owned());
            }
            ShellLaunchPlan {
                args: default_args,
                set_env,
                remove_env,
            }
        }
        Some(ShellIntegrationKind::Bash) => {
            let Some(shim_dir) = shim_dir else {
                return ShellLaunchPlan {
                    args: default_args,
                    set_env: Vec::new(),
                    remove_env: Vec::new(),
                };
            };
            let rcfile = shim_dir.join("bashrc").to_string_lossy().into_owned();
            let mut set_env = Vec::new();
            let mut remove_env = Vec::new();
            if login {
                set_env.push(("WAKU_BASH_LOGIN".to_owned(), "1".to_owned()));
            } else {
                remove_env.push("WAKU_BASH_LOGIN".to_owned());
            }
            ShellLaunchPlan {
                args: vec!["--rcfile".to_owned(), rcfile],
                set_env,
                remove_env,
            }
        }
        Some(ShellIntegrationKind::PowerShell) => {
            let mut args = Vec::with_capacity(5);
            if login {
                args.push("-Login".to_owned());
            }
            args.push("-NoLogo".to_owned());
            args.push("-NoExit".to_owned());
            args.push("-Command".to_owned());
            args.push(POWERSHELL_INIT.to_owned());
            ShellLaunchPlan {
                args,
                set_env: Vec::new(),
                remove_env: Vec::new(),
            }
        }
        None => ShellLaunchPlan {
            args: default_args,
            set_env: Vec::new(),
            remove_env: Vec::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_supported_shells_and_skips_others() {
        assert_eq!(
            classify_shell(Path::new("/bin/zsh")),
            Some(ShellIntegrationKind::Zsh)
        );
        assert_eq!(
            classify_shell(Path::new("/usr/bin/bash")),
            Some(ShellIntegrationKind::Bash)
        );
        assert_eq!(
            classify_shell(Path::new(r"C:\Program Files\PowerShell\7\pwsh.exe")),
            Some(ShellIntegrationKind::PowerShell)
        );
        assert_eq!(
            classify_shell(Path::new(
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
            )),
            Some(ShellIntegrationKind::PowerShell)
        );
        assert_eq!(classify_shell(Path::new("/opt/homebrew/bin/fish")), None);
        assert_eq!(classify_shell(Path::new("/bin/sh")), None);
        assert_eq!(
            classify_shell(Path::new(r"C:\Windows\System32\cmd.exe")),
            None
        );
    }

    #[test]
    fn builds_zsh_launch_plan_preserving_or_clearing_zdotdir() {
        let shim = Path::new("/tmp/narel/shell-integration/zsh");

        let with_orig = build_launch_plan(
            Path::new("/bin/zsh"),
            vec!["-l".to_owned()],
            true,
            Some(shim),
            Some("/home/ada/.config/zsh"),
        );
        assert_eq!(with_orig.args, vec!["-l".to_owned()]);
        assert_eq!(
            with_orig.set_env,
            vec![
                ("ZDOTDIR".to_owned(), shim.to_string_lossy().into_owned()),
                (
                    "WAKU_ZSH_SHIM_DIR".to_owned(),
                    shim.to_string_lossy().into_owned()
                ),
                (
                    "WAKU_ORIG_ZDOTDIR".to_owned(),
                    "/home/ada/.config/zsh".to_owned()
                ),
                ("WAKU_ORIG_ZDOTDIR_SET".to_owned(), "1".to_owned()),
            ]
        );
        assert!(with_orig.remove_env.is_empty());

        let without_orig = build_launch_plan(
            Path::new("/bin/zsh"),
            vec!["-l".to_owned()],
            true,
            Some(shim),
            None,
        );
        assert_eq!(
            without_orig.set_env,
            vec![
                ("ZDOTDIR".to_owned(), shim.to_string_lossy().into_owned()),
                (
                    "WAKU_ZSH_SHIM_DIR".to_owned(),
                    shim.to_string_lossy().into_owned()
                ),
            ]
        );
        assert_eq!(
            without_orig.remove_env,
            vec![
                "WAKU_ORIG_ZDOTDIR".to_owned(),
                "WAKU_ORIG_ZDOTDIR_SET".to_owned()
            ]
        );

        let fallback = build_launch_plan(
            Path::new("/bin/zsh"),
            vec!["-l".to_owned()],
            true,
            None,
            Some("/home/ada/.config/zsh"),
        );
        assert_eq!(fallback.args, vec!["-l".to_owned()]);
        assert!(fallback.set_env.is_empty());
        assert!(fallback.remove_env.is_empty());
    }

    #[test]
    fn builds_bash_launch_plan_for_login_and_non_login() {
        let shim = Path::new("/tmp/narel/shell-integration/bash");
        let expected_rc = shim.join("bashrc").to_string_lossy().into_owned();

        let login_plan = build_launch_plan(
            Path::new("/bin/bash"),
            vec!["-l".to_owned()],
            true,
            Some(shim),
            None,
        );
        assert_eq!(login_plan.args, vec!["--rcfile".to_owned(), expected_rc]);
        assert_eq!(
            login_plan.set_env,
            vec![("WAKU_BASH_LOGIN".to_owned(), "1".to_owned())]
        );
        assert!(login_plan.remove_env.is_empty());

        let non_login_plan =
            build_launch_plan(Path::new("/bin/bash"), Vec::new(), false, Some(shim), None);
        assert_eq!(
            non_login_plan.args,
            vec![
                "--rcfile".to_owned(),
                shim.join("bashrc").to_string_lossy().into_owned()
            ]
        );
        assert!(non_login_plan.set_env.is_empty());
        assert_eq!(
            non_login_plan.remove_env,
            vec!["WAKU_BASH_LOGIN".to_owned()]
        );
    }

    #[test]
    fn builds_powershell_launch_plan_for_windows_and_unix() {
        let windows_plan = build_launch_plan(
            Path::new(r"C:\Program Files\PowerShell\7\pwsh.exe"),
            vec!["-NoLogo".to_owned()],
            false,
            None,
            None,
        );
        assert_eq!(
            windows_plan.args,
            vec![
                "-NoLogo".to_owned(),
                "-NoExit".to_owned(),
                "-Command".to_owned(),
                POWERSHELL_INIT.to_owned(),
            ]
        );
        assert!(windows_plan.set_env.is_empty());
        assert!(windows_plan.remove_env.is_empty());

        let unix_plan = build_launch_plan(
            Path::new("/usr/local/bin/pwsh"),
            vec!["-l".to_owned()],
            true,
            None,
            None,
        );
        assert_eq!(
            unix_plan.args,
            vec![
                "-Login".to_owned(),
                "-NoLogo".to_owned(),
                "-NoExit".to_owned(),
                "-Command".to_owned(),
                POWERSHELL_INIT.to_owned(),
            ]
        );
    }

    #[test]
    fn preserves_defaults_for_unclassified_shells() {
        let plan = build_launch_plan(
            Path::new("/opt/homebrew/bin/fish"),
            vec!["-l".to_owned()],
            true,
            None,
            None,
        );
        assert_eq!(plan.args, vec!["-l".to_owned()]);
        assert!(plan.set_env.is_empty());
        assert!(plan.remove_env.is_empty());
    }
}
