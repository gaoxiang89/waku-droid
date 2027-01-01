use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use crate::input::{InputEvent, TextInput};
use crate::ui::menu::{ContextMenuHandle, MenuItem, context_menu};
use crate::ui::text_field::TextField;
use crate::ui::tooltip::Tooltip;
use crate::ui::{ActivationExt, icon, icon_button};
use alacritty_terminal::event::{Event, EventListener, VoidListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{BidirectionalIterator, Dimensions, Grid, Scroll};
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point as TerminalPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};
use alacritty_terminal::term::{Config, Term, TermDamage, TermMode};
use alacritty_terminal::tty::{self, Shell};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use anyhow::{Context as _, Result};
use crossbeam_channel::{Receiver, Sender, unbounded};
use gpui::{
    Action, App, AppContext, Bounds, ClipboardEntry, ClipboardItem, Context, ElementInputHandler,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, FontFallbacks, FontStyle, FontWeight,
    Hsla, ImageFormat, InteractiveElement, IntoElement, KeyBinding, KeyContext, KeyDownEvent,
    KeyUpEvent, Keystroke, Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent,
    MouseExitEvent, MouseMoveEvent, MouseUpEvent, NoAction, ParentElement, Pixels, Point, Render,
    ScrollDelta, ScrollWheelEvent, SharedString, StatefulInteractiveElement, StrikethroughStyle,
    Styled, StyledText, Subscription, Task, TextRun, UTF16Selection, UnderlineStyle, Window,
    canvas, div, font, is_no_action, prelude::FluentBuilder, px, rgb,
};
use parking_lot::Mutex;

use crate::persistence::DEFAULT_RIGHT_PANEL_WIDTH;
use crate::theme::{Theme, sp};
use crate::ui::scrollbar::{self, ScrollbarState};
use waku_protocol::lexical_path;

/// Fallback advance width, used only until the font has been measured.
const TERMINAL_CELL_WIDTH: f32 = 7.8;
const TERMINAL_CELL_HEIGHT: f32 = 18.0;
const TERMINAL_FONT_SIZE: f32 = 12.5;

#[inline]
fn primary_modifier_pressed(modifiers: &Modifiers) -> bool {
    modifiers.secondary()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipboardPlatform {
    MacOs,
    Windows,
    Linux,
}

impl ClipboardPlatform {
    const CURRENT: Self = if cfg!(target_os = "macos") {
        Self::MacOs
    } else if cfg!(windows) {
        Self::Windows
    } else {
        Self::Linux
    };
}

#[inline]
fn terminal_clipboard_modifier_pressed(modifiers: &Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        modifiers.secondary() && !modifiers.control && !modifiers.alt
    } else {
        // Preserve Ctrl+C for SIGINT and follow Linux terminal convention.
        modifiers.control && modifiers.shift && !modifiers.alt && !modifiers.platform
    }
}

fn terminal_copy_shortcut_for(
    platform: ClipboardPlatform,
    keystroke: &Keystroke,
    has_selection: bool,
) -> bool {
    let modifiers = keystroke.modifiers;
    if modifiers.function || modifiers.alt {
        return false;
    }
    match platform {
        ClipboardPlatform::MacOs => {
            modifiers.platform
                && !modifiers.control
                && !modifiers.shift
                && keystroke.key.eq_ignore_ascii_case("c")
        }
        ClipboardPlatform::Windows | ClipboardPlatform::Linux => {
            if modifiers.platform {
                return false;
            }
            (modifiers.control
                && (modifiers.shift || has_selection)
                && keystroke.key.eq_ignore_ascii_case("c"))
                || (modifiers.control
                    && !modifiers.shift
                    && keystroke.key.eq_ignore_ascii_case("insert"))
        }
    }
}

fn terminal_paste_shortcut_for(platform: ClipboardPlatform, keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    if modifiers.function || modifiers.alt {
        return false;
    }
    match platform {
        ClipboardPlatform::MacOs => {
            modifiers.platform
                && !modifiers.control
                && !modifiers.shift
                && keystroke.key.eq_ignore_ascii_case("v")
        }
        ClipboardPlatform::Windows => {
            if modifiers.platform {
                return false;
            }
            (modifiers.control && keystroke.key.eq_ignore_ascii_case("v"))
                || (modifiers.shift
                    && !modifiers.control
                    && keystroke.key.eq_ignore_ascii_case("insert"))
        }
        ClipboardPlatform::Linux => {
            if modifiers.platform {
                return false;
            }
            (modifiers.control && modifiers.shift && keystroke.key.eq_ignore_ascii_case("v"))
                || (modifiers.shift
                    && !modifiers.control
                    && keystroke.key.eq_ignore_ascii_case("insert"))
        }
    }
}

const MAX_TERMINAL_PASTE_BYTES: usize = 16 * 1024 * 1024;
const TERMINAL_PASTE_CHUNK_BYTES: usize = 64 * 1024;
const TERMINAL_PADDING_X: f32 = 10.0;
const TERMINAL_PADDING_Y: f32 = 8.0;
const TERMINAL_TOOLBAR_HEIGHT: f32 = 34.0;
const TERMINAL_RECONNECTING_HEIGHT: f32 = 20.0;
const TERMINAL_MIN_COLUMNS: usize = 20;
const TERMINAL_MIN_ROWS: usize = 2;
/// Coding agents print long transcripts into the main screen, so keep more
/// than Alacritty's 10k default. Rows are allocated only as history fills.
const TERMINAL_SCROLLBACK_LINES: usize = 30_000;
const TERMINAL_CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(500);
const TERMINAL_CURSOR_BLINK_PAUSE: Duration = Duration::from_millis(300);
/// Minimum pointer movement before a single left click begins a selection,
/// keeping a 1-2px click jitter (such as a window-focusing click) from
/// selecting text and clobbering the clipboard under `copy_on_select`.
const TERMINAL_SELECTION_DRAG_THRESHOLD: f32 = 2.0;

/// Alacritty's default URL hint plus local file paths containing a slash.
/// Requiring a slash keeps ordinary dotted words from becoming links.
#[rustfmt::skip]
const TERMINAL_LINK_REGEX: &str = "((ipfs:|ipns:|magnet:|mailto:|gemini://|gopher://|https://|http://|news:|file:|git://|ssh:|ftp://)\
                                   [^\u{0000}-\u{001F}\u{007F}-\u{009F}<>\"\\s{-}\\^⟨⟩`\\\\]+|\
                                   ([A-Za-z]:[\\\\/]|/|~/|\\./|\\.\\./|\\.\\\\|\\.\\.\\\\|[A-Za-z0-9._@%+~-]+[/\\\\])\
                                   [^\u{0000}-\u{001F}\u{007F}-\u{009F}<>\"\\s{-}\\^⟨⟩`]+)";
const MAX_TERMINAL_LINK_SEARCH_LINES: i32 = 100;
/// A command that ran at least this long notifies when it finishes while the
/// terminal is not focused; shorter ones finished while the user watched.
const LONG_COMMAND_ATTENTION: Duration = Duration::from_secs(10);
/// Visible find highlights per frame; a screen of one-letter matches is
/// already unreadable past this.
const MAX_VISIBLE_SEARCH_MATCHES: usize = 2_000;
/// Give the renderer and PTY a chance to acquire the grid between search batches.
const TERMINAL_SEARCH_BATCH_CELLS: usize = 4_096;
const TERMINAL_SEARCH_RETRY_DELAY: Duration = Duration::from_millis(120);

/// Icon glyphs (nerd-font private-use codepoints) resolve through CoreText's
/// cascade rather than run splitting: JetBrains Mono itself keeps the
/// Powerline range it covers, everything else falls through to the bundled
/// symbols face registered in [`crate::assets::register_fonts`].
static TERMINAL_FONT_FALLBACKS: LazyLock<FontFallbacks> = LazyLock::new(|| {
    FontFallbacks::from_fonts(vec![crate::assets::SYMBOLS_FONT_FAMILY.to_owned()])
});

fn terminal_font() -> gpui::Font {
    let mut terminal_font = font("JetBrains Mono");
    if cfg!(target_os = "macos") {
        terminal_font.fallbacks = Some(TERMINAL_FONT_FALLBACKS.clone());
    }
    terminal_font
}

fn terminal_font_for_char(ch: char) -> gpui::Font {
    if cfg!(windows) && is_nerd_font_fallback_char(ch) {
        font(crate::assets::SYMBOLS_FONT_FAMILY)
    } else {
        terminal_font()
    }
}

fn is_nerd_font_fallback_char(ch: char) -> bool {
    let cp = ch as u32;
    if matches!(cp, 0xE0A0..=0xE0A3 | 0xE0B0..=0xE0D4) {
        return false;
    }
    matches!(
        cp,
        0x23FB..=0x23FE
            | 0x2665
            | 0x26A1
            | 0x2B58
            | 0xE000..=0xF8FF
            | 0xF0000..=0xFFFFD
            | 0x100000..=0x10FFFD
    )
}
enum TerminalUiEvent {
    Title(String),
    ResetTitle,
    WorkingDirectory(PathBuf),
    ClipboardStore(String),
    /// BEL, or an OSC 9 / OSC 777 desktop notification (`None` for BEL).
    Alert(Option<TerminalAlert>),
    /// An OSC 133 (or VS Code OSC 633) shell-integration mark.
    ShellMark(ShellMark),
    /// ConPTY asked for (`CSI ? 9001 h`) or released win32-input-mode.
    Win32InputMode(bool),
    /// Alternate screen exited without Win32 input mode, clearing leaked `?1004h`.
    ClearFocusMode,
    Exited,
    Failed(String),
}

/// A desktop notification a program asked for, as coding agents do when a
/// turn finishes or an approval is waiting.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TerminalAlert {
    title: Option<String>,
    body: String,
}

/// FinalTerm shell-integration marks (OSC 133, mirrored by VS Code's OSC
/// 633) that delimit a prompt, the typed command, and its output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellMark {
    PromptStart,
    CommandStart,
    CommandExecuted,
    /// The exit status, when the shell reported one.
    CommandFinished(Option<i32>),
}

/// What [`PtyOutputScanner`] found in a chunk of PTY output.
#[derive(Debug, PartialEq, Eq)]
enum PtyScanEvent {
    Alert(TerminalAlert),
    WorkingDirectory(PathBuf),
    ShellMark(ShellMark),
    Win32InputMode(bool),
    ClearFocusMode,
}

/// Finds what Alacritty's parser drops or keeps private in PTY output: OSC 9
/// (iTerm2) and OSC 777 (rxvt `notify`) notifications, OSC 7 / OSC 9;9
/// working directories, OSC 133 / 633 shell-integration marks, and ConPTY's
/// win32-input-mode request. The bytes are scanned before they reach the
/// parser; state carries across reads so a split sequence still matches.
#[derive(Default)]
struct PtyOutputScanner {
    state: OscScanState,
    payload: Vec<u8>,
    focus_in_out: bool,
    win32_input: bool,
    alternate_screen: bool,
    command_focus_baseline: Option<bool>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum OscScanState {
    #[default]
    Ground,
    Escape,
    Osc,
    OscEscape,
    /// An OSC longer than any notification; skip to its terminator.
    Overflow,
    /// Inside a CSI; only short private-mode sequences are kept.
    Csi,
}

impl PtyOutputScanner {
    const MAX_PAYLOAD: usize = 4096;
    const MAX_CSI: usize = 128;

    fn feed(&mut self, bytes: &[u8], mut found: impl FnMut(PtyScanEvent)) {
        for &byte in bytes {
            self.state = match (self.state, byte) {
                (OscScanState::Ground, 0x1b) => OscScanState::Escape,
                (OscScanState::Ground, _) => OscScanState::Ground,
                (OscScanState::Escape, b']') => {
                    self.payload.clear();
                    OscScanState::Osc
                }
                (OscScanState::Escape, b'[') => {
                    self.payload.clear();
                    OscScanState::Csi
                }
                (OscScanState::Escape, b'c') => {
                    self.focus_in_out = false;
                    self.alternate_screen = false;
                    self.command_focus_baseline = None;
                    OscScanState::Ground
                }
                (OscScanState::Escape, 0x1b) => OscScanState::Escape,
                (OscScanState::Escape, _) => OscScanState::Ground,
                (OscScanState::Csi, 0x30..=0x3f | 0x20..=0x2f) => {
                    if self.payload.len() < Self::MAX_CSI {
                        self.payload.push(byte);
                    }
                    OscScanState::Csi
                }
                (OscScanState::Csi, b'h' | b'l') => {
                    if let Some(modes) = self.payload.strip_prefix(b"?") {
                        let enabled = byte == b'h';
                        for mode in modes.split(|&byte| byte == b';') {
                            match mode {
                                b"9001" => {
                                    self.win32_input = enabled;
                                    found(PtyScanEvent::Win32InputMode(enabled));
                                }
                                b"1004" => {
                                    self.focus_in_out = enabled;
                                }
                                b"47" | b"1047" | b"1049" => {
                                    if enabled != self.alternate_screen {
                                        self.alternate_screen = enabled;
                                        if !enabled && !self.win32_input {
                                            self.focus_in_out = false;
                                            found(PtyScanEvent::ClearFocusMode);
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    OscScanState::Ground
                }
                (OscScanState::Csi, 0x1b) => OscScanState::Escape,
                // Any other final byte, or a control byte that aborts the CSI.
                (OscScanState::Csi, _) => OscScanState::Ground,
                (OscScanState::Osc | OscScanState::OscEscape, 0x07)
                | (OscScanState::OscEscape, b'\\') => {
                    if let Some(alert) = osc_alert(&self.payload) {
                        found(PtyScanEvent::Alert(alert));
                    } else if let Some(mark) = osc_shell_mark(&self.payload) {
                        match mark {
                            ShellMark::CommandExecuted => {
                                self.command_focus_baseline = Some(self.focus_in_out);
                            }
                            ShellMark::CommandFinished(_) | ShellMark::PromptStart => {
                                if let Some(baseline) = self.command_focus_baseline.take()
                                    && !baseline
                                {
                                    self.focus_in_out = false;
                                }
                            }
                            ShellMark::CommandStart => {}
                        }
                        found(PtyScanEvent::ShellMark(mark));
                    } else if let Some(path) = osc_working_directory(&self.payload) {
                        found(PtyScanEvent::WorkingDirectory(path));
                    }
                    OscScanState::Ground
                }
                (OscScanState::Osc | OscScanState::OscEscape, 0x1b) => OscScanState::OscEscape,
                (OscScanState::OscEscape, b']') => {
                    self.payload.clear();
                    OscScanState::Osc
                }
                // Any other byte after ESC inside an OSC aborts it, as in VT parsers.
                (OscScanState::OscEscape, _) => OscScanState::Ground,
                (OscScanState::Osc, _) if self.payload.len() >= Self::MAX_PAYLOAD => {
                    OscScanState::Overflow
                }
                (OscScanState::Osc, _) => {
                    self.payload.push(byte);
                    OscScanState::Osc
                }
                (OscScanState::Overflow, 0x07) => OscScanState::Ground,
                (OscScanState::Overflow, 0x1b) => OscScanState::Escape,
                (OscScanState::Overflow, _) => OscScanState::Overflow,
            };
        }
    }

    fn reconcile_focus_mode<T: EventListener>(
        &mut self,
        parser: &mut alacritty_terminal::vte::ansi::Processor,
        term: &mut Term<T>,
    ) {
        if !self.focus_in_out && term.mode().contains(TermMode::FOCUS_IN_OUT) {
            parser.advance(term, b"\x1b[?1004l");
        }
        self.focus_in_out = term.mode().contains(TermMode::FOCUS_IN_OUT);
        // Adopt the terminal's alternate-screen state only when it is set: the
        // parser reports ALT_SCREEN for 1049 but not for 47/1047, which the
        // scanner still tracks so their exit can clear leaked focus reporting.
        if term.mode().contains(TermMode::ALT_SCREEN) {
            self.alternate_screen = true;
        }
    }
}

fn osc_shell_mark(payload: &[u8]) -> Option<ShellMark> {
    let rest = payload
        .strip_prefix(b"133;")
        .or_else(|| payload.strip_prefix(b"633;"))?;
    let mut fields = rest.split(|&byte| byte == b';');
    let mark = match fields.next()? {
        b"A" => ShellMark::PromptStart,
        b"B" => ShellMark::CommandStart,
        b"C" => ShellMark::CommandExecuted,
        b"D" => ShellMark::CommandFinished(
            fields
                .next()
                .and_then(|code| std::str::from_utf8(code).ok())
                .and_then(|code| code.trim().parse().ok()),
        ),
        _ => return None,
    };
    Some(mark)
}

fn osc_alert(payload: &[u8]) -> Option<TerminalAlert> {
    let payload = std::str::from_utf8(payload).ok()?;
    if let Some(body) = payload.strip_prefix("9;") {
        // ConEmu reuses OSC 9 with a numeric subcommand (9;4 progress, 9;9
        // working directory); only free text is an iTerm2 notification.
        let first = body.split(';').next().unwrap_or_default();
        if body.is_empty() || first.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        return Some(TerminalAlert {
            title: None,
            body: body.to_owned(),
        });
    }
    let rest = payload.strip_prefix("777;notify;")?;
    let (title, body) = rest.split_once(';').unwrap_or((rest, ""));
    Some(TerminalAlert {
        title: (!title.is_empty()).then(|| title.to_owned()),
        body: body.to_owned(),
    })
}

fn remote_file_url_path(url: &url::Url) -> Option<PathBuf> {
    let decoded = decode_percent_path(url.path())?;
    let normalized = if let Some(rest) = decoded.strip_prefix('/')
        && lexical_path::has_drive_prefix(rest)
    {
        rest.to_owned()
    } else {
        decoded
    };
    (!normalized.is_empty()).then(|| PathBuf::from(normalized))
}

fn osc_working_directory(payload: &[u8]) -> Option<PathBuf> {
    let payload = std::str::from_utf8(payload).ok()?;
    if let Some(uri) = payload.strip_prefix("7;") {
        let url = url::Url::parse(uri.trim()).ok()?;
        if url.scheme() != "file" {
            return None;
        }
        if matches!(url.host_str(), None | Some("" | "localhost"))
            && let Ok(path) = url.to_file_path()
            && !path
                .to_str()
                .and_then(|s| s.strip_prefix('/'))
                .is_some_and(lexical_path::has_drive_prefix)
        {
            return Some(path);
        }
        return remote_file_url_path(&url);
    }
    if let Some(path) = payload.strip_prefix("9;9;") {
        let path = path.trim().trim_matches('"');
        if !path.is_empty() {
            return Some(PathBuf::from(path));
        }
    }
    None
}

fn decode_percent_path(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The local PTY with its output passed through a [`PtyOutputScanner`] on the
/// way to Alacritty's event loop.
struct AlertScanningPty {
    pty: tty::Pty,
    scanner: PtyOutputScanner,
    ui_events: Sender<TerminalUiEvent>,
    wake: smol::channel::Sender<()>,
}

impl std::io::Read for AlertScanningPty {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use alacritty_terminal::tty::EventedReadWrite as _;
        let read = self.pty.reader().read(buf)?;
        let ui_events = &self.ui_events;
        let wake = &self.wake;
        self.scanner.feed(&buf[..read], |found| {
            let _ = ui_events.send(found.into());
            let _ = wake.try_send(());
        });
        Ok(read)
    }
}

impl From<PtyScanEvent> for TerminalUiEvent {
    fn from(found: PtyScanEvent) -> Self {
        match found {
            PtyScanEvent::Alert(alert) => Self::Alert(Some(alert)),
            PtyScanEvent::WorkingDirectory(cwd) => Self::WorkingDirectory(cwd),
            PtyScanEvent::ShellMark(mark) => Self::ShellMark(mark),
            PtyScanEvent::Win32InputMode(enabled) => Self::Win32InputMode(enabled),
            PtyScanEvent::ClearFocusMode => Self::ClearFocusMode,
        }
    }
}

impl alacritty_terminal::tty::EventedReadWrite for AlertScanningPty {
    type Reader = Self;
    type Writer = <tty::Pty as alacritty_terminal::tty::EventedReadWrite>::Writer;

    unsafe fn register(
        &mut self,
        poll: &Arc<polling::Poller>,
        interest: polling::Event,
        mode: polling::PollMode,
    ) -> std::io::Result<()> {
        // SAFETY: the wrapped PTY lives exactly as long as this wrapper,
        // which the event loop keeps registered for its whole lifetime.
        unsafe { self.pty.register(poll, interest, mode) }
    }

    fn reregister(
        &mut self,
        poll: &Arc<polling::Poller>,
        interest: polling::Event,
        mode: polling::PollMode,
    ) -> std::io::Result<()> {
        self.pty.reregister(poll, interest, mode)
    }

    fn deregister(&mut self, poll: &Arc<polling::Poller>) -> std::io::Result<()> {
        self.pty.deregister(poll)
    }

    fn reader(&mut self) -> &mut Self::Reader {
        self
    }

    fn writer(&mut self) -> &mut Self::Writer {
        self.pty.writer()
    }
}

impl alacritty_terminal::tty::EventedPty for AlertScanningPty {
    fn next_child_event(&mut self) -> Option<alacritty_terminal::tty::ChildEvent> {
        self.pty.next_child_event()
    }
}

impl alacritty_terminal::event::OnResize for AlertScanningPty {
    fn on_resize(&mut self, window_size: WindowSize) {
        self.pty.on_resize(window_size);
    }
}

/// Where keystrokes, resizes, and terminal replies go: a local PTY's event
/// loop, or a PTY the daemon owns on a WSL or SSH host.
#[derive(Clone)]
enum PtyInput {
    Local(EventLoopSender),
    Remote(Arc<RemoteTerminal>),
    #[cfg(test)]
    Test(Sender<Vec<u8>>),
}

impl PtyInput {
    fn input(&self, bytes: Cow<'static, [u8]>) -> bool {
        match self {
            Self::Local(sender) => sender.send(Msg::Input(bytes)).is_ok(),
            Self::Remote(remote) => remote.write(bytes.into_owned()),
            #[cfg(test)]
            Self::Test(sender) => sender.send(bytes.into_owned()).is_ok(),
        }
    }

    fn resize(&self, size: WindowSize) {
        match self {
            Self::Local(sender) => {
                let _ = sender.send(Msg::Resize(size));
            }
            Self::Remote(remote) => remote.resize(size.num_cols, size.num_lines),
            #[cfg(test)]
            Self::Test(_) => {}
        }
    }

    fn shutdown(&self) {
        match self {
            Self::Local(sender) => {
                let _ = sender.send(Msg::Shutdown);
            }
            Self::Remote(remote) => remote.detach(),
            #[cfg(test)]
            Self::Test(_) => {}
        }
    }
}

/// How a terminal view gets its PTY.
#[derive(Clone)]
pub enum TerminalLauncher {
    /// A shell on this machine.
    Local,
    /// A shell the connected daemon runs on its own host. A desktop PTY would
    /// interpret a WSL or SSH working directory on the wrong machine.
    Daemon(waku_client::DaemonSupervisor),
}

impl TerminalLauncher {
    fn is_local(&self) -> bool {
        match self {
            Self::Local => true,
            Self::Daemon(daemon) => !daemon.is_remote(),
        }
    }
}

/// A daemon-owned PTY addressed by its own session and runtime ids. Output
/// arrives as ephemeral `terminalOutput` events; input and resizes are
/// fire-and-forget requests in the same runtime mailbox, so they stay ordered.
struct RemoteTerminal {
    daemon: waku_client::DaemonSupervisor,
    session_id: uuid::Uuid,
    runtime_id: uuid::Uuid,
    initial_cwd: PathBuf,
    fallback_cwd: Option<PathBuf>,
    current_cwd: Mutex<PathBuf>,
    reply_colors: TerminalReplyColors,
    // The supervisor may already have a new connection before AttachTerminal
    // has restored this PTY and its input modes.
    attached: Mutex<Option<waku_client::DaemonClient>>,
    closed: Arc<AtomicBool>,
}

impl RemoteTerminal {
    fn detach(&self) {
        self.closed.store(true, Ordering::Release);
        // The reader drops its receiver on its next wake. Leave the dead
        // sender until subscribe replaces it: late cleanup must not remove
        // a newly attached view's subscription, and detached PTY output must
        // not accumulate in the client's generic pending-event journal.
    }

    fn input_client(&self) -> Option<waku_client::DaemonClient> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        self.attached
            .try_lock()?
            .as_ref()
            .filter(|client| !client.is_disconnected())
            .cloned()
    }

    fn write(&self, data: Vec<u8>) -> bool {
        self.input_client()
            .is_some_and(|client| self.write_on(&client, data))
    }

    fn write_on(&self, client: &waku_client::DaemonClient, data: Vec<u8>) -> bool {
        client
            .notify(
                self.session_id,
                self.runtime_id,
                waku_client::Command::WriteTerminal { data },
            )
            .is_ok()
    }

    fn resize(&self, cols: u16, rows: u16) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let _ = self.daemon.client().notify(
            self.session_id,
            self.runtime_id,
            waku_client::Command::ResizeTerminal { cols, rows },
        );
    }

    fn set_colors(&self, colors: waku_protocol::TerminalThemeColors) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let _ = self.daemon.client().notify(
            self.session_id,
            self.runtime_id,
            waku_client::Command::SetTerminalColors { colors },
        );
    }

    fn open_on_daemon(
        &self,
        client: &mut waku_client::DaemonClient,
        events: &mut Receiver<waku_client::SequencedEvent>,
        cols: u16,
        rows: u16,
        ui_events: &Sender<TerminalUiEvent>,
    ) -> Result<()> {
        let current = self.current_cwd.lock().clone();
        let mut candidates = vec![current.clone()];
        if !candidates.contains(&self.initial_cwd) {
            candidates.push(self.initial_cwd.clone());
        }
        if let Some(fallback) = &self.fallback_cwd
            && !candidates.contains(fallback)
        {
            candidates.push(fallback.clone());
        }
        let mut candidate_index = 0;
        loop {
            if self.closed.load(Ordering::Acquire) {
                anyhow::bail!("terminal closed before open");
            }
            if client.is_disconnected() {
                client.unsubscribe(self.session_id, self.runtime_id);
                let Some(replacement) = self.await_replacement(client) else {
                    anyhow::bail!("daemon supervisor closed before terminal could open");
                };
                *client = replacement;
                *events = client.subscribe(self.session_id, self.runtime_id);
                continue;
            }
            let cwd = &candidates[candidate_index];
            match client.request(
                self.session_id,
                self.runtime_id,
                waku_client::Command::OpenTerminal {
                    cwd: cwd.clone(),
                    cols,
                    rows,
                    colors: Some(self.reply_colors.wire_colors()),
                },
            ) {
                Ok(_) => {
                    if *cwd != current {
                        *self.current_cwd.lock() = cwd.clone();
                        let _ = ui_events.send(TerminalUiEvent::WorkingDirectory(cwd.clone()));
                    }
                    return Ok(());
                }
                Err(_) if client.is_disconnected() => continue,
                Err(error)
                    if candidate_index + 1 < candidates.len()
                        && error
                            .to_string()
                            .contains("terminal working directory does not exist") =>
                {
                    candidate_index += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Open the PTY on the daemon host and start feeding its output into
    /// `term`. Blocking: call it off the UI thread.
    #[allow(clippy::too_many_arguments)]
    fn open(
        daemon: waku_client::DaemonSupervisor,
        id: uuid::Uuid,
        create: bool,
        working_directory: &Path,
        fallback_cwd: Option<PathBuf>,
        size: WindowSize,
        term: Arc<FairMutex<Term<TerminalEventProxy>>>,
        dirty: Arc<TerminalDamage>,
        ui_events: Sender<TerminalUiEvent>,
        wake: smol::channel::Sender<()>,
        sender_slot: Arc<OnceLock<PtyInput>>,
        replaying: Arc<AtomicBool>,
        reply_colors: TerminalReplyColors,
        closed: Arc<AtomicBool>,
    ) -> Result<Arc<Self>> {
        let remote = Arc::new(Self {
            daemon,
            session_id: id,
            runtime_id: id,
            initial_cwd: working_directory.to_path_buf(),
            fallback_cwd,
            current_cwd: Mutex::new(working_directory.to_path_buf()),
            reply_colors,
            attached: Mutex::new(None),
            closed,
        });
        let mut client = remote.daemon.client();
        // Subscribe before opening so the shell's first prompt is not lost.
        let mut events = client.subscribe(remote.session_id, remote.runtime_id);
        let opened = if create {
            remote.open_on_daemon(
                &mut client,
                &mut events,
                size.num_cols,
                size.num_lines,
                &ui_events,
            )
        } else {
            Ok(())
        };
        if let Err(error) = opened {
            client.unsubscribe(remote.session_id, remote.runtime_id);
            let shown_cwd = remote.current_cwd.lock().clone();
            return Err(error).with_context(|| {
                format!(
                    "open terminal in {} on the daemon host",
                    shown_cwd.display()
                )
            });
        }
        if create {
            *remote.attached.lock() = Some(client.clone());
        }
        if sender_slot.set(PtyInput::Remote(remote.clone())).is_err() {
            let _ = client.notify(
                remote.session_id,
                remote.runtime_id,
                waku_client::Command::CloseTerminal,
            );
            client.unsubscribe(remote.session_id, remote.runtime_id);
            return Err(anyhow::anyhow!("initialize remote terminal input"));
        }
        let reader = remote.clone();
        std::thread::Builder::new()
            .name("waku-remote-terminal".into())
            .spawn(move || {
                reader.pump(
                    client, events, term, dirty, ui_events, wake, replaying, create,
                )
            })
            .context("start remote terminal reader")?;
        Ok(remote)
    }

    #[allow(clippy::too_many_arguments)]
    fn pump(
        &self,
        mut client: waku_client::DaemonClient,
        mut events: Receiver<waku_client::SequencedEvent>,
        term: Arc<FairMutex<Term<TerminalEventProxy>>>,
        dirty: Arc<TerminalDamage>,
        ui_events: Sender<TerminalUiEvent>,
        wake: smol::channel::Sender<()>,
        replaying: Arc<AtomicBool>,
        create: bool,
    ) {
        use base64::Engine as _;
        let mut parser: alacritty_terminal::vte::ansi::Processor =
            alacritty_terminal::vte::ansi::Processor::new();
        let mut alerts = PtyOutputScanner::default();
        let mut offset = 0;
        let mut needs_snapshot = !create;
        // A restored or reconnected pane restarts a dead/vanished shell at
        // most once per recovery cycle; a replacement that dies immediately
        // stays exited instead of respawn-looping.
        let mut respawned = false;
        let mut reconnected = false;
        let exited = |ui_events: &Sender<TerminalUiEvent>| {
            self.attached.lock().take();
            let _ = ui_events.send(TerminalUiEvent::Exited);
            dirty.mark_redraw();
            let _ = wake.try_send(());
        };
        let failed = |ui_events: &Sender<TerminalUiEvent>, message: String| {
            self.attached.lock().take();
            let _ = ui_events.send(TerminalUiEvent::Failed(message));
            dirty.mark_redraw();
            let _ = wake.try_send(());
        };
        let flush_update = |parser: &mut alacritty_terminal::vte::ansi::Processor,
                            alerts: &mut PtyOutputScanner| {
            if parser.sync_timeout().sync_timeout().is_some() {
                let mut grid = term.lock();
                parser.stop_sync(&mut *grid);
                alerts.reconcile_focus_mode(parser, &mut *grid);
                dirty.mark_grid_changed();
                drop(grid);
                let _ = wake.try_send(());
            }
        };
        loop {
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            if needs_snapshot {
                let initial_attach = !create && offset == 0;
                match client.request(
                    self.session_id,
                    self.runtime_id,
                    waku_client::Command::AttachTerminal {
                        after: if offset == 0 { None } else { Some(offset) },
                        colors: Some(self.reply_colors.wire_colors()),
                    },
                ) {
                    Ok(waku_client::ResponsePayload::TerminalOutput { snapshot }) => {
                        let mut grid = term.lock();
                        let desired = (grid.columns(), grid.screen_lines());
                        replaying.store(true, Ordering::Release);
                        if snapshot.reset {
                            alerts = PtyOutputScanner::default();
                            parser = alacritty_terminal::vte::ansi::Processor::new();
                            parser.advance(&mut *grid, b"\x1bc");
                            grid.resize(TerminalDimensions {
                                columns: snapshot.cols as usize,
                                rows: snapshot.rows as usize,
                            });
                            // A reconstructed screen re-sends ConPTY's
                            // win32-input-mode request when it still holds.
                            let _ = ui_events.send(TerminalUiEvent::Win32InputMode(false));
                        }
                        // Replayed bytes restore modes and the cwd, but alerts
                        // and shell marks already happened.
                        alerts.feed(&snapshot.data, |found| match found {
                            PtyScanEvent::WorkingDirectory(cwd) => {
                                *self.current_cwd.lock() = cwd.clone();
                                let _ = ui_events.send(TerminalUiEvent::WorkingDirectory(cwd));
                            }
                            PtyScanEvent::Win32InputMode(enabled) => {
                                let _ = ui_events.send(TerminalUiEvent::Win32InputMode(enabled));
                            }
                            PtyScanEvent::Alert(_)
                            | PtyScanEvent::ShellMark(_)
                            | PtyScanEvent::ClearFocusMode => {}
                        });
                        parser.advance(&mut *grid, &snapshot.data);
                        if parser.sync_timeout().sync_timeout().is_some() {
                            // Buffered replay events must stay under replay suppression.
                            parser.stop_sync(&mut *grid);
                        }
                        alerts.reconcile_focus_mode(&mut parser, &mut *grid);
                        replaying.store(false, Ordering::Release);
                        let size_changed = snapshot.cols as usize != desired.0
                            || snapshot.rows as usize != desired.1;
                        if snapshot.reset && size_changed {
                            grid.resize(TerminalDimensions {
                                columns: desired.0,
                                rows: desired.1,
                            });
                        }
                        dirty.mark_grid_changed();
                        drop(grid);
                        if (snapshot.reset && size_changed) || reconnected {
                            self.resize(desired.0 as u16, desired.1 as u16);
                        }
                        offset = snapshot.offset;
                        needs_snapshot = false;
                        reconnected = false;

                        if snapshot.exited {
                            if initial_attach && !respawned {
                                respawned = true;
                                match self.open_on_daemon(
                                    &mut client,
                                    &mut events,
                                    desired.0 as u16,
                                    desired.1 as u16,
                                    &ui_events,
                                ) {
                                    Ok(()) => {
                                        // The dead terminal's terminalExited was
                                        // queued before its snapshot reported
                                        // `exited`; drain it so it cannot kill the
                                        // replacement, then attach the new shell
                                        // from a clean snapshot.
                                        while events.try_recv().is_ok() {}
                                        offset = 0;
                                        needs_snapshot = true;
                                        reconnected = false;
                                        continue;
                                    }
                                    Err(error) => {
                                        if !self.closed.load(Ordering::Acquire) {
                                            failed(
                                                &ui_events,
                                                format!(
                                                    "could not restart remote terminal: {error:#}"
                                                ),
                                            );
                                        }
                                        return;
                                    }
                                }
                            }
                            exited(&ui_events);
                            return;
                        }
                        respawned = false;
                        *self.attached.lock() = Some(client.clone());
                        let _ = wake.try_send(());
                    }
                    Err(error) if client.is_disconnected() => {
                        let Some(replacement) = self.await_replacement(&client) else {
                            if !self.closed.load(Ordering::Acquire) {
                                failed(
                                    &ui_events,
                                    format!("could not reconnect remote terminal: {error:#}"),
                                );
                            }
                            return;
                        };
                        client = replacement;
                        events = client.subscribe(self.session_id, self.runtime_id);
                        // Retry the same attach on the replacement. `offset`
                        // and `needs_snapshot` deliberately remain unchanged.
                        continue;
                    }
                    Err(error)
                        if !respawned && error.to_string().contains("no longer available") =>
                    {
                        let (cols, rows) = {
                            let term = term.lock();
                            (term.columns() as u16, term.screen_lines() as u16)
                        };
                        respawned = true;
                        match self.open_on_daemon(&mut client, &mut events, cols, rows, &ui_events)
                        {
                            Ok(()) => {
                                // Same as above: the record vanished, so any
                                // queued events belonged to the old terminal.
                                while events.try_recv().is_ok() {}
                                offset = 0;
                                needs_snapshot = true;
                                reconnected = false;
                                continue;
                            }
                            Err(error) => {
                                if !self.closed.load(Ordering::Acquire) {
                                    failed(
                                        &ui_events,
                                        format!("could not restart remote terminal: {error:#}"),
                                    );
                                }
                                return;
                            }
                        }
                    }
                    Err(error) => {
                        failed(
                            &ui_events,
                            format!("could not attach to remote terminal: {error:#}"),
                        );
                        return;
                    }
                    Ok(_) => {
                        failed(
                            &ui_events,
                            "daemon returned an invalid attachTerminal response".into(),
                        );
                        return;
                    }
                }
            }
            // VTE records the deadline but only its caller can flush a stalled
            // synchronized update. Check it even when the queue never goes idle.
            let mut timeout = Duration::from_secs(1);
            if let Some(deadline) = parser.sync_timeout().sync_timeout() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    flush_update(&mut parser, &mut alerts);
                    continue;
                }
                timeout = timeout.min(remaining);
            }
            match events.recv_timeout(timeout) {
                Ok(event) => match event.event.kind.as_str() {
                    "terminalOutput" => {
                        let Some(bytes) = event
                            .event
                            .payload
                            .get("data")
                            .and_then(serde_json::Value::as_str)
                            .and_then(|data| {
                                base64::engine::general_purpose::STANDARD.decode(data).ok()
                            })
                        else {
                            continue;
                        };
                        let end = event
                            .event
                            .payload
                            .get("offset")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(offset + bytes.len() as u64);
                        if end <= offset {
                            continue;
                        }
                        let start = end.saturating_sub(bytes.len() as u64);
                        if start > offset {
                            self.attached.lock().take();
                            let _ = wake.try_send(());
                            needs_snapshot = true;
                            continue;
                        }
                        let bytes = &bytes[(offset - start) as usize..];
                        offset = end;
                        alerts.feed(bytes, |found| {
                            if let PtyScanEvent::WorkingDirectory(cwd) = &found {
                                *self.current_cwd.lock() = cwd.clone();
                            }
                            let _ = ui_events.send(found.into());
                        });
                        let mut grid = term.lock();
                        parser.advance(&mut *grid, bytes);
                        if parser.sync_timeout().sync_timeout().is_none() {
                            alerts.reconcile_focus_mode(&mut parser, &mut *grid);
                        } else if parser.sync_bytes_count() >= bytes.len() {
                            continue;
                        }
                        dirty.mark_grid_changed();
                        drop(grid);
                        let _ = wake.try_send(());
                    }
                    "terminalExited" => {
                        flush_update(&mut parser, &mut alerts);
                        exited(&ui_events);
                        return;
                    }
                    "terminalError" => {
                        flush_update(&mut parser, &mut alerts);
                        let message = event
                            .event
                            .payload
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| tr!("terminal.transport_failed"));
                        failed(&ui_events, message);
                        return;
                    }
                    _ => {}
                },
                // The transport dropped. The daemon keeps the PTY, so follow
                // the supervisor to its replacement connection and recover
                // bytes missed since our last terminal-owned offset. If the
                // daemon itself restarted, `AttachTerminal` will observe
                // "no longer available" and respawn in place.
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    self.attached.lock().take();
                    let _ = wake.try_send(());
                    if self.closed.load(Ordering::Acquire) {
                        return;
                    }
                    let Some(replacement) = self.await_replacement(&client) else {
                        if !self.closed.load(Ordering::Acquire) {
                            failed(
                                &ui_events,
                                "daemon supervisor closed before remote terminal recovery".into(),
                            );
                        }
                        return;
                    };
                    client = replacement;
                    events = client.subscribe(self.session_id, self.runtime_id);
                    needs_snapshot = true;
                    reconnected = true;
                }
            }
        }
    }

    fn await_replacement(
        &self,
        disconnected: &waku_client::DaemonClient,
    ) -> Option<waku_client::DaemonClient> {
        let updates = self.daemon.subscribe_clients();
        loop {
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            match updates.recv_timeout(Duration::from_secs(1)) {
                Ok(client) if !client.same_connection(disconnected) => return Some(client),
                Ok(_) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

#[derive(Clone)]
struct TerminalEventProxy {
    replaying: Arc<AtomicBool>,
    dirty: Arc<TerminalDamage>,
    sender: Arc<OnceLock<PtyInput>>,
    ui_events: Sender<TerminalUiEvent>,
    wake: Option<smol::channel::Sender<()>>,
    window_size: Arc<Mutex<WindowSize>>,
    /// Palette OSC replies run on the PTY thread; `snapshot` refreshes them
    /// so they track the active theme.
    reply_colors: TerminalReplyColors,
}

struct TerminalDamage {
    redraw: AtomicBool,
    revision: AtomicU64,
    input_pending: AtomicBool,
}

impl TerminalDamage {
    fn new(redraw: bool) -> Self {
        Self {
            redraw: AtomicBool::new(redraw),
            revision: AtomicU64::new(0),
            input_pending: AtomicBool::new(false),
        }
    }

    fn next_interval(&self) -> Duration {
        // Only the first wake after input gets the shorter coalescing window.
        if self.input_pending.swap(false, Ordering::AcqRel) {
            Duration::from_millis(4)
        } else {
            Duration::from_millis(16)
        }
    }

    fn needs_redraw(&self) -> bool {
        self.redraw.load(Ordering::Acquire)
    }

    fn take_redraw(&self) -> bool {
        self.redraw.swap(false, Ordering::AcqRel)
    }

    fn mark_redraw(&self) {
        self.redraw.store(true, Ordering::Release);
    }

    fn mark_grid_changed(&self) {
        self.revision.fetch_add(1, Ordering::Release);
        self.mark_redraw();
    }

    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
}

/// The dynamic colors a program can query with OSC 10/11/12. Some TUIs pick
/// between their light and dark palettes from the reported background, so a
/// reply that does not match the surface makes them paint near-black text
/// onto a dark terminal, where it only shows once selected.
#[derive(Clone)]
struct TerminalReplyColors {
    is_dark: Arc<AtomicBool>,
    foreground: Arc<AtomicU32>,
    background: Arc<AtomicU32>,
    cursor: Arc<AtomicU32>,
}

impl TerminalReplyColors {
    fn new(theme: Theme) -> Self {
        let colors = Self {
            is_dark: Arc::new(AtomicBool::new(true)),
            foreground: Arc::new(AtomicU32::new(0)),
            background: Arc::new(AtomicU32::new(0)),
            cursor: Arc::new(AtomicU32::new(0)),
        };
        colors.store(&theme);
        colors
    }

    fn wire_colors(&self) -> waku_protocol::TerminalThemeColors {
        waku_protocol::TerminalThemeColors {
            is_dark: self.is_dark.load(Ordering::Acquire),
            foreground: self.foreground.load(Ordering::Acquire),
            background: self.background.load(Ordering::Acquire),
            cursor: self.cursor.load(Ordering::Acquire),
        }
    }

    fn store(&self, theme: &Theme) -> Option<waku_protocol::TerminalThemeColors> {
        let next = waku_protocol::TerminalThemeColors {
            is_dark: theme.is_dark,
            foreground: pack_hsla(theme.text),
            background: pack_hsla(theme.terminal),
            cursor: pack_hsla(theme.text),
        };
        let prev_dark = self.is_dark.swap(next.is_dark, Ordering::AcqRel);
        let prev_fg = self.foreground.swap(next.foreground, Ordering::AcqRel);
        let prev_bg = self.background.swap(next.background, Ordering::AcqRel);
        let prev_cursor = self.cursor.swap(next.cursor, Ordering::AcqRel);
        (prev_dark != next.is_dark
            || prev_fg != next.foreground
            || prev_bg != next.background
            || prev_cursor != next.cursor)
            .then_some(next)
    }

    fn is_dark(&self) -> bool {
        self.is_dark.load(Ordering::Acquire)
    }

    /// Named colors owned by the theme; ANSI indices still resolve through
    /// [`terminal_rgb`].
    fn color(&self, index: usize) -> Option<Rgb> {
        let load = |value: &AtomicU32| unpack_rgb(value.load(Ordering::Acquire));
        match index {
            i if i == NamedColor::Foreground as usize
                || i == NamedColor::BrightForeground as usize =>
            {
                Some(load(&self.foreground))
            }
            i if i == NamedColor::Background as usize => Some(load(&self.background)),
            i if i == NamedColor::Cursor as usize => Some(load(&self.cursor)),
            i if i == NamedColor::DimForeground as usize => {
                Some(dim_rgb(load(&self.foreground), self.is_dark()))
            }
            _ => None,
        }
    }
}

impl TerminalEventProxy {
    fn write_pty(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        if let Some(sender) = self.sender.get() {
            // A resident daemon answers CSI and OSC 4/10/11/12 queries locally
            // with zero network RTT, even while detached. Never send a second
            // (and potentially late) response from a renderer.
            if matches!(sender, PtyInput::Remote(_)) {
                return;
            }
            sender.input(bytes.into());
        }
    }
}

impl EventListener for TerminalEventProxy {
    fn send_event(&self, event: Event) {
        // Replaying past output must not re-answer device queries, read or
        // overwrite the clipboard, or trigger historical notifications.
        if self.replaying.load(Ordering::Acquire)
            && !matches!(&event, Event::Title(_) | Event::ResetTitle | Event::Wakeup)
        {
            return;
        }
        match event {
            Event::Wakeup | Event::MouseCursorDirty | Event::CursorBlinkingChange => {
                if matches!(event, Event::Wakeup) {
                    self.dirty.mark_grid_changed();
                } else {
                    self.dirty.mark_redraw();
                }
                if let Some(wake) = &self.wake {
                    let _ = wake.try_send(());
                }
            }
            Event::Title(title) => {
                let _ = self.ui_events.send(TerminalUiEvent::Title(title));
                if let Some(wake) = &self.wake {
                    let _ = wake.try_send(());
                }
            }
            Event::ResetTitle => {
                let _ = self.ui_events.send(TerminalUiEvent::ResetTitle);
                if let Some(wake) = &self.wake {
                    let _ = wake.try_send(());
                }
            }
            Event::ClipboardStore(_, text) => {
                let _ = self.ui_events.send(TerminalUiEvent::ClipboardStore(text));
                if let Some(wake) = &self.wake {
                    let _ = wake.try_send(());
                }
            }
            Event::ClipboardLoad(_, _) => {}
            Event::PtyWrite(text) => self.write_pty(text.into_bytes()),
            Event::ColorRequest(index, formatter) => {
                let color = self
                    .reply_colors
                    .color(index)
                    .unwrap_or_else(|| terminal_rgb(index, self.reply_colors.is_dark()));
                self.write_pty(formatter(color).into_bytes());
            }
            Event::TextAreaSizeRequest(formatter) => {
                self.write_pty(formatter(*self.window_size.lock()).into_bytes());
            }
            Event::Bell => {
                let _ = self.ui_events.send(TerminalUiEvent::Alert(None));
                if let Some(wake) = &self.wake {
                    let _ = wake.try_send(());
                }
            }
            Event::Exit | Event::ChildExit(_) => {
                let _ = self.ui_events.send(TerminalUiEvent::Exited);
                self.dirty.mark_redraw();
                if let Some(wake) = &self.wake {
                    let _ = wake.try_send(());
                }
            }
        }
    }
}

struct TerminalDimensions {
    columns: usize,
    rows: usize,
}

impl Dimensions for TerminalDimensions {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

struct TerminalSession {
    term: Arc<FairMutex<Term<TerminalEventProxy>>>,
    sender: PtyInput,
    dirty: Arc<TerminalDamage>,
    /// Latched by [`Self::take_dirty`] so the next [`Self::snapshot`] rebuilds
    /// even after [`TerminalView::poll`] has cleared `dirty`.
    snapshot_dirty: AtomicBool,
    cached_snapshot: Mutex<Option<(TerminalSnapshotKey, Arc<TerminalSnapshot>)>>,
    ui_events: Receiver<TerminalUiEvent>,
    window_size: Arc<Mutex<WindowSize>>,
    grid_size: (usize, usize),
    reply_colors: TerminalReplyColors,
    url_regex: RegexSearch,
}

impl TerminalSession {
    #[allow(clippy::too_many_arguments)]
    fn new(
        working_directory: &Path,
        fallback_cwd: Option<PathBuf>,
        columns: usize,
        rows: usize,
        launcher: TerminalLauncher,
        reply_colors: TerminalReplyColors,
        identity: (uuid::Uuid, bool),
        remote_closed: Arc<AtomicBool>,
        wake: smol::channel::Sender<()>,
    ) -> Result<Self> {
        let columns = columns.max(TERMINAL_MIN_COLUMNS);
        let rows = rows.max(TERMINAL_MIN_ROWS);
        let window_size = WindowSize {
            num_lines: rows.min(u16::MAX as usize) as u16,
            num_cols: columns.min(u16::MAX as usize) as u16,
            cell_width: TERMINAL_CELL_WIDTH.round() as u16,
            cell_height: TERMINAL_CELL_HEIGHT.round() as u16,
        };
        let shared_window_size = Arc::new(Mutex::new(window_size));
        let dirty = Arc::new(TerminalDamage::new(true));
        let sender_slot = Arc::new(OnceLock::new());
        let (ui_event_tx, ui_events) = unbounded();
        let url_regex = RegexSearch::new(TERMINAL_LINK_REGEX)
            .map_err(|error| anyhow::anyhow!("compile terminal link regex: {error}"))?;
        let proxy = TerminalEventProxy {
            replaying: Arc::new(AtomicBool::new(false)),
            dirty: dirty.clone(),
            sender: sender_slot.clone(),
            ui_events: ui_event_tx.clone(),
            wake: Some(wake.clone()),
            window_size: shared_window_size.clone(),
            reply_colors: reply_colors.clone(),
        };

        let config = Config {
            scrolling_history: TERMINAL_SCROLLBACK_LINES,
            // Agent TUIs (Codex, Claude Code) push the kitty keyboard
            // protocol to tell Shift-Enter from Enter; see `kitty_key_bytes`.
            // ConPTY cannot parse `CSI code u` input, so never advertise it
            // to a Windows host.
            kitty_keyboard: !is_windows_terminal_target(&launcher, working_directory),
            ..Default::default()
        };
        let dimensions = TerminalDimensions { columns, rows };
        let term = Arc::new(FairMutex::new(Term::new(
            config,
            &dimensions,
            proxy.clone(),
        )));

        if let TerminalLauncher::Daemon(daemon) = launcher {
            let remote = RemoteTerminal::open(
                daemon,
                identity.0,
                identity.1,
                working_directory,
                fallback_cwd,
                window_size,
                term.clone(),
                dirty.clone(),
                ui_event_tx,
                wake,
                sender_slot,
                proxy.replaying.clone(),
                reply_colors.clone(),
                remote_closed,
            )?;
            let sender = PtyInput::Remote(remote);
            return Ok(Self {
                term,
                sender,
                dirty,
                snapshot_dirty: AtomicBool::new(true),
                cached_snapshot: Mutex::new(None),
                ui_events,
                window_size: shared_window_size,
                grid_size: (columns, rows),
                reply_colors,
                url_regex,
            });
        }

        let shell = crate::command_env::default_terminal_shell();
        let shell_args = crate::command_env::default_terminal_shell_args(&shell);
        let existing_zdotdir = std::env::var("ZDOTDIR").ok();
        let plan = crate::command_env::prepare_terminal_shell_integration(
            &shell,
            shell_args,
            existing_zdotdir.as_deref(),
        );
        let mut options = tty::Options {
            shell: Some(Shell::new(shell.to_string_lossy().into_owned(), plan.args)),
            working_directory: Some(working_directory.to_path_buf()),
            drain_on_exit: false,
            ..Default::default()
        };
        for key in plan.remove_env {
            options.env.remove(&key);
        }
        for (key, value) in plan.set_env {
            options.env.insert(key, value);
        }
        options.env.insert("TERM".into(), "xterm-256color".into());
        options.env.insert("COLORTERM".into(), "truecolor".into());
        options.env.insert("TERM_PROGRAM".into(), "waku".into());
        options.env.insert(
            "TERM_PROGRAM_VERSION".into(),
            env!("CARGO_PKG_VERSION").into(),
        );
        if let Some(path) = crate::command_env::executable_search_path() {
            options
                .env
                .insert("PATH".into(), path.to_string_lossy().into_owned());
        }

        let pty = AlertScanningPty {
            pty: tty::new(&options, window_size, 0)
                .with_context(|| format!("spawn terminal in {}", working_directory.display()))?,
            scanner: PtyOutputScanner::default(),
            ui_events: ui_event_tx,
            wake,
        };
        let event_loop = EventLoop::new(term.clone(), proxy, pty, false, false)
            .context("create Alacritty PTY event loop")?;
        let sender = PtyInput::Local(event_loop.channel());
        sender_slot
            .set(sender.clone())
            .map_err(|_| anyhow::anyhow!("initialize Alacritty PTY sender"))?;
        event_loop.spawn();

        Ok(Self {
            term,
            sender,
            dirty,
            snapshot_dirty: AtomicBool::new(true),
            cached_snapshot: Mutex::new(None),
            ui_events,
            window_size: shared_window_size,
            grid_size: (columns, rows),
            reply_colors,
            url_regex,
        })
    }

    fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let bytes = bytes.into();
        if !bytes.is_empty() {
            self.sender.input(bytes);
        }
    }

    fn resize(&mut self, columns: usize, rows: usize, cell_width: f32) {
        let columns = columns.max(TERMINAL_MIN_COLUMNS);
        let rows = rows.max(TERMINAL_MIN_ROWS);
        if self.grid_size == (columns, rows) {
            return;
        }

        let dimensions = TerminalDimensions { columns, rows };
        {
            let Some(mut term) = self.term.try_lock_unfair() else {
                return;
            };
            self.grid_size = (columns, rows);
            term.resize(dimensions);
            self.dirty.mark_grid_changed();
        }
        let size = WindowSize {
            num_lines: rows.min(u16::MAX as usize) as u16,
            num_cols: columns.min(u16::MAX as usize) as u16,
            cell_width: cell_width.round() as u16,
            cell_height: TERMINAL_CELL_HEIGHT.round() as u16,
        };
        *self.window_size.lock() = size;
        self.sender.resize(size);
    }

    fn mode(&self) -> TermMode {
        *self.term.lock_unfair().mode()
    }

    fn scroll(&self, lines: i32) {
        if lines == 0 {
            return;
        }
        self.term.lock_unfair().scroll_display(Scroll::Delta(lines));
        self.dirty.mark_redraw();
    }

    fn scroll_display(&self, scroll: Scroll) {
        self.term.lock_unfair().scroll_display(scroll);
        self.dirty.mark_redraw();
    }

    fn prepare_for_user_input(&self) {
        self.dirty.input_pending.store(true, Ordering::Release);
        let mut term = self.term.lock_unfair();
        let mut changed = term.selection.take().is_some();
        if !term.mode().contains(TermMode::ALT_SCREEN) && term.grid().display_offset() != 0 {
            term.scroll_display(Scroll::Bottom);
            changed = true;
        }
        if changed {
            self.dirty.mark_redraw();
        }
    }

    fn take_dirty(&self) -> bool {
        let dirty = self.dirty.take_redraw();
        if dirty {
            self.snapshot_dirty.store(true, Ordering::Release);
        }
        dirty
    }

    fn link_at(&mut self, point: TerminalPoint) -> Option<TerminalLink> {
        let TerminalSession {
            term, url_regex, ..
        } = self;
        let term = term.lock_unfair();
        let (value, bounds) =
            hyperlink_at(&term, point).or_else(|| plain_link_at(&term, url_regex, point))?;
        Some(TerminalLink { value, bounds })
    }

    fn snapshot(
        &self,
        theme: Theme,
        selection_color: Hsla,
        hovered_link: Option<&Match>,
        search: Option<&mut TerminalSearch>,
    ) -> Arc<TerminalSnapshot> {
        if let Some(colors) = self.reply_colors.store(&theme)
            && let PtyInput::Remote(remote) = &self.sender
        {
            remote.set_colors(colors);
        }
        let columns = self.grid_size.0;
        let rows = self.grid_size.1;
        let search_generation = search.as_ref().map(|search| search.generation);
        let key = TerminalSnapshotKey {
            columns,
            rows,
            is_dark: theme.is_dark,
            text_color: pack_hsla(theme.text),
            terminal_color: pack_hsla(theme.terminal),
            selection_color: pack_hsla(selection_color),
            hovered_link: hovered_link.cloned(),
            search_generation,
        };
        let dirty = self.snapshot_dirty.swap(false, Ordering::AcqRel) || self.dirty.needs_redraw();
        let mut cache = self.cached_snapshot.lock();
        let previous = cache
            .as_ref()
            .filter(|(old, _)| *old == key)
            .map(|(_, frame)| frame);
        if !dirty && let Some(frame) = previous {
            return frame.clone();
        }
        let Some(mut term) = self.term.try_lock_unfair() else {
            self.snapshot_dirty.store(true, Ordering::Release);
            return cache
                .as_ref()
                .map(|(_, frame)| frame.clone())
                .unwrap_or_default();
        };
        // Matches on screen, in grid order, so the cell walk below can advance
        // through them with one cursor instead of testing every match.
        let mut search_matches: Vec<Match> = Vec::new();
        let mut current_match: Option<Match> = None;
        if let Some(search) = search {
            if search.revision == Some(self.dirty.revision()) {
                current_match = search.current.clone();
            }
            if search.match_cells <= TERMINAL_SEARCH_BATCH_CELLS
                && let Some(regex) = search.regex.as_mut()
            {
                let offset = term.grid().display_offset() as i32;
                let top = TerminalPoint::new(Line(-offset), Column(0));
                let bottom = TerminalPoint::new(
                    Line(term.screen_lines() as i32 - 1 - offset),
                    term.last_column(),
                );
                // A literal only needs its own span beyond either end of the
                // viewport, even when one wrapped line fills the scrollback.
                let start = top.sub(&*term, Boundary::Grid, search.match_cells);
                let end = term
                    .expand_wide(
                        bottom.add(&*term, Boundary::Grid, search.match_cells),
                        Direction::Right,
                    )
                    .grid_clamp(&*term, Boundary::Grid);
                search_matches = RegexIter::new(start, end, Direction::Right, &term, regex)
                    .take_while(|found| *found.start() <= bottom)
                    .filter(|found| *found.end() >= top)
                    .take(MAX_VISIBLE_SEARCH_MATCHES)
                    .collect();
            }
        }
        let mut next_search_match = 0;
        let match_color = theme.warning.opacity(0.32);
        let current_match_color = theme.accent.opacity(0.55);
        let mut changed = vec![false; rows];
        match term.damage() {
            TermDamage::Full => changed.fill(true),
            TermDamage::Partial(lines) => {
                for line in lines {
                    changed[line.line] = true;
                }
            }
        }
        term.reset_damage();
        let content = term.renderable_content();
        let selection = content.selection;
        let display_offset = content.display_offset;
        let history_size = term.grid().history_size();
        let colors = *content.colors;
        let cursor_shape = content.cursor.shape;
        let cursor_row = content.cursor.point.line.0 + display_offset as i32;
        let cursor_column = content.cursor.point.column.0;
        let cursor_position = ((0..rows as i32).contains(&cursor_row) && cursor_column < columns)
            .then_some((cursor_row as usize, cursor_column));

        // Grid damage excludes selections and overlays. A wrapped search hit
        // can also change a different row from the one receiving output.
        if previous
            .is_none_or(|old| old.display_offset != display_offset || old.selection != selection)
            || search_generation.is_some()
        {
            changed.fill(true);
        }
        let mut raw = Vec::with_capacity(columns * changed.iter().filter(|&&dirty| dirty).count());
        for (row, &dirty) in changed.iter().enumerate() {
            if dirty {
                let line = Line(row as i32 - display_offset as i32);
                raw.extend_from_slice(&term.grid()[line][..]);
            }
        }
        drop(term);

        let mut raw_rows = raw.chunks_exact(columns);
        let mut rendered = Vec::with_capacity(rows);
        let mut cells = Vec::with_capacity(columns);
        let mut block_cursor_row = None;
        for (row_idx, dirty) in changed.into_iter().enumerate() {
            if !dirty && let Some(old) = previous {
                rendered.push(old.rows[row_idx].clone());
                continue;
            }
            let row = raw_rows.next().unwrap();
            cells.clear();
            for (column, cell) in row.iter().enumerate() {
                let point = TerminalPoint::new(
                    Line(row_idx as i32 - display_offset as i32),
                    Column(column),
                );
                let ch = if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    '\0'
                } else if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
                    || cell.flags.contains(Flags::HIDDEN)
                {
                    ' '
                } else {
                    cell.c
                };
                let zerowidth = cell.zerowidth();

                let mut foreground = resolve_color(cell.fg, &colors, theme, true);
                let mut background = resolve_color(cell.bg, &colors, theme, false);
                if cell.flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut foreground, &mut background);
                }
                // `Flags::DIM_BOLD` and `Flags::BOLD_ITALIC` are unions of the
                // individual bits, so testing them with `intersects` would also
                // match plain bold or italic cells.
                if cell.flags.contains(Flags::DIM) {
                    if theme.is_dark {
                        foreground.l *= 0.7;
                    } else {
                        foreground.l = 1.0 - (1.0 - foreground.l) * 0.7;
                    }
                }
                let is_exact_fg = matches!(cell.fg, Color::Spec(_) | Color::Indexed(16..=255));
                if !is_exact_fg && !is_decorative_terminal_char(ch) && ch != ' ' && ch != '\0' {
                    foreground = ensure_minimum_terminal_contrast(foreground, background);
                }
                if selection.is_some_and(|selection| selection.contains(point)) {
                    background = selection_color;
                    foreground = theme.text;
                } else if current_match
                    .as_ref()
                    .is_some_and(|found| found.contains(&point))
                {
                    background = current_match_color;
                    foreground = theme.text;
                } else if !search_matches.is_empty() {
                    while search_matches
                        .get(next_search_match)
                        .is_some_and(|found| *found.end() < point)
                    {
                        next_search_match += 1;
                    }
                    if search_matches
                        .get(next_search_match)
                        .is_some_and(|found| found.contains(&point))
                    {
                        background = match_color;
                        foreground = theme.text;
                    }
                }
                cells.push(TerminalCell {
                    ch,
                    zerowidth,
                    foreground,
                    background,
                    bold: cell.flags.contains(Flags::BOLD),
                    italic: cell.flags.contains(Flags::ITALIC),
                    underline: cell.flags.intersects(Flags::ALL_UNDERLINES)
                        || hovered_link.is_some_and(|bounds| bounds.contains(&point)),
                    strikeout: cell.flags.contains(Flags::STRIKEOUT),
                });
            }
            rendered.push(Arc::new(TerminalRow::build(row_idx, &cells, theme)));
            if cursor_shape == CursorShape::Block
                && cursor_row == row_idx as i32
                && cursor_column < columns
            {
                let wide = row
                    .get(cursor_column + 1)
                    .is_some_and(|cell| cell.flags.contains(Flags::WIDE_CHAR_SPACER));
                for cell in &mut cells[cursor_column..=cursor_column + usize::from(wide)] {
                    cell.background = theme.text;
                    cell.foreground = theme.terminal;
                }
                block_cursor_row = Some(TerminalRow::build(row_idx, &cells, theme));
            }
        }

        let snapshot = Arc::new(TerminalSnapshot {
            rows: rendered,
            block_cursor_row,
            selection,
            display_offset,
            history_size,
            cursor_shape,
            cursor_position,
        });
        *cache = Some((key, snapshot.clone()));
        snapshot
    }
}

impl TerminalRow {
    fn build(row_idx: usize, row: &[TerminalCell<'_>], theme: Theme) -> Self {
        let mut bg_rects: Vec<TerminalBgRect> = Vec::new();
        let mut block_rects: Vec<TerminalSubcellRect> = Vec::new();
        let mut batched_runs: Vec<TerminalBatchedRun> = Vec::new();

        let mut active_batch: Option<(usize, usize, bool, String, TextRun)> = None;

        for (col_idx, cell) in row.iter().enumerate() {
            if cell.background != theme.terminal {
                if let Some(last) = bg_rects.last_mut().filter(|r| {
                    r.row == row_idx && r.end_col == col_idx && r.color == cell.background
                }) {
                    last.end_col = col_idx + 1;
                } else {
                    bg_rects.push(TerminalBgRect {
                        row: row_idx,
                        start_col: col_idx,
                        end_col: col_idx + 1,
                        color: cell.background,
                    });
                }
            }

            if cell.ch == '\0' {
                continue;
            }
            let len = cell.ch.len_utf8()
                + cell
                    .zerowidth
                    .map_or(0, |zw| zw.iter().map(|c| c.len_utf8()).sum::<usize>());
            let custom_drawn = collect_custom_terminal_glyph_rects(
                row_idx,
                col_idx,
                cell.ch,
                cell.foreground,
                &mut block_rects,
            );
            let draw_char = if custom_drawn { ' ' } else { cell.ch };
            let is_blank_undecorated = draw_char == ' '
                && (custom_drawn || cell.zerowidth.is_none())
                && !cell.underline
                && !cell.strikeout;
            if is_blank_undecorated {
                if let Some((start_col, _, _, batch_text, batch_style)) = active_batch.take() {
                    batched_runs.push(TerminalBatchedRun {
                        row: row_idx,
                        start_col,
                        text: SharedString::from(batch_text),
                        style: batch_style,
                    });
                }
                continue;
            }

            let mut run_font = terminal_font_for_char(draw_char);
            if cell.bold {
                run_font.weight = FontWeight::BOLD;
            }
            if cell.italic {
                run_font.style = FontStyle::Italic;
            }
            let cell_text_run = TextRun {
                len: if custom_drawn { 1 } else { len },
                font: run_font,
                color: cell.foreground,
                background_color: None,
                underline: cell.underline.then_some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(cell.foreground),
                    wavy: false,
                }),
                strikethrough: cell.strikeout.then_some(StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(cell.foreground),
                }),
            };
            let breaks_after = !draw_char.is_ascii()
                || is_wide_terminal_char(draw_char)
                || (!custom_drawn && cell.zerowidth.is_some_and(|zw| !zw.is_empty()));

            if let Some((_, end_col, prev_breaks, batch_text, batch_style)) = active_batch.as_mut()
            {
                if !*prev_breaks
                    && !breaks_after
                    && *end_col == col_idx
                    && batch_style.font == cell_text_run.font
                    && batch_style.color == cell_text_run.color
                    && batch_style.underline == cell_text_run.underline
                    && batch_style.strikethrough == cell_text_run.strikethrough
                {
                    batch_text.push(draw_char);
                    if !custom_drawn && let Some(zw) = cell.zerowidth {
                        batch_text.extend(zw);
                    }
                    batch_style.len += cell_text_run.len;
                    *end_col = col_idx + 1;
                    *prev_breaks = breaks_after;
                    continue;
                }
                let (start_col, _, _, batch_text, batch_style) = active_batch.take().unwrap();
                batched_runs.push(TerminalBatchedRun {
                    row: row_idx,
                    start_col,
                    text: SharedString::from(batch_text),
                    style: batch_style,
                });
            }

            let mut batch_text = String::with_capacity(16);
            batch_text.push(draw_char);
            if !custom_drawn && let Some(zw) = cell.zerowidth {
                batch_text.extend(zw);
            }
            active_batch = Some((
                col_idx,
                col_idx + 1,
                breaks_after,
                batch_text,
                cell_text_run,
            ));
        }

        if let Some((start_col, _, _, batch_text, batch_style)) = active_batch.take() {
            batched_runs.push(TerminalBatchedRun {
                row: row_idx,
                start_col,
                text: SharedString::from(batch_text),
                style: batch_style,
            });
        }
        Self {
            bg_rects,
            block_rects,
            batched_runs,
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.sender.shutdown();
    }
}

/// Adapts the alacritty grid to the overlay scrollbar: the scrollback history
/// is the content above the viewport, and `display_offset` is how far back up
/// into it the view currently sits (0 = pinned to the live bottom).
#[derive(Clone)]
struct TerminalScrollbarTarget {
    term: Arc<FairMutex<Term<TerminalEventProxy>>>,
    dirty: Arc<TerminalDamage>,
    viewport_rows: usize,
    history_size: usize,
    display_offset: usize,
}

impl scrollbar::Scrollable for TerminalScrollbarTarget {
    fn viewport_height(&self) -> Pixels {
        px(self.viewport_rows as f32 * TERMINAL_CELL_HEIGHT)
    }

    fn max_offset(&self) -> Pixels {
        px(self.history_size as f32 * TERMINAL_CELL_HEIGHT)
    }

    fn scrolled(&self) -> Pixels {
        let lines_above = self.history_size.saturating_sub(self.display_offset);
        px(lines_above as f32 * TERMINAL_CELL_HEIGHT)
    }

    fn scroll_to(&self, offset: Pixels) {
        let mut term = self.term.lock_unfair();
        let target_offset = (term.grid().history_size() as f32
            - f32::from(offset) / TERMINAL_CELL_HEIGHT)
            .round()
            .max(0.0) as usize;
        let delta = target_offset as i32 - term.grid().display_offset() as i32;
        if delta != 0 {
            term.scroll_display(Scroll::Delta(delta));
            self.dirty.mark_redraw();
        }
    }
}

/// One grid cell ready for row assembly. `ch == '\0'` marks a wide-character
/// spacer, which contributes nothing to the row text. Keeping a `char` plus a
/// borrowed combining-mark slice — instead of a heap `String` per cell — keeps
/// snapshot rebuilds allocation-light while output streams.
#[derive(Clone, Copy)]
struct TerminalCell<'a> {
    ch: char,
    zerowidth: Option<&'a [char]>,
    foreground: Hsla,
    background: Hsla,
    bold: bool,
    italic: bool,
    underline: bool,
    strikeout: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TerminalBgRect {
    row: usize,
    start_col: usize,
    end_col: usize,
    color: Hsla,
}

const TERMINAL_SUBCELL_COLS: usize = 8;
const TERMINAL_SUBCELL_ROWS: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq)]
struct TerminalSubcellRect {
    sub_col: usize,
    sub_row: usize,
    col_span: usize,
    row_span: usize,
    color: Hsla,
}

#[derive(Clone)]
struct TerminalBatchedRun {
    row: usize,
    start_col: usize,
    text: SharedString,
    style: TextRun,
}

#[derive(Default)]
struct TerminalSnapshot {
    rows: Vec<Arc<TerminalRow>>,
    block_cursor_row: Option<TerminalRow>,
    selection: Option<alacritty_terminal::selection::SelectionRange>,
    display_offset: usize,
    history_size: usize,
    cursor_shape: CursorShape,
    cursor_position: Option<(usize, usize)>,
}

impl TerminalSnapshot {
    fn paint_rows(&self, style: TerminalCursorStyle) -> impl Iterator<Item = &TerminalRow> {
        self.rows.iter().enumerate().map(move |(index, row)| {
            if style == TerminalCursorStyle::Solid
                && self.cursor_position.is_some_and(|(y, _)| index == y)
                && let Some(cursor) = &self.block_cursor_row
            {
                cursor
            } else {
                row.as_ref()
            }
        })
    }
}

struct TerminalRow {
    bg_rects: Vec<TerminalBgRect>,
    block_rects: Vec<TerminalSubcellRect>,
    batched_runs: Vec<TerminalBatchedRun>,
}

#[derive(Clone, PartialEq, Eq)]
struct TerminalSnapshotKey {
    columns: usize,
    rows: usize,
    is_dark: bool,
    text_color: u32,
    terminal_color: u32,
    selection_color: u32,
    hovered_link: Option<Match>,
    /// The find bar's generation while it is open; it changes with the query
    /// and the current match.
    search_generation: Option<u64>,
}

struct TerminalComposition {
    text: String,
    selection: Range<usize>,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
enum SelectionPhase {
    #[default]
    Idle,
    Pending(Point<Pixels>),
    Selecting,
}

fn selection_drag_threshold_exceeded(origin: Point<Pixels>, current: Point<Pixels>) -> bool {
    let dx = f32::from(current.x - origin.x);
    let dy = f32::from(current.y - origin.y);
    dx * dx + dy * dy > TERMINAL_SELECTION_DRAG_THRESHOLD * TERMINAL_SELECTION_DRAG_THRESHOLD
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TerminalLink {
    value: String,
    bounds: Match,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TerminalLinkTarget {
    Url(String),
    File {
        path: PathBuf,
        location: Option<(usize, Option<usize>)>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalCursorStyle {
    Solid,
    Outline,
    Hidden,
}

struct TerminalCursorBlink {
    visible: bool,
    enabled: bool,
    epoch: usize,
    _task: Task<()>,
}

impl TerminalCursorBlink {
    fn new() -> Self {
        Self {
            visible: true,
            enabled: false,
            epoch: 0,
            _task: Task::ready(()),
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.enabled {
            return;
        }

        self.enabled = true;
        self.visible = true;
        let epoch = self.next_epoch();
        self.schedule_blink(epoch, TERMINAL_CURSOR_BLINK_INTERVAL, cx);
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if !self.enabled && self.visible {
            return;
        }

        self.enabled = false;
        self.visible = true;
        self.next_epoch();
        cx.notify();
    }

    fn pause(&mut self, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }

        self.visible = true;
        let epoch = self.next_epoch();
        self.schedule_blink(epoch, TERMINAL_CURSOR_BLINK_PAUSE, cx);
        cx.notify();
    }

    fn blink(&mut self, epoch: usize, cx: &mut Context<Self>) {
        if !self.enabled || epoch != self.epoch {
            return;
        }

        self.visible = !self.visible;
        let epoch = self.next_epoch();
        self.schedule_blink(epoch, TERMINAL_CURSOR_BLINK_INTERVAL, cx);
        cx.notify();
    }

    fn schedule_blink(&mut self, epoch: usize, delay: Duration, cx: &mut Context<Self>) {
        self._task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| this.blink(epoch, cx));
            }
        });
    }

    fn next_epoch(&mut self) -> usize {
        self.epoch = self.epoch.wrapping_add(1);
        self.epoch
    }

    fn visible(&self) -> bool {
        self.visible
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TerminalPasteContent {
    Text(String),
    Image { format: ImageFormat, bytes: Vec<u8> },
    Paths(Vec<PathBuf>),
}

fn first_clipboard_paths(clipboard: &ClipboardItem) -> Option<Vec<PathBuf>> {
    let paths: Vec<PathBuf> = clipboard
        .entries()
        .iter()
        .filter_map(|entry| match entry {
            ClipboardEntry::ExternalPaths(external) if !external.paths().is_empty() => {
                Some(external.paths().iter().cloned())
            }
            _ => None,
        })
        .flatten()
        .collect();
    (!paths.is_empty()).then_some(paths)
}

fn first_clipboard_image(clipboard: &ClipboardItem) -> Option<TerminalPasteContent> {
    clipboard.entries().iter().find_map(|entry| match entry {
        ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
            Some(TerminalPasteContent::Image {
                format: image.format,
                bytes: image.bytes.clone(),
            })
        }
        _ => None,
    })
}

fn extract_terminal_paste_content(clipboard: &ClipboardItem) -> Option<TerminalPasteContent> {
    if matches!(
        clipboard.entries().first(),
        Some(ClipboardEntry::Image(_) | ClipboardEntry::ExternalPaths(_))
    ) {
        if let Some(paths) = first_clipboard_paths(clipboard) {
            return Some(TerminalPasteContent::Paths(paths));
        }
        if let Some(image) = first_clipboard_image(clipboard) {
            return Some(image);
        }
    }

    if let Some(text) = clipboard.text().filter(|t| !t.is_empty()) {
        return Some(TerminalPasteContent::Text(text));
    }

    first_clipboard_paths(clipboard)
        .map(TerminalPasteContent::Paths)
        .or_else(|| first_clipboard_image(clipboard))
}

fn clipboard_has_paste_content(clipboard: &ClipboardItem) -> bool {
    extract_terminal_paste_content(clipboard).is_some()
}

#[cfg(test)]
fn shell_quote_path(path: &Path) -> String {
    shell_quote_path_for_target(path, cfg!(windows))
}

fn shell_quote_path_for_target(path: &Path, windows_target: bool) -> String {
    let path_str = path.to_string_lossy();
    let windows_path = path_str.contains('\\') || lexical_path::has_drive_prefix(&path_str);
    let is_safe = !path_str.is_empty()
        && path_str.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '/' | ':' | '.' | '_' | '-')
                || (windows_path && c == '\\')
        });
    if is_safe {
        return path_str.into_owned();
    }

    if windows_path || (windows_target && !path_str.starts_with('/')) {
        if (path_str.contains('$') || path_str.contains('`')) && !path_str.contains('\'') {
            format!("'{path_str}'")
        } else {
            let escaped = path_str.replace('"', "\\\"");
            format!("\"{escaped}\"")
        }
    } else {
        let escaped = path_str.replace('\'', "'\\''");
        format!("'{escaped}'")
    }
}

/// Agent CLIs accept only PNG and JPEG, while clipboards also carry BMP (every
/// Windows screenshot) and TIFF. Re-encode those as PNG; anything that does not
/// decode is passed through unchanged.
fn paste_image_as_png(format: ImageFormat, bytes: Vec<u8>) -> (ImageFormat, Vec<u8>) {
    if matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Svg
    ) {
        return (format, bytes);
    }
    let mut png = Vec::new();
    let encoded = image::load_from_memory(&bytes).and_then(|decoded| {
        decoded.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
    });
    match encoded {
        Ok(()) => (ImageFormat::Png, png),
        Err(_) => (format, bytes),
    }
}

fn join_shell_paths_for_target(paths: &[PathBuf], windows_target: bool) -> String {
    paths
        .iter()
        .map(|path| shell_quote_path_for_target(path, windows_target))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The image format a copied file's extension names, for files that can be
/// uploaded to a daemon host the way a clipboard image is.
fn image_format_for_path(path: &Path) -> Option<ImageFormat> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let mime = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        _ => return None,
    };
    ImageFormat::from_mime_type(mime)
}

/// What pasting copied files or folders into a daemon terminal produced: host
/// paths for the uploaded payloads, and how many items failed to upload.
#[derive(Debug, Default)]
struct UploadedPastePaths {
    paths: Vec<PathBuf>,
    skipped: usize,
}

const MAX_PASTED_UPLOAD_BYTES: u64 = 32 * 1024 * 1024;
/// Upper bound on files uploaded for one pasted directory.
const MAX_PASTED_UPLOAD_FILES: usize = 256;

fn stage_pasted_file_on_daemon(
    daemon: &waku_client::DaemonSupervisor,
    batch_id: uuid::Uuid,
    name: &str,
    relative_path: &str,
    bytes: Vec<u8>,
) -> Result<PathBuf> {
    let response = daemon.client().request(
        uuid::Uuid::nil(),
        uuid::Uuid::nil(),
        waku_client::Command::StagePastedFile {
            batch_id,
            name: name.to_owned(),
            relative_path: relative_path.to_owned(),
            bytes,
        },
    )?;
    match response {
        waku_client::ResponsePayload::PastedFile { path } => Ok(path),
        _ => anyhow::bail!("Waku daemon returned an invalid pasted file response"),
    }
}

fn save_pasted_image(
    launcher: TerminalLauncher,
    format: ImageFormat,
    bytes: Vec<u8>,
) -> Result<PathBuf> {
    let (format, bytes) = paste_image_as_png(format, bytes);
    let ext = match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Webp => "webp",
        ImageFormat::Gif => "gif",
        ImageFormat::Svg => "svg",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Tiff => "tiff",
        _ => "png",
    };
    let file_name = format!(
        "narel-paste-{}-{}.{}",
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        &uuid::Uuid::new_v4().simple().to_string()[..6],
        ext
    );
    // A daemon terminal's shell runs on the daemon host, so the image has to
    // land there. A desktop temp path would mean nothing to that shell, so a
    // failed upload is an error rather than a local fallback.
    if let TerminalLauncher::Daemon(daemon) = launcher {
        return stage_pasted_file_on_daemon(
            &daemon,
            uuid::Uuid::new_v4(),
            &file_name,
            &file_name,
            bytes,
        );
    }
    let temp_path = std::env::temp_dir().join(file_name);
    std::fs::write(&temp_path, bytes)?;
    Ok(temp_path)
}

fn join_relative_slash_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn save_pasted_attachment(launcher: TerminalLauncher, path: &Path) -> Result<PathBuf> {
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("could not read pasted file {}", path.display()))?;
    if metadata.file_type().is_symlink() {
        anyhow::bail!("symbolic links cannot be pasted: {}", path.display());
    }
    let TerminalLauncher::Daemon(daemon) = launcher else {
        anyhow::ensure!(
            metadata.is_file() || metadata.is_dir(),
            "pasted item is not a file or directory: {}",
            path.display()
        );
        return Ok(path.to_path_buf());
    };
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| anyhow::anyhow!("pasted item has no file name: {}", path.display()))?
        .to_owned();
    if metadata.is_file() {
        anyhow::ensure!(
            metadata.len() <= MAX_PASTED_UPLOAD_BYTES,
            "pasted file is larger than 32 MB: {}",
            path.display()
        );
        let bytes = std::fs::read(path)
            .with_context(|| format!("could not read pasted file {}", path.display()))?;
        return stage_pasted_file_on_daemon(&daemon, uuid::Uuid::new_v4(), &name, &name, bytes);
    }
    anyhow::ensure!(
        metadata.is_dir(),
        "pasted item is not a file or directory: {}",
        path.display()
    );
    let batch_id = uuid::Uuid::new_v4();
    let mut pending = vec![path.to_path_buf()];
    let mut entries = Vec::new();
    let mut total_bytes = 0u64;
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory)
            .with_context(|| format!("could not read pasted folder {}", directory.display()))?
        {
            let entry = entry?;
            let entry_path = entry.path();
            let entry_metadata = std::fs::symlink_metadata(&entry_path)?;
            if entry_metadata.file_type().is_symlink() {
                continue;
            }
            if entry_metadata.is_dir() {
                pending.push(entry_path);
                continue;
            }
            if !entry_metadata.is_file() {
                continue;
            }
            anyhow::ensure!(
                entries.len() < MAX_PASTED_UPLOAD_FILES,
                "pasted folder has too many files: {}",
                path.display()
            );
            total_bytes = total_bytes.saturating_add(entry_metadata.len());
            anyhow::ensure!(
                total_bytes <= MAX_PASTED_UPLOAD_BYTES,
                "pasted folder is larger than 32 MB: {}",
                path.display()
            );
            let relative = entry_path
                .strip_prefix(path)
                .map(join_relative_slash_path)
                .unwrap_or_else(|_| String::new());
            anyhow::ensure!(
                !relative.is_empty(),
                "pasted folder entry has no relative path: {}",
                entry_path.display()
            );
            entries.push((entry_path, format!("{name}/{relative}")));
        }
    }
    anyhow::ensure!(
        !entries.is_empty(),
        "pasted folder is empty: {}",
        path.display()
    );
    let mut staged = None;
    for (entry_path, relative) in entries {
        let bytes = std::fs::read(&entry_path)
            .with_context(|| format!("could not read pasted file {}", entry_path.display()))?;
        staged = Some(stage_pasted_file_on_daemon(
            &daemon, batch_id, &name, &relative, bytes,
        )?);
    }
    staged.ok_or_else(|| anyhow::anyhow!("pasted folder is empty: {}", path.display()))
}

/// Copied files and directories live on this machine, not on the daemon host.
/// Images are re-encoded to PNG and staged as files; directories upload their
/// file tree under one staged folder.
fn upload_pasted_paths(launcher: TerminalLauncher, paths: Vec<PathBuf>) -> UploadedPastePaths {
    let mut uploaded = UploadedPastePaths::default();
    for path in paths {
        let is_uploadable_image = std::fs::symlink_metadata(&path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAX_PASTED_UPLOAD_BYTES)
            && image_format_for_path(&path).is_some();
        let stored = if is_uploadable_image {
            image_format_for_path(&path).and_then(|format| {
                let bytes = std::fs::read(&path).ok()?;
                save_pasted_image(launcher.clone(), format, bytes).ok()
            })
        } else {
            save_pasted_attachment(launcher.clone(), &path).ok()
        };
        match stored {
            Some(stored) => uploaded.paths.push(stored),
            None => uploaded.skipped += 1,
        }
    }
    uploaded
}

/// Something a paste could not do that the user should hear about; the app
/// shows it as a toast.
pub struct TerminalNotice(pub String);

impl EventEmitter<TerminalNotice> for TerminalView {}

/// A program in an unfocused terminal rang the bell or posted a desktop
/// notification; the app relays it as a system notification.
pub struct TerminalAttention {
    pub title: String,
    pub body: String,
}

pub(crate) struct TerminalCommandStatusChanged;
impl EventEmitter<TerminalCommandStatusChanged> for TerminalView {}

impl EventEmitter<TerminalAttention> for TerminalView {}

#[derive(Clone)]
pub(crate) struct WorkspaceFileDrag {
    pub daemon: waku_client::DaemonSupervisor,
    pub path: PathBuf,
}

impl Render for WorkspaceFileDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::current(cx);
        div()
            .bg(theme.surface)
            .rounded(px(6.))
            .px(px(8.))
            .py(px(4.))
            .text_color(theme.text)
            .text_size(sp(12.))
            .child(
                self.path
                    .to_string_lossy()
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
            )
    }
}

/// A file path link clicked in the terminal; the app opens workspace files
/// in its Files panel and reveals anything else in the system file manager.
/// `local_terminal` pins which filesystem semantics produced the path.
pub struct TerminalOpenFile {
    pub path: PathBuf,
    pub location: Option<(usize, Option<usize>)>,
    pub local_terminal: bool,
}

impl EventEmitter<TerminalOpenFile> for TerminalView {}

/// The terminal gained focus. The bottom panel listens to keep its tracked
/// pane in step with the pane the user actually clicked.
pub struct TerminalFocused;

impl EventEmitter<TerminalFocused> for TerminalView {}

#[derive(Clone, Copy)]
enum PasteKind {
    Clipboard,
    Reference,
}

pub struct TerminalView {
    pub(crate) persistent_id: uuid::Uuid,
    session: Option<TerminalSession>,
    launcher: TerminalLauncher,
    remote_closed: Arc<AtomicBool>,
    fallback_cwd: Option<PathBuf>,
    error: Option<String>,
    focus_handle: FocusHandle,
    working_directory: PathBuf,
    title: String,
    custom_title: bool,
    exited: bool,
    terminating: bool,
    pending_paste: Option<(String, PasteKind)>,
    reconnecting: bool,
    scroll_accumulator: f32,
    panel_width: f32,
    /// Height the terminal is allowed to fill. `None` keeps the right panel's
    /// assumption that the grid stretches from below the app header to the
    /// window bottom; the bottom panel supplies its own height so the PTY's
    /// row count matches what is actually visible.
    panel_height: Option<f32>,
    /// Advance width of one grid cell, measured from the terminal font on
    /// first render so grid math matches what `StyledText` actually lays out.
    measured_cell_width: Option<f32>,
    scrollbar_state: Rc<ScrollbarState>,
    grid_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    cursor_position: Option<(usize, usize)>,
    composition: Option<TerminalComposition>,
    selection_phase: SelectionPhase,
    copy_on_select: bool,
    /// Viewport `(column, row)` last sent for an active mouse-reported press
    /// or drag when the running TUI has enabled [`TermMode::MOUSE_MODE`].
    mouse_reported_cell: Option<(usize, usize)>,
    /// Last cell reported for button-less motion under `1003`, so moving
    /// within one cell does not flood the PTY.
    mouse_motion_cell: Option<(usize, usize)>,
    hovered_link: Option<TerminalLink>,
    /// Keys whose kitty press/repeat reached the shell; only those keys may
    /// send a release, so an app shortcut does not leave an unmatched release.
    /// Keyed by key name, not the whole keystroke: releasing a modifier before
    /// the key must not lose its release event.
    kitty_reported_keys: HashSet<String>,
    cursor_blink: gpui::Entity<TerminalCursorBlink>,
    cursor_focus_tracking_started: bool,
    /// Window active and this terminal focused, as last reported to the
    /// program through focus events (`CSI I` / `CSI O`).
    focused: bool,
    /// A bell or notification arrived while unfocused; cleared on focus.
    needs_attention: bool,
    context_menu: ContextMenuHandle,
    /// The bottom panel hosts this terminal behind its own tab strip: the
    /// built-in toolbar is dropped (the tab carries status and title) and
    /// ctrl+pageup/pagedown cycle the panel's terminals instead of reaching
    /// the shell.
    bottom_panel_tabs: bool,
    can_split: bool,
    /// ConPTY asked for win32-input-mode (`CSI ? 9001 h`), so keys it would
    /// otherwise lose (Shift+Enter, Ctrl+Enter) go as full console key events.
    win32_input: bool,
    win32_pressed_keys: HashMap<String, Keystroke>,
    /// Whether `FOCUS_IN_OUT` was already active when the current local
    /// command started (`OSC 133;C`), so leaked `?1004h` from a crashed TUI
    /// can be cleared when the command ends.
    command_focus_baseline: Option<bool>,
    /// When the shell reported (OSC 133 C) that the running command started.
    command_started: Option<Instant>,
    /// The last command's non-zero exit status, until the next one runs.
    failed_exit_code: Option<i32>,
    /// The open find bar; `None` while closed.
    search: Option<TerminalSearch>,
    /// The last query, restored when the find bar reopens.
    last_search_query: String,
    _subscriptions: Vec<Subscription>,
}

/// Find-in-terminal over the screen and scrollback.
///
/// A worker finds the current match in scrollback. Rendering highlights a
/// bounded viewport range using the compiled query returned by that worker.
struct TerminalSearch {
    query: gpui::Entity<TextInput>,
    text: String,
    regex: Option<RegexSearch>,
    match_cells: usize,
    current: Option<Match>,
    revision: Option<u64>,
    pending: Option<Task<()>>,
    generation: u64,
    previous_focus: FocusHandle,
    next_focus: FocusHandle,
    close_focus: FocusHandle,
    _subscription: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminalSearchAction {
    Query,
    Next,
    Previous,
    Refresh,
}

struct TerminalSearchResult {
    revision: u64,
    regex: Option<RegexSearch>,
    match_cells: usize,
    current: Option<Match>,
}

async fn search_terminal_grid(
    term: Arc<FairMutex<Term<TerminalEventProxy>>>,
    dirty: Arc<TerminalDamage>,
    text: String,
    current: Option<Match>,
    searched_revision: Option<u64>,
    action: TerminalSearchAction,
) -> Option<TerminalSearchResult> {
    // Match the terminal emulator's smart-case and wide-cell behavior. The
    // query is literal, so only its own cell span can straddle a batch edge.
    let mut result = TerminalSearchResult {
        revision: dirty.revision(),
        regex: RegexSearch::new(&regex::escape(&text)).ok(),
        match_cells: text.len().saturating_mul(3),
        current: None,
    };
    let Some(regex) = result.regex.as_mut() else {
        return Some(result);
    };
    let overlap = result.match_cells;
    let (top, columns, cells, viewport_end, current) = {
        let grid = term.lock();
        result.revision = dirty.revision();
        let top = grid.topmost_line();
        let columns = grid.columns();
        let cells = grid.total_lines() * columns;
        let viewport_end = cells - grid.grid().display_offset() * columns - 1;
        let current = current.filter(|found| {
            let valid_point = |point: &TerminalPoint| {
                (top..=grid.bottommost_line()).contains(&point.line) && point.column.0 < columns
            };
            valid_point(found.start())
                && valid_point(found.end())
                && (searched_revision == Some(result.revision)
                    || (overlap <= TERMINAL_SEARCH_BATCH_CELLS
                        && grid
                            .regex_search_right(regex, *found.start(), *found.end())
                            .as_ref()
                            == Some(found)))
        });
        (top, columns, cells, viewport_end, current)
    };
    if action == TerminalSearchAction::Refresh && current.is_some() {
        result.current = current;
        return Some(result);
    }
    let index = |point: TerminalPoint| (point.line.0 - top.0) as usize * columns + point.column.0;
    let (direction, ranges) = match (action, current) {
        (TerminalSearchAction::Next, Some(found)) => {
            let origin = (index(*found.end()) + 1) % cells;
            (Direction::Right, [origin..cells, 0..origin])
        }
        (TerminalSearchAction::Previous, Some(found)) => {
            let end = (index(*found.start()) + cells - 1) % cells + 1;
            (Direction::Left, [0..end, end..cells])
        }
        _ => (
            Direction::Left,
            [0..viewport_end + 1, viewport_end + 1..cells],
        ),
    };
    // Unusually long literals can span more than a batch. Copy the grid in
    // short reads so matching such a literal still leaves the live grid free.
    let copied = if overlap > TERMINAL_SEARCH_BATCH_CELLS {
        let rows = cells / columns;
        let mut copy = Term::new(
            Config::default(),
            &TerminalDimensions { columns, rows: 2 },
            VoidListener,
        );
        *copy.grid_mut() = Grid::new(rows, columns, 0);
        let batch_rows = (TERMINAL_SEARCH_BATCH_CELLS / columns).max(1);
        for first in (0..rows).step_by(batch_rows) {
            {
                let grid = term.lock();
                if dirty.revision() != result.revision {
                    return None;
                }
                for row in first..(first + batch_rows).min(rows) {
                    copy.grid_mut()[Line(row as i32)].clone_from(&grid.grid()[top + row]);
                }
            }
            smol::future::yield_now().await;
        }
        Some(copy)
    } else {
        None
    };
    for mut range in ranges {
        while !range.is_empty() {
            let (first, last) = match direction {
                Direction::Right => {
                    let start = range.start;
                    range.start = (start + TERMINAL_SEARCH_BATCH_CELLS).min(range.end);
                    (start, range.start - 1)
                }
                Direction::Left => {
                    let end = range.end;
                    range.end = end
                        .saturating_sub(TERMINAL_SEARCH_BATCH_CELLS)
                        .max(range.start);
                    (range.end, end - 1)
                }
            };
            let found = if let Some(copy) = &copied {
                terminal_search_batch(copy, regex, direction, first..=last, overlap).map(|found| {
                    let translate = |point: &TerminalPoint| {
                        TerminalPoint::new(point.line + top.0, point.column)
                    };
                    translate(found.start())..=translate(found.end())
                })
            } else {
                let grid = term.lock();
                if dirty.revision() != result.revision {
                    return None;
                }
                terminal_search_batch(&grid, regex, direction, first..=last, overlap)
            };
            if found.is_some() {
                result.current = found;
                return Some(result);
            }
            smol::future::yield_now().await;
        }
    }
    Some(result)
}

fn terminal_search_batch<T>(
    grid: &Term<T>,
    regex: &mut RegexSearch,
    direction: Direction,
    range: std::ops::RangeInclusive<usize>,
    overlap: usize,
) -> Option<Match> {
    let columns = grid.columns();
    let top = grid.topmost_line();
    let cells = grid.total_lines() * columns;
    let point = |index: usize| TerminalPoint::new(top + index / columns, Column(index % columns));
    // The matcher jumps over wide-cell spacers. Put the end beyond the
    // whole glyph so the scan can stop at the batch boundary.
    let endpoint = |index| {
        grid.expand_wide(point(index), direction)
            .grid_clamp(grid, Boundary::Grid)
    };
    let (first, last) = range.into_inner();
    match direction {
        Direction::Right => grid
            .regex_search_right(
                regex,
                point(first),
                endpoint(last.saturating_add(overlap).min(cells - 1)),
            )
            .filter(|found| *found.start() <= point(last)),
        Direction::Left => grid
            .regex_search_left(regex, point(last), endpoint(first.saturating_sub(overlap)))
            .filter(|found| *found.end() >= point(first)),
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        self.remote_closed.store(true, Ordering::Release);
    }
}

impl TerminalView {
    pub(crate) fn terminate(&mut self, cx: &mut Context<Self>) {
        if self.terminating || self.exited {
            return;
        }
        if let TerminalLauncher::Daemon(daemon) = &self.launcher {
            self.terminating = true;
            cx.notify();
            let daemon = daemon.clone();
            let id = self.persistent_id;
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        daemon
                            .client()
                            .request(id, id, waku_client::Command::CloseTerminal)
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.finish_termination(result.map(|_| ()), cx);
                });
            })
            .detach();
        } else {
            self.finish_termination(Ok(()), cx);
        }
    }

    fn finish_termination(&mut self, result: Result<()>, cx: &mut Context<Self>) {
        self.terminating = false;
        match result {
            Ok(()) => {
                self.remote_closed.store(true, Ordering::Release);
                if let Some(session) = &self.session {
                    session.sender.shutdown();
                }
                self.exited = true;
                self.reconnecting = false;
            }
            Err(error) => cx.emit(TerminalNotice(error.to_string())),
        }
        cx.notify();
    }

    pub(crate) fn close_daemon_session(&self) {
        self.remote_closed.store(true, Ordering::Release);
        if let Some(session) = &self.session {
            session.sender.shutdown();
        }
        if let TerminalLauncher::Daemon(daemon) = &self.launcher {
            let _ = daemon.client().notify(
                self.persistent_id,
                self.persistent_id,
                waku_client::Command::CloseTerminal,
            );
        }
    }

    pub(crate) fn restart(&mut self, cx: &mut Context<Self>) {
        if self.terminating {
            return;
        }
        self.remote_closed.store(true, Ordering::Release);
        if let Some(session) = self.session.take() {
            session.sender.shutdown();
        }
        self.remote_closed = Arc::new(AtomicBool::new(false));
        self.error = None;
        self.exited = false;
        self.reconnecting = false;
        self.needs_attention = false;
        self.selection_phase = SelectionPhase::Idle;
        self.win32_input = false;
        self.win32_pressed_keys.clear();
        self.command_focus_baseline = None;
        self.command_started = None;
        self.set_failed_exit_code(None, cx);
        if let Some(search) = self.search.as_mut() {
            search.pending = None;
            search.current = None;
            search.revision = None;
        }
        self.spawn_session(true, cx);
        cx.notify();
    }

    #[allow(dead_code)]
    pub fn new(
        working_directory: PathBuf,
        launcher: TerminalLauncher,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_fallback(working_directory, None, launcher, cx)
    }

    pub(crate) fn new_with_fallback(
        working_directory: PathBuf,
        fallback_cwd: Option<PathBuf>,
        launcher: TerminalLauncher,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_identity(
            working_directory,
            fallback_cwd,
            launcher,
            uuid::Uuid::new_v4(),
            true,
            cx,
        )
    }

    #[allow(dead_code)]
    pub(crate) fn restore(
        working_directory: PathBuf,
        launcher: TerminalLauncher,
        id: uuid::Uuid,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::restore_with_fallback(working_directory, None, launcher, id, cx)
    }

    pub(crate) fn restore_with_fallback(
        working_directory: PathBuf,
        fallback_cwd: Option<PathBuf>,
        launcher: TerminalLauncher,
        id: uuid::Uuid,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_identity(working_directory, fallback_cwd, launcher, id, false, cx)
    }

    fn spawn_session(&mut self, create: bool, cx: &mut Context<Self>) {
        let terminal_cwd = self.working_directory.clone();
        let fallback_cwd = self.fallback_cwd.clone();
        let session_launcher = self.launcher.clone();
        let reply_colors = TerminalReplyColors::new(Theme::current(cx));
        let persistent_id = self.persistent_id;
        let remote_closed = self.remote_closed.clone();
        cx.spawn(async move |this, cx| {
            let (initial_columns, initial_rows) = this
                .read_with(cx, |this, _| this.estimated_grid_size())
                .unwrap_or((80, 24));
            let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
            let _ = wake_tx.try_send(());
            let started = cx
                .background_executor()
                .spawn(async move {
                    TerminalSession::new(
                        &terminal_cwd,
                        fallback_cwd,
                        initial_columns,
                        initial_rows,
                        session_launcher,
                        reply_colors,
                        (persistent_id, create),
                        remote_closed,
                        wake_tx,
                    )
                })
                .await;
            let damage = started.as_ref().ok().map(|session| session.dirty.clone());
            if this
                .update(cx, |this, cx| {
                    match started {
                        Ok(session) => this.session = Some(session),
                        Err(error) => {
                            this.error = Some(error.to_string());
                            this.exited = true;
                        }
                    }
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            let Some(damage) = damage else {
                return;
            };
            let mut last_poll: Option<Instant> = None;
            let mut backlog = false;
            while backlog || wake_rx.recv().await.is_ok() {
                let interval = damage.next_interval();
                if let Some(last) = last_poll
                    && let Some(delay) = interval.checked_sub(last.elapsed())
                {
                    cx.background_executor().timer(delay).await;
                }
                last_poll = Some(Instant::now());
                let Ok(Some(more)) = this.update(cx, |this, cx| {
                    if this.poll(cx) {
                        cx.notify();
                    }
                    let session = this.session.as_ref()?;
                    (!this.exited && this.error.is_none()).then(|| !session.ui_events.is_empty())
                }) else {
                    break;
                };
                backlog = more;
            }
        })
        .detach();
    }

    fn with_identity(
        working_directory: PathBuf,
        fallback_cwd: Option<PathBuf>,
        launcher: TerminalLauncher,
        persistent_id: uuid::Uuid,
        create: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let context_menu = ContextMenuHandle::new(cx);
        let cursor_blink = cx.new(|_| TerminalCursorBlink::new());
        let subscriptions = vec![cx.observe(&cursor_blink, |_, _, cx| cx.notify())];

        let mut view = Self {
            persistent_id,
            session: None,
            launcher,
            remote_closed: Arc::new(AtomicBool::new(false)),
            fallback_cwd,
            error: None,
            focus_handle: cx.focus_handle(),
            title: tr!("right_panel.terminal"),
            custom_title: false,
            working_directory,
            exited: false,
            terminating: false,
            pending_paste: None,
            reconnecting: false,
            scroll_accumulator: 0.0,
            panel_width: DEFAULT_RIGHT_PANEL_WIDTH,
            panel_height: None,
            measured_cell_width: None,
            scrollbar_state: ScrollbarState::new(),
            grid_bounds: Rc::new(Cell::new(None)),
            cursor_position: None,
            composition: None,
            selection_phase: SelectionPhase::Idle,
            copy_on_select: true,
            mouse_reported_cell: None,
            mouse_motion_cell: None,
            hovered_link: None,
            kitty_reported_keys: HashSet::new(),
            cursor_blink,
            cursor_focus_tracking_started: false,
            focused: false,
            needs_attention: false,
            context_menu,
            bottom_panel_tabs: false,
            can_split: false,
            win32_input: false,
            win32_pressed_keys: HashMap::new(),
            command_focus_baseline: None,
            command_started: None,
            failed_exit_code: None,
            search: None,
            last_search_query: String::new(),
            _subscriptions: subscriptions,
        };
        view.spawn_session(create, cx);
        view
    }

    /// An entity with no session and no subscriptions, for tests outside
    /// this module that need terminals without a live PTY.
    #[cfg(test)]
    pub(crate) fn inert_test_view_entity(cx: &mut App) -> gpui::Entity<Self> {
        cx.new(Self::inert_test_view_entity_state)
    }

    #[cfg(test)]
    fn inert_test_view_entity_state(cx: &mut Context<Self>) -> Self {
        Self {
            session: None,
            launcher: TerminalLauncher::Local,
            remote_closed: Arc::new(AtomicBool::new(false)),
            fallback_cwd: None,
            persistent_id: uuid::Uuid::new_v4(),
            error: None,
            focus_handle: cx.focus_handle(),
            title: String::new(),
            custom_title: false,
            working_directory: PathBuf::new(),
            exited: false,
            terminating: false,
            pending_paste: None,
            reconnecting: false,
            scroll_accumulator: 0.0,
            panel_width: 320.0,
            panel_height: Some(160.0),
            measured_cell_width: Some(8.0),
            scrollbar_state: ScrollbarState::new(),
            grid_bounds: Rc::new(Cell::new(None)),
            cursor_position: None,
            composition: None,
            selection_phase: SelectionPhase::Idle,
            copy_on_select: true,
            mouse_reported_cell: None,
            mouse_motion_cell: None,
            hovered_link: None,
            kitty_reported_keys: HashSet::new(),
            cursor_blink: cx.new(|_| TerminalCursorBlink::new()),
            cursor_focus_tracking_started: false,
            focused: false,
            needs_attention: false,
            context_menu: ContextMenuHandle::new(cx),
            bottom_panel_tabs: true,
            can_split: true,
            win32_input: false,
            win32_pressed_keys: HashMap::new(),
            command_focus_baseline: None,
            command_started: None,
            failed_exit_code: None,
            search: None,
            last_search_query: String::new(),
            _subscriptions: Vec::new(),
        }
    }

    /// Enable splitting actions and chords for this terminal.
    pub fn with_can_split(mut self) -> Self {
        self.can_split = true;
        self
    }

    /// Let the bottom panel's tab strip own this terminal's chrome.
    pub fn with_bottom_panel_tabs(mut self) -> Self {
        self.bottom_panel_tabs = true;
        self.can_split = true;
        self
    }

    /// Copy text selected with the mouse to the clipboard on release.
    pub fn with_copy_on_select(mut self, enabled: bool) -> Self {
        self.copy_on_select = enabled;
        self
    }

    pub(crate) fn set_copy_on_select(&mut self, enabled: bool) {
        self.copy_on_select = enabled;
    }

    pub fn working_directory(&self) -> &Path {
        &self.working_directory
    }

    /// The shell's OSC title, or the localized default while the shell has
    /// not set one.
    pub fn title(&self) -> &str {
        &self.title
    }

    pub(crate) fn has_custom_title(&self) -> bool {
        self.custom_title
    }

    pub fn exited(&self) -> bool {
        self.exited
    }

    /// Whether a bell or notification arrived since the terminal last had
    /// focus.
    pub fn needs_attention(&self) -> bool {
        self.needs_attention
    }

    pub(crate) fn clear_attention(&mut self, cx: &mut Context<Self>) -> bool {
        if self.needs_attention {
            self.needs_attention = false;
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(crate) fn runtime_id(&self) -> Option<uuid::Uuid> {
        self.session
            .as_ref()
            .and_then(|session| match &session.sender {
                PtyInput::Remote(remote) => Some(remote.runtime_id),
                _ => None,
            })
    }

    pub(crate) fn grid_dimensions(&self) -> (u16, u16) {
        self.session
            .as_ref()
            .map(|session| {
                (
                    session.grid_size.0.min(u16::MAX as usize) as u16,
                    session.grid_size.1.min(u16::MAX as usize) as u16,
                )
            })
            .unwrap_or((80, 24))
    }

    pub fn set_panel_width(&mut self, width: f32) {
        self.panel_width = width;
    }

    pub fn set_panel_height(&mut self, height: f32) {
        self.panel_height = Some(height);
    }

    pub(crate) fn failed_exit_code(&self) -> Option<i32> {
        self.failed_exit_code.filter(|_| !self.exited)
    }

    fn set_failed_exit_code(&mut self, code: Option<i32>, cx: &mut Context<Self>) {
        if self.failed_exit_code != code {
            self.failed_exit_code = code;
            cx.emit(TerminalCommandStatusChanged);
        }
    }

    fn release_win32_keys(&mut self) {
        if let Some(session) = &self.session {
            for (_, pressed) in self.win32_pressed_keys.drain() {
                if let Some(bytes) = win32_input_key_bytes(&pressed, Some(Modifiers::default())) {
                    session.write(bytes);
                }
            }
        } else {
            self.win32_pressed_keys.clear();
        }
    }

    pub fn refresh_localized_text(&mut self, cx: &mut Context<Self>) {
        if !self.custom_title {
            self.title = tr!("right_panel.terminal");
            cx.notify();
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let reconnecting = !self.exited
            && matches!(&session.sender, PtyInput::Remote(remote) if remote.input_client().is_none());
        let mut changed = session.take_dirty() || reconnecting != self.reconnecting;
        if reconnecting && !self.reconnecting {
            self.win32_pressed_keys.clear();
            self.kitty_reported_keys.clear();
        }
        self.reconnecting = reconnecting;
        for _ in 0..100 {
            let Some(event) = self
                .session
                .as_ref()
                .and_then(|session| session.ui_events.try_recv().ok())
            else {
                break;
            };
            changed = true;
            match event {
                TerminalUiEvent::Title(title) => {
                    self.title = title;
                    self.custom_title = true;
                }
                TerminalUiEvent::ResetTitle => {
                    self.title = tr!("right_panel.terminal");
                    self.custom_title = false;
                }
                TerminalUiEvent::WorkingDirectory(cwd) => self.working_directory = cwd,
                TerminalUiEvent::ClipboardStore(text) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
                TerminalUiEvent::Alert(alert) => {
                    // Programs ring and notify for whoever is not watching;
                    // repeated bells while already flagged stay quiet.
                    if self.focused || (alert.is_none() && self.needs_attention) {
                        continue;
                    }
                    self.needs_attention = true;
                    let alert = alert.unwrap_or_else(|| TerminalAlert {
                        title: None,
                        body: tr!("terminal.needs_attention"),
                    });
                    cx.emit(TerminalAttention {
                        title: alert.title.unwrap_or_else(|| self.title.clone()),
                        body: alert.body,
                    });
                }
                TerminalUiEvent::Win32InputMode(enabled) => {
                    if !enabled {
                        self.release_win32_keys();
                    }
                    self.win32_input = enabled;
                }
                TerminalUiEvent::ClearFocusMode => {
                    self.clear_local_focus_mode();
                }
                TerminalUiEvent::ShellMark(mark) => match mark {
                    ShellMark::CommandExecuted => {
                        if self.launcher.is_local() {
                            self.command_focus_baseline = Some(
                                self.win32_input
                                    || self
                                        .session
                                        .as_ref()
                                        .is_some_and(|s| s.mode().contains(TermMode::FOCUS_IN_OUT)),
                            );
                        }
                        self.command_started = Some(Instant::now());
                        self.set_failed_exit_code(None, cx);
                    }
                    ShellMark::CommandFinished(exit_code) => {
                        self.clear_leaked_command_focus_mode();
                        // A finish without a start is a prompt redraw.
                        let Some(started) = self.command_started.take() else {
                            continue;
                        };
                        self.set_failed_exit_code(exit_code.filter(|code| *code != 0), cx);
                        if self.focused || started.elapsed() < LONG_COMMAND_ATTENTION {
                            continue;
                        }
                        self.needs_attention = true;
                        cx.emit(TerminalAttention {
                            title: self.title.clone(),
                            body: match self.failed_exit_code {
                                Some(code) => tr!("terminal.command_failed", code = code),
                                None => tr!("terminal.command_finished"),
                            },
                        });
                    }
                    ShellMark::PromptStart => {
                        self.clear_leaked_command_focus_mode();
                    }
                    ShellMark::CommandStart => {}
                },
                TerminalUiEvent::Exited => {
                    self.set_failed_exit_code(None, cx);
                    self.exited = true;
                }
                TerminalUiEvent::Failed(message) => {
                    self.set_failed_exit_code(None, cx);
                    self.error = Some(message);
                    self.exited = true;
                }
            }
        }
        self.reconnecting &= !self.exited;
        self.refresh_search_for_grid(cx);
        changed
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Keys typed into the find bar bubble through this element too; only
        // the grid itself owns the shell's input.
        if self.search_has_focus(window, cx) {
            return;
        }
        self.pause_cursor_blink(cx);
        let keystroke = &event.keystroke;

        // The platform owns candidate navigation/confirmation while composing.
        // Printable input otherwise reaches its text handler; only a TUI that
        // asked for all keys as escape codes receives CSI u for text. Event
        // reporting alone does not turn text keys into key events.
        if self.has_active_composition(window, cx) {
            return;
        }
        if self.error.is_some() && !keystroke.modifiers.modified() && keystroke.key == "enter" {
            self.restart(cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        let conpty = self.is_windows_target();
        let all_keys_as_escapes = self.session.as_ref().is_some_and(|session| {
            key_encoding_mode(session.mode(), conpty).contains(TermMode::REPORT_ALL_KEYS_AS_ESC)
        });
        if terminal_uses_text_input(event) && !all_keys_as_escapes {
            return;
        }

        // Split, close-pane, and resize chords reach the panel's actions from
        // the focused pane. Only terminals that live in a split tree claim
        // them, so other terminals leave these chords to the shell. The
        // chords stay behind the composition check: an IME owns its keys
        // while composing.
        if self.can_split
            && let Some(chord) = terminal_pane_chord(keystroke)
        {
            match chord {
                PaneChord::SplitRight => cx.dispatch_action(&crate::SplitTerminalRight),
                PaneChord::SplitDown => cx.dispatch_action(&crate::SplitTerminalDown),
                PaneChord::ClosePane => cx.dispatch_action(&crate::CloseTerminalPane),
                PaneChord::ResizeLeft => cx.dispatch_action(&crate::ResizeTerminalPaneLeft),
                PaneChord::ResizeRight => cx.dispatch_action(&crate::ResizeTerminalPaneRight),
                PaneChord::ResizeUp => cx.dispatch_action(&crate::ResizeTerminalPaneUp),
                PaneChord::ResizeDown => cx.dispatch_action(&crate::ResizeTerminalPaneDown),
                PaneChord::FocusLeft => cx.dispatch_action(&crate::FocusTerminalPaneLeft),
                PaneChord::FocusRight => cx.dispatch_action(&crate::FocusTerminalPaneRight),
                PaneChord::FocusUp => cx.dispatch_action(&crate::FocusTerminalPaneUp),
                PaneChord::FocusDown => cx.dispatch_action(&crate::FocusTerminalPaneDown),
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        // The bottom panel's terminals leave ctrl+pageup/pagedown and
        // shift+escape unhandled so the panel's tab-cycle and zoom key bindings
        // (bound in the `BottomPanelTerminal` context) receive them instead of
        // the shell.
        if self.bottom_panel_tabs
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform
            && !keystroke.modifiers.function
            && ((keystroke.modifiers.control
                && !keystroke.modifiers.shift
                && matches!(keystroke.key.as_str(), "pageup" | "pagedown"))
                || (keystroke.modifiers.shift
                    && !keystroke.modifiers.control
                    && keystroke.key == "escape"))
        {
            return;
        }
        if terminal_copy_shortcut_for(
            ClipboardPlatform::CURRENT,
            keystroke,
            self.selected_text().is_some(),
        ) {
            self.copy_selection(cx);
            if !cfg!(target_os = "macos")
                && keystroke.key.eq_ignore_ascii_case("c")
                && !keystroke.modifiers.shift
            {
                if let Some(session) = &self.session {
                    session.term.lock_unfair().selection = None;
                    session.dirty.mark_redraw();
                    cx.notify();
                }
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if terminal_clipboard_modifier_pressed(&keystroke.modifiers)
            && keystroke.key.eq_ignore_ascii_case("a")
        {
            self.select_all(cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        if self.pending_paste.is_some() && keystroke.key == "f10" && keystroke.modifiers.shift {
            self.context_menu.open_context_menu(window, cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if terminal_paste_shortcut_for(ClipboardPlatform::CURRENT, keystroke) {
            self.paste_from_clipboard(cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        let Some(session) = &self.session else {
            return;
        };
        let mode = session.mode();
        if !mode.contains(TermMode::ALT_SCREEN)
            && !keystroke.modifiers.alt
            && ((keystroke.modifiers.shift
                && !keystroke.modifiers.control
                && !keystroke.modifiers.platform)
                || (cfg!(target_os = "macos")
                    && keystroke.modifiers.platform
                    && !keystroke.modifiers.control
                    && !keystroke.modifiers.shift)
                || (!cfg!(target_os = "macos")
                    && keystroke.modifiers.control
                    && keystroke.modifiers.shift
                    && !keystroke.modifiers.platform))
        {
            let scroll = match keystroke.key.as_str() {
                "pageup" => Some(Scroll::PageUp),
                "pagedown" => Some(Scroll::PageDown),
                "home" if !mode.contains(TermMode::APP_CURSOR) => Some(Scroll::Top),
                "end" if !mode.contains(TermMode::APP_CURSOR) => Some(Scroll::Bottom),
                _ => None,
            };
            if let Some(scroll) = scroll {
                session.scroll_display(scroll);
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        if conpty
            && self.win32_input
            && let Some(bytes) = win32_input_key_bytes(keystroke, None)
        {
            if self.write_user_input(bytes, cx) {
                self.win32_pressed_keys
                    .insert(keystroke.key.to_ascii_lowercase(), keystroke.clone());
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if let Some(bytes) =
            kitty_key_bytes(keystroke, event.is_held, key_encoding_mode(mode, conpty))
        {
            if self.write_user_input(bytes, cx) {
                self.kitty_reported_keys.insert(keystroke.key.clone());
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if let Some(bytes) = terminal_key_bytes(keystroke, mode) {
            self.write_user_input(bytes, cx);
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.win32_pressed_keys.is_empty()
            && let Some(pressed) = self
                .win32_pressed_keys
                .remove(&event.keystroke.key.to_ascii_lowercase())
        {
            if let Some(session) = &self.session
                && let Some(bytes) =
                    win32_input_key_bytes(&pressed, Some(event.keystroke.modifiers))
            {
                session.write(bytes);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.search_has_focus(window, cx) || self.has_active_composition(window, cx) {
            return;
        }
        let conpty = self.is_windows_target();
        let Some(session) = &self.session else {
            return;
        };
        let mode = key_encoding_mode(session.mode(), conpty);
        if self.kitty_reported_keys.remove(&event.keystroke.key)
            && let Some(bytes) = kitty_key_release_bytes(&event.keystroke, mode)
        {
            session.write(bytes);
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    /// `gpui_windows` does not handle `WM_IME_ENDCOMPOSITION`, so cancelling
    /// pre-edit with Escape or deleting its last letter can leave `composition`
    /// populated after IMM32 has already exited composition. Check IMM32 before
    /// dropping a real key event.
    fn reconcile_composition_with_platform(
        &mut self,
        platform_composing: Option<bool>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.composition.is_none() {
            return false;
        }
        if platform_composing == Some(false) {
            self.composition = None;
            cx.notify();
            return false;
        }
        true
    }

    fn has_active_composition(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.composition.is_none() {
            return false;
        }
        #[cfg(windows)]
        let platform_composing = (!cfg!(test))
            .then(|| windows_ime_has_composition_string(window))
            .flatten();
        #[cfg(not(windows))]
        let platform_composing = {
            let _ = window;
            None
        };
        self.reconcile_composition_with_platform(platform_composing, cx)
    }

    fn search_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.search.as_ref().is_some_and(|search| {
            search.query.read(cx).focus().is_focused(window)
                || search.previous_focus.is_focused(window)
                || search.next_focus.is_focused(window)
                || search.close_focus.is_focused(window)
        })
    }

    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.is_none() {
            return;
        }
        let seed = self
            .selected_text()
            .filter(|text| !text.trim().is_empty() && !text.contains('\n'));
        let query = match &self.search {
            Some(search) => search.query.clone(),
            None => {
                let query = cx.new(|cx| TextInput::new(window, cx).placeholder(tr!("input.find")));
                let restored = std::mem::take(&mut self.last_search_query);
                if seed.is_none() && !restored.is_empty() {
                    query.update(cx, |query, cx| query.set_content(restored, cx));
                }
                let subscription =
                    cx.subscribe(&query, |this, _, event: &InputEvent, cx| match event {
                        InputEvent::Edited => this.refresh_search(cx),
                        InputEvent::Submit(_) => this.navigate_search(false, cx),
                        InputEvent::Focus | InputEvent::BackspaceOnEmpty => {}
                    });
                self.search = Some(TerminalSearch {
                    query: query.clone(),
                    text: String::new(),
                    regex: None,
                    match_cells: 0,
                    current: None,
                    revision: None,
                    pending: None,
                    generation: 0,
                    previous_focus: cx.focus_handle(),
                    next_focus: cx.focus_handle(),
                    close_focus: cx.focus_handle(),
                    _subscription: subscription,
                });
                query
            }
        };
        if let Some(seed) = seed {
            query.update(cx, |query, cx| query.set_content(seed, cx));
        }
        query.update(cx, |query, cx| query.select_all_text(cx));
        window.focus(&query.read(cx).focus(), cx);
        self.refresh_search(cx);
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(search) = self.search.take() else {
            return;
        };
        self.last_search_query = search.query.read(cx).content().to_owned();
        if let Some(session) = &self.session {
            session.snapshot_dirty.store(true, Ordering::Release);
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Rebuild the query and jump to the newest match at or above the bottom
    /// of the viewport, where the user is most likely looking.
    fn refresh_search(&mut self, cx: &mut Context<Self>) {
        let Some(search) = self.search.as_mut() else {
            return;
        };
        let text = search.query.read(cx).content();
        if text == search.text {
            return;
        }
        search.text = text.to_owned();
        search.pending = None;
        search.current = None;
        search.regex = None;
        search.revision = None;
        self.finish_search_update(cx);
        self.step_search(TerminalSearchAction::Query, cx);
    }

    /// Next is toward newer output (down), previous toward older (up), and
    /// both wrap around the scrollback.
    fn navigate_search(&mut self, backwards: bool, cx: &mut Context<Self>) {
        let action = if backwards {
            TerminalSearchAction::Previous
        } else {
            TerminalSearchAction::Next
        };
        self.step_search(action, cx);
    }

    fn refresh_search_for_grid(&mut self, cx: &mut Context<Self>) {
        if let (Some(session), Some(search)) = (&self.session, &self.search)
            && search.pending.is_none()
            && search.revision != Some(session.dirty.revision())
        {
            self.step_search(TerminalSearchAction::Refresh, cx);
        }
    }

    fn step_search(&mut self, action: TerminalSearchAction, cx: &mut Context<Self>) {
        let (Some(session), Some(search)) = (&self.session, self.search.as_mut()) else {
            return;
        };
        if search.text.is_empty() {
            return;
        }
        let term = session.term.clone();
        let dirty = session.dirty.clone();
        let text = search.text.clone();
        let current = search.current.clone();
        let searched_revision = search.revision;
        search.generation = search.generation.wrapping_add(1);
        let generation = search.generation;
        search.pending = Some(cx.spawn(async move |this, cx| {
            loop {
                let result = cx
                    .background_executor()
                    .spawn(search_terminal_grid(
                        term.clone(),
                        dirty.clone(),
                        text.clone(),
                        current.clone(),
                        searched_revision,
                        action,
                    ))
                    .await;
                let retry = this.update(cx, |this, cx| {
                    let (Some(session), Some(search)) = (&this.session, this.search.as_mut())
                    else {
                        return false;
                    };
                    if search.generation != generation || !Arc::ptr_eq(&session.term, &term) {
                        return false;
                    }
                    let Some(result) = result else { return true };
                    let mut grid = term.lock_unfair();
                    if session.dirty.revision() != result.revision {
                        return true;
                    }
                    if action != TerminalSearchAction::Refresh
                        && let Some(found) = &result.current
                    {
                        grid.scroll_to_point(*found.start());
                    }
                    drop(grid);
                    search.pending = None;
                    search.current = result.current;
                    search.regex = result.regex;
                    search.match_cells = result.match_cells;
                    search.revision = Some(result.revision);
                    this.finish_search_update(cx);
                    false
                });
                if retry.ok() != Some(true) {
                    break;
                }
                cx.background_executor()
                    .timer(TERMINAL_SEARCH_RETRY_DELAY)
                    .await;
            }
        }));
    }

    fn finish_search_update(&mut self, cx: &mut Context<Self>) {
        if let Some(search) = self.search.as_mut() {
            search.generation = search.generation.wrapping_add(1);
        }
        if let Some(session) = &self.session {
            session.snapshot_dirty.store(true, Ordering::Release);
        }
        cx.notify();
    }

    fn render_search_bar(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let search = self.search.as_ref()?;
        let theme = Theme::current(cx);
        let has_match = search.current.is_some();
        let no_results = !search.text.is_empty()
            && search.current.is_none()
            && self
                .session
                .as_ref()
                .is_some_and(|session| search.revision == Some(session.dirty.revision()));
        let bar_width = (self.panel_width - 24.0).clamp(220.0, 400.0);
        let input_width = (bar_width - 150.0).max(96.0);
        let nav_button = |id: &'static str,
                          path: &'static str,
                          focus: &FocusHandle,
                          tooltip: String,
                          backwards: bool,
                          cx: &mut Context<Self>| {
            icon_button(id, path, theme)
                .track_focus(focus)
                .tab_index(0)
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .opacity(if has_match { 1.0 } else { 0.45 })
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                .when(has_match, |button| {
                    button.on_activation(cx, move |this, _, cx| this.navigate_search(backwards, cx))
                })
        };
        let previous = nav_button(
            "terminal-find-previous",
            "icons/arrow-up.svg",
            &search.previous_focus,
            tr!("find.previous_match"),
            true,
            cx,
        );
        let next = nav_button(
            "terminal-find-next",
            "icons/arrow-down.svg",
            &search.next_focus,
            tr!("find.next_match"),
            false,
            cx,
        );
        let close = icon_button("terminal-find-close", "icons/x.svg", theme)
            .track_focus(&search.close_focus)
            .tab_index(0)
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .tooltip(|window, cx| Tooltip::new(tr!("find.close")).build(window, cx))
            .on_activation(cx, |this, window, cx| this.close_search(window, cx));
        Some(
            div()
                .id("terminal-search-bar")
                .key_context("FindBar")
                .absolute()
                .top(px(6.0))
                .right(px(12.0))
                .w(px(bar_width))
                .max_w_full()
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border_strong)
                .bg(theme.raised)
                .shadow_xs()
                .p(px(5.0))
                .flex()
                .items_center()
                .gap(px(5.0))
                .cursor_default()
                .font_family(".SystemUIFont")
                // Clicks inside the bar must not reach the grid, which would
                // start a selection and take focus from the query.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(
                    TextField::new("terminal-find-query", search.query.clone())
                        .w(px(input_width))
                        .flex_none(),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(sp(12.0))
                        .text_color(theme.danger)
                        .when(no_results, |label| label.child(tr!("find.no_results"))),
                )
                .child(previous)
                .child(next)
                .child(close)
                .into_any_element(),
        )
    }

    fn cell_width(&self) -> f32 {
        self.measured_cell_width.unwrap_or(TERMINAL_CELL_WIDTH)
    }

    fn estimated_grid_size(&self) -> (usize, usize) {
        let cell_width = self.cell_width();
        let toolbar_height = if self.bottom_panel_tabs {
            0.0
        } else {
            TERMINAL_TOOLBAR_HEIGHT
        };
        let body_height = (self.panel_height.unwrap_or(240.0) - toolbar_height).max(0.0);
        let columns = ((self.panel_width - TERMINAL_PADDING_X * 2.0) / cell_width)
            .floor()
            .max(TERMINAL_MIN_COLUMNS as f32) as usize;
        let rows = ((body_height - TERMINAL_PADDING_Y * 2.0) / TERMINAL_CELL_HEIGHT)
            .floor()
            .max(TERMINAL_MIN_ROWS as f32) as usize;
        (columns, rows)
    }

    fn grid_point_for_position(
        &self,
        position: Point<Pixels>,
        clamp_to_grid: bool,
    ) -> Option<(TerminalPoint, Side)> {
        let bounds = self.grid_bounds.get()?;
        let session = self.session.as_ref()?;
        let display_offset = session.term.lock_unfair().grid().display_offset();
        terminal_grid_point(
            bounds,
            position,
            self.cell_width(),
            session.grid_size.0,
            session.grid_size.1,
            display_offset,
            clamp_to_grid,
        )
    }

    fn viewport_cell_for_position(
        &self,
        position: Point<Pixels>,
        clamp_to_grid: bool,
    ) -> Option<(usize, usize)> {
        let bounds = self.grid_bounds.get()?;
        let session = self.session.as_ref()?;
        terminal_grid_point(
            bounds,
            position,
            self.cell_width(),
            session.grid_size.0,
            session.grid_size.1,
            0,
            clamp_to_grid,
        )
        .map(|(point, _)| (point.column.0, point.line.0.max(0) as usize))
    }

    fn clear_local_focus_mode(&self) {
        if self.launcher.is_local()
            && !self.win32_input
            && let Some(session) = &self.session
            && session.mode().contains(TermMode::FOCUS_IN_OUT)
        {
            let mut term = session.term.lock_unfair();
            let mut parser: alacritty_terminal::vte::ansi::Processor =
                alacritty_terminal::vte::ansi::Processor::new();
            parser.advance(&mut *term, b"\x1b[?1004l");
        }
    }

    fn clear_leaked_command_focus_mode(&mut self) {
        if let Some(baseline) = self.command_focus_baseline.take()
            && !baseline
        {
            self.clear_local_focus_mode();
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The overlay scrollbar's listeners already ran (bubble order is
        // reverse registration and it paints above the grid) but do not stop
        // propagation; a grab or track click must not also start a selection
        // underneath the bar.
        if self.scrollbar_state.engaged() {
            return;
        }
        self.mouse_motion_cell = None;
        window.focus(&self.focus_handle, cx);
        let Some((point, side)) = self.grid_point_for_position(event.position, false) else {
            return;
        };

        if event.button == MouseButton::Left
            && primary_modifier_pressed(&event.modifiers)
            && let Some(link) = self
                .session
                .as_mut()
                .and_then(|session| session.link_at(point))
            && let Some(target) = terminal_link_target(
                &link.value,
                self.working_directory.as_path(),
                self.launcher.is_local(),
            )
        {
            self.selection_phase = SelectionPhase::Idle;
            self.mouse_reported_cell = None;
            self.hovered_link = Some(link);
            match target {
                TerminalLinkTarget::Url(url) => cx.open_url(&url),
                TerminalLinkTarget::File { path, location } => cx.emit(TerminalOpenFile {
                    path,
                    location,
                    local_terminal: self.launcher.is_local(),
                }),
            }
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if let Some(button) = mouse_button_code(event.button)
            && let Some(cell) = self.viewport_cell_for_position(event.position, false)
            && let Some(session) = &self.session
            && let Some(bytes) =
                terminal_mouse_button_input(button, true, cell, &event.modifiers, session.mode())
        {
            self.selection_phase = SelectionPhase::Idle;
            self.mouse_reported_cell = Some(cell);
            session.write(bytes);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        if event.button != MouseButton::Left {
            return;
        }
        let Some(session) = &self.session else {
            return;
        };

        let mut term = session.term.lock_unfair();
        let next_phase = if event.modifiers.shift
            && let Some(selection) = term.selection.as_mut()
        {
            selection.update(point, side);
            SelectionPhase::Selecting
        } else {
            let (selection_type, phase) = match event.click_count {
                2 => (SelectionType::Semantic, SelectionPhase::Selecting),
                count if count >= 3 => (SelectionType::Lines, SelectionPhase::Selecting),
                _ => (
                    SelectionType::Simple,
                    SelectionPhase::Pending(event.position),
                ),
            };
            term.selection = Some(Selection::new(selection_type, point, side));
            phase
        };
        drop(term);

        self.selection_phase = next_phase;
        self.mouse_reported_cell = None;
        session.dirty.mark_redraw();
        cx.stop_propagation();
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button.is_none()
            && let Some(session) = &self.session
            && session.mode().contains(TermMode::MOUSE_MOTION)
        {
            if let Some(cell) = self.viewport_cell_for_position(event.position, true)
                && self.mouse_motion_cell != Some(cell)
                && let Some(bytes) =
                    terminal_mouse_move_input(None, cell, &event.modifiers, session.mode())
            {
                self.mouse_motion_cell = Some(cell);
                session.write(bytes);
                cx.stop_propagation();
                return;
            }
            // Shift remains the local-selection escape hatch; other motion in
            // a TUI tracking hover belongs to the program even inside one cell.
            if !event.modifiers.shift {
                cx.stop_propagation();
                return;
            }
        }

        if self.mouse_reported_cell.is_some() {
            if let Some(button) = event.pressed_button.and_then(mouse_button_code)
                && let Some(cell) = self.viewport_cell_for_position(event.position, true)
                && let Some(session) = &self.session
            {
                if self.mouse_reported_cell != Some(cell) {
                    self.mouse_reported_cell = Some(cell);
                    if let Some(bytes) = terminal_mouse_move_input(
                        Some(button),
                        cell,
                        &event.modifiers,
                        session.mode(),
                    ) {
                        session.write(bytes);
                    }
                }
                cx.stop_propagation();
            }
            return;
        }

        let hover_changed = if self.selection_phase != SelectionPhase::Idle {
            self.set_hovered_link(None)
        } else {
            self.refresh_hovered_link(primary_modifier_pressed(&event.modifiers), event.position)
        };
        if self.selection_phase == SelectionPhase::Idle
            || event.pressed_button != Some(MouseButton::Left)
        {
            if hover_changed {
                cx.notify();
            }
            return;
        }
        if let SelectionPhase::Pending(origin) = self.selection_phase {
            if !selection_drag_threshold_exceeded(origin, event.position) {
                if hover_changed {
                    cx.notify();
                }
                return;
            }
            self.selection_phase = SelectionPhase::Selecting;
        }
        if let Some(bounds) = self.grid_bounds.get()
            && let Some(session) = &self.session
        {
            let y = f32::from(event.position.y - bounds.origin.y);
            let max_y = session.grid_size.1 as f32 * TERMINAL_CELL_HEIGHT;
            if y < 0.0 {
                let lines = ((-y / TERMINAL_CELL_HEIGHT).ceil() as i32).clamp(1, 5);
                session.scroll(lines);
            } else if y > max_y {
                let lines = -(((y - max_y) / TERMINAL_CELL_HEIGHT).ceil() as i32).clamp(1, 5);
                session.scroll(lines);
            }
        }
        let Some((point, side)) = self.grid_point_for_position(event.position, true) else {
            return;
        };
        let Some(session) = &self.session else {
            return;
        };

        if let Some(selection) = session.term.lock_unfair().selection.as_mut() {
            selection.update(point, side);
            session.dirty.mark_redraw();
            cx.stop_propagation();
            cx.notify();
        } else if hover_changed {
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let finished_selection = if event.button == MouseButton::Left {
            std::mem::replace(&mut self.selection_phase, SelectionPhase::Idle)
                == SelectionPhase::Selecting
        } else {
            false
        };
        self.mouse_motion_cell = None;
        if let Some(last_cell) = self.mouse_reported_cell.take()
            && let Some(button) = mouse_button_code(event.button)
            && let Some(session) = &self.session
        {
            let cell = self
                .viewport_cell_for_position(event.position, true)
                .unwrap_or(last_cell);
            if let Some(bytes) =
                terminal_mouse_button_input(button, false, cell, &event.modifiers, session.mode())
            {
                session.write(bytes);
            }
        }
        if finished_selection && self.copy_on_select {
            self.copy_selection(cx);
        }
    }

    fn on_mouse_exit(&mut self, _: &MouseExitEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.mouse_motion_cell = None;
        if self.set_hovered_link(None) {
            cx.notify();
        }
    }

    fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refresh_hovered_link(
            primary_modifier_pressed(&event.modifiers),
            window.mouse_position(),
        ) {
            cx.notify();
        }
    }

    fn refresh_hovered_link(&mut self, command_pressed: bool, position: Point<Pixels>) -> bool {
        let link = if command_pressed {
            self.grid_point_for_position(position, false)
                .and_then(|(point, _)| self.session.as_mut()?.link_at(point))
        } else {
            None
        };
        self.set_hovered_link(link)
    }

    fn set_hovered_link(&mut self, link: Option<TerminalLink>) -> bool {
        if self.hovered_link == link {
            return false;
        }
        self.hovered_link = link;
        true
    }

    fn selected_text(&self) -> Option<String> {
        self.session
            .as_ref()?
            .term
            .lock_unfair()
            .selection_to_string()
            .filter(|text| !text.is_empty())
    }

    fn copy_selection(&self, cx: &mut App) {
        if let Some(text) = self.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn write_user_input(&self, bytes: Vec<u8>, cx: &mut Context<Self>) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        if self.reconnecting || self.exited {
            return false;
        }
        session.prepare_for_user_input();
        if !session.sender.input(bytes.into()) {
            cx.emit(TerminalNotice(tr!("terminal.input_not_sent")));
            return false;
        }
        true
    }

    pub(crate) fn insert_reference(&mut self, text: String, cx: &mut Context<Self>) {
        self.paste_text(text, PasteKind::Reference, cx);
    }

    fn retry_paste(&mut self, cx: &mut Context<Self>) {
        if let Some((text, kind)) = self.pending_paste.take() {
            self.paste_text(text, kind, cx);
        }
    }

    fn input_ready(&self) -> bool {
        !self.reconnecting && !self.exited && self.session.as_ref().is_some_and(|session| {
            !matches!(&session.sender, PtyInput::Remote(remote) if remote.input_client().is_none())
        })
    }

    fn paste(&mut self, text: String, cx: &mut Context<Self>) {
        self.paste_text(text, PasteKind::Clipboard, cx);
    }

    fn paste_text(&mut self, text: String, kind: PasteKind, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        if text.len() > MAX_TERMINAL_PASTE_BYTES {
            cx.emit(TerminalNotice(tr!("terminal.paste_too_large")));
            return;
        }
        let session = self
            .session
            .as_ref()
            .filter(|_| !self.exited && !self.reconnecting);
        // Pin all chunks to the same attachment whose paste mode we read.
        let target = session.and_then(|session| match &session.sender {
            PtyInput::Remote(remote) => remote
                .input_client()
                .map(|client| (session, Some((remote, client)))),
            _ => Some((session, None)),
        });
        let Some((session, remote)) = target else {
            self.pending_paste = Some((text, kind));
            cx.emit(TerminalNotice(tr!("terminal.paste_pending")));
            return;
        };
        let mode = session.mode();
        if matches!(kind, PasteKind::Reference)
            && text.chars().any(|ch| {
                ch.is_control() && !(ch == '\n' && mode.contains(TermMode::BRACKETED_PASTE))
            })
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            cx.emit(TerminalNotice(tr!("terminal.reference_copied")));
            return;
        }
        session.prepare_for_user_input();
        let payload = bracketed_paste(&text, mode);
        for chunk in utf8_byte_chunks(&payload, TERMINAL_PASTE_CHUNK_BYTES) {
            let sent = match &remote {
                Some((remote, client)) => remote.write_on(client, chunk.to_vec()),
                None => session.sender.input(chunk.to_vec().into()),
            };
            if !sent {
                self.pending_paste = Some((text, kind));
                cx.emit(TerminalNotice(tr!("terminal.paste_pending")));
                return;
            }
        }
        self.pause_cursor_blink(cx);
        cx.notify();
    }

    fn is_windows_target(&self) -> bool {
        is_windows_terminal_target(&self.launcher, &self.working_directory)
    }

    fn paste_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() || !self.input_ready() {
            cx.emit(TerminalNotice(tr!("terminal.input_not_sent")));
            return;
        }
        if self.launcher.is_local() {
            self.paste(
                join_shell_paths_for_target(&paths, self.is_windows_target()),
                cx,
            );
            return;
        }
        self.pause_cursor_blink(cx);
        let launcher = self.launcher.clone();
        cx.spawn(async move |this, cx| {
            let uploaded = cx
                .background_executor()
                .spawn(async move { upload_pasted_paths(launcher, paths) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !uploaded.paths.is_empty() {
                    let windows_target = this.is_windows_target();
                    this.paste(
                        join_shell_paths_for_target(&uploaded.paths, windows_target),
                        cx,
                    );
                }
                if uploaded.skipped > 0 {
                    cx.emit(TerminalNotice(tr!(
                        "terminal.paste_files_skipped",
                        count = uploaded.skipped
                    )));
                }
            });
        })
        .detach();
    }

    pub fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(clipboard) = cx.read_from_clipboard() else {
            return;
        };
        let Some(content) = extract_terminal_paste_content(&clipboard) else {
            return;
        };

        match content {
            TerminalPasteContent::Text(text) => {
                self.paste(text, cx);
            }
            TerminalPasteContent::Paths(paths) => {
                self.paste_paths(paths, cx);
            }
            TerminalPasteContent::Image { format, bytes } => {
                if !self.input_ready() {
                    cx.emit(TerminalNotice(tr!("terminal.input_not_sent")));
                    return;
                }
                self.pause_cursor_blink(cx);
                let launcher = self.launcher.clone();
                cx.spawn(async move |this, cx| {
                    let saved_path = cx
                        .background_executor()
                        .spawn(async move { save_pasted_image(launcher, format, bytes) })
                        .await;
                    let _ = this.update(cx, |this, cx| match saved_path {
                        Ok(path) => {
                            let windows_target = this.is_windows_target();
                            this.paste(shell_quote_path_for_target(&path, windows_target), cx);
                        }
                        Err(error) => cx.emit(TerminalNotice(tr!(
                            "terminal.paste_image_failed",
                            error = error.to_string()
                        ))),
                    });
                })
                .detach();
            }
        }
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let mut term = session.term.lock_unfair();
        let start = TerminalPoint::new(term.topmost_line(), Column(0));
        let end = TerminalPoint::new(term.bottommost_line(), term.last_column());
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        term.selection = Some(selection);
        drop(term);
        session.dirty.mark_redraw();
        cx.notify();
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        let delta = match event.delta {
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / TERMINAL_CELL_HEIGHT,
            ScrollDelta::Lines(delta) => delta.y,
        };
        self.scroll_accumulator += delta;
        let lines = self.scroll_accumulator.trunc() as i32;
        if lines != 0 {
            self.scroll_accumulator -= lines as f32;
            let cell = self.viewport_cell_for_position(event.position, true);
            match terminal_wheel_input(lines, cell, &event.modifiers, session.mode()) {
                Some(bytes) => session.write(bytes),
                None => session.scroll(lines),
            }
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn ensure_cursor_focus_tracking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cursor_focus_tracking_started {
            return;
        }
        self.cursor_focus_tracking_started = true;

        let focus_handle = self.focus_handle.clone();
        self._subscriptions.extend([
            cx.observe_window_activation(window, |terminal, window, cx| {
                terminal.update_cursor_blinking(window, cx);
            }),
            cx.on_focus(&focus_handle, window, |terminal, window, cx| {
                terminal.update_cursor_blinking(window, cx);
            }),
            cx.on_blur(&focus_handle, window, |terminal, window, cx| {
                terminal.composition = None;
                terminal.kitty_reported_keys.clear();
                terminal.update_cursor_blinking(window, cx);
                cx.notify();
            }),
        ]);
        self.update_cursor_blinking(window, cx);
    }

    fn update_cursor_blinking(&mut self, window: &Window, cx: &mut Context<Self>) {
        let focused = window.is_window_active() && self.focus_handle.is_focused(window);
        if focused != self.focused {
            self.focused = focused;
            if !focused {
                self.release_win32_keys();
            }
            if focused {
                cx.emit(TerminalFocused);
            }
            if focused && self.needs_attention {
                self.needs_attention = false;
                cx.notify();
            }
            if let Some(session) = &self.session
                && session.mode().contains(TermMode::FOCUS_IN_OUT)
            {
                session.write(if focused {
                    &b"\x1b[I"[..]
                } else {
                    &b"\x1b[O"[..]
                });
            }
        }
        self.cursor_blink.update(cx, |cursor, cx| {
            if focused {
                cursor.start(cx);
            } else {
                cursor.stop(cx);
            }
        });
    }

    fn pause_cursor_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_blink.update(cx, |cursor, cx| cursor.pause(cx));
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        // The shell owns committed text; the terminal has no editable document.
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self
                .composition
                .as_ref()
                .map_or(0..0, |ime| ime.selection.clone()),
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composition
            .as_ref()
            .map(|ime| 0..ime.text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.composition = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composition = None;
        self.pause_cursor_blink(cx);
        if !text.is_empty() {
            self.write_user_input(text.as_bytes().to_vec(), cx);
        }
        window.invalidate_character_coordinates();
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Pre-edit stays local until the IME commits it. Sending pinyin to
        // the PTY here would let the shell execute unconfirmed input.
        self.composition = (!text.is_empty()).then(|| {
            let len = text.encode_utf16().count();
            TerminalComposition {
                text: text.to_owned(),
                selection: selection
                    .map_or(len..len, |range| range.start.min(len)..range.end.min(len)),
            }
        });
        self.pause_cursor_blink(cx);
        window.invalidate_character_coordinates();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let grid = self.grid_bounds.get()?;
        let (row, column) = self.cursor_position?;
        let composition_columns = self.composition.as_ref().map_or(range.start, |ime| {
            utf16_prefix_columns(&ime.text, range.start)
        });
        Some(Bounds::new(
            grid.origin
                + gpui::point(
                    px((column + composition_columns) as f32 * self.cell_width()),
                    px(row as f32 * TERMINAL_CELL_HEIGHT),
                ),
            gpui::size(px(self.cell_width()), px(TERMINAL_CELL_HEIGHT)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        self.session.is_some() && !self.exited
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_cursor_focus_tracking(window, cx);
        let theme = Theme::current(cx);
        let selection_color = theme.selection;
        let viewport = window.viewport_size();
        let panel_width = self.panel_width;
        let toolbar_height = if self.bottom_panel_tabs {
            0.0
        } else {
            TERMINAL_TOOLBAR_HEIGHT
        };
        let reconnecting_height = if self.reconnecting {
            TERMINAL_RECONNECTING_HEIGHT
        } else {
            0.0
        };
        let body_height = match self.panel_height {
            Some(height) => (height - toolbar_height - reconnecting_height).max(0.0),
            None => {
                (f32::from(viewport.height) - 48.0 - toolbar_height - reconnecting_height).max(0.0)
            }
        };
        // The rows are laid out by `StyledText` at the font's own advance, so
        // the grid must be sized from that same measured advance or the text
        // wraps short of (or past) the panel edge.
        let cell_width = *self.measured_cell_width.get_or_insert_with(|| {
            let text_system = cx.text_system();
            let font_id = text_system.resolve_font(&terminal_font());
            text_system
                .advance(font_id, px(TERMINAL_FONT_SIZE), 'm')
                .map_or(TERMINAL_CELL_WIDTH, |advance| f32::from(advance.width))
        });
        let columns = ((panel_width - TERMINAL_PADDING_X * 2.0) / cell_width)
            .floor()
            .max(TERMINAL_MIN_COLUMNS as f32) as usize;
        let rows = ((body_height - TERMINAL_PADDING_Y * 2.0) / TERMINAL_CELL_HEIGHT)
            .floor()
            .max(TERMINAL_MIN_ROWS as f32) as usize;

        let terminal_focused = window.is_window_active() && self.focus_handle.is_focused(window);
        let cursor_style =
            terminal_cursor_style(terminal_focused, self.cursor_blink.read(cx).visible());
        if let Some(session) = self.session.as_mut() {
            session.resize(columns, rows, cell_width);
        }
        self.refresh_search_for_grid(cx);
        if self.selection_phase != SelectionPhase::Idle {
            self.set_hovered_link(None);
        }
        let hovered_link = self.hovered_link.as_ref().map(|link| &link.bounds);
        let snapshot = if self.error.is_some() {
            None
        } else {
            self.session.as_ref().map(|session| {
                session.snapshot(theme, selection_color, hovered_link, self.search.as_mut())
            })
        };
        if let Some(session) = &self.session
            && (session.snapshot_dirty.load(Ordering::Acquire)
                || session.grid_size != (columns, rows))
        {
            // The parser was busy. Reuse the last complete grid for this frame.
            window.request_animation_frame();
        }
        let scroll_metrics = snapshot
            .as_ref()
            .map_or((0, 0), |frame| (frame.history_size, frame.display_offset));
        self.cursor_position = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.cursor_position);
        let title = if self.title.trim().is_empty() {
            tr!("right_panel.terminal")
        } else {
            self.title.clone()
        };
        let directory = working_directory_label(&self.working_directory)
            .unwrap_or_else(|| tr!("workspace.workspace"));

        let mut screen = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .relative()
            .cursor_text()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_exit(cx.listener(Self::on_mouse_exit))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed));

        if self.hovered_link.is_some() {
            screen = screen.cursor_pointer();
        }

        if let Some(snapshot) = snapshot {
            let TerminalSnapshot {
                cursor_shape,
                cursor_position,
                ..
            } = &*snapshot;
            let paint_snapshot = snapshot.clone();
            screen = screen.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        paint_terminal_snapshot(
                            &paint_snapshot,
                            cursor_style,
                            bounds,
                            cell_width,
                            window,
                            cx,
                        );
                    },
                )
                .w_full()
                .h(px(rows as f32 * TERMINAL_CELL_HEIGHT))
                .flex_none(),
            );
            if cursor_style == TerminalCursorStyle::Solid
                && let Some((row, column)) = *cursor_position
            {
                match cursor_shape {
                    alacritty_terminal::vte::ansi::CursorShape::Beam => {
                        screen = screen.child(
                            div()
                                .absolute()
                                .left(px(column as f32 * cell_width))
                                .top(px(row as f32 * TERMINAL_CELL_HEIGHT))
                                .w(px(2.0))
                                .h(px(TERMINAL_CELL_HEIGHT))
                                .bg(theme.text),
                        );
                    }
                    alacritty_terminal::vte::ansi::CursorShape::Underline => {
                        screen = screen.child(
                            div()
                                .absolute()
                                .left(px(column as f32 * cell_width))
                                .top(px((row + 1) as f32 * TERMINAL_CELL_HEIGHT - 2.0))
                                .w(px(cell_width))
                                .h(px(2.0))
                                .bg(theme.text),
                        );
                    }
                    _ => {}
                }
            }
            if *cursor_shape != CursorShape::Hidden
                && (cursor_style == TerminalCursorStyle::Outline
                    || (cursor_style == TerminalCursorStyle::Solid
                        && *cursor_shape == CursorShape::HollowBlock))
                && let Some((row, column)) = *cursor_position
            {
                screen = screen.child(
                    div()
                        .absolute()
                        .left(px(column as f32 * cell_width))
                        .top(px(row as f32 * TERMINAL_CELL_HEIGHT))
                        .w(px(cell_width))
                        .h(px(TERMINAL_CELL_HEIGHT))
                        .border_1()
                        .border_color(theme.text),
                );
            }
            if terminal_focused
                && let Some(ime) = &self.composition
                && let Some((row, column)) = *cursor_position
            {
                screen = screen.child(
                    div()
                        .absolute()
                        .left(px(column as f32 * cell_width))
                        .top(px(row as f32 * TERMINAL_CELL_HEIGHT))
                        .h(px(TERMINAL_CELL_HEIGHT))
                        .bg(theme.terminal)
                        .text_size(px(TERMINAL_FONT_SIZE))
                        .line_height(px(TERMINAL_CELL_HEIGHT))
                        .whitespace_nowrap()
                        .child(StyledText::new(ime.text.clone()).with_runs(vec![TextRun {
                            len: ime.text.len(),
                            font: terminal_font(),
                            color: theme.text,
                            background_color: None,
                            underline: Some(UnderlineStyle {
                                thickness: px(1.0),
                                color: Some(theme.text),
                                wavy: false,
                            }),
                            strikethrough: None,
                        }])),
                );
            }
        } else if let Some(error) = &self.error {
            screen = screen.child(
                div()
                    .p(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(sp(12.5))
                            .line_height(sp(17.0))
                            .text_color(theme.danger)
                            .child(error.clone()),
                    )
                    .child(
                        div()
                            .text_size(sp(12.0))
                            .line_height(sp(16.0))
                            .text_color(theme.text_tertiary)
                            .child(tr!("terminal.restart_hint")),
                    ),
            );
        } else {
            screen = screen.child(
                div()
                    .p(px(12.0))
                    .text_size(sp(12.5))
                    .line_height(sp(17.0))
                    .text_color(theme.text_tertiary)
                    .child(tr!("terminal.starting")),
            );
        }

        let grid_bounds = self.grid_bounds.clone();
        let input_view = cx.entity();
        let input_focus = self.focus_handle.clone();
        screen = screen.child(
            canvas(
                move |bounds, _, _| grid_bounds.set(Some(bounds)),
                move |bounds, _, window, cx| {
                    window.handle_input(
                        &input_focus,
                        ElementInputHandler::new(bounds, input_view),
                        cx,
                    );
                },
            )
            .absolute()
            .inset_0(),
        );

        let context_terminal = cx.entity();
        let screen = context_menu(
            div().size_full().child(screen),
            "terminal-context-menu",
            &self.context_menu,
            move |cx| {
                let view = context_terminal.read(cx);
                let has_selection = view.selected_text().is_some();
                let has_session = view.session.is_some();
                let can_paste = has_session
                    && !view.exited
                    && cx
                        .read_from_clipboard()
                        .as_ref()
                        .is_some_and(clipboard_has_paste_content);
                let can_split = view.can_split;
                let bottom_panel_tabs = view.bottom_panel_tabs;
                let can_restart = view.exited || view.error.is_some();

                let copy_terminal = context_terminal.clone();
                let paste_terminal = context_terminal.clone();
                let select_all_terminal = context_terminal.clone();
                let mut items = vec![
                    MenuItem::new(tr!("menu.copy"), move |_, cx| {
                        let selected_text = { copy_terminal.read(cx).selected_text() };
                        if let Some(text) = selected_text {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    })
                    .disabled(!has_selection),
                    MenuItem::new(tr!("menu.paste"), move |_, cx| {
                        paste_terminal.update(cx, |terminal, cx| terminal.paste_from_clipboard(cx));
                    })
                    .disabled(!can_paste),
                    MenuItem::Separator,
                    MenuItem::new(tr!("menu.select_all"), move |_, cx| {
                        select_all_terminal.update(cx, |terminal, cx| terminal.select_all(cx));
                    })
                    .disabled(!has_session),
                ];
                if view.pending_paste.is_some() {
                    let retry_terminal = context_terminal.clone();
                    items.push(
                        MenuItem::new(tr!("terminal.retry_paste"), move |_, cx| {
                            retry_terminal.update(cx, |terminal, cx| terminal.retry_paste(cx));
                        })
                        .disabled(!view.input_ready()),
                    );
                }
                if bottom_panel_tabs || can_split {
                    let split_right_terminal = context_terminal.clone();
                    let split_down_terminal = context_terminal.clone();
                    let close_pane_terminal = context_terminal.clone();
                    items.extend([
                        MenuItem::Separator,
                        MenuItem::new(tr!("bottom_panel.split_right"), move |window, cx| {
                            let focus = split_right_terminal.read(cx).focus_handle(cx);
                            window.focus(&focus, cx);
                            cx.dispatch_action(&crate::SplitTerminalRight);
                        })
                        .icon("icons/split.svg"),
                        MenuItem::new(tr!("bottom_panel.split_down"), move |window, cx| {
                            let focus = split_down_terminal.read(cx).focus_handle(cx);
                            window.focus(&focus, cx);
                            cx.dispatch_action(&crate::SplitTerminalDown);
                        })
                        .icon("icons/panel-bottom.svg"),
                        MenuItem::new(tr!("bottom_panel.close_pane"), move |window, cx| {
                            let focus = close_pane_terminal.read(cx).focus_handle(cx);
                            window.focus(&focus, cx);
                            cx.dispatch_action(&crate::CloseTerminalPane);
                        })
                        .icon("icons/x.svg"),
                    ]);
                }
                let end_terminal = context_terminal.clone();
                items.push(MenuItem::Separator);
                if can_restart {
                    let restart_terminal = context_terminal.clone();
                    items.push(MenuItem::new(
                        tr!("terminal.restart_session"),
                        move |_, cx| {
                            restart_terminal.update(cx, |terminal, cx| terminal.restart(cx));
                        },
                    ));
                }
                items.push(
                    MenuItem::new(tr!("terminal.end_session"), move |_, cx| {
                        end_terminal.update(cx, |terminal, cx| terminal.terminate(cx));
                    })
                    .disabled(view.terminating || view.exited),
                );
                items
            },
        );

        let scrollbar = self.session.as_ref().map(|session| {
            scrollbar::vertical(
                &TerminalScrollbarTarget {
                    term: session.term.clone(),
                    dirty: session.dirty.clone(),
                    viewport_rows: session.grid_size.1,
                    history_size: scroll_metrics.0,
                    display_offset: scroll_metrics.1,
                },
                &self.scrollbar_state,
            )
        });

        let search_bar = self.render_search_bar(cx);
        let grid = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .px(px(TERMINAL_PADDING_X))
            .py(px(TERMINAL_PADDING_Y))
            .bg(theme.terminal)
            .overflow_hidden()
            .flex()
            .flex_col()
            .relative()
            .child(screen)
            .children(scrollbar)
            .children(search_bar);

        div()
            .id("alacritty-terminal")
            .key_context("Terminal")
            .track_focus(&self.focus_handle)
            .size_full()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(theme.terminal)
            .when(!self.bottom_panel_tabs, |element| {
                element.child(
                    div()
                        .h(px(TERMINAL_TOOLBAR_HEIGHT))
                        .flex_none()
                        .px(px(10.0))
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.surface)
                        .child(
                            div()
                                .id("terminal-toolbar-status")
                                .w(px(6.0))
                                .h(px(6.0))
                                .flex_none()
                                .rounded_full()
                                .bg(if self.exited {
                                    theme.danger
                                } else if self.needs_attention {
                                    theme.warning
                                } else {
                                    theme.accent
                                })
                                .when(self.needs_attention && !self.exited, |element| {
                                    element
                                        .border_2()
                                        .border_color(theme.warning.opacity(0.35))
                                        .w(px(10.0))
                                        .h(px(10.0))
                                })
                                .when(self.exited, |element| {
                                    element.tooltip(|window, cx| {
                                        crate::ui::tooltip::Tooltip::new(tr!(
                                            "terminal.process_exited"
                                        ))
                                        .build(window, cx)
                                    })
                                })
                                .when(self.needs_attention && !self.exited, |element| {
                                    element.tooltip(|window, cx| {
                                        crate::ui::tooltip::Tooltip::new(tr!(
                                            "terminal.needs_attention"
                                        ))
                                        .build(window, cx)
                                    })
                                }),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_size(sp(12.5))
                                .text_color(theme.text_secondary)
                                .child(SharedString::from(title.to_owned())),
                        )
                        .when_some(self.failed_exit_code(), |toolbar, code| {
                            // Icon and text, not color alone.
                            toolbar.child(
                                div()
                                    .id("terminal-toolbar-exit-code")
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(sp(12.0))
                                    .text_color(theme.danger)
                                    .child(icon("icons/alert.svg", 11.0, theme.danger))
                                    .child(tr!("terminal.exit_code", code = code))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(tr!("terminal.command_failed", code = code))
                                            .build(window, cx)
                                    }),
                            )
                        })
                        .child(
                            div()
                                .flex_none()
                                .text_size(sp(12.5))
                                .text_color(theme.text_tertiary)
                                .child(directory),
                        ),
                )
            })
            .when(self.reconnecting, |view| {
                view.child(
                    div()
                        .h(px(TERMINAL_RECONNECTING_HEIGHT))
                        .flex_none()
                        .flex()
                        .items_center()
                        .px(px(8.0))
                        .text_size(sp(12.0))
                        .text_color(theme.text_secondary)
                        .child(tr!("terminal.reconnecting_input_paused")),
                )
            })
            .child(grid)
            .drag_over::<WorkspaceFileDrag>(move |style, _, _, _| {
                style.bg(theme.accent.opacity(0.08))
            })
            .on_drop(cx.listener(|this, file: &WorkspaceFileDrag, window, cx| {
                // This path already lives on the host. Sending it through the OS
                // file-drop upload path would try to read it on the desktop.
                if let TerminalLauncher::Daemon(target) = &this.launcher
                    && target.client().same_connection(&file.daemon.client())
                {
                    window.focus(&this.focus_handle, cx);
                    this.insert_reference(
                        shell_quote_path_for_target(&file.path, this.is_windows_target()),
                        cx,
                    );
                } else {
                    cx.emit(TerminalNotice(tr!("files.reference_target_gone")));
                }
            }))
            .drag_over::<gpui::ExternalPaths>(move |style, _, _, _| {
                style.bg(theme.accent.opacity(0.08))
            })
            .on_drop(
                cx.listener(|this, paths: &gpui::ExternalPaths, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.paste_paths(paths.paths().to_vec(), cx);
                }),
            )
            .on_action(cx.listener(|this, _: &crate::input::Copy, _, cx| this.copy_selection(cx)))
            .on_action(
                cx.listener(|this, _: &crate::input::Paste, _, cx| this.paste_from_clipboard(cx)),
            )
            .on_action(cx.listener(|this, _: &crate::input::SelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &crate::FindInTerminal, window, cx| {
                this.open_search(window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::CloseFind, window, cx| {
                if this.search.is_some() {
                    this.close_search(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &crate::FindNext, _, cx| {
                if this.search.is_some() {
                    this.navigate_search(false, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &crate::FindPrevious, _, cx| {
                if this.search.is_some() {
                    this.navigate_search(true, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
    }
}

fn terminal_cursor_style(focused: bool, blink_visible: bool) -> TerminalCursorStyle {
    if !focused {
        TerminalCursorStyle::Outline
    } else if blink_visible {
        TerminalCursorStyle::Solid
    } else {
        TerminalCursorStyle::Hidden
    }
}

fn terminal_grid_point(
    bounds: Bounds<Pixels>,
    position: Point<Pixels>,
    cell_width: f32,
    columns: usize,
    rows: usize,
    display_offset: usize,
    clamp_to_grid: bool,
) -> Option<(TerminalPoint, Side)> {
    if columns == 0 || rows == 0 || (!clamp_to_grid && !bounds.contains(&position)) {
        return None;
    }

    let x = f32::from(position.x - bounds.origin.x);
    let y = f32::from(position.y - bounds.origin.y);
    let max_x = columns as f32 * cell_width;
    let max_y = rows as f32 * TERMINAL_CELL_HEIGHT;
    let x = x.clamp(0.0, max_x);
    let y = y.clamp(0.0, max_y);
    let column = ((x / cell_width).floor() as usize).min(columns - 1);
    let viewport_row = ((y / TERMINAL_CELL_HEIGHT).floor() as usize).min(rows - 1) as i32;
    let side = if x >= max_x || x % cell_width >= cell_width / 2.0 {
        Side::Right
    } else {
        Side::Left
    };
    let line = Line(viewport_row - display_offset.min(i32::MAX as usize) as i32);

    Some((TerminalPoint::new(line, Column(column)), side))
}

/// Apply the same delimiter heuristics as Alacritty's hint system.
fn post_process_terminal_link<T: EventListener>(
    term: &Term<T>,
    regex_match: &Match,
) -> Option<Match> {
    let mut iter = term.grid().iter_from(*regex_match.start());
    let mut character = iter.cell().c;
    let end = *regex_match.end();
    let mut open_parens = 0;
    let mut open_brackets = 0;

    loop {
        match character {
            '(' => open_parens += 1,
            '[' => open_brackets += 1,
            ')' if open_parens == 0 => {
                iter.prev();
                break;
            }
            ')' => open_parens -= 1,
            ']' if open_brackets == 0 => {
                iter.prev();
                break;
            }
            ']' => open_brackets -= 1,
            _ => {}
        }

        if iter.point() == end {
            break;
        }
        let Some(indexed) = iter.next() else {
            break;
        };
        character = indexed.cell.c;
    }

    let start = *regex_match.start();
    while iter.point() != start {
        if !matches!(
            character,
            '.' | ',' | ':' | ';' | '?' | '!' | '(' | '[' | '\''
        ) {
            break;
        }
        let Some(indexed) = iter.prev() else {
            break;
        };
        character = indexed.cell.c;
    }

    (start <= iter.point()).then(|| start..=iter.point())
}

fn plain_link_at<T: EventListener>(
    term: &Term<T>,
    regex: &mut RegexSearch,
    point: TerminalPoint,
) -> Option<(String, Match)> {
    let mut start = term.line_search_left(point);
    let mut end = term.line_search_right(point);
    start.line = start.line.max(point.line - MAX_TERMINAL_LINK_SEARCH_LINES);
    end.line = end.line.min(point.line + MAX_TERMINAL_LINK_SEARCH_LINES);

    let raw_match = RegexIter::new(start, end, Direction::Right, term, regex)
        .find(|bounds| bounds.contains(&point))?;
    let raw_end = *raw_match.end();
    let mut next_match = Some(raw_match);

    // Post-processing can split a greedy match at an unmatched closing
    // bracket. Continue inside the original range in case the clicked URL is
    // a later segment of that match.
    while let Some(regex_match) = next_match {
        let processed = post_process_terminal_link(term, &regex_match);
        if processed
            .as_ref()
            .is_some_and(|bounds| bounds.contains(&point))
        {
            let bounds = processed.unwrap();
            let value = term.bounds_to_string(*bounds.start(), *bounds.end());
            return Some((value, bounds));
        }

        let next_start = processed
            .as_ref()
            .map_or_else(|| *regex_match.start(), |bounds| *bounds.end())
            .add(term, Boundary::Grid, 1);
        if next_start > raw_end {
            return None;
        }
        next_match = term.regex_search_right(regex, next_start, raw_end);
    }

    None
}

fn hyperlink_at<T: EventListener>(term: &Term<T>, point: TerminalPoint) -> Option<(String, Match)> {
    let hyperlink = term.grid()[point].hyperlink()?;
    let grid = term.grid();

    let mut end = point;
    for cell in grid.iter_from(point) {
        if cell.hyperlink().as_ref() == Some(&hyperlink) {
            end = cell.point;
        } else {
            break;
        }
    }

    let mut start = point;
    let mut iter = grid.iter_from(point);
    while let Some(cell) = iter.prev() {
        if cell.hyperlink().as_ref() == Some(&hyperlink) {
            start = cell.point;
        } else {
            break;
        }
    }

    Some((hyperlink.uri().to_owned(), start..=end))
}

fn terminal_link_target(
    value: &str,
    working_directory: &Path,
    local_terminal: bool,
) -> Option<TerminalLinkTarget> {
    if let Some((path, location)) =
        terminal_file_path_with_location(value, working_directory, local_terminal)
    {
        return Some(TerminalLinkTarget::File { path, location });
    }

    if lexical_path::has_drive_prefix(value) || value.starts_with("\\\\") {
        return None;
    }

    let url = url::Url::parse(value).ok()?;
    if url.scheme() == "file" {
        return None;
    }
    Some(TerminalLinkTarget::Url(url.to_string()))
}

fn mouse_button_code(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        _ => None,
    }
}

fn utf16_prefix_columns(text: &str, utf16_offset: usize) -> usize {
    let mut units = 0;
    let mut columns = 0;
    for ch in text.chars() {
        if units >= utf16_offset {
            break;
        }
        units += ch.len_utf16();
        columns += if is_wide_terminal_char(ch) { 2 } else { 1 };
    }
    columns
}

fn is_wide_terminal_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    )
}

fn is_windows_target_path(path: &Path) -> bool {
    lexical_path::is_windows_absolute(&path.to_string_lossy())
}

fn is_windows_terminal_target(launcher: &TerminalLauncher, working_directory: &Path) -> bool {
    if launcher.is_local() {
        cfg!(windows)
    } else {
        is_windows_target_path(working_directory)
    }
}

#[cfg(windows)]
fn windows_ime_has_composition_string(window: &Window) -> Option<bool> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::Ime::{
        GCS_COMPSTR, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext,
    };

    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut _);
    if hwnd.0.is_null() {
        return None;
    }
    // SAFETY: `hwnd` belongs to the live GPUI window on the UI thread, and
    // any acquired `HIMC` is released before returning.
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_invalid() {
            return Some(false);
        }
        let byte_len = ImmGetCompositionStringW(himc, GCS_COMPSTR, None, 0);
        let _ = ImmReleaseContext(hwnd, himc);
        Some(byte_len > 0)
    }
}

fn is_windows_drive_colon(prefix: &str) -> bool {
    let trimmed = prefix.trim_start_matches('/');
    trimmed.len() == 1 && trimmed.as_bytes()[0].is_ascii_alphabetic()
}

fn working_directory_label(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim_end_matches(['/', '\\']);
    let tail = trimmed
        .rsplit(['/', '\\'])
        .find(|segment| !segment.is_empty())?;
    let is_drive_root =
        tail.len() == 2 && tail.as_bytes()[0].is_ascii_alphabetic() && tail.as_bytes()[1] == b':';
    (!is_drive_root).then(|| tail.to_owned())
}

fn terminal_file_path_with_location(
    value: &str,
    working_directory: &Path,
    local_terminal: bool,
) -> Option<(PathBuf, Option<(usize, Option<usize>)>)> {
    let location = crate::md::parser::parse_file_location(value).1;
    let windows_target = if local_terminal {
        cfg!(windows)
    } else {
        is_windows_target_path(working_directory)
    };
    let url_parsed = (!lexical_path::has_drive_prefix(value))
        .then(|| url::Url::parse(value).ok())
        .flatten();
    let mut path = match url_parsed {
        Some(url) if url.scheme() == "file" => {
            if !matches!(url.host_str(), None | Some("" | "localhost")) {
                return None;
            }
            if local_terminal {
                url.to_file_path().ok()?
            } else {
                remote_file_url_path(&url)?
            }
        }
        Some(_) => return None,
        None => {
            if let Some(relative) = value.strip_prefix("~/") {
                if local_terminal {
                    dirs::home_dir()?.join(relative)
                } else {
                    // The POSIX workspace route expands the daemon's home.
                    PathBuf::from(value)
                }
            } else if local_terminal {
                let path = Path::new(value);
                if path.is_absolute() || lexical_path::has_drive_prefix(value) {
                    path.to_path_buf()
                } else {
                    working_directory.join(path)
                }
            } else if windows_target {
                if lexical_path::has_drive_prefix(value) || value.starts_with("\\\\") {
                    PathBuf::from(value)
                } else {
                    let pathlike = value.starts_with("./")
                        || value.starts_with(".\\")
                        || value.starts_with("../")
                        || value.starts_with("..\\")
                        || value.contains('/')
                        || value.contains('\\');
                    if !pathlike {
                        return None;
                    }
                    PathBuf::from(format!(
                        "{}\\{}",
                        working_directory
                            .to_string_lossy()
                            .trim_end_matches(|character| character == '/' || character == '\\'),
                        value.replace('/', "\\")
                    ))
                }
            } else if lexical_path::has_drive_prefix(value) {
                return None;
            } else if value.starts_with('/') {
                PathBuf::from(value)
            } else {
                let pathlike =
                    value.starts_with("./") || value.starts_with("../") || value.contains('/');
                if !pathlike {
                    return None;
                }
                // Remote paths always use forward slashes: PathBuf::join
                // would insert the desktop's separator and break routing.
                PathBuf::from(format!(
                    "{}/{}",
                    working_directory
                        .to_string_lossy()
                        .trim_end_matches(|character| character == '/' || character == '\\'),
                    value
                ))
            }
        }
    };

    if local_terminal {
        loop {
            if path.exists() {
                return Some((path, location));
            }
            let value = path.to_string_lossy();
            let (prefix, suffix) = value.rsplit_once(':')?;
            if is_windows_drive_colon(prefix)
                || suffix.is_empty()
                || !suffix.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            path = PathBuf::from(prefix);
        }
    }

    loop {
        let value = path.to_string_lossy();
        let Some((prefix, suffix)) = value.rsplit_once(':') else {
            return Some((path, location));
        };
        if is_windows_drive_colon(prefix)
            || suffix.is_empty()
            || !suffix.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Some((path, location));
        }
        path = PathBuf::from(prefix);
    }
}

/// Full-screen TUIs that request mouse reporting or run on the alternate
/// screen have no local scrollback to move, so the wheel must reach the
/// program instead, matching Alacritty and Zed. `None` scrolls the local
/// history; Shift forces that as the conventional escape hatch. `cell` is the
/// pointer's (column, viewport row).
fn terminal_wheel_input(
    lines: i32,
    cell: Option<(usize, usize)>,
    modifiers: &Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if lines == 0 || modifiers.shift {
        return None;
    }
    let count = lines.unsigned_abs() as usize;
    if mode.intersects(TermMode::MOUSE_MODE) {
        // An unencodable position is dropped rather than scrolling history
        // the application cannot see.
        let report = cell
            .and_then(|(column, row)| {
                let button = if lines > 0 { 64 } else { 65 }
                    + if modifiers.alt { 8 } else { 0 }
                    + if modifiers.control { 16 } else { 0 };
                mouse_report(button, column, row, mode)
            })
            .unwrap_or_default();
        return Some(report.repeat(count));
    }
    if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
        let arrow: &[u8] = if lines > 0 { b"\x1bOA" } else { b"\x1bOB" };
        return Some(arrow.repeat(count));
    }
    None
}

/// Mouse click and release sequences for TUIs that enable mouse reporting.
/// Shift bypasses reporting so the user can still select text locally.
fn terminal_mouse_button_input(
    button: u8,
    pressed: bool,
    (column, row): (usize, usize),
    modifiers: &Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if modifiers.shift || !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    let mods = if modifiers.alt { 8 } else { 0 } + if modifiers.control { 16 } else { 0 };
    let code = if pressed || mode.contains(TermMode::SGR_MOUSE) {
        button + mods
    } else {
        3 + mods
    };
    mouse_report_with_state(code, pressed, column, row, mode)
}

/// Mouse drag sequences for TUIs that enable button-drag or any-motion
/// reporting (`1002` / `1003`).
fn terminal_mouse_move_input(
    button: Option<u8>,
    (column, row): (usize, usize),
    modifiers: &Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    let wanted = match button {
        // 1003 reports motion with no button; 1002 must not.
        None => TermMode::MOUSE_MOTION,
        Some(_) => TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION,
    };
    if modifiers.shift || !mode.intersects(wanted) {
        return None;
    }
    let button = button.unwrap_or(3);
    let mods = if modifiers.alt { 8 } else { 0 } + if modifiers.control { 16 } else { 0 };
    mouse_report_with_state(button + 32 + mods, true, column, row, mode)
}

fn mouse_report(button: u8, column: usize, row: usize, mode: TermMode) -> Option<Vec<u8>> {
    mouse_report_with_state(button, true, column, row, mode)
}

fn mouse_report_with_state(
    button: u8,
    pressed: bool,
    column: usize,
    row: usize,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if mode.contains(TermMode::SGR_MOUSE) {
        let suffix = if pressed { 'M' } else { 'm' };
        return Some(format!("\x1b[<{button};{};{}{suffix}", column + 1, row + 1).into_bytes());
    }

    let utf8 = mode.contains(TermMode::UTF8_MOUSE);
    let max_position = if utf8 { 2015 } else { 223 };
    if column >= max_position || row >= max_position {
        return None;
    }
    let mut report = vec![0x1b, b'[', b'M', 32 + button];
    for position in [column, row] {
        let encoded = 32 + 1 + position as u32;
        if utf8 && encoded >= 0x80 {
            report.push((0xC0 + encoded / 64) as u8);
            report.push((0x80 + (encoded & 63)) as u8);
        } else {
            report.push(encoded as u8);
        }
    }
    Some(report)
}

fn bracketed_paste(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        // Normalize CRLF and strip ESC, C1 CSI, and bracketed-paste closing
        // markers so clipboard content cannot leave trailing CR or break out of
        // the paste envelope to execute shell commands.
        let sanitized = text
            .replace("\r\n", "\n")
            .replace("\x1b[201~", "")
            .replace(['\x1b', '\u{009b}'], "");
        format!("\x1b[200~{sanitized}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

fn utf8_byte_chunks(mut bytes: &[u8], max_chunk: usize) -> Vec<&[u8]> {
    let chunk_limit = max_chunk.max(4);
    let mut chunks = Vec::new();
    while bytes.len() > chunk_limit {
        let mut split = chunk_limit;
        while split > 0 && (bytes[split] & 0b1100_0000) == 0b1000_0000 {
            split -= 1;
        }
        if split == 0 {
            split = chunk_limit;
        }
        chunks.push(&bytes[..split]);
        bytes = &bytes[split..];
    }
    if !bytes.is_empty() {
        chunks.push(bytes);
    }
    chunks
}

fn terminal_uses_text_input(event: &KeyDownEvent) -> bool {
    let modifiers = event.keystroke.modifiers;
    event.prefer_character_input
        || (event
            .keystroke
            .key_char
            .as_ref()
            .is_some_and(|text| !text.is_empty() && !text.chars().any(char::is_control))
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.platform)
}

/// A split, close, or resize chord for a terminal pane tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneChord {
    SplitRight,
    SplitDown,
    ClosePane,
    ResizeLeft,
    ResizeRight,
    ResizeUp,
    ResizeDown,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
}

/// The pane chord a keydown carries, whatever spelling the platform reports.
///
/// Windows folds a shifted punctuation key into the character it produces and
/// clears the shift flag before the event reaches us: shift+= arrives as `+`
/// and shift+- as `_`, both without a shift modifier. Only that platform may
/// treat the unshifted `+`/`_` as the chord; on other layouts they are plain
/// shell input. Everywhere, the unshifted `=` and `-` stay with the shell.
fn terminal_pane_chord(keystroke: &Keystroke) -> Option<PaneChord> {
    let modifiers = keystroke.modifiers;
    if modifiers.function {
        return None;
    }
    let key = keystroke.key.as_str();
    let key_char = keystroke.key_char.as_deref().unwrap_or("");

    if (modifiers.secondary() || modifiers.control) && modifiers.shift {
        if key.eq_ignore_ascii_case("d") {
            return Some(if modifiers.alt {
                PaneChord::SplitDown
            } else {
                PaneChord::SplitRight
            });
        }
        if key.eq_ignore_ascii_case("w") && !modifiers.alt {
            return Some(PaneChord::ClosePane);
        }
    }

    if !modifiers.alt {
        return None;
    }

    if modifiers.secondary() && !modifiers.shift {
        return match key {
            "left" => Some(PaneChord::FocusLeft),
            "right" => Some(PaneChord::FocusRight),
            "up" => Some(PaneChord::FocusUp),
            "down" => Some(PaneChord::FocusDown),
            _ => None,
        };
    }

    let shifted = modifiers.shift;
    // Only Windows folds a shifted punctuation key into an unshifted "+"/"_"
    // keystroke; on other layouts those keys are legitimate shell input
    // (e.g. alt+plus is a plain meta key on layouts where + is unshifted).
    let folded = cfg!(windows);
    let split_right = folded && matches!(key, "+" | "plus" | "add")
        || (shifted && (matches!(key, "=" | "equal") || key_char == "+"));
    let split_down = folded && matches!(key, "_" | "underscore")
        || (shifted && (matches!(key, "-" | "minus" | "subtract") || key_char == "_"));
    if split_right {
        return Some(PaneChord::SplitRight);
    }
    if split_down {
        return Some(PaneChord::SplitDown);
    }
    if shifted {
        return match key {
            "left" => Some(PaneChord::ResizeLeft),
            "right" => Some(PaneChord::ResizeRight),
            "up" => Some(PaneChord::ResizeUp),
            "down" => Some(PaneChord::ResizeDown),
            _ => None,
        };
    }
    None
}

/// The keymap sources every pane chord is bound to, kept next to
/// `terminal_pane_chord` — the chord a keydown dispatches must stay in
/// step with the binding that claims the same keystroke.
const PANE_CHORD_SOURCES: &[(&str, PaneChord)] = &[
    ("secondary-shift-d", PaneChord::SplitRight),
    ("secondary-alt-shift-d", PaneChord::SplitDown),
    ("secondary-shift-w", PaneChord::ClosePane),
    ("ctrl-shift-w", PaneChord::ClosePane),
    ("alt-shift-=", PaneChord::SplitRight),
    ("alt-shift--", PaneChord::SplitDown),
    ("alt-shift-left", PaneChord::ResizeLeft),
    ("alt-shift-right", PaneChord::ResizeRight),
    ("alt-shift-up", PaneChord::ResizeUp),
    ("alt-shift-down", PaneChord::ResizeDown),
    ("secondary-alt-left", PaneChord::FocusLeft),
    ("secondary-alt-right", PaneChord::FocusRight),
    ("secondary-alt-up", PaneChord::FocusUp),
    ("secondary-alt-down", PaneChord::FocusDown),
];

pub(crate) const TERMINAL_PANE_CONTEXT: &str = "TerminalPane";
pub(crate) const BOTTOM_PANEL_TERMINAL_CONTEXT: &str = "BottomPanelTerminal";

/// The keymap bindings for the pane chords, on the terminal pane key
/// context so terminals outside a splittable pane never match them.
pub(crate) fn pane_chord_bindings() -> Vec<KeyBinding> {
    let mut bindings = PANE_CHORD_SOURCES
        .iter()
        .map(|(source, chord)| pane_chord_binding(source, *chord))
        .collect::<Vec<_>>();
    if cfg!(windows) {
        // Windows folds shift into the produced character and clears the
        // modifier, so shift+= arrives as "+" and shift+- as "_"; elsewhere
        // the shift stays on the keystroke and alt-shift-= covers the chord.
        bindings.push(pane_chord_binding("alt-+", PaneChord::SplitRight));
        bindings.push(pane_chord_binding("alt-_", PaneChord::SplitDown));
    }
    bindings
}

fn pane_chord_binding(source: &str, chord: PaneChord) -> KeyBinding {
    let context = Some(TERMINAL_PANE_CONTEXT);
    match chord {
        PaneChord::SplitRight => KeyBinding::new(source, crate::SplitTerminalRight, context),
        PaneChord::SplitDown => KeyBinding::new(source, crate::SplitTerminalDown, context),
        PaneChord::ClosePane => KeyBinding::new(source, crate::CloseTerminalPane, context),
        PaneChord::ResizeLeft => KeyBinding::new(source, crate::ResizeTerminalPaneLeft, context),
        PaneChord::ResizeRight => KeyBinding::new(source, crate::ResizeTerminalPaneRight, context),
        PaneChord::ResizeUp => KeyBinding::new(source, crate::ResizeTerminalPaneUp, context),
        PaneChord::ResizeDown => KeyBinding::new(source, crate::ResizeTerminalPaneDown, context),
        PaneChord::FocusLeft => KeyBinding::new(source, crate::FocusTerminalPaneLeft, context),
        PaneChord::FocusRight => KeyBinding::new(source, crate::FocusTerminalPaneRight, context),
        PaneChord::FocusUp => KeyBinding::new(source, crate::FocusTerminalPaneUp, context),
        PaneChord::FocusDown => KeyBinding::new(source, crate::FocusTerminalPaneDown, context),
    }
}

/// Key bindings outrank key-down listeners, so an app shortcut on a key the
/// shell also uses (Escape for vim, Ctrl-L, Ctrl-W, Ctrl-[ ...) would never
/// reach the terminal. Unbind every such shortcut inside the `Terminal`
/// context, except the actions in `keep`, so the terminal's own key handler
/// sees them. Call it once, after all other bindings are registered.
pub fn shield_shell_keystrokes(cx: &mut App, keep: &[&dyn Action]) {
    let shields = shell_keystroke_shields(cx.key_bindings().borrow().bindings(), keep);
    cx.bind_keys(shields);
}

fn shell_keystroke_shields<'a>(
    bindings: impl IntoIterator<Item = &'a KeyBinding>,
    keep: &[&dyn Action],
) -> Vec<KeyBinding> {
    // Bindings scoped to the terminal itself (or deeper) were written for it;
    // only the ones that already apply above it can shadow the shell.
    let ancestors = [KeyContext::parse("Waku").expect("valid key context")];
    let mut seen = HashSet::new();
    bindings
        .into_iter()
        .filter_map(|binding| {
            let [keystroke] = binding.keystrokes() else {
                return None;
            };
            let keystroke = keystroke.inner();
            let shadows_shell = binding
                .predicate()
                .is_none_or(|predicate| predicate.eval(&ancestors))
                && !is_no_action(binding.action())
                && !keep
                    .iter()
                    .any(|action| action.partial_eq(binding.action()))
                && terminal_claims_keystroke(keystroke);
            let source = keystroke.unparse();
            (shadows_shell && seen.insert(source.clone()))
                .then(|| KeyBinding::new(&source, NoAction, Some("Terminal")))
        })
        .collect()
}

/// Whether the focused terminal would act on `keystroke` itself: its
/// clipboard chords, or any key it encodes for the shell.
fn terminal_claims_keystroke(keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    if terminal_clipboard_modifier_pressed(&modifiers)
        && ["a", "c", "v"]
            .iter()
            .any(|key| keystroke.key.eq_ignore_ascii_case(key))
    {
        return true;
    }
    // Ctrl+Shift+key reaches the shell as plain Ctrl+key, so off macOS those
    // chords stay app shortcuts, as in Windows Terminal and VS Code.
    if !cfg!(target_os = "macos") && modifiers.control && modifiers.shift {
        return false;
    }
    terminal_key_bytes(keystroke, TermMode::empty()).is_some()
}

/// The terminal mode that decides how keys are encoded for the PTY.
///
/// A Windows host runs its shell behind ConPTY, which passes a program's
/// kitty keyboard push (`CSI > flags u`) through to the terminal but parses
/// the terminal's input itself into console key events. ConPTY does not
/// understand `CSI code u`, so a kitty-encoded key such as Escape (`CSI 27 u`)
/// never reaches the program (Kiro CLI pushes the protocol, and Escape could
/// not leave its `/usage` view). Keys sent to ConPTY therefore always use the
/// legacy encoding, which ConPTY translates faithfully.
fn key_encoding_mode(mode: TermMode, conpty: bool) -> TermMode {
    if conpty {
        mode - TermMode::KITTY_KEYBOARD_PROTOCOL
    } else {
        mode
    }
}

/// US-layout set-1 scan codes for the letter and digit rows, indexed from
/// `a` and `0`. Console programs mostly read the virtual key; the scan code
/// is filled in for the few that check it.
const WIN32_LETTER_SCAN_CODES: [u16; 26] = [
    0x1e, 0x30, 0x2e, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19,
    0x10, 0x13, 0x1f, 0x14, 0x16, 0x2f, 0x11, 0x2d, 0x15, 0x2c,
];
const WIN32_DIGIT_SCAN_CODES: [u16; 10] =
    [0x0b, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a];

/// ConPTY's win32-input-mode encoding of a key press,
/// `CSI Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`, which ConPTY turns back into the
/// exact console key event. Legacy VT bytes lose modifiers ConPTY cannot
/// recover: Shift+Enter and Ctrl+Enter both arrive as plain Enter.
///
/// Only keys with a layout-independent virtual key are encoded. Anything else
/// (punctuation, dead keys, non-US letters) returns `None` and keeps the
/// legacy path, which ConPTY also understands.
fn win32_input_key_bytes(
    keystroke: &Keystroke,
    released_with: Option<Modifiers>,
) -> Option<Vec<u8>> {
    const SHIFT: u32 = 0x0010;
    const LEFT_CTRL: u32 = 0x0008;
    const LEFT_ALT: u32 = 0x0002;
    const ENHANCED_KEY: u32 = 0x0100;

    let modifiers = keystroke.modifiers;
    if modifiers.platform || modifiers.function {
        return None;
    }
    let key = keystroke.key.as_str();
    let (virtual_key, scan_code, enhanced, character): (u16, u16, bool, u32) = match key {
        "escape" => (0x1b, 0x01, false, 0x1b),
        "enter" | "return" => (
            0x0d,
            0x1c,
            false,
            if modifiers.control { 0x0a } else { 0x0d },
        ),
        "tab" => (0x09, 0x0f, false, 0x09),
        "backspace" => (
            0x08,
            0x0e,
            false,
            if modifiers.control { 0x7f } else { 0x08 },
        ),
        "space" => (0x20, 0x39, false, if modifiers.control { 0 } else { 0x20 }),
        "up" => (0x26, 0x48, true, 0),
        "down" => (0x28, 0x50, true, 0),
        "left" => (0x25, 0x4b, true, 0),
        "right" => (0x27, 0x4d, true, 0),
        "home" => (0x24, 0x47, true, 0),
        "end" => (0x23, 0x4f, true, 0),
        "pageup" => (0x21, 0x49, true, 0),
        "pagedown" => (0x22, 0x51, true, 0),
        "insert" => (0x2d, 0x52, true, 0),
        "delete" | "forwarddelete" => (0x2e, 0x53, true, 0),
        _ => {
            if let Some(number) = key.strip_prefix('f').and_then(|n| n.parse::<u16>().ok())
                && (1..=12).contains(&number)
            {
                let scan_code = match number {
                    11 => 0x57,
                    12 => 0x58,
                    _ => 0x3a + number,
                };
                (0x6f + number, scan_code, false, 0)
            } else {
                let mut chars = key.chars();
                let (Some(base), None) = (chars.next(), chars.next()) else {
                    return None;
                };
                let base = base.to_ascii_lowercase();
                let typed = keystroke.key_char.as_deref().and_then(|text| {
                    let mut chars = text.chars();
                    match (chars.next(), chars.next()) {
                        (Some(ch), None) => Some(u32::from(ch)),
                        _ => None,
                    }
                });
                if base.is_ascii_lowercase() {
                    let index = (base as u8 - b'a') as usize;
                    let character = if modifiers.control {
                        // Ctrl+letter types its C0 control code.
                        u32::from(base as u8 - b'a' + 1)
                    } else if let Some(typed) = typed {
                        typed
                    } else if modifiers.shift {
                        u32::from(base.to_ascii_uppercase())
                    } else {
                        u32::from(base)
                    };
                    (
                        u16::from(base.to_ascii_uppercase() as u8),
                        WIN32_LETTER_SCAN_CODES[index],
                        false,
                        character,
                    )
                } else if base.is_ascii_digit() {
                    let index = (base as u8 - b'0') as usize;
                    let character = if modifiers.control {
                        0
                    } else {
                        typed.unwrap_or(u32::from(base))
                    };
                    (
                        u16::from(base as u8),
                        WIN32_DIGIT_SCAN_CODES[index],
                        false,
                        character,
                    )
                } else {
                    return None;
                }
            }
        }
    };
    let modifiers = released_with.unwrap_or(modifiers);
    let control_state = u32::from(modifiers.shift) * SHIFT
        + u32::from(modifiers.control) * LEFT_CTRL
        + u32::from(modifiers.alt) * LEFT_ALT
        + u32::from(enhanced) * ENHANCED_KEY;
    let key_down = u8::from(released_with.is_none());
    Some(
        format!("\x1b[{virtual_key};{scan_code};{character};{key_down};{control_state};1_")
            .into_bytes(),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KittyKeyEvent {
    Press,
    Repeat,
    Release,
}

/// The kitty keyboard protocol's `CSI code ; modifiers u` form for keys whose
/// legacy bytes are ambiguous, once a program has pushed the protocol;
/// `None` leaves the key to the legacy encoding, which the protocol keeps for
/// cursor and function keys and plain Enter/Tab/Backspace.
fn kitty_key_bytes(keystroke: &Keystroke, repeat: bool, mode: TermMode) -> Option<Vec<u8>> {
    let event = if repeat {
        KittyKeyEvent::Repeat
    } else {
        KittyKeyEvent::Press
    };
    kitty_key_event_bytes(keystroke, event, mode)
}

fn kitty_key_release_bytes(keystroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    // Without event reporting there is no release event in the protocol;
    // encoding one here would replay the press bytes a second time.
    if !mode.contains(TermMode::REPORT_EVENT_TYPES) {
        return None;
    }
    kitty_key_event_bytes(keystroke, KittyKeyEvent::Release, mode)
}

fn kitty_key_event_bytes(
    keystroke: &Keystroke,
    event: KittyKeyEvent,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL) {
        return None;
    }
    let modifiers = keystroke.modifiers;
    if modifiers.platform || modifiers.function {
        return None;
    }
    let all_as_escapes = mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
    let modifier_value = 1
        + u32::from(modifiers.shift)
        + u32::from(modifiers.alt) * 2
        + u32::from(modifiers.control) * 4;
    let key = keystroke.key.as_str();
    let code = match key {
        "escape" => 27,
        "enter" | "return" | "tab" | "backspace" if modifier_value == 1 && !all_as_escapes => {
            return None;
        }
        "enter" | "return" => 13,
        "tab" => 9,
        "backspace" => 127,
        _ => {
            let character = if key == "space" {
                ' '
            } else {
                let mut chars = key.chars();
                let (Some(character), None) = (chars.next(), chars.next()) else {
                    return None;
                };
                character
            };
            // Shift alone still types text unless the program asked for every
            // key or the key is a chord; event reporting alone does not turn
            // text keys into escape sequences.
            let report_text_key = all_as_escapes || modifiers.control || modifiers.alt;
            if !report_text_key {
                return None;
            }
            u32::from(character.to_ascii_lowercase())
        }
    };
    let shifted = (mode.contains(TermMode::REPORT_ALTERNATE_KEYS) && modifiers.shift)
        .then_some(keystroke.key_char.as_deref())
        .flatten()
        .and_then(|text| {
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(character), None) if u32::from(character) != code => Some(character),
                _ => None,
            }
        });
    let event_type = match event {
        KittyKeyEvent::Press => None,
        KittyKeyEvent::Repeat if mode.contains(TermMode::REPORT_EVENT_TYPES) => Some(":2"),
        KittyKeyEvent::Release if mode.contains(TermMode::REPORT_EVENT_TYPES) => Some(":3"),
        _ => None,
    };

    let mut sequence = format!("\x1b[{code}");
    if let Some(shifted) = shifted {
        sequence.push_str(&format!(":{}", u32::from(shifted)));
    }
    if modifier_value != 1 || event_type.is_some() {
        sequence.push_str(&format!(
            ";{modifier_value}{}",
            event_type.unwrap_or_default()
        ));
    }
    sequence.push('u');
    Some(sequence.into_bytes())
}

fn terminal_key_bytes(keystroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let modifiers = keystroke.modifiers;
    let key = keystroke.key.as_str();

    if modifiers.platform {
        #[cfg(target_os = "macos")]
        return match key {
            "left" => Some(vec![0x01]),
            "right" => Some(vec![0x05]),
            "backspace" => Some(vec![0x15]),
            _ => None,
        };

        #[cfg(not(target_os = "macos"))]
        return None;
    }

    let modifier = 1
        + u8::from(modifiers.shift)
        + u8::from(modifiers.alt) * 2
        + u8::from(modifiers.control) * 4;
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    // Alone, each of Shift, Alt, and Ctrl gives Enter and Backspace the
    // distinct byte xterm and Alacritty send, so readline and TUIs can tell
    // them apart (Shift-Enter newline, Alt/Ctrl-Backspace word delete).
    let only = (modifiers.shift, modifiers.alt, modifiers.control);
    let special = match key {
        "enter" | "return" => Some(
            match only {
                (true, false, false) => "\n",
                (false, true, false) => "\x1b\r",
                _ => "\r",
            }
            .to_owned(),
        ),
        "tab" if modifiers.shift => Some("\x1b[Z".to_owned()),
        "tab" => Some("\t".to_owned()),
        "backspace" => Some(
            match only {
                (false, true, false) => "\x1b\x7f",
                (false, false, true) => "\x08",
                _ => "\x7f",
            }
            .to_owned(),
        ),
        "escape" => Some(
            match only {
                (false, true, false) => "\x1b\x1b",
                _ => "\x1b",
            }
            .to_owned(),
        ),
        "up" => Some(cursor_sequence('A', modifier, app_cursor)),
        "down" => Some(cursor_sequence('B', modifier, app_cursor)),
        "right" => Some(cursor_sequence('C', modifier, app_cursor)),
        "left" => Some(cursor_sequence('D', modifier, app_cursor)),
        "home" => Some(cursor_sequence('H', modifier, app_cursor)),
        "end" => Some(cursor_sequence('F', modifier, app_cursor)),
        "insert" => Some(tilde_sequence(2, modifier)),
        "delete" | "forwarddelete" => Some(tilde_sequence(3, modifier)),
        "pageup" => Some(tilde_sequence(5, modifier)),
        "pagedown" => Some(tilde_sequence(6, modifier)),
        "f1" => Some(function_sequence('P', modifier)),
        "f2" => Some(function_sequence('Q', modifier)),
        "f3" => Some(function_sequence('R', modifier)),
        "f4" => Some(function_sequence('S', modifier)),
        "f5" => Some(tilde_sequence(15, modifier)),
        "f6" => Some(tilde_sequence(17, modifier)),
        "f7" => Some(tilde_sequence(18, modifier)),
        "f8" => Some(tilde_sequence(19, modifier)),
        "f9" => Some(tilde_sequence(20, modifier)),
        "f10" => Some(tilde_sequence(21, modifier)),
        "f11" => Some(tilde_sequence(23, modifier)),
        "f12" => Some(tilde_sequence(24, modifier)),
        "f13" => Some(tilde_sequence(25, modifier)),
        "f14" => Some(tilde_sequence(26, modifier)),
        "f15" => Some(tilde_sequence(28, modifier)),
        "f16" => Some(tilde_sequence(29, modifier)),
        "f17" => Some(tilde_sequence(31, modifier)),
        "f18" => Some(tilde_sequence(32, modifier)),
        "f19" => Some(tilde_sequence(33, modifier)),
        "f20" => Some(tilde_sequence(34, modifier)),
        _ => None,
    };
    if let Some(special) = special {
        return Some(special.into_bytes());
    }

    // Parsed keystrokes (key bindings) carry no key_char; spell out space so
    // Ctrl-Space still encodes as NUL.
    let text = keystroke
        .key_char
        .as_deref()
        .or_else(|| (key == "space").then_some(" "))
        .or_else(|| (key.chars().count() == 1).then_some(key))?;
    let mut bytes = if modifiers.control {
        control_bytes(text)?
    } else {
        text.as_bytes().to_vec()
    };
    if modifiers.alt {
        bytes.insert(0, 0x1b);
    }
    Some(bytes)
}

fn control_bytes(text: &str) -> Option<Vec<u8>> {
    let character = text.chars().next()?.to_ascii_lowercase();
    let byte = match character {
        ' ' | '@' => 0,
        'a'..='z' => character as u8 - b'a' + 1,
        '[' => 27,
        '\\' => 28,
        ']' => 29,
        '^' => 30,
        '_' => 31,
        '?' => 127,
        _ => return None,
    };
    Some(vec![byte])
}

fn cursor_sequence(final_byte: char, modifier: u8, app_cursor: bool) -> String {
    if modifier == 1 {
        format!("\x1b{}{}", if app_cursor { 'O' } else { '[' }, final_byte)
    } else {
        format!("\x1b[1;{modifier}{final_byte}")
    }
}

fn function_sequence(final_byte: char, modifier: u8) -> String {
    if modifier == 1 {
        format!("\x1bO{final_byte}")
    } else {
        format!("\x1b[1;{modifier}{final_byte}")
    }
}

fn tilde_sequence(number: u8, modifier: u8) -> String {
    if modifier == 1 {
        format!("\x1b[{number}~")
    } else {
        format!("\x1b[{number};{modifier}~")
    }
}

fn resolve_color(
    color: Color,
    colors: &alacritty_terminal::term::color::Colors,
    theme: Theme,
    foreground: bool,
) -> Hsla {
    let rgb = match color {
        Color::Spec(color) => Some(color),
        Color::Indexed(index) => {
            colors[index as usize].or_else(|| Some(terminal_rgb(index as usize, theme.is_dark)))
        }
        Color::Named(NamedColor::Foreground | NamedColor::BrightForeground) => None,
        Color::Named(NamedColor::Background) => return theme.terminal,
        Color::Named(NamedColor::Cursor) => return theme.text,
        Color::Named(named) => {
            colors[named as usize].or_else(|| Some(terminal_rgb(named as usize, theme.is_dark)))
        }
    };
    rgb.map(rgb_to_hsla).unwrap_or(if foreground {
        theme.text
    } else {
        theme.terminal
    })
}

fn rgb_to_hsla(color: Rgb) -> Hsla {
    rgb((u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)).into()
}

fn pack_hsla(color: Hsla) -> u32 {
    let color = color.to_rgb();
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    (channel(color.r) << 16) | (channel(color.g) << 8) | channel(color.b)
}

fn unpack_rgb(value: u32) -> Rgb {
    Rgb {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    }
}

fn dim_rgb(color: Rgb, is_dark: bool) -> Rgb {
    // Faint fades toward the surface: black on dark, white on light.
    let dim = |channel: u8| {
        if is_dark {
            channel * 2 / 3
        } else {
            channel + (255 - channel) / 3
        }
    };
    Rgb {
        r: dim(color.r),
        g: dim(color.g),
        b: dim(color.b),
    }
}

fn terminal_rgb(index: usize, is_dark: bool) -> Rgb {
    // Tomorrow Night on dark surfaces, Tomorrow on light — same hues tuned
    // for the opposite background so ANSI text stays legible on white.
    const ANSI_DARK: [u32; 16] = [
        0x1d1f21, 0xcc6666, 0xb5bd68, 0xf0c674, 0x81a2be, 0xb294bb, 0x8abeb7, 0xc5c8c6, 0x666666,
        0xd54e53, 0xb9ca4a, 0xe7c547, 0x7aa6da, 0xc397d8, 0x70c0b1, 0xeaeaea,
    ];
    const ANSI_LIGHT: [u32; 16] = [
        0x000000, 0xc82829, 0x718c00, 0xeab700, 0x4271ae, 0x8959a8, 0x3e999f, 0xc7c7c7, 0x8e908c,
        0xc82829, 0x718c00, 0xeab700, 0x4271ae, 0x8959a8, 0x3e999f, 0xffffff,
    ];
    let ansi = if is_dark { &ANSI_DARK } else { &ANSI_LIGHT };
    let value = match index {
        0..=15 => ansi[index],
        16..=231 => {
            let index = index - 16;
            let channel = |value: usize| {
                if value == 0 {
                    0
                } else {
                    55 + value as u32 * 40
                }
            };
            let red = channel(index / 36);
            let green = channel((index / 6) % 6);
            let blue = channel(index % 6);
            (red << 16) | (green << 8) | blue
        }
        232..=255 => {
            let value = 8 + (index as u32 - 232) * 10;
            (value << 16) | (value << 8) | value
        }
        value
            if value >= NamedColor::DimBlack as usize && value <= NamedColor::DimWhite as usize =>
        {
            let base = ansi[value - NamedColor::DimBlack as usize];
            let dim = dim_rgb(
                Rgb {
                    r: (base >> 16) as u8,
                    g: (base >> 8) as u8,
                    b: base as u8,
                },
                is_dark,
            );
            (u32::from(dim.r) << 16) | (u32::from(dim.g) << 8) | u32::from(dim.b)
        }
        _ => {
            if is_dark {
                0xe5e5e5
            } else {
                0x242424
            }
        }
    };
    Rgb {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    }
}

fn paint_terminal_snapshot(
    snapshot: &TerminalSnapshot,
    cursor_style: TerminalCursorStyle,
    bounds: Bounds<Pixels>,
    cell_width: f32,
    window: &mut Window,
    cx: &mut App,
) {
    for rect in snapshot
        .paint_rows(cursor_style)
        .flat_map(|row| &row.bg_rects)
    {
        let origin = gpui::point(
            bounds.origin.x + px((rect.start_col as f32 * cell_width).floor()),
            bounds.origin.y + px(rect.row as f32 * TERMINAL_CELL_HEIGHT),
        );
        let size = gpui::size(
            px(((rect.end_col - rect.start_col) as f32 * cell_width).ceil()),
            px(TERMINAL_CELL_HEIGHT),
        );
        window.paint_quad(gpui::fill(Bounds::new(origin, size), rect.color));
    }
    let sub_w = cell_width / TERMINAL_SUBCELL_COLS as f32;
    let sub_h = TERMINAL_CELL_HEIGHT / TERMINAL_SUBCELL_ROWS as f32;
    for rect in snapshot
        .paint_rows(cursor_style)
        .flat_map(|row| &row.block_rects)
    {
        let origin = gpui::point(
            bounds.origin.x + px((rect.sub_col as f32 * sub_w).floor()),
            bounds.origin.y + px((rect.sub_row as f32 * sub_h).floor()),
        );
        let end_x = ((rect.sub_col + rect.col_span) as f32 * sub_w).ceil();
        let end_y = ((rect.sub_row + rect.row_span) as f32 * sub_h).ceil();
        let size = gpui::size(
            px((end_x - (rect.sub_col as f32 * sub_w).floor()).max(1.0)),
            px((end_y - (rect.sub_row as f32 * sub_h).floor()).max(1.0)),
        );
        window.paint_quad(gpui::fill(Bounds::new(origin, size), rect.color));
    }
    for run in snapshot
        .paint_rows(cursor_style)
        .flat_map(|row| &row.batched_runs)
    {
        let pos = gpui::point(
            bounds.origin.x + px(run.start_col as f32 * cell_width),
            bounds.origin.y + px(run.row as f32 * TERMINAL_CELL_HEIGHT),
        );
        let _ = window
            .text_system()
            .shape_line(
                run.text.clone(),
                px(TERMINAL_FONT_SIZE),
                std::slice::from_ref(&run.style),
                Some(px(cell_width)),
            )
            .paint(
                pos,
                px(TERMINAL_CELL_HEIGHT),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
    }
}

/// Decorative connectors, blocks, and Powerline separators must keep their
/// exact color so they blend seamlessly with adjacent cell backgrounds.
fn is_decorative_terminal_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2500..=0x257F
            | 0x2580..=0x259F
            | 0x25A0..=0x25FF
            | 0x1FB00..=0x1FB3B
            | 0xE0B0..=0xE0D7
    )
}

fn ensure_minimum_terminal_contrast(mut foreground: Hsla, background: Hsla) -> Hsla {
    const MIN_LIGHTNESS_DELTA: f32 = 0.24;
    let delta = (foreground.l - background.l).abs();
    if delta >= MIN_LIGHTNESS_DELTA {
        return foreground;
    }
    if background.l < 0.5 {
        foreground.l = (background.l + MIN_LIGHTNESS_DELTA).min(1.0);
    } else {
        foreground.l = (background.l - MIN_LIGHTNESS_DELTA).max(0.0);
    }
    foreground
}

fn push_subcell_rect(
    row: usize,
    col: usize,
    sub_x: usize,
    sub_y: usize,
    w: usize,
    h: usize,
    color: Hsla,
    rects: &mut Vec<TerminalSubcellRect>,
) {
    let sub_col = col * TERMINAL_SUBCELL_COLS + sub_x;
    let sub_row = row * TERMINAL_SUBCELL_ROWS + sub_y;
    if let Some(last) = rects.last_mut().filter(|r| {
        r.sub_row == sub_row
            && r.row_span == h
            && r.sub_col + r.col_span == sub_col
            && r.color == color
    }) {
        last.col_span += w;
        return;
    }
    rects.push(TerminalSubcellRect {
        sub_col,
        sub_row,
        col_span: w,
        row_span: h,
        color,
    });
}

fn collect_custom_terminal_glyph_rects(
    row: usize,
    col: usize,
    ch: char,
    color: Hsla,
    rects: &mut Vec<TerminalSubcellRect>,
) -> bool {
    let cp = ch as u32;
    match cp {
        // Upper half block ▀
        0x2580 => {
            push_subcell_rect(row, col, 0, 0, 8, 12, color, rects);
            true
        }
        // Lower 1..=8 eighths ▁▂▃▄▅▆▇█
        0x2581..=0x2588 => {
            let h = ((cp - 0x2580) * 3) as usize;
            push_subcell_rect(row, col, 0, 24 - h, 8, h, color, rects);
            true
        }
        // Left 7..=1 eighths ▉▊▋▌▍▎▏
        0x2589..=0x258F => {
            let w = (0x2590 - cp) as usize;
            push_subcell_rect(row, col, 0, 0, w, 24, color, rects);
            true
        }
        // Right half block ▐
        0x2590 => {
            push_subcell_rect(row, col, 4, 0, 4, 24, color, rects);
            true
        }
        // Shades ░▒▓
        0x2591..=0x2593 => {
            let opacity = match cp {
                0x2591 => 0.25,
                0x2592 => 0.50,
                _ => 0.75,
            };
            push_subcell_rect(row, col, 0, 0, 8, 24, color.opacity(opacity), rects);
            true
        }
        // Upper one eighth ▔
        0x2594 => {
            push_subcell_rect(row, col, 0, 0, 8, 3, color, rects);
            true
        }
        // Right one eighth ▕
        0x2595 => {
            push_subcell_rect(row, col, 7, 0, 1, 24, color, rects);
            true
        }
        // Quadrants ▖▗▘▙▚▛▜▝▞▟
        0x2596..=0x259F => {
            let mask: u8 = match ch {
                '▖' => 0b0100,
                '▗' => 0b1000,
                '▘' => 0b0001,
                '▙' => 0b1101,
                '▚' => 0b1001,
                '▛' => 0b0111,
                '▜' => 0b1011,
                '▝' => 0b0010,
                '▞' => 0b0110,
                '▟' => 0b1110,
                _ => return false,
            };
            for q_row in 0..2 {
                for q_col in 0..2 {
                    if mask & (1 << (q_row * 2 + q_col)) != 0 {
                        push_subcell_rect(row, col, q_col * 4, q_row * 12, 4, 12, color, rects);
                    }
                }
            }
            true
        }
        // Legacy Computing Sextants U+1FB00..=U+1FB3B
        0x1FB00..=0x1FB3B => {
            let offset = cp - 0x1FB00;
            let mask = (offset + 1 + u32::from(offset >= 20) + u32::from(offset >= 40)) as u8;
            for s_row in 0..3 {
                for s_col in 0..2 {
                    if mask & (1 << (s_row * 2 + s_col)) != 0 {
                        push_subcell_rect(row, col, s_col * 4, s_row * 8, 4, 8, color, rects);
                    }
                }
            }
            true
        }
        // Common Box Drawing lines & corners so vertical/horizontal borders have zero gaps
        0x2500..=0x257F => collect_box_drawing_rects(row, col, ch, color, rects),
        _ => false,
    }
}

fn collect_box_drawing_rects(
    row: usize,
    col: usize,
    ch: char,
    color: Hsla,
    rects: &mut Vec<TerminalSubcellRect>,
) -> bool {
    // (left, right, up, down) stroke weights: 0 = none, 1 = light, 2 = heavy, 3 = double
    let (l, r, u, d) = match ch {
        '─' => (1, 1, 0, 0),
        '━' => (2, 2, 0, 0),
        '│' => (0, 0, 1, 1),
        '┃' => (0, 0, 2, 2),
        '┌' | '╭' => (0, 1, 0, 1),
        '┏' => (0, 2, 0, 2),
        '┐' | '╮' => (1, 0, 0, 1),
        '┓' => (2, 0, 0, 2),
        '└' | '╰' => (0, 1, 1, 0),
        '┗' => (0, 2, 2, 0),
        '┘' | '╯' => (1, 0, 1, 0),
        '┛' => (2, 0, 2, 0),
        '├' => (0, 1, 1, 1),
        '┣' => (0, 2, 2, 2),
        '┤' => (1, 0, 1, 1),
        '┫' => (2, 0, 2, 2),
        '┬' => (1, 1, 0, 1),
        '┳' => (2, 2, 0, 2),
        '┴' => (1, 1, 1, 0),
        '┻' => (2, 2, 2, 0),
        '┼' => (1, 1, 1, 1),
        '╋' => (2, 2, 2, 2),
        '═' => (3, 3, 0, 0),
        '║' => (0, 0, 3, 3),
        '╔' => (0, 3, 0, 3),
        '╗' => (3, 0, 0, 3),
        '╚' => (0, 3, 3, 0),
        '╝' => (3, 0, 3, 0),
        '╠' => (0, 3, 3, 3),
        '╣' => (3, 0, 3, 3),
        '╦' => (3, 3, 0, 3),
        '╩' => (3, 3, 3, 0),
        '╬' => (3, 3, 3, 3),
        '╴' => (1, 0, 0, 0),
        '╵' => (0, 0, 1, 0),
        '╶' => (0, 1, 0, 0),
        '╷' => (0, 0, 0, 1),
        '╸' => (2, 0, 0, 0),
        '╹' => (0, 0, 2, 0),
        '╺' => (0, 2, 0, 0),
        '╻' => (0, 0, 0, 2),
        _ => return false,
    };

    match (l, r) {
        (1, 1) => push_subcell_rect(row, col, 0, 11, 8, 2, color, rects),
        (2, 2) => push_subcell_rect(row, col, 0, 10, 8, 4, color, rects),
        (3, 3) => {
            push_subcell_rect(row, col, 0, 8, 8, 2, color, rects);
            push_subcell_rect(row, col, 0, 14, 8, 2, color, rects);
        }
        _ => {
            if l == 1 {
                push_subcell_rect(row, col, 0, 11, 5, 2, color, rects);
            } else if l == 2 {
                push_subcell_rect(row, col, 0, 10, 5, 4, color, rects);
            } else if l == 3 {
                push_subcell_rect(row, col, 0, 8, 5, 2, color, rects);
                push_subcell_rect(row, col, 0, 14, 5, 2, color, rects);
            }
            if r == 1 {
                push_subcell_rect(row, col, 3, 11, 5, 2, color, rects);
            } else if r == 2 {
                push_subcell_rect(row, col, 3, 10, 5, 4, color, rects);
            } else if r == 3 {
                push_subcell_rect(row, col, 3, 8, 5, 2, color, rects);
                push_subcell_rect(row, col, 3, 14, 5, 2, color, rects);
            }
        }
    }
    match (u, d) {
        (1, 1) => push_subcell_rect(row, col, 3, 0, 2, 24, color, rects),
        (2, 2) => push_subcell_rect(row, col, 2, 0, 4, 24, color, rects),
        (3, 3) => {
            push_subcell_rect(row, col, 1, 0, 2, 24, color, rects);
            push_subcell_rect(row, col, 5, 0, 2, 24, color, rects);
        }
        _ => {
            if u == 1 {
                push_subcell_rect(row, col, 3, 0, 2, 13, color, rects);
            } else if u == 2 {
                push_subcell_rect(row, col, 2, 0, 4, 14, color, rects);
            } else if u == 3 {
                push_subcell_rect(row, col, 1, 0, 2, 16, color, rects);
                push_subcell_rect(row, col, 5, 0, 2, 16, color, rects);
            }
            if d == 1 {
                push_subcell_rect(row, col, 3, 11, 2, 13, color, rects);
            } else if d == 2 {
                push_subcell_rect(row, col, 2, 10, 4, 14, color, rects);
            } else if d == 3 {
                push_subcell_rect(row, col, 1, 8, 2, 16, color, rects);
                push_subcell_rect(row, col, 5, 8, 2, 16, color, rects);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::terminal_pane_chord as bottom_panel_pane_chord;
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::vte::ansi::Processor;
    use gpui::{ExternalPaths, Image, Modifiers, actions, point, size};

    /// TUIs pick their palette from the reported background, so the reply has
    /// to match the surface or dark text lands on the dark terminal.
    #[test]
    fn palette_queries_report_the_active_theme_surface() {
        let (sender, written) = unbounded();
        let sender_slot = Arc::new(OnceLock::new());
        assert!(sender_slot.set(PtyInput::Test(sender)).is_ok());
        let (ui_tx, _ui_events) = unbounded();
        let reply_colors = TerminalReplyColors::new(Theme::dark());
        let proxy = TerminalEventProxy {
            replaying: Arc::new(AtomicBool::new(false)),
            dirty: Arc::new(TerminalDamage::new(false)),
            sender: sender_slot,
            ui_events: ui_tx,
            wake: None,
            window_size: Arc::new(Mutex::new(WindowSize {
                num_cols: 40,
                num_lines: 8,
                cell_width: 8,
                cell_height: 18,
            })),
            reply_colors: reply_colors.clone(),
        };
        let query = |index: usize| {
            proxy.send_event(Event::ColorRequest(
                index,
                Arc::new(|color: Rgb| format!("{:02x}{:02x}{:02x}", color.r, color.g, color.b)),
            ));
            String::from_utf8(written.recv().unwrap()).unwrap()
        };

        assert_eq!(reply_colors.store(&Theme::dark()), None);
        assert_eq!(query(NamedColor::Background as usize), "151515");
        assert_eq!(query(NamedColor::Foreground as usize), "e2e2e2");
        assert_eq!(query(NamedColor::Cursor as usize), "e2e2e2");

        assert_eq!(
            reply_colors.store(&Theme::light()),
            Some(waku_protocol::TerminalThemeColors {
                is_dark: false,
                foreground: 0x242424,
                background: 0xffffff,
                cursor: 0x242424,
            })
        );
        assert_eq!(reply_colors.store(&Theme::light()), None);
        assert_eq!(query(NamedColor::Background as usize), "ffffff");
        assert_eq!(query(NamedColor::Foreground as usize), "242424");
    }

    #[test]
    fn printable_keys_use_platform_text_input_but_terminal_controls_do_not() {
        let event = |key_name, text, modifiers, prefer_character_input| KeyDownEvent {
            keystroke: key(key_name, text, modifiers),
            is_held: false,
            prefer_character_input,
        };
        assert!(terminal_uses_text_input(&event(
            "a",
            Some("a"),
            Modifiers::default(),
            false
        )));
        assert!(terminal_uses_text_input(&event(
            "space",
            Some(" "),
            Modifiers::default(),
            false
        )));
        assert!(terminal_uses_text_input(&event(
            "e",
            Some("€"),
            Modifiers {
                control: true,
                alt: true,
                ..Default::default()
            },
            true
        )));
        for key_name in ["enter", "backspace", "escape", "up", "tab"] {
            assert!(!terminal_uses_text_input(&event(
                key_name,
                None,
                Modifiers::default(),
                false
            )));
        }
        // macOS supplies key_char for Return/Tab too; keep their terminal
        // sequences (CR and Shift-Tab) instead of sending text input.
        assert!(!terminal_uses_text_input(&event(
            "enter",
            Some("\n"),
            Modifiers::default(),
            false
        )));
        assert!(!terminal_uses_text_input(&event(
            "tab",
            Some("\t"),
            Modifiers {
                shift: true,
                ..Default::default()
            },
            false
        )));
        for modifiers in [
            Modifiers {
                control: true,
                ..Default::default()
            },
            Modifiers {
                alt: true,
                ..Default::default()
            },
        ] {
            assert!(!terminal_uses_text_input(&event(
                "c",
                Some("c"),
                modifiers,
                false
            )));
        }
    }

    /// Exercise the input protocol without launching a shell or rendering a UI.
    #[gpui::test]
    fn ime_preedit_commit_and_cancel_only_write_confirmed_text(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            let (sender, written) = unbounded();
            let dirty = Arc::new(TerminalDamage::new(false));
            let (ui_tx, ui_events) = unbounded();
            let window_size = Arc::new(Mutex::new(WindowSize {
                num_cols: 40,
                num_lines: 8,
                cell_width: 8,
                cell_height: 18,
            }));
            let reply_colors = TerminalReplyColors::new(Theme::dark());
            let proxy = TerminalEventProxy {
                replaying: Arc::new(AtomicBool::new(false)),
                dirty: dirty.clone(),
                sender: Arc::new(OnceLock::new()),
                ui_events: ui_tx,
                wake: None,
                window_size: window_size.clone(),
                reply_colors: reply_colors.clone(),
            };
            let view = cx.new(|cx| TerminalView {
                session: Some(TerminalSession {
                    term: Arc::new(FairMutex::new(Term::new(
                        Config::default(),
                        &TerminalDimensions {
                            columns: 40,
                            rows: 8,
                        },
                        proxy,
                    ))),
                    sender: PtyInput::Test(sender),
                    dirty,
                    snapshot_dirty: AtomicBool::new(true),
                    cached_snapshot: Mutex::new(None),
                    ui_events,
                    window_size,
                    grid_size: (40, 8),
                    reply_colors,
                    url_regex: RegexSearch::new(TERMINAL_LINK_REGEX).unwrap(),
                }),
                launcher: TerminalLauncher::Local,
                remote_closed: Arc::new(AtomicBool::new(false)),
                fallback_cwd: None,
                persistent_id: uuid::Uuid::new_v4(),
                error: None,
                focus_handle: cx.focus_handle(),
                working_directory: PathBuf::new(),
                title: String::new(),
                custom_title: false,
                exited: false,
                terminating: false,
                pending_paste: None,
                reconnecting: false,
                scroll_accumulator: 0.0,
                panel_width: 320.0,
                panel_height: Some(160.0),
                measured_cell_width: Some(8.0),
                scrollbar_state: ScrollbarState::new(),
                grid_bounds: Rc::new(Cell::new(Some(Bounds::new(
                    point(px(10.), px(20.)),
                    size(px(320.), px(144.)),
                )))),
                cursor_position: Some((2, 3)),
                composition: None,
                selection_phase: SelectionPhase::Idle,
                copy_on_select: true,
                mouse_reported_cell: None,
                mouse_motion_cell: None,
                hovered_link: None,
                kitty_reported_keys: HashSet::new(),
                cursor_blink: cx.new(|_| TerminalCursorBlink::new()),
                cursor_focus_tracking_started: false,
                focused: false,
                needs_attention: false,
                context_menu: ContextMenuHandle::new(cx),
                bottom_panel_tabs: true,
                can_split: true,
                win32_input: false,
                win32_pressed_keys: HashMap::new(),
                command_focus_baseline: None,
                command_started: None,
                failed_exit_code: None,
                search: None,
                last_search_query: String::new(),
                _subscriptions: Vec::new(),
            });
            view.update(cx, |view, cx| {
                assert!(view.accepts_text_input(window, cx));
                assert_eq!(
                    view.selected_text_range(false, window, cx).unwrap().range,
                    0..0
                );
                // Candidate windows stay anchored even when the terminal caret blinks off.
                assert_eq!(
                    view.bounds_for_range(0..0, Bounds::default(), window, cx)
                        .unwrap()
                        .origin,
                    point(px(34.), px(56.))
                );
                view.replace_and_mark_text_in_range(None, "nihao", Some(5..5), window, cx);
                assert_eq!(view.marked_text_range(window, cx), Some(0..5));
                assert!(written.is_empty());
                // Confirmation/navigation must never escape to the shell during pre-edit.
                for key_name in ["enter", "escape", "up", "backspace"] {
                    view.on_key_down(
                        &KeyDownEvent {
                            keystroke: key(key_name, None, Modifiers::default()),
                            is_held: false,
                            prefer_character_input: false,
                        },
                        window,
                        cx,
                    );
                }
                assert!(written.is_empty());
                view.replace_and_mark_text_in_range(None, "你好😀", Some(4..4), window, cx);
                assert_eq!(view.marked_text_range(window, cx), Some(0..4));
                assert_eq!(
                    view.selected_text_range(false, window, cx).unwrap().range,
                    4..4
                );
                view.replace_text_in_range(None, "你好😀", window, cx);
                assert_eq!(written.try_recv().unwrap(), "你好😀".as_bytes());
                assert!(view.composition.is_none());
                assert!(written.is_empty());
                view.replace_and_mark_text_in_range(None, "quxiao", None, window, cx);
                view.replace_text_in_range(None, "", window, cx);
                assert!(view.composition.is_none());
                assert!(written.is_empty());
                view.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                view.unmark_text(window, cx);
                assert!(view.composition.is_none());
                assert!(written.is_empty());
                view.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                view.replace_and_mark_text_in_range(None, "", None, window, cx);
                assert!(view.composition.is_none());
                assert!(written.is_empty());
                // Cancelled Windows IME pre-edit can leave `composition` stale when
                // `WM_IME_ENDCOMPOSITION` is not dispatched; a platform check showing
                // no composition string must unblock subsequent keys like Escape.
                view.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                assert!(view.reconcile_composition_with_platform(Some(true), cx));
                assert!(!view.reconcile_composition_with_platform(Some(false), cx));
                assert!(view.composition.is_none());
                view.on_key_down(
                    &KeyDownEvent {
                        keystroke: key("escape", None, Modifiers::default()),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                assert_eq!(written.try_recv().unwrap(), b"\x1b");
                // Ordinary text goes through this same path, with no duplicate key write.
                view.on_key_down(
                    &KeyDownEvent {
                        keystroke: key("a", Some("a"), Modifiers::default()),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                assert!(written.is_empty());
                view.replace_text_in_range(None, "a", window, cx);
                assert_eq!(written.try_recv().unwrap(), b"a");
                view.on_key_down(
                    &KeyDownEvent {
                        keystroke: key(
                            "c",
                            Some("c"),
                            Modifiers {
                                control: true,
                                ..Default::default()
                            },
                        ),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                assert_eq!(written.try_recv().unwrap(), vec![3]);
                view.bottom_panel_tabs = true;
                view.on_key_down(
                    &KeyDownEvent {
                        keystroke: key(
                            "escape",
                            None,
                            Modifiers {
                                shift: true,
                                ..Default::default()
                            },
                        ),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                assert!(written.is_empty());
                view.on_key_down(
                    &KeyDownEvent {
                        keystroke: key("escape", None, Modifiers::default()),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                assert_eq!(written.try_recv().unwrap(), b"\x1b");
                view.bottom_panel_tabs = false;
                view.exited = true;
                assert!(!view.accepts_text_input(window, cx));
            });
        });
    }

    #[gpui::test]
    fn kitty_release_only_follows_keys_reported_to_the_shell(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            let (sender, written) = unbounded();
            let dirty = Arc::new(TerminalDamage::new(false));
            let (ui_tx, ui_events) = unbounded();
            let window_size = Arc::new(Mutex::new(WindowSize {
                num_cols: 40,
                num_lines: 8,
                cell_width: 8,
                cell_height: 18,
            }));
            let reply_colors = TerminalReplyColors::new(Theme::dark());
            let proxy = TerminalEventProxy {
                replaying: Arc::new(AtomicBool::new(false)),
                dirty: dirty.clone(),
                sender: Arc::new(OnceLock::new()),
                ui_events: ui_tx,
                wake: None,
                window_size: window_size.clone(),
                reply_colors: reply_colors.clone(),
            };
            let view = cx.new(|cx| TerminalView {
                session: Some(TerminalSession {
                    term: Arc::new(FairMutex::new(Term::new(
                        Config {
                            kitty_keyboard: true,
                            ..Default::default()
                        },
                        &TerminalDimensions {
                            columns: 40,
                            rows: 8,
                        },
                        proxy,
                    ))),
                    sender: PtyInput::Test(sender),
                    dirty,
                    snapshot_dirty: AtomicBool::new(true),
                    cached_snapshot: Mutex::new(None),
                    ui_events,
                    window_size,
                    grid_size: (40, 8),
                    reply_colors,
                    url_regex: RegexSearch::new(TERMINAL_LINK_REGEX).unwrap(),
                }),
                launcher: TerminalLauncher::Local,
                remote_closed: Arc::new(AtomicBool::new(false)),
                fallback_cwd: None,
                persistent_id: uuid::Uuid::new_v4(),
                error: None,
                focus_handle: cx.focus_handle(),
                working_directory: PathBuf::new(),
                title: String::new(),
                custom_title: false,
                exited: false,
                terminating: false,
                pending_paste: None,
                reconnecting: false,
                scroll_accumulator: 0.0,
                panel_width: 320.0,
                panel_height: Some(160.0),
                measured_cell_width: Some(8.0),
                scrollbar_state: ScrollbarState::new(),
                grid_bounds: Rc::new(Cell::new(Some(Bounds::new(
                    point(px(10.), px(20.)),
                    size(px(320.), px(144.)),
                )))),
                cursor_position: Some((2, 3)),
                composition: None,
                selection_phase: SelectionPhase::Idle,
                copy_on_select: true,
                mouse_reported_cell: None,
                mouse_motion_cell: None,
                hovered_link: None,
                kitty_reported_keys: HashSet::new(),
                cursor_blink: cx.new(|_| TerminalCursorBlink::new()),
                cursor_focus_tracking_started: false,
                focused: false,
                needs_attention: false,
                context_menu: ContextMenuHandle::new(cx),
                bottom_panel_tabs: false,
                can_split: false,
                win32_input: false,
                win32_pressed_keys: HashMap::new(),
                command_focus_baseline: None,
                command_started: None,
                failed_exit_code: None,
                search: None,
                last_search_query: String::new(),
                _subscriptions: Vec::new(),
            });
            view.update(cx, |view, cx| {
                {
                    let session = view.session.as_ref().unwrap();
                    let mut term = session.term.lock();
                    let mut parser: alacritty_terminal::vte::ansi::Processor =
                        alacritty_terminal::vte::ansi::Processor::new();
                    // Disambiguate and report event types: text keys still
                    // arrive as text, and have no release of their own.
                    parser.advance(&mut *term, b"\x1b[>3u");
                }

                let plain_a = key("a", Some("a"), Modifiers::default());
                view.on_key_down(
                    &KeyDownEvent {
                        keystroke: plain_a.clone(),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                assert!(written.is_empty());
                assert!(!view.kitty_reported_keys.contains("a"));
                view.on_key_up(
                    &KeyUpEvent {
                        keystroke: plain_a.clone(),
                    },
                    window,
                    cx,
                );
                assert!(written.is_empty());

                {
                    let session = view.session.as_ref().unwrap();
                    let mut term = session.term.lock();
                    let mut parser: alacritty_terminal::vte::ansi::Processor =
                        alacritty_terminal::vte::ansi::Processor::new();
                    // Report every key as an escape code: text keys now pair
                    // with releases.
                    parser.advance(&mut *term, b"\x1b[>11u");
                }
                view.on_key_down(
                    &KeyDownEvent {
                        keystroke: plain_a.clone(),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                assert!(
                    view.session
                        .as_ref()
                        .unwrap()
                        .mode()
                        .contains(TermMode::REPORT_EVENT_TYPES)
                );
                if cfg!(windows) {
                    // A local Windows shell sits behind ConPTY, which cannot
                    // parse kitty input: text stays text and has no release.
                    assert!(written.is_empty());
                    assert!(!view.kitty_reported_keys.contains("a"));
                    view.on_key_up(&KeyUpEvent { keystroke: plain_a }, window, cx);
                    assert!(written.is_empty());
                    let escape = key("escape", None, Modifiers::default());
                    view.on_key_down(
                        &KeyDownEvent {
                            keystroke: escape.clone(),
                            is_held: false,
                            prefer_character_input: false,
                        },
                        window,
                        cx,
                    );
                    assert_eq!(written.try_recv().unwrap(), b"\x1b");
                    view.on_key_up(&KeyUpEvent { keystroke: escape }, window, cx);
                    assert!(written.is_empty());
                } else {
                    assert_eq!(written.try_recv().unwrap(), b"\x1b[97u");
                    assert!(view.kitty_reported_keys.contains("a"));
                    view.on_key_up(&KeyUpEvent { keystroke: plain_a }, window, cx);
                    assert_eq!(written.try_recv().unwrap(), b"\x1b[97;1:3u");
                }

                let copy_modifiers = if cfg!(target_os = "macos") {
                    Modifiers {
                        platform: true,
                        ..Default::default()
                    }
                } else {
                    Modifiers {
                        control: true,
                        shift: true,
                        ..Default::default()
                    }
                };
                let copy = key("c", Some("C"), copy_modifiers);
                view.on_key_down(
                    &KeyDownEvent {
                        keystroke: copy.clone(),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                assert!(written.is_empty());
                view.on_key_up(&KeyUpEvent { keystroke: copy }, window, cx);
                assert!(written.is_empty());
            });
        });
    }

    fn key(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            key: key.into(),
            key_char: key_char.map(str::to_owned),
            modifiers,
        }
    }

    fn parse_terminal(input: &[u8]) -> Term<VoidListener> {
        let dimensions = TerminalDimensions {
            columns: 40,
            rows: 3,
        };
        let mut term = Term::new(Config::default(), &dimensions, VoidListener);
        let mut processor: Processor = Processor::new();
        processor.advance(&mut term, input);
        term
    }

    fn terminal_point_for(content: &str, needle: &str) -> TerminalPoint {
        let offset = content.find(needle).unwrap();
        TerminalPoint::new(Line((offset / 40) as i32), Column(offset % 40))
    }

    fn plain_link_value(term: &Term<VoidListener>, point: TerminalPoint) -> Option<String> {
        let mut regex = RegexSearch::new(TERMINAL_LINK_REGEX).unwrap();
        plain_link_at(term, &mut regex, point).map(|(value, _)| value)
    }

    #[test]
    fn detects_plain_and_osc8_terminal_links() {
        let content = "visit (https://example.com/docs). next";
        let term = parse_terminal(content.as_bytes());
        assert_eq!(
            plain_link_value(&term, terminal_point_for(content, "example")),
            Some("https://example.com/docs".to_owned())
        );
        assert_eq!(
            plain_link_value(&term, terminal_point_for(content, ").")),
            None
        );

        let term = parse_terminal(b"x\x1b]8;;https://waku.gg\x1b\\Waku\x1b]8;;\x1b\\ y");
        let (value, bounds) = hyperlink_at(&term, TerminalPoint::new(Line(0), Column(2))).unwrap();
        assert_eq!(value, "https://waku.gg");
        assert_eq!(
            bounds,
            TerminalPoint::new(Line(0), Column(1))..=TerminalPoint::new(Line(0), Column(4))
        );
    }

    #[test]
    fn detects_links_across_soft_wrapped_lines() {
        let content = "prefix https://example.com/a/very/long/path/that/wraps suffix";
        let term = parse_terminal(content.as_bytes());
        let mut regex = RegexSearch::new(TERMINAL_LINK_REGEX).unwrap();
        let (value, bounds) =
            plain_link_at(&term, &mut regex, terminal_point_for(content, "that")).unwrap();

        assert_eq!(value, "https://example.com/a/very/long/path/that/wraps");
        assert_eq!(*bounds.start(), terminal_point_for(content, "https"));
        assert_eq!(bounds.end().line, Line(1));
    }

    #[test]
    fn resolves_terminal_urls_and_existing_project_paths() {
        let working_directory = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(
            terminal_link_target("https://example.com/docs", working_directory, true),
            Some(TerminalLinkTarget::Url(
                "https://example.com/docs".to_owned()
            ))
        );
        assert_eq!(
            terminal_link_target("src/terminal.rs:42:8", working_directory, true),
            Some(TerminalLinkTarget::File {
                path: working_directory.join("src/terminal.rs"),
                location: Some((42, Some(8))),
            })
        );
        assert_eq!(
            terminal_link_target("src/does-not-exist.rs", working_directory, true),
            None
        );
    }

    #[test]
    fn resolves_remote_terminal_paths_without_local_filesystem_checks() {
        let working_directory = Path::new("/home/waku/project");
        assert_eq!(
            terminal_link_target(
                "/home/waku/project/src/main.rs:42:8",
                working_directory,
                false
            ),
            Some(TerminalLinkTarget::File {
                path: PathBuf::from("/home/waku/project/src/main.rs"),
                location: Some((42, Some(8))),
            })
        );
        let remote_relative = terminal_link_target("src/main.rs:42", working_directory, false)
            .expect("remote relative path resolves");
        let TerminalLinkTarget::File {
            path: remote_relative,
            location,
        } = remote_relative
        else {
            panic!("expected a file link");
        };
        assert_eq!(location, Some((42, None)));
        // PathBuf equality treats both separators alike on Windows, so pin
        // the string the remote route actually receives.
        assert_eq!(
            remote_relative.to_string_lossy(),
            "/home/waku/project/src/main.rs"
        );
        assert_eq!(
            terminal_link_target(
                "file:///home/waku/project/src/main.rs",
                working_directory,
                false
            ),
            Some(TerminalLinkTarget::File {
                path: PathBuf::from("/home/waku/project/src/main.rs"),
                location: None,
            })
        );
        assert_eq!(
            terminal_link_target("~/src/main.rs", working_directory, false),
            Some(TerminalLinkTarget::File {
                path: PathBuf::from("~/src/main.rs"),
                location: None,
            })
        );
        assert_eq!(
            terminal_link_target(
                "file://otherhost/home/waku/main.rs",
                working_directory,
                false
            ),
            None
        );
        assert_eq!(
            terminal_link_target("README.md", working_directory, false),
            None
        );
        assert_eq!(
            terminal_link_target(
                "file:///home/waku/my%20proj/src/main.rs:12:3",
                working_directory,
                false
            ),
            Some(TerminalLinkTarget::File {
                path: PathBuf::from("/home/waku/my proj/src/main.rs"),
                location: Some((12, Some(3))),
            })
        );
        assert_eq!(
            terminal_link_target("C:\\Users\\waku\\main.rs", working_directory, false),
            None
        );
    }

    #[test]
    fn resolves_remote_windows_terminal_paths_and_osc_cwds() {
        assert_eq!(
            osc_working_directory(b"7;file://ubuntu-box/home/waku/my%20proj"),
            Some(PathBuf::from("/home/waku/my proj"))
        );
        assert_eq!(
            osc_working_directory(b"7;file:///home/waku/proj"),
            Some(PathBuf::from("/home/waku/proj"))
        );
        assert_eq!(
            osc_working_directory(b"7;file://win-box/C:/Users/waku/proj"),
            Some(PathBuf::from("C:/Users/waku/proj"))
        );

        let win_cwd = Path::new("C:\\Users\\waku\\project");
        assert_eq!(
            terminal_link_target(
                "C:\\Users\\waku\\project\\src\\main.rs:42:7",
                win_cwd,
                false
            ),
            Some(TerminalLinkTarget::File {
                path: PathBuf::from("C:\\Users\\waku\\project\\src\\main.rs"),
                location: Some((42, Some(7))),
            })
        );
        let relative = terminal_link_target(".\\src\\main.rs:19", win_cwd, false)
            .expect("remote Windows relative path resolves");
        let TerminalLinkTarget::File { path, location } = relative else {
            panic!("expected a file link");
        };
        assert_eq!(location, Some((19, None)));
        assert_eq!(
            path.to_string_lossy(),
            "C:\\Users\\waku\\project\\.\\src\\main.rs"
        );
        assert_eq!(
            terminal_link_target("\\\\server\\share\\file.rs:5", win_cwd, false),
            Some(TerminalLinkTarget::File {
                path: PathBuf::from("\\\\server\\share\\file.rs"),
                location: Some((5, None)),
            })
        );
        assert_eq!(
            terminal_link_target(
                "file://localhost/C:/Users/waku/my%20file.rs:8",
                win_cwd,
                false
            ),
            Some(TerminalLinkTarget::File {
                path: PathBuf::from("C:/Users/waku/my file.rs"),
                location: Some((8, None)),
            })
        );
        assert_eq!(terminal_link_target("README.md", win_cwd, false), None);

        assert_eq!(
            working_directory_label(Path::new("C:\\Users\\waku\\my-app\\")),
            Some("my-app".to_owned())
        );
        assert_eq!(
            working_directory_label(Path::new("/home/waku/my-app/")),
            Some("my-app".to_owned())
        );
        assert_eq!(working_directory_label(Path::new("C:\\")), None);
        assert_eq!(
            image_format_for_path(Path::new("diagram.svg")),
            Some(ImageFormat::Svg)
        );
    }

    #[test]
    fn encodes_terminal_control_and_cursor_keys() {
        assert_eq!(
            terminal_key_bytes(
                &key(
                    "c",
                    Some("c"),
                    Modifiers {
                        control: true,
                        ..Default::default()
                    }
                ),
                TermMode::empty()
            ),
            Some(vec![3])
        );
        assert_eq!(
            terminal_key_bytes(&key("up", None, Modifiers::default()), TermMode::APP_CURSOR),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            terminal_key_bytes(
                &key(
                    "left",
                    None,
                    Modifiers {
                        control: true,
                        ..Default::default()
                    }
                ),
                TermMode::empty()
            ),
            Some(b"\x1b[1;5D".to_vec())
        );
    }

    #[test]
    fn encodes_modified_enter_backspace_and_app_cursor_home() {
        let bytes = |name: &str, modifiers: Modifiers, mode: TermMode| {
            terminal_key_bytes(&key(name, None, modifiers), mode)
        };
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        let control = Modifiers {
            control: true,
            ..Default::default()
        };
        let plain = Modifiers::default();
        let none = TermMode::empty();

        assert_eq!(bytes("enter", plain, none), Some(b"\r".to_vec()));
        assert_eq!(bytes("enter", shift, none), Some(b"\n".to_vec()));
        assert_eq!(bytes("enter", alt, none), Some(b"\x1b\r".to_vec()));
        assert_eq!(bytes("escape", plain, none), Some(b"\x1b".to_vec()));
        assert_eq!(bytes("escape", alt, none), Some(b"\x1b\x1b".to_vec()));
        assert_eq!(bytes("backspace", plain, none), Some(b"\x7f".to_vec()));
        assert_eq!(bytes("backspace", alt, none), Some(b"\x1b\x7f".to_vec()));
        assert_eq!(bytes("backspace", control, none), Some(b"\x08".to_vec()));
        assert_eq!(bytes("home", plain, none), Some(b"\x1b[H".to_vec()));
        assert_eq!(
            bytes("end", plain, TermMode::APP_CURSOR),
            Some(b"\x1bOF".to_vec())
        );
        assert_eq!(
            bytes("home", shift, TermMode::APP_CURSOR),
            Some(b"\x1b[1;2H".to_vec())
        );
        assert_eq!(bytes("f13", plain, none), Some(b"\x1b[25~".to_vec()));
        assert_eq!(bytes("space", control, none), Some(vec![0]));
    }

    /// A view over a test PTY: bytes the view writes land in the receiver.
    fn test_view_with_session(
        cx: &mut gpui::App,
        columns: usize,
        rows: usize,
    ) -> (
        gpui::Entity<TerminalView>,
        crossbeam_channel::Receiver<Vec<u8>>,
    ) {
        let (sender, written) = unbounded();
        let dirty = Arc::new(TerminalDamage::new(false));
        let (ui_tx, ui_events) = unbounded();
        let window_size = Arc::new(Mutex::new(WindowSize {
            num_cols: columns as u16,
            num_lines: rows as u16,
            cell_width: 8,
            cell_height: 18,
        }));
        let reply_colors = TerminalReplyColors::new(Theme::dark());
        let proxy = TerminalEventProxy {
            replaying: Arc::new(AtomicBool::new(false)),
            dirty: dirty.clone(),
            sender: Arc::new(OnceLock::new()),
            ui_events: ui_tx,
            wake: None,
            window_size: window_size.clone(),
            reply_colors: reply_colors.clone(),
        };
        let view = cx.new(|cx| {
            let mut view = TerminalView::inert_test_view_entity_state(cx);
            view.session = Some(TerminalSession {
                term: Arc::new(FairMutex::new(Term::new(
                    Config {
                        kitty_keyboard: true,
                        ..Default::default()
                    },
                    &TerminalDimensions { columns, rows },
                    proxy,
                ))),
                sender: PtyInput::Test(sender),
                dirty,
                snapshot_dirty: AtomicBool::new(true),
                cached_snapshot: Mutex::new(None),
                ui_events,
                window_size,
                grid_size: (columns, rows),
                reply_colors,
                url_regex: RegexSearch::new(TERMINAL_LINK_REGEX).unwrap(),
            });
            view
        });
        (view, written)
    }

    fn feed_view(view: &TerminalView, bytes: &[u8]) {
        let session = view.session.as_ref().unwrap();
        let mut term = session.term.lock();
        let mut parser: alacritty_terminal::vte::ansi::Processor =
            alacritty_terminal::vte::ansi::Processor::new();
        parser.advance(&mut *term, bytes);
        session.dirty.mark_grid_changed();
    }

    fn current_search_text(view: &TerminalView) -> Option<String> {
        let found = view.search.as_ref()?.current.clone()?;
        let term = view.session.as_ref()?.term.lock();
        Some(term.bounds_to_string(*found.start(), *found.end()))
    }

    #[gpui::test]
    fn reconnect_rejects_input_and_requires_manual_paste_retry(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            let (view, written) = test_view_with_session(cx, 30, 4);
            view.update(cx, |view, cx| {
                view.reconnecting = true;
                view.replace_text_in_range(None, "typed", window, cx);
                cx.write_to_clipboard(ClipboardItem::new_string("unsent".to_string()));
                view.paste_from_clipboard(cx);
                cx.write_to_clipboard(ClipboardItem::new_string("new".to_string()));
                view.poll(cx);
                assert!(!view.reconnecting);
                assert!(written.is_empty());
                view.retry_paste(cx);
                view.retry_paste(cx);
                assert_eq!(written.try_recv().unwrap(), b"unsent");
                assert!(written.is_empty());
                assert_eq!(
                    cx.read_from_clipboard().unwrap().text().as_deref(),
                    Some("new")
                );
            });
        });
    }

    #[gpui::test]
    fn failed_termination_keeps_session_writable(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| {
            let (view, written) = test_view_with_session(cx, 30, 4);
            view.update(cx, |view, cx| {
                view.terminating = true;
                view.terminate(cx);
                assert!(!view.exited);
                view.finish_termination(Err(anyhow::anyhow!("close failed")), cx);
                assert!(!view.terminating);
                assert!(!view.remote_closed.load(Ordering::Acquire));
                view.paste("still live".into(), cx);
                assert_eq!(written.try_recv().unwrap(), b"still live");
                view.terminate(cx);
                assert!(view.exited);
            });
        });
    }

    #[gpui::test]
    fn reference_insertion_never_submits_or_injects_controls(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| {
            let (view, written) = test_view_with_session(cx, 30, 4);
            view.update(cx, |view, cx| {
                view.insert_reference("src/main.rs:42".into(), cx);
                assert_eq!(written.try_recv().unwrap(), b"src/main.rs:42");
                view.insert_reference("one\ntwo".into(), cx);
                assert_eq!(
                    cx.read_from_clipboard().unwrap().text().as_deref(),
                    Some("one\ntwo")
                );
                assert!(written.is_empty());
                feed_view(view, b"\x1b[?2004h");
                view.insert_reference("one\ntwo".into(), cx);
                assert_eq!(written.try_recv().unwrap(), b"\x1b[200~one\ntwo\x1b[201~");
                for text in ["\x1b[201~", "\u{009b}201~", "\x03", "\r", "\t"] {
                    view.insert_reference(text.into(), cx);
                    assert!(written.is_empty());
                }
            });
        });
    }

    #[gpui::test]
    fn conpty_win32_input_mode_and_shell_marks_reach_the_view(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            let (view, written) = test_view_with_session(cx, 30, 4);
            view.update(cx, |view, cx| {
                let ui = {
                    let (tx, rx) = unbounded();
                    view.session.as_mut().unwrap().ui_events = rx;
                    tx
                };
                ui.send(TerminalUiEvent::Win32InputMode(true)).unwrap();
                ui.send(TerminalUiEvent::ShellMark(ShellMark::CommandExecuted))
                    .unwrap();
                ui.send(TerminalUiEvent::ShellMark(ShellMark::CommandFinished(
                    Some(3),
                )))
                .unwrap();
                view.poll(cx);
                assert!(view.win32_input);
                assert_eq!(view.failed_exit_code, Some(3));
                // The next command clears the failure; a bare finish without
                // a start is a prompt redraw and changes nothing.
                ui.send(TerminalUiEvent::ShellMark(ShellMark::CommandExecuted))
                    .unwrap();
                ui.send(TerminalUiEvent::ShellMark(ShellMark::CommandFinished(
                    Some(0),
                )))
                .unwrap();
                ui.send(TerminalUiEvent::ShellMark(ShellMark::CommandFinished(
                    Some(9),
                )))
                .unwrap();
                view.poll(cx);
                assert_eq!(view.failed_exit_code, None);

                let shift_enter = key(
                    "enter",
                    None,
                    Modifiers {
                        shift: true,
                        ..Default::default()
                    },
                );
                view.on_key_down(
                    &KeyDownEvent {
                        keystroke: shift_enter.clone(),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                // Local test terminals sit behind ConPTY only on Windows.
                let expected: &[u8] = if cfg!(windows) {
                    b"\x1b[13;28;13;1;16;1_"
                } else {
                    b"\n"
                };
                assert_eq!(written.try_recv().unwrap(), expected);
                view.on_key_up(
                    &KeyUpEvent {
                        keystroke: shift_enter,
                    },
                    window,
                    cx,
                );
                if cfg!(windows) {
                    assert_eq!(written.try_recv().unwrap(), b"\x1b[13;28;13;0;16;1_");
                }
                assert!(written.is_empty());
            });
        });
    }

    #[gpui::test]
    fn terminal_find_walks_scrollback_and_highlights_the_current_match(
        cx: &mut gpui::TestAppContext,
    ) {
        let cx = cx.add_empty_window();
        let view = cx.update(|window, cx| {
            let (view, _written) = test_view_with_session(cx, 30, 3);
            view.update(cx, |view, cx| {
                // Five lines on a three-row screen: the first match is in
                // the scrollback.
                feed_view(
                    view,
                    b"needle one\r\nalpha\r\nbeta\r\nNeedle two\r\nprompt$ ",
                );
                view.open_search(window, cx);
                let query = view.search.as_ref().unwrap().query.clone();
                query.update(cx, |query, cx| query.set_content("needle", cx));
                view.refresh_search(cx);
            });
            view
        });
        // Lowercase is case-insensitive and navigation wraps in both directions.
        for (found, next) in [
            ("Needle", Some(true)),
            ("needle", Some(true)),
            ("Needle", Some(false)),
            ("needle", None),
        ] {
            cx.run_until_parked();
            cx.update(|_, cx| {
                view.update(cx, |view, cx| {
                    assert_eq!(current_search_text(view).as_deref(), Some(found));
                    if let Some(backwards) = next {
                        view.navigate_search(backwards, cx);
                    }
                });
            });
        }

        cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                assert!(
                    view.session
                        .as_ref()
                        .unwrap()
                        .term
                        .lock()
                        .grid()
                        .display_offset()
                        > 0
                );
                let theme = Theme::dark();
                let snapshot = view.session.as_ref().unwrap().snapshot(
                    theme,
                    theme.selection,
                    None,
                    view.search.as_mut(),
                );
                let current = snapshot
                    .rows
                    .iter()
                    .flat_map(|row| &row.bg_rects)
                    .filter(|rect| rect.color == theme.accent.opacity(0.55))
                    .map(|rect| (rect.row, rect.start_col, rect.end_col))
                    .collect::<Vec<_>>();
                assert_eq!(current, vec![(0, 0, 6)]);

                let query = view.search.as_ref().unwrap().query.clone();
                query.update(cx, |query, cx| query.set_content("missing", cx));
                view.refresh_search(cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                assert!(view.search.as_ref().unwrap().revision.is_some());
                assert_eq!(current_search_text(view), None);
                view.close_search(window, cx);
                assert!(view.search.is_none());
                assert_eq!(view.last_search_query, "missing");
            });
        });
    }

    #[gpui::test]
    fn terminal_find_updates_matches_as_output_scrolls(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let view = cx.update(|window, cx| {
            let (view, _) = test_view_with_session(cx, 30, 3);
            view.update(cx, |view, cx| {
                feed_view(view, b"one\r\ntwo\r\nthree");
                view.open_search(window, cx);
                let query = view.search.as_ref().unwrap().query.clone();
                query.update(cx, |query, cx| query.set_content("needle", cx));
                view.refresh_search(cx);
            });
            view
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let search = view.read(cx).search.as_ref().unwrap();
            assert!(search.revision.is_some());
            assert!(search.current.is_none());
        });
        for (output, expected_row) in [(b"\r\nneedle".as_slice(), 2), (b"\r\nmore", 1)] {
            cx.update(|_, cx| {
                view.update(cx, |view, cx| {
                    feed_view(view, output);
                    view.poll(cx);
                });
            });
            cx.run_until_parked();
            cx.update(|_, cx| {
                let view = view.read(cx);
                let search = view.search.as_ref().unwrap();
                assert_eq!(
                    search.current.as_ref().unwrap().start().line.0,
                    expected_row
                );
                assert_eq!(current_search_text(view).as_deref(), Some("needle"));
                assert_eq!(
                    view.session
                        .as_ref()
                        .unwrap()
                        .term
                        .lock()
                        .grid()
                        .display_offset(),
                    0
                );
            });
        }
    }

    #[test]
    fn terminal_find_matches_across_wrapped_batch_boundaries() {
        let columns = 32;
        let rows = 150;
        let boundary = columns * rows - TERMINAL_SEARCH_BATCH_CELLS;
        let mut term = Term::new(
            Config::default(),
            &TerminalDimensions { columns, rows },
            VoidListener,
        );
        let mut data = vec![b'x'; columns * rows];
        data[boundary - 3..boundary + 3].copy_from_slice(b"needle");
        let mut parser: alacritty_terminal::vte::ansi::Processor =
            alacritty_terminal::vte::ansi::Processor::new();
        parser.advance(&mut term, &data);
        let expected = TerminalPoint::new(Line((boundary / columns - 1) as i32), Column(29))
            ..=TerminalPoint::new(Line((boundary / columns) as i32), Column(2));
        let mut regex = RegexSearch::new("needle").unwrap();
        for (direction, range) in [
            (Direction::Left, boundary..=columns * rows - 1),
            (Direction::Right, 0..=boundary - 1),
        ] {
            assert_eq!(
                terminal_search_batch(&term, &mut regex, direction, range, 6),
                Some(expected.clone()),
            );
        }
    }

    #[test]
    fn win32_input_mode_encodes_full_console_key_events() {
        let bytes = |name: &str, key_char: Option<&str>, modifiers: Modifiers| {
            win32_input_key_bytes(&key(name, key_char, modifiers), None)
                .map(|bytes| String::from_utf8(bytes).unwrap())
        };
        let plain = Modifiers::default();
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        let control = Modifiers {
            control: true,
            ..Default::default()
        };
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        assert_eq!(
            bytes("escape", None, plain).as_deref(),
            Some("\x1b[27;1;27;1;0;1_")
        );
        // The chords legacy bytes cannot carry through ConPTY.
        assert_eq!(
            bytes("enter", None, shift).as_deref(),
            Some("\x1b[13;28;13;1;16;1_")
        );
        assert_eq!(
            bytes("enter", None, control).as_deref(),
            Some("\x1b[13;28;10;1;8;1_")
        );
        assert_eq!(
            bytes("c", None, control).as_deref(),
            Some("\x1b[67;46;3;1;8;1_")
        );
        assert_eq!(
            bytes("x", Some("x"), alt).as_deref(),
            Some("\x1b[88;45;120;1;2;1_")
        );
        assert_eq!(
            bytes("up", None, plain).as_deref(),
            Some("\x1b[38;72;0;1;256;1_")
        );
        assert_eq!(
            bytes("f5", None, plain).as_deref(),
            Some("\x1b[116;63;0;1;0;1_")
        );
        assert_eq!(
            bytes("1", Some("!"), shift).as_deref(),
            Some("\x1b[49;2;33;1;16;1_")
        );
        // Layout-dependent keys and platform chords keep the legacy path.
        assert_eq!(bytes("/", Some("/"), control), None);
        assert_eq!(
            bytes(
                "c",
                None,
                Modifiers {
                    platform: true,
                    ..Default::default()
                }
            ),
            None
        );
    }

    #[test]
    fn conpty_targets_receive_legacy_keys_after_a_kitty_push() {
        let pushed = TermMode::DISAMBIGUATE_ESC_CODES
            | TermMode::REPORT_EVENT_TYPES
            | TermMode::REPORT_ALL_KEYS_AS_ESC
            | TermMode::ALT_SCREEN;
        let escape = key("escape", None, Modifiers::default());
        // Unix hosts keep the kitty encoding the program asked for.
        assert_eq!(
            kitty_key_bytes(&escape, false, key_encoding_mode(pushed, false)),
            Some(b"\x1b[27u".to_vec())
        );
        // ConPTY cannot parse CSI u, so Escape falls back to the legacy byte
        // and other modes survive.
        let conpty = key_encoding_mode(pushed, true);
        assert!(!conpty.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL));
        assert!(conpty.contains(TermMode::ALT_SCREEN));
        assert_eq!(kitty_key_bytes(&escape, false, conpty), None);
        assert_eq!(kitty_key_release_bytes(&escape, conpty), None);
        assert_eq!(terminal_key_bytes(&escape, conpty), Some(b"\x1b".to_vec()));
    }

    #[test]
    fn kitty_protocol_disambiguates_only_ambiguous_keys() {
        let bytes = |name: &str, modifiers: Modifiers, mode: TermMode| {
            kitty_key_bytes(&key(name, None, modifiers), false, mode)
        };
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        let control = Modifiers {
            control: true,
            ..Default::default()
        };
        let plain = Modifiers::default();
        let flag1 = TermMode::DISAMBIGUATE_ESC_CODES;

        // Off until a program pushes the protocol.
        assert_eq!(bytes("escape", plain, TermMode::empty()), None);
        assert_eq!(bytes("escape", plain, flag1), Some(b"\x1b[27u".to_vec()));
        assert_eq!(bytes("enter", shift, flag1), Some(b"\x1b[13;2u".to_vec()));
        assert_eq!(bytes("c", control, flag1), Some(b"\x1b[99;5u".to_vec()));
        // Unambiguous keys keep their legacy bytes.
        assert_eq!(bytes("enter", plain, flag1), None);
        assert_eq!(bytes("a", shift, flag1), None);
        assert_eq!(bytes("space", plain, flag1), None);
        assert_eq!(bytes("up", control, flag1), None);

        let all = flag1 | TermMode::REPORT_ALL_KEYS_AS_ESC;
        assert_eq!(bytes("enter", plain, all), Some(b"\x1b[13u".to_vec()));
        assert_eq!(bytes("a", plain, all), Some(b"\x1b[97u".to_vec()));
        assert_eq!(bytes("space", plain, all), Some(b"\x1b[32u".to_vec()));
        let events = flag1 | TermMode::REPORT_EVENT_TYPES;
        assert_eq!(
            kitty_key_bytes(&key("escape", None, plain), true, events),
            Some(b"\x1b[27;1:2u".to_vec())
        );
        // Event reporting alone leaves text keys on the text path and gives
        // Enter/Tab/Backspace no release; flag 8 is what pairs all of them.
        assert_eq!(
            kitty_key_bytes(&key("a", Some("a"), plain), false, events),
            None
        );
        assert_eq!(
            kitty_key_release_bytes(&key("a", Some("a"), plain), events),
            None
        );
        assert_eq!(
            kitty_key_release_bytes(&key("enter", Some("\n"), plain), events),
            None
        );
        let events_all = events | TermMode::REPORT_ALL_KEYS_AS_ESC;
        assert_eq!(
            kitty_key_bytes(&key("a", Some("a"), plain), false, events_all),
            Some(b"\x1b[97u".to_vec())
        );
        assert_eq!(
            kitty_key_release_bytes(&key("a", Some("a"), plain), events_all),
            Some(b"\x1b[97;1:3u".to_vec())
        );
        assert_eq!(
            kitty_key_release_bytes(&key("enter", Some("\n"), plain), events_all),
            Some(b"\x1b[13;1:3u".to_vec())
        );
        assert_eq!(
            kitty_key_release_bytes(&key("escape", None, plain), flag1),
            None
        );
        let alternate = flag1 | TermMode::REPORT_ALTERNATE_KEYS;
        let control_shift = Modifiers {
            control: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            kitty_key_bytes(&key("a", Some("A"), control_shift), false, alternate),
            Some(b"\x1b[97:65;6u".to_vec())
        );
    }

    #[test]
    fn scans_osc_notifications_across_reads_and_skips_conemu() {
        let mut scanner = PtyOutputScanner::default();
        let mut found = Vec::new();
        let mut cwds = Vec::new();
        for chunk in [
            &b"out\x1b]9;Agent turn com"[..],
            b"plete\x07\x1b]9;4;3;0\x07\x1b]9;9;C:\\\x1b\\",
            b"\x1b]777;notify;Codex;Approval needed\x1b\\\x1b]0;title\x07",
        ] {
            scanner.feed(chunk, |event| match event {
                PtyScanEvent::Alert(alert) => found.push(alert),
                PtyScanEvent::WorkingDirectory(cwd) => cwds.push(cwd),
                other => panic!("unexpected {other:?}"),
            });
        }
        assert_eq!(cwds, vec![PathBuf::from("C:\\")]);
        assert_eq!(
            found,
            vec![
                TerminalAlert {
                    title: None,
                    body: "Agent turn complete".to_owned(),
                },
                TerminalAlert {
                    title: Some("Codex".to_owned()),
                    body: "Approval needed".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn scans_shell_marks_and_win32_input_mode_across_reads() {
        let mut scanner = PtyOutputScanner::default();
        let mut found = Vec::new();
        for chunk in [
            // ConPTY's startup request, split mid-parameter.
            &b"\x1b[?90"[..],
            b"01h\x1b[?1004h\x1b]133;A\x07$ ",
            b"\x1b]133;B\x07ls\r\n\x1b]633;C\x07out\x1b]133;D;2\x1b\\",
            b"\x1b]133;D\x07\x1b]133;A;aid=1\x07\x1b[?1004;9001l\x1b[9001h",
        ] {
            scanner.feed(chunk, |event| found.push(event));
        }
        assert_eq!(
            found,
            vec![
                PtyScanEvent::Win32InputMode(true),
                PtyScanEvent::ShellMark(ShellMark::PromptStart),
                PtyScanEvent::ShellMark(ShellMark::CommandStart),
                PtyScanEvent::ShellMark(ShellMark::CommandExecuted),
                PtyScanEvent::ShellMark(ShellMark::CommandFinished(Some(2))),
                PtyScanEvent::ShellMark(ShellMark::CommandFinished(None)),
                PtyScanEvent::ShellMark(ShellMark::PromptStart),
                // A private-mode list still matches; a non-private 9001 does not.
                PtyScanEvent::Win32InputMode(false),
            ]
        );
    }

    #[test]
    fn scanner_reconcile_clears_leaked_focus_mode_without_breaking_fish_or_conpty() {
        let new_term = || {
            let dirty = Arc::new(TerminalDamage::new(false));
            let (ui_tx, _ui_rx) = unbounded();
            let window_size = Arc::new(Mutex::new(WindowSize {
                num_cols: 80,
                num_lines: 24,
                cell_width: 8,
                cell_height: 18,
            }));
            let proxy = TerminalEventProxy {
                replaying: Arc::new(AtomicBool::new(false)),
                dirty,
                sender: Arc::new(OnceLock::new()),
                ui_events: ui_tx,
                wake: None,
                window_size,
                reply_colors: TerminalReplyColors::new(Theme::dark()),
            };
            Term::new(
                Config::default(),
                &TerminalDimensions {
                    columns: 80,
                    rows: 24,
                },
                proxy,
            )
        };

        let mut term = new_term();
        let mut parser: alacritty_terminal::vte::ansi::Processor =
            alacritty_terminal::vte::ansi::Processor::new();
        let mut scanner = PtyOutputScanner::default();

        // Foreground command enables 1004h and exits without 1004l -> cleared at prompt.
        let crash_stream = b"\x1b]133;A\x07$ \x1b]133;B\x07tui\r\n\x1b]133;C\x07\x1b[?1004h\x1b]133;D;137\x07\x1b]133;A\x07$ ";
        scanner.feed(crash_stream, |_| {});
        parser.advance(&mut term, crash_stream);
        scanner.reconcile_focus_mode(&mut parser, &mut term);
        assert!(!term.mode().contains(TermMode::FOCUS_IN_OUT));

        // Fish enables 1004h after 133;D;0 and before 133;A -> preserved.
        let fish_prompt = b"\x1b]133;D;0\x07\x1b[?1004h\x1b]133;A\x07> ";
        scanner.feed(fish_prompt, |_| {});
        parser.advance(&mut term, fish_prompt);
        scanner.reconcile_focus_mode(&mut parser, &mut term);
        assert!(term.mode().contains(TermMode::FOCUS_IN_OUT));

        // ConPTY enables 1004h at startup before any command -> preserved.
        let mut conpty_term = new_term();
        let mut conpty_parser: alacritty_terminal::vte::ansi::Processor =
            alacritty_terminal::vte::ansi::Processor::new();
        let mut conpty_scanner = PtyOutputScanner::default();
        let conpty_stream =
            b"\x1b[?9001h\x1b[?1004h\x1b]133;A\x07$ \x1b]133;C\x07out\x1b]133;D;1\x07\x1b]133;A\x07$ ";
        conpty_scanner.feed(conpty_stream, |_| {});
        conpty_parser.advance(&mut conpty_term, conpty_stream);
        conpty_scanner.reconcile_focus_mode(&mut conpty_parser, &mut conpty_term);
        assert!(conpty_term.mode().contains(TermMode::FOCUS_IN_OUT));

        // Alternate-screen exit clears leaked 1004h without OSC 133, including
        // long >32-byte CSI ? parameter lists, while preserving ConPTY and Fish.
        for (enter, exit) in [
            (&b"\x1b[?1004h\x1b[?1049h"[..], &b"\x1b[?1049l"[..]),
            (&b"\x1b[?1049;1004h"[..], &b"\x1b[?1049l"[..]),
            (&b"\x1b[?1047;1004h"[..], &b"\x1b[?1047l"[..]),
            (&b"\x1b[?47;1004h"[..], &b"\x1b[?47l"[..]),
            (
                &b"\x1b[?1049;25;1000;1002;1003;1006;2004;1004h"[..],
                &b"\x1b[?1049l"[..],
            ),
        ] {
            let mut alt_term = new_term();
            let mut alt_parser: alacritty_terminal::vte::ansi::Processor =
                alacritty_terminal::vte::ansi::Processor::new();
            let mut alt_scanner = PtyOutputScanner::default();
            let mut events = Vec::new();
            alt_scanner.feed(enter, |event| events.push(event));
            alt_parser.advance(&mut alt_term, enter);
            alt_scanner.reconcile_focus_mode(&mut alt_parser, &mut alt_term);
            assert!(alt_term.mode().contains(TermMode::FOCUS_IN_OUT));

            alt_scanner.feed(exit, |event| events.push(event));
            alt_parser.advance(&mut alt_term, exit);
            alt_scanner.reconcile_focus_mode(&mut alt_parser, &mut alt_term);
            assert!(!alt_term.mode().contains(TermMode::FOCUS_IN_OUT));
            assert!(events.contains(&PtyScanEvent::ClearFocusMode));

            alt_scanner.feed(fish_prompt, |_| {});
            alt_parser.advance(&mut alt_term, fish_prompt);
            alt_scanner.reconcile_focus_mode(&mut alt_parser, &mut alt_term);
            assert!(alt_term.mode().contains(TermMode::FOCUS_IN_OUT));
        }

        let mut conpty_events = Vec::new();
        conpty_scanner.feed(b"\x1b[?1049hfull\x1b[?1049l", |event| {
            conpty_events.push(event);
        });
        conpty_parser.advance(&mut conpty_term, b"\x1b[?1049hfull\x1b[?1049l");
        conpty_scanner.reconcile_focus_mode(&mut conpty_parser, &mut conpty_term);
        assert!(conpty_term.mode().contains(TermMode::FOCUS_IN_OUT));
        assert!(!conpty_events.contains(&PtyScanEvent::ClearFocusMode));
    }

    /// App shortcuts must not swallow keys the shell needs (Escape for vim,
    /// Ctrl-L, Ctrl-[), while deliberate app chords keep working in the pane.
    #[test]
    fn terminal_shields_shell_keys_from_app_shortcuts() {
        actions!(terminal_shield_test, [AppWide, Kept, TerminalOnly]);
        let bindings = [
            KeyBinding::new("escape", AppWide, Some("Waku")),
            KeyBinding::new("secondary-c", AppWide, Some("Waku")),
            KeyBinding::new("ctrl-l", AppWide, None),
            KeyBinding::new("ctrl-[", AppWide, Some("Waku")),
            KeyBinding::new("ctrl-escape", AppWide, Some("Waku")),
            KeyBinding::new("ctrl-j", Kept, None),
            KeyBinding::new("ctrl-shift-e", AppWide, None),
            KeyBinding::new("secondary-,", AppWide, None),
            KeyBinding::new("alt-shift-left", TerminalOnly, Some("Terminal")),
            KeyBinding::new("escape", AppWide, Some("Browser")),
            KeyBinding::new("escape", AppWide, Some("Waku > TextInput")),
        ];
        let shielded = shell_keystroke_shields(&bindings, &[&Kept])
            .iter()
            .map(|binding| {
                assert!(is_no_action(binding.action()));
                binding.keystrokes()[0].inner().unparse()
            })
            .collect::<Vec<_>>();
        let mut expected = vec!["escape", "ctrl-l", "ctrl-[", "ctrl-escape"];
        // Cmd-C is the terminal's own copy on macOS; elsewhere Ctrl-C is SIGINT.
        expected.insert(
            1,
            if cfg!(target_os = "macos") {
                "cmd-c"
            } else {
                "ctrl-c"
            },
        );
        if cfg!(target_os = "macos") {
            // Ctrl-Shift-E is plain Ctrl-E to the shell, which owns it on macOS.
            expected.push("ctrl-shift-e");
        }
        assert_eq!(shielded, expected);
    }

    #[test]
    fn terminal_clipboard_shortcuts_match_platform_conventions() {
        let control = Modifiers {
            control: true,
            ..Default::default()
        };
        let control_shift = Modifiers {
            control: true,
            shift: true,
            ..Default::default()
        };
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        let command = Modifiers {
            platform: true,
            ..Default::default()
        };

        let ctrl_c = key("c", Some("c"), control);
        let ctrl_shift_c = key("c", Some("C"), control_shift);
        let cmd_c = key("c", Some("c"), command);
        let ctrl_insert = key("insert", None, control);
        let ctrl_v = key("v", Some("v"), control);
        let ctrl_shift_v = key("v", Some("V"), control_shift);
        let cmd_v = key("v", Some("v"), command);
        let shift_insert = key("insert", None, shift);

        assert!(!terminal_copy_shortcut_for(
            ClipboardPlatform::Linux,
            &ctrl_c,
            false
        ));
        assert!(terminal_copy_shortcut_for(
            ClipboardPlatform::Linux,
            &ctrl_c,
            true
        ));
        assert!(terminal_copy_shortcut_for(
            ClipboardPlatform::Linux,
            &ctrl_shift_c,
            false
        ));
        assert!(terminal_copy_shortcut_for(
            ClipboardPlatform::Linux,
            &ctrl_insert,
            false
        ));
        assert!(!terminal_paste_shortcut_for(
            ClipboardPlatform::Linux,
            &ctrl_v
        ));
        assert!(terminal_paste_shortcut_for(
            ClipboardPlatform::Linux,
            &ctrl_shift_v
        ));
        assert!(terminal_paste_shortcut_for(
            ClipboardPlatform::Linux,
            &shift_insert
        ));

        assert!(!terminal_copy_shortcut_for(
            ClipboardPlatform::Windows,
            &ctrl_c,
            false
        ));
        assert!(terminal_copy_shortcut_for(
            ClipboardPlatform::Windows,
            &ctrl_c,
            true
        ));
        assert!(terminal_copy_shortcut_for(
            ClipboardPlatform::Windows,
            &ctrl_insert,
            false
        ));
        assert!(terminal_paste_shortcut_for(
            ClipboardPlatform::Windows,
            &ctrl_v
        ));
        assert!(terminal_paste_shortcut_for(
            ClipboardPlatform::Windows,
            &ctrl_shift_v
        ));
        assert!(terminal_paste_shortcut_for(
            ClipboardPlatform::Windows,
            &shift_insert
        ));

        assert!(terminal_copy_shortcut_for(
            ClipboardPlatform::MacOs,
            &cmd_c,
            false
        ));
        assert!(!terminal_copy_shortcut_for(
            ClipboardPlatform::MacOs,
            &ctrl_c,
            true
        ));
        assert!(terminal_paste_shortcut_for(
            ClipboardPlatform::MacOs,
            &cmd_v
        ));
        assert!(!terminal_paste_shortcut_for(
            ClipboardPlatform::MacOs,
            &ctrl_v
        ));
    }

    #[test]
    fn wheel_reaches_mouse_reporting_and_alternate_screen_apps() {
        let plain = Modifiers::default();
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };

        assert_eq!(
            terminal_wheel_input(3, Some((0, 0)), &plain, TermMode::default()),
            None
        );
        assert_eq!(
            terminal_wheel_input(
                2,
                Some((4, 1)),
                &plain,
                TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE
            ),
            Some(b"\x1b[<64;5;2M\x1b[<64;5;2M".to_vec())
        );
        assert_eq!(
            terminal_wheel_input(-1, Some((0, 0)), &plain, TermMode::MOUSE_DRAG),
            Some(vec![0x1b, b'[', b'M', 32 + 65, 33, 33])
        );
        assert_eq!(
            terminal_wheel_input(
                -1,
                Some((100, 0)),
                &plain,
                TermMode::MOUSE_MOTION | TermMode::UTF8_MOUSE
            ),
            Some(vec![0x1b, b'[', b'M', 32 + 65, 0xC2, 0x85, 33])
        );
        assert_eq!(
            terminal_wheel_input(
                1,
                Some((0, 0)),
                &shift,
                TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE
            ),
            None
        );

        let alt_screen = TermMode::default() | TermMode::ALT_SCREEN;
        assert_eq!(
            terminal_wheel_input(-2, None, &plain, alt_screen),
            Some(b"\x1bOB\x1bOB".to_vec())
        );
        assert_eq!(
            terminal_wheel_input(1, None, &plain, TermMode::ALT_SCREEN),
            None
        );
    }

    #[test]
    fn mouse_clicks_and_drags_report_to_tuis_unless_shift_selects() {
        let plain = Modifiers::default();
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        let sgr_drag = TermMode::MOUSE_DRAG | TermMode::SGR_MOUSE;

        assert_eq!(
            terminal_mouse_button_input(0, true, (4, 1), &plain, TermMode::default()),
            None
        );
        assert_eq!(
            terminal_mouse_button_input(0, true, (4, 1), &plain, sgr_drag),
            Some(b"\x1b[<0;5;2M".to_vec())
        );
        assert_eq!(
            terminal_mouse_move_input(Some(0), (6, 2), &plain, sgr_drag),
            Some(b"\x1b[<32;7;3M".to_vec())
        );
        let sgr_any_motion = TermMode::MOUSE_MOTION | TermMode::SGR_MOUSE;
        assert_eq!(
            terminal_mouse_move_input(None, (6, 2), &plain, sgr_any_motion),
            Some(b"\x1b[<35;7;3M".to_vec())
        );
        // 1002 reports motion only while a button is held.
        assert_eq!(
            terminal_mouse_move_input(None, (6, 2), &plain, sgr_drag),
            None
        );
        assert_eq!(
            terminal_mouse_button_input(0, false, (6, 2), &plain, sgr_drag),
            Some(b"\x1b[<0;7;3m".to_vec())
        );
        // Legacy X10 release encodes button 3.
        assert_eq!(
            terminal_mouse_button_input(0, false, (0, 0), &plain, TermMode::MOUSE_REPORT_CLICK),
            Some(vec![0x1b, b'[', b'M', 32 + 3, 33, 33])
        );
        // Shift forces local selection instead of reporting to the TUI.
        assert_eq!(
            terminal_mouse_button_input(0, true, (4, 1), &shift, sgr_drag),
            None
        );
    }

    #[gpui::test]
    fn terminal_input_priority_and_metadata_batches(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let (view, _) = test_view_with_session(cx, 40, 6);
            view.update(cx, |view, cx| {
                let session = view.session.as_mut().unwrap();
                assert_eq!(session.dirty.next_interval(), Duration::from_millis(16));
                session.prepare_for_user_input();
                assert_eq!(session.dirty.next_interval(), Duration::from_millis(4));
                assert_eq!(session.dirty.next_interval(), Duration::from_millis(16));
                let (send, recv) = unbounded();
                session.ui_events = recv;
                for i in 0..101 {
                    send.send(TerminalUiEvent::Title(i.to_string())).unwrap();
                }
                send.send(TerminalUiEvent::Exited).unwrap();
                assert!(view.poll(cx));
                assert_eq!(view.title, "99");
                assert!(!view.exited);
                assert!(view.poll(cx));
                assert_eq!(view.title, "100");
                assert!(view.exited);
            });
        });
    }

    #[gpui::test]
    fn snapshot_tracks_wide_cursor_selection_scrollback_and_resize(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let (view, _) = test_view_with_session(cx, 20, 3);
            view.update(cx, |view, cx| {
                let theme = Theme::dark();
                let frame = |view: &TerminalView| {
                    let session = view.session.as_ref().unwrap();
                    session.take_dirty();
                    session.snapshot(theme, theme.selection, None, None)
                };
                feed_view(view, "中e\u{301}\r\nsecond\r\nthird\x1b[H".as_bytes());
                let first = frame(view);
                let solid = first.paint_rows(TerminalCursorStyle::Solid).next().unwrap();
                assert_eq!(solid.bg_rects[0].end_col, 2);
                assert_eq!(first.rows[0].batched_runs[1].text.as_ref(), "e\u{301}");
                feed_view(view, b"\x1b[3;1Hnew");
                let moved = frame(view);
                assert!(moved.rows[0].bg_rects.is_empty());
                assert!(Arc::ptr_eq(&first.rows[1], &moved.rows[1]));
                assert_eq!(moved.rows[2].batched_runs[0].text.as_ref(), "newrd");
                view.select_all(cx);
                let selected = frame(view);
                assert_eq!(selected.rows[1].bg_rects[0].color, theme.selection);
                view.session.as_ref().unwrap().prepare_for_user_input();
                assert!(frame(view).rows[1].bg_rects.is_empty());
                feed_view(view, b"\r\nfourth");
                let bottom = frame(view);
                assert_eq!(bottom.rows[0].batched_runs[0].text.as_ref(), "second");
                view.session.as_ref().unwrap().scroll_display(Scroll::Top);
                let top = frame(view);
                assert_eq!((top.history_size, top.display_offset), (1, 1));
                assert_eq!(top.rows[0].batched_runs[0].text.as_ref(), "中");
                view.session.as_mut().unwrap().resize(30, 5, 8.);
                assert_eq!(frame(view).rows.len(), 5);
            });
        });
    }

    #[test]
    fn snapshot_cache_reuses_clean_frames_and_invalidates_on_dirty_or_style_change() {
        let (sender, _written) = unbounded();
        let dirty = Arc::new(TerminalDamage::new(true));
        let (ui_tx, ui_events) = unbounded();
        let window_size = Arc::new(Mutex::new(WindowSize {
            num_cols: 20,
            num_lines: 4,
            cell_width: 8,
            cell_height: 18,
        }));
        let reply_colors = TerminalReplyColors::new(Theme::dark());
        let proxy = TerminalEventProxy {
            replaying: Arc::new(AtomicBool::new(false)),
            dirty: dirty.clone(),
            sender: Arc::new(OnceLock::new()),
            ui_events: ui_tx,
            wake: None,
            window_size: window_size.clone(),
            reply_colors: reply_colors.clone(),
        };
        let session = TerminalSession {
            term: Arc::new(FairMutex::new(Term::new(
                Config::default(),
                &TerminalDimensions {
                    columns: 20,
                    rows: 4,
                },
                proxy,
            ))),
            sender: PtyInput::Test(sender),
            dirty,
            snapshot_dirty: AtomicBool::new(true),
            cached_snapshot: Mutex::new(None),
            ui_events,
            window_size,
            grid_size: (20, 4),
            reply_colors,
            url_regex: RegexSearch::new(TERMINAL_LINK_REGEX).unwrap(),
        };
        let theme = Theme::dark();
        assert!(session.take_dirty());

        let first = session.snapshot(theme, theme.selection, None, None);
        let second = session.snapshot(theme, theme.selection, None, None);
        assert!(Arc::ptr_eq(&first, &second));
        let solid = first.paint_rows(TerminalCursorStyle::Solid).next().unwrap();
        let hidden = first
            .paint_rows(TerminalCursorStyle::Hidden)
            .next()
            .unwrap();
        assert_ne!(solid.bg_rects, hidden.bg_rects);

        let mut parser: alacritty_terminal::vte::ansi::Processor = Default::default();
        parser.advance(&mut *session.term.lock(), b"progress");
        session.dirty.mark_grid_changed();
        assert!(session.take_dirty());
        let busy = session.term.lock();
        let stale = session.snapshot(theme, theme.selection, None, None);
        assert!(Arc::ptr_eq(&first, &stale));
        drop(busy);
        let rebuilt = session.snapshot(theme, theme.selection, None, None);
        assert!(!Arc::ptr_eq(&first.rows[0], &rebuilt.rows[0]));
        assert_eq!(rebuilt.rows[0].batched_runs[0].text.as_ref(), "progress");
        for row in 1..4 {
            assert!(Arc::ptr_eq(&first.rows[row], &rebuilt.rows[row]));
        }
        let light = Theme::light();
        let restyled = session.snapshot(light, light.selection, None, None);
        assert!(!Arc::ptr_eq(&rebuilt.rows[1], &restyled.rows[1]));
    }

    #[test]
    fn wraps_bracketed_paste_only_when_requested() {
        assert_eq!(
            bracketed_paste("hello", TermMode::BRACKETED_PASTE),
            b"\x1b[200~hello\x1b[201~"
        );
        assert_eq!(bracketed_paste("hello", TermMode::empty()), b"hello");
    }

    #[test]
    fn cursor_blinks_while_focused_and_outlines_when_unfocused() {
        assert_eq!(
            terminal_cursor_style(false, false),
            TerminalCursorStyle::Outline
        );
        assert_eq!(
            terminal_cursor_style(false, true),
            TerminalCursorStyle::Outline
        );
        assert_eq!(
            terminal_cursor_style(true, false),
            TerminalCursorStyle::Hidden
        );
        assert_eq!(
            terminal_cursor_style(true, true),
            TerminalCursorStyle::Solid
        );
    }

    #[test]
    fn maps_pointer_positions_into_scrollback_grid_coordinates() {
        let bounds = Bounds::new(point(px(10.0), px(20.0)), size(px(72.0), px(64.0)));
        let position = point(
            px(10.0 + TERMINAL_CELL_WIDTH * 2.0 + 5.0),
            px(20.0 + TERMINAL_CELL_HEIGHT + 8.0),
        );

        assert_eq!(
            terminal_grid_point(bounds, position, TERMINAL_CELL_WIDTH, 10, 4, 3, false),
            Some((TerminalPoint::new(Line(-2), Column(2)), Side::Right))
        );
        assert_eq!(
            terminal_grid_point(
                bounds,
                point(px(0.0), px(0.0)),
                TERMINAL_CELL_WIDTH,
                10,
                4,
                3,
                false
            ),
            None
        );
    }

    #[test]
    fn clamps_selection_drags_to_the_terminal_grid_edges() {
        let bounds = Bounds::new(point(px(10.0), px(20.0)), size(px(72.0), px(64.0)));

        assert_eq!(
            terminal_grid_point(
                bounds,
                point(px(500.0), px(500.0)),
                TERMINAL_CELL_WIDTH,
                10,
                4,
                0,
                true
            ),
            Some((TerminalPoint::new(Line(3), Column(9)), Side::Right))
        );
        assert_eq!(
            terminal_grid_point(
                bounds,
                point(px(-50.0), px(-50.0)),
                TERMINAL_CELL_WIDTH,
                10,
                4,
                3,
                true
            ),
            Some((TerminalPoint::new(Line(-3), Column(0)), Side::Left))
        );
    }

    #[test]
    fn pasted_bmp_is_re_encoded_as_png() {
        let mut bmp = Vec::new();
        image::RgbImage::from_pixel(2, 2, image::Rgb([200, 30, 30]))
            .write_to(&mut std::io::Cursor::new(&mut bmp), image::ImageFormat::Bmp)
            .unwrap();
        let (format, bytes) = paste_image_as_png(ImageFormat::Bmp, bmp);
        assert_eq!(format, ImageFormat::Png);
        assert!(bytes.starts_with(b"\x89PNG"));

        let (format, bytes) = paste_image_as_png(ImageFormat::Bmp, b"not an image".to_vec());
        assert_eq!(format, ImageFormat::Bmp, "undecodable bytes pass through");
        assert_eq!(bytes, b"not an image");
    }

    #[test]
    fn copied_files_and_directories_upload_and_missing_paths_are_skipped() {
        assert_eq!(
            image_format_for_path(Path::new("shot.PNG")),
            Some(ImageFormat::Png)
        );
        assert_eq!(
            image_format_for_path(Path::new("a/b.jpeg")),
            Some(ImageFormat::Jpeg)
        );
        assert_eq!(image_format_for_path(Path::new("notes.txt")), None);
        assert_eq!(image_format_for_path(Path::new("Makefile")), None);

        let dir =
            std::env::temp_dir().join(format!("waku-paste-test-{}", uuid::Uuid::new_v4().simple()));
        let nested_dir = dir.join("nested");
        std::fs::create_dir_all(&nested_dir).unwrap();
        let image = dir.join("shot.png");
        let mut png = Vec::new();
        image::RgbImage::from_pixel(1, 1, image::Rgb([0, 0, 0]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&image, &png).unwrap();
        let text = dir.join("notes.txt");
        std::fs::write(&text, "hi").unwrap();
        std::fs::write(nested_dir.join("inside.txt"), "nested").unwrap();
        let missing = dir.join("gone.png");

        // The local launcher stands in for the daemon upload: same sorting.
        let uploaded = upload_pasted_paths(
            TerminalLauncher::Local,
            vec![image, text.clone(), nested_dir.clone(), missing],
        );
        assert_eq!(uploaded.paths.len(), 3);
        assert_eq!(std::fs::read(&uploaded.paths[0]).unwrap(), png);
        assert_eq!(uploaded.paths[1], text);
        assert_eq!(uploaded.paths[2], nested_dir);
        assert_eq!(uploaded.skipped, 1);
        let _ = std::fs::remove_file(&uploaded.paths[0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quotes_terminal_paths_only_when_needed() {
        let clean_path = PathBuf::from("/tmp/waku-paste-20261020.png");
        assert_eq!(
            shell_quote_path(&clean_path),
            "/tmp/waku-paste-20261020.png"
        );

        let space_posix = PathBuf::from("/Users/alice/my images/photo.png");
        assert_eq!(
            shell_quote_path(&space_posix),
            "'/Users/alice/my images/photo.png'"
        );

        let quoted_posix = PathBuf::from("/tmp/bob's photo.png");
        assert_eq!(
            shell_quote_path(&quoted_posix),
            "'/tmp/bob'\\''s photo.png'"
        );

        let relative_with_spaces = PathBuf::from("dir with spaces/file.png");
        assert_eq!(
            shell_quote_path_for_target(&relative_with_spaces, false),
            "'dir with spaces/file.png'"
        );
        assert_eq!(
            shell_quote_path_for_target(&relative_with_spaces, true),
            "\"dir with spaces/file.png\""
        );
    }

    #[test]
    fn extracts_terminal_paste_content_with_correct_priority() {
        // Text-only clipboard
        let text_item = ClipboardItem::new_string("echo hello".to_string());
        assert_eq!(
            extract_terminal_paste_content(&text_item),
            Some(TerminalPasteContent::Text("echo hello".into()))
        );
        assert!(clipboard_has_paste_content(&text_item));

        // Image clipboard
        let image = Image {
            format: ImageFormat::Png,
            bytes: vec![137, 80, 78, 71],
            id: 1,
        };
        let image_item = ClipboardItem::new_image(&image);
        assert_eq!(
            extract_terminal_paste_content(&image_item),
            Some(TerminalPasteContent::Image {
                format: ImageFormat::Png,
                bytes: vec![137, 80, 78, 71],
            })
        );
        assert!(clipboard_has_paste_content(&image_item));

        // External paths clipboard
        let paths = ExternalPaths(vec![PathBuf::from("/tmp/file.png")].into());
        let paths_item = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(paths.clone())],
        };
        assert_eq!(
            extract_terminal_paste_content(&paths_item),
            Some(TerminalPasteContent::Paths(vec![PathBuf::from(
                "/tmp/file.png"
            )]))
        );
        assert!(clipboard_has_paste_content(&paths_item));

        // Dual-format media clipboard (e.g. Windows Explorer copied image): prefer paths.
        let dual_media_item = ClipboardItem {
            entries: vec![
                ClipboardEntry::Image(image.clone()),
                ClipboardEntry::ExternalPaths(paths.clone()),
            ],
        };
        assert_eq!(
            extract_terminal_paste_content(&dual_media_item),
            Some(TerminalPasteContent::Paths(vec![PathBuf::from(
                "/tmp/file.png"
            )]))
        );

        // Text-first clipboard keeps text priority even if an image entry follows.
        let text_first_item = ClipboardItem {
            entries: vec![
                ClipboardEntry::from("prefer text".to_string()),
                ClipboardEntry::Image(image),
            ],
        };
        assert_eq!(
            extract_terminal_paste_content(&text_first_item),
            Some(TerminalPasteContent::Text("prefer text".into()))
        );

        // Empty clipboard
        let empty_item = ClipboardItem { entries: vec![] };
        assert_eq!(extract_terminal_paste_content(&empty_item), None);
        assert!(!clipboard_has_paste_content(&empty_item));
    }

    #[test]
    fn bottom_panel_chords_accept_windows_folded_symbols() {
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        let alt_shift = Modifiers {
            alt: true,
            shift: true,
            ..Default::default()
        };
        // gpui_windows reports shift+= as "+" and shift+- as "_" with the
        // shift flag cleared; those must still split there. Other platforms
        // keep the shift flag, so an unshifted "+"/"_" is real shell input.
        let folded_right = cfg!(windows).then_some(PaneChord::SplitRight);
        let folded_down = cfg!(windows).then_some(PaneChord::SplitDown);
        assert_eq!(
            bottom_panel_pane_chord(&key("+", Some("+"), alt)),
            folded_right
        );
        assert_eq!(
            bottom_panel_pane_chord(&key("_", Some("_"), alt)),
            folded_down
        );
        // The unshifted keys stay with the shell.
        assert_eq!(bottom_panel_pane_chord(&key("=", Some("="), alt)), None);
        assert_eq!(bottom_panel_pane_chord(&key("-", Some("-"), alt)), None);
        // Platforms that keep the shift flag report the unshifted key.
        assert_eq!(
            bottom_panel_pane_chord(&key("=", Some("+"), alt_shift)),
            Some(PaneChord::SplitRight)
        );
        assert_eq!(
            bottom_panel_pane_chord(&key("-", Some("_"), alt_shift)),
            Some(PaneChord::SplitDown)
        );
    }

    #[test]
    fn bottom_panel_chords_cover_split_close_and_resize() {
        let ctrl_shift = Modifiers {
            control: true,
            shift: true,
            ..Default::default()
        };
        let ctrl_alt_shift = Modifiers {
            control: true,
            alt: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            bottom_panel_pane_chord(&key("d", Some("d"), ctrl_shift)),
            Some(PaneChord::SplitRight)
        );
        assert_eq!(
            bottom_panel_pane_chord(&key("d", Some("d"), ctrl_alt_shift)),
            Some(PaneChord::SplitDown)
        );
        assert_eq!(
            bottom_panel_pane_chord(&key("w", None, ctrl_shift)),
            Some(PaneChord::ClosePane)
        );

        let alt_shift = Modifiers {
            alt: true,
            shift: true,
            ..Default::default()
        };
        for (name, chord) in [
            ("left", PaneChord::ResizeLeft),
            ("right", PaneChord::ResizeRight),
            ("up", PaneChord::ResizeUp),
            ("down", PaneChord::ResizeDown),
        ] {
            assert_eq!(
                bottom_panel_pane_chord(&key(name, None, alt_shift)),
                Some(chord)
            );
        }
        // Alt+arrow without shift belongs to the shell.
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        assert_eq!(bottom_panel_pane_chord(&key("left", None, alt)), None);
    }

    #[test]
    fn pane_chord_keymap_sources_match_the_chord_recognizer() {
        // Every binding `pane_chord_bindings` registers must be a keystroke
        // the keydown fallback recognizes as the same chord, so the two
        // dispatch paths cannot drift apart.
        for (source, chord) in PANE_CHORD_SOURCES {
            let keystroke =
                Keystroke::parse(source).unwrap_or_else(|error| panic!("{source:?}: {error}"));
            assert_eq!(
                bottom_panel_pane_chord(&keystroke),
                Some(*chord),
                "{source}"
            );
        }
        for (source, chord) in [
            ("alt-+", PaneChord::SplitRight),
            ("alt-_", PaneChord::SplitDown),
        ] {
            let keystroke =
                Keystroke::parse(source).unwrap_or_else(|error| panic!("{source:?}: {error}"));
            assert_eq!(
                bottom_panel_pane_chord(&keystroke),
                cfg!(windows).then_some(chord),
                "{source}"
            );
        }
        // And every binding lands on the terminal pane key context.
        for binding in pane_chord_bindings() {
            let context = binding
                .predicate()
                .expect("pane chord bindings are context-scoped");
            assert!(
                context.eval(&[KeyContext::parse(TERMINAL_PANE_CONTEXT).expect("valid context")])
            );
        }
    }

    #[test]
    fn wide_characters_do_not_emit_trailing_spacer_spaces_in_snapshot() {
        let (sender, _written) = unbounded();
        let dirty = Arc::new(TerminalDamage::new(true));
        let (ui_tx, ui_events) = unbounded();
        let window_size = Arc::new(Mutex::new(WindowSize {
            num_cols: 10,
            num_lines: 2,
            cell_width: 8,
            cell_height: 18,
        }));
        let reply_colors = TerminalReplyColors::new(Theme::dark());
        let proxy = TerminalEventProxy {
            replaying: Arc::new(AtomicBool::new(false)),
            dirty: dirty.clone(),
            sender: Arc::new(OnceLock::new()),
            ui_events: ui_tx,
            wake: None,
            window_size: window_size.clone(),
            reply_colors: reply_colors.clone(),
        };
        let session = TerminalSession {
            term: Arc::new(FairMutex::new(Term::new(
                Config::default(),
                &TerminalDimensions {
                    columns: 10,
                    rows: 2,
                },
                proxy,
            ))),
            sender: PtyInput::Test(sender),
            dirty,
            snapshot_dirty: AtomicBool::new(true),
            cached_snapshot: Mutex::new(None),
            ui_events,
            window_size,
            grid_size: (10, 2),
            reply_colors,
            url_regex: RegexSearch::new(TERMINAL_LINK_REGEX).unwrap(),
        };
        {
            let mut term = session.term.lock();
            let mut processor: Processor = Processor::new();
            processor.advance(&mut *term, "中文ok".as_bytes());
        }
        let theme = Theme::dark();
        let snapshot = session.snapshot(theme, theme.selection, None, None);
        // "中文" occupies columns 0..4, "ok" columns 4..6. Each wide character
        // is its own run so the renderer can advance it by two cells, "ok"
        // shares one run, and the four trailing blank columns emit no text.
        let runs: Vec<(usize, &str)> = snapshot
            .rows
            .iter()
            .flat_map(|row| &row.batched_runs)
            .map(|run| (run.start_col, run.text.as_ref()))
            .collect();
        assert_eq!(runs, vec![(0, "中"), (2, "文"), (4, "ok")]);
    }

    #[test]
    fn osc_scanner_recovers_when_unclosed_osc_is_followed_by_another_osc() {
        let mut scanner = PtyOutputScanner::default();
        let mut found = Vec::new();
        let mut cwds = Vec::new();
        scanner.feed(
            b"\x1b]0;unclosed\x1b]9;Recovered alert\x07\x1b]7;file://localhost/tmp/work\x1b\\",
            |event| match event {
                PtyScanEvent::Alert(alert) => found.push(alert),
                PtyScanEvent::WorkingDirectory(cwd) => cwds.push(cwd),
                other => panic!("unexpected {other:?}"),
            },
        );
        assert_eq!(
            found,
            vec![TerminalAlert {
                title: None,
                body: "Recovered alert".to_owned(),
            }]
        );
        assert_eq!(cwds.len(), 1);
        assert!(cwds[0].to_string_lossy().ends_with("work"));
    }

    #[test]
    fn detects_windows_backslash_paths_and_computes_cjk_ime_columns() {
        let content = "error in src\\terminal.rs:42:8 here";
        let term = parse_terminal(content.as_bytes());
        assert_eq!(
            plain_link_value(&term, terminal_point_for(content, "terminal")),
            Some("src\\terminal.rs:42:8".to_owned())
        );
        assert!(lexical_path::has_drive_prefix("C:\\Users\\waku\\main.rs"));
        assert!(lexical_path::has_drive_prefix("d:/work/main.rs"));
        assert!(!lexical_path::has_drive_prefix("https://example.com"));

        assert_eq!(utf16_prefix_columns("你好a", 0), 0);
        assert_eq!(utf16_prefix_columns("你好a", 1), 2);
        assert_eq!(utf16_prefix_columns("你好a", 2), 4);
        assert_eq!(utf16_prefix_columns("你好a", 3), 5);
    }

    #[test]
    fn bracketed_paste_strips_injected_escape_sequences() {
        assert_eq!(
            bracketed_paste(
                "safe\r\n\x1b[201~; rm -rf /\x1b[200~\u{009b}31m",
                TermMode::BRACKETED_PASTE
            ),
            b"\x1b[200~safe\n; rm -rf /[200~31m\x1b[201~"
        );
        assert_eq!(
            bracketed_paste("one\r\ntwo\nthree", TermMode::empty()),
            b"one\rtwo\rthree"
        );
    }

    #[test]
    fn utf8_byte_chunks_keep_multibyte_characters_intact() {
        let text = "你好世界abc你好".to_owned();
        let chunks = utf8_byte_chunks(text.as_bytes(), 5);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(std::str::from_utf8(chunk).is_ok());
            assert!(chunk.len() <= 5);
        }
        let reassembled = chunks.concat();
        assert_eq!(reassembled, text.as_bytes());
    }

    #[gpui::test]
    fn terminal_paste_chunks_large_payloads_and_rejects_oversized_text(
        cx: &mut gpui::TestAppContext,
    ) {
        let notices: Rc<std::cell::RefCell<Vec<String>>> = Rc::default();
        let sink = notices.clone();
        let cx = cx.add_empty_window();
        let (view, written) = cx.update(|_, cx| {
            let (sender, written) = unbounded();
            let dirty = Arc::new(TerminalDamage::new(false));
            let (ui_tx, ui_events) = unbounded();
            let window_size = Arc::new(Mutex::new(WindowSize {
                num_cols: 40,
                num_lines: 8,
                cell_width: 8,
                cell_height: 18,
            }));
            let reply_colors = TerminalReplyColors::new(Theme::dark());
            let proxy = TerminalEventProxy {
                replaying: Arc::new(AtomicBool::new(false)),
                dirty: dirty.clone(),
                sender: Arc::new(OnceLock::new()),
                ui_events: ui_tx,
                wake: None,
                window_size: window_size.clone(),
                reply_colors: reply_colors.clone(),
            };
            let view = cx.new(|cx| TerminalView {
                session: Some(TerminalSession {
                    term: Arc::new(FairMutex::new(Term::new(
                        Config::default(),
                        &TerminalDimensions {
                            columns: 40,
                            rows: 8,
                        },
                        proxy,
                    ))),
                    sender: PtyInput::Test(sender),
                    dirty,
                    snapshot_dirty: AtomicBool::new(true),
                    cached_snapshot: Mutex::new(None),
                    ui_events,
                    window_size,
                    grid_size: (40, 8),
                    reply_colors,
                    url_regex: RegexSearch::new(TERMINAL_LINK_REGEX).unwrap(),
                }),
                launcher: TerminalLauncher::Local,
                remote_closed: Arc::new(AtomicBool::new(false)),
                fallback_cwd: None,
                persistent_id: uuid::Uuid::new_v4(),
                error: None,
                focus_handle: cx.focus_handle(),
                working_directory: PathBuf::new(),
                title: String::new(),
                custom_title: false,
                exited: false,
                terminating: false,
                pending_paste: None,
                reconnecting: false,
                scroll_accumulator: 0.0,
                panel_width: 320.0,
                panel_height: Some(160.0),
                measured_cell_width: Some(8.0),
                scrollbar_state: ScrollbarState::new(),
                grid_bounds: Rc::new(Cell::new(None)),
                cursor_position: None,
                composition: None,
                selection_phase: SelectionPhase::Idle,
                copy_on_select: true,
                mouse_reported_cell: None,
                mouse_motion_cell: None,
                hovered_link: None,
                kitty_reported_keys: HashSet::new(),
                cursor_blink: cx.new(|_| TerminalCursorBlink::new()),
                cursor_focus_tracking_started: false,
                focused: false,
                needs_attention: false,
                context_menu: ContextMenuHandle::new(cx),
                bottom_panel_tabs: false,
                can_split: false,
                win32_input: false,
                win32_pressed_keys: HashMap::new(),
                command_focus_baseline: None,
                command_started: None,
                failed_exit_code: None,
                search: None,
                last_search_query: String::new(),
                _subscriptions: Vec::new(),
            });

            cx.subscribe(&view, move |_, event: &TerminalNotice, _| {
                sink.borrow_mut().push(event.0.clone());
            })
            .detach();

            (view, written)
        });

        cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                // Chunked paste across multi-byte boundary wraps only once.
                {
                    let session = view.session.as_ref().unwrap();
                    let mut term = session.term.lock();
                    let mut parser: alacritty_terminal::vte::ansi::Processor =
                        alacritty_terminal::vte::ansi::Processor::new();
                    parser.advance(&mut *term, b"\x1b[?2004h");
                }
                let unit = "你";
                let repeat_count = (TERMINAL_PASTE_CHUNK_BYTES / unit.len()) + 100;
                let large = unit.repeat(repeat_count);
                view.paste(large.clone(), cx);

                let mut chunks = Vec::new();
                while let Ok(chunk) = written.try_recv() {
                    assert!(std::str::from_utf8(&chunk).is_ok());
                    chunks.push(chunk);
                }
                assert!(chunks.len() >= 2);
                let combined: Vec<u8> = chunks.into_iter().flatten().collect();
                assert_eq!(combined, format!("\x1b[200~{large}\x1b[201~").into_bytes());

                // Oversized paste is rejected with a notice and writes nothing.
                let oversized = "a".repeat(MAX_TERMINAL_PASTE_BYTES + 1);
                view.paste(oversized, cx);
                assert!(written.try_recv().is_err());
            });
        });
        cx.run_until_parked();
        assert_eq!(notices.borrow().len(), 1);
        drop(view);
    }

    #[gpui::test]
    fn edit_menu_actions_copy_paste_and_select_all_when_terminal_is_focused(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(crate::theme::init);

        struct Harness {
            terminal: gpui::Entity<TerminalView>,
        }

        impl Render for Harness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.terminal.clone())
            }
        }

        let (sender, written) = unbounded();
        let (harness, cx) = cx.add_window_view(|_, cx| {
            let dirty = Arc::new(TerminalDamage::new(false));
            let (ui_tx, ui_events) = unbounded();
            let window_size = Arc::new(Mutex::new(WindowSize {
                num_cols: 40,
                num_lines: 8,
                cell_width: 8,
                cell_height: 18,
            }));
            let reply_colors = TerminalReplyColors::new(Theme::dark());
            let proxy = TerminalEventProxy {
                replaying: Arc::new(AtomicBool::new(false)),
                dirty: dirty.clone(),
                sender: Arc::new(OnceLock::new()),
                ui_events: ui_tx,
                wake: None,
                window_size: window_size.clone(),
                reply_colors: reply_colors.clone(),
            };
            let terminal = cx.new(|cx| TerminalView {
                session: Some(TerminalSession {
                    term: Arc::new(FairMutex::new(Term::new(
                        Config::default(),
                        &TerminalDimensions {
                            columns: 40,
                            rows: 8,
                        },
                        proxy,
                    ))),
                    sender: PtyInput::Test(sender),
                    dirty,
                    snapshot_dirty: AtomicBool::new(true),
                    cached_snapshot: Mutex::new(None),
                    ui_events,
                    window_size,
                    grid_size: (40, 8),
                    reply_colors,
                    url_regex: RegexSearch::new(TERMINAL_LINK_REGEX).unwrap(),
                }),
                launcher: TerminalLauncher::Local,
                remote_closed: Arc::new(AtomicBool::new(false)),
                fallback_cwd: None,
                persistent_id: uuid::Uuid::new_v4(),
                error: None,
                focus_handle: cx.focus_handle(),
                working_directory: PathBuf::new(),
                title: String::new(),
                custom_title: false,
                exited: false,
                terminating: false,
                pending_paste: None,
                reconnecting: false,
                scroll_accumulator: 0.0,
                panel_width: 320.0,
                panel_height: Some(160.0),
                measured_cell_width: Some(8.0),
                scrollbar_state: ScrollbarState::new(),
                grid_bounds: Rc::new(Cell::new(None)),
                cursor_position: None,
                composition: None,
                selection_phase: SelectionPhase::Idle,
                copy_on_select: true,
                mouse_reported_cell: None,
                mouse_motion_cell: None,
                hovered_link: None,
                kitty_reported_keys: HashSet::new(),
                cursor_blink: cx.new(|_| TerminalCursorBlink::new()),
                cursor_focus_tracking_started: false,
                focused: false,
                needs_attention: false,
                context_menu: ContextMenuHandle::new(cx),
                bottom_panel_tabs: false,
                can_split: false,
                win32_input: false,
                win32_pressed_keys: HashMap::new(),
                command_focus_baseline: None,
                command_started: None,
                failed_exit_code: None,
                search: None,
                last_search_query: String::new(),
                _subscriptions: Vec::new(),
            });
            Harness { terminal }
        });

        let terminal = cx.read_entity(&harness, |harness, _| harness.terminal.clone());
        cx.update(|window, cx| {
            let focus = terminal.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            let _ = window.draw(cx);

            assert!(window.is_action_available(&crate::input::Copy, cx));
            assert!(window.is_action_available(&crate::input::Paste, cx));
            assert!(window.is_action_available(&crate::input::SelectAll, cx));

            cx.write_to_clipboard(ClipboardItem::new_string("menu-paste".to_string()));
            window.dispatch_action(Box::new(crate::input::Paste), cx);
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            assert_eq!(written.try_recv().unwrap(), b"menu-paste");

            terminal.update(cx, |view, _| {
                let session = view.session.as_ref().unwrap();
                let mut term = session.term.lock();
                let mut parser: alacritty_terminal::vte::ansi::Processor =
                    alacritty_terminal::vte::ansi::Processor::new();
                parser.advance(&mut *term, b"hello-terminal");
            });
            window.dispatch_action(Box::new(crate::input::SelectAll), cx);
            window.dispatch_action(Box::new(crate::input::Copy), cx);
        });
        cx.run_until_parked();

        cx.update(|_, cx| {
            let copied = cx.read_from_clipboard().and_then(|item| item.text());
            assert_eq!(copied.as_deref().map(str::trim_end), Some("hello-terminal"));
        });
    }

    #[gpui::test]
    fn copy_on_select_copies_mouse_selections_without_clobbering_non_selections(
        cx: &mut gpui::TestAppContext,
    ) {
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            let (view, _written) = test_view_with_session(cx, 40, 6);
            let cell_pos = |col: usize, row: usize, right_half: bool| {
                let x_offset = if right_half { 6.0 } else { 1.0 };
                gpui::point(
                    px(10.0 + col as f32 * 8.0 + x_offset),
                    px(20.0 + row as f32 * TERMINAL_CELL_HEIGHT + 4.0),
                )
            };

            view.update(cx, |view, cx| {
                view.grid_bounds.set(Some(Bounds::new(
                    gpui::point(px(10.0), px(20.0)),
                    gpui::size(px(320.0), px(6.0 * TERMINAL_CELL_HEIGHT)),
                )));
                feed_view(view, b"alpha beta gamma\r\nsecond line");

                // 1. Drag-selecting copies on left mouse release and preserves the selection.
                view.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: cell_pos(0, 0, false),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
                view.on_mouse_move(
                    &MouseMoveEvent {
                        position: cell_pos(4, 0, true),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::none(),
                    },
                    window,
                    cx,
                );
                view.on_mouse_up(
                    &MouseUpEvent {
                        button: MouseButton::Left,
                        position: cell_pos(4, 0, true),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                    },
                    window,
                    cx,
                );
                assert_eq!(view.selected_text().as_deref(), Some("alpha"));
            });
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("alpha")
            );

            // 2. Right-clicking while text is selected must not overwrite the clipboard.
            cx.write_to_clipboard(ClipboardItem::new_string("external-clip".to_string()));
            view.update(cx, |view, cx| {
                view.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Right,
                        position: cell_pos(1, 0, false),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
                view.on_mouse_up(
                    &MouseUpEvent {
                        button: MouseButton::Right,
                        position: cell_pos(1, 0, false),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                    },
                    window,
                    cx,
                );
            });
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("external-clip")
            );

            // 3. A bare single click clears the selection without touching the clipboard.
            view.update(cx, |view, cx| {
                view.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: cell_pos(2, 0, false),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
                view.on_mouse_up(
                    &MouseUpEvent {
                        button: MouseButton::Left,
                        position: cell_pos(2, 0, false),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                    },
                    window,
                    cx,
                );
                assert!(view.selected_text().is_none());
            });
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("external-clip")
            );

            // 4. Double-click selects a word and copies it on release.
            view.update(cx, |view, cx| {
                view.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: cell_pos(7, 0, false),
                        modifiers: Modifiers::none(),
                        click_count: 2,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
                view.on_mouse_up(
                    &MouseUpEvent {
                        button: MouseButton::Left,
                        position: cell_pos(7, 0, false),
                        modifiers: Modifiers::none(),
                        click_count: 2,
                    },
                    window,
                    cx,
                );
            });
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("beta")
            );

            // 5. Shift+click extends the existing selection and copies the updated range.
            view.update(cx, |view, cx| {
                view.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: cell_pos(15, 0, true),
                        modifiers: Modifiers::shift(),
                        click_count: 1,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
                view.on_mouse_up(
                    &MouseUpEvent {
                        button: MouseButton::Left,
                        position: cell_pos(15, 0, true),
                        modifiers: Modifiers::shift(),
                        click_count: 1,
                    },
                    window,
                    cx,
                );
            });
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("beta gamma")
            );

            // 6. Triple-click selects the whole line and copies it on release.
            view.update(cx, |view, cx| {
                view.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: cell_pos(2, 1, false),
                        modifiers: Modifiers::none(),
                        click_count: 3,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
                view.on_mouse_up(
                    &MouseUpEvent {
                        button: MouseButton::Left,
                        position: cell_pos(2, 1, false),
                        modifiers: Modifiers::none(),
                        click_count: 3,
                    },
                    window,
                    cx,
                );
            });
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref()
                    .map(str::trim_end),
                Some("second line")
            );

            // 7. Turning copy-on-select off leaves selection intact without updating the clipboard.
            cx.write_to_clipboard(ClipboardItem::new_string("keep-me".to_string()));
            view.update(cx, |view, cx| {
                view.set_copy_on_select(false);
                view.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: cell_pos(0, 0, false),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
                view.on_mouse_move(
                    &MouseMoveEvent {
                        position: cell_pos(4, 0, true),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::none(),
                    },
                    window,
                    cx,
                );
                view.on_mouse_up(
                    &MouseUpEvent {
                        button: MouseButton::Left,
                        position: cell_pos(4, 0, true),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                    },
                    window,
                    cx,
                );
                assert_eq!(view.selected_text().as_deref(), Some("alpha"));
            });
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("keep-me")
            );
        });
    }

    #[gpui::test]
    fn click_jitter_under_drag_threshold_does_not_select_or_clobber_clipboard(
        cx: &mut gpui::TestAppContext,
    ) {
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            let (view, written) = test_view_with_session(cx, 40, 6);
            cx.write_to_clipboard(ClipboardItem::new_string("keep-sentinel".to_string()));
            view.update(cx, |view, cx| {
                view.grid_bounds.set(Some(Bounds::new(
                    gpui::point(px(10.0), px(20.0)),
                    gpui::size(px(320.0), px(6.0 * TERMINAL_CELL_HEIGHT)),
                )));
                feed_view(view, b"alpha beta");

                // 1. Window-focusing click with 1.5px jitter inside cell 0 must not select "a".
                view.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: gpui::point(px(13.5), px(24.0)),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                        first_mouse: true,
                    },
                    window,
                    cx,
                );
                view.on_mouse_move(
                    &MouseMoveEvent {
                        position: gpui::point(px(15.0), px(24.0)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::none(),
                    },
                    window,
                    cx,
                );
                view.on_mouse_up(
                    &MouseUpEvent {
                        button: MouseButton::Left,
                        position: gpui::point(px(15.0), px(24.0)),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                    },
                    window,
                    cx,
                );
                assert!(view.selected_text().is_none());

                // 2. 1.5px jitter crossing a cell boundary must not select or turn Ctrl+C into Copy.
                view.on_mouse_down(
                    &MouseDownEvent {
                        button: MouseButton::Left,
                        position: gpui::point(px(17.5), px(24.0)),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                        first_mouse: false,
                    },
                    window,
                    cx,
                );
                view.on_mouse_move(
                    &MouseMoveEvent {
                        position: gpui::point(px(19.0), px(24.0)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::none(),
                    },
                    window,
                    cx,
                );
                view.on_mouse_up(
                    &MouseUpEvent {
                        button: MouseButton::Left,
                        position: gpui::point(px(19.0), px(24.0)),
                        modifiers: Modifiers::none(),
                        click_count: 1,
                    },
                    window,
                    cx,
                );
                assert!(view.selected_text().is_none());

                view.on_key_down(
                    &KeyDownEvent {
                        keystroke: key("c", None, Modifiers::control()),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
            });
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("keep-sentinel")
            );
            assert_eq!(written.try_recv().unwrap(), b"\x03");
        });
    }

    #[gpui::test]
    fn local_view_clears_leaked_focus_mode_when_command_finishes(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|_, cx| {
            let (view, _written) = test_view_with_session(cx, 30, 4);
            view.update(cx, |view, cx| {
                let ui = {
                    let (tx, rx) = unbounded();
                    view.session.as_mut().unwrap().ui_events = rx;
                    tx
                };
                ui.send(TerminalUiEvent::ShellMark(ShellMark::CommandExecuted))
                    .unwrap();
                view.poll(cx);
                feed_view(view, b"\x1b[?1004h");
                assert!(
                    view.session
                        .as_ref()
                        .unwrap()
                        .mode()
                        .contains(TermMode::FOCUS_IN_OUT)
                );

                ui.send(TerminalUiEvent::ShellMark(ShellMark::CommandFinished(
                    Some(130),
                )))
                .unwrap();
                view.poll(cx);
                assert!(
                    !view
                        .session
                        .as_ref()
                        .unwrap()
                        .mode()
                        .contains(TermMode::FOCUS_IN_OUT)
                );

                // ClearFocusMode clears leaked 1004h when win32_input is off, and
                // preserves it when win32_input is on.
                feed_view(view, b"\x1b[?1004h");
                ui.send(TerminalUiEvent::ClearFocusMode).unwrap();
                view.poll(cx);
                assert!(
                    !view
                        .session
                        .as_ref()
                        .unwrap()
                        .mode()
                        .contains(TermMode::FOCUS_IN_OUT)
                );

                ui.send(TerminalUiEvent::Win32InputMode(true)).unwrap();
                feed_view(view, b"\x1b[?1004h");
                ui.send(TerminalUiEvent::ClearFocusMode).unwrap();
                view.poll(cx);
                assert!(
                    view.session
                        .as_ref()
                        .unwrap()
                        .mode()
                        .contains(TermMode::FOCUS_IN_OUT)
                );
            });
        });
    }

    #[test]
    fn custom_box_and_block_glyphs_produce_subcell_rects_and_cjk_splits_batches() {
        let (sender, _written) = unbounded();
        let dirty = Arc::new(TerminalDamage::new(true));
        let (ui_tx, ui_events) = unbounded();
        let window_size = Arc::new(Mutex::new(WindowSize {
            num_cols: 10,
            num_lines: 2,
            cell_width: 8,
            cell_height: 18,
        }));
        let reply_colors = TerminalReplyColors::new(Theme::dark());
        let proxy = TerminalEventProxy {
            replaying: Arc::new(AtomicBool::new(false)),
            dirty: dirty.clone(),
            sender: Arc::new(OnceLock::new()),
            ui_events: ui_tx,
            wake: None,
            window_size: window_size.clone(),
            reply_colors: reply_colors.clone(),
        };
        let session = TerminalSession {
            term: Arc::new(FairMutex::new(Term::new(
                Config::default(),
                &TerminalDimensions {
                    columns: 10,
                    rows: 2,
                },
                proxy,
            ))),
            sender: PtyInput::Test(sender),
            dirty,
            snapshot_dirty: AtomicBool::new(true),
            cached_snapshot: Mutex::new(None),
            ui_events,
            window_size,
            grid_size: (10, 2),
            reply_colors,
            url_regex: RegexSearch::new(TERMINAL_LINK_REGEX).unwrap(),
        };
        {
            let mut term = session.term.lock();
            let mut processor: Processor = Processor::new();
            processor.advance(&mut *term, "中a█─".as_bytes());
        }
        let theme = Theme::dark();
        let snapshot = session.snapshot(theme, theme.selection, None, None);
        // '中' is at col 0, 'a' is anchored at col 2 (not shifted by '中' advance),
        // while '█' and '─' are rendered as subcell rects rather than text runs.
        assert_eq!(snapshot.rows[0].batched_runs.len(), 2);
        assert_eq!(snapshot.rows[0].batched_runs[0].start_col, 0);
        assert_eq!(snapshot.rows[0].batched_runs[0].text.as_ref(), "中");
        assert_eq!(snapshot.rows[0].batched_runs[1].start_col, 2);
        assert_eq!(snapshot.rows[0].batched_runs[1].text.as_ref(), "a");
        assert!(!snapshot.rows[0].block_rects.is_empty());
    }

    #[test]
    fn remote_terminal_respawns_after_daemon_restart_and_falls_back_missing_cwd() {
        let root =
            std::env::temp_dir().join(format!("waku-remote-term-recover-{}", uuid::Uuid::new_v4()));
        let workspace_dir = root.join("workspace");
        let missing_subdir = workspace_dir.join("deleted-worktree");
        std::fs::create_dir_all(&workspace_dir).unwrap();

        let opened_cwds = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let alive_terminals = Arc::new(Mutex::new(HashSet::<uuid::Uuid>::new()));

        let spawn_server =
            |opened_cwds: Arc<Mutex<Vec<PathBuf>>>,
             alive_terminals: Arc<Mutex<HashSet<uuid::Uuid>>>| {
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let address = listener.local_addr().unwrap().to_string();
                let stop = Arc::new(AtomicBool::new(false));
                let stop_server = stop.clone();
                let handle = std::thread::spawn(move || {
                    let _ = listener.set_nonblocking(true);
                    let mut workers = Vec::new();
                    while !stop_server.load(Ordering::Acquire) {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                let opened_cwds = opened_cwds.clone();
                                let alive_terminals = alive_terminals.clone();
                                let stop_conn = stop_server.clone();
                                workers.push(std::thread::spawn(move || {
                                let _ = stream.set_nonblocking(false);
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                                let mut ws = tungstenite::accept(stream).unwrap();
                                let _ = ws.read().unwrap();
                                let _ = ws.get_mut().set_read_timeout(Some(Duration::from_millis(50)));
                                ws.send(tungstenite::Message::Text(
                                    serde_json::to_string(&waku_protocol::ServerMessage::Hello {
                                        protocol_version: waku_protocol::PROTOCOL_VERSION,
                                        daemon_version: "test".into(),
                                    })
                                    .unwrap()
                                    .into(),
                                ))
                                .unwrap();
                                while !stop_conn.load(Ordering::Acquire) {
                                    match ws.read() {
                                        Ok(tungstenite::Message::Text(text)) => {
                                            let Ok(waku_protocol::ClientMessage::Request(request)) =
                                                serde_json::from_str(text.as_ref())
                                            else {
                                                continue;
                                            };
                                            let outcome = match request.command {
                                                waku_client::Command::OpenTerminal {
                                                    cwd, ..
                                                } => {
                                                    if cwd.is_dir() {
                                                        opened_cwds.lock().push(cwd);
                                                        alive_terminals
                                                            .lock()
                                                            .insert(request.session_id);
                                                        waku_protocol::ResponseOutcome::Ok {
                                                            payload:
                                                                waku_protocol::ResponsePayload::Ack,
                                                        }
                                                    } else {
                                                        waku_protocol::ResponseOutcome::Error {
                                                            error: waku_protocol::RpcError {
                                                                message: format!(
                                                                    "terminal working directory does not exist: {}",
                                                                    cwd.display()
                                                                ),
                                                            },
                                                        }
                                                    }
                                                }
                                                waku_client::Command::AttachTerminal { .. } => {
                                                    if alive_terminals
                                                        .lock()
                                                        .contains(&request.session_id)
                                                    {
                                                        waku_protocol::ResponseOutcome::Ok {
                                                            payload: waku_protocol::ResponsePayload::TerminalOutput {
                                                                snapshot: waku_protocol::TerminalOutput {
                                                                    offset: 0,
                                                                    reset: true,
                                                                    rows: 24,
                                                                    cols: 80,
                                                                    exited: false,
                                                                    data: Vec::new(),
                                                                },
                                                            },
                                                        }
                                                    } else {
                                                        waku_protocol::ResponseOutcome::Error {
                                                            error: waku_protocol::RpcError {
                                                                message: "terminal session is no longer available; start a new terminal".into(),
                                                            },
                                                        }
                                                    }
                                                }
                                                _ => waku_protocol::ResponseOutcome::Ok {
                                                    payload: waku_protocol::ResponsePayload::Ack,
                                                },
                                            };
                                            if !request.request_id.is_nil() {
                                                let _ = ws.send(tungstenite::Message::Text(
                                                    serde_json::to_string(
                                                        &waku_protocol::ServerMessage::Response {
                                                            request_id: request.request_id,
                                                            outcome,
                                                        },
                                                    )
                                                    .unwrap()
                                                    .into(),
                                                ));
                                            }
                                        }
                                        Ok(tungstenite::Message::Close(_)) => break,
                                        Err(tungstenite::Error::Io(ref err))
                                            if matches!(
                                                err.kind(),
                                                std::io::ErrorKind::WouldBlock
                                                    | std::io::ErrorKind::TimedOut
                                            ) || (cfg!(windows) && err.raw_os_error() == Some(997)) =>
                                        {
                                            std::thread::sleep(Duration::from_millis(5));
                                        }
                                        Err(_) => break,
                                        _ => {}
                                    }
                                }
                            }));
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                std::thread::sleep(Duration::from_millis(10));
                            }
                            Err(_) => break,
                        }
                    }
                    for worker in workers {
                        let _ = worker.join();
                    }
                });
                (address, stop, handle)
            };

        let (address, stop_server, server) =
            spawn_server(opened_cwds.clone(), alive_terminals.clone());
        let supervisor = waku_client::DaemonSupervisor::connect(&address, "tok".into()).unwrap();

        let dirty = Arc::new(TerminalDamage::new(false));
        let (ui_tx, ui_rx) = unbounded();
        let (wake_tx, _wake_rx) = smol::channel::bounded(8);
        let sender_slot = Arc::new(OnceLock::new());
        let replaying = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let window_size = WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 8,
            cell_height: 18,
        };
        let reply_colors = TerminalReplyColors::new(Theme::dark());
        let proxy = TerminalEventProxy {
            replaying: replaying.clone(),
            dirty: dirty.clone(),
            sender: sender_slot.clone(),
            ui_events: ui_tx.clone(),
            wake: Some(wake_tx.clone()),
            window_size: Arc::new(Mutex::new(window_size)),
            reply_colors: reply_colors.clone(),
        };
        let term = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &TerminalDimensions {
                columns: 80,
                rows: 24,
            },
            proxy,
        )));

        let id = uuid::Uuid::new_v4();
        let remote = RemoteTerminal::open(
            supervisor.clone(),
            id,
            true,
            &missing_subdir,
            Some(workspace_dir.clone()),
            window_size,
            term,
            dirty,
            ui_tx,
            wake_tx,
            sender_slot,
            replaying,
            reply_colors,
            closed.clone(),
        )
        .unwrap();

        assert_eq!(opened_cwds.lock().as_slice(), &[workspace_dir.clone()]);
        assert!(matches!(
            ui_rx.recv_timeout(Duration::from_secs(2)),
            Ok(TerminalUiEvent::WorkingDirectory(path)) if path == workspace_dir
        ));

        // Simulate a daemon restart: wipe server-side PTY state and drop the
        // client socket so DaemonSupervisor reconnects to the same listener.
        alive_terminals.lock().clear();
        supervisor.client().disconnect();

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while opened_cwds.lock().len() < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "remote terminal did not respawn after daemon restart"
            );
            while let Ok(event) = ui_rx.try_recv() {
                if let TerminalUiEvent::Failed(message) = event {
                    panic!("unexpected terminal failure: {message}");
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        assert_eq!(
            opened_cwds.lock().as_slice(),
            &[workspace_dir.clone(), workspace_dir.clone()]
        );

        closed.store(true, Ordering::Release);
        remote.detach();
        supervisor.client().disconnect();
        drop(supervisor);
        stop_server.store(true, Ordering::Release);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn remote_terminal_flushes_unfinished_updates_and_recovers_a_quiet_tail() {
        use base64::Engine as _;
        use waku_protocol::{ClientMessage, SequencedEvent, ServerMessage, WireEvent};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let id = uuid::Uuid::new_v4();
        let (advance, next) = unbounded();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            let send = |socket: &mut tungstenite::WebSocket<std::net::TcpStream>,
                        message: ServerMessage| {
                socket
                    .send(tungstenite::Message::Text(
                        serde_json::to_string(&message).unwrap().into(),
                    ))
                    .unwrap();
            };
            socket.read().unwrap();
            send(
                &mut socket,
                ServerMessage::Hello {
                    protocol_version: waku_protocol::PROTOCOL_VERSION,
                    daemon_version: "test".into(),
                },
            );
            let ClientMessage::Request(request) =
                serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap()
            else {
                panic!()
            };
            send(
                &mut socket,
                ServerMessage::Response {
                    request_id: request.request_id,
                    outcome: waku_protocol::ResponseOutcome::Ok {
                        payload: waku_protocol::ResponsePayload::Ack,
                    },
                },
            );
            let mut sequence = 0;
            let mut event = |event| {
                sequence += 1;
                ServerMessage::Event(SequencedEvent {
                    session_id: id,
                    runtime_id: id,
                    epoch: id,
                    sequence,
                    event,
                })
            };
            let mut output = |bytes: &[u8], offset| {
                event(WireEvent::new(
                    "terminalOutput",
                    serde_json::json!({
                        "data": base64::engine::general_purpose::STANDARD.encode(bytes), "offset": offset,
                    }),
                ))
            };
            let first = b"\x1b[?2026hfirst";
            send(&mut socket, output(first, first.len()));
            next.recv_timeout(Duration::from_secs(3)).unwrap();

            // No more live output follows the gap until the client has
            // recovered the prompt from the daemon's replay window.
            let end = first.len() + 1;
            send(&mut socket, output(b"", end));
            let ClientMessage::Request(attach) =
                serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap()
            else {
                panic!()
            };
            assert!(
                matches!(attach.command, waku_client::Command::AttachTerminal {after: Some(n), ..} if n == first.len() as u64)
            );
            send(
                &mut socket,
                ServerMessage::Response {
                    request_id: attach.request_id,
                    outcome: waku_protocol::ResponseOutcome::Ok {
                        payload: waku_protocol::ResponsePayload::TerminalOutput {
                            snapshot: waku_protocol::TerminalOutput {
                                offset: end as u64,
                                reset: false,
                                rows: 24,
                                cols: 80,
                                exited: false,
                                data: b">".to_vec(),
                            },
                        },
                    },
                },
            );
            next.recv_timeout(Duration::from_secs(3)).unwrap();
            let last = b"\x1b[?2026hlast";
            send(&mut socket, output(last, end + last.len()));
            send(
                &mut socket,
                event(WireEvent::new("terminalExited", serde_json::Value::Null)),
            );
            let _ = next.recv_timeout(Duration::from_secs(3));
            let _ = socket.close(None);
        });
        let supervisor = waku_client::DaemonSupervisor::connect(&address, "tok".into()).unwrap();
        let (wake, wakes) = smol::channel::bounded(1);
        let session = TerminalSession::new(
            &std::env::temp_dir(),
            None,
            80,
            24,
            TerminalLauncher::Daemon(supervisor),
            TerminalReplyColors::new(Theme::dark()),
            (id, true),
            Arc::new(AtomicBool::new(false)),
            wake,
        )
        .unwrap();
        for column in [5, 6] {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if wakes.try_recv().is_ok()
                    && session.term.lock().grid().cursor.point.column.0 == column
                {
                    break;
                }
                assert!(Instant::now() < deadline, "no redraw for column {column}");
                std::thread::sleep(Duration::from_millis(5));
            }
            advance.send(()).unwrap();
        }
        assert!(matches!(
            session.ui_events.recv_timeout(Duration::from_secs(2)),
            Ok(TerminalUiEvent::Exited)
        ));
        let line = session.term.lock().grid()[Line(0)][..Column(10)]
            .iter()
            .map(|cell| cell.c)
            .collect::<String>();
        assert_eq!(line, "first>last");
        advance.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn remote_terminal_syncs_palette_to_daemon_and_suppresses_client_color_replies() {
        let root = std::env::temp_dir().join(format!(
            "waku-remote-terminal-colors-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();

        let recorded_open_colors = Arc::new(Mutex::new(Vec::<
            Option<waku_protocol::TerminalThemeColors>,
        >::new()));
        let recorded_attach_colors = Arc::new(Mutex::new(Vec::<
            Option<waku_protocol::TerminalThemeColors>,
        >::new()));
        let recorded_set_colors =
            Arc::new(Mutex::new(Vec::<waku_protocol::TerminalThemeColors>::new()));
        let recorded_writes = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_server = stop.clone();
        let open_colors_srv = recorded_open_colors.clone();
        let attach_colors_srv = recorded_attach_colors.clone();
        let set_colors_srv = recorded_set_colors.clone();
        let (allow_attach, attach_gate) = crossbeam_channel::bounded::<()>(1);
        let writes_srv = recorded_writes.clone();
        let server = std::thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            let mut workers = Vec::new();
            while !stop_server.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let open_colors_srv = open_colors_srv.clone();
                        let attach_colors_srv = attach_colors_srv.clone();
                        let set_colors_srv = set_colors_srv.clone();
                        let writes_srv = writes_srv.clone();
                        let attach_gate = attach_gate.clone();
                        let stop_conn = stop_server.clone();
                        workers.push(std::thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let mut ws = tungstenite::accept(stream).unwrap();
                            let _ = ws.read().unwrap();
                            let _ = ws.get_mut().set_read_timeout(Some(Duration::from_millis(50)));
                            ws.send(tungstenite::Message::Text(
                                serde_json::to_string(&waku_protocol::ServerMessage::Hello {
                                    protocol_version: waku_protocol::PROTOCOL_VERSION,
                                    daemon_version: "test".into(),
                                })
                                .unwrap()
                                .into(),
                            ))
                            .unwrap();
                            while !stop_conn.load(Ordering::Acquire) {
                                match ws.read() {
                                    Ok(tungstenite::Message::Text(text)) => {
                                        let Ok(waku_protocol::ClientMessage::Request(request)) =
                                            serde_json::from_str(text.as_ref())
                                        else {
                                            continue;
                                        };
                                        let outcome = match request.command {
                                            waku_client::Command::OpenTerminal { colors, .. } => {
                                                open_colors_srv.lock().push(colors);
                                                waku_protocol::ResponseOutcome::Ok {
                                                    payload: waku_protocol::ResponsePayload::Ack,
                                                }
                                            }
                                            waku_client::Command::AttachTerminal { colors, .. } => {
                                                attach_colors_srv.lock().push(colors);
                                                attach_gate.recv_timeout(Duration::from_secs(10)).unwrap();
                                                waku_protocol::ResponseOutcome::Ok {
                                                    payload: waku_protocol::ResponsePayload::TerminalOutput {
                                                        snapshot: waku_protocol::TerminalOutput {
                                                            offset: 0,
                                                            reset: true,
                                                            rows: 24,
                                                            cols: 80,
                                                            exited: false,
                                                            data: Vec::new(),
                                                        },
                                                    },
                                                }
                                            }
                                            waku_client::Command::SetTerminalColors { colors } => {
                                                set_colors_srv.lock().push(colors);
                                                waku_protocol::ResponseOutcome::Ok {
                                                    payload: waku_protocol::ResponsePayload::Ack,
                                                }
                                            }
                                            waku_client::Command::WriteTerminal { data } => {
                                                writes_srv.lock().push(data);
                                                waku_protocol::ResponseOutcome::Ok {
                                                    payload: waku_protocol::ResponsePayload::Ack,
                                                }
                                            }
                                            _ => waku_protocol::ResponseOutcome::Ok {
                                                payload: waku_protocol::ResponsePayload::Ack,
                                            },
                                        };
                                        if !request.request_id.is_nil() {
                                            let _ = ws.send(tungstenite::Message::Text(
                                                serde_json::to_string(
                                                    &waku_protocol::ServerMessage::Response {
                                                        request_id: request.request_id,
                                                        outcome,
                                                    },
                                                )
                                                .unwrap()
                                                .into(),
                                            ));
                                        }
                                    }
                                    Ok(tungstenite::Message::Close(_)) => break,
                                    Err(tungstenite::Error::Io(ref err))
                                        if matches!(
                                            err.kind(),
                                            std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::TimedOut
                                        ) || (cfg!(windows) && err.raw_os_error() == Some(997)) =>
                                    {
                                        std::thread::sleep(Duration::from_millis(5));
                                    }
                                    Err(_) => break,
                                    _ => {}
                                }
                            }
                        }));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            for worker in workers {
                let _ = worker.join();
            }
        });

        let supervisor = waku_client::DaemonSupervisor::connect(&address, "tok".into()).unwrap();
        let dirty = Arc::new(TerminalDamage::new(false));
        let (ui_tx, _ui_rx) = unbounded();
        let (wake_tx, _wake_rx) = smol::channel::bounded(8);
        let sender_slot = Arc::new(OnceLock::new());
        let replaying = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let window_size = WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 8,
            cell_height: 18,
        };
        let reply_colors = TerminalReplyColors::new(Theme::dark());
        let proxy = TerminalEventProxy {
            replaying: replaying.clone(),
            dirty: dirty.clone(),
            sender: sender_slot.clone(),
            ui_events: ui_tx.clone(),
            wake: Some(wake_tx.clone()),
            window_size: Arc::new(Mutex::new(window_size)),
            reply_colors: reply_colors.clone(),
        };
        let term = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &TerminalDimensions {
                columns: 80,
                rows: 24,
            },
            proxy.clone(),
        )));

        let id = uuid::Uuid::new_v4();
        let remote = RemoteTerminal::open(
            supervisor.clone(),
            id,
            true,
            &root,
            None,
            window_size,
            term,
            dirty,
            ui_tx,
            wake_tx,
            sender_slot,
            replaying,
            reply_colors.clone(),
            closed.clone(),
        )
        .unwrap();

        let dark_colors = waku_protocol::TerminalThemeColors::default();
        assert_eq!(recorded_open_colors.lock().as_slice(), &[Some(dark_colors)]);

        // Client-side OSC 10/11 queries on a remote PTY must not write back
        // over the network; the daemon already answered locally.
        proxy.send_event(Event::ColorRequest(
            NamedColor::Background as usize,
            Arc::new(|color: Rgb| {
                format!(
                    "\x1b]11;rgb:{:02x}{:02x}/{:02x}{:02x}/{:02x}{:02x}\x1b\\",
                    color.r, color.r, color.g, color.g, color.b, color.b
                )
            }),
        ));

        let light_colors = reply_colors.store(&Theme::light()).unwrap();
        remote.set_colors(light_colors);

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while recorded_set_colors.lock().is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "SetTerminalColors was not delivered to daemon"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(recorded_set_colors.lock().as_slice(), &[light_colors]);
        // SetTerminalColors arrived through the same ordered transport, so any
        // erroneous WriteTerminal from ColorRequest would have arrived first.
        assert!(
            recorded_writes.lock().is_empty(),
            "remote TerminalEventProxy must not send client-side ColorRequest replies"
        );

        // Reconnect sends the updated light colors on AttachTerminal.
        supervisor.client().disconnect();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while recorded_attach_colors.lock().is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "AttachTerminal was not sent after reconnect"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!remote.write(b"not attached".to_vec()));
        allow_attach.send(()).unwrap();
        while remote.input_client().is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "attachment did not complete"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            recorded_attach_colors.lock().as_slice(),
            &[Some(light_colors)]
        );

        closed.store(true, Ordering::Release);
        remote.detach();
        supervisor.client().disconnect();
        drop(supervisor);
        stop.store(true, Ordering::Release);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }
}
