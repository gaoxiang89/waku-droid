//! Persistent `gateway.json` configuration, paired device records, and atomic
//! private-permission storage (Unix `0600`, Windows current-user-only DACL).

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use waku_gateway_protocol::{DEFAULT_GATEWAY_PORT, MAX_ATTACHMENT_BYTES, PermissionTier};
use waku_protocol::identity::DATA_DIRECTORY_NAME;

use crate::error::GatewayError;

/// Default filename for persisted gateway configuration and paired devices.
pub const GATEWAY_CONFIG_FILENAME: &str = "gateway.json";

/// Default filename for the structured audit log stored alongside `gateway.json`.
pub const GATEWAY_AUDIT_LOG_FILENAME: &str = "gateway-audit.log";

/// Default single-use pairing window lifetime (5 minutes).
pub const DEFAULT_PAIRING_TTL: Duration = Duration::from_secs(5 * 60);

/// Default maximum unauthenticated concurrent TCP/WS connections.
pub const DEFAULT_MAX_UNAUTHENTICATED_CONNECTIONS: usize = 32;

/// Default maximum total concurrent TCP/WS connections.
pub const DEFAULT_MAX_TOTAL_CONNECTIONS: usize = 64;

/// Default maximum time from TCP accept until a valid `Hello` completes.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Default WebSocket keep-alive ping interval.
pub const DEFAULT_WS_PING_INTERVAL: Duration = Duration::from_secs(20);

/// Default WebSocket inbound idle disconnect timeout.
pub const DEFAULT_WS_IDLE_TIMEOUT: Duration = Duration::from_secs(75);

/// Default coalescing window for terminal output binary frames (40ms, within 30–50ms).
pub const DEFAULT_OUTPUT_COALESCE_INTERVAL: Duration = Duration::from_millis(40);

/// Default per-connection bounded binary output queue limits.
pub const DEFAULT_OUTBOUND_MAX_FRAMES: usize = 64;
pub const DEFAULT_OUTBOUND_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Default per-device sliding 1-hour attachment staging quota (200 MiB).
pub const DEFAULT_HOURLY_ATTACHMENT_QUOTA_BYTES: u64 = 200 * 1024 * 1024;

/// Persisted paired device entry stored inside `gateway.json`.
///
/// Only the SHA-256 hash of the device bearer token is persisted; raw tokens
/// are returned once during `POST /api/pair` and never stored on disk.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDeviceRecord {
    pub device_id: Uuid,
    pub device_name: String,
    pub token_sha256_hex: String,
    /// `None` permits all hosts currently authorized in the desktop catalog;
    /// `Some(ids)` restricts access strictly to the listed host IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_hosts: Option<Vec<String>>,
    #[serde(default)]
    pub permission_tier: PermissionTier,
    /// Unix epoch seconds when the device was paired.
    pub created_at: i64,
    /// Unix epoch seconds when the device last authenticated or communicated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_at: Option<i64>,
}

/// Sanitized paired device view exposed to desktop UI callers (omits the token hash).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairedDeviceInfo {
    pub device_id: Uuid,
    pub device_name: String,
    pub allowed_hosts: Option<Vec<String>>,
    pub permission_tier: PermissionTier,
    pub created_at: i64,
    pub last_active_at: Option<i64>,
    pub connected: bool,
}

impl PairedDeviceRecord {
    pub fn to_info(&self, connected: bool) -> PairedDeviceInfo {
        PairedDeviceInfo {
            device_id: self.device_id,
            device_name: self.device_name.clone(),
            allowed_hosts: self.allowed_hosts.clone(),
            permission_tier: self.permission_tier,
            created_at: self.created_at,
            last_active_at: self.last_active_at,
            connected,
        }
    }

    pub fn is_host_allowed(&self, host_id: &str) -> bool {
        is_host_allowed(&self.allowed_hosts, host_id)
    }
}

/// Evaluate whether `host_id` is authorized under a device's `allowed_hosts` policy.
pub fn is_host_allowed(allowed_hosts: &Option<Vec<String>>, host_id: &str) -> bool {
    match allowed_hosts {
        None => true,
        Some(list) => list.iter().any(|allowed| allowed == host_id),
    }
}

/// Persisted desktop gateway configuration stored in `gateway.json`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayConfig {
    pub gateway_id: Uuid,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    #[serde(default)]
    pub prevent_sleep: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_proxy_header: Option<String>,
    #[serde(default)]
    pub devices: Vec<PairedDeviceRecord>,
}

fn default_port() -> u16 {
    DEFAULT_GATEWAY_PORT
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            gateway_id: Uuid::new_v4(),
            enabled: false,
            port: DEFAULT_GATEWAY_PORT,
            public_url: None,
            prevent_sleep: false,
            trusted_proxy_header: None,
            devices: Vec::new(),
        }
    }
}

impl GatewayConfig {
    /// Load `gateway.json` from `path`, or create and persist a fresh default
    /// configuration (generating a stable `gateway_id` once) if missing.
    pub fn load_or_create(path: &Path) -> Result<Self, GatewayError> {
        if path.exists() {
            let bytes = fs::read(path)?;
            let config: Self = serde_json::from_slice(&bytes)?;
            Ok(config)
        } else {
            let config = Self::default();
            config.save_atomic(path)?;
            Ok(config)
        }
    }

    /// Persist this configuration atomically to `path` with strict
    /// current-user-only permissions (Unix `0600` / Windows user-only DACL).
    pub fn save_atomic(&self, path: &Path) -> Result<(), GatewayError> {
        write_private_json_atomically(path, self)?;
        Ok(())
    }
}

/// Startup options for [`crate::GatewayServer`].
#[derive(Clone, Debug)]
pub struct GatewayServerOptions {
    /// Path to `gateway.json`. Defaults to the platform Waku data directory.
    pub config_path: PathBuf,
    /// Optional explicit override for the audit log path. When `None`, defaults
    /// to `gateway-audit.log` alongside `config_path`.
    pub audit_log_path: Option<PathBuf>,
    /// Optional bind port override (e.g. `Some(0)` in tests for an ephemeral
    /// `127.0.0.1:0` listener). When `None`, uses `GatewayConfig.port`.
    pub bind_port_override: Option<u16>,
    /// Desktop application version announced in `ServerMessage::Hello`.
    pub app_version: String,
    /// Number of Tokio worker threads dedicated to the gateway runtime (1–2).
    pub worker_threads: usize,
    /// Maximum concurrent unauthenticated connections (default 32).
    pub max_unauthenticated_connections: usize,
    /// Maximum total concurrent connections (default 64).
    pub max_total_connections: usize,
    /// Total deadline from TCP accept until `ClientMessage::Hello` succeeds (default 5s).
    pub handshake_timeout: Duration,
    /// WebSocket ping interval (default 20s).
    pub ws_ping_interval: Duration,
    /// WebSocket inbound idle disconnect timeout (default 75s).
    pub ws_idle_timeout: Duration,
    /// Coalescing window for binary terminal output frames (default 40ms).
    pub output_coalesce_interval: Duration,
    /// Bounded outbound binary frame queue capacity per WS connection (default 64).
    pub outbound_max_frames: usize,
    /// Bounded outbound binary byte queue capacity per WS connection (default 2 MiB).
    pub outbound_max_bytes: usize,
    /// Maximum single staged attachment size in bytes (default 20 MiB).
    pub max_single_attachment_bytes: u64,
    /// Per-device sliding 1-hour attachment quota in bytes (default 200 MiB).
    pub hourly_attachment_quota_bytes: u64,
    /// Minimum supported client protocol version (default `MIN_SUPPORTED_PROTOCOL_VERSION`).
    pub min_protocol_version: u32,
    /// Maximum supported client protocol version (default `GATEWAY_PROTOCOL_VERSION`).
    pub max_protocol_version: u32,
}

impl GatewayServerOptions {
    /// Build options anchored at a specific `gateway.json` path with production defaults.
    pub fn with_config_path(config_path: impl Into<PathBuf>) -> Self {
        Self {
            config_path: config_path.into(),
            audit_log_path: None,
            bind_port_override: None,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            worker_threads: 2,
            max_unauthenticated_connections: DEFAULT_MAX_UNAUTHENTICATED_CONNECTIONS,
            max_total_connections: DEFAULT_MAX_TOTAL_CONNECTIONS,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            ws_ping_interval: DEFAULT_WS_PING_INTERVAL,
            ws_idle_timeout: DEFAULT_WS_IDLE_TIMEOUT,
            output_coalesce_interval: DEFAULT_OUTPUT_COALESCE_INTERVAL,
            outbound_max_frames: DEFAULT_OUTBOUND_MAX_FRAMES,
            outbound_max_bytes: DEFAULT_OUTBOUND_MAX_BYTES,
            max_single_attachment_bytes: MAX_ATTACHMENT_BYTES,
            hourly_attachment_quota_bytes: DEFAULT_HOURLY_ATTACHMENT_QUOTA_BYTES,
            min_protocol_version: waku_gateway_protocol::MIN_SUPPORTED_PROTOCOL_VERSION,
            max_protocol_version: waku_gateway_protocol::GATEWAY_PROTOCOL_VERSION,
        }
    }

    /// Resolve the audit log path (`audit_log_path` override or sibling `gateway-audit.log`).
    pub fn resolved_audit_log_path(&self) -> PathBuf {
        self.audit_log_path
            .clone()
            .unwrap_or_else(|| audit_log_path_for_config(&self.config_path))
    }
}

impl Default for GatewayServerOptions {
    fn default() -> Self {
        Self::with_config_path(default_gateway_config_path())
    }
}

/// Default platform location for `gateway.json`.
pub fn default_gateway_config_path() -> PathBuf {
    let base = dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(DATA_DIRECTORY_NAME).join(GATEWAY_CONFIG_FILENAME)
}

/// Resolve the sibling `gateway-audit.log` path next to `config_path`.
pub fn audit_log_path_for_config(config_path: &Path) -> PathBuf {
    config_path.with_file_name(GATEWAY_AUDIT_LOG_FILENAME)
}

/// Atomically write JSON to `path` and restrict its permissions to the current
/// user (Unix `0600`, Windows current-user-only protected DACL).
pub fn write_private_json_atomically(path: &Path, value: &impl Serialize) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec_pretty(value).map_err(to_io_error)?;
    let temporary = unique_temp_path(path);

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);

    let result = (|| -> io::Result<()> {
        let mut file = options.open(&temporary)?;
        // Tighten permissions before writing contents so the file is private immediately.
        restrict_path_to_current_user(&temporary)?;
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        restrict_path_to_current_user(path)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Restrict an existing file to the current user:
/// - On Unix: `0600` (`rw-------`).
/// - On Windows: protected DACL granting `FILE_ALL_ACCESS` solely to the current process token user SID.
pub fn restrict_path_to_current_user(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    }
    #[cfg(windows)]
    {
        windows_dacl::set_current_user_only_dacl(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(())
    }
}

fn unique_temp_path(path: &Path) -> PathBuf {
    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".tmp.{}.{seq}", std::process::id()));
    PathBuf::from(os)
}

fn to_io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

#[cfg(windows)]
mod windows_dacl {
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        EXPLICIT_ACCESS_W, SE_FILE_OBJECT, SET_ACCESS, SetEntriesInAclW, SetNamedSecurityInfoW,
        TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetTokenInformation, NO_INHERITANCE,
        PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub(super) fn set_current_user_only_dacl(path: &Path) -> io::Result<()> {
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let _token_guard = HandleGuard(token);

            let mut required_len: u32 = 0;
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut required_len);
            if required_len == 0 {
                return Err(io::Error::last_os_error());
            }

            let mut buffer = vec![0u8; required_len as usize];
            if GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                required_len,
                &mut required_len,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }

            let token_user = &*(buffer.as_ptr().cast::<TOKEN_USER>());
            let user_sid = token_user.User.Sid;

            let ea = EXPLICIT_ACCESS_W {
                grfAccessPermissions: FILE_ALL_ACCESS,
                grfAccessMode: SET_ACCESS,
                grfInheritance: NO_INHERITANCE,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: null_mut(),
                    MultipleTrusteeOperation: 0,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_USER,
                    ptstrName: user_sid.cast::<u16>(),
                },
            };

            let mut new_dacl: *mut ACL = null_mut();
            let acl_status = SetEntriesInAclW(1, &ea, null(), &mut new_dacl);
            if acl_status != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(acl_status as i32));
            }

            struct LocalMemGuard(*mut ACL);
            impl Drop for LocalMemGuard {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe {
                            LocalFree(self.0.cast());
                        }
                    }
                }
            }
            let _dacl_guard = LocalMemGuard(new_dacl);

            let wide_path: Vec<u16> = OsStr::new(path)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let status = SetNamedSecurityInfoW(
                wide_path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                new_dacl,
                null_mut(),
            );
            if status != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            Ok(())
        }
    }
}
