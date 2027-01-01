//! Pure terminal stream tracker for resume offsets and byte-exact deduplication.
//!
//! End-offset semantics mirror `src/terminal.rs:1126-1143` and §4.4 of
//! `docs/mobile-remote-plan.md`:
//! - Each chunk carries `offset = end`, the monotonic byte offset immediately
//!   after the last byte of that chunk (`start = end.saturating_sub(len)`).
//! - `end <= last_offset` => duplicate, drop.
//! - `start > last_offset` => byte gap detected, trigger `AttachTerminal { after: Some(last_offset) }`.
//! - Otherwise slice `&data[(last_offset - start)..]`, emit to UI, advance `last_offset = end`.

use std::collections::HashMap;

use uuid::Uuid;
use waku_gateway_protocol::TerminalSnapshot;

/// Maximum buffered pre-snapshot or in-flight-resync binary frames per stream.
const MAX_PENDING_FRAMES_PER_STREAM: usize = 64;
/// Maximum total buffered bytes per stream while awaiting a snapshot/resync.
const MAX_PENDING_BYTES_PER_STREAM: usize = 512 * 1024;

/// Composite identity of an attached terminal stream.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct StreamKey {
    pub session_id: Uuid,
    pub runtime_id: Uuid,
}

impl StreamKey {
    pub fn new(session_id: Uuid, runtime_id: Uuid) -> Self {
        Self {
            session_id,
            runtime_id,
        }
    }
}

/// Request to issue an `AttachTerminal` command against the gateway.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResyncRequest {
    pub host_id: String,
    pub session_id: Uuid,
    pub runtime_id: Uuid,
    pub after: Option<u64>,
}

/// Outcome of feeding a live binary terminal output frame into [`TerminalStreamTracker`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BinaryChunkOutcome {
    /// Stream is not currently attached; frame ignored.
    Unattached,
    /// Frame was buffered because an initial snapshot or resync is still in flight.
    BufferedDuringResync,
    /// Frame was completely covered by `last_offset`; dropped without emitting.
    Duplicate,
    /// Contiguous bytes (possibly trimmed from a partial overlap) ready for the UI.
    Emit {
        host_id: String,
        session_id: Uuid,
        runtime_id: Uuid,
        offset: u64,
        data: Vec<u8>,
    },
    /// A byte gap was detected; caller should issue `AttachTerminal` using `request`.
    GapDetected { request: ResyncRequest },
}

/// Outcome of applying a [`TerminalSnapshot`] returned by `AttachTerminal`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotApplyOutcome {
    /// Effective snapshot bytes to deliver to the UI (dedup-sliced if `reset == false`
    /// and partially overlapping `last_offset`).
    pub data: Vec<u8>,
    /// Whether the UI must clear its terminal screen and resize to `cols x rows`.
    pub reset: bool,
    /// Stream offset after applying the snapshot.
    pub offset: u64,
    /// Any live binary frames that arrived while the snapshot was in flight and
    /// are now contiguous after the snapshot.
    pub drained_outputs: Vec<(u64, Vec<u8>)>,
    /// If draining buffered frames revealed another gap, caller should resync again.
    pub followup_resync: Option<ResyncRequest>,
}

#[derive(Clone, Debug)]
struct PendingFrame {
    offset: u64,
    data: Vec<u8>,
}

#[derive(Clone, Debug)]
struct StreamEntry {
    host_id: String,
    last_offset: Option<u64>,
    resync_in_flight: bool,
    pending_frames: Vec<PendingFrame>,
    pending_bytes: usize,
}

impl StreamEntry {
    fn new(host_id: String, initial_after: Option<u64>) -> Self {
        Self {
            host_id,
            last_offset: initial_after,
            resync_in_flight: true,
            pending_frames: Vec::new(),
            pending_bytes: 0,
        }
    }

    fn buffer_frame(&mut self, offset: u64, data: &[u8]) {
        if self.pending_frames.len() >= MAX_PENDING_FRAMES_PER_STREAM
            || self.pending_bytes.saturating_add(data.len()) > MAX_PENDING_BYTES_PER_STREAM
        {
            return;
        }
        self.pending_bytes += data.len();
        self.pending_frames.push(PendingFrame {
            offset,
            data: data.to_vec(),
        });
    }

    fn clear_pending(&mut self) {
        self.pending_frames.clear();
        self.pending_bytes = 0;
    }
}

/// Tracks attached terminal streams, their monotonic `last_offset`, and
/// byte-exact deduplication / gap detection state.
#[derive(Debug, Default)]
pub struct TerminalStreamTracker {
    streams: HashMap<StreamKey, StreamEntry>,
}

impl TerminalStreamTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register or refresh an attached terminal stream before sending `AttachTerminal`.
    ///
    /// Preserves an existing `last_offset` if `after` is `None` and the stream
    /// was already tracked; pass `reset_offset = true` when explicitly requesting
    /// a fresh full snapshot (`after: None`).
    pub fn begin_attach(
        &mut self,
        host_id: String,
        session_id: Uuid,
        runtime_id: Uuid,
        after: Option<u64>,
    ) {
        let key = StreamKey::new(session_id, runtime_id);
        match self.streams.get_mut(&key) {
            Some(entry) => {
                entry.host_id = host_id;
                if let Some(after_offset) = after {
                    entry.last_offset = Some(after_offset);
                }
                entry.resync_in_flight = true;
            }
            None => {
                self.streams.insert(key, StreamEntry::new(host_id, after));
            }
        }
    }

    /// Detach all streams matching `(host_id, session_id)`.
    pub fn detach_session(&mut self, host_id: &str, session_id: Uuid) -> bool {
        let before = self.streams.len();
        self.streams
            .retain(|key, entry| !(key.session_id == session_id && entry.host_id == host_id));
        self.streams.len() != before
    }

    /// Detach a specific `(session_id, runtime_id)` stream.
    pub fn detach_stream(&mut self, session_id: Uuid, runtime_id: Uuid) -> bool {
        self.streams
            .remove(&StreamKey::new(session_id, runtime_id))
            .is_some()
    }

    /// Current tracked `last_offset` for a stream, if attached.
    pub fn last_offset(&self, session_id: Uuid, runtime_id: Uuid) -> Option<u64> {
        self.streams
            .get(&StreamKey::new(session_id, runtime_id))
            .and_then(|entry| entry.last_offset)
    }

    /// Build `AttachTerminal` resume requests for all currently attached streams
    /// (used after WebSocket reconnect or mobile foreground resume).
    pub fn prepare_resume_all(&mut self) -> Vec<ResyncRequest> {
        let mut requests = Vec::with_capacity(self.streams.len());
        for (key, entry) in &mut self.streams {
            entry.resync_in_flight = true;
            entry.clear_pending();
            requests.push(ResyncRequest {
                host_id: entry.host_id.clone(),
                session_id: key.session_id,
                runtime_id: key.runtime_id,
                after: entry.last_offset,
            });
        }
        requests
    }

    /// Handle `GatewayEvent::TerminalResyncRequired { host_id, session_id }`.
    ///
    /// Per §4.4, immediately issues `AttachTerminal { after: None }` for every
    /// attached stream of that session so the client jumps to the latest screen.
    pub fn handle_resync_required(
        &mut self,
        host_id: &str,
        session_id: Uuid,
    ) -> Vec<ResyncRequest> {
        let mut requests = Vec::new();
        for (key, entry) in &mut self.streams {
            if key.session_id == session_id && entry.host_id == host_id {
                entry.resync_in_flight = true;
                entry.clear_pending();
                requests.push(ResyncRequest {
                    host_id: entry.host_id.clone(),
                    session_id: key.session_id,
                    runtime_id: key.runtime_id,
                    after: None,
                });
            }
        }
        requests
    }

    /// Mark an in-flight attach/resync as failed so future frames can retry if needed.
    pub fn mark_resync_failed(&mut self, session_id: Uuid, runtime_id: Uuid) {
        if let Some(entry) = self
            .streams
            .get_mut(&StreamKey::new(session_id, runtime_id))
        {
            entry.resync_in_flight = false;
            entry.clear_pending();
        }
    }

    /// Apply a [`TerminalSnapshot`] received in response to `AttachTerminal`.
    pub fn apply_snapshot(
        &mut self,
        host_id: &str,
        session_id: Uuid,
        runtime_id: Uuid,
        snapshot: &TerminalSnapshot,
    ) -> SnapshotApplyOutcome {
        let key = StreamKey::new(session_id, runtime_id);
        let entry = self
            .streams
            .entry(key)
            .or_insert_with(|| StreamEntry::new(host_id.to_string(), None));
        entry.host_id = host_id.to_string();
        entry.resync_in_flight = false;

        let effective_data = if snapshot.reset {
            entry.last_offset = Some(snapshot.offset);
            snapshot.data.clone()
        } else {
            match entry.last_offset {
                None => {
                    entry.last_offset = Some(snapshot.offset);
                    snapshot.data.clone()
                }
                Some(prev) => {
                    if snapshot.offset <= prev {
                        Vec::new()
                    } else if let Some(start) =
                        snapshot.offset.checked_sub(snapshot.data.len() as u64)
                    {
                        entry.last_offset = Some(snapshot.offset);
                        if start < prev {
                            let skip = (prev - start) as usize;
                            snapshot.data[skip..].to_vec()
                        } else {
                            snapshot.data.clone()
                        }
                    } else {
                        // Malformed incremental snapshot (`offset < data.len()`);
                        // take only the trailing `offset - prev` bytes to avoid duplicating.
                        let delta = (snapshot.offset - prev) as usize;
                        let start_idx = snapshot.data.len().saturating_sub(delta);
                        entry.last_offset = Some(snapshot.offset);
                        snapshot.data[start_idx..].to_vec()
                    }
                }
            }
        };

        let snapshot_offset = entry.last_offset.unwrap_or(snapshot.offset);
        let pending = std::mem::take(&mut entry.pending_frames);
        entry.pending_bytes = 0;

        let mut drained_outputs = Vec::new();
        let mut followup_resync = None;

        for frame in pending {
            match Self::apply_chunk_to_entry(key, entry, frame.offset, &frame.data) {
                BinaryChunkOutcome::Emit { offset, data, .. } => {
                    drained_outputs.push((offset, data));
                }
                BinaryChunkOutcome::GapDetected { request } => {
                    followup_resync = Some(request);
                    break;
                }
                BinaryChunkOutcome::Duplicate
                | BinaryChunkOutcome::BufferedDuringResync
                | BinaryChunkOutcome::Unattached => {}
            }
        }

        SnapshotApplyOutcome {
            data: effective_data,
            reset: snapshot.reset,
            offset: snapshot_offset,
            drained_outputs,
            followup_resync,
        }
    }

    /// Process a live binary terminal output chunk with end-offset deduplication.
    pub fn apply_binary_chunk(
        &mut self,
        session_id: Uuid,
        runtime_id: Uuid,
        end_offset: u64,
        data: &[u8],
    ) -> BinaryChunkOutcome {
        let key = StreamKey::new(session_id, runtime_id);
        let Some(entry) = self.streams.get_mut(&key) else {
            return BinaryChunkOutcome::Unattached;
        };

        if entry.resync_in_flight || entry.last_offset.is_none() {
            entry.buffer_frame(end_offset, data);
            return BinaryChunkOutcome::BufferedDuringResync;
        }

        Self::apply_chunk_to_entry(key, entry, end_offset, data)
    }

    fn apply_chunk_to_entry(
        key: StreamKey,
        entry: &mut StreamEntry,
        end_offset: u64,
        data: &[u8],
    ) -> BinaryChunkOutcome {
        let Some(last_offset) = entry.last_offset else {
            entry.buffer_frame(end_offset, data);
            return BinaryChunkOutcome::BufferedDuringResync;
        };

        if end_offset <= last_offset {
            return BinaryChunkOutcome::Duplicate;
        }

        let Some(start) = end_offset.checked_sub(data.len() as u64) else {
            // Malformed frame where `end_offset < data.len()`; request resync safely.
            entry.resync_in_flight = true;
            entry.clear_pending();
            return BinaryChunkOutcome::GapDetected {
                request: ResyncRequest {
                    host_id: entry.host_id.clone(),
                    session_id: key.session_id,
                    runtime_id: key.runtime_id,
                    after: Some(last_offset),
                },
            };
        };

        if start > last_offset {
            entry.resync_in_flight = true;
            entry.clear_pending();
            return BinaryChunkOutcome::GapDetected {
                request: ResyncRequest {
                    host_id: entry.host_id.clone(),
                    session_id: key.session_id,
                    runtime_id: key.runtime_id,
                    after: Some(last_offset),
                },
            };
        }

        let skip = (last_offset - start) as usize;
        let slice = &data[skip..];
        entry.last_offset = Some(end_offset);
        BinaryChunkOutcome::Emit {
            host_id: entry.host_id.clone(),
            session_id: key.session_id,
            runtime_id: key.runtime_id,
            offset: end_offset,
            data: slice.to_vec(),
        }
    }
}

#[cfg(test)]
mod tests {
    use waku_gateway_protocol::ResizeController;

    use super::*;

    fn snapshot(offset: u64, reset: bool, data: &[u8]) -> TerminalSnapshot {
        TerminalSnapshot {
            offset,
            reset,
            cols: 80,
            rows: 24,
            exited: false,
            controlled_by: ResizeController::Desktop,
            data: data.to_vec(),
        }
    }

    #[test]
    fn exact_continuation_and_duplicate_drop() {
        let mut tracker = TerminalStreamTracker::new();
        let session = Uuid::new_v4();
        let runtime = Uuid::new_v4();

        tracker.begin_attach("local".into(), session, runtime, None);
        let applied =
            tracker.apply_snapshot("local", session, runtime, &snapshot(5, true, b"hello"));
        assert!(applied.reset);
        assert_eq!(applied.offset, 5);
        assert_eq!(applied.data, b"hello");

        // Duplicate chunk completely <= last_offset
        assert_eq!(
            tracker.apply_binary_chunk(session, runtime, 5, b"hello"),
            BinaryChunkOutcome::Duplicate
        );
        assert_eq!(
            tracker.apply_binary_chunk(session, runtime, 3, b"hel"),
            BinaryChunkOutcome::Duplicate
        );

        // Exact continuation: start = 11 - 6 = 5 == last_offset
        assert_eq!(
            tracker.apply_binary_chunk(session, runtime, 11, b" world"),
            BinaryChunkOutcome::Emit {
                host_id: "local".into(),
                session_id: session,
                runtime_id: runtime,
                offset: 11,
                data: b" world".to_vec(),
            }
        );
        assert_eq!(tracker.last_offset(session, runtime), Some(11));
    }

    #[test]
    fn partial_overlap_slicing() {
        let mut tracker = TerminalStreamTracker::new();
        let session = Uuid::new_v4();
        let runtime = Uuid::new_v4();

        tracker.begin_attach("local".into(), session, runtime, None);
        tracker.apply_snapshot(
            "local",
            session,
            runtime,
            &snapshot(10, true, b"0123456789"),
        );

        // Chunk covers offsets 7..14 ("789abcd"); only "abcd" (offsets 10..14) must be emitted.
        let outcome = tracker.apply_binary_chunk(session, runtime, 14, b"789abcd");
        assert_eq!(
            outcome,
            BinaryChunkOutcome::Emit {
                host_id: "local".into(),
                session_id: session,
                runtime_id: runtime,
                offset: 14,
                data: b"abcd".to_vec(),
            }
        );
        assert_eq!(tracker.last_offset(session, runtime), Some(14));
    }

    #[test]
    fn byte_gap_detects_and_requests_resync_after_last_offset() {
        let mut tracker = TerminalStreamTracker::new();
        let session = Uuid::new_v4();
        let runtime = Uuid::new_v4();

        tracker.begin_attach("ssh-1".into(), session, runtime, None);
        tracker.apply_snapshot(
            "ssh-1",
            session,
            runtime,
            &snapshot(10, true, b"0123456789"),
        );

        // Chunk covers offsets 15..20 ("fghij"): gap between 10 and 15!
        let outcome = tracker.apply_binary_chunk(session, runtime, 20, b"fghij");
        assert_eq!(
            outcome,
            BinaryChunkOutcome::GapDetected {
                request: ResyncRequest {
                    host_id: "ssh-1".into(),
                    session_id: session,
                    runtime_id: runtime,
                    after: Some(10),
                }
            }
        );

        // Subsequent frames arriving while resync is in flight are buffered, not spamming resyncs.
        assert_eq!(
            tracker.apply_binary_chunk(session, runtime, 23, b"klm"),
            BinaryChunkOutcome::BufferedDuringResync
        );

        // Resync snapshot arrives covering 10..20 (`reset == false`).
        let resynced = tracker.apply_snapshot(
            "ssh-1",
            session,
            runtime,
            &snapshot(20, false, b"abcde_fghi"),
        );
        assert!(!resynced.reset);
        assert_eq!(resynced.offset, 20);
        assert_eq!(resynced.data, b"abcde_fghi");
        // Buffered frame 20..23 ("klm") is drained automatically!
        assert_eq!(resynced.drained_outputs, vec![(23, b"klm".to_vec())]);
        assert!(resynced.followup_resync.is_none());
        assert_eq!(tracker.last_offset(session, runtime), Some(23));
    }

    #[test]
    fn snapshot_reset_true_replaces_offset_even_if_lower_or_jumped() {
        let mut tracker = TerminalStreamTracker::new();
        let session = Uuid::new_v4();
        let runtime = Uuid::new_v4();

        tracker.begin_attach("local".into(), session, runtime, None);
        tracker.apply_snapshot("local", session, runtime, &snapshot(500, true, b"old"));

        // TerminalResyncRequired asks for after: None -> server sends reset: true at new offset.
        let reqs = tracker.handle_resync_required("local", session);
        assert_eq!(
            reqs,
            vec![ResyncRequest {
                host_id: "local".into(),
                session_id: session,
                runtime_id: runtime,
                after: None,
            }]
        );

        let rebuilt = tracker.apply_snapshot(
            "local",
            session,
            runtime,
            &snapshot(2_500_000, true, b"\x1b[2Jfresh-screen"),
        );
        assert!(rebuilt.reset);
        assert_eq!(rebuilt.offset, 2_500_000);
        assert_eq!(rebuilt.data, b"\x1b[2Jfresh-screen");
        assert_eq!(tracker.last_offset(session, runtime), Some(2_500_000));
    }

    #[test]
    fn pre_snapshot_live_frames_deduplicated_after_snapshot() {
        let mut tracker = TerminalStreamTracker::new();
        let session = Uuid::new_v4();
        let runtime = Uuid::new_v4();

        tracker.begin_attach("local".into(), session, runtime, None);

        // Live frames race ahead of the initial TerminalSnapshot RPC response.
        assert_eq!(
            tracker.apply_binary_chunk(session, runtime, 8, b"567"),
            BinaryChunkOutcome::BufferedDuringResync
        );
        assert_eq!(
            tracker.apply_binary_chunk(session, runtime, 12, b"89ab"),
            BinaryChunkOutcome::BufferedDuringResync
        );

        // Snapshot covers up to offset 10 -> first buffered frame (end=8) dropped,
        // second buffered frame (8..12) sliced to "ab" (10..12).
        let applied = tracker.apply_snapshot(
            "local",
            session,
            runtime,
            &snapshot(10, true, b"0123456789"),
        );
        assert_eq!(applied.drained_outputs, vec![(12, b"ab".to_vec())]);
        assert_eq!(tracker.last_offset(session, runtime), Some(12));
    }

    #[test]
    fn malformed_frame_with_end_less_than_len_triggers_resync_without_emit() {
        let mut tracker = TerminalStreamTracker::new();
        let session = Uuid::new_v4();
        let runtime = Uuid::new_v4();

        tracker.begin_attach("local".into(), session, runtime, None);
        tracker.apply_snapshot("local", session, runtime, &snapshot(3, true, b"abc"));

        // Malformed frame: last_offset (3) < end_offset (5) < data.len() (10).
        // Must NOT emit 7 bytes or advance last_offset; must trigger resync after 3.
        let outcome = tracker.apply_binary_chunk(session, runtime, 5, b"0123456789");
        assert_eq!(
            outcome,
            BinaryChunkOutcome::GapDetected {
                request: ResyncRequest {
                    host_id: "local".into(),
                    session_id: session,
                    runtime_id: runtime,
                    after: Some(3),
                }
            }
        );
        assert_eq!(tracker.last_offset(session, runtime), Some(3));
    }

    #[test]
    fn prepare_resume_all_preserves_last_offset() {
        let mut tracker = TerminalStreamTracker::new();
        let s1 = Uuid::new_v4();
        let r1 = Uuid::new_v4();

        tracker.begin_attach("local".into(), s1, r1, None);
        tracker.apply_snapshot("local", s1, r1, &snapshot(42, true, b"x"));

        let resumed = tracker.prepare_resume_all();
        assert_eq!(
            resumed,
            vec![ResyncRequest {
                host_id: "local".into(),
                session_id: s1,
                runtime_id: r1,
                after: Some(42),
            }]
        );
    }
}
