use super::*;

enum BranchOperation {
    Checkout(String),
    Create(String),
}

impl Waku {
    pub(super) fn sync_branch_picker_rows(&self, rows: &[crate::git_branch::BranchEntry]) {
        let mut cached = self.branch_picker_row_cache.borrow_mut();
        if cached.as_slice() == rows {
            return;
        }
        *cached = rows.to_vec();
        self.branch_picker_list_state
            .reset_with_uniform_height(rows.len(), px(BRANCH_PICKER_ROW_HEIGHT));
    }

    /// Read the selected workspace's cached Git branches, starting one
    /// background fetch on a miss. The previous selected-path snapshot remains
    /// drawable while an invalidation is being refreshed.
    pub(super) fn branch_snapshot_for_workspace(
        &mut self,
        workspace_path: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> Option<BranchSnapshot> {
        let scope = PanelScope {
            host: self.selected_host_key(),
            workspace: workspace_path.to_path_buf(),
        };
        let fallback = self
            .visible_branch_snapshot
            .as_ref()
            .filter(|(cached, _)| cached == &scope)
            .map(|(_, snapshot)| snapshot.clone());

        match self.branch_snapshots.read(&scope) {
            Query::Ready(result) => match result.as_ref() {
                Ok(Some(snapshot)) => {
                    let snapshot = snapshot.clone();
                    self.cache_sidebar_branch_label(
                        &scope.host,
                        &scope.workspace,
                        snapshot.display_branch(),
                    );
                    self.visible_branch_snapshot = Some((scope, snapshot.clone()));
                    Some(snapshot)
                }
                Ok(None) => {
                    self.cache_sidebar_branch_label(&scope.host, &scope.workspace, None);
                    if self
                        .visible_branch_snapshot
                        .as_ref()
                        .is_some_and(|(cached, _)| cached == &scope)
                    {
                        self.visible_branch_snapshot = None;
                    }
                    None
                }
                Err(_) => fallback,
            },
            Query::Pending => fallback,
            Query::Missing(token) => {
                let fetch_scope = scope.clone();
                let workspace =
                    waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
                cx.spawn(async move |waku, cx| {
                    let result = cx
                        .background_executor()
                        .spawn({
                            let fetch_path = fetch_scope.workspace.clone();
                            async move {
                                match workspace.request(
                                    waku_client::WorkspaceOperation::InspectBranches {
                                        cwd: fetch_path,
                                    },
                                ) {
                                    Ok(waku_client::WorkspaceResult::Branches { snapshot }) => {
                                        Ok(snapshot)
                                    }
                                    Ok(_) => {
                                        Err("the daemon returned an invalid branch response"
                                            .to_owned())
                                    }
                                    Err(error) => Err(error.to_string()),
                                }
                            }
                        })
                        .await;
                    let _ = waku.update(cx, |waku, cx| {
                        if !waku.branch_snapshots.fulfill(token, result.clone()) {
                            return;
                        }
                        match &result {
                            Ok(Some(snapshot)) => waku.cache_sidebar_branch_label(
                                &fetch_scope.host,
                                &fetch_scope.workspace,
                                snapshot.display_branch(),
                            ),
                            Ok(None) => waku.cache_sidebar_branch_label(
                                &fetch_scope.host,
                                &fetch_scope.workspace,
                                None,
                            ),
                            Err(_) => {}
                        }
                        let selected = waku.selected_panel_scope().as_ref() == Some(&fetch_scope);
                        if selected {
                            match result {
                                Ok(Some(snapshot)) => {
                                    let mut persisted_branch_changed = false;
                                    if let Some(current) = snapshot.current.as_deref()
                                        && let Some(session) = waku.selected_session_mut()
                                        && let SessionWorkspace::Worktree { branch, .. } =
                                            &mut session.workspace
                                        && branch != current
                                    {
                                        *branch = current.to_owned();
                                        persisted_branch_changed = true;
                                    }
                                    waku.visible_branch_snapshot = Some((fetch_scope, snapshot));
                                    if persisted_branch_changed {
                                        waku.save();
                                    }
                                }
                                Ok(None) => waku.visible_branch_snapshot = None,
                                Err(_) => {}
                            }
                            cx.notify();
                        }
                    });
                })
                .detach();
                fallback
            }
        }
    }

    pub(super) fn refresh_selected_branch_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.selected_panel_scope() else {
            self.visible_branch_snapshot = None;
            return;
        };
        self.branch_snapshots.invalidate(&scope);
        self.git_graph_snapshots.invalidate(&scope);
        cx.notify();
    }

    pub(super) fn checkout_has_busy_session(
        &self,
        host: &waku_client::hosts::HostKey,
        checkout_path: &std::path::Path,
    ) -> bool {
        let projects = &self.state.projects;
        checkout_has_busy_session(
            &self.state.sessions,
            |session_id| self.hosts.ownership.session(session_id) == *host,
            |session| {
                let project = projects
                    .iter()
                    .find(|project| project.id == session.project_id)?;
                Some(session.workspace.path().unwrap_or(&project.path))
            },
            |session_id| self.submission_preparations.contains(&session_id),
            |session_id| {
                self.response_fork_preparations.contains_key(&session_id)
                    || self.goal_runtime_starts.contains(&session_id)
            },
            checkout_path,
        )
    }

    /// Select an existing branch. A planned worktree remembers it as the base
    /// ref without touching the ordinary checkout; concrete workspaces run a
    /// real `git switch` on the background executor.
    ///
    /// `true` asks the caller to dismiss the picker after this entity update
    /// ends. Closing sooner runs the toggle observer, which re-enters `Waku`
    /// and double-leases the entity.
    pub(super) fn choose_workspace_branch(
        &mut self,
        branch: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.branch_operation_pending {
            return false;
        }
        let terminal_primary = self.is_terminal_primary_active();
        let Some(session) = self.selected_session() else {
            return false;
        };
        if !terminal_primary && matches!(session.workspace, SessionWorkspace::NewWorktree { .. }) {
            if session.is_busy() {
                return false;
            }
            let changed = self.selected_session_mut().is_some_and(|session| {
                let SessionWorkspace::NewWorktree { base_branch } = &mut session.workspace else {
                    return false;
                };
                if base_branch.as_deref() == Some(branch.as_str()) {
                    return false;
                }
                *base_branch = Some(branch);
                true
            });
            if changed {
                self.save();
                cx.notify();
            }
            return true;
        }

        let Some(scope) = self.selected_panel_scope() else {
            return false;
        };
        if self.checkout_has_busy_session(&scope.host, &scope.workspace) {
            return false;
        }
        if self
            .visible_branch_snapshot
            .as_ref()
            .filter(|(snapshot_scope, _)| snapshot_scope == &scope)
            .and_then(|(_, snapshot)| snapshot.current.as_deref())
            == Some(branch.as_str())
        {
            return true;
        }
        self.start_branch_operation(scope, BranchOperation::Checkout(branch), cx);
        true
    }

    pub(super) fn begin_branch_creation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let terminal_primary = self.is_terminal_primary_active();
        if self.branch_operation_pending
            || self.selected_session().is_none_or(|session| {
                !terminal_primary
                    && matches!(session.workspace, SessionWorkspace::NewWorktree { .. })
            })
        {
            return;
        }
        let Some(scope) = self.selected_panel_scope() else {
            return;
        };
        if self.checkout_has_busy_session(&scope.host, &scope.workspace) {
            return;
        }
        self.branch_picker_mode = BranchPickerMode::Create;
        self.branch_picker_highlight = None;
        self.branch_create_input
            .update(cx, |input, cx| input.clear(cx));
        let focus = self.branch_create_input.read(cx).focus_handle(cx);
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        });
        cx.notify();
    }

    /// Escape from the create form: back to browsing with the filter
    /// refocused — the reverse of [`begin_branch_creation`], with the same
    /// double-frame focus dance because the search field only exists once
    /// the browse body has rendered.
    ///
    /// [`begin_branch_creation`]: Self::begin_branch_creation
    pub(super) fn cancel_branch_creation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.branch_picker_mode = BranchPickerMode::Browse;
        self.branch_picker_highlight = None;
        let focus = self.branch_search.read(cx).focus_handle(cx);
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        });
        cx.notify();
    }

    pub(super) fn confirm_branch_creation(&mut self, cx: &mut Context<Self>) -> bool {
        if self.branch_picker_mode != BranchPickerMode::Create || self.branch_operation_pending {
            return false;
        }
        let branch = self
            .branch_create_input
            .read(cx)
            .content()
            .trim()
            .to_owned();
        if branch.is_empty() {
            return false;
        }
        let Some(scope) = self.selected_panel_scope() else {
            return false;
        };
        self.start_branch_operation(scope, BranchOperation::Create(branch), cx);
        true
    }

    pub(super) fn move_branch_picker_highlight(
        &mut self,
        key: &str,
        actions: &[BranchPickerAction],
        cx: &mut Context<Self>,
    ) {
        if self.branch_picker_mode != BranchPickerMode::Browse || actions.is_empty() {
            return;
        }
        let current = self
            .branch_picker_highlight
            .filter(|index| *index < actions.len());
        let next = match (key, current) {
            ("up", Some(0)) => actions.len() - 1,
            ("up", Some(index)) => index - 1,
            ("up", None) => actions.len() - 1,
            (_, Some(index)) => (index + 1) % actions.len(),
            (_, None) => 0,
        };
        self.branch_picker_highlight = Some(next);
        if let Some(BranchPickerAction::Checkout(branch)) = actions.get(next)
            && let Some(row) = self
                .branch_picker_row_cache
                .borrow()
                .iter()
                .position(|entry| entry.name == *branch)
        {
            self.branch_picker_list_state.scroll_to_reveal_item(row);
        }
        cx.notify();
    }

    /// Apply the keyboard-selected action, returning whether the caller should
    /// dismiss the picker after releasing its `Waku` update lease.
    pub(super) fn confirm_branch_picker_action(
        &mut self,
        actions: &[BranchPickerAction],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.branch_picker_mode == BranchPickerMode::Create {
            return self.confirm_branch_creation(cx);
        }
        let Some(action) = actions.get(self.branch_picker_highlight.unwrap_or(0)) else {
            return false;
        };
        match action {
            BranchPickerAction::Checkout(branch) => {
                self.choose_workspace_branch(branch.clone(), cx)
            }
            BranchPickerAction::Create => {
                self.begin_branch_creation(window, cx);
                false
            }
        }
    }

    /// Adopt the branch snapshot a checkout (or any other `HEAD`-moving Git
    /// operation) answered with, and refresh everything that reads the
    /// working tree.
    pub(super) fn apply_branch_change(
        &mut self,
        scope: &PanelScope,
        snapshot: BranchSnapshot,
        cx: &mut Context<Self>,
    ) {
        let current = snapshot.current.clone();
        self.cache_sidebar_branch_label(&scope.host, &scope.workspace, snapshot.display_branch());
        self.visible_branch_snapshot = Some((scope.clone(), snapshot));
        self.branch_snapshots.invalidate(scope);
        self.git_graph_snapshots.invalidate(scope);
        if self.selected_panel_scope().as_ref() == Some(scope) {
            if let Some(current) = current
                && let Some(session) = self.selected_session_mut()
                && let SessionWorkspace::Worktree { branch, .. } = &mut session.workspace
            {
                *branch = current;
            }
            self.invalidate_workspace_queries(cx);
            self.reload_clean_right_panel_file_editors(cx);
            self.save();
        }
    }

    fn start_branch_operation(
        &mut self,
        scope: PanelScope,
        operation: BranchOperation,
        cx: &mut Context<Self>,
    ) {
        if self.branch_operation_pending {
            return;
        }
        self.branch_operation_pending = true;
        cx.notify();
        let workspace = waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let path = scope.workspace.clone();
                    async move {
                        let (branch, create) = match operation {
                            BranchOperation::Checkout(branch) => (branch, false),
                            BranchOperation::Create(branch) => (branch, true),
                        };
                        match workspace.request(
                            waku_client::WorkspaceOperation::CheckoutBranch {
                                cwd: path,
                                branch,
                                create,
                            },
                        )? {
                            waku_client::WorkspaceResult::BranchChanged { snapshot } => {
                                Ok(snapshot)
                            }
                            _ => anyhow::bail!("the daemon returned an invalid branch response"),
                        }
                    }
                })
                .await;
            let _ = waku.update(cx, |waku, cx| {
                waku.branch_operation_pending = false;
                match result {
                    Ok(snapshot) => waku.apply_branch_change(&scope, snapshot, cx),
                    Err(error) => {
                        waku.show_toast(tr!("errors.change_branch", error = error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Whether any active or starting session operates directly on `checkout_path`
/// on the target host. Unmaterialized `NewWorktree` drafts have no directory on
/// disk yet unless `git worktree add` is currently in flight for them.
fn checkout_has_busy_session<'a>(
    sessions: &'a [AgentSession],
    matches_host: impl Fn(Uuid) -> bool,
    workspace_path: impl Fn(&'a AgentSession) -> Option<&'a std::path::Path>,
    in_submission_prep: impl Fn(Uuid) -> bool,
    in_other_prep: impl Fn(Uuid) -> bool,
    checkout_path: &std::path::Path,
) -> bool {
    sessions.iter().any(|session| {
        let submitting = in_submission_prep(session.id);
        let active = session.is_busy() || submitting || in_other_prep(session.id);
        if !active {
            return false;
        }
        if matches!(session.workspace, SessionWorkspace::NewWorktree { .. }) && !submitting {
            return false;
        }
        matches_host(session.id)
            && workspace_path(session)
                .is_some_and(|path| super::sessions::project_paths_match(path, checkout_path))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn test_session(
        project_id: Uuid,
        workspace: SessionWorkspace,
        status: SessionStatus,
    ) -> AgentSession {
        let mut session = AgentSession::new(project_id, ProviderKind::Codex);
        session.workspace = workspace;
        session.status = status;
        session
    }

    #[test]
    fn checkout_busy_blocks_when_another_session_on_same_checkout_is_busy() {
        let project_id = Uuid::new_v4();
        let main_checkout = PathBuf::from(r"C:\work\waku");
        let idle_selected = test_session(project_id, SessionWorkspace::Local, SessionStatus::Idle);
        let busy_background =
            test_session(project_id, SessionWorkspace::Local, SessionStatus::Working);
        let sessions = [idle_selected, busy_background];

        assert!(checkout_has_busy_session(
            &sessions,
            |_| true,
            |_| Some(main_checkout.as_path()),
            |_| false,
            |_| false,
            Path::new(r"c:\work\waku"),
        ));
    }

    #[test]
    fn checkout_busy_ignores_busy_sessions_in_separate_worktree_checkouts() {
        let project_id = Uuid::new_v4();
        let main_checkout = PathBuf::from("/work/waku");
        let worktree_checkout = PathBuf::from("/work/waku-wt-1");
        let worktree_busy = test_session(
            project_id,
            SessionWorkspace::Worktree {
                path: worktree_checkout.clone(),
                branch: "feat/x".to_owned(),
            },
            SessionStatus::Working,
        );
        let sessions = [worktree_busy];

        assert!(!checkout_has_busy_session(
            &sessions,
            |_| true,
            |session| Some(session.workspace.path().unwrap_or(&main_checkout)),
            |_| false,
            |_| false,
            &main_checkout,
        ));
        assert!(checkout_has_busy_session(
            &sessions,
            |_| true,
            |session| Some(session.workspace.path().unwrap_or(&main_checkout)),
            |_| false,
            |_| false,
            &worktree_checkout,
        ));
    }

    #[test]
    fn checkout_busy_ignores_unmaterialized_new_worktree_unless_submitting() {
        let project_id = Uuid::new_v4();
        let main_checkout = PathBuf::from("/work/waku");
        let draft = test_session(
            project_id,
            SessionWorkspace::NewWorktree { base_branch: None },
            SessionStatus::Working,
        );
        let draft_id = draft.id;
        let sessions = [draft];

        assert!(!checkout_has_busy_session(
            &sessions,
            |_| true,
            |_| Some(main_checkout.as_path()),
            |_| false,
            |_| false,
            &main_checkout,
        ));
        assert!(checkout_has_busy_session(
            &sessions,
            |_| true,
            |_| Some(main_checkout.as_path()),
            |id| id == draft_id,
            |_| false,
            &main_checkout,
        ));
    }
}
