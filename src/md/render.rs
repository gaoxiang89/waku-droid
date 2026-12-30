//! [`BlockTree`] → GPUI elements.
//!
//! Two properties drive every decision here.
//!
//! **One shaped element per block.** A paragraph becomes a single
//! [`StyledText`] over one flat string with `TextRun`s for its inline styles —
//! not one element per line, and not an element per styled span. Layout cost
//! per block is therefore one measured-layout node and one `shape_text` call,
//! which GPUI's line-layout cache reuses verbatim across frames when the text
//! and wrap width are unchanged.
//! Math paragraphs use one measured element with retained native glyph layouts
//! and cached formula images (see [`math_text`]); ordinary prose stays on the
//! StyledText path.
//!
//! **Color is paint, geometry is layout.** Syntax highlighting, inline-code
//! washes and the selection wash are all painted from geometry read back out of
//! the text's own [`TextLayout`], so none of them can change a row's measured
//! height. That is what lets a streaming code block colorize progressively
//! without ever reflowing, and what keeps the transcript's row measurements
//! stable while a selection is dragged across it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, BorderStyle, Bounds, ClipboardItem, CursorStyle, DispatchPhase, Font, FontStyle,
    FontWeight, Hsla, InteractiveText, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, SharedString, StrikethroughStyle,
    StyledText, TextLayout, TextRun, UnderlineStyle, Window, canvas, div, font, img, point,
    prelude::*, px, quad, relative, size,
};
use regex::Regex;

use super::highlight::{self, Lang, TokenClass};
use super::image_path::{self, ImageBase, ImagePath, ImageTarget};
use super::mend::PENDING_LINK_URL;
use super::mermaid;
use super::parser::{
    Block, CalloutKind, ImageItem, IncrementalParser, InlineRun, ListItem, TableAlign, TopBlock,
    anchor_map, runs_plain_text,
};
use super::selection::{
    CopySeparator, RegisteredText, SelectionRegistry, SelectionState, TextKey, line_range,
    word_range,
};
use super::veil::{RowVeil, apply_veil};
use crate::theme::Theme;
use crate::ui::menu::{ContextMenuHandle, context_menu};
use crate::ui::tooltip::Tooltip;

mod math_text;

/// Selection geometry: the laid-out text handle for one painted element.
#[derive(Clone)]
pub enum TextGeometry {
    Text(TextLayout),
    Math(math_text::Geometry),
}

impl TextGeometry {
    fn bounds(&self) -> Bounds<Pixels> {
        match self {
            Self::Text(layout) => layout.bounds(),
            Self::Math(layout) => layout.bounds(),
        }
    }

    fn index_for_position(&self, position: Point<Pixels>) -> Result<usize, usize> {
        match self {
            Self::Text(layout) => layout.index_for_position(position),
            Self::Math(layout) => layout.index_for_position(position),
        }
    }

    fn is_missing(&self) -> bool {
        match self {
            Self::Text(layout) => layout_missing(layout),
            Self::Math(layout) => layout.is_missing(),
        }
    }
}

/// The transcript's shared selection handles, specialised to real geometry.
pub type TranscriptSelection = SelectionState<TextGeometry>;

/// An optional app-owned override for clicked markdown links.
///
/// The markdown renderer stays unaware of projects and workspace surfaces;
/// callers that do have that context can intercept a link, while every other
/// markdown view continues to use GPUI's ordinary URL opener.
pub type LinkHandler = Rc<dyn Fn(&str, &mut Window, &mut gpui::App)>;

/// Turns a resolved image path into the source that reads its bytes from the
/// document's host. Like [`LinkHandler`], it keeps the renderer unaware of
/// daemons: a view without one shows file images as their caption.
pub type ImageLoader = Rc<dyn Fn(&ImagePath) -> gpui::ImageSource>;
pub type ImageHandler = Rc<dyn Fn(gpui::ImageSource, &mut Window, &mut gpui::App)>;

// ── Layout metrics ─────────────────────────────────────────────────────────
//
// Everything in this block participates in measurement, so these are the only
// numbers that can change a transcript row's height.

/// Paragraph and inline metrics for one text scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub text_size: f32,
    pub line_height: f32,
    pub code_text_size: f32,
    pub code_line_height: f32,
    /// Vertical gap between sibling blocks.
    pub block_gap: f32,
}

impl Metrics {
    /// Assistant response scale, matching the transcript's body text.
    pub const BODY: Self = Self {
        text_size: 14.0,
        line_height: 21.0,
        code_text_size: 13.0,
        code_line_height: 19.5,
        block_gap: 10.0,
    };

    /// User-message scale. Markdown blocks keep the bubble's established body
    /// geometry instead of making every existing plain prompt subtly reflow.
    pub const USER_MESSAGE: Self = Self {
        text_size: 14.5,
        line_height: 21.0,
        code_text_size: 13.0,
        code_line_height: 19.5,
        block_gap: 10.0,
    };

    /// Compact scale for reasoning, tool detail, and other secondary content.
    /// One notch under [`Metrics::BODY`], not a miniature: secondary reading
    /// text stays close to prose size and leans on color for its hierarchy.
    pub const COMPACT: Self = Self {
        text_size: 13.5,
        line_height: 19.5,
        code_text_size: 13.0,
        code_line_height: 19.5,
        block_gap: 7.0,
    };

    /// The UI and code font sizes the constants above were authored against.
    /// [`Metrics::scaled`] is the identity at these values, so the settings'
    /// defaults reproduce the authored transcript exactly.
    const AUTHORED_UI_FONT_SIZE: f32 = 14.0;
    const AUTHORED_CODE_FONT_SIZE: f32 = 13.0;

    /// These metrics rescaled to the user's font settings: prose follows the
    /// UI font size, code spans and blocks follow the code font size, and each
    /// surface keeps its authored proportions. Values land on half pixels so
    /// scaled text stays as crisp as the authored sizes.
    pub fn scaled(self, ui_font_size: f32, code_font_size: f32) -> Self {
        let ui = ui_font_size / Self::AUTHORED_UI_FONT_SIZE;
        let code = code_font_size / Self::AUTHORED_CODE_FONT_SIZE;
        let half = |value: f32| (value * 2.0).round() / 2.0;
        Self {
            text_size: half(self.text_size * ui),
            line_height: half(self.line_height * ui),
            code_text_size: half(self.code_text_size * code),
            code_line_height: half(self.code_line_height * code),
            block_gap: half(self.block_gap * ui),
        }
    }

    /// Document scale for a full-page reading surface: prose at the user's UI
    /// font size and code at the code font size, keeping [`Metrics::BODY`]'s
    /// proportions.
    pub fn document(text_size: f32, code_text_size: f32) -> Self {
        Self {
            text_size,
            line_height: (text_size * 1.55).round(),
            code_text_size,
            code_line_height: (code_text_size * 1.5).round(),
            block_gap: (text_size * 0.72).round(),
        }
    }
}

pub const SANS_FAMILY: &str = ".SystemUIFont";
/// The bundled mono face. "SF Mono" only exists on machines that installed it
/// with Xcode or Terminal, and silently falls back to the sans face when it
/// does not — which reads as proportional code.
pub const MONO_FAMILY: &str = "JetBrains Mono";

/// Inline-code wash geometry. Paint-only: the box overhangs the glyphs
/// horizontally and insets vertically inside the line box.
const CODE_WASH_RADIUS: f32 = 4.0;
const CODE_WASH_PAD_X: f32 = 2.5;
const CODE_WASH_INSET_Y: f32 = 1.5;

/// Heading scale relative to body text, by level.
fn heading_metrics(level: u8, metrics: &Metrics) -> (f32, f32, FontWeight) {
    let (scale, weight) = match level {
        1 => (1.45, FontWeight::BOLD),
        2 => (1.28, FontWeight::BOLD),
        3 => (1.14, FontWeight::SEMIBOLD),
        4 => (1.05, FontWeight::SEMIBOLD),
        _ => (1.0, FontWeight::SEMIBOLD),
    };
    let size = (metrics.text_size * scale).round();
    (size, (size * 1.42).round(), weight)
}

// ── Palette ────────────────────────────────────────────────────────────────

/// Colors for markdown paint, resolved once per render from the theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub text: Hsla,
    pub secondary: Hsla,
    pub tertiary: Hsla,
    pub ghost: Hsla,
    pub border: Hsla,
    pub inset: Hsla,
    pub overlay: Hsla,
    pub code_text: Hsla,
    pub code_wash: Hsla,
    pub selection: Hsla,
    pub search_match: Hsla,
    pub active_search_match: Hsla,
    pub accent: Hsla,
    pub info: Hsla,
    pub important: Hsla,
    pub warning: Hsla,
    pub added: Hsla,
    pub removed: Hsla,
    is_dark: bool,
}

impl Palette {
    pub fn from_theme(theme: &Theme) -> Self {
        let search_yellow = gpui::hsla(
            48.0 / 360.0,
            0.95,
            if theme.is_dark { 0.48 } else { 0.55 },
            1.0,
        );
        let active_search_orange = gpui::hsla(
            30.0 / 360.0,
            1.0,
            if theme.is_dark { 0.50 } else { 0.54 },
            1.0,
        );
        Self {
            text: theme.text,
            secondary: theme.text_secondary,
            tertiary: theme.text_tertiary,
            ghost: theme.text_ghost,
            border: theme.border,
            inset: theme.inset,
            overlay: theme.overlay,
            code_text: theme.code_text,
            code_wash: theme.code_wash,
            selection: theme.selection,
            search_match: search_yellow.opacity(if theme.is_dark { 0.18 } else { 0.20 }),
            active_search_match: active_search_orange.opacity(if theme.is_dark {
                0.78
            } else {
                0.70
            }),
            accent: theme.accent,
            info: theme.gauge,
            important: hue(theme.is_dark, 0xB28DF5, 0x7C3AED),
            warning: theme.warning,
            added: theme.success,
            removed: theme.danger,
            is_dark: theme.is_dark,
        }
    }

    pub fn is_dark(&self) -> bool {
        self.is_dark
    }

    /// Token colors. Deliberately restrained: three hues plus muted comments,
    /// so a code block still reads as part of a graphite transcript. Shared with
    /// the code editor, so both surfaces colour code identically.
    pub fn token(&self, class: TokenClass) -> Hsla {
        let dark = self.is_dark;
        match class {
            TokenClass::Keyword => hue(dark, 0xC98BC0, 0x9A4B92),
            TokenClass::Literal => hue(dark, 0xD9A05B, 0x9A6019),
            TokenClass::String => hue(dark, 0x94C08A, 0x3F7A36),
            TokenClass::Comment => self.ghost,
            TokenClass::Number => hue(dark, 0xD9A05B, 0x9A6019),
            TokenClass::Type => hue(dark, 0x8FB8D9, 0x2F6690),
            TokenClass::Function => hue(dark, 0x8FB8D9, 0x2F6690),
            TokenClass::Meta => self.tertiary,
            TokenClass::Added => self.added,
            TokenClass::Removed => self.removed,
        }
    }
}

fn hue(is_dark: bool, dark: u32, light: u32) -> Hsla {
    gpui::rgb(if is_dark { dark } else { light }).into()
}

// ── Flattened inline text ──────────────────────────────────────────────────

/// One block's inline content, ready to shape: a flat string, the `TextRun`s
/// that tile it exactly, plus the byte ranges that need paint-only decoration.
#[derive(Debug, Default)]
pub struct FlatText {
    pub text: SharedString,
    pub runs: Vec<TextRun>,
    pub links: Vec<(Range<usize>, String)>,
    pub code_ranges: Vec<Range<usize>>,
    pub kbd_ranges: Vec<Range<usize>>,
    pub math: Option<Rc<math_text::MathData>>,
    pub(crate) active_link: Rc<Cell<Option<usize>>>,
}

/// One literal find-in-page hit inside a shaped markdown text element.
///
/// `ordinal` is the same stable per-row element ordinal used by [`TextKey`],
/// so a search performed before an off-screen row is mounted can still point
/// at the exact range the renderer will paint after navigation reveals it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextSearchMatch {
    pub ordinal: usize,
    pub range: Range<usize>,
}

/// Paint-only search state for one markdown row. The match list is prepared
/// when the query changes; rendering only indexes the ranges for each visible
/// text element and never scans the message again on a frame.
#[derive(Clone)]
pub struct SearchHighlights {
    pub matches: Rc<Vec<TextSearchMatch>>,
    pub active: Option<TextSearchMatch>,
}

/// Flatten inline runs for shaping. Pure given the palette and base weight.
pub fn flatten(
    runs: &[InlineRun],
    palette: &Palette,
    base_weight: FontWeight,
    base_color: Hsla,
) -> FlatText {
    let mut text = String::new();
    let mut out: Vec<TextRun> = Vec::with_capacity(runs.len());
    let mut links: Vec<(Range<usize>, String)> = Vec::new();
    let mut code_ranges: Vec<Range<usize>> = Vec::new();
    let mut kbd_ranges: Vec<Range<usize>> = Vec::new();
    let mut math = Vec::new();

    for run in runs {
        if run.text.is_empty() {
            continue;
        }
        let start = text.len();
        text.push_str(&run.text);
        let end = text.len();
        if run.style.math {
            math.push(math_text::MathSpan {
                range: start..end,
                latex: std::sync::Arc::from(run.text.as_str()),
                display: false,
            });
        }

        let mut run_font = font(if run.style.code || run.style.kbd {
            MONO_FAMILY
        } else {
            SANS_FAMILY
        });
        run_font.weight = if run.style.bold {
            if base_weight < FontWeight::SEMIBOLD {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::BOLD
            }
        } else {
            base_weight
        };
        run_font.style = if run.style.italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        };

        if run.style.code && !run.style.kbd {
            // Merge neighbouring code runs so their washes form one box.
            match code_ranges.last_mut() {
                Some(range) if range.end == start => range.end = end,
                _ => code_ranges.push(start..end),
            }
        }
        if run.style.kbd {
            match kbd_ranges.last_mut() {
                Some(range) if range.end == start => range.end = end,
                _ => kbd_ranges.push(start..end),
            }
        }
        if let Some(url) = &run.style.link {
            // A still-streaming link keeps link styling — so the URL settling
            // changes nothing visually — but must not become clickable.
            if url != PENDING_LINK_URL {
                match links.last_mut() {
                    Some((range, last)) if range.end == start && last == url => range.end = end,
                    _ => links.push((start..end, url.clone())),
                }
            }
        }

        let color = if run.style.code || run.style.kbd {
            palette.code_text
        } else if run.style.sup && run.style.link.is_some() {
            palette.accent
        } else if run.style.sup || run.style.sub {
            palette.secondary
        } else {
            base_color
        };

        out.push(TextRun {
            len: run.text.len(),
            font: run_font,
            color,
            // Inline code's wash is painted as *rounded* quads by the canvas
            // underlay; a run background could only ever be a square box.
            background_color: None,
            underline: run.style.link.is_some().then_some(UnderlineStyle {
                color: Some(if run.style.sup {
                    palette.accent
                } else {
                    palette.tertiary
                }),
                thickness: px(1.0),
                wavy: false,
            }),
            strikethrough: run.style.strikethrough.then_some(StrikethroughStyle {
                thickness: px(1.0),
                color: Some(palette.tertiary),
            }),
        });
    }

    FlatText {
        text: text.into(),
        runs: out,
        links,
        code_ranges,
        kbd_ranges,
        math: (!math.is_empty()).then(|| Rc::new(math_text::MathData::new(math))),
        active_link: Rc::new(Cell::new(None)),
    }
}

/// A flat string with uniform styling, for non-markdown transcript text.
pub fn flatten_plain(
    text: impl Into<SharedString>,
    family: &'static str,
    weight: FontWeight,
    color: Hsla,
) -> FlatText {
    let text: SharedString = text.into();
    let mut run_font = font(family);
    run_font.weight = weight;
    let runs = if text.is_empty() {
        Vec::new()
    } else {
        vec![TextRun {
            len: text.len(),
            font: run_font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }]
    };
    FlatText {
        text,
        runs,
        links: Vec::new(),
        code_ranges: Vec::new(),
        kbd_ranges: Vec::new(),
        math: None,
        active_link: Rc::new(Cell::new(None)),
    }
}

// ── Per-message state ──────────────────────────────────────────────────────

/// Everything the renderer keeps between frames for one markdown body.
///
/// The flatten cache is keyed by element ordinal and pruned only back to the
/// parser's stable prefix, so a streamed delta rebuilds the final block's
/// elements and reuses every settled one.
pub struct MarkdownView {
    parser: IncrementalParser,
    /// Last `SharedString` passed to [`Self::set_shared_text`], enabling an
    /// O(1) pointer check on unchanged frames instead of a full-document diff.
    last_shared_source: Option<SharedString>,
    /// Heading slug and footnote `#fn-*` anchor map to top-level block index.
    anchors: HashMap<String, usize>,
    /// Mended replacement for the final block while streaming.
    tail: Vec<TopBlock>,
    flats: RefCell<HashMap<usize, Rc<FlatText>>>,
    /// First element ordinal belonging to the final block — the only block an
    /// append can change. Recorded during render, because only the renderer
    /// knows how many text elements each block expands into.
    volatile_from: Cell<usize>,
    /// Style the cached flats were built for. Colors live inside `TextRun`s, so
    /// a theme switch has to drop them or the transcript keeps painting the old
    /// palette.
    style: Cell<Option<(Palette, Metrics)>>,
    /// Per-element opacity spans for the live response. Text is committed to
    /// layout immediately; only these paint colors animate.
    veil: RefCell<RowVeil>,
    /// Code-block ordinals currently showing successful copy feedback. Kept
    /// outside the parsed/flattened caches so a three-second icon change never
    /// invalidates text shaping.
    copied_code_blocks: Rc<RefCell<HashMap<usize, u64>>>,
    /// Code-block ordinals toggled by the user to disable line wrapping.
    unwrapped_code_blocks: Rc<RefCell<HashSet<usize>>>,
    /// Mermaid-fence ordinals the user flipped to show their source.
    diagram_sources: Rc<RefCell<HashSet<usize>>>,
    /// `<details>` ordinals whose expanded state the user explicitly toggled.
    open_details: Rc<RefCell<HashMap<usize, bool>>>,
    streaming: Cell<bool>,
}

impl Default for MarkdownView {
    fn default() -> Self {
        Self::new()
    }
}

impl MarkdownView {
    pub fn new() -> Self {
        Self {
            parser: IncrementalParser::new(),
            last_shared_source: None,
            anchors: HashMap::new(),
            tail: Vec::new(),
            flats: RefCell::new(HashMap::new()),
            volatile_from: Cell::new(0),
            style: Cell::new(None),
            veil: RefCell::new(RowVeil::default()),
            copied_code_blocks: Rc::new(RefCell::new(HashMap::new())),
            unwrapped_code_blocks: Rc::new(RefCell::new(HashSet::new())),
            diagram_sources: Rc::new(RefCell::new(HashSet::new())),
            open_details: Rc::new(RefCell::new(HashMap::new())),
            streaming: Cell::new(false),
        }
    }

    /// A view attached to an already-streaming body. Its first rendered text
    /// becomes the full-opacity baseline; later appends fade normally.
    pub fn seeded() -> Self {
        let view = Self::new();
        *view.veil.borrow_mut() = RowVeil::seeded();
        view
    }

    /// Reattach an existing parsed view without animating text that arrived
    /// while its session was off screen.
    pub fn seed_streaming_baseline(&self) {
        *self.veil.borrow_mut() = RowVeil::seeded();
    }

    /// Point the view at `text`. `mend` closes hanging inline markers, which is
    /// wanted while a response streams and not once it has settled.
    /// Bytes of source this view retains. Parsed structures run to roughly
    /// seventeen times this, so it is the honest unit for bounding a cache.
    pub fn source_len(&self) -> usize {
        self.parser.text().len()
    }

    /// Fast-path update from a [`SharedString`]: skips full-document byte
    /// comparison when the backing buffer pointer and length are unchanged.
    /// Returns `true` when the parsed block tree changed.
    pub fn set_shared_text(&mut self, text: &SharedString, mend: bool) -> bool {
        if self.streaming.get() == mend
            && let Some(prev) = &self.last_shared_source
            && std::ptr::eq(prev.as_ptr(), text.as_ptr())
            && prev.len() == text.len()
        {
            return false;
        }
        let changed = self.set_text_inner(text.as_ref(), mend);
        self.last_shared_source = Some(text.clone());
        changed
    }

    pub fn set_text(&mut self, text: &str, mend: bool) {
        self.last_shared_source = None;
        self.set_text_inner(text, mend);
    }

    fn set_text_inner(&mut self, text: &str, mend: bool) -> bool {
        let was_streaming = self.streaming.replace(mend);
        if !mend && was_streaming {
            *self.veil.borrow_mut() = RowVeil::default();
        } else if mend && !was_streaming && !self.parser.text().is_empty() {
            // A completed body that starts streaming again already has a
            // rendered baseline. Do not make that history dissolve again.
            *self.veil.borrow_mut() = RowVeil::seeded();
        }
        let is_append =
            text.len() > self.parser.text().len() && text.starts_with(self.parser.text());
        let changed = self.parser.text() != text;
        let changed_from = if changed {
            let from = self.parser.set_text(text);
            self.anchors = anchor_map(&self.parser.tree().blocks);
            from
        } else {
            self.parser.display_tail_start()
        };
        // The mended display tail depends only on the source and the
        // streaming flag. Deriving it re-mends — and, with a hanging marker,
        // re-parses — the final block, and `set_text` runs for every visible
        // row on every frame, so a frame that changed neither input must not
        // pay for it.
        if changed || mend != was_streaming {
            let tail_start = self.parser.display_tail_start();
            let tail = if mend {
                self.parser.display_tail().unwrap_or_default()
            } else {
                Vec::new()
            };
            if changed || tail != self.tail {
                self.tail = tail;
                // Evict from whichever comes first: the first canonical block
                // the append/reset mutated (e.g. a GFM table absorbing a row)
                // or the mended display tail.
                let invalidated_block = changed_from.min(tail_start);
                let boundary = if changed && invalidated_block == 0 {
                    0
                } else {
                    self.volatile_from
                        .get()
                        .min(block_ordinal_base(invalidated_block))
                };
                self.flats
                    .borrow_mut()
                    .retain(|ordinal, _| *ordinal < boundary);
                self.diagram_sources
                    .borrow_mut()
                    .retain(|ordinal| *ordinal < boundary);
                // Pure appends preserve the ordinals of already-rendered
                // elements, so live wrap/fold toggles (including ones inside
                // the volatile tail block) survive streaming deltas. Only a
                // wholesale rewrite invalidates them.
                if !is_append {
                    self.unwrapped_code_blocks.borrow_mut().clear();
                    self.open_details.borrow_mut().clear();
                }
            }
            self.volatile_from.set(block_ordinal_base(tail_start));
        }
        changed
    }

    /// Number of top-level blocks in the current display tree.
    pub fn block_count(&self) -> usize {
        let all = &self.parser.tree().blocks;
        if self.tail.is_empty() {
            all.len()
        } else {
            self.parser.display_tail_start() + self.tail.len()
        }
    }

    /// Resolve a `#heading-slug` or `#fn-label` anchor to its top-level block index.
    pub fn anchor_block_index(&self, target: &str) -> Option<usize> {
        let slug = target.trim().strip_prefix('#').unwrap_or(target.trim());
        if slug.is_empty() {
            return None;
        }
        let decoded = image_path::percent_decode(slug);
        let lower = decoded.to_lowercase();
        self.anchors.get(&lower).copied().or_else(|| {
            self.anchors
                .get(&super::parser::heading_slug(&decoded))
                .copied()
        })
    }

    /// Search the already-parsed blocks without re-parsing the source.
    pub fn search_matches(&self, regex: &Regex, cap: usize) -> (Vec<TextSearchMatch>, bool) {
        let mut matches = Vec::new();
        for (block_ix, top) in self.parser.tree().blocks.iter().enumerate() {
            let mut ordinal = block_ordinal_base(block_ix);
            if search_block(&top.block, &mut ordinal, regex, cap, &mut matches) {
                return (matches, true);
            }
        }
        (matches, false)
    }

    /// Render one top-level block at `block_ix` for virtualized `list()` views.
    pub fn render_top_block<'a>(&'a self, block_ix: usize, ctx: &Ctx<'a>) -> Option<AnyElement> {
        let block = self.block_at(block_ix)?;
        self.sync_style(ctx.palette, &ctx.metrics);
        self.volatile_from
            .set(block_ordinal_base(self.parser.display_tail_start()));
        let ctx = ctx.with_cache(self);
        ctx.next_ordinal.set(block_ordinal_base(block_ix));
        let element = render_block(block, &ctx);
        let spaced = with_heading_space(block, block_ix == 0, element, &ctx);
        let is_last = block_ix + 1 == self.block_count();
        Some(
            div()
                .w_full()
                .min_w_0()
                .when(!is_last, |el| el.pb(px(ctx.metrics.block_gap)))
                .child(spaced)
                .into_any_element(),
        )
    }

    fn block_at(&self, index: usize) -> Option<&Block> {
        let all = &self.parser.tree().blocks;
        if self.tail.is_empty() {
            all.get(index).map(|top| &top.block)
        } else {
            let settled = self.parser.display_tail_start();
            if index < settled {
                all.get(index).map(|top| &top.block)
            } else {
                self.tail.get(index - settled).map(|top| &top.block)
            }
        }
    }

    pub fn is_fading(&self) -> bool {
        self.streaming.get() && self.veil.borrow().is_fading()
    }

    /// Drop cached flats if the style they were built for no longer applies.
    fn sync_style(&self, palette: &Palette, metrics: &Metrics) {
        let current = (*palette, *metrics);
        if self.style.get() != Some(current) {
            self.style.set(Some(current));
            self.flats.borrow_mut().clear();
        }
    }

    /// Flattened inline content for the element at `ordinal`, built on miss.
    fn flat(&self, ordinal: usize, build: impl FnOnce() -> FlatText) -> Rc<FlatText> {
        self.flats
            .borrow_mut()
            .entry(ordinal)
            .or_insert_with(|| Rc::new(build()))
            .clone()
    }

    /// Display blocks in document order: the settled prefix, then the mended
    /// tail when one is active.
    fn blocks(&self) -> impl Iterator<Item = &Block> + '_ {
        let all = &self.parser.tree().blocks;
        let settled = if self.tail.is_empty() {
            all.len()
        } else {
            self.parser.display_tail_start()
        };
        all[..settled]
            .iter()
            .chain(self.tail.iter())
            .map(|top| &top.block)
    }
}

// ── Render context ─────────────────────────────────────────────────────────

/// Everything a render pass needs, plus the element counter that assigns
/// document-ordered keys. Keys stay stable frame to frame as long as the block
/// structure does, which is what lets a selection survive scrolling.
pub struct Ctx<'a> {
    row: Rc<str>,
    palette: &'a Palette,
    metrics: Metrics,
    selection: TranscriptSelection,
    search: Option<SearchHighlights>,
    link_handler: Option<LinkHandler>,
    image_base: ImageBase,
    image_loader: Option<ImageLoader>,
    image_handler: Option<ImageHandler>,
    /// Cross-frame flatten cache, when this render has one to consult.
    cache: Option<&'a MarkdownView>,
    next_ordinal: Cell<usize>,
    /// Copy separator emitted before the next text element.
    next_separator: Cell<CopySeparator>,
    /// Nesting depth of the list and block quote being rendered.
    list_depth: Cell<usize>,
    quote_depth: Cell<usize>,
    /// Available logical width for adaptive layouts like tables.
    content_width: Option<f32>,
    animate_streaming: bool,
    math_enabled: bool,
    math_menu: Option<ContextMenuHandle>,
    wrap_math_menu: bool,
    now: Instant,
}

impl<'a> Ctx<'a> {
    pub fn new(
        row: impl Into<Rc<str>>,
        palette: &'a Palette,
        metrics: Metrics,
        selection: TranscriptSelection,
    ) -> Self {
        Self {
            row: row.into(),
            palette,
            metrics,
            selection,
            search: None,
            link_handler: None,
            image_base: ImageBase::default(),
            image_loader: None,
            image_handler: None,
            cache: None,
            next_ordinal: Cell::new(0),
            next_separator: Cell::new(CopySeparator::Paragraph),
            list_depth: Cell::new(0),
            quote_depth: Cell::new(0),
            content_width: None,
            animate_streaming: true,
            math_enabled: true,
            math_menu: None,
            wrap_math_menu: false,
            now: Instant::now(),
        }
    }

    pub fn selection(&self) -> &TranscriptSelection {
        &self.selection
    }

    pub fn with_content_width(mut self, width: f32) -> Self {
        self.content_width = Some(width.max(200.0));
        self
    }

    pub fn with_link_handler(mut self, handler: LinkHandler) -> Self {
        self.link_handler = Some(handler);
        self
    }

    pub fn with_image_handler(mut self, handler: ImageHandler) -> Self {
        self.image_handler = Some(handler);
        self
    }

    /// Load file images through `loader`, resolving relative paths against
    /// `base`.
    pub fn with_images(mut self, base: ImageBase, loader: ImageLoader) -> Self {
        self.image_base = base;
        self.image_loader = Some(loader);
        self
    }

    pub fn with_search_highlights(mut self, highlights: SearchHighlights) -> Self {
        self.search = Some(highlights);
        self
    }

    pub fn with_streaming_animation(mut self, animate: bool) -> Self {
        self.animate_streaming = animate;
        self
    }

    pub fn with_math_enabled(mut self, enabled: bool) -> Self {
        self.math_enabled = enabled;
        self
    }

    /// Contribute formula actions to an existing message menu.
    pub fn with_context_menu(mut self, menu: ContextMenuHandle) -> Self {
        self.math_menu = Some(menu);
        self.wrap_math_menu = false;
        self
    }

    /// Give a standalone Markdown surface its own formula context menu.
    pub fn with_math_context_menu(mut self, menu: ContextMenuHandle) -> Self {
        self.math_menu = Some(menu);
        self.wrap_math_menu = true;
        self
    }

    fn with_cache(&self, view: &'a MarkdownView) -> Self {
        Self {
            row: self.row.clone(),
            palette: self.palette,
            metrics: self.metrics,
            selection: self.selection.clone(),
            search: self.search.clone(),
            link_handler: self.link_handler.clone(),
            image_base: self.image_base.clone(),
            image_loader: self.image_loader.clone(),
            image_handler: self.image_handler.clone(),
            cache: Some(view),
            next_ordinal: Cell::new(self.next_ordinal.get()),
            next_separator: Cell::new(self.next_separator.get()),
            list_depth: Cell::new(self.list_depth.get()),
            quote_depth: Cell::new(self.quote_depth.get()),
            content_width: self.content_width,
            animate_streaming: self.animate_streaming,
            math_enabled: self.math_enabled,
            math_menu: self.math_menu.clone(),
            wrap_math_menu: self.wrap_math_menu,
            now: Instant::now(),
        }
    }

    fn next_key(&self) -> TextKey {
        let ordinal = self.next_ordinal.get();
        self.next_ordinal.set(ordinal + 1);
        TextKey::new(self.row.clone(), ordinal)
    }

    fn take_separator(&self) -> CopySeparator {
        self.next_separator.replace(CopySeparator::Newline)
    }

    /// Prose color at the current nesting: quoted text steps back a tone.
    fn prose_color(&self) -> Hsla {
        if self.quote_depth.get() > 0 {
            self.palette.secondary
        } else {
            self.palette.text
        }
    }

    /// Whether `ordinal` belongs to the block a streamed append can still change.
    fn is_volatile(&self, ordinal: usize) -> bool {
        self.cache
            .is_some_and(|view| view.streaming.get() && ordinal >= view.volatile_from.get())
    }

    /// Flatten through the cache when one is wired: a settled block reuses its
    /// string and `TextRun`s untouched, so an unchanged paragraph costs one
    /// `Rc` clone per frame instead of a fresh allocation.
    fn flat(&self, ordinal: usize, build: impl FnOnce() -> FlatText) -> Rc<FlatText> {
        match self.cache {
            Some(view) => view.flat(ordinal, build),
            None => Rc::new(build()),
        }
    }
}

// ── The shared text primitive ──────────────────────────────────────────────

/// One selectable, decorated text element.
///
/// The `canvas` underlay is an *earlier sibling* than the text, so GPUI paints
/// it first — underneath the glyphs — while the text's prepaint has already
/// filled in the shared [`TextLayout`]. That ordering is what lets a pure-paint
/// pass read real glyph geometry without a second layout pass.
#[allow(clippy::too_many_arguments)]
fn text_element_with_selection(
    flat: &FlatText,
    runs: Vec<TextRun>,
    key: TextKey,
    selection: TranscriptSelection,
    search: Option<SearchHighlights>,
    link_handler: Option<LinkHandler>,
    code_wash: Hsla,
    kbd_bg: Hsla,
    kbd_border: Hsla,
    accent: Hsla,
    selection_wash: Hsla,
    search_match_wash: Hsla,
    active_search_match_wash: Hsla,
    separator: CopySeparator,
) -> AnyElement {
    let styled = StyledText::new(flat.text.clone()).with_runs(runs);
    let layout = styled.layout().clone();
    let has_links = !flat.links.is_empty();

    let body: AnyElement = if !has_links {
        styled.into_any_element()
    } else {
        let (ranges, urls): (Vec<_>, Vec<_>) = flat.links.iter().cloned().unzip();
        let tooltip_links = flat.links.clone();
        let click_handler = link_handler.clone();
        let id = SharedString::from(format!("{}-t{}", key.row, key.index));
        InteractiveText::new(id, styled)
            .on_click(ranges, move |clicked, window, cx| {
                if let Some(url) = urls.get(clicked) {
                    if let Some(handler) = &click_handler {
                        handler(url, window, cx);
                    } else {
                        cx.open_url(url);
                    }
                }
            })
            .tooltip(move |index, window, cx| {
                tooltip_links
                    .iter()
                    .find(|(range, _)| range.contains(&index))
                    .map(|(_, url)| Tooltip::new(url.clone()).build(window, cx))
            })
            .into_any_element()
    };

    let underlay = canvas(|_, _, _| (), {
        let text = flat.text.clone();
        let code_ranges = flat.code_ranges.clone();
        let kbd_ranges = flat.kbd_ranges.clone();
        let links = flat.links.clone();
        let active_link = flat.active_link.clone();
        let layout = layout.clone();
        let key = key.clone();
        move |_, _, window, _| {
            for range in &code_ranges {
                for rect in range_rects(&layout, range, CODE_WASH_PAD_X, CODE_WASH_INSET_Y) {
                    window.paint_quad(quad(
                        rect,
                        px(CODE_WASH_RADIUS),
                        code_wash,
                        px(0.0),
                        gpui::transparent_black(),
                        BorderStyle::default(),
                    ));
                }
            }
            for range in &kbd_ranges {
                for rect in range_rects(&layout, range, CODE_WASH_PAD_X + 1.0, CODE_WASH_INSET_Y) {
                    window.paint_quad(quad(
                        rect,
                        px(CODE_WASH_RADIUS),
                        kbd_bg,
                        px(1.0),
                        kbd_border,
                        BorderStyle::default(),
                    ));
                }
            }
            if let Some(search) = &search {
                let first = search
                    .matches
                    .partition_point(|found| found.ordinal < key.index);
                for found in search.matches[first..]
                    .iter()
                    .take_while(|found| found.ordinal == key.index)
                {
                    let color = if search.active.as_ref() == Some(found) {
                        active_search_match_wash
                    } else {
                        search_match_wash
                    };
                    for rect in range_rects(&layout, &found.range, 1.0, 1.0) {
                        window.paint_quad(quad(
                            rect,
                            px(2.0),
                            color,
                            px(0.0),
                            gpui::transparent_black(),
                            BorderStyle::default(),
                        ));
                    }
                }
            }
            if let Some(range) = selection.selection.borrow().wash_range(&key) {
                for rect in range_rects(&layout, &range, 0.0, 0.0) {
                    window.paint_quad(quad(
                        rect,
                        px(0.0),
                        selection_wash,
                        px(0.0),
                        gpui::transparent_black(),
                        BorderStyle::default(),
                    ));
                }
            }
            if let Some(index) = active_link.get()
                && let Some((range, _)) = links.get(index)
            {
                for rect in range_rects(&layout, range, 1.5, 0.5) {
                    window.paint_quad(quad(
                        rect,
                        px(2.0),
                        gpui::transparent_black(),
                        px(1.0),
                        accent,
                        BorderStyle::default(),
                    ));
                }
            }
            // Paint order is document order, so simply appending here
            // rebuilds the frame's selection continuity.
            selection.registry.borrow_mut().push(RegisteredText {
                key: key.clone(),
                text: Rc::from(text.as_ref()),
                separator,
                geometry: TextGeometry::Text(layout.clone()),
            });
        }
    })
    .absolute()
    .size_full();

    let wrapper = div()
        .relative()
        .w_full()
        .min_w_0()
        .cursor(CursorStyle::IBeam)
        .child(underlay)
        .child(body);
    if !has_links {
        return wrapper.into_any_element();
    }
    let focused_link = flat.active_link.clone();
    let key_links = flat.links.clone();
    let key_handler = link_handler;
    wrapper
        .id(SharedString::from(format!("{}-lk{}", key.row, key.index)))
        .tab_index(0)
        .rounded(px(3.0))
        .focus_visible(move |style| style.border_1().border_color(accent))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            let current = focused_link.get().unwrap_or(0).min(key_links.len() - 1);
            match event.keystroke.key.as_str() {
                "right" | "down" => focused_link.set(Some((current + 1) % key_links.len())),
                "left" | "up" => {
                    focused_link.set(Some((current + key_links.len() - 1) % key_links.len()))
                }
                "home" => focused_link.set(Some(0)),
                "end" => focused_link.set(Some(key_links.len() - 1)),
                "escape" => focused_link.set(None),
                "enter" | "space" => {
                    let url = &key_links[current].1;
                    if let Some(handler) = &key_handler {
                        handler(url, window, cx);
                    } else {
                        cx.open_url(url);
                    }
                }
                _ => return,
            }
            cx.stop_propagation();
            window.prevent_default();
            cx.notify(window.current_view());
        })
        .into_any_element()
}

fn text_element(flat: &Rc<FlatText>, key: TextKey, ctx: &Ctx) -> AnyElement {
    let streaming_veil = ctx
        .cache
        .filter(|view| ctx.animate_streaming && view.streaming.get());
    if ctx.math_enabled && flat.math.is_some() {
        if let Some(view) = streaming_veil {
            let _ = view
                .veil
                .borrow_mut()
                .advance(key.index, flat.text.as_ref(), ctx.now);
        }
        // MathText does not paint per-run veil opacity, so do not spin idle
        // animation frames for it.
        return math_text::element(flat.clone(), key, ctx, false);
    }
    let runs = match streaming_veil {
        Some(view) => {
            let spans = view
                .veil
                .borrow_mut()
                .advance(key.index, flat.text.as_ref(), ctx.now);
            apply_veil(flat.runs.clone(), &spans)
        }
        None => flat.runs.clone(),
    };
    text_element_with_selection(
        flat,
        runs,
        key,
        ctx.selection.clone(),
        ctx.search.clone(),
        ctx.link_handler.clone(),
        ctx.palette.code_wash,
        ctx.palette.overlay,
        ctx.palette.border,
        ctx.palette.accent,
        ctx.palette.selection,
        ctx.palette.search_match,
        ctx.palette.active_search_match,
        ctx.take_separator(),
    )
}

/// A selectable styled line outside the markdown block renderer.
///
/// Diff viewers and other virtualized code surfaces can share the transcript's
/// cross-element selection behavior without manufacturing a markdown tree.
/// The caller supplies a stable key in paint order and decides whether copying
/// across this element should insert a paragraph break or a single newline.
pub fn selectable_flat_text(
    flat: &FlatText,
    key: TextKey,
    selection: TranscriptSelection,
    code_wash: Hsla,
    selection_wash: Hsla,
    block_break: bool,
) -> AnyElement {
    text_element_with_selection(
        flat,
        flat.runs.clone(),
        key,
        selection,
        None,
        None,
        code_wash,
        gpui::transparent_black(),
        gpui::transparent_black(),
        gpui::transparent_black(),
        selection_wash,
        gpui::transparent_black(),
        gpui::transparent_black(),
        if block_break {
            CopySeparator::Paragraph
        } else {
            CopySeparator::Newline
        },
    )
}

/// A selectable plain-text element: user messages, tool output, anything that
/// is not markdown but still takes part in transcript-wide selection.
pub fn plain_text(
    text: impl Into<SharedString>,
    family: &'static str,
    weight: FontWeight,
    color: Hsla,
    ctx: &Ctx,
) -> AnyElement {
    let key = ctx.next_key();
    let flat = ctx.flat(key.index, || flatten_plain(text, family, weight, color));
    text_element(&flat, key, ctx)
}

/// A zero-size canvas that clears the frame's registry. Paint it *before* any
/// transcript text so the registry holds exactly this frame's visible elements.
pub fn frame_reset(selection: TranscriptSelection) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, _, _, _| selection.registry.borrow_mut().clear(),
    )
    .absolute()
    .w(px(0.0))
    .h(px(0.0))
}

// ── Selection geometry and input ───────────────────────────────────────────

/// Wash boxes for one byte range: one box per visual row the range covers, in
/// window coordinates, from the laid-out text's own geometry. `pad_x` overhangs
/// horizontally (inline code) and `inset_y` shrinks vertically; a selection
/// wash passes zero for both so its boxes tile seamlessly across wrapped rows.
fn range_rects(
    layout: &TextLayout,
    range: &Range<usize>,
    pad_x: f32,
    inset_y: f32,
) -> Vec<Bounds<Pixels>> {
    let mut rects = Vec::new();
    if range.is_empty() || layout_missing(layout) {
        return rects;
    }

    let bounds = layout.bounds();
    let line_height = layout.line_height();
    let mut row_top = bounds.top();
    let mut line_start = 0;

    // A soft-wrap boundary belongs to both adjacent rows, but GPUI's generic
    // `position_for_index` gives it the preceding row's caret affinity. Walking
    // with that API therefore has to jump beyond the boundary to make progress,
    // dropping the first glyph of every continuation row. Use the shaped wrap
    // boundaries directly, as Zed's Markdown renderer does, so adjacent visual
    // rows share the exact same byte boundary without a gap.
    for line in layout.line_layouts() {
        let line_end = line_start + line.len();
        let unwrapped = &line.unwrapped_layout;
        let row_ends = line
            .wrap_boundaries()
            .iter()
            .map(|boundary| {
                let glyph = &unwrapped.runs[boundary.run_ix].glyphs[boundary.glyph_ix];
                (line_start + glyph.index, glyph.position.x)
            })
            .chain([(line_end, unwrapped.width)]);
        let mut row_start = line_start;
        let mut row_start_x = Pixels::ZERO;

        for (row_end, row_end_x) in row_ends {
            let selected_start = range.start.max(row_start);
            let selected_end = range.end.min(row_end);
            if selected_start < selected_end {
                let x_for_index =
                    |index| bounds.left() + unwrapped.x_for_index(index - line_start) - row_start_x;
                let start_x = x_for_index(selected_start);
                let end_x = x_for_index(selected_end);
                if end_x > start_x {
                    rects.push(Bounds::new(
                        point(start_x - px(pad_x), row_top + px(inset_y)),
                        size(
                            end_x - start_x + px(2.0 * pad_x),
                            line_height - px(2.0 * inset_y),
                        ),
                    ));
                }
            }

            row_start = row_end;
            row_start_x = row_end_x;
            row_top += line_height;
        }

        // `TextLayout` separates hard lines with one newline byte, which has
        // no glyph box of its own.
        line_start = line_end + 1;
        if line_start > range.end {
            break;
        }
    }
    rects
}

/// Painted glyph boxes for a byte range in a registered text element.
/// Find-in-page uses this after a virtualized row mounts to reveal the exact
/// wrapped line rather than stopping at the top of a long message.
pub fn text_range_bounds(layout: &TextGeometry, range: &Range<usize>) -> Vec<Bounds<Pixels>> {
    match layout {
        TextGeometry::Text(layout) => range_rects(layout, range, 0.0, 0.0),
        TextGeometry::Math(layout) => layout.range_rects(range),
    }
}

/// `TextLayout::bounds` panics before prepaint has run. A row that was spliced
/// this frame can reach paint with a fresh layout, so probe first.
fn layout_missing(layout: &TextLayout) -> bool {
    layout.line_layouts().is_empty()
}

/// The registry entry containing `position`, else the nearest by vertical
/// distance so a drag through a gutter or between blocks clamps sensibly.
fn registry_point(
    registry: &SelectionRegistry<TextGeometry>,
    position: Point<Pixels>,
) -> Option<(usize, usize)> {
    let mut best: Option<(usize, f32)> = None;
    for (index, entry) in registry.entries().iter().enumerate() {
        if entry.geometry.is_missing() {
            continue;
        }
        let bounds = entry.geometry.bounds();
        let distance = if position.y < bounds.top() {
            f32::from(bounds.top() - position.y)
        } else if position.y > bounds.bottom() {
            f32::from(position.y - bounds.bottom())
        } else {
            0.0
        };
        if best.is_none_or(|(_, best)| distance < best) {
            best = Some((index, distance));
        }
        if distance == 0.0 {
            break;
        }
    }
    let (index, _) = best?;
    let offset = match registry.entries()[index]
        .geometry
        .index_for_position(position)
    {
        Ok(offset) | Err(offset) => offset,
    };
    Some((index, offset))
}

/// Install the frame's selection mouse listeners.
///
/// These live once per frame at the transcript root rather than once per
/// painted text element: the registry already holds every element's geometry,
/// so three closures replace three-per-element and a mouse move costs one
/// registry scan instead of one dispatch per visible paragraph.
pub fn install_selection_input(window: &mut Window, state: &TranscriptSelection) {
    window.on_mouse_event({
        let state = state.clone();
        move |event: &MouseDownEvent, phase, window, _| {
            if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                return;
            }
            let registry = state.registry.borrow();
            let hit = registry.entries().iter().enumerate().find(|(_, entry)| {
                !entry.geometry.is_missing() && entry.geometry.bounds().contains(&event.position)
            });
            let mut selection = state.selection.borrow_mut();
            match hit {
                Some((_, entry)) => {
                    let offset = match entry.geometry.index_for_position(event.position) {
                        Ok(offset) | Err(offset) => offset,
                    };
                    match event.click_count {
                        2 => selection.begin_with_span(
                            entry.key.clone(),
                            entry.text.clone(),
                            word_range(&entry.text, offset),
                        ),
                        count if count >= 3 => selection.begin_with_span(
                            entry.key.clone(),
                            entry.text.clone(),
                            line_range(&entry.text, offset),
                        ),
                        _ => selection.begin(entry.key.clone(), offset),
                    }
                    drop(selection);
                    drop(registry);
                    window.refresh();
                }
                None => {
                    let had_selection = !selection.is_empty();
                    selection.clear();
                    drop(selection);
                    drop(registry);
                    if had_selection {
                        window.refresh();
                    }
                }
            }
        }
    });

    window.on_mouse_event({
        let state = state.clone();
        move |event: &MouseMoveEvent, phase, window, _| {
            if phase != DispatchPhase::Bubble || !event.dragging() {
                return;
            }
            let registry = state.registry.borrow();
            let anchor = {
                let selection = state.selection.borrow();
                selection
                    .anchor()
                    .cloned()
                    .and_then(|key| selection.drag_anchor(&key).map(|offset| (key, offset)))
                    .and_then(|(key, offset)| registry.position(&key).map(|index| (index, offset)))
            };
            // The anchor scrolling out of the frame keeps the existing spans
            // rather than collapsing the selection.
            let Some((anchor_index, anchor_offset)) = anchor else {
                return;
            };
            let Some(head) = registry_point(&registry, event.position) else {
                return;
            };
            let spans = registry.resolve((anchor_index, anchor_offset), head);
            drop(registry);
            if state.selection.borrow_mut().set_spans(spans) {
                window.refresh();
            }
        }
    });

    window.on_mouse_event({
        let state = state.clone();
        move |_: &MouseUpEvent, phase, _, _| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let key = state.selection.borrow().anchor().cloned();
            if let Some(key) = key {
                state.selection.borrow_mut().end_drag(&key);
            }
        }
    });
}

// ── Blocks ─────────────────────────────────────────────────────────────────

/// Per-top-level-block ordinal stride: an element's ordinal is
/// `block_index << 16 | position_within_block`. Deriving keys from the
/// block's document index rather than a running document counter means a
/// walk that skips leading blocks ([`markdown_tail`]) hands every rendered
/// block exactly the flatten-cache and veil keys a full walk would, so the
/// two can alternate without thrashing either.
const BLOCK_ORDINAL_STRIDE_BITS: u32 = 16;

fn block_ordinal_base(block_ix: usize) -> usize {
    block_ix << BLOCK_ORDINAL_STRIDE_BITS
}

/// Find every non-empty regex match in the text elements produced by the
/// markdown renderer, in paint order. This deliberately walks the same block
/// shapes and advances the same element ordinals as [`render_block`], keeping
/// off-screen search results aligned with the exact glyph ranges that appear
/// once their virtualized transcript row mounts.
#[cfg(test)]
pub fn markdown_search_matches(
    source: &str,
    regex: &Regex,
    cap: usize,
) -> (Vec<TextSearchMatch>, bool) {
    let tree = super::parser::parse(source);
    let mut matches = Vec::new();
    for (block_ix, top) in tree.blocks.iter().enumerate() {
        let mut ordinal = block_ordinal_base(block_ix);
        if search_block(&top.block, &mut ordinal, regex, cap, &mut matches) {
            return (matches, true);
        }
    }
    (matches, false)
}

/// Find matches in one non-markdown text element.
pub fn plain_search_matches(
    text: &str,
    ordinal: usize,
    regex: &Regex,
    cap: usize,
) -> (Vec<TextSearchMatch>, bool) {
    let mut matches = Vec::new();
    let limited = search_text(text, ordinal, regex, cap, &mut matches);
    (matches, limited)
}

// Ordinal accounting is shared with `render_block`: every element ordinal a
// block reserves is independent of transient UI state (`<details>` open or
// collapsed), so cached `FlatText`s, selection keys, and search ordinals never
// shift when a nested disclosure is toggled.
fn blocks_ordinal_count(blocks: &[Block]) -> usize {
    blocks.iter().map(block_ordinal_count).sum()
}

fn block_ordinal_count(block: &Block) -> usize {
    match block {
        Block::Paragraph { .. }
        | Block::Heading { .. }
        | Block::CodeBlock { .. }
        | Block::DisplayMath { .. }
        | Block::Image { .. }
        | Block::Frontmatter { .. } => 1,
        Block::ImageRow { images } => images.len(),
        Block::BlockQuote { children, .. } | Block::Footnote { children, .. } => {
            blocks_ordinal_count(children)
        }
        Block::Details { children, .. } => 1 + blocks_ordinal_count(children),
        Block::List { items, .. } => items
            .iter()
            .map(|item| blocks_ordinal_count(&item.blocks))
            .sum(),
        Block::Table { header, rows, .. } => {
            let columns = header
                .len()
                .max(rows.iter().map(Vec::len).max().unwrap_or(0));
            usize::from(!header.is_empty()) * columns + rows.len() * columns
        }
        Block::Rule => 0,
    }
}

fn search_block(
    block: &Block,
    ordinal: &mut usize,
    regex: &Regex,
    cap: usize,
    matches: &mut Vec<TextSearchMatch>,
) -> bool {
    match block {
        Block::Paragraph { runs } | Block::Heading { runs, .. } => {
            let text = runs.iter().map(|run| run.text.as_str()).collect::<String>();
            let current = *ordinal;
            *ordinal += 1;
            search_text(&text, current, regex, cap, matches)
        }
        Block::CodeBlock { code, .. } | Block::DisplayMath { latex: code } => {
            let current = *ordinal;
            *ordinal += 1;
            search_text(code, current, regex, cap, matches)
        }
        Block::Image { .. } => {
            // The renderer consumes an ordinal for the image id, but its alt
            // caption is not a selectable/shaped text element and therefore
            // has no glyph geometry for a find highlight.
            *ordinal += 1;
            false
        }
        Block::ImageRow { images } => {
            *ordinal += images.len();
            false
        }
        Block::BlockQuote { children, .. } | Block::Footnote { children, .. } => children
            .iter()
            .any(|child| search_block(child, ordinal, regex, cap, matches)),
        Block::Frontmatter { raw } => {
            let current = *ordinal;
            *ordinal += 1;
            search_text(raw, current, regex, cap, matches)
        }
        Block::Details {
            summary, children, ..
        } => {
            let summary_text = runs_plain_text(summary);
            let current = *ordinal;
            *ordinal += 1;
            if search_text(&summary_text, current, regex, cap, matches) {
                return true;
            }
            children
                .iter()
                .any(|child| search_block(child, ordinal, regex, cap, matches))
        }
        Block::List { items, .. } => items.iter().any(|item| {
            item.blocks
                .iter()
                .any(|child| search_block(child, ordinal, regex, cap, matches))
        }),
        Block::Table { header, rows, .. } => {
            let columns = header
                .len()
                .max(rows.iter().map(Vec::len).max().unwrap_or(0));
            if !header.is_empty() {
                for index in 0..columns {
                    let current = *ordinal;
                    *ordinal += 1;
                    if let Some(cell) = header.get(index) {
                        let text = cell.iter().map(|run| run.text.as_str()).collect::<String>();
                        if search_text(&text, current, regex, cap, matches) {
                            return true;
                        }
                    }
                }
            }
            for row in rows {
                for index in 0..columns {
                    let current = *ordinal;
                    *ordinal += 1;
                    if let Some(cell) = row.get(index) {
                        let text = cell.iter().map(|run| run.text.as_str()).collect::<String>();
                        if search_text(&text, current, regex, cap, matches) {
                            return true;
                        }
                    }
                }
            }
            false
        }
        Block::Rule => false,
    }
}

fn search_text(
    text: &str,
    ordinal: usize,
    regex: &Regex,
    cap: usize,
    matches: &mut Vec<TextSearchMatch>,
) -> bool {
    for found in regex.find_iter(text).filter(|found| !found.is_empty()) {
        if matches.len() >= cap {
            return true;
        }
        matches.push(TextSearchMatch {
            ordinal,
            range: found.range(),
        });
    }
    false
}

/// Render a markdown body. Returns `None` when it has no content.
pub fn markdown<'a>(view: &'a MarkdownView, ctx: &Ctx<'a>) -> Option<AnyElement> {
    markdown_capped(view, ctx, usize::MAX)
}

/// Like [`markdown`], but builds only the trailing `max_blocks` top-level
/// blocks. The live reasoning peek shows a tail-pinned viewport while a
/// thought streams, and building the whole growing document every pulse tick
/// made a long think O(document) per frame; the cap makes it O(window).
pub fn markdown_tail<'a>(
    view: &'a MarkdownView,
    ctx: &Ctx<'a>,
    max_blocks: usize,
) -> Option<AnyElement> {
    markdown_capped(view, ctx, max_blocks.max(1))
}

fn markdown_capped<'a>(
    view: &'a MarkdownView,
    ctx: &Ctx<'a>,
    max_blocks: usize,
) -> Option<AnyElement> {
    let blocks = view.blocks().collect::<Vec<_>>();
    markdown_block_refs(view, ctx, &blocks, max_blocks)
}

/// Render an immutable, already parsed tile. Activity detail preparation runs
/// off-thread; frames visit only the tiles selected by the nested virtual list.
/// Each tile owns a separate flatten cache and selection row identity.
pub fn markdown_blocks<'a>(
    view: &'a MarkdownView,
    blocks: &[Block],
    ctx: &Ctx<'a>,
) -> Option<AnyElement> {
    let blocks = blocks.iter().collect::<Vec<_>>();
    markdown_block_refs(view, ctx, &blocks, usize::MAX)
}

fn markdown_block_refs<'a>(
    view: &'a MarkdownView,
    ctx: &Ctx<'a>,
    blocks: &[&Block],
    max_blocks: usize,
) -> Option<AnyElement> {
    let Some((&last, leading)) = blocks.split_last() else {
        if ctx.animate_streaming && view.streaming.get() {
            let mut veil = view.veil.borrow_mut();
            veil.begin_frame();
            veil.finish_frame();
        }
        return None;
    };

    view.sync_style(ctx.palette, &ctx.metrics);
    let ctx = ctx.with_cache(view);
    if ctx.animate_streaming && view.streaming.get() {
        view.veil.borrow_mut().begin_frame();
    }
    let first = blocks.len().saturating_sub(max_blocks);
    let mut children = Vec::with_capacity(blocks.len() - first);
    for (block_ix, block) in leading.iter().enumerate().skip(first) {
        ctx.next_ordinal.set(block_ordinal_base(block_ix));
        let element = render_block(block, &ctx);
        children.push(with_heading_space(block, block_ix == first, element, &ctx));
        debug_assert!(
            ctx.next_ordinal.get() - block_ordinal_base(block_ix) < 1 << BLOCK_ORDINAL_STRIDE_BITS,
            "a single block overflowed its ordinal stride"
        );
    }
    // Everything before the final block is settled, so its flattened elements
    // stay cacheable across appends.
    let last_base = block_ordinal_base(blocks.len() - 1);
    ctx.next_ordinal.set(last_base);
    view.volatile_from
        .set(block_ordinal_base(view.parser.display_tail_start()));
    let element = render_block(last, &ctx);
    children.push(with_heading_space(
        last,
        blocks.len() - 1 == first,
        element,
        &ctx,
    ));
    if ctx.animate_streaming && view.streaming.get() {
        // Every element visible on the attach pass has synchronously adopted
        // its baseline. Elements introduced by later appends should now fade.
        view.veil.borrow_mut().finish_frame();
    }

    let element = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(ctx.metrics.block_gap))
        .children(children);
    Some(
        if ctx.math_enabled
            && ctx.wrap_math_menu
            && let Some(menu) = &ctx.math_menu
        {
            context_menu(
                element,
                SharedString::from(format!("math-menu-{}", ctx.row)),
                menu,
                |_| Vec::new(),
            )
        } else {
            element.into_any_element()
        },
    )
}

fn render_block(block: &Block, ctx: &Ctx) -> AnyElement {
    ctx.next_separator.set(CopySeparator::Paragraph);
    match block {
        Block::Paragraph { runs } => {
            let key = ctx.next_key();
            let flat = ctx.flat(key.index, || {
                flatten(runs, ctx.palette, FontWeight::NORMAL, ctx.prose_color())
            });
            div()
                .w_full()
                .min_w_0()
                .text_size(px(ctx.metrics.text_size))
                .line_height(px(ctx.metrics.line_height))
                .child(text_element(&flat, key, ctx))
                .into_any_element()
        }
        Block::Heading { level, runs } => {
            let (size, line_height, weight) = heading_metrics(*level, &ctx.metrics);
            let key = ctx.next_key();
            let flat = ctx.flat(key.index, || {
                flatten(runs, ctx.palette, weight, ctx.prose_color())
            });
            div()
                .w_full()
                .min_w_0()
                // The top-level heading rule: a document title separates
                // itself from what follows the way GitHub's does.
                .when(*level == 1 && ctx.quote_depth.get() == 0, |element| {
                    element
                        .pb(px((ctx.metrics.block_gap * 0.5).round()))
                        .border_b_1()
                        .border_color(ctx.palette.border)
                })
                .text_size(px(size))
                .line_height(px(line_height))
                .child(text_element(&flat, key, ctx))
                .into_any_element()
        }
        Block::Image { url, alt, link } => render_image(url, alt, link.as_deref(), ctx),
        Block::ImageRow { images } => render_image_row(images, ctx),
        Block::DisplayMath { latex } => {
            let key = ctx.next_key();
            let flat = ctx.flat(key.index, || {
                let mut flat = flatten_plain(
                    latex.clone(),
                    MONO_FAMILY,
                    FontWeight::NORMAL,
                    ctx.prose_color(),
                );
                flat.math = Some(Rc::new(math_text::MathData::new(vec![
                    math_text::MathSpan {
                        range: 0..latex.len(),
                        latex: std::sync::Arc::from(latex.as_str()),
                        display: true,
                    },
                ])));
                flat
            });
            div()
                .id(SharedString::from(format!(
                    "display-math-{}-{}",
                    key.row, key.index
                )))
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .text_size(px(ctx.metrics.text_size))
                .line_height(px(ctx.metrics.line_height))
                .child(text_element(&flat, key, ctx))
                .into_any_element()
        }
        Block::CodeBlock { language, code } => render_code_block(language.as_deref(), code, ctx),
        Block::BlockQuote { kind, children } => match kind {
            Some(kind) => render_callout(*kind, children, ctx),
            None => {
                ctx.quote_depth.set(ctx.quote_depth.get() + 1);
                let rendered = render_children(children, ctx);
                ctx.quote_depth.set(ctx.quote_depth.get() - 1);
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(3.0))
                            .flex_none()
                            .rounded_full()
                            .bg(ctx.palette.border),
                    )
                    .child(
                        div()
                            // flex_auto, not flex_1: a zero flex-basis erases the
                            // content's intrinsic width, collapsing shrink-wrapped
                            // user bubbles to the quote bar.
                            .flex_auto()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(ctx.metrics.block_gap))
                            .children(rendered),
                    )
                    .into_any_element()
            }
        },
        Block::Frontmatter { raw } => render_frontmatter(raw, ctx),
        Block::Footnote { label, children } => render_footnote(label, children, ctx),
        Block::Details {
            summary,
            children,
            open,
        } => render_details(summary, children, *open, ctx),
        Block::List {
            ordered_start,
            items,
        } => render_list(*ordered_start, items, ctx),
        Block::Table {
            header,
            rows,
            align,
        } => render_table(header, rows, align, ctx),
        Block::Rule => div()
            .w_full()
            .h(px(1.0))
            .my(px(ctx.metrics.block_gap.round()))
            .bg(ctx.palette.border)
            .into_any_element(),
    }
}

fn render_callout(kind: CalloutKind, children: &[Block], ctx: &Ctx) -> AnyElement {
    let (accent, icon_path, label) = match kind {
        CalloutKind::Note => (
            ctx.palette.info,
            "icons/info.svg",
            tr!("markdown.callout_note"),
        ),
        CalloutKind::Tip => (
            ctx.palette.added,
            "icons/sparkle.svg",
            tr!("markdown.callout_tip"),
        ),
        CalloutKind::Important => (
            ctx.palette.important,
            "icons/zap.svg",
            tr!("markdown.callout_important"),
        ),
        CalloutKind::Warning => (
            ctx.palette.warning,
            "icons/alert.svg",
            tr!("markdown.callout_warning"),
        ),
        CalloutKind::Caution => (
            ctx.palette.removed,
            "icons/block.svg",
            tr!("markdown.callout_caution"),
        ),
    };
    let rendered = render_children(children, ctx);
    div()
        .w_full()
        .min_w_0()
        .rounded(px(8.0))
        .border_1()
        .border_color(accent.opacity(if ctx.palette.is_dark() { 0.30 } else { 0.35 }))
        .bg(accent.opacity(if ctx.palette.is_dark() { 0.08 } else { 0.06 }))
        .flex()
        .overflow_hidden()
        .child(div().w(px(3.0)).flex_none().bg(accent))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .px(px(12.0))
                .py(px(10.0))
                .flex()
                .flex_col()
                .gap(px((ctx.metrics.block_gap * 0.7).round()))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px((ctx.metrics.text_size - 0.5).max(12.5)))
                        .line_height(px(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(accent)
                        .child(crate::ui::icon(icon_path, 13.0, accent))
                        .child(SharedString::from(label)),
                )
                .children(rendered),
        )
        .into_any_element()
}

fn render_frontmatter(raw: &str, ctx: &Ctx) -> AnyElement {
    let key = ctx.next_key();
    let flat = ctx.flat(key.index, || {
        let mut code_font = font(MONO_FAMILY);
        code_font.weight = FontWeight::NORMAL;
        FlatText {
            text: SharedString::from(raw.to_owned()),
            runs: code_runs(raw, Some(Lang::Yaml), &code_font, ctx.palette),
            links: Vec::new(),
            code_ranges: Vec::new(),
            kbd_ranges: Vec::new(),
            math: None,
            active_link: Rc::new(Cell::new(None)),
        }
    });
    let body = div()
        .px(px(10.0))
        .py(px(8.0))
        .text_size(px(ctx.metrics.code_text_size))
        .line_height(px(ctx.metrics.code_line_height))
        .text_color(ctx.palette.secondary)
        .child(text_element(&flat, key, ctx))
        .into_any_element();
    div()
        .w_full()
        .min_w_0()
        .rounded(px(8.0))
        .border_1()
        .border_color(ctx.palette.border)
        .bg(ctx.palette.inset)
        .overflow_hidden()
        .child(
            div()
                .w_full()
                .h(px(26.0))
                .px(px(10.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .border_b_1()
                .border_color(ctx.palette.border)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ctx.palette.ghost)
                .child(crate::ui::icon("icons/tag.svg", 11.0, ctx.palette.ghost))
                .child(tr!("markdown.frontmatter")),
        )
        .child(body)
        .into_any_element()
}

fn render_footnote(label: &str, children: &[Block], ctx: &Ctx) -> AnyElement {
    let rendered = render_children(children, ctx);
    div()
        .w_full()
        .min_w_0()
        .flex()
        .items_start()
        .gap(px(8.0))
        .pt(px(4.0))
        .border_t_1()
        .border_color(ctx.palette.border.opacity(0.5))
        .child(
            div()
                .flex_none()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(ctx.palette.overlay)
                .text_size(px((ctx.metrics.text_size - 2.0).max(11.5)))
                .line_height(px((ctx.metrics.line_height - 4.0).max(16.0)))
                .font_family(MONO_FAMILY)
                .text_color(ctx.palette.accent)
                .child(SharedString::from(format!("[{label}]"))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px((ctx.metrics.block_gap * 0.6).round()))
                .children(rendered),
        )
        .into_any_element()
}

fn render_details(
    summary: &[InlineRun],
    children: &[Block],
    default_open: bool,
    ctx: &Ctx,
) -> AnyElement {
    let key = ctx.next_key();
    let ordinal = key.index;
    let state_map = ctx.cache.map(|view| view.open_details.clone());
    let child_ordinal_count = blocks_ordinal_count(children);
    let children_end = ordinal + 1 + child_ordinal_count;
    // Auto-open only for the active find target; non-active matches leave the
    // disclosure state alone, and an explicit user toggle always wins.
    let active_child_match = ctx
        .search
        .as_ref()
        .and_then(|search| search.active.as_ref())
        .is_some_and(|found| found.ordinal > ordinal && found.ordinal < children_end);
    let explicit_open = state_map
        .as_ref()
        .and_then(|map| map.borrow().get(&ordinal).copied());
    let is_open = explicit_open.unwrap_or(default_open || active_child_match);

    let flat_summary = ctx.flat(ordinal, || {
        flatten(summary, ctx.palette, FontWeight::MEDIUM, ctx.prose_color())
    });

    let toggle = {
        let state_map = state_map.clone();
        move |cx: &mut gpui::App| {
            if let Some(map) = &state_map {
                map.borrow_mut().insert(ordinal, !is_open);
                cx.refresh_windows();
            }
        }
    };
    let keyboard_toggle = toggle.clone();
    let rendered_children = if is_open {
        render_children(children, ctx)
    } else {
        ctx.next_ordinal.set(children_end);
        Vec::new()
    };
    debug_assert_eq!(ctx.next_ordinal.get(), children_end);

    div()
        .w_full()
        .min_w_0()
        .rounded(px(8.0))
        .border_1()
        .border_color(ctx.palette.border)
        .bg(ctx.palette.inset)
        .overflow_hidden()
        .child(
            div()
                .id(SharedString::from(format!(
                    "details-toggle-{}-{}",
                    key.row, key.index
                )))
                .tab_index(0)
                .w_full()
                .min_w_0()
                .px(px(10.0))
                .py(px(7.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_pointer()
                .focus_visible(|style| style.border_1().border_color(ctx.palette.accent))
                .hover(|style| style.bg(ctx.palette.overlay))
                .on_click(move |_, _, cx| toggle(cx))
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        keyboard_toggle(cx);
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                })
                .child(crate::ui::icon(
                    if is_open {
                        "icons/chevron-down.svg"
                    } else {
                        "icons/chevron-right.svg"
                    },
                    12.0,
                    ctx.palette.tertiary,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(ctx.metrics.text_size))
                        .line_height(px(ctx.metrics.line_height))
                        .child(text_element(&flat_summary, key, ctx)),
                ),
        )
        .when(is_open && !rendered_children.is_empty(), |el| {
            el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(10.0))
                    .border_t_1()
                    .border_color(ctx.palette.border)
                    .flex()
                    .flex_col()
                    .gap(px(ctx.metrics.block_gap))
                    .children(rendered_children),
            )
        })
        .into_any_element()
}

/// Render a horizontal wrapping row of consecutive images (e.g. README badges).
fn render_image_row(images: &[ImageItem], ctx: &Ctx) -> AnyElement {
    let items = images
        .iter()
        .map(|item| render_inline_image_tile(&item.url, &item.alt, item.link.as_deref(), ctx))
        .collect::<Vec<_>>();
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .children(items)
        .into_any_element()
}

fn render_inline_image_tile(url: &str, alt: &str, link: Option<&str>, ctx: &Ctx) -> AnyElement {
    const MAX_TILE_HEIGHT: f32 = 160.0;
    let key = ctx.next_key();
    let id = SharedString::from(format!("image-tile-{}-{}", key.row, key.index));
    let source: Option<gpui::ImageSource> = match image_path::classify(url, &ctx.image_base) {
        ImageTarget::Data(url) => decode_data_url(url).map(Into::into),
        ImageTarget::Path(path) => ctx.image_loader.as_ref().map(|load| load(&path)),
        ImageTarget::Unsupported => None,
    };
    let palette = *ctx.palette;
    let fallback_label = if alt.trim().is_empty() { url } else { alt };
    let unavailable = {
        let label = SharedString::from(fallback_label.to_owned());
        move || {
            div()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(palette.border)
                .bg(palette.inset)
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(palette.secondary)
                .child(crate::ui::icon(
                    "icons/file-types/image.svg",
                    12.0,
                    palette.ghost,
                ))
                .child(label.clone())
                .into_any_element()
        }
    };
    let preview = ctx
        .image_handler
        .as_ref()
        .filter(|_| link.is_none())
        .zip(source.as_ref())
        .map(|(handler, source)| (handler.clone(), source.clone()));
    let tile = match source {
        Some(source) => img(source)
            .id(id)
            .when_some(preview, |image, (open, source)| {
                let click = open.clone();
                let clicked = source.clone();
                image
                    .tab_index(0)
                    .cursor_pointer()
                    .focus_visible(move |style| style.border_1().border_color(palette.accent))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        click(clicked.clone(), window, cx);
                    })
                    .on_key_down(move |event, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            window.prevent_default();
                            open(source.clone(), window, cx);
                        }
                    })
            })
            .max_h(px(MAX_TILE_HEIGHT))
            .rounded(px(4.0))
            .object_fit(gpui::ObjectFit::ScaleDown)
            .with_loading(move || {
                div()
                    .w(px(64.0))
                    .h(px(20.0))
                    .rounded(px(4.0))
                    .bg(palette.inset)
                    .into_any_element()
            })
            .with_fallback(unavailable)
            .into_any_element(),
        None => unavailable(),
    };
    let Some(link_url) = link
        .filter(|target| *target != PENDING_LINK_URL)
        .map(str::to_owned)
    else {
        return tile;
    };
    let click_url = link_url.clone();
    let tooltip_url = link_url.clone();
    let click_handler = ctx.link_handler.clone();
    let key_handler = ctx.link_handler.clone();
    let accent = ctx.palette.accent;
    div()
        .id(SharedString::from(format!(
            "image-tile-link-{}-{}",
            key.row, key.index
        )))
        .tab_index(0)
        .rounded(px(4.0))
        .cursor_pointer()
        .focus_visible(move |style| style.border_1().border_color(accent))
        .tooltip(Tooltip::text(tooltip_url))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            if let Some(handler) = &click_handler {
                handler(&click_url, window, cx);
            } else {
                cx.open_url(&click_url);
            }
        })
        .on_key_down(move |event, window, cx| {
            if !matches!(event.keystroke.key.as_str(), "enter" | "space") {
                return;
            }
            cx.stop_propagation();
            window.prevent_default();
            if let Some(handler) = &key_handler {
                handler(&link_url, window, cx);
            } else {
                cx.open_url(&link_url);
            }
        })
        .child(tile)
        .into_any_element()
}

/// Sibling blocks of one container, with headings given room above them.
fn render_children(blocks: &[Block], ctx: &Ctx) -> Vec<AnyElement> {
    blocks
        .iter()
        .enumerate()
        .map(|(index, block)| with_heading_space(block, index == 0, render_block(block, ctx), ctx))
        .collect()
}

/// A heading binds to the content below it, so it takes extra space above
/// and only the ordinary block gap below. The first block of a container
/// already sits against its edge and gets none.
fn with_heading_space(block: &Block, first: bool, element: AnyElement, ctx: &Ctx) -> AnyElement {
    let Block::Heading { level, .. } = block else {
        return element;
    };
    if first {
        return element;
    }
    let scale = match level {
        1 | 2 => 1.0,
        3 => 0.7,
        _ => 0.4,
    };
    div()
        .w_full()
        .min_w_0()
        .pt(px((ctx.metrics.block_gap * scale).round()))
        .child(element)
        .into_any_element()
}

/// Bullet glyphs by nesting depth, cycling like a browser's disc/circle/square.
const BULLETS: [&str; 3] = ["•", "◦", "▪"];

fn render_list(ordered_start: Option<u64>, items: &[ListItem], ctx: &Ctx) -> AnyElement {
    let depth = ctx.list_depth.get();
    let text_size = ctx.metrics.text_size;
    // Ordered markers are right-aligned in a column sized for the widest
    // number, so "9." and "10." share a text edge instead of pushing it.
    let marker_width = match ordered_start {
        Some(start) => {
            let last = start.saturating_add(items.len().saturating_sub(1) as u64);
            let digits = last.max(1).ilog10() as f32 + 1.0;
            (text_size * (0.62 * digits + 0.95)).round()
        }
        None => (text_size * 1.15).round(),
    };
    let bullet = BULLETS[depth % BULLETS.len()];
    ctx.list_depth.set(depth + 1);
    let rendered = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let marker = match (ordered_start, item.task) {
                (_, Some(checked)) => div()
                    .w(px(marker_width))
                    .flex_none()
                    .flex()
                    .justify_start()
                    .child(checkbox(checked, ctx))
                    .into_any_element(),
                (Some(start), None) => marker_text(
                    format!("{}.", start.saturating_add(index as u64)),
                    marker_width,
                    true,
                    ctx,
                ),
                (None, None) => marker_text(bullet.to_owned(), marker_width, false, ctx),
            };
            let blocks = render_children(&item.blocks, ctx);
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_start()
                .child(marker)
                .child(
                    div()
                        // flex_auto, not flex_1: a zero flex-basis erases the
                        // content's intrinsic width, collapsing shrink-wrapped
                        // user bubbles to the marker column.
                        .flex_auto()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(ctx.metrics.block_gap * 0.6))
                        .children(blocks),
                )
                .into_any_element()
        })
        .collect::<Vec<_>>();
    ctx.list_depth.set(depth);

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(ctx.metrics.block_gap * 0.5))
        .children(rendered)
        .into_any_element()
}

/// A list marker. Markers are not selectable: they are generated ornament, not
/// content the user typed, so they stay out of the selection registry.
fn marker_text(label: String, width: f32, ordered: bool, ctx: &Ctx) -> AnyElement {
    div()
        .w(px(width))
        .flex_none()
        .text_size(px(ctx.metrics.text_size))
        .line_height(px(ctx.metrics.line_height))
        .text_color(ctx.palette.tertiary)
        .when(ordered, |element| {
            element
                .text_right()
                .pr(px((ctx.metrics.text_size * 0.45).round()))
        })
        .child(SharedString::from(label))
        .into_any_element()
}

fn checkbox(checked: bool, ctx: &Ctx) -> AnyElement {
    let box_size = (ctx.metrics.text_size * 0.92).round();
    div()
        .size(px(box_size))
        .my(px(((ctx.metrics.line_height - box_size) / 2.0).max(0.0)))
        .flex_none()
        .rounded(px(3.0))
        .border_1()
        .border_color(if checked {
            ctx.palette.accent
        } else {
            ctx.palette.border
        })
        .when(checked, |element| element.bg(ctx.palette.accent))
        .flex()
        .items_center()
        .justify_center()
        .when(checked, |element| {
            element.child(crate::ui::icon(
                "icons/check.svg",
                box_size - 4.0,
                ctx.palette.inset,
            ))
        })
        .into_any_element()
}

/// An inline image. Data URLs decode in place; file paths load through the
/// view's [`ImageLoader`] from the host that owns the document. Network URLs
/// are never fetched. The alt text renders beneath as a caption when there is
/// one, and an image that cannot be drawn shows its URL in its place.
fn render_image(url: &str, alt: &str, link: Option<&str>, ctx: &Ctx) -> AnyElement {
    const MAX_HEIGHT: f32 = 320.0;

    let key = ctx.next_key();
    let id = SharedString::from(format!("image-{}-{}", key.row, key.index));
    let source: Option<gpui::ImageSource> = match image_path::classify(url, &ctx.image_base) {
        ImageTarget::Data(url) => decode_data_url(url).map(Into::into),
        ImageTarget::Path(path) => ctx.image_loader.as_ref().map(|load| load(&path)),
        ImageTarget::Unsupported => None,
    };

    // The fallback outlives this frame's `Ctx`, so it carries owned copies.
    let palette = *ctx.palette;
    let unavailable = {
        let url = SharedString::from(url.to_owned());
        let text_size = px((ctx.metrics.text_size - 2.0).max(12.5));
        let line_height = px(ctx.metrics.line_height - 4.0);
        move || {
            div()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(text_size)
                .line_height(line_height)
                .text_color(palette.ghost)
                .child(crate::ui::icon(
                    "icons/file-types/image.svg",
                    14.0,
                    palette.ghost,
                ))
                .child(div().min_w_0().child(url.clone()))
                .into_any_element()
        }
    };
    // Linked images retain their Markdown navigation, including keyboard activation.
    let preview = ctx
        .image_handler
        .as_ref()
        .filter(|_| link.is_none())
        .zip(source.as_ref())
        .map(|(handler, source)| (handler.clone(), source.clone()));
    let image = match source {
        Some(source) => img(source)
            .id(id)
            .when_some(preview, |image, (open, source)| {
                let click = open.clone();
                let clicked = source.clone();
                image
                    .tab_index(0)
                    .cursor_pointer()
                    .focus_visible(move |style| style.border_1().border_color(palette.accent))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        click(clicked.clone(), window, cx);
                    })
                    .on_key_down(move |event, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            window.prevent_default();
                            open(source.clone(), window, cx);
                        }
                    })
            })
            .max_w(relative(1.0))
            .max_h(px(MAX_HEIGHT))
            .rounded(px(6.0))
            .object_fit(gpui::ObjectFit::ScaleDown)
            .with_loading(move || {
                div()
                    .w(px(160.0))
                    .h(px(80.0))
                    .rounded(px(6.0))
                    .bg(palette.inset)
                    .into_any_element()
            })
            .with_fallback(unavailable)
            .into_any_element(),
        None => unavailable(),
    };
    let container = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(image)
        .when(!alt.trim().is_empty(), |element| {
            element.child(
                div()
                    .text_size(px((ctx.metrics.text_size - 2.0).max(12.5)))
                    .line_height(px(ctx.metrics.line_height - 4.0))
                    .text_color(ctx.palette.ghost)
                    .child(SharedString::from(alt.to_owned())),
            )
        });
    let Some(link_url) = link
        .filter(|target| *target != PENDING_LINK_URL)
        .map(str::to_owned)
    else {
        return container.into_any_element();
    };
    let click_url = link_url.clone();
    let click_handler = ctx.link_handler.clone();
    let key_handler = ctx.link_handler.clone();
    let accent = ctx.palette.accent;
    container
        .id(SharedString::from(format!(
            "image-link-{}-{}",
            key.row, key.index
        )))
        .tab_index(0)
        .rounded(px(6.0))
        .cursor_pointer()
        .focus_visible(move |style| style.border_1().border_color(accent))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            if let Some(handler) = &click_handler {
                handler(&click_url, window, cx);
            } else {
                cx.open_url(&click_url);
            }
        })
        .on_key_down(move |event, window, cx| {
            if !matches!(event.keystroke.key.as_str(), "enter" | "space") {
                return;
            }
            cx.stop_propagation();
            window.prevent_default();
            if let Some(handler) = &key_handler {
                handler(&link_url, window, cx);
            } else {
                cx.open_url(&link_url);
            }
        })
        .into_any_element()
}

const CODE_COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(3);
type CodeCopyFeedback = Rc<RefCell<HashMap<usize, u64>>>;

fn begin_code_copy_feedback(feedback: &CodeCopyFeedback, ordinal: usize) -> u64 {
    let mut feedback = feedback.borrow_mut();
    let generation = feedback
        .get(&ordinal)
        .copied()
        .unwrap_or_default()
        .wrapping_add(1);
    feedback.insert(ordinal, generation);
    generation
}

fn clear_code_copy_feedback(feedback: &CodeCopyFeedback, ordinal: usize, generation: u64) -> bool {
    let mut feedback = feedback.borrow_mut();
    if feedback.get(&ordinal) != Some(&generation) {
        return false;
    }
    feedback.remove(&ordinal);
    true
}

fn show_code_copied(feedback: CodeCopyFeedback, ordinal: usize, cx: &mut gpui::App) {
    let generation = begin_code_copy_feedback(&feedback, ordinal);
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(CODE_COPY_FEEDBACK_DURATION)
            .await;
        if clear_code_copy_feedback(&feedback, ordinal, generation) {
            cx.refresh();
        }
    })
    .detach();
}

/// Decode a `data:` image URL. Shared with the transcript's tool-output images.
pub fn decode_data_url(url: &str) -> Option<std::sync::Arc<gpui::Image>> {
    use base64::Engine as _;

    let (header, encoded) = url.split_once(',')?;
    let mime_type = header.strip_prefix("data:")?.split(';').next()?;
    let format = gpui::ImageFormat::from_mime_type(mime_type)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    (!bytes.is_empty()).then(|| std::sync::Arc::new(gpui::Image::from_bytes(format, bytes)))
}

fn render_code_block(language: Option<&str>, code: &str, ctx: &Ctx) -> AnyElement {
    let key = ctx.next_key();
    // Tokenizing is the most expensive flatten in the document, so a settled
    // code block is exactly the case the cache exists for.
    let flat = ctx.flat(key.index, || {
        let lang = language.and_then(highlight::lang_for_tag);
        let mut code_font = font(MONO_FAMILY);
        code_font.weight = FontWeight::NORMAL;
        FlatText {
            text: SharedString::from(code.to_owned()),
            runs: code_runs(code, lang, &code_font, ctx.palette),
            links: Vec::new(),
            code_ranges: Vec::new(),
            kbd_ranges: Vec::new(),
            math: None,
            active_link: Rc::new(Cell::new(None)),
        }
    });
    let label = language
        .filter(|language| !language.is_empty())
        .map(|language| language.to_ascii_lowercase());
    // Reuse the cached shaped string. Settled code blocks render every frame,
    // so cloning the whole source here would turn the copy affordance into a
    // permanent O(code length) render cost; allocate only when it is invoked.
    let copy_content = flat.text.clone();
    let keyboard_copy_content = copy_content.clone();
    let copy_feedback = ctx.cache.map(|view| view.copied_code_blocks.clone());
    let copied = copy_feedback
        .as_ref()
        .is_some_and(|feedback| feedback.borrow().contains_key(&key.index));
    let keyboard_copy_feedback = copy_feedback.clone();
    let ordinal = key.index;
    let copy_button = div()
        .id(SharedString::from(format!(
            "copy-code-{}-{}",
            key.row, key.index
        )))
        .tab_index(0)
        .size(px(24.0))
        .flex_none()
        .rounded(px(5.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_default()
        .focus_visible(|style| style.border_1().border_color(ctx.palette.accent))
        .hover(|style| style.bg(ctx.palette.overlay))
        .child(crate::ui::icon(
            if copied {
                "icons/check.svg"
            } else {
                "icons/copy.svg"
            },
            11.0,
            ctx.palette.ghost,
        ))
        .tooltip(Tooltip::text(if copied {
            tr!("common.copied")
        } else {
            tr!("common.copy_code")
        }))
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy_content.to_string()));
            if let Some(feedback) = copy_feedback.clone() {
                show_code_copied(feedback, ordinal, cx);
            }
        })
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.write_to_clipboard(ClipboardItem::new_string(keyboard_copy_content.to_string()));
                if let Some(feedback) = keyboard_copy_feedback.clone() {
                    show_code_copied(feedback, ordinal, cx);
                }
                cx.stop_propagation();
            }
        });

    // A Mermaid fence draws as a diagram once it has settled. While it streams
    // the source is still growing, and every delta would compile and cache a
    // new half-finished picture, so it stays code until then. An active search
    // match inside the Mermaid source also reveals the code view so the match
    // is visible and has a live `TextGeometry` to scroll to.
    let volatile = ctx.is_volatile(key.index);
    let diagram_sources = mermaid::is_mermaid(language)
        .then(|| ctx.cache.map(|view| view.diagram_sources.clone()))
        .flatten();
    let has_search_match = ctx.search.as_ref().is_some_and(|search| {
        search
            .matches
            .binary_search_by_key(&key.index, |found| found.ordinal)
            .is_ok()
    });
    let showing_source = has_search_match
        || diagram_sources
            .as_ref()
            .is_some_and(|sources| sources.borrow().contains(&key.index));
    let toggle = diagram_sources
        .filter(|_| !volatile)
        .map(|sources| diagram_toggle(sources, &key, showing_source, ctx));
    let showing_diagram = toggle.is_some() && !showing_source;
    let unwrapped_set = ctx.cache.map(|view| view.unwrapped_code_blocks.clone());
    let unwrapped = unwrapped_set
        .as_ref()
        .is_some_and(|set| set.borrow().contains(&key.index));
    let wrap_toggle = (!showing_diagram)
        .then(|| unwrapped_set.map(|set| code_wrap_toggle(set, &key, unwrapped, ctx)))
        .flatten();
    let body = if showing_diagram {
        render_diagram(&flat, key.clone(), ctx)
    } else if unwrapped {
        render_unwrapped_code_body(&flat, key.clone(), ctx)
    } else {
        div()
            .id(SharedString::from(format!(
                "code-{}-{}",
                key.row, key.index
            )))
            .w_full()
            .min_w_0()
            .px(px(10.0))
            .py(px(8.0))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(px(ctx.metrics.code_text_size))
                    .line_height(px(ctx.metrics.code_line_height))
                    .text_color(ctx.palette.secondary)
                    .child(text_element(&flat, key.clone(), ctx)),
            )
            .into_any_element()
    };

    div()
        .id(SharedString::from(format!(
            "code-block-{}-{}",
            key.row, key.index
        )))
        .tab_group()
        .tab_stop(false)
        .w_full()
        .min_w_0()
        .rounded(px(8.0))
        .border_1()
        .border_color(ctx.palette.border)
        .bg(ctx.palette.inset)
        .overflow_hidden()
        .child(
            div()
                .w_full()
                .h(px(28.0))
                .pl(px(10.0))
                .pr(px(2.0))
                .flex()
                .items_center()
                .border_b_1()
                .border_color(ctx.palette.border)
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(12.5))
                        .line_height(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ctx.palette.ghost)
                        .when_some(label, |element, label| {
                            element.child(SharedString::from(label))
                        }),
                )
                .children(toggle)
                .children(wrap_toggle)
                .child(copy_button),
        )
        .child(body)
        .into_any_element()
}

/// `TextRun`s that tile `code` exactly, colored by the lexer. Every run shares
/// one font, so the shaped width of a line is identical with or without
/// highlighting — the property that makes coloring safe to defer.
fn code_runs(code: &str, lang: Option<Lang>, code_font: &Font, palette: &Palette) -> Vec<TextRun> {
    let plain = palette.secondary;
    let mut runs: Vec<TextRun> = Vec::new();
    let push = |runs: &mut Vec<TextRun>, len: usize, color: Hsla| {
        if len == 0 {
            return;
        }
        match runs.last_mut() {
            Some(last) if last.color == color => last.len += len,
            _ => runs.push(TextRun {
                len,
                font: code_font.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }),
        }
    };

    let tokenized = lang.map(|lang| highlight::tokenize(lang, code));
    let lines = code.split('\n').collect::<Vec<_>>();
    for (index, line) in lines.iter().enumerate() {
        let tokens = tokenized
            .as_ref()
            .and_then(|lines| lines.get(index))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut cursor = 0;
        for token in tokens {
            push(&mut runs, token.range.start.saturating_sub(cursor), plain);
            push(&mut runs, token.range.len(), palette.token(token.class));
            cursor = token.range.end;
        }
        push(&mut runs, line.len().saturating_sub(cursor), plain);
        if index + 1 < lines.len() {
            // The '\n' separator must belong to a run or shaping rejects them.
            push(&mut runs, 1, plain);
        }
    }
    runs
}

/// Header button toggling between wrapped lines (default) and horizontal scroll.
fn code_wrap_toggle(
    unwrapped: Rc<RefCell<HashSet<usize>>>,
    key: &TextKey,
    is_unwrapped: bool,
    ctx: &Ctx,
) -> AnyElement {
    let ordinal = key.index;
    let toggle = move |cx: &mut gpui::App| {
        let mut set = unwrapped.borrow_mut();
        if !set.remove(&ordinal) {
            set.insert(ordinal);
        }
        cx.refresh_windows();
    };
    let keyboard_toggle = toggle.clone();
    div()
        .id(SharedString::from(format!(
            "code-wrap-{}-{}",
            key.row, key.index
        )))
        .tab_index(0)
        .size(px(24.0))
        .flex_none()
        .rounded(px(5.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_default()
        .focus_visible(|style| style.border_1().border_color(ctx.palette.accent))
        .hover(|style| style.bg(ctx.palette.overlay))
        .child(crate::ui::icon(
            if is_unwrapped {
                "icons/corner-down-right.svg"
            } else {
                "icons/arrow-left-right.svg"
            },
            11.0,
            if is_unwrapped {
                ctx.palette.accent
            } else {
                ctx.palette.ghost
            },
        ))
        .tooltip(Tooltip::text(if is_unwrapped {
            tr!("common.wrap_code")
        } else {
            tr!("common.unwrap_code")
        }))
        .on_click(move |_, _, cx| toggle(cx))
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                keyboard_toggle(cx);
                cx.stop_propagation();
            }
        })
        .into_any_element()
}

/// Horizontally scrollable code body when the user disables wrapping on a fence.
fn render_unwrapped_code_body(flat: &Rc<FlatText>, key: TextKey, ctx: &Ctx) -> AnyElement {
    div()
        .id(SharedString::from(format!(
            "code-scroll-{}-{}",
            key.row, key.index
        )))
        .w_full()
        .min_w_0()
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .px(px(10.0))
        .py(px(8.0))
        .child(
            div()
                .w_full()
                .whitespace_nowrap()
                .text_size(px(ctx.metrics.code_text_size))
                .line_height(px(ctx.metrics.code_line_height))
                .text_color(ctx.palette.secondary)
                .child(text_element(flat, key, ctx)),
        )
        .into_any_element()
}

/// Header button flipping a Mermaid fence between its diagram and source.
fn diagram_toggle(
    sources: Rc<RefCell<HashSet<usize>>>,
    key: &TextKey,
    showing_source: bool,
    ctx: &Ctx,
) -> AnyElement {
    let ordinal = key.index;
    let toggle = move |cx: &mut gpui::App| {
        let mut sources = sources.borrow_mut();
        if !sources.remove(&ordinal) {
            sources.insert(ordinal);
        }
        cx.refresh_windows();
    };
    let keyboard_toggle = toggle.clone();
    div()
        .id(SharedString::from(format!(
            "diagram-toggle-{}-{}",
            key.row, key.index
        )))
        .tab_index(0)
        .size(px(24.0))
        .flex_none()
        .rounded(px(5.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_default()
        .focus_visible(|style| style.border_1().border_color(ctx.palette.accent))
        .hover(|style| style.bg(ctx.palette.overlay))
        .child(crate::ui::icon(
            if showing_source {
                "icons/eye.svg"
            } else {
                "icons/file.svg"
            },
            11.0,
            ctx.palette.ghost,
        ))
        .tooltip(Tooltip::text(if showing_source {
            tr!("common.show_diagram")
        } else {
            tr!("common.show_diagram_source")
        }))
        .on_click(move |_, _, cx| toggle(cx))
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                keyboard_toggle(cx);
                cx.stop_propagation();
            }
        })
        .into_any_element()
}

/// A settled Mermaid fence drawn as an image. Compiling and rasterizing run
/// as a background asset load; a diagram that cannot be drawn falls back to
/// its source, still selectable, under a one-line notice with the error reason.
fn render_diagram(flat: &Rc<FlatText>, key: TextKey, ctx: &Ctx) -> AnyElement {
    let diagram =
        mermaid::DiagramSource::new(flat.text.clone(), ctx.metrics.code_text_size, ctx.palette);
    let last_error: std::sync::Arc<parking_lot::Mutex<Option<String>>> =
        std::sync::Arc::new(parking_lot::Mutex::new(None));
    let capture_error = last_error.clone();
    let source = gpui::ImageSource::Custom(std::sync::Arc::new(move |window, cx| {
        let result = window.use_asset::<mermaid::MermaidDiagram>(&diagram, cx);
        if let Some(Err(error)) = &result {
            *capture_error.lock() = Some(error.to_string());
        }
        result
    }));

    // The fallback outlives this frame's `Ctx`, so it carries owned copies of
    // what the source text needs.
    let fallback = {
        let flat = flat.clone();
        let key = key.clone();
        let selection = ctx.selection.clone();
        let search = ctx.search.clone();
        let palette = *ctx.palette;
        let metrics = ctx.metrics;
        let separator = ctx.take_separator();
        move || {
            let text = text_element_with_selection(
                &flat,
                flat.runs.clone(),
                key.clone(),
                selection.clone(),
                search.clone(),
                None,
                palette.code_wash,
                palette.overlay,
                palette.border,
                palette.accent,
                palette.selection,
                palette.search_match,
                palette.active_search_match,
                separator,
            );
            let error_detail = last_error
                .lock()
                .as_ref()
                .map(|message| message.lines().next().unwrap_or(message).trim().to_owned())
                .filter(|message| !message.is_empty());
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px(px(10.0))
                        .pt(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px((metrics.text_size - 1.5).max(12.0)))
                                .line_height(px(metrics.line_height - 3.0))
                                .text_color(palette.ghost)
                                .child(tr!("common.diagram_render_failed")),
                        )
                        .when_some(error_detail, |el, detail| {
                            el.child(
                                div()
                                    .font_family(MONO_FAMILY)
                                    .text_size(px(11.5))
                                    .line_height(px(16.0))
                                    .text_color(palette.removed.opacity(0.85))
                                    .child(SharedString::from(detail)),
                            )
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(px(10.0))
                        .py(px(8.0))
                        .whitespace_normal()
                        .text_size(px(metrics.code_text_size))
                        .line_height(px(metrics.code_line_height))
                        .text_color(palette.secondary)
                        .child(text),
                )
                .into_any_element()
        }
    };

    let preview = ctx
        .image_handler
        .as_ref()
        .map(|handler| (handler.clone(), source.clone()));
    let accent = ctx.palette.accent;

    div()
        .id(SharedString::from(format!(
            "diagram-{}-{}",
            key.row, key.index
        )))
        .w_full()
        .min_w_0()
        .flex()
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .p(px(12.0))
        .child(
            img(source)
                .id(SharedString::from(format!(
                    "diagram-img-{}-{}",
                    key.row, key.index
                )))
                .when_some(preview, |image, (open, source)| {
                    let click = open.clone();
                    let clicked = source.clone();
                    image
                        .tab_index(0)
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .focus_visible(move |style| style.border_1().border_color(accent))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            click(clicked.clone(), window, cx);
                        })
                        .on_key_down(move |event, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                window.prevent_default();
                                open(source.clone(), window, cx);
                            }
                        })
                })
                // Natural size, centered; a diagram wider than the block
                // scrolls rather than shrinking its labels below legibility.
                .flex_none()
                .mx_auto()
                .with_loading(|| div().h(px(48.0)).into_any_element())
                .with_fallback(fallback),
        )
        .into_any_element()
}

fn render_table(
    header: &[Vec<InlineRun>],
    rows: &[Vec<Vec<InlineRun>>],
    align: &[TableAlign],
    ctx: &Ctx,
) -> AnyElement {
    let columns = header
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if columns == 0 {
        return div().into_any_element();
    }
    let table_units = ctx.content_width.map_or(72.0, |width| {
        (width / (ctx.metrics.text_size * 0.72)).clamp(32.0, 140.0)
    });
    let widths = column_widths_for(header, rows, columns, table_units);
    const MIN_COLUMN_WIDTH: f32 = 84.0;
    let min_table_width = columns as f32 * MIN_COLUMN_WIDTH;
    let table_id = SharedString::from(format!("table-{}-{}", ctx.row, ctx.next_ordinal.get()));

    let mut table = div()
        .id(table_id)
        .w_full()
        .min_w_0()
        .rounded(px(8.0))
        .border_1()
        .border_color(ctx.palette.border)
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .flex()
        .flex_col();

    let mut is_first_row = true;
    if !header.is_empty() {
        table = table.child(
            table_row(
                header,
                columns,
                &widths,
                align,
                ctx,
                FontWeight::SEMIBOLD,
                !rows.is_empty(),
                min_table_width,
                is_first_row,
            )
            .rounded_t(px(7.0))
            .when(rows.is_empty(), |row| row.rounded_b(px(7.0)))
            .bg(ctx.palette.overlay),
        );
        is_first_row = false;
    }
    for (index, row) in rows.iter().enumerate() {
        let is_last = index + 1 == rows.len();
        table = table.child(
            table_row(
                row,
                columns,
                &widths,
                align,
                ctx,
                FontWeight::NORMAL,
                !is_last,
                min_table_width,
                is_first_row,
            )
            .when(header.is_empty() && index == 0, |row| {
                row.rounded_t(px(7.0))
            })
            .when(is_last, |row| row.rounded_b(px(7.0)))
            // Faint banding keeps a wide row traceable across columns.
            .when(index % 2 == 1, |row| {
                row.bg(ctx.palette.overlay.opacity(0.45))
            }),
        );
        is_first_row = false;
    }
    table.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn table_row(
    cells: &[Vec<InlineRun>],
    columns: usize,
    widths: &[f32],
    align: &[TableAlign],
    ctx: &Ctx,
    weight: FontWeight,
    divider: bool,
    min_table_width: f32,
    is_first_row: bool,
) -> gpui::Div {
    let mut row = div()
        .w_full()
        .min_w(px(min_table_width))
        .flex()
        .items_start()
        .when(divider, |element| {
            element.border_b_1().border_color(ctx.palette.border)
        });
    for index in 0..columns {
        let cell = cells.get(index).map(Vec::as_slice).unwrap_or(&[]);
        let key = ctx.next_key();
        let flat = ctx.flat(key.index, || {
            flatten(cell, ctx.palette, weight, ctx.prose_color())
        });
        ctx.next_separator.set(if index == 0 {
            if is_first_row {
                CopySeparator::Paragraph
            } else {
                CopySeparator::Newline
            }
        } else {
            CopySeparator::Tab
        });
        let alignment = align.get(index).copied().unwrap_or_default();
        let width_fraction = widths.get(index).copied().unwrap_or(0.0);
        let min_cell_width = (width_fraction * min_table_width).max(52.0);
        row = row.child(
            div()
                .w(relative(width_fraction))
                .min_w(px(min_cell_width))
                .px(px(9.0))
                .py(px(6.0))
                .text_size(px((ctx.metrics.text_size - 0.5).max(12.5)))
                .line_height(px(ctx.metrics.line_height - 2.0))
                .map(|element| match alignment {
                    TableAlign::Left => element,
                    TableAlign::Center => element.items_center().text_center(),
                    TableAlign::Right => element.items_end().text_right(),
                })
                .child(text_element(&flat, key, ctx)),
        );
    }
    row
}

/// Column widths as fractions of the table, laid out the way a browser sizes
/// an auto table: each column first gets its longest unbreakable piece (a path
/// in code, a word), and the room left is shared by how much longer its
/// longest cell runs. Floored so a narrow column stays readable.
#[cfg(test)]
fn column_widths(
    header: &[Vec<InlineRun>],
    rows: &[Vec<Vec<InlineRun>>],
    columns: usize,
) -> Vec<f32> {
    column_widths_for(header, rows, columns, 72.0)
}

fn column_widths_for(
    header: &[Vec<InlineRun>],
    rows: &[Vec<Vec<InlineRun>>],
    columns: usize,
    table_units: f32,
) -> Vec<f32> {
    const MIN_FRACTION_SCALE: f32 = 0.55;
    // Horizontal cell padding, in average Latin character units.
    const CELL_PADDING_UNITS: f32 = 2.0;
    // A URL or long identifier should wrap rather than starve its neighbours.
    const MAX_ATOM_UNITS: f32 = 28.0;

    let mut content = vec![0.0f32; columns];
    let mut atom = vec![0.0f32; columns];
    let mut note = |index: usize, cell: &Vec<InlineRun>| {
        if index >= columns {
            return;
        }
        let (length, longest) = cell_measure(cell);
        content[index] = content[index].max(length);
        atom[index] = atom[index].max(longest.min(MAX_ATOM_UNITS));
    };
    for (index, cell) in header.iter().enumerate() {
        note(index, cell);
    }
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            note(index, cell);
        }
    }

    let even = 1.0 / columns as f32;
    let floor = even * MIN_FRACTION_SCALE;
    if content.iter().sum::<f32>() <= 0.0 {
        return vec![even; columns];
    }

    let max = content
        .iter()
        .map(|units| units + CELL_PADDING_UNITS)
        .collect::<Vec<_>>();
    let min = atom
        .iter()
        .zip(&content)
        .map(|(atom, content)| atom.min(*content) + CELL_PADDING_UNITS)
        .collect::<Vec<_>>();
    let (min_total, max_total) = (min.iter().sum::<f32>(), max.iter().sum::<f32>());
    let content = if max_total <= table_units || min_total >= table_units {
        // Everything fits on one line, or not even the unbreakable pieces do:
        // either way, proportional is the best there is.
        if max_total <= table_units { max } else { min }
    } else {
        let slack = max_total - min_total;
        min.iter()
            .zip(&max)
            .map(|(min, max)| min + (table_units - min_total) * (max - min) / slack)
            .collect()
    };

    // Water-fill rather than clamp-then-renormalise: renormalising after a
    // clamp erodes the very floor it just applied. Each pass pins whatever fell
    // under the floor at exactly the floor and shares the remaining budget
    // among the rest, so the fractions still sum to one and every column clears
    // the floor. Terminates in at most `columns` passes.
    let mut widths = vec![even; columns];
    let mut pinned = vec![false; columns];
    loop {
        let free = (0..columns).filter(|index| !pinned[*index]).count();
        if free == 0 {
            break;
        }
        let budget = 1.0 - floor * (columns - free) as f32;
        let free_content = (0..columns)
            .filter(|index| !pinned[*index])
            .map(|index| content[index])
            .sum::<f32>();
        let mut pinned_any = false;
        for index in 0..columns {
            if pinned[index] {
                continue;
            }
            widths[index] = if free_content > 0.0 {
                budget * content[index] / free_content
            } else {
                budget / free as f32
            };
            if widths[index] < floor {
                widths[index] = floor;
                pinned[index] = true;
                pinned_any = true;
            }
        }
        if !pinned_any {
            break;
        }
    }
    widths
}

/// A cell's single-line width and its longest unbreakable piece, in units of
/// one average Latin character. Code breaks only at whitespace, so a path
/// stays whole; prose also breaks around each CJK character.
fn cell_measure(cell: &[InlineRun]) -> (f32, f32) {
    const CODE_UNITS: f32 = 1.15;
    const WIDE_UNITS: f32 = 1.8;

    let (mut length, mut longest, mut piece) = (0.0f32, 0.0f32, 0.0f32);
    for run in cell {
        for c in run.text.chars() {
            if c.is_whitespace() {
                length += 1.0;
                longest = longest.max(piece);
                piece = 0.0;
                continue;
            }
            let wide = is_wide_char(c);
            let units = if wide {
                WIDE_UNITS
            } else if run.style.code {
                CODE_UNITS
            } else {
                1.0
            };
            length += units;
            if wide && !run.style.code {
                longest = longest.max(piece).max(units);
                piece = 0.0;
            } else {
                piece += units;
            }
        }
    }
    (length, longest.max(piece))
}

fn is_wide_char(c: char) -> bool {
    matches!(
        c,
        '\u{1100}'..='\u{115F}'
            | '\u{2E80}'..='\u{A4CF}'
            | '\u{AC00}'..='\u{D7A3}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE30}'..='\u{FE4F}'
            | '\u{FF00}'..='\u{FF60}'
            | '\u{FFE0}'..='\u{FFE6}'
            | '\u{20000}'..='\u{3FFFD}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::md::parser;
    use gpui::TestAppContext;

    fn palette() -> Palette {
        Palette::from_theme(&Theme::dark())
    }

    #[test]
    fn math_search_uses_the_same_source_ranges_and_ordinals_as_selection() {
        let source = "before $x^2$ after\n\n$$x^2$$\n\n| Value |\n| --- |\n| $x^2$ |";
        let (matches, limited) = markdown_search_matches(source, &Regex::new(r"x\^2").unwrap(), 20);
        assert!(!limited);
        assert_eq!(
            matches
                .iter()
                .map(|found| (found.ordinal, found.range.clone()))
                .collect::<Vec<_>>(),
            vec![(0, 7..10), (1 << 16, 0..3), ((2 << 16) + 1, 0..3)]
        );
    }

    fn runs_of(source: &str) -> Vec<InlineRun> {
        match &parser::parse(source).blocks[0].block {
            Block::Paragraph { runs } => runs.clone(),
            other => panic!("expected a paragraph, got {other:?}"),
        }
    }

    /// `StyledText::with_runs` panics unless the runs tile the text exactly.
    fn assert_runs_tile(flat: &FlatText) {
        let total = flat.runs.iter().map(|run| run.len).sum::<usize>();
        assert_eq!(
            total,
            flat.text.len(),
            "runs must tile the text exactly: {:?}",
            flat.text
        );
    }

    #[test]
    fn flattened_runs_tile_the_text_and_carry_styles() {
        let flat = flatten(
            &runs_of("plain **bold** `code` [link](https://example.com) ~~gone~~"),
            &palette(),
            FontWeight::NORMAL,
            palette().text,
        );
        assert_runs_tile(&flat);
        assert_eq!(flat.text.as_ref(), "plain bold code link gone");
        assert_eq!(flat.links.len(), 1);
        assert_eq!(&flat.text[flat.links[0].0.clone()], "link");
        assert_eq!(flat.links[0].1, "https://example.com");
        assert_eq!(flat.code_ranges.len(), 1);
        assert_eq!(&flat.text[flat.code_ranges[0].clone()], "code");
        assert!(
            flat.runs
                .iter()
                .any(|run| run.strikethrough.is_some() && run.len == 4)
        );
        assert!(flat.runs.iter().any(|run| run.underline.is_some()));
    }

    #[test]
    fn a_streaming_link_is_styled_but_not_clickable() {
        let flat = flatten(
            &runs_of(&format!("see [docs]({PENDING_LINK_URL})")),
            &palette(),
            FontWeight::NORMAL,
            palette().text,
        );
        assert_runs_tile(&flat);
        assert!(
            flat.links.is_empty(),
            "the pending sentinel must not register a clickable range"
        );
        assert!(
            flat.runs.iter().any(|run| run.underline.is_some()),
            "but it should still look like a link"
        );
    }

    #[test]
    fn adjacent_code_and_link_runs_merge_into_one_range() {
        let flat = flatten(
            &runs_of("[**a** `b`](https://x) tail"),
            &palette(),
            FontWeight::NORMAL,
            palette().text,
        );
        assert_runs_tile(&flat);
        assert_eq!(flat.links.len(), 1, "one link, not one per styled run");
        assert_eq!(&flat.text[flat.links[0].0.clone()], "a b");
    }

    #[test]
    fn plain_flatten_tiles_and_handles_empty_text() {
        let flat = flatten_plain("hello", MONO_FAMILY, FontWeight::NORMAL, palette().text);
        assert_runs_tile(&flat);
        assert_eq!(flat.runs.len(), 1);

        let empty = flatten_plain("", SANS_FAMILY, FontWeight::NORMAL, palette().text);
        assert_runs_tile(&empty);
        assert!(empty.runs.is_empty());
    }

    #[test]
    fn code_runs_tile_the_block_including_newlines() {
        let code = "fn main() {\n    let x = 1; // c\n}";
        let mut code_font = font(MONO_FAMILY);
        code_font.weight = FontWeight::NORMAL;
        let runs = code_runs(code, Some(Lang::Rust), &code_font, &palette());
        assert_eq!(
            runs.iter().map(|run| run.len).sum::<usize>(),
            code.len(),
            "code runs must tile the whole block, newlines included"
        );
        assert!(runs.len() > 1, "highlighting should produce several runs");

        // Without a language the block is one plain run of the same length.
        let plain = code_runs(code, None, &code_font, &palette());
        assert_eq!(plain.iter().map(|run| run.len).sum::<usize>(), code.len());
        assert_eq!(plain.len(), 1);
    }

    #[test]
    fn code_block_rendering_wraps_and_exposes_a_keyboard_copy_control() {
        let source = include_str!("render.rs");
        let start = source
            .find("\nfn render_code_block(")
            .expect("code block renderer");
        let body = &source[start + 1..];
        let end = body
            .find("\nfn code_runs(")
            .expect("code block renderer end");
        let body = &body[..end];

        assert!(body.contains(".whitespace_normal()"));
        assert!(!body.contains(".overflow_x_scroll()"));
        assert!(!body.contains(".whitespace_nowrap()"));
        assert!(body.contains("\"icons/copy.svg\""));
        assert!(body.contains("\"icons/check.svg\""));
        assert!(body.contains("ClipboardItem::new_string"));
        assert!(body.contains("show_code_copied"));
        assert!(body.contains(".tab_index(0)"));
        assert!(body.contains(".on_key_down"));
    }

    #[test]
    fn copied_code_feedback_resets_after_three_seconds_and_ignores_stale_timers() {
        assert_eq!(CODE_COPY_FEEDBACK_DURATION, Duration::from_secs(3));

        let feedback = Rc::new(RefCell::new(HashMap::new()));
        let first = begin_code_copy_feedback(&feedback, 4);
        let second = begin_code_copy_feedback(&feedback, 4);

        assert!(!clear_code_copy_feedback(&feedback, 4, first));
        assert!(feedback.borrow().contains_key(&4));
        assert!(clear_code_copy_feedback(&feedback, 4, second));
        assert!(!feedback.borrow().contains_key(&4));
    }

    /// A soft-wrap boundary has two caret affinities. GPUI's generic
    /// `position_for_index` resolves it to the preceding row, so selection
    /// geometry must use the wrapped rows themselves or it can skip the first
    /// glyph on every continuation row.
    #[gpui::test]
    fn wrapped_selection_starts_at_each_continuation_row_origin(cx: &mut TestAppContext) {
        struct TestWindow;

        impl gpui::Render for TestWindow {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                div()
            }
        }

        let (_, cx) = cx.add_window_view(|_, _| TestWindow);
        let text: SharedString =
            "one two three four five six seven eight nine ten eleven twelve".into();
        let styled = StyledText::new(text.clone());
        let layout = styled.layout().clone();

        cx.draw(Point::default(), size(px(96.0), px(400.0)), move |_, _| {
            div()
                .w(px(96.0))
                .text_size(px(14.0))
                .line_height(px(20.0))
                .child(styled)
        });

        let rects = range_rects(&layout, &(0..text.len()), 0.0, 0.0);
        assert!(rects.len() >= 3, "fixture must wrap across several rows");
        let left = layout.bounds().left();
        assert!(
            rects.iter().all(|rect| rect.left() == left),
            "a full selection must include each wrapped row's first glyph: {rects:?}"
        );
    }

    /// Highlighting must never change the shaped length of a code block, or a
    /// deferred colorize would reflow the row.
    #[test]
    fn highlighting_never_changes_run_lengths() {
        let code = "const a = `t ${b}`;\n// note\nlet n = 0x1F;";
        let mut code_font = font(MONO_FAMILY);
        code_font.weight = FontWeight::NORMAL;
        let highlighted = code_runs(code, Some(Lang::Script), &code_font, &palette());
        let plain = code_runs(code, None, &code_font, &palette());
        assert_eq!(
            highlighted.iter().map(|run| run.len).sum::<usize>(),
            plain.iter().map(|run| run.len).sum::<usize>()
        );
        assert!(highlighted.iter().all(|run| &run.font == &code_font));
    }

    #[test]
    fn markdown_view_reuses_settled_elements_across_appends() {
        fn stub(label: &str) -> FlatText {
            flatten_plain(
                label.to_owned(),
                SANS_FAMILY,
                FontWeight::NORMAL,
                palette().text,
            )
        }

        let mut view = MarkdownView::new();
        view.set_text("First block.\n\nSecond bl", true);
        // Stand in for a render pass: two blocks, the second still streaming.
        let settled = view.flat(0, || stub("a"));
        let streaming = view.flat(1, || stub("b"));
        view.volatile_from.set(1);

        view.set_text("First block.\n\nSecond block.", true);

        // The settled block is reused by identity — no re-flatten, no alloc.
        let after = view.flat(0, || panic!("a settled block must not be rebuilt"));
        assert!(Rc::ptr_eq(&settled, &after));

        // The block that changed is rebuilt.
        let rebuilt = view.flat(1, || stub("c"));
        assert!(!Rc::ptr_eq(&streaming, &rebuilt));
        assert_eq!(rebuilt.text.as_ref(), "c");
    }

    /// Colors live inside `TextRun`s, so a theme switch has to drop the cache
    /// or the transcript keeps painting the previous palette.
    #[test]
    fn a_style_change_drops_cached_flats() {
        let view = MarkdownView::new();
        let dark = Palette::from_theme(&Theme::dark());
        let light = Palette::from_theme(&Theme::light());

        view.sync_style(&dark, &Metrics::BODY);
        let cached = view.flat(0, || {
            flatten_plain("a", SANS_FAMILY, FontWeight::NORMAL, dark.text)
        });

        view.sync_style(&dark, &Metrics::BODY);
        assert!(
            Rc::ptr_eq(
                &cached,
                &view.flat(0, || panic!("an unchanged style must reuse the cache"))
            ),
            "re-syncing the same style must not invalidate"
        );

        view.sync_style(&light, &Metrics::BODY);
        let relit = view.flat(0, || {
            flatten_plain("a", SANS_FAMILY, FontWeight::NORMAL, light.text)
        });
        assert!(!Rc::ptr_eq(&cached, &relit));
        assert_eq!(relit.runs[0].color, light.text);
    }

    /// Reasoning text goes through the same view as a response, so a plain
    /// prose block must actually produce renderable blocks.
    #[test]
    fn a_view_over_plain_prose_yields_blocks() {
        let mut view = MarkdownView::new();
        view.set_text("Let me check the parser first.", false);
        assert_eq!(view.blocks().count(), 1);

        // Streaming (mended) content too.
        let mut streaming = MarkdownView::new();
        streaming.set_text("Let me check the **parser", true);
        assert_eq!(streaming.blocks().count(), 1);

        // Empty content has nothing to render, which is the only case where
        // the renderer legitimately produces no element.
        let mut empty = MarkdownView::new();
        empty.set_text("", false);
        assert_eq!(empty.blocks().count(), 0);
    }

    #[test]
    fn markdown_view_blocks_swap_in_the_mended_tail() {
        let mut view = MarkdownView::new();
        view.set_text("Settled.\n\nNow **bold", true);
        let bold = view.blocks().any(|block| match block {
            Block::Paragraph { runs } => runs.iter().any(|run| run.style.bold),
            _ => false,
        });
        assert!(bold, "streaming emphasis should be styled");

        // Settled rendering keeps the markers literal.
        view.set_text("Settled.\n\nNow **bold", false);
        let bold = view.blocks().any(|block| match block {
            Block::Paragraph { runs } => runs.iter().any(|run| run.style.bold),
            _ => false,
        });
        assert!(!bold, "a settled response must not invent a closer");
        assert_eq!(view.blocks().count(), 2);
    }

    #[test]
    fn column_widths_are_content_proportional_and_floored() {
        let header = vec![runs_of("id"), runs_of("a much longer description column")];
        let widths = column_widths(&header, &[], 2);
        assert!(widths[1] > widths[0], "wider content gets a wider column");
        // The floor survives the fill, and the fractions still sum to one.
        let floor = 0.55 / 2.0;
        assert!(
            widths.iter().all(|width| *width >= floor - 1e-6),
            "every column keeps its floor: {widths:?}"
        );
        assert!((widths.iter().sum::<f32>() - 1.0).abs() < 1e-4);

        // A column that is merely narrow, not starved, stays proportional
        // (padding included: 6 against 8).
        let balanced = column_widths(&[runs_of("aaaa"), runs_of("bbbbbb")], &[], 2);
        assert!((balanced[0] - 6.0 / 14.0).abs() < 1e-3, "{balanced:?}");

        // An empty table falls back to even columns.
        let even = column_widths(&[], &[], 3);
        assert!(even.iter().all(|width| (width - 1.0 / 3.0).abs() < 1e-6));
    }

    #[test]
    fn column_widths_keep_a_code_path_on_one_line() {
        let header = vec![runs_of("传输"), runs_of("文件"), runs_of("覆盖的 provider")];
        let rows = [
            (
                "Codex app-server(JSON-RPC over stdio) with resume and approvals",
                "`driver/codex.rs`",
                "Codex CLI",
            ),
            (
                "OpenCode 后台服务(HTTP + SSE)",
                "`driver/opencode.rs`",
                "OpenCode",
            ),
            (
                "ACP(JSON-RPC over stdio)",
                "`driver/acp.rs`",
                "Antigravity、Cursor、Fx、Grok、Kimi、Factory Droid",
            ),
        ]
        .map(|(a, b, c)| vec![runs_of(a), runs_of(b), runs_of(c)]);
        let widths = column_widths(&header, &rows, 3);
        // `driver/opencode.rs` is 18 code characters plus cell padding.
        let path_units = 18.0 * 1.15 + 2.0;
        assert!(
            widths[1] * 72.0 >= path_units - 1e-3,
            "the path column fits its longest path: {widths:?}"
        );
        assert!(
            widths[0] > widths[2],
            "the longest prose still gets the most room"
        );
        assert!((widths.iter().sum::<f32>() - 1.0).abs() < 1e-4);
    }

    #[test]
    fn cell_measure_counts_cjk_wide_and_breaks_around_it() {
        let (length, longest) = cell_measure(&runs_of("你好 abc"));
        assert!((length - (1.8 * 2.0 + 1.0 + 3.0)).abs() < 1e-4);
        assert!((longest - 3.0).abs() < 1e-4);
        let (_, path) = cell_measure(&runs_of("`a/b.rs`"));
        assert!((path - 6.0 * 1.15).abs() < 1e-4, "code stays whole");
    }

    #[test]
    fn markdown_view_evicts_table_when_append_absorbs_trailing_row() {
        fn stub(label: &str) -> FlatText {
            flatten_plain(
                label.to_owned(),
                SANS_FAMILY,
                FontWeight::NORMAL,
                palette().text,
            )
        }

        let mut view = MarkdownView::new();
        view.set_text("Intro.\n\n| a |\n|---|\n| 1 |\n| 2", true);
        let intro = view.flat(block_ordinal_base(0), || stub("intro"));
        let table = view.flat(block_ordinal_base(1), || stub("old-table"));

        // Completing the trailing row mutates block 1 (the table), while block 0
        // ("Intro.") stays untouched.
        view.set_text("Intro.\n\n| a |\n|---|\n| 1 |\n| 2 |\n", true);

        let intro_after = view.flat(block_ordinal_base(0), || {
            panic!("settled intro block must not be evicted")
        });
        assert!(Rc::ptr_eq(&intro, &intro_after));

        let table_after = view.flat(block_ordinal_base(1), || stub("new-table"));
        assert!(!Rc::ptr_eq(&table, &table_after));
        assert_eq!(table_after.text.as_ref(), "new-table");
    }

    #[test]
    fn bold_inside_semibold_headings_steps_up_to_bold_weight() {
        let runs = runs_of("Heading **strong**");
        let flat = flatten(&runs, &palette(), FontWeight::SEMIBOLD, palette().text);
        assert_eq!(flat.runs[0].font.weight, FontWeight::SEMIBOLD);
        assert_eq!(flat.runs[1].font.weight, FontWeight::BOLD);
    }

    #[test]
    fn shared_text_fast_path_anchors_and_kbd_flattening() {
        let source = SharedString::from(
            "# 快速开始\n\nPress <kbd>Ctrl</kbd>+<kbd>F</kbd>.\n\n> [!TIP]\n> Hidden needle.\n\n<details>\n<summary>More</summary>\n\nNested needle.\n\n</details>\n\n[^note]: Footnote needle.\n",
        );
        let mut view = MarkdownView::new();
        assert!(view.set_shared_text(&source, false));
        assert!(!view.set_shared_text(&source, false));
        assert_eq!(view.anchor_block_index("#快速开始"), Some(0));
        assert_eq!(
            view.anchor_block_index("#%E5%BF%AB%E9%80%9F%E5%BC%80%E5%A7%8B"),
            Some(0)
        );
        assert_eq!(view.anchor_block_index("#fn-note"), Some(4));

        let (matches, limited) = view.search_matches(&Regex::new("needle").unwrap(), 20);
        assert!(!limited);
        assert_eq!(matches.len(), 3);

        let flat = flatten(
            &runs_of("Press <kbd>Ctrl</kbd>+<kbd>F</kbd>"),
            &palette(),
            FontWeight::NORMAL,
            palette().text,
        );
        assert_runs_tile(&flat);
        assert_eq!(flat.kbd_ranges.len(), 2);
        assert_eq!(&flat.text[flat.kbd_ranges[0].clone()], "Ctrl");
        assert_eq!(&flat.text[flat.kbd_ranges[1].clone()], "F");
        assert!(flat.code_ranges.is_empty());
    }

    #[test]
    fn nested_details_toggles_keep_ordinals_flats_and_search_aligned() {
        let source = "<details open>\n<summary>Outer</summary>\n\nbefore inner\n\n<details>\n<summary>Inner</summary>\n\ninner body unique\n\n</details>\n\nafter inner\n\n</details>\n";
        let mut view = MarkdownView::new();
        view.set_text(source, false);
        let pal = palette();
        let selection = TranscriptSelection::default();

        let ctx1 = Ctx::new("row", &pal, Metrics::BODY, selection.clone());
        assert!(markdown(&view, &ctx1).is_some());
        let first: std::collections::HashMap<usize, String> = view
            .flats
            .borrow()
            .iter()
            .map(|(ordinal, flat)| (*ordinal, flat.text.to_string()))
            .collect();
        let after_ord = first
            .iter()
            .find_map(|(ordinal, text)| (text == "after inner").then_some(*ordinal))
            .expect("sibling after inner details rendered");
        let inner_summary_ord = first
            .iter()
            .find_map(|(ordinal, text)| (text == "Inner").then_some(*ordinal))
            .expect("inner summary rendered");
        assert!(!first.values().any(|text| text == "inner body unique"));

        let after_matches = view
            .search_matches(&Regex::new("after inner").unwrap(), 10)
            .0;
        assert_eq!(after_matches.len(), 1);
        assert_eq!(after_matches[0].ordinal, after_ord);

        view.open_details
            .borrow_mut()
            .insert(inner_summary_ord, true);
        let ctx2 = Ctx::new("row", &pal, Metrics::BODY, selection);
        assert!(markdown(&view, &ctx2).is_some());
        let second: std::collections::HashMap<usize, String> = view
            .flats
            .borrow()
            .iter()
            .map(|(ordinal, flat)| (*ordinal, flat.text.to_string()))
            .collect();
        for (ordinal, text) in &first {
            if let Some(next_text) = second.get(ordinal) {
                assert_eq!(
                    text, next_text,
                    "cached flat text for ordinal {ordinal} changed when inner details opened"
                );
            }
        }
        let inner_body_ord = second
            .iter()
            .find_map(|(ordinal, text)| (text == "inner body unique").then_some(*ordinal))
            .expect("inner body rendered after expanding inner details");
        assert_ne!(inner_body_ord, after_ord);
        let inner_matches = view
            .search_matches(&Regex::new("inner body unique").unwrap(), 10)
            .0;
        assert_eq!(inner_matches.len(), 1);
        assert_eq!(inner_matches[0].ordinal, inner_body_ord);

        let block = &view.parser.tree().blocks[0].block;
        let ctx3 = Ctx::new("row", &pal, Metrics::BODY, TranscriptSelection::default());
        let _ = render_block(block, &ctx3);
        assert_eq!(ctx3.next_ordinal.get(), block_ordinal_count(block));
    }

    #[test]
    fn frontmatter_search_ordinal_matches_selectable_flat() {
        let source = "---\ntitle: Demo\ntags:\n  - one\n  - two\n---\n\nBody.\n";
        let mut view = MarkdownView::new();
        view.set_text(source, false);
        let pal = palette();
        let ctx = Ctx::new("row", &pal, Metrics::BODY, TranscriptSelection::default());
        assert!(view.render_top_block(0, &ctx).is_some());
        let flat_text = view
            .flats
            .borrow()
            .get(&0)
            .map(|flat| flat.text.to_string());
        assert_eq!(
            flat_text.as_deref(),
            Some("title: Demo\ntags:\n  - one\n  - two")
        );

        let (matches, limited) = view.search_matches(&Regex::new("- two").unwrap(), 10);
        assert!(!limited);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].ordinal, 0);
        assert_eq!(
            &flat_text.as_deref().unwrap()[matches[0].range.clone()],
            "- two"
        );
    }

    #[test]
    fn streaming_append_preserves_wrap_and_details_toggles() {
        let mut view = MarkdownView::new();
        view.set_text(
            "<details>\n<summary>S</summary>\n\nbody\n\n</details>\n\n```rust\nlet a = 1;\n",
            true,
        );
        let details_ordinal = block_ordinal_base(0);
        let code_ordinal = block_ordinal_base(1);
        view.open_details.borrow_mut().insert(details_ordinal, true);
        view.unwrapped_code_blocks.borrow_mut().insert(code_ordinal);
        view.volatile_from.set(block_ordinal_base(1));

        view.set_text(
            "<details>\n<summary>S</summary>\n\nbody\n\n</details>\n\n```rust\nlet a = 1;\nlet b = 2;\n",
            true,
        );
        assert!(view.open_details.borrow().contains_key(&details_ordinal));
        assert!(view.unwrapped_code_blocks.borrow().contains(&code_ordinal));

        view.set_text("# different", false);
        assert!(view.open_details.borrow().is_empty());
        assert!(view.unwrapped_code_blocks.borrow().is_empty());
    }
}
