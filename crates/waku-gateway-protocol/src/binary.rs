//! Binary WebSocket frame codec for high-throughput terminal output streams.
//!
//! Frame layout (fixed 42-byte big-endian header + raw PTY bytes):
//! - Byte `0`: `version: u8` (`1`)
//! - Byte `1`: `kind: u8` (`1` = `TerminalOutput`)
//! - Bytes `2..18`: `session_id: [u8; 16]`
//! - Bytes `18..34`: `runtime_id: [u8; 16]`
//! - Bytes `34..42`: `offset: u64` (big-endian; end byte offset of this chunk)
//! - Bytes `42..`: `raw_bytes: &[u8]`

use thiserror::Error;
use uuid::Uuid;

/// Fixed byte length of the binary WebSocket frame header.
pub const BINARY_FRAME_HEADER_LEN: usize = 42;

/// Binary frame wire format version 1.
pub const BINARY_FRAME_VERSION_1: u8 = 1;

/// Frame kind byte for coalesced raw terminal output chunks.
pub const BINARY_FRAME_KIND_TERMINAL_OUTPUT: u8 = 1;

/// Kind of binary WebSocket frame carried over `/ws`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum BinaryFrameKind {
    TerminalOutput = BINARY_FRAME_KIND_TERMINAL_OUTPUT,
}

impl TryFrom<u8> for BinaryFrameKind {
    type Error = BinaryFrameError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            BINARY_FRAME_KIND_TERMINAL_OUTPUT => Ok(Self::TerminalOutput),
            other => Err(BinaryFrameError::UnknownKind(other)),
        }
    }
}

/// Decoded zero-copy terminal output frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalOutputFrame<'a> {
    pub session_id: Uuid,
    pub runtime_id: Uuid,
    /// End byte offset of `data` in the terminal's monotonic output stream.
    pub offset: u64,
    pub data: &'a [u8],
}

impl<'a> TerminalOutputFrame<'a> {
    /// Start byte offset of this chunk (`offset - data.len()`), or `None` if
    /// `data.len()` exceeds `offset`.
    pub fn start_offset(&self) -> Option<u64> {
        self.offset.checked_sub(self.data.len() as u64)
    }
}

/// Decoded zero-copy binary WebSocket frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BinaryFrame<'a> {
    TerminalOutput(TerminalOutputFrame<'a>),
}

/// Errors returned while decoding a binary WebSocket frame.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum BinaryFrameError {
    #[error("binary frame too short: expected at least {expected} bytes, got {actual}")]
    TruncatedHeader { expected: usize, actual: usize },
    #[error("unsupported binary frame version: {0}")]
    UnsupportedVersion(u8),
    #[error("unknown binary frame kind: {0}")]
    UnknownKind(u8),
}

/// Encode a coalesced terminal output chunk into a new binary WebSocket frame.
pub fn encode_terminal_output(
    session_id: Uuid,
    runtime_id: Uuid,
    offset: u64,
    data: &[u8],
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(BINARY_FRAME_HEADER_LEN + data.len());
    encode_terminal_output_into(session_id, runtime_id, offset, data, &mut buf);
    buf
}

/// Append a binary terminal output frame to `out`.
pub fn encode_terminal_output_into(
    session_id: Uuid,
    runtime_id: Uuid,
    offset: u64,
    data: &[u8],
    out: &mut Vec<u8>,
) {
    out.reserve(BINARY_FRAME_HEADER_LEN + data.len());
    out.push(BINARY_FRAME_VERSION_1);
    out.push(BinaryFrameKind::TerminalOutput as u8);
    out.extend_from_slice(session_id.as_bytes());
    out.extend_from_slice(runtime_id.as_bytes());
    out.extend_from_slice(&offset.to_be_bytes());
    out.extend_from_slice(data);
}

/// Decode a binary WebSocket frame without copying its payload bytes.
pub fn decode_binary_frame(frame: &[u8]) -> Result<BinaryFrame<'_>, BinaryFrameError> {
    if frame.len() < BINARY_FRAME_HEADER_LEN {
        return Err(BinaryFrameError::TruncatedHeader {
            expected: BINARY_FRAME_HEADER_LEN,
            actual: frame.len(),
        });
    }

    let version = frame[0];
    if version != BINARY_FRAME_VERSION_1 {
        return Err(BinaryFrameError::UnsupportedVersion(version));
    }

    let kind = BinaryFrameKind::try_from(frame[1])?;

    let session_bytes: [u8; 16] = frame[2..18]
        .try_into()
        .expect("slice length checked against BINARY_FRAME_HEADER_LEN");
    let runtime_bytes: [u8; 16] = frame[18..34]
        .try_into()
        .expect("slice length checked against BINARY_FRAME_HEADER_LEN");
    let offset_bytes: [u8; 8] = frame[34..42]
        .try_into()
        .expect("slice length checked against BINARY_FRAME_HEADER_LEN");

    let session_id = Uuid::from_bytes(session_bytes);
    let runtime_id = Uuid::from_bytes(runtime_bytes);
    let offset = u64::from_be_bytes(offset_bytes);
    let data = &frame[BINARY_FRAME_HEADER_LEN..];

    match kind {
        BinaryFrameKind::TerminalOutput => Ok(BinaryFrame::TerminalOutput(TerminalOutputFrame {
            session_id,
            runtime_id,
            offset,
            data,
        })),
    }
}
