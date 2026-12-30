use anyhow::{Context as _, Result, ensure};
use roxmltree::{Document, Node};
use std::{
    collections::HashMap,
    io::{Cursor, Read},
    sync::Arc,
};
use zip::ZipArchive;

use super::super::markdown_images::image_format_for_name;

pub(super) const CELL_BUDGET: usize = 300_000;

pub(super) enum Content {
    Workbook {
        sheets: Vec<Sheet>,
        truncated: bool,
    },
    Document {
        markdown: String,
        truncated: bool,
        images: HashMap<String, Arc<gpui::Image>>,
    },
}

pub(super) struct Sheet {
    pub name: String,
    pub rows: usize,
    pub cols: usize,
    pub cells: HashMap<(usize, usize), Arc<str>>,
}

/// Parses RFC-4180 CSV or TSV text into a sparse `Sheet` for virtualized table
/// preview. Caps at `CELL_BUDGET` cells and reports `truncated = true` instead
/// of failing on large exports.
pub(super) fn parse_delimited(text: &str, delimiter: u8, name: String) -> (Sheet, bool) {
    let mut sheet = Sheet {
        name,
        rows: 1,
        cols: 1,
        cells: HashMap::new(),
    };
    let bytes = text.as_bytes();
    let mut i = 0;
    // Strip UTF-8 BOM if present.
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        i = 3;
    }
    let mut row = 0usize;
    let mut col = 0usize;
    let mut budget = CELL_BUDGET;
    let mut truncated = false;
    let mut field = String::new();
    let mut in_quotes = false;
    let mut field_started = false;

    let push_cell = |sheet: &mut Sheet,
                     row: usize,
                     col: usize,
                     field: &mut String,
                     budget: &mut usize,
                     truncated: &mut bool| {
        if !field.is_empty() {
            if *budget == 0 {
                *truncated = true;
                field.clear();
                return;
            }
            *budget -= 1;
            let value: Arc<str> = Arc::from(field.as_str());
            sheet.cells.insert((row, col), value);
        }
        sheet.rows = sheet.rows.max(row + 1);
        sheet.cols = sheet.cols.max(col + 1);
        field.clear();
    };

    while i < bytes.len() {
        let ch = text[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if in_quotes {
            if ch == '"' {
                if bytes.get(i + 1) == Some(&b'"') {
                    field.push('"');
                    i += 2;
                    continue;
                }
                in_quotes = false;
            } else {
                field.push(ch);
            }
            i += ch_len;
            continue;
        }
        if !field_started && ch == '"' {
            in_quotes = true;
            field_started = true;
            i += 1;
            continue;
        }
        if ch as u32 == u32::from(delimiter) {
            push_cell(&mut sheet, row, col, &mut field, &mut budget, &mut truncated);
            if truncated {
                break;
            }
            col = (col + 1).min(16383);
            field_started = false;
            i += ch_len;
            continue;
        }
        if ch == '\r' || ch == '\n' {
            push_cell(&mut sheet, row, col, &mut field, &mut budget, &mut truncated);
            if truncated {
                break;
            }
            if ch == '\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
            } else {
                i += 1;
            }
            row += 1;
            col = 0;
            field_started = false;
            continue;
        }
        field_started = true;
        field.push(ch);
        i += ch_len;
    }

    if !truncated && (field_started || col > 0) {
        push_cell(&mut sheet, row, col, &mut field, &mut budget, &mut truncated);
    }

    (sheet, truncated)
}

// Never extract to disk. Limit actual expanded bytes, not just ZIP metadata.
struct Package<'a> {
    zip: ZipArchive<Cursor<&'a [u8]>>,
    remaining: usize,
}
impl Package<'_> {
    fn read(&mut self, path: &str) -> Result<Vec<u8>> {
        let file = self
            .zip
            .by_name(path)
            .with_context(|| format!("Missing part: {path}"))?;
        let limit = self.remaining.min(24 << 20);
        ensure!(
            file.size() <= limit as u64,
            "Document exceeds preview limits"
        );
        let mut data = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut data)?;
        ensure!(data.len() <= limit, "Document exceeds preview limits");
        self.remaining -= data.len();
        Ok(data)
    }
    fn text(&mut self, path: &str) -> Result<String> {
        Ok(String::from_utf8(self.read(path)?)?)
    }
    fn optional(&mut self, path: &str) -> Result<String> {
        if self.zip.index_for_name(path).is_none() {
            return Ok("<empty/>".into());
        }
        self.text(path)
    }
}
fn xml(s: &str) -> Result<Document<'_>> {
    Ok(Document::parse_with_options(
        s,
        roxmltree::ParsingOptions {
            nodes_limit: 800_000,
            ..Default::default()
        },
    )?)
}
fn attr<'a>(n: Node<'a, '_>, name: &str) -> Option<&'a str> {
    n.attributes().find(|a| a.name() == name).map(|a| a.value())
}
fn child<'a, 'b>(n: Node<'a, 'b>, tag: &str) -> Option<Node<'a, 'b>> {
    n.children().find(|c| c.has_tag_name(tag))
}
fn text_runs(n: Node<'_, '_>) -> String {
    n.descendants()
        .filter(|c| c.has_tag_name("t"))
        .filter_map(|c| c.text())
        .collect()
}

pub(super) fn parse(bytes: &[u8], workbook: bool) -> Result<Content> {
    let mut package = Package {
        zip: ZipArchive::new(Cursor::new(bytes))?,
        remaining: 48 << 20,
    };
    ensure!(package.zip.len() <= 4096, "Too many document parts");
    if workbook {
        sheets(&mut package)
    } else {
        word(&mut package)
    }
}

fn relationships(s: &str) -> Result<HashMap<String, String>> {
    let doc = xml(s)?;
    Ok(doc
        .root_element()
        .children()
        .filter_map(|n| Some((attr(n, "Id")?.to_owned(), attr(n, "Target")?.to_owned())))
        .collect())
}

fn part(dir: &str, target: &str) -> String {
    if target.starts_with('/') {
        target.trim_start_matches('/').to_owned()
    } else {
        format!("{dir}/{}", target.trim_start_matches("./"))
    }
}

// The numeric value in a date cell is a serial day, including Excel's
// fictitious 1900-02-29. Show an unambiguous date for common date styles.
fn date_styles(styles: &str) -> Result<Vec<bool>> {
    let doc = xml(styles)?;
    let mut ids = std::collections::HashSet::from([
        14u32, 15, 16, 17, 22, 27, 28, 29, 30, 31, 34, 35, 36, 50, 51, 52, 53, 54, 55, 56, 57, 58,
    ]);
    for n in doc.descendants().filter(|n| n.has_tag_name("numFmt")) {
        let code = attr(n, "formatCode").unwrap_or("").to_ascii_lowercase();
        if code.contains('y')
            && (code.contains('m') || code.contains('d'))
            && let Some(id) = attr(n, "numFmtId").and_then(|id| id.parse().ok())
        {
            ids.insert(id);
        }
    }
    Ok(child(doc.root_element(), "cellXfs")
        .into_iter()
        .flat_map(|x| x.children())
        .filter(|n| n.has_tag_name("xf"))
        .map(|n| {
            attr(n, "numFmtId")
                .and_then(|id| id.parse::<u32>().ok())
                .is_some_and(|id| ids.contains(&id))
        })
        .collect())
}

fn excel_date(value: &str, epoch_1904: bool) -> Option<String> {
    let serial = value.parse::<f64>().ok()?;
    if !(0.0..3_000_000.0).contains(&serial) {
        return None;
    }
    let days = serial.floor() as i64;
    if !epoch_1904 && days == 60 {
        return Some("1900-02-29".into());
    }
    let base = if epoch_1904 {
        (1904, 1, 1)
    } else if days < 60 {
        (1899, 12, 31)
    } else {
        (1899, 12, 30)
    };
    let date = chrono::NaiveDate::from_ymd_opt(base.0, base.1, base.2)?.and_hms_opt(0, 0, 0)?
        + chrono::Duration::seconds((serial * 86400.).round() as i64);
    Some(if date.time() == chrono::NaiveTime::MIN {
        date.date().to_string()
    } else {
        date.to_string()
    })
}

fn sheets(p: &mut Package<'_>) -> Result<Content> {
    let styles = date_styles(&p.optional("xl/styles.xml")?)?;
    let rels = relationships(&p.text("xl/_rels/workbook.xml.rels")?)?;
    let strings = p.optional("xl/sharedStrings.xml")?;
    let shared: Vec<Arc<str>> = xml(&strings)?
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("si"))
        .map(|n| Arc::from(text_runs(n)))
        .collect();
    let book = p.text("xl/workbook.xml")?;
    let mut sheets = Vec::new();
    let mut budget = CELL_BUDGET;
    let mut truncated = false;
    let workbook = xml(&book)?;
    let epoch_1904 = child(workbook.root_element(), "workbookPr")
        .is_some_and(|n| matches!(attr(n, "date1904"), Some("1" | "true")));
    for node in workbook.descendants().filter(|n| n.has_tag_name("sheet")) {
        if matches!(attr(node, "state"), Some("hidden" | "veryHidden")) {
            continue;
        }
        ensure!(sheets.len() < 128, "Too many worksheets");
        let target = rels
            .get(attr(node, "id").unwrap_or_default())
            .context("Missing worksheet")?;
        let data = p.text(&part("xl", target))?;
        let doc = xml(&data)?;
        let Some(grid) = child(doc.root_element(), "sheetData") else {
            continue;
        };
        let mut sheet = Sheet {
            name: attr(node, "name").unwrap_or("Sheet").to_owned(),
            rows: 1,
            cols: 1,
            cells: HashMap::new(),
        };
        let mut next_row = 0;
        'rows: for row in grid.children().filter(|n| n.has_tag_name("row")) {
            let r = attr(row, "r")
                .map(str::parse::<usize>)
                .transpose()?
                .unwrap_or(next_row + 1);
            ensure!((1..=1_048_576).contains(&r), "Invalid row");
            next_row = r;
            let mut col = 0;
            for c in row.children().filter(|n| n.has_tag_name("c")) {
                if budget == 0 {
                    truncated = true;
                    break 'rows;
                }
                budget -= 1;
                if let Some(address) = attr(c, "r") {
                    col = 0;
                    for ch in address.bytes().take_while(u8::is_ascii_alphabetic) {
                        col = col * 26 + usize::from(ch.to_ascii_uppercase() - b'A' + 1);
                        ensure!(col <= 16384, "Invalid column");
                    }
                } else {
                    col += 1;
                }
                ensure!((1..=16384).contains(&col), "Invalid column");
                let v = child(c, "v").and_then(|v| v.text()).unwrap_or_default();
                let value: Arc<str> = match attr(c, "t") {
                    Some("inlineStr") => text_runs(c).into(),
                    Some("s") => shared
                        .get(v.parse::<usize>()?)
                        .context("Invalid string index")?
                        .clone(),
                    Some("b") if !v.is_empty() => if v == "1" { "TRUE" } else { "FALSE" }.into(),
                    _ if v.is_empty() => match child(c, "f").and_then(|f| f.text()) {
                        Some(f) => format!("={f}").into(),
                        None => continue,
                    },
                    None | Some("n")
                        if attr(c, "s")
                            .and_then(|s| s.parse::<usize>().ok())
                            .and_then(|s| styles.get(s))
                            .copied()
                            .unwrap_or(false) =>
                    {
                        excel_date(v, epoch_1904).map_or_else(|| v.into(), Into::into)
                    }
                    _ => v.into(),
                };
                sheet.rows = sheet.rows.max(r);
                sheet.cols = sheet.cols.max(col);
                sheet.cells.insert((r - 1, col - 1), value);
            }
        }
        sheets.push(sheet);
    }
    ensure!(!sheets.is_empty(), "No visible worksheets");
    Ok(Content::Workbook { sheets, truncated })
}

fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(if matches!(c, '\r' | '\n') { ' ' } else { c });
    }
    out
}

/// Maps `(numId, ilvl)` -> whether that Word list level is ordered (decimal/roman/letter).
fn numbering_ordered_map(numbering_xml: &str) -> HashMap<(String, usize), bool> {
    let Ok(doc) = xml(numbering_xml) else {
        return HashMap::new();
    };
    let mut abstract_levels: HashMap<String, HashMap<usize, bool>> = HashMap::new();
    for node in doc
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("abstractNum"))
    {
        let Some(id) = attr(node, "abstractNumId") else {
            continue;
        };
        let mut levels = HashMap::new();
        for lvl in node.children().filter(|n| n.has_tag_name("lvl")) {
            let ilvl = attr(lvl, "ilvl")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            let fmt = child(lvl, "numFmt")
                .and_then(|n| attr(n, "val"))
                .unwrap_or("bullet");
            let ordered = !matches!(fmt, "bullet" | "none");
            levels.insert(ilvl, ordered);
        }
        abstract_levels.insert(id.to_owned(), levels);
    }
    let mut out = HashMap::new();
    for node in doc
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("num"))
    {
        let Some(num_id) = attr(node, "numId") else {
            continue;
        };
        let Some(abstract_id) = child(node, "abstractNumId").and_then(|n| attr(n, "val")) else {
            continue;
        };
        if let Some(levels) = abstract_levels.get(abstract_id) {
            for (&ilvl, &ordered) in levels {
                out.insert((num_id.to_owned(), ilvl), ordered);
            }
        }
    }
    out
}

struct Word<'a, 'b> {
    package: &'a mut Package<'b>,
    rels: HashMap<String, String>,
    ordered_lists: HashMap<(String, usize), bool>,
    images: HashMap<String, Arc<gpui::Image>>,
    names: HashMap<String, String>,
}
impl Word<'_, '_> {
    fn image(&mut self, id: &str) -> Option<String> {
        let target = self.rels.get(id)?;
        if let Some(name) = self.names.get(target) {
            return Some(name.clone());
        }
        let path = part("word", target);
        let format = image_format_for_name(&path)?;
        let bytes = self.package.read(&path).ok()?;
        let name = format!("/media/{}", self.images.len());
        self.images.insert(
            name.clone(),
            Arc::new(gpui::Image::from_bytes(format, bytes)),
        );
        self.names.insert(target.clone(), name.clone());
        Some(name)
    }
    fn paragraph(&mut self, p: Node<'_, '_>, in_table_cell: bool) -> Result<String> {
        let mut out = String::new();
        if !in_table_cell && let Some(props) = child(p, "pPr") {
            let style = child(props, "pStyle")
                .and_then(|n| attr(n, "val"))
                .unwrap_or("")
                .to_ascii_lowercase();
            if let Some(level) = style
                .strip_prefix("heading")
                .unwrap_or(&style)
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|i| (1..=6).contains(i))
            {
                out.push_str(&"#".repeat(level));
                out.push(' ');
            } else if style == "title" {
                out.push_str("# ");
            } else if let Some(num_pr) = child(props, "numPr") {
                let ilvl = child(num_pr, "ilvl")
                    .and_then(|n| attr(n, "val"))
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0)
                    .min(6);
                let num_id = child(num_pr, "numId")
                    .and_then(|n| attr(n, "val"))
                    .unwrap_or("");
                let ordered = self
                    .ordered_lists
                    .get(&(num_id.to_owned(), ilvl))
                    .copied()
                    .unwrap_or(false);
                out.push_str(&"  ".repeat(ilvl));
                out.push_str(if ordered { "1. " } else { "- " });
            } else if style.starts_with("list") {
                out.push_str("- ");
            }
        }
        for run in p.descendants().filter(|n| n.has_tag_name("r")) {
            if run.ancestors().any(|n| n.has_tag_name("del")) {
                continue;
            }
            let props = child(run, "rPr");
            let enabled = |tag| {
                props
                    .and_then(|n| child(n, tag))
                    .is_some_and(|n| !matches!(attr(n, "val"), Some("false" | "0" | "off")))
            };
            if enabled("vanish") {
                continue;
            }
            for n in run.children().filter(Node::is_element) {
                match n.tag_name().name() {
                    "t" => {
                        let mut text = escape(n.text().unwrap_or(""));
                        if !text.is_empty() {
                            if enabled("strike") {
                                text = format!("~~{text}~~");
                            }
                            if enabled("b") {
                                text = format!("**{text}**");
                            }
                            if enabled("i") {
                                text = format!("*{text}*");
                            }
                        }
                        if let Some(url) = run
                            .ancestors()
                            .find(|a| a.has_tag_name("hyperlink"))
                            .and_then(|a| attr(a, "id"))
                            .and_then(|id| self.rels.get(id))
                            && url.len() < 2048
                            && (url.starts_with("https://") || url.starts_with("http://"))
                            && !url.contains(['<', '>', '\n', '\r', '\\'])
                        {
                            text = format!("[{text}](<{url}>)");
                        }
                        out.push_str(&text);
                    }
                    "tab" => out.push_str("    "),
                    "br" | "cr" => out.push_str(if in_table_cell { " " } else { "  \n" }),
                    "drawing" | "pict" => {
                        for node in n.descendants() {
                            if let Some(id) = attr(node, "embed").or_else(|| {
                                attr(node, "id").filter(|_| node.has_tag_name("imagedata"))
                            }) {
                                if let Some(name) = self.image(id) {
                                    if in_table_cell {
                                        out.push_str("[image]");
                                    } else {
                                        out.push_str(&format!("\n\n![image]({name})\n\n"));
                                    }
                                } else {
                                    out.push_str("[image]");
                                }
                            }
                        }
                    }
                    _ => {}
                }
                ensure!(out.len() <= 65536, "Paragraph too large for preview");
            }
        }
        Ok(out)
    }
}

fn word(p: &mut Package<'_>) -> Result<Content> {
    const MAX_WORD_MARKDOWN_BYTES: usize = 4 << 20;

    let rels = relationships(&p.optional("word/_rels/document.xml.rels")?)?;
    let ordered_lists = numbering_ordered_map(&p.optional("word/numbering.xml")?);
    let data = p.text("word/document.xml")?;
    let doc = xml(&data)?;
    let body = child(doc.root_element(), "body").context("Missing document body")?;
    let mut word = Word {
        package: p,
        rels,
        ordered_lists,
        images: HashMap::new(),
        names: HashMap::new(),
    };
    let mut markdown = String::new();
    let mut truncated = false;
    let mut prev_was_list = false;

    for n in body.children().filter(Node::is_element) {
        let mut block = String::new();
        let mut is_list = false;
        match n.tag_name().name() {
            "p" => {
                block = word.paragraph(n, false)?;
                let trimmed = block.trim_start();
                is_list = trimmed.starts_with("- ") || trimmed.starts_with("1. ");
            }
            "tbl" => {
                let mut header = String::new();
                for (i, row) in n.children().filter(|r| r.has_tag_name("tr")).enumerate() {
                    // Break very long tables into consecutive virtualized table
                    // blocks with repeated headers so no single list item lays
                    // out hundreds of rows at once.
                    if i > 1 && (i % 64 == 0 || block.len() >= 16000) {
                        if markdown.len() + block.len() + 2 > MAX_WORD_MARKDOWN_BYTES {
                            truncated = true;
                            break;
                        }
                        if !markdown.is_empty() {
                            markdown.push_str("\n\n");
                        }
                        markdown.push_str(&block);
                        block.clone_from(&header);
                    }
                    let mut cols = 0;
                    block.push('|');
                    for cell in row.children().filter(|c| c.has_tag_name("tc")) {
                        cols += 1;
                        for para in cell.children().filter(|c| c.has_tag_name("p")) {
                            block.push_str(&word.paragraph(para, true)?.replace('\n', " "));
                            block.push(' ');
                        }
                        block.push('|');
                    }
                    block.push('\n');
                    if i == 0 {
                        block.push_str(&"|---".repeat(cols));
                        block.push_str("|\n");
                        header.clone_from(&block);
                    }
                    ensure!(
                        cols <= 64 && block.len() < 65536,
                        "Table too large for preview"
                    );
                }
            }
            _ => continue,
        }
        if truncated {
            break;
        }
        if block.trim().is_empty() {
            prev_was_list = false;
            continue;
        }
        let separator = if markdown.is_empty() {
            ""
        } else if prev_was_list && is_list {
            "\n"
        } else {
            "\n\n"
        };
        if markdown.len() + separator.len() + block.len() > MAX_WORD_MARKDOWN_BYTES {
            truncated = true;
            break;
        }
        markdown.push_str(separator);
        markdown.push_str(&block);
        prev_was_list = is_list;
    }
    Ok(Content::Document {
        markdown,
        truncated,
        images: word.images,
    })
}
