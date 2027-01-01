//! Shared Rust mobile core (`waku-mobile-core`) with UniFFI bindings for
//! Android (Kotlin) and future iOS (Swift) CLI remote clients.
//!
//! Exposes strictly CLI-conversation operations (pairing, host/session listing,
//! terminal attach/detach/write/resize/close, and chunked attachment staging).
//! Never exposes workspace, file-tree, Git, or daemon shutdown APIs.

uniffi::setup_scaffolding!();

pub mod client;
pub mod composer;
pub mod error;
pub mod pairing;
pub mod stream;
mod tls;
pub mod types;
mod url_util;

pub use client::{ATTACHMENT_CHUNK_BYTES, InternalClientOptions, MobileClient};
pub use error::MobileError;
pub use pairing::{pair_gateway_async, pair_gateway_internal};
pub use stream::{BinaryChunkOutcome, ResyncRequest, StreamKey, TerminalStreamTracker};
pub use tls::configure_gateway_trust;
pub use types::{
    ConnectionState, GatewayHelloInfo, MobileAttentionKind, MobileClientConfig,
    MobileEventListener, MobileHostConnectionState, MobileHostKind, MobileHostProject,
    MobileHostSummary, MobileOpenedTerminal, MobilePermissionTier, MobileResizeController,
    MobileSessionSummary, MobileStagedAttachment, MobileTerminalSnapshot, PairResult, PairingUri,
};

/// Parse a `narel-pair://v1?url=<https_url>&secret=<secret>` QR URI strictly.
#[uniffi::export]
pub fn parse_pairing_uri(uri: String) -> Result<PairingUri, MobileError> {
    pairing::parse_pairing_uri(&uri)
}

/// Exchange a one-time pairing secret with `POST <gateway_url>/api/pair` over HTTPS
/// (pure-Rust TLS, zero `Origin` header).
#[uniffi::export]
pub fn pair_gateway(
    gateway_url: String,
    secret: String,
    device_name: String,
) -> Result<PairResult, MobileError> {
    client::shared_runtime().block_on(async move {
        pairing::pair_gateway_async(&gateway_url, &secret, &device_name).await
    })
}

/// Encode chat-style composer input into PTY bytes (optional bracketed paste + `\r`).
#[uniffi::export]
pub fn encode_composer_payload(text: String, bracketed_paste: bool) -> Vec<u8> {
    composer::encode_composer_payload(&text, bracketed_paste)
}
