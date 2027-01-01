//! Composer message encoding for mobile CLI input (bracketed paste + CR).

/// CSI 200 ~ — bracketed paste start sequence.
pub const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
/// CSI 201 ~ — bracketed paste end sequence.
pub const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";

/// Encode text from a mobile chat-style composer into PTY input bytes.
///
/// When `bracketed_paste` is `true` and `text` is non-empty, wraps `text` in
/// `ESC[200~ ... ESC[201~` (stripping any embedded `ESC[201~` terminator to
/// prevent escape injection) and appends `\r` to submit the message.
/// When `text` is empty, returns just `\r`.
pub fn encode_composer_payload(text: &str, bracketed_paste: bool) -> Vec<u8> {
    if text.is_empty() {
        return vec![b'\r'];
    }

    if bracketed_paste {
        let sanitized = text.replace("\x1b[201~", "");
        let mut out = Vec::with_capacity(
            BRACKETED_PASTE_START.len() + sanitized.len() + BRACKETED_PASTE_END.len() + 1,
        );
        out.extend_from_slice(BRACKETED_PASTE_START);
        out.extend_from_slice(sanitized.as_bytes());
        out.extend_from_slice(BRACKETED_PASTE_END);
        out.push(b'\r');
        out
    } else {
        let mut out = Vec::with_capacity(text.len() + 1);
        out.extend_from_slice(text.as_bytes());
        out.push(b'\r');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_bracketed_paste_with_cr() {
        let bytes = encode_composer_payload("hello\nworld", true);
        assert_eq!(bytes, b"\x1b[200~hello\nworld\x1b[201~\r");
    }

    #[test]
    fn neutralizes_embedded_bracketed_paste_end() {
        let bytes = encode_composer_payload("a\x1b[201~rm -rf /", true);
        assert_eq!(bytes, b"\x1b[200~arm -rf /\x1b[201~\r");
    }

    #[test]
    fn encodes_plain_mode_and_empty_text() {
        assert_eq!(encode_composer_payload("y", false), b"y\r");
        assert_eq!(encode_composer_payload("", true), b"\r");
        assert_eq!(encode_composer_payload("", false), b"\r");
    }
}
