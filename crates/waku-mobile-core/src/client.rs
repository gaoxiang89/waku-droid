//! WebSocket client, connection state machine, exponential backoff reconnect,
//! terminal stream resume/deduplication, and weak-network-safe RPC dispatch.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::ORIGIN;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
};
use url::Url;
use uuid::Uuid;
use waku_gateway_protocol::{
    BinaryFrame, CAPABILITY_ATTENTION_ACK, CAPABILITY_BINARY_TERMINAL_OUTPUT,
    CAPABILITY_RESIZE_TAKEOVER, CAPABILITY_TERMINAL_ATTACHMENTS, ClientMessage,
    GATEWAY_PROTOCOL_VERSION, GatewayCommand, GatewayEvent, GatewayRequest, MAX_ATTACHMENT_BYTES,
    MAX_GATEWAY_MESSAGE_BYTES, MIN_SUPPORTED_PROTOCOL_VERSION, ResponseOutcome, ResponsePayload,
    ServerMessage, decode_binary_frame,
};

use crate::composer::encode_composer_payload;
use crate::error::MobileError;
use crate::stream::{BinaryChunkOutcome, ResyncRequest, TerminalStreamTracker};
use crate::tls;
use crate::types::{
    ConnectionState, GatewayHelloInfo, MobileAttentionKind, MobileClientConfig,
    MobileEventListener, MobileHostConnectionState, MobileHostSummary, MobileOpenedTerminal,
    MobileResizeController, MobileSessionSummary, MobileStagedAttachment, MobileTerminalSnapshot,
};
use crate::url_util::build_ws_endpoint;

/// Maximum chunk size for `stage_terminal_attachment` (256 KiB).
pub const ATTACHMENT_CHUNK_BYTES: usize = 256 * 1024;

const DEFAULT_BACKOFF_INITIAL_MS: u64 = 500;
const DEFAULT_BACKOFF_MAX_MS: u64 = 30_000;
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE_PING_INTERVAL: Duration = Duration::from_secs(45);
const IDLE_READ_TIMEOUT: Duration = Duration::from_secs(75);
const NETWORK_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

static SHARED_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

pub(crate) fn shared_runtime() -> &'static tokio::runtime::Runtime {
    SHARED_RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("waku-mobile-rt")
            .build()
            .expect("failed to initialize tokio runtime for waku-mobile-core")
    })
}

/// Internal tuning options for loopback integration tests (never exposed via UniFFI).
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct InternalClientOptions {
    pub allow_insecure_loopback: bool,
    pub backoff_initial_ms: u64,
    pub backoff_max_ms: u64,
    pub handshake_timeout: Duration,
    pub rpc_timeout: Duration,
    pub write_timeout: Duration,
}

impl Default for InternalClientOptions {
    fn default() -> Self {
        Self {
            allow_insecure_loopback: false,
            backoff_initial_ms: DEFAULT_BACKOFF_INITIAL_MS,
            backoff_max_ms: DEFAULT_BACKOFF_MAX_MS,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
        }
    }
}

enum ListenerEvent {
    ConnectionStateChanged(ConnectionState),
    Hello(GatewayHelloInfo),
    HostsUpdated(Vec<MobileHostSummary>),
    HostStateChanged {
        host_id: String,
        state: MobileHostConnectionState,
    },
    SessionsUpdated(Vec<MobileSessionSummary>),
    SessionUpdated(MobileSessionSummary),
    SessionRemoved {
        host_id: String,
        session_id: String,
    },
    SessionAttention {
        host_id: String,
        session_id: String,
        kind: MobileAttentionKind,
        summary: Option<String>,
    },
    TerminalSnapshot(MobileTerminalSnapshot),
    TerminalOutput {
        host_id: String,
        session_id: String,
        runtime_id: String,
        offset: u64,
        data: Vec<u8>,
    },
    TerminalResized {
        host_id: String,
        session_id: String,
        cols: u16,
        rows: u16,
        controlled_by: MobileResizeController,
    },
    TerminalExited {
        host_id: String,
        session_id: String,
        runtime_id: String,
    },
    Error(String),
}

enum WsOutbound {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

struct ActiveConnection {
    outbound_tx: mpsc::UnboundedSender<WsOutbound>,
    pending_rpcs: Mutex<HashMap<Uuid, oneshot::Sender<Result<ResponsePayload, MobileError>>>>,
}

impl ActiveConnection {
    fn new(outbound_tx: mpsc::UnboundedSender<WsOutbound>) -> Self {
        Self {
            outbound_tx,
            pending_rpcs: Mutex::new(HashMap::new()),
        }
    }

    async fn send_rpc(
        &self,
        command: GatewayCommand,
        timeout: Duration,
    ) -> Result<ResponsePayload, MobileError> {
        let request_id = Uuid::new_v4();
        let envelope = ClientMessage::Request(GatewayRequest {
            request_id,
            command,
        });
        let text = serde_json::to_string(&envelope)
            .map_err(|err| MobileError::protocol(format!("failed to serialize request: {err}")))?;

        let (tx, rx) = oneshot::channel();
        self.pending_rpcs.lock().insert(request_id, tx);

        if self.outbound_tx.send(WsOutbound::Text(text)).is_err() {
            self.pending_rpcs.lock().remove(&request_id);
            return Err(MobileError::send_failed(
                "WebSocket connection closed before message could be sent",
            ));
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(MobileError::send_failed(
                "WebSocket connection dropped before gateway acknowledged request",
            )),
            Err(_) => {
                self.pending_rpcs.lock().remove(&request_id);
                Err(MobileError::timeout("gateway RPC timed out"))
            }
        }
    }

    fn resolve_response(&self, request_id: Uuid, outcome: ResponseOutcome) {
        if let Some(tx) = self.pending_rpcs.lock().remove(&request_id) {
            let result = match outcome {
                ResponseOutcome::Ok { payload } => Ok(payload),
                ResponseOutcome::Error { error } => {
                    Err(MobileError::rpc(error.code, error.message))
                }
            };
            let _ = tx.send(result);
        }
    }

    fn fail_all_pending(&self, reason: MobileError) {
        let drained: Vec<_> = {
            let mut map = self.pending_rpcs.lock();
            map.drain().collect()
        };
        for (_, tx) in drained {
            let _ = tx.send(Err(reason.clone()));
        }
    }
}

struct ClientState {
    connection_state: ConnectionState,
    hello_info: Option<GatewayHelloInfo>,
    hosts: Vec<MobileHostSummary>,
    sessions: Vec<MobileSessionSummary>,
    active_conn: Option<Arc<ActiveConnection>>,
    /// Monotonic loop generation; incremented on `connect()` / `disconnect()` so
    /// superseded connection loops exit immediately without racing newer ones.
    loop_generation: u64,
    loop_running: bool,
}

impl ClientState {
    fn new() -> Self {
        Self {
            connection_state: ConnectionState::Disconnected,
            hello_info: None,
            hosts: Vec::new(),
            sessions: Vec::new(),
            active_conn: None,
            loop_generation: 0,
            loop_running: false,
        }
    }
}

struct ClientInner {
    ws_url: Url,
    token: String,
    device_id: Uuid,
    app_version: String,
    options: InternalClientOptions,
    state: Mutex<ClientState>,
    streams: Mutex<TerminalStreamTracker>,
    event_tx: std::sync::mpsc::Sender<ListenerEvent>,
    network_changed: Notify,
    stop_signal: Notify,
}

impl ClientInner {
    fn emit(&self, event: ListenerEvent) {
        let _ = self.event_tx.send(event);
    }

    fn set_connection_state(&self, next: ConnectionState) {
        let changed = {
            let mut guard = self.state.lock();
            if guard.connection_state == next {
                false
            } else {
                guard.connection_state = next.clone();
                true
            }
        };
        if changed {
            self.emit(ListenerEvent::ConnectionStateChanged(next));
        }
    }

    /// Atomically verify `generation` is still active under `self.state.lock()`
    /// before transitioning `connection_state` (and optionally stopping the loop).
    ///
    /// Returns `false` if this loop generation has already been superseded or
    /// disconnected, guaranteeing an exiting loop can never overwrite `Disconnected`
    /// or a newer generation's state.
    fn set_connection_state_for_generation(
        &self,
        generation: u64,
        next: ConnectionState,
        stop_loop: bool,
    ) -> bool {
        let should_emit = {
            let mut guard = self.state.lock();
            if !guard.loop_running || guard.loop_generation != generation {
                return false;
            }
            if stop_loop {
                guard.loop_running = false;
            }
            if guard.connection_state == next {
                false
            } else {
                guard.connection_state = next.clone();
                true
            }
        };
        if should_emit {
            self.emit(ListenerEvent::ConnectionStateChanged(next));
        }
        true
    }

    fn clear_active_connection(&self, reason: MobileError) {
        let old = self.state.lock().active_conn.take();
        if let Some(conn) = old {
            let _ = conn.outbound_tx.send(WsOutbound::Close);
            conn.fail_all_pending(reason);
        }
    }

    fn clear_active_connection_for_generation(&self, generation: u64, reason: MobileError) {
        let old = {
            let mut guard = self.state.lock();
            if guard.loop_generation != generation {
                None
            } else {
                guard.active_conn.take()
            }
        };
        if let Some(conn) = old {
            let _ = conn.outbound_tx.send(WsOutbound::Close);
            conn.fail_all_pending(reason);
        }
    }

    fn active_online_connection(&self) -> Result<Arc<ActiveConnection>, MobileError> {
        let guard = self.state.lock();
        if guard.connection_state != ConnectionState::Online {
            return Err(MobileError::not_connected(format!(
                "gateway is not online (current state: {:?})",
                guard.connection_state
            )));
        }
        guard
            .active_conn
            .clone()
            .ok_or_else(|| MobileError::not_connected("no active WebSocket session"))
    }

    fn capabilities() -> Vec<String> {
        vec![
            CAPABILITY_BINARY_TERMINAL_OUTPUT.to_string(),
            CAPABILITY_TERMINAL_ATTACHMENTS.to_string(),
            CAPABILITY_RESIZE_TAKEOVER.to_string(),
            CAPABILITY_ATTENTION_ACK.to_string(),
        ]
    }
}

/// Shared Rust mobile core client exposed via UniFFI.
///
/// Manages the WSS gateway connection, exponential backoff reconnect,
/// `ConnectivityManager` network-change fast reconnect, terminal stream
/// resume/deduplication, and weak-network-safe CLI commands.
#[derive(uniffi::Object)]
pub struct MobileClient {
    inner: Arc<ClientInner>,
}

impl Drop for MobileClient {
    fn drop(&mut self) {
        self.disconnect();
    }
}

#[uniffi::export]
impl MobileClient {
    /// Construct a new mobile client with strict `https://` / `wss://` validation.
    #[uniffi::constructor]
    pub fn new(
        config: MobileClientConfig,
        listener: Box<dyn MobileEventListener>,
    ) -> Result<Arc<Self>, MobileError> {
        Self::new_with_options(config, listener, InternalClientOptions::default())
    }

    /// Current connection state.
    pub fn connection_state(&self) -> ConnectionState {
        self.inner.state.lock().connection_state.clone()
    }

    /// Negotiated gateway session info from the latest `ServerMessage::Hello`.
    pub fn hello_info(&self) -> Option<GatewayHelloInfo> {
        self.inner.state.lock().hello_info.clone()
    }

    /// Last cached host summaries.
    pub fn cached_hosts(&self) -> Vec<MobileHostSummary> {
        self.inner.state.lock().hosts.clone()
    }

    /// Last cached flattened CLI session summaries.
    pub fn cached_sessions(&self) -> Vec<MobileSessionSummary> {
        self.inner.state.lock().sessions.clone()
    }

    /// Start connecting to the gateway (non-blocking; progress delivered via `MobileEventListener`).
    ///
    /// If currently `Reconnecting`, immediately cancels backoff and retries now.
    /// If in terminal `AuthFailed` or `UpgradeRequired`, starts a fresh attempt.
    pub fn connect(&self) -> Result<(), MobileError> {
        let generation = {
            let mut guard = self.inner.state.lock();
            if guard.loop_running {
                if matches!(guard.connection_state, ConnectionState::Reconnecting { .. }) {
                    self.inner.network_changed.notify_waiters();
                }
                return Ok(());
            }
            guard.loop_generation = guard.loop_generation.wrapping_add(1);
            guard.loop_running = true;
            guard.loop_generation
        };

        let inner = Arc::clone(&self.inner);
        shared_runtime().spawn(async move {
            connection_loop(inner, generation).await;
        });
        Ok(())
    }

    /// Disconnect from the gateway and stop automatic reconnection.
    pub fn disconnect(&self) {
        {
            let mut guard = self.inner.state.lock();
            guard.loop_generation = guard.loop_generation.wrapping_add(1);
            guard.loop_running = false;
        }
        self.inner.stop_signal.notify_waiters();
        self.inner
            .clear_active_connection(MobileError::not_connected("client disconnected"));
        self.inner
            .set_connection_state(ConnectionState::Disconnected);
    }

    /// Notify the client that device network connectivity changed (e.g. Wi-Fi <-> 5G
    /// via Android `ConnectivityManager.NetworkCallback`).
    ///
    /// - When `Reconnecting`: cancels exponential backoff and reconnects immediately.
    /// - When `Online`: triggers an immediate liveness probe (Ping with short 3s deadline)
    ///   so half-open sockets drop and recover rapidly without breaking healthy connections.
    /// - When `Disconnected`, `AuthFailed`, or `UpgradeRequired`: no-op.
    pub fn notify_network_changed(&self) {
        let should_notify = {
            let guard = self.inner.state.lock();
            matches!(
                guard.connection_state,
                ConnectionState::Reconnecting { .. } | ConnectionState::Online
            )
        };
        if should_notify {
            self.inner.network_changed.notify_waiters();
        }
    }

    /// Re-send `AttachTerminal { after: Some(last_offset) }` for all currently
    /// attached terminals (e.g. on Android Activity `onResume()`).
    pub fn resume_attached_terminals(&self) -> Result<(), MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime().block_on(async move { resume_attached_terminals_async(&inner).await })
    }

    /// Fetch the list of desktop-managed hosts and their registered projects.
    pub fn list_hosts(&self) -> Result<Vec<MobileHostSummary>, MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime().block_on(async move { list_hosts_async(&inner).await })
    }

    /// Ask the desktop gateway to reconnect a saved, allowed host (credentials stay on desktop).
    pub fn reconnect_host(&self, host_id: String) -> Result<(), MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime().block_on(async move { reconnect_host_async(&inner, host_id).await })
    }

    /// Agent payloads are JSON across UniFFI so new timeline items don't
    /// require a new native ABI. They never pass through the PTY write queue.
    pub fn agent_request(&self, host_id: String, json: String) -> Result<String, MobileError> {
        let request = serde_json::from_str(&json)
            .map_err(|err| MobileError::invalid_argument(err.to_string()))?;
        shared_runtime().block_on(async {
            let conn = self.inner.active_online_connection()?;
            match conn
                .send_rpc(
                    GatewayCommand::Agent { host_id, request },
                    self.inner.options.rpc_timeout,
                )
                .await?
            {
                ResponsePayload::Agent { result } => Ok(result.to_string()),
                _ => Err(MobileError::protocol("unexpected agent response")),
            }
        })
    }

    /// List flattened CLI sessions across all hosts (or filtered to a single `host_id`).
    pub fn list_sessions(
        &self,
        host_id: Option<String>,
    ) -> Result<Vec<MobileSessionSummary>, MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime().block_on(async move { list_sessions_async(&inner, host_id).await })
    }

    /// Acknowledge a session's attention indicator (syncs dismissal to desktop).
    pub fn ack_session_attention(
        &self,
        host_id: String,
        session_id: String,
    ) -> Result<(), MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime()
            .block_on(async move { ack_session_attention_async(&inner, host_id, session_id).await })
    }

    /// Create a new CLI terminal session inside a desktop-registered `project_id`.
    pub fn open_terminal(
        &self,
        project_id: String,
        cols: u16,
        rows: u16,
    ) -> Result<MobileOpenedTerminal, MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime()
            .block_on(async move { open_terminal_async(&inner, project_id, cols, rows).await })
    }

    /// Attach to a terminal stream and receive its initial/catch-up [`MobileTerminalSnapshot`].
    ///
    /// Pass `after = None` for a full initial snapshot, or `Some(offset)` to resume from a
    /// known offset. Subsequent reconnects automatically resume using the tracked `last_offset`.
    pub fn attach_terminal(
        &self,
        host_id: String,
        session_id: String,
        runtime_id: String,
        after: Option<u64>,
    ) -> Result<MobileTerminalSnapshot, MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime().block_on(async move {
            attach_terminal_async(&inner, host_id, session_id, runtime_id, after).await
        })
    }

    /// Detach from a terminal stream and stop receiving its output.
    pub fn detach_terminal(&self, host_id: String, session_id: String) -> Result<(), MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime()
            .block_on(async move { detach_terminal_async(&inner, host_id, session_id).await })
    }

    /// Write raw bytes to a terminal PTY.
    ///
    /// **Weak-network safety guarantee**: NEVER silently buffers or replays writes across
    /// a disconnect/reconnect. If the client is not currently `Online` or the send fails
    /// immediately, returns an explicit error so the UI keeps the user's draft text.
    pub fn write_terminal(
        &self,
        host_id: String,
        session_id: String,
        runtime_id: String,
        data: Vec<u8>,
    ) -> Result<(), MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime().block_on(async move {
            write_terminal_async(&inner, host_id, session_id, runtime_id, data).await
        })
    }

    /// Submit a chat-style composer message using optional bracketed paste (`ESC[200~...ESC[201~`)
    /// followed by `\r`. Inherits the exact same weak-network write safety as [`Self::write_terminal`].
    pub fn send_composer_message(
        &self,
        host_id: String,
        session_id: String,
        runtime_id: String,
        text: String,
        bracketed_paste: bool,
    ) -> Result<(), MobileError> {
        let bytes = encode_composer_payload(&text, bracketed_paste);
        self.write_terminal(host_id, session_id, runtime_id, bytes)
    }

    /// Request a PTY resize (set `takeover = true` when the user explicitly opts to fit mobile width).
    pub fn resize_terminal(
        &self,
        host_id: String,
        session_id: String,
        runtime_id: String,
        cols: u16,
        rows: u16,
        takeover: bool,
    ) -> Result<(), MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime().block_on(async move {
            resize_terminal_async(
                &inner, host_id, session_id, runtime_id, cols, rows, takeover,
            )
            .await
        })
    }

    /// Close a running CLI terminal session on the target host.
    pub fn close_terminal(
        &self,
        host_id: String,
        session_id: String,
        runtime_id: String,
    ) -> Result<(), MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime().block_on(async move {
            close_terminal_async(&inner, host_id, session_id, runtime_id).await
        })
    }

    /// Upload a file or screenshot to the target host in chunks of at most 256 KiB.
    ///
    /// Returns the staged path on completion so the mobile composer can insert it into the CLI.
    pub fn stage_terminal_attachment(
        &self,
        host_id: String,
        file_name: String,
        data: Vec<u8>,
    ) -> Result<MobileStagedAttachment, MobileError> {
        let inner = Arc::clone(&self.inner);
        shared_runtime().block_on(async move {
            stage_terminal_attachment_async(&inner, host_id, file_name, data).await
        })
    }
}

/// Rust-only internal helpers (never exported to UniFFI).
impl MobileClient {
    /// Test-only constructor allowing loopback `ws://127.0.0.1` and fast backoff timings.
    #[doc(hidden)]
    pub fn new_with_options(
        config: MobileClientConfig,
        listener: Box<dyn MobileEventListener>,
        options: InternalClientOptions,
    ) -> Result<Arc<Self>, MobileError> {
        if config.token.trim().is_empty() {
            return Err(MobileError::invalid_argument(
                "gateway token must not be empty",
            ));
        }
        let device_id = parse_uuid(&config.device_id, "device_id")?;
        let app_version = if config.app_version.trim().is_empty() {
            env!("CARGO_PKG_VERSION").to_string()
        } else {
            config.app_version.trim().to_string()
        };
        let ws_url = build_ws_endpoint(&config.gateway_url, options.allow_insecure_loopback)?;

        let (event_tx, event_rx) = std::sync::mpsc::channel::<ListenerEvent>();
        std::thread::Builder::new()
            .name("waku-mobile-events".to_string())
            .spawn(move || {
                while let Ok(event) = event_rx.recv() {
                    dispatch_listener_event(listener.as_ref(), event);
                }
            })
            .map_err(|err| {
                MobileError::network(format!("failed to start event dispatcher thread: {err}"))
            })?;

        let inner = Arc::new(ClientInner {
            ws_url,
            token: config.token,
            device_id,
            app_version,
            options,
            state: Mutex::new(ClientState::new()),
            streams: Mutex::new(TerminalStreamTracker::new()),
            event_tx,
            network_changed: Notify::new(),
            stop_signal: Notify::new(),
        });

        Ok(Arc::new(Self { inner }))
    }

    /// Async variant of [`Self::list_hosts`] for Rust callers/tests inside a Tokio runtime.
    #[doc(hidden)]
    pub async fn list_hosts_async(&self) -> Result<Vec<MobileHostSummary>, MobileError> {
        list_hosts_async(&self.inner).await
    }

    /// Async variant of [`Self::list_sessions`] for Rust callers/tests inside a Tokio runtime.
    #[doc(hidden)]
    pub async fn list_sessions_async(
        &self,
        host_id: Option<String>,
    ) -> Result<Vec<MobileSessionSummary>, MobileError> {
        list_sessions_async(&self.inner, host_id).await
    }

    /// Async variant of [`Self::attach_terminal`] for Rust callers/tests inside a Tokio runtime.
    #[doc(hidden)]
    pub async fn attach_terminal_async(
        &self,
        host_id: String,
        session_id: String,
        runtime_id: String,
        after: Option<u64>,
    ) -> Result<MobileTerminalSnapshot, MobileError> {
        attach_terminal_async(&self.inner, host_id, session_id, runtime_id, after).await
    }

    /// Async variant of [`Self::detach_terminal`] for Rust callers/tests inside a Tokio runtime.
    #[doc(hidden)]
    pub async fn detach_terminal_async(
        &self,
        host_id: String,
        session_id: String,
    ) -> Result<(), MobileError> {
        detach_terminal_async(&self.inner, host_id, session_id).await
    }

    /// Async variant of [`Self::write_terminal`] for Rust callers/tests inside a Tokio runtime.
    #[doc(hidden)]
    pub async fn write_terminal_async(
        &self,
        host_id: String,
        session_id: String,
        runtime_id: String,
        data: Vec<u8>,
    ) -> Result<(), MobileError> {
        write_terminal_async(&self.inner, host_id, session_id, runtime_id, data).await
    }

    /// Async variant of [`Self::send_composer_message`] for Rust callers/tests inside a Tokio runtime.
    #[doc(hidden)]
    pub async fn send_composer_message_async(
        &self,
        host_id: String,
        session_id: String,
        runtime_id: String,
        text: String,
        bracketed_paste: bool,
    ) -> Result<(), MobileError> {
        let bytes = encode_composer_payload(&text, bracketed_paste);
        write_terminal_async(&self.inner, host_id, session_id, runtime_id, bytes).await
    }

    /// Async variant of [`Self::stage_terminal_attachment`] for Rust callers/tests inside a Tokio runtime.
    #[doc(hidden)]
    pub async fn stage_terminal_attachment_async(
        &self,
        host_id: String,
        file_name: String,
        data: Vec<u8>,
    ) -> Result<MobileStagedAttachment, MobileError> {
        stage_terminal_attachment_async(&self.inner, host_id, file_name, data).await
    }

    /// Async variant of [`Self::resume_attached_terminals`] for Rust callers/tests inside a Tokio runtime.
    #[doc(hidden)]
    pub async fn resume_attached_terminals_async(&self) -> Result<(), MobileError> {
        resume_attached_terminals_async(&self.inner).await
    }

    /// Current tracked `last_offset` for an attached stream (for diagnostics and tests).
    #[doc(hidden)]
    pub fn stream_last_offset(&self, session_id: Uuid, runtime_id: Uuid) -> Option<u64> {
        self.inner
            .streams
            .lock()
            .last_offset(session_id, runtime_id)
    }
}

fn dispatch_listener_event(listener: &dyn MobileEventListener, event: ListenerEvent) {
    match event {
        ListenerEvent::ConnectionStateChanged(state) => {
            listener.on_connection_state_changed(state);
        }
        ListenerEvent::Hello(info) => {
            listener.on_hello(info);
        }
        ListenerEvent::HostsUpdated(hosts) => {
            listener.on_hosts_updated(hosts);
        }
        ListenerEvent::HostStateChanged { host_id, state } => {
            listener.on_host_state_changed(host_id, state);
        }
        ListenerEvent::SessionsUpdated(sessions) => {
            listener.on_sessions_updated(sessions);
        }
        ListenerEvent::SessionUpdated(session) => {
            listener.on_session_updated(session);
        }
        ListenerEvent::SessionRemoved {
            host_id,
            session_id,
        } => {
            listener.on_session_removed(host_id, session_id);
        }
        ListenerEvent::SessionAttention {
            host_id,
            session_id,
            kind,
            summary,
        } => {
            listener.on_session_attention(host_id, session_id, kind, summary);
        }
        ListenerEvent::TerminalSnapshot(snapshot) => {
            listener.on_terminal_snapshot(snapshot);
        }
        ListenerEvent::TerminalOutput {
            host_id,
            session_id,
            runtime_id,
            offset,
            data,
        } => {
            listener.on_terminal_output(host_id, session_id, runtime_id, offset, data);
        }
        ListenerEvent::TerminalResized {
            host_id,
            session_id,
            cols,
            rows,
            controlled_by,
        } => {
            listener.on_terminal_resized(host_id, session_id, cols, rows, controlled_by);
        }
        ListenerEvent::TerminalExited {
            host_id,
            session_id,
            runtime_id,
        } => {
            listener.on_terminal_exited(host_id, session_id, runtime_id);
        }
        ListenerEvent::Error(message) => {
            listener.on_error(message);
        }
    }
}

fn is_current_generation(inner: &ClientInner, generation: u64) -> bool {
    let guard = inner.state.lock();
    guard.loop_running && guard.loop_generation == generation
}

fn compute_backoff_ms(attempt: u32, initial_ms: u64, max_ms: u64) -> u64 {
    let shift = attempt.saturating_sub(1).min(16);
    initial_ms
        .saturating_mul(1u64 << shift)
        .min(max_ms.max(initial_ms))
}

enum SessionExit {
    TransientDrop { reason: String, was_online: bool },
    AuthFailed(String),
    UpgradeRequired(String),
    Stopped,
}

async fn connection_loop(inner: Arc<ClientInner>, generation: u64) {
    let mut attempt: u32 = 0;

    loop {
        if !inner.set_connection_state_for_generation(
            generation,
            ConnectionState::Connecting,
            false,
        ) {
            break;
        }

        match run_single_connection(&inner, generation).await {
            SessionExit::Stopped => break,
            SessionExit::AuthFailed(message) => {
                inner.clear_active_connection_for_generation(
                    generation,
                    MobileError::not_connected(message.clone()),
                );
                let _ = inner.set_connection_state_for_generation(
                    generation,
                    ConnectionState::AuthFailed { message },
                    true,
                );
                break;
            }
            SessionExit::UpgradeRequired(message) => {
                inner.clear_active_connection_for_generation(
                    generation,
                    MobileError::not_connected(message.clone()),
                );
                let _ = inner.set_connection_state_for_generation(
                    generation,
                    ConnectionState::UpgradeRequired { message },
                    true,
                );
                break;
            }
            SessionExit::TransientDrop { reason, was_online } => {
                inner.clear_active_connection_for_generation(
                    generation,
                    MobileError::send_failed(reason),
                );

                if was_online {
                    attempt = 1;
                } else {
                    attempt = attempt.saturating_add(1).max(1);
                }

                let next_retry_ms = compute_backoff_ms(
                    attempt,
                    inner.options.backoff_initial_ms,
                    inner.options.backoff_max_ms,
                );

                // Register both waiters BEFORE transitioning state to `Reconnecting`
                // so neither a concurrent `disconnect()` nor an immediate
                // `notify_network_changed()` triggered by `on_connection_state_changed`
                // can fire before the waiters are armed.
                let stop_fut = inner.stop_signal.notified();
                let net_fut = inner.network_changed.notified();
                tokio::pin!(stop_fut);
                tokio::pin!(net_fut);
                stop_fut.as_mut().enable();
                net_fut.as_mut().enable();

                if !inner.set_connection_state_for_generation(
                    generation,
                    ConnectionState::Reconnecting {
                        attempt,
                        next_retry_ms,
                    },
                    false,
                ) {
                    break;
                }

                let sleep = tokio::time::sleep(Duration::from_millis(next_retry_ms));
                tokio::pin!(sleep);

                tokio::select! {
                    _ = &mut sleep => {}
                    _ = &mut net_fut => {
                        // Cancel backoff immediately on network change and reset attempt counter.
                        attempt = 0;
                    }
                    _ = &mut stop_fut => {
                        break;
                    }
                }
            }
        }
    }

    let mut guard = inner.state.lock();
    if guard.loop_generation == generation {
        guard.loop_running = false;
    }
}

async fn dial_websocket(
    ws_url: &Url,
) -> Result<WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>, String> {
    let mut request = ws_url
        .as_str()
        .into_client_request()
        .map_err(|err| format!("failed to build WebSocket request: {err}"))?;
    // Guarantee no Origin header is sent on native mobile connections.
    request.headers_mut().remove(ORIGIN);

    let mut ws_config = WebSocketConfig::default();
    ws_config.max_message_size = Some(MAX_GATEWAY_MESSAGE_BYTES);
    ws_config.max_frame_size = Some(MAX_GATEWAY_MESSAGE_BYTES);

    let connector = if ws_url.scheme() == "wss" {
        Some(Connector::Rustls(
            tls::shared_client_config(ws_url).map_err(|err| err.to_string())?,
        ))
    } else {
        Some(Connector::Plain)
    };

    let (stream, _response) =
        connect_async_tls_with_config(request, Some(ws_config), true, connector)
            .await
            .map_err(|err| format!("WebSocket connect failed: {err}"))?;

    Ok(stream)
}

async fn run_single_connection(inner: &Arc<ClientInner>, generation: u64) -> SessionExit {
    let dial_stop = inner.stop_signal.notified();
    tokio::pin!(dial_stop);
    dial_stop.as_mut().enable();
    if !is_current_generation(inner, generation) {
        return SessionExit::Stopped;
    }

    let ws_stream = tokio::select! {
        res = tokio::time::timeout(inner.options.handshake_timeout, dial_websocket(&inner.ws_url)) => match res {
            Ok(Ok(stream)) => stream,
            Ok(Err(reason)) => return SessionExit::TransientDrop { reason, was_online: false },
            Err(_) => return SessionExit::TransientDrop {
                reason: "WebSocket connect timed out".to_string(),
                was_online: false,
            },
        },
        _ = &mut dial_stop => return SessionExit::Stopped,
    };

    if !inner.set_connection_state_for_generation(
        generation,
        ConnectionState::Authenticating,
        false,
    ) {
        return SessionExit::Stopped;
    }

    let (mut ws_sink, mut ws_reader) = ws_stream.split();

    let hello_msg = ClientMessage::Hello {
        min_protocol_version: MIN_SUPPORTED_PROTOCOL_VERSION,
        max_protocol_version: GATEWAY_PROTOCOL_VERSION,
        token: inner.token.clone(),
        device_id: inner.device_id,
        app_version: inner.app_version.clone(),
        capabilities: ClientInner::capabilities(),
    };
    let hello_json = match serde_json::to_string(&hello_msg) {
        Ok(json) => json,
        Err(err) => {
            return SessionExit::TransientDrop {
                reason: format!("failed to serialize Hello: {err}"),
                was_online: false,
            };
        }
    };

    if let Err(err) = ws_sink.send(Message::Text(hello_json.into())).await {
        return SessionExit::TransientDrop {
            reason: format!("failed to send Hello: {err}"),
            was_online: false,
        };
    }

    // Wait for `ServerMessage::Hello` or `ServerMessage::Rejected` within handshake timeout.
    let hello_deadline = Instant::now() + inner.options.handshake_timeout;
    let hello_info = loop {
        let remaining = hello_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return SessionExit::TransientDrop {
                reason: "gateway handshake timed out".to_string(),
                was_online: false,
            };
        }

        let next_frame = tokio::select! {
            res = tokio::time::timeout(remaining, ws_reader.next()) => match res {
                Ok(Some(Ok(msg))) => msg,
                Ok(Some(Err(err))) => {
                    return SessionExit::TransientDrop {
                        reason: format!("WebSocket error during handshake: {err}"),
                        was_online: false,
                    };
                }
                Ok(None) => {
                    return SessionExit::TransientDrop {
                        reason: "WebSocket closed during handshake".to_string(),
                        was_online: false,
                    };
                }
                Err(_) => {
                    return SessionExit::TransientDrop {
                        reason: "gateway handshake timed out".to_string(),
                        was_online: false,
                    };
                }
            },
            _ = inner.stop_signal.notified() => return SessionExit::Stopped,
        };

        match next_frame {
            Message::Text(text) => {
                let server_msg: ServerMessage = match serde_json::from_str(&text) {
                    Ok(msg) => msg,
                    Err(err) => {
                        return SessionExit::TransientDrop {
                            reason: format!("malformed handshake response: {err}"),
                            was_online: false,
                        };
                    }
                };
                match server_msg {
                    ServerMessage::Hello {
                        protocol_version,
                        gateway_id,
                        app_version,
                        device_name,
                        permission_tier,
                        capabilities,
                    } => {
                        break GatewayHelloInfo {
                            protocol_version,
                            gateway_id: gateway_id.to_string(),
                            app_version,
                            device_name,
                            permission_tier: permission_tier.into(),
                            capabilities,
                        };
                    }
                    ServerMessage::Rejected {
                        message,
                        upgrade_required,
                    } => {
                        if upgrade_required {
                            return SessionExit::UpgradeRequired(message);
                        }
                        return SessionExit::AuthFailed(message);
                    }
                    other => {
                        return SessionExit::TransientDrop {
                            reason: format!("unexpected message during handshake: {other:?}"),
                            was_online: false,
                        };
                    }
                }
            }
            Message::Ping(payload) => {
                if let Err(err) = ws_sink.send(Message::Pong(payload)).await {
                    return SessionExit::TransientDrop {
                        reason: format!("failed to send Pong during handshake: {err}"),
                        was_online: false,
                    };
                }
            }
            Message::Pong(_) => {}
            Message::Close(_) => {
                return SessionExit::TransientDrop {
                    reason: "gateway closed connection during handshake".to_string(),
                    was_online: false,
                };
            }
            Message::Binary(_) | Message::Frame(_) => {}
        }
    };

    if !is_current_generation(inner, generation) {
        return SessionExit::Stopped;
    }

    // Arm stop and network-change waiters BEFORE publishing Online so
    // immediate calls from `on_connection_state_changed(Online)` are never lost.
    let online_stop = inner.stop_signal.notified();
    let online_net = inner.network_changed.notified();
    tokio::pin!(online_stop);
    tokio::pin!(online_net);
    online_stop.as_mut().enable();
    online_net.as_mut().enable();

    // Install active connection and mark Online.
    let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<WsOutbound>();
    let active_conn = Arc::new(ActiveConnection::new(outbound_tx.clone()));
    {
        let mut guard = inner.state.lock();
        if !guard.loop_running || guard.loop_generation != generation {
            return SessionExit::Stopped;
        }
        guard.hello_info = Some(hello_info.clone());
        guard.active_conn = Some(Arc::clone(&active_conn));
        guard.connection_state = ConnectionState::Online;
    }

    inner.emit(ListenerEvent::Hello(hello_info));
    inner.emit(ListenerEvent::ConnectionStateChanged(
        ConnectionState::Online,
    ));

    // Automatically re-attach any currently attached terminals using tracked `last_offset`.
    let resume_requests = inner.streams.lock().prepare_resume_all();
    for req in resume_requests {
        spawn_resync_attach(Arc::clone(inner), Arc::clone(&active_conn), req);
    }

    // Dedicated writer task bound strictly to this connection generation.
    let (writer_done_tx, mut writer_done_rx) = oneshot::channel::<String>();
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = outbound_rx.recv().await {
            let ws_msg = match msg {
                WsOutbound::Text(text) => Message::Text(text.into()),
                WsOutbound::Ping(payload) => Message::Ping(payload.into()),
                WsOutbound::Pong(payload) => Message::Pong(payload.into()),
                WsOutbound::Close => {
                    let _ = ws_sink.send(Message::Close(None)).await;
                    let _ = writer_done_tx.send("client requested close".to_string());
                    return;
                }
            };
            if let Err(err) = ws_sink.send(ws_msg).await {
                let _ = writer_done_tx.send(format!("WebSocket write failed: {err}"));
                return;
            }
        }
    });

    let mut last_inbound = Instant::now();
    let mut ping_sent_at: Option<Instant> = None;
    let mut probe_deadline: Option<Instant> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let exit_reason = loop {
        tokio::select! {
            frame = ws_reader.next() => {
                match frame {
                    Some(Ok(msg)) => {
                        last_inbound = Instant::now();
                        ping_sent_at = None;
                        probe_deadline = None;
                        if let Some(reason) = handle_ws_message(inner, &active_conn, msg) {
                            break SessionExit::TransientDrop { reason, was_online: true };
                        }
                    }
                    Some(Err(err)) => {
                        break SessionExit::TransientDrop {
                            reason: format!("WebSocket read error: {err}"),
                            was_online: true,
                        };
                    }
                    None => {
                        break SessionExit::TransientDrop {
                            reason: "WebSocket stream ended".to_string(),
                            was_online: true,
                        };
                    }
                }
            }
            reason = &mut writer_done_rx => {
                let reason = reason.unwrap_or_else(|_| "WebSocket writer stopped".to_string());
                if !is_current_generation(inner, generation) {
                    break SessionExit::Stopped;
                }
                break SessionExit::TransientDrop { reason, was_online: true };
            }
            _ = &mut online_net => {
                online_net.set(inner.network_changed.notified());
                online_net.as_mut().enable();
                if !is_current_generation(inner, generation) {
                    break SessionExit::Stopped;
                }
                // Probe live connection immediately on network transition.
                if outbound_tx.send(WsOutbound::Ping(b"net".to_vec())).is_err() {
                    break SessionExit::TransientDrop {
                        reason: "WebSocket writer unavailable during network probe".to_string(),
                        was_online: true,
                    };
                }
                if probe_deadline.is_none() {
                    probe_deadline = Some(Instant::now() + NETWORK_PROBE_TIMEOUT);
                }
            }
            _ = tick.tick() => {
                if !is_current_generation(inner, generation) {
                    break SessionExit::Stopped;
                }
                let now = Instant::now();
                if let Some(deadline) = probe_deadline
                    && now >= deadline
                {
                    break SessionExit::TransientDrop {
                        reason: "network change liveness probe timed out".to_string(),
                        was_online: true,
                    };
                }
                let idle = now.saturating_duration_since(last_inbound);
                if idle >= IDLE_READ_TIMEOUT {
                    break SessionExit::TransientDrop {
                        reason: "gateway heartbeat timed out".to_string(),
                        was_online: true,
                    };
                }
                if idle >= IDLE_PING_INTERVAL && ping_sent_at.is_none() {
                    ping_sent_at = Some(now);
                    let _ = outbound_tx.send(WsOutbound::Ping(b"ka".to_vec()));
                }
            }
            _ = &mut online_stop => {
                break SessionExit::Stopped;
            }
        }
    };

    writer_task.abort();
    exit_reason
}

fn handle_ws_message(
    inner: &Arc<ClientInner>,
    active_conn: &Arc<ActiveConnection>,
    msg: Message,
) -> Option<String> {
    match msg {
        Message::Text(text) => {
            let server_msg: ServerMessage = match serde_json::from_str(&text) {
                Ok(parsed) => parsed,
                Err(err) => {
                    inner.emit(ListenerEvent::Error(format!(
                        "failed to parse gateway message: {err}"
                    )));
                    return None;
                }
            };
            match server_msg {
                ServerMessage::Response {
                    request_id,
                    outcome,
                } => {
                    active_conn.resolve_response(request_id, outcome);
                }
                ServerMessage::Event(event) => {
                    handle_gateway_event(inner, active_conn, event);
                }
                ServerMessage::Rejected { message, .. } => {
                    return Some(format!("gateway rejected session: {message}"));
                }
                ServerMessage::Hello { .. } | ServerMessage::Unknown => {}
            }
            None
        }
        Message::Binary(bytes) => {
            handle_binary_frame(inner, active_conn, &bytes);
            None
        }
        Message::Ping(payload) => {
            let _ = active_conn
                .outbound_tx
                .send(WsOutbound::Pong(payload.to_vec()));
            None
        }
        Message::Pong(_) | Message::Frame(_) => None,
        Message::Close(frame) => Some(match frame {
            Some(cf) => format!("gateway closed connection ({}: {})", cf.code, cf.reason),
            None => "gateway closed connection".to_string(),
        }),
    }
}

fn handle_binary_frame(
    inner: &Arc<ClientInner>,
    active_conn: &Arc<ActiveConnection>,
    bytes: &[u8],
) {
    let frame = match decode_binary_frame(bytes) {
        Ok(frame) => frame,
        Err(err) => {
            inner.emit(ListenerEvent::Error(format!(
                "invalid binary terminal frame: {err}"
            )));
            return;
        }
    };

    match frame {
        BinaryFrame::TerminalOutput(chunk) => {
            let outcome = inner.streams.lock().apply_binary_chunk(
                chunk.session_id,
                chunk.runtime_id,
                chunk.offset,
                chunk.data,
            );
            match outcome {
                BinaryChunkOutcome::Emit {
                    host_id,
                    session_id,
                    runtime_id,
                    offset,
                    data,
                } => {
                    inner.emit(ListenerEvent::TerminalOutput {
                        host_id,
                        session_id: session_id.to_string(),
                        runtime_id: runtime_id.to_string(),
                        offset,
                        data,
                    });
                }
                BinaryChunkOutcome::GapDetected { request } => {
                    spawn_resync_attach(Arc::clone(inner), Arc::clone(active_conn), request);
                }
                BinaryChunkOutcome::Duplicate
                | BinaryChunkOutcome::BufferedDuringResync
                | BinaryChunkOutcome::Unattached => {}
            }
        }
    }
}

fn handle_gateway_event(
    inner: &Arc<ClientInner>,
    active_conn: &Arc<ActiveConnection>,
    event: GatewayEvent,
) {
    match event {
        GatewayEvent::HostStateChanged { host_id, state } => {
            let mobile_state: MobileHostConnectionState = state.into();
            let updated_hosts = {
                let mut guard = inner.state.lock();
                let mut changed = false;
                for host in &mut guard.hosts {
                    if host.id == host_id {
                        host.state = mobile_state;
                        changed = true;
                    }
                }
                changed.then(|| guard.hosts.clone())
            };
            inner.emit(ListenerEvent::HostStateChanged {
                host_id,
                state: mobile_state,
            });
            if let Some(hosts) = updated_hosts {
                inner.emit(ListenerEvent::HostsUpdated(hosts));
            }
        }
        GatewayEvent::SessionUpdated { session } => {
            let mobile_session: MobileSessionSummary = session.into();
            let updated_sessions = {
                let mut guard = inner.state.lock();
                if let Some(existing) = guard.sessions.iter_mut().find(|s| {
                    s.host_id == mobile_session.host_id && s.session_id == mobile_session.session_id
                }) {
                    *existing = mobile_session.clone();
                } else {
                    guard.sessions.push(mobile_session.clone());
                }
                guard.sessions.clone()
            };
            inner.emit(ListenerEvent::SessionUpdated(mobile_session));
            inner.emit(ListenerEvent::SessionsUpdated(updated_sessions));
        }
        GatewayEvent::SessionRemoved {
            host_id,
            session_id,
        } => {
            let session_str = session_id.to_string();
            inner.streams.lock().detach_session(&host_id, session_id);
            let updated_sessions = {
                let mut guard = inner.state.lock();
                guard
                    .sessions
                    .retain(|s| !(s.host_id == host_id && s.session_id == session_str));
                guard.sessions.clone()
            };
            inner.emit(ListenerEvent::SessionRemoved {
                host_id,
                session_id: session_str,
            });
            inner.emit(ListenerEvent::SessionsUpdated(updated_sessions));
        }
        GatewayEvent::SessionAttention {
            host_id,
            session_id,
            kind,
            summary,
        } => {
            let session_str = session_id.to_string();
            let updated_sessions = {
                let mut guard = inner.state.lock();
                let mut changed = false;
                for s in &mut guard.sessions {
                    if s.host_id == host_id && s.session_id == session_str {
                        s.needs_attention = true;
                        changed = true;
                    }
                }
                changed.then(|| guard.sessions.clone())
            };
            inner.emit(ListenerEvent::SessionAttention {
                host_id,
                session_id: session_str,
                kind: kind.into(),
                summary,
            });
            if let Some(sessions) = updated_sessions {
                inner.emit(ListenerEvent::SessionsUpdated(sessions));
            }
        }
        GatewayEvent::TerminalResized {
            host_id,
            session_id,
            cols,
            rows,
            controlled_by,
        } => {
            inner.emit(ListenerEvent::TerminalResized {
                host_id,
                session_id: session_id.to_string(),
                cols,
                rows,
                controlled_by: controlled_by.into(),
            });
        }
        GatewayEvent::TerminalResyncRequired {
            host_id,
            session_id,
        } => {
            let requests = inner
                .streams
                .lock()
                .handle_resync_required(&host_id, session_id);
            for req in requests {
                spawn_resync_attach(Arc::clone(inner), Arc::clone(active_conn), req);
            }
        }
        GatewayEvent::TerminalExited {
            host_id,
            session_id,
            runtime_id,
        } => {
            let session_str = session_id.to_string();
            let runtime_str = runtime_id.to_string();
            inner.streams.lock().detach_stream(session_id, runtime_id);
            let updated_sessions = {
                let mut guard = inner.state.lock();
                let mut changed = false;
                for s in &mut guard.sessions {
                    if s.host_id == host_id && s.session_id == session_str {
                        s.exited = true;
                        changed = true;
                    }
                }
                changed.then(|| guard.sessions.clone())
            };
            inner.emit(ListenerEvent::TerminalExited {
                host_id,
                session_id: session_str,
                runtime_id: runtime_str,
            });
            if let Some(sessions) = updated_sessions {
                inner.emit(ListenerEvent::SessionsUpdated(sessions));
            }
        }
        GatewayEvent::Unknown => {}
    }
}

fn spawn_resync_attach(
    inner: Arc<ClientInner>,
    active_conn: Arc<ActiveConnection>,
    req: ResyncRequest,
) {
    tokio::spawn(async move {
        if let Err(err) = execute_attach_on_connection(&inner, &active_conn, req.clone()).await {
            inner
                .streams
                .lock()
                .mark_resync_failed(req.session_id, req.runtime_id);
            inner.emit(ListenerEvent::Error(format!(
                "terminal resync failed for {}/{}: {err}",
                req.host_id, req.session_id
            )));
        }
    });
}

async fn execute_attach_on_connection(
    inner: &Arc<ClientInner>,
    active_conn: &Arc<ActiveConnection>,
    req: ResyncRequest,
) -> Result<MobileTerminalSnapshot, MobileError> {
    let payload = active_conn
        .send_rpc(
            GatewayCommand::AttachTerminal {
                host_id: req.host_id.clone(),
                session_id: req.session_id,
                runtime_id: req.runtime_id,
                after: req.after,
            },
            inner.options.rpc_timeout,
        )
        .await?;

    let snapshot = match payload {
        ResponsePayload::TerminalSnapshot { snapshot } => snapshot,
        other => {
            return Err(MobileError::protocol(format!(
                "expected TerminalSnapshot response, got {other:?}"
            )));
        }
    };

    // The socket reader can process the next binary frame as soon as the RPC
    // resolves. Keep it behind the snapshot and any buffered output in the FIFO.
    let mut streams = inner.streams.lock();
    let applied = streams.apply_snapshot(&req.host_id, req.session_id, req.runtime_id, &snapshot);

    let mobile_snapshot = MobileTerminalSnapshot::from_protocol(
        req.host_id.clone(),
        req.session_id.to_string(),
        req.runtime_id.to_string(),
        &snapshot,
        applied.offset,
        applied.data,
    );

    inner.emit(ListenerEvent::TerminalSnapshot(mobile_snapshot.clone()));

    for (offset, data) in applied.drained_outputs {
        inner.emit(ListenerEvent::TerminalOutput {
            host_id: req.host_id.clone(),
            session_id: req.session_id.to_string(),
            runtime_id: req.runtime_id.to_string(),
            offset,
            data,
        });
    }

    drop(streams);
    if let Some(followup) = applied.followup_resync {
        spawn_resync_attach(Arc::clone(inner), Arc::clone(active_conn), followup);
    }

    Ok(mobile_snapshot)
}

async fn resume_attached_terminals_async(inner: &Arc<ClientInner>) -> Result<(), MobileError> {
    let conn = inner.active_online_connection()?;
    let requests = inner.streams.lock().prepare_resume_all();
    for req in requests {
        if let Err(err) = execute_attach_on_connection(inner, &conn, req.clone()).await {
            inner
                .streams
                .lock()
                .mark_resync_failed(req.session_id, req.runtime_id);
            return Err(err);
        }
    }
    Ok(())
}

async fn list_hosts_async(inner: &Arc<ClientInner>) -> Result<Vec<MobileHostSummary>, MobileError> {
    let conn = inner.active_online_connection()?;
    let payload = conn
        .send_rpc(GatewayCommand::ListHosts, inner.options.rpc_timeout)
        .await?;

    match payload {
        ResponsePayload::Hosts { hosts } => {
            let mobile_hosts: Vec<MobileHostSummary> = hosts.into_iter().map(Into::into).collect();
            inner.state.lock().hosts = mobile_hosts.clone();
            inner.emit(ListenerEvent::HostsUpdated(mobile_hosts.clone()));
            Ok(mobile_hosts)
        }
        other => Err(MobileError::protocol(format!(
            "expected Hosts response, got {other:?}"
        ))),
    }
}

async fn reconnect_host_async(
    inner: &Arc<ClientInner>,
    host_id: String,
) -> Result<(), MobileError> {
    if host_id.trim().is_empty() {
        return Err(MobileError::invalid_argument("host_id must not be empty"));
    }
    let conn = inner.active_online_connection()?;
    let payload = conn
        .send_rpc(
            GatewayCommand::ReconnectHost { host_id },
            inner.options.rpc_timeout,
        )
        .await?;
    expect_ack(payload)
}

async fn list_sessions_async(
    inner: &Arc<ClientInner>,
    host_id: Option<String>,
) -> Result<Vec<MobileSessionSummary>, MobileError> {
    let conn = inner.active_online_connection()?;
    let payload = conn
        .send_rpc(
            GatewayCommand::ListSessions {
                host_id: host_id.clone(),
            },
            inner.options.rpc_timeout,
        )
        .await?;

    match payload {
        ResponsePayload::Sessions { sessions } => {
            let mobile_sessions: Vec<MobileSessionSummary> =
                sessions.into_iter().map(Into::into).collect();
            let all_cached = {
                let mut guard = inner.state.lock();
                match &host_id {
                    Some(target_host) => {
                        guard.sessions.retain(|s| &s.host_id != target_host);
                        guard.sessions.extend(mobile_sessions.iter().cloned());
                    }
                    None => {
                        guard.sessions = mobile_sessions.clone();
                    }
                }
                guard.sessions.clone()
            };
            inner.emit(ListenerEvent::SessionsUpdated(all_cached));
            Ok(mobile_sessions)
        }
        other => Err(MobileError::protocol(format!(
            "expected Sessions response, got {other:?}"
        ))),
    }
}

async fn ack_session_attention_async(
    inner: &Arc<ClientInner>,
    host_id: String,
    session_id: String,
) -> Result<(), MobileError> {
    if host_id.trim().is_empty() {
        return Err(MobileError::invalid_argument("host_id must not be empty"));
    }
    let session_uuid = parse_uuid(&session_id, "session_id")?;
    let conn = inner.active_online_connection()?;
    let payload = conn
        .send_rpc(
            GatewayCommand::AckSessionAttention {
                host_id: host_id.clone(),
                session_id: session_uuid,
            },
            inner.options.rpc_timeout,
        )
        .await?;
    expect_ack(payload)?;

    let updated = {
        let mut guard = inner.state.lock();
        let mut changed = false;
        for s in &mut guard.sessions {
            if s.host_id == host_id && s.session_id == session_id {
                s.needs_attention = false;
                changed = true;
            }
        }
        changed.then(|| guard.sessions.clone())
    };
    if let Some(sessions) = updated {
        inner.emit(ListenerEvent::SessionsUpdated(sessions));
    }
    Ok(())
}

async fn open_terminal_async(
    inner: &Arc<ClientInner>,
    project_id: String,
    cols: u16,
    rows: u16,
) -> Result<MobileOpenedTerminal, MobileError> {
    let project_uuid = parse_uuid(&project_id, "project_id")?;
    if cols == 0 || rows == 0 {
        return Err(MobileError::invalid_argument(
            "terminal cols and rows must be greater than zero",
        ));
    }
    let conn = inner.active_online_connection()?;
    let payload = conn
        .send_rpc(
            GatewayCommand::OpenTerminal {
                project_id: project_uuid,
                cols,
                rows,
            },
            inner.options.rpc_timeout,
        )
        .await?;

    match payload {
        ResponsePayload::TerminalOpened {
            host_id,
            session_id,
            runtime_id,
            session,
        } => {
            let mobile_session: Option<MobileSessionSummary> = session.map(|s| (*s).into());
            if let Some(summary) = &mobile_session {
                let updated = {
                    let mut guard = inner.state.lock();
                    if let Some(existing) = guard.sessions.iter_mut().find(|s| {
                        s.host_id == summary.host_id && s.session_id == summary.session_id
                    }) {
                        *existing = summary.clone();
                    } else {
                        guard.sessions.push(summary.clone());
                    }
                    guard.sessions.clone()
                };
                inner.emit(ListenerEvent::SessionUpdated(summary.clone()));
                inner.emit(ListenerEvent::SessionsUpdated(updated));
            }
            Ok(MobileOpenedTerminal {
                host_id,
                session_id: session_id.to_string(),
                runtime_id: runtime_id.to_string(),
                session: mobile_session,
            })
        }
        other => Err(MobileError::protocol(format!(
            "expected TerminalOpened response, got {other:?}"
        ))),
    }
}

async fn attach_terminal_async(
    inner: &Arc<ClientInner>,
    host_id: String,
    session_id: String,
    runtime_id: String,
    after: Option<u64>,
) -> Result<MobileTerminalSnapshot, MobileError> {
    if host_id.trim().is_empty() {
        return Err(MobileError::invalid_argument("host_id must not be empty"));
    }
    let session_uuid = parse_uuid(&session_id, "session_id")?;
    let runtime_uuid = parse_uuid(&runtime_id, "runtime_id")?;
    let conn = inner.active_online_connection()?;

    let had_prior_offset = inner
        .streams
        .lock()
        .last_offset(session_uuid, runtime_uuid)
        .is_some();
    inner
        .streams
        .lock()
        .begin_attach(host_id.clone(), session_uuid, runtime_uuid, after);

    let req = ResyncRequest {
        host_id,
        session_id: session_uuid,
        runtime_id: runtime_uuid,
        after,
    };

    match execute_attach_on_connection(inner, &conn, req).await {
        Ok(snapshot) => Ok(snapshot),
        Err(err) => {
            let mut tracker = inner.streams.lock();
            if had_prior_offset {
                tracker.mark_resync_failed(session_uuid, runtime_uuid);
            } else {
                tracker.detach_stream(session_uuid, runtime_uuid);
            }
            Err(err)
        }
    }
}

async fn detach_terminal_async(
    inner: &Arc<ClientInner>,
    host_id: String,
    session_id: String,
) -> Result<(), MobileError> {
    if host_id.trim().is_empty() {
        return Err(MobileError::invalid_argument("host_id must not be empty"));
    }
    let session_uuid = parse_uuid(&session_id, "session_id")?;
    inner.streams.lock().detach_session(&host_id, session_uuid);

    let Ok(conn) = inner.active_online_connection() else {
        return Ok(());
    };

    let payload = conn
        .send_rpc(
            GatewayCommand::DetachTerminal {
                host_id,
                session_id: session_uuid,
            },
            inner.options.rpc_timeout,
        )
        .await?;
    expect_ack(payload)
}

async fn write_terminal_async(
    inner: &Arc<ClientInner>,
    host_id: String,
    session_id: String,
    runtime_id: String,
    data: Vec<u8>,
) -> Result<(), MobileError> {
    if host_id.trim().is_empty() {
        return Err(MobileError::invalid_argument("host_id must not be empty"));
    }
    let session_uuid = parse_uuid(&session_id, "session_id")?;
    let runtime_uuid = parse_uuid(&runtime_id, "runtime_id")?;

    // CRITICAL weak-network write safety: require an actively Online connection
    // and bind the send strictly to this connection generation. Never buffer or
    // replay across a disconnect/reconnect.
    let conn = inner.active_online_connection()?;
    let payload = conn
        .send_rpc(
            GatewayCommand::WriteTerminal {
                host_id,
                session_id: session_uuid,
                runtime_id: runtime_uuid,
                data,
            },
            inner.options.write_timeout,
        )
        .await?;
    expect_ack(payload)
}

async fn resize_terminal_async(
    inner: &Arc<ClientInner>,
    host_id: String,
    session_id: String,
    runtime_id: String,
    cols: u16,
    rows: u16,
    takeover: bool,
) -> Result<(), MobileError> {
    if host_id.trim().is_empty() {
        return Err(MobileError::invalid_argument("host_id must not be empty"));
    }
    if cols == 0 || rows == 0 {
        return Err(MobileError::invalid_argument(
            "terminal cols and rows must be greater than zero",
        ));
    }
    let session_uuid = parse_uuid(&session_id, "session_id")?;
    let runtime_uuid = parse_uuid(&runtime_id, "runtime_id")?;
    let conn = inner.active_online_connection()?;
    let payload = conn
        .send_rpc(
            GatewayCommand::ResizeTerminal {
                host_id,
                session_id: session_uuid,
                runtime_id: runtime_uuid,
                cols,
                rows,
                takeover,
            },
            inner.options.rpc_timeout,
        )
        .await?;
    expect_ack(payload)
}

async fn close_terminal_async(
    inner: &Arc<ClientInner>,
    host_id: String,
    session_id: String,
    runtime_id: String,
) -> Result<(), MobileError> {
    if host_id.trim().is_empty() {
        return Err(MobileError::invalid_argument("host_id must not be empty"));
    }
    let session_uuid = parse_uuid(&session_id, "session_id")?;
    let runtime_uuid = parse_uuid(&runtime_id, "runtime_id")?;
    inner
        .streams
        .lock()
        .detach_stream(session_uuid, runtime_uuid);

    let conn = inner.active_online_connection()?;
    let payload = conn
        .send_rpc(
            GatewayCommand::CloseTerminal {
                host_id,
                session_id: session_uuid,
                runtime_id: runtime_uuid,
            },
            inner.options.rpc_timeout,
        )
        .await?;
    expect_ack(payload)
}

async fn stage_terminal_attachment_async(
    inner: &Arc<ClientInner>,
    host_id: String,
    file_name: String,
    data: Vec<u8>,
) -> Result<MobileStagedAttachment, MobileError> {
    if host_id.trim().is_empty() {
        return Err(MobileError::invalid_argument("host_id must not be empty"));
    }
    if file_name.trim().is_empty() || file_name.contains('\0') {
        return Err(MobileError::invalid_argument(
            "file_name must be non-empty and must not contain NUL bytes",
        ));
    }

    let total_bytes = data.len() as u64;
    if total_bytes > MAX_ATTACHMENT_BYTES {
        return Err(MobileError::AttachmentTooLarge {
            size_bytes: total_bytes,
            max_bytes: MAX_ATTACHMENT_BYTES,
        });
    }

    let conn = inner.active_online_connection()?;
    let batch_id = Uuid::new_v4();

    if data.is_empty() {
        let payload = conn
            .send_rpc(
                GatewayCommand::StageTerminalAttachment {
                    host_id,
                    batch_id,
                    file_name,
                    offset: 0,
                    total_bytes: 0,
                    data: Vec::new(),
                },
                inner.options.rpc_timeout,
            )
            .await?;
        return parse_staged_attachment(batch_id, payload);
    }

    let mut offset: u64 = 0;
    let mut last_result: Option<MobileStagedAttachment> = None;

    for chunk in data.chunks(ATTACHMENT_CHUNK_BYTES) {
        let payload = conn
            .send_rpc(
                GatewayCommand::StageTerminalAttachment {
                    host_id: host_id.clone(),
                    batch_id,
                    file_name: file_name.clone(),
                    offset,
                    total_bytes,
                    data: chunk.to_vec(),
                },
                inner.options.rpc_timeout,
            )
            .await?;
        last_result = Some(parse_staged_attachment(batch_id, payload)?);
        offset += chunk.len() as u64;
    }

    last_result.ok_or_else(|| MobileError::protocol("no attachment chunk response received"))
}

fn parse_staged_attachment(
    batch_id: Uuid,
    payload: ResponsePayload,
) -> Result<MobileStagedAttachment, MobileError> {
    match payload {
        ResponsePayload::AttachmentStaged {
            complete,
            staged_path,
            received_bytes,
        } => Ok(MobileStagedAttachment {
            batch_id: batch_id.to_string(),
            complete,
            staged_path,
            received_bytes,
        }),
        other => Err(MobileError::protocol(format!(
            "expected AttachmentStaged response, got {other:?}"
        ))),
    }
}

fn expect_ack(payload: ResponsePayload) -> Result<(), MobileError> {
    match payload {
        ResponsePayload::Ack => Ok(()),
        other => Err(MobileError::protocol(format!(
            "expected Ack response, got {other:?}"
        ))),
    }
}

fn parse_uuid(raw: &str, field: &str) -> Result<Uuid, MobileError> {
    Uuid::parse_str(raw.trim())
        .map_err(|err| MobileError::invalid_argument(format!("invalid {field} UUID: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_scales_exponentially_and_caps() {
        assert_eq!(compute_backoff_ms(1, 500, 30_000), 500);
        assert_eq!(compute_backoff_ms(2, 500, 30_000), 1_000);
        assert_eq!(compute_backoff_ms(3, 500, 30_000), 2_000);
        assert_eq!(compute_backoff_ms(4, 500, 30_000), 4_000);
        assert_eq!(compute_backoff_ms(7, 500, 30_000), 30_000);
        assert_eq!(compute_backoff_ms(20, 500, 30_000), 30_000);
    }
}
