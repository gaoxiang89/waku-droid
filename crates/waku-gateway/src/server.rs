//! Embedded asynchronous remote gateway server (`GatewayServer`) and
//! synchronous desktop control handle (`GatewayHandle`).
//!
//! Spawns a dedicated 1–2 thread Tokio runtime listening strictly on
//! `127.0.0.1:<port>` so the GPUI desktop UI never depends on or blocks on
//! Tokio.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Extension, Request as AxumRequest, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use crossbeam_channel::{Receiver, Sender, unbounded};
use futures_util::{SinkExt as _, StreamExt as _};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use parking_lot::{Mutex, RwLock};
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use uuid::Uuid;
use waku_client::DaemonClient;
use waku_gateway_protocol::{
    AttentionKind, CAPABILITY_ATTENTION_ACK, CAPABILITY_BINARY_TERMINAL_OUTPUT,
    CAPABILITY_RESIZE_TAKEOVER, CAPABILITY_TERMINAL_ATTACHMENTS, ClientMessage, ERR_FORBIDDEN,
    ERR_HOST_NOT_ALLOWED, ERR_INTERNAL, ERR_INVALID_ARGUMENT, ERR_PROJECT_NOT_FOUND,
    ERR_QUOTA_EXCEEDED, ERR_READ_ONLY, ERR_SESSION_NOT_FOUND, ERR_UNSUPPORTED_COMMAND,
    GATEWAY_PROTOCOL_VERSION, GatewayCommand, GatewayEvent, GatewayRequest, HostConnectionState,
    HostProjectSummary, HostSummary, MAX_GATEWAY_MESSAGE_BYTES, PairError, PairRequest,
    PairResponse, PermissionTier, ResizeController, ResponseOutcome, ResponsePayload, RpcError,
    ServerMessage, SessionSummary, TerminalSnapshot, negotiate_protocol_version,
};

use crate::audit::{AuditEvent, AuditLogger};
use crate::catalog::{
    GatewayCatalog, GatewayControlCommand, GatewayRuntimeStatus, HostCatalogEntry,
};
use crate::config::{
    DEFAULT_PAIRING_TTL, GatewayConfig, GatewayServerOptions, PairedDeviceInfo, PairedDeviceRecord,
    is_host_allowed,
};
use crate::error::GatewayError;
use crate::security::{
    AttachmentChunkStatus, AttachmentError, AttachmentStagingManager, AuthFailureLimiter,
    GlobalRateLimiter, PairingCheckOutcome, PairingWindowInfo, PairingWindowManager,
    extract_client_bucket_key, generate_device_token, sha256_hex, verify_token_constant_time,
};
use crate::terminal::{
    AttachedTerminalHandle, MobileOpenedSessionMeta, OutputQueue, format_cwd_display,
    merge_sessions, spawn_terminal_forwarder,
};

/// Maximum JSON request body accepted by `POST /api/pair` (16 KiB).
const MAX_PAIR_BODY_BYTES: usize = 16 * 1024;

/// Maximum length of a paired device's display name.
const MAX_DEVICE_NAME_LEN: usize = 128;

/// Bounded capacity of each WebSocket connection's priority control channel.
const WS_CONTROL_CHANNEL_CAPACITY: usize = 256;

/// Largest terminal write assembled from keystrokes queued behind a slow host.
const MAX_MERGED_WRITE_BYTES: usize = 64 * 1024;

/// Timeout for per-host `ListTerminals` fan-out during `ListSessions`.
const LIST_TERMINALS_TIMEOUT: Duration = Duration::from_secs(10);

fn supported_capabilities() -> Vec<String> {
    vec![
        waku_gateway_protocol::CAPABILITY_AGENT_CHAT.to_string(),
        CAPABILITY_BINARY_TERMINAL_OUTPUT.to_string(),
        CAPABILITY_TERMINAL_ATTACHMENTS.to_string(),
        CAPABILITY_RESIZE_TAKEOVER.to_string(),
        CAPABILITY_ATTENTION_ACK.to_string(),
    ]
}

#[derive(Clone)]
struct DevicePolicy {
    allowed_hosts: Option<Vec<String>>,
    permission_tier: PermissionTier,
}

struct ActiveConnection {
    device_id: Uuid,
    policy: Arc<RwLock<DevicePolicy>>,
    control_tx: mpsc::Sender<ServerMessage>,
    output_queue: Arc<OutputQueue>,
    shutdown_tx: watch::Sender<bool>,
    attached: Arc<Mutex<HashMap<(String, Uuid), AttachedTerminalHandle>>>,
}

impl ActiveConnection {
    fn is_host_allowed(&self, host_id: &str) -> bool {
        let policy = self.policy.read();
        is_host_allowed(&policy.allowed_hosts, host_id)
    }

    fn send_event(&self, event: GatewayEvent) {
        let _ = self.control_tx.try_send(ServerMessage::Event(event));
    }

    fn disconnect_now(&self) {
        let _ = self.shutdown_tx.send(true);
        self.output_queue.close();
        let mut attached = self.attached.lock();
        for (_, mut handle) in attached.drain() {
            handle.stop();
        }
    }
}

/// Per-TCP-connection context injected into Axum handlers so upgraded WebSocket
/// sessions inherit the connection permits and the original accept timestamp.
#[derive(Clone)]
struct ConnContext {
    accepted_at: Instant,
    total_permit: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
    unauth_permit: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
}

struct GatewayShared {
    config_path: PathBuf,
    config: RwLock<GatewayConfig>,
    options: GatewayServerOptions,
    listen_addr: SocketAddr,
    catalog: Arc<RwLock<GatewayCatalog>>,
    audit: AuditLogger,
    pairing: Mutex<PairingWindowManager>,
    pair_rate_limiter: Mutex<GlobalRateLimiter>,
    auth_failure_limiter: Mutex<AuthFailureLimiter>,
    attachments: Mutex<AttachmentStagingManager>,
    active_connections: RwLock<HashMap<u64, Arc<ActiveConnection>>>,
    next_conn_id: AtomicU64,
    mobile_opened_sessions: Mutex<HashMap<(String, Uuid), MobileOpenedSessionMeta>>,
    /// Desktop terminals whose PTY currently has a phone's grid, and the device
    /// that set it. The desktop keeps its own grid, so it never notices.
    mobile_sized: Mutex<HashMap<(String, Uuid), Uuid>>,
    control_tx: Sender<GatewayControlCommand>,
    control_rx: Receiver<GatewayControlCommand>,
    running: AtomicBool,
    server_shutdown_tx: watch::Sender<bool>,
    total_conn_sem: Arc<Semaphore>,
    unauth_conn_sem: Arc<Semaphore>,
}

impl GatewayShared {
    fn gateway_id(&self) -> Uuid {
        self.config.read().gateway_id
    }

    fn base_pairing_url(&self) -> String {
        let config = self.config.read();
        config
            .public_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("http://{}", self.listen_addr))
    }

    fn broadcast_to_host_authorized(&self, host_id: &str, event: GatewayEvent) {
        let conns: Vec<Arc<ActiveConnection>> =
            self.active_connections.read().values().cloned().collect();
        for conn in conns {
            if conn.is_host_allowed(host_id) {
                conn.send_event(event.clone());
            }
        }
    }

    fn save_config_locked(&self, config: &GatewayConfig) -> Result<(), GatewayError> {
        config.save_atomic(&self.config_path)
    }

    fn touch_device_last_active(&self, device_id: Uuid) {
        let now = Utc::now().timestamp();
        let snapshot = {
            let mut config = self.config.write();
            let Some(dev) = config.devices.iter_mut().find(|d| d.device_id == device_id) else {
                return;
            };
            // Avoid excessive disk writes when a device reconnects within the same minute.
            let should_persist = dev
                .last_active_at
                .map(|prev| now.saturating_sub(prev) >= 60)
                .unwrap_or(true);
            dev.last_active_at = Some(now);
            should_persist.then(|| config.clone())
        };
        if let Some(cfg) = snapshot {
            let _ = self.save_config_locked(&cfg);
        }
    }

    fn disconnect_all_connections(&self) {
        let conns: Vec<Arc<ActiveConnection>> = {
            let mut map = self.active_connections.write();
            map.drain().map(|(_, conn)| conn).collect()
        };
        for conn in conns {
            conn.disconnect_now();
        }
    }
}

/// Embedded remote gateway runtime container.
///
/// Owns the dedicated Tokio runtime thread and can be controlled synchronously
/// through its [`GatewayHandle`]. Dropping [`GatewayServer`] does not force a
/// shutdown while clones of [`GatewayHandle`] remain, unless [`GatewayHandle::shutdown`]
/// is called explicitly (or the last reference drops).
pub struct GatewayServer {
    handle: GatewayHandle,
}

impl GatewayServer {
    /// Load (or initialize) `gateway.json`, bind `127.0.0.1:<port>`, and start
    /// the dedicated 1–2 thread Tokio runtime.
    pub fn start(options: GatewayServerOptions) -> Result<Self, GatewayError> {
        Self::start_with_catalog(options, Arc::new(RwLock::new(GatewayCatalog::default())))
    }

    /// Start the gateway sharing a caller-supplied `Arc<RwLock<GatewayCatalog>>`.
    pub fn start_with_catalog(
        options: GatewayServerOptions,
        catalog: Arc<RwLock<GatewayCatalog>>,
    ) -> Result<Self, GatewayError> {
        let config = GatewayConfig::load_or_create(&options.config_path)?;
        let bind_port = options.bind_port_override.unwrap_or(config.port);
        let bind_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, bind_port));

        let worker_threads = options.worker_threads.clamp(1, 2);

        // Bind a std TcpListener on 127.0.0.1 first (zero Tokio calls on the
        // caller's thread, so GatewayServer::start also works safely when
        // invoked from inside an existing async runtime such as #[tokio::test]).
        let std_listener =
            std::net::TcpListener::bind(bind_addr).map_err(|source| GatewayError::Bind {
                addr: bind_addr.to_string(),
                source,
            })?;
        std_listener.set_nonblocking(true)?;
        let listen_addr = std_listener.local_addr()?;

        let audit_path = options.resolved_audit_log_path();
        let audit = AuditLogger::new(audit_path);
        let (control_tx, control_rx) = unbounded();
        let (server_shutdown_tx, server_shutdown_rx) = watch::channel(false);

        let total_limit = options.max_total_connections.max(1);
        let unauth_limit = options
            .max_unauthenticated_connections
            .max(1)
            .min(total_limit);

        let shared = Arc::new(GatewayShared {
            config_path: options.config_path.clone(),
            config: RwLock::new(config),
            attachments: Mutex::new(AttachmentStagingManager::new(
                options.max_single_attachment_bytes,
                options.hourly_attachment_quota_bytes,
            )),
            options,
            listen_addr,
            catalog,
            audit,
            pairing: Mutex::new(PairingWindowManager::default()),
            // Global pairing rate limit: burst 20, refill 1 req/sec.
            pair_rate_limiter: Mutex::new(GlobalRateLimiter::new(20.0, 1.0)),
            auth_failure_limiter: Mutex::new(AuthFailureLimiter::default()),
            active_connections: RwLock::new(HashMap::new()),
            next_conn_id: AtomicU64::new(1),
            mobile_opened_sessions: Mutex::new(HashMap::new()),
            mobile_sized: Mutex::new(HashMap::new()),
            control_tx,
            control_rx,
            running: AtomicBool::new(true),
            server_shutdown_tx,
            total_conn_sem: Arc::new(Semaphore::new(total_limit)),
            unauth_conn_sem: Arc::new(Semaphore::new(unauth_limit)),
        });

        shared.audit.log(AuditEvent::GatewayStarted {
            gateway_id: shared.gateway_id(),
            listen_addr: listen_addr.to_string(),
        });

        let accept_shared = Arc::clone(&shared);
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Result<(), GatewayError>>(1);
        let rt_thread = std::thread::Builder::new()
            .name("waku-gateway-rt".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(worker_threads)
                    .enable_all()
                    .thread_name("waku-gateway")
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(GatewayError::Runtime(err.to_string())));
                        return;
                    }
                };
                runtime.block_on(async move {
                    match TcpListener::from_std(std_listener) {
                        Ok(listener) => {
                            let _ = ready_tx.send(Ok(()));
                            run_accept_loop(listener, accept_shared, server_shutdown_rx).await;
                        }
                        Err(err) => {
                            let _ = ready_tx.send(Err(GatewayError::Io(err)));
                        }
                    }
                });
                runtime.shutdown_timeout(Duration::from_secs(2));
            })
            .map_err(|e| GatewayError::Runtime(e.to_string()))?;

        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let _ = rt_thread.join();
                return Err(err);
            }
            Err(_) => {
                let _ = rt_thread.join();
                return Err(GatewayError::Runtime(
                    "gateway runtime thread exited before listener initialization".into(),
                ));
            }
        }

        let handle = GatewayHandle {
            shared,
            runtime_thread: Arc::new(Mutex::new(Some(rt_thread))),
        };

        Ok(Self { handle })
    }

    /// Borrow the synchronous handle used by the desktop UI.
    pub fn handle(&self) -> &GatewayHandle {
        &self.handle
    }

    /// Consume [`GatewayServer`] into its cloneable [`GatewayHandle`].
    pub fn into_handle(self) -> GatewayHandle {
        self.handle
    }
}

/// Synchronous, non-blocking handle through which the desktop UI interacts with
/// the embedded [`GatewayServer`].
///
/// Desktop code NEVER touches `tokio`; every method on [`GatewayHandle`] is
/// plain synchronous Rust.
#[derive(Clone)]
pub struct GatewayHandle {
    shared: Arc<GatewayShared>,
    runtime_thread: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
}

impl GatewayHandle {
    /// Atomically replace the desktop catalog snapshot read by the gateway.
    ///
    /// Never blocks on network or daemon I/O; safe to call from desktop state
    /// update hooks.
    pub fn update_catalog(&self, catalog: GatewayCatalog) {
        *self.shared.catalog.write() = catalog;
    }

    /// Borrow the shared `Arc<RwLock<GatewayCatalog>>`.
    pub fn catalog(&self) -> Arc<RwLock<GatewayCatalog>> {
        Arc::clone(&self.shared.catalog)
    }

    /// Push a desktop-initiated or synced terminal resize event to authorized
    /// connected mobile clients.
    pub fn notify_terminal_resized(
        &self,
        host_id: String,
        session_id: Uuid,
        cols: u16,
        rows: u16,
        controlled_by: ResizeController,
    ) {
        // The desktop just applied its own grid to the PTY.
        self.shared
            .mobile_sized
            .lock()
            .remove(&(host_id.clone(), session_id));
        self.shared.broadcast_to_host_authorized(
            &host_id,
            GatewayEvent::TerminalResized {
                host_id: host_id.clone(),
                session_id,
                cols,
                rows,
                controlled_by,
            },
        );
    }

    /// Push a CLI session attention notification (bell, OSC notification, or
    /// non-zero exit) to authorized connected mobile clients.
    pub fn notify_session_attention(
        &self,
        host_id: String,
        session_id: Uuid,
        kind: AttentionKind,
        summary: Option<String>,
    ) {
        self.shared.broadcast_to_host_authorized(
            &host_id,
            GatewayEvent::SessionAttention {
                host_id: host_id.clone(),
                session_id,
                kind,
                summary,
            },
        );
    }

    /// Push a lightweight `SessionUpdated` event to authorized connected mobile clients.
    pub fn notify_session_updated(&self, session: SessionSummary) {
        let host_id = session.host_id.clone();
        self.shared
            .broadcast_to_host_authorized(&host_id, GatewayEvent::SessionUpdated { session });
    }

    /// Push a `SessionRemoved` event to authorized connected mobile clients.
    pub fn notify_session_removed(&self, host_id: String, session_id: Uuid) {
        self.shared
            .mobile_sized
            .lock()
            .remove(&(host_id.clone(), session_id));
        self.shared
            .mobile_opened_sessions
            .lock()
            .remove(&(host_id.clone(), session_id));
        self.shared.broadcast_to_host_authorized(
            &host_id,
            GatewayEvent::SessionRemoved {
                host_id: host_id.clone(),
                session_id,
            },
        );
    }

    /// Push a host connectivity transition to authorized connected mobile clients.
    pub fn notify_host_state_changed(&self, host_id: String, state: HostConnectionState) {
        self.shared.broadcast_to_host_authorized(
            &host_id,
            GatewayEvent::HostStateChanged {
                host_id: host_id.clone(),
                state,
            },
        );
    }

    /// Cloneable receiver of desktop control commands (`ReconnectHost`,
    /// `AckSessionAttention`) emitted by authorized mobile devices.
    pub fn control_receiver(&self) -> Receiver<GatewayControlCommand> {
        self.shared.control_rx.clone()
    }

    /// Return the bound loopback socket address (`127.0.0.1:<port>`).
    pub fn listen_addr(&self) -> SocketAddr {
        self.shared.listen_addr
    }

    /// Return the stable persistent gateway UUID.
    pub fn gateway_id(&self) -> Uuid {
        self.shared.gateway_id()
    }

    /// Return a cloned snapshot of the current persisted `GatewayConfig`.
    pub fn config(&self) -> GatewayConfig {
        self.shared.config.read().clone()
    }

    /// Update and atomically persist gateway settings (`public_url`,
    /// `prevent_sleep`, `trusted_proxy_header`, `enabled`, `port`).
    pub fn update_settings(
        &self,
        public_url: Option<String>,
        prevent_sleep: bool,
        trusted_proxy_header: Option<String>,
    ) -> Result<GatewayConfig, GatewayError> {
        let mut config = self.shared.config.write();
        config.public_url = public_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        config.prevent_sleep = prevent_sleep;
        config.trusted_proxy_header = trusted_proxy_header
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.shared.save_config_locked(&config)?;
        Ok(config.clone())
    }

    /// Return a synchronous snapshot of live gateway status.
    pub fn status(&self) -> GatewayRuntimeStatus {
        let config = self.shared.config.read();
        let active_conns = self.shared.active_connections.read();
        let mut connected_device_ids: Vec<Uuid> =
            active_conns.values().map(|c| c.device_id).collect();
        connected_device_ids.sort();
        connected_device_ids.dedup();
        let (pairing_active, pairing_expires_at) = self.shared.pairing.lock().status();

        GatewayRuntimeStatus {
            running: self.shared.running.load(Ordering::Acquire),
            gateway_id: config.gateway_id,
            listen_addr: self
                .shared
                .running
                .load(Ordering::Acquire)
                .then_some(self.shared.listen_addr),
            port: self.shared.listen_addr.port(),
            public_url: config.public_url.clone(),
            prevent_sleep: config.prevent_sleep,
            trusted_proxy_header: config.trusted_proxy_header.clone(),
            active_connections: active_conns.len(),
            connected_device_ids,
            paired_device_count: config.devices.len(),
            pairing_active,
            pairing_expires_at,
        }
    }

    /// Open a single-use pairing window with a 128-bit random secret and
    /// `narel-pair://v1?url=...&secret=...` URI. Defaults to a 5-minute TTL.
    pub fn open_pairing_window(
        &self,
        ttl: Option<Duration>,
        allowed_hosts: Option<Vec<String>>,
        permission_tier: PermissionTier,
    ) -> Result<PairingWindowInfo, GatewayError> {
        let ttl = ttl.unwrap_or(DEFAULT_PAIRING_TTL);
        if ttl.is_zero() {
            return Err(GatewayError::InvalidConfig(
                "pairing window TTL must be greater than zero".into(),
            ));
        }
        let base_url = self.shared.base_pairing_url();
        let info =
            self.shared
                .pairing
                .lock()
                .open(ttl, &base_url, allowed_hosts.clone(), permission_tier);
        self.shared.audit.log(AuditEvent::PairingWindowOpened {
            ttl_secs: ttl.as_secs(),
            permission_tier,
            allowed_hosts,
        });
        Ok(info)
    }

    /// Immediately close any active pairing window and void its secret.
    pub fn close_pairing_window(&self) {
        if self.shared.pairing.lock().close() {
            self.shared.audit.log(AuditEvent::PairingWindowClosed {
                reason: "manual_close".into(),
            });
        }
    }

    /// Permanently revoke a paired device: removes its record from
    /// `gateway.json` atomically AND immediately terminates all active
    /// WebSocket connections for that `device_id`.
    pub fn revoke_device(&self, device_id: Uuid) -> Result<bool, GatewayError> {
        let removed = {
            let mut config = self.shared.config.write();
            let before = config.devices.len();
            config.devices.retain(|d| d.device_id != device_id);
            let removed = config.devices.len() < before;
            if removed {
                self.shared.save_config_locked(&config)?;
            }
            removed
        };

        self.shared
            .attachments
            .lock()
            .clear_device_uploads(device_id);

        let matching_conns: Vec<Arc<ActiveConnection>> = {
            let mut map = self.shared.active_connections.write();
            let ids: Vec<u64> = map
                .iter()
                .filter(|(_, conn)| conn.device_id == device_id)
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter().filter_map(|id| map.remove(&id)).collect()
        };

        let disconnected_connections = matching_conns.len();
        for conn in matching_conns {
            conn.disconnect_now();
        }

        if removed || disconnected_connections > 0 {
            self.shared.audit.log(AuditEvent::DeviceRevoked {
                device_id,
                disconnected_connections,
            });
        }

        Ok(removed)
    }

    /// Return sanitized metadata for all paired devices (omits token hashes).
    pub fn list_devices(&self) -> Vec<PairedDeviceInfo> {
        let config = self.shared.config.read();
        let active_conns = self.shared.active_connections.read();
        config
            .devices
            .iter()
            .map(|dev| {
                let connected = active_conns
                    .values()
                    .any(|conn| conn.device_id == dev.device_id);
                dev.to_info(connected)
            })
            .collect()
    }

    /// Update a paired device's `allowed_hosts` and `permission_tier` both on
    /// disk and immediately on any live WebSocket connections for that device.
    pub fn update_device_policy(
        &self,
        device_id: Uuid,
        allowed_hosts: Option<Vec<String>>,
        permission_tier: PermissionTier,
    ) -> Result<PairedDeviceInfo, GatewayError> {
        let updated_record = {
            let mut config = self.shared.config.write();
            let Some(dev) = config.devices.iter_mut().find(|d| d.device_id == device_id) else {
                return Err(GatewayError::DeviceNotFound(device_id));
            };
            dev.allowed_hosts = allowed_hosts.clone();
            dev.permission_tier = permission_tier;
            let cloned = dev.clone();
            self.shared.save_config_locked(&config)?;
            cloned
        };

        // Propagate policy updates live to active connections and drop any
        // terminal subscriptions on hosts that are no longer authorized.
        let active_conns: Vec<Arc<ActiveConnection>> = self
            .shared
            .active_connections
            .read()
            .values()
            .filter(|conn| conn.device_id == device_id)
            .cloned()
            .collect();
        let connected = !active_conns.is_empty();
        for conn in active_conns {
            {
                let mut policy = conn.policy.write();
                policy.allowed_hosts = allowed_hosts.clone();
                policy.permission_tier = permission_tier;
            }
            let mut attached = conn.attached.lock();
            attached.retain(|(host_id, _), handle| {
                let allowed = is_host_allowed(&allowed_hosts, host_id);
                if !allowed {
                    handle.stop();
                }
                allowed
            });
        }

        self.shared.audit.log(AuditEvent::DevicePolicyUpdated {
            device_id,
            permission_tier,
            allowed_hosts,
        });

        Ok(updated_record.to_info(connected))
    }

    /// Stop the gateway listener, disconnect all active mobile clients, and
    /// shut down the dedicated Tokio runtime thread cleanly.
    pub fn shutdown(&self) {
        if self.shared.running.swap(false, Ordering::AcqRel) {
            let _ = self.shared.server_shutdown_tx.send(true);
            self.shared.disconnect_all_connections();
            self.shared.audit.log(AuditEvent::GatewayStopped {
                gateway_id: self.shared.gateway_id(),
            });
        }
        if let Some(join_handle) = self.runtime_thread.lock().take() {
            let _ = join_handle.join();
        }
    }
}

async fn run_accept_loop(
    listener: TcpListener,
    shared: Arc<GatewayShared>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let base_router = Router::new()
        .route("/api/pair", post(handle_pair))
        .route("/ws", get(handle_ws_upgrade))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&shared),
            reject_origin_middleware,
        ))
        .layer(DefaultBodyLimit::max(MAX_PAIR_BODY_BYTES))
        .with_state(Arc::clone(&shared));

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            accept_res = listener.accept() => {
                let Ok((stream, _peer_addr)) = accept_res else {
                    continue;
                };

                // Enforce global total + unauthenticated connection caps immediately
                // at TCP accept time to defeat Slowloris exhaustion.
                let Ok(total_permit) = Arc::clone(&shared.total_conn_sem).try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                let Ok(unauth_permit) = Arc::clone(&shared.unauth_conn_sem).try_acquire_owned() else {
                    drop(total_permit);
                    drop(stream);
                    continue;
                };

                let _ = stream.set_nodelay(true);
                let conn_ctx = ConnContext {
                    accepted_at: Instant::now(),
                    total_permit: Arc::new(Mutex::new(Some(total_permit))),
                    unauth_permit: Arc::new(Mutex::new(Some(unauth_permit))),
                };
                let router = base_router.clone().layer(Extension(conn_ctx));
                let handshake_timeout = shared.options.handshake_timeout;

                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let service = TowerToHyperService::new(router);
                    let conn = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(handshake_timeout)
                        .keep_alive(false)
                        .serve_connection(io, service)
                        .with_upgrades();
                    // Bound total non-upgraded HTTP lifecycle (slow headers or slow body)
                    // within handshake_timeout; upgraded WS sessions return immediately
                    // after 101 Switching Protocols and enforce the same deadline for Hello.
                    let _ = tokio::time::timeout(handshake_timeout, conn).await;
                });
            }
        }
    }
}

fn has_origin_header(headers: &HeaderMap) -> bool {
    headers.contains_key(header::ORIGIN)
}

async fn reject_origin_middleware(
    State(shared): State<Arc<GatewayShared>>,
    request: AxumRequest,
    next: Next,
) -> Response {
    if has_origin_header(request.headers()) {
        let endpoint = request.uri().path().to_string();
        shared.audit.log(AuditEvent::OriginRejected {
            endpoint: endpoint.clone(),
        });
        if endpoint == "/api/pair" {
            return (
                StatusCode::FORBIDDEN,
                Json(PairError::with_code(
                    "origin_forbidden",
                    "browser Origin header is not allowed",
                )),
            )
                .into_response();
        }
        return (
            StatusCode::FORBIDDEN,
            "browser Origin header is not allowed",
        )
            .into_response();
    }
    next.run(request).await
}

async fn handle_pair(
    State(shared): State<Arc<GatewayShared>>,
    headers: HeaderMap,
    payload: Result<Json<PairRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if has_origin_header(&headers) {
        shared.audit.log(AuditEvent::OriginRejected {
            endpoint: "/api/pair".into(),
        });
        return (
            StatusCode::FORBIDDEN,
            Json(PairError::with_code(
                "origin_forbidden",
                "browser Origin header is not allowed",
            )),
        )
            .into_response();
    }

    let trusted_header = shared.config.read().trusted_proxy_header.clone();
    let client_key = extract_client_bucket_key(&headers, trusted_header.as_deref());

    if !shared.pair_rate_limiter.lock().try_acquire() {
        shared.audit.log(AuditEvent::RateLimited {
            endpoint: "/api/pair".into(),
            client_key,
        });
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(
                PairError::with_code("rate_limited", "pairing rate limit exceeded").retryable(true),
            ),
        )
            .into_response();
    }

    let Json(req) = match payload {
        Ok(req) => req,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(PairError::with_code(
                    "invalid_body",
                    "invalid JSON pair request",
                )),
            )
                .into_response();
        }
    };

    let device_name = req.device_name.trim().to_string();
    if device_name.is_empty() || device_name.len() > MAX_DEVICE_NAME_LEN {
        return (
            StatusCode::BAD_REQUEST,
            Json(PairError::with_code(
                "invalid_device_name",
                "deviceName must be 1..=128 characters",
            )),
        )
            .into_response();
    }

    let outcome = shared.pairing.lock().verify_and_consume(&req.secret);
    match outcome {
        PairingCheckOutcome::WindowClosed => {
            shared.audit.log(AuditEvent::PairingFailed {
                reason: "window_closed".into(),
                attempts: 0,
                client_key,
            });
            (
                StatusCode::FORBIDDEN,
                Json(PairError::with_code(
                    "pairing_closed",
                    "pairing is currently disabled",
                )),
            )
                .into_response()
        }
        PairingCheckOutcome::WindowExpired => {
            shared.audit.log(AuditEvent::PairingFailed {
                reason: "window_expired".into(),
                attempts: 0,
                client_key,
            });
            (
                StatusCode::FORBIDDEN,
                Json(PairError::with_code(
                    "pairing_expired",
                    "pairing window has expired",
                )),
            )
                .into_response()
        }
        PairingCheckOutcome::InvalidSecret { attempts } => {
            shared.audit.log(AuditEvent::PairingFailed {
                reason: "invalid_secret".into(),
                attempts,
                client_key,
            });
            (
                StatusCode::UNAUTHORIZED,
                Json(PairError::with_code(
                    "invalid_secret",
                    "invalid pairing secret",
                )),
            )
                .into_response()
        }
        PairingCheckOutcome::CircuitBreakerTripped { failures } => {
            shared.audit.log(AuditEvent::PairingCircuitBreakerTripped {
                failures,
                client_key,
            });
            (
                StatusCode::FORBIDDEN,
                Json(PairError::with_code(
                    "pairing_locked",
                    "too many failed pairing attempts; pairing window closed",
                )),
            )
                .into_response()
        }
        PairingCheckOutcome::Accepted {
            allowed_hosts,
            permission_tier,
        } => {
            let device_id = Uuid::new_v4();
            let raw_token = generate_device_token();
            let token_sha256_hex = sha256_hex(raw_token.as_bytes());
            let now = Utc::now().timestamp();

            let record = PairedDeviceRecord {
                device_id,
                device_name: device_name.clone(),
                token_sha256_hex,
                allowed_hosts,
                permission_tier,
                created_at: now,
                last_active_at: Some(now),
            };

            let gateway_id = {
                let mut config = shared.config.write();
                config.devices.push(record);
                if let Err(err) = shared.save_config_locked(&config) {
                    config.devices.retain(|d| d.device_id != device_id);
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(PairError::with_code(
                            "persistence_failed",
                            format!("failed to persist paired device: {err}"),
                        )),
                    )
                        .into_response();
                }
                config.gateway_id
            };

            shared.audit.log(AuditEvent::PairingSucceeded {
                device_id,
                device_name: device_name.clone(),
                permission_tier,
            });

            let response = PairResponse {
                gateway_id,
                device_id,
                token: raw_token,
                device_name,
                protocol_version: GATEWAY_PROTOCOL_VERSION,
                permission_tier,
            };
            (StatusCode::OK, Json(response)).into_response()
        }
    }
}

async fn handle_ws_upgrade(
    State(shared): State<Arc<GatewayShared>>,
    Extension(conn_ctx): Extension<ConnContext>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if has_origin_header(&headers) {
        shared.audit.log(AuditEvent::OriginRejected {
            endpoint: "/ws".into(),
        });
        return (
            StatusCode::FORBIDDEN,
            "browser Origin header is not allowed",
        )
            .into_response();
    }

    let trusted_header = shared.config.read().trusted_proxy_header.clone();
    let client_key = extract_client_bucket_key(&headers, trusted_header.as_deref());

    // Transfer connection permits out of the HTTP layer into the upgraded WS task.
    let total_permit = conn_ctx.total_permit.lock().take();
    let unauth_permit = conn_ctx.unauth_permit.lock().take();
    let accepted_at = conn_ctx.accepted_at;

    ws.max_message_size(MAX_GATEWAY_MESSAGE_BYTES)
        .max_frame_size(MAX_GATEWAY_MESSAGE_BYTES)
        .on_upgrade(move |socket| {
            handle_ws_connection(
                socket,
                shared,
                client_key,
                accepted_at,
                total_permit,
                unauth_permit,
            )
        })
}

async fn send_ws_json(
    sink: &mut futures_util::stream::SplitSink<WebSocket, WsMessage>,
    msg: &ServerMessage,
) -> Result<(), axum::Error> {
    let text = serde_json::to_string(msg).expect("ServerMessage serialization");
    sink.send(WsMessage::Text(text.into())).await
}

async fn handle_ws_connection(
    socket: WebSocket,
    shared: Arc<GatewayShared>,
    client_key: String,
    accepted_at: Instant,
    _total_permit: Option<OwnedSemaphorePermit>,
    mut unauth_permit: Option<OwnedSemaphorePermit>,
) {
    let (mut ws_sink, mut ws_stream) = socket.split();

    // Enforce total handshake + Hello deadline from initial TCP accept.
    let deadline = tokio::time::Instant::from_std(accepted_at + shared.options.handshake_timeout);
    let hello_frame = tokio::time::timeout_at(deadline, read_first_hello(&mut ws_stream)).await;

    let (min_ver, max_ver, token, device_id, app_version) = match hello_frame {
        Ok(Some(Ok(ClientMessage::Hello {
            min_protocol_version,
            max_protocol_version,
            token,
            device_id,
            app_version,
            ..
        }))) => (
            min_protocol_version,
            max_protocol_version,
            token,
            device_id,
            app_version,
        ),
        Ok(Some(Ok(_))) => {
            shared.audit.log(AuditEvent::AuthFailed {
                device_id: None,
                reason: "expected_hello".into(),
                client_key,
            });
            let _ = send_ws_json(
                &mut ws_sink,
                &ServerMessage::Rejected {
                    message: "first message must be Hello".into(),
                    upgrade_required: false,
                },
            )
            .await;
            let _ = ws_sink.send(WsMessage::Close(None)).await;
            return;
        }
        Ok(Some(Err(reason))) => {
            shared.audit.log(AuditEvent::AuthFailed {
                device_id: None,
                reason,
                client_key,
            });
            let _ = send_ws_json(
                &mut ws_sink,
                &ServerMessage::Rejected {
                    message: "invalid Hello message".into(),
                    upgrade_required: false,
                },
            )
            .await;
            let _ = ws_sink.send(WsMessage::Close(None)).await;
            return;
        }
        Ok(None) => {
            return;
        }
        Err(_) => {
            shared.audit.log(AuditEvent::AuthFailed {
                device_id: None,
                reason: "handshake_timeout".into(),
                client_key,
            });
            let _ = ws_sink.send(WsMessage::Close(None)).await;
            return;
        }
    };

    // Check WS auth-failure rate limiter before credential check.
    if shared
        .auth_failure_limiter
        .lock()
        .check(&client_key)
        .is_err()
    {
        shared.audit.log(AuditEvent::RateLimited {
            endpoint: "/ws".into(),
            client_key,
        });
        let _ = send_ws_json(
            &mut ws_sink,
            &ServerMessage::Rejected {
                message: "too many failed authentication attempts; retry later".into(),
                upgrade_required: false,
            },
        )
        .await;
        let _ = ws_sink.send(WsMessage::Close(None)).await;
        return;
    }

    // Negotiate protocol version range.
    let negotiated_version = match negotiate_protocol_version(
        min_ver,
        max_ver,
        shared.options.min_protocol_version,
        shared.options.max_protocol_version,
    ) {
        Ok(v) => v,
        Err(mismatch) => {
            shared.audit.log(AuditEvent::AuthFailed {
                device_id: Some(device_id),
                reason: "protocol_version_mismatch".into(),
                client_key,
            });
            let _ = send_ws_json(
                &mut ws_sink,
                &ServerMessage::Rejected {
                    message: mismatch.message,
                    upgrade_required: mismatch.upgrade_required,
                },
            )
            .await;
            let _ = ws_sink.send(WsMessage::Close(None)).await;
            return;
        }
    };

    // Verify paired device token using constant-time SHA-256 comparison.
    // Never accepts any static DaemonExposureSettings token.
    let auth_record = {
        let config = shared.config.read();
        let found = config.devices.iter().find(|d| d.device_id == device_id);
        let expected_hash = found.map(|d| d.token_sha256_hex.as_str());
        let ok = verify_token_constant_time(&token, expected_hash);
        if ok {
            found.cloned().map(|rec| (config.gateway_id, rec))
        } else {
            None
        }
    };

    let Some((gateway_id, device_record)) = auth_record else {
        shared
            .auth_failure_limiter
            .lock()
            .record_failure(&client_key);
        shared.audit.log(AuditEvent::AuthFailed {
            device_id: Some(device_id),
            reason: "invalid_credentials".into(),
            client_key,
        });
        let _ = send_ws_json(
            &mut ws_sink,
            &ServerMessage::Rejected {
                message: "invalid device credentials".into(),
                upgrade_required: false,
            },
        )
        .await;
        let _ = ws_sink.send(WsMessage::Close(None)).await;
        return;
    };

    // Authentication succeeded! Release the unauthenticated slot immediately
    // while retaining `_total_permit` for the lifetime of this WS connection.
    shared
        .auth_failure_limiter
        .lock()
        .record_success(&client_key);
    drop(unauth_permit.take());

    shared.touch_device_last_active(device_id);

    let conn_id = shared.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (control_tx, mut control_rx) = mpsc::channel::<ServerMessage>(WS_CONTROL_CHANNEL_CAPACITY);
    let output_queue = Arc::new(OutputQueue::new(
        shared.options.outbound_max_frames,
        shared.options.outbound_max_bytes,
    ));
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let policy = Arc::new(RwLock::new(DevicePolicy {
        allowed_hosts: device_record.allowed_hosts.clone(),
        permission_tier: device_record.permission_tier,
    }));
    let attached = Arc::new(Mutex::new(HashMap::new()));

    let active_conn = Arc::new(ActiveConnection {
        device_id,
        policy: Arc::clone(&policy),
        control_tx: control_tx.clone(),
        output_queue: Arc::clone(&output_queue),
        shutdown_tx: shutdown_tx.clone(),
        attached: Arc::clone(&attached),
    });

    // Register BEFORE sending Hello, then re-verify the device is still paired
    // so a concurrent `revoke_device()` cannot race past registration.
    shared
        .active_connections
        .write()
        .insert(conn_id, Arc::clone(&active_conn));
    let still_paired = shared
        .config
        .read()
        .devices
        .iter()
        .any(|d| d.device_id == device_id);
    if !still_paired {
        cleanup_connection(&shared, conn_id, &active_conn, "revoked_during_handshake");
        let _ = send_ws_json(
            &mut ws_sink,
            &ServerMessage::Rejected {
                message: "device has been revoked".into(),
                upgrade_required: false,
            },
        )
        .await;
        let _ = ws_sink.send(WsMessage::Close(None)).await;
        return;
    }

    shared.audit.log(AuditEvent::ClientConnected {
        device_id,
        device_name: device_record.device_name.clone(),
        permission_tier: device_record.permission_tier,
        protocol_version: negotiated_version,
        app_version,
    });

    let hello_ok = ServerMessage::Hello {
        protocol_version: negotiated_version,
        gateway_id,
        app_version: shared.options.app_version.clone(),
        device_name: device_record.device_name.clone(),
        permission_tier: device_record.permission_tier,
        capabilities: supported_capabilities(),
    };
    if send_ws_json(&mut ws_sink, &hello_ok).await.is_err() {
        cleanup_connection(&shared, conn_id, &active_conn, "hello_send_failed");
        return;
    }

    // Spawn the prioritized WS writer task (control messages -> binary output -> ping).
    let writer_output_queue = Arc::clone(&output_queue);
    let writer_shutdown_tx = shutdown_tx.clone();
    let ping_interval_dur = shared.options.ws_ping_interval;
    let mut writer_shutdown_rx = shutdown_rx.clone();

    let writer_task = tokio::spawn(async move {
        let mut ping_interval = tokio::time::interval(ping_interval_dur);
        // First tick fires immediately; skip it so pings start after one interval.
        ping_interval.tick().await;

        loop {
            if *writer_shutdown_rx.borrow() {
                let _ = ws_sink.send(WsMessage::Close(None)).await;
                break;
            }

            // Priority 1: Control responses and events (including TerminalSnapshot & Resync).
            if let Ok(msg) = control_rx.try_recv() {
                if send_ws_json(&mut ws_sink, &msg).await.is_err() {
                    let _ = writer_shutdown_tx.send(true);
                    break;
                }
                continue;
            }

            // Register output notification BEFORE checking pop_front() so no
            // concurrent push/close wakeup can ever slip between check and await.
            let output_notified = writer_output_queue.notified();
            tokio::pin!(output_notified);
            output_notified.as_mut().enable();

            // Priority 2: Coalesced binary terminal output frames.
            if let Some(frame) = writer_output_queue.pop_front() {
                if ws_sink
                    .send(WsMessage::Binary(Bytes::from(frame)))
                    .await
                    .is_err()
                {
                    let _ = writer_shutdown_tx.send(true);
                    break;
                }
                continue;
            }

            // Both queues empty: await next event, binary frame, ping tick, or shutdown.
            tokio::select! {
                biased;
                _ = writer_shutdown_rx.changed() => {
                    if *writer_shutdown_rx.borrow() {
                        let _ = ws_sink.send(WsMessage::Close(None)).await;
                        break;
                    }
                }
                maybe_msg = control_rx.recv() => {
                    match maybe_msg {
                        Some(msg) => {
                            if send_ws_json(&mut ws_sink, &msg).await.is_err() {
                                let _ = writer_shutdown_tx.send(true);
                                break;
                            }
                        }
                        None => break,
                    }
                }
                _ = &mut output_notified => {
                    continue;
                }
                _ = ping_interval.tick() => {
                    if ws_sink.send(WsMessage::Ping(Bytes::new())).await.is_err() {
                        let _ = writer_shutdown_tx.send(true);
                        break;
                    }
                }
            }
        }
    });

    // Main inbound reader loop enforcing the 75s inbound idle timeout.
    let idle_timeout = shared.options.ws_idle_timeout;
    let mut ordered_tails = OrderedTails::new();
    let disconnect_reason = loop {
        let idle_sleep = tokio::time::sleep(idle_timeout);
        tokio::pin!(idle_sleep);

        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break "server_or_revocation_closed";
                }
            }
            _ = &mut idle_sleep => {
                break "idle_timeout";
            }
            maybe_msg = ws_stream.next() => {
                match maybe_msg {
                    None => break "eof",
                    Some(Err(_)) => break "transport_error",
                    Some(Ok(WsMessage::Close(_))) => break "client_closed",
                    Some(Ok(WsMessage::Ping(_))) | Some(Ok(WsMessage::Pong(_))) => {
                        // Any inbound frame resets the idle timer.
                        continue;
                    }
                    Some(Ok(WsMessage::Binary(_))) => {
                        // Clients do not send binary frames; ignore cleanly.
                        continue;
                    }
                    Some(Ok(WsMessage::Text(text))) => {
                        match serde_json::from_str::<ClientMessage>(&text) {
                            Ok(ClientMessage::Request(req)) => {
                                let shared_clone = Arc::clone(&shared);
                                let conn_clone = Arc::clone(&active_conn);
                                if let Some(session_id) = ordered_session_id(&req.command) {
                                    spawn_ordered_request(
                                        shared_clone,
                                        conn_clone,
                                        &mut ordered_tails,
                                        session_id,
                                        req,
                                    );
                                } else {
                                    tokio::spawn(handle_rpc_request(
                                        shared_clone,
                                        conn_clone,
                                        req,
                                        Vec::new(),
                                    ));
                                }
                            }
                            Ok(ClientMessage::Hello { .. }) => {
                                // Duplicate Hello after auth: ignore.
                            }
                            Ok(ClientMessage::Unknown) | Err(_) => {
                                // Malformed or unknown client envelope; ignore or reject.
                            }
                        }
                    }
                }
            }
        }
    };

    cleanup_connection(&shared, conn_id, &active_conn, disconnect_reason);
    let _ = writer_task.await;
}

async fn read_first_hello(
    ws_stream: &mut futures_util::stream::SplitStream<WebSocket>,
) -> Option<Result<ClientMessage, String>> {
    while let Some(item) = ws_stream.next().await {
        match item {
            Ok(WsMessage::Text(text)) => {
                return Some(
                    serde_json::from_str::<ClientMessage>(&text)
                        .map_err(|e| format!("invalid_hello_json: {e}")),
                );
            }
            Ok(WsMessage::Ping(_)) | Ok(WsMessage::Pong(_)) => continue,
            Ok(WsMessage::Close(_)) => return None,
            Ok(WsMessage::Binary(_)) => {
                return Some(Err("unexpected_binary_before_hello".into()));
            }
            Err(_) => return None,
        }
    }
    None
}

fn cleanup_connection(
    shared: &GatewayShared,
    conn_id: u64,
    active_conn: &ActiveConnection,
    reason: &str,
) {
    shared.active_connections.write().remove(&conn_id);
    active_conn.disconnect_now();
    shared.audit.log(AuditEvent::ClientDisconnected {
        device_id: active_conn.device_id,
        reason: reason.to_string(),
    });
}

/// `merged_ids` are further requests folded into `req` that share its outcome.
async fn handle_rpc_request(
    shared: Arc<GatewayShared>,
    conn: Arc<ActiveConnection>,
    req: GatewayRequest,
    merged_ids: Vec<Uuid>,
) {
    let request_id = req.request_id;
    let command_name = command_audit_name(&req.command);

    // Fail-closed on unknown/unsupported commands (ZERO WorkspaceOperation or Shutdown).
    if matches!(req.command, GatewayCommand::Unknown) {
        shared.audit.log(AuditEvent::PermissionDenied {
            device_id: conn.device_id,
            command: command_name.into(),
            host_id: None,
            reason: "unsupported_command".into(),
        });
        let _ = conn
            .control_tx
            .send(error_response(
                request_id,
                ERR_UNSUPPORTED_COMMAND,
                "unsupported or forbidden gateway command",
            ))
            .await;
        return;
    }

    // Enforce device permission tier (ReadOnly whitelist).
    let policy = conn.policy.read().clone();
    if policy.permission_tier == PermissionTier::ReadOnly && !req.command.is_allowed_in_read_only()
    {
        shared.audit.log(AuditEvent::PermissionDenied {
            device_id: conn.device_id,
            command: command_name.into(),
            host_id: command_host_id(&req.command).map(str::to_owned),
            reason: "read_only_tier".into(),
        });
        for request_id in std::iter::once(request_id).chain(merged_ids) {
            let _ = conn
                .control_tx
                .send(error_response(
                    request_id,
                    ERR_READ_ONLY,
                    "command requires full permission tier",
                ))
                .await;
        }
        return;
    }

    // Dispatch individual whitelisted CLI commands.
    // AttachTerminal sends its response BEFORE spawning the live stream forwarder
    // so snapshots strictly precede binary output frames.
    match req.command {
        GatewayCommand::AttachTerminal {
            host_id,
            session_id,
            runtime_id,
            after,
        } => {
            handle_attach_terminal(
                &shared, &conn, &policy, request_id, host_id, session_id, runtime_id, after,
            )
            .await;
        }
        other => {
            let outcome = dispatch_standard_command(&shared, &conn, &policy, other).await;
            for request_id in std::iter::once(request_id).chain(merged_ids) {
                let _ = conn
                    .control_tx
                    .send(ServerMessage::Response {
                        request_id,
                        outcome: outcome.clone(),
                    })
                    .await;
            }
        }
    }
}

/// An ordered request waiting for its predecessor. Writes arriving meanwhile join
/// it, so a slow host costs one round trip per burst rather than per keystroke.
struct OrderedRequest {
    request: GatewayRequest,
    merged_ids: Vec<Uuid>,
}

impl OrderedRequest {
    fn merge(&mut self, next: &GatewayRequest) -> bool {
        let GatewayCommand::WriteTerminal {
            host_id,
            runtime_id,
            data,
            ..
        } = &mut self.request.command
        else {
            return false;
        };
        match &next.command {
            GatewayCommand::WriteTerminal {
                host_id: next_host,
                runtime_id: next_runtime,
                data: next_data,
                ..
            } if next_host == host_id
                && next_runtime == runtime_id
                && data.len() + next_data.len() <= MAX_MERGED_WRITE_BYTES =>
            {
                data.extend_from_slice(next_data);
                self.merged_ids.push(next.request_id);
                true
            }
            _ => false,
        }
    }
}

/// Last ordered request of each session on one connection.
type OrderedTails = HashMap<
    Uuid,
    (
        tokio::task::JoinHandle<()>,
        Arc<Mutex<Option<OrderedRequest>>>,
    ),
>;

fn spawn_ordered_request(
    shared: Arc<GatewayShared>,
    conn: Arc<ActiveConnection>,
    tails: &mut OrderedTails,
    session_id: Uuid,
    request: GatewayRequest,
) {
    tails.retain(|_, (task, _)| !task.is_finished());
    if let Some((_, waiting)) = tails.get(&session_id)
        && let Some(waiting) = waiting.lock().as_mut()
        && waiting.merge(&request)
    {
        return;
    }
    let previous = tails.remove(&session_id).map(|(task, _)| task);
    let waiting = Arc::new(Mutex::new(Some(OrderedRequest {
        request,
        merged_ids: Vec::new(),
    })));
    let slot = Arc::clone(&waiting);
    let task = tokio::spawn(async move {
        if let Some(previous) = previous {
            let _ = previous.await;
        }
        // Never run a backlog for a closed or revoked client, which has already
        // been told its input was not sent.
        if *conn.shutdown_tx.borrow() {
            return;
        }
        let ready = slot.lock().take();
        if let Some(ready) = ready {
            handle_rpc_request(shared, conn, ready.request, ready.merged_ids).await;
        }
    });
    tails.insert(session_id, (task, waiting));
}

/// Commands whose effect depends on arrival order within one terminal: keystrokes
/// must not be transposed, and a detach must observe any resize before it.
fn ordered_session_id(cmd: &GatewayCommand) -> Option<Uuid> {
    match cmd {
        GatewayCommand::WriteTerminal { session_id, .. }
        | GatewayCommand::ResizeTerminal { session_id, .. }
        | GatewayCommand::DetachTerminal { session_id, .. } => Some(*session_id),
        _ => None,
    }
}

fn command_audit_name(cmd: &GatewayCommand) -> &'static str {
    match cmd {
        GatewayCommand::Agent { .. } => "agent",
        GatewayCommand::ListHosts => "listHosts",
        GatewayCommand::ReconnectHost { .. } => "reconnectHost",
        GatewayCommand::ListSessions { .. } => "listSessions",
        GatewayCommand::AckSessionAttention { .. } => "ackSessionAttention",
        GatewayCommand::OpenTerminal { .. } => "openTerminal",
        GatewayCommand::AttachTerminal { .. } => "attachTerminal",
        GatewayCommand::DetachTerminal { .. } => "detachTerminal",
        GatewayCommand::WriteTerminal { .. } => "writeTerminal",
        GatewayCommand::ResizeTerminal { .. } => "resizeTerminal",
        GatewayCommand::CloseTerminal { .. } => "closeTerminal",
        GatewayCommand::StageTerminalAttachment { .. } => "stageTerminalAttachment",
        GatewayCommand::Unknown => "unknown",
    }
}

fn command_host_id(cmd: &GatewayCommand) -> Option<&str> {
    match cmd {
        GatewayCommand::Agent { host_id, .. } => Some(host_id),
        GatewayCommand::ReconnectHost { host_id }
        | GatewayCommand::AckSessionAttention { host_id, .. }
        | GatewayCommand::AttachTerminal { host_id, .. }
        | GatewayCommand::DetachTerminal { host_id, .. }
        | GatewayCommand::WriteTerminal { host_id, .. }
        | GatewayCommand::ResizeTerminal { host_id, .. }
        | GatewayCommand::CloseTerminal { host_id, .. }
        | GatewayCommand::StageTerminalAttachment { host_id, .. } => Some(host_id.as_str()),
        GatewayCommand::ListSessions { host_id } => host_id.as_deref(),
        GatewayCommand::ListHosts
        | GatewayCommand::OpenTerminal { .. }
        | GatewayCommand::Unknown => None,
    }
}

fn ok_outcome(payload: ResponsePayload) -> ResponseOutcome {
    ResponseOutcome::Ok { payload }
}

fn err_outcome(code: &str, message: impl Into<String>) -> ResponseOutcome {
    ResponseOutcome::Error {
        error: RpcError::with_code(code, message),
    }
}

fn error_response(request_id: Uuid, code: &str, message: impl Into<String>) -> ServerMessage {
    ServerMessage::Response {
        request_id,
        outcome: err_outcome(code, message),
    }
}

fn check_host_allowed(
    shared: &GatewayShared,
    device_id: Uuid,
    policy: &DevicePolicy,
    host_id: &str,
    command: &str,
) -> Result<(), ResponseOutcome> {
    if is_host_allowed(&policy.allowed_hosts, host_id) {
        Ok(())
    } else {
        shared.audit.log(AuditEvent::PermissionDenied {
            device_id,
            command: command.into(),
            host_id: Some(host_id.to_string()),
            reason: "host_not_allowed".into(),
        });
        Err(err_outcome(
            ERR_HOST_NOT_ALLOWED,
            format!("device is not authorized to access host '{host_id}'"),
        ))
    }
}

fn lookup_host_client(
    shared: &GatewayShared,
    host_id: &str,
) -> Result<DaemonClient, ResponseOutcome> {
    let catalog = shared.catalog.read();
    let Some(host) = catalog.find_host(host_id) else {
        return Err(err_outcome(
            ERR_SESSION_NOT_FOUND,
            format!("host '{host_id}' was not found"),
        ));
    };
    host.client.clone().ok_or_else(|| {
        err_outcome(
            ERR_INTERNAL,
            format!("host '{host_id}' is not currently connected"),
        )
    })
}

async fn daemon_request(
    client: DaemonClient,
    session_id: Uuid,
    runtime_id: Uuid,
    command: waku_protocol::Command,
) -> Result<waku_protocol::ResponsePayload, ResponseOutcome> {
    match tokio::task::spawn_blocking(move || client.request(session_id, runtime_id, command)).await
    {
        Ok(Ok(payload)) => Ok(payload),
        Ok(Err(err)) => {
            let msg = err.to_string();
            let code = if msg.contains("not running")
                || msg.contains("no longer available")
                || msg.contains("does not match")
            {
                ERR_SESSION_NOT_FOUND
            } else {
                ERR_INTERNAL
            };
            Err(err_outcome(code, msg))
        }
        Err(join_err) => Err(err_outcome(
            ERR_INTERNAL,
            format!("daemon request task failed: {join_err}"),
        )),
    }
}

/// Give a phone-sized PTY its desktop grid back. Returns whether it was resized.
async fn restore_desktop_size(
    shared: &GatewayShared,
    host_id: &str,
    session_id: Uuid,
) -> Result<bool, ResponseOutcome> {
    let key = (host_id.to_string(), session_id);
    if !shared.mobile_sized.lock().contains_key(&key) {
        return Ok(false);
    }
    let meta = shared
        .catalog
        .read()
        .find_terminal(host_id, session_id)
        .cloned();
    let Some(meta) = meta.filter(|meta| !meta.remote_desktop_locked) else {
        return Ok(false);
    };
    daemon_request(
        lookup_host_client(shared, host_id)?,
        session_id,
        meta.runtime_id,
        waku_protocol::Command::ResizeTerminal {
            cols: meta.cols,
            rows: meta.rows,
        },
    )
    .await?;
    shared.mobile_sized.lock().remove(&key);
    shared.broadcast_to_host_authorized(
        host_id,
        GatewayEvent::TerminalResized {
            host_id: host_id.to_string(),
            session_id,
            cols: meta.cols,
            rows: meta.rows,
            controlled_by: if meta.desktop_viewing {
                ResizeController::Desktop
            } else {
                ResizeController::Uncontrolled
            },
        },
    );
    Ok(true)
}

async fn dispatch_standard_command(
    shared: &GatewayShared,
    conn: &ActiveConnection,
    policy: &DevicePolicy,
    command: GatewayCommand,
) -> ResponseOutcome {
    match command {
        GatewayCommand::Agent { host_id, request } => {
            use waku_protocol::protocol::AgentAction;
            if let Err(error) =
                check_host_allowed(shared, conn.device_id, policy, &host_id, "agent")
            {
                return error;
            }
            let Ok(action) = serde_json::from_value::<AgentAction>(request) else {
                return err_outcome(ERR_INVALID_ARGUMENT, "invalid agent request");
            };
            let root = match &action {
                AgentAction::Project { project_id } | AgentAction::Send { project_id, .. } => {
                    let catalog = shared.catalog.read();
                    let Some(project) = catalog
                        .find_host(&host_id)
                        .and_then(|host| host.projects.iter().find(|p| p.id == *project_id))
                    else {
                        return err_outcome(
                            ERR_PROJECT_NOT_FOUND,
                            "project not registered on this host",
                        );
                    };
                    Some(project.root.clone())
                }
                _ => None,
            };
            let client = match lookup_host_client(shared, &host_id) {
                Ok(client) => client,
                Err(error) => return error,
            };
            let command = waku_protocol::Command::Agent {
                owner: conn.device_id,
                root,
                action,
            };
            match daemon_request(client, Uuid::nil(), Uuid::nil(), command).await {
                Ok(waku_protocol::ResponsePayload::Agent { result }) => {
                    ok_outcome(ResponsePayload::Agent { result })
                }
                Ok(_) => err_outcome(ERR_INTERNAL, "unexpected agent response"),
                Err(error) => error,
            }
        }
        GatewayCommand::ListHosts => {
            let catalog = shared.catalog.read();
            let hosts: Vec<HostSummary> = catalog
                .hosts
                .iter()
                .filter(|host| is_host_allowed(&policy.allowed_hosts, &host.id))
                .map(|host| HostSummary {
                    id: host.id.clone(),
                    name: host.name.clone(),
                    kind: host.kind,
                    state: host.state,
                    saved: host.saved,
                    allowed: true,
                    projects: host
                        .projects
                        .iter()
                        .map(|p| HostProjectSummary {
                            id: p.id,
                            name: p.name.clone(),
                        })
                        .collect(),
                })
                .collect();
            ok_outcome(ResponsePayload::Hosts { hosts })
        }

        GatewayCommand::ReconnectHost { host_id } => {
            if let Err(err) =
                check_host_allowed(shared, conn.device_id, policy, &host_id, "reconnectHost")
            {
                return err;
            }
            let saved = {
                let catalog = shared.catalog.read();
                catalog.find_host(&host_id).map(|h| h.saved)
            };
            match saved {
                Some(true) => {
                    shared.audit.log(AuditEvent::HostRouted {
                        device_id: conn.device_id,
                        host_id: host_id.clone(),
                        command: "reconnectHost".into(),
                    });
                    let _ = shared
                        .control_tx
                        .try_send(GatewayControlCommand::ReconnectHost { host_id });
                    ok_outcome(ResponsePayload::Ack)
                }
                Some(false) => {
                    err_outcome(ERR_FORBIDDEN, "host is not saved and cannot be reconnected")
                }
                None => err_outcome(ERR_INVALID_ARGUMENT, format!("unknown host '{host_id}'")),
            }
        }

        GatewayCommand::ListSessions { host_id } => {
            if let Some(ref filter_host) = host_id
                && let Err(err) =
                    check_host_allowed(shared, conn.device_id, policy, filter_host, "listSessions")
            {
                return err;
            }

            let (authorized_hosts, desktop_terminals) = {
                let catalog = shared.catalog.read();
                let hosts: Vec<HostCatalogEntry> = catalog
                    .hosts
                    .iter()
                    .filter(|h| is_host_allowed(&policy.allowed_hosts, &h.id))
                    .filter(|h| host_id.as_deref().is_none_or(|f| f == h.id))
                    .cloned()
                    .collect();
                let terminals = catalog.terminals.clone();
                (hosts, terminals)
            };

            // Query live ListTerminals concurrently across authorized connected hosts.
            let queries = authorized_hosts.iter().filter_map(|host| {
                let client = host.client.clone()?;
                let hid = host.id.clone();
                Some(async move {
                    let res = tokio::time::timeout(
                        LIST_TERMINALS_TIMEOUT,
                        tokio::task::spawn_blocking(move || {
                            client.request(
                                Uuid::nil(),
                                Uuid::nil(),
                                waku_protocol::Command::ListTerminals,
                            )
                        }),
                    )
                    .await;
                    match res {
                        Ok(Ok(Ok(waku_protocol::ResponsePayload::Terminals {
                            terminals, ..
                        }))) => Some((hid, terminals)),
                        _ => None,
                    }
                })
            });

            let live_results = futures_util::future::join_all(queries).await;
            let live_by_host: HashMap<String, Vec<waku_protocol::TerminalInfo>> =
                live_results.into_iter().flatten().collect();

            let mobile_opened = shared.mobile_opened_sessions.lock().clone();
            let sessions = merge_sessions(
                &authorized_hosts,
                &desktop_terminals,
                &live_by_host,
                &mobile_opened,
            );
            ok_outcome(ResponsePayload::Sessions { sessions })
        }

        GatewayCommand::AckSessionAttention {
            host_id,
            session_id,
        } => {
            if let Err(err) = check_host_allowed(
                shared,
                conn.device_id,
                policy,
                &host_id,
                "ackSessionAttention",
            ) {
                return err;
            }
            let _ = shared
                .control_tx
                .try_send(GatewayControlCommand::AckSessionAttention {
                    host_id,
                    session_id,
                });
            ok_outcome(ResponsePayload::Ack)
        }

        GatewayCommand::OpenTerminal {
            project_id,
            cols,
            rows,
        } => {
            if !(2..=4000).contains(&cols) || !(1..=2000).contains(&rows) {
                return err_outcome(ERR_INVALID_ARGUMENT, "terminal dimensions out of range");
            }

            let resolved = {
                let catalog = shared.catalog.read();
                catalog
                    .find_project(project_id)
                    .map(|(host, proj)| (host.id.clone(), host.client.clone(), proj.clone()))
            };
            let Some((host_id, maybe_client, project)) = resolved else {
                return err_outcome(
                    ERR_PROJECT_NOT_FOUND,
                    format!("project {project_id} is not registered in desktop catalog"),
                );
            };
            if let Err(err) =
                check_host_allowed(shared, conn.device_id, policy, &host_id, "openTerminal")
            {
                return err;
            }
            let Some(client) = maybe_client else {
                return err_outcome(
                    ERR_INTERNAL,
                    format!("host '{host_id}' is not currently connected"),
                );
            };

            let session_id = Uuid::new_v4();
            let runtime_id = Uuid::new_v4();

            shared.audit.log(AuditEvent::HostRouted {
                device_id: conn.device_id,
                host_id: host_id.clone(),
                command: "openTerminal".into(),
            });

            if let Err(err) = daemon_request(
                client,
                session_id,
                runtime_id,
                waku_protocol::Command::OpenTerminal {
                    cwd: project.root.clone(),
                    cols,
                    rows,
                    colors: None,
                },
            )
            .await
            {
                return err;
            }

            shared.mobile_opened_sessions.lock().insert(
                (host_id.clone(), session_id),
                MobileOpenedSessionMeta {
                    project_id: project.id,
                    project_name: project.name.clone(),
                    cwd: project.root.clone(),
                },
            );

            let summary = SessionSummary {
                host_id: host_id.clone(),
                project_id: Some(project.id),
                project_name: Some(project.name.clone()),
                session_id,
                runtime_id,
                cwd_display: format_cwd_display(&project.root),
                title: None,
                group_label: None,
                exited: false,
                needs_attention: false,
                failed_exit_code: None,
                last_activity_at: Some(Utc::now().timestamp()),
                last_output_preview: None,
                desktop_viewing: false,
            };

            shared.broadcast_to_host_authorized(
                &host_id,
                GatewayEvent::SessionUpdated {
                    session: summary.clone(),
                },
            );

            ok_outcome(ResponsePayload::TerminalOpened {
                host_id,
                session_id,
                runtime_id,
                session: Some(Box::new(summary)),
            })
        }

        GatewayCommand::DetachTerminal {
            host_id,
            session_id,
        } => {
            if let Err(err) =
                check_host_allowed(shared, conn.device_id, policy, &host_id, "detachTerminal")
            {
                return err;
            }
            let key = (host_id, session_id);
            if let Some(mut handle) = conn.attached.lock().remove(&key) {
                handle.stop();
            }
            let sized_here = shared.mobile_sized.lock().get(&key) == Some(&conn.device_id);
            if sized_here {
                // Best effort: the phone is leaving either way.
                let _ = restore_desktop_size(shared, &key.0, session_id).await;
            }
            ok_outcome(ResponsePayload::Ack)
        }

        GatewayCommand::WriteTerminal {
            host_id,
            session_id,
            runtime_id,
            data,
        } => {
            if let Err(err) =
                check_host_allowed(shared, conn.device_id, policy, &host_id, "writeTerminal")
            {
                return err;
            }
            let client = match lookup_host_client(shared, &host_id) {
                Ok(c) => c,
                Err(err) => return err,
            };
            if let Err(err) = daemon_request(
                client,
                session_id,
                runtime_id,
                waku_protocol::Command::WriteTerminal { data },
            )
            .await
            {
                return err;
            }
            ok_outcome(ResponsePayload::Ack)
        }

        GatewayCommand::CloseTerminal {
            host_id,
            session_id,
            runtime_id,
        } => {
            if let Err(err) =
                check_host_allowed(shared, conn.device_id, policy, &host_id, "closeTerminal")
            {
                return err;
            }
            let client = match lookup_host_client(shared, &host_id) {
                Ok(c) => c,
                Err(err) => return err,
            };
            shared.audit.log(AuditEvent::HostRouted {
                device_id: conn.device_id,
                host_id: host_id.clone(),
                command: "closeTerminal".into(),
            });
            if let Err(err) = daemon_request(
                client,
                session_id,
                runtime_id,
                waku_protocol::Command::CloseTerminal,
            )
            .await
            {
                return err;
            }
            if let Some(mut handle) = conn.attached.lock().remove(&(host_id.clone(), session_id)) {
                handle.stop();
            }
            shared
                .mobile_opened_sessions
                .lock()
                .remove(&(host_id.clone(), session_id));
            shared
                .mobile_sized
                .lock()
                .remove(&(host_id.clone(), session_id));
            shared.broadcast_to_host_authorized(
                &host_id,
                GatewayEvent::SessionRemoved {
                    host_id: host_id.clone(),
                    session_id,
                },
            );
            ok_outcome(ResponsePayload::Ack)
        }

        GatewayCommand::ResizeTerminal {
            host_id,
            session_id,
            runtime_id,
            cols,
            rows,
            takeover,
        } => {
            if let Err(err) =
                check_host_allowed(shared, conn.device_id, policy, &host_id, "resizeTerminal")
            {
                return err;
            }
            if !(2..=4000).contains(&cols) || !(1..=2000).contains(&rows) {
                return err_outcome(ERR_INVALID_ARGUMENT, "terminal dimensions out of range");
            }

            let desktop_meta = shared
                .catalog
                .read()
                .find_terminal(&host_id, session_id)
                .cloned();

            if let Some(meta) = &desktop_meta {
                if meta.remote_desktop_locked {
                    conn.send_event(GatewayEvent::TerminalResized {
                        host_id,
                        session_id,
                        cols: meta.cols,
                        rows: meta.rows,
                        controlled_by: ResizeController::RemoteDesktop,
                    });
                    return ok_outcome(ResponsePayload::Ack);
                }
                if meta.desktop_viewing && !takeover {
                    match restore_desktop_size(shared, &host_id, session_id).await {
                        Ok(true) => {}
                        Ok(false) => conn.send_event(GatewayEvent::TerminalResized {
                            host_id,
                            session_id,
                            cols: meta.cols,
                            rows: meta.rows,
                            controlled_by: ResizeController::Desktop,
                        }),
                        Err(err) => return err,
                    }
                    return ok_outcome(ResponsePayload::Ack);
                }
            }

            let client = match lookup_host_client(shared, &host_id) {
                Ok(c) => c,
                Err(err) => return err,
            };
            if let Err(err) = daemon_request(
                client,
                session_id,
                runtime_id,
                waku_protocol::Command::ResizeTerminal { cols, rows },
            )
            .await
            {
                return err;
            }
            if let Some(meta) = &desktop_meta {
                let key = (host_id.clone(), session_id);
                if (meta.cols, meta.rows) == (cols, rows) {
                    shared.mobile_sized.lock().remove(&key);
                } else {
                    shared.mobile_sized.lock().insert(key, conn.device_id);
                }
            }
            shared.broadcast_to_host_authorized(
                &host_id,
                GatewayEvent::TerminalResized {
                    host_id: host_id.clone(),
                    session_id,
                    cols,
                    rows,
                    controlled_by: ResizeController::Mobile,
                },
            );
            ok_outcome(ResponsePayload::Ack)
        }

        GatewayCommand::StageTerminalAttachment {
            host_id,
            batch_id,
            file_name,
            offset,
            total_bytes,
            data,
        } => {
            if let Err(err) = check_host_allowed(
                shared,
                conn.device_id,
                policy,
                &host_id,
                "stageTerminalAttachment",
            ) {
                return err;
            }

            let chunk_res = shared.attachments.lock().push_chunk(
                conn.device_id,
                &host_id,
                batch_id,
                &file_name,
                offset,
                total_bytes,
                &data,
            );

            match chunk_res {
                Err(AttachmentError::InvalidArgument(msg)) => {
                    err_outcome(ERR_INVALID_ARGUMENT, msg)
                }
                Err(AttachmentError::QuotaExceeded(msg)) => {
                    shared.audit.log(AuditEvent::QuotaExceeded {
                        device_id: conn.device_id,
                        host_id,
                        requested_bytes: total_bytes.max(data.len() as u64),
                        reason: msg.clone(),
                    });
                    err_outcome(ERR_QUOTA_EXCEEDED, msg)
                }
                Ok(AttachmentChunkStatus::Partial { received_bytes }) => {
                    ok_outcome(ResponsePayload::AttachmentStaged {
                        complete: false,
                        staged_path: None,
                        received_bytes,
                    })
                }
                Ok(AttachmentChunkStatus::Complete { bytes }) => {
                    let client = match lookup_host_client(shared, &host_id) {
                        Ok(c) => c,
                        Err(err) => return err,
                    };
                    shared.audit.log(AuditEvent::HostRouted {
                        device_id: conn.device_id,
                        host_id: host_id.clone(),
                        command: "stageTerminalAttachment".into(),
                    });
                    match daemon_request(
                        client,
                        Uuid::nil(),
                        Uuid::nil(),
                        waku_protocol::Command::StagePastedFile {
                            batch_id,
                            name: file_name.clone(),
                            relative_path: file_name,
                            bytes,
                        },
                    )
                    .await
                    {
                        Ok(waku_protocol::ResponsePayload::PastedFile { path }) => {
                            ok_outcome(ResponsePayload::AttachmentStaged {
                                complete: true,
                                staged_path: Some(path.to_string_lossy().into_owned()),
                                received_bytes: total_bytes,
                            })
                        }
                        Ok(_) => err_outcome(
                            ERR_INTERNAL,
                            "daemon returned unexpected response for StagePastedFile",
                        ),
                        Err(err) => err,
                    }
                }
            }
        }

        GatewayCommand::AttachTerminal { .. } | GatewayCommand::Unknown => {
            unreachable!("handled before dispatch_standard_command")
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_attach_terminal(
    shared: &Arc<GatewayShared>,
    conn: &Arc<ActiveConnection>,
    policy: &DevicePolicy,
    request_id: Uuid,
    host_id: String,
    session_id: Uuid,
    runtime_id: Uuid,
    after: Option<u64>,
) {
    if let Err(err) = check_host_allowed(shared, conn.device_id, policy, &host_id, "attachTerminal")
    {
        let _ = conn
            .control_tx
            .send(ServerMessage::Response {
                request_id,
                outcome: err,
            })
            .await;
        return;
    }

    let lookup = {
        let catalog = shared.catalog.read();
        match catalog.find_host(&host_id) {
            None => Err(error_response(
                request_id,
                ERR_SESSION_NOT_FOUND,
                format!("host '{host_id}' was not found"),
            )),
            Some(host) => match host.client.clone() {
                None => Err(error_response(
                    request_id,
                    ERR_INTERNAL,
                    format!("host '{host_id}' is not currently connected"),
                )),
                Some(client) => {
                    let controlled_by = match catalog.find_terminal(&host_id, session_id) {
                        Some(meta) if meta.remote_desktop_locked => ResizeController::RemoteDesktop,
                        Some(meta) if meta.desktop_viewing => ResizeController::Desktop,
                        _ => ResizeController::Uncontrolled,
                    };
                    Ok((client, controlled_by))
                }
            },
        }
    };
    let (client, controlled_by) = match lookup {
        Ok(pair) => pair,
        Err(err_msg) => {
            let _ = conn.control_tx.send(err_msg).await;
            return;
        }
    };

    // Stop any existing subscription for this (host_id, session_id) on this connection.
    if let Some(mut old) = conn.attached.lock().remove(&(host_id.clone(), session_id)) {
        old.stop();
    }

    // CRITICAL (§4.4): Register the multicast subscription BEFORE sending
    // AttachTerminal to the daemon so zero output bytes are lost between the
    // snapshot and live stream.
    let subscription = client.subscribe_multicast(session_id, runtime_id);

    shared.audit.log(AuditEvent::HostRouted {
        device_id: conn.device_id,
        host_id: host_id.clone(),
        command: "attachTerminal".into(),
    });

    let daemon_res = daemon_request(
        client,
        session_id,
        runtime_id,
        waku_protocol::Command::AttachTerminal {
            after,
            colors: None,
        },
    )
    .await;

    let snapshot = match daemon_res {
        Ok(waku_protocol::ResponsePayload::TerminalOutput { snapshot }) => snapshot,
        Ok(_) => {
            drop(subscription);
            let _ = conn
                .control_tx
                .send(error_response(
                    request_id,
                    ERR_INTERNAL,
                    "daemon returned unexpected response for AttachTerminal",
                ))
                .await;
            return;
        }
        Err(err) => {
            drop(subscription);
            let _ = conn
                .control_tx
                .send(ServerMessage::Response {
                    request_id,
                    outcome: err,
                })
                .await;
            return;
        }
    };

    let gateway_snapshot = TerminalSnapshot {
        offset: snapshot.offset,
        reset: snapshot.reset,
        cols: snapshot.cols,
        rows: snapshot.rows,
        exited: snapshot.exited,
        controlled_by,
        data: snapshot.data,
    };

    // Enqueue the TerminalSnapshot response BEFORE starting the live forwarder
    // so the client strictly receives the snapshot before any binary frames.
    if conn
        .control_tx
        .send(ServerMessage::Response {
            request_id,
            outcome: ok_outcome(ResponsePayload::TerminalSnapshot {
                snapshot: gateway_snapshot,
            }),
        })
        .await
        .is_err()
    {
        drop(subscription);
        return;
    }

    // If the terminal has already exited, no live stream forwarder is needed.
    if snapshot.exited {
        drop(subscription);
        return;
    }

    // Start the per-subscription coalescing forwarder task.
    let attached_map = Arc::clone(&conn.attached);
    let cleanup_key = (host_id.clone(), session_id);
    let handle = spawn_terminal_forwarder(
        host_id.clone(),
        session_id,
        runtime_id,
        subscription,
        shared.options.output_coalesce_interval,
        Arc::clone(&conn.output_queue),
        conn.control_tx.clone(),
        Some(Arc::new(move || {
            let mut map = attached_map.lock();
            if map
                .get(&cleanup_key)
                .is_some_and(|h| h.runtime_id == runtime_id)
            {
                map.remove(&cleanup_key);
            }
        })),
    );

    // If the connection closed or host authorization was revoked while
    // AttachTerminal was in flight, stop the forwarder immediately.
    if *conn.shutdown_tx.borrow() || !conn.is_host_allowed(&host_id) {
        drop(handle);
        return;
    }

    let previous = conn.attached.lock().insert((host_id, session_id), handle);
    if let Some(mut old) = previous {
        old.stop();
    }
}
