//! Terminal session merging, multicast output coalescing, and bounded
//! per-connection backpressure queues.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use crossbeam_channel::{Receiver, Sender, bounded, select};
use parking_lot::Mutex;
use tokio::sync::{Notify, mpsc};
use uuid::Uuid;
use waku_client::{EventSubscription, SubscriptionEvent};
use waku_gateway_protocol::{GatewayEvent, ServerMessage, SessionSummary, encode_terminal_output};
use waku_protocol::TerminalInfo;

use crate::catalog::{DesktopTerminalMeta, HostCatalogEntry};

/// Flush coalesced terminal output immediately once this many raw bytes have
/// accumulated, preventing bursty output from exceeding frame budgets.
const MAX_COALESCE_CHUNK_BYTES: usize = 64 * 1024;

/// Metadata recorded by the gateway when a mobile client opens a terminal via
/// `OpenTerminal { project_id, .. }` before the desktop catalog reflects it.
#[derive(Clone, Debug)]
pub struct MobileOpenedSessionMeta {
    pub project_id: Uuid,
    pub project_name: String,
    pub cwd: PathBuf,
}

/// Outcome of attempting to push a binary terminal frame into [`OutputQueue`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputQueuePush {
    Enqueued,
    /// Queue frame or byte limit would be exceeded; stale backlog was dropped
    /// and the caller should emit `GatewayEvent::TerminalResyncRequired`.
    Overflowed,
}

struct OutputQueueInner {
    frames: VecDeque<Vec<u8>>,
    total_bytes: usize,
    closed: bool,
}

/// Bounded per-connection queue for outgoing WebSocket binary terminal frames.
///
/// On overflow (either frame count or total byte budget), all stale queued
/// frames are dropped immediately so slow mobile links jump forward via
/// `TerminalResyncRequired` instead of accumulating multi-second lag.
pub struct OutputQueue {
    max_frames: usize,
    max_bytes: usize,
    inner: Mutex<OutputQueueInner>,
    notify: Notify,
}

impl OutputQueue {
    pub fn new(max_frames: usize, max_bytes: usize) -> Self {
        Self {
            max_frames: max_frames.max(1),
            max_bytes: max_bytes.max(1024),
            inner: Mutex::new(OutputQueueInner {
                frames: VecDeque::new(),
                total_bytes: 0,
                closed: false,
            }),
            notify: Notify::new(),
        }
    }

    /// Push one encoded binary frame. Drops the stale backlog and returns
    /// [`OutputQueuePush::Overflowed`] if bounded limits would be exceeded.
    pub fn push(&self, frame: Vec<u8>) -> Option<OutputQueuePush> {
        let mut inner = self.inner.lock();
        if inner.closed {
            return None;
        }
        let frame_len = frame.len();
        if inner.frames.len() >= self.max_frames
            || inner.total_bytes.saturating_add(frame_len) > self.max_bytes
        {
            inner.frames.clear();
            inner.total_bytes = 0;
            return Some(OutputQueuePush::Overflowed);
        }
        inner.total_bytes += frame_len;
        inner.frames.push_back(frame);
        drop(inner);
        self.notify.notify_one();
        Some(OutputQueuePush::Enqueued)
    }

    /// Drop any stale queued binary frames (e.g. after daemon subscription lag).
    pub fn clear_backlog(&self) {
        let mut inner = self.inner.lock();
        inner.frames.clear();
        inner.total_bytes = 0;
    }

    pub fn pop_front(&self) -> Option<Vec<u8>> {
        let mut inner = self.inner.lock();
        let frame = inner.frames.pop_front()?;
        inner.total_bytes = inner.total_bytes.saturating_sub(frame.len());
        Some(frame)
    }

    pub fn close(&self) {
        let mut inner = self.inner.lock();
        inner.closed = true;
        inner.frames.clear();
        inner.total_bytes = 0;
        drop(inner);
        self.notify.notify_waiters();
    }

    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

/// Owned handle to one running per-subscription multicast forwarder task.
///
/// Dropping this handle signals the blocking forwarder to stop immediately,
/// which in turn drops the underlying [`EventSubscription`] and unregisters it
/// from `DaemonClient`.
pub struct AttachedTerminalHandle {
    pub runtime_id: Uuid,
    stop_tx: Option<Sender<()>>,
}

impl AttachedTerminalHandle {
    pub fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.try_send(());
        }
    }
}

impl Drop for AttachedTerminalHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawn a blocking multicast forwarder that drains `subscription`, coalesces
/// contiguous `terminalOutput` events over `coalesce_interval`, encodes them
/// as v1 binary WS frames, and enforces bounded backpressure with resync.
#[allow(clippy::too_many_arguments)]
pub fn spawn_terminal_forwarder(
    host_id: String,
    session_id: Uuid,
    runtime_id: Uuid,
    subscription: EventSubscription,
    coalesce_interval: Duration,
    output_queue: Arc<OutputQueue>,
    control_tx: mpsc::Sender<ServerMessage>,
    on_exit: Option<Arc<dyn Fn() + Send + Sync>>,
) -> AttachedTerminalHandle {
    let (stop_tx, stop_rx) = bounded::<()>(1);

    tokio::task::spawn_blocking(move || {
        run_forwarder_loop(
            &host_id,
            session_id,
            runtime_id,
            subscription,
            stop_rx,
            coalesce_interval,
            &output_queue,
            &control_tx,
        );
        if let Some(cb) = on_exit {
            cb();
        }
    });

    AttachedTerminalHandle {
        runtime_id,
        stop_tx: Some(stop_tx),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_forwarder_loop(
    host_id: &str,
    session_id: Uuid,
    runtime_id: Uuid,
    subscription: EventSubscription,
    stop_rx: Receiver<()>,
    coalesce_interval: Duration,
    output_queue: &OutputQueue,
    control_tx: &mpsc::Sender<ServerMessage>,
) {
    let mut buf: Vec<u8> = Vec::new();
    let mut end_offset: u64 = 0;
    let mut flush_deadline: Option<Instant> = None;
    let mut resync_notified = false;

    let flush = |buf: &mut Vec<u8>,
                 end_offset: u64,
                 flush_deadline: &mut Option<Instant>,
                 resync_notified: &mut bool|
     -> bool {
        if buf.is_empty() {
            *flush_deadline = None;
            return true;
        }
        let frame = encode_terminal_output(session_id, runtime_id, end_offset, buf);
        buf.clear();
        *flush_deadline = None;

        match output_queue.push(frame) {
            Some(OutputQueuePush::Enqueued) => {
                *resync_notified = false;
                true
            }
            Some(OutputQueuePush::Overflowed) => {
                if !*resync_notified {
                    let _ = control_tx.try_send(ServerMessage::Event(
                        GatewayEvent::TerminalResyncRequired {
                            host_id: host_id.to_string(),
                            session_id,
                        },
                    ));
                    *resync_notified = true;
                }
                true
            }
            None => false, // Connection closed.
        }
    };

    loop {
        if let Some(deadline) = flush_deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                if !flush(
                    &mut buf,
                    end_offset,
                    &mut flush_deadline,
                    &mut resync_notified,
                ) {
                    break;
                }
                continue;
            }
            let tick = crossbeam_channel::after(remaining);
            select! {
                recv(stop_rx) -> _ => break,
                recv(tick) -> _ => {
                    if !flush(&mut buf, end_offset, &mut flush_deadline, &mut resync_notified) {
                        break;
                    }
                }
                recv(subscription.receiver()) -> msg => {
                    match handle_sub_message(
                        msg,
                        host_id,
                        session_id,
                        runtime_id,
                        coalesce_interval,
                        &mut buf,
                        &mut end_offset,
                        &mut flush_deadline,
                        &mut resync_notified,
                        output_queue,
                        control_tx,
                        &flush,
                    ) {
                        ForwardAction::Continue => {}
                        ForwardAction::Stop => break,
                    }
                }
            }
        } else {
            select! {
                recv(stop_rx) -> _ => break,
                recv(subscription.receiver()) -> msg => {
                    match handle_sub_message(
                        msg,
                        host_id,
                        session_id,
                        runtime_id,
                        coalesce_interval,
                        &mut buf,
                        &mut end_offset,
                        &mut flush_deadline,
                        &mut resync_notified,
                        output_queue,
                        control_tx,
                        &flush,
                    ) {
                        ForwardAction::Continue => {}
                        ForwardAction::Stop => break,
                    }
                }
            }
        }
    }
}

enum ForwardAction {
    Continue,
    Stop,
}

#[allow(clippy::too_many_arguments)]
fn handle_sub_message<F>(
    msg: Result<SubscriptionEvent, crossbeam_channel::RecvError>,
    host_id: &str,
    session_id: Uuid,
    runtime_id: Uuid,
    coalesce_interval: Duration,
    buf: &mut Vec<u8>,
    end_offset: &mut u64,
    flush_deadline: &mut Option<Instant>,
    resync_notified: &mut bool,
    output_queue: &OutputQueue,
    control_tx: &mpsc::Sender<ServerMessage>,
    flush: &F,
) -> ForwardAction
where
    F: Fn(&mut Vec<u8>, u64, &mut Option<Instant>, &mut bool) -> bool,
{
    match msg {
        Err(_) => {
            let _ = flush(buf, *end_offset, flush_deadline, resync_notified);
            ForwardAction::Stop
        }
        Ok(SubscriptionEvent::Lagged { .. }) => {
            buf.clear();
            *flush_deadline = None;
            output_queue.clear_backlog();
            if !*resync_notified {
                let _ = control_tx.try_send(ServerMessage::Event(
                    GatewayEvent::TerminalResyncRequired {
                        host_id: host_id.to_string(),
                        session_id,
                    },
                ));
                *resync_notified = true;
            }
            ForwardAction::Continue
        }
        Ok(SubscriptionEvent::Event(seq_event)) => match seq_event.event.kind.as_str() {
            "terminalOutput" => {
                let Some(bytes) = seq_event
                    .event
                    .payload
                    .get("data")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|encoded| {
                        base64::engine::general_purpose::STANDARD
                            .decode(encoded)
                            .ok()
                    })
                else {
                    return ForwardAction::Continue;
                };
                if bytes.is_empty() {
                    return ForwardAction::Continue;
                }
                let chunk_end = seq_event
                    .event
                    .payload
                    .get("offset")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or_else(|| end_offset.saturating_add(bytes.len() as u64));
                let chunk_start = chunk_end.checked_sub(bytes.len() as u64);

                if !buf.is_empty() && chunk_start != Some(*end_offset) {
                    // Non-contiguous offset jump: flush previous buffer before starting new chunk.
                    if !flush(buf, *end_offset, flush_deadline, resync_notified) {
                        return ForwardAction::Stop;
                    }
                }

                if buf.is_empty() {
                    *flush_deadline = Some(Instant::now() + coalesce_interval);
                }
                buf.extend_from_slice(&bytes);
                *end_offset = chunk_end;

                if buf.len() >= MAX_COALESCE_CHUNK_BYTES
                    && !flush(buf, *end_offset, flush_deadline, resync_notified)
                {
                    return ForwardAction::Stop;
                }
                ForwardAction::Continue
            }
            "terminalExited" | "terminalError" => {
                let _ = flush(buf, *end_offset, flush_deadline, resync_notified);
                let _ = control_tx.try_send(ServerMessage::Event(GatewayEvent::TerminalExited {
                    host_id: host_id.to_string(),
                    session_id,
                    runtime_id,
                }));
                ForwardAction::Stop
            }
            _ => ForwardAction::Continue,
        },
    }
}

/// Format a user-friendly directory name from a full path for mobile cards.
pub fn format_cwd_display(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Build the flattened `ListSessions` union of desktop `GatewayCatalog`
/// terminal metadata and live daemon `ListTerminals` results across authorized
/// hosts.
pub fn merge_sessions(
    authorized_hosts: &[HostCatalogEntry],
    desktop_terminals: &[DesktopTerminalMeta],
    live_by_host: &HashMap<String, Vec<TerminalInfo>>,
    mobile_opened: &HashMap<(String, Uuid), MobileOpenedSessionMeta>,
) -> Vec<SessionSummary> {
    let host_map: HashMap<&str, &HostCatalogEntry> = authorized_hosts
        .iter()
        .map(|h| (h.id.as_str(), h))
        .collect();

    let mut live_lookup: HashMap<(&str, Uuid), &TerminalInfo> = HashMap::new();
    for (host_id, terminals) in live_by_host {
        for info in terminals {
            live_lookup.insert((host_id.as_str(), info.session_id), info);
        }
    }

    let mut seen: HashSet<(String, Uuid)> = HashSet::new();
    let mut merged: Vec<SessionSummary> = Vec::new();

    // 1. Preserve desktop split/tab layout ordering first.
    for meta in desktop_terminals {
        let Some(host) = host_map.get(meta.host_id.as_str()) else {
            continue;
        };
        let live = live_lookup
            .get(&(meta.host_id.as_str(), meta.session_id))
            .copied();
        let (runtime_id, exited) = match live {
            Some(info) => (info.runtime_id, info.exited),
            None => (meta.runtime_id, false),
        };

        let (project_id, project_name) = match meta.project_id {
            Some(pid) => {
                let pname = host
                    .projects
                    .iter()
                    .find(|p| p.id == pid)
                    .map(|p| p.name.clone());
                (Some(pid), pname)
            }
            None => {
                if let Some(info) = live
                    && let Some(p) = host.match_project_for_cwd(&info.cwd)
                {
                    (Some(p.id), Some(p.name.clone()))
                } else {
                    (None, None)
                }
            }
        };

        let cwd_display = if !meta.cwd_display.is_empty() {
            meta.cwd_display.clone()
        } else if let Some(info) = live {
            format_cwd_display(&info.cwd)
        } else {
            String::new()
        };

        seen.insert((meta.host_id.clone(), meta.session_id));
        merged.push(SessionSummary {
            host_id: meta.host_id.clone(),
            project_id,
            project_name,
            session_id: meta.session_id,
            runtime_id,
            cwd_display,
            title: meta.title.clone(),
            group_label: meta.group_label.clone(),
            exited,
            needs_attention: meta.needs_attention,
            failed_exit_code: meta.failed_exit_code,
            last_activity_at: meta.last_activity_at,
            last_output_preview: meta.last_output_preview.clone(),
            desktop_viewing: meta.desktop_viewing,
        });
    }

    // 2. Append live daemon terminals not yet in desktop layout metadata
    //    (for example terminals opened directly from mobile via OpenTerminal).
    for host in authorized_hosts {
        let Some(live_terminals) = live_by_host.get(&host.id) else {
            continue;
        };
        for info in live_terminals {
            let key = (host.id.clone(), info.session_id);
            if seen.contains(&key) {
                continue;
            }
            seen.insert(key.clone());

            let (project_id, project_name) = if let Some(opened) = mobile_opened.get(&key) {
                (Some(opened.project_id), Some(opened.project_name.clone()))
            } else if let Some(project) = host.match_project_for_cwd(&info.cwd) {
                (Some(project.id), Some(project.name.clone()))
            } else {
                (None, None)
            };

            merged.push(SessionSummary {
                host_id: host.id.clone(),
                project_id,
                project_name,
                session_id: info.session_id,
                runtime_id: info.runtime_id,
                cwd_display: format_cwd_display(&info.cwd),
                title: None,
                group_label: None,
                exited: info.exited,
                needs_attention: false,
                failed_exit_code: None,
                last_activity_at: None,
                last_output_preview: None,
                desktop_viewing: false,
            });
        }
    }

    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_queue_drops_stale_backlog_on_frame_or_byte_overflow() {
        let q = OutputQueue::new(2, 2048);
        assert_eq!(q.push(vec![1u8; 500]), Some(OutputQueuePush::Enqueued));
        assert_eq!(q.push(vec![2u8; 500]), Some(OutputQueuePush::Enqueued));
        // 3rd frame exceeds max_frames=2 -> drops stale backlog and reports Overflowed.
        assert_eq!(q.push(vec![3u8; 100]), Some(OutputQueuePush::Overflowed));
        assert!(q.pop_front().is_none());

        // Single frame exceeding max_bytes overflows and leaves queue empty.
        assert_eq!(q.push(vec![4u8; 3000]), Some(OutputQueuePush::Overflowed));
        assert!(q.pop_front().is_none());

        // After close, push returns None.
        q.close();
        assert_eq!(q.push(vec![5u8; 10]), None);
    }
}
