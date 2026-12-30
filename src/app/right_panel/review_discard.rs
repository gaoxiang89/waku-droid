use super::*;
use crate::app::git_graph_actions::GitGraphDialogKind;
use crate::review_diff::{File, FileStatus};

/// Bind confirmation to the file and Git range the user saw. A live refresh
/// can replace or reorder the rows while the dialog is open.
pub(in crate::app) struct ReviewDiscard {
    scope: PanelScope,
    source: ReviewDiffSource,
    path: String,
    from: String,
    to: String,
    remove_file: bool,
}

impl ReviewDiscard {
    pub(in crate::app) fn message(&self) -> String {
        if self.remove_file {
            return tr!("diff.discard_added", name = &self.path);
        }
        match self.source {
            ReviewDiffSource::Unstaged => tr!("diff.discard_unstaged", name = &self.path),
            ReviewDiffSource::Staged => tr!("diff.discard_staged", name = &self.path),
            _ => tr!("diff.discard_uncommitted", name = &self.path),
        }
    }
}

impl Waku {
    pub(super) fn review_discard_button(
        &self,
        prefix: &str,
        index: usize,
        file: &File,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let snapshot = self.right_panel_diff_snapshot.as_ref()?;
        snapshot.discard_range.as_ref()?;
        if self.git_graph_ui.pending()
            || file.path.contains(['"', '\\', char::REPLACEMENT_CHARACTER])
            || file.path.contains(char::is_control)
        {
            return None;
        }
        let rendered = Arc::downgrade(snapshot);
        let path = file.path.clone();
        let remove_file = file.status == FileStatus::Added;
        Some(self.git_graph_action_button(
            format!("{prefix}-discard-{index}"),
            Some("icons/rewind.svg"),
            None,
            tr!("diff.undo_changes"),
            theme,
            cx,
            move |this, window, cx| {
                let Some(snapshot) = rendered.upgrade() else {
                    return;
                };
                let Some(scope) = this.selected_panel_scope() else {
                    return;
                };
                if !this
                    .right_panel_diff_snapshot
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &snapshot))
                {
                    return;
                }
                let Some((from, to)) = &snapshot.discard_range else {
                    return;
                };
                this.open_git_graph_dialog(
                    GitGraphDialogKind::DiscardReviewFile(ReviewDiscard {
                        scope,
                        source: snapshot.source,
                        path: path.clone(),
                        from: from.clone(),
                        to: to.clone(),
                        remove_file,
                    }),
                    window,
                    cx,
                );
            },
        ))
    }

    pub(in crate::app) fn discard_review_file(
        &mut self,
        discard: &ReviewDiscard,
        cx: &mut Context<Self>,
    ) {
        if self.git_graph_ui.pending()
            || self.selected_panel_scope().as_ref() != Some(&discard.scope)
            || self.right_panel_diff_source != discard.source
        {
            return;
        }
        let scope = discard.scope.clone();
        let editor_path =
            join_workspace_relative_path("", &discard.path, workspace_separator(&scope.workspace));
        if self.right_panel_file_is_dirty(&editor_path)
            || self.right_panel_file_is_dirty(&discard.path)
        {
            self.show_toast(tr!("diff.discard_dirty", name = &discard.path));
            return;
        }

        let remove_file = discard.remove_file;
        let operation = waku_client::WorkspaceOperation::DiscardReviewFile {
            cwd: scope.workspace.clone(),
            source: crate::review_diff::wire_source(discard.source),
            path: discard.path.clone(),
            from: discard.from.clone(),
            to: discard.to.clone(),
            remove_file,
        };
        self.git_graph_ui.pending = true;
        let workspace = waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match workspace.request(operation)? {
                        waku_client::WorkspaceResult::Ack => Ok(()),
                        _ => anyhow::bail!("the daemon returned an invalid discard response"),
                    }
                })
                .await;
            let _ = waku.update(cx, |waku, cx| {
                waku.git_graph_ui.pending = false;
                if waku.selected_panel_scope().as_ref() == Some(&scope) {
                    if result.is_ok() && !waku.right_panel_file_is_dirty(&editor_path) {
                        if remove_file {
                            waku.close_right_panel_paths_under(&editor_path, false, cx);
                        } else if let Some(editor) =
                            waku.right_panel_file_editors.get_mut(&editor_path)
                        {
                            // Supersede a read started before the discard. Reload
                            // will advance read_epoch and ignore that old result.
                            editor.reading = false;
                            waku.reload_right_panel_file_if_clean(&editor_path, cx);
                        }
                    }
                    // Supersede any pre-discard refresh, including on stale-file errors.
                    waku.right_panel_diff_refresh.reset();
                    waku.invalidate_workspace_queries(cx);
                } else {
                    waku.branch_snapshots.invalidate(&scope);
                    waku.git_graph_snapshots.invalidate(&scope);
                }
                match result {
                    Ok(()) => {
                        waku.show_success_toast(tr!("diff.changes_undone", name = editor_path))
                    }
                    Err(error) => {
                        waku.show_toast(tr!("git_graph.action_failed", error = error.to_string()))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
