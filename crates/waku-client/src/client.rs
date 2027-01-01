use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use parking_lot::Mutex;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};
use uuid::Uuid;

use waku_protocol::MAX_WIRE_MESSAGE_BYTES;
use waku_protocol::{
    ClientKind, ClientMessage, Command, PROTOCOL_VERSION, ReplayCursor, Request, ResponseOutcome,
    ResponsePayload, RpcError, SequencedEvent, ServerMessage,
};

const READ_POLL_INTERVAL: Duration = Duration::from_millis(25);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_BUFFERED_EVENTS_PER_RUNTIME: usize = 4096;
const MAX_BUFFERED_OPEN_WORKSPACES: usize = 64;
/// Default bounded queue capacity for multicast session/runtime event
/// subscriptions created with [`DaemonClient::subscribe_multicast`].
pub const DEFAULT_SUBSCRIPTION_CAPACITY: usize = 256;
/// A write that makes no progress for this long means the daemon stopped
/// reading. Without a deadline, a full TCP buffer would block the socket
/// thread — which owns reads as well — and stall the whole client.
const WRITE_STALL_TIMEOUT: Duration = Duration::from_secs(5);
/// An otherwise-idle daemon is probed with a WebSocket ping so a silently
/// dead path (sleep/wake, network change) is detected instead of waiting
/// for a request to time out.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
/// Nothing at all from the daemon for this long means it is unreachable.
/// Must exceed `HEARTBEAT_INTERVAL` by enough margin that a busy daemon's
/// pong is never mistaken for silence.
const HEARTBEAT_DEAD_TIMEOUT: Duration = Duration::from_secs(75);
const SHUTDOWN_DRAIN_IDLE_TIMEOUT: Duration = Duration::from_secs(2);
const SHUTDOWN_DRAIN_MAX_TIMEOUT: Duration = Duration::from_secs(5);

enum Outgoing {
    Message(ClientMessage),
    Shutdown(Option<Sender<()>>),
    Disconnect,
}

/// An incoming `openWorkspace` push delivered by a daemon to a desktop client.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenWorkspaceRequest {
    pub path: Option<String>,
    pub host: Option<String>,
}

/// Outcome returned by `Command::OpenWorkspace`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenWorkspaceOutcome {
    pub delivered: bool,
    pub desktop_pid: Option<u32>,
    pub resolved_path: Option<String>,
}

/// Typed error returned when the daemon accepted the request and replied with
/// an explicit [`RpcError`] (for example, a nonexistent workspace path).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DaemonRpcError(pub String);

impl std::fmt::Display for DaemonRpcError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for DaemonRpcError {}

/// Typed error returned by [`request_open_workspace`] when no compatible
/// running daemon could be reached via the given state file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DaemonUnavailableError(pub String);

impl std::fmt::Display for DaemonUnavailableError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for DaemonUnavailableError {}

/// Unique identifier for an active session/runtime event subscription on a
/// [`DaemonClient`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SubscriptionId(u64);

/// Item delivered on a bounded multicast [`EventSubscription`].
#[derive(Clone, Debug)]
pub enum SubscriptionEvent {
    /// A daemon event for the subscribed `(session_id, runtime_id)`.
    Event(SequencedEvent),
    /// One or more events were dropped because this subscriber's bounded queue
    /// filled up. Consumers should resynchronize (for example, re-attach
    /// terminal state).
    Lagged { dropped: u64 },
}

/// Owned handle for a multicast event subscription on a [`DaemonClient`].
///
/// Dropping this handle automatically unregisters only this subscription
/// without affecting any other subscribers for the same `(session_id, runtime_id)`.
pub struct EventSubscription {
    inner: Arc<ClientInner>,
    id: SubscriptionId,
    key: (Uuid, Uuid),
    rx: Receiver<SubscriptionEvent>,
    dropped_total: Arc<AtomicU64>,
}

impl EventSubscription {
    pub fn id(&self) -> SubscriptionId {
        self.id
    }

    pub fn session_id(&self) -> Uuid {
        self.key.0
    }

    pub fn runtime_id(&self) -> Uuid {
        self.key.1
    }

    /// Borrow the underlying channel receiver (for example, for use with
    /// `crossbeam_channel::select!`).
    pub fn receiver(&self) -> &Receiver<SubscriptionEvent> {
        &self.rx
    }

    pub fn recv(&self) -> Result<SubscriptionEvent, crossbeam_channel::RecvError> {
        self.rx.recv()
    }

    pub fn try_recv(&self) -> Result<SubscriptionEvent, crossbeam_channel::TryRecvError> {
        self.rx.try_recv()
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<SubscriptionEvent, crossbeam_channel::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    /// Total number of events dropped for this subscriber due to backpressure.
    pub fn dropped_events(&self) -> u64 {
        self.dropped_total.load(Ordering::Acquire)
    }

    /// Whether at least one event has been dropped for this subscriber due to
    /// backpressure.
    pub fn is_lagged(&self) -> bool {
        self.dropped_events() > 0
    }

    /// Explicitly unregister this subscription immediately.
    pub fn unsubscribe(self) {
        drop(self);
    }
}

impl std::fmt::Debug for EventSubscription {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EventSubscription")
            .field("id", &self.id)
            .field("session_id", &self.key.0)
            .field("runtime_id", &self.key.1)
            .field("dropped_events", &self.dropped_events())
            .finish()
    }
}

impl Drop for EventSubscription {
    fn drop(&mut self) {
        self.inner.remove_subscription(self.key, self.id);
    }
}

enum SubscriberChannel {
    /// Legacy unbounded subscription created by [`DaemonClient::subscribe`].
    Legacy(Sender<SequencedEvent>),
    /// Bounded multicast subscription created by
    /// [`DaemonClient::subscribe_multicast`] or [`DaemonClient::subscribe_bounded`].
    Bounded {
        tx: Sender<SubscriptionEvent>,
        capacity: usize,
        dropped_total: Arc<AtomicU64>,
        dropped_pending: u64,
        lag_sentinel_at_tail: bool,
    },
}

struct Subscriber {
    id: SubscriptionId,
    channel: SubscriberChannel,
}

impl Subscriber {
    /// Deliver `event` without blocking the socket read thread.
    ///
    /// Returns `Ok(())` while the subscriber is still connected (including when
    /// a bounded subscriber drops the event due to backpressure), or
    /// `Err(event)` when the receiver has disconnected.
    fn deliver(&mut self, event: SequencedEvent) -> Result<(), SequencedEvent> {
        match &mut self.channel {
            SubscriberChannel::Legacy(tx) => match tx.send(event) {
                Ok(()) => Ok(()),
                Err(crossbeam_channel::SendError(event)) => Err(event),
            },
            SubscriberChannel::Bounded {
                tx,
                capacity,
                dropped_total,
                dropped_pending,
                lag_sentinel_at_tail,
            } => {
                if tx.len() < *capacity {
                    if *dropped_pending > 0 {
                        let dropped = *dropped_pending;
                        match tx.try_send(SubscriptionEvent::Lagged { dropped }) {
                            Ok(()) => {
                                *dropped_pending = 0;
                                *lag_sentinel_at_tail = true;
                            }
                            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                                return Err(event);
                            }
                            Err(crossbeam_channel::TrySendError::Full(_)) => {
                                dropped_total.fetch_add(1, Ordering::Release);
                                *dropped_pending += 1;
                                return Ok(());
                            }
                        }
                    }
                    match tx.try_send(SubscriptionEvent::Event(event)) {
                        Ok(()) => {
                            *lag_sentinel_at_tail = false;
                            Ok(())
                        }
                        Err(crossbeam_channel::TrySendError::Disconnected(
                            SubscriptionEvent::Event(event),
                        )) => Err(event),
                        Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                            unreachable!("sent SubscriptionEvent::Event")
                        }
                        Err(crossbeam_channel::TrySendError::Full(_)) => {
                            dropped_total.fetch_add(1, Ordering::Release);
                            *dropped_pending += 1;
                            Ok(())
                        }
                    }
                } else if !*lag_sentinel_at_tail {
                    match tx.try_send(SubscriptionEvent::Lagged { dropped: 1 }) {
                        Ok(()) => {
                            dropped_total.fetch_add(1, Ordering::Release);
                            *lag_sentinel_at_tail = true;
                            Ok(())
                        }
                        Err(crossbeam_channel::TrySendError::Disconnected(_)) => Err(event),
                        Err(crossbeam_channel::TrySendError::Full(_)) => {
                            dropped_total.fetch_add(1, Ordering::Release);
                            *dropped_pending += 1;
                            Ok(())
                        }
                    }
                } else {
                    dropped_total.fetch_add(1, Ordering::Release);
                    *dropped_pending += 1;
                    Ok(())
                }
            }
        }
    }
}

/// Deliver `event` to all live subscribers in `subscribers`, pruning any
/// disconnected subscribers. Returns `Ok(())` if at least one subscriber is
/// still alive, or `Err(event)` if no live subscribers remain.
fn deliver_to_subscribers(
    subscribers: &mut Vec<Subscriber>,
    event: SequencedEvent,
) -> Result<(), SequencedEvent> {
    let mut any_alive = false;
    let mut event = Some(event);
    let mut i = 0;
    while i < subscribers.len() {
        let is_last = i + 1 == subscribers.len();
        let ev = if is_last {
            event.take().expect("event available for last subscriber")
        } else {
            event
                .as_ref()
                .expect("event available for subscriber")
                .clone()
        };
        match subscribers[i].deliver(ev) {
            Ok(()) => {
                any_alive = true;
                i += 1;
            }
            Err(returned) => {
                subscribers.remove(i);
                if is_last && !any_alive {
                    event = Some(returned);
                }
            }
        }
    }
    if any_alive {
        Ok(())
    } else {
        Err(event.expect("unconsumed event when no subscriber is alive"))
    }
}

struct ClientInner {
    outgoing: Sender<Outgoing>,
    pending: Mutex<HashMap<Uuid, Sender<Result<ResponsePayload, RpcError>>>>,
    sessions: Mutex<HashMap<(Uuid, Uuid), Vec<Subscriber>>>,
    next_subscription_id: AtomicU64,
    pending_events: Mutex<HashMap<(Uuid, Uuid), VecDeque<SequencedEvent>>>,
    projects_changed_subscribers: Mutex<Vec<Sender<u64>>>,
    open_workspace_subscribers: Mutex<Vec<Sender<OpenWorkspaceRequest>>>,
    pending_open_workspaces: Mutex<VecDeque<OpenWorkspaceRequest>>,
    last_sequences: Mutex<HashMap<(Uuid, Uuid), LastSequence>>,
    disconnected: AtomicBool,
    /// Why the current or most recent connection ended, for diagnostics.
    disconnect_reason: Mutex<Option<String>>,
    daemon_version: String,
}

impl ClientInner {
    fn next_subscription_id(&self) -> SubscriptionId {
        SubscriptionId(self.next_subscription_id.fetch_add(1, Ordering::Relaxed))
    }

    fn remove_subscription(&self, key: (Uuid, Uuid), id: SubscriptionId) {
        let mut sessions = self.sessions.lock();
        if let Some(subscribers) = sessions.get_mut(&key) {
            subscribers.retain(|sub| sub.id != id);
            if subscribers.is_empty() {
                sessions.remove(&key);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct LastSequence {
    epoch: Uuid,
    sequence: u64,
}

#[derive(Clone)]
pub struct DaemonClient {
    inner: Arc<ClientInner>,
}

impl DaemonClient {
    pub fn connect(address: &str, token: String) -> anyhow::Result<Self> {
        Self::connect_with_resume(address, token, Vec::new())
    }

    pub fn connect_with_resume(
        address: &str,
        token: String,
        resume_from: Vec<ReplayCursor>,
    ) -> anyhow::Result<Self> {
        Self::connect_with_identity(address, token, resume_from, ClientKind::Other, None)
    }

    pub fn connect_with_identity(
        address: &str,
        token: String,
        resume_from: Vec<ReplayCursor>,
        client_kind: ClientKind,
        client_pid: Option<u32>,
    ) -> anyhow::Result<Self> {
        let last_sequences = resume_from
            .iter()
            .map(|cursor| {
                (
                    (cursor.session_id, cursor.runtime_id),
                    LastSequence {
                        epoch: cursor.epoch,
                        sequence: cursor.sequence,
                    },
                )
            })
            .collect();
        let url = daemon_url(address)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_WIRE_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_WIRE_MESSAGE_BYTES));
        let (mut socket, _) =
            tungstenite::client::connect_with_config(url.as_str(), Some(config), 3)
                .context("could not connect to Waku daemon")?;
        set_client_timeouts(
            &mut socket,
            Some(Duration::from_secs(5)),
            Some(WRITE_STALL_TIMEOUT),
        )?;
        write_json(
            &mut socket,
            &ClientMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                token,
                client_id: Uuid::new_v4(),
                resume_from,
                client_kind,
                client_pid,
            },
        )?;
        let hello = read_server_message(&mut socket)?;
        let daemon_version = match hello {
            ServerMessage::Hello {
                protocol_version,
                daemon_version,
            } if protocol_version == PROTOCOL_VERSION => daemon_version,
            ServerMessage::Hello {
                protocol_version, ..
            } => bail!(
                "daemon protocol {protocol_version} does not match desktop protocol {PROTOCOL_VERSION}"
            ),
            ServerMessage::Rejected { message } => bail!("daemon rejected connection: {message}"),
            other => bail!("daemon sent an invalid handshake response: {other:?}"),
        };
        set_client_timeouts(
            &mut socket,
            Some(READ_POLL_INTERVAL),
            Some(WRITE_STALL_TIMEOUT),
        )?;

        let (outgoing, outgoing_rx) = unbounded();
        let inner = Arc::new(ClientInner {
            outgoing,
            pending: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            next_subscription_id: AtomicU64::new(1),
            pending_events: Mutex::new(HashMap::new()),
            projects_changed_subscribers: Mutex::new(Vec::new()),
            open_workspace_subscribers: Mutex::new(Vec::new()),
            pending_open_workspaces: Mutex::new(VecDeque::new()),
            last_sequences: Mutex::new(last_sequences),
            disconnected: AtomicBool::new(false),
            disconnect_reason: Mutex::new(None),
            daemon_version,
        });
        let thread_inner = inner.clone();
        std::thread::Builder::new()
            .name("waku-daemon-client".into())
            .spawn(move || run_client(socket, outgoing_rx, thread_inner))
            .context("could not start Waku daemon client thread")?;
        Ok(Self { inner })
    }

    pub fn subscribe(&self, session_id: Uuid, runtime_id: Uuid) -> Receiver<SequencedEvent> {
        let (events, receiver) = unbounded();
        let key = (session_id, runtime_id);
        let id = self.inner.next_subscription_id();
        let mut sessions = self.inner.sessions.lock();
        // Disconnect cleanup takes the same lock after setting this flag, so
        // a subscription either joins a live client or is removed by cleanup.
        if self.inner.disconnected.load(Ordering::Acquire) {
            return receiver;
        }
        let mut subscriber = Subscriber {
            id,
            channel: SubscriberChannel::Legacy(events),
        };
        // Keep the subscription lock while draining the pre-subscription
        // replay queue. The socket thread takes these locks in the same order,
        // so a new live event cannot overtake older replayed events here.
        if let Some(buffered) = self.inner.pending_events.lock().remove(&key) {
            for event in buffered {
                let _ = subscriber.deliver(event);
            }
        }
        sessions.entry(key).or_default().push(subscriber);
        receiver
    }

    /// Subscribe to events for `(session_id, runtime_id)` with a bounded
    /// multicast handle using [`DEFAULT_SUBSCRIPTION_CAPACITY`].
    ///
    /// Multiple subscribers may concurrently observe the same
    /// `(session_id, runtime_id)`. Dropping the returned [`EventSubscription`]
    /// unregisters only that subscriber, and a slow subscriber never blocks the
    /// daemon reader thread or other subscribers.
    pub fn subscribe_multicast(&self, session_id: Uuid, runtime_id: Uuid) -> EventSubscription {
        self.subscribe_bounded(session_id, runtime_id, DEFAULT_SUBSCRIPTION_CAPACITY)
    }

    /// Subscribe to events for `(session_id, runtime_id)` with an explicitly
    /// sized bounded multicast queue (`capacity` is clamped to at least `1`).
    pub fn subscribe_bounded(
        &self,
        session_id: Uuid,
        runtime_id: Uuid,
        capacity: usize,
    ) -> EventSubscription {
        let capacity = capacity.max(1);
        let id = self.inner.next_subscription_id();
        let dropped_total = Arc::new(AtomicU64::new(0));
        // Reserve 2 extra slots beyond `capacity` so an in-band
        // `SubscriptionEvent::Lagged` marker can always be enqueued without
        // blocking even when `capacity == 1`.
        let (tx, rx) = bounded(capacity.saturating_add(2));
        let key = (session_id, runtime_id);
        {
            let mut sessions = self.inner.sessions.lock();
            if self.inner.disconnected.load(Ordering::Acquire) {
                return EventSubscription {
                    inner: Arc::clone(&self.inner),
                    id,
                    key,
                    rx,
                    dropped_total,
                };
            }
            let mut subscriber = Subscriber {
                id,
                channel: SubscriberChannel::Bounded {
                    tx,
                    capacity,
                    dropped_total: Arc::clone(&dropped_total),
                    dropped_pending: 0,
                    lag_sentinel_at_tail: false,
                },
            };
            if let Some(buffered) = self.inner.pending_events.lock().remove(&key) {
                for event in buffered {
                    let _ = subscriber.deliver(event);
                }
            }
            sessions.entry(key).or_default().push(subscriber);
        }
        EventSubscription {
            inner: Arc::clone(&self.inner),
            id,
            key,
            rx,
            dropped_total,
        }
    }

    /// Whether two handles send through the same WebSocket connection.
    ///
    /// The daemon supervisor publishes replacement clients after a managed
    /// restart. Runtime adapters use this identity check to ignore the
    /// subscription's initial snapshot and wait for an actual replacement.
    pub fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    pub fn is_disconnected(&self) -> bool {
        self.inner.disconnected.load(Ordering::Acquire)
    }

    /// Why the current or most recent connection ended, when the socket
    /// thread has already observed it. Cleared only by using a new client.
    pub fn disconnect_reason(&self) -> Option<String> {
        self.inner.disconnect_reason.lock().clone()
    }

    /// The release version the daemon announced in its handshake.
    pub fn daemon_version(&self) -> &str {
        &self.inner.daemon_version
    }

    /// Unregister legacy (unbounded) subscriptions created with
    /// [`Self::subscribe`] for `(session_id, runtime_id)`.
    ///
    /// Multicast subscriptions created with [`Self::subscribe_multicast`] or
    /// [`Self::subscribe_bounded`] are never removed by this method; drop their
    /// [`EventSubscription`] handle (or call [`Self::unsubscribe_id`]) to
    /// unregister them individually.
    pub fn unsubscribe(&self, session_id: Uuid, runtime_id: Uuid) {
        let key = (session_id, runtime_id);
        let mut sessions = self.inner.sessions.lock();
        if let Some(subscribers) = sessions.get_mut(&key) {
            subscribers.retain(|sub| !matches!(sub.channel, SubscriberChannel::Legacy(_)));
            if subscribers.is_empty() {
                sessions.remove(&key);
            }
        }
    }

    /// Unregister a single subscription by its [`SubscriptionId`].
    pub fn unsubscribe_id(&self, session_id: Uuid, runtime_id: Uuid, id: SubscriptionId) {
        self.inner.remove_subscription((session_id, runtime_id), id);
    }

    /// Number of active subscribers currently registered for
    /// `(session_id, runtime_id)`.
    pub fn subscriber_count(&self, session_id: Uuid, runtime_id: Uuid) -> usize {
        self.inner
            .sessions
            .lock()
            .get(&(session_id, runtime_id))
            .map_or(0, Vec::len)
    }

    pub fn subscribe_projects_changed(&self) -> Receiver<u64> {
        let (events, receiver) = unbounded();
        self.inner.projects_changed_subscribers.lock().push(events);
        receiver
    }

    /// Subscribe to `openWorkspace` requests pushed by the daemon to desktop
    /// clients. Any requests that arrived after the WebSocket handshake but
    /// before the first subscriber registered are drained immediately in order.
    pub fn subscribe_open_workspace(&self) -> Receiver<OpenWorkspaceRequest> {
        let (events, receiver) = unbounded();
        let mut subscribers = self.inner.open_workspace_subscribers.lock();
        subscribers.push(events.clone());
        let mut pending = self.inner.pending_open_workspaces.lock();
        while let Some(request) = pending.pop_front() {
            let _ = events.send(request);
        }
        receiver
    }

    pub fn open_workspace(
        &self,
        path: Option<String>,
        host: Option<String>,
    ) -> anyhow::Result<OpenWorkspaceOutcome> {
        match self.request(
            Uuid::nil(),
            Uuid::nil(),
            Command::OpenWorkspace { path, host },
        )? {
            ResponsePayload::WorkspaceOpened {
                delivered,
                desktop_pid,
                resolved_path,
            } => Ok(OpenWorkspaceOutcome {
                delivered,
                desktop_pid,
                resolved_path,
            }),
            _ => bail!("Waku daemon returned an invalid openWorkspace response"),
        }
    }

    pub fn request(
        &self,
        session_id: Uuid,
        runtime_id: Uuid,
        command: Command,
    ) -> anyhow::Result<ResponsePayload> {
        self.request_with_timeout(session_id, runtime_id, command, REQUEST_TIMEOUT)
    }

    pub(crate) fn request_with_timeout(
        &self,
        session_id: Uuid,
        runtime_id: Uuid,
        command: Command,
        timeout: Duration,
    ) -> anyhow::Result<ResponsePayload> {
        if self.inner.disconnected.load(Ordering::Acquire) {
            bail!("Waku daemon is disconnected");
        }
        let request_id = Uuid::new_v4();
        let (response, response_rx) = bounded(1);
        self.inner.pending.lock().insert(request_id, response);
        let message = ClientMessage::Request(Request {
            request_id,
            session_id,
            runtime_id,
            command,
        });
        if self
            .inner
            .outgoing
            .send(Outgoing::Message(message))
            .is_err()
        {
            self.inner.pending.lock().remove(&request_id);
            bail!("Waku daemon connection is closed");
        }
        match response_rx.recv_timeout(timeout) {
            Ok(Ok(payload)) => Ok(payload),
            Ok(Err(error)) => Err(anyhow::Error::new(DaemonRpcError(error.message))),
            Err(error) => {
                self.inner.pending.lock().remove(&request_id);
                Err(anyhow!("timed out waiting for Waku daemon: {error}"))
            }
        }
    }

    pub fn notify(
        &self,
        session_id: Uuid,
        runtime_id: Uuid,
        command: Command,
    ) -> anyhow::Result<()> {
        if self.inner.disconnected.load(Ordering::Acquire) {
            bail!("Waku daemon is disconnected");
        }
        self.inner
            .outgoing
            .send(Outgoing::Message(ClientMessage::Request(Request {
                // The nil request id is reserved for fire-and-forget controls;
                // the daemon executes them in the runtime mailbox but does
                // not allocate or send a response.
                request_id: Uuid::nil(),
                session_id,
                runtime_id,
                command,
            })))
            .map_err(|_| anyhow!("Waku daemon connection is closed"))
    }

    pub fn last_sequences(&self) -> Vec<ReplayCursor> {
        self.inner
            .last_sequences
            .lock()
            .iter()
            .map(|(&(session_id, runtime_id), cursor)| ReplayCursor {
                session_id,
                runtime_id,
                epoch: cursor.epoch,
                sequence: cursor.sequence,
            })
            .collect()
    }

    pub fn shutdown(&self) {
        let _ = self.inner.outgoing.send(Outgoing::Shutdown(None));
    }

    /// Send `ClientMessage::Shutdown` and wait until the transport thread has
    /// finished sending it and draining the daemon's shutdown acknowledgement
    /// (or the connection closes), bounded by `timeout`.
    pub(crate) fn shutdown_and_wait(&self, timeout: Duration) {
        if self.inner.disconnected.load(Ordering::Acquire) {
            return;
        }
        let (done_tx, done_rx) = bounded(1);
        if self
            .inner
            .outgoing
            .send(Outgoing::Shutdown(Some(done_tx)))
            .is_ok()
        {
            let _ = done_rx.recv_timeout(timeout);
        }
    }

    /// Close only this transport. Resident terminals remain on the daemon.
    pub fn disconnect(&self) {
        let _ = self.inner.outgoing.send(Outgoing::Disconnect);
    }
}

/// Read a daemon `BridgeState` JSON file (`resident-daemon.json` or
/// `daemon.json`), verify that its daemon PID is alive, connect as
/// [`ClientKind::Cli`], and invoke [`Command::OpenWorkspace`].
///
/// Missing/stale state files, dead PIDs, protocol mismatches, and socket
/// connect failures return a [`DaemonUnavailableError`]; daemon-side RPC
/// rejections (such as a nonexistent workspace path) return a
/// [`DaemonRpcError`].
pub fn request_open_workspace(
    state_file: &Path,
    path: Option<String>,
    host: Option<String>,
) -> anyhow::Result<OpenWorkspaceOutcome> {
    request_open_workspace_as(state_file, path, host, ClientKind::Cli)
}

pub fn request_open_workspace_as(
    state_file: &Path,
    path: Option<String>,
    host: Option<String>,
    client_kind: ClientKind,
) -> anyhow::Result<OpenWorkspaceOutcome> {
    let bytes = std::fs::read(state_file).map_err(|error| {
        anyhow::Error::new(DaemonUnavailableError(format!(
            "could not read daemon state file {}: {error}",
            state_file.display()
        )))
    })?;
    let state: waku_protocol::bridge::BridgeState =
        serde_json::from_slice(&bytes).map_err(|error| {
            anyhow::Error::new(DaemonUnavailableError(format!(
                "invalid daemon state file {}: {error}",
                state_file.display()
            )))
        })?;
    if !crate::pid::is_alive(state.pid) {
        return Err(anyhow::Error::new(DaemonUnavailableError(format!(
            "Waku daemon (pid {}) is not running",
            state.pid
        ))));
    }
    if state.protocol_version != PROTOCOL_VERSION {
        return Err(anyhow::Error::new(DaemonUnavailableError(format!(
            "running Waku daemon uses protocol {}, expected {PROTOCOL_VERSION}",
            state.protocol_version
        ))));
    }
    let address = crate::process::desktop_client_address(&state.address)
        .unwrap_or_else(|_| state.address.clone());
    let client_pid = (client_kind != ClientKind::RemoteCli).then(std::process::id);
    let client = DaemonClient::connect_with_identity(
        &address,
        state.token,
        Vec::new(),
        client_kind,
        client_pid,
    )
    .map_err(|error| anyhow::Error::new(DaemonUnavailableError(format!("{error:#}"))))?;
    let outcome = client.open_workspace(path, host);
    client.disconnect();
    outcome
}

/// Result of asking a running daemon at `address` to shut down cleanly.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum ShutdownProbeOutcome {
    /// Authenticated with the daemon and sent `ClientMessage::Shutdown`.
    ShuttingDown,
    /// The daemon rejected our credentials or refused shutdown.
    Rejected(String),
    /// Could not reach a daemon at `address` or handshake failed.
    Unreachable(String),
}

/// Connect to a daemon at `address`, negotiate its protocol version if it
/// announces a different one, authenticate with `token`, and send
/// `ClientMessage::Shutdown`.
///
/// Only a daemon holding the matching `token` accepts `Shutdown`, so probing an
/// address never affects an unrelated service or another user's daemon.
pub(crate) fn shutdown_daemon_at(address: &str, token: &str) -> ShutdownProbeOutcome {
    match shutdown_with_protocol(address, PROTOCOL_VERSION, token) {
        Ok(ShutdownStep::Outcome(outcome)) => outcome,
        Ok(ShutdownStep::ProtocolMismatch(expected)) if expected != PROTOCOL_VERSION => {
            match shutdown_with_protocol(address, expected, token) {
                Ok(ShutdownStep::Outcome(outcome)) => outcome,
                Ok(ShutdownStep::ProtocolMismatch(other)) => ShutdownProbeOutcome::Rejected(
                    format!("daemon expected protocol {other} after reporting {expected}"),
                ),
                Err(error) => ShutdownProbeOutcome::Unreachable(format!("{error:#}")),
            }
        }
        Ok(ShutdownStep::ProtocolMismatch(expected)) => {
            ShutdownProbeOutcome::Rejected(format!("daemon rejected matching protocol {expected}"))
        }
        Err(error) => ShutdownProbeOutcome::Unreachable(format!("{error:#}")),
    }
}

enum ShutdownStep {
    Outcome(ShutdownProbeOutcome),
    ProtocolMismatch(u32),
}

enum ShutdownWaitOutcome {
    ShuttingDown,
    Rejected(String),
    Closed,
    TimedOut,
}

fn parse_shutdown_reply(text: &str) -> Option<ShutdownWaitOutcome> {
    // Fast-path skip for replayed journal events and unrelated responses so
    // draining a long journal does not deserialize full event payloads.
    if !text.contains("\"shuttingDown\"") && !text.contains("\"rejected\"") {
        return None;
    }
    match serde_json::from_str::<ServerMessage>(text) {
        Ok(ServerMessage::ShuttingDown) => Some(ShutdownWaitOutcome::ShuttingDown),
        Ok(ServerMessage::Rejected { message }) => Some(ShutdownWaitOutcome::Rejected(message)),
        _ => None,
    }
}

fn await_shutdown_response(
    socket: &mut WebSocket<MaybeTlsStream<TcpStream>>,
) -> ShutdownWaitOutcome {
    let _ = set_client_timeouts(socket, Some(READ_POLL_INTERVAL), Some(WRITE_STALL_TIMEOUT));
    let started = Instant::now();
    let mut last_progress = Instant::now();
    while started.elapsed() < SHUTDOWN_DRAIN_MAX_TIMEOUT
        && last_progress.elapsed() < SHUTDOWN_DRAIN_IDLE_TIMEOUT
    {
        match socket.read() {
            Ok(Message::Text(text)) => {
                last_progress = Instant::now();
                match parse_shutdown_reply(text.as_ref()) {
                    Some(ShutdownWaitOutcome::ShuttingDown) => {
                        let _ = socket.close(None);
                        let _ = socket.flush();
                        return ShutdownWaitOutcome::ShuttingDown;
                    }
                    Some(ShutdownWaitOutcome::Rejected(message)) => {
                        let _ = socket.close(None);
                        let _ = socket.flush();
                        return ShutdownWaitOutcome::Rejected(message);
                    }
                    // Drain replayed journal events or in-flight notifications so
                    // the daemon's outgoing loop finishes and reaches `socket.read()`,
                    // and so dropping the socket on Windows never triggers TCP RST
                    // due to unread bytes in SO_RCVBUF.
                    _ => {}
                }
            }
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) | Ok(Message::Binary(_)) => {
                last_progress = Instant::now();
                let _ = socket.flush();
            }
            Ok(Message::Close(_))
            | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return ShutdownWaitOutcome::Closed;
            }
            Err(tungstenite::Error::Io(ref error)) if retryable_io(error) => {
                if is_windows_io_pending(error) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Err(ref error) if retryable_error(error) => {
                if is_windows_io_pending(error) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Err(_) => return ShutdownWaitOutcome::Closed,
            _ => {}
        }
    }
    let _ = socket.close(None);
    let _ = socket.flush();
    ShutdownWaitOutcome::TimedOut
}

fn shutdown_with_protocol(
    address: &str,
    protocol_version: u32,
    token: &str,
) -> anyhow::Result<ShutdownStep> {
    let url = daemon_url(address)?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_WIRE_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_WIRE_MESSAGE_BYTES));
    let (mut socket, _) = tungstenite::client::connect_with_config(url.as_str(), Some(config), 3)
        .context("could not connect to Waku daemon")?;
    set_client_timeouts(
        &mut socket,
        Some(Duration::from_secs(2)),
        Some(WRITE_STALL_TIMEOUT),
    )?;
    write_json(
        &mut socket,
        &ClientMessage::Hello {
            protocol_version,
            token: token.to_owned(),
            client_id: Uuid::new_v4(),
            resume_from: Vec::new(),
            client_kind: ClientKind::Other,
            client_pid: None,
        },
    )?;
    match read_server_message(&mut socket)? {
        ServerMessage::Hello { .. } => {}
        ServerMessage::Rejected { message } => {
            if let Some(expected) = parse_expected_protocol_version(&message) {
                return Ok(ShutdownStep::ProtocolMismatch(expected));
            }
            return Ok(ShutdownStep::Outcome(ShutdownProbeOutcome::Rejected(
                message,
            )));
        }
        other => bail!("daemon sent an invalid handshake response: {other:?}"),
    }
    write_json(&mut socket, &ClientMessage::Shutdown)?;
    let _ = socket.flush();
    match await_shutdown_response(&mut socket) {
        ShutdownWaitOutcome::Rejected(message) => Ok(ShutdownStep::Outcome(
            ShutdownProbeOutcome::Rejected(message),
        )),
        ShutdownWaitOutcome::ShuttingDown
        | ShutdownWaitOutcome::Closed
        | ShutdownWaitOutcome::TimedOut => {
            Ok(ShutdownStep::Outcome(ShutdownProbeOutcome::ShuttingDown))
        }
    }
}

fn parse_expected_protocol_version(message: &str) -> Option<u32> {
    let tail = message.split("expected ").nth(1)?;
    let digits: String = tail.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

fn daemon_url(address: &str) -> anyhow::Result<String> {
    let normalized = if address.starts_with("ws://") || address.starts_with("wss://") {
        address.to_owned()
    } else {
        format!("ws://{address}")
    };
    let mut url = url::Url::parse(&normalized).context("Waku daemon address is invalid")?;
    url.set_path("/v1");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.into())
}

fn run_client(
    mut socket: WebSocket<MaybeTlsStream<TcpStream>>,
    outgoing: Receiver<Outgoing>,
    inner: Arc<ClientInner>,
) {
    let mut last_inbound = Instant::now();
    let mut last_ping_sent = Instant::now();
    // Set by every exit path below before the connection is torn down.
    let close_reason: String;
    'connection: loop {
        // Probe a silent daemon so a dead path is discovered while idle
        // instead of by a request timing out minutes later.
        let now = Instant::now();
        if now.duration_since(last_inbound) >= HEARTBEAT_INTERVAL
            && now.duration_since(last_ping_sent) >= HEARTBEAT_INTERVAL
        {
            if socket.send(Message::Ping(Vec::new().into())).is_err() {
                close_reason = "the daemon stopped accepting writes".into();
                break 'connection;
            }
            last_ping_sent = now;
        }
        while let Ok(message) = outgoing.try_recv() {
            match message {
                Outgoing::Message(message) => {
                    if let Err(error) = write_json(&mut socket, &message) {
                        close_reason = format!("a write to the daemon failed: {error}");
                        break 'connection;
                    }
                }
                Outgoing::Disconnect => {
                    let _ = socket.close(None);
                    close_reason = "the client detached".into();
                    break 'connection;
                }
                Outgoing::Shutdown(done) => {
                    if write_json(&mut socket, &ClientMessage::Shutdown).is_ok() {
                        let _ = socket.flush();
                        let _ = await_shutdown_response(&mut socket);
                    }
                    if let Some(done) = done {
                        let _ = done.send(());
                    }
                    close_reason = "the desktop shut the daemon connection down".into();
                    break 'connection;
                }
            }
        }

        match socket.read() {
            Ok(message) => {
                last_inbound = Instant::now();
                match message {
                    Message::Text(text) => {
                        let Ok(message) = serde_json::from_str::<ServerMessage>(text.as_ref())
                        else {
                            continue;
                        };
                        match message {
                            ServerMessage::Response {
                                request_id,
                                outcome,
                            } => {
                                if let Some(pending) = inner.pending.lock().remove(&request_id) {
                                    let result = match outcome {
                                        ResponseOutcome::Ok { payload } => Ok(payload),
                                        ResponseOutcome::Error { error } => Err(error),
                                    };
                                    let _ = pending.send(result);
                                }
                            }
                            ServerMessage::Event(event) => {
                                let should_deliver = {
                                    let mut sequences = inner.last_sequences.lock();
                                    let previous = sequences
                                        .entry((event.session_id, event.runtime_id))
                                        .or_insert(LastSequence {
                                            epoch: event.epoch,
                                            sequence: 0,
                                        });
                                    if previous.epoch == event.epoch
                                        && event.sequence <= previous.sequence
                                    {
                                        false
                                    } else {
                                        previous.epoch = event.epoch;
                                        previous.sequence = event.sequence;
                                        true
                                    }
                                };
                                if should_deliver {
                                    let key = (event.session_id, event.runtime_id);
                                    let mut sessions = inner.sessions.lock();
                                    let undelivered =
                                        if let Some(subscribers) = sessions.get_mut(&key) {
                                            match deliver_to_subscribers(subscribers, event) {
                                                Ok(()) => None,
                                                Err(event) => {
                                                    sessions.remove(&key);
                                                    Some(event)
                                                }
                                            }
                                        } else {
                                            Some(event)
                                        };
                                    if let Some(event) = undelivered
                                        && event.event.kind != "terminalOutput"
                                    {
                                        let mut pending = inner.pending_events.lock();
                                        let buffered = pending.entry(key).or_default();
                                        buffered.push_back(event);
                                        while buffered.len() > MAX_BUFFERED_EVENTS_PER_RUNTIME {
                                            buffered.pop_front();
                                        }
                                    }
                                }
                            }
                            ServerMessage::ProjectsChanged { revision } => {
                                inner
                                    .projects_changed_subscribers
                                    .lock()
                                    .retain(|subscriber| subscriber.send(revision).is_ok());
                            }
                            ServerMessage::OpenWorkspace { path, host } => {
                                let request = OpenWorkspaceRequest { path, host };
                                let mut subscribers = inner.open_workspace_subscribers.lock();
                                subscribers
                                    .retain(|subscriber| subscriber.send(request.clone()).is_ok());
                                if subscribers.is_empty() {
                                    let mut pending = inner.pending_open_workspaces.lock();
                                    pending.push_back(request);
                                    while pending.len() > MAX_BUFFERED_OPEN_WORKSPACES {
                                        pending.pop_front();
                                    }
                                }
                            }
                            ServerMessage::ShuttingDown => {
                                close_reason = "the daemon is shutting down".into();
                                break;
                            }
                            ServerMessage::Hello { .. } | ServerMessage::Rejected { .. } => {}
                        }
                    }
                    Message::Close(_) => {
                        close_reason = "the daemon closed the connection".into();
                        break;
                    }
                    Message::Ping(_) => {
                        let _ = socket.flush();
                    }
                    _ => {}
                }
            }
            Err(tungstenite::Error::Io(error)) if retryable_io(&error) => {
                if is_windows_io_pending(&error) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                close_reason = "the daemon connection was closed".into();
                break;
            }
            Err(error) => {
                close_reason = format!("the daemon connection failed: {error}");
                break;
            }
        }
        if last_inbound.elapsed() >= HEARTBEAT_DEAD_TIMEOUT {
            close_reason = format!("the daemon was silent for over {HEARTBEAT_DEAD_TIMEOUT:?}");
            break 'connection;
        }
    }

    eprintln!("Waku daemon connection lost: {close_reason}");
    inner.disconnect_reason.lock().replace(close_reason);
    inner.disconnected.store(true, Ordering::Release);
    let pending = std::mem::take(&mut *inner.pending.lock());
    for (_, response) in pending {
        let _ = response.send(Err(RpcError {
            message: "Waku daemon disconnected".into(),
        }));
    }
    // Closing the desktop transport is not evidence that a daemon-owned
    // provider exited. Drop the subscription senders so runtime adapters can
    // hand off to a replacement client and ask the daemon whether the same
    // runtime still exists. Real provider exits arrive through the replayable
    // `processExited` event emitted by the daemon.
    drop(std::mem::take(&mut *inner.sessions.lock()));
    inner.pending_events.lock().clear();
    inner.projects_changed_subscribers.lock().clear();
    inner.open_workspace_subscribers.lock().clear();
}

fn set_client_timeouts(
    socket: &mut WebSocket<MaybeTlsStream<TcpStream>>,
    read: Option<Duration>,
    write: Option<Duration>,
) -> io::Result<()> {
    match socket.get_mut() {
        MaybeTlsStream::Plain(stream) => {
            stream.set_read_timeout(read)?;
            stream.set_write_timeout(write)
        }
        MaybeTlsStream::Rustls(stream) => {
            stream.sock.set_read_timeout(read)?;
            stream.sock.set_write_timeout(write)
        }
        #[allow(unreachable_patterns)]
        _ => Ok(()),
    }
}

fn retryable_io(error: &io::Error) -> bool {
    retryable_error(error)
}

fn retryable_error(error: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(error) = error.downcast_ref::<io::Error>() {
        if matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
        ) {
            return true;
        }
        #[cfg(windows)]
        if error.raw_os_error() == Some(997) {
            return true;
        }
        #[cfg(unix)]
        if error.raw_os_error() == Some(libc::EAGAIN)
            || error.raw_os_error() == Some(libc::EWOULDBLOCK)
        {
            return true;
        }
    }
    error.source().is_some_and(retryable_error)
}

fn is_windows_io_pending(error: &(dyn std::error::Error + 'static)) -> bool {
    #[cfg(windows)]
    {
        if let Some(io_error) = error.downcast_ref::<io::Error>()
            && io_error.raw_os_error() == Some(997)
        {
            return true;
        }
        error.source().is_some_and(is_windows_io_pending)
    }
    #[cfg(not(windows))]
    {
        let _ = error;
        false
    }
}

fn write_json<S: io::Read + io::Write, T: serde::Serialize>(
    socket: &mut WebSocket<S>,
    value: &T,
) -> anyhow::Result<()> {
    let payload = serde_json::to_string(value)?;
    socket.send(Message::Text(payload.into()))?;
    Ok(())
}

fn read_server_message(
    socket: &mut WebSocket<MaybeTlsStream<TcpStream>>,
) -> anyhow::Result<ServerMessage> {
    loop {
        match socket.read()? {
            Message::Text(text) => return Ok(serde_json::from_str(text.as_ref())?),
            Message::Ping(_) => socket.flush()?,
            Message::Close(_) => bail!("Waku daemon closed during handshake"),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_endpoint_accepts_addresses_and_secure_urls() {
        assert_eq!(
            daemon_url("127.0.0.1:4312").unwrap(),
            "ws://127.0.0.1:4312/v1"
        );
        assert_eq!(
            daemon_url("wss://waku.example.test/old?ignored=1").unwrap(),
            "wss://waku.example.test/v1"
        );
    }

    #[test]
    fn parses_expected_protocol_from_rejection_message() {
        assert_eq!(
            parse_expected_protocol_version("protocol 12 is unsupported; expected 11"),
            Some(11)
        );
        assert_eq!(
            parse_expected_protocol_version("authentication failed"),
            None
        );
    }

    #[test]
    fn subscribe_after_disconnect_returns_a_disconnected_channel() {
        let (outgoing, _outgoing_rx) = unbounded();
        let client = DaemonClient {
            inner: Arc::new(ClientInner {
                outgoing,
                pending: Mutex::new(HashMap::new()),
                sessions: Mutex::new(HashMap::new()),
                next_subscription_id: AtomicU64::new(1),
                pending_events: Mutex::new(HashMap::new()),
                projects_changed_subscribers: Mutex::new(Vec::new()),
                open_workspace_subscribers: Mutex::new(Vec::new()),
                pending_open_workspaces: Mutex::new(VecDeque::new()),
                last_sequences: Mutex::new(HashMap::new()),
                disconnected: AtomicBool::new(true),
                disconnect_reason: Mutex::new(None),
                daemon_version: "test".into(),
            }),
        };

        let events = client.subscribe(Uuid::new_v4(), Uuid::new_v4());

        assert!(matches!(
            events.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        ));
        assert!(client.inner.sessions.lock().is_empty());
    }

    #[test]
    fn shutdown_daemon_at_negotiates_older_protocol_and_rejects_wrong_token() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let older_protocol = PROTOCOL_VERSION.saturating_sub(1).max(1);
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let Ok(stream) = stream else { break };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut ws = tungstenite::accept(stream).unwrap();
                let Message::Text(text) = ws.read().unwrap() else {
                    panic!("expected text hello");
                };
                let ClientMessage::Hello {
                    protocol_version,
                    token,
                    ..
                } = serde_json::from_str(text.as_ref()).unwrap()
                else {
                    panic!("expected hello");
                };
                if protocol_version != older_protocol {
                    let _ = write_json(
                        &mut ws,
                        &ServerMessage::Rejected {
                            message: format!(
                                "protocol {protocol_version} is unsupported; expected {older_protocol}"
                            ),
                        },
                    );
                    continue;
                }
                if token != "right-token" {
                    let _ = write_json(
                        &mut ws,
                        &ServerMessage::Rejected {
                            message: "authentication failed".into(),
                        },
                    );
                    continue;
                }
                write_json(
                    &mut ws,
                    &ServerMessage::Hello {
                        protocol_version: older_protocol,
                        daemon_version: "0.1.49".into(),
                    },
                )
                .unwrap();
                if let Ok(Message::Text(text)) = ws.read()
                    && let Ok(ClientMessage::Shutdown) = serde_json::from_str(text.as_ref())
                {
                    let _ = write_json(&mut ws, &ServerMessage::ShuttingDown);
                    let _ = shutdown_tx.send(());
                    break;
                }
            }
        });

        let wrong = shutdown_daemon_at(&addr, "wrong-token");
        assert_eq!(
            wrong,
            ShutdownProbeOutcome::Rejected("authentication failed".into())
        );

        let ok = shutdown_daemon_at(&addr, "right-token");
        assert_eq!(ok, ShutdownProbeOutcome::ShuttingDown);
        shutdown_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("old-protocol daemon should receive shutdown");
        server.join().unwrap();
    }

    #[test]
    fn connect_with_identity_and_open_workspace_buffering_work() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (identity_tx, identity_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut ws = tungstenite::accept(stream).unwrap();
            let Message::Text(text) = ws.read().unwrap() else {
                panic!("expected text hello");
            };
            let ClientMessage::Hello {
                client_kind,
                client_pid,
                ..
            } = serde_json::from_str(text.as_ref()).unwrap()
            else {
                panic!("expected hello");
            };
            identity_tx.send((client_kind, client_pid)).unwrap();
            write_json(
                &mut ws,
                &ServerMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    daemon_version: "test".into(),
                },
            )
            .unwrap();
            // Push immediately after Hello, before the caller subscribes.
            write_json(
                &mut ws,
                &ServerMessage::OpenWorkspace {
                    path: Some("/early".into()),
                    host: None,
                },
            )
            .unwrap();
            while let Ok(msg) = ws.read() {
                if matches!(msg, Message::Close(_)) {
                    break;
                }
            }
        });

        let client = DaemonClient::connect_with_identity(
            &addr,
            "tok".into(),
            Vec::new(),
            ClientKind::Desktop,
            Some(7777),
        )
        .unwrap();
        assert_eq!(
            identity_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            (ClientKind::Desktop, Some(7777))
        );
        // Give the client reader thread a moment to receive the early push.
        std::thread::sleep(Duration::from_millis(50));
        let rx = client.subscribe_open_workspace();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            OpenWorkspaceRequest {
                path: Some("/early".into()),
                host: None,
            }
        );
        client.disconnect();
        server.join().unwrap();
    }

    #[test]
    fn request_open_workspace_reports_unavailable_for_missing_or_dead_state() {
        let dir = std::env::temp_dir().join(format!("waku-cli-open-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.json");
        let err = request_open_workspace(&missing, None, None).unwrap_err();
        assert!(err.downcast_ref::<DaemonUnavailableError>().is_some());

        let dead_state = dir.join("dead.json");
        std::fs::write(
            &dead_state,
            serde_json::to_string(&waku_protocol::bridge::BridgeState {
                address: "127.0.0.1:1".into(),
                token: "tok".into(),
                pid: 0,
                protocol_version: PROTOCOL_VERSION,
                fingerprint: "fp".into(),
                allowed_origins: None,
            })
            .unwrap(),
        )
        .unwrap();
        let err = request_open_workspace(&dead_state, None, None).unwrap_err();
        assert!(err.downcast_ref::<DaemonUnavailableError>().is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_io_pending_is_retryable() {
        let error = io::Error::from_raw_os_error(997);
        assert!(retryable_io(&error));
        assert!(is_windows_io_pending(&error));

        let non_retryable = io::Error::from_raw_os_error(10054);
        assert!(!retryable_io(&non_retryable));
        assert!(!is_windows_io_pending(&non_retryable));
    }

    #[test]
    fn client_shutdown_drains_replayed_events_before_closing_socket() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut ws = tungstenite::accept(stream).unwrap();
            let Message::Text(_) = ws.read().unwrap() else {
                panic!("expected text hello");
            };
            write_json(
                &mut ws,
                &ServerMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    daemon_version: "test".into(),
                },
            )
            .unwrap();
            let large_event = SequencedEvent {
                session_id: Uuid::new_v4(),
                runtime_id: Uuid::new_v4(),
                epoch: Uuid::new_v4(),
                sequence: 1,
                event: waku_protocol::WireEvent::new(
                    "textDelta",
                    serde_json::Value::String("x".repeat(2048)),
                ),
            };
            for seq in 1..=200_u64 {
                let mut event = large_event.clone();
                event.sequence = seq;
                write_json(&mut ws, &ServerMessage::Event(event)).unwrap();
            }
            while let Ok(msg) = ws.read() {
                if let Message::Text(text) = msg
                    && let Ok(ClientMessage::Shutdown) = serde_json::from_str(text.as_ref())
                {
                    let _ = write_json(&mut ws, &ServerMessage::ShuttingDown);
                    let _ = ws.flush();
                    let _ = shutdown_tx.send(());
                    break;
                }
            }
        });

        let client = DaemonClient::connect(&addr, "tok".into()).unwrap();
        client.shutdown();
        drop(client);
        shutdown_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("server should receive Shutdown cleanly without TCP RST");
        server.join().unwrap();
    }

    #[test]
    fn shutdown_and_wait_blocks_for_ack_and_ignores_event_payload_keywords() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut ws = tungstenite::accept(stream).unwrap();
            let _ = ws.read().unwrap();
            write_json(
                &mut ws,
                &ServerMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    daemon_version: "test".into(),
                },
            )
            .unwrap();
            while let Ok(msg) = ws.read() {
                if let Message::Text(text) = msg
                    && let Ok(ClientMessage::Shutdown) = serde_json::from_str(text.as_ref())
                {
                    let decoy = SequencedEvent {
                        session_id: Uuid::new_v4(),
                        runtime_id: Uuid::new_v4(),
                        epoch: Uuid::new_v4(),
                        sequence: 1,
                        event: waku_protocol::WireEvent::new(
                            "textDelta",
                            serde_json::Value::String(
                                "literal \"shuttingDown\" and \"rejected\" inside event".into(),
                            ),
                        ),
                    };
                    write_json(&mut ws, &ServerMessage::Event(decoy)).unwrap();
                    std::thread::sleep(Duration::from_millis(120));
                    write_json(&mut ws, &ServerMessage::ShuttingDown).unwrap();
                    let _ = ws.flush();
                    break;
                }
            }
        });

        let client = DaemonClient::connect(&addr, "tok".into()).unwrap();
        let started = Instant::now();
        client.shutdown_and_wait(Duration::from_secs(5));
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "shutdown_and_wait returned before daemon acknowledged shutdown (elapsed={:?})",
            started.elapsed()
        );
        server.join().unwrap();
    }

    #[test]
    fn request_with_timeout_returns_promptly_when_daemon_stalls() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut ws = tungstenite::accept(stream).unwrap();
            let _ = ws.read().unwrap();
            write_json(
                &mut ws,
                &ServerMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    daemon_version: "test".into(),
                },
            )
            .unwrap();
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
        });

        let client = DaemonClient::connect(&addr, "tok".into()).unwrap();
        let started = Instant::now();
        let result = client.request_with_timeout(
            Uuid::nil(),
            Uuid::nil(),
            Command::ListTerminals,
            Duration::from_millis(120),
        );
        assert!(result.is_err());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "short timeout probe stalled for {:?}",
            started.elapsed()
        );
        client.disconnect();
        let _ = done_tx.send(());
        server.join().unwrap();
    }

    enum MockDaemonCommand {
        Send(ServerMessage),
        Close,
    }

    fn spawn_mock_daemon() -> (
        String,
        Sender<MockDaemonCommand>,
        std::thread::JoinHandle<()>,
    ) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (cmd_tx, cmd_rx) = unbounded::<MockDaemonCommand>();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_millis(10)));
            let mut ws = tungstenite::accept(stream).unwrap();
            loop {
                match ws.read() {
                    Ok(Message::Text(_)) => break,
                    Err(tungstenite::Error::Io(ref e)) if retryable_io(e) => continue,
                    other => panic!("unexpected handshake read: {other:?}"),
                }
            }
            write_json(
                &mut ws,
                &ServerMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    daemon_version: "test".into(),
                },
            )
            .unwrap();
            let _ = ws.flush();

            loop {
                let mut closed = false;
                loop {
                    match cmd_rx.try_recv() {
                        Ok(MockDaemonCommand::Send(msg)) => {
                            if write_json(&mut ws, &msg).is_err() {
                                closed = true;
                                break;
                            }
                        }
                        Ok(MockDaemonCommand::Close)
                        | Err(crossbeam_channel::TryRecvError::Disconnected) => {
                            let _ = ws.close(None);
                            closed = true;
                            break;
                        }
                        Err(crossbeam_channel::TryRecvError::Empty) => break,
                    }
                }
                let _ = ws.flush();
                if closed {
                    break;
                }
                match ws.read() {
                    Ok(Message::Close(_))
                    | Err(
                        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed,
                    ) => break,
                    Err(tungstenite::Error::Io(ref e)) if retryable_io(e) => {
                        if is_windows_io_pending(e) {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                    }
                    Ok(Message::Ping(_)) => {
                        let _ = ws.flush();
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        });
        (addr, cmd_tx, handle)
    }

    fn make_event(
        session_id: Uuid,
        runtime_id: Uuid,
        epoch: Uuid,
        sequence: u64,
        kind: &str,
    ) -> SequencedEvent {
        SequencedEvent {
            session_id,
            runtime_id,
            epoch,
            sequence,
            event: waku_protocol::WireEvent::new(kind, serde_json::json!({ "seq": sequence })),
        }
    }

    #[test]
    fn event_subscription_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<EventSubscription>();
        assert_send_sync::<SubscriptionId>();
        assert_send_sync::<SubscriptionEvent>();
    }

    #[test]
    fn multicast_subscribers_all_receive_events_for_same_session_and_runtime() {
        let (addr, cmd_tx, server) = spawn_mock_daemon();
        let client = DaemonClient::connect(&addr, "tok".into()).unwrap();

        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let other_session = Uuid::new_v4();
        let other_runtime = Uuid::new_v4();
        let epoch = Uuid::new_v4();

        let legacy_rx = client.subscribe(session_id, runtime_id);
        let sub_a = client.subscribe_multicast(session_id, runtime_id);
        let sub_b = client.subscribe_bounded(session_id, runtime_id, 16);
        let other_sub = client.subscribe_multicast(other_session, other_runtime);

        assert_ne!(sub_a.id(), sub_b.id());
        assert_eq!(sub_a.session_id(), session_id);
        assert_eq!(sub_a.runtime_id(), runtime_id);
        assert_eq!(client.subscriber_count(session_id, runtime_id), 3);
        assert_eq!(client.subscriber_count(other_session, other_runtime), 1);

        for seq in 1..=5_u64 {
            let kind = if seq % 2 == 0 {
                "terminalOutput"
            } else {
                "textDelta"
            };
            cmd_tx
                .send(MockDaemonCommand::Send(ServerMessage::Event(make_event(
                    session_id, runtime_id, epoch, seq, kind,
                ))))
                .unwrap();
        }
        cmd_tx
            .send(MockDaemonCommand::Send(ServerMessage::Event(make_event(
                other_session,
                other_runtime,
                epoch,
                1,
                "terminalOutput",
            ))))
            .unwrap();

        for expected_seq in 1..=5_u64 {
            let legacy_ev = legacy_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(legacy_ev.sequence, expected_seq);

            match sub_a.recv_timeout(Duration::from_secs(2)).unwrap() {
                SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, expected_seq),
                other => panic!("unexpected event on sub_a: {other:?}"),
            }
            match sub_b.recv_timeout(Duration::from_secs(2)).unwrap() {
                SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, expected_seq),
                other => panic!("unexpected event on sub_b: {other:?}"),
            }
        }

        match other_sub.recv_timeout(Duration::from_secs(2)).unwrap() {
            SubscriptionEvent::Event(ev) => {
                assert_eq!(ev.session_id, other_session);
                assert_eq!(ev.sequence, 1);
            }
            other => panic!("unexpected event on other_sub: {other:?}"),
        }
        assert!(matches!(
            other_sub.try_recv(),
            Err(crossbeam_channel::TryRecvError::Empty)
        ));

        client.disconnect();
        let _ = cmd_tx.send(MockDaemonCommand::Close);
        server.join().unwrap();
    }

    #[test]
    fn drop_and_legacy_unsubscribe_do_not_disrupt_other_subscribers() {
        let (addr, cmd_tx, server) = spawn_mock_daemon();
        let client = DaemonClient::connect(&addr, "tok".into()).unwrap();

        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let epoch = Uuid::new_v4();

        let legacy_rx = client.subscribe(session_id, runtime_id);
        let sub_a = client.subscribe_multicast(session_id, runtime_id);
        let sub_b = client.subscribe_multicast(session_id, runtime_id);
        assert_eq!(client.subscriber_count(session_id, runtime_id), 3);

        // Dropping sub_a removes only sub_a.
        drop(sub_a);
        assert_eq!(client.subscriber_count(session_id, runtime_id), 2);

        cmd_tx
            .send(MockDaemonCommand::Send(ServerMessage::Event(make_event(
                session_id,
                runtime_id,
                epoch,
                1,
                "terminalOutput",
            ))))
            .unwrap();
        assert_eq!(
            legacy_rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .sequence,
            1
        );
        match sub_b.recv_timeout(Duration::from_secs(2)).unwrap() {
            SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, 1),
            other => panic!("unexpected event on sub_b: {other:?}"),
        }

        // Legacy unsubscribe removes only legacy subscribers, never sub_b.
        client.unsubscribe(session_id, runtime_id);
        assert_eq!(client.subscriber_count(session_id, runtime_id), 1);
        assert!(matches!(
            legacy_rx.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        ));

        cmd_tx
            .send(MockDaemonCommand::Send(ServerMessage::Event(make_event(
                session_id,
                runtime_id,
                epoch,
                2,
                "terminalOutput",
            ))))
            .unwrap();
        match sub_b.recv_timeout(Duration::from_secs(2)).unwrap() {
            SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, 2),
            other => panic!("unexpected event on sub_b: {other:?}"),
        }

        // Explicit unsubscribe / drop removes the final subscriber and cleans up the key.
        sub_b.unsubscribe();
        assert_eq!(client.subscriber_count(session_id, runtime_id), 0);

        client.disconnect();
        let _ = cmd_tx.send(MockDaemonCommand::Close);
        server.join().unwrap();
    }

    #[test]
    fn slow_bounded_subscriber_does_not_block_reader_or_healthy_subscribers() {
        let (addr, cmd_tx, server) = spawn_mock_daemon();
        let client = DaemonClient::connect(&addr, "tok".into()).unwrap();

        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let epoch = Uuid::new_v4();

        let healthy_legacy = client.subscribe(session_id, runtime_id);
        let healthy_multicast = client.subscribe_bounded(session_id, runtime_id, 256);
        let slow = client.subscribe_bounded(session_id, runtime_id, 2);

        // Blast 100 events without reading anything from `slow`.
        for seq in 1..=100_u64 {
            cmd_tx
                .send(MockDaemonCommand::Send(ServerMessage::Event(make_event(
                    session_id,
                    runtime_id,
                    epoch,
                    seq,
                    "terminalOutput",
                ))))
                .unwrap();
        }

        // Both healthy subscribers must receive all 100 events promptly without drops.
        for expected_seq in 1..=100_u64 {
            let ev = healthy_legacy
                .recv_timeout(Duration::from_secs(2))
                .expect("healthy legacy subscriber should not stall");
            assert_eq!(ev.sequence, expected_seq);

            match healthy_multicast
                .recv_timeout(Duration::from_secs(2))
                .expect("healthy multicast subscriber should not stall")
            {
                SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, expected_seq),
                other => panic!("healthy multicast subscriber should not lag: {other:?}"),
            }
        }
        assert_eq!(healthy_multicast.dropped_events(), 0);
        assert!(!healthy_multicast.is_lagged());

        // `slow` should have queued 2 events, dropped 98, and placed an in-band Lagged marker.
        assert!(slow.is_lagged());
        assert_eq!(slow.dropped_events(), 98);

        match slow.recv_timeout(Duration::from_secs(2)).unwrap() {
            SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, 1),
            other => panic!("expected event 1, got {other:?}"),
        }
        match slow.recv_timeout(Duration::from_secs(2)).unwrap() {
            SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, 2),
            other => panic!("expected event 2, got {other:?}"),
        }
        let first_lag = match slow.recv_timeout(Duration::from_secs(2)).unwrap() {
            SubscriptionEvent::Lagged { dropped } => dropped,
            other => panic!("expected initial Lagged marker, got {other:?}"),
        };
        assert_eq!(first_lag, 1);

        // Once drained, `slow` recovers cleanly on the next event and reports remaining drops.
        cmd_tx
            .send(MockDaemonCommand::Send(ServerMessage::Event(make_event(
                session_id,
                runtime_id,
                epoch,
                101,
                "terminalOutput",
            ))))
            .unwrap();
        let remaining_lag = match slow.recv_timeout(Duration::from_secs(2)).unwrap() {
            SubscriptionEvent::Lagged { dropped } => dropped,
            other => panic!("expected remaining Lagged marker, got {other:?}"),
        };
        assert_eq!(first_lag + remaining_lag, 98);
        match slow.recv_timeout(Duration::from_secs(2)).unwrap() {
            SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, 101),
            other => panic!("expected event 101 after recovery, got {other:?}"),
        }

        client.disconnect();
        let _ = cmd_tx.send(MockDaemonCommand::Close);
        server.join().unwrap();
    }

    #[test]
    fn pre_subscription_pending_events_replay_to_first_subscriber_only() {
        let (addr, cmd_tx, server) = spawn_mock_daemon();
        let client = DaemonClient::connect(&addr, "tok".into()).unwrap();

        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let epoch = Uuid::new_v4();

        // Send 3 non-terminal events + 1 terminalOutput before any subscriber registers.
        for seq in 1..=3_u64 {
            cmd_tx
                .send(MockDaemonCommand::Send(ServerMessage::Event(make_event(
                    session_id,
                    runtime_id,
                    epoch,
                    seq,
                    "textDelta",
                ))))
                .unwrap();
        }
        cmd_tx
            .send(MockDaemonCommand::Send(ServerMessage::Event(make_event(
                session_id,
                runtime_id,
                epoch,
                4,
                "terminalOutput",
            ))))
            .unwrap();

        // Wait until the reader thread has processed sequence 4.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if client.last_sequences().iter().any(|c| {
                c.session_id == session_id && c.runtime_id == runtime_id && c.sequence >= 4
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let first = client.subscribe_multicast(session_id, runtime_id);
        for expected_seq in 1..=3_u64 {
            match first.recv_timeout(Duration::from_secs(2)).unwrap() {
                SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, expected_seq),
                other => panic!("expected replayed event {expected_seq}, got {other:?}"),
            }
        }
        assert!(matches!(
            first.try_recv(),
            Err(crossbeam_channel::TryRecvError::Empty)
        ));

        // A second subscriber joining afterwards should not receive already-drained pending events.
        let second = client.subscribe_multicast(session_id, runtime_id);
        assert!(matches!(
            second.try_recv(),
            Err(crossbeam_channel::TryRecvError::Empty)
        ));

        // Subsequent live events are delivered to both subscribers.
        cmd_tx
            .send(MockDaemonCommand::Send(ServerMessage::Event(make_event(
                session_id,
                runtime_id,
                epoch,
                5,
                "terminalOutput",
            ))))
            .unwrap();
        for sub in [&first, &second] {
            match sub.recv_timeout(Duration::from_secs(2)).unwrap() {
                SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, 5),
                other => panic!("expected live event 5, got {other:?}"),
            }
        }

        client.disconnect();
        let _ = cmd_tx.send(MockDaemonCommand::Close);
        server.join().unwrap();
    }

    #[test]
    fn disconnect_cleans_up_and_notifies_all_subscribers() {
        let (addr, cmd_tx, server) = spawn_mock_daemon();
        let client = DaemonClient::connect(&addr, "tok".into()).unwrap();

        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();

        let legacy = client.subscribe(session_id, runtime_id);
        let sub_a = client.subscribe_multicast(session_id, runtime_id);
        let sub_b = client.subscribe_bounded(session_id, runtime_id, 4);
        assert_eq!(client.subscriber_count(session_id, runtime_id), 3);

        // Close the server side to trigger disconnect cleanup.
        cmd_tx.send(MockDaemonCommand::Close).unwrap();

        assert!(matches!(
            legacy.recv_timeout(Duration::from_secs(2)),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected)
        ));
        assert!(matches!(
            sub_a.recv_timeout(Duration::from_secs(2)),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected)
        ));
        assert!(matches!(
            sub_b.recv_timeout(Duration::from_secs(2)),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected)
        ));
        assert!(client.is_disconnected());
        assert_eq!(client.subscriber_count(session_id, runtime_id), 0);

        // Subscribing after disconnect returns an immediately disconnected handle.
        let late = client.subscribe_multicast(session_id, runtime_id);
        assert!(matches!(
            late.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        ));
        assert_eq!(client.subscriber_count(session_id, runtime_id), 0);

        server.join().unwrap();
    }

    #[test]
    fn bounded_subscription_capacity_one_clamping_and_lag_accounting() {
        let (outgoing, _outgoing_rx) = unbounded();
        let client = DaemonClient {
            inner: Arc::new(ClientInner {
                outgoing,
                pending: Mutex::new(HashMap::new()),
                sessions: Mutex::new(HashMap::new()),
                next_subscription_id: AtomicU64::new(1),
                pending_events: Mutex::new(HashMap::new()),
                projects_changed_subscribers: Mutex::new(Vec::new()),
                open_workspace_subscribers: Mutex::new(Vec::new()),
                pending_open_workspaces: Mutex::new(VecDeque::new()),
                last_sequences: Mutex::new(HashMap::new()),
                disconnected: AtomicBool::new(false),
                disconnect_reason: Mutex::new(None),
                daemon_version: "test".into(),
            }),
        };

        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let epoch = Uuid::new_v4();

        // capacity 0 clamps to 1.
        let sub = client.subscribe_bounded(session_id, runtime_id, 0);
        {
            let mut sessions = client.inner.sessions.lock();
            let subs = sessions.get_mut(&(session_id, runtime_id)).unwrap();
            for seq in 1..=5_u64 {
                deliver_to_subscribers(
                    subs,
                    make_event(session_id, runtime_id, epoch, seq, "terminalOutput"),
                )
                .unwrap();
            }
        }

        assert_eq!(sub.dropped_events(), 4);
        match sub.try_recv().unwrap() {
            SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, 1),
            other => panic!("expected event 1, got {other:?}"),
        }
        let lag1 = match sub.try_recv().unwrap() {
            SubscriptionEvent::Lagged { dropped } => dropped,
            other => panic!("expected Lagged, got {other:?}"),
        };
        assert_eq!(lag1, 1);
        assert!(matches!(
            sub.try_recv(),
            Err(crossbeam_channel::TryRecvError::Empty)
        ));

        // Next delivery flushes remaining 3 drops, delivers seq 6, and handles immediate seq 7 drop.
        {
            let mut sessions = client.inner.sessions.lock();
            let subs = sessions.get_mut(&(session_id, runtime_id)).unwrap();
            deliver_to_subscribers(
                subs,
                make_event(session_id, runtime_id, epoch, 6, "terminalOutput"),
            )
            .unwrap();
            deliver_to_subscribers(
                subs,
                make_event(session_id, runtime_id, epoch, 7, "terminalOutput"),
            )
            .unwrap();
        }

        assert_eq!(sub.dropped_events(), 5);
        let lag2 = match sub.try_recv().unwrap() {
            SubscriptionEvent::Lagged { dropped } => dropped,
            other => panic!("expected Lagged(3), got {other:?}"),
        };
        assert_eq!(lag2, 3);
        match sub.try_recv().unwrap() {
            SubscriptionEvent::Event(ev) => assert_eq!(ev.sequence, 6),
            other => panic!("expected event 6, got {other:?}"),
        }
        let lag3 = match sub.try_recv().unwrap() {
            SubscriptionEvent::Lagged { dropped } => dropped,
            other => panic!("expected Lagged(1) after event 6, got {other:?}"),
        };
        assert_eq!(lag3, 1);
        assert_eq!(lag1 + lag2 + lag3, sub.dropped_events());
    }
}
