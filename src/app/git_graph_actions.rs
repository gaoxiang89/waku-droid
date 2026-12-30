//! Git Graph interaction: inline file diffs, the compare selection, context
//! menus, and the dialogs that guard actions which rewrite history.
//!
//! Every `git` call runs on the daemon through a background task. Render only
//! reads the query caches below; a miss starts one fetch and draws a loading
//! line until it lands.

use std::sync::Arc;

use gpui::{KeyBinding, actions};
use waku_client::git::{
    GitDiffSpec, GitGraphAction, GitGraphFile, GitGraphRef, GitGraphRefKind, GitResetMode,
};

use super::right_panel::{DiffRowStyle, render_diff_code_row};
use super::*;

const DIALOG_CONTEXT: &str = "GitGraphDialog";
const DIALOG_FIELD_CONTEXT: &str = "GitGraphDialog > TextInput";
/// Rows drawn for one expanded file. The detail pane is not virtualized, so a
/// generated file must not turn into thousands of elements per frame.
const MAX_INLINE_LINES: usize = 800;
/// Height of one changed-file row, shared with the commit page's virtualized
/// file list so its uniform item height cannot drift from the painted row.
pub(super) const FILE_ROW_HEIGHT: f32 = 30.0;

/// Which half of the index an uncommitted file row belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StageGroup {
    Staged,
    Changes,
}

actions!(
    waku_git_graph_dialog,
    [ConfirmGitGraphDialog, DismissGitGraphDialog]
);

pub(super) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(
            "secondary-enter",
            ConfirmGitGraphDialog,
            Some(DIALOG_CONTEXT),
        ),
        KeyBinding::new("escape", DismissGitGraphDialog, Some(DIALOG_CONTEXT)),
        KeyBinding::new("escape", DismissGitGraphDialog, Some(DIALOG_FIELD_CONTEXT)),
    ]);
}

/// A parsed, syntax-tokenized patch for one file, built off the UI thread.
pub(super) struct InlineDiff {
    pub(super) lines: Vec<crate::review_diff::Line>,
    pub(super) truncated: bool,
}

type FileDiffKey = (PanelScope, GitDiffSpec, String);

pub(super) struct GitGraphUi {
    /// Files opened in the detail pane, for the diff spec in `expanded_spec`.
    /// Selecting something else closes them.
    expanded: HashSet<String>,
    expanded_spec: Option<(PanelScope, GitDiffSpec)>,
    file_diffs: QueryCache<FileDiffKey, Result<InlineDiff, String>>,
    /// The last diff drawn per expanded file, kept while an uncommitted diff
    /// refetches so the pane does not flash a loading line on every refresh.
    shown_diffs: HashMap<String, Arc<Result<InlineDiff, String>>>,
    compare_files: QueryCache<(PanelScope, String, String), Result<Vec<GitGraphFile>, String>>,
    /// Second commit picked with the primary modifier; the detail pane then
    /// compares it with the selected row.
    compare: Option<(PanelScope, String)>,
    dialog: Option<GitGraphDialog>,
    name_input: Entity<TextInput>,
    message_input: Entity<TextInput>,
    pub(super) selection: TranscriptSelection,
    pub(super) pending: bool,
}

impl GitGraphUi {
    pub(super) fn has_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn new(window: &mut Window, cx: &mut App) -> Self {
        let name_input = cx.new(|cx| TextInput::new(window, cx));
        let message_input = cx
            .new(|cx| TextInput::new(window, cx).placeholder(tr!("git_graph.dialog.tag_message")));
        Self {
            expanded: HashSet::new(),
            expanded_spec: None,
            file_diffs: QueryCache::new(64),
            shown_diffs: HashMap::new(),
            compare_files: QueryCache::new(16),
            compare: None,
            dialog: None,
            name_input,
            message_input,
            selection: TranscriptSelection::default(),
            pending: false,
        }
    }

    /// Enter in either dialog field confirms the dialog.
    pub(super) fn subscribe(&self, cx: &mut Context<Waku>) {
        for input in [&self.name_input, &self.message_input] {
            cx.subscribe(input, |this: &mut Waku, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Submit(_)) && this.git_graph_ui.dialog.is_some() {
                    this.confirm_git_graph_dialog(cx);
                }
            })
            .detach();
        }
    }

    pub(super) fn retain_host(&mut self, keep_host: impl Fn(&waku_client::hosts::HostKey) -> bool) {
        if self
            .expanded_spec
            .as_ref()
            .is_some_and(|(scope, _)| !keep_host(&scope.host))
        {
            self.expanded.clear();
            self.expanded_spec = None;
            self.shown_diffs.clear();
        }
        self.file_diffs
            .retain(|(scope, _, _)| keep_host(&scope.host));
        self.compare_files
            .retain(|(scope, _, _)| keep_host(&scope.host));
        if self
            .compare
            .as_ref()
            .is_some_and(|(scope, _)| !keep_host(&scope.host))
        {
            self.compare = None;
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.pending
    }
}

pub(super) struct GitGraphDialog {
    kind: GitGraphDialogKind,
    cancel_focus: FocusHandle,
    confirm_focus: FocusHandle,
    /// "Check out after creating" or "force delete", depending on `kind`.
    toggle: bool,
}

pub(super) enum GitGraphDialogKind {
    DiscardReviewFile(right_panel::ReviewDiscard),
    Confirm {
        title: String,
        message: String,
        confirm: String,
        action: GitGraphAction,
    },
    DeleteBranch {
        name: String,
    },
    CreateBranch {
        start: String,
        label: String,
    },
    CreateTag {
        target: String,
        label: String,
    },
    RenameBranch {
        from: String,
    },
}

impl GitGraphDialogKind {
    fn has_input(&self) -> bool {
        matches!(
            self,
            Self::CreateBranch { .. } | Self::CreateTag { .. } | Self::RenameBranch { .. }
        )
    }

    fn danger(&self) -> bool {
        matches!(
            self,
            Self::Confirm { .. } | Self::DeleteBranch { .. } | Self::DiscardReviewFile(_)
        )
    }
}

/// What a commit row's menu acts on.
#[derive(Clone)]
pub(super) struct CommitMenuTarget {
    pub(super) index: usize,
    pub(super) hash: String,
    pub(super) subject: String,
    /// The selected commit, when it is a different row this one can be
    /// compared with.
    pub(super) compare_with: Option<String>,
}

impl Waku {
    // ── Diff spec and compare selection ─────────────────────────────────

    /// What the detail pane compares for the selected row.
    pub(super) fn git_graph_detail_spec(
        &self,
        index: usize,
        snapshot: &waku_client::git::GitGraphSnapshot,
    ) -> Option<GitDiffSpec> {
        let uncommitted = !snapshot.uncommitted.is_empty();
        if uncommitted && index == 0 {
            return Some(GitDiffSpec::Uncommitted);
        }
        let position = index - usize::from(uncommitted);
        let commit = snapshot.commits.get(position)?;
        let scope = self.selected_panel_scope()?;
        let other = self
            .git_graph_ui
            .compare
            .as_ref()
            .filter(|(compare_scope, hash)| compare_scope == &scope && *hash != commit.hash)
            .and_then(|(_, hash)| {
                snapshot
                    .commits
                    .iter()
                    .position(|candidate| &candidate.hash == hash)
            });
        Some(match other {
            // Newest-first: the row further down is the older side.
            Some(other) if other > position => GitDiffSpec::Compare {
                from: snapshot.commits[other].hash.clone(),
                to: commit.hash.clone(),
            },
            Some(other) => GitDiffSpec::Compare {
                from: commit.hash.clone(),
                to: snapshot.commits[other].hash.clone(),
            },
            None => GitDiffSpec::Commit {
                hash: commit.hash.clone(),
            },
        })
    }

    pub(super) fn git_graph_compare_hash(&self) -> Option<&str> {
        let scope = self.selected_panel_scope()?;
        self.git_graph_ui
            .compare
            .as_ref()
            .filter(|(compare_scope, _)| compare_scope == &scope)
            .map(|(_, hash)| hash.as_str())
    }

    /// Primary-modifier click: compare `hash` with the selected row, or drop
    /// the comparison when the same commit is picked again.
    pub(super) fn toggle_git_graph_compare(&mut self, hash: String, cx: &mut Context<Self>) {
        let Some(scope) = self.selected_panel_scope() else {
            return;
        };
        if self.git_graph_compare_hash() == Some(hash.as_str()) {
            self.git_graph_ui.compare = None;
        } else {
            self.git_graph_ui.compare = Some((scope, hash));
        }
        self.git_graph_detail_scroll
            .set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    }

    pub(super) fn clear_git_graph_compare(&mut self) -> bool {
        self.git_graph_ui.compare.take().is_some()
    }

    fn git_graph_compare_files(
        &mut self,
        scope: &PanelScope,
        from: &str,
        to: &str,
        cx: &mut Context<Self>,
    ) -> Option<Arc<Result<Vec<GitGraphFile>, String>>> {
        let key = (scope.clone(), from.to_owned(), to.to_owned());
        match self.git_graph_ui.compare_files.read(&key) {
            Query::Ready(value) => Some(value),
            Query::Pending => None,
            Query::Missing(token) => {
                let workspace =
                    waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
                let (scope, from, to) = key;
                let cwd = scope.workspace;
                cx.spawn(async move |waku, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            match workspace.request(
                                waku_client::WorkspaceOperation::InspectGitCompare {
                                    cwd,
                                    from,
                                    to,
                                },
                            ) {
                                Ok(waku_client::WorkspaceResult::GitCompare { files }) => Ok(files),
                                Ok(_) => {
                                    Err("the daemon returned an invalid compare response"
                                        .to_owned())
                                }
                                Err(error) => Err(error.to_string()),
                            }
                        })
                        .await;
                    let _ = waku.update(cx, |waku, cx| {
                        if waku.git_graph_ui.compare_files.fulfill(token, result) {
                            cx.notify();
                        }
                    });
                })
                .detach();
                None
            }
        }
    }

    // ── Inline file diffs ───────────────────────────────────────────────

    /// Called once per detail render: a different spec closes every file
    /// opened for the previous one.
    pub(super) fn sync_git_graph_expanded(&mut self, scope: &PanelScope, spec: &GitDiffSpec) {
        let current = self
            .git_graph_ui
            .expanded_spec
            .as_ref()
            .is_some_and(|(expanded_scope, expanded)| expanded_scope == scope && expanded == spec);
        if !current {
            self.git_graph_ui.expanded.clear();
            self.git_graph_ui.shown_diffs.clear();
            self.git_graph_ui.expanded_spec = Some((scope.clone(), spec.clone()));
        }
    }

    fn toggle_git_graph_file(&mut self, file: String, cx: &mut Context<Self>) {
        if self.git_commit_page_open() {
            self.select_git_commit_path(&file, cx);
            return;
        }
        if !self.git_graph_ui.expanded.remove(&file) {
            self.git_graph_ui.expanded.insert(file);
        } else {
            self.git_graph_ui.shown_diffs.remove(&file);
        }
        cx.notify();
    }

    /// A fresh graph means the working tree may have moved; refetch the
    /// uncommitted diffs that are open. Commit diffs never change.
    pub(super) fn invalidate_git_graph_uncommitted_diffs(&mut self, scope: &PanelScope) {
        let Some((expanded_scope, GitDiffSpec::Uncommitted)) = &self.git_graph_ui.expanded_spec
        else {
            return;
        };
        if expanded_scope != scope {
            return;
        }
        for file in &self.git_graph_ui.expanded {
            self.git_graph_ui.file_diffs.invalidate(&(
                scope.clone(),
                GitDiffSpec::Uncommitted,
                file.clone(),
            ));
        }
    }

    pub(super) fn git_graph_file_diff(
        &mut self,
        scope: &PanelScope,
        spec: &GitDiffSpec,
        file: &GitGraphFile,
        cx: &mut Context<Self>,
    ) -> Option<Arc<Result<InlineDiff, String>>> {
        let key = (scope.clone(), spec.clone(), file.path.clone());
        let value = match self.git_graph_ui.file_diffs.read(&key) {
            Query::Ready(value) => Some(value),
            Query::Pending => None,
            Query::Missing(token) => {
                self.spawn_git_graph_file_diff(key, file.old_path.clone(), token, cx);
                None
            }
        };
        match value {
            Some(value) => {
                self.git_graph_ui
                    .shown_diffs
                    .insert(file.path.clone(), Arc::clone(&value));
                Some(value)
            }
            None => self.git_graph_ui.shown_diffs.get(&file.path).cloned(),
        }
    }

    fn spawn_git_graph_file_diff(
        &self,
        key: FileDiffKey,
        old_path: Option<String>,
        token: crate::query::FetchToken<FileDiffKey>,
        cx: &mut Context<Self>,
    ) {
        let workspace = waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
        let (scope, spec, path) = key;
        let cwd = scope.workspace;
        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let diff = match workspace.request(
                        waku_client::WorkspaceOperation::InspectGitFileDiff {
                            cwd,
                            spec,
                            path,
                            old_path,
                        },
                    ) {
                        Ok(waku_client::WorkspaceResult::GitFileDiff { diff }) => diff,
                        Ok(_) => {
                            return Err("the daemon returned an invalid diff response".to_owned());
                        }
                        Err(error) => return Err(error.to_string()),
                    };
                    let parsed = crate::review_diff::parse_collected(
                        ReviewDiffSource::default(),
                        "",
                        &diff.patch,
                        false,
                    );
                    let mut lines = parsed
                        .lines
                        .into_iter()
                        .filter(|line| line.kind != crate::review_diff::LineKind::FileHeader)
                        .collect::<Vec<_>>();
                    let truncated = diff.truncated || lines.len() > MAX_INLINE_LINES;
                    lines.truncate(MAX_INLINE_LINES);
                    Ok(InlineDiff { lines, truncated })
                })
                .await;
            let _ = waku.update(cx, |waku, cx| {
                if waku.git_graph_ui.file_diffs.fulfill(token, result) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The detail pane for the selected row: header, file list, and any
    /// files opened inline.
    pub(super) fn render_git_graph_detail(
        &mut self,
        index: usize,
        snapshot: &waku_client::git::GitGraphSnapshot,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(scope) = self.selected_panel_scope() else {
            return div().id("git-graph-detail-empty");
        };
        let Some(spec) = self.git_graph_detail_spec(index, snapshot) else {
            return div().id("git-graph-detail-empty");
        };
        self.sync_git_graph_expanded(&scope, &spec);
        let expanded = !self.git_graph_ui.expanded.is_empty();
        let mut body = div()
            .id("git-graph-detail-scroll")
            .overflow_y_scroll()
            .track_scroll(&self.git_graph_detail_scroll)
            .border_t_1()
            .border_color(theme.border)
            // An open diff needs room; split the panel with the list instead
            // of squeezing the patch into the summary's height.
            .when(expanded, |element| element.flex_1().min_h(px(180.0)))
            .when(!expanded, |element| element.flex_none().max_h(px(260.0)))
            .px(px(12.0))
            .py(px(10.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(md::render::frame_reset(self.git_graph_ui.selection.clone()));

        let files: Result<Option<Vec<GitGraphFile>>, String> = match &spec {
            GitDiffSpec::Uncommitted => {
                let commit_button = self.git_graph_action_button(
                    "git-graph-commit-button".to_owned(),
                    Some("icons/git-commit-horizontal.svg"),
                    Some(tr!("git_graph.menu.commit")),
                    tr!("git_graph.commit_tooltip"),
                    theme,
                    cx,
                    |this, window, cx| this.open_commit_dialog(window, cx),
                );
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(sp(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(tr!("git_graph.uncommitted")),
                        )
                        .child(commit_button),
                );
                Ok(Some(snapshot.uncommitted.clone()))
            }
            GitDiffSpec::Commit { hash } => {
                let commit = snapshot
                    .commits
                    .iter()
                    .find(|commit| &commit.hash == hash)
                    .cloned();
                let Some(commit) = commit else {
                    return body;
                };
                body = self.render_git_graph_commit_header(body, &commit, theme, cx);
                match self.git_commit_detail(hash, cx).as_deref() {
                    Some(Ok(detail)) => {
                        if let Some(extra) =
                            super::git_graph::message_body(&commit.subject, &detail.body)
                        {
                            body = body.child(
                                div()
                                    .text_size(sp(12.0))
                                    .line_height(sp(17.0))
                                    .text_color(theme.text_secondary)
                                    .whitespace_normal()
                                    .child(extra.to_owned()),
                            );
                        }
                        Ok(Some(detail.files.clone()))
                    }
                    Some(Err(error)) => Err(error.clone()),
                    None => Ok(None),
                }
            }
            GitDiffSpec::Compare { from, to } => {
                let subject = |hash: &str| {
                    snapshot
                        .commits
                        .iter()
                        .find(|commit| commit.hash == hash)
                        .map(|commit| commit.subject.clone())
                        .unwrap_or_default()
                };
                body = body
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(sp(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(icon("icons/file-diff.svg", 13.0, theme.text_secondary))
                            .child(tr!(
                                "git_graph.compare_title",
                                from = super::git_graph::short_hash(from),
                                to = super::git_graph::short_hash(to)
                            )),
                    )
                    .child(compare_side(
                        tr!("git_graph.compare_from"),
                        subject(from),
                        theme,
                    ))
                    .child(compare_side(
                        tr!("git_graph.compare_to"),
                        subject(to),
                        theme,
                    ))
                    .child(
                        div()
                            .text_size(sp(11.5))
                            .text_color(theme.text_tertiary)
                            .child(tr!("git_graph.compare_hint")),
                    );
                match self
                    .git_graph_compare_files(&scope, from, to, cx)
                    .as_deref()
                {
                    Some(Ok(files)) => Ok(Some(files.clone())),
                    Some(Err(error)) => Err(error.clone()),
                    None => Ok(None),
                }
            }
        };

        body = match files {
            Ok(Some(files)) => {
                body.child(self.render_git_graph_files(&scope, &spec, &files, theme, cx))
            }
            Ok(None) => body.child(
                div()
                    .text_size(sp(12.0))
                    .text_color(theme.text_tertiary)
                    .child(tr!("git_graph.loading")),
            ),
            Err(error) => body.child(
                div()
                    .text_size(sp(12.0))
                    .text_color(theme.danger)
                    .whitespace_normal()
                    .child(error),
            ),
        };
        let selection = self.git_graph_ui.selection.clone();
        body.child(
            canvas(
                |_, _, _| (),
                move |_, _, window, _| md::render::install_selection_input(window, &selection),
            )
            .absolute()
            .w(px(0.0))
            .h(px(0.0)),
        )
    }

    pub(super) fn render_git_graph_commit_header(
        &self,
        mut body: Stateful<Div>,
        commit: &waku_client::git::GitGraphCommit,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let authored = DateTime::<Utc>::from_timestamp(commit.authored_at, 0)
            .map(|time| {
                time.with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        let lane_color = self.visible_git_graph.as_ref().and_then(|(_, snapshot)| {
            let pos = snapshot
                .commits
                .iter()
                .position(|candidate| candidate.hash == commit.hash)?;
            let row = snapshot.rows.get(pos)?;
            row.lanes.get(row.node_lane as usize).map(|lane| lane.color)
        });
        let ref_chips = (!commit.refs.is_empty()).then(|| {
            let weak = cx.entity().downgrade();
            let grouped = super::git_graph::group_commit_refs(&commit.refs);
            let chips = grouped
                .into_iter()
                .enumerate()
                .map(|(position, display_ref)| {
                    let handle = self.menu_handle(format!("git-graph-detail-ref-{position}"), cx);
                    let weak = weak.clone();
                    let menu_ref = display_ref.clone();
                    let menu_hash = commit.hash.clone();
                    let chip =
                        super::git_graph::git_ref_chip(&display_ref, lane_color, None, theme);
                    context_menu(
                        chip,
                        SharedString::from(format!("git-graph-detail-ref-menu-{position}")),
                        &handle,
                        move |_| {
                            Waku::git_graph_display_ref_menu(weak.clone(), &menu_ref, &menu_hash)
                        },
                    )
                })
                .collect::<Vec<_>>();
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(5.0))
                .children(chips)
        });
        body = body
            .child(
                div()
                    .text_size(sp(12.5))
                    .line_height(sp(17.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .whitespace_normal()
                    .child(commit.subject.clone()),
            )
            .when_some(ref_chips, |element, chips| element.child(chips))
            .child(
                div()
                    .text_size(sp(11.5))
                    .text_color(theme.text_tertiary)
                    .child(format!("{} · {}", commit.author, authored)),
            )
            .child(self.render_git_graph_hash(&commit.hash, theme, cx));
        if !commit.parents.is_empty() {
            body = body.child(
                div()
                    .text_size(sp(11.5))
                    .text_color(theme.text_secondary)
                    .child(format!(
                        "{} {}",
                        tr!("git_graph.parents"),
                        super::git_graph::short_hashes(&commit.parents)
                    )),
            );
        }
        body
    }

    fn render_git_graph_files(
        &mut self,
        scope: &PanelScope,
        spec: &GitDiffSpec,
        files: &[GitGraphFile],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        if files.is_empty() {
            return div()
                .text_size(sp(12.0))
                .text_color(theme.text_tertiary)
                .child(tr!("git_graph.no_files"));
        }
        if matches!(spec, GitDiffSpec::Uncommitted) {
            return self.render_git_graph_uncommitted_files(scope, spec, files, theme, cx);
        }
        let mut list = div().flex().flex_col().gap(px(1.0)).min_w_0();
        for (position, file) in files.iter().enumerate() {
            let open = self.git_graph_ui.expanded.contains(&file.path);
            list =
                list.child(self.render_git_graph_file_row(position, file, open, None, theme, cx));
            if open {
                let diff = self.git_graph_file_diff(scope, spec, file, cx);
                list = list.child(self.render_git_graph_inline_diff(position, diff, theme));
            }
        }
        list
    }

    pub(super) fn render_git_graph_file_row(
        &self,
        position: usize,
        file: &GitGraphFile,
        open: bool,
        group: Option<StageGroup>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let uncommitted = group.is_some();
        let color = match file.status {
            waku_client::git::GitGraphFileStatus::Added => theme.success,
            waku_client::git::GitGraphFileStatus::Deleted => theme.danger,
            waku_client::git::GitGraphFileStatus::Modified
            | waku_client::git::GitGraphFileStatus::TypeChanged => theme.warning,
            _ => theme.text_secondary,
        };
        let label = match &file.old_path {
            Some(old) => format!("{old} → {}", file.path),
            None => file.path.clone(),
        };
        // Inside a group the other half of a partially staged file is the only
        // thing the group heading does not already say.
        let stage_badge = match group {
            Some(StageGroup::Staged) if file.unstaged => {
                Some((tr!("git_graph.unstaged_badge"), theme.warning))
            }
            Some(StageGroup::Changes) if file.staged => {
                Some((tr!("git_graph.staged_badge"), theme.success))
            }
            _ => None,
        };
        let row_actions =
            group.map(|group| self.git_graph_file_row_actions(position, file, group, theme, cx));
        let focus = self.transcript_control_focus(format!("git-graph-file-{position}"), cx);
        let click_path = file.path.clone();
        let key_path = file.path.clone();
        let row = div()
            .id(SharedString::from(format!("git-graph-file-{position}")))
            .track_focus(&focus)
            .tab_index(0)
            .tab_stop(true)
            .h(px(FILE_ROW_HEIGHT))
            .px(px(4.0))
            .rounded(px(4.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .cursor_default()
            .when(open, |element| element.bg(theme.overlay))
            .hover(|element| element.bg(theme.overlay))
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .tooltip(Tooltip::text(if self.git_commit_page_open() {
                label.clone()
            } else if open {
                tr!("git_graph.hide_diff")
            } else {
                tr!("git_graph.show_diff")
            }))
            .child(icon(
                if self.git_commit_page_open() {
                    "icons/file.svg"
                } else if open {
                    "icons/chevron-down.svg"
                } else {
                    "icons/chevron-right.svg"
                },
                11.0,
                theme.text_tertiary,
            ))
            .child(
                div()
                    .w(px(12.0))
                    .flex_none()
                    .text_size(sp(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .child(super::git_graph::status_letter(file.status)),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .text_size(sp(12.0))
                    .text_color(theme.text)
                    .truncate()
                    .child(label),
            )
            .when_some(stage_badge, |element, (badge, badge_color)| {
                element.child(
                    div()
                        .flex_none()
                        .px(px(4.0))
                        .rounded(px(3.0))
                        .bg(badge_color.opacity(0.14))
                        .text_size(sp(10.0))
                        .text_color(badge_color)
                        .child(badge),
                )
            })
            .when_some(row_actions, |element, actions| element.child(actions))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_git_graph_file(click_path.clone(), cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.toggle_git_graph_file(key_path.clone(), cx);
                    cx.stop_propagation();
                }
            }));

        let menu = self.menu_handle(format!("git-graph-file-menu-{position}"), cx);
        let weak = cx.entity().downgrade();
        let menu_file = file.clone();
        context_menu(
            div().w_full().child(row),
            SharedString::from(format!("git-graph-file-menu-{position}")),
            &menu,
            move |_| Waku::git_graph_file_menu(weak.clone(), &menu_file, uncommitted),
        )
        .into_any_element()
    }

    /// The uncommitted list split the way an index works: what the next commit
    /// will contain, then what it will not. A partially staged file is listed
    /// in both groups, and its diff opens under the first.
    fn render_git_graph_uncommitted_files(
        &mut self,
        scope: &PanelScope,
        spec: &GitDiffSpec,
        files: &[GitGraphFile],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let staged = files.iter().filter(|file| file.staged).collect::<Vec<_>>();
        let changes = files
            .iter()
            .filter(|file| !file.staged || file.unstaged)
            .collect::<Vec<_>>();
        let mut column = div().flex().flex_col().gap(px(6.0)).min_w_0();
        let mut diff_shown = HashSet::new();
        let mut position = 0;
        for (group, members) in [(StageGroup::Staged, staged), (StageGroup::Changes, changes)] {
            if members.is_empty() {
                continue;
            }
            column =
                column.child(self.render_git_graph_group_header(group, members.len(), theme, cx));
            let mut list = div().flex().flex_col().gap(px(1.0)).min_w_0();
            for file in members {
                let open = self.git_graph_ui.expanded.contains(&file.path);
                list = list.child(self.render_git_graph_file_row(
                    position,
                    file,
                    open,
                    Some(group),
                    theme,
                    cx,
                ));
                if open && diff_shown.insert(file.path.clone()) {
                    let diff = self.git_graph_file_diff(scope, spec, file, cx);
                    list = list.child(self.render_git_graph_inline_diff(position, diff, theme));
                }
                position += 1;
            }
            column = column.child(list);
        }
        column
    }

    fn render_git_graph_group_header(
        &self,
        group: StageGroup,
        count: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let (title, button) = match group {
            StageGroup::Staged => (
                tr!("git_graph.group.staged", count = count),
                self.git_graph_action_button(
                    "git-graph-unstage-all".to_owned(),
                    Some("icons/minus.svg"),
                    None,
                    tr!("git_graph.menu.unstage_all"),
                    theme,
                    cx,
                    |this, _, cx| this.run_git_graph_action(GitGraphAction::UnstageAll, cx),
                ),
            ),
            StageGroup::Changes => (
                tr!("git_graph.group.changes", count = count),
                self.git_graph_action_button(
                    "git-graph-stage-all".to_owned(),
                    Some("icons/plus.svg"),
                    None,
                    tr!("git_graph.menu.stage_all"),
                    theme,
                    cx,
                    |this, _, cx| this.run_git_graph_action(GitGraphAction::StageAll, cx),
                ),
            ),
        };
        div()
            .h(px(24.0))
            .px(px(4.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(sp(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_secondary)
                    .child(title),
            )
            .child(button)
    }

    fn git_graph_file_row_actions(
        &self,
        position: usize,
        file: &GitGraphFile,
        group: StageGroup,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let path = file.path.clone();
        let mut actions = div().flex_none().flex().items_center().gap(px(2.0));
        match group {
            StageGroup::Staged => {
                actions = actions.child(self.git_graph_action_button(
                    format!("git-graph-file-{position}-unstage"),
                    Some("icons/minus.svg"),
                    None,
                    tr!("git_graph.menu.unstage_file"),
                    theme,
                    cx,
                    move |this, _, cx| {
                        this.run_git_graph_action(
                            GitGraphAction::UnstageFile { path: path.clone() },
                            cx,
                        )
                    },
                ));
            }
            StageGroup::Changes => {
                let discard = file.clone();
                actions = actions
                    .child(self.git_graph_action_button(
                        format!("git-graph-file-{position}-discard"),
                        Some("icons/trash.svg"),
                        None,
                        tr!("git_graph.menu.discard_file"),
                        theme,
                        cx,
                        move |this, window, cx| {
                            this.open_git_graph_dialog(
                                GitGraphDialogKind::Confirm {
                                    title: tr!("git_graph.dialog.discard_file_title"),
                                    message: tr!(
                                        "git_graph.dialog.discard_file_message",
                                        name = discard.path.clone()
                                    ),
                                    confirm: tr!("git_graph.menu.discard_confirm"),
                                    action: GitGraphAction::DiscardFile {
                                        path: discard.path.clone(),
                                        old_path: discard.old_path.clone(),
                                        untracked: discard.status
                                            == waku_client::git::GitGraphFileStatus::Untracked,
                                    },
                                },
                                window,
                                cx,
                            )
                        },
                    ))
                    .child(self.git_graph_action_button(
                        format!("git-graph-file-{position}-stage"),
                        Some("icons/plus.svg"),
                        None,
                        tr!("git_graph.menu.stage_file"),
                        theme,
                        cx,
                        move |this, _, cx| {
                            this.run_git_graph_action(
                                GitGraphAction::StageFile { path: path.clone() },
                                cx,
                            )
                        },
                    ));
            }
        }
        actions
    }

    /// A focusable button for the Git Graph detail pane. Mouse and the
    /// enter/space keys run the same closure, and neither reaches the row
    /// that hosts the button.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn git_graph_action_button(
        &self,
        id: String,
        icon_path: Option<&'static str>,
        label: Option<String>,
        tooltip: String,
        theme: &Theme,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Waku, &mut Window, &mut Context<Waku>) + Clone + 'static,
    ) -> Stateful<Div> {
        let focus = self.transcript_control_focus(id.clone(), cx);
        let click = run.clone();
        let labelled = label.is_some();
        div()
            .id(SharedString::from(id))
            .track_focus(&focus)
            .tab_index(0)
            .tab_stop(true)
            .h(px(22.0))
            .min_w(px(22.0))
            .flex_none()
            .rounded(px(4.0))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.0))
            .cursor_default()
            .when(labelled, |element| {
                element
                    .px(px(8.0))
                    .border_1()
                    .border_color(theme.border)
                    .text_size(sp(12.0))
                    .text_color(theme.text)
            })
            .hover(|element| element.bg(theme.overlay))
            .active(|element| element.bg(theme.overlay_strong))
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .tooltip(Tooltip::text(tooltip))
            .when_some(icon_path, |element, path| {
                element.child(icon(path, 13.0, theme.text_secondary))
            })
            .when_some(label, |element, label| element.child(label))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                click(this, window, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    cx.stop_propagation();
                    run(this, window, cx);
                }
            }))
    }
    fn render_git_graph_inline_diff(
        &self,
        position: usize,
        diff: Option<Arc<Result<InlineDiff, String>>>,
        theme: &Theme,
    ) -> AnyElement {
        let frame = div()
            .w_full()
            .min_w_0()
            .mb(px(4.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border)
            .overflow_hidden()
            .flex()
            .flex_col();
        let Some(diff) = diff else {
            return frame
                .child(diff_caption(tr!("git_graph.loading"), theme))
                .into_any_element();
        };
        let diff = match diff.as_ref() {
            Ok(diff) => diff,
            Err(error) => {
                return frame
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(6.0))
                            .text_size(sp(12.0))
                            .text_color(theme.danger)
                            .whitespace_normal()
                            .child(error.clone()),
                    )
                    .into_any_element();
            }
        };
        if diff.lines.is_empty() {
            return frame
                .child(diff_caption(tr!("git_graph.no_textual_changes"), theme))
                .into_any_element();
        }
        let style = DiffRowStyle::review(self.state.code_font_size);
        let key = format!("git-graph-diff-{position}");
        let mut column = frame
            .font_family(md::render::MONO_FAMILY)
            .text_size(px(self.state.code_font_size));
        for (index, line) in diff.lines.iter().enumerate() {
            column = column.child(match &line.kind {
                crate::review_diff::LineKind::Context
                | crate::review_diff::LineKind::Addition
                | crate::review_diff::LineKind::Deletion => render_diff_code_row(
                    line,
                    index,
                    &key,
                    &self.git_graph_ui.selection,
                    None,
                    style,
                    theme,
                ),
                crate::review_diff::LineKind::Gap(gap) => {
                    diff_caption(tr!("diff.unmodified_lines", count = gap.count()), theme)
                        .into_any_element()
                }
                _ => diff_caption(line.content.clone(), theme).into_any_element(),
            });
        }
        if diff.truncated {
            column = column.child(diff_caption(tr!("git_graph.diff_truncated"), theme));
        }
        column.into_any_element()
    }

    // ── Actions ─────────────────────────────────────────────────────────

    pub(super) fn run_git_graph_action(&mut self, action: GitGraphAction, cx: &mut Context<Self>) {
        if self.git_graph_ui.pending {
            return;
        }
        let Some(scope) = self.selected_panel_scope() else {
            return;
        };
        self.git_graph_ui.pending = true;
        cx.notify();
        let success = action_success_message(&action);
        let workspace = waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let path = scope.workspace.clone();
                    async move {
                        match workspace.request(
                            waku_client::WorkspaceOperation::RunGitGraphAction {
                                cwd: path,
                                action,
                            },
                        ) {
                            Ok(waku_client::WorkspaceResult::Branches { snapshot }) => Ok(snapshot),
                            Ok(_) => Err("the daemon returned an invalid git response".to_owned()),
                            Err(error) => Err(error.to_string()),
                        }
                    }
                })
                .await;
            let _ = waku.update(cx, |waku, cx| {
                waku.git_graph_ui.pending = false;
                match result {
                    Ok(snapshot) => {
                        match snapshot {
                            Some(snapshot) => waku.apply_branch_change(&scope, snapshot, cx),
                            None => {
                                waku.git_graph_snapshots.invalidate(&scope);
                                waku.invalidate_workspace_queries(cx);
                            }
                        }
                        waku.show_success_toast(success);
                    }
                    Err(error) => {
                        // A failed merge or rebase can still leave the tree
                        // changed (conflicts), so redraw from Git either way.
                        waku.git_graph_snapshots.invalidate(&scope);
                        waku.invalidate_workspace_queries(cx);
                        waku.show_toast(tr!("git_graph.action_failed", error = error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_git_graph_text(&mut self, text: String, message: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_success_toast(message);
        cx.notify();
    }

    // ── Dialog ──────────────────────────────────────────────────────────

    pub(super) fn open_git_graph_dialog(
        &mut self,
        kind: GitGraphDialogKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.git_graph_ui.pending {
            return;
        }
        let cancel_focus = cx.focus_handle();
        let confirm_focus = cx.focus_handle();
        let (prefill, placeholder) = match &kind {
            GitGraphDialogKind::CreateBranch { .. } => {
                (String::new(), tr!("git_graph.dialog.branch_name"))
            }
            GitGraphDialogKind::CreateTag { .. } => {
                (String::new(), tr!("git_graph.dialog.tag_name"))
            }
            GitGraphDialogKind::RenameBranch { from } => {
                (from.clone(), tr!("git_graph.dialog.branch_name"))
            }
            _ => (String::new(), String::new()),
        };
        self.git_graph_ui.name_input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, cx);
            input.set_content(prefill, cx);
            input.select_all_text(cx);
        });
        self.git_graph_ui
            .message_input
            .update(cx, |input, cx| input.clear(cx));
        let focus = if kind.has_input() {
            self.git_graph_ui.name_input.read(cx).focus_handle(cx)
        } else {
            cancel_focus.clone()
        };
        self.git_graph_ui.dialog = Some(GitGraphDialog {
            toggle: matches!(kind, GitGraphDialogKind::CreateBranch { .. }),
            kind,
            cancel_focus,
            confirm_focus,
        });
        // The dialog joins the dispatch tree only after it has drawn.
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        });
        cx.notify();
    }

    fn dismiss_git_graph_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.git_graph_ui.dialog.take() {
            if matches!(dialog.kind, GitGraphDialogKind::DiscardReviewFile(_)) {
                self.transcript_control_focus("right-panel-diff-tree", cx)
                    .focus(window, cx);
            } else {
                window.focus(&self.git_graph_focus, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn confirm_git_graph_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.git_graph_ui.dialog.take() else {
            return;
        };
        let name = self
            .git_graph_ui
            .name_input
            .read(cx)
            .content()
            .trim()
            .to_owned();
        let action = match &dialog.kind {
            GitGraphDialogKind::DiscardReviewFile(discard) => {
                self.discard_review_file(discard, cx);
                cx.notify();
                return;
            }
            GitGraphDialogKind::Confirm { action, .. } => Some(action.clone()),
            GitGraphDialogKind::DeleteBranch { name } => Some(GitGraphAction::DeleteBranch {
                name: name.clone(),
                force: dialog.toggle,
            }),
            GitGraphDialogKind::CreateBranch { start, .. } => {
                (!name.is_empty()).then(|| GitGraphAction::CreateBranch {
                    name: name.clone(),
                    start: start.clone(),
                    checkout: dialog.toggle,
                })
            }
            GitGraphDialogKind::CreateTag { target, .. } => {
                let message = self.git_graph_ui.message_input.read(cx).content().trim();
                (!name.is_empty()).then(|| GitGraphAction::CreateTag {
                    name: name.clone(),
                    target: target.clone(),
                    message: (!message.is_empty()).then(|| message.to_owned()),
                })
            }
            GitGraphDialogKind::RenameBranch { from } => {
                (!name.is_empty() && &name != from).then(|| GitGraphAction::RenameBranch {
                    from: from.clone(),
                    to: name.clone(),
                })
            }
        };
        match action {
            Some(action) => self.run_git_graph_action(action, cx),
            // An empty name keeps the dialog up; an unchanged rename is done.
            None if name.is_empty() && dialog.kind.has_input() => {
                self.git_graph_ui.dialog = Some(dialog);
            }
            None => {}
        }
        cx.notify();
    }

    pub(super) fn render_git_graph_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.git_graph_ui.dialog.as_ref()?;
        let theme = Theme::current(cx);
        let danger = dialog.kind.danger();
        let (title, message, confirm_label, toggle_label): (
            String,
            Option<String>,
            String,
            Option<String>,
        ) = match &dialog.kind {
            GitGraphDialogKind::DiscardReviewFile(discard) => (
                tr!("diff.undo_changes"),
                Some(discard.message()),
                tr!("diff.undo_changes"),
                None,
            ),
            GitGraphDialogKind::Confirm {
                title,
                message,
                confirm,
                ..
            } => (title.clone(), Some(message.clone()), confirm.clone(), None),
            GitGraphDialogKind::DeleteBranch { name } => (
                tr!("git_graph.dialog.delete_branch_title"),
                Some(tr!("git_graph.dialog.delete_branch_message", name = name)),
                tr!("git_graph.menu.delete"),
                Some(tr!("git_graph.dialog.force_delete")),
            ),
            GitGraphDialogKind::CreateBranch { label, .. } => (
                tr!("git_graph.dialog.create_branch_title"),
                Some(tr!("git_graph.dialog.create_at", target = label)),
                tr!("git_graph.dialog.create"),
                Some(tr!("git_graph.dialog.checkout_after_create")),
            ),
            GitGraphDialogKind::CreateTag { label, .. } => (
                tr!("git_graph.dialog.create_tag_title"),
                Some(tr!("git_graph.dialog.create_at", target = label)),
                tr!("git_graph.dialog.create"),
                None,
            ),
            GitGraphDialogKind::RenameBranch { from } => (
                tr!("git_graph.dialog.rename_branch_title"),
                Some(tr!("git_graph.dialog.rename_branch_message", name = from)),
                tr!("common.rename"),
                None,
            ),
        };
        let show_name = dialog.kind.has_input();
        let show_message = matches!(dialog.kind, GitGraphDialogKind::CreateTag { .. });
        let toggle_on = dialog.toggle;
        let accent = if danger { theme.danger } else { theme.accent };

        let cancel = div()
            .id("git-graph-dialog-cancel")
            .track_focus(&dialog.cancel_focus)
            .tab_index(0)
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .h(px(32.0))
            .px(px(14.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .cursor_default()
            .text_size(sp(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text_secondary)
            .bg(theme.overlay)
            .hover(|element| element.bg(theme.overlay_strong))
            .child(tr_cow!("common.cancel"))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.dismiss_git_graph_dialog(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                this.dismiss_git_graph_dialog(window, cx);
            }));
        let confirm = div()
            .id("git-graph-dialog-confirm")
            .track_focus(&dialog.confirm_focus)
            .tab_index(0)
            .focus_visible(move |style| style.border_1().border_color(accent))
            .h(px(32.0))
            .px(px(14.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .cursor_default()
            .text_size(sp(13.0))
            .font_weight(FontWeight::MEDIUM)
            .when(danger, |element| {
                element
                    .text_color(theme.danger)
                    .bg(theme.danger_soft)
                    .hover(|element| element.bg(theme.danger.opacity(0.16)))
            })
            .when(!danger, |element| {
                element
                    .text_color(theme.on_inverse)
                    .bg(theme.inverse)
                    .hover(|element| element.opacity(0.9))
            })
            .child(confirm_label)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.confirm_git_graph_dialog(cx);
                    cx.stop_propagation();
                }
            }))
            .on_click(cx.listener(|this, _, _, cx| {
                this.confirm_git_graph_dialog(cx);
            }));

        let mut content = div()
            .px(px(16.0))
            .pb(px(14.0))
            .flex()
            .flex_col()
            .gap(px(10.0));
        if let Some(message) = message {
            content = content.child(
                div()
                    .text_size(sp(12.5))
                    .line_height(sp(17.0))
                    .text_color(theme.text_secondary)
                    .whitespace_normal()
                    .child(message),
            );
        }
        if show_name {
            content = content.child(TextField::new(
                "git-graph-dialog-name",
                self.git_graph_ui.name_input.clone(),
            ));
        }
        if show_message {
            content = content.child(TextField::new(
                "git-graph-dialog-message",
                self.git_graph_ui.message_input.clone(),
            ));
        }
        if let Some(toggle_label) = toggle_label {
            content = content.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .text_size(sp(12.5))
                    .text_color(theme.text)
                    .child(toggle_label)
                    .child(toggle_switch(
                        "git-graph-dialog-toggle",
                        toggle_on,
                        false,
                        theme,
                        cx,
                        |this: &mut Waku, _, cx| {
                            if let Some(dialog) = this.git_graph_ui.dialog.as_mut() {
                                dialog.toggle = !dialog.toggle;
                                cx.notify();
                            }
                        },
                    )),
            );
        }

        let card = div()
            .id("git-graph-dialog-card")
            .key_context(DIALOG_CONTEXT)
            .on_action(cx.listener(|this, _: &ConfirmGitGraphDialog, _, cx| {
                this.confirm_git_graph_dialog(cx);
            }))
            .on_action(cx.listener(|this, _: &DismissGitGraphDialog, window, cx| {
                this.dismiss_git_graph_dialog(window, cx);
            }))
            .tab_group()
            .tab_stop(false)
            .w_full()
            .max_w(px(420.0))
            .overflow_hidden()
            .rounded(px(18.0))
            .bg(theme.composer)
            .shadow_xl()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h(px(48.0))
                    .px(px(16.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .text_size(sp(14.0))
                    .text_color(theme.text)
                    .when(danger, |element| {
                        element.child(icon("icons/alert.svg", 15.0, theme.danger))
                    })
                    .when(!danger, |element| {
                        element.child(icon("icons/git-branch.svg", 15.0, theme.text_secondary))
                    })
                    .child(title),
            )
            .child(content)
            .child(div().mx(px(16.0)).h(px(1.0)).bg(theme.border))
            .child(
                div()
                    .p(px(12.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(cancel)
                    .child(confirm),
            );

        let scrim = if theme.is_dark {
            gpui::hsla(0.0, 0.0, 0.0, 0.34)
        } else {
            gpui::hsla(0.0, 0.0, 0.0, 0.16)
        };
        let layer = div()
            .id("git-graph-dialog-layer")
            .absolute()
            .inset_0()
            .occlude()
            .bg(scrim)
            .p(px(24.0))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.dismiss_git_graph_dialog(window, cx)),
            )
            .child(card);
        Some(gpui::deferred(layer).with_priority(4).into_any_element())
    }

    // ── Context menus ───────────────────────────────────────────────────

    pub(super) fn git_graph_file_menu(
        weak: WeakEntity<Waku>,
        file: &GitGraphFile,
        uncommitted: bool,
    ) -> Vec<MenuItem> {
        let mut items = Vec::new();
        let can_open = file.status != waku_client::git::GitGraphFileStatus::Deleted;
        {
            let weak = weak.clone();
            let path = file.path.clone();
            items.push(
                MenuItem::new(tr!("git_graph.menu.open_file"), move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.open_right_panel_file(path.clone(), cx);
                    });
                })
                .icon("icons/file.svg")
                .disabled(!can_open),
            );
        }
        if uncommitted {
            items.push(MenuItem::Separator);
            if file.unstaged {
                items.push(
                    action_item(
                        &weak,
                        tr!("git_graph.menu.stage_file"),
                        GitGraphAction::StageFile {
                            path: file.path.clone(),
                        },
                    )
                    .icon("icons/plus.svg"),
                );
            }
            if file.staged {
                items.push(
                    action_item(
                        &weak,
                        tr!("git_graph.menu.unstage_file"),
                        GitGraphAction::UnstageFile {
                            path: file.path.clone(),
                        },
                    )
                    .icon("icons/x.svg"),
                );
            }
            items.push(
                confirm_item(
                    &weak,
                    tr!("git_graph.menu.discard_file"),
                    tr!("git_graph.dialog.discard_file_title"),
                    tr!(
                        "git_graph.dialog.discard_file_message",
                        name = file.path.clone()
                    ),
                    tr!("git_graph.menu.discard_confirm"),
                    GitGraphAction::DiscardFile {
                        path: file.path.clone(),
                        old_path: file.old_path.clone(),
                        untracked: file.status == waku_client::git::GitGraphFileStatus::Untracked,
                    },
                )
                .icon("icons/trash.svg"),
            );
        }
        items
    }

    pub(super) fn git_graph_uncommitted_menu(weak: WeakEntity<Waku>) -> Vec<MenuItem> {
        let view = weak.clone();
        let commit = weak.clone();
        let stage_all = weak.clone();
        let unstage_all = weak.clone();
        let stash = weak.clone();
        let stash_pop = weak.clone();
        let discard = weak;
        vec![
            MenuItem::new(tr!("git_graph.menu.view_changes"), move |window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.focus_git_graph_row(0, cx);
                    window.focus(&this.git_graph_focus, cx);
                });
            })
            .icon("icons/file-diff.svg"),
            MenuItem::new(tr!("git_graph.menu.commit"), move |window, cx| {
                let _ = commit.update(cx, |this, cx| this.open_commit_dialog(window, cx));
            })
            .icon("icons/git-commit-horizontal.svg"),
            MenuItem::new(tr!("git_graph.menu.stage_all"), move |_, cx| {
                let _ = stage_all.update(cx, |this, cx| {
                    this.run_git_graph_action(GitGraphAction::StageAll, cx)
                });
            })
            .icon("icons/plus.svg"),
            MenuItem::new(tr!("git_graph.menu.unstage_all"), move |_, cx| {
                let _ = unstage_all.update(cx, |this, cx| {
                    this.run_git_graph_action(GitGraphAction::UnstageAll, cx)
                });
            })
            .icon("icons/x.svg"),
            MenuItem::Separator,
            MenuItem::new(tr!("git_graph.menu.stash"), move |_, cx| {
                let _ = stash.update(cx, |this, cx| {
                    this.run_git_graph_action(GitGraphAction::Stash, cx)
                });
            })
            .icon("icons/archive.svg"),
            MenuItem::new(tr!("git_graph.menu.stash_pop"), move |_, cx| {
                let _ = stash_pop.update(cx, |this, cx| {
                    this.run_git_graph_action(GitGraphAction::StashPop, cx)
                });
            })
            .icon("icons/rotate-cw.svg"),
            MenuItem::new(tr!("git_graph.menu.discard"), move |window, cx| {
                let _ = discard.update(cx, |this, cx| {
                    this.open_git_graph_dialog(
                        GitGraphDialogKind::Confirm {
                            title: tr!("git_graph.dialog.discard_title"),
                            message: tr!("git_graph.dialog.discard_message"),
                            confirm: tr!("git_graph.menu.discard_confirm"),
                            action: GitGraphAction::DiscardUncommitted,
                        },
                        window,
                        cx,
                    )
                });
            })
            .icon("icons/trash.svg"),
        ]
    }

    pub(super) fn git_graph_commit_menu(
        weak: WeakEntity<Waku>,
        target: CommitMenuTarget,
    ) -> Vec<MenuItem> {
        let short = super::git_graph::short_hash(&target.hash).to_owned();
        let mut items = Vec::new();
        {
            let weak = weak.clone();
            let index = target.index;
            items.push(
                MenuItem::new(tr!("git_graph.menu.view_changes"), move |window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.clear_git_graph_compare();
                        this.open_git_graph_row(index, cx);
                        window.focus(&this.git_graph_focus, cx);
                    });
                })
                .icon("icons/file-diff.svg"),
            );
        }
        if target.compare_with.is_some() {
            let weak = weak.clone();
            let hash = target.hash.clone();
            items.push(
                MenuItem::new(tr!("git_graph.menu.compare_with_selected"), move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.toggle_git_graph_compare(hash.clone(), cx)
                    });
                })
                .icon("icons/split.svg"),
            );
        }
        items.push(MenuItem::Separator);
        {
            let weak = weak.clone();
            let hash = target.hash.clone();
            items.push(
                MenuItem::new(tr!("git_graph.copy_hash"), move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.copy_git_graph_text(hash.clone(), tr!("git_graph.copied"), cx)
                    });
                })
                .icon("icons/copy.svg"),
            );
        }
        {
            let weak = weak.clone();
            let subject = target.subject.clone();
            items.push(MenuItem::new(
                tr!("git_graph.menu.copy_subject"),
                move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.copy_git_graph_text(
                            subject.clone(),
                            tr!("git_graph.copied_subject"),
                            cx,
                        )
                    });
                },
            ));
        }
        items.push(MenuItem::Separator);
        {
            let weak = weak.clone();
            let hash = target.hash.clone();
            let label = short.clone();
            items.push(
                MenuItem::new(tr!("git_graph.menu.create_branch"), move |window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.open_git_graph_dialog(
                            GitGraphDialogKind::CreateBranch {
                                start: hash.clone(),
                                label: label.clone(),
                            },
                            window,
                            cx,
                        )
                    });
                })
                .icon("icons/git-branch.svg"),
            );
        }
        {
            let weak = weak.clone();
            let hash = target.hash.clone();
            let label = short.clone();
            items.push(MenuItem::new(
                tr!("git_graph.menu.create_tag"),
                move |window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.open_git_graph_dialog(
                            GitGraphDialogKind::CreateTag {
                                target: hash.clone(),
                                label: label.clone(),
                            },
                            window,
                            cx,
                        )
                    });
                },
            ));
        }
        items.push(action_item(
            &weak,
            tr!("git_graph.menu.checkout_commit"),
            GitGraphAction::CheckoutCommit {
                hash: target.hash.clone(),
            },
        ));
        items.push(MenuItem::Separator);
        items.push(action_item(
            &weak,
            tr!("git_graph.menu.cherry_pick"),
            GitGraphAction::CherryPick {
                hash: target.hash.clone(),
            },
        ));
        items.push(action_item(
            &weak,
            tr!("git_graph.menu.revert"),
            GitGraphAction::Revert {
                hash: target.hash.clone(),
            },
        ));
        items.push(action_item(
            &weak,
            tr!("git_graph.menu.merge_into_current"),
            GitGraphAction::Merge {
                rev: target.hash.clone(),
            },
        ));
        items.push(confirm_item(
            &weak,
            tr!("git_graph.menu.rebase_onto"),
            tr!("git_graph.dialog.rebase_title"),
            tr!("git_graph.dialog.rebase_message", target = short.clone()),
            tr!("git_graph.menu.rebase_confirm"),
            GitGraphAction::Rebase {
                onto: target.hash.clone(),
            },
        ));
        {
            let weak = weak.clone();
            let hash = target.hash.clone();
            let short = short.clone();
            items.push(MenuItem::Submenu {
                label: tr!("git_graph.menu.reset").into(),
                value: None,
                items: Rc::new(move |_| {
                    vec![
                        action_item(
                            &weak,
                            tr!("git_graph.menu.reset_soft"),
                            GitGraphAction::Reset {
                                hash: hash.clone(),
                                mode: GitResetMode::Soft,
                            },
                        ),
                        action_item(
                            &weak,
                            tr!("git_graph.menu.reset_mixed"),
                            GitGraphAction::Reset {
                                hash: hash.clone(),
                                mode: GitResetMode::Mixed,
                            },
                        ),
                        confirm_item(
                            &weak,
                            tr!("git_graph.menu.reset_hard"),
                            tr!("git_graph.dialog.reset_hard_title"),
                            tr!(
                                "git_graph.dialog.reset_hard_message",
                                target = short.clone()
                            ),
                            tr!("git_graph.menu.reset_confirm"),
                            GitGraphAction::Reset {
                                hash: hash.clone(),
                                mode: GitResetMode::Hard,
                            },
                        ),
                    ]
                }),
            });
        }
        items
    }

    /// The menu for one ref capsule: branch, remote branch, tag, or detached
    /// `HEAD`.
    pub(super) fn git_graph_ref_menu(
        weak: WeakEntity<Waku>,
        git_ref: &GitGraphRef,
        hash: &str,
    ) -> Vec<MenuItem> {
        let name = git_ref.name.clone();
        let mut items = Vec::new();
        match git_ref.kind {
            GitGraphRefKind::Branch => {
                if !git_ref.current {
                    items.push(
                        action_item(
                            &weak,
                            tr!("git_graph.menu.checkout_branch"),
                            GitGraphAction::CheckoutBranch { name: name.clone() },
                        )
                        .icon("icons/git-branch.svg"),
                    );
                    items.push(action_item(
                        &weak,
                        tr!(
                            "git_graph.menu.merge_branch_into_current",
                            name = name.clone()
                        ),
                        GitGraphAction::Merge { rev: name.clone() },
                    ));
                    items.push(confirm_item(
                        &weak,
                        tr!("git_graph.menu.rebase_onto_branch", name = name.clone()),
                        tr!("git_graph.dialog.rebase_title"),
                        tr!("git_graph.dialog.rebase_message", target = name.clone()),
                        tr!("git_graph.menu.rebase_confirm"),
                        GitGraphAction::Rebase { onto: name.clone() },
                    ));
                    items.push(MenuItem::Separator);
                }
                items.push(
                    action_item(
                        &weak,
                        tr!("git_graph.menu.push_branch"),
                        GitGraphAction::PushBranch { name: name.clone() },
                    )
                    .icon("icons/cloud-upload.svg"),
                );
                {
                    let weak = weak.clone();
                    let from = name.clone();
                    items.push(
                        MenuItem::new(tr!("git_graph.menu.rename_branch"), move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.open_git_graph_dialog(
                                    GitGraphDialogKind::RenameBranch { from: from.clone() },
                                    window,
                                    cx,
                                )
                            });
                        })
                        .icon("icons/pencil.svg"),
                    );
                }
                if !git_ref.current {
                    let weak = weak.clone();
                    let branch = name.clone();
                    items.push(
                        MenuItem::new(tr!("git_graph.menu.delete_branch"), move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.open_git_graph_dialog(
                                    GitGraphDialogKind::DeleteBranch {
                                        name: branch.clone(),
                                    },
                                    window,
                                    cx,
                                )
                            });
                        })
                        .icon("icons/trash.svg"),
                    );
                }
            }
            GitGraphRefKind::Remote => {
                items.push(
                    action_item(
                        &weak,
                        tr!("git_graph.menu.checkout_remote"),
                        GitGraphAction::CheckoutRemoteBranch { name: name.clone() },
                    )
                    .icon("icons/git-branch.svg"),
                );
                items.push(action_item(
                    &weak,
                    tr!(
                        "git_graph.menu.merge_branch_into_current",
                        name = name.clone()
                    ),
                    GitGraphAction::Merge { rev: name.clone() },
                ));
                items.push(MenuItem::Separator);
                items.push(
                    confirm_item(
                        &weak,
                        tr!("git_graph.menu.delete_remote_branch"),
                        tr!("git_graph.dialog.delete_remote_title"),
                        tr!(
                            "git_graph.dialog.delete_remote_message",
                            name = name.clone()
                        ),
                        tr!("git_graph.menu.delete"),
                        GitGraphAction::DeleteRemoteBranch { name: name.clone() },
                    )
                    .icon("icons/trash.svg"),
                );
            }
            GitGraphRefKind::Tag => {
                items.push(
                    action_item(
                        &weak,
                        tr!("git_graph.menu.push_tag"),
                        GitGraphAction::PushTag { name: name.clone() },
                    )
                    .icon("icons/cloud-upload.svg"),
                );
                items.push(action_item(
                    &weak,
                    tr!(
                        "git_graph.menu.merge_branch_into_current",
                        name = name.clone()
                    ),
                    GitGraphAction::Merge { rev: name.clone() },
                ));
                items.push(
                    confirm_item(
                        &weak,
                        tr!("git_graph.menu.delete_tag"),
                        tr!("git_graph.dialog.delete_tag_title"),
                        tr!("git_graph.dialog.delete_tag_message", name = name.clone()),
                        tr!("git_graph.menu.delete"),
                        GitGraphAction::DeleteTag { name: name.clone() },
                    )
                    .icon("icons/trash.svg"),
                );
            }
            GitGraphRefKind::Head => {
                let weak = weak.clone();
                let start = hash.to_owned();
                let label = super::git_graph::short_hash(hash).to_owned();
                items.push(
                    MenuItem::new(tr!("git_graph.menu.create_branch"), move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.open_git_graph_dialog(
                                GitGraphDialogKind::CreateBranch {
                                    start: start.clone(),
                                    label: label.clone(),
                                },
                                window,
                                cx,
                            )
                        });
                    })
                    .icon("icons/git-branch.svg"),
                );
            }
        }
        items.push(MenuItem::Separator);
        let copy = name.clone();
        items.push(
            MenuItem::new(tr!("git_graph.menu.copy_name"), move |_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.copy_git_graph_text(copy.clone(), tr!("git_graph.copied_name"), cx)
                });
            })
            .icon("icons/copy.svg"),
        );
        items
    }

    pub(super) fn git_graph_display_ref_menu(
        weak: WeakEntity<Waku>,
        display_ref: &super::git_graph::DisplayGitRef,
        hash: &str,
    ) -> Vec<MenuItem> {
        let mut items = Self::git_graph_ref_menu(weak.clone(), &display_ref.primary, hash);
        if !display_ref.synced_remotes.is_empty() {
            items.push(MenuItem::Separator);
            for remote in &display_ref.synced_remotes {
                let weak = weak.clone();
                let remote = remote.clone();
                let hash = hash.to_owned();
                items.push(MenuItem::Submenu {
                    label: remote.name.clone().into(),
                    value: None,
                    items: Rc::new(move |_| Self::git_graph_ref_menu(weak.clone(), &remote, &hash)),
                });
            }
        }
        items
    }
}

/// A menu entry that runs an action straight away.
fn action_item(weak: &WeakEntity<Waku>, label: String, action: GitGraphAction) -> MenuItem {
    let weak = weak.clone();
    MenuItem::new(label, move |_, cx| {
        let _ = weak.update(cx, |this, cx| this.run_git_graph_action(action.clone(), cx));
    })
}

/// A menu entry that asks first, for actions that rewrite history or delete.
fn confirm_item(
    weak: &WeakEntity<Waku>,
    label: String,
    title: String,
    message: String,
    confirm: String,
    action: GitGraphAction,
) -> MenuItem {
    let weak = weak.clone();
    MenuItem::new(label, move |window, cx| {
        let _ = weak.update(cx, |this, cx| {
            this.open_git_graph_dialog(
                GitGraphDialogKind::Confirm {
                    title: title.clone(),
                    message: message.clone(),
                    confirm: confirm.clone(),
                    action: action.clone(),
                },
                window,
                cx,
            )
        });
    })
}

fn action_success_message(action: &GitGraphAction) -> String {
    match action {
        GitGraphAction::CheckoutCommit { .. }
        | GitGraphAction::CheckoutBranch { .. }
        | GitGraphAction::CheckoutRemoteBranch { .. } => tr!("git_graph.done.checked_out"),
        GitGraphAction::CreateBranch { name, .. } => {
            tr!("git_graph.done.branch_created", name = name.clone())
        }
        GitGraphAction::RenameBranch { to, .. } => {
            tr!("git_graph.done.branch_renamed", name = to.clone())
        }
        GitGraphAction::DeleteBranch { name, .. } | GitGraphAction::DeleteRemoteBranch { name } => {
            tr!("git_graph.done.branch_deleted", name = name.clone())
        }
        GitGraphAction::PushBranch { name } | GitGraphAction::PushTag { name } => {
            tr!("git_graph.done.pushed", name = name.clone())
        }
        GitGraphAction::CreateTag { name, .. } => {
            tr!("git_graph.done.tag_created", name = name.clone())
        }
        GitGraphAction::DeleteTag { name } => {
            tr!("git_graph.done.tag_deleted", name = name.clone())
        }
        GitGraphAction::Merge { .. } => tr!("git_graph.done.merged"),
        GitGraphAction::Rebase { .. } => tr!("git_graph.done.rebased"),
        GitGraphAction::CherryPick { .. } => tr!("git_graph.done.cherry_picked"),
        GitGraphAction::Revert { .. } => tr!("git_graph.done.reverted"),
        GitGraphAction::Reset { .. } => tr!("git_graph.done.reset"),
        GitGraphAction::Fetch => tr!("git_graph.done.fetched"),
        GitGraphAction::Pull => tr!("git_graph.done.pulled"),
        GitGraphAction::Stash => tr!("git_graph.done.stashed"),
        GitGraphAction::StashPop => tr!("git_graph.done.stash_popped"),
        GitGraphAction::StageAll => tr!("git_graph.done.staged_all"),
        GitGraphAction::UnstageAll => tr!("git_graph.done.unstaged_all"),
        GitGraphAction::StageFile { path } => {
            tr!("git_graph.done.file_staged", name = path.clone())
        }
        GitGraphAction::UnstageFile { path } => {
            tr!("git_graph.done.file_unstaged", name = path.clone())
        }
        GitGraphAction::DiscardFile { path, .. } => {
            tr!("git_graph.done.file_discarded", name = path.clone())
        }
        GitGraphAction::DiscardUncommitted => tr!("git_graph.done.discarded"),
    }
}

fn compare_side(label: String, subject: String, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .min_w_0()
        .text_size(sp(11.5))
        .child(
            div()
                .flex_none()
                .text_color(theme.text_tertiary)
                .child(label),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_color(theme.text_secondary)
                .child(subject),
        )
}

fn diff_caption(label: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .w_full()
        .min_w_0()
        .min_h(px(20.0))
        .flex_none()
        .px(px(10.0))
        .py(px(2.0))
        .flex()
        .items_center()
        .font_family(md::render::MONO_FAMILY)
        .text_size(px(12.0))
        .bg(theme.overlay)
        .text_color(theme.text_tertiary)
        .whitespace_normal()
        .child(label.into())
}
