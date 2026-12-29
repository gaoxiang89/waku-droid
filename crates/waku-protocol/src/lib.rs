//! Versioned, transport-neutral wire contract shared by clients and the
//! daemon.

rust_i18n::i18n!("../../locales", fallback = "en");

// `i18n!` reads these files in a proc macro. Explicit includes make them
// visible to Cargo's dependency tracker, so locale-only edits rebuild this
// shared translation registry under the development watcher.
const _LOCALE_SOURCES: [&str; 3] = [
    include_str!("../../../locales/app.yml"),
    include_str!("../../../locales/zh-CN.yml"),
    include_str!("../../../locales/ja.yml"),
];

pub mod bridge;
pub mod git;
pub mod i18n;
pub mod identity;
pub mod lexical_path;
pub mod model;
pub mod protocol;
pub mod shell_integration;
pub mod theme;
pub mod workspace;

pub use protocol::{
    APP_EXECUTABLE_ENV, ClientKind, ClientMessage, Command, DAEMON_ADDRESS_ENV, DAEMON_TOKEN_ENV,
    DaemonReady, MAX_WIRE_MESSAGE_BYTES, OPEN_SCOPE_ENV, OPEN_SCOPE_REMOTE, PROTOCOL_VERSION,
    ReplayCursor, Request, ResponseOutcome, ResponsePayload, RpcError, SequencedEvent,
    ServerMessage, TerminalInfo, TerminalOutput, TerminalThemeColors, WireEvent,
};
pub use workspace::{WorkspaceOperation, WorkspaceResult};
