//! Error types returned by [`crate::GatewayServer`] and [`crate::GatewayHandle`].

use thiserror::Error;
use uuid::Uuid;

/// Errors produced when configuring, starting, or managing the desktop gateway.
#[derive(Debug, Error)]
pub enum GatewayError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("configuration serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("failed to bind gateway listener on {addr}: {source}")]
    Bind {
        addr: String,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to start gateway async runtime: {0}")]
    Runtime(String),

    #[error("device {0} was not found")]
    DeviceNotFound(Uuid),

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
}
