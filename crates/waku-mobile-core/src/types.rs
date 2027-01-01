//! UniFFI-exported data types, enums, and callback interface for mobile clients.

use waku_gateway_protocol::{
    AttentionKind, HostConnectionState, HostKind, HostProjectSummary, HostSummary, PairResponse,
    PermissionTier, ResizeController, SessionSummary, TerminalSnapshot,
};

/// Parsed fields of a `narel-pair://v1?url=...&secret=...` QR pairing URI.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct PairingUri {
    /// Normalized `https://...` gateway base URL (without trailing slash).
    pub gateway_url: String,
    /// One-time pairing secret extracted from the QR URI.
    pub secret: String,
}

/// Device authorization tier assigned to this paired mobile device.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, uniffi::Enum)]
pub enum MobilePermissionTier {
    Full,
    #[default]
    ReadOnly,
}

impl From<PermissionTier> for MobilePermissionTier {
    fn from(value: PermissionTier) -> Self {
        match value {
            PermissionTier::Full => Self::Full,
            PermissionTier::ReadOnly => Self::ReadOnly,
        }
    }
}

/// Successful result of `POST <gateway_url>/api/pair`.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct PairResult {
    pub gateway_url: String,
    pub gateway_id: String,
    pub device_id: String,
    pub token: String,
    pub device_name: String,
    pub protocol_version: u32,
    pub permission_tier: MobilePermissionTier,
}

impl PairResult {
    pub(crate) fn from_response(gateway_url: String, response: PairResponse) -> Self {
        Self {
            gateway_url,
            gateway_id: response.gateway_id.to_string(),
            device_id: response.device_id.to_string(),
            token: response.token,
            device_name: response.device_name,
            protocol_version: response.protocol_version,
            permission_tier: response.permission_tier.into(),
        }
    }
}

/// Configuration required to instantiate [`crate::MobileClient`].
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileClientConfig {
    /// Gateway base URL (`https://...` or `wss://.../ws`). Cleartext URLs are rejected.
    pub gateway_url: String,
    /// Per-device bearer token obtained from pairing (stored in Android Keystore).
    pub token: String,
    /// Canonical UUID string of this paired device.
    pub device_id: String,
    /// Mobile application version string reported in `ClientMessage::Hello`.
    pub app_version: String,
}

/// Negotiated gateway session metadata returned in `ServerMessage::Hello`.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct GatewayHelloInfo {
    pub protocol_version: u32,
    pub gateway_id: String,
    pub app_version: String,
    pub device_name: String,
    pub permission_tier: MobilePermissionTier,
    pub capabilities: Vec<String>,
}

/// Connection lifecycle state machine surfaced to mobile UI.
#[derive(Clone, Debug, Default, Eq, PartialEq, uniffi::Enum)]
pub enum ConnectionState {
    #[default]
    Disconnected,
    Connecting,
    Authenticating,
    Online,
    Reconnecting {
        attempt: u32,
        next_retry_ms: u64,
    },
    /// Terminal state: authentication or authorization failed (do NOT auto-reconnect).
    AuthFailed {
        message: String,
    },
    /// Terminal state: gateway requires a newer mobile client version (do NOT auto-reconnect).
    UpgradeRequired {
        message: String,
    },
}

/// Transport kind of a host managed by the desktop `HostRegistry`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, uniffi::Enum)]
pub enum MobileHostKind {
    Local,
    Wsl,
    Ssh,
    #[default]
    Unknown,
}

impl From<HostKind> for MobileHostKind {
    fn from(value: HostKind) -> Self {
        match value {
            HostKind::Local => Self::Local,
            HostKind::Wsl => Self::Wsl,
            HostKind::Ssh => Self::Ssh,
            HostKind::Unknown => Self::Unknown,
        }
    }
}

/// Live connectivity state of a host managed by the desktop.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, uniffi::Enum)]
pub enum MobileHostConnectionState {
    Connected,
    Connecting,
    Reconnecting,
    Disconnected,
    Error,
    #[default]
    Unknown,
}

impl From<HostConnectionState> for MobileHostConnectionState {
    fn from(value: HostConnectionState) -> Self {
        match value {
            HostConnectionState::Connected => Self::Connected,
            HostConnectionState::Connecting => Self::Connecting,
            HostConnectionState::Reconnecting => Self::Reconnecting,
            HostConnectionState::Disconnected => Self::Disconnected,
            HostConnectionState::Error => Self::Error,
            HostConnectionState::Unknown => Self::Unknown,
        }
    }
}

/// Registered project entry on a host (used for session grouping and `open_terminal`).
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileHostProject {
    pub id: String,
    pub name: String,
}

impl From<HostProjectSummary> for MobileHostProject {
    fn from(value: HostProjectSummary) -> Self {
        Self {
            id: value.id.to_string(),
            name: value.name,
        }
    }
}

/// Summary of a desktop-managed host visible to this mobile device.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileHostSummary {
    pub id: String,
    pub name: String,
    pub kind: MobileHostKind,
    pub state: MobileHostConnectionState,
    pub saved: bool,
    pub allowed: bool,
    pub projects: Vec<MobileHostProject>,
}

impl From<HostSummary> for MobileHostSummary {
    fn from(value: HostSummary) -> Self {
        Self {
            id: value.id,
            name: value.name,
            kind: value.kind.into(),
            state: value.state.into(),
            saved: value.saved,
            allowed: value.allowed,
            projects: value.projects.into_iter().map(Into::into).collect(),
        }
    }
}

/// Flattened CLI conversation summary shown in the mobile conversation list.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileSessionSummary {
    pub host_id: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub session_id: String,
    pub runtime_id: String,
    pub cwd_display: String,
    pub title: Option<String>,
    pub group_label: Option<String>,
    pub exited: bool,
    pub needs_attention: bool,
    pub failed_exit_code: Option<i32>,
    pub last_activity_at: Option<i64>,
    pub last_output_preview: Option<String>,
    pub desktop_viewing: bool,
}

impl From<SessionSummary> for MobileSessionSummary {
    fn from(value: SessionSummary) -> Self {
        Self {
            host_id: value.host_id,
            project_id: value.project_id.map(|id| id.to_string()),
            project_name: value.project_name,
            session_id: value.session_id.to_string(),
            runtime_id: value.runtime_id.to_string(),
            cwd_display: value.cwd_display,
            title: value.title,
            group_label: value.group_label,
            exited: value.exited,
            needs_attention: value.needs_attention,
            failed_exit_code: value.failed_exit_code,
            last_activity_at: value.last_activity_at,
            last_output_preview: value.last_output_preview,
            desktop_viewing: value.desktop_viewing,
        }
    }
}

/// Result of creating a new CLI terminal session via `open_terminal`.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileOpenedTerminal {
    pub host_id: String,
    pub session_id: String,
    pub runtime_id: String,
    pub session: Option<MobileSessionSummary>,
}

/// Entity currently controlling a shared PTY's dimensions (`cols x rows`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, uniffi::Enum)]
pub enum MobileResizeController {
    Desktop,
    Mobile,
    RemoteDesktop,
    #[default]
    Uncontrolled,
}

impl From<ResizeController> for MobileResizeController {
    fn from(value: ResizeController) -> Self {
        match value {
            ResizeController::Desktop => Self::Desktop,
            ResizeController::Mobile => Self::Mobile,
            ResizeController::RemoteDesktop => Self::RemoteDesktop,
            ResizeController::Uncontrolled => Self::Uncontrolled,
        }
    }
}

/// Snapshot returned on `attach_terminal` or automatic reconnect/resync.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileTerminalSnapshot {
    pub host_id: String,
    pub session_id: String,
    pub runtime_id: String,
    pub offset: u64,
    /// When `true`, the UI must clear its terminal buffer and resize to `cols x rows`
    /// before feeding `data`. When `false`, append `data` to the existing terminal state.
    pub reset: bool,
    pub cols: u16,
    pub rows: u16,
    pub exited: bool,
    pub controlled_by: MobileResizeController,
    pub data: Vec<u8>,
}

impl MobileTerminalSnapshot {
    pub(crate) fn from_protocol(
        host_id: String,
        session_id: String,
        runtime_id: String,
        snapshot: &TerminalSnapshot,
        effective_offset: u64,
        effective_data: Vec<u8>,
    ) -> Self {
        Self {
            host_id,
            session_id,
            runtime_id,
            offset: effective_offset,
            reset: snapshot.reset,
            cols: snapshot.cols,
            rows: snapshot.rows,
            exited: snapshot.exited,
            controlled_by: snapshot.controlled_by.into(),
            data: effective_data,
        }
    }
}

/// Reason a CLI session is requesting user attention.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, uniffi::Enum)]
pub enum MobileAttentionKind {
    Bell,
    Notification,
    CommandFailed,
    #[default]
    Unknown,
}

impl From<AttentionKind> for MobileAttentionKind {
    fn from(value: AttentionKind) -> Self {
        match value {
            AttentionKind::Bell => Self::Bell,
            AttentionKind::Notification => Self::Notification,
            AttentionKind::CommandFailed => Self::CommandFailed,
            AttentionKind::Unknown => Self::Unknown,
        }
    }
}

/// Result of staging a file/image attachment into a remote host for CLI input.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct MobileStagedAttachment {
    pub batch_id: String,
    pub complete: bool,
    pub staged_path: Option<String>,
    pub received_bytes: u64,
}

/// Callback interface implemented by Android (Kotlin) / iOS (Swift) to receive
/// ordered connection, session, and terminal stream updates from [`crate::MobileClient`].
#[uniffi::export(callback_interface)]
pub trait MobileEventListener: Send + Sync {
    fn on_connection_state_changed(&self, state: ConnectionState);
    fn on_hello(&self, info: GatewayHelloInfo);
    fn on_hosts_updated(&self, hosts: Vec<MobileHostSummary>);
    fn on_host_state_changed(&self, host_id: String, state: MobileHostConnectionState);
    fn on_sessions_updated(&self, sessions: Vec<MobileSessionSummary>);
    fn on_session_updated(&self, session: MobileSessionSummary);
    fn on_session_removed(&self, host_id: String, session_id: String);
    fn on_session_attention(
        &self,
        host_id: String,
        session_id: String,
        kind: MobileAttentionKind,
        summary: Option<String>,
    );
    fn on_terminal_snapshot(&self, snapshot: MobileTerminalSnapshot);
    fn on_terminal_output(
        &self,
        host_id: String,
        session_id: String,
        runtime_id: String,
        offset: u64,
        data: Vec<u8>,
    );
    fn on_terminal_resized(
        &self,
        host_id: String,
        session_id: String,
        cols: u16,
        rows: u16,
        controlled_by: MobileResizeController,
    );
    fn on_terminal_exited(&self, host_id: String, session_id: String, runtime_id: String);
    fn on_error(&self, message: String);
}
