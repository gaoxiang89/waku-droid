//! Error types exposed across the UniFFI boundary.

use thiserror::Error;

/// Structured error type returned by `waku-mobile-core` functions and methods.
#[derive(Clone, Debug, Error, Eq, PartialEq, uniffi::Error)]
pub enum MobileError {
    #[error("invalid pairing URI: {message}")]
    InvalidPairingUri { message: String },

    #[error("insecure URL rejected: {message}")]
    InsecureUrl { message: String },

    #[error("invalid argument: {message}")]
    InvalidArgument { message: String },

    #[error("pairing rejected (HTTP {status_code}): {message}")]
    PairingRejected {
        status_code: u16,
        code: Option<String>,
        message: String,
        retryable: bool,
    },

    #[error("network error: {message}")]
    Network { message: String },

    #[error("not connected: {message}")]
    NotConnected { message: String },

    #[error("send failed: {message}")]
    SendFailed { message: String },

    #[error("protocol error: {message}")]
    Protocol { message: String },

    #[error("gateway RPC error: {message}")]
    Rpc {
        code: Option<String>,
        message: String,
    },

    #[error("operation timed out: {message}")]
    Timeout { message: String },

    #[error("attachment size {size_bytes} bytes exceeds maximum {max_bytes} bytes")]
    AttachmentTooLarge { size_bytes: u64, max_bytes: u64 },
}

impl MobileError {
    pub fn invalid_pairing_uri(message: impl Into<String>) -> Self {
        Self::InvalidPairingUri {
            message: message.into(),
        }
    }

    pub fn insecure_url(message: impl Into<String>) -> Self {
        Self::InsecureUrl {
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::InvalidArgument {
            message: message.into(),
        }
    }

    pub fn network(message: impl Into<String>) -> Self {
        Self::Network {
            message: message.into(),
        }
    }

    pub fn not_connected(message: impl Into<String>) -> Self {
        Self::NotConnected {
            message: message.into(),
        }
    }

    pub fn send_failed(message: impl Into<String>) -> Self {
        Self::SendFailed {
            message: message.into(),
        }
    }

    pub fn protocol(message: impl Into<String>) -> Self {
        Self::Protocol {
            message: message.into(),
        }
    }

    pub fn rpc(code: Option<String>, message: impl Into<String>) -> Self {
        Self::Rpc {
            code,
            message: message.into(),
        }
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::Timeout {
            message: message.into(),
        }
    }
}
