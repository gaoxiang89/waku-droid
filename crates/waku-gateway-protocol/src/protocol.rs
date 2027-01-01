//! WebSocket JSON envelope, handshake, CLI-conversation commands, responses,
//! and push events for the Waku remote gateway.

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Current gateway wire protocol version.
pub const GATEWAY_PROTOCOL_VERSION: u32 = 1;

/// Lowest gateway wire protocol version accepted by this build.
pub const MIN_SUPPORTED_PROTOCOL_VERSION: u32 = 1;

/// Default loopback port the desktop gateway binds to (`127.0.0.1:17420`).
pub const DEFAULT_GATEWAY_PORT: u16 = 17420;

/// Maximum JSON WebSocket message size accepted by the gateway.
pub const MAX_GATEWAY_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum total size of a single staged terminal attachment (20 MiB).
pub const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;

/// Capability: coalesced terminal output delivered over binary WS frames.
pub const CAPABILITY_BINARY_TERMINAL_OUTPUT: &str = "binary_terminal_output";

/// Capability: chunked image/file staging into terminal sessions.
pub const CAPABILITY_TERMINAL_ATTACHMENTS: &str = "terminal_attachments";
pub const CAPABILITY_AGENT_CHAT: &str = "agent_chat_v1";

/// Capability: explicit PTY resize takeover coordination with desktop.
pub const CAPABILITY_RESIZE_TAKEOVER: &str = "resize_takeover";

/// Capability: synchronizing attention-badge acknowledgements with desktop.
pub const CAPABILITY_ATTENTION_ACK: &str = "attention_ack";

/// Standard machine-readable RPC error codes.
pub const ERR_UNAUTHORIZED: &str = "unauthorized";
pub const ERR_FORBIDDEN: &str = "forbidden";
pub const ERR_READ_ONLY: &str = "read_only";
pub const ERR_HOST_NOT_ALLOWED: &str = "host_not_allowed";
pub const ERR_PROJECT_NOT_FOUND: &str = "project_not_found";
pub const ERR_SESSION_NOT_FOUND: &str = "session_not_found";
pub const ERR_QUOTA_EXCEEDED: &str = "quota_exceeded";
pub const ERR_UNSUPPORTED_COMMAND: &str = "unsupported_command";
pub const ERR_INVALID_ARGUMENT: &str = "invalid_argument";
pub const ERR_INTERNAL: &str = "internal";

/// Failure returned when client and gateway protocol version ranges do not
/// overlap.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
#[error("{message}")]
pub struct ProtocolVersionMismatch {
    pub message: String,
    pub upgrade_required: bool,
}

/// Negotiate the highest mutually supported protocol version between a client
/// range `[client_min, client_max]` and a server range `[server_min, server_max]`.
pub fn negotiate_protocol_version(
    client_min: u32,
    client_max: u32,
    server_min: u32,
    server_max: u32,
) -> Result<u32, ProtocolVersionMismatch> {
    if client_min > client_max || server_min > server_max {
        return Err(ProtocolVersionMismatch {
            message: format!(
                "invalid protocol version range: client {client_min}..={client_max}, server {server_min}..={server_max}"
            ),
            upgrade_required: false,
        });
    }

    let low = client_min.max(server_min);
    let high = client_max.min(server_max);
    if low <= high {
        return Ok(high);
    }

    if client_max < server_min {
        Err(ProtocolVersionMismatch {
            message: format!(
                "client protocol version {client_max} is older than minimum supported version {server_min}"
            ),
            upgrade_required: true,
        })
    } else {
        Err(ProtocolVersionMismatch {
            message: format!(
                "gateway protocol version {server_max} is older than client minimum version {client_min}"
            ),
            upgrade_required: false,
        })
    }
}

/// Device authorization tier configured per paired device on the desktop.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionTier {
    Full,
    #[default]
    ReadOnly,
}

/// Host transport kind exposed in `HostSummary`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HostKind {
    Local,
    Wsl,
    Ssh,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Live connectivity state of a host managed by the desktop `HostRegistry`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HostConnectionState {
    Connected,
    Connecting,
    Reconnecting,
    Disconnected,
    Error,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Minimal project entry used for grouping CLI sessions and creating new ones
/// via `OpenTerminal { project_id, .. }`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostProjectSummary {
    pub id: Uuid,
    pub name: String,
}

/// Summary of one host (local, WSL, or SSH) visible to a paired mobile device.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostSummary {
    pub id: String,
    pub name: String,
    pub kind: HostKind,
    pub state: HostConnectionState,
    #[serde(default)]
    pub saved: bool,
    #[serde(default)]
    pub allowed: bool,
    #[serde(default)]
    pub projects: Vec<HostProjectSummary>,
}

/// Flattened CLI conversation summary merged from the desktop `GatewayCatalog`
/// and live daemon `ListTerminals` responses.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub host_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    pub session_id: Uuid,
    pub runtime_id: Uuid,
    pub cwd_display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_label: Option<String>,
    #[serde(default)]
    pub exited: bool,
    #[serde(default)]
    pub needs_attention: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_output_preview: Option<String>,
    #[serde(default)]
    pub desktop_viewing: bool,
}

/// Entity currently controlling a shared PTY's dimensions (`cols x rows`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ResizeController {
    Desktop,
    Mobile,
    RemoteDesktop,
    #[default]
    #[serde(other)]
    Uncontrolled,
}

/// Initial catch-up or full-screen rebuild snapshot returned by `AttachTerminal`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSnapshot {
    pub offset: u64,
    pub reset: bool,
    pub cols: u16,
    pub rows: u16,
    pub exited: bool,
    #[serde(default, alias = "resizeMode")]
    pub controlled_by: ResizeController,
    #[serde(with = "base64_bytes")]
    pub data: Vec<u8>,
}

/// Reason a CLI session is requesting user attention.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AttentionKind {
    Bell,
    Notification,
    CommandFailed,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Client-to-gateway WebSocket JSON message envelope.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ClientMessage {
    Hello {
        min_protocol_version: u32,
        max_protocol_version: u32,
        token: String,
        device_id: Uuid,
        app_version: String,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    Request(GatewayRequest),
    #[serde(other)]
    Unknown,
}

/// Correlated RPC request envelope sent over the WebSocket JSON channel.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayRequest {
    pub request_id: Uuid,
    pub command: GatewayCommand,
}

/// Whitelisted CLI-conversation commands accepted by the remote gateway.
///
/// Strictly excludes `WorkspaceOperation`, file/Git operations, `Shutdown`,
/// `OpenWorkspace`, and `SaveProjects`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum GatewayCommand {
    /// Versioned agent actions. The gateway decodes the closed daemon action
    /// enum and supplies the authenticated device and registered project root.
    Agent {
        host_id: String,
        request: serde_json::Value,
    },
    ListHosts,
    ReconnectHost {
        host_id: String,
    },
    ListSessions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host_id: Option<String>,
    },
    AckSessionAttention {
        host_id: String,
        session_id: Uuid,
    },
    OpenTerminal {
        project_id: Uuid,
        cols: u16,
        rows: u16,
    },
    AttachTerminal {
        host_id: String,
        session_id: Uuid,
        runtime_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
    },
    DetachTerminal {
        host_id: String,
        session_id: Uuid,
    },
    WriteTerminal {
        host_id: String,
        session_id: Uuid,
        runtime_id: Uuid,
        #[serde(with = "base64_bytes")]
        data: Vec<u8>,
    },
    ResizeTerminal {
        host_id: String,
        session_id: Uuid,
        runtime_id: Uuid,
        cols: u16,
        rows: u16,
        #[serde(default)]
        takeover: bool,
    },
    CloseTerminal {
        host_id: String,
        session_id: Uuid,
        runtime_id: Uuid,
    },
    StageTerminalAttachment {
        host_id: String,
        batch_id: Uuid,
        file_name: String,
        offset: u64,
        total_bytes: u64,
        #[serde(with = "base64_bytes")]
        data: Vec<u8>,
    },
    #[serde(other)]
    Unknown,
}

impl GatewayCommand {
    /// Returns whether this command is permitted for a [`PermissionTier::ReadOnly`]
    /// device. Unknown commands are rejected (fail-closed).
    pub fn is_allowed_in_read_only(&self) -> bool {
        matches!(
            self,
            Self::ListHosts
                | Self::ListSessions { .. }
                | Self::AckSessionAttention { .. }
                | Self::AttachTerminal { .. }
                | Self::DetachTerminal { .. }
        )
    }
}

/// Gateway-to-client WebSocket JSON message envelope.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ServerMessage {
    Hello {
        protocol_version: u32,
        gateway_id: Uuid,
        app_version: String,
        device_name: String,
        permission_tier: PermissionTier,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    Rejected {
        message: String,
        #[serde(default)]
        upgrade_required: bool,
    },
    Response {
        request_id: Uuid,
        outcome: ResponseOutcome,
    },
    Event(GatewayEvent),
    #[serde(other)]
    Unknown,
}

/// Result envelope for a correlated [`GatewayRequest`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ResponseOutcome {
    Ok { payload: ResponsePayload },
    Error { error: RpcError },
}

/// Typed success payload for [`GatewayCommand`] responses.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ResponsePayload {
    Agent {
        result: serde_json::Value,
    },
    Ack,
    Hosts {
        hosts: Vec<HostSummary>,
    },
    Sessions {
        sessions: Vec<SessionSummary>,
    },
    TerminalOpened {
        host_id: String,
        session_id: Uuid,
        runtime_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Box<SessionSummary>>,
    },
    TerminalSnapshot {
        snapshot: TerminalSnapshot,
    },
    AttachmentStaged {
        complete: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        staged_path: Option<String>,
        received_bytes: u64,
    },
    #[serde(other)]
    Unknown,
}

/// Structured RPC error returned inside [`ResponseOutcome::Error`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl RpcError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
        }
    }

    pub fn with_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: Some(code.into()),
        }
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.code {
            Some(code) => write!(f, "{code}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for RpcError {}

/// Asynchronous push events sent from the gateway to connected mobile clients.
///
/// Tagged with `"event"` rather than `"type"` so `ServerMessage::Event(GatewayEvent)`
/// flattens cleanly into `{"type": "event", "event": "...", ...}` without
/// colliding with `ServerMessage`'s `"type"` discriminator.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum GatewayEvent {
    HostStateChanged {
        host_id: String,
        state: HostConnectionState,
    },
    SessionUpdated {
        session: SessionSummary,
    },
    SessionRemoved {
        host_id: String,
        session_id: Uuid,
    },
    SessionAttention {
        host_id: String,
        session_id: Uuid,
        kind: AttentionKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    TerminalResized {
        host_id: String,
        session_id: Uuid,
        cols: u16,
        rows: u16,
        controlled_by: ResizeController,
    },
    TerminalResyncRequired {
        host_id: String,
        session_id: Uuid,
    },
    TerminalExited {
        host_id: String,
        session_id: Uuid,
        runtime_id: Uuid,
    },
    #[serde(other)]
    Unknown,
}

mod base64_bytes {
    use base64::Engine as _;
    use serde::{Deserialize as _, Deserializer, Serializer};

    pub fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded = String::deserialize(deserializer)?;
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(serde::de::Error::custom)
    }
}
