use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use parking_lot::Mutex;
use subtle::ConstantTimeEq as _;
use tungstenite::handshake::server::{
    ErrorResponse, Request as HandshakeRequest, Response as HandshakeResponse,
};
use tungstenite::http::{StatusCode, header::ORIGIN};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket, accept_hdr_with_config};
use uuid::Uuid;

use crate::protocol::MAX_WIRE_MESSAGE_BYTES;
use crate::protocol::{
    ClientKind, ClientMessage, Command, PROTOCOL_VERSION, ReplayCursor, Request, ResponseOutcome,
    ResponsePayload, RpcError, SequencedEvent, ServerMessage, WireEvent,
};

const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const SOCKET_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// A socket write that makes no progress for this long means the client is
/// not reading. Keeping the connection would let its event queue grow without
/// bound, so it is dropped; clients reconnect and resume from their cursors.
const SOCKET_WRITE_STALL_TIMEOUT: Duration = Duration::from_secs(5);
/// A client that sends nothing for this long is probed with a WebSocket
/// ping. Browser and native stacks answer control pings automatically, so
/// silence past `HEARTBEAT_DEAD_TIMEOUT` — not a TCP accept — is the only
/// reliable sign of a peer that vanished without a close frame (suspended
/// tab, dead network path) and would otherwise hold a connection permit,
/// and an idle-exit daemon, forever.
const HEARTBEAT_PING_INTERVAL: Duration = Duration::from_secs(20);
const HEARTBEAT_DEAD_TIMEOUT: Duration = Duration::from_secs(75);
const MAX_HANDSHAKE_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_CONNECTIONS: usize = 64;
const MAX_REPLAY_EVENTS_PER_SESSION: usize = 2048;
/// Per-subscriber cap on queued daemon messages. A subscriber that falls this
/// far behind live events is dropped instead of buffered for, so a stalled
/// client cannot make the daemon's heap grow at the stream rate forever.
/// (Max 8 replaying runtimes at `MAX_REPLAY_EVENTS_PER_SESSION` fits; an
/// overflow during replay or live emission closes the connection and the
/// client reconnects from its last replayed cursor.)
const MAX_QUEUED_MESSAGES_PER_SUBSCRIBER: usize = 16384;
const MAX_CACHED_RESPONSES: usize = 2048;
/// Responses are cached by request id so a client that missed a reply can
/// fetch it after reconnecting. Caching is bounded by bytes as well as count:
/// outcomes such as a hydrated session can be megabytes, and a count-only cap
/// would let a handful of them pin hundreds of megabytes in the daemon.
const MAX_CACHED_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const NATIVE_CLIENT_HEADER: &str = "x-waku-client";
const NATIVE_CLIENT_HEADER_VALUE: &str = "native";

#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    /// Browser WebSocket handshakes carry an Origin header. Most native clients
    /// do not; React Native does and identifies itself with `x-waku-client`.
    /// An empty set therefore still permits native clients only.
    pub allowed_origins: HashSet<String>,
    /// Only a daemon owned by the desktop process should accept the global
    /// shutdown control message. Service-managed daemons keep running when an
    /// authenticated client disconnects.
    pub allow_shutdown: bool,
    /// Exit after no client has been connected and the backend has had no
    /// live work for this long. Bridge-managed daemons on WSL or SSH hosts
    /// use it so an abandoned host does not keep a daemon forever.
    pub idle_exit: Option<Duration>,
    /// Maximum time an unattended daemon (`total_connections == 0`) stays up
    /// solely because a terminal shell has live child processes. `None`
    /// defaults to 2 hours (`max(idle_exit)`).
    pub unattended_terminal_cap: Option<Duration>,
    /// Optional daemon state file (`resident-daemon.json` or `daemon.json`)
    /// unlinked immediately before tearing down on exit if it still names this PID.
    pub state_file: Option<std::path::PathBuf>,
    /// Optional directory containing the `waku` CLI shim, prepended to `PATH`
    /// in daemon-owned PTYs for bridge-managed remote daemons.
    pub cli_bin_dir: Option<std::path::PathBuf>,
}

struct ConnectionPermit(Arc<AtomicUsize>);

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub trait Backend: Send + Sync + 'static {
    fn handle(&self, request: Request, events: EventSink) -> anyhow::Result<ResponsePayload>;

    fn shutdown(&self) {}

    /// Whether any daemon-owned terminal shell currently has live child
    /// processes. Idle shells at a prompt return `false`; busy terminals
    /// postpone `idle_exit` up to `ServerOptions::unattended_terminal_cap`.
    fn has_busy_terminals(&self) -> bool {
        false
    }

    /// Whether `session_id` still owns a live runtime matching `runtime_id`.
    ///
    /// After a failed `Start` or `OpenTerminal`, the hub consults this before
    /// restoring a displaced runtime so a failure after the backend already
    /// dropped the previous driver cannot leave the hub pointing at a dead
    /// runtime and its stale replay journal.
    fn is_runtime_live(&self, _session_id: Uuid, _runtime_id: Uuid) -> bool {
        true
    }
}

#[derive(Clone)]
pub struct EventSink {
    session_id: Uuid,
    runtime: ActiveRuntime,
    hub: Arc<Hub>,
    client_kind: ClientKind,
    source_subscriber_id: Option<u64>,
}

impl EventSink {
    fn with_source(mut self, subscriber_id: u64) -> Self {
        self.client_kind = self.hub.subscriber_client_kind(subscriber_id);
        self.source_subscriber_id = Some(subscriber_id);
        self
    }

    pub fn client_kind(&self) -> ClientKind {
        self.client_kind
    }

    pub(crate) fn subscribe_terminal(&self) {
        if let Some(id) = self.source_subscriber_id {
            self.hub.register_terminal_subscriber(self.session_id, id);
        }
    }

    pub(crate) fn mirrors_desktop(&self) -> bool {
        if self.client_kind != ClientKind::RemoteDesktop {
            return false;
        }
        let state = self.hub.state.lock();
        state
            .terminal_subscribers
            .get(&self.session_id)
            .is_some_and(|ids| {
                ids.iter().any(|id| {
                    state
                        .subscribers
                        .get(id)
                        .is_some_and(|peer| peer.client_kind == ClientKind::Desktop)
                })
            })
    }

    pub fn send(&self, event: WireEvent) -> anyhow::Result<()> {
        self.hub.emit(self.session_id, self.runtime, event, true);
        Ok(())
    }

    pub fn subscriber_count(&self) -> usize {
        self.hub.subscriber_count()
    }

    pub fn notify_projects_changed(&self) {
        self.hub.projects_changed(self.source_subscriber_id);
    }

    /// Broadcast a live-only event without retaining it in the replay journal.
    /// PTY output uses its own byte-bounded recovery buffer and snapshot
    /// protocol; duplicating it in the general event journal wastes memory.
    pub fn send_ephemeral(&self, event: WireEvent) -> anyhow::Result<()> {
        let terminal_ended = matches!(event.kind.as_str(), "terminalExited" | "terminalError");
        self.hub.emit(self.session_id, self.runtime, event, false);
        if terminal_ended {
            self.hub
                .terminal_runtime_ended(self.session_id, self.runtime);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn test_sink(session_id: Uuid, runtime_id: Uuid) -> Self {
        Arc::new(Hub::default()).event_sink(session_id, runtime_id)
    }
}

/// Remove the subscription even if the handshake write or a socket read fails.
struct ConnectionSubscription<'a> {
    hub: &'a Hub,
    id: u64,
}

impl Drop for ConnectionSubscription<'_> {
    fn drop(&mut self) {
        self.hub.unsubscribe(self.id);
    }
}

/// One connected client's delivery state.
struct Subscriber {
    messages: Sender<ServerMessage>,
    terminal_gaps: HashMap<Uuid, u64>,
    /// Signalled when the subscriber falls too far behind and is dropped from
    /// the hub. The connection polls it and closes, letting the client
    /// reconnect and resume from its last replayed cursor.
    kicked: Sender<()>,
    client_kind: ClientKind,
    client_pid: Option<u32>,
}

impl Subscriber {
    #[cfg(test)]
    fn new(messages: Sender<ServerMessage>) -> (Self, Receiver<()>) {
        Self::with_identity(messages, ClientKind::Other, None)
    }

    fn with_identity(
        messages: Sender<ServerMessage>,
        client_kind: ClientKind,
        client_pid: Option<u32>,
    ) -> (Self, Receiver<()>) {
        let (kicked, kicked_rx) = unbounded();
        (
            Self {
                messages,
                terminal_gaps: HashMap::new(),
                kicked,
                client_kind,
                client_pid,
            },
            kicked_rx,
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ActiveRuntime {
    runtime_id: Uuid,
    /// Distinguishes a respawn that reuses the client-facing runtime id from
    /// the terminal incarnation whose exit is being reported.
    incarnation: Uuid,
}

impl ActiveRuntime {
    fn new(runtime_id: Uuid) -> Self {
        Self {
            runtime_id,
            incarnation: Uuid::new_v4(),
        }
    }
}

#[derive(Default)]
struct HubState {
    next_subscriber_id: u64,
    projects_revision: u64,
    subscribers: HashMap<u64, Subscriber>,
    active_runtimes: HashMap<Uuid, ActiveRuntime>,
    next_sequences: HashMap<(Uuid, Uuid), u64>,
    journal: HashMap<(Uuid, Uuid), VecDeque<SequencedEvent>>,
    responses: VecDeque<(Uuid, ResponseOutcome, usize)>,
    cached_response_bytes: usize,
    managed_terminals: HashSet<Uuid>,
    terminal_subscribers: HashMap<Uuid, HashSet<u64>>,
}

struct Hub {
    epoch: Uuid,
    state: Mutex<HubState>,
    /// Set by the dispatcher so a terminal's exit event can wake its actor.
    /// Weak ownership keeps the Hub independent of the dispatcher lifetime.
    runtime_mailboxes: Mutex<Weak<Mutex<HashMap<Uuid, RuntimeMailbox>>>>,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            epoch: Uuid::new_v4(),
            state: Mutex::new(HubState::default()),
            runtime_mailboxes: Mutex::new(Weak::new()),
        }
    }
}

struct DispatchedRequest {
    request: Request,
    outgoing: Sender<ServerMessage>,
    source_subscriber_id: u64,
}

struct RuntimeMailbox {
    id: Uuid,
    sender: Sender<RuntimeMailboxMessage>,
}

enum RuntimeMailboxMessage {
    Request(DispatchedRequest),
    RuntimeEnded(ActiveRuntime),
}

struct RequestDispatcher {
    backend: Arc<dyn Backend>,
    hub: Arc<Hub>,
    /// A save replaces the entire project list. Preserve wire order even for
    /// fire-and-forget saves followed immediately by another edit or load.
    catalog_requests: Sender<DispatchedRequest>,
    /// One mailbox per terminal preserves lifecycle order across clients
    /// without serializing unrelated terminals or workspace requests.
    runtime_mailboxes: Arc<Mutex<HashMap<Uuid, RuntimeMailbox>>>,
}

struct DisplacedRuntime {
    runtime: ActiveRuntime,
    sequences: Vec<((Uuid, Uuid), u64)>,
    journal: Vec<((Uuid, Uuid), VecDeque<SequencedEvent>)>,
}

enum StartArm {
    AlreadyActive,
    Fresh,
    Displaced(DisplacedRuntime),
}

fn clear_session_replay(state: &mut HubState, session_id: Uuid) {
    state
        .next_sequences
        .retain(|(candidate, _), _| *candidate != session_id);
    state
        .journal
        .retain(|(candidate, _), _| *candidate != session_id);
}

impl Hub {
    fn event_sink(self: &Arc<Self>, session_id: Uuid, runtime_id: Uuid) -> EventSink {
        let runtime = self
            .state
            .lock()
            .active_runtimes
            .get(&session_id)
            .copied()
            .filter(|active| active.runtime_id == runtime_id)
            .unwrap_or_else(|| ActiveRuntime::new(runtime_id));
        EventSink {
            session_id,
            runtime,
            hub: self.clone(),
            client_kind: ClientKind::Other,
            source_subscriber_id: None,
        }
    }

    fn subscriber_client_kind(&self, subscriber_id: u64) -> ClientKind {
        self.state
            .lock()
            .subscribers
            .get(&subscriber_id)
            .map(|subscriber| subscriber.client_kind)
            .unwrap_or(ClientKind::Other)
    }

    fn begin_runtime(&self, session_id: Uuid, runtime_id: Uuid) -> ActiveRuntime {
        let mut state = self.state.lock();
        if let Some(active) = state.active_runtimes.get(&session_id)
            && active.runtime_id == runtime_id
        {
            return *active;
        }
        let active = ActiveRuntime::new(runtime_id);
        state.active_runtimes.insert(session_id, active);
        clear_session_replay(&mut state, session_id);
        active
    }

    fn end_runtime(&self, session_id: Uuid, runtime_id: Option<Uuid>) {
        let mut state = self.state.lock();
        let matches_active = runtime_id.is_none_or(|runtime_id| {
            state
                .active_runtimes
                .get(&session_id)
                .is_some_and(|active| active.runtime_id == runtime_id)
        });
        if !matches_active {
            return;
        }
        state.active_runtimes.remove(&session_id);
        clear_session_replay(&mut state, session_id);
    }

    fn wake_runtime_ended(&self, session_id: Uuid, runtime: ActiveRuntime) {
        // The mailbox registry lock is also held while dispatching requests.
        // An unbounded control message wakes a worker blocked in `recv`; its
        // normal empty-queue retirement path then atomically drains queued
        // requests or unregisters this exact mailbox.
        let Some(registry) = self.runtime_mailboxes.lock().upgrade() else {
            return;
        };
        let sender = registry
            .lock()
            .get(&session_id)
            .map(|mailbox| mailbox.sender.clone());
        if let Some(sender) = sender {
            let _ = sender.send(RuntimeMailboxMessage::RuntimeEnded(runtime));
        }
    }

    fn terminal_runtime_ended(&self, session_id: Uuid, runtime: ActiveRuntime) {
        {
            let mut state = self.state.lock();
            if state.active_runtimes.get(&session_id) != Some(&runtime) {
                return;
            }
            state.active_runtimes.remove(&session_id);
            clear_session_replay(&mut state, session_id);
        }
        self.wake_runtime_ended(session_id, runtime);
    }

    fn register_terminal_subscriber(&self, session_id: Uuid, subscriber_id: u64) {
        let mut state = self.state.lock();
        state.managed_terminals.insert(session_id);
        state
            .terminal_subscribers
            .entry(session_id)
            .or_default()
            .insert(subscriber_id);
    }

    fn clear_terminal_subscribers(&self, session_id: Uuid) {
        let mut state = self.state.lock();
        state.terminal_subscribers.remove(&session_id);
    }

    /// Arms `runtime_id` before a start so events emitted during `handle`
    /// are delivered. A different live runtime is displaced only until the
    /// caller restores it; a rejected create must not wipe that journal.
    fn arm_starting_runtime(&self, session_id: Uuid, runtime_id: Uuid) -> StartArm {
        let mut state = self.state.lock();
        if state
            .active_runtimes
            .get(&session_id)
            .is_some_and(|active| active.runtime_id == runtime_id)
        {
            return StartArm::AlreadyActive;
        }
        let displaced = state
            .active_runtimes
            .get(&session_id)
            .copied()
            .map(|runtime| DisplacedRuntime {
                runtime,
                sequences: state
                    .next_sequences
                    .iter()
                    .filter(|(key, _)| key.0 == session_id)
                    .map(|(key, sequence)| (*key, *sequence))
                    .collect(),
                journal: state
                    .journal
                    .iter()
                    .filter(|(key, _)| key.0 == session_id)
                    .map(|(key, events)| (*key, events.clone()))
                    .collect(),
            });
        state
            .active_runtimes
            .insert(session_id, ActiveRuntime::new(runtime_id));
        clear_session_replay(&mut state, session_id);
        match displaced {
            Some(displaced) => StartArm::Displaced(displaced),
            None => StartArm::Fresh,
        }
    }

    fn restore_displaced_runtime(&self, session_id: Uuid, displaced: DisplacedRuntime) {
        let mut state = self.state.lock();
        state.active_runtimes.insert(session_id, displaced.runtime);
        clear_session_replay(&mut state, session_id);
        for (key, sequence) in displaced.sequences {
            state.next_sequences.insert(key, sequence);
        }
        for (key, events) in displaced.journal {
            state.journal.insert(key, events);
        }
    }

    /// Re-arms a runtime a replaced mailbox rediscovered. A different live
    /// runtime is left alone: adopting the command's id would wipe its journal.
    fn rearm_if_idle(&self, session_id: Uuid, runtime_id: Uuid) -> Option<ActiveRuntime> {
        let mut state = self.state.lock();
        match state.active_runtimes.get(&session_id).copied() {
            Some(active) if active.runtime_id != runtime_id => None,
            Some(active) => Some(active),
            None => {
                let active = ActiveRuntime::new(runtime_id);
                state.active_runtimes.insert(session_id, active);
                clear_session_replay(&mut state, session_id);
                Some(active)
            }
        }
    }

    fn emit(
        &self,
        session_id: Uuid,
        runtime: ActiveRuntime,
        event: WireEvent,
        replayable: bool,
    ) -> Option<()> {
        let mut state = self.state.lock();
        if state.active_runtimes.get(&session_id) != Some(&runtime) {
            return None;
        }
        let runtime_id = runtime.runtime_id;
        let sequence = state
            .next_sequences
            .entry((session_id, runtime_id))
            .or_default();
        *sequence = sequence.saturating_add(1);
        let event = SequencedEvent {
            session_id,
            runtime_id,
            epoch: self.epoch,
            sequence: *sequence,
            event,
        };
        if replayable {
            let journal = state.journal.entry((session_id, runtime_id)).or_default();
            journal.push_back(event.clone());
            while journal.len() > MAX_REPLAY_EVENTS_PER_SESSION {
                journal.pop_front();
            }
        }
        Self::broadcast(&mut state, &ServerMessage::Event(event), None);
        Some(())
    }

    fn subscribe(&self, resume_from: &[ReplayCursor], subscriber: Subscriber) -> u64 {
        let mut state = self.state.lock();
        let id = state.next_subscriber_id;
        state.next_subscriber_id = state.next_subscriber_id.saturating_add(1);
        // The subscriber is registered before replay so an oversized journal
        // can only truncate the replay, never leave a live connection without
        // events. Replay runs under the hub lock so no live event can
        // interleave with the journal catch-up, and pushes into the bounded
        // queue are non-blocking. Dropping the oldest replayed events matches
        // the journal's own rollover semantics; clients reconcile any gap
        // from session state.
        let messages = subscriber.messages.clone();
        state.subscribers.insert(id, subscriber);
        for (&(session_id, runtime_id), events) in &state.journal {
            let sequence = resume_from
                .iter()
                .find(|cursor| {
                    cursor.session_id == session_id
                        && cursor.runtime_id == runtime_id
                        && cursor.epoch == self.epoch
                })
                .map(|cursor| cursor.sequence)
                .unwrap_or_default();
            for event in events.iter().filter(|event| event.sequence > sequence) {
                if messages.len() >= MAX_QUEUED_MESSAGES_PER_SUBSCRIBER
                    || messages
                        .try_send(ServerMessage::Event(event.clone()))
                        .is_err()
                {
                    return id;
                }
            }
        }
        id
    }

    fn unsubscribe(&self, subscriber_id: u64) {
        let mut state = self.state.lock();
        state.subscribers.remove(&subscriber_id);
        for subscribers in state.terminal_subscribers.values_mut() {
            subscribers.remove(&subscriber_id);
        }
    }

    fn resolve_terminal_gap(&self, subscriber_id: u64, message: &mut ServerMessage) {
        if let ServerMessage::Event(event) = message
            && event.event.kind == "terminalOutput"
            && event.event.payload["data"] == ""
            && let Some(subscriber) = self.state.lock().subscribers.get_mut(&subscriber_id)
            && let Some(offset) = subscriber.terminal_gaps.remove(&event.session_id)
        {
            event.event.payload["offset"] = offset.into();
        }
    }

    /// Sends `message` to every subscriber except `skip`, dropping any whose
    /// bounded queue is full. Buffering a stalled client at the daemon's
    /// event rate is how resident memory grew without bound; a dropped
    /// subscriber's connection observes the kick, closes, and reconnects with
    /// replay cursors, so no event stream is lost permanently.
    fn broadcast(state: &mut HubState, message: &ServerMessage, skip: Option<u64>) {
        let terminal_event_session = match message {
            ServerMessage::Event(SequencedEvent {
                session_id,
                event: WireEvent { kind, .. },
                ..
            }) if matches!(
                kind.as_str(),
                "terminalOutput" | "terminalExited" | "terminalError"
            ) =>
            {
                Some((*session_id, kind == "terminalOutput"))
            }
            _ => None,
        };
        let is_ephemeral_terminal_output = matches!(terminal_event_session, Some((_, true)));
        let scoped_terminal_subscribers = terminal_event_session.and_then(|(session_id, _)| {
            state
                .managed_terminals
                .contains(&session_id)
                .then(|| state.terminal_subscribers.get(&session_id))
        });
        let mut overwhelmed = Vec::new();
        for (&subscriber_id, subscriber) in &mut state.subscribers {
            if Some(subscriber_id) == skip {
                continue;
            }
            if let Some(allowed) = scoped_terminal_subscribers
                && subscriber.client_kind != ClientKind::Other
                && !allowed.is_some_and(|subscribers| subscribers.contains(&subscriber_id))
            {
                continue;
            }
            let marker;
            let mut message = message;
            if is_ephemeral_terminal_output
                && subscriber.messages.len() >= MAX_QUEUED_MESSAGES_PER_SUBSCRIBER / 2
                && let ServerMessage::Event(event) = message
                && let Some(offset) = event.event.payload["offset"].as_u64()
            {
                // A quiet prompt (or exit) might never send another chunk to
                // expose the gap. Reserve one queue slot and advance its offset
                // until the socket takes it, without retaining the payloads.
                if subscriber
                    .terminal_gaps
                    .insert(event.session_id, offset)
                    .is_some()
                {
                    continue;
                }
                marker = ServerMessage::Event(SequencedEvent {
                    event: WireEvent::new(
                        "terminalOutput",
                        serde_json::json!({"data": "", "offset": offset}),
                    ),
                    ..*event
                });
                message = &marker;
            }
            if subscriber.messages.len() >= MAX_QUEUED_MESSAGES_PER_SUBSCRIBER
                || subscriber.messages.try_send(message.clone()).is_err()
            {
                overwhelmed.push((subscriber_id, subscriber.kicked.clone()));
            }
        }
        for (subscriber_id, kicked) in overwhelmed {
            state.subscribers.remove(&subscriber_id);
            for subscribers in state.terminal_subscribers.values_mut() {
                subscribers.remove(&subscriber_id);
            }
            let _ = kicked.send(());
        }
    }

    fn subscriber_count(&self) -> usize {
        self.state.lock().subscribers.len()
    }

    fn projects_changed(&self, source_subscriber_id: Option<u64>) {
        let mut state = self.state.lock();
        state.projects_revision = state.projects_revision.saturating_add(1);
        let message = ServerMessage::ProjectsChanged {
            revision: state.projects_revision,
        };
        Self::broadcast(&mut state, &message, source_subscriber_id);
    }

    fn broadcast_open_workspace(
        &self,
        source_subscriber_id: u64,
        path: Option<String>,
        host: Option<String>,
    ) -> (bool, Option<u32>) {
        let mut state = self.state.lock();
        let target_kind = match state
            .subscribers
            .get(&source_subscriber_id)
            .map(|subscriber| subscriber.client_kind)
        {
            Some(ClientKind::RemoteCli) => ClientKind::RemoteDesktop,
            _ => ClientKind::Desktop,
        };
        let message = ServerMessage::OpenWorkspace { path, host };
        let mut desktop_ids: Vec<u64> = state
            .subscribers
            .iter()
            .filter_map(|(&id, subscriber)| (subscriber.client_kind == target_kind).then_some(id))
            .collect();
        // Prefer the most recently connected desktop's PID deterministically.
        desktop_ids.sort_unstable_by(|a, b| b.cmp(a));
        let mut delivered = false;
        let mut desktop_pid = None;
        let mut overwhelmed = Vec::new();
        for subscriber_id in desktop_ids {
            let Some(subscriber) = state.subscribers.get(&subscriber_id) else {
                continue;
            };
            if subscriber.messages.len() >= MAX_QUEUED_MESSAGES_PER_SUBSCRIBER
                || subscriber.messages.try_send(message.clone()).is_err()
            {
                overwhelmed.push((subscriber_id, subscriber.kicked.clone()));
            } else {
                delivered = true;
                if desktop_pid.is_none() && target_kind == ClientKind::Desktop {
                    desktop_pid = subscriber.client_pid;
                }
                break;
            }
        }
        for (subscriber_id, kicked) in overwhelmed {
            state.subscribers.remove(&subscriber_id);
            for subscribers in state.terminal_subscribers.values_mut() {
                subscribers.remove(&subscriber_id);
            }
            let _ = kicked.send(());
        }
        (delivered, desktop_pid)
    }

    fn cached_response(&self, request_id: Uuid) -> Option<ResponseOutcome> {
        self.state
            .lock()
            .responses
            .iter()
            .rev()
            .find_map(|(cached_id, outcome, _)| (*cached_id == request_id).then(|| outcome.clone()))
    }

    fn cache_response(&self, request_id: Uuid, outcome: ResponseOutcome) {
        // File bytes are bulk data that clients read once; caching a copy per
        // request would duplicate every open file in daemon memory, and the
        // request is cheap to re-run if it is ever retried.
        if matches!(
            &outcome,
            ResponseOutcome::Ok {
                payload: ResponsePayload::TerminalOutput { .. }
            }
        ) {
            return;
        }
        // Outcomes carry serde payloads whose in-memory size tracks their
        // serialized form closely enough for a cache budget.
        let bytes = serde_json::to_string(&outcome)
            .map(|serialized| serialized.len())
            .unwrap_or(0);
        let mut state = self.state.lock();
        state.cached_response_bytes = state.cached_response_bytes.saturating_add(bytes);
        state.responses.push_back((request_id, outcome, bytes));
        while state.responses.len() > MAX_CACHED_RESPONSES
            || state.cached_response_bytes > MAX_CACHED_RESPONSE_BYTES
        {
            if let Some((_, _, evicted_bytes)) = state.responses.pop_front() {
                state.cached_response_bytes =
                    state.cached_response_bytes.saturating_sub(evicted_bytes);
            }
        }
    }
}

impl RequestDispatcher {
    fn new(backend: Arc<dyn Backend>, hub: Arc<Hub>) -> io::Result<Self> {
        let (catalog_requests, requests) = unbounded::<DispatchedRequest>();
        let catalog_backend = backend.clone();
        let catalog_hub = hub.clone();
        std::thread::Builder::new()
            .name("narel-project-catalog".into())
            .spawn(move || {
                for request in requests {
                    handle_request(
                        request.request,
                        request.outgoing,
                        request.source_subscriber_id,
                        catalog_backend.clone(),
                        catalog_hub.clone(),
                    );
                }
            })?;
        let runtime_mailboxes = Arc::new(Mutex::new(HashMap::new()));
        *hub.runtime_mailboxes.lock() = Arc::downgrade(&runtime_mailboxes);
        Ok(Self {
            backend,
            hub,
            catalog_requests,
            runtime_mailboxes,
        })
    }

    fn dispatch(
        &self,
        request: Request,
        outgoing: Sender<ServerMessage>,
        source_subscriber_id: u64,
    ) {
        if matches!(
            request.command,
            Command::LoadProjects | Command::SaveProjects { .. }
        ) {
            if let Err(error) = self.catalog_requests.send(DispatchedRequest {
                request,
                outgoing,
                source_subscriber_id,
            }) {
                send_dispatch_error(
                    error.0.request.request_id,
                    error.0.outgoing,
                    &self.hub,
                    "project catalog worker stopped".into(),
                );
            }
        } else if command_targets_runtime(&request.command) {
            self.dispatch_runtime(request, outgoing, source_subscriber_id);
        } else {
            self.dispatch_independent(request, outgoing, source_subscriber_id);
        }
    }

    fn dispatch_independent(
        &self,
        request: Request,
        outgoing: Sender<ServerMessage>,
        source_subscriber_id: u64,
    ) {
        let backend = self.backend.clone();
        let hub = self.hub.clone();
        let failed_request_id = request.request_id;
        let failed_outgoing = outgoing.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("waku-daemon-request".into())
            .spawn(move || {
                handle_request(request, outgoing, source_subscriber_id, backend, hub);
            })
        {
            send_dispatch_error(
                failed_request_id,
                failed_outgoing,
                &self.hub,
                format!("could not start daemon request worker: {error}"),
            );
        }
    }

    fn dispatch_runtime(
        &self,
        request: Request,
        outgoing: Sender<ServerMessage>,
        source_subscriber_id: u64,
    ) {
        let session_id = request.session_id;
        let failed_request_id = request.request_id;
        let failed_outgoing = outgoing.clone();
        let mut dispatched = DispatchedRequest {
            request,
            outgoing,
            source_subscriber_id,
        };
        loop {
            let mut mailboxes = self.runtime_mailboxes.lock();
            if let Some(mailbox) = mailboxes.get(&session_id) {
                match mailbox
                    .sender
                    .send(RuntimeMailboxMessage::Request(dispatched))
                {
                    Ok(()) => return,
                    Err(error) => {
                        dispatched = match error.0 {
                            RuntimeMailboxMessage::Request(request) => request,
                            RuntimeMailboxMessage::RuntimeEnded(_) => unreachable!(),
                        };
                        mailboxes.remove(&session_id);
                        continue;
                    }
                }
            }

            let mailbox_id = Uuid::new_v4();
            let (sender, requests) = unbounded();
            sender
                .send(RuntimeMailboxMessage::Request(dispatched))
                .expect("a new runtime mailbox still has its receiver");
            mailboxes.insert(
                session_id,
                RuntimeMailbox {
                    id: mailbox_id,
                    sender,
                },
            );

            let backend = self.backend.clone();
            let hub = self.hub.clone();
            let mailbox_registry = Arc::downgrade(&self.runtime_mailboxes);
            let worker = std::thread::Builder::new()
                .name(format!("waku-daemon-runtime-{session_id}"))
                .spawn(move || {
                    run_runtime_mailbox(
                        session_id,
                        mailbox_id,
                        requests,
                        mailbox_registry,
                        backend,
                        hub,
                    );
                });
            if let Err(error) = worker {
                if mailboxes
                    .get(&session_id)
                    .is_some_and(|mailbox| mailbox.id == mailbox_id)
                {
                    mailboxes.remove(&session_id);
                }
                drop(mailboxes);
                send_dispatch_error(
                    failed_request_id,
                    failed_outgoing,
                    &self.hub,
                    format!("could not start runtime worker: {error}"),
                );
            }
            return;
        }
    }
}

fn is_loopback_addr(address: std::net::SocketAddr) -> bool {
    match address.ip() {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

fn remove_state_file_if_owned(state_file: &std::path::Path) {
    let Ok(bytes) = std::fs::read(state_file) else {
        return;
    };
    let Ok(record) = serde_json::from_slice::<waku_protocol::bridge::BridgeState>(&bytes) else {
        return;
    };
    if record.pid == std::process::id() {
        let _ = std::fs::remove_file(state_file);
    }
}

pub fn serve(
    listener: TcpListener,
    token: String,
    backend: Arc<dyn Backend>,
    shutdown: Arc<AtomicBool>,
    options: ServerOptions,
) -> anyhow::Result<()> {
    const DEFAULT_UNATTENDED_TERMINAL_CAP: Duration = Duration::from_secs(2 * 60 * 60);

    listener
        .set_nonblocking(true)
        .context("could not configure Waku daemon listener")?;
    let hub = Arc::new(Hub::default());
    let dispatcher = Arc::new(RequestDispatcher::new(backend.clone(), hub.clone())?);
    let options = Arc::new(options);
    let loopback_connections = Arc::new(AtomicUsize::new(0));
    let remote_connections = Arc::new(AtomicUsize::new(0));
    let mut idle_since = Instant::now();
    let mut unattended_since = Instant::now();
    let mut last_busy_terminal_at: Option<Instant> = None;
    let mut cached_busy_terminals = false;
    let mut last_terminal_probe: Option<Instant> = None;
    while !shutdown.load(Ordering::Acquire) {
        let total_connections = loopback_connections.load(Ordering::Acquire)
            + remote_connections.load(Ordering::Acquire);
        if let Some(idle_exit) = options.idle_exit {
            if total_connections > 0 {
                idle_since = Instant::now();
                unattended_since = Instant::now();
                last_busy_terminal_at = None;
                cached_busy_terminals = false;
                last_terminal_probe = None;
            } else {
                let terminal_cap = options
                    .unattended_terminal_cap
                    .unwrap_or_else(|| idle_exit.max(DEFAULT_UNATTENDED_TERMINAL_CAP));
                let probe_interval =
                    (idle_exit / 4).clamp(Duration::from_millis(20), Duration::from_secs(5));
                if unattended_since.elapsed() < terminal_cap {
                    if last_terminal_probe.is_none_or(|t| t.elapsed() >= probe_interval) {
                        cached_busy_terminals = backend.has_busy_terminals();
                        last_terminal_probe = Some(Instant::now());
                    }
                    if cached_busy_terminals {
                        last_busy_terminal_at = Some(Instant::now());
                    }
                }
                let within_base_idle = idle_since.elapsed() < idle_exit;
                let within_terminal_hold = unattended_since.elapsed() < terminal_cap
                    && (cached_busy_terminals
                        || last_busy_terminal_at.is_some_and(|t| t.elapsed() < idle_exit));
                if !within_base_idle && !within_terminal_hold {
                    if unattended_since.elapsed() < terminal_cap && backend.has_busy_terminals() {
                        cached_busy_terminals = true;
                        last_terminal_probe = Some(Instant::now());
                        last_busy_terminal_at = Some(Instant::now());
                    } else {
                        break;
                    }
                }
            }
        }
        match listener.accept() {
            Ok((stream, peer_addr)) => {
                let peer_is_loopback = is_loopback_addr(peer_addr);
                let quota = if peer_is_loopback {
                    &loopback_connections
                } else {
                    &remote_connections
                };
                if quota
                    .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                        (active < MAX_CONNECTIONS).then_some(active + 1)
                    })
                    .is_err()
                {
                    continue;
                }
                let connection_permit = ConnectionPermit(quota.clone());
                let token = token.clone();
                let dispatcher = dispatcher.clone();
                let hub = hub.clone();
                let shutdown = shutdown.clone();
                let options = options.clone();
                std::thread::Builder::new()
                    .name("waku-daemon-connection".into())
                    .spawn(move || {
                        let _connection_permit = connection_permit;
                        if let Err(error) = handle_connection(
                            stream,
                            peer_is_loopback,
                            &token,
                            dispatcher,
                            hub,
                            shutdown,
                            &options,
                        ) {
                            eprintln!("waku-daemon connection ended: {error:#}");
                        }
                    })
                    .context("could not start Waku daemon connection thread")?;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error).context("Waku daemon listener failed"),
        }
    }
    drop(listener);
    if let Some(state_file) = options.state_file.as_deref() {
        remove_state_file_if_owned(state_file);
    }
    backend.shutdown();
    Ok(())
}

fn handle_connection(
    stream: TcpStream,
    peer_is_loopback: bool,
    expected_token: &str,
    dispatcher: Arc<RequestDispatcher>,
    hub: Arc<Hub>,
    shutdown: Arc<AtomicBool>,
    options: &ServerOptions,
) -> anyhow::Result<()> {
    // Accepted sockets can inherit the listener's nonblocking flag on some
    // platforms. The handshake is deliberately blocking; steady-state reads
    // get their bounded polling behavior from SO_RCVTIMEO below.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_HANDSHAKE_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_HANDSHAKE_MESSAGE_BYTES));
    let allowed_origins = options.allowed_origins.clone();
    let mut socket = accept_hdr_with_config(
        stream,
        move |request: &HandshakeRequest, response: HandshakeResponse| {
            validate_handshake(request, response, &allowed_origins)
        },
        Some(config),
    )
    .context("WebSocket handshake failed")?;
    let hello = read_client_message(&mut socket)?;
    let (resume_from, client_kind, client_pid) = match hello {
        ClientMessage::Hello {
            protocol_version,
            token,
            resume_from,
            client_kind,
            client_pid,
            ..
        } if protocol_version == PROTOCOL_VERSION && token_matches(expected_token, &token) => {
            (resume_from, client_kind, client_pid)
        }
        ClientMessage::Hello {
            protocol_version, ..
        } if protocol_version != PROTOCOL_VERSION => {
            write_json(
                &mut socket,
                &ServerMessage::Rejected {
                    message: format!(
                        "protocol {protocol_version} is unsupported; expected {PROTOCOL_VERSION}"
                    ),
                },
            )?;
            return Ok(());
        }
        ClientMessage::Hello { .. } => {
            write_json(
                &mut socket,
                &ServerMessage::Rejected {
                    message: "authentication failed".into(),
                },
            )?;
            return Ok(());
        }
        _ => bail!("first daemon message was not a hello"),
    };
    socket.set_config(|config| {
        config.max_message_size = Some(MAX_WIRE_MESSAGE_BYTES);
        config.max_frame_size = Some(MAX_WIRE_MESSAGE_BYTES);
    });
    socket
        .get_mut()
        .set_read_timeout(Some(SOCKET_POLL_INTERVAL))?;
    // A client that stops reading must not let its outgoing queue grow at the
    // daemon's event rate; a write stalled past this timeout drops it.
    socket
        .get_mut()
        .set_write_timeout(Some(SOCKET_WRITE_STALL_TIMEOUT))?;

    let (outgoing, outgoing_rx) = bounded(MAX_QUEUED_MESSAGES_PER_SUBSCRIBER);
    let (subscriber, kicked) = Subscriber::with_identity(outgoing.clone(), client_kind, client_pid);
    let subscriber_id = hub.subscribe(&resume_from, subscriber);
    let _subscription = ConnectionSubscription {
        hub: &hub,
        id: subscriber_id,
    };
    // Hello promises that broadcasts are already queued for this client.
    // Write it directly before draining replay or live events from the queue.
    write_json(
        &mut socket,
        &ServerMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            daemon_version: env!("CARGO_PKG_VERSION").into(),
        },
    )?;

    let mut last_inbound = Instant::now();
    let mut last_ping_sent = Instant::now();
    'connection: while !shutdown.load(Ordering::Acquire) {
        if kicked.try_recv().is_ok() {
            break;
        }
        // Probe a silent client so a peer that vanished without a close
        // frame is evicted rather than holding its connection forever.
        let now = Instant::now();
        if now.duration_since(last_inbound) >= HEARTBEAT_PING_INTERVAL
            && now.duration_since(last_ping_sent) >= HEARTBEAT_PING_INTERVAL
        {
            if socket.send(Message::Ping(Vec::new().into())).is_err() {
                break 'connection;
            }
            last_ping_sent = now;
        }
        const MAX_OUTGOING_BATCH: usize = 32;
        let mut sent = 0;
        while sent < MAX_OUTGOING_BATCH
            && let Ok(mut message) = outgoing_rx.try_recv()
        {
            hub.resolve_terminal_gap(subscriber_id, &mut message);
            if write_json(&mut socket, &message).is_err() {
                break 'connection;
            }
            sent += 1;
        }
        // When more outgoing messages remain queued (for example during a large
        // journal replay), poll `socket.read()` nonblockingly so control frames
        // such as `ClientMessage::Shutdown` are observed between batches without
        // inserting a `SOCKET_POLL_INTERVAL` sleep into every batch.
        let more_outgoing = !outgoing_rx.is_empty();
        if more_outgoing {
            let _ = socket.get_mut().set_nonblocking(true);
        }
        let read_result = socket.read();
        if more_outgoing {
            let _ = socket.get_mut().set_nonblocking(false);
        }
        match read_result {
            Ok(message) => {
                last_inbound = Instant::now();
                match message {
                    Message::Text(text) => match serde_json::from_str(text.as_ref()) {
                        Ok(ClientMessage::Request(request)) => {
                            dispatcher.dispatch(request, outgoing.clone(), subscriber_id);
                        }
                        Ok(ClientMessage::Shutdown) => {
                            if options.allow_shutdown && peer_is_loopback {
                                shutdown.store(true, Ordering::Release);
                                let _ = write_json(&mut socket, &ServerMessage::ShuttingDown);
                                let _ = socket.close(None);
                                let _ = socket.flush();
                                break;
                            }
                            let message = if options.allow_shutdown {
                                "remote clients cannot shut down the daemon"
                            } else {
                                "daemon shutdown is managed by its service owner"
                            };
                            write_json(
                                &mut socket,
                                &ServerMessage::Rejected {
                                    message: message.into(),
                                },
                            )?;
                        }
                        Ok(ClientMessage::Hello { .. }) => {}
                        Err(error) => {
                            eprintln!("waku-daemon could not parse a client message: {error}");
                            // A request the daemon cannot parse — most often a newer
                            // client naming a provider or command it predates — still
                            // carries a request id its sender is waiting on. Answer it
                            // instead of dropping it, so the client reports the
                            // mismatch instead of waiting on a response that never
                            // comes. Messages without a recoverable id are still only
                            // logged.
                            if let Some(request_id) = unparsed_request_id(text.as_ref()) {
                                write_json(
                                    &mut socket,
                                    &ServerMessage::Response {
                                        request_id,
                                        outcome: ResponseOutcome::Error {
                                            error: RpcError {
                                                message: format!(
                                                    "the daemon could not parse this request: {error}"
                                                ),
                                            },
                                        },
                                    },
                                )?;
                            }
                        }
                    },
                    Message::Close(_) => break,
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
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => break,
            Err(error) => return Err(error).context("Waku daemon WebSocket failed"),
        }
        // Judged after the read: a long drain can queue a pong that the read
        // above has just consumed, and that pong is proof of life.
        if last_inbound.elapsed() >= HEARTBEAT_DEAD_TIMEOUT {
            eprintln!(
                "waku-daemon dropped a client that was silent for over {HEARTBEAT_DEAD_TIMEOUT:?}"
            );
            break 'connection;
        }
    }
    Ok(())
}

fn validate_handshake(
    request: &HandshakeRequest,
    response: HandshakeResponse,
    allowed_origins: &HashSet<String>,
) -> Result<HandshakeResponse, ErrorResponse> {
    if request.uri().path() != "/v1" {
        return Err(handshake_error(
            StatusCode::NOT_FOUND,
            "unknown daemon endpoint",
        ));
    }
    let is_native_client = request
        .headers()
        .get(NATIVE_CLIENT_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == NATIVE_CLIENT_HEADER_VALUE);
    if let Some(origin) = request.headers().get(ORIGIN) {
        let allowed = origin
            .to_str()
            .ok()
            .is_some_and(|origin| allowed_origins.contains(origin));
        if !allowed && !is_native_client {
            return Err(handshake_error(
                StatusCode::FORBIDDEN,
                "WebSocket origin is not allowed",
            ));
        }
    }
    Ok(response)
}

fn handshake_error(status: StatusCode, message: &str) -> ErrorResponse {
    tungstenite::http::Response::builder()
        .status(status)
        .body(Some(message.to_owned()))
        .expect("static WebSocket rejection is valid")
}

fn token_matches(expected: &str, candidate: &str) -> bool {
    expected.as_bytes().ct_eq(candidate.as_bytes()).into()
}

fn command_targets_runtime(command: &Command) -> bool {
    matches!(
        command,
        Command::OpenTerminal { .. }
            | Command::AttachTerminal { .. }
            | Command::WriteTerminal { .. }
            | Command::ResizeTerminal { .. }
            | Command::SetTerminalColors { .. }
            | Command::CloseTerminal
    )
}

fn run_runtime_mailbox(
    session_id: Uuid,
    mailbox_id: Uuid,
    requests: Receiver<RuntimeMailboxMessage>,
    mailbox_registry: Weak<Mutex<HashMap<Uuid, RuntimeMailbox>>>,
    backend: Arc<dyn Backend>,
    hub: Arc<Hub>,
) {
    let mut active_runtime = None;
    let mut terminal_retired = false;
    let mut pending = None;
    loop {
        let message = match pending.take() {
            Some(message) => message,
            None => match requests.recv() {
                Ok(message) => message,
                Err(_) => return,
            },
        };
        let dispatched = match message {
            RuntimeMailboxMessage::Request(request) => request,
            RuntimeMailboxMessage::RuntimeEnded(ended) => {
                if active_runtime == Some(ended) {
                    active_runtime = None;
                    terminal_retired = true;
                }
                if active_runtime.is_none() {
                    pending = take_queued_message_or_retire(
                        session_id,
                        mailbox_id,
                        &requests,
                        &mailbox_registry,
                    );
                    if pending.is_none() {
                        return;
                    }
                }
                continue;
            }
        };
        let runtime_id = dispatched.request.runtime_id;
        let starts_runtime = matches!(&dispatched.request.command, Command::OpenTerminal { .. });
        let closes_terminal = matches!(&dispatched.request.command, Command::CloseTerminal);
        let terminal_command = matches!(
            &dispatched.request.command,
            Command::AttachTerminal { .. }
                | Command::WriteTerminal { .. }
                | Command::ResizeTerminal { .. }
                | Command::SetTerminalColors { .. }
                | Command::CloseTerminal
        );
        let handled = handle_request(
            dispatched.request,
            dispatched.outgoing,
            dispatched.source_subscriber_id,
            backend.clone(),
            hub.clone(),
        );

        if matches!(
            &handled.outcome,
            ResponseOutcome::Ok {
                payload: ResponsePayload::TerminalOutput { snapshot }
            } if !snapshot.exited
        ) {
            terminal_retired = false;
        }

        if handled.executed {
            if starts_runtime {
                if matches!(&handled.outcome, ResponseOutcome::Ok { .. }) {
                    active_runtime = Some(handled.runtime);
                    terminal_retired = false;
                } else if let Some(existing) = active_runtime
                    && !backend.is_runtime_live(session_id, existing.runtime_id)
                {
                    active_runtime = None;
                }
            } else if closes_terminal {
                let closes_active =
                    active_runtime.is_some_and(|active| active.runtime_id == runtime_id);
                if closes_active && matches!(&handled.outcome, ResponseOutcome::Ok { .. }) {
                    hub.end_runtime(session_id, Some(runtime_id));
                    active_runtime = None;
                } else if let Some(existing) = active_runtime
                    && !backend.is_runtime_live(session_id, existing.runtime_id)
                {
                    hub.end_runtime(session_id, Some(existing.runtime_id));
                    active_runtime = None;
                }
            } else if let Some(existing) = active_runtime
                && !backend.is_runtime_live(session_id, existing.runtime_id)
            {
                hub.end_runtime(session_id, Some(existing.runtime_id));
                active_runtime = None;
            } else if active_runtime.is_none()
                && !(terminal_retired && terminal_command)
                && !(terminal_command
                    && matches!(
                        &handled.outcome,
                        ResponseOutcome::Ok {
                            payload: ResponsePayload::Ack
                        }
                    ))
                && !matches!(
                    &handled.outcome,
                    ResponseOutcome::Ok {
                        payload: ResponsePayload::TerminalOutput { snapshot }
                    } if snapshot.exited
                )
                && matches!(&handled.outcome, ResponseOutcome::Ok { .. })
                && backend.is_runtime_live(session_id, runtime_id)
            {
                // A replaced mailbox can rediscover a backend runtime that
                // outlived its worker. A terminal Ack is not liveness evidence:
                // retained exited terminals still acknowledge resize. A live
                // terminal re-arms through AttachTerminal instead. An exited
                // terminal snapshot is retained for attaches, but is not live
                // work and must not keep an actor or Hub entry alive.
                if let Some(active) = hub.rearm_if_idle(session_id, runtime_id) {
                    active_runtime = Some(active);
                }
            }
        }

        if active_runtime.is_none() {
            pending =
                take_queued_message_or_retire(session_id, mailbox_id, &requests, &mailbox_registry);
            if pending.is_none() {
                return;
            }
        }
    }
}

fn take_queued_message_or_retire(
    session_id: Uuid,
    mailbox_id: Uuid,
    requests: &Receiver<RuntimeMailboxMessage>,
    mailbox_registry: &Weak<Mutex<HashMap<Uuid, RuntimeMailbox>>>,
) -> Option<RuntimeMailboxMessage> {
    let Some(mailbox_registry) = mailbox_registry.upgrade() else {
        return requests.try_recv().ok();
    };
    // Dispatchers send while holding this same lock. Therefore an empty
    // receiver followed by removal is atomic with respect to a new command:
    // it either joins this actor before retirement or creates its successor.
    let mut mailboxes = mailbox_registry.lock();
    match requests.try_recv() {
        Ok(message) => Some(message),
        Err(crossbeam_channel::TryRecvError::Empty) => {
            if mailboxes
                .get(&session_id)
                .is_some_and(|mailbox| mailbox.id == mailbox_id)
            {
                mailboxes.remove(&session_id);
            }
            None
        }
        Err(crossbeam_channel::TryRecvError::Disconnected) => None,
    }
}

struct HandledRequest {
    outcome: ResponseOutcome,
    executed: bool,
    runtime: ActiveRuntime,
}

fn handle_request(
    request: Request,
    outgoing: Sender<ServerMessage>,
    source_subscriber_id: u64,
    backend: Arc<dyn Backend>,
    hub: Arc<Hub>,
) -> HandledRequest {
    let request_id = request.request_id;
    let notification = request_id.is_nil();
    let session_id = request.session_id;
    let runtime_id = request.runtime_id;
    let starts_runtime = matches!(&request.command, Command::OpenTerminal { .. });
    let attaches_terminal = matches!(&request.command, Command::AttachTerminal { .. });
    let opens_terminal = matches!(&request.command, Command::OpenTerminal { .. });
    let closes_terminal = matches!(&request.command, Command::CloseTerminal);
    let (outcome, executed, runtime) = if !notification
        && let Some(cached) = hub.cached_response(request_id)
    {
        (
            cached,
            false,
            hub.event_sink(session_id, runtime_id).runtime,
        )
    } else {
        let start_arm = starts_runtime.then(|| hub.arm_starting_runtime(session_id, runtime_id));
        let events = hub
            .event_sink(session_id, runtime_id)
            .with_source(source_subscriber_id);
        let runtime = events.runtime;
        let handled_result = match request.command {
            Command::OpenWorkspace { path, host } => {
                handle_open_workspace(&hub, source_subscriber_id, path, host)
            }
            _ => backend.handle(request, events),
        };
        let outcome = match handled_result {
            Ok(payload) => ResponseOutcome::Ok { payload },
            Err(error) => ResponseOutcome::Error {
                error: RpcError::from(error),
            },
        };
        if !notification {
            hub.cache_response(request_id, outcome.clone());
        }
        if starts_runtime && matches!(&outcome, ResponseOutcome::Error { .. }) {
            match start_arm {
                Some(StartArm::Fresh) => hub.end_runtime(session_id, Some(runtime_id)),
                Some(StartArm::Displaced(displaced)) => {
                    if backend.is_runtime_live(session_id, displaced.runtime.runtime_id) {
                        hub.restore_displaced_runtime(session_id, displaced);
                    } else {
                        hub.end_runtime(session_id, Some(runtime_id));
                    }
                }
                Some(StartArm::AlreadyActive) => {
                    if !backend.is_runtime_live(session_id, runtime_id) {
                        hub.end_runtime(session_id, Some(runtime_id));
                    }
                }
                None => {}
            }
        }
        (outcome, true, runtime)
    };
    if (opens_terminal || attaches_terminal) && matches!(&outcome, ResponseOutcome::Ok { .. }) {
        hub.register_terminal_subscriber(session_id, source_subscriber_id);
    } else if executed && closes_terminal && matches!(&outcome, ResponseOutcome::Ok { .. }) {
        hub.clear_terminal_subscribers(session_id);
    }
    if executed
        && attaches_terminal
        && matches!(
            &outcome,
            ResponseOutcome::Ok {
                payload: ResponsePayload::TerminalOutput { snapshot }
            } if !snapshot.exited
        )
    {
        // Restore/reattach never sends OpenTerminal. Re-arm live output so
        // echo is not dropped after a mailbox worker was replaced. A retained
        // exited snapshot is readable but is not live work.
        hub.begin_runtime(session_id, runtime_id);
    }
    if !notification {
        let _ = outgoing.send(ServerMessage::Response {
            request_id,
            outcome: outcome.clone(),
        });
    }
    HandledRequest {
        outcome,
        executed,
        runtime,
    }
}

fn handle_open_workspace(
    hub: &Hub,
    source_subscriber_id: u64,
    path: Option<String>,
    host: Option<String>,
) -> anyhow::Result<ResponsePayload> {
    let host = host.filter(|value| !value.trim().is_empty());
    let resolved_path = match (&host, path) {
        (None, Some(raw)) => Some(
            crate::workspace::resolve_workspace_directory(&raw)?
                .to_string_lossy()
                .into_owned(),
        ),
        (Some(_), path) => path,
        (None, None) => None,
    };
    let (delivered, desktop_pid) =
        hub.broadcast_open_workspace(source_subscriber_id, resolved_path.clone(), host);
    Ok(ResponsePayload::WorkspaceOpened {
        delivered,
        desktop_pid,
        resolved_path,
    })
}

fn send_dispatch_error(
    request_id: Uuid,
    outgoing: Sender<ServerMessage>,
    hub: &Arc<Hub>,
    message: String,
) {
    if request_id.is_nil() {
        return;
    }
    let outcome = hub
        .cached_response(request_id)
        .unwrap_or_else(|| ResponseOutcome::Error {
            error: RpcError { message },
        });
    hub.cache_response(request_id, outcome.clone());
    let _ = outgoing.send(ServerMessage::Response {
        request_id,
        outcome,
    });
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

fn read_client_message(socket: &mut WebSocket<TcpStream>) -> anyhow::Result<ClientMessage> {
    loop {
        match socket.read()? {
            Message::Text(text) => return Ok(serde_json::from_str(text.as_ref())?),
            Message::Ping(_) => socket.flush()?,
            Message::Close(_) => bail!("client closed during daemon handshake"),
            _ => {}
        }
    }
}

/// Best-effort request id from a message that failed to deserialize, so the
/// failure can still be answered. Only the envelope's id field is read; the
/// message is by definition not a shape this daemon knows.
fn unparsed_request_id(text: &str) -> Option<Uuid> {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()?
        .get("requestId")?
        .as_str()?
        .parse()
        .ok()
}

fn write_json<S: io::Read + io::Write, T: serde::Serialize>(
    socket: &mut WebSocket<S>,
    value: &T,
) -> anyhow::Result<()> {
    socket.send(Message::Text(serde_json::to_string(value)?.into()))?;
    Ok(())
}

#[cfg(test)]
mod tests;
