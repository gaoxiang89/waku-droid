use super::*;
use crate::daemon::WakuBackend;
use crate::project_store::ProjectStore;
use base64::Engine as _;
use crossbeam_channel::{bounded, unbounded};
use serde_json::json;
use std::path::{Path, PathBuf};
use waku_client::DaemonClient;

fn read_server_message<S: io::Read + io::Write>(
    socket: &mut WebSocket<S>,
) -> anyhow::Result<ServerMessage> {
    loop {
        match socket.read()? {
            Message::Text(text) => return Ok(serde_json::from_str(text.as_ref())?),
            Message::Ping(_) | Message::Pong(_) => {}
            Message::Close(_) => anyhow::bail!("daemon closed the connection"),
            other => anyhow::bail!("unexpected daemon message: {other:?}"),
        }
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("waku-{label}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn test_backend(root: &Path) -> WakuBackend {
    WakuBackend::new(ProjectStore::new(root.join("projects.json"))).unwrap()
}

struct ProjectsBackend;

impl Backend for ProjectsBackend {
    fn handle(&self, request: Request, _events: EventSink) -> anyhow::Result<ResponsePayload> {
        match request.command {
            Command::LoadProjects => Ok(ResponsePayload::Projects {
                projects: Vec::new(),
            }),
            Command::SaveProjects { .. } => Ok(ResponsePayload::Ack),
            _ => Ok(ResponsePayload::Ack),
        }
    }
}

#[test]
fn daemon_tokens_require_an_exact_match() {
    assert!(token_matches("secret", "secret"));
    assert!(!token_matches("secret", "secre"));
    assert!(!token_matches("secret", "secret "));
}

#[test]
fn catalog_preserves_save_order_and_notifies_peers_only_on_change() {
    let root = temp_dir("catalog-sync");
    let backend = test_backend(&root);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let stop = shutdown.clone();
    let server = std::thread::spawn(move || {
        serve(
            listener,
            "secret".into(),
            Arc::new(backend),
            stop,
            ServerOptions::default(),
        )
        .unwrap()
    });
    let first = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
    let second = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
    let first_changes = first.subscribe_projects_changed();
    let second_changes = second.subscribe_projects_changed();

    let mut project = waku_protocol::model::Project::from_path(root.clone());
    let save = |project: &waku_protocol::model::Project| Command::SaveProjects {
        projects: vec![project.clone()],
    };
    first
        .notify(Uuid::nil(), Uuid::nil(), save(&project))
        .unwrap();
    project.name = "renamed".into();
    first
        .notify(Uuid::nil(), Uuid::nil(), save(&project))
        .unwrap();
    first
        .request(Uuid::nil(), Uuid::nil(), save(&project))
        .unwrap();

    // The response is queued after all three saves, so any duplicate
    // revision would also be in the peer's queue when this returns.
    let reply = second
        .request(Uuid::nil(), Uuid::nil(), Command::LoadProjects)
        .unwrap();
    assert!(matches!(reply, ResponsePayload::Projects { projects } if projects == [project]));
    assert_eq!(second_changes.try_recv().unwrap(), 1);
    assert_eq!(second_changes.try_recv().unwrap(), 2);
    assert!(second_changes.try_recv().is_err());
    assert!(first_changes.try_recv().is_err());

    first.shutdown();
    second.disconnect();
    shutdown.store(true, Ordering::Release);
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn open_workspace_broadcast_reaches_desktop() {
    let hub = Arc::new(Hub::default());
    let (outgoing, messages) = unbounded();
    let (desktop, _) = Subscriber::with_identity(outgoing, ClientKind::Desktop, Some(4242));
    let desktop_id = hub.subscribe(&[], desktop);
    let (cli_out, _cli_messages) = unbounded();
    let (cli, _) = Subscriber::with_identity(cli_out, ClientKind::Cli, None);
    let cli_id = hub.subscribe(&[], cli);

    let (delivered, pid) =
        hub.broadcast_open_workspace(cli_id, Some("/tmp/remote".into()), Some("ssh:build".into()));
    assert!(delivered);
    assert_eq!(pid, Some(4242));
    let ServerMessage::OpenWorkspace { path, host } = messages.recv().unwrap() else {
        panic!("expected open workspace message");
    };
    assert_eq!(path.as_deref(), Some("/tmp/remote"));
    assert_eq!(host.as_deref(), Some("ssh:build"));
    hub.unsubscribe(desktop_id);
    hub.unsubscribe(cli_id);
}

#[test]
fn an_unparseable_request_is_answered_instead_of_dropped() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let stop = shutdown.clone();
    let server = std::thread::spawn(move || {
        serve(
            listener,
            "secret".into(),
            Arc::new(ProjectsBackend),
            stop,
            ServerOptions::default(),
        )
        .unwrap()
    });

    let mut socket = tungstenite::connect(format!("ws://{address}/v1"))
        .unwrap()
        .0;
    let hello = ClientMessage::Hello {
        protocol_version: PROTOCOL_VERSION,
        token: "secret".into(),
        client_id: Uuid::new_v4(),
        resume_from: Vec::new(),
        client_kind: ClientKind::Desktop,
        client_pid: None,
    };
    write_json(&mut socket, &hello).unwrap();
    let _ = read_server_message(&mut socket).unwrap();
    let request_id = Uuid::new_v4();
    socket
        .send(Message::Text(
            serde_json::to_string(&json!({
                "type": "request",
                "requestId": request_id,
                "sessionId": Uuid::nil(),
                "runtimeId": Uuid::nil(),
                "command": { "type": "removedAgentCommand" }
            }))
            .unwrap()
            .into(),
        ))
        .unwrap();
    let reply = read_server_message(&mut socket).unwrap();
    assert!(matches!(
        reply,
        ServerMessage::Response {
            request_id: id,
            outcome: ResponseOutcome::Error { .. }
        } if id == request_id
    ));
    let _ = socket.close(None);
    shutdown.store(true, Ordering::Release);
    server.join().unwrap();
}

#[test]
fn idle_exit_ignores_idle_terminals_and_unlinks_owned_state_file() {
    struct IdleBackend;
    impl Backend for IdleBackend {
        fn handle(&self, _request: Request, _events: EventSink) -> anyhow::Result<ResponsePayload> {
            Ok(ResponsePayload::Ack)
        }
    }
    let dir = temp_dir("idle-exit");
    let state_file = dir.join("resident-daemon.json");
    let state = waku_protocol::bridge::BridgeState {
        address: "127.0.0.1:1".into(),
        token: "secret".into(),
        pid: std::process::id(),
        protocol_version: waku_protocol::PROTOCOL_VERSION,
        fingerprint: "fp".into(),
        allowed_origins: None,
    };
    std::fs::write(&state_file, serde_json::to_vec(&state).unwrap()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    serve(
        listener,
        "secret".into(),
        Arc::new(IdleBackend),
        shutdown,
        ServerOptions {
            idle_exit: Some(Duration::from_millis(150)),
            state_file: Some(state_file.clone()),
            ..ServerOptions::default()
        },
    )
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!state_file.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn idle_exit_postpones_for_busy_terminals_until_cap() {
    let busy = Arc::new(AtomicBool::new(true));
    let backend_busy = busy.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let stop = shutdown.clone();
    let started = Instant::now();
    let server = std::thread::spawn(move || {
        struct Wrapper(Arc<AtomicBool>);
        impl Backend for Wrapper {
            fn handle(
                &self,
                _request: Request,
                _events: EventSink,
            ) -> anyhow::Result<ResponsePayload> {
                Ok(ResponsePayload::Ack)
            }
            fn has_busy_terminals(&self) -> bool {
                self.0.load(Ordering::Acquire)
            }
        }
        serve(
            listener,
            "secret".into(),
            Arc::new(Wrapper(backend_busy)),
            stop,
            ServerOptions {
                idle_exit: Some(Duration::from_millis(100)),
                unattended_terminal_cap: Some(Duration::from_millis(600)),
                ..ServerOptions::default()
            },
        )
        .unwrap()
    });
    // The busy terminal holds the daemon past the base idle window until the
    // unattended cap expires.
    std::thread::sleep(Duration::from_millis(300));
    assert!(!server.is_finished());
    busy.store(false, Ordering::Release);
    server.join().unwrap();
    assert!(started.elapsed() >= Duration::from_millis(300));
}

#[test]
fn replay_cursor_from_an_old_daemon_epoch_does_not_hide_new_events() {
    let hub = Arc::new(Hub::default());
    let session_id = Uuid::new_v4();
    let runtime_id = Uuid::new_v4();
    hub.begin_runtime(session_id, runtime_id);
    hub.event_sink(session_id, runtime_id)
        .send(WireEvent::new("new-daemon", serde_json::Value::Null))
        .unwrap();

    let (outgoing, events) = unbounded();
    hub.subscribe(
        &[ReplayCursor {
            session_id,
            runtime_id,
            epoch: Uuid::nil(),
            sequence: u64::MAX,
        }],
        Subscriber::new(outgoing).0,
    );

    let ServerMessage::Event(event) = events.recv().unwrap() else {
        panic!("expected the new daemon event to replay");
    };
    assert_eq!(event.epoch, hub.epoch);
    assert_eq!(event.sequence, 1);
}

#[test]
fn subscriber_that_cannot_keep_up_is_kicked_and_removed() {
    let hub = Arc::new(Hub::default());
    let session_id = Uuid::new_v4();
    let runtime_id = Uuid::new_v4();
    let (outgoing, events) = bounded(1);
    let (subscriber, kicked) = Subscriber::new(outgoing);
    hub.subscribe(&[], subscriber);
    hub.begin_runtime(session_id, runtime_id);
    let sink = hub.event_sink(session_id, runtime_id);

    sink.send(WireEvent::new("one", serde_json::Value::Null))
        .unwrap();
    sink.send(WireEvent::new("two", serde_json::Value::Null))
        .unwrap();
    assert!(kicked.try_recv().is_ok());

    assert!(matches!(
        events.try_recv(),
        Ok(ServerMessage::Event(event)) if event.event.kind == "one"
    ));
    assert!(events.try_recv().is_err());
    sink.send(WireEvent::new("three", serde_json::Value::Null))
        .unwrap();
    assert!(events.try_recv().is_err());
}

#[test]
fn congested_terminal_reports_dropped_tail_before_exit() {
    let hub = Arc::new(Hub::default());
    let id = Uuid::new_v4();
    let (outgoing, events) = bounded(MAX_QUEUED_MESSAGES_PER_SUBSCRIBER);
    for _ in 0..MAX_QUEUED_MESSAGES_PER_SUBSCRIBER / 2 {
        outgoing
            .send(ServerMessage::ProjectsChanged { revision: 1 })
            .unwrap();
    }
    let (subscriber, kicked) = Subscriber::new(outgoing);
    let subscriber_id = hub.subscribe(&[], subscriber);
    hub.begin_runtime(id, id);
    let sink = hub.event_sink(id, id);
    for offset in 1..=100 {
        sink.send_ephemeral(WireEvent::new(
            "terminalOutput",
            json!({"data": "YQ==", "offset": offset}),
        ))
        .unwrap();
    }
    sink.send_ephemeral(WireEvent::new("terminalExited", serde_json::Value::Null))
        .unwrap();
    let mut messages = events
        .try_iter()
        .skip(MAX_QUEUED_MESSAGES_PER_SUBSCRIBER / 2);
    let mut marker = messages.next().unwrap();
    hub.resolve_terminal_gap(subscriber_id, &mut marker);
    assert!(
        matches!(&marker, ServerMessage::Event(e) if e.event.kind == "terminalOutput" && e.event.payload["data"] == "" && e.event.payload["offset"] == 100)
    );
    assert!(
        matches!(messages.next(), Some(ServerMessage::Event(e)) if e.event.kind == "terminalExited")
    );
    assert!(messages.next().is_none());
    assert!(kicked.try_recv().is_err());
}

#[test]
fn attach_re_registers_runtime_so_ephemeral_output_resumes() {
    let hub = Arc::new(Hub::default());
    let session_id = Uuid::new_v4();
    let runtime_id = session_id;
    let (outgoing, events) = unbounded();
    hub.subscribe(&[], Subscriber::new(outgoing).0);

    hub.begin_runtime(session_id, runtime_id);
    hub.end_runtime(session_id, Some(runtime_id));
    hub.event_sink(session_id, runtime_id)
        .send_ephemeral(WireEvent::new("terminalOutput", json!({"data": "lost"})))
        .unwrap();
    assert!(events.try_recv().is_err());

    hub.begin_runtime(session_id, runtime_id);
    hub.event_sink(session_id, runtime_id)
        .send_ephemeral(WireEvent::new("terminalOutput", json!({"data": "resumed"})))
        .unwrap();
    assert!(matches!(
        events.try_recv(),
        Ok(ServerMessage::Event(event)) if event.event.kind == "terminalOutput"
            && event.event.payload["data"] == "resumed"
    ));
}

#[cfg(unix)]
fn terminal_test_shell(script: &str) -> alacritty_terminal::tty::Shell {
    alacritty_terminal::tty::Shell::new("/bin/sh".into(), vec!["-c".into(), script.into()])
}

#[test]
fn remote_desktop_attaches_to_live_local_terminal_without_replacing_it() {
    let root = temp_dir("shared-terminal");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let stop = Arc::new(AtomicBool::new(false));
    let backend = test_backend(&root);
    #[cfg(unix)]
    let backend = backend.with_terminal_shell(alacritty_terminal::tty::Shell::new(
        "/bin/sh".into(),
        vec![],
    ));
    let backend = Arc::new(backend);
    let server_backend = backend.clone();
    let shutdown = stop.clone();
    let server = std::thread::spawn(move || {
        serve(
            listener,
            "shared-test".into(),
            server_backend,
            shutdown,
            ServerOptions::default(),
        )
        .unwrap()
    });
    let connect = |kind| {
        DaemonClient::connect_with_identity(&address, "shared-test".into(), vec![], kind, None)
            .unwrap()
    };
    let local = connect(ClientKind::Desktop);
    let id = Uuid::new_v4();
    let local_events = local.subscribe(id, id);
    local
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
    let pid = backend
        .terminal_pid(id)
        .expect("local shell should be running");
    let layout = json!({"scope":{"host":"Local", "workspace":root}, "bottom":[{"root":{"Pane":{"id":id,"cwd":root}}}]});
    std::fs::write(
        root.join("terminal-layouts.json"),
        serde_json::to_vec(&json!([
            layout, {"scope":{"host":{"Connection":"unrelated"}}}
        ]))
        .unwrap(),
    )
    .unwrap();
    let write = |client: &DaemonClient, text: &str| {
        client
            .request(
                id,
                id,
                Command::WriteTerminal {
                    data: format!("echo {text}\r").into_bytes(),
                },
            )
            .unwrap();
    };
    write(&local, "before-attach");
    terminal_output_until(&local_events, b"before-attach");
    let remote = connect(ClientKind::RemoteDesktop);
    let ResponsePayload::Terminals {
        terminals,
        local_layouts,
    } = remote
        .request(Uuid::nil(), Uuid::nil(), Command::ListTerminals)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(local_layouts, vec![layout]);
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0].session_id, id);
    let remote_events = remote.subscribe(id, id);
    let attach = |client: &DaemonClient| {
        let ResponsePayload::TerminalOutput { snapshot } = client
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
            panic!()
        };
        snapshot
    };
    assert!(String::from_utf8_lossy(&attach(&remote).data).contains("before-attach"));
    remote
        .request(id, id, Command::ResizeTerminal { cols: 50, rows: 10 })
        .unwrap();
    let screen = attach(&local);
    assert_eq!((screen.cols, screen.rows), (100, 30));
    write(&remote, "from-remote");
    terminal_output_until(&remote_events, b"from-remote");
    terminal_output_until(&local_events, b"from-remote");
    write(&local, "from-local");
    terminal_output_until(&remote_events, b"from-local");
    local.disconnect();
    write(&remote, "still-live");
    terminal_output_until(&remote_events, b"still-live");
    let reopened = connect(ClientKind::Desktop);
    assert!(String::from_utf8_lossy(&attach(&reopened).data).contains("still-live"));
    assert_eq!(backend.terminal_pid(id), Some(pid));
    reopened.request(id, id, Command::CloseTerminal).unwrap();
    remote.disconnect();
    reopened.disconnect();
    stop.store(true, Ordering::Release);
    server.join().unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

fn terminal_output_until(events: &Receiver<SequencedEvent>, marker: &[u8]) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut output = Vec::new();
    let mut seen_events = Vec::new();
    while Instant::now() < deadline && !output.windows(marker.len()).any(|window| window == marker)
    {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let Ok(event) = events.recv_timeout(remaining) else {
            break;
        };
        seen_events.push(event.event.kind.clone());
        if event.event.kind != "terminalOutput" {
            continue;
        }
        let data = event.event.payload["data"].as_str().unwrap();
        output.extend(
            base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap(),
        );
    }
    assert!(
        output.windows(marker.len()).any(|window| window == marker),
        "daemon terminal did not return the shell marker; events={seen_events:?}"
    );
    output
}

#[cfg(unix)]
#[test]
fn websocket_terminal_round_trip_streams_input_and_output() {
    websocket_terminal_round_trip(false);
}

#[cfg(unix)]
#[test]
fn websocket_terminal_close_does_not_wait_for_a_shell_ignoring_hangup() {
    websocket_terminal_round_trip(true);
}

#[cfg(unix)]
fn websocket_terminal_round_trip(ignore_hangup: bool) {
    let root = temp_dir("terminal");
    let backend = test_backend(&root).with_terminal_shell(terminal_test_shell(&format!(
        "{}\nprintf 'ready:%s\\n' \"$$\"\nwhile IFS= read -r line; do printf 'received:%s\\n' \"$line\"; done",
        if ignore_hangup { "trap '' HUP" } else { ":" },
    )));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let server_shutdown = shutdown.clone();
    let server = std::thread::spawn(move || {
        serve(
            listener,
            "secret".into(),
            Arc::new(backend),
            server_shutdown,
            ServerOptions {
                allow_shutdown: true,
                ..ServerOptions::default()
            },
        )
        .unwrap()
    });

    let client = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
    let terminal_id = Uuid::new_v4();
    let events = client.subscribe(terminal_id, terminal_id);
    assert!(matches!(
        client
            .request(
                terminal_id,
                terminal_id,
                Command::OpenTerminal {
                    cwd: root.clone(),
                    cols: 80,
                    rows: 24,
                    colors: None,
                },
            )
            .unwrap(),
        ResponsePayload::Ack
    ));
    let ready = terminal_output_until(&events, b"\n");
    let child_pid: libc::pid_t = String::from_utf8_lossy(&ready)
        .trim()
        .strip_prefix("ready:")
        .unwrap()
        .parse()
        .unwrap();
    client
        .request(
            terminal_id,
            terminal_id,
            Command::WriteTerminal {
                data: b"waku-terminal-round-trip\r".to_vec(),
            },
        )
        .unwrap();
    terminal_output_until(&events, b"received:waku-terminal-round-trip");

    let (closed, finished) = bounded(1);
    let closing_client = client.clone();
    let close = std::thread::spawn(move || {
        let _ =
            closed.send(closing_client.request(terminal_id, terminal_id, Command::CloseTerminal));
    });
    let result = finished.recv_timeout(Duration::from_secs(3));
    if result.is_err() {
        unsafe {
            libc::kill(child_pid, libc::SIGKILL);
        }
    }
    client.shutdown();
    server.join().unwrap();
    close.join().unwrap();
    std::fs::remove_dir_all(root).unwrap();
    assert!(
        matches!(result, Ok(Ok(ResponsePayload::Ack))),
        "closing daemon terminal did not complete: {result:?}"
    );
}

#[cfg(unix)]
#[test]
fn terminal_survives_detach_and_reattaches_without_restarting_shell() {
    let root = temp_dir("persistent-terminal");
    let backend = test_backend(&root).with_terminal_shell(alacritty_terminal::tty::Shell::new(
        "/bin/sh".into(),
        vec![],
    ));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let shutdown = Arc::new(AtomicBool::new(false));
    let stop = shutdown.clone();
    let server = std::thread::spawn(move || {
        serve(
            listener,
            "test-token".into(),
            Arc::new(backend),
            stop,
            ServerOptions::default(),
        )
        .unwrap()
    });
    let first = DaemonClient::connect(&address, "test-token".into()).unwrap();
    let id = Uuid::new_v4();
    first
        .request(
            id,
            id,
            Command::OpenTerminal {
                cwd: root.clone(),
                cols: 80,
                rows: 24,
                colors: None,
            },
        )
        .unwrap();
    first
        .request(
            id,
            id,
            Command::WriteTerminal {
                data: b"WAKU_PERSIST_TEST=kept\r".to_vec(),
            },
        )
        .unwrap();
    first.disconnect();

    let second = DaemonClient::connect(&address, "test-token".into()).unwrap();
    let list = second
        .request(Uuid::nil(), Uuid::nil(), Command::ListTerminals)
        .unwrap();
    assert!(
        matches!(list, ResponsePayload::Terminals { terminals, .. } if terminals.iter().any(|t| t.session_id == id))
    );
    second
        .request(
            id,
            id,
            Command::WriteTerminal {
                data: b"echo restored:$WAKU_PERSIST_TEST\r".to_vec(),
            },
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let snapshot = loop {
        let ResponsePayload::TerminalOutput { snapshot } = second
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
        if String::from_utf8_lossy(&snapshot.data).contains("restored:kept") {
            break snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "shell state was not preserved: {}",
            String::from_utf8_lossy(&snapshot.data)
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!snapshot.exited);
    assert!(
        second
            .request(
                id,
                Uuid::new_v4(),
                Command::AttachTerminal {
                    after: None,
                    colors: None
                }
            )
            .is_err()
    );
    second.request(id, id, Command::CloseTerminal).unwrap();
    assert!(
        second
            .request(
                id,
                id,
                Command::AttachTerminal {
                    after: None,
                    colors: None
                }
            )
            .is_err()
    );
    second.disconnect();
    shutdown.store(true, Ordering::Release);
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(root);
}
