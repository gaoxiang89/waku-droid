//! Structured JSONL audit logger for gateway security and routing events.
//!
//! Writes append-only lines to `gateway-audit.log` alongside `gateway.json`.
//! By design, no variant or field ever accepts a raw pairing secret or device
//! bearer token.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;

use chrono::Utc;
use parking_lot::Mutex;
use serde::Serialize;
use uuid::Uuid;
use waku_gateway_protocol::PermissionTier;

use crate::config::restrict_path_to_current_user;

/// Structured audit event payload (never contains secrets or bearer tokens).
#[derive(Clone, Debug, Serialize)]
#[serde(
    tag = "event",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum AuditEvent {
    GatewayStarted {
        gateway_id: Uuid,
        listen_addr: String,
    },
    GatewayStopped {
        gateway_id: Uuid,
    },
    PairingWindowOpened {
        ttl_secs: u64,
        permission_tier: PermissionTier,
        allowed_hosts: Option<Vec<String>>,
    },
    PairingWindowClosed {
        reason: String,
    },
    PairingSucceeded {
        device_id: Uuid,
        device_name: String,
        permission_tier: PermissionTier,
    },
    PairingFailed {
        reason: String,
        attempts: u32,
        client_key: String,
    },
    PairingCircuitBreakerTripped {
        failures: u32,
        client_key: String,
    },
    OriginRejected {
        endpoint: String,
    },
    RateLimited {
        endpoint: String,
        client_key: String,
    },
    AuthFailed {
        device_id: Option<Uuid>,
        reason: String,
        client_key: String,
    },
    ClientConnected {
        device_id: Uuid,
        device_name: String,
        permission_tier: PermissionTier,
        protocol_version: u32,
        app_version: String,
    },
    ClientDisconnected {
        device_id: Uuid,
        reason: String,
    },
    DeviceRevoked {
        device_id: Uuid,
        disconnected_connections: usize,
    },
    DevicePolicyUpdated {
        device_id: Uuid,
        permission_tier: PermissionTier,
        allowed_hosts: Option<Vec<String>>,
    },
    HostRouted {
        device_id: Uuid,
        host_id: String,
        command: String,
    },
    PermissionDenied {
        device_id: Uuid,
        command: String,
        host_id: Option<String>,
        reason: String,
    },
    QuotaExceeded {
        device_id: Uuid,
        host_id: String,
        requested_bytes: u64,
        reason: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AuditLine<'a> {
    ts: String,
    #[serde(flatten)]
    event: &'a AuditEvent,
}

/// Thread-safe append-only JSONL audit logger.
pub struct AuditLogger {
    path: PathBuf,
    lock: Mutex<()>,
}

impl AuditLogger {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one structured JSONL record to `gateway-audit.log`.
    ///
    /// Failures are swallowed after best-effort creation so an unwritable log
    /// path never panics the gateway runtime.
    pub fn log(&self, event: AuditEvent) {
        let _guard = self.lock.lock();
        let line = AuditLine {
            ts: Utc::now().to_rfc3339(),
            event: &event,
        };
        let Ok(mut serialized) = serde_json::to_vec(&line) else {
            return;
        };
        serialized.push(b'\n');

        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }

        let existed = self.path.exists();
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        options.mode(0o600);

        if let Ok(mut file) = options.open(&self.path) {
            if !existed {
                let _ = restrict_path_to_current_user(&self.path);
            }
            let _ = file.write_all(&serialized);
            let _ = file.flush();
        }
    }
}
