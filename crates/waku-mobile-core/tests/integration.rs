use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use uuid::Uuid;
use waku_gateway_protocol::{
    AttentionKind, ClientMessage, GatewayCommand, GatewayEvent, HostConnectionState, HostKind,
    HostProjectSummary, HostSummary, MAX_ATTACHMENT_BYTES, PairError, PairRequest, PairResponse,
    PermissionTier, ResizeController, ResponseOutcome, ResponsePayload, ServerMessage,
    SessionSummary, TerminalSnapshot, encode_terminal_output,
};
use waku_mobile_core::{
    ATTACHMENT_CHUNK_BYTES, ConnectionState, GatewayHelloInfo, InternalClientOptions,
    MobileAttentionKind, MobileClient, MobileClientConfig, MobileError, MobileEventListener,
    MobileHostConnectionState, MobileHostSummary, MobilePermissionTier, MobileResizeController,
    MobileSessionSummary, MobileTerminalSnapshot, pair_gateway, pair_gateway_internal,
};

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct RecordedAttention {
    host_id: String,
    session_id: String,
    kind: MobileAttentionKind,
    summary: Option<String>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct RecordedOutput {
    host_id: String,
    session_id: String,
    runtime_id: String,
    offset: u64,
    data: Vec<u8>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct RecordedResize {
    host_id: String,
    session_id: String,
    cols: u16,
    rows: u16,
    controlled_by: MobileResizeController,
}

#[derive(Clone, Debug)]
struct RecordedChunk {
    batch_id: Uuid,
    offset: u64,
    total_bytes: u64,
    len: usize,
}

#[derive(Default)]
struct RecordedEvents {
    states: Mutex<Vec<ConnectionState>>,
    hellos: Mutex<Vec<GatewayHelloInfo>>,
    hosts_updates: Mutex<Vec<Vec<MobileHostSummary>>>,
    sessions_updates: Mutex<Vec<Vec<MobileSessionSummary>>>,
    attentions: Mutex<Vec<RecordedAttention>>,
    snapshots: Mutex<Vec<MobileTerminalSnapshot>>,
    outputs: Mutex<Vec<RecordedOutput>>,
    resizes: Mutex<Vec<RecordedResize>>,
    exits: Mutex<Vec<(String, String, String)>>,
    errors: Mutex<Vec<String>>,
    notify: Notify,
}

impl RecordedEvents {
    async fn wait_for<F>(&self, timeout: Duration, mut predicate: F) -> bool
    where
        F: FnMut(&Self) -> bool,
    {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if predicate(self) {
                return true;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let _ = tokio::time::timeout(remaining, self.notify.notified()).await;
        }
    }
}

struct TestListener {
    events: Arc<RecordedEvents>,
}

impl MobileEventListener for TestListener {
    fn on_connection_state_changed(&self, state: ConnectionState) {
        self.events.states.lock().push(state);
        self.events.notify.notify_waiters();
    }

    fn on_hello(&self, info: GatewayHelloInfo) {
        self.events.hellos.lock().push(info);
        self.events.notify.notify_waiters();
    }

    fn on_hosts_updated(&self, hosts: Vec<MobileHostSummary>) {
        self.events.hosts_updates.lock().push(hosts);
        self.events.notify.notify_waiters();
    }

    fn on_host_state_changed(&self, _host_id: String, _state: MobileHostConnectionState) {
        self.events.notify.notify_waiters();
    }

    fn on_sessions_updated(&self, sessions: Vec<MobileSessionSummary>) {
        self.events.sessions_updates.lock().push(sessions);
        self.events.notify.notify_waiters();
    }

    fn on_session_updated(&self, _session: MobileSessionSummary) {
        self.events.notify.notify_waiters();
    }

    fn on_session_removed(&self, _host_id: String, _session_id: String) {
        self.events.notify.notify_waiters();
    }

    fn on_session_attention(
        &self,
        host_id: String,
        session_id: String,
        kind: MobileAttentionKind,
        summary: Option<String>,
    ) {
        self.events.attentions.lock().push(RecordedAttention {
            host_id,
            session_id,
            kind,
            summary,
        });
        self.events.notify.notify_waiters();
    }

    fn on_terminal_snapshot(&self, snapshot: MobileTerminalSnapshot) {
        self.events.snapshots.lock().push(snapshot);
        self.events.notify.notify_waiters();
    }

    fn on_terminal_output(
        &self,
        host_id: String,
        session_id: String,
        runtime_id: String,
        offset: u64,
        data: Vec<u8>,
    ) {
        self.events.outputs.lock().push(RecordedOutput {
            host_id,
            session_id,
            runtime_id,
            offset,
            data,
        });
        self.events.notify.notify_waiters();
    }

    fn on_terminal_resized(
        &self,
        host_id: String,
        session_id: String,
        cols: u16,
        rows: u16,
        controlled_by: MobileResizeController,
    ) {
        self.events.resizes.lock().push(RecordedResize {
            host_id,
            session_id,
            cols,
            rows,
            controlled_by,
        });
        self.events.notify.notify_waiters();
    }

    fn on_terminal_exited(&self, host_id: String, session_id: String, runtime_id: String) {
        self.events
            .exits
            .lock()
            .push((host_id, session_id, runtime_id));
        self.events.notify.notify_waiters();
    }

    fn on_error(&self, message: String) {
        self.events.errors.lock().push(message);
        self.events.notify.notify_waiters();
    }
}

fn fast_loopback_options() -> InternalClientOptions {
    InternalClientOptions {
        allow_insecure_loopback: true,
        backoff_initial_ms: 40,
        backoff_max_ms: 160,
        handshake_timeout: Duration::from_secs(3),
        rpc_timeout: Duration::from_secs(3),
        write_timeout: Duration::from_secs(2),
    }
}

fn make_config(addr: SocketAddr, token: &str) -> MobileClientConfig {
    MobileClientConfig {
        gateway_url: format!("http://{addr}"),
        token: token.to_string(),
        device_id: Uuid::new_v4().to_string(),
        app_version: "0.1.74-test".to_string(),
    }
}

async fn spawn_mock_pair_server(valid_secret: &'static str) -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin_seen = Arc::new(AtomicUsize::new(0));
    let origin_seen_bg = Arc::clone(&origin_seen);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let origin_seen_conn = Arc::clone(&origin_seen_bg);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut total = 0usize;
                loop {
                    let n = match stream.read(&mut buf[total..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    total += n;
                    if let Some(pos) = buf[..total].windows(4).position(|w| w == b"\r\n\r\n") {
                        let header_end = pos + 4;
                        let headers_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                        let content_len = headers_str
                            .lines()
                            .find_map(|line| {
                                let (k, v) = line.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        while total < header_end + content_len {
                            let n = match stream.read(&mut buf[total..]).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => n,
                            };
                            total += n;
                        }

                        let has_origin = headers_str.lines().any(|line| {
                            line.split_once(':')
                                .is_some_and(|(k, _)| k.eq_ignore_ascii_case("origin"))
                        });
                        if has_origin {
                            origin_seen_conn.fetch_add(1, Ordering::SeqCst);
                            let body = serde_json::to_string(&PairError::with_code(
                                "origin_forbidden",
                                "Origin header not allowed",
                            ))
                            .unwrap();
                            let resp = format!(
                                "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            return;
                        }

                        let body_slice = &buf[header_end..header_end + content_len];
                        let req: PairRequest = serde_json::from_slice(body_slice).unwrap();
                        let (status_line, json_body) = match req.secret.as_str() {
                            s if s == valid_secret => (
                                "200 OK",
                                serde_json::to_string(&PairResponse {
                                    gateway_id: Uuid::new_v4(),
                                    device_id: Uuid::new_v4(),
                                    token: "dev-token-256bit".to_string(),
                                    device_name: req.device_name,
                                    protocol_version: 1,
                                    permission_tier: PermissionTier::Full,
                                })
                                .unwrap(),
                            ),
                            "expired" => (
                                "410 Gone",
                                serde_json::to_string(&PairError::with_code(
                                    "pairing_expired",
                                    "pairing window expired",
                                ))
                                .unwrap(),
                            ),
                            "rate-limit" => (
                                "429 Too Many Requests",
                                serde_json::to_string(
                                    &PairError::with_code("rate_limited", "too many attempts")
                                        .retryable(true),
                                )
                                .unwrap(),
                            ),
                            _ => (
                                "401 Unauthorized",
                                serde_json::to_string(&PairError::with_code(
                                    "invalid_secret",
                                    "invalid pairing secret",
                                ))
                                .unwrap(),
                            ),
                        };

                        let resp = format!(
                            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            json_body.len(),
                            json_body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        return;
                    }
                }
            });
        }
    });

    (addr, origin_seen)
}

#[tokio::test]
async fn pairing_http_client_enforces_https_and_parses_responses() {
    let (addr, origin_seen) = spawn_mock_pair_server("good-secret").await;

    // Public UniFFI entrypoint MUST reject cleartext http:// loopback before dialing.
    let insecure_err = tokio::task::spawn_blocking(move || {
        pair_gateway(
            format!("http://{addr}"),
            "good-secret".to_string(),
            "Pixel 9".to_string(),
        )
    })
    .await
    .unwrap()
    .unwrap_err();
    assert!(matches!(insecure_err, MobileError::InsecureUrl { .. }));

    // Valid pairing via internal loopback hook sends no Origin header.
    let ok = pair_gateway_internal(&format!("http://{addr}"), "good-secret", "Pixel 9", true)
        .await
        .unwrap();
    assert_eq!(ok.token, "dev-token-256bit");
    assert_eq!(ok.device_name, "Pixel 9");
    assert_eq!(ok.protocol_version, 1);
    assert_eq!(ok.permission_tier, MobilePermissionTier::Full);
    assert_eq!(origin_seen.load(Ordering::SeqCst), 0);

    // Expired secret -> structured PairingRejected
    let expired = pair_gateway_internal(&format!("http://{addr}"), "expired", "Pixel 9", true)
        .await
        .unwrap_err();
    assert_eq!(
        expired,
        MobileError::PairingRejected {
            status_code: 410,
            code: Some("pairing_expired".to_string()),
            message: "pairing window expired".to_string(),
            retryable: false,
        }
    );

    // Rate limited -> retryable = true
    let limited = pair_gateway_internal(&format!("http://{addr}"), "rate-limit", "Pixel 9", true)
        .await
        .unwrap_err();
    assert_eq!(
        limited,
        MobileError::PairingRejected {
            status_code: 429,
            code: Some("rate_limited".to_string()),
            message: "too many attempts".to_string(),
            retryable: true,
        }
    );
}

#[test]
fn public_mobile_client_rejects_cleartext_ws_and_http() {
    let events = Arc::new(RecordedEvents::default());
    let listener = Box::new(TestListener { events });

    let err = MobileClient::new(
        MobileClientConfig {
            gateway_url: "ws://127.0.0.1:17420/ws".to_string(),
            token: "tok".to_string(),
            device_id: Uuid::new_v4().to_string(),
            app_version: "0.1.74".to_string(),
        },
        listener,
    )
    .err()
    .unwrap();
    assert!(matches!(err, MobileError::InsecureUrl { .. }));
}

#[tokio::test]
async fn rejected_auth_and_upgrade_required_do_not_auto_reconnect() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let connections_bg = Arc::clone(&connections);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let count = Arc::clone(&connections_bg);
            tokio::spawn(async move {
                count.fetch_add(1, Ordering::SeqCst);
                let ws = accept_hdr_async(stream, |req: &Request, resp: Response| {
                    assert!(
                        req.headers().get("origin").is_none(),
                        "mobile WS client must NEVER send Origin header"
                    );
                    Ok(resp)
                })
                .await
                .unwrap();
                let (mut sink, mut reader) = ws.split();
                if let Some(Ok(Message::Text(text))) = reader.next().await {
                    let msg: ClientMessage = serde_json::from_str(&text).unwrap();
                    let reply = match msg {
                        ClientMessage::Hello { token, .. } if token == "old-app" => {
                            ServerMessage::Rejected {
                                message: "please upgrade mobile app".to_string(),
                                upgrade_required: true,
                            }
                        }
                        _ => ServerMessage::Rejected {
                            message: "device token revoked".to_string(),
                            upgrade_required: false,
                        },
                    };
                    let _ = sink
                        .send(Message::Text(serde_json::to_string(&reply).unwrap().into()))
                        .await;
                }
            });
        }
    });

    // 1. AuthFailed terminal state (no reconnect)
    let events_auth = Arc::new(RecordedEvents::default());
    let client_auth = MobileClient::new_with_options(
        make_config(addr, "revoked-token"),
        Box::new(TestListener {
            events: Arc::clone(&events_auth),
        }),
        fast_loopback_options(),
    )
    .unwrap();
    client_auth.connect().unwrap();

    assert!(
        events_auth
            .wait_for(Duration::from_secs(2), |e| {
                e.states
                    .lock()
                    .iter()
                    .any(|s| matches!(s, ConnectionState::AuthFailed { .. }))
            })
            .await
    );
    assert_eq!(
        client_auth.connection_state(),
        ConnectionState::AuthFailed {
            message: "device token revoked".to_string()
        }
    );

    // Wait > 3x backoff and trigger notify_network_changed -> MUST NOT auto-reconnect!
    let count_after_auth = connections.load(Ordering::SeqCst);
    client_auth.notify_network_changed();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(connections.load(Ordering::SeqCst), count_after_auth);

    // 2. UpgradeRequired terminal state (no reconnect)
    let events_upg = Arc::new(RecordedEvents::default());
    let client_upg = MobileClient::new_with_options(
        make_config(addr, "old-app"),
        Box::new(TestListener {
            events: Arc::clone(&events_upg),
        }),
        fast_loopback_options(),
    )
    .unwrap();
    client_upg.connect().unwrap();

    assert!(
        events_upg
            .wait_for(Duration::from_secs(2), |e| {
                e.states
                    .lock()
                    .iter()
                    .any(|s| matches!(s, ConnectionState::UpgradeRequired { .. }))
            })
            .await
    );
    assert_eq!(
        client_upg.connection_state(),
        ConnectionState::UpgradeRequired {
            message: "please upgrade mobile app".to_string()
        }
    );
    let count_after_upg = connections.load(Ordering::SeqCst);
    client_upg.notify_network_changed();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(connections.load(Ordering::SeqCst), count_after_upg);
}

#[tokio::test]
async fn binary_streaming_dedup_gap_resync_and_reconnect_resume_with_network_notify() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let session_id = Uuid::new_v4();
    let runtime_id = Uuid::new_v4();
    let gateway_id = Uuid::new_v4();

    let observed_attaches: Arc<Mutex<Vec<Option<u64>>>> = Arc::new(Mutex::new(Vec::new()));
    let observed_attaches_bg = Arc::clone(&observed_attaches);
    let drop_tx_slot: Arc<Mutex<Option<mpsc::UnboundedSender<ServerControl>>>> =
        Arc::new(Mutex::new(None));
    let drop_tx_slot_bg = Arc::clone(&drop_tx_slot);

    enum ServerControl {
        SendMessage(Message),
        ForceDrop,
    }

    tokio::spawn(async move {
        let mut conn_num = 0usize;
        while let Ok((stream, _)) = listener.accept().await {
            conn_num += 1;
            let this_conn = conn_num;
            let attaches = Arc::clone(&observed_attaches_bg);
            let ctrl_slot = Arc::clone(&drop_tx_slot_bg);

            tokio::spawn(async move {
                let ws = accept_hdr_async(stream, |req: &Request, resp: Response| {
                    if req.headers().get("origin").is_some() {
                        let mut err = ErrorResponse::new(Some("origin rejected".into()));
                        *err.status_mut() = StatusCode::FORBIDDEN;
                        return Err(err);
                    }
                    Ok(resp)
                })
                .await
                .unwrap();

                let (mut sink, mut reader) = ws.split();
                let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<ServerControl>();
                *ctrl_slot.lock() = Some(ctrl_tx);

                // Expect Hello first.
                let Some(Ok(Message::Text(hello_txt))) = reader.next().await else {
                    return;
                };
                let hello: ClientMessage = serde_json::from_str(&hello_txt).unwrap();
                assert!(matches!(hello, ClientMessage::Hello { .. }));

                let server_hello = ServerMessage::Hello {
                    protocol_version: 1,
                    gateway_id,
                    app_version: "0.1.74".to_string(),
                    device_name: "Pixel 9".to_string(),
                    permission_tier: PermissionTier::Full,
                    capabilities: vec!["binary_terminal_output".to_string()],
                };
                sink.send(Message::Text(
                    serde_json::to_string(&server_hello).unwrap().into(),
                ))
                .await
                .unwrap();

                loop {
                    tokio::select! {
                        ctrl = ctrl_rx.recv() => match ctrl {
                            Some(ServerControl::SendMessage(m)) => {
                                if sink.send(m).await.is_err() {
                                    break;
                                }
                            }
                            Some(ServerControl::ForceDrop) | None => {
                                let _ = sink.close().await;
                                break;
                            }
                        },
                        frame = reader.next() => match frame {
                            Some(Ok(Message::Text(txt))) => {
                                let msg: ClientMessage = serde_json::from_str(&txt).unwrap();
                                if let ClientMessage::Request(req) = msg {
                                    let payload = match req.command {
                                        GatewayCommand::AttachTerminal { after, .. } => {
                                            attaches.lock().push(after);
                                            match (this_conn, after) {
                                                // Initial attach
                                                (1, None) if attaches.lock().len() == 1 => {
                                                    ResponsePayload::TerminalSnapshot {
                                                        snapshot: TerminalSnapshot {
                                                            offset: 5,
                                                            reset: true,
                                                            cols: 80,
                                                            rows: 24,
                                                            exited: false,
                                                            controlled_by: ResizeController::Desktop,
                                                            data: b"hello".to_vec(),
                                                        },
                                                    }
                                                }
                                                // Gap resync after offset 11
                                                (1, Some(11)) => ResponsePayload::TerminalSnapshot {
                                                    snapshot: TerminalSnapshot {
                                                        offset: 20,
                                                        reset: false,
                                                        cols: 80,
                                                        rows: 24,
                                                        exited: false,
                                                        controlled_by: ResizeController::Desktop,
                                                        data: b"1234fghij".to_vec(),
                                                    },
                                                },
                                                // TerminalResyncRequired -> after: None -> full reset at 30
                                                (1, None) => ResponsePayload::TerminalSnapshot {
                                                    snapshot: TerminalSnapshot {
                                                        offset: 30,
                                                        reset: true,
                                                        cols: 100,
                                                        rows: 40,
                                                        exited: false,
                                                        controlled_by: ResizeController::Mobile,
                                                        data: b"\x1b[2Jresynced".to_vec(),
                                                    },
                                                },
                                                // Reconnect resume after offset 30
                                                (_, Some(30)) => ResponsePayload::TerminalSnapshot {
                                                    snapshot: TerminalSnapshot {
                                                        offset: 35,
                                                        reset: false,
                                                        cols: 100,
                                                        rows: 40,
                                                        exited: false,
                                                        controlled_by: ResizeController::Mobile,
                                                        data: b"delta".to_vec(),
                                                    },
                                                },
                                                _ => ResponsePayload::TerminalSnapshot {
                                                    snapshot: TerminalSnapshot {
                                                        offset: after.unwrap_or(0),
                                                        reset: false,
                                                        cols: 80,
                                                        rows: 24,
                                                        exited: false,
                                                        controlled_by: ResizeController::Desktop,
                                                        data: Vec::new(),
                                                    },
                                                },
                                            }
                                        }
                                        _ => ResponsePayload::Ack,
                                    };
                                    let resp = ServerMessage::Response {
                                        request_id: req.request_id,
                                        outcome: ResponseOutcome::Ok { payload },
                                    };
                                    let _ = sink
                                        .send(Message::Text(serde_json::to_string(&resp).unwrap().into()))
                                        .await;
                                }
                            }
                            Some(Ok(Message::Ping(p))) => {
                                let _ = sink.send(Message::Pong(p)).await;
                            }
                            _ => break,
                        }
                    }
                }
            });
        }
    });

    let events = Arc::new(RecordedEvents::default());
    // Deliberately long 30s initial backoff to verify `notify_network_changed()` cancels it immediately.
    let mut opts = fast_loopback_options();
    opts.backoff_initial_ms = 30_000;
    opts.backoff_max_ms = 30_000;

    let client = MobileClient::new_with_options(
        make_config(addr, "good-token"),
        Box::new(TestListener {
            events: Arc::clone(&events),
        }),
        opts,
    )
    .unwrap();

    client.connect().unwrap();
    assert!(
        events
            .wait_for(Duration::from_secs(2), |e| {
                e.states.lock().contains(&ConnectionState::Online)
            })
            .await
    );

    // 1. Initial attach -> offset 5 ("hello")
    let snap = client
        .attach_terminal_async(
            "local".into(),
            session_id.to_string(),
            runtime_id.to_string(),
            None,
        )
        .await
        .unwrap();
    assert!(snap.reset);
    assert_eq!(snap.offset, 5);
    assert_eq!(snap.data, b"hello");

    let ctrl1 = drop_tx_slot.lock().clone().unwrap();

    // 2. Duplicate frame (offset 5) -> MUST be dropped
    let dup = encode_terminal_output(session_id, runtime_id, 5, b"hello");
    ctrl1
        .send(ServerControl::SendMessage(Message::Binary(dup.into())))
        .unwrap();

    // 3. Partial overlap frame (offsets 3..11 = "lo world") -> MUST emit ONLY " world"
    let overlap = encode_terminal_output(session_id, runtime_id, 11, b"lo world");
    ctrl1
        .send(ServerControl::SendMessage(Message::Binary(overlap.into())))
        .unwrap();

    assert!(
        events
            .wait_for(Duration::from_secs(2), |e| !e.outputs.lock().is_empty())
            .await
    );
    {
        let outs = events.outputs.lock();
        assert_eq!(outs.len(), 1);
        assert_eq!(outs[0].offset, 11);
        assert_eq!(outs[0].data, b" world");
    }

    // 4. Byte gap frame (offsets 15..20, missing 11..15) -> auto-resync AttachTerminal { after: Some(11) }
    let gapped = encode_terminal_output(session_id, runtime_id, 20, b"fghij");
    ctrl1
        .send(ServerControl::SendMessage(Message::Binary(gapped.into())))
        .unwrap();

    assert!(
        events
            .wait_for(Duration::from_secs(2), |e| {
                e.snapshots
                    .lock()
                    .iter()
                    .any(|s| s.offset == 20 && !s.reset)
            })
            .await
    );
    assert_eq!(client.stream_last_offset(session_id, runtime_id), Some(20));

    // 5. Server sends TerminalResyncRequired -> client immediately sends AttachTerminal { after: None }
    let resync_ev = ServerMessage::Event(GatewayEvent::TerminalResyncRequired {
        host_id: "local".into(),
        session_id,
    });
    ctrl1
        .send(ServerControl::SendMessage(Message::Text(
            serde_json::to_string(&resync_ev).unwrap().into(),
        )))
        .unwrap();

    assert!(
        events
            .wait_for(Duration::from_secs(2), |e| {
                e.snapshots
                    .lock()
                    .iter()
                    .any(|s| s.offset == 30 && s.reset && s.cols == 100 && s.rows == 40)
            })
            .await
    );
    assert_eq!(client.stream_last_offset(session_id, runtime_id), Some(30));

    // 6. Force drop WS -> client enters Reconnecting with 30s backoff -> notify_network_changed()
    // cancels backoff immediately and reconnects + auto-resumes AttachTerminal { after: Some(30) }!
    ctrl1.send(ServerControl::ForceDrop).unwrap();
    assert!(
        events
            .wait_for(Duration::from_secs(2), |e| {
                e.states.lock().iter().any(|s| {
                    matches!(
                        s,
                        ConnectionState::Reconnecting {
                            next_retry_ms: 30_000,
                            ..
                        }
                    )
                })
            })
            .await
    );

    let reconnect_start = tokio::time::Instant::now();
    client.notify_network_changed();

    assert!(
        events
            .wait_for(Duration::from_secs(2), |e| {
                e.snapshots
                    .lock()
                    .iter()
                    .any(|s| s.offset == 35 && !s.reset && s.data == b"delta")
            })
            .await
    );
    assert!(
        reconnect_start.elapsed() < Duration::from_secs(2),
        "notify_network_changed() must cancel the 30s backoff immediately"
    );

    assert_eq!(
        *observed_attaches.lock(),
        vec![None, Some(11), None, Some(30)]
    );
    client.disconnect();
}

#[tokio::test]
async fn weak_network_write_terminal_never_replays_across_reconnect() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let session_id = Uuid::new_v4();
    let runtime_id = Uuid::new_v4();
    let received_writes: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let received_writes_bg = Arc::clone(&received_writes);
    let (allow_accept_tx, mut allow_accept_rx) = tokio::sync::watch::channel(false);
    let drop_on_next_write = Arc::new(AtomicUsize::new(0));
    let drop_on_next_write_bg = Arc::clone(&drop_on_next_write);

    tokio::spawn(async move {
        let mut conn_idx = 0usize;
        while let Ok((stream, _)) = listener.accept().await {
            conn_idx += 1;
            if conn_idx == 2 {
                // Hold the 2nd connection until the test finishes verifying offline write failures.
                let _ = allow_accept_rx.wait_for(|allowed| *allowed).await;
            }
            let writes = Arc::clone(&received_writes_bg);
            let drop_flag = Arc::clone(&drop_on_next_write_bg);
            tokio::spawn(async move {
                let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let (mut sink, mut reader) = ws.split();
                let Some(Ok(Message::Text(_))) = reader.next().await else {
                    return;
                };
                let hello = ServerMessage::Hello {
                    protocol_version: 1,
                    gateway_id: Uuid::new_v4(),
                    app_version: "0.1.74".to_string(),
                    device_name: "Pixel 9".to_string(),
                    permission_tier: PermissionTier::Full,
                    capabilities: vec![],
                };
                sink.send(Message::Text(serde_json::to_string(&hello).unwrap().into()))
                    .await
                    .unwrap();

                while let Some(Ok(Message::Text(txt))) = reader.next().await {
                    let msg: ClientMessage = serde_json::from_str(&txt).unwrap();
                    if let ClientMessage::Request(req) = msg {
                        if let GatewayCommand::WriteTerminal { data, .. } = req.command {
                            if drop_flag.swap(0, Ordering::SeqCst) == 1 {
                                // Simulate network drop mid-write before Ack!
                                let _ = sink.close().await;
                                return;
                            }
                            writes.lock().push(data);
                        }
                        let resp = ServerMessage::Response {
                            request_id: req.request_id,
                            outcome: ResponseOutcome::Ok {
                                payload: ResponsePayload::Ack,
                            },
                        };
                        let _ = sink
                            .send(Message::Text(serde_json::to_string(&resp).unwrap().into()))
                            .await;
                    }
                }
            });
        }
    });

    let events = Arc::new(RecordedEvents::default());
    let client = MobileClient::new_with_options(
        make_config(addr, "tok"),
        Box::new(TestListener {
            events: Arc::clone(&events),
        }),
        fast_loopback_options(),
    )
    .unwrap();

    client.connect().unwrap();
    assert!(
        events
            .wait_for(Duration::from_secs(2), |e| {
                e.states.lock().contains(&ConnectionState::Online)
            })
            .await
    );

    // 1. Online composer send works with bracketed paste + \r.
    client
        .send_composer_message_async(
            "local".into(),
            session_id.to_string(),
            runtime_id.to_string(),
            "status check".into(),
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        *received_writes.lock(),
        vec![b"\x1b[200~status check\x1b[201~\r".to_vec()]
    );

    // 2. Simulate connection drop mid-flight during a dangerous Ctrl+C write -> MUST fail explicitly.
    drop_on_next_write.store(1, Ordering::SeqCst);
    let inflight_err = client
        .write_terminal_async(
            "local".into(),
            session_id.to_string(),
            runtime_id.to_string(),
            vec![0x03],
        )
        .await
        .unwrap_err();
    assert!(matches!(
        inflight_err,
        MobileError::SendFailed { .. } | MobileError::NotConnected { .. }
    ));

    // Wait until client is no longer Online.
    assert!(
        events
            .wait_for(Duration::from_secs(2), |_| {
                client.connection_state() != ConnectionState::Online
            })
            .await
    );

    // 3. Writes while offline/reconnecting MUST fail immediately (never buffered!).
    let offline_err = client
        .write_terminal_async(
            "local".into(),
            session_id.to_string(),
            runtime_id.to_string(),
            b"rm -rf /\r".to_vec(),
        )
        .await
        .unwrap_err();
    assert!(matches!(offline_err, MobileError::NotConnected { .. }));

    let offline_composer_err = client
        .send_composer_message_async(
            "local".into(),
            session_id.to_string(),
            runtime_id.to_string(),
            "should never replay".into(),
            true,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        offline_composer_err,
        MobileError::NotConnected { .. }
    ));

    // 4. Allow reconnect to succeed -> verify ZERO buffered writes were replayed!
    let prev_online_count = events
        .states
        .lock()
        .iter()
        .filter(|s| **s == ConnectionState::Online)
        .count();
    let _ = allow_accept_tx.send(true);
    client.notify_network_changed();

    assert!(
        events
            .wait_for(Duration::from_secs(3), |e| {
                e.states
                    .lock()
                    .iter()
                    .filter(|s| **s == ConnectionState::Online)
                    .count()
                    > prev_online_count
            })
            .await
    );

    // Give a brief window to be 100% sure nothing replays asynchronously after Online.
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        *received_writes.lock(),
        vec![b"\x1b[200~status check\x1b[201~\r".to_vec()]
    );

    client.disconnect();
}

#[tokio::test]
async fn hosts_sessions_events_and_chunked_attachment_upload() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let project_id = Uuid::new_v4();
    let session_id = Uuid::new_v4();
    let runtime_id = Uuid::new_v4();

    let recorded_chunks: Arc<Mutex<Vec<RecordedChunk>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_chunks_bg = Arc::clone(&recorded_chunks);

    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut sink, mut reader) = ws.split();

        let Some(Ok(Message::Text(_))) = reader.next().await else {
            return;
        };
        let hello = ServerMessage::Hello {
            protocol_version: 1,
            gateway_id: Uuid::new_v4(),
            app_version: "0.1.74".to_string(),
            device_name: "Pixel 9".to_string(),
            permission_tier: PermissionTier::Full,
            capabilities: vec!["terminal_attachments".to_string()],
        };
        sink.send(Message::Text(serde_json::to_string(&hello).unwrap().into()))
            .await
            .unwrap();

        let mut received_so_far: u64 = 0;

        while let Some(Ok(Message::Text(txt))) = reader.next().await {
            let msg: ClientMessage = serde_json::from_str(&txt).unwrap();
            if let ClientMessage::Request(req) = msg {
                let payload = match req.command {
                    GatewayCommand::ListHosts => ResponsePayload::Hosts {
                        hosts: vec![HostSummary {
                            id: "local".into(),
                            name: "Workstation".into(),
                            kind: HostKind::Local,
                            state: HostConnectionState::Connected,
                            saved: true,
                            allowed: true,
                            projects: vec![HostProjectSummary {
                                id: project_id,
                                name: "waku".into(),
                            }],
                        }],
                    },
                    GatewayCommand::ListSessions { .. } => ResponsePayload::Sessions {
                        sessions: vec![SessionSummary {
                            host_id: "local".into(),
                            project_id: Some(project_id),
                            project_name: Some("waku".into()),
                            session_id,
                            runtime_id,
                            cwd_display: "waku".into(),
                            title: Some("claude".into()),
                            group_label: Some("Tab 1 · 1/2".into()),
                            exited: false,
                            needs_attention: false,
                            failed_exit_code: None,
                            last_activity_at: Some(1_700_000_000),
                            last_output_preview: Some("Ready".into()),
                            desktop_viewing: true,
                        }],
                    },
                    GatewayCommand::StageTerminalAttachment {
                        batch_id,
                        offset,
                        total_bytes,
                        data,
                        ..
                    } => {
                        assert!(data.len() <= ATTACHMENT_CHUNK_BYTES);
                        recorded_chunks_bg.lock().push(RecordedChunk {
                            batch_id,
                            offset,
                            total_bytes,
                            len: data.len(),
                        });
                        received_so_far += data.len() as u64;
                        let complete = received_so_far == total_bytes;
                        ResponsePayload::AttachmentStaged {
                            complete,
                            staged_path: complete
                                .then(|| "/tmp/waku-paste/screenshot.png".to_string()),
                            received_bytes: received_so_far,
                        }
                    }
                    _ => ResponsePayload::Ack,
                };
                let resp = ServerMessage::Response {
                    request_id: req.request_id,
                    outcome: ResponseOutcome::Ok { payload },
                };
                sink.send(Message::Text(serde_json::to_string(&resp).unwrap().into()))
                    .await
                    .unwrap();

                if received_so_far > 0 {
                    // Emit a push attention event to verify listener dispatch & cache update.
                    let ev = ServerMessage::Event(GatewayEvent::SessionAttention {
                        host_id: "local".into(),
                        session_id,
                        kind: AttentionKind::Notification,
                        summary: Some("Approval requested".into()),
                    });
                    let _ = sink
                        .send(Message::Text(serde_json::to_string(&ev).unwrap().into()))
                        .await;
                }
            }
        }
    });

    let events = Arc::new(RecordedEvents::default());
    let client = MobileClient::new_with_options(
        make_config(addr, "tok"),
        Box::new(TestListener {
            events: Arc::clone(&events),
        }),
        fast_loopback_options(),
    )
    .unwrap();

    client.connect().unwrap();
    assert!(
        events
            .wait_for(Duration::from_secs(2), |e| {
                e.states.lock().contains(&ConnectionState::Online)
            })
            .await
    );

    let hosts = client.list_hosts_async().await.unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].projects[0].id, project_id.to_string());
    assert_eq!(client.cached_hosts().len(), 1);

    let sessions = client.list_sessions_async(None).await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].group_label.as_deref(), Some("Tab 1 · 1/2"));

    // Oversized attachment (> 20 MiB) rejected before hitting network.
    let too_big = client
        .stage_terminal_attachment_async(
            "local".into(),
            "huge.bin".into(),
            vec![0u8; (MAX_ATTACHMENT_BYTES as usize) + 1],
        )
        .await
        .unwrap_err();
    assert!(matches!(too_big, MobileError::AttachmentTooLarge { .. }));

    // 600 KiB upload -> 3 chunks (256 KiB, 256 KiB, 88 KiB).
    let payload = vec![0xABu8; 600 * 1024];
    let staged = client
        .stage_terminal_attachment_async("local".into(), "screenshot.png".into(), payload)
        .await
        .unwrap();
    assert!(staged.complete);
    assert_eq!(
        staged.staged_path.as_deref(),
        Some("/tmp/waku-paste/screenshot.png")
    );
    assert_eq!(staged.received_bytes, 600 * 1024);

    let chunks = recorded_chunks.lock().clone();
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].offset, 0);
    assert_eq!(chunks[0].len, 256 * 1024);
    assert_eq!(chunks[1].offset, 256 * 1024);
    assert_eq!(chunks[1].len, 256 * 1024);
    assert_eq!(chunks[2].offset, 512 * 1024);
    assert_eq!(chunks[2].len, 88 * 1024);
    assert_eq!(chunks[0].total_bytes, 600 * 1024);
    assert_eq!(chunks[0].batch_id, chunks[1].batch_id);
    assert_eq!(chunks[1].batch_id, chunks[2].batch_id);

    // Wait for SessionAttention push event and verify cached session updated.
    assert!(
        events
            .wait_for(Duration::from_secs(2), |e| !e.attentions.lock().is_empty())
            .await
    );
    assert!(client.cached_sessions()[0].needs_attention);

    client.disconnect();
}
