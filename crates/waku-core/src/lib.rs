#![recursion_limit = "256"]

//! Narel's daemon-side core: terminals, workspace files, Git operations, and
//! the project catalog. Client applications depend on `waku-client` rather
//! than this crate.

rust_i18n::i18n!("../../locales", fallback = "en");

macro_rules! tr {
    ($key:expr) => {
        crate::i18n::translate($key)
    };
    ($key:expr, $($args:tt)*) => {
        rust_i18n::t!($key, $($args)*).into_owned()
    };
}

mod agent;
pub mod command_env;
pub mod daemon;
mod fs_ext;
pub mod git_branch;
pub mod git_commit;
pub mod git_graph;
pub mod git_graph_ops;
mod git_snapshot;
pub mod i18n;
pub mod identity;
pub mod project_store;
mod protocol;
pub mod server;
pub mod terminal;
mod terminal_state;
pub mod theme;
pub mod workspace;
mod workspace_watch;

#[cfg(windows)]
mod process_tree;

pub use project_store::DATA_DIRECTORY_ENV;
pub use protocol::{
    APP_EXECUTABLE_ENV, ClientKind, ClientMessage, Command, DAEMON_ADDRESS_ENV, DAEMON_TOKEN_ENV,
    DaemonReady, MAX_WIRE_MESSAGE_BYTES, OPEN_SCOPE_ENV, OPEN_SCOPE_REMOTE, PROTOCOL_VERSION,
    ReplayCursor, Request, ResponseOutcome, ResponsePayload, RpcError, SequencedEvent,
    ServerMessage, WireEvent,
};
pub use server::{Backend, EventSink, ServerOptions, serve};
pub use workspace::{WorkspaceOperation, WorkspaceResult};
