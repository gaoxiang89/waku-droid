mod common;

use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite::Message as TokioWsMsg;
use uuid::Uuid;
use waku_gateway::{
    AttentionKind, DesktopTerminalMeta, GatewayCatalog, GatewayControlCommand, HostCatalogEntry,
    HostConnectionState, HostKind, PermissionTier, ProjectCatalogEntry, ResizeController,
};
use waku_gateway_protocol::{
    BinaryFrame, ClientMessage, ERR_HOST_NOT_ALLOWED, ERR_PROJECT_NOT_FOUND, ERR_QUOTA_EXCEEDED,
    ERR_READ_ONLY, ERR_UNSUPPORTED_COMMAND, GatewayCommand, GatewayEvent, GatewayRequest,
    ResponseOutcome, ResponsePayload, ServerMessage, decode_binary_frame,
};

use common::{
    MockDaemon, TempGatewayDir, catalog_with_host, pair_and_connect, recv_server_msg, rpc_call,
    rpc_call_with_events, start_test_gateway, unwrap_ok_payload, wait_for_event,
};

#[tokio::test]
async fn read_only_tier_enforces_whitelist_and_allows_reads() {
    let temp = TempGatewayDir::new("readonly");
    let daemon = MockDaemon::start();
    let client = daemon.connect_client();
    let project_id = Uuid::new_v4();
    let (session_id, runtime_id) = daemon.add_terminal(PathBuf::from("/proj/app"), 80, 24, b"hi");

    let server = start_test_gateway(&temp, |_| {});
    let handle = server.handle().clone();
    handle.update_catalog(catalog_with_host(
        "local",
        Some(client.clone()),
        vec![ProjectCatalogEntry {
            id: project_id,
            name: "app".into(),
            root: PathBuf::from("/proj/app"),
        }],
    ));

    let (_pair, mut ws) = pair_and_connect(&handle, "Viewer", None, PermissionTier::ReadOnly).await;

    // Allowed in ReadOnly: ListHosts, ListSessions, AckSessionAttention, AttachTerminal, DetachTerminal.
    assert!(matches!(
        unwrap_ok_payload(rpc_call(&mut ws, GatewayCommand::ListHosts).await),
        ResponsePayload::Hosts { hosts } if hosts.len() == 1
    ));
    assert!(matches!(
        unwrap_ok_payload(rpc_call(&mut ws, GatewayCommand::ListSessions { host_id: None }).await),
        ResponsePayload::Sessions { sessions } if sessions.len() == 1
    ));
    assert!(matches!(
        unwrap_ok_payload(
            rpc_call(
                &mut ws,
                GatewayCommand::AckSessionAttention {
                    host_id: "local".into(),
                    session_id,
                }
            )
            .await
        ),
        ResponsePayload::Ack
    ));
    assert_eq!(
        handle
            .control_receiver()
            .recv_timeout(Duration::from_secs(1))
            .unwrap(),
        GatewayControlCommand::AckSessionAttention {
            host_id: "local".into(),
            session_id,
        }
    );
    assert!(matches!(
        unwrap_ok_payload(
            rpc_call(
                &mut ws,
                GatewayCommand::AttachTerminal {
                    host_id: "local".into(),
                    session_id,
                    runtime_id,
                    after: None,
                }
            )
            .await
        ),
        ResponsePayload::TerminalSnapshot { .. }
    ));
    assert!(matches!(
        unwrap_ok_payload(
            rpc_call(
                &mut ws,
                GatewayCommand::DetachTerminal {
                    host_id: "local".into(),
                    session_id,
                }
            )
            .await
        ),
        ResponsePayload::Ack
    ));

    // Blocked in ReadOnly: WriteTerminal, OpenTerminal, CloseTerminal, ResizeTerminal,
    // StageTerminalAttachment, ReconnectHost.
    let blocked_commands = vec![
        GatewayCommand::Agent {
            host_id: "local".into(),
            request: serde_json::json!({"action":"list"}),
        },
        GatewayCommand::WriteTerminal {
            host_id: "local".into(),
            session_id,
            runtime_id,
            data: b"rm -rf /\n".to_vec(),
        },
        GatewayCommand::OpenTerminal {
            project_id,
            cols: 80,
            rows: 24,
        },
        GatewayCommand::CloseTerminal {
            host_id: "local".into(),
            session_id,
            runtime_id,
        },
        GatewayCommand::ResizeTerminal {
            host_id: "local".into(),
            session_id,
            runtime_id,
            cols: 40,
            rows: 20,
            takeover: true,
        },
        GatewayCommand::StageTerminalAttachment {
            host_id: "local".into(),
            batch_id: Uuid::new_v4(),
            file_name: "shot.png".into(),
            offset: 0,
            total_bytes: 4,
            data: vec![1, 2, 3, 4],
        },
        GatewayCommand::ReconnectHost {
            host_id: "local".into(),
        },
    ];

    for cmd in blocked_commands {
        match rpc_call(&mut ws, cmd).await {
            ResponseOutcome::Error { error } => {
                assert_eq!(error.code.as_deref(), Some(ERR_READ_ONLY));
            }
            ResponseOutcome::Ok { payload } => {
                panic!("ReadOnly command should have been blocked, got {payload:?}");
            }
        }
    }

    // Verify daemon never received any write or resize.
    let term = daemon
        .state
        .lock()
        .terminals
        .get(&session_id)
        .unwrap()
        .clone();
    assert!(term.writes.is_empty());
    assert!(term.resizes.is_empty());

    let audit_text = std::fs::read_to_string(&temp.audit_path).unwrap();
    assert!(audit_text.contains("permission_denied"));

    handle.shutdown();
}

#[tokio::test]
async fn host_isolation_unknown_project_forbidden_commands_and_attachment_quotas() {
    let temp = TempGatewayDir::new("policy-quota");
    let daemon = MockDaemon::start();
    let client = daemon.connect_client();
    let allowed_proj = Uuid::new_v4();
    let forbidden_proj = Uuid::new_v4();

    let server = start_test_gateway(&temp, |opts| {
        opts.max_single_attachment_bytes = 1024;
        opts.hourly_attachment_quota_bytes = 1500;
    });
    let handle = server.handle().clone();

    handle.update_catalog(GatewayCatalog {
        hosts: vec![
            HostCatalogEntry {
                id: "local".into(),
                name: "Local".into(),
                kind: HostKind::Local,
                state: HostConnectionState::Connected,
                saved: true,
                client: Some(client.clone()),
                projects: vec![ProjectCatalogEntry {
                    id: allowed_proj,
                    name: "local-proj".into(),
                    root: PathBuf::from("/local/proj"),
                }],
            },
            HostCatalogEntry {
                id: "ssh:prod".into(),
                name: "Prod".into(),
                kind: HostKind::Ssh,
                state: HostConnectionState::Connected,
                saved: true,
                client: Some(client.clone()),
                projects: vec![ProjectCatalogEntry {
                    id: forbidden_proj,
                    name: "prod-proj".into(),
                    root: PathBuf::from("/prod/proj"),
                }],
            },
        ],
        terminals: Vec::new(),
    });

    // Restrict device to ONLY "local".
    let (pair, mut ws) = pair_and_connect(
        &handle,
        "RestrictedPhone",
        Some(vec!["local".into()]),
        PermissionTier::Full,
    )
    .await;

    // 1. ListHosts returns ONLY authorized host.
    match unwrap_ok_payload(rpc_call(&mut ws, GatewayCommand::ListHosts).await) {
        ResponsePayload::Hosts { hosts } => {
            assert_eq!(hosts.len(), 1);
            assert_eq!(hosts[0].id, "local");
            assert!(hosts[0].allowed);
        }
        other => panic!("unexpected {other:?}"),
    }

    // The gateway, not the phone, supplies storage ownership and process cwd.
    let send = serde_json::json!({
        "action": "send", "id": Uuid::new_v4(), "projectId": allowed_proj,
        "messageId": Uuid::new_v4(), "provider":"agy", "text":"hello",
    });
    let payload = unwrap_ok_payload(
        rpc_call(
            &mut ws,
            GatewayCommand::Agent {
                host_id: "local".into(),
                request: send.clone(),
            },
        )
        .await,
    );
    let ResponsePayload::Agent { result } = payload else {
        panic!()
    };
    assert_eq!(result["owner"], pair.device_id.to_string());
    assert_eq!(result["root"], "/local/proj");
    assert_eq!(result["request"]["messageId"], send["messageId"]);

    // 2. Unauthorized host access rejected.
    for (host_id, request, expected) in [
        (
            "ssh:prod",
            serde_json::json!({"action":"list"}),
            ERR_HOST_NOT_ALLOWED,
        ),
        (
            "local",
            serde_json::json!({"action":"project","projectId":forbidden_proj}),
            ERR_PROJECT_NOT_FOUND,
        ),
        (
            "local",
            serde_json::json!({"action":"list","owner":Uuid::new_v4()}),
            waku_gateway_protocol::ERR_INVALID_ARGUMENT,
        ),
    ] {
        let result = rpc_call(
            &mut ws,
            GatewayCommand::Agent {
                host_id: host_id.into(),
                request,
            },
        )
        .await;
        assert!(
            matches!(&result, ResponseOutcome::Error { error } if error.code.as_deref()==Some(expected)),
            "{result:?}"
        );
    }
    let err = rpc_call(
        &mut ws,
        GatewayCommand::ListSessions {
            host_id: Some("ssh:prod".into()),
        },
    )
    .await;
    assert!(
        matches!(err, ResponseOutcome::Error { ref error } if error.code.as_deref() == Some(ERR_HOST_NOT_ALLOWED)),
        "got {err:?}"
    );

    // 3. OpenTerminal for project on unauthorized host rejected.
    let err = rpc_call(
        &mut ws,
        GatewayCommand::OpenTerminal {
            project_id: forbidden_proj,
            cols: 80,
            rows: 24,
        },
    )
    .await;
    assert!(
        matches!(err, ResponseOutcome::Error { ref error } if error.code.as_deref() == Some(ERR_HOST_NOT_ALLOWED)),
        "got {err:?}"
    );

    // 4. OpenTerminal for unknown project_id rejected.
    let err = rpc_call(
        &mut ws,
        GatewayCommand::OpenTerminal {
            project_id: Uuid::new_v4(),
            cols: 80,
            rows: 24,
        },
    )
    .await;
    assert!(
        matches!(err, ResponseOutcome::Error { ref error } if error.code.as_deref() == Some(ERR_PROJECT_NOT_FOUND)),
        "got {err:?}"
    );

    // 5. Unknown/forbidden command (e.g. WorkspaceOperation or Shutdown) rejected with ERR_UNSUPPORTED_COMMAND.
    let err = rpc_call(&mut ws, GatewayCommand::Unknown).await;
    assert!(
        matches!(err, ResponseOutcome::Error { ref error } if error.code.as_deref() == Some(ERR_UNSUPPORTED_COMMAND)),
        "got {err:?}"
    );

    // 6. Single-file attachment > limit rejected with ERR_QUOTA_EXCEEDED.
    let err = rpc_call(
        &mut ws,
        GatewayCommand::StageTerminalAttachment {
            host_id: "local".into(),
            batch_id: Uuid::new_v4(),
            file_name: "huge.png".into(),
            offset: 0,
            total_bytes: 2048,
            data: vec![0u8; 512],
        },
    )
    .await;
    assert!(
        matches!(err, ResponseOutcome::Error { ref error } if error.code.as_deref() == Some(ERR_QUOTA_EXCEEDED)),
        "got {err:?}"
    );

    // 7. Valid 2-chunk attachment succeeds and stages on daemon.
    let batch1 = Uuid::new_v4();
    let part1 = unwrap_ok_payload(
        rpc_call(
            &mut ws,
            GatewayCommand::StageTerminalAttachment {
                host_id: "local".into(),
                batch_id: batch1,
                file_name: "screen.png".into(),
                offset: 0,
                total_bytes: 1000,
                data: vec![7u8; 600],
            },
        )
        .await,
    );
    assert_eq!(
        part1,
        ResponsePayload::AttachmentStaged {
            complete: false,
            staged_path: None,
            received_bytes: 600,
        }
    );
    let part2 = unwrap_ok_payload(
        rpc_call(
            &mut ws,
            GatewayCommand::StageTerminalAttachment {
                host_id: "local".into(),
                batch_id: batch1,
                file_name: "screen.png".into(),
                offset: 600,
                total_bytes: 1000,
                data: vec![9u8; 400],
            },
        )
        .await,
    );
    match part2 {
        ResponsePayload::AttachmentStaged {
            complete,
            staged_path,
            received_bytes,
        } => {
            assert!(complete);
            assert_eq!(received_bytes, 1000);
            assert!(staged_path.unwrap().contains("screen.png"));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(daemon.state.lock().staged_files.len(), 1);
    assert_eq!(daemon.state.lock().staged_files[0].2.len(), 1000);

    // 8. Second upload exceeding the 1500-byte hourly quota MUST fail with ERR_QUOTA_EXCEEDED.
    let err = rpc_call(
        &mut ws,
        GatewayCommand::StageTerminalAttachment {
            host_id: "local".into(),
            batch_id: Uuid::new_v4(),
            file_name: "second.png".into(),
            offset: 0,
            total_bytes: 600,
            data: vec![1u8; 600],
        },
    )
    .await;
    assert!(
        matches!(err, ResponseOutcome::Error { ref error } if error.code.as_deref() == Some(ERR_QUOTA_EXCEEDED)),
        "got {err:?}"
    );

    let audit_text = std::fs::read_to_string(&temp.audit_path).unwrap();
    assert!(audit_text.contains("quota_exceeded"));

    handle.shutdown();
}

#[tokio::test]
async fn end_to_end_streaming_coalescing_resize_coordination_and_list_sessions_merge() {
    let temp = TempGatewayDir::new("e2e-stream");
    let daemon = MockDaemon::start();
    let client = daemon.connect_client();

    let proj_id = Uuid::new_v4();
    let (desktop_sid, desktop_rid) =
        daemon.add_terminal(PathBuf::from("/work/repo"), 120, 40, b"initial> ");

    let server = start_test_gateway(&temp, |opts| {
        opts.output_coalesce_interval = Duration::from_millis(35);
    });
    let handle = server.handle().clone();

    handle.update_catalog(GatewayCatalog {
        hosts: vec![HostCatalogEntry {
            id: "local".into(),
            name: "Local".into(),
            kind: HostKind::Local,
            state: HostConnectionState::Connected,
            saved: true,
            client: Some(client.clone()),
            projects: vec![ProjectCatalogEntry {
                id: proj_id,
                name: "repo".into(),
                root: PathBuf::from("/work/repo"),
            }],
        }],
        terminals: vec![DesktopTerminalMeta {
            host_id: "local".into(),
            project_id: Some(proj_id),
            session_id: desktop_sid,
            runtime_id: desktop_rid,
            cwd_display: "repo".into(),
            title: Some("Claude Code".into()),
            group_label: Some("Tab 1 · 1/2".into()),
            needs_attention: true,
            failed_exit_code: None,
            last_activity_at: Some(1_700_000_000),
            last_output_preview: Some("Waiting for input".into()),
            desktop_viewing: true,
            cols: 120,
            rows: 40,
            remote_desktop_locked: false,
        }],
    });

    let (_pair, mut ws) = pair_and_connect(&handle, "Android", None, PermissionTier::Full).await;

    // 1. Open a new terminal from mobile -> should appear in ListSessions union merge
    //    alongside the desktop terminal WITH project attribution!
    let (mobile_sid, mobile_rid) = match unwrap_ok_payload(
        rpc_call(
            &mut ws,
            GatewayCommand::OpenTerminal {
                project_id: proj_id,
                cols: 60,
                rows: 30,
            },
        )
        .await,
    ) {
        ResponsePayload::TerminalOpened {
            host_id,
            session_id,
            runtime_id,
            session,
        } => {
            assert_eq!(host_id, "local");
            let s = session.unwrap();
            assert_eq!(s.project_id, Some(proj_id));
            assert_eq!(s.project_name.as_deref(), Some("repo"));
            (session_id, runtime_id)
        }
        other => panic!("unexpected {other:?}"),
    };

    // ListSessions union merge: desktop terminal first (with title/group_label/attention),
    // mobile-opened terminal second (with project attribution).
    match unwrap_ok_payload(rpc_call(&mut ws, GatewayCommand::ListSessions { host_id: None }).await)
    {
        ResponsePayload::Sessions { sessions } => {
            assert_eq!(sessions.len(), 2);
            assert_eq!(sessions[0].session_id, desktop_sid);
            assert_eq!(sessions[0].title.as_deref(), Some("Claude Code"));
            assert_eq!(sessions[0].group_label.as_deref(), Some("Tab 1 · 1/2"));
            assert!(sessions[0].needs_attention);
            assert!(sessions[0].desktop_viewing);

            assert_eq!(sessions[1].session_id, mobile_sid);
            assert_eq!(sessions[1].runtime_id, mobile_rid);
            assert_eq!(sessions[1].project_id, Some(proj_id));
            assert_eq!(sessions[1].project_name.as_deref(), Some("repo"));
            assert!(!sessions[1].desktop_viewing);
        }
        other => panic!("unexpected {other:?}"),
    }

    // 2. AttachTerminal returns snapshot AND subscribes before live bytes arrive.
    match unwrap_ok_payload(
        rpc_call(
            &mut ws,
            GatewayCommand::AttachTerminal {
                host_id: "local".into(),
                session_id: desktop_sid,
                runtime_id: desktop_rid,
                after: None,
            },
        )
        .await,
    ) {
        ResponsePayload::TerminalSnapshot { snapshot } => {
            assert_eq!(snapshot.data, b"initial> ");
            assert_eq!(snapshot.offset, 9);
            assert_eq!(snapshot.cols, 120);
            assert_eq!(snapshot.rows, 40);
            assert_eq!(snapshot.controlled_by, ResizeController::Desktop);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(client.subscriber_count(desktop_sid, desktop_rid), 1);

    // 3. Emit 3 rapid output chunks -> coalesced into a single binary WS frame.
    daemon.push_terminal_output(desktop_sid, desktop_rid, 1, b"hello ", 15);
    daemon.push_terminal_output(desktop_sid, desktop_rid, 2, b"world", 20);
    daemon.push_terminal_output(desktop_sid, desktop_rid, 3, b"!\n", 22);

    let bin_bytes = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match ws.next().await {
                Some(Ok(TokioWsMsg::Binary(b))) => return b,
                Some(Ok(TokioWsMsg::Text(_))) => continue,
                other => panic!("expected binary frame, got {other:?}"),
            }
        }
    })
    .await
    .expect("timed out waiting for coalesced binary frame");

    let decoded = decode_binary_frame(&bin_bytes).expect("decode binary frame");
    match decoded {
        BinaryFrame::TerminalOutput(frame) => {
            assert_eq!(frame.session_id, desktop_sid);
            assert_eq!(frame.runtime_id, desktop_rid);
            assert_eq!(frame.offset, 22);
            assert_eq!(frame.data, b"hello world!\n");
        }
    }

    // 4. WriteTerminal forwards bytes to daemon.
    unwrap_ok_payload(
        rpc_call(
            &mut ws,
            GatewayCommand::WriteTerminal {
                host_id: "local".into(),
                session_id: desktop_sid,
                runtime_id: desktop_rid,
                data: b"ls\r".to_vec(),
            },
        )
        .await,
    );
    assert_eq!(
        daemon
            .state
            .lock()
            .terminals
            .get(&desktop_sid)
            .unwrap()
            .writes,
        vec![b"ls\r".to_vec()]
    );

    // 5. ResizeTerminal when desktop_viewing == true && takeover == false:
    //    MUST NOT resize daemon, MUST push TerminalResized with Desktop dims.
    let (outcome, mut evs) = rpc_call_with_events(
        &mut ws,
        GatewayCommand::ResizeTerminal {
            host_id: "local".into(),
            session_id: desktop_sid,
            runtime_id: desktop_rid,
            cols: 50,
            rows: 20,
            takeover: false,
        },
    )
    .await;
    unwrap_ok_payload(outcome);
    assert!(
        daemon
            .state
            .lock()
            .terminals
            .get(&desktop_sid)
            .unwrap()
            .resizes
            .is_empty(),
        "must not resize daemon while desktop_viewing && !takeover"
    );
    let ev = wait_for_event(
        &mut ws,
        &mut evs,
        |e| matches!(e, GatewayEvent::TerminalResized { .. }),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(
        ev,
        GatewayEvent::TerminalResized {
            host_id: "local".into(),
            session_id: desktop_sid,
            cols: 120,
            rows: 40,
            controlled_by: ResizeController::Desktop,
        }
    );

    // 6. ResizeTerminal with takeover == true: resizes daemon & broadcasts Mobile.
    let (outcome, mut evs) = rpc_call_with_events(
        &mut ws,
        GatewayCommand::ResizeTerminal {
            host_id: "local".into(),
            session_id: desktop_sid,
            runtime_id: desktop_rid,
            cols: 52,
            rows: 22,
            takeover: true,
        },
    )
    .await;
    unwrap_ok_payload(outcome);
    assert_eq!(
        daemon
            .state
            .lock()
            .terminals
            .get(&desktop_sid)
            .unwrap()
            .resizes,
        vec![(52, 22)]
    );
    let ev = wait_for_event(
        &mut ws,
        &mut evs,
        |e| matches!(e, GatewayEvent::TerminalResized { .. }),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(
        ev,
        GatewayEvent::TerminalResized {
            host_id: "local".into(),
            session_id: desktop_sid,
            cols: 52,
            rows: 22,
            controlled_by: ResizeController::Mobile,
        }
    );

    // 7. ResizeTerminal when remote_desktop_locked == true: does NOT resize daemon,
    //    pushes ResizeController::RemoteDesktop.
    {
        let mut cat = handle.catalog().read().clone();
        cat.terminals[0].remote_desktop_locked = true;
        handle.update_catalog(cat);
    }
    let (outcome, mut evs) = rpc_call_with_events(
        &mut ws,
        GatewayCommand::ResizeTerminal {
            host_id: "local".into(),
            session_id: desktop_sid,
            runtime_id: desktop_rid,
            cols: 44,
            rows: 18,
            takeover: true,
        },
    )
    .await;
    unwrap_ok_payload(outcome);
    assert_eq!(
        daemon
            .state
            .lock()
            .terminals
            .get(&desktop_sid)
            .unwrap()
            .resizes
            .len(),
        1,
        "remote_desktop_locked must not send ResizeTerminal to daemon"
    );
    let ev = wait_for_event(
        &mut ws,
        &mut evs,
        |e| matches!(e, GatewayEvent::TerminalResized { .. }),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(
        ev,
        GatewayEvent::TerminalResized {
            host_id: "local".into(),
            session_id: desktop_sid,
            cols: 120,
            rows: 40,
            controlled_by: ResizeController::RemoteDesktop,
        }
    );

    // 8. Desktop-pushed notifications (notify_terminal_resized & notify_session_attention).
    handle.notify_terminal_resized(
        "local".into(),
        desktop_sid,
        140,
        45,
        ResizeController::Desktop,
    );
    let ev = recv_server_msg(&mut ws, Duration::from_secs(2)).await;
    assert_eq!(
        ev,
        ServerMessage::Event(GatewayEvent::TerminalResized {
            host_id: "local".into(),
            session_id: desktop_sid,
            cols: 140,
            rows: 45,
            controlled_by: ResizeController::Desktop,
        })
    );

    handle.notify_session_attention(
        "local".into(),
        desktop_sid,
        AttentionKind::Notification,
        Some("Approve tool?".into()),
    );
    let ev = recv_server_msg(&mut ws, Duration::from_secs(2)).await;
    assert_eq!(
        ev,
        ServerMessage::Event(GatewayEvent::SessionAttention {
            host_id: "local".into(),
            session_id: desktop_sid,
            kind: AttentionKind::Notification,
            summary: Some("Approve tool?".into()),
        })
    );

    // 9. DetachTerminal immediately drops DaemonClient multicast subscription.
    unwrap_ok_payload(
        rpc_call(
            &mut ws,
            GatewayCommand::DetachTerminal {
                host_id: "local".into(),
                session_id: desktop_sid,
            },
        )
        .await,
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(client.subscriber_count(desktop_sid, desktop_rid), 0);

    // 10. ReconnectHost forwards control command to desktop.
    unwrap_ok_payload(
        rpc_call(
            &mut ws,
            GatewayCommand::ReconnectHost {
                host_id: "local".into(),
            },
        )
        .await,
    );
    assert_eq!(
        handle
            .control_receiver()
            .recv_timeout(Duration::from_secs(1))
            .unwrap(),
        GatewayControlCommand::ReconnectHost {
            host_id: "local".into(),
        }
    );

    // 11. CloseTerminal closes on daemon.
    unwrap_ok_payload(
        rpc_call(
            &mut ws,
            GatewayCommand::CloseTerminal {
                host_id: "local".into(),
                session_id: mobile_sid,
                runtime_id: mobile_rid,
            },
        )
        .await,
    );
    assert!(!daemon.state.lock().terminals.contains_key(&mobile_sid));

    handle.shutdown();
}

#[tokio::test]
async fn pipelined_writes_reach_the_daemon_in_arrival_order() {
    let temp = TempGatewayDir::new("write-order");
    let daemon = MockDaemon::start();
    let (session_id, runtime_id) = daemon.add_terminal(PathBuf::from("/work"), 80, 24, b"");
    let server = start_test_gateway(&temp, |_| {});
    let handle = server.handle().clone();
    handle.update_catalog(catalog_with_host(
        "local",
        Some(daemon.connect_client()),
        Vec::new(),
    ));
    let (_pair, mut ws) = pair_and_connect(&handle, "Android", None, PermissionTier::Full).await;

    // Queue every frame before flushing so the gateway reads them back to back,
    // as it does when a stalled link delivers a burst of keystrokes.
    let expected: Vec<Vec<u8>> = (0..200u8).map(|n| vec![n]).collect();
    for data in &expected {
        let request = ClientMessage::Request(GatewayRequest {
            request_id: Uuid::new_v4(),
            command: GatewayCommand::WriteTerminal {
                host_id: "local".into(),
                session_id,
                runtime_id,
                data: data.clone(),
            },
        });
        ws.feed(TokioWsMsg::Text(
            serde_json::to_string(&request).unwrap().into(),
        ))
        .await
        .unwrap();
    }
    ws.flush().await.unwrap();
    for _ in &expected {
        match recv_server_msg(&mut ws, Duration::from_secs(10)).await {
            ServerMessage::Response { outcome, .. } => {
                unwrap_ok_payload(outcome);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    // Every request is acknowledged, but queued keystrokes share daemon writes.
    let writes = daemon.state.lock().terminals[&session_id].writes.clone();
    assert_eq!(writes.concat(), expected.concat());
    assert!(writes.len() < expected.len() / 2, "{} writes", writes.len());

    handle.shutdown();
}

#[tokio::test]
async fn releasing_a_takeover_restores_the_desktop_grid() {
    let temp = TempGatewayDir::new("restore-grid");
    let daemon = MockDaemon::start();
    let (session_id, runtime_id) = daemon.add_terminal(PathBuf::from("/work"), 120, 40, b"");
    let server = start_test_gateway(&temp, |_| {});
    let handle = server.handle().clone();
    let set_viewing = |desktop_viewing: bool| {
        let mut catalog = handle.catalog().read().clone();
        catalog.terminals[0].desktop_viewing = desktop_viewing;
        handle.update_catalog(catalog);
    };
    let mut catalog = catalog_with_host("local", Some(daemon.connect_client()), Vec::new());
    catalog.terminals.push(DesktopTerminalMeta {
        host_id: "local".into(),
        project_id: None,
        session_id,
        runtime_id,
        cwd_display: "work".into(),
        title: None,
        group_label: None,
        needs_attention: false,
        failed_exit_code: None,
        last_activity_at: None,
        last_output_preview: None,
        desktop_viewing: true,
        cols: 120,
        rows: 40,
        remote_desktop_locked: false,
    });
    handle.update_catalog(catalog);

    let (_pair, mut ws) = pair_and_connect(&handle, "Phone", None, PermissionTier::Full).await;
    let (_other_pair, mut other) =
        pair_and_connect(&handle, "Tablet", None, PermissionTier::Full).await;
    let resize = |cols, rows, takeover| GatewayCommand::ResizeTerminal {
        host_id: "local".into(),
        session_id,
        runtime_id,
        cols,
        rows,
        takeover,
    };
    let detach = || GatewayCommand::DetachTerminal {
        host_id: "local".into(),
        session_id,
    };
    let resizes = || daemon.state.lock().terminals[&session_id].resizes.clone();

    // Back to Follow Desktop: the PTY returns to the desktop grid, not the one
    // the phone remembered.
    unwrap_ok_payload(rpc_call(&mut ws, resize(52, 22, true)).await);
    let (outcome, mut events) = rpc_call_with_events(&mut ws, resize(80, 24, false)).await;
    unwrap_ok_payload(outcome);
    assert_eq!(resizes(), [(52, 22), (120, 40)]);
    wait_for_event(
        &mut ws,
        &mut events,
        |event| {
            matches!(
                event,
                GatewayEvent::TerminalResized {
                    cols: 120,
                    rows: 40,
                    controlled_by: ResizeController::Desktop,
                    ..
                }
            )
        },
        Duration::from_secs(2),
    )
    .await;

    // Already released, so neither command touches the PTY again.
    unwrap_ok_payload(rpc_call(&mut ws, resize(80, 24, false)).await);
    unwrap_ok_payload(rpc_call(&mut ws, detach()).await);
    assert_eq!(resizes().len(), 2);

    // Leaving while fitted restores the grid even if the pane is in the
    // background, but only when the device that fitted it leaves.
    set_viewing(false);
    unwrap_ok_payload(rpc_call(&mut ws, resize(50, 20, true)).await);
    unwrap_ok_payload(rpc_call(&mut other, detach()).await);
    assert_eq!(resizes().len(), 3);
    unwrap_ok_payload(rpc_call(&mut ws, detach()).await);
    assert_eq!(resizes()[2..], [(50, 20), (120, 40)]);

    handle.shutdown();
}

#[tokio::test]
async fn slow_client_overflow_or_lag_emits_terminal_resync_required() {
    let temp = TempGatewayDir::new("resync-lag");
    let daemon = MockDaemon::start();
    let client = daemon.connect_client();
    let (session_id, runtime_id) = daemon.add_terminal(PathBuf::from("/tmp"), 80, 24, b"");

    // Configure a tiny outbound queue byte budget so a burst triggers overflow immediately.
    let server = start_test_gateway(&temp, |opts| {
        opts.output_coalesce_interval = Duration::from_millis(5);
        opts.outbound_max_frames = 1;
        opts.outbound_max_bytes = 1024;
    });
    let handle = server.handle().clone();
    handle.update_catalog(catalog_with_host("local", Some(client), vec![]));

    let (_pair, mut ws) = pair_and_connect(&handle, "SlowPhone", None, PermissionTier::Full).await;

    unwrap_ok_payload(
        rpc_call(
            &mut ws,
            GatewayCommand::AttachTerminal {
                host_id: "local".into(),
                session_id,
                runtime_id,
                after: None,
            },
        )
        .await,
    );

    // Push a chunk larger than outbound_max_bytes (1024) -> OutputQueue::push overflows,
    // drops backlog, and emits GatewayEvent::TerminalResyncRequired!
    let big_chunk = vec![b'X'; 2048];
    daemon.push_terminal_output(session_id, runtime_id, 1, &big_chunk, 2048);

    let resync = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match ws.next().await {
                Some(Ok(TokioWsMsg::Text(txt))) => {
                    let msg: ServerMessage = serde_json::from_str(&txt).unwrap();
                    if matches!(
                        msg,
                        ServerMessage::Event(GatewayEvent::TerminalResyncRequired { .. })
                    ) {
                        return msg;
                    }
                }
                Some(Ok(TokioWsMsg::Binary(_))) => continue,
                other => panic!("unexpected frame waiting for TerminalResyncRequired: {other:?}"),
            }
        }
    })
    .await
    .expect("timed out waiting for TerminalResyncRequired");

    assert_eq!(
        resync,
        ServerMessage::Event(GatewayEvent::TerminalResyncRequired {
            host_id: "local".into(),
            session_id,
        })
    );

    handle.shutdown();
}

#[tokio::test]
async fn live_update_device_policy_downgrades_tier_and_detaches_disallowed_hosts() {
    let temp = TempGatewayDir::new("live-policy");
    let daemon = MockDaemon::start();
    let client = daemon.connect_client();
    let (session_id, runtime_id) = daemon.add_terminal(PathBuf::from("/tmp"), 80, 24, b"ok");

    let server = start_test_gateway(&temp, |_| {});
    let handle = server.handle().clone();
    handle.update_catalog(catalog_with_host("local", Some(client.clone()), vec![]));

    let (pair, mut ws) = pair_and_connect(&handle, "Phone", None, PermissionTier::Full).await;

    // Attach to local terminal while authorized.
    unwrap_ok_payload(
        rpc_call(
            &mut ws,
            GatewayCommand::AttachTerminal {
                host_id: "local".into(),
                session_id,
                runtime_id,
                after: None,
            },
        )
        .await,
    );
    assert_eq!(client.subscriber_count(session_id, runtime_id), 1);

    // Downgrade to ReadOnly and remove "local" from allowed_hosts live!
    let updated = handle
        .update_device_policy(
            pair.device_id,
            Some(vec!["ssh:other".into()]),
            PermissionTier::ReadOnly,
        )
        .expect("update policy");
    assert_eq!(updated.permission_tier, PermissionTier::ReadOnly);
    assert!(updated.connected);

    // Existing subscription on "local" must be detached promptly.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(client.subscriber_count(session_id, runtime_id), 0);

    // Subsequent WriteTerminal is blocked by ReadOnly.
    let err = rpc_call(
        &mut ws,
        GatewayCommand::WriteTerminal {
            host_id: "local".into(),
            session_id,
            runtime_id,
            data: b"x".to_vec(),
        },
    )
    .await;
    assert!(matches!(
        err,
        ResponseOutcome::Error { ref error } if error.code.as_deref() == Some(ERR_READ_ONLY)
    ));

    // Subsequent AttachTerminal on "local" is blocked by host_not_allowed.
    let err = rpc_call(
        &mut ws,
        GatewayCommand::AttachTerminal {
            host_id: "local".into(),
            session_id,
            runtime_id,
            after: None,
        },
    )
    .await;
    assert!(matches!(
        err,
        ResponseOutcome::Error { ref error } if error.code.as_deref() == Some(ERR_HOST_NOT_ALLOWED)
    ));

    handle.shutdown();
}
