//! Versioned, CLI-focused wire protocol shared by the Waku desktop remote
//! gateway (`waku-gateway`) and mobile clients (`waku-mobile-core`).
//!
//! This crate intentionally exposes only host/session listing and terminal
//! conversation controls. It never defines workspace, file-tree, Git, or
//! daemon shutdown operations.

pub mod binary;
pub mod pairing;
pub mod protocol;

pub use binary::{
    BINARY_FRAME_HEADER_LEN, BINARY_FRAME_KIND_TERMINAL_OUTPUT, BINARY_FRAME_VERSION_1,
    BinaryFrame, BinaryFrameError, BinaryFrameKind, TerminalOutputFrame, decode_binary_frame,
    encode_terminal_output, encode_terminal_output_into,
};
pub use pairing::{PairError, PairRequest, PairResponse};
pub use protocol::{
    AttentionKind, CAPABILITY_AGENT_CHAT, CAPABILITY_ATTENTION_ACK,
    CAPABILITY_BINARY_TERMINAL_OUTPUT, CAPABILITY_RESIZE_TAKEOVER, CAPABILITY_TERMINAL_ATTACHMENTS,
    ClientMessage, DEFAULT_GATEWAY_PORT, ERR_FORBIDDEN, ERR_HOST_NOT_ALLOWED, ERR_INTERNAL,
    ERR_INVALID_ARGUMENT, ERR_PROJECT_NOT_FOUND, ERR_QUOTA_EXCEEDED, ERR_READ_ONLY,
    ERR_SESSION_NOT_FOUND, ERR_UNAUTHORIZED, ERR_UNSUPPORTED_COMMAND, GATEWAY_PROTOCOL_VERSION,
    GatewayCommand, GatewayEvent, GatewayRequest, HostConnectionState, HostKind,
    HostProjectSummary, HostSummary, MAX_ATTACHMENT_BYTES, MAX_GATEWAY_MESSAGE_BYTES,
    MIN_SUPPORTED_PROTOCOL_VERSION, PermissionTier, ProtocolVersionMismatch, ResizeController,
    ResponseOutcome, ResponsePayload, RpcError, ServerMessage, SessionSummary, TerminalSnapshot,
    negotiate_protocol_version,
};
