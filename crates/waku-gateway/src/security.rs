//! Cryptographic primitives, pairing window & circuit breaker, rate limiting,
//! and per-device attachment quota tracking.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use chrono::Utc;
use rand::RngCore as _;
use rand::rngs::OsRng;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use uuid::Uuid;
use waku_gateway_protocol::PermissionTier;

/// Global consecutive pairing failure limit that immediately trips the circuit
/// breaker, voids the active secret, and closes the pairing window.
pub const MAX_PAIRING_FAILURES: u32 = 5;

/// Sliding window duration for per-device attachment upload quota (1 hour).
pub const ATTACHMENT_QUOTA_WINDOW: Duration = Duration::from_secs(60 * 60);

/// Maximum concurrent in-progress staged attachments per device.
pub const MAX_IN_PROGRESS_ATTACHMENTS_PER_DEVICE: usize = 4;

/// Maximum age of an incomplete staged attachment upload before eviction.
pub const STALE_ATTACHMENT_UPLOAD_TTL: Duration = Duration::from_secs(5 * 60);

/// Generate a 128-bit (16-byte) cryptographically random hex pairing secret.
pub fn generate_pairing_secret() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Generate a 256-bit (32-byte) cryptographically random hex device token.
pub fn generate_device_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Compute the SHA-256 digest of `input` as a 32-byte array.
pub fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Compute the lowercase hex-encoded SHA-256 digest of `input`.
pub fn sha256_hex(input: &[u8]) -> String {
    hex::encode(sha256_bytes(input))
}

/// Constant-time verification of a plaintext `candidate_token` against a stored
/// lowercase/uppercase hex SHA-256 digest.
///
/// Always performs a 32-byte constant-time comparison even when `expected_hex`
/// is missing or malformed so timing does not reveal whether a device exists.
pub fn verify_token_constant_time(candidate_token: &str, expected_hex: Option<&str>) -> bool {
    let candidate_digest = sha256_bytes(candidate_token.as_bytes());
    let mut expected_digest = [0u8; 32];
    let mut valid_hex = false;

    if let Some(hex_str) = expected_hex
        && hex_str.len() == 64
        && hex::decode_to_slice(hex_str, &mut expected_digest).is_ok()
    {
        valid_hex = true;
    }

    let equal = bool::from(candidate_digest.ct_eq(&expected_digest));
    equal && valid_hex
}

/// Constant-time comparison of two secret strings via their SHA-256 digests so
/// neither contents nor length leak via timing.
pub fn constant_time_secret_eq(a: &str, b: &str) -> bool {
    let da = sha256_bytes(a.as_bytes());
    let db = sha256_bytes(b.as_bytes());
    bool::from(da.ct_eq(&db))
}

/// Build the `narel-pair://v1?url=...&secret=...` pairing URI for QR display.
pub fn build_pairing_uri(base_url: &str, secret: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("url", base_url)
        .append_pair("secret", secret)
        .finish();
    format!("narel-pair://v1?{query}")
}

/// Information returned to the desktop UI when a pairing window is opened.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairingWindowInfo {
    pub secret: String,
    pub pairing_uri: String,
    pub expires_at: i64,
    pub allowed_hosts: Option<Vec<String>>,
    pub permission_tier: PermissionTier,
}

#[derive(Clone, Debug)]
struct ActivePairingWindow {
    secret: String,
    expires_at_instant: Instant,
    expires_at_epoch: i64,
    allowed_hosts: Option<Vec<String>>,
    permission_tier: PermissionTier,
    failure_count: u32,
}

/// Outcome of validating a `POST /api/pair` secret submission.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PairingCheckOutcome {
    Accepted {
        allowed_hosts: Option<Vec<String>>,
        permission_tier: PermissionTier,
    },
    WindowClosed,
    WindowExpired,
    InvalidSecret {
        attempts: u32,
    },
    CircuitBreakerTripped {
        failures: u32,
    },
}

/// State machine for the single-use, TTL-bounded, circuit-breaker-protected
/// pairing window (disabled by default).
#[derive(Debug, Default)]
pub struct PairingWindowManager {
    active: Option<ActivePairingWindow>,
}

impl PairingWindowManager {
    pub fn open(
        &mut self,
        ttl: Duration,
        base_url: &str,
        allowed_hosts: Option<Vec<String>>,
        permission_tier: PermissionTier,
    ) -> PairingWindowInfo {
        let secret = generate_pairing_secret();
        let pairing_uri = build_pairing_uri(base_url, &secret);
        let now_instant = Instant::now();
        let expires_at_instant = now_instant + ttl;
        let expires_at_epoch = Utc::now().timestamp() + ttl.as_secs() as i64;

        self.active = Some(ActivePairingWindow {
            secret: secret.clone(),
            expires_at_instant,
            expires_at_epoch,
            allowed_hosts: allowed_hosts.clone(),
            permission_tier,
            failure_count: 0,
        });

        PairingWindowInfo {
            secret,
            pairing_uri,
            expires_at: expires_at_epoch,
            allowed_hosts,
            permission_tier,
        }
    }

    pub fn close(&mut self) -> bool {
        self.active.take().is_some()
    }

    /// Returns `(is_active, expires_at_epoch)` after pruning any expired window.
    pub fn status(&mut self) -> (bool, Option<i64>) {
        if let Some(window) = &self.active {
            if Instant::now() >= window.expires_at_instant {
                self.active = None;
                return (false, None);
            }
            return (true, Some(window.expires_at_epoch));
        }
        (false, None)
    }

    /// Validate a pairing secret submission. On success, immediately consumes
    /// and closes the window (single-use). On the 5th global failure, trips
    /// the circuit breaker and voids the window.
    pub fn verify_and_consume(&mut self, submitted_secret: &str) -> PairingCheckOutcome {
        let Some(window) = self.active.as_mut() else {
            return PairingCheckOutcome::WindowClosed;
        };

        if Instant::now() >= window.expires_at_instant {
            self.active = None;
            return PairingCheckOutcome::WindowExpired;
        }

        if constant_time_secret_eq(submitted_secret, &window.secret) {
            let consumed = self.active.take().expect("active window present");
            return PairingCheckOutcome::Accepted {
                allowed_hosts: consumed.allowed_hosts,
                permission_tier: consumed.permission_tier,
            };
        }

        window.failure_count = window.failure_count.saturating_add(1);
        let attempts = window.failure_count;
        if attempts >= MAX_PAIRING_FAILURES {
            self.active = None;
            PairingCheckOutcome::CircuitBreakerTripped { failures: attempts }
        } else {
            PairingCheckOutcome::InvalidSecret { attempts }
        }
    }
}

/// Global token-bucket rate limiter for `POST /api/pair`.
#[derive(Debug)]
pub struct GlobalRateLimiter {
    capacity: f64,
    tokens: f64,
    refill_per_sec: f64,
    last_refill: Instant,
}

impl GlobalRateLimiter {
    pub fn new(capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            capacity,
            tokens: capacity,
            refill_per_sec,
            last_refill: Instant::now(),
        }
    }

    pub fn try_acquire(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        self.last_refill = now;
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Keyed exponential backoff limiter for WebSocket `Hello` auth failures.
///
/// Keyed by client IP ONLY when `trusted_proxy_header` is explicitly configured
/// by the user; otherwise keyed under a single `"global"` bucket so we never
/// ban `127.0.0.1` or disconnect already-authenticated clients.
#[derive(Debug)]
pub struct AuthFailureLimiter {
    entries: HashMap<String, AuthFailureEntry>,
    base_backoff: Duration,
    max_backoff: Duration,
    threshold_before_backoff: u32,
}

#[derive(Clone, Debug)]
struct AuthFailureEntry {
    failures: u32,
    blocked_until: Option<Instant>,
    last_seen: Instant,
}

impl Default for AuthFailureLimiter {
    fn default() -> Self {
        Self::new(Duration::from_millis(500), Duration::from_secs(60), 3)
    }
}

impl AuthFailureLimiter {
    pub fn new(
        base_backoff: Duration,
        max_backoff: Duration,
        threshold_before_backoff: u32,
    ) -> Self {
        Self {
            entries: HashMap::new(),
            base_backoff,
            max_backoff,
            threshold_before_backoff,
        }
    }

    /// Returns `Ok(())` if `key` may attempt authentication, or `Err(wait)` if
    /// currently backed off.
    pub fn check(&mut self, key: &str) -> Result<(), Duration> {
        let now = Instant::now();
        self.prune_stale(now);
        if let Some(entry) = self.entries.get(key)
            && let Some(until) = entry.blocked_until
            && now < until
        {
            return Err(until.duration_since(now));
        }
        Ok(())
    }

    /// Record an authentication failure for `key` and update its backoff window.
    pub fn record_failure(&mut self, key: &str) {
        let now = Instant::now();
        self.prune_stale(now);
        let entry = self
            .entries
            .entry(key.to_string())
            .or_insert(AuthFailureEntry {
                failures: 0,
                blocked_until: None,
                last_seen: now,
            });
        entry.failures = entry.failures.saturating_add(1);
        entry.last_seen = now;
        if entry.failures >= self.threshold_before_backoff {
            let shift = (entry.failures - self.threshold_before_backoff).min(10);
            let factor = 1u32 << shift;
            let backoff = self
                .base_backoff
                .saturating_mul(factor)
                .min(self.max_backoff);
            entry.blocked_until = Some(now + backoff);
        }
    }

    /// Clear accumulated failure state for `key` after a successful auth.
    pub fn record_success(&mut self, key: &str) {
        self.entries.remove(key);
    }

    fn prune_stale(&mut self, now: Instant) {
        if self.entries.len() > 256 {
            let stale_cutoff = Duration::from_secs(10 * 60);
            self.entries
                .retain(|_, entry| now.duration_since(entry.last_seen) < stale_cutoff);
        }
    }
}

/// Extract a client rate-limit bucket key from HTTP headers.
///
/// Only inspects `trusted_proxy_header` when explicitly configured; otherwise
/// returns `"global"` so loopback proxy connections do not trigger per-IP bans.
pub fn extract_client_bucket_key(
    headers: &axum::http::HeaderMap,
    trusted_proxy_header: Option<&str>,
) -> String {
    let Some(header_name) = trusted_proxy_header
        .map(str::trim)
        .filter(|h| !h.is_empty())
    else {
        return "global".to_string();
    };
    let Some(value) = headers.get(header_name).and_then(|v| v.to_str().ok()) else {
        return "global".to_string();
    };
    // For comma-separated proxy chains like X-Forwarded-For, take the leftmost client hop.
    value
        .split(',')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(|s| format!("ip:{s}"))
        .unwrap_or_else(|| "global".to_string())
}

/// Key identifying one in-progress chunked terminal attachment upload.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct UploadKey {
    device_id: Uuid,
    host_id: String,
    batch_id: Uuid,
    file_name: String,
}

#[derive(Debug)]
struct InProgressUpload {
    total_bytes: u64,
    buffer: Vec<u8>,
    updated_at: Instant,
}

/// Error returned when validating or staging a terminal attachment chunk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AttachmentError {
    InvalidArgument(String),
    QuotaExceeded(String),
}

/// Result of appending one chunk into [`AttachmentStagingManager`].
#[derive(Debug, Eq, PartialEq)]
pub enum AttachmentChunkStatus {
    Partial { received_bytes: u64 },
    Complete { bytes: Vec<u8> },
}

/// Tracks per-device sliding-window upload quotas and reassembles chunked
/// `StageTerminalAttachment` uploads before forwarding to the target daemon.
#[derive(Debug)]
pub struct AttachmentStagingManager {
    max_single_file_bytes: u64,
    max_hourly_bytes: u64,
    quota_window: Duration,
    /// Per-device sliding window of `(timestamp, chunk_bytes)`.
    usage: HashMap<Uuid, VecDeque<(Instant, u64)>>,
    in_progress: HashMap<UploadKey, InProgressUpload>,
}

impl AttachmentStagingManager {
    pub fn new(max_single_file_bytes: u64, max_hourly_bytes: u64) -> Self {
        Self {
            max_single_file_bytes,
            max_hourly_bytes,
            quota_window: ATTACHMENT_QUOTA_WINDOW,
            usage: HashMap::new(),
            in_progress: HashMap::new(),
        }
    }

    /// Validate a file name against path traversal and empty values.
    pub fn validate_file_name(file_name: &str) -> Result<(), AttachmentError> {
        if file_name.is_empty() || file_name.len() > 255 {
            return Err(AttachmentError::InvalidArgument(
                "attachment file_name must be 1..=255 bytes".into(),
            ));
        }
        if file_name == "."
            || file_name == ".."
            || file_name.contains('/')
            || file_name.contains('\\')
            || file_name.contains('\0')
        {
            return Err(AttachmentError::InvalidArgument(
                "attachment file_name must be a single safe filename".into(),
            ));
        }
        Ok(())
    }

    /// Process one `StageTerminalAttachment` chunk.
    #[allow(clippy::too_many_arguments)]
    pub fn push_chunk(
        &mut self,
        device_id: Uuid,
        host_id: &str,
        batch_id: Uuid,
        file_name: &str,
        offset: u64,
        total_bytes: u64,
        data: &[u8],
    ) -> Result<AttachmentChunkStatus, AttachmentError> {
        Self::validate_file_name(file_name)?;

        if total_bytes == 0 {
            return Err(AttachmentError::InvalidArgument(
                "attachment total_bytes must be greater than zero".into(),
            ));
        }
        if total_bytes > self.max_single_file_bytes {
            return Err(AttachmentError::QuotaExceeded(format!(
                "attachment size {total_bytes} exceeds single-file limit of {} bytes",
                self.max_single_file_bytes
            )));
        }

        let chunk_len = data.len() as u64;
        let Some(chunk_end) = offset.checked_add(chunk_len) else {
            return Err(AttachmentError::InvalidArgument(
                "attachment offset overflow".into(),
            ));
        };
        if chunk_end > total_bytes {
            return Err(AttachmentError::InvalidArgument(
                "attachment chunk extends past total_bytes".into(),
            ));
        }

        let now = Instant::now();
        self.prune_stale_uploads(now);

        // Enforce per-device hourly sliding-window quota.
        let used_in_window = self.device_window_usage(device_id, now);
        if used_in_window.saturating_add(chunk_len) > self.max_hourly_bytes {
            return Err(AttachmentError::QuotaExceeded(format!(
                "hourly attachment quota exceeded ({used_in_window} + {chunk_len} > {} bytes)",
                self.max_hourly_bytes
            )));
        }

        let key = UploadKey {
            device_id,
            host_id: host_id.to_string(),
            batch_id,
            file_name: file_name.to_string(),
        };

        if !self.in_progress.contains_key(&key) {
            if offset != 0 {
                return Err(AttachmentError::InvalidArgument(
                    "first attachment chunk must start at offset 0".into(),
                ));
            }
            let active_for_device = self
                .in_progress
                .keys()
                .filter(|k| k.device_id == device_id)
                .count();
            if active_for_device >= MAX_IN_PROGRESS_ATTACHMENTS_PER_DEVICE {
                return Err(AttachmentError::QuotaExceeded(
                    "too many concurrent attachment uploads in progress".into(),
                ));
            }
            self.in_progress.insert(
                key.clone(),
                InProgressUpload {
                    total_bytes,
                    buffer: Vec::with_capacity((total_bytes as usize).min(256 * 1024)),
                    updated_at: now,
                },
            );
        }

        let upload = self
            .in_progress
            .get_mut(&key)
            .expect("upload inserted or existed");
        if upload.total_bytes != total_bytes {
            self.in_progress.remove(&key);
            return Err(AttachmentError::InvalidArgument(
                "attachment total_bytes changed mid-upload".into(),
            ));
        }
        if offset != upload.buffer.len() as u64 {
            return Err(AttachmentError::InvalidArgument(format!(
                "out-of-order attachment chunk: expected offset {}, got {offset}",
                upload.buffer.len()
            )));
        }

        upload.buffer.extend_from_slice(data);
        upload.updated_at = now;
        let received_bytes = upload.buffer.len() as u64;

        // Charge sliding window only after validation succeeds.
        if chunk_len > 0 {
            self.usage
                .entry(device_id)
                .or_default()
                .push_back((now, chunk_len));
        }

        if received_bytes == total_bytes {
            let completed = self
                .in_progress
                .remove(&key)
                .expect("completed upload present");
            Ok(AttachmentChunkStatus::Complete {
                bytes: completed.buffer,
            })
        } else {
            Ok(AttachmentChunkStatus::Partial { received_bytes })
        }
    }

    /// Clear in-progress uploads for a revoked device.
    pub fn clear_device_uploads(&mut self, device_id: Uuid) {
        self.in_progress.retain(|k, _| k.device_id != device_id);
    }

    fn device_window_usage(&mut self, device_id: Uuid, now: Instant) -> u64 {
        let Some(entries) = self.usage.get_mut(&device_id) else {
            return 0;
        };
        while let Some((ts, _)) = entries.front() {
            if now.duration_since(*ts) >= self.quota_window {
                entries.pop_front();
            } else {
                break;
            }
        }
        entries.iter().map(|(_, bytes)| *bytes).sum()
    }

    fn prune_stale_uploads(&mut self, now: Instant) {
        self.in_progress.retain(|_, upload| {
            now.duration_since(upload.updated_at) < STALE_ATTACHMENT_UPLOAD_TTL
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_token_verification_handles_valid_invalid_and_missing_hashes() {
        let token = generate_device_token();
        assert_eq!(token.len(), 64);
        let hash = sha256_hex(token.as_bytes());
        assert!(verify_token_constant_time(&token, Some(&hash)));
        assert!(!verify_token_constant_time("wrong-token", Some(&hash)));
        assert!(!verify_token_constant_time(&token, None));
        assert!(!verify_token_constant_time(&token, Some("not-hex")));
        assert!(!verify_token_constant_time(&token, Some("abcd")));
    }

    #[test]
    fn attachment_staging_rejects_path_traversal_and_out_of_order_chunks() {
        let mut mgr = AttachmentStagingManager::new(1024, 4096);
        let dev = Uuid::new_v4();
        let batch = Uuid::new_v4();

        for bad in [
            "",
            ".",
            "..",
            "../etc/passwd",
            "dir/file.png",
            "dir\\file.png",
        ] {
            assert!(matches!(
                mgr.push_chunk(dev, "local", batch, bad, 0, 4, b"1234"),
                Err(AttachmentError::InvalidArgument(_))
            ));
        }

        // First chunk must start at offset 0.
        assert!(matches!(
            mgr.push_chunk(dev, "local", batch, "a.png", 4, 8, b"5678"),
            Err(AttachmentError::InvalidArgument(_))
        ));

        // Second chunk must match accumulated offset.
        assert_eq!(
            mgr.push_chunk(dev, "local", batch, "a.png", 0, 8, b"1234"),
            Ok(AttachmentChunkStatus::Partial { received_bytes: 4 })
        );
        assert!(matches!(
            mgr.push_chunk(dev, "local", batch, "a.png", 2, 8, b"5678"),
            Err(AttachmentError::InvalidArgument(_))
        ));
        assert_eq!(
            mgr.push_chunk(dev, "local", batch, "a.png", 4, 8, b"5678"),
            Ok(AttachmentChunkStatus::Complete {
                bytes: b"12345678".to_vec()
            })
        );
    }
}
