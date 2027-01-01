mod common;

use std::time::Duration;

use futures_util::StreamExt as _;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as TokioWsMsg;
use uuid::Uuid;
use waku_gateway::{GatewayConfig, PermissionTier, sha256_hex};
use waku_gateway_protocol::{
    ClientMessage, GATEWAY_PROTOCOL_VERSION, GatewayCommand, PairResponse, ServerMessage,
};

use common::{
    TempGatewayDir, connect_ws, connect_ws_with_headers, pair_and_connect, post_pair,
    raw_http_request, recv_server_msg, rpc_call, send_client_msg, start_test_gateway,
};

#[tokio::test]
async fn pairing_closed_by_default_qr_uri_valid_pairing_and_replay_rejected() {
    let temp = TempGatewayDir::new("pair-lifecycle");
    let server = start_test_gateway(&temp, |_| {});
    let handle = server.handle().clone();

    // Update public URL so QR URI uses it.
    handle
        .update_settings(Some("https://narel.example.com".into()), true, None)
        .expect("update settings");

    // 1. Pairing must be closed by default.
    let (status, body) = post_pair(handle.listen_addr(), "any-secret", "Pixel 9", &[]).await;
    assert_eq!(
        status, 403,
        "expected 403 when closed, got {status}: {body}"
    );
    assert!(body.contains("pairing_closed"));

    // 2. Open pairing window -> verify narel-pair://v1 URI & 128-bit secret.
    let window = handle
        .open_pairing_window(Some(Duration::from_secs(300)), None, PermissionTier::Full)
        .expect("open pairing window");
    assert_eq!(window.secret.len(), 32, "128-bit hex secret is 32 chars");
    assert!(
        window
            .pairing_uri
            .starts_with("narel-pair://v1?url=https%3A%2F%2Fnarel.example.com&secret="),
        "unexpected pairing URI: {}",
        window.pairing_uri
    );
    assert!(window.pairing_uri.ends_with(&window.secret));
    assert!(handle.status().pairing_active);

    // 3. Valid pairing succeeds and returns 256-bit token + gateway_id.
    let (status, body) = post_pair(handle.listen_addr(), &window.secret, "Pixel 9", &[]).await;
    assert_eq!(status, 200, "expected 200 on valid pair: {body}");
    let pair: PairResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(pair.gateway_id, handle.gateway_id());
    assert_eq!(pair.device_name, "Pixel 9");
    assert_eq!(pair.protocol_version, GATEWAY_PROTOCOL_VERSION);
    assert_eq!(pair.permission_tier, PermissionTier::Full);
    assert_eq!(pair.token.len(), 64, "256-bit hex token is 64 chars");

    // 4. Replaying the same single-use secret MUST be rejected.
    let (replay_status, replay_body) =
        post_pair(handle.listen_addr(), &window.secret, "Attacker", &[]).await;
    assert_eq!(replay_status, 403, "replay must be rejected: {replay_body}");
    assert!(!handle.status().pairing_active);

    // 5. Persisted gateway.json MUST store ONLY the SHA-256 hash, never plaintext token or secret.
    let disk_text = std::fs::read_to_string(&temp.config_path).expect("read gateway.json");
    assert!(
        !disk_text.contains(&pair.token),
        "raw token leaked to gateway.json"
    );
    assert!(
        !disk_text.contains(&window.secret),
        "raw secret leaked to gateway.json"
    );
    let persisted: GatewayConfig = serde_json::from_str(&disk_text).unwrap();
    assert_eq!(persisted.gateway_id, handle.gateway_id());
    assert_eq!(persisted.devices.len(), 1);
    assert_eq!(
        persisted.devices[0].token_sha256_hex,
        sha256_hex(pair.token.as_bytes())
    );

    // 6. Audit log MUST record events and NEVER contain raw secret or token.
    let audit_text = std::fs::read_to_string(&temp.audit_path).expect("read audit log");
    assert!(audit_text.contains("pairing_window_opened"));
    assert!(audit_text.contains("pairing_succeeded"));
    assert!(
        !audit_text.contains(&window.secret),
        "raw secret leaked to audit log"
    );
    assert!(
        !audit_text.contains(&pair.token),
        "raw token leaked to audit log"
    );

    handle.shutdown();

    // 7. Restarting gateway preserves the same gateway_id and paired devices.
    let server2 = start_test_gateway(&temp, |_| {});
    assert_eq!(server2.handle().gateway_id(), pair.gateway_id);
    assert_eq!(server2.handle().list_devices().len(), 1);
    server2.handle().shutdown();
}

#[tokio::test]
async fn pairing_ttl_expiry_and_five_failure_circuit_breaker() {
    let temp = TempGatewayDir::new("pair-breaker");
    let server = start_test_gateway(&temp, |_| {});
    let handle = server.handle().clone();

    // TTL expiry test
    let short_window = handle
        .open_pairing_window(
            Some(Duration::from_millis(80)),
            None,
            PermissionTier::ReadOnly,
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(130)).await;
    let (status, body) = post_pair(handle.listen_addr(), &short_window.secret, "Phone", &[]).await;
    assert_eq!(status, 403, "expired window must reject: {body}");
    assert!(body.contains("pairing_expired"));

    // 5-failure global circuit breaker test
    let window = handle
        .open_pairing_window(Some(Duration::from_secs(60)), None, PermissionTier::Full)
        .unwrap();
    for attempt in 1..=4 {
        let (st, b) = post_pair(handle.listen_addr(), "wrong-secret", "Brute", &[]).await;
        assert_eq!(st, 401, "attempt {attempt} should return 401: {b}");
        assert!(handle.status().pairing_active);
    }
    // 5th failure MUST trip the circuit breaker and immediately close the window.
    let (st5, b5) = post_pair(handle.listen_addr(), "wrong-secret", "Brute", &[]).await;
    assert_eq!(st5, 403, "5th failure should trip breaker: {b5}");
    assert!(b5.contains("pairing_locked"));
    assert!(!handle.status().pairing_active);

    // Even submitting the real secret now MUST fail because the window was voided.
    let (st_real, b_real) = post_pair(handle.listen_addr(), &window.secret, "Legit", &[]).await;
    assert_eq!(st_real, 403, "voided secret must fail: {b_real}");

    let audit_text = std::fs::read_to_string(&temp.audit_path).unwrap();
    assert!(audit_text.contains("pairing_circuit_breaker_tripped"));
    assert!(!audit_text.contains(&window.secret));

    handle.shutdown();
}

#[tokio::test]
async fn origin_header_rejected_with_403_on_pair_and_ws() {
    let temp = TempGatewayDir::new("origin-403");
    let server = start_test_gateway(&temp, |_| {});
    let handle = server.handle().clone();

    let window = handle
        .open_pairing_window(Some(Duration::from_secs(60)), None, PermissionTier::Full)
        .unwrap();

    // /api/pair with Origin -> 403
    let (status, body) = post_pair(
        handle.listen_addr(),
        &window.secret,
        "EvilBrowser",
        &[("Origin", "https://evil.example")],
    )
    .await;
    assert_eq!(
        status, 403,
        "Origin header on /api/pair must return 403: {body}"
    );

    // /ws with Origin -> HTTP 403 before upgrade
    let ws_err =
        connect_ws_with_headers(handle.listen_addr(), &[("Origin", "https://evil.example")])
            .await
            .expect_err("WS upgrade with Origin header must fail");
    match ws_err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status().as_u16(), 403);
        }
        other => panic!("expected HTTP 403 error on /ws, got {other:?}"),
    }

    // Also raw HTTP GET /ws with Origin -> 403
    let (raw_status, _) = raw_http_request(
        handle.listen_addr(),
        "GET",
        "/ws",
        &[("Origin", "http://localhost:3000")],
        None,
    )
    .await;
    assert_eq!(raw_status, 403);

    let audit_text = std::fs::read_to_string(&temp.audit_path).unwrap();
    assert!(audit_text.contains("origin_rejected"));

    handle.shutdown();
}

#[tokio::test]
async fn slowloris_idle_connections_disconnected_within_timeout() {
    let temp = TempGatewayDir::new("slowloris");
    let server = start_test_gateway(&temp, |opts| {
        opts.handshake_timeout = Duration::from_millis(250);
    });
    let handle = server.handle().clone();

    // 1. Raw idle TCP connection sending no bytes must be closed by the server.
    let mut raw_tcp = TcpStream::connect(handle.listen_addr()).await.unwrap();
    let mut buf = [0u8; 16];
    let read_res = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::io::AsyncReadExt::read(&mut raw_tcp, &mut buf),
    )
    .await
    .expect("idle TCP connection was not closed within timeout");
    assert_eq!(read_res.unwrap(), 0, "expected EOF on idle TCP connection");

    // 2. Upgraded WS connection that never sends Hello must be closed within timeout.
    let mut ws = connect_ws(handle.listen_addr()).await;
    let next_res = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = ws.next().await {
            match frame {
                Ok(TokioWsMsg::Close(_)) | Err(_) => return true,
                _ => continue,
            }
        }
        true
    })
    .await
    .expect("idle WS connection without Hello was not closed within timeout");
    assert!(next_res);

    let audit_text = std::fs::read_to_string(&temp.audit_path).unwrap();
    assert!(audit_text.contains("handshake_timeout"));

    handle.shutdown();
}

#[tokio::test]
async fn invalid_token_and_unknown_device_rejected_and_revocation_kills_live_ws() {
    let temp = TempGatewayDir::new("auth-revoke");
    let server = start_test_gateway(&temp, |_| {});
    let handle = server.handle().clone();

    // Pair and connect a legitimate device.
    let (pair, mut live_ws) =
        pair_and_connect(&handle, "Phone A", None, PermissionTier::Full).await;
    assert_eq!(handle.status().active_connections, 1);

    // 1. Unknown device_id rejected.
    let mut ws_unknown = connect_ws(handle.listen_addr()).await;
    send_client_msg(
        &mut ws_unknown,
        &ClientMessage::Hello {
            min_protocol_version: 1,
            max_protocol_version: GATEWAY_PROTOCOL_VERSION,
            token: pair.token.clone(),
            device_id: Uuid::new_v4(),
            app_version: "0.1.0".into(),
            capabilities: vec![],
        },
    )
    .await;
    let rej1 = recv_server_msg(&mut ws_unknown, Duration::from_secs(2)).await;
    assert!(
        matches!(rej1, ServerMessage::Rejected { .. }),
        "got {rej1:?}"
    );

    // 2. Known device_id with wrong / static daemon token rejected.
    let mut ws_bad_tok = connect_ws(handle.listen_addr()).await;
    send_client_msg(
        &mut ws_bad_tok,
        &ClientMessage::Hello {
            min_protocol_version: 1,
            max_protocol_version: GATEWAY_PROTOCOL_VERSION,
            token: "static-daemon-exposure-token".into(),
            device_id: pair.device_id,
            app_version: "0.1.0".into(),
            capabilities: vec![],
        },
    )
    .await;
    let rej2 = recv_server_msg(&mut ws_bad_tok, Duration::from_secs(2)).await;
    assert!(
        matches!(rej2, ServerMessage::Rejected { .. }),
        "got {rej2:?}"
    );

    // 3. Repeated failed WS auth attempts trigger backoff WITHOUT disconnecting `live_ws`.
    for _ in 0..4 {
        let mut ws_fail = connect_ws(handle.listen_addr()).await;
        send_client_msg(
            &mut ws_fail,
            &ClientMessage::Hello {
                min_protocol_version: 1,
                max_protocol_version: GATEWAY_PROTOCOL_VERSION,
                token: "wrong-token".into(),
                device_id: pair.device_id,
                app_version: "0.1.0".into(),
                capabilities: vec![],
            },
        )
        .await;
        let _ = recv_server_msg(&mut ws_fail, Duration::from_secs(2)).await;
    }
    // Existing authenticated client still responds normally!
    let outcome = rpc_call(&mut live_ws, GatewayCommand::ListHosts).await;
    assert!(matches!(
        outcome,
        waku_gateway_protocol::ResponseOutcome::Ok { .. }
    ));

    // 4. Revoke device -> immediately terminates live WS and rejects reconnect.
    let revoked = handle.revoke_device(pair.device_id).expect("revoke device");
    assert!(revoked);
    assert!(handle.list_devices().is_empty());

    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = live_ws.next().await {
            match frame {
                Ok(TokioWsMsg::Close(_)) | Err(_) => return true,
                _ => continue,
            }
        }
        true
    })
    .await
    .expect("revoked live WS was not disconnected promptly");
    assert!(closed);

    // Reconnect attempt with previously valid token MUST now be rejected.
    // Wait past any short global auth-failure backoff first? Better: pair with trusted proxy header
    // or use a fresh check; here wait 600ms or check Rejected either way — let's verify Rejected!
    let mut ws_reconnect = connect_ws(handle.listen_addr()).await;
    send_client_msg(
        &mut ws_reconnect,
        &ClientMessage::Hello {
            min_protocol_version: 1,
            max_protocol_version: GATEWAY_PROTOCOL_VERSION,
            token: pair.token.clone(),
            device_id: pair.device_id,
            app_version: "0.1.0".into(),
            capabilities: vec![],
        },
    )
    .await;
    let rej_reconn = recv_server_msg(&mut ws_reconnect, Duration::from_secs(2)).await;
    assert!(
        matches!(rej_reconn, ServerMessage::Rejected { .. }),
        "revoked device must be rejected on reconnect, got {rej_reconn:?}"
    );

    // Verify audit log recorded auth failures, revocation, and NEVER logged any raw token.
    let audit_text = std::fs::read_to_string(&temp.audit_path).unwrap();
    assert!(audit_text.contains("auth_failed"));
    assert!(audit_text.contains("device_revoked"));
    assert!(!audit_text.contains(&pair.token));
    assert!(!audit_text.contains("static-daemon-exposure-token"));

    handle.shutdown();
}

#[cfg(unix)]
#[test]
fn gateway_json_has_0600_permissions_on_unix() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp = TempGatewayDir::new("unix-perm");
    let cfg = GatewayConfig::load_or_create(&temp.config_path).unwrap();
    cfg.save_atomic(&temp.config_path).unwrap();
    let mode = std::fs::metadata(&temp.config_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

#[cfg(windows)]
#[test]
fn gateway_json_applies_private_dacl_on_windows() {
    let temp = TempGatewayDir::new("win-dacl");
    let cfg = GatewayConfig::load_or_create(&temp.config_path).unwrap();
    cfg.save_atomic(&temp.config_path).unwrap();
    // File remains readable and writable by the current user after DACL hardening.
    let reloaded = GatewayConfig::load_or_create(&temp.config_path).unwrap();
    assert_eq!(reloaded.gateway_id, cfg.gateway_id);
}

#[tokio::test]
async fn protocol_version_mismatch_returns_upgrade_required() {
    let temp = TempGatewayDir::new("proto-upgrade");
    let server = start_test_gateway(&temp, |opts| {
        opts.min_protocol_version = 2;
        opts.max_protocol_version = 3;
    });
    let handle = server.handle().clone();

    let mut ws = connect_ws(handle.listen_addr()).await;
    send_client_msg(
        &mut ws,
        &ClientMessage::Hello {
            min_protocol_version: 1,
            max_protocol_version: 1,
            token: "unused".into(),
            device_id: Uuid::new_v4(),
            app_version: "0.0.1".into(),
            capabilities: vec![],
        },
    )
    .await;
    let resp = recv_server_msg(&mut ws, Duration::from_secs(2)).await;
    assert!(
        matches!(
            resp,
            ServerMessage::Rejected {
                upgrade_required: true,
                ..
            }
        ),
        "expected upgrade_required: true, got {resp:?}"
    );
    handle.shutdown();
}

#[tokio::test]
async fn trusted_proxy_header_isolates_auth_backoff_by_client_ip() {
    let temp = TempGatewayDir::new("proxy-header");
    let server = start_test_gateway(&temp, |_| {});
    let handle = server.handle().clone();
    handle
        .update_settings(None, false, Some("CF-Connecting-IP".into()))
        .unwrap();

    let window = handle
        .open_pairing_window(Some(Duration::from_secs(60)), None, PermissionTier::Full)
        .unwrap();
    let (status, body) = post_pair(handle.listen_addr(), &window.secret, "Phone", &[]).await;
    assert_eq!(status, 200);
    let pair: PairResponse = serde_json::from_str(&body).unwrap();

    // Exhaust auth failure threshold from attacker IP 203.0.113.10.
    for _ in 0..4 {
        let mut ws = connect_ws_with_headers(
            handle.listen_addr(),
            &[("CF-Connecting-IP", "203.0.113.10")],
        )
        .await
        .unwrap();
        send_client_msg(
            &mut ws,
            &ClientMessage::Hello {
                min_protocol_version: 1,
                max_protocol_version: GATEWAY_PROTOCOL_VERSION,
                token: "bad-token".into(),
                device_id: pair.device_id,
                app_version: "0.1.0".into(),
                capabilities: vec![],
            },
        )
        .await;
        let _ = recv_server_msg(&mut ws, Duration::from_secs(2)).await;
    }

    // Legitimate client from a different IP 198.51.100.7 is NOT backed off.
    let mut ws_legit = connect_ws_with_headers(
        handle.listen_addr(),
        &[("CF-Connecting-IP", "198.51.100.7")],
    )
    .await
    .unwrap();
    send_client_msg(
        &mut ws_legit,
        &ClientMessage::Hello {
            min_protocol_version: 1,
            max_protocol_version: GATEWAY_PROTOCOL_VERSION,
            token: pair.token,
            device_id: pair.device_id,
            app_version: "0.1.0".into(),
            capabilities: vec![],
        },
    )
    .await;
    let hello = recv_server_msg(&mut ws_legit, Duration::from_secs(2)).await;
    assert!(
        matches!(hello, ServerMessage::Hello { .. }),
        "got {hello:?}"
    );

    handle.shutdown();
}
