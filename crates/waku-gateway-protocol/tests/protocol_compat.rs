use serde_json::{Value, json};
use uuid::Uuid;
use waku_gateway_protocol::{
    AttentionKind, BINARY_FRAME_HEADER_LEN, BINARY_FRAME_KIND_TERMINAL_OUTPUT,
    BINARY_FRAME_VERSION_1, BinaryFrame, BinaryFrameError, CAPABILITY_ATTENTION_ACK,
    CAPABILITY_BINARY_TERMINAL_OUTPUT, CAPABILITY_RESIZE_TAKEOVER, CAPABILITY_TERMINAL_ATTACHMENTS,
    ClientMessage, DEFAULT_GATEWAY_PORT, ERR_READ_ONLY, GATEWAY_PROTOCOL_VERSION, GatewayCommand,
    GatewayEvent, GatewayRequest, HostConnectionState, HostKind, HostProjectSummary, HostSummary,
    MIN_SUPPORTED_PROTOCOL_VERSION, PairError, PairRequest, PairResponse, PermissionTier,
    ProtocolVersionMismatch, ResizeController, ResponseOutcome, ResponsePayload, RpcError,
    ServerMessage, SessionSummary, TerminalOutputFrame, TerminalSnapshot, decode_binary_frame,
    encode_terminal_output, encode_terminal_output_into, negotiate_protocol_version,
};

fn sample_uuid(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn sample_session_summary() -> SessionSummary {
    SessionSummary {
        host_id: "ssh:prod-box".into(),
        project_id: Some(sample_uuid(10)),
        project_name: Some("waku".into()),
        session_id: sample_uuid(11),
        runtime_id: sample_uuid(12),
        cwd_display: "~/src/waku".into(),
        title: Some("claude".into()),
        group_label: Some("Tab 1 · 1/2".into()),
        exited: false,
        needs_attention: true,
        failed_exit_code: Some(1),
        last_activity_at: Some(1_735_689_600),
        last_output_preview: Some("Approve tool call? [y/N]".into()),
        desktop_viewing: true,
    }
}

#[test]
fn protocol_constants_and_version_negotiation() {
    assert_eq!(GATEWAY_PROTOCOL_VERSION, 1);
    assert_eq!(MIN_SUPPORTED_PROTOCOL_VERSION, 1);
    assert_eq!(DEFAULT_GATEWAY_PORT, 17420);
    assert!(!CAPABILITY_BINARY_TERMINAL_OUTPUT.is_empty());
    assert!(!CAPABILITY_TERMINAL_ATTACHMENTS.is_empty());
    assert!(!CAPABILITY_RESIZE_TAKEOVER.is_empty());
    assert!(!CAPABILITY_ATTENTION_ACK.is_empty());

    assert_eq!(negotiate_protocol_version(1, 1, 1, 1), Ok(1));
    assert_eq!(negotiate_protocol_version(1, 3, 2, 4), Ok(3));
    assert_eq!(negotiate_protocol_version(2, 5, 1, 3), Ok(3));

    let client_too_old = negotiate_protocol_version(1, 1, 2, 3).unwrap_err();
    assert!(client_too_old.upgrade_required);

    let gateway_too_old = negotiate_protocol_version(3, 4, 1, 2).unwrap_err();
    assert!(!gateway_too_old.upgrade_required);

    let invalid = negotiate_protocol_version(3, 1, 1, 2).unwrap_err();
    assert!(matches!(
        invalid,
        ProtocolVersionMismatch {
            upgrade_required: false,
            ..
        }
    ));
}

#[test]
fn pairing_dtos_round_trip_and_ignore_unknown_fields() {
    let req = PairRequest {
        secret: "secret-128bit-value".into(),
        device_name: "Pixel 9 Pro".into(),
    };
    let req_json = serde_json::to_value(&req).unwrap();
    assert_eq!(req_json["secret"], "secret-128bit-value");
    assert_eq!(req_json["deviceName"], "Pixel 9 Pro");
    assert_eq!(
        serde_json::from_value::<PairRequest>(req_json).unwrap(),
        req
    );

    let resp = PairResponse {
        gateway_id: sample_uuid(1),
        device_id: sample_uuid(2),
        token: "256-bit-random-token".into(),
        device_name: "Pixel 9 Pro".into(),
        protocol_version: GATEWAY_PROTOCOL_VERSION,
        permission_tier: PermissionTier::Full,
    };
    let resp_json = serde_json::to_value(&resp).unwrap();
    assert_eq!(resp_json["permissionTier"], "full");
    assert_eq!(
        serde_json::from_value::<PairResponse>(resp_json).unwrap(),
        resp
    );

    // Extra future fields and omitted permissionTier default safely to ReadOnly.
    let future_resp: PairResponse = serde_json::from_value(json!({
        "gatewayId": sample_uuid(1),
        "deviceId": sample_uuid(2),
        "token": "tok",
        "deviceName": "Phone",
        "protocolVersion": 1,
        "extraFutureField": {"nested": true}
    }))
    .unwrap();
    assert_eq!(future_resp.permission_tier, PermissionTier::ReadOnly);

    let err = PairError::with_code("pairing_closed", "Pairing window is not open").retryable(true);
    let err_json = serde_json::to_value(&err).unwrap();
    assert_eq!(err_json["code"], "pairing_closed");
    assert_eq!(err_json["retryable"], true);
    assert_eq!(serde_json::from_value::<PairError>(err_json).unwrap(), err);

    let minimal_err: PairError = serde_json::from_value(json!({
        "message": "Invalid secret",
        "extraField": 123
    }))
    .unwrap();
    assert_eq!(minimal_err.code, None);
    assert!(!minimal_err.retryable);
}

#[test]
fn client_messages_and_all_gateway_commands_round_trip() {
    let hello = ClientMessage::Hello {
        min_protocol_version: 1,
        max_protocol_version: 1,
        token: "secret-token".into(),
        device_id: sample_uuid(100),
        app_version: "0.1.74".into(),
        capabilities: vec![
            CAPABILITY_BINARY_TERMINAL_OUTPUT.into(),
            CAPABILITY_RESIZE_TAKEOVER.into(),
        ],
    };
    let hello_json = serde_json::to_value(&hello).unwrap();
    assert_eq!(hello_json["type"], "hello");
    assert_eq!(hello_json["minProtocolVersion"], 1);
    assert_eq!(hello_json["maxProtocolVersion"], 1);
    assert_eq!(
        serde_json::from_value::<ClientMessage>(hello_json).unwrap(),
        hello
    );

    // Omitting capabilities defaults to empty vec.
    let minimal_hello: ClientMessage = serde_json::from_value(json!({
        "type": "hello",
        "minProtocolVersion": 1,
        "maxProtocolVersion": 1,
        "token": "tok",
        "deviceId": sample_uuid(101),
        "appVersion": "0.1.74",
        "futureFlag": true
    }))
    .unwrap();
    assert!(matches!(
        minimal_hello,
        ClientMessage::Hello { capabilities, .. } if capabilities.is_empty()
    ));

    let commands = vec![
        GatewayCommand::ListHosts,
        GatewayCommand::ReconnectHost {
            host_id: "ssh:dev".into(),
        },
        GatewayCommand::ListSessions { host_id: None },
        GatewayCommand::ListSessions {
            host_id: Some("local".into()),
        },
        GatewayCommand::AckSessionAttention {
            host_id: "local".into(),
            session_id: sample_uuid(201),
        },
        GatewayCommand::OpenTerminal {
            project_id: sample_uuid(202),
            cols: 120,
            rows: 40,
        },
        GatewayCommand::AttachTerminal {
            host_id: "local".into(),
            session_id: sample_uuid(203),
            runtime_id: sample_uuid(204),
            after: Some(4096),
        },
        GatewayCommand::DetachTerminal {
            host_id: "local".into(),
            session_id: sample_uuid(203),
        },
        GatewayCommand::WriteTerminal {
            host_id: "local".into(),
            session_id: sample_uuid(203),
            runtime_id: sample_uuid(204),
            data: vec![0x1b, b'[', b'A', 0x00, 0xff],
        },
        GatewayCommand::ResizeTerminal {
            host_id: "local".into(),
            session_id: sample_uuid(203),
            runtime_id: sample_uuid(204),
            cols: 80,
            rows: 24,
            takeover: true,
        },
        GatewayCommand::CloseTerminal {
            host_id: "local".into(),
            session_id: sample_uuid(203),
            runtime_id: sample_uuid(204),
        },
        GatewayCommand::StageTerminalAttachment {
            host_id: "ssh:dev".into(),
            batch_id: sample_uuid(205),
            file_name: "screenshot.png".into(),
            offset: 0,
            total_bytes: 4,
            data: vec![0x89, b'P', b'N', b'G'],
        },
    ];

    for (idx, command) in commands.into_iter().enumerate() {
        let msg = ClientMessage::Request(GatewayRequest {
            request_id: sample_uuid(300 + idx as u128),
            command: command.clone(),
        });
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["type"], "request");
        if matches!(command, GatewayCommand::WriteTerminal { .. }) {
            assert_eq!(json["command"]["data"], "G1tBAP8=");
        }
        if matches!(command, GatewayCommand::StageTerminalAttachment { .. }) {
            assert_eq!(json["command"]["data"], "iVBORw==");
        }
        let decoded: ClientMessage = serde_json::from_value(json).unwrap();
        assert_eq!(decoded, msg);
    }

    // Defaulted optional fields on commands.
    let resize_default: GatewayCommand = serde_json::from_value(json!({
        "type": "resizeTerminal",
        "hostId": "local",
        "sessionId": sample_uuid(1),
        "runtimeId": sample_uuid(2),
        "cols": 80,
        "rows": 24
    }))
    .unwrap();
    assert!(matches!(
        resize_default,
        GatewayCommand::ResizeTerminal {
            takeover: false,
            ..
        }
    ));

    let attach_default: GatewayCommand = serde_json::from_value(json!({
        "type": "attachTerminal",
        "hostId": "local",
        "sessionId": sample_uuid(1),
        "runtimeId": sample_uuid(2),
        "extraFutureField": "ignored"
    }))
    .unwrap();
    assert!(matches!(
        attach_default,
        GatewayCommand::AttachTerminal { after: None, .. }
    ));
}

#[test]
fn read_only_command_whitelist_matches_security_policy() {
    assert!(GatewayCommand::ListHosts.is_allowed_in_read_only());
    assert!(GatewayCommand::ListSessions { host_id: None }.is_allowed_in_read_only());
    assert!(
        GatewayCommand::AckSessionAttention {
            host_id: "local".into(),
            session_id: sample_uuid(1),
        }
        .is_allowed_in_read_only()
    );
    assert!(
        GatewayCommand::AttachTerminal {
            host_id: "local".into(),
            session_id: sample_uuid(1),
            runtime_id: sample_uuid(2),
            after: None,
        }
        .is_allowed_in_read_only()
    );
    assert!(
        GatewayCommand::DetachTerminal {
            host_id: "local".into(),
            session_id: sample_uuid(1),
        }
        .is_allowed_in_read_only()
    );

    // Everything mutating or unknown must be denied in ReadOnly mode.
    assert!(
        !GatewayCommand::ReconnectHost {
            host_id: "ssh:box".into()
        }
        .is_allowed_in_read_only()
    );
    assert!(
        !GatewayCommand::OpenTerminal {
            project_id: sample_uuid(1),
            cols: 80,
            rows: 24,
        }
        .is_allowed_in_read_only()
    );
    assert!(
        !GatewayCommand::WriteTerminal {
            host_id: "local".into(),
            session_id: sample_uuid(1),
            runtime_id: sample_uuid(2),
            data: b"ls\r".to_vec(),
        }
        .is_allowed_in_read_only()
    );
    assert!(
        !GatewayCommand::ResizeTerminal {
            host_id: "local".into(),
            session_id: sample_uuid(1),
            runtime_id: sample_uuid(2),
            cols: 80,
            rows: 24,
            takeover: false,
        }
        .is_allowed_in_read_only()
    );
    assert!(
        !GatewayCommand::CloseTerminal {
            host_id: "local".into(),
            session_id: sample_uuid(1),
            runtime_id: sample_uuid(2),
        }
        .is_allowed_in_read_only()
    );
    assert!(
        !GatewayCommand::StageTerminalAttachment {
            host_id: "local".into(),
            batch_id: sample_uuid(1),
            file_name: "a.png".into(),
            offset: 0,
            total_bytes: 1,
            data: vec![1],
        }
        .is_allowed_in_read_only()
    );
    assert!(!GatewayCommand::Unknown.is_allowed_in_read_only());
}

#[test]
fn server_messages_responses_and_events_round_trip() {
    let messages = vec![
        ServerMessage::Hello {
            protocol_version: GATEWAY_PROTOCOL_VERSION,
            gateway_id: sample_uuid(1),
            app_version: "0.1.74".into(),
            device_name: "Pixel 9".into(),
            permission_tier: PermissionTier::Full,
            capabilities: vec![CAPABILITY_BINARY_TERMINAL_OUTPUT.into()],
        },
        ServerMessage::Rejected {
            message: "Protocol version too old".into(),
            upgrade_required: true,
        },
        ServerMessage::Response {
            request_id: sample_uuid(2),
            outcome: ResponseOutcome::Ok {
                payload: ResponsePayload::Ack,
            },
        },
        ServerMessage::Response {
            request_id: sample_uuid(3),
            outcome: ResponseOutcome::Ok {
                payload: ResponsePayload::Hosts {
                    hosts: vec![HostSummary {
                        id: "local".into(),
                        name: "Local".into(),
                        kind: HostKind::Local,
                        state: HostConnectionState::Connected,
                        saved: true,
                        allowed: true,
                        projects: vec![HostProjectSummary {
                            id: sample_uuid(4),
                            name: "waku".into(),
                        }],
                    }],
                },
            },
        },
        ServerMessage::Response {
            request_id: sample_uuid(5),
            outcome: ResponseOutcome::Ok {
                payload: ResponsePayload::Sessions {
                    sessions: vec![sample_session_summary()],
                },
            },
        },
        ServerMessage::Response {
            request_id: sample_uuid(6),
            outcome: ResponseOutcome::Ok {
                payload: ResponsePayload::TerminalOpened {
                    host_id: "local".into(),
                    session_id: sample_uuid(7),
                    runtime_id: sample_uuid(8),
                    session: Some(Box::new(sample_session_summary())),
                },
            },
        },
        ServerMessage::Response {
            request_id: sample_uuid(9),
            outcome: ResponseOutcome::Ok {
                payload: ResponsePayload::TerminalSnapshot {
                    snapshot: TerminalSnapshot {
                        offset: 1024,
                        reset: true,
                        cols: 120,
                        rows: 36,
                        exited: false,
                        controlled_by: ResizeController::Desktop,
                        data: b"\x1b[2Jhello".to_vec(),
                    },
                },
            },
        },
        ServerMessage::Response {
            request_id: sample_uuid(10),
            outcome: ResponseOutcome::Ok {
                payload: ResponsePayload::AttachmentStaged {
                    complete: true,
                    staged_path: Some("/tmp/waku-paste/img.png".into()),
                    received_bytes: 12345,
                },
            },
        },
        ServerMessage::Response {
            request_id: sample_uuid(11),
            outcome: ResponseOutcome::Error {
                error: RpcError::with_code(ERR_READ_ONLY, "Device is read-only"),
            },
        },
        ServerMessage::Event(GatewayEvent::HostStateChanged {
            host_id: "ssh:prod".into(),
            state: HostConnectionState::Reconnecting,
        }),
        ServerMessage::Event(GatewayEvent::SessionUpdated {
            session: sample_session_summary(),
        }),
        ServerMessage::Event(GatewayEvent::SessionRemoved {
            host_id: "local".into(),
            session_id: sample_uuid(12),
        }),
        ServerMessage::Event(GatewayEvent::SessionAttention {
            host_id: "local".into(),
            session_id: sample_uuid(12),
            kind: AttentionKind::Notification,
            summary: Some("Claude finished".into()),
        }),
        ServerMessage::Event(GatewayEvent::TerminalResized {
            host_id: "ssh:prod".into(),
            session_id: sample_uuid(12),
            cols: 100,
            rows: 30,
            controlled_by: ResizeController::RemoteDesktop,
        }),
        ServerMessage::Event(GatewayEvent::TerminalResyncRequired {
            host_id: "local".into(),
            session_id: sample_uuid(12),
        }),
        ServerMessage::Event(GatewayEvent::TerminalExited {
            host_id: "local".into(),
            session_id: sample_uuid(12),
            runtime_id: sample_uuid(13),
        }),
    ];

    for msg in messages {
        let json = serde_json::to_value(&msg).unwrap();
        let decoded: ServerMessage = serde_json::from_value(json).unwrap();
        assert_eq!(decoded, msg);
    }
}

#[test]
fn forward_compatibility_handles_unknown_variants_and_extra_fields() {
    // Unknown event variant inside ServerMessage::Event.
    let unknown_event: ServerMessage = serde_json::from_value(json!({
        "type": "event",
        "event": "futureTerminalMetrics",
        "hostId": "local",
        "nested": {"cpu": 0.42, "tags": ["a", "b"]}
    }))
    .unwrap();
    assert_eq!(unknown_event, ServerMessage::Event(GatewayEvent::Unknown));

    // Unknown top-level ServerMessage variant.
    let unknown_server: ServerMessage = serde_json::from_value(json!({
        "type": "futureServerControl",
        "payload": [1, 2, 3]
    }))
    .unwrap();
    assert_eq!(unknown_server, ServerMessage::Unknown);

    // Unknown top-level ClientMessage variant.
    let unknown_client: ClientMessage = serde_json::from_value(json!({
        "type": "futureClientControl",
        "flag": true
    }))
    .unwrap();
    assert_eq!(unknown_client, ClientMessage::Unknown);

    // Unknown GatewayCommand preserves request_id so gateway can return RpcError.
    let req_id = sample_uuid(777);
    let unknown_cmd: ClientMessage = serde_json::from_value(json!({
        "type": "request",
        "requestId": req_id,
        "command": {
            "type": "futureCommand",
            "arg": "value"
        },
        "extraEnvelopeField": 99
    }))
    .unwrap();
    assert_eq!(
        unknown_cmd,
        ClientMessage::Request(GatewayRequest {
            request_id: req_id,
            command: GatewayCommand::Unknown,
        })
    );

    // Unknown ResponsePayload preserves request_id.
    let unknown_payload: ServerMessage = serde_json::from_value(json!({
        "type": "response",
        "requestId": req_id,
        "outcome": {
            "status": "ok",
            "payload": {
                "type": "futurePayload",
                "data": {"x": 1}
            }
        }
    }))
    .unwrap();
    assert_eq!(
        unknown_payload,
        ServerMessage::Response {
            request_id: req_id,
            outcome: ResponseOutcome::Ok {
                payload: ResponsePayload::Unknown,
            },
        }
    );

    // Minimal SessionSummary + unknown extra fields.
    let minimal_session: SessionSummary = serde_json::from_value(json!({
        "hostId": "local",
        "sessionId": sample_uuid(1),
        "runtimeId": sample_uuid(2),
        "cwdDisplay": "/home/user",
        "futureField": {"ignored": [1, 2]}
    }))
    .unwrap();
    assert_eq!(minimal_session.title, None);
    assert_eq!(minimal_session.group_label, None);
    assert!(!minimal_session.exited);
    assert!(!minimal_session.needs_attention);
    assert!(!minimal_session.desktop_viewing);

    // Unknown enum values fall back cleanly.
    let host: HostSummary = serde_json::from_value(json!({
        "id": "docker:1",
        "name": "Container",
        "kind": "dockerContainer",
        "state": "hibernating",
        "extraHostAttr": "ok"
    }))
    .unwrap();
    assert_eq!(host.kind, HostKind::Unknown);
    assert_eq!(host.state, HostConnectionState::Unknown);
    assert!(!host.saved);
    assert!(!host.allowed);
    assert!(host.projects.is_empty());

    // TerminalSnapshot accepts legacy/plan alias `resizeMode` and unknown controller values.
    let snapshot_alias: TerminalSnapshot = serde_json::from_value(json!({
        "offset": 10,
        "reset": false,
        "cols": 80,
        "rows": 24,
        "exited": false,
        "resizeMode": "mobile",
        "data": "aGk=",
        "extraField": true
    }))
    .unwrap();
    assert_eq!(snapshot_alias.controlled_by, ResizeController::Mobile);
    assert_eq!(snapshot_alias.data, b"hi");

    let snapshot_unknown_ctrl: TerminalSnapshot = serde_json::from_value(json!({
        "offset": 10,
        "reset": false,
        "cols": 80,
        "rows": 24,
        "exited": false,
        "controlledBy": "tablet",
        "data": ""
    }))
    .unwrap();
    assert_eq!(
        snapshot_unknown_ctrl.controlled_by,
        ResizeController::Uncontrolled
    );

    let attention_unknown: GatewayEvent = serde_json::from_value(json!({
        "event": "sessionAttention",
        "hostId": "local",
        "sessionId": sample_uuid(1),
        "kind": "futureAlertType"
    }))
    .unwrap();
    assert!(matches!(
        attention_unknown,
        GatewayEvent::SessionAttention {
            kind: AttentionKind::Unknown,
            summary: None,
            ..
        }
    ));

    // Rejected without upgradeRequired defaults to false.
    let rejected: ServerMessage = serde_json::from_value(json!({
        "type": "rejected",
        "message": "Invalid token",
        "extra": 1
    }))
    .unwrap();
    assert_eq!(
        rejected,
        ServerMessage::Rejected {
            message: "Invalid token".into(),
            upgrade_required: false,
        }
    );
}

#[test]
fn binary_frame_exact_42_byte_header_and_edge_cases() {
    let session_id = Uuid::parse_str("01234567-89ab-cdef-0123-456789abcdef").unwrap();
    let runtime_id = Uuid::parse_str("fedcba98-7654-3210-fedc-ba9876543210").unwrap();
    let offset = 0x0102_0304_0506_0708u64;
    let payload = b"\x1b[32mhello world\x1b[0m\r\n\xff\x00";

    let encoded = encode_terminal_output(session_id, runtime_id, offset, payload);
    assert_eq!(encoded.len(), BINARY_FRAME_HEADER_LEN + payload.len());
    assert_eq!(BINARY_FRAME_HEADER_LEN, 42);
    assert_eq!(encoded[0], BINARY_FRAME_VERSION_1);
    assert_eq!(encoded[1], BINARY_FRAME_KIND_TERMINAL_OUTPUT);
    assert_eq!(&encoded[2..18], session_id.as_bytes());
    assert_eq!(&encoded[18..34], runtime_id.as_bytes());
    assert_eq!(&encoded[34..42], &offset.to_be_bytes());
    assert_eq!(&encoded[42..], payload);

    let decoded = decode_binary_frame(&encoded).unwrap();
    assert_eq!(
        decoded,
        BinaryFrame::TerminalOutput(TerminalOutputFrame {
            session_id,
            runtime_id,
            offset,
            data: payload,
        })
    );
    let BinaryFrame::TerminalOutput(frame) = decoded;
    assert_eq!(frame.start_offset(), Some(offset - payload.len() as u64));

    // Empty payload is valid (exact 42 bytes).
    let empty_encoded = encode_terminal_output(session_id, runtime_id, 0, b"");
    assert_eq!(empty_encoded.len(), 42);
    let empty_decoded = decode_binary_frame(&empty_encoded).unwrap();
    assert_eq!(
        empty_decoded,
        BinaryFrame::TerminalOutput(TerminalOutputFrame {
            session_id,
            runtime_id,
            offset: 0,
            data: b"",
        })
    );

    // `encode_terminal_output_into` appends cleanly to an existing buffer.
    let mut reusable = Vec::new();
    encode_terminal_output_into(session_id, runtime_id, 5, b"abcde", &mut reusable);
    assert_eq!(
        decode_binary_frame(&reusable).unwrap(),
        BinaryFrame::TerminalOutput(TerminalOutputFrame {
            session_id,
            runtime_id,
            offset: 5,
            data: b"abcde",
        })
    );

    // start_offset underflow protection.
    let underflow_frame = TerminalOutputFrame {
        session_id,
        runtime_id,
        offset: 2,
        data: b"hello",
    };
    assert_eq!(underflow_frame.start_offset(), None);

    // Truncated headers: 0, 1, 41 bytes.
    for len in [0usize, 1, 17, 34, 41] {
        let short = vec![0u8; len];
        assert_eq!(
            decode_binary_frame(&short),
            Err(BinaryFrameError::TruncatedHeader {
                expected: 42,
                actual: len,
            })
        );
    }

    // Unsupported versions.
    for bad_ver in [0u8, 2, 255] {
        let mut frame = encoded.clone();
        frame[0] = bad_ver;
        assert_eq!(
            decode_binary_frame(&frame),
            Err(BinaryFrameError::UnsupportedVersion(bad_ver))
        );
    }

    // Unknown kinds.
    for bad_kind in [0u8, 2, 255] {
        let mut frame = encoded.clone();
        frame[1] = bad_kind;
        assert_eq!(
            decode_binary_frame(&frame),
            Err(BinaryFrameError::UnknownKind(bad_kind))
        );
    }
}

#[test]
fn disallowed_daemon_commands_decode_to_unknown_not_privileged_variants() {
    // Ensure workspace / file / git / shutdown commands are never accepted as
    // known commands by this protocol crate.
    for forbidden_type in [
        "workspace",
        "shutdown",
        "openWorkspace",
        "saveProjects",
        "loadProjects",
    ] {
        let payload: Value = json!({
            "type": forbidden_type
        });
        let cmd: GatewayCommand = serde_json::from_value(payload).unwrap();
        assert_eq!(cmd, GatewayCommand::Unknown);
        assert!(!cmd.is_allowed_in_read_only());
    }
}
