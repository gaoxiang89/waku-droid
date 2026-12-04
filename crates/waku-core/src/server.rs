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

use crate::model::{AgentSession, Project, ProviderKind, SessionStatus};
use crate::protocol::MAX_WIRE_MESSAGE_BYTES;
use crate::protocol::{
    ClientKind, ClientMessage, Command, PROTOCOL_VERSION, ReplayCursor, Request, ResponseOutcome,
    ResponsePayload, RpcError, SequencedEvent, ServerMessage, WireDriverEvent,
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
    /// defaults to 2 hours (`max(idle_exit)`). Busy agent sessions still
    /// postpone `idle_exit` indefinitely.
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

    /// Whether the backend still owns work that must outlive its clients,
    /// such as a busy provider turn. Idle exit waits indefinitely for this.
    fn has_live_work(&self) -> bool {
        false
    }

    /// Whether any daemon-owned terminal shell currently has live child
    /// processes. Idle shells at a prompt return `false`; busy terminals
    /// postpone `idle_exit` up to `ServerOptions::unattended_terminal_cap`.
    fn has_busy_terminals(&self) -> bool {
        false
    }

    /// Reap idle resident provider runtimes when no clients are connected.
    /// Returns the `(session_id, runtime_id)` pairs that were reaped.
    fn reap_idle_runtimes(&self, _max_idle: Duration) -> Vec<(Uuid, Uuid)> {
        Vec::new()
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
}

impl EventSink {
    pub fn with_client_kind(mut self, client_kind: ClientKind) -> Self {
        self.client_kind = client_kind;
        self
    }

    pub fn client_kind(&self) -> ClientKind {
        self.client_kind
    }

    pub fn send(&self, event: WireDriverEvent) -> anyhow::Result<()> {
        self.hub.emit(self.session_id, self.runtime, event, true);
        Ok(())
    }

    pub fn send_sequenced(
        &self,
        event: WireDriverEvent,
    ) -> Option<crate::model::RuntimeEventCursor> {
        self.hub.emit(self.session_id, self.runtime, event, true)
    }

    pub fn subscriber_count(&self) -> usize {
        self.hub.subscriber_count()
    }

    pub fn notify_task_state_changed(&self) {
        self.hub.broadcast_task_state_changed_all();
    }

    /// Broadcast a live-only event without retaining it in the replay journal.
    /// PTY output uses its own byte-bounded recovery buffer and snapshot
    /// protocol; duplicating it in the general event journal wastes memory.
    pub fn send_ephemeral(&self, event: WireDriverEvent) -> anyhow::Result<()> {
        let terminal_ended = matches!(event.kind.as_str(), "terminalExited" | "terminalError");
        self.hub.emit(self.session_id, self.runtime, event, false);
        if terminal_ended {
            self.hub
                .terminal_runtime_ended(self.session_id, self.runtime);
        }
        Ok(())
    }

    /// End the active session runtime in the Hub and retire its mailbox after
    /// the provider process exits, while keeping the replay journal intact for
    /// reconnecting clients.
    pub fn end_session_runtime(&self) {
        self.hub
            .session_runtime_ended(self.session_id, self.runtime);
    }

    #[cfg(test)]
    pub(crate) fn test_sink(session_id: Uuid, runtime_id: Uuid) -> Self {
        Arc::new(Hub::default()).event_sink(session_id, runtime_id)
    }
}

/// One connected client's delivery state.
struct Subscriber {
    messages: Sender<ServerMessage>,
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
    task_state_revision: u64,
    subscribers: HashMap<u64, Subscriber>,
    active_runtimes: HashMap<Uuid, ActiveRuntime>,
    next_sequences: HashMap<(Uuid, Uuid), u64>,
    journal: HashMap<(Uuid, Uuid), VecDeque<SequencedEvent>>,
    responses: VecDeque<(Uuid, ResponseOutcome, usize)>,
    cached_response_bytes: usize,
    catalog_projects: HashMap<Uuid, ProjectCatalogEntry>,
    catalog_sessions: HashMap<Uuid, SessionCatalogEntry>,
    managed_terminals: HashSet<Uuid>,
    terminal_subscribers: HashMap<Uuid, HashSet<u64>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ProjectCatalogEntry {
    name: String,
    path: std::path::PathBuf,
    created_at: u64,
}

impl From<&Project> for ProjectCatalogEntry {
    fn from(project: &Project) -> Self {
        Self {
            name: project.name.clone(),
            path: project.path.clone(),
            created_at: project.created_at,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SessionCatalogEntry {
    title: String,
    auto_title: Option<String>,
    pinned: bool,
    archived: bool,
    project_id: Uuid,
    provider: ProviderKind,
    account_id: Option<String>,
    model: Option<String>,
    status: SessionStatus,
    created_at: u64,
    last_reply_at: Option<u64>,
    state_version: u64,
    queued_messages: Vec<(Uuid, String, Option<String>, usize, u64)>,
}

impl From<&AgentSession> for SessionCatalogEntry {
    fn from(session: &AgentSession) -> Self {
        Self {
            title: session.title.clone(),
            auto_title: session.auto_title.clone(),
            pinned: session.pinned,
            archived: session.archived,
            project_id: session.project_id,
            provider: session.provider,
            account_id: session.account_id.clone(),
            model: session.model.clone(),
            status: session.status,
            created_at: session.created_at,
            last_reply_at: session.last_reply_at,
            state_version: session.state_version,
            queued_messages: session
                .queued_messages
                .iter()
                .map(|message| {
                    (
                        message.id,
                        message.content.clone(),
                        message.display_content.clone(),
                        message.attachments.len(),
                        message.created_at,
                    )
                })
                .collect(),
        }
    }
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
    /// A live provider runtime is an actor owned by the daemon, not by any
    /// particular WebSocket connection. One mailbox per session preserves
    /// lifecycle order across desktop and web clients without serializing
    /// unrelated sessions or read-only requests.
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

    fn session_runtime_ended(&self, session_id: Uuid, runtime: ActiveRuntime) {
        {
            let mut state = self.state.lock();
            if state.active_runtimes.get(&session_id) != Some(&runtime) {
                return;
            }
            state.active_runtimes.remove(&session_id);
        }
        self.wake_runtime_ended(session_id, runtime);
    }

    fn end_reaped_runtime(&self, session_id: Uuid, runtime_id: Uuid) {
        let ended = {
            let mut state = self.state.lock();
            let Some(active) = state.active_runtimes.get(&session_id).copied() else {
                return;
            };
            if active.runtime_id != runtime_id {
                return;
            }
            state.active_runtimes.remove(&session_id);
            active
        };
        self.wake_runtime_ended(session_id, ended);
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
        event: WireDriverEvent,
        replayable: bool,
    ) -> Option<crate::model::RuntimeEventCursor> {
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
        let cursor = crate::model::RuntimeEventCursor {
            runtime_id,
            epoch: self.epoch,
            sequence: *sequence,
        };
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
        Some(cursor)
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

    /// Sends `message` to every subscriber except `skip`, dropping any whose
    /// bounded queue is full. Buffering a stalled client at the daemon's
    /// event rate is how resident memory grew without bound; a dropped
    /// subscriber's connection observes the kick, closes, and reconnects with
    /// replay cursors, so no event stream is lost permanently.
    fn broadcast(state: &mut HubState, message: &ServerMessage, skip: Option<u64>) {
        let terminal_event_session = match message {
            ServerMessage::Event(SequencedEvent {
                session_id,
                event: WireDriverEvent { kind, .. },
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
        let is_ephemeral_terminal_output =
            matches!(terminal_event_session, Some((_, true)));
        let scoped_terminal_subscribers = terminal_event_session.and_then(|(session_id, _)| {
            state
                .managed_terminals
                .contains(&session_id)
                .then(|| state.terminal_subscribers.get(&session_id))
        });
        let mut overwhelmed = Vec::new();
        for (&subscriber_id, subscriber) in &state.subscribers {
            if Some(subscriber_id) == skip {
                continue;
            }
            if let Some(allowed) = scoped_terminal_subscribers
                && subscriber.client_kind != ClientKind::Other
                && !allowed.is_some_and(|subscribers| subscribers.contains(&subscriber_id))
            {
                continue;
            }
            if is_ephemeral_terminal_output
                && subscriber.messages.len() >= MAX_QUEUED_MESSAGES_PER_SUBSCRIBER / 2
            {
                // Drop ephemeral terminal chunks when a subscriber's queue is
                // past its high watermark rather than filling the queue and
                // tearing down the entire WebSocket connection. The client's
                // RemoteTerminal::pump detects the resulting offset gap and
                // resynchronizes via AttachTerminal.
                continue;
            }
            if subscriber.messages.len() >= MAX_QUEUED_MESSAGES_PER_SUBSCRIBER
                || subscriber.messages.try_send(message.clone()).is_err()
            {
                if is_ephemeral_terminal_output {
                    continue;
                }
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

    fn broadcast_task_state_changed_all(&self) {
        let mut state = self.state.lock();
        state.task_state_revision = state.task_state_revision.saturating_add(1);
        let message = ServerMessage::TaskStateChanged {
            revision: state.task_state_revision,
        };
        Self::broadcast(&mut state, &message, None);
    }

    fn task_state_changed(&self, source_subscriber_id: u64) {
        let mut state = self.state.lock();
        Self::broadcast_task_state_changed(&mut state, source_subscriber_id);
    }

    fn replace_task_catalog(&self, projects: &[Project], sessions: &[AgentSession]) {
        let mut state = self.state.lock();
        state.catalog_projects = projects
            .iter()
            .map(|project| (project.id, ProjectCatalogEntry::from(project)))
            .collect();
        state.catalog_sessions = sessions
            .iter()
            .map(|session| (session.id, SessionCatalogEntry::from(session)))
            .collect();
    }

    fn task_state_saved(
        &self,
        source_subscriber_id: u64,
        projects: &[Project],
        sessions: &[AgentSession],
    ) {
        let mut state = self.state.lock();
        let mut changed = false;
        for project in projects {
            let next = ProjectCatalogEntry::from(project);
            changed |= state
                .catalog_projects
                .insert(project.id, next.clone())
                .is_none_or(|previous| previous != next);
        }
        for session in sessions {
            let next = SessionCatalogEntry::from(session);
            changed |= state
                .catalog_sessions
                .insert(session.id, next.clone())
                .is_none_or(|previous| previous != next);
        }
        if changed {
            Self::broadcast_task_state_changed(&mut state, source_subscriber_id);
        }
    }

    fn broadcast_task_state_changed(state: &mut HubState, source_subscriber_id: u64) {
        state.task_state_revision = state.task_state_revision.saturating_add(1);
        let message = ServerMessage::TaskStateChanged {
            revision: state.task_state_revision,
        };
        Self::broadcast(state, &message, Some(source_subscriber_id));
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
            .filter_map(|(&id, subscriber)| {
                (subscriber.client_kind == target_kind).then_some(id)
            })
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
                payload: ResponsePayload::BlobData { .. } | ResponsePayload::TerminalOutput { .. }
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
    fn new(backend: Arc<dyn Backend>, hub: Arc<Hub>) -> Self {
        let runtime_mailboxes = Arc::new(Mutex::new(HashMap::new()));
        *hub.runtime_mailboxes.lock() = Arc::downgrade(&runtime_mailboxes);
        Self {
            backend,
            hub,
            runtime_mailboxes,
        }
    }

    fn dispatch(
        &self,
        request: Request,
        outgoing: Sender<ServerMessage>,
        source_subscriber_id: u64,
    ) {
        if command_targets_runtime(&request.command) {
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
    const IDLE_RUNTIME_REAP_AFTER: Duration = Duration::from_secs(5 * 60);
    const IDLE_RUNTIME_REAP_POLL: Duration = Duration::from_secs(30);
    const DEFAULT_UNATTENDED_TERMINAL_CAP: Duration = Duration::from_secs(2 * 60 * 60);

    listener
        .set_nonblocking(true)
        .context("could not configure Waku daemon listener")?;
    let hub = Arc::new(Hub::default());
    let dispatcher = Arc::new(RequestDispatcher::new(backend.clone(), hub.clone()));
    let options = Arc::new(options);
    let loopback_connections = Arc::new(AtomicUsize::new(0));
    let remote_connections = Arc::new(AtomicUsize::new(0));
    let mut idle_since = Instant::now();
    let mut unattended_since = Instant::now();
    let mut last_busy_terminal_at: Option<Instant> = None;
    let mut cached_busy_terminals = false;
    let mut last_terminal_probe: Option<Instant> = None;
    let mut last_reap = Instant::now();
    while !shutdown.load(Ordering::Acquire) {
        let total_connections =
            loopback_connections.load(Ordering::Acquire) + remote_connections.load(Ordering::Acquire);
        if total_connections == 0 && last_reap.elapsed() >= IDLE_RUNTIME_REAP_POLL {
            last_reap = Instant::now();
            for (session_id, runtime_id) in backend.reap_idle_runtimes(IDLE_RUNTIME_REAP_AFTER) {
                hub.end_reaped_runtime(session_id, runtime_id);
            }
        }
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
                let live_agent_work = backend.has_live_work();
                if live_agent_work {
                    idle_since = Instant::now();
                }
                if unattended_since.elapsed() < terminal_cap {
                    if last_terminal_probe.is_none_or(|t| t.elapsed() >= probe_interval) {
                        cached_busy_terminals = backend.has_busy_terminals();
                        last_terminal_probe = Some(Instant::now());
                    }
                    if cached_busy_terminals {
                        last_busy_terminal_at = Some(Instant::now());
                    }
                }
                let within_base_idle = live_agent_work || idle_since.elapsed() < idle_exit;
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
    write_json(
        &mut socket,
        &ServerMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            daemon_version: env!("CARGO_PKG_VERSION").into(),
        },
    )?;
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
            && let Ok(message) = outgoing_rx.try_recv()
        {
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
    hub.unsubscribe(subscriber_id);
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
        Command::AttachSession
            | Command::Start { .. }
            | Command::Prompt { .. }
            | Command::Steer { .. }
            | Command::ClaimQueuedMessage { .. }
            | Command::Cancel
            | Command::CancelComputerUse
            | Command::RefreshBackgroundWork
            | Command::StopBackgroundWork { .. }
            | Command::Respond { .. }
            | Command::RespondUserInput { .. }
            | Command::Goal { .. }
            | Command::RunComputerTool { .. }
            | Command::RejectComputerTool { .. }
            | Command::ApplyOptions { .. }
            | Command::Rollback { .. }
            | Command::Fork { .. }
            | Command::ForkSessionFromResponse { .. }
            | Command::RewindSessionToMessage { .. }
            | Command::OpenTerminal { .. }
            | Command::AttachTerminal { .. }
            | Command::WriteTerminal { .. }
            | Command::ResizeTerminal { .. }
            | Command::SetTerminalColors { .. }
            | Command::CloseTerminal
            | Command::CloseSession
            | Command::RemoveSession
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
        let starts_runtime = matches!(
            &dispatched.request.command,
            Command::Start { .. } | Command::OpenTerminal { .. }
        );
        let closes_runtime = matches!(
            &dispatched.request.command,
            Command::CloseSession
                | Command::CloseTerminal
                | Command::RemoveSession
                | Command::RewindSessionToMessage { .. }
        );
        let removes_session = matches!(&dispatched.request.command, Command::RemoveSession);
        let rewinds_session = matches!(
            &dispatched.request.command,
            Command::RewindSessionToMessage { .. }
        );
        let non_rearming_command = matches!(
            &dispatched.request.command,
            Command::ForkSessionFromResponse { .. }
                | Command::Rollback { .. }
                | Command::Fork { .. }
        );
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
            } else if let ResponseOutcome::Ok {
                payload:
                    ResponsePayload::SessionRuntime {
                        runtime_id: Some(attached_runtime_id),
                        ..
                    },
            } = &handled.outcome
            {
                // A replacement mailbox can rediscover a provider runtime
                // that survived its previous actor worker.
                active_runtime = Some(hub.begin_runtime(session_id, *attached_runtime_id));
            } else if closes_runtime {
                let closes_active =
                    active_runtime.is_some_and(|active| active.runtime_id == runtime_id);
                if (removes_session || rewinds_session || closes_active)
                    && matches!(&handled.outcome, ResponseOutcome::Ok { .. })
                {
                    hub.end_runtime(
                        session_id,
                        (!removes_session && !rewinds_session).then_some(runtime_id),
                    );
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
                && !non_rearming_command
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
                        payload: ResponsePayload::SessionRuntime { .. }
                    }
                )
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

enum TaskCatalogAction {
    None,
    Load,
    Save { projects: Vec<Project> },
    Changed,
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
    let task_catalog_action = task_catalog_action(&request.command);
    let starts_runtime = matches!(
        &request.command,
        Command::Start { .. } | Command::OpenTerminal { .. }
    );
    let attaches_terminal = matches!(&request.command, Command::AttachTerminal { .. });
    let opens_terminal = matches!(&request.command, Command::OpenTerminal { .. });
    let closes_terminal = matches!(&request.command, Command::CloseTerminal);
    let claims_queued = matches!(&request.command, Command::ClaimQueuedMessage { .. });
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
            .with_client_kind(hub.subscriber_client_kind(source_subscriber_id));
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
    if executed {
        match (&task_catalog_action, &outcome) {
            (
                TaskCatalogAction::Load,
                ResponseOutcome::Ok {
                    payload:
                        ResponsePayload::TaskState {
                            projects, sessions, ..
                        },
                },
            ) => hub.replace_task_catalog(projects, sessions),
            (
                TaskCatalogAction::Save { projects },
                ResponseOutcome::Ok {
                    payload: ResponsePayload::TaskStateSaved { sessions },
                },
            ) => hub.task_state_saved(source_subscriber_id, projects, sessions),
            (TaskCatalogAction::Changed, ResponseOutcome::Ok { .. }) => {
                hub.task_state_changed(source_subscriber_id);
            }
            (
                _,
                ResponseOutcome::Ok {
                    payload: ResponsePayload::QueuedMessageClaimed { claimed: true },
                },
            ) if claims_queued => {
                hub.task_state_changed(source_subscriber_id);
            }
            _ => {}
        }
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

fn task_catalog_action(command: &Command) -> TaskCatalogAction {
    match command {
        Command::LoadTaskState => TaskCatalogAction::Load,
        Command::SaveTaskState { projects, .. } => TaskCatalogAction::Save {
            projects: projects.clone(),
        },
        Command::RemoveSession
        | Command::RemoveProject { .. }
        | Command::ForkSessionFromResponse { .. }
        | Command::RewindSessionToMessage { .. } => TaskCatalogAction::Changed,
        _ => TaskCatalogAction::None,
    }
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
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::daemon::WakuBackend;
    #[cfg(unix)]
    use crate::model::Project;
    use crate::model::{AgentSession, ProviderKind};
    #[cfg(unix)]
    use crate::persistence::StateStore;
    #[cfg(unix)]
    use crate::settings::DaemonSettingsStore;
    use crate::{DaemonSettings, WireDriverStartOptions};
    use base64::Engine as _;
    use crossbeam_channel::{RecvTimeoutError, bounded};
    use serde_json::json;
    use std::path::PathBuf;
    use waku_client::{DaemonClient, DaemonSupervisor};

    #[derive(Default)]
    struct TestBackend {
        runtimes: Mutex<HashMap<Uuid, Uuid>>,
    }

    #[test]
    fn workspace_deletion_keeps_files_and_rejects_stale_saves_after_restart() {
        use crate::daemon::WakuBackend;
        use crate::model::{Project, SessionStatus};
        use crate::persistence::StateStore;
        use crate::settings::DaemonSettingsStore;
        use waku_protocol::persistence::{
            ComposerDraft, ComposerDraftChange, ComposerDraftTarget, ComposerDrafts,
        };
        let root = std::env::temp_dir().join(format!("waku-workspace-deletion-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("keep.txt");
        std::fs::write(&file, "project data").unwrap();
        let make_backend = || {
            WakuBackend::new(
                DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
                StateStore::daemon(root.join("app.db")),
            )
            .unwrap()
        };
        let hub = Arc::new(Hub::default());
        let call = |backend: &WakuBackend, command: Command| {
            backend.handle(
                Request {
                    request_id: Uuid::new_v4(),
                    session_id: Uuid::nil(),
                    runtime_id: Uuid::nil(),
                    command,
                },
                hub.event_sink(Uuid::nil(), Uuid::nil()),
            )
        };
        let backend = make_backend();
        let project = Project::from_path(root.clone());
        let other = Project::from_path(root.join("other"));
        let mut active = AgentSession::new(project.id, ProviderKind::Codex);
        active.begin_turn("delete this history");
        active.status = SessionStatus::Working;
        let mut archived = AgentSession::new(project.id, ProviderKind::Codex);
        archived.begin_turn("archived history");
        archived.status = SessionStatus::Idle;
        archived.archived = true;
        let mut kept = AgentSession::new(other.id, ProviderKind::Codex);
        kept.begin_turn("keep this history");
        kept.status = SessionStatus::Idle;
        let save = |active: &AgentSession| Command::SaveTaskState {
            projects: vec![project.clone(), other.clone()],
            live_session_ids: vec![active.id, archived.id, kept.id],
            sessions: vec![active.clone(), archived.clone(), kept.clone()],
        };
        call(&backend, save(&active)).unwrap();
        assert!(
            call(
                &backend,
                Command::RemoveProject {
                    project_id: project.id
                }
            )
            .is_err()
        );
        active.status = SessionStatus::Idle;
        call(&backend, save(&active)).unwrap();
        let draft = ComposerDraft {
            text: "draft".into(),
            attachments: vec![],
        };
        let drafts = ComposerDrafts {
            new_sessions: HashMap::from([(project.id, draft.clone()), (other.id, draft.clone())]),
            sessions: HashMap::from([
                (active.id, draft.clone()),
                (archived.id, draft.clone()),
                (kept.id, draft.clone()),
            ]),
        };
        call(
            &backend,
            Command::SaveComposerDrafts {
                drafts: drafts.clone(),
                generation: 1,
            },
        )
        .unwrap();
        let connection = rusqlite::Connection::open(root.join("app.db")).unwrap();
        connection.execute_batch("CREATE TRIGGER fail_workspace_delete BEFORE DELETE ON messages BEGIN SELECT RAISE(ABORT, 'test write failure'); END;").unwrap();
        assert!(
            call(
                &backend,
                Command::RemoveProject {
                    project_id: project.id
                }
            )
            .is_err()
        );
        let ResponsePayload::ComposerDrafts { drafts: restored } =
            call(&backend, Command::LoadComposerDrafts).unwrap()
        else {
            panic!("drafts");
        };
        assert_eq!(restored, drafts);
        connection
            .execute_batch("DROP TRIGGER fail_workspace_delete")
            .unwrap();
        drop(connection);
        call(
            &backend,
            Command::RemoveProject {
                project_id: project.id,
            },
        )
        .unwrap();
        drop(backend);

        let backend = make_backend();
        call(&backend, save(&active)).unwrap();
        call(
            &backend,
            Command::SaveComposerDrafts {
                drafts,
                generation: 2,
            },
        )
        .unwrap();
        call(
            &backend,
            Command::ApplyComposerDraftChanges {
                changes: vec![
                    ComposerDraftChange {
                        target: ComposerDraftTarget::Session {
                            session_id: archived.id,
                        },
                        draft: Some(draft.clone()),
                    },
                    ComposerDraftChange {
                        target: ComposerDraftTarget::NewSession {
                            project_id: project.id,
                        },
                        draft: Some(draft),
                    },
                ],
            },
        )
        .unwrap();
        let ResponsePayload::TaskState {
            projects, sessions, ..
        } = call(&backend, Command::LoadTaskState).unwrap()
        else {
            panic!("catalog");
        };
        assert_eq!(
            projects.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![other.id]
        );
        assert_eq!(
            sessions.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![kept.id]
        );
        let ResponsePayload::ComposerDrafts { drafts } =
            call(&backend, Command::LoadComposerDrafts).unwrap()
        else {
            panic!("drafts");
        };
        assert_eq!(drafts.new_sessions.len(), 1);
        assert_eq!(drafts.sessions.len(), 1);
        assert!(drafts.sessions.contains_key(&kept.id));
        assert_eq!(std::fs::read_to_string(file).unwrap(), "project data");
        let connection = rusqlite::Connection::open(root.join("app.db")).unwrap();
        for table in ["messages", "session_details"] {
            let count: u64 = connection
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE session_id IN (?1, ?2)"),
                    rusqlite::params![active.id.to_string(), archived.id.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 0, "{table}");
        }
        drop(connection);
        let reopened = Project::from_path(root.clone());
        call(
            &backend,
            Command::SaveTaskState {
                projects: vec![reopened.clone()],
                live_session_ids: vec![],
                sessions: vec![],
            },
        )
        .unwrap();
        let ResponsePayload::TaskState {
            projects, sessions, ..
        } = call(&backend, Command::LoadTaskState).unwrap()
        else {
            panic!("catalog");
        };
        assert!(projects.iter().any(|project| project.id == reopened.id));
        assert!(
            sessions
                .iter()
                .all(|session| session.project_id != reopened.id)
        );
        drop(backend);
        std::fs::remove_dir_all(root).unwrap();
    }

    impl Backend for TestBackend {
        fn handle(&self, request: Request, events: EventSink) -> anyhow::Result<ResponsePayload> {
            let session_id = request.session_id;
            let runtime_id = request.runtime_id;
            match request.command {
                Command::Start { .. } => {
                    self.runtimes.lock().insert(session_id, runtime_id);
                    events.send(WireDriverEvent::new("connected", json!({})))?;
                    Ok(ResponsePayload::Started {
                        supports_steer: true,
                    })
                }
                Command::AttachSession => Ok(ResponsePayload::SessionRuntime {
                    runtime_id: self.runtimes.lock().get(&session_id).copied(),
                    supports_steer: true,
                }),
                Command::GetSettings => Ok(ResponsePayload::Settings {
                    settings: DaemonSettings::default(),
                }),
                Command::Prompt { prompt, .. } => {
                    events.send(WireDriverEvent::new("textDelta", json!(prompt)))?;
                    Ok(ResponsePayload::Ack)
                }
                Command::CloseSession => {
                    self.runtimes.lock().remove(&session_id);
                    Ok(ResponsePayload::Ack)
                }
                _ => Ok(ResponsePayload::Ack),
            }
        }
    }

    #[derive(Default)]
    struct TaskStateBackend {
        sessions: Mutex<Vec<AgentSession>>,
    }

    impl Backend for TaskStateBackend {
        fn handle(&self, request: Request, _events: EventSink) -> anyhow::Result<ResponsePayload> {
            match request.command {
                Command::SaveTaskState { sessions, .. } => {
                    let mut stored = self.sessions.lock();
                    for session in sessions {
                        if let Some(existing) =
                            stored.iter_mut().find(|existing| existing.id == session.id)
                        {
                            *existing = session;
                        } else {
                            stored.push(session);
                        }
                    }
                    Ok(ResponsePayload::TaskStateSaved {
                        sessions: stored.clone(),
                    })
                }
                Command::LoadTaskState => Ok(ResponsePayload::TaskState {
                    deleted_project_ids: vec![],
                    projects: Vec::new(),
                    sessions: self.sessions.lock().clone(),
                    default_cwd: PathBuf::from("/tmp"),
                    projectless_root: Some(PathBuf::from("/tmp/.narel/projects")),
                }),
                _ => Ok(ResponsePayload::Ack),
            }
        }
    }

    #[test]
    fn task_state_revisions_notify_other_clients_only() {
        let hub = Hub::default();
        let (source_tx, source_rx) = unbounded();
        let source_id = hub.subscribe(&[], Subscriber::new(source_tx).0);
        let (observer_tx, observer_rx) = unbounded();
        hub.subscribe(&[], Subscriber::new(observer_tx).0);

        hub.task_state_changed(source_id);

        assert!(source_rx.try_recv().is_err());
        assert!(matches!(
            observer_rx.recv_timeout(Duration::from_secs(1)),
            Ok(ServerMessage::TaskStateChanged { revision: 1 })
        ));
    }

    struct BusyBackend(AtomicBool);

    impl Backend for BusyBackend {
        fn handle(&self, _request: Request, _events: EventSink) -> anyhow::Result<ResponsePayload> {
            Ok(ResponsePayload::Ack)
        }

        fn has_live_work(&self) -> bool {
            self.0.load(Ordering::Acquire)
        }
    }

    #[test]
    fn idle_exit_waits_for_live_work_to_finish() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let backend = Arc::new(BusyBackend(AtomicBool::new(true)));
        let server_backend = backend.clone();
        let (done_tx, done_rx) = bounded(1);
        std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                server_backend,
                Arc::new(AtomicBool::new(false)),
                ServerOptions {
                    idle_exit: Some(Duration::from_millis(100)),
                    ..ServerOptions::default()
                },
            )
            .unwrap();
            let _ = done_tx.send(());
        });
        // A live runtime keeps an unattended daemon up.
        assert!(done_rx.recv_timeout(Duration::from_millis(400)).is_err());
        backend.0.store(false, Ordering::Release);
        assert!(done_rx.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn idle_exit_ignores_idle_terminals_and_unlinks_owned_state_file() {
        struct TerminalCapBackend {
            busy_terminals: AtomicBool,
            live_work: AtomicBool,
        }

        impl Backend for TerminalCapBackend {
            fn handle(
                &self,
                _request: Request,
                _events: EventSink,
            ) -> anyhow::Result<ResponsePayload> {
                Ok(ResponsePayload::Ack)
            }

            fn has_live_work(&self) -> bool {
                self.live_work.load(Ordering::Acquire)
            }

            fn has_busy_terminals(&self) -> bool {
                self.busy_terminals.load(Ordering::Acquire)
            }
        }

        let dir = std::env::temp_dir().join(format!("waku-idle-state-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let owned_state = dir.join("owned.json");
        let foreign_state = dir.join("foreign.json");
        let write_state_file = |path: &std::path::Path, pid: u32| {
            let state = waku_protocol::bridge::BridgeState {
                address: "127.0.0.1:1".into(),
                token: "secret".into(),
                pid,
                protocol_version: PROTOCOL_VERSION,
                fingerprint: "fp".into(),
                allowed_origins: None,
            };
            std::fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
        };
        write_state_file(&owned_state, std::process::id());
        write_state_file(&foreign_state, std::process::id().wrapping_add(1));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let backend = Arc::new(TerminalCapBackend {
            busy_terminals: AtomicBool::new(false),
            live_work: AtomicBool::new(false),
        });
        let (done_tx, done_rx) = bounded(1);
        let owned_for_server = owned_state.clone();
        std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                backend,
                Arc::new(AtomicBool::new(false)),
                ServerOptions {
                    idle_exit: Some(Duration::from_millis(80)),
                    unattended_terminal_cap: Some(Duration::from_secs(10)),
                    state_file: Some(owned_for_server),
                    ..ServerOptions::default()
                },
            )
            .unwrap();
            let _ = done_tx.send(());
        });

        assert!(done_rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert!(!owned_state.exists(), "owned state file should be unlinked on exit");
        remove_state_file_if_owned(&foreign_state);
        assert!(
            foreign_state.exists(),
            "state file owned by another PID must not be unlinked"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_exit_postpones_for_busy_terminals_until_finish_or_cap() {
        struct TerminalCapBackend {
            busy_terminals: AtomicBool,
            live_work: AtomicBool,
        }

        impl Backend for TerminalCapBackend {
            fn handle(
                &self,
                _request: Request,
                _events: EventSink,
            ) -> anyhow::Result<ResponsePayload> {
                Ok(ResponsePayload::Ack)
            }

            fn has_live_work(&self) -> bool {
                self.live_work.load(Ordering::Acquire)
            }

            fn has_busy_terminals(&self) -> bool {
                self.busy_terminals.load(Ordering::Acquire)
            }
        }

        // 1) Busy terminal postpones exit until child finishes, then exits after idle_exit.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let backend = Arc::new(TerminalCapBackend {
            busy_terminals: AtomicBool::new(true),
            live_work: AtomicBool::new(false),
        });
        let server_backend = backend.clone();
        let (done_tx, done_rx) = bounded(1);
        std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                server_backend,
                Arc::new(AtomicBool::new(false)),
                ServerOptions {
                    idle_exit: Some(Duration::from_millis(80)),
                    unattended_terminal_cap: Some(Duration::from_secs(5)),
                    ..ServerOptions::default()
                },
            )
            .unwrap();
            let _ = done_tx.send(());
        });
        assert!(done_rx.recv_timeout(Duration::from_millis(250)).is_err());
        backend.busy_terminals.store(false, Ordering::Release);
        assert!(done_rx.recv_timeout(Duration::from_secs(2)).is_ok());

        // 2) Busy terminal hits unattended_terminal_cap, while live agent work still stays alive.
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let backend2 = Arc::new(TerminalCapBackend {
            busy_terminals: AtomicBool::new(true),
            live_work: AtomicBool::new(true),
        });
        let server_backend2 = backend2.clone();
        let (done_tx2, done_rx2) = bounded(1);
        std::thread::spawn(move || {
            serve(
                listener2,
                "secret".into(),
                server_backend2,
                Arc::new(AtomicBool::new(false)),
                ServerOptions {
                    idle_exit: Some(Duration::from_millis(80)),
                    unattended_terminal_cap: Some(Duration::from_millis(200)),
                    ..ServerOptions::default()
                },
            )
            .unwrap();
            let _ = done_tx2.send(());
        });
        // Even past the 200ms terminal cap, live agent work keeps the daemon alive.
        assert!(done_rx2.recv_timeout(Duration::from_millis(350)).is_err());
        // Once the agent finishes, even a still-busy terminal does not override the expired cap.
        backend2.live_work.store(false, Ordering::Release);
        assert!(done_rx2.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    /// A request the daemon cannot parse — a desktop newer than the daemon
    /// naming a provider it predates — must be answered with an error rather
    /// than dropped, or the client waits on a response that never comes.
    #[test]
    fn an_unparseable_request_is_answered_instead_of_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                Arc::new(BusyBackend(AtomicBool::new(false))),
                server_shutdown,
                ServerOptions::default(),
            )
            .unwrap();
        });

        let (mut socket, _) = tungstenite::client::connect(format!("ws://{address}/v1")).unwrap();
        write_json(
            &mut socket,
            &ClientMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                token: "secret".into(),
                client_id: Uuid::new_v4(),
                resume_from: Vec::new(),
                client_kind: ClientKind::Other,
                client_pid: None,
            },
        )
        .unwrap();
        let request_id = Uuid::new_v4();
        socket
            .send(Message::Text(
                json!({
                    "type": "request",
                    "requestId": request_id,
                    "sessionId": Uuid::new_v4(),
                    "runtimeId": Uuid::new_v4(),
                    "command": {
                        "type": "probeProvider",
                        "provider": "nosuchprovider",
                        "binaryOverride": null,
                        "discoverModels": false,
                        "probeVersion": false,
                    },
                })
                .to_string()
                .into(),
            ))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "the daemon never answered");
            match socket.read() {
                Ok(Message::Text(text)) => {
                    let Ok(message) = serde_json::from_str::<ServerMessage>(text.as_ref()) else {
                        continue;
                    };
                    let ServerMessage::Response {
                        request_id: answered,
                        outcome,
                    } = message
                    else {
                        continue;
                    };
                    assert_eq!(answered, request_id);
                    let ResponseOutcome::Error { error } = outcome else {
                        panic!("an unparseable request produced {outcome:?}");
                    };
                    assert!(error.message.contains("nosuchprovider"));
                    break;
                }
                Ok(Message::Ping(_)) => {
                    socket.flush().unwrap();
                }
                Ok(_) => {}
                Err(error) => panic!("the daemon connection failed: {error}"),
            }
        }
    }

    #[test]
    fn websocket_task_state_changes_reach_another_client() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                Arc::new(TaskStateBackend::default()),
                server_shutdown,
                ServerOptions {
                    allow_shutdown: true,
                    ..ServerOptions::default()
                },
            )
            .unwrap()
        });

        let source = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        let observer = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        // The handshake carries the release version every crate inherits.
        assert_eq!(source.daemon_version(), env!("CARGO_PKG_VERSION"));
        let source_revisions = source.subscribe_task_state();
        let observer_revisions = observer.subscribe_task_state();
        // The handshake can finish before the server registers its subscriber.
        // Complete the observer's initial load before another client publishes.
        assert!(matches!(
            observer
                .request(Uuid::nil(), Uuid::nil(), Command::LoadTaskState)
                .unwrap(),
            ResponsePayload::TaskState { .. }
        ));
        let session = AgentSession::new(Uuid::new_v4(), ProviderKind::Codex);
        let session_id = session.id;

        assert!(matches!(
            source
                .request(
                    Uuid::nil(),
                    Uuid::nil(),
                    Command::SaveTaskState {
                        projects: Vec::new(),
                        live_session_ids: vec![session_id],
                        sessions: vec![session],
                    },
                )
                .unwrap(),
            ResponsePayload::TaskStateSaved { .. }
        ));
        assert_eq!(
            observer_revisions.recv_timeout(Duration::from_secs(1)),
            Ok(1)
        );
        assert!(source_revisions.try_recv().is_err());
        let ResponsePayload::TaskState { sessions, .. } = observer
            .request(Uuid::nil(), Uuid::nil(), Command::LoadTaskState)
            .unwrap()
        else {
            panic!("expected daemon task state");
        };
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, session_id);

        // Streaming checkpoints update transcript detail and `updated_at`,
        // but do not change anything rendered in another client's task
        // catalog. They must not trigger a list reload for every stream save.
        let mut checkpoint = sessions[0].clone();
        checkpoint.updated_at = checkpoint.updated_at.saturating_add(1);
        source
            .request(
                Uuid::nil(),
                Uuid::nil(),
                Command::SaveTaskState {
                    projects: Vec::new(),
                    live_session_ids: vec![session_id],
                    sessions: vec![checkpoint],
                },
            )
            .unwrap();
        assert!(
            observer_revisions
                .recv_timeout(Duration::from_millis(100))
                .is_err()
        );

        // Organization-only edits are catalog changes even though they do not
        // touch the transcript. Each flag must wake the other client on its own.
        let mut pinned = sessions[0].clone();
        assert!(pinned.set_pinned(true));
        source
            .request(
                Uuid::nil(),
                Uuid::nil(),
                Command::SaveTaskState {
                    projects: Vec::new(),
                    live_session_ids: vec![session_id],
                    sessions: vec![pinned.clone()],
                },
            )
            .unwrap();
        assert_eq!(
            observer_revisions.recv_timeout(Duration::from_secs(1)),
            Ok(2)
        );
        assert!(source_revisions.try_recv().is_err());

        let mut archived = pinned;
        assert!(archived.set_archived(true));
        source
            .request(
                Uuid::nil(),
                Uuid::nil(),
                Command::SaveTaskState {
                    projects: Vec::new(),
                    live_session_ids: vec![session_id],
                    sessions: vec![archived],
                },
            )
            .unwrap();
        assert_eq!(
            observer_revisions.recv_timeout(Duration::from_secs(1)),
            Ok(3)
        );
        assert!(source_revisions.try_recv().is_err());

        // Desktop persistence uses fire-and-forget notifications, while Web
        // uses requests. Both directions must wake the other application's
        // catalog without echoing back to the source connection.
        let second = AgentSession::new(Uuid::new_v4(), ProviderKind::Claude);
        let second_id = second.id;
        observer
            .notify(
                Uuid::nil(),
                Uuid::nil(),
                Command::SaveTaskState {
                    projects: Vec::new(),
                    live_session_ids: vec![session_id, second_id],
                    sessions: vec![second],
                },
            )
            .unwrap();
        assert_eq!(source_revisions.recv_timeout(Duration::from_secs(1)), Ok(4));
        assert!(observer_revisions.try_recv().is_err());
        let ResponsePayload::TaskState { sessions, .. } = source
            .request(Uuid::nil(), Uuid::nil(), Command::LoadTaskState)
            .unwrap()
        else {
            panic!("expected daemon task state");
        };
        assert_eq!(sessions.len(), 2);
        assert!(sessions.iter().any(|session| session.id == second_id));

        source.shutdown();
        server.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn stale_projection_cannot_resurrect_a_removed_session() {
        let root = std::env::temp_dir().join(format!("waku-remove-race-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let backend = WakuBackend::new(
            DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
            StateStore::daemon(root.join("app.db")),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                Arc::new(backend),
                server_shutdown,
                ServerOptions {
                    allow_shutdown: true,
                    ..ServerOptions::default()
                },
            )
            .unwrap()
        });

        let stale_client = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        let remover = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        let project = Project::from_path(root.join("repo"));
        let mut session = AgentSession::new(project.id, ProviderKind::Codex);
        session.begin_turn("persist me");
        stale_client
            .request(
                Uuid::nil(),
                Uuid::nil(),
                Command::SaveTaskState {
                    projects: vec![project.clone()],
                    live_session_ids: vec![session.id],
                    sessions: vec![session.clone()],
                },
            )
            .unwrap();
        remover
            .request(session.id, Uuid::nil(), Command::RemoveSession)
            .unwrap();
        let ResponsePayload::TaskStateSaved { sessions } = stale_client
            .request(
                Uuid::nil(),
                Uuid::nil(),
                Command::SaveTaskState {
                    projects: vec![project],
                    live_session_ids: vec![session.id],
                    sessions: vec![session],
                },
            )
            .unwrap()
        else {
            panic!("expected task-state save response");
        };
        assert!(sessions.is_empty());
        let ResponsePayload::TaskState { sessions, .. } = stale_client
            .request(Uuid::nil(), Uuid::nil(), Command::LoadTaskState)
            .unwrap()
        else {
            panic!("expected task state");
        };
        assert!(sessions.is_empty());

        stale_client.shutdown();
        server.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn websocket_round_trip_sequences_provider_events() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                Arc::new(TestBackend::default()),
                server_shutdown,
                ServerOptions {
                    allow_shutdown: true,
                    ..ServerOptions::default()
                },
            )
            .unwrap()
        });

        assert!(
            DaemonClient::connect(&address.to_string(), "wrong-secret".into()).is_err(),
            "the server must reject a client before it can issue requests"
        );
        let client = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let response = client
            .request(
                session_id,
                runtime_id,
                Command::Start {
                    options: WireDriverStartOptions {
                        provider: "codex".into(),
                        binary: PathBuf::from("codex"),
                        cwd: PathBuf::from("."),
                        mode: "fullAccess".into(),
                        model: None,
                        reasoning_effort: None,
                        service_tier: None,
                        context_window: None,
                        agent_preset: None,
                        computer_use_enabled: false,
                        provider_cursor: None,
                        config_dir: None,
                    },
                },
            )
            .unwrap();
        assert!(matches!(
            response,
            ResponsePayload::Started {
                supports_steer: true
            }
        ));
        // Start can emit before a refreshed app discovers and subscribes to
        // the daemon-owned runtime. The client must retain that replay.
        let events = client.subscribe(session_id, runtime_id);
        let event = events.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(event.runtime_id, runtime_id);
        assert_eq!(event.sequence, 1);
        assert_eq!(event.event.kind, "connected");

        client.shutdown();
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(1)),
            Err(RecvTimeoutError::Disconnected)
        ));
        server.join().unwrap();
    }

    #[test]
    fn late_client_attaches_to_replay_and_live_runtime_events() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                Arc::new(TestBackend::default()),
                server_shutdown,
                ServerOptions {
                    allow_shutdown: true,
                    ..ServerOptions::default()
                },
            )
            .unwrap()
        });

        let source = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let source_events = source.subscribe(session_id, runtime_id);
        source
            .request(
                session_id,
                runtime_id,
                Command::Start {
                    options: WireDriverStartOptions {
                        provider: "codex".into(),
                        binary: PathBuf::from("codex"),
                        cwd: PathBuf::from("."),
                        mode: "fullAccess".into(),
                        model: None,
                        reasoning_effort: None,
                        service_tier: None,
                        context_window: None,
                        agent_preset: None,
                        computer_use_enabled: false,
                        provider_cursor: None,
                        config_dir: None,
                    },
                },
            )
            .unwrap();
        assert_eq!(
            source_events
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .event
                .kind,
            "connected"
        );

        let late = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        assert!(matches!(
            late.request(session_id, Uuid::nil(), Command::AttachSession)
                .unwrap(),
            ResponsePayload::SessionRuntime {
                runtime_id: Some(attached),
                supports_steer: true,
            } if attached == runtime_id
        ));
        let late_events = late.subscribe(session_id, runtime_id);
        let replayed = late_events.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(replayed.sequence, 1);
        assert_eq!(replayed.event.kind, "connected");

        source
            .request(
                session_id,
                runtime_id,
                Command::Prompt {
                    prompt: "streamed from the first client".into(),
                    transcript_message: None,
                    turn_id: None,
                    message_id: None,
                    handoff: None,
                },
            )
            .unwrap();
        for events in [&source_events, &late_events] {
            let live = events.recv_timeout(Duration::from_secs(1)).unwrap();
            assert_eq!(live.sequence, 2);
            assert_eq!(live.event.kind, "textDelta");
            assert_eq!(live.event.payload, json!("streamed from the first client"));
        }

        source
            .request(session_id, runtime_id, Command::CloseSession)
            .unwrap();
        let after_close = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        assert!(matches!(
            after_close
                .request(session_id, Uuid::nil(), Command::AttachSession)
                .unwrap(),
            ResponsePayload::SessionRuntime {
                runtime_id: None,
                supports_steer: true,
            }
        ));
        let stale_events = after_close.subscribe(session_id, runtime_id);
        assert!(
            stale_events
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "an explicitly closed runtime must not replay into future clients"
        );

        source.shutdown();
        server.join().unwrap();
    }

    #[test]
    fn remote_supervisor_reconnects_without_losing_the_daemon_runtime() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        // Keep the address reserved between servers. If the first listener is
        // dropped before the replacement binds, a parallel test can claim the
        // newly freed ephemeral port and make this test fail with AddrInUse.
        let replacement_listener = listener.try_clone().unwrap();
        let address = listener.local_addr().unwrap();
        let backend = Arc::new(TestBackend::default());
        let first_shutdown = Arc::new(AtomicBool::new(false));
        let first_server = {
            let backend = backend.clone();
            let shutdown = first_shutdown.clone();
            std::thread::spawn(move || {
                serve(
                    listener,
                    "secret".into(),
                    backend,
                    shutdown,
                    ServerOptions::default(),
                )
                .unwrap()
            })
        };

        let supervisor = DaemonSupervisor::connect(&address.to_string(), "secret".into()).unwrap();
        let clients = supervisor.subscribe_clients();
        let initial = clients.recv_timeout(Duration::from_secs(1)).unwrap();
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        initial
            .request(
                session_id,
                runtime_id,
                Command::Start {
                    options: WireDriverStartOptions {
                        provider: "codex".into(),
                        binary: PathBuf::from("codex"),
                        cwd: PathBuf::from("."),
                        mode: "fullAccess".into(),
                        model: None,
                        reasoning_effort: None,
                        service_tier: None,
                        context_window: None,
                        agent_preset: None,
                        computer_use_enabled: false,
                        provider_cursor: None,
                        config_dir: None,
                    },
                },
            )
            .unwrap();

        first_shutdown.store(true, Ordering::Release);
        first_server.join().unwrap();

        let second_shutdown = Arc::new(AtomicBool::new(false));
        let second_server = {
            let backend = backend.clone();
            let shutdown = second_shutdown.clone();
            std::thread::spawn(move || {
                serve(
                    replacement_listener,
                    "secret".into(),
                    backend,
                    shutdown,
                    ServerOptions::default(),
                )
                .unwrap()
            })
        };

        let replacement = clients.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!initial.same_connection(&replacement));
        assert!(matches!(
            replacement
                .request(session_id, Uuid::nil(), Command::AttachSession)
                .unwrap(),
            ResponsePayload::SessionRuntime {
                runtime_id: Some(attached),
                supports_steer: true,
            } if attached == runtime_id
        ));

        second_shutdown.store(true, Ordering::Release);
        second_server.join().unwrap();
    }

    #[test]
    fn terminal_survives_detach_and_reattaches_without_restarting_shell() {
        use crate::daemon::WakuBackend;
        use crate::persistence::StateStore;
        use crate::settings::DaemonSettingsStore;
        let root =
            std::env::temp_dir().join(format!("waku-persistent-terminal-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let backend = WakuBackend::new(
            DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
            StateStore::daemon(root.join("app.db")),
        )
        .unwrap();
        #[cfg(unix)]
        let backend = backend.with_terminal_shell(alacritty_terminal::tty::Shell::new(
            "/bin/sh".into(),
            vec![],
        ));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "test-token".into(),
                Arc::new(backend),
                stop,
                ServerOptions::default(),
            )
            .unwrap()
        });
        let result = std::panic::catch_unwind(|| {
            let first = DaemonClient::connect(&address, "test-token".into()).unwrap();
            let id = Uuid::new_v4();
            let create = || Command::OpenTerminal {
                cwd: root.clone(),
                cols: 80,
                rows: 24,
                colors: None,
            };
            first.request(id, id, create()).unwrap();
            let shell = crate::command_env::default_terminal_shell();
            let powershell = shell.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
                s.eq_ignore_ascii_case("powershell") || s.eq_ignore_ascii_case("pwsh")
            });
            let (set, read) = if cfg!(windows) && !powershell {
                (
                    "set WAKU_PERSIST_TEST=kept\r",
                    "echo restored:%WAKU_PERSIST_TEST%\r",
                )
            } else {
                (
                    if cfg!(windows) {
                        "$WAKU_PERSIST_TEST='kept'\r"
                    } else {
                        "WAKU_PERSIST_TEST=kept\r"
                    },
                    "echo restored:$WAKU_PERSIST_TEST\r",
                )
            };
            first
                .request(
                    id,
                    id,
                    Command::WriteTerminal {
                        data: set.as_bytes().to_vec(),
                    },
                )
                .unwrap();
            // Closing the socket is not CloseTerminal and not server shutdown.
            first.disconnect();
            let second = DaemonClient::connect(&address, "test-token".into()).unwrap();
            let list = second
                .request(Uuid::nil(), Uuid::nil(), Command::ListTerminals)
                .unwrap();
            assert!(
                matches!(list, ResponsePayload::Terminals { terminals } if terminals.iter().any(|t| t.session_id == id))
            );
            // Even a duplicate create is idempotent, not a fresh shell.
            second.request(id, id, create()).unwrap();
            second
                .request(
                    id,
                    id,
                    Command::WriteTerminal {
                        data: read.as_bytes().to_vec(),
                    },
                )
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            let snapshot = loop {
                let ResponsePayload::TerminalOutput { snapshot } = second
                    .request(id, id, Command::AttachTerminal { after: None, colors: None })
                    .unwrap()
                else {
                    panic!("missing terminal snapshot")
                };
                if String::from_utf8_lossy(&snapshot.data).contains("restored:kept") {
                    break snapshot;
                }
                assert!(
                    Instant::now() < deadline,
                    "shell state was not preserved: {}",
                    String::from_utf8_lossy(&snapshot.data)
                );
                std::thread::sleep(Duration::from_millis(50));
            };
            assert!(snapshot.reset);
            assert!(!snapshot.exited);
            assert!(
                second
                    .request(id, Uuid::new_v4(), Command::AttachTerminal { after: None, colors: None })
                    .is_err()
            );
            second.request(id, id, Command::CloseTerminal).unwrap();
            assert!(
                second
                    .request(id, id, Command::AttachTerminal { after: None, colors: None })
                    .is_err()
            );
            second.disconnect();
        });
        shutdown.store(true, Ordering::Release);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }

    #[test]
    fn attach_without_reopen_after_reconnect_streams_echo() {
        use crate::daemon::WakuBackend;
        use crate::persistence::StateStore;
        use crate::settings::DaemonSettingsStore;
        let root = std::env::temp_dir().join(format!("waku-attach-only-echo-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let backend = WakuBackend::new(
            DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
            StateStore::daemon(root.join("app.db")),
        )
        .unwrap();
        #[cfg(unix)]
        let backend = backend.with_terminal_shell(alacritty_terminal::tty::Shell::new(
            "/bin/sh".into(),
            vec![],
        ));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "test-token".into(),
                Arc::new(backend),
                stop,
                ServerOptions::default(),
            )
            .unwrap()
        });
        let result = std::panic::catch_unwind(|| {
            let first = DaemonClient::connect(&address, "test-token".into()).unwrap();
            let id = Uuid::new_v4();
            first
                .request(
                    id,
                    id,
                    Command::OpenTerminal {
                        cwd: root.clone(),
                        cols: 80,
                        rows: 24,
                        colors: None,
                    },
                )
                .unwrap();
            first.disconnect();
            let second = DaemonClient::connect(&address, "test-token".into()).unwrap();
            let events = second.subscribe(id, id);
            assert!(matches!(
                second
                    .request(id, id, Command::AttachTerminal { after: None, colors: None })
                    .unwrap(),
                ResponsePayload::TerminalOutput { snapshot } if !snapshot.exited
            ));
            let marker = format!("waku-attach-echo-{}", &id.to_string()[..8]);
            let write = if cfg!(windows) {
                format!("echo {marker}\r")
            } else {
                format!("printf '%s\\n' '{marker}'\r")
            };
            second
                .request(
                    id,
                    id,
                    Command::WriteTerminal {
                        data: write.into_bytes(),
                    },
                )
                .unwrap();
            wait_for_terminal_marker(&events, marker.as_bytes(), Duration::from_secs(20));
            second.request(id, id, Command::CloseTerminal).unwrap();
            second.disconnect();
        });
        shutdown.store(true, Ordering::Release);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }

    #[test]
    fn colliding_open_does_not_silence_live_terminal_output() {
        use crate::daemon::WakuBackend;
        use crate::persistence::StateStore;
        use crate::settings::DaemonSettingsStore;
        let root = std::env::temp_dir().join(format!("waku-colliding-open-{}", Uuid::new_v4()));
        let other = root.join("other");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let backend = WakuBackend::new(
            DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
            StateStore::daemon(root.join("app.db")),
        )
        .unwrap();
        #[cfg(unix)]
        let backend = backend.with_terminal_shell(alacritty_terminal::tty::Shell::new(
            "/bin/sh".into(),
            vec![],
        ));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "test-token".into(),
                Arc::new(backend),
                stop,
                ServerOptions::default(),
            )
            .unwrap()
        });
        let result = std::panic::catch_unwind(|| {
            let client = DaemonClient::connect(&address, "test-token".into()).unwrap();
            let id = Uuid::new_v4();
            let events = client.subscribe(id, id);
            client
                .request(
                    id,
                    id,
                    Command::OpenTerminal {
                        cwd: root.clone(),
                        cols: 80,
                        rows: 24,
                        colors: None,
                    },
                )
                .unwrap();
            assert!(
                client
                    .request(
                        id,
                        id,
                        Command::OpenTerminal {
                            cwd: other.clone(),
                            cols: 80,
                            rows: 24,
                            colors: None,
                        },
                    )
                    .is_err()
            );
            let marker = format!("waku-collide-echo-{}", &id.to_string()[..8]);
            let write = if cfg!(windows) {
                format!("echo {marker}\r")
            } else {
                format!("printf '%s\\n' '{marker}'\r")
            };
            client
                .request(
                    id,
                    id,
                    Command::WriteTerminal {
                        data: write.into_bytes(),
                    },
                )
                .unwrap();
            wait_for_terminal_marker(&events, marker.as_bytes(), Duration::from_secs(20));
            client.request(id, id, Command::CloseTerminal).unwrap();
            client.disconnect();
        });
        shutdown.store(true, Ordering::Release);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }

    #[test]
    fn exited_terminal_events_predate_the_exited_snapshot_and_respawn_resets_offsets() {
        use crate::daemon::WakuBackend;
        use crate::persistence::StateStore;
        use crate::settings::DaemonSettingsStore;
        let root = std::env::temp_dir().join(format!("waku-exited-terminal-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let backend = WakuBackend::new(
            DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
            StateStore::daemon(root.join("app.db")),
        )
        .unwrap();
        #[cfg(unix)]
        let backend = backend.with_terminal_shell(alacritty_terminal::tty::Shell::new(
            "/bin/sh".into(),
            vec![],
        ));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "test-token".into(),
                Arc::new(backend),
                stop,
                ServerOptions::default(),
            )
            .unwrap()
        });
        let result = std::panic::catch_unwind(|| {
            let client = DaemonClient::connect(&address, "test-token".into()).unwrap();
            let id = Uuid::new_v4();
            // The desktop restores with a fresh subscription and then
            // attaches; a shell dying before that attach must surface only
            // through this already-open subscription and the snapshot.
            let events = client.subscribe(id, id);
            client
                .request(
                    id,
                    id,
                    Command::OpenTerminal {
                        cwd: root.clone(),
                        cols: 80,
                        rows: 24,
                        colors: None,
                    },
                )
                .unwrap();
            let marker = format!("waku-exit-{}", &id.to_string()[..8]);
            let echo = if cfg!(windows) {
                format!("echo {marker}\r")
            } else {
                format!("printf '%s\\n' '{marker}'\r")
            };
            client
                .request(
                    id,
                    id,
                    Command::WriteTerminal {
                        data: echo.as_bytes().to_vec(),
                    },
                )
                .unwrap();
            wait_for_terminal_marker(&events, marker.as_bytes(), Duration::from_secs(20));
            // Pad the dead terminal's stream so its final offset is
            // unmistakably larger than a fresh shell's.
            let pad = format!("echo {}\r", "waku-pad-".repeat(24));
            for _ in 0..24 {
                client
                    .request(
                        id,
                        id,
                        Command::WriteTerminal {
                            data: pad.as_bytes().to_vec(),
                        },
                    )
                    .unwrap();
            }
            wait_for_terminal_marker(&events, b"waku-pad-", Duration::from_secs(20));
            client
                .request(
                    id,
                    id,
                    Command::WriteTerminal {
                        data: b"exit\r".to_vec(),
                    },
                )
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let Ok(event) = events.recv_timeout(remaining) else {
                    let ResponsePayload::Terminals { terminals } = client
                        .request(Uuid::nil(), Uuid::nil(), Command::ListTerminals)
                        .unwrap()
                    else {
                        unreachable!()
                    };
                    panic!(
                        "terminalExited never reached the pre-death subscriber; \
                         daemon reports exited={:?}",
                        terminals
                            .iter()
                            .find(|t| t.session_id == id)
                            .map(|t| t.exited)
                    );
                };
                if event.event.kind == "terminalExited" {
                    break;
                }
            }
            // A subscriber arriving after the death hears silence: ephemeral
            // events are not replayed, so a respawn cannot be killed by a
            // stale exit on the restoring connection.
            let late_client = DaemonClient::connect(&address, "test-token".into()).unwrap();
            let late = late_client.subscribe(id, id);
            assert!(late.recv_timeout(Duration::from_millis(300)).is_err());
            let ResponsePayload::TerminalOutput { snapshot: dead } = client
                .request(id, id, Command::AttachTerminal { after: None, colors: None })
                .unwrap()
            else {
                panic!("missing terminal snapshot")
            };
            assert!(dead.exited);
            assert!(dead.offset > 4096);
            // Reopening the exited id respawns, and the replacement's byte
            // offsets restart from zero.
            client
                .request(
                    id,
                    id,
                    Command::OpenTerminal {
                        cwd: root.clone(),
                        cols: 80,
                        rows: 24,
                        colors: None,
                    },
                )
                .unwrap();
            let respawned = format!("waku-respawn-{}", &id.to_string()[..8]);
            let echo_again = if cfg!(windows) {
                format!("echo {respawned}\r")
            } else {
                format!("printf '%s\\n' '{respawned}'\r")
            };
            client
                .request(
                    id,
                    id,
                    Command::WriteTerminal {
                        data: echo_again.as_bytes().to_vec(),
                    },
                )
                .unwrap();
            wait_for_terminal_marker(&late, respawned.as_bytes(), Duration::from_secs(20));
            let ResponsePayload::TerminalOutput { snapshot: fresh } = late_client
                .request(id, id, Command::AttachTerminal { after: None, colors: None })
                .unwrap()
            else {
                panic!("missing terminal snapshot")
            };
            assert!(!fresh.exited);
            assert!(fresh.offset < 4096);
            client.request(id, id, Command::CloseTerminal).unwrap();
            client.disconnect();
            late_client.disconnect();
        });
        shutdown.store(true, Ordering::Release);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }

    fn wait_for_terminal_marker(
        events: &Receiver<SequencedEvent>,
        marker: &[u8],
        timeout: Duration,
    ) -> Vec<u8> {
        let deadline = Instant::now() + timeout;
        let mut output = Vec::new();
        let mut seen_events = Vec::new();
        while Instant::now() < deadline
            && !output.windows(marker.len()).any(|window| window == marker)
        {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Ok(event) = events.recv_timeout(remaining) else {
                break;
            };
            seen_events.push(event.event.kind.clone());
            if event.event.kind != "terminalOutput" {
                continue;
            }
            let Some(data) = event.event.payload.get("data").and_then(|v| v.as_str()) else {
                continue;
            };
            if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) {
                output.extend(bytes);
            }
        }
        assert!(
            output.windows(marker.len()).any(|window| window == marker),
            "daemon terminal did not return the shell marker; events={seen_events:?}, output={}",
            String::from_utf8_lossy(&output)
        );
        output
    }

    #[cfg(unix)]
    #[test]
    fn dropping_an_idle_terminal_does_not_wait_for_output() {
        let root = std::env::temp_dir().join(format!("waku-terminal-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let hub = Arc::new(Hub::default());
        let terminal = crate::terminal::DaemonTerminal::open_with_shell(
            &root,
            80,
            24,
            hub.event_sink(Uuid::new_v4(), Uuid::new_v4()),
            terminal_test_shell("while IFS= read -r line; do :; done"),
        )
        .unwrap();
        let (dropped, finished) = bounded(1);
        std::thread::spawn(move || {
            drop(terminal);
            let _ = dropped.send(());
        });

        assert!(
            finished.recv_timeout(Duration::from_secs(3)).is_ok(),
            "dropping an idle daemon terminal blocked on its output reader"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn websocket_terminal_round_trip_streams_input_and_output() {
        websocket_terminal_round_trip(false);
    }

    #[cfg(unix)]
    #[test]
    fn websocket_terminal_close_does_not_wait_for_a_shell_ignoring_hangup() {
        websocket_terminal_round_trip(true);
    }

    #[cfg(unix)]
    fn terminal_test_shell(script: &str) -> alacritty_terminal::tty::Shell {
        // Do not load the developer's or CI runner's login files, prompt
        // plugins, or terminal capability queries in a transport test.
        alacritty_terminal::tty::Shell::new("/bin/sh".into(), vec!["-c".into(), script.into()])
    }

    #[cfg(unix)]
    fn websocket_terminal_round_trip(ignore_hangup: bool) {
        let root = std::env::temp_dir().join(format!("waku-terminal-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let backend = WakuBackend::new(
            DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
            StateStore::daemon(root.join("app.db")),
        )
        .unwrap()
        .with_terminal_shell(terminal_test_shell(&format!(
            "{}\nprintf 'ready:%s\\n' \"$$\"\nwhile IFS= read -r line; do printf 'received:%s\\n' \"$line\"; done",
            if ignore_hangup { "trap '' HUP" } else { ":" },
        )));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                Arc::new(backend),
                server_shutdown,
                ServerOptions {
                    allow_shutdown: true,
                    ..ServerOptions::default()
                },
            )
            .unwrap()
        });

        let client = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        let terminal_id = Uuid::new_v4();
        let events = client.subscribe(terminal_id, terminal_id);
        assert!(matches!(
            client
                .request(
                    terminal_id,
                    terminal_id,
                    Command::OpenTerminal {
                        cwd: root.clone(),
                        cols: 80,
                        rows: 24,
                        colors: None,
                    },
                )
                .unwrap(),
            ResponsePayload::Ack
        ));
        // Wait until the shell has installed its signal handler. Receiving
        // local echo alone does not prove that shell startup has completed.
        let ready = terminal_output_until(&events, b"\n");
        let child_pid: libc::pid_t = String::from_utf8_lossy(&ready)
            .trim()
            .strip_prefix("ready:")
            .unwrap()
            .parse()
            .unwrap();
        client
            .request(
                terminal_id,
                terminal_id,
                Command::WriteTerminal {
                    data: b"waku-terminal-round-trip\r".to_vec(),
                },
            )
            .unwrap();

        // The response prefix is absent from the input, so a PTY echo cannot
        // satisfy this assertion before the child has actually read it.
        terminal_output_until(&events, b"received:waku-terminal-round-trip");

        let (closed, finished) = bounded(1);
        let closing_client = client.clone();
        let close = std::thread::spawn(move || {
            let _ = closed.send(closing_client.request(
                terminal_id,
                terminal_id,
                Command::CloseTerminal,
            ));
        });
        let result = finished.recv_timeout(Duration::from_secs(3));
        if result.is_err() {
            // Clean up the fixture even when shutdown regresses, and fail
            // here instead of waiting for the client's 120-second timeout.
            unsafe {
                libc::kill(child_pid, libc::SIGKILL);
            }
        }
        client.shutdown();
        server.join().unwrap();
        close.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            matches!(result, Ok(Ok(ResponsePayload::Ack))),
            "closing daemon terminal did not complete: {result:?}"
        );
    }

    #[cfg(unix)]
    fn terminal_output_until(events: &Receiver<SequencedEvent>, marker: &[u8]) -> Vec<u8> {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut output = Vec::new();
        let mut seen_events = Vec::new();
        while std::time::Instant::now() < deadline
            && !output.windows(marker.len()).any(|window| window == marker)
        {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let Ok(event) = events.recv_timeout(remaining) else {
                break;
            };
            seen_events.push(event.event.kind.clone());
            if event.event.kind != "terminalOutput" {
                continue;
            }
            let data = event.event.payload["data"].as_str().unwrap();
            output.extend(
                base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .unwrap(),
            );
        }
        assert!(
            output.windows(marker.len()).any(|window| window == marker),
            "daemon terminal did not return the shell marker; events={seen_events:?}, output={}",
            String::from_utf8_lossy(&output)
        );
        output
    }

    #[test]
    fn nil_request_ids_execute_without_responses_or_cache_entries() {
        let (outgoing, responses) = unbounded();
        let hub = Arc::new(Hub::default());
        let handled = handle_request(
            Request {
                request_id: Uuid::nil(),
                session_id: Uuid::nil(),
                runtime_id: Uuid::nil(),
                command: Command::GetSettings,
            },
            outgoing,
            0,
            Arc::new(TestBackend::default()),
            hub.clone(),
        );

        assert!(handled.executed);
        assert!(matches!(handled.outcome, ResponseOutcome::Ok { .. }));
        assert!(responses.try_recv().is_err());
        assert!(hub.cached_response(Uuid::nil()).is_none());
    }

    #[test]
    fn browser_origins_are_denied_unless_explicitly_allowed() {
        let request = HandshakeRequest::builder()
            .uri("/v1")
            .header(ORIGIN, "https://app.waku.test")
            .body(())
            .unwrap();
        let response = HandshakeResponse::new(());
        assert_eq!(
            validate_handshake(&request, response, &HashSet::new())
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );

        let allowed = HashSet::from(["https://app.waku.test".to_owned()]);
        assert!(validate_handshake(&request, HandshakeResponse::new(()), &allowed).is_ok());
        let native = HandshakeRequest::builder().uri("/v1").body(()).unwrap();
        assert!(validate_handshake(&native, HandshakeResponse::new(()), &HashSet::new()).is_ok());

        let react_native = HandshakeRequest::builder()
            .uri("/v1")
            .header(ORIGIN, "http://192.168.0.114:34125")
            .header(NATIVE_CLIENT_HEADER, NATIVE_CLIENT_HEADER_VALUE)
            .body(())
            .unwrap();
        assert!(
            validate_handshake(&react_native, HandshakeResponse::new(()), &HashSet::new()).is_ok()
        );

        let forged_native = HandshakeRequest::builder()
            .uri("/v1")
            .header(ORIGIN, "https://attacker.example")
            .header(NATIVE_CLIENT_HEADER, "browser")
            .body(())
            .unwrap();
        assert_eq!(
            validate_handshake(&forged_native, HandshakeResponse::new(()), &HashSet::new())
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn daemon_tokens_require_an_exact_match() {
        assert!(token_matches("secret", "secret"));
        assert!(!token_matches("secret", "Secret"));
        assert!(!token_matches("secret", "secret-extra"));
    }

    #[test]
    fn replaced_runtime_ignores_late_events_from_the_old_generation() {
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let old_runtime_id = Uuid::new_v4();
        let new_runtime_id = Uuid::new_v4();
        let (outgoing, events) = unbounded();
        hub.subscribe(&[], Subscriber::new(outgoing).0);

        hub.begin_runtime(session_id, old_runtime_id);
        let old_sink = hub.event_sink(session_id, old_runtime_id);
        old_sink
            .send(WireDriverEvent::new("old", serde_json::Value::Null))
            .unwrap();
        assert!(matches!(
            events.recv().unwrap(),
            ServerMessage::Event(event) if event.runtime_id == old_runtime_id
        ));

        hub.begin_runtime(session_id, new_runtime_id);
        old_sink
            .send(WireDriverEvent::new("stale", serde_json::Value::Null))
            .unwrap();
        hub.event_sink(session_id, new_runtime_id)
            .send(WireDriverEvent::new("new", serde_json::Value::Null))
            .unwrap();

        let ServerMessage::Event(event) = events.recv().unwrap() else {
            panic!("expected a daemon event");
        };
        assert_eq!(event.runtime_id, new_runtime_id);
        assert_eq!(event.sequence, 1);
        assert_eq!(event.event.kind, "new");
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn stale_terminal_exit_does_not_disarm_same_id_respawn() {
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let (outgoing, events) = unbounded();
        hub.subscribe(&[], Subscriber::new(outgoing).0);

        hub.begin_runtime(session_id, runtime_id);
        let old_sink = hub.event_sink(session_id, runtime_id);
        hub.end_runtime(session_id, Some(runtime_id));
        hub.begin_runtime(session_id, runtime_id);
        old_sink
            .send_ephemeral(WireDriverEvent::new(
                "terminalExited",
                serde_json::Value::Null,
            ))
            .unwrap();

        hub.event_sink(session_id, runtime_id)
            .send_ephemeral(WireDriverEvent::new(
                "terminalOutput",
                json!({"data": "respawned"}),
            ))
            .unwrap();
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(1)),
            Ok(ServerMessage::Event(event)) if event.event.kind == "terminalOutput"
                && event.event.payload["data"] == "respawned"
        ));
    }

    #[test]
    fn replay_cursor_from_an_old_daemon_epoch_does_not_hide_new_events() {
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        hub.begin_runtime(session_id, runtime_id);
        hub.event_sink(session_id, runtime_id)
            .send(WireDriverEvent::new("new-daemon", serde_json::Value::Null))
            .unwrap();

        let (outgoing, events) = unbounded();
        hub.subscribe(
            &[ReplayCursor {
                session_id,
                runtime_id,
                epoch: Uuid::nil(),
                sequence: u64::MAX,
            }],
            Subscriber::new(outgoing).0,
        );

        let ServerMessage::Event(event) = events.recv().unwrap() else {
            panic!("expected the new daemon event to replay");
        };
        assert_eq!(event.epoch, hub.epoch);
        assert_eq!(event.sequence, 1);
    }

    #[test]
    fn subscriber_that_cannot_keep_up_is_kicked_and_removed() {
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        // Capacity one and no drainer: the second queued message overflows.
        let (outgoing, events) = bounded(1);
        let (subscriber, kicked) = Subscriber::new(outgoing);
        hub.subscribe(&[], subscriber);
        hub.begin_runtime(session_id, runtime_id);
        let sink = hub.event_sink(session_id, runtime_id);

        sink.send(WireDriverEvent::new("one", serde_json::Value::Null))
            .unwrap();
        // Nobody drains, so a second queued message overflows: the subscriber
        // is dropped from the hub and its connection is told to close.
        sink.send(WireDriverEvent::new("two", serde_json::Value::Null))
            .unwrap();
        assert!(kicked.try_recv().is_ok());

        assert!(matches!(
            events.try_recv(),
            Ok(ServerMessage::Event(event)) if event.event.kind == "one"
        ));
        assert!(events.try_recv().is_err());
        sink.send(WireDriverEvent::new("three", serde_json::Value::Null))
            .unwrap();
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn attach_re_registers_runtime_so_ephemeral_output_resumes() {
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let runtime_id = session_id;
        let (outgoing, events) = unbounded();
        hub.subscribe(&[], Subscriber::new(outgoing).0);

        hub.begin_runtime(session_id, runtime_id);
        hub.end_runtime(session_id, Some(runtime_id));
        hub.event_sink(session_id, runtime_id)
            .send_ephemeral(WireDriverEvent::new(
                "terminalOutput",
                json!({"data": "lost"}),
            ))
            .unwrap();
        assert!(events.try_recv().is_err());

        hub.begin_runtime(session_id, runtime_id);
        hub.event_sink(session_id, runtime_id)
            .send_ephemeral(WireDriverEvent::new(
                "terminalOutput",
                json!({"data": "resumed"}),
            ))
            .unwrap();
        assert!(matches!(
            events.try_recv(),
            Ok(ServerMessage::Event(event)) if event.event.kind == "terminalOutput"
                && event.event.payload["data"] == "resumed"
        ));
    }

    struct ScriptedStart {
        fail: bool,
    }

    impl Backend for ScriptedStart {
        fn handle(&self, _request: Request, events: EventSink) -> anyhow::Result<ResponsePayload> {
            events.send(WireDriverEvent::new(
                "during-start",
                serde_json::Value::Null,
            ))?;
            if self.fail {
                anyhow::bail!("terminal identity already exists");
            }
            Ok(ResponsePayload::Ack)
        }
    }

    fn handle_open(
        hub: &Arc<Hub>,
        session_id: Uuid,
        runtime_id: Uuid,
        fail: bool,
    ) -> ResponseOutcome {
        let (outgoing, _responses) = unbounded();
        handle_request(
            Request {
                request_id: Uuid::new_v4(),
                session_id,
                runtime_id,
                command: Command::OpenTerminal {
                    cwd: PathBuf::from("other"),
                    cols: 80,
                    rows: 24,
                    colors: None,
                },
            },
            outgoing,
            0,
            Arc::new(ScriptedStart { fail }),
            hub.clone(),
        )
        .outcome
    }

    fn run_mailbox_command(hub: &Arc<Hub>, session_id: Uuid, runtime_id: Uuid, command: Command) {
        let (tx, rx) = unbounded();
        let registry = Arc::new(Mutex::new(HashMap::new()));
        let hub_worker = hub.clone();
        let worker = std::thread::spawn(move || {
            run_runtime_mailbox(
                session_id,
                Uuid::new_v4(),
                rx,
                Arc::downgrade(&registry),
                Arc::new(TestBackend::default()),
                hub_worker,
            );
        });
        let (response_tx, response_rx) = unbounded();
        tx.send(RuntimeMailboxMessage::Request(DispatchedRequest {
            request: Request {
                request_id: Uuid::new_v4(),
                session_id,
                runtime_id,
                command,
            },
            outgoing: response_tx,
            source_subscriber_id: 0,
        }))
        .unwrap();
        response_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(tx);
        worker.join().unwrap();
    }

    #[test]
    fn failed_open_with_a_different_runtime_keeps_the_live_journal() {
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let live = Uuid::new_v4();
        let other = Uuid::new_v4();
        hub.begin_runtime(session_id, live);
        hub.event_sink(session_id, live)
            .send(WireDriverEvent::new("kept", serde_json::Value::Null))
            .unwrap();

        let outcome = handle_open(&hub, session_id, other, true);
        assert!(matches!(outcome, ResponseOutcome::Error { .. }));

        let (outgoing, events) = unbounded();
        hub.subscribe(&[], Subscriber::new(outgoing).0);
        let ServerMessage::Event(replayed) = events.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("journal was wiped");
        };
        assert_eq!(replayed.runtime_id, live);
        assert_eq!(replayed.event.kind, "kept");
        assert_eq!(replayed.sequence, 1);

        hub.event_sink(session_id, live)
            .send_ephemeral(WireDriverEvent::new("after", serde_json::Value::Null))
            .unwrap();
        let ServerMessage::Event(event) = events.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("live runtime was silenced");
        };
        assert_eq!(event.runtime_id, live);
        assert_eq!(event.event.kind, "after");
        assert_eq!(event.sequence, 2);
        hub.event_sink(session_id, other)
            .send_ephemeral(WireDriverEvent::new("intruder", serde_json::Value::Null))
            .unwrap();
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn failed_open_of_the_active_runtime_does_not_disarm_it() {
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let (outgoing, events) = unbounded();
        hub.subscribe(&[], Subscriber::new(outgoing).0);
        hub.begin_runtime(session_id, runtime_id);
        hub.event_sink(session_id, runtime_id)
            .send(WireDriverEvent::new("kept", serde_json::Value::Null))
            .unwrap();
        assert!(matches!(
            events.recv().unwrap(),
            ServerMessage::Event(event) if event.event.kind == "kept"
        ));

        let outcome = handle_open(&hub, session_id, runtime_id, true);
        assert!(matches!(outcome, ResponseOutcome::Error { .. }));
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            ServerMessage::Event(event) if event.event.kind == "during-start"
        ));
        hub.event_sink(session_id, runtime_id)
            .send_ephemeral(WireDriverEvent::new("after", serde_json::Value::Null))
            .unwrap();
        let ServerMessage::Event(event) = events.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("active runtime was disarmed");
        };
        assert_eq!(event.event.kind, "after");
        assert_eq!(event.sequence, 3);
    }

    #[test]
    fn failed_open_with_no_live_runtime_does_not_stay_armed() {
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let (outgoing, events) = unbounded();
        hub.subscribe(&[], Subscriber::new(outgoing).0);
        let outcome = handle_open(&hub, session_id, runtime_id, true);
        assert!(matches!(outcome, ResponseOutcome::Error { .. }));
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            ServerMessage::Event(event) if event.event.kind == "during-start"
        ));
        hub.event_sink(session_id, runtime_id)
            .send_ephemeral(WireDriverEvent::new("after", serde_json::Value::Null))
            .unwrap();
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn successful_open_still_replaces_a_different_live_runtime() {
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let live = Uuid::new_v4();
        let replacement = Uuid::new_v4();
        let (outgoing, events) = unbounded();
        hub.subscribe(&[], Subscriber::new(outgoing).0);
        hub.begin_runtime(session_id, live);
        hub.event_sink(session_id, live)
            .send(WireDriverEvent::new("old", serde_json::Value::Null))
            .unwrap();
        assert!(matches!(
            events.recv().unwrap(),
            ServerMessage::Event(event) if event.event.kind == "old"
        ));

        let outcome = handle_open(&hub, session_id, replacement, false);
        assert!(matches!(outcome, ResponseOutcome::Ok { .. }));
        let ServerMessage::Event(during) = events.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("replacement events during handle were dropped");
        };
        assert_eq!(during.runtime_id, replacement);
        assert_eq!(during.event.kind, "during-start");

        hub.event_sink(session_id, live)
            .send_ephemeral(WireDriverEvent::new("stale", serde_json::Value::Null))
            .unwrap();
        hub.event_sink(session_id, replacement)
            .send_ephemeral(WireDriverEvent::new("new", serde_json::Value::Null))
            .unwrap();
        let ServerMessage::Event(event) = events.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("replacement runtime was not armed");
        };
        assert_eq!(event.runtime_id, replacement);
        assert_eq!(event.event.kind, "new");
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn recovered_mailbox_does_not_replace_a_different_live_runtime() {
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let live = Uuid::new_v4();
        let other = Uuid::new_v4();
        hub.begin_runtime(session_id, live);
        hub.event_sink(session_id, live)
            .send(WireDriverEvent::new("kept", serde_json::Value::Null))
            .unwrap();
        run_mailbox_command(&hub, session_id, other, Command::GetSettings);

        let (outgoing, events) = unbounded();
        hub.subscribe(&[], Subscriber::new(outgoing).0);
        let ServerMessage::Event(replayed) = events.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("journal was wiped");
        };
        assert_eq!(replayed.runtime_id, live);
        assert_eq!(replayed.event.kind, "kept");

        hub.event_sink(session_id, live)
            .send_ephemeral(WireDriverEvent::new("after", serde_json::Value::Null))
            .unwrap();
        let ServerMessage::Event(event) = events.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("live runtime was silenced");
        };
        assert_eq!(event.event.kind, "after");
        hub.event_sink(session_id, other)
            .send_ephemeral(WireDriverEvent::new("intruder", serde_json::Value::Null))
            .unwrap();
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn recovered_mailbox_rearms_an_idle_runtime() {
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        hub.begin_runtime(session_id, runtime_id);
        hub.end_runtime(session_id, Some(runtime_id));
        run_mailbox_command(&hub, session_id, runtime_id, Command::GetSettings);

        let (outgoing, events) = unbounded();
        hub.subscribe(&[], Subscriber::new(outgoing).0);
        hub.event_sink(session_id, runtime_id)
            .send_ephemeral(WireDriverEvent::new("resumed", serde_json::Value::Null))
            .unwrap();
        let ServerMessage::Event(event) = events.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("idle runtime was not re-armed");
        };
        assert_eq!(event.event.kind, "resumed");
    }

    #[test]
    fn response_cache_evicts_oversized_and_byte_budget_exceeding_outcomes() {
        let hub = Hub::default();
        let oversized_id = Uuid::new_v4();
        let oversized = ResponseOutcome::Ok {
            payload: ResponsePayload::Cursor {
                cursor: Some(serde_json::Value::String(
                    "x".repeat(MAX_CACHED_RESPONSE_BYTES + 1),
                )),
            },
        };
        hub.cache_response(oversized_id, oversized);
        // A single outcome larger than the whole byte budget is never
        // retained; retrying the request runs it again instead of pinning a
        // >64 MB payload in daemon memory.
        assert!(hub.cached_response(oversized_id).is_none());

        let kept_id = Uuid::new_v4();
        hub.cache_response(
            kept_id,
            ResponseOutcome::Ok {
                payload: ResponsePayload::Ack,
            },
        );
        assert!(hub.cached_response(kept_id).is_some());
        assert!(hub.cached_response(oversized_id).is_none());
    }

    struct BlockingProbeBackend {
        probe_started: Sender<()>,
        release_probe: Receiver<()>,
    }

    impl Backend for BlockingProbeBackend {
        fn handle(&self, request: Request, _: EventSink) -> anyhow::Result<ResponsePayload> {
            if matches!(request.command, Command::ProbeProvider { .. }) {
                self.probe_started.send(()).unwrap();
                self.release_probe.recv().unwrap();
            }
            Ok(ResponsePayload::Ack)
        }
    }

    #[test]
    fn slow_background_command_does_not_block_session_hydration() {
        let (outgoing, response_rx) = unbounded();
        let (probe_started, probe_started_rx) = bounded(1);
        let (release_probe, release_probe_rx) = bounded(1);
        let backend: Arc<dyn Backend> = Arc::new(BlockingProbeBackend {
            probe_started,
            release_probe: release_probe_rx,
        });
        let hub = Arc::new(Hub::default());
        let dispatcher = RequestDispatcher::new(backend, hub);

        let probe_id = Uuid::new_v4();
        dispatcher.dispatch(
            Request {
                request_id: probe_id,
                session_id: Uuid::nil(),
                runtime_id: Uuid::nil(),
                command: Command::ProbeProvider {
                    provider: crate::model::ProviderKind::Codex,
                    binary_override: None,
                    config_dir: None,
                    discover_models: false,
                    probe_version: false,
                },
            },
            outgoing.clone(),
            0,
        );
        probe_started_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap();

        let hydration_id = Uuid::new_v4();
        dispatcher.dispatch(
            Request {
                request_id: hydration_id,
                session_id: Uuid::nil(),
                runtime_id: Uuid::nil(),
                command: Command::HydrateSession {
                    session_id: Uuid::new_v4(),
                },
            },
            outgoing,
            0,
        );
        assert!(matches!(
            response_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            ServerMessage::Response { request_id, .. } if request_id == hydration_id
        ));

        release_probe.send(()).unwrap();
        assert!(matches!(
            response_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            ServerMessage::Response { request_id, .. } if request_id == probe_id
        ));
    }

    struct RuntimeOrderingBackend {
        blocked_session_id: Uuid,
        handled: Sender<(Uuid, &'static str)>,
        release_start: Receiver<()>,
    }

    impl Backend for RuntimeOrderingBackend {
        fn handle(&self, request: Request, _: EventSink) -> anyhow::Result<ResponsePayload> {
            let command = match request.command {
                Command::Start { .. } => {
                    self.handled.send((request.session_id, "start")).unwrap();
                    if request.session_id == self.blocked_session_id {
                        self.release_start.recv().unwrap();
                    }
                    return Ok(ResponsePayload::Started {
                        supports_steer: true,
                    });
                }
                Command::Prompt { .. } => "prompt",
                Command::Goal { .. } => "goal",
                Command::CloseSession => "close",
                _ => "other",
            };
            self.handled.send((request.session_id, command)).unwrap();
            Ok(ResponsePayload::Ack)
        }
    }

    #[test]
    fn runtime_commands_are_ordered_per_session_without_blocking_other_sessions() {
        let blocked_session_id = Uuid::new_v4();
        let blocked_runtime_id = Uuid::new_v4();
        let other_session_id = Uuid::new_v4();
        let other_runtime_id = Uuid::new_v4();
        let (handled, handled_rx) = unbounded();
        let (release_start, release_start_rx) = bounded(1);
        let dispatcher = RequestDispatcher::new(
            Arc::new(RuntimeOrderingBackend {
                blocked_session_id,
                handled,
                release_start: release_start_rx,
            }),
            Arc::new(Hub::default()),
        );
        let (start_outgoing, start_responses) = unbounded();
        let (second_client_outgoing, second_client_responses) = unbounded();
        let (other_outgoing, other_responses) = unbounded();

        let blocked_start_id = Uuid::new_v4();
        dispatcher.dispatch(
            Request {
                request_id: blocked_start_id,
                session_id: blocked_session_id,
                runtime_id: blocked_runtime_id,
                command: Command::Start {
                    options: test_start_options(),
                },
            },
            start_outgoing,
            0,
        );
        assert_eq!(
            handled_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            (blocked_session_id, "start")
        );

        let prompt_id = Uuid::new_v4();
        dispatcher.dispatch(
            Request {
                request_id: prompt_id,
                session_id: blocked_session_id,
                runtime_id: blocked_runtime_id,
                command: Command::Prompt {
                    prompt: "after start".into(),
                    transcript_message: None,
                    turn_id: None,
                    message_id: None,
                    handoff: None,
                },
            },
            second_client_outgoing,
            0,
        );

        let other_start_id = Uuid::new_v4();
        dispatcher.dispatch(
            Request {
                request_id: other_start_id,
                session_id: other_session_id,
                runtime_id: other_runtime_id,
                command: Command::Start {
                    options: test_start_options(),
                },
            },
            other_outgoing.clone(),
            0,
        );
        assert_eq!(
            handled_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            (other_session_id, "start")
        );
        assert!(matches!(
            other_responses
                .recv_timeout(Duration::from_secs(1))
                .unwrap(),
            ServerMessage::Response { request_id, .. } if request_id == other_start_id
        ));
        assert!(handled_rx.recv_timeout(Duration::from_millis(50)).is_err());

        release_start.send(()).unwrap();
        assert!(matches!(
            start_responses
                .recv_timeout(Duration::from_secs(1))
                .unwrap(),
            ServerMessage::Response { request_id, .. } if request_id == blocked_start_id
        ));
        assert_eq!(
            handled_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            (blocked_session_id, "prompt")
        );
        assert!(matches!(
            second_client_responses
                .recv_timeout(Duration::from_secs(1))
                .unwrap(),
            ServerMessage::Response { request_id, .. } if request_id == prompt_id
        ));

        let blocked_close_id = Uuid::new_v4();
        dispatcher.dispatch(
            Request {
                request_id: blocked_close_id,
                session_id: blocked_session_id,
                runtime_id: blocked_runtime_id,
                command: Command::CloseSession,
            },
            other_outgoing.clone(),
            0,
        );
        let other_close_id = Uuid::new_v4();
        dispatcher.dispatch(
            Request {
                request_id: other_close_id,
                session_id: other_session_id,
                runtime_id: other_runtime_id,
                command: Command::CloseSession,
            },
            other_outgoing,
            0,
        );
        let mut close_responses = [false; 2];
        for _ in 0..2 {
            let ServerMessage::Response { request_id, .. } = other_responses
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
            else {
                panic!("expected a close response");
            };
            if request_id == blocked_close_id {
                close_responses[0] = true;
            } else if request_id == other_close_id {
                close_responses[1] = true;
            }
        }
        assert_eq!(close_responses, [true, true]);
    }

    fn test_start_options() -> WireDriverStartOptions {
        WireDriverStartOptions {
            provider: "codex".into(),
            binary: PathBuf::from("codex"),
            cwd: PathBuf::from("."),
            mode: "fullAccess".into(),
            model: None,
            reasoning_effort: None,
            service_tier: None,
            context_window: None,
            agent_preset: None,
            computer_use_enabled: false,
            provider_cursor: None,
            config_dir: None,
        }
    }

    #[test]
    fn goal_commands_serialize_through_the_runtime_mailbox() {
        assert!(command_targets_runtime(&Command::Goal {
            operation: crate::model::GoalOperation::Refresh,
        }));

        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let (handled, handled_rx) = unbounded();
        let (release_start, release_start_rx) = bounded(1);
        let dispatcher = RequestDispatcher::new(
            Arc::new(RuntimeOrderingBackend {
                blocked_session_id: session_id,
                handled,
                release_start: release_start_rx,
            }),
            Arc::new(Hub::default()),
        );
        let (start_tx, start_rx) = unbounded();
        let (goal_tx, goal_rx) = unbounded();

        let start_id = Uuid::new_v4();
        dispatcher.dispatch(
            Request {
                request_id: start_id,
                session_id,
                runtime_id,
                command: Command::Start {
                    options: test_start_options(),
                },
            },
            start_tx,
            0,
        );
        assert_eq!(
            handled_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            (session_id, "start")
        );

        let goal_id = Uuid::new_v4();
        dispatcher.dispatch(
            Request {
                request_id: goal_id,
                session_id,
                runtime_id,
                command: Command::Goal {
                    operation: crate::model::GoalOperation::Refresh,
                },
            },
            goal_tx,
            0,
        );
        // Goal must wait in the session mailbox rather than racing Start.
        assert!(handled_rx.recv_timeout(Duration::from_millis(80)).is_err());

        release_start.send(()).unwrap();
        assert!(matches!(
            start_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            ServerMessage::Response { request_id, .. } if request_id == start_id
        ));
        assert_eq!(
            handled_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            (session_id, "goal")
        );
        assert!(matches!(
            goal_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            ServerMessage::Response { request_id, .. } if request_id == goal_id
        ));

        let (close_tx, close_rx) = unbounded();
        dispatcher.dispatch(
            Request {
                request_id: Uuid::new_v4(),
                session_id,
                runtime_id,
                command: Command::CloseSession,
            },
            close_tx,
            0,
        );
        let _ = close_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    }

    struct StubDriverControl;

    impl crate::driver::DriverControl for StubDriverControl {
        fn prompt(&self, _prompt: String) {}
        fn cancel(&self) {}
        fn respond(&self, _request_id: String, _option_id: String) {}
        fn rollback(
            &self,
            _turns: usize,
        ) -> anyhow::Result<Option<crate::model::ProviderResumeCursor>> {
            Ok(None)
        }
    }

    #[test]
    fn failed_start_after_dropping_previous_runtime_clears_hub_state_instead_of_restoring_dead_runtime()
     {
        use crate::daemon::WakuBackend;
        use crate::persistence::StateStore;
        use crate::settings::DaemonSettingsStore;

        let root = std::env::temp_dir().join(format!("waku-failed-start-hub-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let backend = Arc::new(
            WakuBackend::new(
                DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
                StateStore::daemon(root.join("app.db")),
            )
            .unwrap(),
        );
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let live_runtime_id = Uuid::new_v4();
        let replacement_runtime_id = Uuid::new_v4();

        backend.insert_test_session(
            session_id,
            live_runtime_id,
            ProviderKind::Codex,
            None,
            crate::driver::DriverHandle::from_control(Arc::new(StubDriverControl)),
        );
        hub.begin_runtime(session_id, live_runtime_id);
        hub.event_sink(session_id, live_runtime_id)
            .send(WireDriverEvent::new("old-live", serde_json::Value::Null))
            .unwrap();

        // First: a Start that fails validation BEFORE dropping the live driver
        // must keep the live runtime and its journal intact.
        let mut invalid_provider = test_start_options();
        invalid_provider.provider = "nonexistent-provider".into();
        let (outgoing, _responses) = unbounded();
        let outcome = handle_request(
            Request {
                request_id: Uuid::new_v4(),
                session_id,
                runtime_id: replacement_runtime_id,
                command: Command::Start {
                    options: invalid_provider,
                },
            },
            outgoing,
            0,
            backend.clone(),
            hub.clone(),
        )
        .outcome;
        assert!(matches!(outcome, ResponseOutcome::Error { .. }));
        assert!(backend.is_runtime_live(session_id, live_runtime_id));
        {
            let (sub_tx, sub_rx) = unbounded();
            hub.subscribe(&[], Subscriber::new(sub_tx).0);
            let ServerMessage::Event(replayed) =
                sub_rx.recv_timeout(Duration::from_secs(1)).unwrap()
            else {
                panic!("live runtime journal should remain intact after pre-drop failure");
            };
            assert_eq!(replayed.runtime_id, live_runtime_id);
            assert_eq!(replayed.event.kind, "old-live");
        }

        // Second: a Start that drops the live driver and then fails inside
        // `driver::start_local` (missing binary) must NOT restore the dead
        // runtime or leave Hub pointing at either runtime.
        let mut failing_start = test_start_options();
        failing_start.binary = root.join("definitely-missing-codex-binary");
        failing_start.cwd = root.clone();
        let (outgoing, _responses) = unbounded();
        let outcome = handle_request(
            Request {
                request_id: Uuid::new_v4(),
                session_id,
                runtime_id: replacement_runtime_id,
                command: Command::Start {
                    options: failing_start,
                },
            },
            outgoing,
            0,
            backend.clone(),
            hub.clone(),
        )
        .outcome;
        assert!(matches!(outcome, ResponseOutcome::Error { .. }));
        assert!(!backend.is_runtime_live(session_id, live_runtime_id));
        assert!(!backend.is_runtime_live(session_id, replacement_runtime_id));

        let (sub_tx, sub_rx) = unbounded();
        hub.subscribe(&[], Subscriber::new(sub_tx).0);
        // No stale replay from either the dropped runtime or the failed start.
        assert!(sub_rx.try_recv().is_err());
        hub.event_sink(session_id, live_runtime_id)
            .send(WireDriverEvent::new("ghost-old", serde_json::Value::Null))
            .unwrap();
        hub.event_sink(session_id, replacement_runtime_id)
            .send(WireDriverEvent::new("ghost-new", serde_json::Value::Null))
            .unwrap();
        assert!(sub_rx.try_recv().is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_start_with_same_runtime_id_after_dropping_driver_disarms_hub() {
        use crate::daemon::WakuBackend;
        use crate::persistence::StateStore;
        use crate::settings::DaemonSettingsStore;

        let root = std::env::temp_dir().join(format!("waku-failed-same-id-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let backend = Arc::new(
            WakuBackend::new(
                DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
                StateStore::daemon(root.join("app.db")),
            )
            .unwrap(),
        );
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();

        backend.insert_test_session(
            session_id,
            runtime_id,
            ProviderKind::Codex,
            None,
            crate::driver::DriverHandle::from_control(Arc::new(StubDriverControl)),
        );
        hub.begin_runtime(session_id, runtime_id);
        hub.event_sink(session_id, runtime_id)
            .send(WireDriverEvent::new("before-drop", serde_json::Value::Null))
            .unwrap();

        let mut failing_start = test_start_options();
        failing_start.binary = root.join("missing-codex-binary");
        failing_start.cwd = root.clone();
        let (outgoing, _responses) = unbounded();
        let outcome = handle_request(
            Request {
                request_id: Uuid::new_v4(),
                session_id,
                runtime_id,
                command: Command::Start {
                    options: failing_start,
                },
            },
            outgoing,
            0,
            backend.clone(),
            hub.clone(),
        )
        .outcome;
        assert!(matches!(outcome, ResponseOutcome::Error { .. }));
        assert!(!backend.is_runtime_live(session_id, runtime_id));

        let (sub_tx, sub_rx) = unbounded();
        hub.subscribe(&[], Subscriber::new(sub_tx).0);
        assert!(sub_rx.try_recv().is_err());
        hub.event_sink(session_id, runtime_id)
            .send(WireDriverEvent::new("ghost", serde_json::Value::Null))
            .unwrap();
        assert!(sub_rx.try_recv().is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn runtime_mailbox_retires_when_failed_start_drops_active_runtime() {
        use crate::daemon::WakuBackend;
        use crate::persistence::StateStore;
        use crate::settings::DaemonSettingsStore;

        let root = std::env::temp_dir().join(format!("waku-mailbox-retire-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let backend = Arc::new(
            WakuBackend::new(
                DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
                StateStore::daemon(root.join("app.db")),
            )
            .unwrap(),
        );
        let hub = Arc::new(Hub::default());
        let dispatcher = RequestDispatcher::new(backend.clone(), hub.clone());
        let session_id = Uuid::new_v4();
        let live_runtime_id = Uuid::new_v4();
        let replacement_runtime_id = Uuid::new_v4();

        backend.insert_test_session(
            session_id,
            live_runtime_id,
            ProviderKind::Codex,
            None,
            crate::driver::DriverHandle::from_control(Arc::new(StubDriverControl)),
        );
        // Prime the mailbox so its local active runtime becomes `live_runtime_id`.
        let (tx, rx) = unbounded();
        dispatcher.dispatch(
            Request {
                request_id: Uuid::new_v4(),
                session_id,
                runtime_id: Uuid::nil(),
                command: Command::AttachSession,
            },
            tx.clone(),
            0,
        );
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            ServerMessage::Response {
                outcome: ResponseOutcome::Ok {
                    payload: ResponsePayload::SessionRuntime {
                        runtime_id: Some(attached),
                        ..
                    }
                },
                ..
            } if attached == live_runtime_id
        ));
        assert!(
            dispatcher
                .runtime_mailboxes
                .lock()
                .contains_key(&session_id)
        );

        // Now fail a replacement Start after dropping the previous driver; the
        // mailbox must clear its active runtime id and retire cleanly.
        let mut failing_start = test_start_options();
        failing_start.binary = root.join("missing-codex-binary");
        failing_start.cwd = root.clone();
        dispatcher.dispatch(
            Request {
                request_id: Uuid::new_v4(),
                session_id,
                runtime_id: replacement_runtime_id,
                command: Command::Start {
                    options: failing_start,
                },
            },
            tx,
            0,
        );
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            ServerMessage::Response {
                outcome: ResponseOutcome::Error { .. },
                ..
            }
        ));

        let deadline = Instant::now() + Duration::from_secs(2);
        while dispatcher
            .runtime_mailboxes
            .lock()
            .contains_key(&session_id)
        {
            assert!(
                Instant::now() < deadline,
                "runtime mailbox did not retire after failed Start dropped the active runtime"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn natural_terminal_exit_retires_mailbox_and_preserves_snapshot_for_respawn() {
        use crate::daemon::WakuBackend;
        use crate::persistence::StateStore;
        use crate::settings::DaemonSettingsStore;

        let root = std::env::temp_dir().join(format!("waku-natural-exit-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let backend = WakuBackend::new(
            DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
            StateStore::daemon(root.join("app.db")),
        )
        .unwrap();
        #[cfg(unix)]
        let backend = backend.with_terminal_shell(alacritty_terminal::tty::Shell::new(
            "/bin/sh".into(),
            vec![],
        ));
        let backend = Arc::new(backend);
        let hub = Arc::new(Hub::default());
        let dispatcher = RequestDispatcher::new(backend, hub.clone());
        let session_id = Uuid::new_v4();
        let runtime_id = session_id;
        let call = |command| {
            let (outgoing, responses) = unbounded();
            dispatcher.dispatch(
                Request {
                    request_id: Uuid::new_v4(),
                    session_id,
                    runtime_id,
                    command,
                },
                outgoing,
                0,
            );
            let ServerMessage::Response { outcome, .. } =
                responses.recv_timeout(Duration::from_secs(20)).unwrap()
            else {
                panic!("missing terminal response");
            };
            outcome
        };
        let wait_retired = || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while dispatcher
                .runtime_mailboxes
                .lock()
                .contains_key(&session_id)
            {
                assert!(
                    Instant::now() < deadline,
                    "terminal runtime mailbox did not retire"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!hub.state.lock().active_runtimes.contains_key(&session_id));
        };
        let (event_tx, events) = unbounded();
        hub.subscribe(&[], Subscriber::new(event_tx).0);
        let open = || Command::OpenTerminal {
            cwd: root.clone(),
            cols: 80,
            rows: 24,
            colors: None,
        };
        assert!(matches!(
            call(open()),
            ResponseOutcome::Ok {
                payload: ResponsePayload::Ack
            }
        ));

        let marker = format!("waku-natural-exit-{}", &session_id.to_string()[..8]);
        let echo = if cfg!(windows) {
            format!("echo {marker}\r")
        } else {
            format!("printf '%s\\n' '{marker}'\r")
        };
        assert!(matches!(
            call(Command::WriteTerminal {
                data: echo.into_bytes()
            }),
            ResponseOutcome::Ok {
                payload: ResponsePayload::Ack
            }
        ));
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut output = Vec::new();
        while !output
            .windows(marker.len())
            .any(|window| window == marker.as_bytes())
        {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Ok(ServerMessage::Event(event)) = events.recv_timeout(remaining) else {
                panic!("terminal did not echo its final-screen marker");
            };
            if event.event.kind != "terminalOutput" {
                continue;
            }
            if let Some(data) = event.event.payload.get("data").and_then(|v| v.as_str()) {
                output.extend(
                    base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .unwrap(),
                );
            }
            assert!(Instant::now() < deadline, "terminal output timed out");
        }
        assert!(matches!(
            call(Command::WriteTerminal {
                data: b"exit\r".to_vec()
            }),
            ResponseOutcome::Ok {
                payload: ResponsePayload::Ack
            }
        ));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Ok(ServerMessage::Event(event)) = events.recv_timeout(remaining) else {
                panic!("terminalExited was not emitted");
            };
            if event.event.kind == "terminalExited" {
                break;
            }
            assert!(Instant::now() < deadline, "terminal exit timed out");
        }
        wait_retired();

        // Both a fresh attach and a cursor attach must reconstruct the final
        // ShadowEmulator screen. The exited stream's replay ring is gone, so
        // even cursor zero is a reset rather than an incremental read.
        for after in [None, Some(0)] {
            let ResponseOutcome::Ok {
                payload: ResponsePayload::TerminalOutput { snapshot },
            } = call(Command::AttachTerminal { after, colors: None })
            else {
                panic!("exited terminal snapshot was not retained");
            };
            assert!(snapshot.exited);
            assert!(snapshot.reset);
            assert!(
                String::from_utf8_lossy(&snapshot.data).contains(&marker),
                "final terminal screen lost its marker"
            );
            wait_retired();
        }

        // A retained exited terminal still acknowledges resize, but that Ack
        // must not recreate a resident runtime mailbox.
        assert!(matches!(
            call(Command::ResizeTerminal { cols: 80, rows: 24 }),
            ResponseOutcome::Ok {
                payload: ResponsePayload::Ack
            }
        ));
        wait_retired();

        assert!(matches!(
            call(open()),
            ResponseOutcome::Ok {
                payload: ResponsePayload::Ack
            }
        ));
        assert!(
            dispatcher
                .runtime_mailboxes
                .lock()
                .contains_key(&session_id)
        );
        assert!(hub.state.lock().active_runtimes.contains_key(&session_id));
        let ResponseOutcome::Ok {
            payload: ResponsePayload::TerminalOutput { snapshot },
        } = call(Command::AttachTerminal { after: None, colors: None })
        else {
            panic!("respawned terminal did not attach");
        };
        assert!(!snapshot.exited);
        assert!(matches!(
            call(Command::CloseTerminal),
            ResponseOutcome::Ok {
                payload: ResponsePayload::Ack
            }
        ));
        wait_retired();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn open_workspace_routes_to_desktop_only_resolves_local_and_forwards_remote() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                Arc::new(TestBackend::default()),
                server_shutdown,
                ServerOptions {
                    allow_shutdown: true,
                    ..ServerOptions::default()
                },
            )
            .unwrap()
        });

        let root = std::env::temp_dir().join(format!("waku-open-ws-{}", Uuid::new_v4()));
        std::fs::create_dir_all(root.join("proj")).unwrap();
        let file = root.join("proj").join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let expected_proj =
            crate::workspace::resolve_workspace_directory(&root.join("proj").to_string_lossy())
                .unwrap()
                .to_string_lossy()
                .into_owned();

        // With only a web client connected, delivery is false.
        let web = DaemonClient::connect_with_identity(
            &address.to_string(),
            "secret".into(),
            Vec::new(),
            ClientKind::Web,
            None,
        )
        .unwrap();
        let web_open_rx = web.subscribe_open_workspace();
        let cli = DaemonClient::connect_with_identity(
            &address.to_string(),
            "secret".into(),
            Vec::new(),
            ClientKind::Cli,
            Some(9999),
        )
        .unwrap();

        let undelivered = cli
            .open_workspace(Some(root.join("proj").to_string_lossy().into_owned()), None)
            .unwrap();
        assert!(!undelivered.delivered);
        assert_eq!(undelivered.desktop_pid, None);
        assert_eq!(
            undelivered.resolved_path.as_deref(),
            Some(expected_proj.as_str())
        );
        assert!(
            web_open_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err()
        );

        // Missing local path returns an RPC error and does not broadcast.
        let err = cli
            .open_workspace(
                Some(root.join("missing").to_string_lossy().into_owned()),
                None,
            )
            .unwrap_err();
        assert!(err.downcast_ref::<waku_client::DaemonRpcError>().is_some());
        assert!(err.to_string().contains("does not exist"));

        // Connect a desktop subscriber with a PID and verify file->parent resolution.
        let desktop = DaemonClient::connect_with_identity(
            &address.to_string(),
            "secret".into(),
            Vec::new(),
            ClientKind::Desktop,
            Some(42424),
        )
        .unwrap();
        let desktop_open_rx = desktop.subscribe_open_workspace();

        let outcome = cli
            .open_workspace(Some(file.to_string_lossy().into_owned()), None)
            .unwrap();
        assert!(outcome.delivered);
        assert_eq!(outcome.desktop_pid, Some(42424));
        assert_eq!(
            outcome.resolved_path.as_deref(),
            Some(expected_proj.as_str())
        );
        assert_eq!(
            desktop_open_rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap(),
            waku_client::OpenWorkspaceRequest {
                path: Some(expected_proj.clone()),
                host: None,
            }
        );
        assert!(
            web_open_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err()
        );

        // Remote host forwards path unmodified without checking local filesystem.
        let remote_outcome = cli
            .open_workspace(Some("~/remote-only-repo".into()), Some("ssh:devbox".into()))
            .unwrap();
        assert!(remote_outcome.delivered);
        assert_eq!(remote_outcome.desktop_pid, Some(42424));
        assert_eq!(
            remote_outcome.resolved_path.as_deref(),
            Some("~/remote-only-repo")
        );
        assert_eq!(
            desktop_open_rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap(),
            waku_client::OpenWorkspaceRequest {
                path: Some("~/remote-only-repo".into()),
                host: Some("ssh:devbox".into()),
            }
        );

        // Focus-only (path: None, host: None) delivers cleanly.
        let focus_outcome = cli.open_workspace(None, None).unwrap();
        assert!(focus_outcome.delivered);
        assert_eq!(focus_outcome.desktop_pid, Some(42424));
        assert_eq!(focus_outcome.resolved_path, None);
        assert_eq!(
            desktop_open_rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap(),
            waku_client::OpenWorkspaceRequest {
                path: None,
                host: None,
            }
        );

        // request_open_workspace via a BridgeState JSON file works end-to-end.
        let state_file = root.join("daemon.json");
        std::fs::write(
            &state_file,
            serde_json::to_string(&waku_protocol::bridge::BridgeState {
                address: address.to_string(),
                token: "secret".into(),
                pid: std::process::id(),
                protocol_version: PROTOCOL_VERSION,
                fingerprint: "test".into(),
                allowed_origins: None,
            })
            .unwrap(),
        )
        .unwrap();
        let via_state = waku_client::request_open_workspace(
            &state_file,
            Some(root.join("proj").to_string_lossy().into_owned()),
            None,
        )
        .unwrap();
        assert!(via_state.delivered);
        assert_eq!(via_state.desktop_pid, Some(42424));
        assert_eq!(
            via_state.resolved_path.as_deref(),
            Some(expected_proj.as_str())
        );
        assert_eq!(
            desktop_open_rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap(),
            waku_client::OpenWorkspaceRequest {
                path: Some(expected_proj),
                host: None,
            }
        );

        cli.shutdown();
        desktop.disconnect();
        web.disconnect();
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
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
    fn open_workspace_routes_between_local_and_remote_scopes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                Arc::new(TestBackend::default()),
                stop,
                ServerOptions::default(),
            )
            .unwrap()
        });

        let desktop = DaemonClient::connect_with_identity(
            &address.to_string(),
            "secret".into(),
            Vec::new(),
            ClientKind::Desktop,
            Some(1111),
        )
        .unwrap();
        let desktop_rx = desktop.subscribe_open_workspace();

        let remote_desktop = DaemonClient::connect_with_identity(
            &address.to_string(),
            "secret".into(),
            Vec::new(),
            ClientKind::RemoteDesktop,
            None,
        )
        .unwrap();
        let remote_rx = remote_desktop.subscribe_open_workspace();

        let local_cli = DaemonClient::connect_with_identity(
            &address.to_string(),
            "secret".into(),
            Vec::new(),
            ClientKind::Cli,
            Some(2222),
        )
        .unwrap();
        let remote_cli = DaemonClient::connect_with_identity(
            &address.to_string(),
            "secret".into(),
            Vec::new(),
            ClientKind::RemoteCli,
            None,
        )
        .unwrap();

        let local_outcome = local_cli.open_workspace(None, None).unwrap();
        assert!(local_outcome.delivered);
        assert_eq!(local_outcome.desktop_pid, Some(1111));
        assert!(desktop_rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert!(remote_rx.recv_timeout(Duration::from_millis(100)).is_err());

        let remote_outcome = remote_cli.open_workspace(None, None).unwrap();
        assert!(remote_outcome.delivered);
        assert_eq!(remote_outcome.desktop_pid, None);
        assert!(remote_rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert!(desktop_rx.recv_timeout(Duration::from_millis(100)).is_err());

        // When no local desktop is connected, local CLI reports delivered=false even if RemoteDesktop is connected.
        desktop.disconnect();
        std::thread::sleep(Duration::from_millis(80));
        let undelivered = local_cli.open_workspace(None, None).unwrap();
        assert!(!undelivered.delivered);
        assert_eq!(undelivered.desktop_pid, None);

        remote_cli.shutdown();
        local_cli.disconnect();
        remote_desktop.disconnect();
        shutdown.store(true, Ordering::Release);
        server.join().unwrap();
    }

    #[test]
    fn open_terminal_isolates_remote_desktop_and_local_desktop_env() {
        use crate::daemon::WakuBackend;
        use crate::persistence::StateStore;
        use crate::settings::DaemonSettingsStore;

        let root = std::env::temp_dir().join(format!("waku-term-scope-{}", Uuid::new_v4()));
        let cli_bin = root.join("shim-bin");
        std::fs::create_dir_all(&cli_bin).unwrap();
        let backend = WakuBackend::new(
            DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
            StateStore::daemon(root.join("app.db")),
        )
        .unwrap()
        .with_cli_bin_dir(Some(cli_bin.clone()));
        #[cfg(unix)]
        let backend = backend.with_terminal_shell(alacritty_terminal::tty::Shell::new(
            "/bin/sh".into(),
            vec![],
        ));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                Arc::new(backend),
                stop,
                ServerOptions::default(),
            )
            .unwrap()
        });

        let desktop = DaemonClient::connect_with_identity(
            &address,
            "secret".into(),
            Vec::new(),
            ClientKind::Desktop,
            Some(1234),
        )
        .unwrap();
        let remote_desktop = DaemonClient::connect_with_identity(
            &address,
            "secret".into(),
            Vec::new(),
            ClientKind::RemoteDesktop,
            None,
        )
        .unwrap();

        let local_id = Uuid::new_v4();
        let remote_id = Uuid::new_v4();
        let local_events = desktop.subscribe(local_id, local_id);
        let remote_events = remote_desktop.subscribe(remote_id, remote_id);

        desktop
            .request(
                local_id,
                local_id,
                Command::OpenTerminal {
                    cwd: root.clone(),
                    cols: 240,
                    rows: 24,
                    colors: None,
                },
            )
            .unwrap();
        remote_desktop
            .request(
                remote_id,
                remote_id,
                Command::OpenTerminal {
                    cwd: root.clone(),
                    cols: 240,
                    rows: 24,
                    colors: None,
                },
            )
            .unwrap();

        let (probe_cmd, local_marker, remote_marker) = if cfg!(windows) {
            (
                "cmd /d /c \"echo path=[%PATH%] & if defined WAKU_OPEN_SCOPE (echo scope=[%WAKU_OPEN_SCOPE%]) else (echo local^_only)\"\r",
                b"local_only".as_slice(),
                b"scope=[remote]".as_slice(),
            )
        } else {
            (
                "printf 'path=[%s] scope=[%s]\\n' \"$PATH\" \"$WAKU_OPEN_SCOPE\"\r",
                b"scope=[]".as_slice(),
                b"scope=[remote]".as_slice(),
            )
        };
        desktop
            .request(
                local_id,
                local_id,
                Command::WriteTerminal {
                    data: probe_cmd.as_bytes().to_vec(),
                },
            )
            .unwrap();
        remote_desktop
            .request(
                remote_id,
                remote_id,
                Command::WriteTerminal {
                    data: probe_cmd.as_bytes().to_vec(),
                },
            )
            .unwrap();

        wait_for_terminal_marker(&local_events, local_marker, Duration::from_secs(30));
        let local_snap = desktop
            .request(local_id, local_id, Command::AttachTerminal { after: None, colors: None })
            .unwrap();
        let ResponsePayload::TerminalOutput { snapshot: local_snap } = local_snap else {
            panic!("missing local snapshot");
        };
        let local_text = String::from_utf8_lossy(&local_snap.data);
        assert!(
            !local_text.contains(cli_bin.to_string_lossy().as_ref()),
            "local terminal unexpectedly got cli_bin_dir: {local_text}"
        );

        wait_for_terminal_marker(&remote_events, remote_marker, Duration::from_secs(30));
        let remote_snap = remote_desktop
            .request(remote_id, remote_id, Command::AttachTerminal { after: None, colors: None })
            .unwrap();
        let ResponsePayload::TerminalOutput {
            snapshot: remote_snap,
        } = remote_snap
        else {
            panic!("missing remote snapshot");
        };
        let remote_text = String::from_utf8_lossy(&remote_snap.data);
        assert!(
            remote_text.contains(cli_bin.to_string_lossy().as_ref()),
            "remote terminal missing cli_bin_dir: {remote_text}"
        );

        desktop.request(local_id, local_id, Command::CloseTerminal).unwrap();
        remote_desktop
            .request(remote_id, remote_id, Command::CloseTerminal)
            .unwrap();
        desktop.disconnect();
        remote_desktop.disconnect();
        shutdown.store(true, Ordering::Release);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn is_loopback_addr_handles_ipv4_ipv6_and_mapped_addresses() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
        assert!(is_loopback_addr(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            8080
        )));
        assert!(is_loopback_addr(SocketAddr::new(
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            8080
        )));
        assert!(is_loopback_addr(SocketAddr::new(
            IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
            8080
        )));
        assert!(!is_loopback_addr(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
            8080
        )));
        assert!(!is_loopback_addr(SocketAddr::new(
            IpAddr::V6(Ipv4Addr::new(10, 0, 0, 5).to_ipv6_mapped()),
            8080
        )));
    }

    #[cfg(unix)]
    #[test]
    fn terminal_output_is_scoped_away_from_unattached_web_clients() {
        let root = std::env::temp_dir().join(format!("waku-term-scope-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let backend = Arc::new(
            crate::daemon::WakuBackend::new(
                DaemonSettingsStore::open(root.join("settings.json")).unwrap(),
                crate::persistence::StateStore::daemon(root.join("app.db")),
            )
            .unwrap(),
        );
        let server = std::thread::spawn(move || {
            serve(listener, "secret".into(), backend, stop, ServerOptions::default()).unwrap();
        });

        let desktop = DaemonClient::connect_with_identity(
            &address.to_string(),
            "secret".into(),
            Vec::new(),
            ClientKind::Desktop,
            Some(100),
        )
        .unwrap();
        let web = DaemonClient::connect_with_identity(
            &address.to_string(),
            "secret".into(),
            Vec::new(),
            ClientKind::Web,
            None,
        )
        .unwrap();
        let term_id = Uuid::new_v4();
        let desktop_rx = desktop.subscribe(term_id, term_id);
        let web_rx = web.subscribe(term_id, term_id);

        desktop
            .request(
                term_id,
                term_id,
                Command::OpenTerminal {
                    cwd: root.clone(),
                    cols: 80,
                    rows: 24,
                    colors: None,
                },
            )
            .unwrap();
        let marker = format!("waku-scope-{}", &term_id.to_string()[..8]);
        desktop
            .request(
                term_id,
                term_id,
                Command::WriteTerminal {
                    data: format!("printf '%s\\n' '{marker}'\r").into_bytes(),
                },
            )
            .unwrap();
        wait_for_terminal_marker(&desktop_rx, marker.as_bytes(), Duration::from_secs(10));
        assert!(
            web_rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "unattached Web client should not receive terminalOutput from Desktop terminal"
        );

        desktop.request(term_id, term_id, Command::CloseTerminal).unwrap();
        desktop.disconnect();
        web.disconnect();
        shutdown.store(true, Ordering::Release);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn broadcast_open_workspace_delivers_only_to_latest_matching_desktop() {
        let hub = Arc::new(Hub::default());
        let (tx1, rx1) = unbounded();
        let (tx2, rx2) = unbounded();
        let (tx_cli, _rx_cli) = unbounded();
        hub.subscribe(
            &[],
            Subscriber::with_identity(tx1, ClientKind::RemoteDesktop, None).0,
        );
        hub.subscribe(
            &[],
            Subscriber::with_identity(tx2, ClientKind::RemoteDesktop, None).0,
        );
        let cli_id = hub.subscribe(
            &[],
            Subscriber::with_identity(tx_cli, ClientKind::RemoteCli, None).0,
        );

        let (delivered, _) =
            hub.broadcast_open_workspace(cli_id, Some("/srv/repo".into()), None);
        assert!(delivered);
        assert!(matches!(
            rx2.recv_timeout(Duration::from_millis(200)),
            Ok(ServerMessage::OpenWorkspace { .. })
        ));
        assert!(
            rx1.recv_timeout(Duration::from_millis(100)).is_err(),
            "older RemoteDesktop subscriber should not receive duplicate OpenWorkspace"
        );
    }

    #[test]
    fn respond_and_respond_user_input_emit_resolved_events() {
        use waku_protocol::model::{DriverEvent, ProviderKind};
        struct DummyControl;
        impl crate::driver::DriverControl for DummyControl {
            fn prompt(&self, _prompt: String) {}
            fn cancel(&self) {}
            fn respond(&self, _request_id: String, _option_id: String) {}
            fn rollback(&self, _turns: usize) -> anyhow::Result<Option<crate::model::ProviderResumeCursor>> {
                Ok(None)
            }
            fn fork(&self, _turns_to_remove: usize) -> anyhow::Result<crate::model::ProviderResumeCursor> {
                unreachable!()
            }
        }
        let dir = std::env::temp_dir().join(format!("waku-daemon-resolve-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let backend = crate::daemon::WakuBackend::new(
            crate::settings::DaemonSettingsStore::open(dir.join("settings.json")).unwrap(),
            crate::persistence::StateStore::daemon(dir.join("state.db")),
        )
        .unwrap();
        let hub = Arc::new(Hub::default());
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        backend.insert_test_session(
            session_id,
            runtime_id,
            ProviderKind::Codex,
            None,
            crate::driver::DriverHandle::from_control(Arc::new(DummyControl)),
        );
        let _ = DriverEvent::PermissionResolved {
            request_id: String::new(),
        };
        hub.begin_runtime(session_id, runtime_id);
        let (tx, rx) = unbounded();
        hub.subscribe(&[], Subscriber::new(tx).0);

        backend
            .handle(
                Request {
                    request_id: Uuid::new_v4(),
                    session_id,
                    runtime_id,
                    command: Command::Respond {
                        request_id: "perm-99".into(),
                        option_id: "allowOnce".into(),
                    },
                },
                hub.event_sink(session_id, runtime_id),
            )
            .unwrap();
        backend
            .handle(
                Request {
                    request_id: Uuid::new_v4(),
                    session_id,
                    runtime_id,
                    command: Command::RespondUserInput {
                        request_id: "ask-42".into(),
                        answers: vec![],
                    },
                },
                hub.event_sink(session_id, runtime_id),
            )
            .unwrap();

        let kinds: Vec<String> = rx
            .try_iter()
            .filter_map(|msg| match msg {
                ServerMessage::Event(ev) => Some(ev.event.kind),
                _ => None,
            })
            .collect();
        assert!(kinds.contains(&"permissionResolved".to_string()), "{kinds:?}");
        assert!(kinds.contains(&"userInputResolved".to_string()), "{kinds:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_rearming_commands_do_not_pin_mailbox_worker_or_rearm_idle_hub_runtime() {
        let dir = std::env::temp_dir().join(format!("waku-mailbox-rearm-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let backend = Arc::new(
            crate::daemon::WakuBackend::new(
                crate::settings::DaemonSettingsStore::open(dir.join("settings.json")).unwrap(),
                crate::persistence::StateStore::daemon(dir.join("state.db")),
            )
            .unwrap(),
        );
        struct DummyControl;
        impl crate::driver::DriverControl for DummyControl {
            fn prompt(&self, _prompt: String) {}
            fn steer(&self, _prompt: String) {}
            fn cancel(&self) {}
            fn respond(&self, _request_id: String, _option_id: String) {}
            fn respond_user_input(
                &self,
                _request_id: String,
                _answers: Vec<crate::model::UserInputAnswer>,
            ) {
            }
            fn apply_options(&self, _options: crate::driver::SessionOptions) -> bool {
                false
            }
            fn rollback(
                &self,
                _turns: usize,
            ) -> anyhow::Result<Option<crate::model::ProviderResumeCursor>> {
                Ok(None)
            }
            fn fork(&self, _turns_to_remove: usize) -> anyhow::Result<crate::model::ProviderResumeCursor> {
                Ok(crate::model::ProviderResumeCursor::Codex {
                    thread_id: "forked".into(),
                })
            }
        }
        let hub = Arc::new(Hub::default());
        let dispatcher = Arc::new(RequestDispatcher::new(backend.clone(), hub.clone()));
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        backend.insert_test_session(
            session_id,
            runtime_id,
            ProviderKind::Codex,
            None,
            crate::driver::DriverHandle::from_control(Arc::new(DummyControl)),
        );
        let (tx, _rx) = unbounded();
        let subscriber_id = hub.subscribe(&[], Subscriber::new(tx).0);
        let (resp_tx, resp_rx) = unbounded();
        dispatcher.dispatch(
            Request {
                request_id: Uuid::new_v4(),
                session_id,
                runtime_id,
                command: Command::Rollback { turns: 0 },
            },
            resp_tx,
            subscriber_id,
        );
        let response = resp_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            response,
            ServerMessage::Response {
                outcome: ResponseOutcome::Ok { .. },
                ..
            }
        ));
        // Mailbox must retire without re-arming the Hub when it wasn't active.
        let deadline = Instant::now() + Duration::from_secs(2);
        while dispatcher.runtime_mailboxes.lock().contains_key(&session_id) {
            assert!(Instant::now() < deadline, "mailbox worker leaked on Rollback");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!hub.state.lock().active_runtimes.contains_key(&session_id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shutdown_succeeds_while_daemon_replays_large_event_journal() {
        struct ReplayBurstBackend;

        impl Backend for ReplayBurstBackend {
            fn handle(&self, request: Request, events: EventSink) -> anyhow::Result<ResponsePayload> {
                match request.command {
                    Command::Start { .. } => {
                        let payload = "x".repeat(2048);
                        for index in 0..400 {
                            events.send(WireDriverEvent::new(
                                "textDelta",
                                json!(format!("{index}:{payload}")),
                            ))?;
                        }
                        Ok(ResponsePayload::Started {
                            supports_steer: true,
                        })
                    }
                    _ => Ok(ResponsePayload::Ack),
                }
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                Arc::new(ReplayBurstBackend),
                server_shutdown,
                ServerOptions {
                    allow_shutdown: true,
                    ..ServerOptions::default()
                },
            )
            .unwrap();
        });

        let producer = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        producer
            .request(
                session_id,
                runtime_id,
                Command::Start {
                    options: WireDriverStartOptions {
                        provider: "codex".into(),
                        binary: PathBuf::from("codex"),
                        cwd: PathBuf::from("."),
                        mode: "fullAccess".into(),
                        model: None,
                        reasoning_effort: None,
                        service_tier: None,
                        context_window: None,
                        agent_preset: None,
                        computer_use_enabled: false,
                        provider_cursor: None,
                        config_dir: None,
                    },
                },
            )
            .unwrap();
        producer.disconnect();

        let client = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        client.shutdown();
        drop(client);

        let deadline = Instant::now() + Duration::from_secs(5);
        while !shutdown.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "daemon did not observe ClientMessage::Shutdown while replaying journal"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        server.join().unwrap();
    }

    #[test]
    fn shutdown_preempts_large_replay_before_draining_entire_journal() {
        struct HugeReplayBackend;

        impl Backend for HugeReplayBackend {
            fn handle(
                &self,
                request: Request,
                events: EventSink,
            ) -> anyhow::Result<ResponsePayload> {
                match request.command {
                    Command::Start { .. } => {
                        let payload = "y".repeat(2048);
                        for index in 0..1000 {
                            events.send(WireDriverEvent::new(
                                "textDelta",
                                json!(format!("{index}:{payload}")),
                            ))?;
                        }
                        Ok(ResponsePayload::Started {
                            supports_steer: true,
                        })
                    }
                    _ => Ok(ResponsePayload::Ack),
                }
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        let server = std::thread::spawn(move || {
            serve(
                listener,
                "secret".into(),
                Arc::new(HugeReplayBackend),
                server_shutdown,
                ServerOptions {
                    allow_shutdown: true,
                    ..ServerOptions::default()
                },
            )
            .unwrap();
        });

        let producer = DaemonClient::connect(&address.to_string(), "secret".into()).unwrap();
        let session_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        producer
            .request(
                session_id,
                runtime_id,
                Command::Start {
                    options: WireDriverStartOptions {
                        provider: "codex".into(),
                        binary: PathBuf::from("codex"),
                        cwd: PathBuf::from("."),
                        mode: "fullAccess".into(),
                        model: None,
                        reasoning_effort: None,
                        service_tier: None,
                        context_window: None,
                        agent_preset: None,
                        computer_use_enabled: false,
                        provider_cursor: None,
                        config_dir: None,
                    },
                },
            )
            .unwrap();
        producer.disconnect();

        let (mut socket, _) =
            tungstenite::connect(format!("ws://{address}/v1")).expect("connect shutdown probe");
        write_json(
            &mut socket,
            &ClientMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                token: "secret".into(),
                client_id: Uuid::new_v4(),
                resume_from: Vec::new(),
                client_kind: ClientKind::Other,
                client_pid: None,
            },
        )
        .unwrap();
        let Message::Text(hello_text) = socket.read().unwrap() else {
            panic!("expected hello reply");
        };
        assert!(matches!(
            serde_json::from_str::<ServerMessage>(hello_text.as_ref()).unwrap(),
            ServerMessage::Hello { .. }
        ));
        write_json(&mut socket, &ClientMessage::Shutdown).unwrap();
        let _ = socket.flush();

        let mut replayed_before_shutdown = 0usize;
        let mut saw_shutting_down = false;
        while let Ok(message) = socket.read() {
            if let Message::Text(text) = message {
                match serde_json::from_str::<ServerMessage>(text.as_ref()).unwrap() {
                    ServerMessage::ShuttingDown => {
                        saw_shutting_down = true;
                        break;
                    }
                    ServerMessage::Event(_) => {
                        replayed_before_shutdown += 1;
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_shutting_down, "expected ShuttingDown acknowledgement");
        assert!(
            replayed_before_shutdown < 500,
            "server should observe Shutdown between outgoing batches, but replayed {replayed_before_shutdown} events first"
        );
        assert!(shutdown.load(Ordering::Acquire));
        server.join().unwrap();
    }
}
