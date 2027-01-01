#![cfg(windows)]

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use uuid::Uuid;
use waku_client::{Command, DaemonExposureSettings, DaemonProcess, ResponsePayload};
use waku_protocol::bridge::BridgeState;

struct TestResident(BridgeState);

impl Drop for TestResident {
    fn drop(&mut self) {
        if waku_client::pid::is_alive(self.0.pid)
            && let Ok(client) =
                waku_client::DaemonClient::connect(&self.0.address, self.0.token.clone())
        {
            client.shutdown();
        }
    }
}

#[test]
fn new_runtime_directory_reattaches_to_the_resident_shell() {
    let root = std::env::temp_dir().join(format!("narel-upgrade-{}", Uuid::new_v4()));
    let state = root.join("resident-daemon.json");
    let settings = DaemonExposureSettings::default();
    let daemon = Path::new(env!("CARGO_BIN_EXE_narel-daemon"));
    let stage = |dir: &Path| {
        fs::create_dir_all(dir).unwrap();
        let executable = dir.join("narel-daemon.exe");
        fs::copy(daemon, &executable).unwrap();
        for file in ["conpty.dll", "OpenConsole.exe"] {
            let source = daemon.with_file_name(file);
            if source.is_file() {
                fs::copy(source, dir.join(file)).unwrap();
            }
        }
        executable
    };
    let connect =
        |exe: &Path| DaemonProcess::spawn_configured_at(exe, settings.clone(), &state).unwrap();
    let resident =
        || TestResident(serde_json::from_slice::<BridgeState>(&fs::read(&state).unwrap()).unwrap());
    let id = Uuid::new_v4();
    let old = connect(&stage(&root.join("daemon/previous")));
    let original = resident();
    let pid = original.0.pid;
    old.client()
        .request(
            id,
            id,
            Command::OpenTerminal {
                cwd: root.clone(),
                cols: 100,
                rows: 30,
                colors: None,
            },
        )
        .unwrap();
    let send = |host: &DaemonProcess, command: &str| {
        host.client()
            .request(
                id,
                id,
                Command::WriteTerminal {
                    data: format!("{command}\r").into_bytes(),
                },
            )
            .unwrap();
    };
    let shell_pid = |file: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(text) = fs::read_to_string(root.join(file))
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                return pid;
            }
            assert!(Instant::now() < deadline, "shell did not write {file}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };

    let cwd = root.to_string_lossy().replace('\'', "''");
    send(
        &old,
        &format!(
            "Set-Location -LiteralPath '{cwd}'; $PID | Set-Content before -Encoding ascii; Start-Sleep 1; $PID | Set-Content during -Encoding ascii"
        ),
    );
    let before = shell_pid("before");
    drop(old);
    let next = stage(&waku_protocol::identity::windows_daemon_dir(&root));
    let during = shell_pid("during");
    let new = connect(&next);
    let reopened = resident();
    assert_eq!(reopened.0.pid, pid);
    let ResponsePayload::TerminalOutput { snapshot } = new
        .client()
        .request(
            id,
            id,
            Command::AttachTerminal {
                after: None,
                colors: None,
            },
        )
        .unwrap()
    else {
        panic!("missing terminal snapshot")
    };
    assert!(!snapshot.exited);
    send(&new, "$PID | Set-Content after -Encoding ascii");
    let after = shell_pid("after");
    assert_eq!(before, during);
    assert_eq!(before, after);
    new.client()
        .request(id, id, Command::CloseTerminal)
        .unwrap();
    new.client().shutdown();
    let deadline = Instant::now() + Duration::from_secs(10);
    while waku_client::pid::is_alive(pid) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    fs::remove_dir_all(root).unwrap();
}
