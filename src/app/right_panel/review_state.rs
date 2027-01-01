use super::*;
use crate::review_diff::Snapshot;

fn file_index(snapshot: &Snapshot, path: &str) -> Option<usize> {
    snapshot.files.iter().position(|file| file.path == path)
}

fn remap_row(old: &Snapshot, new: &Snapshot, row: usize) -> Option<usize> {
    let line = old.lines.get(row)?;
    let index = file_index(new, &old.files.get(line.file_index)?.path)?;
    let header = new.files.get(index)?.diff_line?;
    let Some(number) = line.new_line.or(line.old_line) else {
        let relative = row.saturating_sub(old.files[line.file_index].diff_line?);
        let candidate = header + relative;
        return Some(
            if new
                .lines
                .get(candidate)
                .is_some_and(|other| other.file_index == index && other.kind == line.kind)
            {
                candidate
            } else {
                header
            },
        );
    };
    let rows = new.lines[header..]
        .iter()
        .take_while(|l| l.file_index == index);
    let mut nearest = header;
    let mut distance = u32::MAX;
    for (offset, other) in rows.enumerate() {
        let Some(n) = (if line.new_line.is_some() {
            other.new_line
        } else {
            other.old_line
        }) else {
            continue;
        };
        let delta = n.abs_diff(number);
        if delta < distance {
            nearest = header + offset;
            distance = delta;
            if delta == 0 {
                break;
            }
        }
    }
    Some(nearest)
}

fn remap_selection(
    old: &Snapshot,
    new: &Snapshot,
    spans: &[md::selection::Span],
) -> Option<Vec<md::selection::Span>> {
    let first = spans.first()?.key.index;
    let start = remap_row(old, new, first)?;
    // A new file can shift every row. Preserve only an intact selection:
    // never associate old text with changed lines or a different path.
    spans
        .iter()
        .map(|span| {
            let old_row = old.lines.get(span.key.index)?;
            let index = start.checked_add(span.key.index.checked_sub(first)?)?;
            let new_row = new.lines.get(index)?;
            if old.files.get(old_row.file_index)?.path != new.files.get(new_row.file_index)?.path
                || old_row.kind != new_row.kind
                || old_row.content != new_row.content
                || old_row.new_line != new_row.new_line
                || old_row.old_line != new_row.old_line
            {
                return None;
            }
            let mut span = span.clone();
            span.key = md::selection::TextKey::new(
                diff_row_selection_key("review-diff", new_row, index),
                index,
            );
            Some(span)
        })
        .collect()
}
impl Waku {
    pub(super) fn apply_review_refresh(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        let old = self.right_panel_diff_snapshot.as_deref();
        let old_file = |index: usize| old?.files.get(index);
        let remap = |index| file_index(&snapshot, &old_file(index)?.path);
        let mut top = self.right_panel_diff_list_state.logical_scroll_top();
        let anchor = old.and_then(|old| remap_row(old, &snapshot, top.item_ix));

        // The user can move both cursors while Git is running. Rebase the
        // latest cursor, not the position at the start of the request.
        if let Some(index) = self.right_panel_diff_tree_cursor
            && let Some(ReviewDiffTreeRow::File { file_index, .. }) =
                self.right_panel_diff_tree_rows.borrow_mut().get_mut(index)
        {
            if let Some(mapped) = remap(*file_index) {
                *file_index = mapped;
            } else {
                self.right_panel_diff_tree_cursor = None;
            }
        }
        self.right_panel_diff_selected_file = self
            .right_panel_diff_selected_file
            .and_then(remap)
            .or_else(|| (!snapshot.files.is_empty()).then_some(0));

        let directories = review_diff_directory_paths(&snapshot.files);
        if let Some(old) = old {
            let previous = review_diff_directory_paths(&old.files);
            self.right_panel_diff_expanded_paths
                .retain(|path| directories.contains(path));
            self.right_panel_diff_expanded_paths
                .extend(directories.difference(&previous).cloned());
        } else {
            self.right_panel_diff_expanded_paths = directories;
        }

        let selection = &self.right_panel_diff_selection;
        let rebased = old
            .and_then(|old| remap_selection(old, &snapshot, selection.selection.borrow().spans()));
        selection.clear();
        if let Some(spans) = rebased {
            selection.selection.borrow_mut().set_spans(spans);
        }
        self.right_panel_diff_list_state.reset(snapshot.lines.len());
        if let Some(index) = anchor {
            top.item_ix = index;
            self.right_panel_diff_list_state.scroll_to(top);
        }
        self.right_panel_diff_snapshot = Some(Arc::new(snapshot));
        self.sync_right_panel_diff_tree_rows(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_follows_file_and_line_not_old_list_index() {
        let parse = |names: &[&str]| {
            let stats = names
                .iter()
                .map(|p| format!("1\t1\t{p}\n"))
                .collect::<String>();
            let patch = names
                .iter()
                .map(|p| {
                    format!(
                        "diff --git a/{p} b/{p}\n--- a/{p}\n+++ b/{p}\n@@ -1 +1 @@\n-old\n+new\n"
                    )
                })
                .collect::<String>();
            crate::review_diff::parse_collected(ReviewDiffSource::Uncommitted, &stats, &patch, true)
        };
        let old = parse(&["b.rs"]);
        let new = parse(&["a.rs", "b.rs"]);
        for row in 0..old.lines.len() {
            let line = &new.lines[remap_row(&old, &new, row).unwrap()];
            assert_eq!(new.files[line.file_index].path, "b.rs");
            assert_eq!(line.kind, old.lines[row].kind);
        }
        let index = old
            .lines
            .iter()
            .position(|row| row.content == "new")
            .unwrap();
        let span = md::selection::Span {
            key: md::selection::TextKey::new("original", index),
            text: "new".into(),
            range: 0..2,
            separator: Default::default(),
        };
        let spans = [span];
        let mapped = remap_selection(&old, &new, &spans).unwrap();
        let changed = mapped[0].key.index;
        assert!(changed > index);
        assert_eq!(new.files[new.lines[changed].file_index].path, "b.rs");
        let mut edited = new.clone();
        edited.lines[changed].content = "different".into();
        assert!(remap_selection(&old, &edited, &spans).is_none());
        assert!(!old.lines.is_empty());
        assert_eq!(remap_row(&old, &parse(&["a.rs"]), 0), None);
    }
}
