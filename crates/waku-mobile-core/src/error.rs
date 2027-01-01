//! Error types exposed across the UniFFI boundary.

use thiserror::Error;

/// Structured error type returned by `waku-mobile-core` functions and methods.
///
/// Variant payload fields are intentionally named `detail` (never `message`) so
/// UniFFI-generated Kotlin `MobileException` subclasses do not collide with
/// `kotlin.Throwable.message`.
#[derive(Clone, Debug, Error, Eq, PartialEq, uniffi::Error)]
pub enum MobileError {
    #[error("invalid pairing URI: {detail}")]
    InvalidPairingUri { detail: String },

    #[error("insecure URL rejected: {detail}")]
    InsecureUrl { detail: String },

    #[error("invalid argument: {detail}")]
    InvalidArgument { detail: String },

    #[error("pairing rejected (HTTP {status_code}): {detail}")]
    PairingRejected {
        status_code: u16,
        code: Option<String>,
        detail: String,
        retryable: bool,
    },

    #[error("network error: {detail}")]
    Network { detail: String },

    #[error("not connected: {detail}")]
    NotConnected { detail: String },

    #[error("send failed: {detail}")]
    SendFailed { detail: String },

    #[error("protocol error: {detail}")]
    Protocol { detail: String },

    #[error("gateway RPC error: {detail}")]
    Rpc {
        code: Option<String>,
        detail: String,
    },

    #[error("operation timed out: {detail}")]
    Timeout { detail: String },

    #[error("attachment size {size_bytes} bytes exceeds maximum {max_bytes} bytes")]
    AttachmentTooLarge { size_bytes: u64, max_bytes: u64 },
}

impl MobileError {
    pub fn invalid_pairing_uri(detail: impl Into<String>) -> Self {
        Self::InvalidPairingUri {
            detail: detail.into(),
        }
    }

    pub fn insecure_url(detail: impl Into<String>) -> Self {
        Self::InsecureUrl {
            detail: detail.into(),
        }
    }

    pub fn invalid_argument(detail: impl Into<String>) -> Self {
        Self::InvalidArgument {
            detail: detail.into(),
        }
    }

    pub fn network(detail: impl Into<String>) -> Self {
        Self::Network {
            detail: detail.into(),
        }
    }

    pub fn not_connected(detail: impl Into<String>) -> Self {
        Self::NotConnected {
            detail: detail.into(),
        }
    }

    pub fn send_failed(detail: impl Into<String>) -> Self {
        Self::SendFailed {
            detail: detail.into(),
        }
    }

    pub fn protocol(detail: impl Into<String>) -> Self {
        Self::Protocol {
            detail: detail.into(),
        }
    }

    pub fn rpc(code: Option<String>, detail: impl Into<String>) -> Self {
        Self::Rpc {
            code,
            detail: detail.into(),
        }
    }

    pub fn timeout(detail: impl Into<String>) -> Self {
        Self::Timeout {
            detail: detail.into(),
        }
    }
}
