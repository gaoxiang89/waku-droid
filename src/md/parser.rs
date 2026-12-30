//! Block-level markdown parsing over `pulldown-cmark`.
//!
//! A full parse produces a [`BlockTree`]: top-level blocks paired with their
//! byte ranges in the source. The range start of the second-to-last
//! source-level block is a *stable boundary* — appending to the source cannot
//! change anything before it (see [`IncrementalParser::settled_prefix`] for
//! why the final block alone is not enough) — which is what
//! [`IncrementalParser`] exploits so a streamed delta costs roughly
//! O(delta + last two blocks) instead of O(document).
//!
//! Soundness guard: link reference definitions (`[label]: url`) resolve
//! non-locally, so a source containing one drops back to full reparses.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;

use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag,
};
use regex::Regex;

/// CommonMark only recognizes angle-bracket autolinks. Transcript content is
/// conversational, so bare web URLs should be useful without requiring the
/// author to write `<https://...>` or `[label](https://...)`.
static BARE_WEB_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\bhttps?://[^\s<>"`\\]+"#).expect("bare web URL regex should compile")
});

// ── Tree model ─────────────────────────────────────────────────────────────

/// Inline styling threaded through nested emphasis and links.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    /// Inline `<kbd>` keyboard keycap.
    pub kbd: bool,
    /// An indivisible LaTeX expression, kept separate from adjacent math runs.
    pub math: bool,
    pub strikethrough: bool,
    /// Superscript (`<sup>` or footnote reference).
    pub sup: bool,
    /// Subscript (`<sub>`).
    pub sub: bool,
    /// Destination URL when inside a link.
    pub link: Option<String>,
}

/// GitHub Flavored Markdown alert/callout kind (`> [!NOTE]`, etc.).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CalloutKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

/// One image inside a standalone or horizontal image row.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageItem {
    pub url: String,
    pub alt: String,
    pub link: Option<String>,
}

/// One run of identically styled inline text.
#[derive(Clone, Debug, PartialEq)]
pub struct InlineRun {
    pub text: String,
    pub style: InlineStyle,
}

impl InlineRun {
    fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: InlineStyle::default(),
        }
    }
}

/// GFM column alignment. Unspecified renders as `Left`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TableAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// A list item: its blocks plus an optional task-list checkbox state.
#[derive(Clone, Debug, PartialEq)]
pub struct ListItem {
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

/// One piece of inline content. Images interrupt a run of text rather than
/// styling it, so they cannot be an [`InlineStyle`] flag.
#[derive(Clone, Debug, PartialEq)]
enum InlinePiece {
    Run(InlineRun),
    Image {
        url: String,
        alt: String,
        style: InlineStyle,
    },
    DisplayMath {
        latex: String,
        style: InlineStyle,
    },
}

/// A markdown block. Containers nest.
#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Paragraph {
        runs: Vec<InlineRun>,
    },
    /// A standalone image. Inline images split their paragraph so the text
    /// before and after keeps its order around them.
    Image {
        url: String,
        alt: String,
        link: Option<String>,
    },
    /// Two or more consecutive images separated only by whitespace (such as a
    /// README badge strip), laid out horizontally in a wrapping row.
    ImageRow {
        images: Vec<ImageItem>,
    },
    Heading {
        level: u8,
        runs: Vec<InlineRun>,
    },
    CodeBlock {
        language: Option<String>,
        code: String,
    },
    DisplayMath {
        latex: String,
    },
    BlockQuote {
        kind: Option<CalloutKind>,
        children: Vec<Block>,
    },
    /// YAML frontmatter (`--- ... ---`) at the start of a document, kept verbatim.
    Frontmatter {
        raw: String,
    },
    /// A GFM/Markdown footnote definition (`[^label]: ...`).
    Footnote {
        label: String,
        children: Vec<Block>,
    },
    /// A collapsible `<details><summary>...</summary>...</details>` block.
    Details {
        summary: Vec<InlineRun>,
        children: Vec<Block>,
        open: bool,
    },
    List {
        /// `Some(n)` for an ordered list starting at `n`.
        ordered_start: Option<u64>,
        items: Vec<ListItem>,
    },
    Table {
        header: Vec<Vec<InlineRun>>,
        rows: Vec<Vec<Vec<InlineRun>>>,
        align: Vec<TableAlign>,
    },
    Rule,
}

/// A top-level block plus its byte range in the source.
#[derive(Clone, Debug, PartialEq)]
pub struct TopBlock {
    pub range: Range<usize>,
    pub block: Block,
}

/// Top-level blocks in document order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlockTree {
    pub blocks: Vec<TopBlock>,
}

#[cfg(test)]
impl BlockTree {
    pub fn len(&self) -> usize {
        self.blocks.len()
    }
}

// ── Full parse ─────────────────────────────────────────────────────────────

fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
        | Options::ENABLE_GFM
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
}

/// Parse a whole source into a [`BlockTree`].
pub fn parse(source: &str) -> BlockTree {
    let events = Parser::new_ext(source, options())
        .into_offset_iter()
        .collect::<Vec<_>>();
    let mut cursor = Cursor {
        source,
        events: &events,
        index: 0,
    };
    BlockTree {
        blocks: fold_top_details(parse_raw_sequence(&mut cursor, true)),
    }
}

/// Convert heading text into a GitHub-compatible anchor slug (underscores kept,
/// whitespace to `-`, punctuation removed, ASCII/non-ASCII letters lowercased).
pub fn heading_slug(text: &str) -> String {
    let mut slug = String::with_capacity(text.len());
    for ch in text.trim().chars() {
        if ch.is_alphanumeric() || matches!(ch, '_' | '-') {
            slug.extend(ch.to_lowercase());
        } else if ch.is_whitespace() {
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

/// Plain text of inline runs, used for slug generation and summaries.
pub fn runs_plain_text(runs: &[InlineRun]) -> String {
    let mut out = String::new();
    for run in runs {
        out.push_str(&run.text);
    }
    out
}

/// Build an anchor lookup table (`slug -> top-level block index`) for a parsed
/// document, matching GitHub's duplicate-heading `-1`, `-2` suffixing and
/// footnote `#fn-{label}` targets.
pub fn anchor_map(blocks: &[TopBlock]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (index, top) in blocks.iter().enumerate() {
        match &top.block {
            Block::Heading { runs, .. } => {
                let base = heading_slug(&runs_plain_text(runs));
                if base.is_empty() {
                    continue;
                }
                let count = seen.entry(base.clone()).or_insert(0);
                let slug = loop {
                    let candidate = if *count == 0 {
                        base.clone()
                    } else {
                        format!("{base}-{count}")
                    };
                    *count += 1;
                    if !map.contains_key(&candidate) {
                        break candidate;
                    }
                };
                map.insert(slug, index);
            }
            Block::Footnote { label, .. } => {
                map.entry(format!("fn-{}", label.to_lowercase()))
                    .or_insert(index);
            }
            _ => {}
        }
    }
    map
}

struct Cursor<'a, 'e> {
    source: &'a str,
    events: &'a [(Event<'e>, Range<usize>)],
    index: usize,
}

impl<'a, 'e> Cursor<'a, 'e> {
    fn peek(&self) -> Option<&(Event<'e>, Range<usize>)> {
        self.events.get(self.index)
    }

    fn peek_event(&self) -> Option<&Event<'e>> {
        self.peek().map(|(event, _)| event)
    }

    fn bump(&mut self) {
        self.index += 1;
    }

    fn next(&mut self) -> Option<(Event<'e>, Range<usize>)> {
        let item = self.events.get(self.index).cloned();
        if item.is_some() {
            self.index += 1;
        }
        item
    }

    fn next_event(&mut self) -> Option<Event<'e>> {
        self.next().map(|(event, _)| event)
    }
}

fn is_block_tag(tag: &Tag) -> bool {
    matches!(
        tag,
        Tag::Paragraph
            | Tag::Heading { .. }
            | Tag::CodeBlock(_)
            | Tag::BlockQuote(_)
            | Tag::List(_)
            | Tag::Item
            | Tag::Table(_)
            | Tag::HtmlBlock
            | Tag::FootnoteDefinition(_)
            | Tag::MetadataBlock(_)
    )
}

fn callout_kind(kind: Option<BlockQuoteKind>) -> Option<CalloutKind> {
    match kind? {
        BlockQuoteKind::Note => Some(CalloutKind::Note),
        BlockQuoteKind::Tip => Some(CalloutKind::Tip),
        BlockQuoteKind::Important => Some(CalloutKind::Important),
        BlockQuoteKind::Warning => Some(CalloutKind::Warning),
        BlockQuoteKind::Caution => Some(CalloutKind::Caution),
    }
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// Consume a `Start(tag)` and everything through its matching `End`. Unknown
/// containers are transparent: their children splice into the parent.
fn parse_started_block(cursor: &mut Cursor) -> Vec<Block> {
    let Some(Event::Start(tag)) = cursor.next_event() else {
        return Vec::new();
    };
    match tag {
        Tag::Paragraph => pieces_into_blocks(parse_inline_container(cursor)),
        Tag::Heading { level, .. } => vec![Block::Heading {
            level: heading_level(level),
            runs: pieces_into_runs(parse_inline_container(cursor)),
        }],
        Tag::CodeBlock(kind) => {
            let language = match kind {
                CodeBlockKind::Fenced(info) => info
                    .split_whitespace()
                    .next()
                    .filter(|language| !language.is_empty())
                    .map(str::to_owned),
                CodeBlockKind::Indented => None,
            };
            let mut code = String::new();
            loop {
                match cursor.next_event() {
                    Some(Event::Text(text)) => code.push_str(&text),
                    Some(Event::End(_)) | None => break,
                    Some(_) => {}
                }
            }
            // Fenced blocks carry a trailing newline; rendering is per line so
            // the empty final line would otherwise add a phantom row.
            if code.ends_with('\n') {
                code.pop();
            }
            vec![Block::CodeBlock { language, code }]
        }
        Tag::BlockQuote(kind) => vec![Block::BlockQuote {
            kind: callout_kind(kind),
            children: parse_block_sequence(cursor),
        }],
        Tag::MetadataBlock(_) => {
            let mut raw = String::new();
            loop {
                match cursor.next_event() {
                    Some(Event::Text(text)) => raw.push_str(&text),
                    Some(Event::End(_)) | None => break,
                    Some(_) => {}
                }
            }
            let raw = raw.trim().to_owned();
            if raw.is_empty() {
                Vec::new()
            } else {
                vec![Block::Frontmatter { raw }]
            }
        }
        Tag::FootnoteDefinition(label) => vec![Block::Footnote {
            label: label.to_string(),
            children: parse_block_sequence(cursor),
        }],
        Tag::List(ordered_start) => {
            let mut items = Vec::new();
            loop {
                match cursor.peek_event() {
                    Some(Event::Start(Tag::Item)) => {
                        cursor.bump();
                        items.push(parse_list_item(cursor));
                    }
                    Some(Event::End(_)) | None => {
                        cursor.bump();
                        break;
                    }
                    Some(_) => cursor.bump(),
                }
            }
            vec![Block::List {
                ordered_start,
                items,
            }]
        }
        Tag::Table(alignments) => {
            let align = alignments
                .iter()
                .map(|alignment| match alignment {
                    Alignment::Center => TableAlign::Center,
                    Alignment::Right => TableAlign::Right,
                    Alignment::None | Alignment::Left => TableAlign::Left,
                })
                .collect();
            vec![parse_table(cursor, align)]
        }
        Tag::HtmlBlock => {
            let mut text = String::new();
            loop {
                match cursor.next_event() {
                    Some(Event::Html(chunk) | Event::Text(chunk)) => text.push_str(&chunk),
                    Some(Event::End(_)) | None => break,
                    Some(_) => {}
                }
            }
            html_block_to_blocks(&text)
        }
        // Transparent containers (anything a future pulldown-cmark adds).
        _ => parse_block_sequence(cursor),
    }
}

enum RawTopBlock {
    Block(TopBlock),
    DetailsOpen {
        range: Range<usize>,
        summary: Vec<InlineRun>,
        open: bool,
        leading: Vec<Block>,
    },
    DetailsClose {
        range: Range<usize>,
    },
}

fn parse_html_block_raw(cursor: &mut Cursor, range: Range<usize>) -> Vec<RawTopBlock> {
    let Some(Event::Start(Tag::HtmlBlock)) = cursor.next_event() else {
        return Vec::new();
    };
    let mut text = String::new();
    loop {
        match cursor.next_event() {
            Some(Event::Html(chunk) | Event::Text(chunk)) => text.push_str(&chunk),
            Some(Event::End(_)) | None => break,
            Some(_) => {}
        }
    }
    let cleaned = strip_html_comments(&text);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Some((open, summary, body, closed)) = parse_details_open(trimmed) {
        if closed {
            let children = if body.trim().is_empty() {
                Vec::new()
            } else {
                parse(body)
                    .blocks
                    .into_iter()
                    .map(|top| top.block)
                    .collect()
            };
            return vec![RawTopBlock::Block(TopBlock {
                range,
                block: Block::Details {
                    summary,
                    children,
                    open,
                },
            })];
        }
        let leading = if body.trim().is_empty() {
            Vec::new()
        } else {
            parse(body)
                .blocks
                .into_iter()
                .map(|top| top.block)
                .collect()
        };
        return vec![RawTopBlock::DetailsOpen {
            range,
            summary,
            open,
            leading,
        }];
    }
    if is_details_close(trimmed) {
        return vec![RawTopBlock::DetailsClose { range }];
    }
    html_block_to_blocks(trimmed)
        .into_iter()
        .map(|block| {
            RawTopBlock::Block(TopBlock {
                range: range.clone(),
                block,
            })
        })
        .collect()
}

fn fold_top_details(raw: Vec<RawTopBlock>) -> Vec<TopBlock> {
    let mut out = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        match &raw[index] {
            RawTopBlock::Block(top) => {
                out.push(top.clone());
                index += 1;
            }
            RawTopBlock::DetailsOpen {
                range,
                summary,
                open,
                leading,
            } => {
                let mut depth = 1usize;
                let mut scan = index + 1;
                while scan < raw.len() {
                    match &raw[scan] {
                        RawTopBlock::DetailsOpen { .. } => depth += 1,
                        RawTopBlock::DetailsClose { .. } => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        RawTopBlock::Block(_) => {}
                    }
                    scan += 1;
                }
                let inner_end = scan.min(raw.len());
                let end_offset = match raw.get(scan) {
                    Some(RawTopBlock::DetailsClose { range }) => range.end,
                    _ => {
                        raw.get(inner_end.saturating_sub(1))
                            .map_or(range.end, |item| match item {
                                RawTopBlock::Block(top) => top.range.end,
                                RawTopBlock::DetailsOpen { range, .. }
                                | RawTopBlock::DetailsClose { range } => range.end,
                            })
                    }
                };
                let mut children = leading.clone();
                let nested = fold_top_details(
                    raw[index + 1..inner_end]
                        .iter()
                        .map(|item| match item {
                            RawTopBlock::Block(top) => RawTopBlock::Block(top.clone()),
                            RawTopBlock::DetailsOpen {
                                range,
                                summary,
                                open,
                                leading,
                            } => RawTopBlock::DetailsOpen {
                                range: range.clone(),
                                summary: summary.clone(),
                                open: *open,
                                leading: leading.clone(),
                            },
                            RawTopBlock::DetailsClose { range } => RawTopBlock::DetailsClose {
                                range: range.clone(),
                            },
                        })
                        .collect(),
                );
                children.extend(nested.into_iter().map(|top| top.block));
                out.push(TopBlock {
                    range: range.start..end_offset,
                    block: Block::Details {
                        summary: summary.clone(),
                        children,
                        open: *open,
                    },
                });
                index = if scan < raw.len() {
                    scan + 1
                } else {
                    raw.len()
                };
            }
            RawTopBlock::DetailsClose { .. } => {
                // Orphan closing tag; skip rather than polluting prose.
                index += 1;
            }
        }
    }
    out
}

fn strip_html_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 4..].find("-->") {
            rest = &rest[start + 4 + end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn parse_details_open(text: &str) -> Option<(bool, Vec<InlineRun>, &str, bool)> {
    let lower = text.to_ascii_lowercase();
    if !lower.starts_with("<details") {
        return None;
    }
    let after_name = lower.as_bytes().get(8).copied()?;
    if !matches!(after_name, b'>' | b' ' | b'\t' | b'\n' | b'\r') {
        return None;
    }
    let tag_end = text.find('>')?;
    let open_attr = lower[8..tag_end]
        .split_whitespace()
        .any(|part| part == "open" || part.starts_with("open="));
    let mut rest = &text[tag_end + 1..];
    let closed = if let Some(close_pos) = rest.to_ascii_lowercase().rfind("</details>") {
        rest = &rest[..close_pos];
        true
    } else {
        false
    };
    let rest_trimmed = rest.trim_start();
    let lower_rest = rest_trimmed.to_ascii_lowercase();
    let (summary_text, body) = if lower_rest.starts_with("<summary") {
        if let Some(sum_tag_end) = rest_trimmed.find('>') {
            let after_open = &rest_trimmed[sum_tag_end + 1..];
            if let Some(sum_close) = after_open.to_ascii_lowercase().find("</summary>") {
                (
                    after_open[..sum_close].trim(),
                    &after_open[sum_close + "</summary>".len()..],
                )
            } else {
                ("Details", rest_trimmed)
            }
        } else {
            ("Details", rest_trimmed)
        }
    } else {
        ("Details", rest_trimmed)
    };
    let summary_runs = parse_inline_snippet(summary_text);
    let summary = if summary_runs.is_empty() {
        vec![InlineRun::plain("Details")]
    } else {
        summary_runs
    };
    Some((open_attr, summary, body, closed))
}

fn is_details_close(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case("</details>")
}

fn parse_inline_snippet(snippet: &str) -> Vec<InlineRun> {
    let parsed = parse(snippet);
    for top in parsed.blocks {
        if let Block::Paragraph { runs } = top.block {
            return runs;
        }
    }
    if snippet.is_empty() {
        Vec::new()
    } else {
        vec![InlineRun::plain(snippet)]
    }
}

fn html_block_to_blocks(raw: &str) -> Vec<Block> {
    let cleaned = strip_html_comments(raw);
    let trimmed = cleaned.trim_end_matches('\n');
    if trimmed.trim().is_empty() {
        return Vec::new();
    }
    if let Some((open, summary, body, true)) = parse_details_open(trimmed.trim()) {
        let children = if body.trim().is_empty() {
            Vec::new()
        } else {
            parse(body)
                .blocks
                .into_iter()
                .map(|top| top.block)
                .collect()
        };
        return vec![Block::Details {
            summary,
            children,
            open,
        }];
    }
    if let Some(images) = extract_html_images_block(trimmed.trim()) {
        return match images.len() {
            0 => Vec::new(),
            1 => {
                let image = images.into_iter().next().unwrap();
                vec![Block::Image {
                    url: image.url,
                    alt: image.alt,
                    link: image.link,
                }]
            }
            _ => vec![Block::ImageRow { images }],
        };
    }
    vec![Block::Paragraph {
        runs: vec![InlineRun::plain(trimmed)],
    }]
}

/// Extract standalone `<img ...>` (optionally wrapped in `<p>`, `<div>`, `<a>`)
/// from an HTML block — common in GitHub README headers and badge strips.
fn extract_html_images_block(text: &str) -> Option<Vec<ImageItem>> {
    let lower = text.to_ascii_lowercase();
    if !lower.contains("<img") {
        return None;
    }
    let mut images = Vec::new();
    let mut rest = text;
    let mut active_link: Option<String> = None;
    while !rest.is_empty() {
        let trimmed = rest.trim_start();
        if trimmed.is_empty() {
            break;
        }
        if !trimmed.starts_with('<') {
            // Contains non-tag prose; keep the raw HTML block intact.
            return None;
        }
        let close = trimmed.find('>')?;
        let tag = &trimmed[..=close];
        let tag_lower = tag.to_ascii_lowercase();
        if tag_lower.starts_with("<img") {
            let src = html_attr(tag, "src")?;
            let alt = html_attr(tag, "alt").unwrap_or_default();
            images.push(ImageItem {
                url: src,
                alt,
                link: active_link.clone(),
            });
        } else if tag_lower.starts_with("<a ")
            || tag_lower.starts_with("<a\t")
            || tag_lower.starts_with("<a\n")
        {
            active_link = html_attr(tag, "href");
        } else if tag_lower.starts_with("</a") {
            active_link = None;
        } else if matches!(
            tag_name(&tag_lower),
            Some(
                "p" | "/p"
                    | "div"
                    | "/div"
                    | "picture"
                    | "/picture"
                    | "source"
                    | "br"
                    | "center"
                    | "/center"
            )
        ) {
            // Structural wrapper around images.
        } else {
            return None;
        }
        rest = &trimmed[close + 1..];
    }
    (!images.is_empty()).then_some(images)
}

fn tag_name(tag_lower: &str) -> Option<&str> {
    let inner = tag_lower
        .strip_prefix('<')?
        .trim_end_matches('>')
        .trim_end_matches('/')
        .trim();
    inner.split_whitespace().next()
}

fn html_attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut search = 0;
    while let Some(pos) = lower[search..].find(name) {
        let start = search + pos;
        let before_ok = start == 0
            || lower.as_bytes()[start - 1].is_ascii_whitespace()
            || lower.as_bytes()[start - 1] == b'<';
        let after = start + name.len();
        if before_ok {
            let rest = tag[after..].trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let rest = rest.trim_start();
                if let Some(quote) = rest.chars().next().filter(|&c| c == '"' || c == '\'') {
                    let value_rest = &rest[1..];
                    if let Some(end) = value_rest.find(quote) {
                        return Some(value_rest[..end].to_owned());
                    }
                } else {
                    let end = rest
                        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
                        .unwrap_or(rest.len());
                    if end > 0 {
                        return Some(rest[..end].to_owned());
                    }
                }
            }
        }
        search = after;
    }
    None
}

/// Parse a list item, lifting a leading task-list marker out of its content.
fn parse_list_item(cursor: &mut Cursor) -> ListItem {
    let task = match cursor.peek_event() {
        Some(Event::TaskListMarker(checked)) => {
            let checked = *checked;
            cursor.bump();
            Some(checked)
        }
        _ => None,
    };
    ListItem {
        task,
        blocks: parse_block_sequence(cursor),
    }
}

/// Inline HTML tag state active within one inline container (`<kbd>`, `<sup>`,
/// `<sub>`, `<a href="...">`).
#[derive(Default)]
struct HtmlInlineState {
    kbd: u8,
    sup: u8,
    sub: u8,
    links: Vec<String>,
}

impl HtmlInlineState {
    fn apply(&self, base: &InlineStyle) -> InlineStyle {
        let mut style = base.clone();
        if self.kbd > 0 {
            style.kbd = true;
        }
        if self.sup > 0 {
            style.sup = true;
        }
        if self.sub > 0 {
            style.sub = true;
        }
        if style.link.is_none()
            && let Some(link) = self.links.last()
        {
            style.link = Some(link.clone());
        }
        style
    }
}

/// Parse blocks until the container's `End` (which is consumed). Bare inline
/// events — tight list items — accumulate into an implicit paragraph, and
/// multi-block `<details>` are folded across HTML-block boundaries just like
/// at the document root.
fn parse_block_sequence(cursor: &mut Cursor) -> Vec<Block> {
    fold_top_details(parse_raw_sequence(cursor, false))
        .into_iter()
        .map(|top| top.block)
        .collect()
}

/// Shared block collector behind document and container sequences.
///
/// `top_level` selects document behavior (stray inline events skipped, stray
/// `End` skipped) versus container behavior (tight-list inline runs gathered
/// into implicit paragraphs, `End` consumed to terminate the sequence).
fn parse_raw_sequence(cursor: &mut Cursor, top_level: bool) -> Vec<RawTopBlock> {
    let mut raw: Vec<RawTopBlock> = Vec::new();
    let mut inline: Vec<InlinePiece> = Vec::new();
    let mut inline_range = 0..0;
    let mut html = HtmlInlineState::default();

    while let Some(event) = cursor.peek_event() {
        let is_end = matches!(event, Event::End(_));
        let is_rule = matches!(event, Event::Rule);
        let is_html_block = matches!(event, Event::Start(Tag::HtmlBlock));
        let is_block_start = matches!(event, Event::Start(tag) if is_block_tag(tag));
        let range = cursor.peek().map(|(_, r)| r.clone()).unwrap_or(0..0);

        if is_end {
            flush_inline_raw(&mut raw, &mut inline, inline_range.clone());
            cursor.bump();
            if !top_level {
                break;
            }
            continue;
        }
        if is_rule {
            flush_inline_raw(&mut raw, &mut inline, inline_range.clone());
            html = HtmlInlineState::default();
            cursor.bump();
            raw.push(RawTopBlock::Block(TopBlock {
                range,
                block: Block::Rule,
            }));
            continue;
        }
        if is_block_start {
            flush_inline_raw(&mut raw, &mut inline, inline_range.clone());
            html = HtmlInlineState::default();
            if is_html_block {
                raw.extend(parse_html_block_raw(cursor, range));
            } else {
                for block in parse_started_block(cursor) {
                    raw.push(RawTopBlock::Block(TopBlock {
                        range: range.clone(),
                        block,
                    }));
                }
            }
            continue;
        }

        if top_level {
            // Stray inline events at the document root should not occur.
            cursor.bump();
        } else {
            if inline.is_empty() {
                inline_range.start = range.start;
            }
            parse_inline_event(cursor, &mut inline, &InlineStyle::default(), &mut html);
            inline_range.end = cursor
                .events
                .get(cursor.index.saturating_sub(1))
                .map_or(range.end, |(_, r)| r.end);
        }
    }
    if !inline.is_empty() {
        let end = cursor
            .peek()
            .map_or(cursor.source.len(), |(_, range)| range.start);
        inline_range.end = end.max(inline_range.start);
    }
    flush_inline_raw(&mut raw, &mut inline, inline_range);
    raw
}

fn flush_inline_raw(
    raw: &mut Vec<RawTopBlock>,
    inline: &mut Vec<InlinePiece>,
    range: Range<usize>,
) {
    if inline.is_empty() {
        return;
    }
    for block in pieces_into_blocks(merge_pieces(std::mem::take(inline))) {
        raw.push(RawTopBlock::Block(TopBlock {
            range: range.clone(),
            block,
        }));
    }
}

fn parse_table(cursor: &mut Cursor, align: Vec<TableAlign>) -> Block {
    let mut header = Vec::new();
    let mut rows = Vec::new();
    loop {
        match cursor.peek_event() {
            Some(Event::Start(Tag::TableHead)) => {
                cursor.bump();
                header = parse_table_row(cursor);
            }
            Some(Event::Start(Tag::TableRow)) => {
                cursor.bump();
                rows.push(parse_table_row(cursor));
            }
            Some(Event::End(_)) | None => {
                cursor.bump();
                break;
            }
            Some(_) => cursor.bump(),
        }
    }
    Block::Table {
        header,
        rows,
        align,
    }
}

fn parse_table_row(cursor: &mut Cursor) -> Vec<Vec<InlineRun>> {
    let mut cells = Vec::new();
    loop {
        match cursor.peek_event() {
            Some(Event::Start(Tag::TableCell)) => {
                cursor.bump();
                // A table cell is one line of text; an image there degrades to
                // its alt rather than breaking the row's geometry.
                cells.push(pieces_into_runs(parse_inline_container(cursor)));
            }
            Some(Event::End(_)) | None => {
                cursor.bump();
                break;
            }
            Some(_) => cursor.bump(),
        }
    }
    cells
}

/// Collect inline pieces until the container's `End` (which is consumed).
fn parse_inline_container(cursor: &mut Cursor) -> Vec<InlinePiece> {
    let mut pieces = Vec::new();
    let mut html = HtmlInlineState::default();
    while let Some(event) = cursor.peek_event() {
        if matches!(event, Event::End(_)) {
            cursor.bump();
            break;
        }
        parse_inline_event(cursor, &mut pieces, &InlineStyle::default(), &mut html);
    }
    merge_pieces(pieces)
}

/// Split inline pieces into blocks, so images become their own block and the
/// text around them keeps its order. Consecutive images separated only by
/// whitespace collapse into a horizontal [`Block::ImageRow`].
fn pieces_into_blocks(pieces: Vec<InlinePiece>) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut runs: Vec<InlineRun> = Vec::new();
    for piece in pieces {
        match piece {
            InlinePiece::Run(run) => runs.push(run),
            InlinePiece::Image { url, alt, style } => {
                let only_whitespace = runs.iter().all(|run| run.text.trim().is_empty());
                if only_whitespace
                    && matches!(
                        blocks.last(),
                        Some(Block::Image { .. } | Block::ImageRow { .. })
                    )
                {
                    runs.clear();
                    let next_item = ImageItem {
                        url,
                        alt,
                        link: style.link,
                    };
                    match blocks.last_mut() {
                        Some(Block::ImageRow { images }) => images.push(next_item),
                        Some(last @ Block::Image { .. }) => {
                            let Block::Image { url, alt, link } =
                                std::mem::replace(last, Block::Rule)
                            else {
                                unreachable!()
                            };
                            *last = Block::ImageRow {
                                images: vec![ImageItem { url, alt, link }, next_item],
                            };
                        }
                        _ => unreachable!(),
                    }
                    continue;
                }
                if !runs.is_empty() {
                    blocks.push(Block::Paragraph {
                        runs: std::mem::take(&mut runs),
                    });
                }
                blocks.push(Block::Image {
                    url,
                    alt,
                    link: style.link,
                });
            }
            InlinePiece::DisplayMath { latex, .. } => {
                if !runs.is_empty() {
                    blocks.push(Block::Paragraph {
                        runs: std::mem::take(&mut runs),
                    });
                }
                blocks.push(Block::DisplayMath { latex });
            }
        }
    }
    if !runs.is_empty() {
        blocks.push(Block::Paragraph { runs });
    }
    blocks
}

/// Flatten pieces to runs for contexts that cannot host a block-level image.
fn pieces_into_runs(pieces: Vec<InlinePiece>) -> Vec<InlineRun> {
    merge_runs(
        pieces
            .into_iter()
            .map(|piece| match piece {
                InlinePiece::Run(run) => run,
                InlinePiece::Image { alt, style, .. } => InlineRun { text: alt, style },
                InlinePiece::DisplayMath { latex, style } => InlineRun {
                    text: latex,
                    style: InlineStyle {
                        math: true,
                        ..style
                    },
                },
            })
            .collect(),
    )
}

/// Consume one inline event, appending its runs with `style` applied. Nested
/// emphasis and links recurse with an extended style.
fn parse_inline_event(
    cursor: &mut Cursor,
    pieces: &mut Vec<InlinePiece>,
    style: &InlineStyle,
    html: &mut HtmlInlineState,
) {
    let Some((event, range)) = cursor.next() else {
        return;
    };
    let effective = html.apply(style);
    match event {
        Event::Text(text) => {
            if try_parse_backslash_math(cursor, &text, &range, &effective, pieces) {
                return;
            }
            pieces.push(InlinePiece::Run(InlineRun {
                text: text.to_string(),
                style: effective,
            }));
        }
        Event::Code(text) => {
            let mut style = effective;
            style.code = true;
            pieces.push(InlinePiece::Run(InlineRun {
                text: text.to_string(),
                style,
            }));
        }
        Event::InlineMath(text) => {
            let mut style = effective;
            style.math = true;
            pieces.push(InlinePiece::Run(InlineRun {
                text: text.into_string(),
                style,
            }));
        }
        Event::DisplayMath(text) => pieces.push(InlinePiece::DisplayMath {
            latex: text.into_string(),
            style: effective,
        }),
        // A hard or soft break inside a paragraph is a line break in the
        // rendered run: shaped text splits on '\n' on its own.
        Event::SoftBreak | Event::HardBreak => pieces.push(InlinePiece::Run(InlineRun {
            text: "\n".to_owned(),
            style: effective,
        })),
        Event::Start(Tag::Image {
            dest_url, title, ..
        }) => {
            // The image's children are its alt text.
            let mut alt_pieces = Vec::new();
            let mut alt_html = HtmlInlineState::default();
            while let Some(event) = cursor.peek_event() {
                if matches!(event, Event::End(_)) {
                    cursor.bump();
                    break;
                }
                parse_inline_event(
                    cursor,
                    &mut alt_pieces,
                    &InlineStyle::default(),
                    &mut alt_html,
                );
            }
            let alt = pieces_into_runs(alt_pieces)
                .into_iter()
                .map(|run| run.text)
                .collect::<String>();
            let alt = if alt.trim().is_empty() {
                title.to_string()
            } else {
                alt
            };
            pieces.push(InlinePiece::Image {
                url: dest_url.to_string(),
                alt,
                style: effective,
            });
        }
        Event::Start(tag) => {
            let mut nested = style.clone();
            match &tag {
                Tag::Emphasis => nested.italic = true,
                Tag::Strong => nested.bold = true,
                Tag::Strikethrough => nested.strikethrough = true,
                Tag::Link { dest_url, .. } => nested.link = Some(dest_url.to_string()),
                _ => {}
            }
            while let Some(event) = cursor.peek_event() {
                if matches!(event, Event::End(_)) {
                    cursor.bump();
                    break;
                }
                parse_inline_event(cursor, pieces, &nested, html);
            }
        }
        Event::Html(text) | Event::InlineHtml(text) => {
            handle_inline_html(&text, pieces, &effective, html);
        }
        Event::FootnoteReference(label) => {
            let mut ref_style = effective;
            ref_style.sup = true;
            if ref_style.link.is_none() {
                ref_style.link = Some(format!("#fn-{}", label.to_lowercase()));
            }
            pieces.push(InlinePiece::Run(InlineRun {
                text: format!("[{label}]"),
                style: ref_style,
            }));
        }
        Event::TaskListMarker(checked) => pieces.push(InlinePiece::Run(InlineRun {
            text: if checked { "[x] " } else { "[ ] " }.to_owned(),
            style: effective,
        })),
        Event::End(_) | Event::Rule => {}
    }
}

fn has_odd_preceding_backslashes(source: &str, pos: usize) -> bool {
    if pos == 0 {
        return false;
    }
    let backslashes = source.as_bytes()[..pos]
        .iter()
        .rev()
        .take_while(|&&byte| byte == b'\\')
        .count();
    backslashes % 2 == 1
}

/// Match LaTeX `\(...\)` (inline) and `\[...\]` (display) math spans directly
/// against `cursor.source` using the exact byte ranges from pulldown-cmark, so
/// code spans/blocks are never touched and inner TeX punctuation stays verbatim.
fn try_parse_backslash_math(
    cursor: &mut Cursor,
    text: &str,
    range: &Range<usize>,
    style: &InlineStyle,
    pieces: &mut Vec<InlinePiece>,
) -> bool {
    if !has_odd_preceding_backslashes(cursor.source, range.start) {
        return false;
    }
    let (close_char, display) = if text.starts_with('(') {
        (')', false)
    } else if text.starts_with('[') {
        (']', true)
    } else {
        return false;
    };
    let inner_start = range.start + 1;
    let mut scan = cursor.index;
    let mut depth = 0usize;
    while let Some((event, close_range)) = cursor.events.get(scan) {
        match event {
            Event::Start(tag) => {
                if is_block_tag(tag) {
                    return false;
                }
                depth += 1;
            }
            Event::End(_) => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            Event::Code(_) => return false,
            Event::Text(candidate) if depth == 0 => {
                // A second escaped opener before a closer means the first
                // opener never closed; never span across it.
                let open_byte = if display { b'[' } else { b'(' };
                let has_inner_opener = cursor.source[close_range.clone()]
                    .as_bytes()
                    .iter()
                    .enumerate()
                    .any(|(offset, &byte)| {
                        byte == open_byte
                            && has_odd_preceding_backslashes(
                                cursor.source,
                                close_range.start + offset,
                            )
                    });
                if has_inner_opener {
                    return false;
                }
                if candidate.starts_with(close_char)
                    && has_odd_preceding_backslashes(cursor.source, close_range.start)
                {
                    let close_backslash = close_range.start - 1;
                    let Some(raw_inner) = cursor.source.get(inner_start..close_backslash) else {
                        return false;
                    };
                    let trimmed = raw_inner.trim();
                    if trimmed.is_empty() {
                        return false;
                    }
                    let trailing = &candidate[close_char.len_utf8()..];
                    cursor.index = scan + 1;
                    if display {
                        pieces.push(InlinePiece::DisplayMath {
                            latex: trimmed.to_owned(),
                            style: style.clone(),
                        });
                    } else {
                        let mut math_style = style.clone();
                        math_style.math = true;
                        pieces.push(InlinePiece::Run(InlineRun {
                            text: trimmed.to_owned(),
                            style: math_style,
                        }));
                    }
                    if !trailing.is_empty() {
                        pieces.push(InlinePiece::Run(InlineRun {
                            text: trailing.to_owned(),
                            style: style.clone(),
                        }));
                    }
                    return true;
                }
            }
            _ => {}
        }
        scan += 1;
    }
    false
}

fn handle_inline_html(
    raw: &str,
    pieces: &mut Vec<InlinePiece>,
    style: &InlineStyle,
    html: &mut HtmlInlineState,
) {
    let trimmed = raw.trim();
    if trimmed.starts_with("<!--") && trimmed.ends_with("-->") {
        return;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(tag_name(&lower), Some("br")) {
        pieces.push(InlinePiece::Run(InlineRun {
            text: "\n".to_owned(),
            style: style.clone(),
        }));
        return;
    }
    match tag_name(&lower) {
        Some("kbd") => {
            html.kbd = html.kbd.saturating_add(1);
            return;
        }
        Some("/kbd") => {
            html.kbd = html.kbd.saturating_sub(1);
            return;
        }
        Some("sup") => {
            html.sup = html.sup.saturating_add(1);
            return;
        }
        Some("/sup") => {
            html.sup = html.sup.saturating_sub(1);
            return;
        }
        Some("sub") => {
            html.sub = html.sub.saturating_add(1);
            return;
        }
        Some("/sub") => {
            html.sub = html.sub.saturating_sub(1);
            return;
        }
        Some("a") => {
            if let Some(href) = html_attr(trimmed, "href") {
                html.links.push(href);
                return;
            }
        }
        Some("/a") => {
            if !html.links.is_empty() {
                html.links.pop();
                return;
            }
        }
        Some("img") => {
            if let Some(src) = html_attr(trimmed, "src") {
                let alt = html_attr(trimmed, "alt").unwrap_or_default();
                pieces.push(InlinePiece::Image {
                    url: src,
                    alt,
                    style: style.clone(),
                });
                return;
            }
        }
        _ => {}
    }
    pieces.push(InlinePiece::Run(InlineRun {
        text: raw.to_owned(),
        style: style.clone(),
    }));
}

/// Sentence punctuation and unmatched closing delimiters are prose around a
/// URL, not part of it. Balanced delimiters remain valid URL characters, as in
/// Wikipedia paths ending in `(disambiguation)`.
fn trimmed_bare_url_end(text: &str, start: usize, candidate_end: usize) -> usize {
    let mut end = candidate_end;
    let mut parens = delimiter_balance(&text[start..end], '(', ')');
    let mut brackets = delimiter_balance(&text[start..end], '[', ']');
    let mut braces = delimiter_balance(&text[start..end], '{', '}');
    loop {
        let Some((offset, last)) = text[start..end].char_indices().next_back() else {
            return start;
        };
        let last_index = start + offset;
        let should_trim = match last {
            '.' | ',' | ':' | ';' | '?' | '!' | '\'' => true,
            ')' if parens < 0 => {
                parens += 1;
                true
            }
            ']' if brackets < 0 => {
                brackets += 1;
                true
            }
            '}' if braces < 0 => {
                braces += 1;
                true
            }
            _ => false,
        };
        if !should_trim {
            return end;
        }
        end = last_index;
    }
}

fn delimiter_balance(text: &str, open: char, close: char) -> i32 {
    text.chars().fold(0, |balance, character| {
        balance + i32::from(character == open) - i32::from(character == close)
    })
}

/// Coalesce neighbouring runs that share a style, leaving images in place.
fn merge_pieces(pieces: Vec<InlinePiece>) -> Vec<InlinePiece> {
    let mut merged: Vec<InlinePiece> = Vec::with_capacity(pieces.len());
    for piece in pieces {
        match piece {
            InlinePiece::Run(run) if run.text.is_empty() => {}
            InlinePiece::Run(run) => match merged.last_mut() {
                Some(InlinePiece::Run(last)) if !run.style.math && last.style == run.style => {
                    last.text.push_str(&run.text)
                }
                _ => merged.push(InlinePiece::Run(run)),
            },
            image => merged.push(image),
        }
    }
    linkify_bare_urls(merged)
}

/// Linkify after Markdown has produced and merged its inline runs. Pulldown
/// can split ordinary text at potential emphasis punctuation inside a URL;
/// merging first lets the detector recover the whole displayed target.
///
/// Inline code stays literal for web URLs, but a span whose whole text is a
/// file reference becomes a link. The transcript opens that path in Files.
fn linkify_bare_urls(pieces: Vec<InlinePiece>) -> Vec<InlinePiece> {
    let mut linked = Vec::with_capacity(pieces.len());
    for piece in pieces {
        match piece {
            InlinePiece::Run(run)
                if !run.style.code && !run.style.math && run.style.link.is_none() =>
            {
                push_linkified_run(run, &mut linked);
            }
            InlinePiece::Run(run)
                if run.style.code && !run.style.math && run.style.link.is_none() =>
            {
                push_file_reference_run(run, &mut linked);
            }
            piece => linked.push(piece),
        }
    }
    linked
}

fn push_file_reference_run(mut run: InlineRun, pieces: &mut Vec<InlinePiece>) {
    if let Some(target) = file_reference_link(&run.text) {
        run.style.link = Some(target.to_owned());
    }
    pieces.push(InlinePiece::Run(run));
}

fn positive_usize(value: &str) -> Option<usize> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse::<usize>().ok().filter(|value| *value > 0)
}

fn parse_line_fragment(fragment: &str) -> Option<(usize, Option<usize>)> {
    let location = fragment.strip_prefix('L')?;
    match location.split_once('C') {
        Some((line, column)) => Some((positive_usize(line)?, Some(positive_usize(column)?))),
        None => Some((positive_usize(location)?, None)),
    }
}

/// Splits the `:line`, `:line:column`, or `#LlineCcolumn` suffix providers
/// attach to file references into `(path, Some((line, column)))`.
pub(crate) fn parse_file_location(target: &str) -> (&str, Option<(usize, Option<usize>)>) {
    if let Some((path, fragment)) = target.rsplit_once('#')
        && let Some(location) = parse_line_fragment(fragment)
    {
        return (path, Some(location));
    }

    let Some((before_last, last)) = target.rsplit_once(':') else {
        return (target, None);
    };
    let Some(last_num) = positive_usize(last) else {
        return (target, None);
    };
    if let Some((path, line)) = before_last.rsplit_once(':')
        && let Some(line_num) = positive_usize(line)
    {
        (path, Some((line_num, Some(last_num))))
    } else {
        (before_last, Some((last_num, None)))
    }
}

/// Removes the `:line`, `:line:column`, or `#LlineCcolumn` suffixes providers
/// attach to file references.
pub(crate) fn strip_file_location(target: &str) -> &str {
    parse_file_location(target).0
}

/// The file reference inside `text`, when the whole span is one path.
///
/// Returns the trimmed reference, including a trailing `:line` or `#Lline`
/// suffix. Callers that open the file strip that suffix themselves. Web URLs,
/// Rust paths (`std::io::Error`), and short tokens (`0x47`) are not files.
pub fn file_reference_link(text: &str) -> Option<&str> {
    let trimmed = text.trim().trim_matches(['"', '\'', '`']);
    if trimmed.is_empty() || trimmed.len() > 1024 {
        return None;
    }
    if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
    {
        return Some(trimmed);
    }
    is_inline_file_path(strip_file_location(trimmed)).then_some(trimmed)
}

fn is_inline_file_path(path: &str) -> bool {
    if path.is_empty()
        || path.contains(['\n', '\r', ' ', '\t'])
        || path.contains("://")
        || path.contains("::")
    {
        return false;
    }
    if path.chars().any(|character| {
        matches!(
            character,
            '|' | '&'
                | ';'
                | '$'
                | '<'
                | '>'
                | '*'
                | '?'
                | '`'
                | '('
                | ')'
                | '{'
                | '}'
                | '['
                | ']'
                | '"'
                | '\''
        )
    }) {
        return false;
    }

    let body = strip_windows_drive(path);
    if body.contains(':') || body.ends_with('/') || body.ends_with('\\') {
        return false;
    }
    let file_name = body.rsplit(['/', '\\']).next().unwrap_or(body);
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return false;
    }
    if file_name
        .chars()
        .all(|character| character.is_ascii_digit() || character == '.')
    {
        return false;
    }

    let has_separator = body.contains('/') || body.contains('\\') || body.len() != path.len();
    has_separator
        || has_file_extension(file_name)
        || is_dotfile(file_name)
        || is_extensionless_file(file_name)
}

fn strip_windows_drive(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        &path[2..]
    } else {
        path
    }
}

fn has_file_extension(file_name: &str) -> bool {
    let Some((name, extension)) = file_name.rsplit_once('.') else {
        return false;
    };
    !name.is_empty()
        && !name.ends_with('.')
        && (1..=10).contains(&extension.len())
        && extension
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
        && !extension
            .chars()
            .all(|character| character.is_ascii_digit())
}

fn is_dotfile(file_name: &str) -> bool {
    let Some(rest) = file_name.strip_prefix('.') else {
        return false;
    };
    !rest.is_empty()
        && !rest.contains("..")
        && rest.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.')
        })
}

fn is_extensionless_file(file_name: &str) -> bool {
    matches!(
        file_name,
        "Makefile"
            | "Dockerfile"
            | "Containerfile"
            | "README"
            | "LICENSE"
            | "LICENCE"
            | "Gemfile"
            | "Rakefile"
            | "Procfile"
            | "Justfile"
            | "Brewfile"
    )
}

fn push_linkified_run(run: InlineRun, pieces: &mut Vec<InlinePiece>) {
    let mut cursor = 0;
    for candidate in BARE_WEB_URL.find_iter(&run.text) {
        let end = trimmed_bare_url_end(&run.text, candidate.start(), candidate.end());
        if end <= candidate.start() {
            continue;
        }
        if cursor < candidate.start() {
            pieces.push(InlinePiece::Run(InlineRun {
                text: run.text[cursor..candidate.start()].to_owned(),
                style: run.style.clone(),
            }));
        }

        let url = &run.text[candidate.start()..end];
        let mut link_style = run.style.clone();
        link_style.link = Some(url.to_owned());
        pieces.push(InlinePiece::Run(InlineRun {
            text: url.to_owned(),
            style: link_style,
        }));
        cursor = end;
    }

    if cursor < run.text.len() {
        pieces.push(InlinePiece::Run(InlineRun {
            text: run.text[cursor..].to_owned(),
            style: run.style,
        }));
    }
}

/// Coalesce neighbouring runs that share a style, so shaping sees the fewest
/// possible `TextRun`s.
fn merge_runs(runs: Vec<InlineRun>) -> Vec<InlineRun> {
    let mut merged: Vec<InlineRun> = Vec::with_capacity(runs.len());
    for run in runs {
        if run.text.is_empty() {
            continue;
        }
        match merged.last_mut() {
            Some(last) if !run.style.math && last.style == run.style => {
                last.text.push_str(&run.text)
            }
            _ => merged.push(run),
        }
    }
    merged
}

// ── Incremental parse ──────────────────────────────────────────────────────

/// Streaming parser over an append-only source.
///
/// Keeps the settled prefix of top-level blocks and reparses only the tail from
/// the last stable boundary. `display_tree` additionally mends hanging inline
/// markers (see [`super::mend`]) so a closing `**` never reflows text that is
/// already on screen.
pub struct IncrementalParser {
    text: String,
    tree: BlockTree,
    /// Blocks before this index are settled: no append can change them.
    stable_prefix: usize,
    /// Link reference definitions or `<details>` tags force full reparses.
    full_reparse_only: bool,
}

impl Default for IncrementalParser {
    fn default() -> Self {
        Self::new()
    }
}

impl IncrementalParser {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            tree: BlockTree::default(),
            stable_prefix: 0,
            full_reparse_only: false,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn tree(&self) -> &BlockTree {
        &self.tree
    }

    /// Point the parser at `text`. Appends reparse incrementally; any other
    /// change falls back to a full reparse. Returns the index of the first
    /// canonical block that changed.
    pub fn set_text(&mut self, text: &str) -> usize {
        if text == self.text {
            return self.tree.blocks.len();
        }
        match text.strip_prefix(self.text.as_str()) {
            Some(delta) if !self.text.is_empty() && !self.full_reparse_only => {
                let delta = delta.to_owned();
                self.append(&delta)
            }
            _ => {
                self.reset(text);
                0
            }
        }
    }

    /// Discard all state and parse `text` from scratch.
    pub fn reset(&mut self, text: &str) {
        self.text = text.to_owned();
        self.tree = parse(&self.text);
        self.full_reparse_only = requires_full_reparse(&self.text);
        self.stable_prefix = self.settled_prefix();
    }

    /// Append `delta`, reparsing only from the last stable block boundary.
    /// Returns the index of the first canonical block that changed.
    pub fn append(&mut self, delta: &str) -> usize {
        if delta.is_empty() {
            return self.tree.blocks.len();
        }
        if self.full_reparse_only {
            let mut text = std::mem::take(&mut self.text);
            text.push_str(delta);
            self.reset(&text);
            return 0;
        }

        let boundary = self
            .tree
            .blocks
            .get(self.stable_prefix)
            .map_or(self.text.len(), |block| block.range.start);
        self.text.push_str(delta);
        if requires_full_reparse(&self.text[boundary..]) {
            let text = std::mem::take(&mut self.text);
            self.reset(&text);
            return 0;
        }

        let tail = parse(&self.text[boundary..]);
        let unchanged = self.tree.blocks[self.stable_prefix..]
            .iter()
            .zip(&tail.blocks)
            .take_while(|(old, new)| {
                old.range.start == new.range.start + boundary && old.block == new.block
            })
            .count();
        let changed_from = self.stable_prefix + unchanged;
        self.tree.blocks.truncate(self.stable_prefix);
        self.tree
            .blocks
            .extend(tail.blocks.into_iter().map(|mut block| {
                block.range.start += boundary;
                block.range.end += boundary;
                block
            }));
        self.stable_prefix = self.settled_prefix();
        changed_from
    }

    /// Replacement blocks for the final block while streaming, with its hanging
    /// inline markers closed so styling does not flip as the closer arrives.
    /// `None` means the canonical tree already renders correctly.
    ///
    /// This returns only the tail — never the whole tree — so a streaming
    /// response re-derives O(last block) per delta rather than cloning every
    /// settled block on every frame.
    pub fn display_tail(&self) -> Option<Vec<TopBlock>> {
        let last = self.tree.blocks.last()?;
        // A code block's content is literal: mending would corrupt it, and a
        // half-typed fence must not be reinterpreted.
        if matches!(
            last.block,
            Block::CodeBlock { .. } | Block::DisplayMath { .. }
        ) {
            return None;
        }
        let mended = super::mend::close_hanging(&self.text[last.range.start..])?;
        let offset = last.range.start;
        Some(
            parse(&mended)
                .blocks
                .into_iter()
                .map(|mut block| {
                    block.range.start += offset;
                    block.range.end = (block.range.end + offset).min(self.text.len());
                    block
                })
                .collect(),
        )
    }

    /// The whole tree as it should be displayed. The renderer works from
    /// [`Self::display_tail`] to avoid this clone; this exists so the mending
    /// contract can be asserted directly.
    #[cfg(test)]
    pub fn display_tree(&self) -> BlockTree {
        let Some(tail) = self.display_tail() else {
            return self.tree.clone();
        };
        let mut blocks = self.tree.blocks[..self.display_tail_start()].to_vec();
        blocks.extend(tail);
        BlockTree { blocks }
    }

    /// Images and display math can split one source paragraph into several
    /// blocks. Mending replaces that whole source group, not just its last
    /// rendered piece.
    pub fn display_tail_start(&self) -> usize {
        let Some(last) = self.tree.blocks.last() else {
            return 0;
        };
        self.tree
            .blocks
            .partition_point(|block| block.range.start < last.range.start)
    }

    /// Index of the first block an append could still change.
    ///
    /// Appending mostly only extends the final block, but two cases reach
    /// further back, so the last *two* source-level groups stay unsettled:
    ///
    /// - A GFM table absorbs the line after it once that line becomes a valid
    ///   row, yet a partial row of just `|` transiently parses as its own
    ///   paragraph. Settling the table then would strand every later row in
    ///   that trailing paragraph.
    /// - A paragraph split around an inline image yields several blocks that
    ///   share one source range; they must settle and reparse as a unit or the
    ///   pieces before the image get re-emitted on the next append.
    fn settled_prefix(&self) -> usize {
        let blocks = &self.tree.blocks;
        let mut index = blocks.len();
        for _ in 0..2 {
            let Some(group_start) = index.checked_sub(1).map(|last| blocks[last].range.start)
            else {
                break;
            };
            while index > 0 && blocks[index - 1].range.start == group_start {
                index -= 1;
            }
        }
        index
    }
}

/// Cheap scan for constructs whose meaning spans blocks or the whole document:
/// link reference definitions (`[label]: destination`) resolve non-locally, and
/// `<details>` folding can pair across many top-level blocks.
fn requires_full_reparse(text: &str) -> bool {
    let mut fence: Option<(char, usize)> = None;
    let mut open_label = false;
    for raw_line in text.lines() {
        if let Some((marker, min_len)) = fence {
            let stripped = strip_container_prefixes(raw_line, false);
            let run = stripped.chars().take_while(|&ch| ch == marker).count();
            if run >= min_len && stripped[run..].trim().is_empty() {
                fence = None;
            }
            open_label = false;
            continue;
        }

        let line = strip_container_prefixes(raw_line, true);
        if let Some(opened) = fence_opener(line) {
            fence = Some(opened);
            open_label = false;
            continue;
        }
        if line
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("<details"))
            && line[8..]
                .chars()
                .next()
                .is_none_or(|c| c == '>' || c.is_whitespace())
        {
            return true;
        }

        if open_label {
            if line.is_empty() {
                open_label = false;
            } else if let Some(close) = line.find(']') {
                if !line[..close].contains('[') && line[close + 1..].starts_with(':') {
                    return true;
                }
                open_label = false;
            } else if line.contains('[') {
                open_label = false;
            }
        }

        let Some(rest) = line.strip_prefix('[') else {
            continue;
        };
        if let Some(close) = rest.find(']') {
            if close > 0 && !rest[..close].contains('[') && rest[close + 1..].starts_with(':') {
                return true;
            }
        } else if !rest.is_empty() && !rest.contains('[') {
            open_label = true;
        }
    }
    false
}

fn strip_container_prefixes(mut line: &str, allow_list_markers: bool) -> &str {
    loop {
        line = line.trim_start_matches([' ', '\t']);
        if let Some(rest) = line.strip_prefix('>') {
            line = rest;
            continue;
        }
        if allow_list_markers {
            if let Some(rest) = line.strip_prefix(['-', '*', '+'])
                && rest.starts_with([' ', '\t'])
            {
                line = &rest[1..];
                continue;
            }
            let digits = line.bytes().take_while(u8::is_ascii_digit).count();
            if (1..=9).contains(&digits)
                && line[digits..].starts_with(['.', ')'])
                && line[digits + 1..].starts_with([' ', '\t'])
            {
                line = &line[digits + 2..];
                continue;
            }
        }
        return line;
    }
}

fn fence_opener(line: &str) -> Option<(char, usize)> {
    let marker = line.chars().next().filter(|&ch| matches!(ch, '`' | '~'))?;
    let run = line.chars().take_while(|&ch| ch == marker).count();
    if run < 3 {
        return None;
    }
    if marker == '`' && line[run..].contains('`') {
        return None;
    }
    Some((marker, run))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn math_keeps_inline_order_styles_and_display_blocks() {
        let tree = parse(r"Before **$a_1$**$b^2$ after $$\frac{1}{2}$$ done");
        let Block::Paragraph { runs } = &tree.blocks[0].block else {
            panic!("{tree:?}")
        };
        let math = runs.iter().filter(|run| run.style.math).collect::<Vec<_>>();
        assert_eq!(math.len(), 2);
        assert_eq!(math[0].text, "a_1");
        assert!(math[0].style.bold);
        assert_eq!(math[1].text, "b^2");
        assert!(
            matches!(&tree.blocks[1].block, Block::DisplayMath { latex } if latex == r"\frac{1}{2}")
        );
        assert_eq!(paragraph_text(&tree.blocks[2].block), " done");
    }

    #[test]
    fn math_is_literal_in_code_escapes_and_unclosed_delimiters() {
        for source in [r"`$a_1$`", r"\$a_1\$", r"unfinished $\frac{a}{b}"] {
            let tree = parse(source);
            let Block::Paragraph { runs } = &tree.blocks[0].block else {
                panic!("{tree:?}")
            };
            assert!(runs.iter().all(|run| !run.style.math), "{source}");
        }
        let tree = parse("```latex\n$$x^2$$\n```");
        assert!(
            matches!(&tree.blocks[0].block, Block::CodeBlock { code, .. } if code == "$$x^2$$")
        );
    }

    #[test]
    fn math_works_in_lists_quotes_headings_and_tables_without_linkifying_tex() {
        let tree = parse("# $x$\n\n> $y$\n\n- $z$\n\n| Value |\n| --- |\n| $x^2$ |\n");
        assert!(matches!(&tree.blocks[0].block, Block::Heading { runs, .. } if runs[0].style.math));
        let Block::Table { rows, .. } = &tree.blocks[3].block else {
            panic!("{tree:?}")
        };
        assert!(rows[0][0][0].style.math);
        let tree = parse(r"$\text{https://example.com}$");
        let Block::Paragraph { runs } = &tree.blocks[0].block else {
            panic!()
        };
        assert_eq!(runs.len(), 1);
        assert!(runs[0].style.math && runs[0].style.link.is_none());
    }

    #[test]
    fn streamed_math_matches_full_parse_at_every_character_boundary() {
        for source in [
            "Intro\n\nBefore $x_1$ and $y$ after\n\n$$\n\\frac{a}{b}\n$$\n\nDone",
            "- Before $$x$$ after\n- Next $y$\n",
            "before $$x$$ after **bold**",
        ] {
            let mut parser = IncrementalParser::new();
            for ch in source.chars() {
                parser.append(&ch.to_string());
                assert_eq!(parser.tree(), &parse(parser.text()), "{}", parser.text());
            }
        }
    }

    #[test]
    fn mended_math_does_not_duplicate_a_split_paragraph_or_edit_tex() {
        let mut parser = IncrementalParser::new();
        parser.set_text("before $$x$$ after **bold");
        assert_eq!(parser.display_tree().blocks.len(), 3);
        for source in [
            r"$[x]_1$",
            r"$$\left[x\right]_1$$",
            r"$a*b$",
            r"$\frac{a_1}{b}",
        ] {
            parser.set_text(source);
            assert_eq!(parser.display_tree(), *parser.tree(), "{source}");
        }
    }

    fn paragraph_text(block: &Block) -> String {
        match block {
            Block::Paragraph { runs } | Block::Heading { runs, .. } => {
                runs.iter().map(|run| run.text.as_str()).collect()
            }
            _ => panic!("expected a text block, got {block:?}"),
        }
    }

    #[test]
    fn parses_top_level_blocks_with_source_ranges() {
        let source = "# Title\n\nBody text.\n\n```rust\nfn main() {}\n```\n";
        let tree = parse(source);

        assert_eq!(tree.len(), 3);
        assert!(matches!(
            tree.blocks[0].block,
            Block::Heading { level: 1, .. }
        ));
        assert_eq!(paragraph_text(&tree.blocks[0].block), "Title");
        assert_eq!(paragraph_text(&tree.blocks[1].block), "Body text.");
        assert_eq!(
            tree.blocks[2].block,
            Block::CodeBlock {
                language: Some("rust".into()),
                code: "fn main() {}".into(),
            }
        );
        // Ranges point back into the source and are ascending.
        assert!(tree.blocks[0].range.start < tree.blocks[1].range.start);
        assert_eq!(&source[tree.blocks[1].range.clone()].trim(), &"Body text.");
    }

    #[test]
    fn inline_styles_nest_and_merge() {
        let tree = parse("plain **bold `code`** and *italic* [link](https://example.com)");
        let Block::Paragraph { runs } = &tree.blocks[0].block else {
            panic!("expected a paragraph");
        };

        let bold_code = runs
            .iter()
            .find(|run| run.style.bold && run.style.code)
            .expect("bold inline code should keep both styles");
        assert_eq!(bold_code.text, "code");

        let italic = runs
            .iter()
            .find(|run| run.style.italic)
            .expect("italic run");
        assert_eq!(italic.text, "italic");

        let link = runs
            .iter()
            .find(|run| run.style.link.is_some())
            .expect("link run");
        assert_eq!(link.text, "link");
        assert_eq!(link.style.link.as_deref(), Some("https://example.com"));

        // Adjacent identically styled runs are coalesced.
        assert_eq!(runs[0].text, "plain ");
    }

    #[test]
    fn bare_web_urls_become_links_without_swallowing_prose_punctuation() {
        let tree = parse(
            "See https://example.com/docs?q=one, then \
             (https://en.wikipedia.org/wiki/Rust_(programming_language)).",
        );
        let Block::Paragraph { runs } = &tree.blocks[0].block else {
            panic!("expected a paragraph");
        };
        let links = runs
            .iter()
            .filter_map(|run| {
                run.style
                    .link
                    .as_deref()
                    .map(|target| (run.text.as_str(), target))
            })
            .collect::<Vec<_>>();

        assert_eq!(
            links,
            vec![
                (
                    "https://example.com/docs?q=one",
                    "https://example.com/docs?q=one"
                ),
                (
                    "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                    "https://en.wikipedia.org/wiki/Rust_(programming_language)"
                ),
            ]
        );
        assert_eq!(
            paragraph_text(&tree.blocks[0].block),
            "See https://example.com/docs?q=one, then \
             (https://en.wikipedia.org/wiki/Rust_(programming_language))."
        );
    }

    #[test]
    fn explicit_links_and_inline_code_are_not_relinkified() {
        let tree =
            parse("[docs at https://example.com](https://waku.gg) and `https://example.com/code`");
        let Block::Paragraph { runs } = &tree.blocks[0].block else {
            panic!("expected a paragraph");
        };

        assert!(runs.iter().any(|run| {
            run.text == "docs at https://example.com"
                && run.style.link.as_deref() == Some("https://waku.gg")
        }));
        assert!(runs.iter().any(|run| {
            run.text == "https://example.com/code" && run.style.code && run.style.link.is_none()
        }));
    }

    #[test]
    fn inline_code_file_paths_become_links() {
        let tree = parse(
            "方案写在 `docs/可编程刺激发送器方案.md`。命令是 `0x47`，\
             另见 `src/app.rs:12`、`README.md`、`std::io::Error` 和 `foo`。",
        );
        let Block::Paragraph { runs } = &tree.blocks[0].block else {
            panic!("expected a paragraph");
        };

        assert!(runs.iter().any(|run| {
            run.text == "docs/可编程刺激发送器方案.md"
                && run.style.code
                && run.style.link.as_deref() == Some("docs/可编程刺激发送器方案.md")
        }));
        assert!(runs.iter().any(|run| {
            run.text == "src/app.rs:12"
                && run.style.code
                && run.style.link.as_deref() == Some("src/app.rs:12")
        }));
        assert!(runs.iter().any(|run| {
            run.text == "README.md"
                && run.style.code
                && run.style.link.as_deref() == Some("README.md")
        }));
        for literal in ["0x47", "std::io::Error", "foo"] {
            assert!(
                runs.iter().any(|run| {
                    run.text == literal && run.style.code && run.style.link.is_none()
                }),
                "{literal} should stay literal code"
            );
        }
        assert!(file_reference_link("file:///tmp/note.md").is_some());
        assert!(file_reference_link("https://example.com/code").is_none());
    }

    #[test]
    fn task_list_markers_lift_out_of_item_content() {
        let tree = parse("- [x] done\n- [ ] pending\n- plain\n");
        let Block::List { items, .. } = &tree.blocks[0].block else {
            panic!("expected a list");
        };

        assert_eq!(items.len(), 3);
        assert_eq!(items[0].task, Some(true));
        assert_eq!(items[1].task, Some(false));
        assert_eq!(items[2].task, None);
        assert_eq!(paragraph_text(&items[0].blocks[0]), "done");
        assert_eq!(paragraph_text(&items[2].blocks[0]), "plain");
    }

    #[test]
    fn tables_keep_alignment_and_cells() {
        let tree = parse("| a | b |\n|:--|--:|\n| 1 | 2 |\n");
        let Block::Table {
            header,
            rows,
            align,
        } = &tree.blocks[0].block
        else {
            panic!("expected a table");
        };

        assert_eq!(align, &[TableAlign::Left, TableAlign::Right]);
        assert_eq!(header.len(), 2);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][1][0].text, "2");
    }

    /// An image is content, not styling, so it becomes its own block and the
    /// text around it keeps its order.
    #[test]
    fn images_split_their_paragraph_and_keep_order() {
        let tree = parse("before ![a shot](https://example.com/x.png) after");
        assert_eq!(tree.len(), 3);
        assert_eq!(paragraph_text(&tree.blocks[0].block), "before ");
        assert_eq!(
            tree.blocks[1].block,
            Block::Image {
                url: "https://example.com/x.png".into(),
                alt: "a shot".into(),
                link: None,
            }
        );
        assert_eq!(paragraph_text(&tree.blocks[2].block), " after");
    }

    #[test]
    fn a_standalone_image_is_one_block() {
        let tree = parse("![](data:image/png;base64,aGk=)");
        assert_eq!(tree.len(), 1);
        assert!(matches!(tree.blocks[0].block, Block::Image { .. }));
    }

    /// A table cell has no room for a block-level image, so it degrades to alt
    /// text rather than dropping the content entirely.
    #[test]
    fn images_in_table_cells_fall_back_to_alt_text() {
        let tree = parse("| a | b |\n|---|---|\n| ![alt](x.png) | plain |\n");
        let Block::Table { rows, .. } = &tree.blocks[0].block else {
            panic!("expected a table");
        };
        assert_eq!(rows[0][0][0].text, "alt");
    }

    #[test]
    fn soft_breaks_become_newlines_in_the_run() {
        let tree = parse("first\nsecond");
        assert_eq!(paragraph_text(&tree.blocks[0].block), "first\nsecond");
    }

    /// The incremental path must agree with a full parse at every prefix —
    /// that equality is the whole justification for the fast path.
    #[test]
    fn incremental_appends_match_full_parses() {
        let source = "# Heading\n\nA paragraph with **bold**.\n\n- one\n- two\n\n```js\nlet x = 1;\n```\n\nTail.";
        for chunk_size in [1, 3, 7, 64] {
            let mut incremental = IncrementalParser::new();
            let mut built = String::new();
            let mut chars = source.chars().peekable();
            while chars.peek().is_some() {
                let chunk = chars.by_ref().take(chunk_size).collect::<String>();
                built.push_str(&chunk);
                incremental.append(&chunk);
                assert_eq!(
                    incremental.tree(),
                    &parse(&built),
                    "divergence at {} bytes with chunk size {chunk_size}",
                    built.len()
                );
            }
        }
    }

    /// Tables must survive streaming: a chunk boundary that lands after the
    /// delimiter row must not settle a header-only table and strand the body
    /// rows in a trailing paragraph.
    #[test]
    fn streamed_tables_match_full_parses() {
        let source = "**After** \u{2014} it's a proper neutral chip:\n\n\
            | State | Fill | Icon |\n\
            |---|---|---|\n\
            | Rest | white @ 0.12 | `.labelColor` (~85%) |\n\
            | Hover | white @ 0.20 | pure white |\n\
            | Pressed | white @ 0.26 | pure white |\n\
            | Copied | green @ 0.12 | `.systemGreen` |\n\n\
            It now reads as a real button sitting beside Export.";
        for chunk_size in [1, 2, 3, 5, 7, 11, 17, 64] {
            let mut incremental = IncrementalParser::new();
            let mut built = String::new();
            let mut chars = source.chars().peekable();
            while chars.peek().is_some() {
                let chunk = chars.by_ref().take(chunk_size).collect::<String>();
                built.push_str(&chunk);
                incremental.append(&chunk);
                assert_eq!(
                    incremental.tree(),
                    &parse(&built),
                    "divergence at {} bytes with chunk size {chunk_size}",
                    built.len()
                );
            }
        }
    }

    /// The blocks a paragraph splits into around an inline image share one
    /// source range, so they must settle and reparse as a unit: settling only
    /// part of the group would re-emit the earlier pieces on the next append.
    #[test]
    fn streamed_inline_images_do_not_duplicate_blocks() {
        let source = "before ![a shot](https://example.com/x.png) after, and more prose.";
        for chunk_size in [1, 3, 7] {
            let mut incremental = IncrementalParser::new();
            let mut built = String::new();
            let mut chars = source.chars().peekable();
            while chars.peek().is_some() {
                let chunk = chars.by_ref().take(chunk_size).collect::<String>();
                built.push_str(&chunk);
                incremental.append(&chunk);
                assert_eq!(
                    incremental.tree(),
                    &parse(&built),
                    "divergence at {} bytes with chunk size {chunk_size}",
                    built.len()
                );
            }
        }
    }

    #[test]
    fn set_text_appends_incrementally_and_resets_on_rewrite() {
        let mut parser = IncrementalParser::new();
        parser.set_text("hello");
        parser.set_text("hello world");
        assert_eq!(parser.text(), "hello world");
        assert_eq!(parser.tree(), &parse("hello world"));

        // A non-append edit still lands on the right tree.
        parser.set_text("different");
        assert_eq!(parser.tree(), &parse("different"));
    }

    #[test]
    fn link_definitions_force_full_reparses() {
        let mut parser = IncrementalParser::new();
        parser.set_text("See [docs].\n\n[docs]: https://example.com\n");
        assert!(parser.full_reparse_only);

        parser.set_text("See [docs].\n\n[docs]: https://example.com\n\nMore.");
        assert_eq!(
            parser.tree(),
            &parse("See [docs].\n\n[docs]: https://example.com\n\nMore.")
        );
        let Block::Paragraph { runs } = &parser.tree().blocks[0].block else {
            panic!("expected a paragraph");
        };
        assert_eq!(
            runs.iter().find(|run| run.style.link.is_some()).is_some(),
            true,
            "the definition should resolve the earlier reference"
        );
    }

    #[test]
    fn display_tree_closes_hanging_emphasis_while_streaming() {
        let mut parser = IncrementalParser::new();
        parser.set_text("Settled.\n\nNow **bold");

        // The canonical tree keeps the markers literal.
        let Block::Paragraph { runs } = &parser.tree().blocks[1].block else {
            panic!("expected a paragraph");
        };
        assert!(runs.iter().all(|run| !run.style.bold));

        // The display tree styles it immediately.
        let display = parser.display_tree();
        assert_eq!(display.len(), 2);
        let Block::Paragraph { runs } = &display.blocks[1].block else {
            panic!("expected a paragraph");
        };
        assert!(
            runs.iter().any(|run| run.style.bold && run.text == "bold"),
            "streaming bold should be styled before its closer arrives: {runs:?}"
        );
        // Settled blocks are untouched.
        assert_eq!(display.blocks[0], parser.tree().blocks[0]);
    }

    #[test]
    fn display_tree_leaves_code_blocks_literal() {
        let mut parser = IncrementalParser::new();
        parser.set_text("```rust\nlet a = **b;\n");
        assert_eq!(parser.display_tree(), *parser.tree());

        // A fenced code block nested inside a list or blockquote is also left literal.
        parser.set_text("- item\n  ```rust\n  let a = **b;\n");
        assert_eq!(parser.display_tree(), *parser.tree());
    }

    #[test]
    fn link_definitions_handle_split_chunks_containers_and_code_fences() {
        // Split across streaming chunks: `[docs]` then `: https://example.com\n`.
        let mut parser = IncrementalParser::new();
        parser.set_text("See [docs].\n\n[docs]");
        assert!(!parser.full_reparse_only);
        parser.set_text("See [docs].\n\n[docs]: https://example.com\n");
        assert!(parser.full_reparse_only);
        assert_eq!(
            parser.tree(),
            &parse("See [docs].\n\n[docs]: https://example.com\n")
        );

        // Link definition inside a blockquote resolves earlier references.
        let mut quoted = IncrementalParser::new();
        quoted.set_text("See [docs].\n\n");
        quoted.set_text("See [docs].\n\n> [docs]: https://example.com\n");
        assert!(quoted.full_reparse_only);
        assert_eq!(
            quoted.tree(),
            &parse("See [docs].\n\n> [docs]: https://example.com\n")
        );

        // `[section]:` inside a fenced code block must not force full reparses.
        let mut fenced = IncrementalParser::new();
        fenced.set_text("Intro.\n\n```yaml\n[docs]: https://example.com\n```\n");
        assert!(!fenced.full_reparse_only);
    }

    #[test]
    fn linked_and_styled_images_preserve_outer_attributes() {
        let tree =
            parse("[![Build Status](https://example.com/badge.svg)](https://example.com/ci)");
        assert_eq!(
            tree.blocks[0].block,
            Block::Image {
                url: "https://example.com/badge.svg".into(),
                alt: "Build Status".into(),
                link: Some("https://example.com/ci".into()),
            }
        );

        let table = parse("| col |\n|---|\n| **[!\\[alt\\](x.png)](https://example.com)** |\n");
        let Block::Table { rows, .. } = &table.blocks[0].block else {
            panic!("expected a table");
        };
        let cell_run = &rows[0][0][0];
        assert!(cell_run.style.bold);
        assert_eq!(cell_run.style.link.as_deref(), Some("https://example.com"));
    }

    #[test]
    fn parse_file_location_extracts_line_and_column_suffixes() {
        assert_eq!(
            parse_file_location("src/app.rs:120"),
            ("src/app.rs", Some((120, None)))
        );
        assert_eq!(
            parse_file_location("src/app.rs:120:8"),
            ("src/app.rs", Some((120, Some(8))))
        );
        assert_eq!(
            parse_file_location("src/app.rs#L42"),
            ("src/app.rs", Some((42, None)))
        );
        assert_eq!(
            parse_file_location("src/app.rs#L42C10"),
            ("src/app.rs", Some((42, Some(10))))
        );
        assert_eq!(parse_file_location("src/app.rs"), ("src/app.rs", None));
    }

    #[test]
    fn parses_frontmatter_callouts_footnotes_and_details() {
        let source = "\
---
title: Architecture
author: \"Waku\"
---

> [!NOTE]
> Useful info

Text with footnote[^1].

[^1]: Footnote body.

<details>
<summary>More <b>info</b></summary>

Hidden paragraph.

</details>
";
        let tree = parse(source);
        assert!(matches!(
            &tree.blocks[0].block,
            Block::Frontmatter { raw }
                if raw.contains("title: Architecture") && raw.contains("author: \"Waku\"")
        ));
        assert!(matches!(
            &tree.blocks[1].block,
            Block::BlockQuote {
                kind: Some(CalloutKind::Note),
                ..
            }
        ));
        let Block::Paragraph { runs } = &tree.blocks[2].block else {
            panic!("expected paragraph with footnote ref");
        };
        assert!(runs.iter().any(|run| {
            run.text == "[1]" && run.style.sup && run.style.link.as_deref() == Some("#fn-1")
        }));
        assert!(matches!(
            &tree.blocks[3].block,
            Block::Footnote { label, .. } if label == "1"
        ));
        assert!(matches!(
            &tree.blocks[4].block,
            Block::Details { children, open: false, .. } if children.len() == 1
        ));
    }

    #[test]
    fn handles_safe_html_br_comments_kbd_sup_sub_and_img_rows() {
        let tree = parse(
            "<!-- secret comment -->\n\n\
             Press <kbd>Ctrl</kbd>+<kbd>K</kbd> for H<sub>2</sub>O<sup>+</sup>.\n\n\
             | Col |\n|---|\n| line1<br>line2 |\n\n\
             [![CI](ci.svg)](https://ci.example) [![License](lic.svg)](https://lic.example)\n",
        );
        // Comment block is stripped cleanly.
        let Block::Paragraph { runs } = &tree.blocks[0].block else {
            panic!("expected paragraph, got {:?}", tree.blocks[0].block);
        };
        assert!(runs.iter().any(|run| run.text == "Ctrl" && run.style.kbd));
        assert!(runs.iter().any(|run| run.text == "2" && run.style.sub));
        assert!(runs.iter().any(|run| run.text == "+" && run.style.sup));

        let Block::Table { rows, .. } = &tree.blocks[1].block else {
            panic!("expected table");
        };
        assert_eq!(runs_plain_text(&rows[0][0]), "line1\nline2");

        let Block::ImageRow { images } = &tree.blocks[2].block else {
            panic!("expected badge image row, got {:?}", tree.blocks[2].block);
        };
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].url, "ci.svg");
        assert_eq!(images[0].link.as_deref(), Some("https://ci.example"));
        assert_eq!(images[1].url, "lic.svg");
    }

    #[test]
    fn parses_backslash_latex_delimiters_and_keeps_code_literal() {
        let tree = parse(r"Inline \(a_1 + b_2\) and `\(literal\)` then \[\frac{1}{2}\]");
        let Block::Paragraph { runs } = &tree.blocks[0].block else {
            panic!("expected paragraph");
        };
        assert!(
            runs.iter()
                .any(|run| run.style.math && run.text == "a_1 + b_2")
        );
        assert!(
            runs.iter()
                .any(|run| run.style.code && !run.style.math && run.text == r"\(literal\)")
        );
        assert!(matches!(
            &tree.blocks[1].block,
            Block::DisplayMath { latex } if latex == r"\frac{1}{2}"
        ));
    }

    #[test]
    fn heading_slugs_and_anchor_map_deduplicate() {
        assert_eq!(heading_slug("Hello, World!"), "hello-world");
        assert_eq!(heading_slug("快速开始 Quick Start"), "快速开始-quick-start");
        let tree = parse("# Intro\n\n## Intro\n\n## Intro\n\n[^a]: note\n");
        let anchors = anchor_map(&tree.blocks);
        assert_eq!(anchors.get("intro"), Some(&0));
        assert_eq!(anchors.get("intro-1"), Some(&1));
        assert_eq!(anchors.get("intro-2"), Some(&2));
        assert_eq!(anchors.get("fn-a"), Some(&3));
    }

    #[test]
    fn container_details_fold_across_html_blocks() {
        let source = "- before\n\n  <details open>\n  <summary>List summary</summary>\n\n  List body paragraph.\n\n  </details>\n\n- after\n\n> <details>\n> <summary>Quote summary</summary>\n>\n> Quote body.\n>\n> </details>\n";
        let tree = parse(source);
        assert_eq!(tree.blocks.len(), 2, "{:#?}", tree.blocks);

        let Block::List { items, .. } = &tree.blocks[0].block else {
            panic!("expected list, got {:?}", tree.blocks[0].block);
        };
        assert_eq!(items.len(), 2);
        let details = items[0]
            .blocks
            .iter()
            .find_map(|block| match block {
                Block::Details { open, children, .. } => Some((*open, children)),
                _ => None,
            })
            .expect("list item contains folded Details block");
        assert!(details.0);
        assert!(details.1.iter().any(|child| matches!(
            child,
            Block::Paragraph { runs } if runs_plain_text(runs).contains("List body paragraph.")
        )));
        assert!(!items[0].blocks.iter().any(|block| matches!(
            block,
            Block::Paragraph { runs } if runs_plain_text(runs).contains("<details")
        )));

        let Block::BlockQuote { children, .. } = &tree.blocks[1].block else {
            panic!("expected blockquote");
        };
        assert!(
            children
                .iter()
                .any(|block| matches!(block, Block::Details { open: false, .. }))
        );
    }

    #[test]
    fn frontmatter_raw_keeps_nested_yaml_lines_and_anchor_slugs_keep_underscores() {
        let tree = parse(
            "---\ntitle: T\ntags:\n  - one\n  - two\n---\n\n# foo_bar\n\n# Intro\n\n# Intro 1\n\n# Intro\n",
        );
        assert!(matches!(
            &tree.blocks[0].block,
            Block::Frontmatter { raw } if raw.contains("  - one\n  - two")
        ));
        let anchors = anchor_map(&tree.blocks);
        assert_eq!(anchors.get("foo_bar"), Some(&1));
        assert_eq!(anchors.get("intro"), Some(&2));
        assert_eq!(anchors.get("intro-1"), Some(&3));
        assert_eq!(anchors.get("intro-2"), Some(&4));

        let math = parse(r"Price is \(5 and \(10\) more");
        let Block::Paragraph { runs } = &math.blocks[0].block else {
            panic!("expected paragraph");
        };
        assert!(
            runs.iter()
                .any(|run| !run.style.math && run.text.contains("5 and"))
        );
        assert!(
            !runs
                .iter()
                .any(|run| run.style.math && run.text.contains("5 and"))
        );
    }
}
