#![allow(dead_code)]

use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;
use futures_util::{SinkExt as _, StreamExt as _};
use parking_lot::Mutex;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as TokioWsMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use uuid::Uuid;
use waku_client::DaemonClient;
use waku_gateway::{
    GatewayCatalog, GatewayHandle, GatewayServer, GatewayServerOptions, HostCatalogEntry,
    HostConnectionState, HostKind, PermissionTier, ProjectCatalogEntry,
};
use waku_gateway_protocol::{
    ClientMessage, GATEWAY_PROTOCOL_VERSION, GatewayCommand, GatewayRequest, PairRequest,
    PairResponse, ResponseOutcome, ResponsePayload, ServerMessage,
};
use waku_protocol::{
    ClientMessage as DaemonClientMessage, Command as DaemonCommand, PROTOCOL_VERSION,
    ResponseOutcome as DaemonResponseOutcome, ResponsePayload as DaemonResponsePayload,
    RpcError as DaemonRpcError, SequencedEvent, ServerMessage as DaemonServerMessage, TerminalInfo,
    TerminalOutput, WireEvent,
};

pub struct TempGatewayDir {
    pub dir: PathBuf,
    pub config_path: PathBuf,
    pub audit_path: PathBuf,
}

impl TempGatewayDir {
    pub fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("waku-gw-test-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create test temp dir");
        let config_path = dir.join("gateway.json");
        let audit_path = dir.join("gateway-audit.log");
        Self {
            dir,
            config_path,
            audit_path,
        }
    }
}

impl Drop for TempGatewayDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Minimal HTTP/1.1 client for testing `/api/pair` and `Origin` header checks
/// without extra HTTP client dependencies.
pub async fn raw_http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect to gateway");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .expect("write headers");
    if let Some(b) = body {
        stream.write_all(b).await.expect("write body");
    }
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.expect("read response");
    let text = String::from_utf8_lossy(&resp).into_owned();
    let (head, body_part) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, body_part.to_string())
}

pub async fn post_pair(
    addr: SocketAddr,
    secret: &str,
    device_name: &str,
    extra_headers: &[(&str, &str)],
) -> (u16, String) {
    let body = serde_json::to_vec(&PairRequest {
        secret: secret.to_string(),
        device_name: device_name.to_string(),
    })
    .unwrap();
    raw_http_request(addr, "POST", "/api/pair", extra_headers, Some(&body)).await
}

pub type WsConn = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub async fn connect_ws(addr: SocketAddr) -> WsConn {
    let url = format!("ws://{addr}/ws");
    let (ws, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("connect ws");
    ws
}

pub async fn connect_ws_with_headers(
    addr: SocketAddr,
    headers: &[(&str, &str)],
) -> Result<WsConn, tokio_tungstenite::tungstenite::Error> {
    let url = format!("ws://{addr}/ws");
    let mut req = url.into_client_request().expect("valid ws request");
    for (k, v) in headers {
        req.headers_mut().insert(
            tokio_tungstenite::tungstenite::http::header::HeaderName::from_bytes(k.as_bytes())
                .unwrap(),
            tokio_tungstenite::tungstenite::http::header::HeaderValue::from_str(v).unwrap(),
        );
    }
    let (ws, _) = tokio_tungstenite::connect_async(req).await?;
    Ok(ws)
}

pub async fn send_client_msg(ws: &mut WsConn, msg: &ClientMessage) {
    let json = serde_json::to_string(msg).unwrap();
    ws.send(TokioWsMsg::Text(json.into()))
        .await
        .expect("send ws text");
}

pub async fn recv_server_msg(ws: &mut WsConn, timeout: Duration) -> ServerMessage {
    tokio::time::timeout(timeout, async {
        loop {
            match ws.next().await {
                Some(Ok(TokioWsMsg::Text(txt))) => {
                    return serde_json::from_str::<ServerMessage>(&txt)
                        .expect("valid ServerMessage");
                }
                Some(Ok(TokioWsMsg::Ping(_))) | Some(Ok(TokioWsMsg::Pong(_))) => continue,
                other => panic!("expected text ServerMessage, got {other:?}"),
            }
        }
    })
    .await
    .expect("timed out waiting for ServerMessage")
}

pub async fn pair_and_connect(
    handle: &GatewayHandle,
    device_name: &str,
    allowed_hosts: Option<Vec<String>>,
    tier: PermissionTier,
) -> (PairResponse, WsConn) {
    let window = handle
        .open_pairing_window(Some(Duration::from_secs(60)), allowed_hosts, tier)
        .expect("open pairing window");
    let (status, body) = post_pair(handle.listen_addr(), &window.secret, device_name, &[]).await;
    assert_eq!(status, 200, "pair failed: {body}");
    let pair: PairResponse = serde_json::from_str(&body).expect("parse PairResponse");

    let mut ws = connect_ws(handle.listen_addr()).await;
    send_client_msg(
        &mut ws,
        &ClientMessage::Hello {
            min_protocol_version: 1,
            max_protocol_version: GATEWAY_PROTOCOL_VERSION,
            token: pair.token.clone(),
            device_id: pair.device_id,
            app_version: "0.1.0-test".into(),
            capabilities: vec!["binary_terminal_output".into()],
        },
    )
    .await;
    let hello = recv_server_msg(&mut ws, Duration::from_secs(3)).await;
    let ServerMessage::Hello {
        capabilities,
        permission_tier,
        ..
    } = hello
    else {
        panic!("expected ServerMessage::Hello, got {hello:?}");
    };
    assert_eq!(permission_tier, tier);
    if tier == PermissionTier::Full {
        // Android uses this literal on reconnect to choose the chat home screen.
        assert!(capabilities.iter().any(|name| name == "agent_chat_v1"));
    }
    (pair, ws)
}

pub async fn rpc_call(ws: &mut WsConn, command: GatewayCommand) -> ResponseOutcome {
    rpc_call_with_events(ws, command).await.0
}

pub async fn rpc_call_with_events(
    ws: &mut WsConn,
    command: GatewayCommand,
) -> (ResponseOutcome, Vec<waku_gateway_protocol::GatewayEvent>) {
    let request_id = Uuid::new_v4();
    send_client_msg(
        ws,
        &ClientMessage::Request(GatewayRequest {
            request_id,
            command,
        }),
    )
    .await;
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let item = tokio::time::timeout(remaining, ws.next())
            .await
            .expect("timed out waiting for RPC response");
        match item {
            Some(Ok(TokioWsMsg::Text(txt))) => {
                let msg: ServerMessage = serde_json::from_str(&txt).unwrap();
                match msg {
                    ServerMessage::Response {
                        request_id: rid,
                        outcome,
                    } if rid == request_id => {
                        return (outcome, events);
                    }
                    ServerMessage::Event(ev) => events.push(ev),
                    _ => {}
                }
            }
            Some(Ok(TokioWsMsg::Ping(_)))
            | Some(Ok(TokioWsMsg::Pong(_)))
            | Some(Ok(TokioWsMsg::Binary(_))) => continue,
            other => panic!("unexpected ws frame while waiting for RPC response: {other:?}"),
        }
    }
}

pub async fn wait_for_event(
    ws: &mut WsConn,
    buffered: &mut Vec<waku_gateway_protocol::GatewayEvent>,
    predicate: impl Fn(&waku_gateway_protocol::GatewayEvent) -> bool,
    timeout: Duration,
) -> waku_gateway_protocol::GatewayEvent {
    if let Some(idx) = buffered.iter().position(&predicate) {
        return buffered.remove(idx);
    }
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let item = tokio::time::timeout(remaining, ws.next())
            .await
            .expect("timed out waiting for expected GatewayEvent");
        match item {
            Some(Ok(TokioWsMsg::Text(txt))) => {
                let msg: ServerMessage = serde_json::from_str(&txt).unwrap();
                if let ServerMessage::Event(ev) = msg {
                    if predicate(&ev) {
                        return ev;
                    }
                    buffered.push(ev);
                }
            }
            Some(Ok(TokioWsMsg::Ping(_)))
            | Some(Ok(TokioWsMsg::Pong(_)))
            | Some(Ok(TokioWsMsg::Binary(_))) => continue,
            other => panic!("unexpected ws frame while waiting for event: {other:?}"),
        }
    }
}

pub fn unwrap_ok_payload(outcome: ResponseOutcome) -> ResponsePayload {
    match outcome {
        ResponseOutcome::Ok { payload } => payload,
        ResponseOutcome::Error { error } => panic!("expected Ok payload, got error: {error}"),
    }
}

// ============================================================================
// Mock waku-daemon WebSocket server speaking real waku-protocol v19
// ============================================================================

#[derive(Clone, Debug)]
pub struct MockTerminalRecord {
    pub session_id: Uuid,
    pub runtime_id: Uuid,
    pub cwd: PathBuf,
    pub cols: u16,
    pub rows: u16,
    pub exited: bool,
    pub snapshot_bytes: Vec<u8>,
    pub snapshot_offset: u64,
    pub writes: Vec<Vec<u8>>,
    pub resizes: Vec<(u16, u16)>,
}

#[derive(Default)]
pub struct MockDaemonState {
    pub terminals: HashMap<Uuid, MockTerminalRecord>,
    pub staged_files: Vec<(Uuid, String, Vec<u8>)>,
    pub outgoing_events: Vec<DaemonServerMessage>,
}

pub struct MockDaemon {
    pub address: String,
    pub token: String,
    pub state: Arc<Mutex<MockDaemonState>>,
    event_tx: crossbeam_channel::Sender<DaemonServerMessage>,
    stop: Arc<AtomicBool>,
}

impl MockDaemon {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock daemon");
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let token = format!("daemon-tok-{}", Uuid::new_v4());
        let expected_token = token.clone();
        let state = Arc::new(Mutex::new(MockDaemonState::default()));
        let state_bg = Arc::clone(&state);
        let (event_tx, event_rx) = crossbeam_channel::unbounded::<DaemonServerMessage>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        std::thread::spawn(move || {
            let epoch = Uuid::new_v4();
            let mut next_seq = 1u64;
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let Ok(mut ws) = tungstenite::accept(stream) else {
                            continue;
                        };
                        // Handle Hello handshake
                        let Ok(tungstenite::Message::Text(hello_txt)) = ws.read() else {
                            continue;
                        };
                        let Ok(DaemonClientMessage::Hello {
                            protocol_version,
                            token: client_tok,
                            ..
                        }) = serde_json::from_str(&hello_txt)
                        else {
                            continue;
                        };
                        if protocol_version != PROTOCOL_VERSION || client_tok != expected_token {
                            let rej = serde_json::to_string(&DaemonServerMessage::Rejected {
                                message: "bad hello".into(),
                            })
                            .unwrap();
                            let _ = ws.send(tungstenite::Message::Text(rej.into()));
                            continue;
                        }
                        let ok = serde_json::to_string(&DaemonServerMessage::Hello {
                            protocol_version: PROTOCOL_VERSION,
                            daemon_version: "0.1.74-mock".into(),
                        })
                        .unwrap();
                        let _ = ws.send(tungstenite::Message::Text(ok.into()));

                        ws.get_ref()
                            .set_read_timeout(Some(Duration::from_millis(10)))
                            .unwrap();

                        while !stop_bg.load(Ordering::Acquire) {
                            while let Ok(ev) = event_rx.try_recv() {
                                let txt = serde_json::to_string(&ev).unwrap();
                                if ws.send(tungstenite::Message::Text(txt.into())).is_err() {
                                    break;
                                }
                            }
                            match ws.read() {
                                Ok(tungstenite::Message::Text(txt)) => {
                                    let Ok(DaemonClientMessage::Request(req)) =
                                        serde_json::from_str(&txt)
                                    else {
                                        continue;
                                    };
                                    let outcome = handle_mock_daemon_cmd(
                                        &state_bg,
                                        req.session_id,
                                        req.runtime_id,
                                        req.command,
                                    );
                                    let resp = DaemonServerMessage::Response {
                                        request_id: req.request_id,
                                        outcome,
                                    };
                                    let resp_txt = serde_json::to_string(&resp).unwrap();
                                    let _ = ws.send(tungstenite::Message::Text(resp_txt.into()));
                                }
                                Ok(tungstenite::Message::Ping(p)) => {
                                    let _ = ws.send(tungstenite::Message::Pong(p));
                                }
                                Ok(tungstenite::Message::Close(_)) => break,
                                Ok(_) => {}
                                Err(tungstenite::Error::Io(ref e))
                                    if matches!(
                                        e.kind(),
                                        std::io::ErrorKind::WouldBlock
                                            | std::io::ErrorKind::TimedOut
                                    ) =>
                                {
                                    let _ = (epoch, &mut next_seq);
                                }
                                Err(_) => break,
                            }
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            address: addr.to_string(),
            token,
            state,
            event_tx,
            stop,
        }
    }

    pub fn connect_client(&self) -> DaemonClient {
        DaemonClient::connect(&self.address, self.token.clone()).expect("connect DaemonClient")
    }

    pub fn add_terminal(
        &self,
        cwd: PathBuf,
        cols: u16,
        rows: u16,
        initial_data: &[u8],
    ) -> (Uuid, Uuid) {
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        self.state.lock().terminals.insert(
            session_id,
            MockTerminalRecord {
                session_id,
                runtime_id,
                cwd,
                cols,
                rows,
                exited: false,
                snapshot_bytes: initial_data.to_vec(),
                snapshot_offset: initial_data.len() as u64,
                writes: Vec::new(),
                resizes: Vec::new(),
            },
        );
        (session_id, runtime_id)
    }

    pub fn push_terminal_output(
        &self,
        session_id: Uuid,
        runtime_id: Uuid,
        seq: u64,
        data: &[u8],
        offset: u64,
    ) {
        let encoded = base64::engine::general_purpose::STANDARD.encode(data);
        let _ = self
            .event_tx
            .send(DaemonServerMessage::Event(SequencedEvent {
                session_id,
                runtime_id,
                epoch: Uuid::nil(),
                sequence: seq,
                event: WireEvent::new(
                    "terminalOutput",
                    json!({ "data": encoded, "offset": offset }),
                ),
            }));
    }

    pub fn push_terminal_exited(&self, session_id: Uuid, runtime_id: Uuid, seq: u64) {
        let _ = self
            .event_tx
            .send(DaemonServerMessage::Event(SequencedEvent {
                session_id,
                runtime_id,
                epoch: Uuid::nil(),
                sequence: seq,
                event: WireEvent::new("terminalExited", serde_json::Value::Null),
            }));
    }
}

impl Drop for MockDaemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn handle_mock_daemon_cmd(
    state: &Arc<Mutex<MockDaemonState>>,
    session_id: Uuid,
    runtime_id: Uuid,
    cmd: DaemonCommand,
) -> DaemonResponseOutcome {
    let mut guard = state.lock();
    match cmd {
        DaemonCommand::Agent {
            owner,
            root,
            action,
        } => DaemonResponseOutcome::Ok {
            payload: DaemonResponsePayload::Agent {
                result: serde_json::json!({"owner":owner,"root":root,"request":action}),
            },
        },
        DaemonCommand::ListTerminals => {
            let terminals = guard
                .terminals
                .values()
                .map(|t| TerminalInfo {
                    session_id: t.session_id,
                    runtime_id: t.runtime_id,
                    cwd: t.cwd.clone(),
                    exited: t.exited,
                })
                .collect();
            DaemonResponseOutcome::Ok {
                payload: DaemonResponsePayload::Terminals {
                    terminals,
                    local_layouts: Vec::new(),
                },
            }
        }
        DaemonCommand::OpenTerminal {
            cwd, cols, rows, ..
        } => {
            guard.terminals.insert(
                session_id,
                MockTerminalRecord {
                    session_id,
                    runtime_id,
                    cwd,
                    cols,
                    rows,
                    exited: false,
                    snapshot_bytes: Vec::new(),
                    snapshot_offset: 0,
                    writes: Vec::new(),
                    resizes: Vec::new(),
                },
            );
            DaemonResponseOutcome::Ok {
                payload: DaemonResponsePayload::Ack,
            }
        }
        DaemonCommand::AttachTerminal { after, .. } => {
            let Some(term) = guard.terminals.get(&session_id) else {
                return DaemonResponseOutcome::Error {
                    error: DaemonRpcError {
                        message: "terminal session is no longer available".into(),
                    },
                };
            };
            if term.runtime_id != runtime_id {
                return DaemonResponseOutcome::Error {
                    error: DaemonRpcError {
                        message: "terminal runtime does not match".into(),
                    },
                };
            }
            let (reset, data) = match after {
                Some(prev) if prev <= term.snapshot_offset => {
                    let start = (prev as usize).min(term.snapshot_bytes.len());
                    (false, term.snapshot_bytes[start..].to_vec())
                }
                _ => (true, term.snapshot_bytes.clone()),
            };
            DaemonResponseOutcome::Ok {
                payload: DaemonResponsePayload::TerminalOutput {
                    snapshot: TerminalOutput {
                        offset: term.snapshot_offset,
                        reset,
                        cols: term.cols,
                        rows: term.rows,
                        exited: term.exited,
                        data,
                    },
                },
            }
        }
        DaemonCommand::WriteTerminal { data } => {
            if let Some(term) = guard.terminals.get_mut(&session_id) {
                term.writes.push(data);
                DaemonResponseOutcome::Ok {
                    payload: DaemonResponsePayload::Ack,
                }
            } else {
                DaemonResponseOutcome::Error {
                    error: DaemonRpcError {
                        message: "daemon terminal is not running".into(),
                    },
                }
            }
        }
        DaemonCommand::ResizeTerminal { cols, rows } => {
            if let Some(term) = guard.terminals.get_mut(&session_id) {
                term.cols = cols;
                term.rows = rows;
                term.resizes.push((cols, rows));
                DaemonResponseOutcome::Ok {
                    payload: DaemonResponsePayload::Ack,
                }
            } else {
                DaemonResponseOutcome::Error {
                    error: DaemonRpcError {
                        message: "daemon terminal is not running".into(),
                    },
                }
            }
        }
        DaemonCommand::CloseTerminal => {
            guard.terminals.remove(&session_id);
            DaemonResponseOutcome::Ok {
                payload: DaemonResponsePayload::Ack,
            }
        }
        DaemonCommand::StagePastedFile {
            batch_id,
            name,
            bytes,
            ..
        } => {
            guard.staged_files.push((batch_id, name.clone(), bytes));
            DaemonResponseOutcome::Ok {
                payload: DaemonResponsePayload::PastedFile {
                    path: PathBuf::from(format!("/tmp/narel-paste/{batch_id}/{name}")),
                },
            }
        }
        _ => DaemonResponseOutcome::Error {
            error: DaemonRpcError {
                message: "unexpected daemon command".into(),
            },
        },
    }
}

pub fn start_test_gateway(
    temp: &TempGatewayDir,
    customize: impl FnOnce(&mut GatewayServerOptions),
) -> GatewayServer {
    let mut opts = GatewayServerOptions::with_config_path(&temp.config_path);
    opts.bind_port_override = Some(0);
    opts.worker_threads = 2;
    customize(&mut opts);
    GatewayServer::start(opts).expect("start test gateway")
}

pub fn catalog_with_host(
    host_id: &str,
    client: Option<DaemonClient>,
    projects: Vec<ProjectCatalogEntry>,
) -> GatewayCatalog {
    GatewayCatalog {
        hosts: vec![HostCatalogEntry {
            id: host_id.to_string(),
            name: host_id.to_string(),
            kind: HostKind::Local,
            state: if client.is_some() {
                HostConnectionState::Connected
            } else {
                HostConnectionState::Disconnected
            },
            saved: true,
            client,
            projects,
        }],
        terminals: Vec::new(),
    }
}
