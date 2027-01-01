//! Desktop-embedded asynchronous remote gateway (`waku-gateway`).
//!
//! Runs an isolated 1–2 thread `tokio` runtime bound strictly to
//! `127.0.0.1:<port>` (default `17420`), exposing only `POST /api/pair` and
//! `GET /ws` for CLI-focused mobile clients. Desktop UI code interacts solely
//! through synchronous, non-blocking [`GatewayHandle`] methods and
//! [`GatewayCatalog`] snapshots.

pub mod audit;
pub mod catalog;
pub mod config;
pub mod error;
pub mod security;
pub mod server;
pub mod terminal;

pub use audit::{AuditEvent, AuditLogger};
pub use catalog::{
    DesktopTerminalMeta, GatewayCatalog, GatewayControlCommand, GatewayRuntimeStatus,
    HostCatalogEntry, ProjectCatalogEntry,
};
pub use config::{
    DEFAULT_HANDSHAKE_TIMEOUT, DEFAULT_HOURLY_ATTACHMENT_QUOTA_BYTES,
    DEFAULT_MAX_TOTAL_CONNECTIONS, DEFAULT_MAX_UNAUTHENTICATED_CONNECTIONS,
    DEFAULT_OUTBOUND_MAX_BYTES, DEFAULT_OUTBOUND_MAX_FRAMES, DEFAULT_OUTPUT_COALESCE_INTERVAL,
    DEFAULT_PAIRING_TTL, DEFAULT_WS_IDLE_TIMEOUT, DEFAULT_WS_PING_INTERVAL,
    GATEWAY_AUDIT_LOG_FILENAME, GATEWAY_CONFIG_FILENAME, GatewayConfig, GatewayServerOptions,
    PairedDeviceInfo, PairedDeviceRecord, audit_log_path_for_config, default_gateway_config_path,
    is_host_allowed, restrict_path_to_current_user, write_private_json_atomically,
};
pub use error::GatewayError;
pub use security::{
    ATTACHMENT_QUOTA_WINDOW, MAX_PAIRING_FAILURES, PairingWindowInfo, build_pairing_uri,
    sha256_hex, verify_token_constant_time,
};
pub use server::{GatewayHandle, GatewayServer};
pub use waku_gateway_protocol::{
    AttentionKind, DEFAULT_GATEWAY_PORT, GATEWAY_PROTOCOL_VERSION, HostConnectionState, HostKind,
    PermissionTier, ResizeController, SessionSummary,
};
