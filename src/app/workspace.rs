use super::*;

pub(crate) struct HostProjectEvents {
    host_generation: u64,
    catalog_generation: u64,
    changes: Receiver<u64>,
}

impl HostProjectEvents {
    /// A subsequent read or a local project edit supersedes in-flight reads.
    fn advance(&mut self) -> u64 {
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        self.catalog_generation
    }
}

/// The active tabs live outside the parked workspace maps. Only restore a
/// parked layout if the host or directory actually changed.
fn merge_host_catalog(
    state: &mut PersistedState,
    ownership: &mut waku_client::hosts::HostOwnership,
    key: &HostKey,
    projects: Vec<Project>,
) -> bool {
    let selected_scope = |state: &PersistedState, ownership: &waku_client::hosts::HostOwnership| {
        state.selected_project().map(|project| PanelScope {
            host: ownership.project(project.id),
            workspace: project.path.clone(),
        })
    };
    let before = selected_scope(state, ownership);
    state
        .projects
        .retain(|project| ownership.project(project.id) != *key);
    ownership.forget_host(key);
    for project in projects {
        if state.deleted_project_ids.contains(&project.id)
            || ownership.projects.contains_key(&project.id)
        {
            continue;
        }
        ownership.projects.insert(project.id, key.clone());
        state.projects.push(project);
    }
    if state
        .selected_project()
        .is_none_or(|project| !state.project_is_open(project.id))
    {
        state.selected_project = state
            .projects
            .iter()
            .find(|project| state.project_is_open(project.id))
            .map(|project| project.id);
    }
    before != selected_scope(state, ownership)
}

impl Waku {
    // ── Project selection ──────────────────────────────────────────────────

    pub(super) fn select_project(&mut self, project_id: Uuid, cx: &mut Context<Self>) {
        if self.project_deletions.contains(&project_id)
            || self.state.deleted_project_ids.contains(&project_id)
        {
            return;
        }
        if !self
            .state
            .projects
            .iter()
            .any(|project| project.id == project_id)
        {
            return;
        }
        self.state.closed_project_ids.remove(&project_id);
        if self.state.selected_project == Some(project_id) {
            self.bottom_panel_pending_terminal_focus = true;
            self.save();
            cx.notify();
            return;
        }
        self.store_selected_right_panel_state();
        self.store_selected_bottom_panel_state();
        self.state.selected_project = Some(project_id);
        self.restore_selected_project_panels(cx);
        self.state.sidebar_visible = self.sidebar_visible;
        self.save();
        self.bottom_panel_pending_terminal_focus = true;
        self.workspace_queries_stale = false;
        self.refresh_workspace_surfaces(cx);
        self.refresh_selected_branch_snapshot(cx);
        cx.notify();
    }

    pub(super) fn restore_selected_project_panels(&mut self, cx: &mut Context<Self>) {
        let scope = self.selected_panel_scope();
        let right = scope
            .as_ref()
            .map(|scope| {
                RightPanelWorkspaceState::take_or_closed(
                    &mut self.right_panel_workspace_states,
                    scope,
                )
            })
            .unwrap_or_else(|| RightPanelWorkspaceState::empty(false));
        self.replace_active_right_panel_state(right);
        self.right_panel_diff_filter.update(cx, |filter, cx| {
            if !filter.content().is_empty() {
                filter.set_content("", cx);
            }
        });
        let bottom = scope
            .as_ref()
            .map(|scope| {
                BottomPanelWorkspaceState::take_or_closed(
                    &mut self.bottom_panel_workspace_states,
                    scope,
                )
            })
            .unwrap_or_else(|| BottomPanelWorkspaceState::empty(false));
        self.replace_active_bottom_panel_state(bottom);
        self.restore_persistent_terminals(cx);
        self.state.right_panel_visible = self.right_panel_visible;
        self.state.bottom_panel_visible = self.bottom_panel_visible;
        self.sync_right_panel_diff_tree_rows(cx);
        for editor in self.right_panel_file_editors.values_mut() {
            editor.reading = false;
        }
        self.reset_file_search_for_project(cx);
        self.reload_clean_right_panel_file_editors(cx);
        if self.active_right_panel_surface() == Some(&RightPanelSurface::Diff) {
            self.refresh_right_panel_diff(cx);
        }
        if self.files_panel_visible
            || matches!(
                self.active_right_panel_surface(),
                Some(RightPanelSurface::Files | RightPanelSurface::File(_))
            )
        {
            self.refresh_right_panel_working_tree(cx);
        }
        self.ensure_right_panel_terminals(cx);
        self.retain_right_panel_browsers();
        if self.right_panel_visible {
            self.request_active_terminal_focus();
            self.request_active_browser_focus();
        }
        if self.bottom_panel_visible || self.is_terminal_primary_active() {
            self.bottom_panel_pending_terminal_focus = true;
        }
    }

    pub(super) fn invalidate_workspace_queries(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.selected_panel_scope() else {
            return;
        };
        self.branch_snapshots.invalidate(&scope);
        self.git_graph_snapshots.invalidate(&scope);
        self.refresh_workspace_surfaces(cx);
        self.refresh_selected_branch_snapshot(cx);
        cx.notify();
    }

    pub(super) fn open_markdown_link(&mut self, target: &str, cx: &mut Context<Self>) -> bool {
        self.open_transcript_link(target, cx)
    }

    // ── Project management ─────────────────────────────────────────────────

    pub(super) fn add_project(&mut self, cx: &mut Context<Self>) {
        self.add_project_on_host(self.selected_host_key(), cx);
    }

    pub(super) fn add_project_on_host(&mut self, host: HostKey, cx: &mut Context<Self>) {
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
        host: HostKey,
        cx: &mut Context<Self>,
    ) {
        if self.hosts.get(&host).is_none() {
            return;
        }
        let path = normalize_project_path(path);
        if let Some(existing_id) = find_existing_project_on_host(
            &self.state.projects,
            &self.hosts.ownership,
            &self.state.deleted_project_ids,
            &self.project_deletions,
            &host,
            &path,
        ) {
            self.state.closed_project_ids.remove(&existing_id);
            self.select_project(existing_id, cx);
            return;
        }
        let project = Project::from_path(path);
        let project_id = project.id;
        self.hosts
            .ownership
            .projects
            .insert(project_id, host.clone());
        self.state.projects.push(project);
        self.state.closed_project_ids.remove(&project_id);
        self.save_project_catalog(&host);
        self.select_project(project_id, cx);
    }

    pub(super) fn new_project_action(
        &mut self,
        _: &NewProject,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_project(cx);
    }

    pub(super) fn begin_project_rename(&mut self, project_id: Uuid, cx: &mut Context<Self>) {
        let Some(project) = self.state.projects.iter().find(|p| p.id == project_id) else {
            return;
        };
        let name = project.name.clone();
        self.project_rename = Some(project_id);
        self.sidebar_rename_input
            .update(cx, |input, cx| input.set_content(name, cx));
        cx.notify();
    }

    pub(super) fn commit_project_rename(&mut self, cx: &mut Context<Self>) {
        let Some(project_id) = self.project_rename.take() else {
            return;
        };
        let name = self
            .sidebar_rename_input
            .read(cx)
            .content()
            .trim()
            .to_owned();
        if name.is_empty() {
            cx.notify();
            return;
        }
        if let Some(project) = self
            .state
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
        {
            project.name = name;
            self.save_project_catalog(&self.hosts.ownership.project(project_id));
        }
        cx.notify();
    }

    pub(super) fn cancel_project_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_rename.take().is_some() {
            self.focus_primary_workspace(window, cx);
            cx.notify();
        }
    }

    /// Remove one project from this desktop's sidebar and the daemon's project
    /// catalog. Files on disk are never touched.
    pub(super) fn remove_project(&mut self, project_id: Uuid, cx: &mut Context<Self>) {
        if !self.project_deletions.insert(project_id) {
            return;
        }
        let Some(project) = self
            .state
            .projects
            .iter()
            .find(|project| project.id == project_id)
            .cloned()
        else {
            self.project_deletions.remove(&project_id);
            return;
        };
        let host = self.hosts.ownership.project(project_id);
        let was_selected = self.state.selected_project == Some(project_id);
        if was_selected {
            self.state.selected_project = None;
        }
        let scope = PanelScope {
            host: host.clone(),
            workspace: project.path.clone(),
        };
        self.right_panel_workspace_states.remove(&scope);
        self.bottom_panel_workspace_states.remove(&scope);
        self.remove_workspace_terminal_layouts(&scope);
        // Detach terminal views opened in this workspace; the daemon shells
        // keep running until closed from within or by host shutdown.
        if was_selected {
            self.clear_right_panel_state(cx);
            self.clear_bottom_panel_state();
        }
        self.ensure_right_panel_terminals(cx);
        self.retain_right_panel_browsers();
        self.state.projects.retain(|p| p.id != project_id);
        self.state.deleted_project_ids.insert(project_id);
        self.hosts.ownership.projects.remove(&project_id);
        self.save_project_catalog(&host);
        self.save();
        if was_selected {
            self.workspace_queries_stale = true;
            if let Some(next) = self
                .state
                .projects
                .iter()
                .find(|project| self.state.project_is_open(project.id))
                .map(|project| project.id)
            {
                self.select_project(next, cx);
            } else {
                self.refresh_workspace_surfaces(cx);
            }
        }
        self.project_deletions.remove(&project_id);
        cx.notify();
    }

    // ── Hosts, catalogs, and CLI open requests ─────────────────────────────

    fn save_project_catalog(&mut self, key: &HostKey) {
        let Some(host) = self.hosts.get(key) else {
            return;
        };
        if let Some(events) = self.host_project_events.get_mut(key) {
            events.advance();
        }
        let projects = self
            .state
            .projects
            .iter()
            .filter(|project| self.hosts.ownership.projects.get(&project.id) == Some(key))
            .cloned()
            .collect::<Vec<_>>();
        if let Err(error) = host.store.save_projects(&projects) {
            self.show_toast(error.to_string());
        }
    }

    pub(super) fn register_host_events(&mut self, key: HostKey) {
        if self.host_project_events.contains_key(&key) {
            return;
        }
        let Some(host) = self.hosts.get(&key) else {
            return;
        };
        let generation = host.generation;
        let client = host.daemon.client();
        let open_rx = client.subscribe_open_workspace();
        let projects_rx = client.subscribe_projects_changed();
        self.host_project_events.insert(
            key.clone(),
            HostProjectEvents {
                host_generation: generation,
                catalog_generation: 0,
                changes: projects_rx,
            },
        );
        let tx = self.open_workspace_tx.clone();
        std::thread::Builder::new()
            .name("narel-host-open-workspace".into())
            .spawn(move || {
                for request in open_rx {
                    if tx.send((key.clone(), generation, request)).is_err() {
                        break;
                    }
                }
            })
            .ok();
    }

    pub(super) fn refresh_host_projects(&mut self, key: HostKey, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.get(&key) else {
            return;
        };
        let generation = host.generation;
        let daemon = host.daemon.clone();
        let Some(events) = self.host_project_events.get_mut(&key) else {
            return;
        };
        let catalog_generation = events.advance();
        let task = cx.background_executor().spawn(async move {
            waku_client::persistence::StateStore::remote(daemon).load_projects()
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if !this.host_project_events.get(&key).is_some_and(|events| {
                    events.host_generation == generation
                        && events.catalog_generation == catalog_generation
                }) {
                    return;
                }
                if let Ok(projects) = result {
                    this.apply_host_projects(key.clone(), projects, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn apply_host_projects(
        &mut self,
        key: HostKey,
        projects: Vec<Project>,
        cx: &mut Context<Self>,
    ) {
        if merge_host_catalog(&mut self.state, &mut self.hosts.ownership, &key, projects) {
            self.restore_selected_project_panels(cx);
            self.refresh_workspace_surfaces(cx);
            self.refresh_selected_branch_snapshot(cx);
        }
        self.save();
        cx.notify();
    }

    pub(super) fn restart_open_workspace_sync(&mut self) {
        // Give every connected host an event bridge. The frame-loop poller
        // drains both open requests and catalog revisions at 100ms.
        let keys = self
            .hosts
            .hosts
            .iter()
            .map(|host| host.key.clone())
            .collect::<Vec<_>>();
        for key in keys {
            self.register_host_events(key);
        }
    }

    pub(super) fn poll_host_events(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        let mut received = Vec::new();
        while let Ok((source_host, generation, request)) = self.open_workspace_events.try_recv() {
            if self
                .hosts
                .get(&source_host)
                .is_some_and(|host| host.generation == generation)
            {
                received.push((source_host, request));
            }
        }
        for (source_host, request) in received {
            self.activate_main_window(cx);
            let explicit_host = request
                .host
                .map(|spec| spec.trim().to_owned())
                .filter(|spec| !spec.is_empty());
            let pending = match explicit_host.as_deref() {
                Some(spec) if spec == waku_client::remote::LOCAL_CONNECTION_ID => {
                    PendingOpenRequest {
                        target: OpenWorkspaceTarget::Host(HostKey::Local),
                        path: request.path,
                        path_resolved: false,
                    }
                }
                Some(spec) => PendingOpenRequest {
                    target: OpenWorkspaceTarget::Spec(spec.to_owned()),
                    path: request.path,
                    path_resolved: false,
                },
                None => {
                    if request.path.is_none() && source_host == HostKey::Local {
                        continue;
                    }
                    PendingOpenRequest {
                        target: OpenWorkspaceTarget::Host(source_host),
                        path: request.path,
                        path_resolved: true,
                    }
                }
            };
            self.pending_open_requests.push(pending);
            changed = true;
        }
        if !self.pending_open_requests.is_empty() {
            if self.process_pending_open_requests(cx) {
                changed = true;
            }
        }
        let keys = self.host_project_events.keys().cloned().collect::<Vec<_>>();
        for key in keys {
            let changed_for_host = self
                .host_project_events
                .get(&key)
                .is_some_and(|events| events.changes.try_iter().last().is_some());
            if changed_for_host {
                self.refresh_host_projects(key, cx);
            }
        }
        if self.poll_gateway_events(cx) {
            changed = true;
        }
        changed
    }

    pub(super) fn process_pending_open_requests(&mut self, cx: &mut Context<Self>) -> bool {
        if self.pending_open_requests.is_empty() {
            return false;
        }
        let queued = std::mem::take(&mut self.pending_open_requests);
        let mut remaining = Vec::new();
        let mut changed = false;
        for mut req in queued {
            if let OpenWorkspaceTarget::Spec(spec) = &req.target {
                if !self.connections.startup_loaded {
                    remaining.push(req);
                    continue;
                }
                let Some(connection) = crate::daemon::resolve_connection_spec(
                    spec,
                    &self.connections.file.connections,
                ) else {
                    self.show_toast(format!("Unknown host: {spec}"));
                    self.activate_main_window(cx);
                    changed = true;
                    continue;
                };
                if connection.is_local() {
                    req.target = OpenWorkspaceTarget::Host(HostKey::Local);
                } else {
                    let key = HostKey::Connection(connection.id.clone());
                    if self.hosts.get(&key).is_none()
                        && !self.connections.pending.contains(&connection.id)
                        && !self.connections.is_replace_confirm_for(&connection.id)
                    {
                        self.open_connection(connection, cx);
                        changed = true;
                    }
                    req.target = OpenWorkspaceTarget::Host(key);
                }
            }
            let OpenWorkspaceTarget::Host(host_key) = &req.target else {
                unreachable!("Spec resolved or deferred above");
            };
            let Some(owner) = self.hosts.get(host_key) else {
                let still_connecting = match host_key {
                    HostKey::Local => false,
                    HostKey::Connection(id) => {
                        self.connections.pending.contains(id)
                            || self.connections.is_replace_confirm_for(id)
                    }
                };
                if still_connecting {
                    remaining.push(req);
                }
                continue;
            };
            let host_key = host_key.clone();
            let generation = owner.generation;
            match req.path {
                None => {
                    self.settings_page = None;
                    self.set_sidebar_host_collapsed(host_key, false, cx);
                    self.activate_main_window(cx);
                    changed = true;
                }
                Some(raw_path) if req.path_resolved => {
                    self.open_resolved_workspace_on_host(PathBuf::from(raw_path), host_key, cx);
                    changed = true;
                }
                Some(raw_path) => {
                    let workspace = waku_client::WorkspaceClient::for_daemon(owner.daemon.clone());
                    self.resolve_and_open_workspace_on_host(
                        host_key, generation, workspace, raw_path, cx,
                    );
                    changed = true;
                }
            }
        }
        remaining.extend(std::mem::take(&mut self.pending_open_requests));
        self.pending_open_requests = remaining;
        changed
    }

    fn resolve_and_open_workspace_on_host(
        &mut self,
        host: HostKey,
        generation: u64,
        workspace: waku_client::WorkspaceClient,
        raw_path: String,
        cx: &mut Context<Self>,
    ) {
        let task = cx
            .background_executor()
            .spawn(async move { workspace.resolve_path(raw_path) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(owner) = this.hosts.get(&host) else {
                    return;
                };
                if owner.generation != generation {
                    return;
                }
                match result {
                    Ok(resolved) => {
                        this.open_resolved_workspace_on_host(PathBuf::from(resolved), host, cx);
                        cx.notify();
                    }
                    Err(error) => {
                        this.show_toast(format!("{error:#}"));
                        this.activate_main_window(cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn open_resolved_workspace_on_host(
        &mut self,
        path: PathBuf,
        host: HostKey,
        cx: &mut Context<Self>,
    ) {
        self.settings_page = None;
        self.set_sidebar_host_collapsed(host.clone(), false, cx);
        self.add_project_path_on_host(path, host, cx);
        self.activate_main_window(cx);
        cx.notify();
    }

    pub(super) fn activate_main_window(&self, cx: &mut Context<Self>) {
        cx.defer(|cx| {
            if let Some(window) = cx.windows().into_iter().next() {
                let _ = window.update(cx, |_, window, cx| {
                    crate::platform::activate_main_window(window, cx);
                });
            } else {
                cx.activate(true);
            }
        });
    }

    pub(super) fn has_pending_open_requests_for_host(&self, host: &HostKey) -> bool {
        self.pending_open_requests
            .iter()
            .any(|req| matches!(&req.target, OpenWorkspaceTarget::Host(target) if target == host))
    }

    pub(super) fn drop_pending_open_requests_for_host(&mut self, host: &HostKey) {
        self.pending_open_requests.retain(
            |req| !matches!(&req.target, OpenWorkspaceTarget::Host(target) if target == host),
        );
    }

    pub(super) fn retarget_pending_open_requests(&mut self, from: &HostKey, to: &HostKey) -> bool {
        let mut retargeted = false;
        for req in &mut self.pending_open_requests {
            if matches!(&req.target, OpenWorkspaceTarget::Host(target) if target == from) {
                req.target = OpenWorkspaceTarget::Host(to.clone());
                retargeted = true;
            }
        }
        retargeted
    }

    // ── Panel visibility and geometry ──────────────────────────────────────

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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_terminal_primary_active() {
            self.focus_primary_workspace(window, cx);
        }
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
        _: &crate::ToggleFpsCounter,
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

    pub(super) fn begin_panel_slide(&self, from: f32, cx: &App) -> Option<motion::WidthTween> {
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
        self.save();
    }

    pub(super) fn capture_window_state(&mut self, window: &Window, cx: &App) {
        if !window.is_window_active() {
            return;
        }
        let previous = self.state.window_state;
        let display = window.display(cx).and_then(|display| display.uuid().ok());
        self.state.window_state = Some(match window.window_bounds() {
            gpui::WindowBounds::Fullscreen(restore) => {
                previous.unwrap_or_else(|| persisted_window_state(restore, false, display))
            }
            gpui::WindowBounds::Maximized(restore) => {
                persisted_window_state(restore, true, display)
            }
            gpui::WindowBounds::Windowed(bounds) if window.is_maximized() => PersistedWindowState {
                maximized: true,
                ..previous.unwrap_or_else(|| persisted_window_state(bounds, true, display))
            },
            gpui::WindowBounds::Windowed(bounds) => persisted_window_state(bounds, false, display),
        });
    }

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

    pub(super) fn effective_bottom_panel_height(&self, window: &Window) -> f32 {
        fitted_bottom_panel_height(
            f32::from(window.viewport_size().height) - PANEL_TOOLBAR_HEIGHT,
            self.bottom_panel_height,
        )
    }

    pub(super) fn begin_panel_resize(
        &mut self,
        target: PanelResizeTarget,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (sidebar_width, right_panel_width) = self.effective_panel_widths(window);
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
        event: &gpui::MouseMoveEvent,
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
        }
        cx.notify();
    }

    pub(super) fn finish_panel_resize(
        &mut self,
        event: &gpui::MouseUpEvent,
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

    pub(super) fn navigation_mouse_down(
        &mut self,
        _: &gpui::MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = cx;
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

pub(super) fn find_existing_project_on_host(
    projects: &[Project],
    ownership: &waku_client::hosts::HostOwnership,
    deleted_project_ids: &HashSet<Uuid>,
    project_deletions: &HashSet<Uuid>,
    host: &HostKey,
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

#[cfg(test)]
mod tests {
    use super::*;
    use waku_client::hosts::HostOwnership;

    #[test]
    fn catalog_refresh_keeps_live_panels_when_the_workspace_did_not_change() {
        let mut state = PersistedState::fresh("/repo".into());
        let mut owners = HostOwnership::default();
        owners.register_projects(&state);
        let selected = state.selected_project;
        let mut renamed = state.projects[0].clone();
        renamed.name = "Updated name".into();
        assert!(!merge_host_catalog(
            &mut state,
            &mut owners,
            &HostKey::Local,
            vec![renamed],
        ));
        assert_eq!(state.selected_project().unwrap().name, "Updated name");
        let remote = HostKey::Connection("ssh:remote".into());
        assert!(!merge_host_catalog(
            &mut state,
            &mut owners,
            &remote,
            vec![Project::from_path("/repo".into())],
        ));
        assert_eq!(state.selected_project, selected);
        // The same path on another host needs its own editor and terminal layout.
        assert!(merge_host_catalog(
            &mut state,
            &mut owners,
            &HostKey::Local,
            vec![],
        ));
        assert_eq!(owners.project(state.selected_project.unwrap()), remote);
    }

    #[test]
    fn late_catalog_cannot_reopen_a_removed_project() {
        let mut state = PersistedState::empty();
        let mut owners = HostOwnership::default();
        let removed = Project::from_path("/repo".into());
        state.deleted_project_ids.insert(removed.id);
        assert!(!merge_host_catalog(
            &mut state,
            &mut owners,
            &HostKey::Local,
            vec![removed],
        ));
        assert!(state.projects.is_empty());
        assert!(owners.projects.is_empty());
        assert_eq!(state.selected_project, None);
    }

    #[test]
    fn catalog_switches_layout_for_first_or_relocated_project() {
        let mut state = PersistedState::empty();
        let mut owners = HostOwnership::default();
        let mut project = Project::from_path("/old".into());
        for path in ["/old", "/new"] {
            project.path = path.into();
            assert!(merge_host_catalog(
                &mut state,
                &mut owners,
                &HostKey::Local,
                vec![project.clone()],
            ));
            assert_eq!(state.selected_project(), Some(&project));
        }
    }
}
