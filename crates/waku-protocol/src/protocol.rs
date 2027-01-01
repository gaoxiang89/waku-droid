use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::model::Project;
use crate::workspace::{WorkspaceOperation, WorkspaceResult};

/// Wire protocol revision shared by the desktop, daemon, and CLI clients.
///
/// Bump this whenever [`ClientMessage`], [`Command`], [`WorkspaceOperation`],
/// or [`WorkspaceResult`] gains, loses, or renames a variant, field, or tag.
/// Older daemons do not ignore unknown requests: they fail to deserialize the
/// whole message and answer "the daemon could not parse this request", which
/// surfaces as a broken feature instead of a version mismatch the app can
/// repair. A client and daemon that disagree here are refused at the
/// handshake, and the desktop replaces a stale local or remote daemon.
pub const PROTOCOL_VERSION: u32 = 20;
pub const MAX_WIRE_MESSAGE_BYTES: usize = 48 * 1024 * 1024;
pub const DAEMON_TOKEN_ENV: &str = "WAKU_DAEMON_TOKEN";
pub const DAEMON_ADDRESS_ENV: &str = "WAKU_DAEMON_ADDRESS";
pub const APP_EXECUTABLE_ENV: &str = "WAKU_APP_EXECUTABLE";
pub const OPEN_SCOPE_ENV: &str = "WAKU_OPEN_SCOPE";
pub const OPEN_SCOPE_REMOTE: &str = "remote";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ClientKind {
    #[default]
    Other,
    Desktop,
    RemoteDesktop,
    Cli,
    RemoteCli,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DaemonReady {
    pub address: String,
    pub protocol_version: u32,
    pub pid: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ClientMessage {
    Hello {
        protocol_version: u32,
        token: String,
        client_id: Uuid,
        #[serde(default)]
        resume_from: Vec<ReplayCursor>,
        #[serde(default)]
        client_kind: ClientKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_pid: Option<u32>,
    },
    Request(Request),
    Shutdown,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub request_id: Uuid,
    /// Terminal runtime identity for commands that target a terminal; nil for
    /// daemon-wide commands such as workspace operations and project catalog
    /// reads.
    pub session_id: Uuid,
    /// Generation of the target terminal runtime.
    pub runtime_id: Uuid,
    pub command: Command,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ReplayCursor {
    pub session_id: Uuid,
    pub runtime_id: Uuid,
    /// Identifies the daemon process that assigned `sequence`.
    pub epoch: Uuid,
    pub sequence: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Command {
    Agent {
        owner: Uuid,
        /// Resolved from the desktop catalog, never from a mobile path.
        root: Option<PathBuf>,
        action: AgentAction,
    },
    /// Project catalog persisted on the daemon host.
    LoadProjects,
    SaveProjects {
        projects: Vec<Project>,
    },
    Workspace {
        operation: WorkspaceOperation,
    },
    /// Ask connected desktop apps to focus and optionally open a workspace path
    /// on this host (or on `host` when forwarded through the local daemon).
    OpenWorkspace {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    OpenTerminal {
        #[serde(rename = "cwd")]
        cwd: PathBuf,
        cols: u16,
        rows: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        colors: Option<TerminalThemeColors>,
    },
    WriteTerminal {
        #[serde(with = "base64_bytes")]
        #[ts(type = "string")]
        data: Vec<u8>,
    },
    ResizeTerminal {
        cols: u16,
        rows: u16,
    },
    SetTerminalColors {
        colors: TerminalThemeColors,
    },
    CloseTerminal,
    /// Upload one piece of a pasted file or directory to the daemon host,
    /// staged under the system temp directory. Repeated calls with the same
    /// `batch_id` and `name` build one directory tree; the returned path is
    /// the top-level entry to paste into the terminal.
    StagePastedFile {
        batch_id: Uuid,
        name: String,
        relative_path: String,
        #[serde(with = "base64_bytes")]
        #[ts(type = "string")]
        bytes: Vec<u8>,
    },
    /// Reattach without creating or replacing a process. Output offsets are
    /// terminal-owned and independent of a transport's event sequence.
    AttachTerminal {
        after: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        colors: Option<TerminalThemeColors>,
    },
    ListTerminals,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AgentKind {
    Agy,
    Codex,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum AgentAction {
    List {},
    Project {
        project_id: Uuid,
    },
    Read {
        id: Uuid,
        after: Option<u64>,
    },
    Send {
        id: Uuid,
        project_id: Uuid,
        message_id: Uuid,
        provider: AgentKind,
        text: String,
        #[serde(default)]
        attachments: Vec<PathBuf>,
        model: Option<String>,
        #[serde(default)]
        plan: bool,
    },
    Respond {
        id: Uuid,
        token: Uuid,
        option: String,
    },
    Cancel {
        id: Uuid,
        message_id: Uuid,
    },
    Delete {
        id: Uuid,
    },
}

/// Generic sequenced event frame used for streaming terminal output.
#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct WireEvent {
    pub kind: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

impl WireEvent {
    pub fn new(kind: impl Into<String>, payload: serde_json::Value) -> Self {
        Self {
            kind: kind.into(),
            payload,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SequencedEvent {
    pub session_id: Uuid,
    pub runtime_id: Uuid,
    /// Changes whenever the daemon restarts, so a reused runtime id can begin
    /// again at sequence one without being mistaken for an old event.
    pub epoch: Uuid,
    pub sequence: u64,
    pub event: WireEvent,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ServerMessage {
    Hello {
        protocol_version: u32,
        daemon_version: String,
    },
    Rejected {
        message: String,
    },
    Response {
        request_id: Uuid,
        outcome: ResponseOutcome,
    },
    Event(SequencedEvent),
    /// The daemon-owned project catalog changed through another client.
    ProjectsChanged {
        revision: u64,
    },
    /// A CLI or other client asked connected desktop apps to activate and
    /// optionally open a workspace path.
    OpenWorkspace {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    ShuttingDown,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ResponseOutcome {
    Ok { payload: ResponsePayload },
    Error { error: RpcError },
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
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
    Projects {
        projects: Vec<Project>,
    },
    Terminals {
        terminals: Vec<TerminalInfo>,
        /// Optional so a new desktop can still attach to an older resident daemon.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        local_layouts: Vec<serde_json::Value>,
    },
    TerminalOutput {
        snapshot: TerminalOutput,
    },
    Workspace {
        result: WorkspaceResult,
    },
    PastedFile {
        path: PathBuf,
    },
    WorkspaceOpened {
        delivered: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        desktop_pid: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved_path: Option<String>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TerminalInfo {
    pub session_id: Uuid,
    pub runtime_id: Uuid,
    pub cwd: PathBuf,
    pub exited: bool,
}

/// Active terminal surface and foreground palette used by the daemon to
/// answer OSC 10/11/12/4 color queries locally without a client round-trip.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TerminalThemeColors {
    pub is_dark: bool,
    pub foreground: u32,
    pub background: u32,
    pub cursor: u32,
}

impl Default for TerminalThemeColors {
    fn default() -> Self {
        Self {
            is_dark: true,
            foreground: 0xe2e2e2,
            background: 0x151515,
            cursor: 0xe2e2e2,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TerminalOutput {
    pub offset: u64,
    pub reset: bool,
    pub cols: u16,
    pub rows: u16,
    pub exited: bool,
    #[serde(with = "base64_bytes")]
    #[ts(type = "string")]
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
pub struct RpcError {
    pub message: String,
}

impl From<anyhow::Error> for RpcError {
    fn from(error: anyhow::Error) -> Self {
        Self {
            message: error.to_string(),
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_listing_without_layouts_keeps_the_existing_wire_format() {
        let legacy = serde_json::json!({"type":"terminals", "terminals":[]});
        let response: ResponsePayload = serde_json::from_value(legacy.clone()).unwrap();
        assert!(
            matches!(&response, ResponsePayload::Terminals {local_layouts, ..} if local_layouts.is_empty())
        );
        assert_eq!(serde_json::to_value(response).unwrap(), legacy);
    }

    #[test]
    fn binary_payloads_use_base64_json_strings() {
        let command = Command::WriteTerminal {
            data: vec![0, 1, 2, 255],
        };
        let json = serde_json::to_value(&command).unwrap();
        assert_eq!(json["type"], "writeTerminal");
        assert_eq!(json["data"], "AAEC/w==");
        let Command::WriteTerminal { data } = serde_json::from_value(json).unwrap() else {
            panic!("unexpected command variant");
        };
        assert_eq!(data, vec![0, 1, 2, 255]);
    }

    #[test]
    fn terminal_theme_colors_commands_use_stable_camel_case_fields() {
        let colors = TerminalThemeColors {
            is_dark: false,
            foreground: 0x242424,
            background: 0xffffff,
            cursor: 0x242424,
        };
        let set = serde_json::to_value(Command::SetTerminalColors { colors }).unwrap();
        assert_eq!(set["type"], "setTerminalColors");
        assert_eq!(set["colors"]["isDark"], false);
        assert_eq!(set["colors"]["foreground"], 0x242424);
        assert_eq!(set["colors"]["background"], 0xffffff);
        assert_eq!(set["colors"]["cursor"], 0x242424);

        let open_without_colors: Command = serde_json::from_value(serde_json::json!({
            "type": "openTerminal",
            "cwd": "/tmp",
            "cols": 80,
            "rows": 24,
        }))
        .unwrap();
        assert!(matches!(
            open_without_colors,
            Command::OpenTerminal { colors: None, .. }
        ));

        let attach_without_colors: Command = serde_json::from_value(serde_json::json!({
            "type": "attachTerminal",
            "after": null,
        }))
        .unwrap();
        assert!(matches!(
            attach_without_colors,
            Command::AttachTerminal { colors: None, .. }
        ));
    }
}
