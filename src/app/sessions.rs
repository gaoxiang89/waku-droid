use super::*;

fn retain_runtime_after_cancel(provider: ProviderKind) -> bool {
    // Codex's app-server owns the Computer Use process tree, and Amp offers no
    // interrupt on its stream — stopping it means ending the process. Both
    // resume their native thread on the next prompt.
    !matches!(provider, ProviderKind::Codex | ProviderKind::Amp)
}

fn new_task_runtime_mode(current: Option<&AgentSession>, remembered: RuntimeMode) -> RuntimeMode {
    current
        .map(|session| session.runtime_mode)
        .unwrap_or(remembered)
}

impl Waku {
    pub(crate) fn open_task_from_notification(&mut self, session_id: Uuid, cx: &mut Context<Self>) {
        self.open_chat_session(session_id, cx);
    }

    /// User-initiated navigation to a specific chat task: reveal the chat
    /// column (without overwriting a saved Terminal-first preference) and
    /// activate the session.
    pub(super) fn open_chat_session(&mut self, session_id: Uuid, cx: &mut Context<Self>) {
        self.settings_page = None;
        self.show_chat_surface(false, cx);
        self.select_session(session_id, cx);
    }

    pub(super) fn select_project(&mut self, project_id: Uuid, cx: &mut Context<Self>) {
        if self.project_deletions.contains(&project_id)
            || self.state.deleted_project_ids.contains(&project_id)
        {
            return;
        }
        self.state.closed_project_ids.remove(&project_id);
        self.state.selected_project = Some(project_id);
        self.create_session_for(project_id, self.state.last_provider, cx);
    }

    pub(super) fn select_session(&mut self, session_id: Uuid, cx: &mut Context<Self>) {
        self.request_session_activation(session_id, SessionActivationTransition::Visit, cx);
    }

    /// Remove only this desktop's workspace entry. Keep the daemon catalog,
    /// transcripts and drafts so adding the same folder restores its history.
    pub(super) fn archive_project(
        &mut self,
        project_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.hide_project(project_id, window, cx) {
            self.show_success_toast(tr!("project.archived"));
        }
    }

    fn hide_project(
        &mut self,
        project_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self
            .state
            .projects
            .iter()
            .any(|project| project.id == project_id && !project.is_projectless())
        {
            return false;
        }
        let session_ids = self
            .state
            .sessions
            .iter()
            .filter(|session| session.project_id == project_id)
            .map(|session| session.id)
            .collect::<Vec<_>>();
        if self
            .state
            .sessions
            .iter()
            .any(|session| session.project_id == project_id && session.is_busy())
            || session_ids.iter().any(|id| {
                self.submission_preparations.contains(id)
                    || self.response_fork_preparations.contains_key(id)
                    || self.goal_runtime_starts.contains(id)
            })
        {
            self.show_toast(tr!("project.remove_busy"));
            cx.notify();
            return false;
        }
        let selected = self.state.selected_project == Some(project_id);
        if selected {
            self.capture_and_save_current_composer_draft(cx);
            self.store_selected_right_panel_state();
            self.store_selected_bottom_panel_state();
            self.state.selected_session = None;
            self.state.selected_project = None;
            self.clear_right_panel_state(cx);
            self.clear_bottom_panel_state();
            self.restore_selected_composer_draft(cx);
            self.reset_visible_state();
            self.reset_transcript_rows(self.transcript_row_count());
            self.refresh_composer_sources(cx);
        }
        self.state.closed_project_ids.insert(project_id);
        if self
            .pending_session_activation
            .is_some_and(|pending| session_ids.contains(&pending.session_id))
        {
            self.pending_session_activation = None;
        }
        for id in session_ids {
            self.session_navigation.remove(id);
            self.task_switcher.remove(id);
        }
        if selected {
            let next = self
                .state
                .sessions
                .iter()
                .filter(|session| {
                    self.state.project_is_open(session.project_id) && !session.archived
                })
                .max_by_key(|session| session.updated_at)
                .map(|session| session.id);
            if let Some(id) = next {
                self.select_session(id, cx);
            }
        }
        self.save();
        let focus = if self.is_terminal_primary_active() {
            self.bottom_panel_pending_terminal_focus = true;
            None
        } else if self.state.selected_project.is_some() {
            Some(self.composer_focus(cx))
        } else {
            Some(self.onboarding_add_project_focus.clone())
        };
        if let Some(focus) = focus {
            window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        }
        cx.notify();
        true
    }

    pub(super) fn delete_project(
        &mut self,
        project_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_deletions.contains(&project_id) {
            return;
        }
        let was_archived = !self.state.project_is_open(project_id);
        let previous_selection = self.state.selected_session;
        let session_ids = self
            .state
            .sessions
            .iter()
            .filter(|session| session.project_id == project_id)
            .map(|session| session.id)
            .collect::<Vec<_>>();
        let project_path = self
            .state
            .projects
            .iter()
            .find(|project| project.id == project_id)
            .map(|project| project.path.clone());
        if !self.hide_project(project_id, window, cx) {
            return;
        }
        self.project_deletions.insert(project_id);
        let owner = self.hosts.for_project(project_id);
        let host = owner.key.clone();
        let generation = owner.generation;
        let daemon = owner.daemon.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match daemon.client().request(
                        Uuid::nil(),
                        Uuid::nil(),
                        waku_client::Command::RemoveProject { project_id },
                    )? {
                        waku_client::ResponsePayload::Ack => {
                            let _ = daemon.client().notify(
                                Uuid::nil(),
                                Uuid::nil(),
                                waku_client::Command::SweepBlobs,
                            );
                            Ok(())
                        }
                        _ => anyhow::bail!(
                            "the daemon returned an invalid workspace deletion response"
                        ),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.project_deletions.remove(&project_id);
                if !this
                    .hosts
                    .get(&host)
                    .is_some_and(|owner| owner.generation == generation)
                {
                    return;
                }
                match result {
                    Ok(()) => {
                        this.state.deleted_project_ids.insert(project_id);
                        for id in session_ids {
                            this.submission_preparations.remove(&id);
                            this.goal_runtime_starts.remove(&id);
                            this.pending_goal_operations.remove(&id);
                            this.goal_observed_at.remove(&id);
                            this.reset_session_runtime(id);
                            this.remove_right_panel_session_state(id);
                            this.remove_bottom_panel_session_state(id, false);
                            this.background_work.remove(&id);
                            this.swarm_panel.remove_session(id);
                            this.composer_drafts
                                .remove(crate::persistence::ComposerDraftKey::Session(id));
                            this.state.sessions.retain(|session| session.id != id);
                            this.session_navigation.remove(id);
                            this.task_switcher.remove(id);
                        }
                        this.composer_drafts
                            .remove(crate::persistence::ComposerDraftKey::NewSession(project_id));
                        if let Some(project_path) = project_path {
                            let scope = PanelScope {
                                host: host.clone(),
                                workspace: project_path,
                            };
                            this.remove_workspace_terminal_layouts(&scope);
                            this.right_panel_workspace_states.remove(&scope);
                            this.bottom_panel_workspace_states.remove(&scope);
                        }
                        this.state
                            .projects
                            .retain(|project| project.id != project_id);
                        this.schedule_composer_draft_save(cx);
                        this.save();
                        this.show_success_toast(tr!("project.deleted"));
                    }
                    Err(error) => {
                        if !was_archived {
                            this.state.closed_project_ids.remove(&project_id);
                            if let Some(id) = previous_selection {
                                this.select_session(id, cx);
                            }
                        }
                        this.save();
                        this.show_toast(tr!("project.delete_failed", error = error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn request_session_activation(
        &mut self,
        session_id: Uuid,
        transition: SessionActivationTransition,
        cx: &mut Context<Self>,
    ) {
        if !self.state.sessions.iter().any(|session| {
            session.id == session_id && self.state.project_is_open(session.project_id)
        }) {
            return;
        }
        if let Some(split) = self.chat_split.as_ref()
            && split.session_id == session_id
        {
            self.pending_session_activation = None;
            let side = split.focused_side.other();
            self.focus_chat_pane(side, cx);
            return;
        }
        self.expand_sidebar_path_to_session(session_id);
        self.reveal_sidebar_session(session_id);
        let needs_hydration = self
            .state
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .is_some_and(|session| !session.detail_loaded);
        if needs_hydration {
            self.pending_session_activation = Some(PendingSessionActivation {
                session_id,
                transition,
            });
            // Keep the current transcript visible until the daemon returns the
            // target session, but acknowledge the click immediately in the
            // sidebar instead of making the UI appear unresponsive.
            cx.notify();
            self.ensure_session_loaded(session_id, cx);
            return;
        }
        self.pending_session_activation = None;
        self.finish_session_activation(session_id, transition, cx);
    }

    fn finish_session_activation(
        &mut self,
        session_id: Uuid,
        transition: SessionActivationTransition,
        cx: &mut Context<Self>,
    ) {
        match transition {
            SessionActivationTransition::Visit => self
                .session_navigation
                .visit(self.state.selected_session, session_id),
            SessionActivationTransition::Back { from } => {
                if self.state.selected_session != Some(from)
                    || self.session_navigation.back_target() != Some(session_id)
                {
                    return;
                }
                let _ = self.session_navigation.go_back(from);
            }
            SessionActivationTransition::Forward { from } => {
                if self.state.selected_session != Some(from)
                    || self.session_navigation.forward_target() != Some(session_id)
                {
                    return;
                }
                let _ = self.session_navigation.go_forward(from);
            }
        }
        self.activate_session(session_id, cx);
    }

    /// Loads a session's transcript if startup only fetched its list columns.
    ///
    /// The SQLite query and daemon round trip both stay off the UI thread. The
    /// current selection stays rendered until the requested session is whole.
    pub(super) fn ensure_session_loaded(&mut self, session_id: Uuid, cx: &mut Context<Self>) {
        let needs_hydration = self
            .state
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .is_some_and(|session| !session.detail_loaded);
        if !needs_hydration || !self.session_hydrations.insert(session_id) {
            return;
        }
        let owner = self.hosts.for_session(session_id);
        let host_key = owner.key.clone();
        let host_generation = owner.generation;
        let daemon = owner.daemon.clone();
        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match waku_client::persistence::hydrate_session(&daemon, session_id)? {
                        Some(session) => Ok(session),
                        None => {
                            anyhow::bail!("the task no longer exists")
                        }
                    }
                })
                .await;
            let _ = waku.update(cx, |waku, cx| {
                if !waku
                    .hosts
                    .get(&host_key)
                    .is_some_and(|host| host.generation == host_generation)
                {
                    return;
                }
                waku.session_hydrations.remove(&session_id);
                match result {
                    Ok(session) => {
                        let replaced = if let Some(existing) = waku
                            .state
                            .sessions
                            .iter_mut()
                            .find(|existing| existing.id == session_id)
                        {
                            *existing = session;
                            true
                        } else {
                            false
                        };
                        let pending_split = replaced
                            .then(|| {
                                (waku.pending_split_open.as_ref().map(|(id, _)| *id)
                                    == Some(session_id))
                                .then(|| waku.pending_split_open.take())
                                .flatten()
                            })
                            .flatten();
                        if let Some((_, view)) = pending_split {
                            waku.open_session_in_split(session_id, view, cx);
                        } else {
                            let pending = waku
                                .pending_session_activation
                                .filter(|pending| pending.session_id == session_id);
                            if pending.is_some() {
                                waku.pending_session_activation = None;
                            }
                            if replaced && let Some(pending) = pending {
                                waku.finish_session_activation(session_id, pending.transition, cx);
                            } else if waku.state.selected_session == Some(session_id) {
                                waku.reset_visible_state();
                                waku.reset_transcript_rows(waku.transcript_row_count());
                                waku.refresh_composer_sources(cx);
                                waku.refresh_selected_antigravity_swarm_if_relevant(cx);
                                if waku
                                    .state
                                    .sessions
                                    .iter()
                                    .any(|s| s.id == session_id && (s.status.is_busy() || s.has_started()))
                                {
                                    waku.start_runtime_attachment(session_id, cx);
                                }
                            } else if waku
                                .chat_split
                                .as_ref()
                                .is_some_and(|split| split.session_id == session_id)
                            {
                                let _ = waku.with_chat_view(
                                    chat_split::ChatPaneRole::Unfocused,
                                    |waku| {
                                        waku.reset_visible_state();
                                        let count = waku.transcript_row_count();
                                        waku.reset_transcript_rows(count);
                                    },
                                );
                                waku.refresh_composer_sources(cx);
                                if waku
                                    .state
                                    .sessions
                                    .iter()
                                    .any(|s| s.id == session_id && (s.status.is_busy() || s.has_started()))
                                {
                                    waku.start_runtime_attachment(session_id, cx);
                                }
                            }
                        }
                    }
                    Err(error) => {
                        if waku
                            .pending_split_open
                            .as_ref()
                            .is_some_and(|(id, _)| *id == session_id)
                        {
                            waku.pending_split_open = None;
                        }
                        if waku
                            .pending_session_activation
                            .is_some_and(|pending| pending.session_id == session_id)
                        {
                            waku.pending_session_activation = None;
                        }
                        waku.show_toast(tr!("errors.open_session", error = error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn activate_session(&mut self, session_id: Uuid, cx: &mut Context<Self>) {
        self.activate_session_with(session_id, chat_split::ChatActivation::Replace, cx);
    }

    pub(super) fn activate_session_with(
        &mut self,
        session_id: Uuid,
        activation: chat_split::ChatActivation,
        cx: &mut Context<Self>,
    ) {
        let preserve = matches!(activation, chat_split::ChatActivation::Preserve);
        let previous_selected = self.state.selected_session;
        let previous_project = self.state.selected_project;
        let session_changed = self.state.selected_session != Some(session_id);
        // Panels belong to the workspace, so moving between sessions that
        // open into the same directory keeps Files, Terminal, and GitGraph
        // exactly where they are; only a real workspace change swaps the
        // stashed panel state in and out.
        let panel_scope_changed = session_changed
            && self
                .state
                .selected_session
                .and_then(|id| self.panel_scope_for_session(id))
                .zip(self.panel_scope_for_session(session_id))
                .is_none_or(|(old, new)| old != new);
        if session_changed {
            self.capture_and_save_current_composer_draft(cx);
            if panel_scope_changed {
                self.store_selected_right_panel_state();
                self.store_selected_bottom_panel_state();
            }
        }
        match activation {
            chat_split::ChatActivation::Replace => {}
            chat_split::ChatActivation::Preserve => {
                if let Some(mut split) = self.chat_split.take() {
                    self.exchange_chat_view_fields(&mut split.view);
                    if let Some(prev) = previous_selected {
                        split.session_id = prev;
                        split.project_id = previous_project;
                        split.focused_side = split.focused_side.other();
                        self.chat_split = Some(split);
                    }
                }
            }
            chat_split::ChatActivation::FreshPane(mut view) => {
                self.exchange_chat_view_fields(&mut view);
                if let Some(prev) = previous_selected {
                    self.chat_split = Some(chat_split::ChatSplit {
                        session_id: prev,
                        project_id: previous_project,
                        focused_side: chat_split::ChatPaneSide::Right,
                        view,
                    });
                }
            }
        }
        self.state.selected_session = Some(session_id);
        self.task_switcher.record_access(session_id);
        if let Some((
            project_id,
            provider,
            account_id,
            runtime_mode,
            model,
            reasoning_effort,
            service_tier,
            context_window,
        )) = self.selected_session().map(|session| {
            let host = self.hosts.ownership.session(session.id);
            (
                session.project_id,
                session.provider,
                self.validated_account_id_for_host(
                    &host,
                    session.provider,
                    session.account_id.as_deref(),
                ),
                session.runtime_mode,
                session.model.clone(),
                session.reasoning_effort.clone(),
                session.service_tier.clone(),
                session.context_window.clone(),
            )
        }) {
            self.state.selected_project = Some(project_id);
            self.state.last_provider = provider;
            self.state.last_account_id = account_id;
            self.state.last_runtime_mode = runtime_mode;
            self.state.last_model = model;
            self.state.last_reasoning_effort = reasoning_effort;
            self.state.last_service_tier = service_tier;
            self.state.last_context_window = context_window;
        }
        if self
            .selected_session()
            .is_some_and(|session| !session.has_started())
        {
            self.session_navigation.remember_new_task(session_id);
        }
        if session_changed {
            if !preserve {
                self.restore_selected_composer_draft(cx);
            }
            if panel_scope_changed {
                self.restore_right_panel_state(session_id, cx);
                self.restore_bottom_panel_state(session_id);
            } else {
                if self.bottom_panel_maximized {
                    self.bottom_panel_maximized = false;
                    self.bottom_panel_slide = None;
                }
                // Same workspace: the live panels are already the right ones,
                // but a terminal opened earlier may still bind to another
                // directory the session has since moved off of.
                self.ensure_right_panel_terminals(cx);
            }
        } else {
            self.ensure_right_panel_terminals(cx);
        }
        self.restore_persistent_terminals(cx);
        // Same-workspace session switches share the shell already on screen.
        // Pulling focus back to it would yank the keyboard out of the sidebar.
        // A real workspace change swaps the terminal, so the new one takes focus.
        if panel_scope_changed && self.is_terminal_primary_active() {
            self.bottom_panel_pending_terminal_focus = true;
        }
        if !preserve {
            self.reset_visible_state();
        }
        if session_changed {
            // Each materialized worktree has its own cache entry. A task that
            // finished while another session was selected could otherwise
            // retain the clean snapshot captured before its agent made edits.
            self.refresh_selected_branch_snapshot(cx);
            if !self.is_terminal_primary_active() {
                self.on_session_activated_for_swarm(session_id, cx);
            }
        } else if !self.is_terminal_primary_active() {
            self.sync_antigravity_swarm_polling(cx);
        }
        if !self.is_terminal_primary_active() {
            self.refresh_composer_sources(cx);
        }
        if !preserve {
            self.reset_transcript_rows(self.transcript_row_count());
        }
        self.save();
        if self
            .selected_session()
            .is_some_and(AgentSession::has_started)
        {
            self.start_runtime_attachment(session_id, cx);
        }
        cx.notify();
    }

    /// Drops cached answers about the workspace on disk.
    ///
    /// These queries cache to keep `git` and directory walks out of frames, but
    /// nothing tells us when the working tree changes underneath. Rather than
    /// expire on a timer, they are dropped at the moments the answer plausibly
    /// moved — coming back to the window, or a turn finishing.
    pub(super) fn invalidate_workspace_queries(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.selected_panel_scope() else {
            return;
        };
        self.branch_snapshots.invalidate(&scope);
        self.git_graph_snapshots.invalidate(&scope);
        self.sidebar_branch_scan_fingerprint.set(None);
        self.sidebar_branch_scan_generation
            .set(self.sidebar_branch_scan_generation.get().wrapping_add(1));
        self.refresh_workspace_surfaces(cx);
        self.invalidate_composer_sources(cx);
        self.refresh_selected_antigravity_swarm_if_relevant(cx);
    }

    pub(super) fn ensure_draft_session_for(
        &mut self,
        project_id: Uuid,
        provider: ProviderKind,
    ) -> Uuid {
        if let Some(draft_id) = self
            .state
            .sessions
            .iter()
            .find(|session| session.project_id == project_id && !session.has_started())
            .map(|session| session.id)
        {
            return draft_id;
        }
        // A task opened from the current task carries its working access mode.
        // `last_runtime_mode` covers launch and the few creation paths without
        // a selected source task.
        let runtime_mode =
            new_task_runtime_mode(self.selected_session(), self.state.last_runtime_mode);
        // The remembered provider is global, but each host's switch is not.
        // A provider turned off on this project’s daemon must not be what the
        // new draft starts on.
        let host = self.hosts.ownership.project(project_id);
        let provider = self.provider_enabled_for_new_session(&host, provider);
        let remembered_account = (provider == self.state.last_provider)
            .then(|| {
                self.validated_account_id_for_host(
                    &host,
                    provider,
                    self.state.last_account_id.as_deref(),
                )
            })
            .flatten();
        let mut session = self.state.new_session(project_id, provider);
        session.account_id = remembered_account;
        session.runtime_mode = runtime_mode;
        let id = session.id;
        self.hosts
            .ownership
            .sessions
            .insert(session.id, self.hosts.ownership.project(project_id));
        self.state.push_session(session);
        id
    }

    pub(super) fn create_session_for(
        &mut self,
        project_id: Uuid,
        provider: ProviderKind,
        cx: &mut Context<Self>,
    ) {
        let id = self.ensure_draft_session_for(project_id, provider);
        self.select_session(id, cx);
    }

    pub(super) fn select_workspace(&mut self, workspace: SessionWorkspace, cx: &mut Context<Self>) {
        let Some(session) = self.selected_session_mut() else {
            return;
        };
        if session.has_started() || session.is_busy() || session.workspace == workspace {
            return;
        }
        session.workspace = workspace;
        self.save();
        cx.notify();
    }

    pub(super) fn remove_session(&mut self, session_id: Uuid, cx: &mut Context<Self>) {
        if self.response_fork_preparations.contains_key(&session_id) {
            self.show_toast(tr!("session.response_fork_in_progress"));
            cx.notify();
            return;
        }
        let Some(index) = self
            .state
            .sessions
            .iter()
            .position(|session| session.id == session_id)
        else {
            return;
        };
        let project_id = self.state.sessions[index].project_id;
        let composer_draft_key =
            crate::persistence::ComposerDraftKey::for_session(&self.state.sessions[index]);
        let projectless = self
            .state
            .projects
            .iter()
            .find(|project| project.id == project_id)
            .is_some_and(Project::is_projectless);
        let project_path = self
            .workspace_path_for_session(&self.state.sessions[index])
            .map(std::path::Path::to_path_buf);
        if self.state.selected_session == Some(session_id)
            && let Some(focused_side) = self.chat_split.as_ref().map(|split| split.focused_side)
        {
            self.close_chat_pane(focused_side, cx);
        } else if self
            .chat_split
            .as_ref()
            .is_some_and(|split| split.session_id == session_id)
        {
            self.chat_split = None;
        }
        let was_selected = self.state.selected_session == Some(session_id);
        self.submission_preparations.remove(&session_id);
        self.goal_runtime_starts.remove(&session_id);
        self.pending_goal_operations.remove(&session_id);
        self.goal_observed_at.remove(&session_id);
        self.reset_session_runtime(session_id);
        // The panel cleanup reads the session's background-work keys, so it
        // runs before that registry is dropped.
        self.remove_right_panel_session_state(session_id);
        self.remove_bottom_panel_session_state(session_id, false);
        self.background_work.remove(&session_id);
        self.swarm_panel.remove_session(session_id);
        self.remove_composer_draft(composer_draft_key, cx);
        self.state.sessions.remove(index);
        if let Err(error) = self
            .hosts
            .for_session(session_id)
            .store
            .remove_session(session_id)
        {
            self.show_toast(tr!("errors.save_local_state", error = error));
        }
        if self
            .pending_session_activation
            .is_some_and(|pending| pending.session_id == session_id)
        {
            self.pending_session_activation = None;
        }
        self.session_navigation.remove(session_id);
        self.task_switcher.remove(session_id);
        let project_still_used = self
            .state
            .sessions
            .iter()
            .any(|session| session.project_id == project_id);
        if projectless && !project_still_used {
            self.remove_composer_draft(
                crate::persistence::ComposerDraftKey::NewSession(project_id),
                cx,
            );
            self.state
                .projects
                .retain(|project| project.id != project_id);
            if self.state.selected_project == Some(project_id) {
                self.state.selected_project = None;
            }
        }
        if let Some(project_path) = project_path {
            let workspace = waku_client::WorkspaceClient::for_daemon(
                self.daemon_for_session(session_id).clone(),
            );
            cx.background_executor()
                .spawn(async move {
                    let _ = workspace.request(waku_client::WorkspaceOperation::DeleteSessionRefs {
                        cwd: project_path,
                        session_id,
                    });
                })
                .detach();
        }
        self.invalidate_checkpoint_refs();

        if was_selected {
            self.state.selected_session = None;
            let next_session = self
                .state
                .sessions
                .iter()
                .filter(|session| session.project_id == project_id)
                .max_by_key(|session| session.updated_at)
                .map(|session| session.id);
            if let Some(session_id) = next_session {
                self.select_session(session_id, cx);
            } else if projectless {
                self.create_projectless_session_on_host(
                    self.hosts.ownership.session(session_id),
                    cx,
                );
            } else {
                self.create_session_for(project_id, self.state.last_provider, cx);
            }
        } else {
            self.save();
            cx.notify();
        }

        // Only now is the row gone, so the sweep can see which blobs are
        // genuinely unreferenced. It reads the database and walks the blob
        // directory, so it stays off the UI thread.
        let sweep = self.hosts.for_session(session_id).store.blob_sweep();
        cx.background_executor()
            .spawn(async move { sweep() })
            .detach();
    }

    pub(super) fn new_session_action(
        &mut self,
        _: &NewSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_page = None;
        // The new task is a composer. Show it without rewriting the
        // terminal-first preference.
        self.show_chat_surface(true, cx);
        let current_project = self
            .selected_project()
            .map(|project| (project.id, project.is_projectless()));
        match current_project {
            Some((_, true)) => self.create_projectless_session(cx),
            Some((project_id, false)) => {
                if let Some(session_id) = self
                    .session_navigation
                    .remembered_new_task(&self.state.sessions, project_id)
                {
                    self.select_session(session_id, cx);
                } else {
                    self.create_session_for(project_id, self.state.last_provider, cx);
                }
            }
            None => self.create_projectless_session(cx),
        }
        let focus_handle = self.composer_focus(cx);
        window.focus(&focus_handle, cx);
    }

    pub(super) fn new_project_action(
        &mut self,
        _: &NewProject,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_project(cx);
    }

    pub(super) fn open_settings_action(
        &mut self,
        _: &OpenSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_page = Some(SettingsPage::General);
        self.settings_scroll.set_offset(gpui::Point::default());
        // Sparkle owns this value and its consent prompt can flip it outside
        // the settings UI, so re-mirror it each time settings opens.
        self.automatic_updates_enabled = cx
            .try_global::<crate::updater::UpdaterState>()
            .and_then(|updater| updater.0.as_ref())
            .is_some_and(|updater| updater.automatically_checks_for_updates());
        // Warm the Usage page's transcript scan while the user is still on
        // General, so clicking Usage lands on data instead of a spinner.
        // Defer the transcript scan while the terminal owns the center
        // column. Opening Usage, or showing chat, starts it.
        if !self.is_terminal_primary_active() {
            self.ensure_usage_history(false, cx);
        }
        window.focus(&self.settings_focus, cx);
        cx.notify();
    }

    pub(super) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        if self.is_bottom_panel_maximized() {
            self.set_bottom_panel_maximized(false, cx);
            self.set_sidebar_visible(true, cx);
        } else {
            self.set_sidebar_visible(!self.sidebar_visible, cx);
        }
    }

    pub(super) fn toggle_sidebar_action(
        &mut self,
        _: &ToggleSidebar,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sidebar(cx);
    }

    pub(super) fn toggle_right_panel_action(
        &mut self,
        _: &ToggleRightPanel,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_bottom_panel_maximized() {
            self.set_bottom_panel_maximized(false, cx);
            self.set_right_panel_visible(true, cx);
        } else {
            self.set_right_panel_visible(!self.right_panel_visible, cx);
        }
    }

    pub(super) fn toggle_bottom_panel_action(
        &mut self,
        _: &ToggleBottomPanel,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_bottom_panel_or_center(cx);
    }

    pub(super) fn toggle_files_surface_action(
        &mut self,
        _: &ToggleFilesSurface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_right_panel_surface(RightPanelSurface::Files, cx);
        if !self.files_panel_visible {
            self.focus_primary_workspace(window, cx);
        }
    }

    pub(super) fn toggle_git_graph_surface_action(
        &mut self,
        _: &ToggleGitGraphSurface,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_right_panel_surface(RightPanelSurface::GitGraph, cx);
    }

    pub(super) fn toggle_fps_counter_action(
        &mut self,
        _: &ToggleFpsCounter,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.fps_counter_visible = !self.fps_counter_visible;
        cx.notify();
    }

    pub(super) fn set_sidebar_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.sidebar_visible == visible {
            return;
        }
        self.sidebar_visible = visible;
        self.sidebar_slide = self.begin_panel_slide(self.sidebar_rendered_width, cx);
        self.persist_panel_layout();
        cx.notify();
    }

    /// A toggle's slide, starting from the width the panel currently occupies
    /// so an interrupted one reverses from where its edge actually is.
    /// Reduce-motion gets `None`: the panel simply appears at its new width,
    /// and no frames are scheduled for it.
    fn begin_panel_slide(&self, from: f32, cx: &App) -> Option<motion::WidthTween> {
        (!cx.reduce_motion()).then(|| motion::WidthTween::new(from))
    }

    pub(super) fn set_right_panel_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible {
            self.request_active_terminal_focus();
        } else {
            self.right_panel_pending_terminal_focus = None;
        }
        if self.right_panel_visible == visible {
            return;
        }
        self.right_panel_visible = visible;
        self.right_panel_slide = self.begin_panel_slide(self.right_panel_rendered_width, cx);
        self.persist_panel_layout();
        self.sync_antigravity_swarm_polling(cx);
        if visible && self.active_right_panel_surface() == Some(&RightPanelSurface::Swarm) {
            self.refresh_selected_antigravity_swarm(cx);
        }
        cx.notify();
    }

    pub(super) fn set_bottom_panel_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible {
            self.ensure_bottom_panel_terminal(cx);
            self.bottom_panel_pending_terminal_focus = true;
        } else {
            self.bottom_panel_pending_terminal_focus = false;
        }
        if self.bottom_panel_visible == visible {
            return;
        }
        self.bottom_panel_visible = visible;
        self.bottom_panel_slide = if self.bottom_panel_maximized {
            None
        } else {
            self.begin_panel_slide(self.bottom_panel_rendered_height, cx)
        };
        self.persist_panel_layout();
        cx.notify();
    }

    pub(super) fn persist_panel_layout(&mut self) {
        self.state.sidebar_visible = self.sidebar_visible;
        self.state.right_panel_visible = self.right_panel_visible;
        self.state.bottom_panel_visible = self.bottom_panel_visible;
        self.state.sidebar_width = self.sidebar_width;
        self.state.right_panel_width = self.right_panel_width;
        self.state.files_panel_visible = self.files_panel_visible;
        self.state.files_panel_width = self.files_panel_width;
        self.state.bottom_panel_height = self.bottom_panel_height;
        self.state.chat_split_ratio = self.chat_split_ratio;
        self.save();
    }

    /// Mirror the live window frame into persisted state; disk waits for the
    /// app-quit save (any other `save` carries the frame along for free).
    /// macOS reports a zoomed window as `Windowed` with screen-filling bounds,
    /// so while maximized (and while fullscreen) the last floating frame is
    /// kept as the restore size — and the display it was captured on — and
    /// only the flag advances.
    pub(super) fn capture_window_state(&mut self, window: &Window, cx: &App) {
        // Bounds also change when the OS relocates the window — a monitor
        // unplugged, a display asleep. Those moves are not the user's; like
        // Zed, only capture while the window is the active one.
        if !window.is_window_active() {
            return;
        }
        let previous = self.state.window_state;
        let display = window.display(cx).and_then(|display| display.uuid().ok());
        self.state.window_state = Some(match window.window_bounds() {
            WindowBounds::Fullscreen(restore) => {
                previous.unwrap_or_else(|| persisted_window_state(restore, false, display))
            }
            WindowBounds::Maximized(restore) => persisted_window_state(restore, true, display),
            WindowBounds::Windowed(bounds) if window.is_maximized() => PersistedWindowState {
                maximized: true,
                ..previous.unwrap_or_else(|| persisted_window_state(bounds, true, display))
            },
            WindowBounds::Windowed(bounds) => persisted_window_state(bounds, false, display),
        });
    }

    /// The width each panel lays its content out at. A panel mid-slide counts
    /// as on screen and keeps its full width here: the slide narrows the
    /// container that clips it, so nothing inside reflows on the way out.
    /// What the panel actually occupies this frame is
    /// [`Waku::sidebar_rendered_width`] / [`Waku::right_panel_rendered_width`].
    pub(super) fn effective_panel_widths(&self, window: &Window) -> (f32, f32) {
        fitted_panel_widths(
            f32::from(window.viewport_size().width) - self.effective_files_panel_width(window),
            self.sidebar_visible || self.sidebar_slide.is_some(),
            self.right_panel_visible || self.right_panel_slide.is_some(),
            self.sidebar_width,
            self.right_panel_width,
        )
    }

    pub(super) fn effective_files_panel_width(&self, window: &Window) -> f32 {
        fitted_files_panel_width(
            f32::from(window.viewport_size().width),
            self.files_panel_visible,
            self.sidebar_visible || self.sidebar_slide.is_some(),
            self.right_panel_visible || self.right_panel_slide.is_some(),
            self.files_panel_width,
        )
    }

    /// The height the bottom panel lays its content out at, clamped against
    /// the viewport the way the side panels' widths are. A panel mid-slide
    /// counts as on screen and keeps its full height.
    pub(super) fn effective_bottom_panel_height(&self, window: &Window) -> f32 {
        fitted_bottom_panel_height(
            f32::from(window.viewport_size().height) - PANEL_TOOLBAR_HEIGHT,
            self.bottom_panel_height,
        )
    }

    pub(super) fn begin_panel_resize(
        &mut self,
        target: PanelResizeTarget,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target == PanelResizeTarget::ChatSplit && event.click_count >= 2 {
            self.panel_resize_drag = None;
            self.reset_chat_split_ratio(cx);
            cx.stop_propagation();
            return;
        }
        let (sidebar_width, right_panel_width) = self.effective_panel_widths(window);
        // A drag tracks the pointer directly; whatever slide was still
        // finishing would fight it for the same edge.
        let start_size = match target {
            PanelResizeTarget::FilesPanel => {
                let width = self.effective_files_panel_width(window);
                self.files_panel_width = width;
                width
            }
            PanelResizeTarget::Sidebar => {
                self.sidebar_slide = None;
                self.sidebar_width = sidebar_width;
                crate::platform::set_sidebar_material_width(window, sidebar_width);
                sidebar_width
            }
            PanelResizeTarget::RightPanel => {
                self.right_panel_slide = None;
                self.right_panel_width = right_panel_width;
                right_panel_width
            }
            PanelResizeTarget::BottomPanel => {
                let height = self.effective_bottom_panel_height(window);
                self.bottom_panel_slide = None;
                self.bottom_panel_height = height;
                height
            }
            PanelResizeTarget::FileTree => {
                let width =
                    fitted_file_tree_width(right_panel_width, self.right_panel_file_tree_width);
                self.right_panel_file_tree_width = width;
                width
            }
            PanelResizeTarget::GitGraphColumn => {
                self.current_git_graph_column_width(right_panel_width)
            }
            PanelResizeTarget::ChatSplit => {
                let Some((left, _)) = self.chat_split_layout(window) else {
                    return;
                };
                left
            }
        };
        self.panel_resize_drag = Some(PanelResizeDrag {
            target,
            start_mouse_x: f32::from(event.position.x),
            start_mouse_y: f32::from(event.position.y),
            start_size,
        });
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn resize_panel_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.panel_resize_drag else {
            return;
        };
        let viewport_width =
            f32::from(window.viewport_size().width) - self.effective_files_panel_width(window);
        let (sidebar_width, right_panel_width) = self.effective_panel_widths(window);
        let delta = f32::from(event.position.x) - drag.start_mouse_x;
        match drag.target {
            PanelResizeTarget::FilesPanel => {
                self.files_panel_width =
                    (drag.start_size - delta).clamp(FILES_PANEL_MIN_WIDTH, FILE_TREE_MAX_WIDTH);
            }
            PanelResizeTarget::Sidebar => {
                let maximum = SIDEBAR_MAX_WIDTH
                    .min(viewport_width - MAIN_PANEL_MIN_WIDTH - right_panel_width)
                    .max(SIDEBAR_MIN_WIDTH);
                let width = (drag.start_size + delta).clamp(SIDEBAR_MIN_WIDTH, maximum);
                if (self.sidebar_width - width).abs() < 0.5 {
                    return;
                }
                self.sidebar_width = width;
                crate::platform::set_sidebar_material_width(window, width);
            }
            PanelResizeTarget::RightPanel => {
                let maximum = (viewport_width - MAIN_PANEL_MIN_WIDTH - sidebar_width)
                    .max(RIGHT_PANEL_MIN_WIDTH);
                let width = (drag.start_size - delta).clamp(RIGHT_PANEL_MIN_WIDTH, maximum);
                if (self.right_panel_width - width).abs() < 0.5 {
                    return;
                }
                self.right_panel_width = width;
            }
            PanelResizeTarget::BottomPanel => {
                let viewport_height =
                    f32::from(window.viewport_size().height) - PANEL_TOOLBAR_HEIGHT;
                // The panel grows upward from the bottom, so dragging its top
                // edge down shrinks it.
                let delta_y = f32::from(event.position.y) - drag.start_mouse_y;
                let height = fitted_bottom_panel_height(viewport_height, drag.start_size - delta_y);
                if (self.bottom_panel_height - height).abs() < 0.5 {
                    return;
                }
                self.bottom_panel_height = height;
            }
            PanelResizeTarget::FileTree => {
                let maximum = FILE_TREE_MAX_WIDTH
                    .min(right_panel_width - FILE_EDITOR_MIN_WIDTH)
                    .max(FILE_TREE_MIN_WIDTH);
                let width = (drag.start_size - delta).clamp(FILE_TREE_MIN_WIDTH, maximum);
                if (self.right_panel_file_tree_width - width).abs() < 0.5 {
                    return;
                }
                self.right_panel_file_tree_width = width;
            }
            PanelResizeTarget::GitGraphColumn => {
                let min_w = git_graph::GIT_GRAPH_MIN_COLUMN_WIDTH;
                let max_w = (right_panel_width - git_graph::GIT_GRAPH_MIN_COMMIT_WIDTH)
                    .max(min_w)
                    .min(right_panel_width * 0.62);
                let width = (drag.start_size + delta).clamp(min_w, max_w);
                let next_ratio = (width / right_panel_width.max(1.0)).clamp(0.08, 0.62);
                if self
                    .git_graph_column_ratio
                    .is_some_and(|old| ((old - next_ratio) * right_panel_width).abs() < 0.5)
                {
                    return;
                }
                self.git_graph_column_ratio = Some(next_ratio);
            }
            PanelResizeTarget::ChatSplit => {
                let available =
                    self.chat_viewport_width(window) - chat_split::CHAT_SPLIT_DIVIDER_WIDTH;
                let minimum = chat_split::CHAT_PANE_MIN_WIDTH;
                if available < minimum * 2.0 {
                    return;
                }
                let left = (drag.start_size + delta).clamp(minimum, available - minimum);
                let ratio = left / available;
                if ((self.chat_split_ratio - ratio) * available).abs() < 0.5 {
                    return;
                }
                self.chat_split_ratio = ratio;
            }
        }
        cx.notify();
    }

    pub(super) fn finish_panel_resize(
        &mut self,
        event: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button == MouseButton::Left
            && let Some(drag) = self.panel_resize_drag.take()
        {
            if !matches!(
                drag.target,
                PanelResizeTarget::FileTree | PanelResizeTarget::GitGraphColumn
            ) {
                self.persist_panel_layout();
            }
            cx.notify();
        }
    }

    pub(super) fn navigate_back_action(
        &mut self,
        _: &NavigateBack,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_page.take().is_some() {
            self.focus_primary_workspace(window, cx);
            cx.notify();
            return;
        }

        let Some(current) = self.state.selected_session else {
            return;
        };
        if let Some(target) = self.session_navigation.back_target() {
            self.settings_page = None;
            self.show_chat_surface(false, cx);
            self.request_session_activation(
                target,
                SessionActivationTransition::Back { from: current },
                cx,
            );
        }
    }

    pub(super) fn navigate_forward_action(
        &mut self,
        _: &NavigateForward,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_page.is_some() {
            return;
        }

        let Some(current) = self.state.selected_session else {
            return;
        };
        if let Some(target) = self.session_navigation.forward_target() {
            self.settings_page = None;
            self.show_chat_surface(false, cx);
            self.request_session_activation(
                target,
                SessionActivationTransition::Forward { from: current },
                cx,
            );
        }
    }

    pub(super) fn navigation_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.button {
            MouseButton::Navigate(NavigationDirection::Back) => {
                cx.stop_propagation();
                self.navigate_back_action(&NavigateBack, window, cx);
            }
            MouseButton::Navigate(NavigationDirection::Forward) => {
                cx.stop_propagation();
                self.navigate_forward_action(&NavigateForward, window, cx);
            }
            _ => {}
        }
    }

    pub(super) fn focus_composer_action(
        &mut self,
        _: &FocusComposer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_page = None;
        self.show_chat_surface(true, cx);
        self.set_bottom_panel_maximized(false, cx);
        let focus_handle = self.composer_focus(cx);
        window.focus(&focus_handle, cx);
        cx.notify();
    }

    pub(super) fn cancel_turn_action(
        &mut self,
        _: &CancelTurn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The switcher focus lands after its deferred overlay is painted.
        // Route the root Escape action here too so an immediate press always
        // cancels the provisional selection instead of reaching the session.
        if self.task_switcher.is_open() {
            self.cancel_task_switcher(window, cx);
            return;
        }
        if self.settings_page.take().is_some() {
            self.focus_primary_workspace(window, cx);
            cx.notify();
            return;
        }
        if self.view.message_edit.is_some() {
            self.cancel_message_edit(window, cx);
            return;
        }
        let Some(target) = self.selected_escape_stop_target() else {
            self.cancel_turn(cx);
            return;
        };
        match self.escape_stop_confirmation.press(target, Instant::now()) {
            EscapeStopPress::Stop => self.cancel_turn(cx),
            EscapeStopPress::Arm(arm) => {
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(ESCAPE_STOP_CONFIRMATION_TIMEOUT)
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.escape_stop_confirmation.expire(arm) {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
    }

    fn selected_escape_stop_target(&self) -> Option<EscapeStopTarget> {
        let session = self.selected_session()?;
        (!self.submission_preparations.contains(&session.id) && session.status.is_busy())
            .then(|| EscapeStopTarget::for_session(session))
    }

    pub(super) fn reset_visible_state(&mut self) {
        self.view.activities_expanded.clear();
        self.view.expanded_activity_items.clear();
        self.view.unfolded_activity_runs.clear();
        self.view.expanded_turns.clear();
        self.view.expanded_changed_files.clear();
        self.view.transcript_control_focuses.borrow_mut().clear();
        self.view.user_message_viewports.borrow_mut().clear();
        self.view.hovered_response_row = None;
        // Selection belongs to the session being left.
        self.view.transcript_selection.selection.borrow_mut().clear();
        self.view.transcript_selection.registry.borrow_mut().clear();
        self.reset_transcript_search_for_session();
        let (streaming_messages, live_reasoning) = self.selected_session().map_or_else(
            || (Vec::new(), Vec::new()),
            |session| {
                let messages = session
                    .messages
                    .iter()
                    .filter(|message| message.role == MessageRole::Assistant && message.streaming)
                    .map(|message| message.id)
                    .collect();
                let reasoning = session
                    .transcript_blocks
                    .iter()
                    .flat_map(|block| &block.activities)
                    .filter(|activity| activity.reasoning.is_some() && !activity.complete)
                    .map(|activity| activity.id)
                    .collect();
                (messages, reasoning)
            },
        );
        // Parsed messages are keyed by message id, which is unique across
        // sessions, so they stay cached — switching back to a recent session
        // then costs no re-parse. Bounded so a long-running window cannot grow
        // without limit.
        let mut message_markdown = self.view.message_markdown.borrow_mut();
        let cached_bytes: usize = message_markdown
            .values()
            .map(md::render::MarkdownView::source_len)
            .sum();
        if cached_bytes > MAX_CACHED_MESSAGE_SOURCE_BYTES {
            message_markdown.clear();
        }
        for id in streaming_messages {
            message_markdown
                .entry(id)
                .or_insert_with(MarkdownView::new)
                .seed_streaming_baseline();
        }
        drop(message_markdown);
        // Block parses are keyed by position within the session, so they would
        // be read as another session's blocks.
        let mut activity_markdown = self.view.activity_markdown.borrow_mut();
        activity_markdown.clear();
        for id in live_reasoning {
            activity_markdown.insert(id, MarkdownView::seeded());
        }
        drop(activity_markdown);
        self.view.reasoning_window_starts.borrow_mut().clear();
        self.view.activity_scroll_viewports.borrow_mut().clear();
        self.view.menus.borrow_mut().clear();
        self.view.message_edit = None;
        self.hide_toast();
        self.view.navigation_rail_reset_generation
            .set(self.view.navigation_rail_reset_generation.get().wrapping_add(1));
        self.view.transcript_anchor.set(None);
        self.view.transcript_anchor_end_space.set(Pixels::ZERO);
        self.view.transcript_anchor_following.set(false);
    }

    pub(super) fn reset_session_runtime(&mut self, session_id: Uuid) {
        self.goal_runtime_starts.remove(&session_id);
        self.pending_goal_operations.remove(&session_id);
        // The live throughput window belongs to the runtime that produced it;
        // a replacement provider starts a fresh measurement.
        self.token_rate_meters.remove(&session_id);
        if let Some(runtime) = self.runtimes.remove(&session_id) {
            runtime.driver.cancel();
            runtime.driver.close();
            self.mark_background_work_lost(session_id);
        }
        self.clear_user_input_fields(session_id);
    }

    fn remember_selected_model_traits(&mut self) {
        let Some((provider, model, reasoning_effort, service_tier, context_window)) =
            self.selected_session().and_then(|session| {
                Some((
                    session.provider,
                    self.model_for_session(session)?.to_owned(),
                    session.reasoning_effort.clone(),
                    session.service_tier.clone(),
                    session.context_window.clone(),
                ))
            })
        else {
            return;
        };
        self.state.remember_model_traits(
            provider,
            &model,
            reasoning_effort,
            service_tier,
            context_window,
        );
    }

    #[allow(dead_code)]
    pub(super) fn choose_model(
        &mut self,
        provider: ProviderKind,
        model: String,
        cx: &mut Context<Self>,
    ) {
        let account_id = self
            .selected_session()
            .filter(|session| session.provider == provider)
            .and_then(|session| session.account_id.clone());
        self.choose_agent_model(provider, account_id, model, cx);
    }

    pub(super) fn choose_agent_model(
        &mut self,
        provider: ProviderKind,
        account_id: Option<String>,
        model: String,
        cx: &mut Context<Self>,
    ) {
        let host_key = self.selected_host_key();
        let account_id =
            self.validated_account_id_for_host(&host_key, provider, account_id.as_deref());
        let Some((session_id, agent_changed)) = self
            .selected_session()
            .filter(|session| {
                let current_account = self.validated_account_id_for_host(
                    &host_key,
                    session.provider,
                    session.account_id.as_deref(),
                );
                let agent_changed = session.provider != provider || current_account != account_id;
                session.can_choose_model()
                    && (agent_changed || session.model.as_deref() != Some(model.as_str()))
            })
            .map(|session| {
                let current_account = self.validated_account_id_for_host(
                    &host_key,
                    session.provider,
                    session.account_id.as_deref(),
                );
                (
                    session.id,
                    session.provider != provider || current_account != account_id,
                )
            })
        else {
            return;
        };

        self.remember_selected_model_traits();
        let (reasoning_effort, service_tier, context_window) =
            self.state.model_traits_for(provider, &model);
        let mut carried_turns = 0;
        let mut resumed_agent = false;
        if let Some(session) = self.selected_session_mut() {
            if agent_changed {
                // Switching parks the outgoing agent's cursor and adopts the
                // incoming one's (keyed by provider + account), so returning
                // to an account resumes its own conversation instead of
                // starting over.
                resumed_agent = session.switch_agent(provider, account_id.clone());
                carried_turns = session.turns.len();
                session.agent_preset = None;
            } else {
                session.account_id = account_id.clone();
            }
            session.model = Some(model.clone());
            session.reasoning_effort.clone_from(&reasoning_effort);
            session.service_tier.clone_from(&service_tier);
            session.context_window.clone_from(&context_window);
            self.state.last_provider = provider;
            self.state.last_account_id = account_id.clone();
            self.state.last_model = Some(model);
            self.state.last_reasoning_effort = reasoning_effort;
            self.state.last_service_tier = service_tier;
            self.state.last_context_window = context_window;
            self.model_picker_tab = ModelPickerTab::Provider(provider);
            self.model_picker_account
                .insert(provider, account_id.clone());
            // A different provider or account is a different environment/cursor;
            // only a model change within one agent instance applies in session.
            if agent_changed {
                self.reset_session_runtime(session_id);
                // A different provider or account is also a different command
                // registry and rate-limit meter.
                self.refresh_composer_sources(cx);
                self.plan_usage_stale
                    .insert((host_key.clone(), provider, account_id.clone()));
                self.maybe_refresh_plan_usage(cx);
            } else {
                self.apply_session_options(session_id, cx);
            }
            self.save();
            cx.notify();
        }
        if agent_changed && carried_turns > 0 {
            let agent_name =
                self.agent_display_name_for_host(&host_key, provider, account_id.as_deref());
            let message = if resumed_agent {
                tr!("session.agent_switch_resumed", provider = agent_name)
            } else if carried_turns == 1 {
                tr!(
                    "session.agent_switch_carried_one",
                    count = carried_turns,
                    provider = agent_name
                )
            } else {
                tr!(
                    "session.agent_switch_carried_many",
                    count = carried_turns,
                    provider = agent_name
                )
            };
            self.show_success_toast(message);
        }
    }

    /// Primary modifier + /: toggle the composer's model picker as if its chip were clicked.
    pub(super) fn toggle_model_picker_action(
        &mut self,
        _: &ToggleModelPicker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_page.is_some() || self.is_terminal_primary_active() {
            return;
        }
        if !self
            .selected_session()
            .is_some_and(|session| session.can_choose_model())
        {
            return;
        }
        let menus = self.view.menus.borrow();
        let Some(handle) = menus.get(MODEL_PICKER_MENU_ID).cloned() else {
            return;
        };
        // A keyboard toggle produces no mouse-down for another open menu's
        // dismiss-on-down-out to see, so close the rest here.
        let other_open: Vec<_> = menus
            .iter()
            .filter(|(id, other)| id.as_ref() != MODEL_PICKER_MENU_ID && other.is_open())
            .map(|(_, other)| other.clone())
            .collect();
        drop(menus);
        // The picker's toggle observers update this entity, so the toggle has
        // to run after this listener releases it.
        window.defer(cx, move |window, cx| {
            for menu in other_open {
                menu.close(window, cx);
            }
            crate::ui::menu::toggle_popover(&handle, MenuAlign::AboveLeft, window, cx);
        });
    }

    /// Discovery is not requested here: launch already requested it for every
    /// installed provider, so tabs only ever switch between loaded lists.
    pub(super) fn select_model_picker_tab(&mut self, tab: ModelPickerTab, cx: &mut Context<Self>) {
        if self.model_picker_tab != tab {
            self.model_picker_tab = tab;
            if let ModelPickerTab::Provider(provider) = tab {
                // Selecting a rail re-runs that provider's catalog discovery,
                // so each tab is fresh when viewed without probing every
                // provider on open.
                self.refresh_provider_model_discovery(provider);
            }
            // A different tab renumbers the rows under the keyboard cursor,
            // and would otherwise inherit the old tab's scroll offset.
            self.model_picker_highlight = None;
            self.reveal_selected_picker_model();
            cx.notify();
        }
    }

    /// A sidebar rail click is an explicit "show me this tab": it exits search
    /// mode even when the clicked tab is already selected. A live query spans
    /// every provider and hides which tab is selected, so a click that left
    /// the query in place would visibly do nothing — `select_model_picker_tab`
    /// also bails when the tab is unchanged, which is exactly the state that
    /// query leaves it in. Clearing the field first emits an edit, which
    /// resets the keyboard highlight and re-reveals the current model under
    /// the now-unfiltered list.
    pub(super) fn select_model_picker_tab_from_rail(
        &mut self,
        tab: ModelPickerTab,
        cx: &mut Context<Self>,
    ) {
        self.model_search.update(cx, |input, cx| input.clear(cx));
        self.select_model_picker_tab(tab, cx);
    }

    pub(super) fn toggle_favorite_model(
        &mut self,
        provider: ProviderKind,
        model: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self
            .state
            .favorite_models
            .iter()
            .position(|favorite| favorite.provider == provider && favorite.model == model)
        {
            self.state.favorite_models.remove(index);
        } else {
            self.state
                .favorite_models
                .push(FavoriteModel { provider, model });
        }
        self.save();
        cx.notify();
    }

    pub(super) fn set_runtime_mode(&mut self, mode: RuntimeMode, cx: &mut Context<Self>) {
        let Some((session_id, session_changed)) = self
            .selected_session()
            .map(|session| (session.id, session.runtime_mode != mode))
        else {
            return;
        };
        let remembered_changed = self.state.last_runtime_mode != mode;
        if session_changed {
            self.selected_session_mut()
                .expect("selected session still exists")
                .runtime_mode = mode;
            self.apply_session_options(session_id, cx);
        }
        if session_changed || remembered_changed {
            self.state.last_runtime_mode = mode;
            self.save();
            cx.notify();
        }
    }

    pub(super) fn set_reasoning_effort(&mut self, effort: String, cx: &mut Context<Self>) {
        if let Some(session) = self.selected_session_mut()
            && session.reasoning_effort.as_deref() != Some(effort.as_str())
        {
            let session_id = session.id;
            session.reasoning_effort = Some(effort.clone());
            self.state.last_reasoning_effort = Some(effort);
            self.remember_selected_model_traits();
            self.apply_session_options(session_id, cx);
            self.save();
            cx.notify();
        }
    }

    pub(super) fn set_service_tier(&mut self, tier: String, cx: &mut Context<Self>) {
        if let Some(session) = self.selected_session_mut()
            && session.service_tier.as_deref() != Some(tier.as_str())
        {
            let session_id = session.id;
            session.service_tier = Some(tier.clone());
            self.state.last_service_tier = Some(tier);
            self.remember_selected_model_traits();
            self.apply_session_options(session_id, cx);
            self.save();
            cx.notify();
        }
    }

    pub(super) fn set_context_window(&mut self, window: String, cx: &mut Context<Self>) {
        if let Some(session) = self.selected_session_mut()
            && session.context_window.as_deref() != Some(window.as_str())
        {
            let session_id = session.id;
            session.context_window = Some(window.clone());
            self.state.last_context_window = Some(window);
            self.remember_selected_model_traits();
            self.apply_session_options(session_id, cx);
            self.save();
            cx.notify();
        }
    }

    pub(super) fn set_agent_preset(&mut self, agent_preset: String, cx: &mut Context<Self>) {
        let selectable = self
            .provider_probe(ProviderKind::DeepSeek)
            .is_some_and(|probe| {
                probe
                    .agent_presets
                    .iter()
                    .any(|preset| preset.id == agent_preset)
            });
        if !selectable {
            return;
        }
        if let Some(session) = self.selected_session_mut()
            && session.provider == ProviderKind::DeepSeek
            && !session.has_started()
            && !session.is_busy()
            && session.agent_preset.as_deref() != Some(agent_preset.as_str())
        {
            let session_id = session.id;
            session.agent_preset = Some(agent_preset);
            // A provider cursor makes a session started, so this is normally a
            // no-op. It also closes the narrow race where a blank runtime was
            // prepared but had not reported its native session yet.
            self.reset_session_runtime(session_id);
            self.save();
            cx.notify();
        }
    }

    pub(super) fn cancel_turn(&mut self, cx: &mut Context<Self>) {
        self.escape_stop_confirmation.clear();
        let Some(session_id) = self.state.selected_session else {
            return;
        };
        // Worktree/checkpoint preparation has no safe interrupt contract. The
        // composer deliberately shows a spinner rather than Stop until the
        // provider runtime exists, and the keyboard action follows the same
        // boundary.
        if self.submission_preparations.contains(&session_id) {
            return;
        }
        let retain_runtime = self
            .state
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .is_some_and(|session| retain_runtime_after_cancel(session.provider))
            || self.session_has_live_detached_work(session_id);
        // Goal operations queued behind a starting runtime would set the
        // objective after this stop and begin pursuing it; the user asked to
        // stop, so they leave with the turn.
        self.pending_goal_operations.remove(&session_id);
        let mut runtime = self.runtimes.remove(&session_id);
        if let Some(runtime) = runtime.as_ref() {
            runtime.driver.cancel();
            if retain_runtime {
                // A detached process keeps Codex's app-server resident, but
                // Computer Use descendants still belong to the cancelled turn.
                runtime.driver.cancel_computer_use();
            }
        }
        // Do not leave already-received text in the smoothing queue: once the
        // message is marked complete, a later delta would otherwise create a
        // second assistant bubble. Show the received portion immediately.
        // Buffered turn-completion events also must not start queued
        // follow-ups: the user asked to stop, not to continue.
        let mut keep_runtime = true;
        if let Some(runtime) = runtime.as_mut() {
            Self::collect_runtime_events(runtime);
            while let Some(event) = runtime.pending_events.pop_front() {
                keep_runtime &= self.handle_driver_event(session_id, runtime, event, false, cx);
                if !keep_runtime {
                    break;
                }
            }
        }
        self.pending_queue_drains.retain(|id| *id != session_id);
        let has_active_turn = self
            .state
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(AgentSession::active_turn_id)
            .is_some();
        let previous_kinds = has_active_turn
            .then(|| self.snapshot_selected_transcript_rows(session_id))
            .flatten();
        self.finish_streaming_assistant(session_id);
        self.complete_turn_blocks(session_id);
        self.settle_foreground_work(session_id, BackgroundWorkStatus::Stopped);
        if let Some(runtime) = runtime.as_mut() {
            runtime.stream_phase = None;
            runtime.pending_permissions.clear();
            runtime.pending_user_inputs.clear();
            runtime.pending_computer_approval = None;
            runtime.computer_use_previews.clear();
        }
        self.clear_user_input_fields(session_id);
        if has_active_turn {
            let needs_fallback = !self.turn_has_assistant_message(session_id);
            if let Some(session) = self.state.session_mut(session_id) {
                session.status = SessionStatus::Idle;
                if needs_fallback {
                    session.push_message(MessageRole::Assistant, tr!("session.stopped"));
                }
            }
            self.finish_session_turn(session_id, TurnStatus::Interrupted);
            self.token_rate_meters.remove(&session_id);
        }
        if has_active_turn {
            self.capture_latest_turn_checkpoint_for(session_id);
            self.start_pending_checkpoint_captures(cx);
        }
        if let Some(previous_kinds) = previous_kinds.as_deref() {
            self.splice_active_transcript_rows_after_visibility_change(previous_kinds);
        }
        // A provider runtime owns its Waku JavaScript REPL and Computer Use
        // descendants. Normally Stop closes that process tree and the next
        // prompt resumes the same provider thread with a fresh runtime. A
        // detached process or subagent is the exception: its provider must
        // remain resident so Waku can keep observing and stopping it.
        if retain_runtime && keep_runtime {
            if let Some(runtime) = runtime.take() {
                self.runtimes.insert(session_id, runtime);
            }
        } else if let Some(runtime) = runtime {
            runtime.driver.close();
        }
        self.reconcile_session_notifications(session_id);
        self.remeasure_transcript_tail();
        self.save();
        cx.notify();
    }

    pub(super) fn respond_permission(
        &mut self,
        session_id: Uuid,
        request_id: &str,
        option_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.state.selected_session != Some(session_id) {
            return;
        }
        let Some(runtime) = self.runtimes.get_mut(&session_id) else {
            return;
        };
        if runtime
            .pending_permissions
            .front()
            .is_none_or(|pending| pending.request_id != request_id)
        {
            return;
        }
        runtime.driver.respond(request_id.to_owned(), option_id);
        runtime.pending_permissions.pop_front();
        if runtime.pending_permissions.is_empty()
            && runtime.pending_user_inputs.is_empty()
            && let Some(session) = self.selected_session_mut()
        {
            session.status = SessionStatus::Working;
        }
        self.reconcile_session_notifications(session_id);
        cx.notify();
    }

    pub(super) fn clear_user_input_fields(&self, session_id: Uuid) {
        let prefix = format!("{session_id}\0");
        self.user_input_fields
            .borrow_mut()
            .retain(|key, _| !key.starts_with(&prefix));
    }

    pub(super) fn update_user_input_custom_answer(
        &mut self,
        session_id: Uuid,
        request_id: &str,
        question_id: String,
        answer: impl AsRef<str>,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self
            .runtimes
            .get_mut(&session_id)
            .and_then(|runtime| runtime.pending_user_inputs.front_mut())
            .filter(|pending| pending.request_id == request_id)
        else {
            return;
        };
        let accepts_custom = pending
            .questions
            .iter()
            .find(|question| question.id == question_id)
            .is_some_and(|question| question.accepts_custom);
        if !accepts_custom {
            return;
        }
        let answer = answer.as_ref().to_owned();
        if answer.trim().is_empty() {
            pending.custom_answers.remove(&question_id);
        } else {
            pending.custom_answers.insert(question_id.clone(), answer);
            pending.selections.remove(&question_id);
        }
        cx.notify();
    }

    pub(super) fn select_user_input_option(
        &mut self,
        session_id: Uuid,
        request_id: &str,
        question_id: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        if self.state.selected_session != Some(session_id) {
            return;
        }
        {
            let Some(pending) = self
                .runtimes
                .get_mut(&session_id)
                .and_then(|runtime| runtime.pending_user_inputs.front_mut())
                .filter(|pending| pending.request_id == request_id)
            else {
                return;
            };
            let Some(multi_select) = pending
                .questions
                .iter()
                .find(|question| question.id == question_id)
                .map(|question| question.multi_select)
            else {
                return;
            };
            let selected = pending.selections.entry(question_id.clone()).or_default();
            if multi_select {
                if let Some(index) = selected.iter().position(|answer| answer == &label) {
                    selected.remove(index);
                } else {
                    selected.push(label);
                }
            } else {
                selected.clear();
                selected.push(label);
            }
            if selected.is_empty() {
                pending.selections.remove(&question_id);
            }
            pending.custom_answers.remove(&question_id);
        }
        let key = user_input_field_key(session_id, request_id, &question_id);
        if let Some(input) = self.user_input_fields.borrow().get(&key).cloned() {
            cx.defer(move |cx| {
                input.update(cx, |input, cx| {
                    if !input.content().is_empty() {
                        input.clear(cx);
                    }
                });
            });
        }
        cx.notify();
    }

    pub(super) fn submit_user_input_form(
        &mut self,
        session_id: Uuid,
        request_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.state.selected_session != Some(session_id) {
            return;
        }
        let Some(runtime) = self.runtimes.get_mut(&session_id) else {
            return;
        };
        if !runtime
            .pending_user_inputs
            .front()
            .is_some_and(|pending| pending.request_id == request_id && pending.ready_to_submit())
        {
            return;
        }
        let Some(pending) = runtime.pending_user_inputs.pop_front() else {
            return;
        };
        let record = pending.transcript_record();
        let answers = pending.answers();
        runtime
            .driver
            .respond_user_input(pending.request_id, answers);
        let waiting =
            !runtime.pending_permissions.is_empty() || !runtime.pending_user_inputs.is_empty();
        let recorded = !record.is_empty();
        if let Some(session) = self.state.session_mut(session_id) {
            if recorded {
                session.push_message(MessageRole::User, record);
                session.updated_at = unix_time();
            }
            if !waiting {
                session.status = SessionStatus::Working;
            }
        }
        if recorded {
            self.state.mark_session_dirty(session_id);
        }
        self.clear_user_input_fields(session_id);
        self.reconcile_session_notifications(session_id);
        cx.notify();
    }

    pub(super) fn respond_computer_permission(
        &mut self,
        decision: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(session_id) = self.state.selected_session else {
            return;
        };
        let Some(mut runtime) = self.runtimes.remove(&session_id) else {
            return;
        };
        let Some(pending) = runtime.pending_computer_approval.take() else {
            self.runtimes.insert(session_id, runtime);
            return;
        };

        if decision == "deny" {
            runtime.driver.reject_computer_tool(
                pending.request,
                "The user denied control of this app.".into(),
            );
        } else {
            let key = pending.target.grant_key();
            runtime.computer_session_grants.insert(key);
            if decision == "always" && pending.target.persistable() {
                let grant = crate::computer_use::ComputerAppGrant {
                    bundle_id: pending.target.bundle_id.clone(),
                    app_name: pending.target.app_name.clone(),
                };
                if !self
                    .state
                    .computer_use_allowed_apps
                    .iter()
                    .any(|existing| existing.key() == grant.key())
                {
                    self.state.computer_use_allowed_apps.push(grant);
                    self.save();
                }
            }
            runtime.driver.run_computer_tool(pending.request);
        }
        if let Some(session) = self.state.session_mut(session_id) {
            session.status = SessionStatus::Working;
        }
        self.runtimes.insert(session_id, runtime);
        self.reconcile_session_notifications(session_id);
        cx.notify();
    }

    pub(super) fn bring_computer_use_to_front(&mut self, window_id: u64, cx: &mut Context<Self>) {
        if let Some(runtime) = self
            .state
            .selected_session
            .and_then(|session_id| self.runtimes.get_mut(&session_id))
            && let Some(index) = runtime.computer_use_previews.iter().position(|preview| {
                preview
                    .target
                    .as_ref()
                    .is_some_and(|target| target.window_id == window_id)
            })
        {
            let preview = runtime.computer_use_previews.remove(index);
            runtime.computer_use_previews.push(preview);
        }
        cx.notify();
    }

    pub(super) fn dismiss_computer_use(&mut self, window_id: u64, cx: &mut Context<Self>) {
        if let Some(runtime) = self
            .state
            .selected_session
            .and_then(|session_id| self.runtimes.get_mut(&session_id))
        {
            if let Some(preview) = runtime.computer_use_previews.iter_mut().find(|preview| {
                preview
                    .target
                    .as_ref()
                    .is_some_and(|target| target.window_id == window_id)
            }) {
                // Keep the hidden entry until the turn ends so the next
                // screenshot cannot reopen a preview the user just closed.
                preview.visible = false;
                preview.decode_task = None;
                preview.frames = Default::default();
            }
        }
        cx.notify();
    }

    pub(super) fn add_project(&mut self, cx: &mut Context<Self>) {
        self.add_project_on_host(self.selected_host_key(), cx);
    }

    pub(super) fn add_project_on_host(
        &mut self,
        host: waku_client::hosts::HostKey,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.hosts.get(&host) else {
            return;
        };
        if owner.daemon.is_remote() {
            self.open_remote_folder_picker(host, cx);
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("project.add_project").into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.add_project_path_on_host(path, host.clone(), cx)
                });
            }
        })
        .detach();
    }

    pub(super) fn add_project_path_on_host(
        &mut self,
        path: PathBuf,
        host: waku_client::hosts::HostKey,
        cx: &mut Context<Self>,
    ) {
        if self.hosts.get(&host).is_none() {
            return;
        }
        let path = normalize_project_path(path);
        let terminal_first = self.is_terminal_first_mode();
        if terminal_first {
            self.chat_surface_override = false;
        }
        if let Some(existing_id) = find_existing_project_on_host(
            &self.state.projects,
            &self.hosts.ownership,
            &self.state.deleted_project_ids,
            &self.project_deletions,
            &host,
            &path,
        ) {
            self.select_project(existing_id, cx);
            if terminal_first {
                self.bottom_panel_pending_terminal_focus = true;
            }
            return;
        }
        let project = Project::from_path(path);
        let project_id = project.id;
        self.hosts.ownership.projects.insert(project_id, host);
        self.state.projects.push(project);
        self.create_session_for(project_id, self.state.last_provider, cx);
        if terminal_first {
            self.bottom_panel_pending_terminal_focus = true;
        }
    }
}

/// Normalize an absolute workspace path using host-aware lexical rules
/// (stripping Windows `\\?\` / `\\?\UNC\` prefixes, resolving `.`/`..`,
/// normalizing separators, and uppercasing Windows drive letters) without
/// performing any filesystem I/O.
pub(super) fn normalize_project_path(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    let Some(parsed) = waku_protocol::lexical_path::parse(&raw) else {
        return path;
    };
    let normalized = parsed.normalized();
    let mut rendered = normalized.to_path_string();
    if matches!(normalized.root, waku_protocol::lexical_path::Root::Drive(_))
        && !rendered.is_empty()
    {
        // `Root::Drive` guarantees an ASCII alphabetic first byte.
        rendered[..1].make_ascii_uppercase();
    }
    PathBuf::from(rendered)
}

pub(super) fn project_paths_match(a: &Path, b: &Path) -> bool {
    let a_raw = a.to_string_lossy();
    let b_raw = b.to_string_lossy();
    match (
        waku_protocol::lexical_path::parse(&a_raw),
        waku_protocol::lexical_path::parse(&b_raw),
    ) {
        (Some(a_parsed), Some(b_parsed)) => {
            a_parsed.normalized().lexical_eq(&b_parsed.normalized())
        }
        _ => a == b,
    }
}

/// Look up an existing, non-deleted project on `host` whose path matches
/// `path` under host-correct lexical rules (case-insensitive for Windows
/// Drive/UNC paths, exact for POSIX paths).
pub(super) fn find_existing_project_on_host(
    projects: &[Project],
    ownership: &waku_client::hosts::HostOwnership,
    deleted_project_ids: &HashSet<Uuid>,
    project_deletions: &HashSet<Uuid>,
    host: &waku_client::hosts::HostKey,
    path: &Path,
) -> Option<Uuid> {
    projects
        .iter()
        .find(|project| {
            !project_deletions.contains(&project.id)
                && !deleted_project_ids.contains(&project.id)
                && ownership.project(project.id) == *host
                && project_paths_match(&project.path, path)
        })
        .map(|project| project.id)
}

impl Waku {
    pub(super) fn create_projectless_session(&mut self, cx: &mut Context<Self>) {
        self.create_projectless_session_on_host(self.selected_host_key(), cx);
    }

    pub(super) fn create_projectless_session_on_host(
        &mut self,
        host: waku_client::hosts::HostKey,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.hosts.get(&host) else {
            return;
        };
        let workspace = waku_client::WorkspaceClient::for_daemon(owner.daemon.clone());
        let generation = owner.generation;
        self.show_chat_surface(true, cx);
        if let Some(draft_id) = self
            .state
            .sessions
            .iter()
            .find(|session| {
                !session.has_started()
                    && self.hosts.ownership.session(session.id) == host
                    && self.state.projects.iter().any(|project| {
                        project.id == session.project_id
                            && project.is_projectless()
                            && !crate::projectless::is_legacy_root_path(&project.path)
                    })
            })
            .map(|session| session.id)
        {
            self.select_session(draft_id, cx);
            return;
        }

        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match workspace.request(
                        waku_client::WorkspaceOperation::CreateProjectlessWorkspace {
                            prompt: None,
                        },
                    )? {
                        waku_client::WorkspaceResult::ProjectlessWorkspace { cwd } => Ok(cwd),
                        _ => anyhow::bail!("the daemon returned an invalid projectless response"),
                    }
                })
                .await;
            let _ = waku.update(cx, |waku, cx| match result {
                Ok(cwd) => {
                    if !waku
                        .hosts
                        .get(&host)
                        .is_some_and(|owner| owner.generation == generation)
                    {
                        return;
                    }
                    let mut project = Project::from_path(cwd);
                    project.name = Project::PROJECTLESS_NAME.to_owned();
                    let project_id = project.id;
                    waku.hosts
                        .ownership
                        .projects
                        .insert(project_id, host.clone());
                    waku.state.projects.push(project);
                    waku.create_session_for(project_id, waku.state.last_provider, cx);
                }
                Err(error) => {
                    waku.show_toast(tr!("errors.create_projectless_task", error = error));
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_task_carries_the_current_tasks_access_mode() {
        let mut current = AgentSession::new(Uuid::new_v4(), ProviderKind::OpenCode);
        current.runtime_mode = RuntimeMode::Ask;

        assert_eq!(
            new_task_runtime_mode(Some(&current), RuntimeMode::FullAccess),
            RuntimeMode::Ask
        );
        assert_eq!(
            new_task_runtime_mode(None, RuntimeMode::AutoAcceptEdits),
            RuntimeMode::AutoAcceptEdits
        );
    }

    #[test]
    fn new_task_navigation_reuses_a_draft_from_the_current_project() {
        let project_id = Uuid::new_v4();
        let draft = AgentSession::new(project_id, ProviderKind::Codex);
        let mut started = AgentSession::new(project_id, ProviderKind::Claude);
        started.begin_turn("Existing task");
        let mut navigation = SessionNavigation::default();

        navigation.remember_new_task(draft.id);
        navigation.visit(Some(draft.id), started.id);

        assert_eq!(
            navigation.remembered_new_task(&[draft.clone(), started], project_id),
            Some(draft.id)
        );
    }

    #[test]
    fn new_task_navigation_does_not_reopen_a_draft_from_another_project() {
        let draft = AgentSession::new(Uuid::new_v4(), ProviderKind::Codex);
        let current_project_id = Uuid::new_v4();
        let mut navigation = SessionNavigation::default();

        navigation.remember_new_task(draft.id);

        assert_eq!(
            navigation.remembered_new_task(&[draft], current_project_id),
            None
        );
    }

    #[test]
    fn new_task_navigation_does_not_reopen_a_started_or_removed_draft() {
        let project_id = Uuid::new_v4();
        let mut draft = AgentSession::new(project_id, ProviderKind::Codex);
        let mut navigation = SessionNavigation::default();
        navigation.remember_new_task(draft.id);

        draft.begin_turn("Start it");
        assert_eq!(
            navigation.remembered_new_task(&[draft.clone()], project_id),
            None
        );

        navigation.remove(draft.id);
        assert_eq!(navigation.new_task, None);
    }

    #[test]
    fn stopping_releases_the_runtimes_that_cannot_be_interrupted_in_place() {
        // Codex owns a Computer Use process tree; Amp has no stream interrupt.
        assert!(!retain_runtime_after_cancel(ProviderKind::Codex));
        assert!(!retain_runtime_after_cancel(ProviderKind::Amp));
        for provider in ProviderKind::ALL {
            if !matches!(provider, ProviderKind::Codex | ProviderKind::Amp) {
                assert!(retain_runtime_after_cancel(provider));
            }
        }
    }
}
