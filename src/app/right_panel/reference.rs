use super::*;
use crate::md::selection::Span;

enum Reference {
    Path(String),
    Code(String, SharedString, std::ops::Range<usize>),
    Diff(Arc<ReviewDiffSnapshot>, Vec<Span>),
}

impl Reference {
    fn text(&self) -> String {
        match self {
            Self::Path(path) => path.clone(),
            Self::Code(path, text, range) => {
                let start = text[..range.start].bytes().filter(|b| *b == b'\n').count() + 1;
                let snippet = text[range.clone()].trim_end_matches(['\r', '\n']);
                let end = start + snippet.bytes().filter(|b| *b == b'\n').count();
                let mut result = format!("{path}:{start}");
                if end != start {
                    result.push_str(&format!("-{end}"));
                }
                if !snippet.is_empty() {
                    result.push('\n');
                    result.push_str(&snippet.replace("\r\n", "\n"));
                }
                result
            }
            Self::Diff(snapshot, spans) => {
                let mut result = String::new();
                let mut file = None;
                for span in spans {
                    let Some(row) = snapshot.lines.get(span.key.index) else {
                        continue;
                    };
                    if file != Some(row.file_index) {
                        file = Some(row.file_index);
                        if !result.is_empty() {
                            result.push('\n');
                        }
                        result.push_str(&snapshot.files[row.file_index].path);
                        if let Some(n) = row.new_line.or(row.old_line) {
                            result.push_str(&format!(":{n}"));
                        }
                    }
                    result.push('\n');
                    result.push(match row.kind {
                        crate::review_diff::LineKind::Deletion => '-',
                        crate::review_diff::LineKind::Addition => '+',
                        _ => ' ',
                    });
                    result.push_str(&span.text[span.range.clone()]);
                }
                result
            }
        }
    }
}

#[derive(Clone)]
pub(super) enum Source {
    File(String, bool),
    Review,
}

impl Waku {
    pub(super) fn reference_menu(&self, source: Source, cx: &mut Context<Self>) -> AnyElement {
        let id = match source {
            Source::File(_, _) => "file-reference",
            Source::Review => "review-reference",
        };
        let handle = self.menu_handle(id, cx);
        let weak = cx.entity().downgrade();
        dropdown_menu(
            MenuChip::new(id)
                .label(tr!("files.reference"))
                .height(px(26.))
                .selected(handle.is_open()),
            SharedString::from(format!("{id}-menu")),
            &handle,
            MenuAlign::BelowRight,
            move |cx| Self::reference_items(&weak, &source, cx),
        )
    }

    pub(super) fn reference_items(
        weak: &WeakEntity<Self>,
        source: &Source,
        cx: &App,
    ) -> Vec<MenuItem> {
        let Some(app) = weak.upgrade() else {
            return Vec::new();
        };
        let this = app.read(cx);
        let reference = match source {
            Source::File(path, use_selection) => {
                if *use_selection
                    && let Some(editor) = this.right_panel_file_editors.get(path)
                    && editor.writable
                    && !editor.state.read(cx).selected_range().is_empty()
                {
                    let input = editor.state.read(cx);
                    Reference::Code(path.clone(), input.content_shared(), input.selected_range())
                } else {
                    Reference::Path(path.clone())
                }
            }
            Source::Review => {
                let Some(snapshot) = this.right_panel_diff_snapshot.as_ref() else {
                    return Vec::new();
                };
                let selected = this.right_panel_diff_selection.selection.borrow();
                if !selected.is_empty() {
                    Reference::Diff(snapshot.clone(), selected.spans().to_vec())
                } else if let Some(file) = this
                    .right_panel_diff_selected_file
                    .and_then(|i| snapshot.files.get(i))
                {
                    Reference::Path(file.path.clone())
                } else {
                    return Vec::new();
                }
            }
        };
        let reference = Rc::new(reference);
        let copy = reference.clone();
        let owner = weak.clone();
        let mut items = vec![
            MenuItem::new(tr!("files.copy_reference"), move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.text()));
                let _ = owner.update(cx, |this, cx| {
                    this.show_success_toast(tr!("files.reference_copied"));
                    cx.notify();
                });
            })
            .icon("icons/copy.svg"),
        ];
        let scope = this.selected_panel_scope();
        let main = this
            .bottom_panel_terminal_groups
            .iter()
            .enumerate()
            .map(|(i, g)| ((i + 1).to_string(), g));
        let side = this
            .right_panel_surfaces
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                let group = this.right_panel_terminal_groups.get(&s.terminal_id()?)?;
                Some((format!("{} {}", tr!("files.reference_side"), i + 1), group))
            });
        for (label, group) in main.chain(side) {
            for (index, terminal) in group.panes().into_iter().enumerate() {
                let view = terminal.read(cx);
                if view.exited() {
                    continue;
                }
                let title = super::super::bottom_panel::bottom_panel_tab_label(
                    view.title(),
                    view.working_directory(),
                );
                let target = format!("{label}.{} · {title}", index + 1);
                let pane = terminal.downgrade();
                let owner = weak.clone();
                let text = reference.clone();
                let scope = scope.clone();
                items.push(
                    MenuItem::new(tr!("files.reference_to", target = target), move |_, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            if this.selected_panel_scope() == scope
                                && let Some(pane) = pane.upgrade()
                                && !pane.read(cx).exited()
                                && this.focus_workspace_terminal(pane.entity_id(), cx)
                            {
                                pane.update(cx, |view, cx| view.insert_reference(text.text(), cx));
                            } else {
                                this.show_toast(tr!("files.reference_target_gone"));
                                cx.notify();
                            }
                        });
                    })
                    .icon("icons/terminal-square.svg"),
                );
            }
        }
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_reference_preserves_unicode_and_excludes_trailing_newline() {
        let source = "one\r\n中文\r\nnext\r\nend";
        let text = Reference::Code(
            "a b.rs".into(),
            source.into(),
            5..source.find("end").unwrap(),
        )
        .text();
        assert_eq!(text, "a b.rs:2-3\n中文\nnext");
    }

    #[test]
    fn review_reference_uses_both_sides_of_a_patch() {
        let snapshot = crate::review_diff::parse_collected(
            ReviewDiffSource::Uncommitted,
            "1\t1\tb.rs\n",
            "diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -7 +7 @@\n-before\n+after\n",
            false,
        );
        let spans = snapshot
            .lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.old_line.is_some() || l.new_line.is_some())
            .map(|(index, l)| Span {
                key: md::selection::TextKey::new(
                    diff_row_selection_key("review-diff", l, index),
                    index,
                ),
                range: 0..l.content.len(),
                text: l.content.as_str().into(),
                separator: md::selection::CopySeparator::Newline,
            })
            .collect();
        assert_eq!(
            Reference::Diff(Arc::new(snapshot), spans).text(),
            "b.rs:7\n-before\n+after"
        );
    }
}
