use super::*;

impl Waku {
    pub(super) fn reconnect_saved_hosts(&mut self, cx: &mut Context<Self>) {
        self.register_host_events(HostKey::Local);
        let mut connections = self.connections.file.connections.clone();
        if let Some(connection) = crate::daemon::startup_connection_from(&self.connections.file)
            && !connections.iter().any(|saved| saved.id == connection.id)
        {
            self.connections.file.upsert(connection.clone());
            connections.push(connection);
        }
        for connection in connections
            .into_iter()
            .filter(|connection| !connection.is_local())
        {
            self.open_connection_auto(connection, cx);
        }
        // The connection file can finish loading after the user has already
        // opened terminals or editors. Keep those live panels in place.
        if self.connections.pending.is_empty()
            && self.pending_open_requests.is_empty()
            && self.selected_project().is_none()
            && let Some(id) = self
                .state
                .projects
                .iter()
                .find(|project| self.state.project_is_open(project.id))
                .map(|project| project.id)
        {
            self.select_project(id, cx);
        }
    }

    pub(super) fn clear_host_workspace_caches_for(&mut self, removed_host: &HostKey) {
        self.branch_snapshots
            .retain(|scope| &scope.host != removed_host);
        if self
            .visible_branch_snapshot
            .as_ref()
            .is_some_and(|(scope, _)| &scope.host == removed_host)
        {
            self.visible_branch_snapshot = None;
        }
        self.git_graph_snapshots
            .retain(|scope| &scope.host != removed_host);
        if self
            .visible_git_graph
            .as_ref()
            .is_some_and(|(scope, _)| &scope.host == removed_host)
        {
            self.visible_git_graph = None;
        }
        self.git_graph_limits
            .retain(|scope, _| &scope.host != removed_host);
        self.git_commit_details
            .retain(|(scope, _)| &scope.host != removed_host);
        if self
            .git_graph_list_path
            .as_ref()
            .is_some_and(|scope| &scope.host == removed_host)
        {
            self.git_graph_list_path = None;
        }
        if self
            .git_graph_cursor
            .as_ref()
            .is_some_and(|(scope, _)| &scope.host == removed_host)
        {
            self.git_graph_cursor = None;
        }
        self.git_graph_ui.retain_host(|host| host != removed_host);
        self.working_trees
            .retain(|scope| &scope.host != removed_host);
    }

    pub(super) fn disconnect_host(&mut self, key: &HostKey, cx: &mut Context<Self>) {
        if *key == HostKey::Local || self.hosts.get(key).is_none() {
            return;
        }
        self.detach_host_terminals(key, cx);
        self.save();
        self.host_project_events.remove(key);
        let projects = self
            .state
            .projects
            .iter()
            .filter(|project| self.hosts.ownership.project(project.id) == *key)
            .map(|project| project.id)
            .collect::<HashSet<_>>();
        let was_selected = self
            .state
            .selected_project
            .is_some_and(|id| projects.contains(&id));
        if was_selected {
            self.state.selected_project = None;
        }
        self.right_panel_workspace_states
            .retain(|scope, _| &scope.host != key);
        self.bottom_panel_workspace_states
            .retain(|scope, _| &scope.host != key);
        self.state
            .projects
            .retain(|project| !projects.contains(&project.id));
        self.hosts.ownership.forget_host(key);
        let mut removed_hosts = Vec::new();
        let mut index = 0;
        while index < self.hosts.hosts.len() {
            if &self.hosts.hosts[index].key == key {
                removed_hosts.push(self.hosts.hosts.remove(index));
            } else {
                index += 1;
            }
        }
        if !removed_hosts.is_empty() {
            cx.background_executor()
                .spawn(async move { drop(removed_hosts) })
                .detach();
        }
        self.host_disconnected.remove(key);
        self.host_focuses.borrow_mut().remove(key);
        self.drop_pending_open_requests_for_host(key);
        self.collapsed_hosts.remove(key);
        self.save_sidebar_collapsed_state();
        self.clear_host_workspace_caches_for(key);
        if was_selected {
            let next = self
                .state
                .projects
                .iter()
                .find(|project| self.state.project_is_open(project.id))
                .map(|project| project.id);
            if let Some(id) = next {
                self.select_project(id, cx);
            } else {
                self.restore_selected_project_panels(cx);
                self.refresh_workspace_surfaces(cx);
            }
        } else {
            self.ensure_right_panel_terminals(cx);
            self.retain_right_panel_browsers();
        }
        self.sync_gateway_catalog(cx);
        cx.notify();
    }

    /// Replace a disconnected remote host entry when another connection path
    /// reaches the same daemon, preserving local selection and sidebar state.
    pub(super) fn replace_disconnected_host(
        &mut self,
        existing_key: &HostKey,
        host: waku_client::hosts::Host,
        projects: Vec<Project>,
        cx: &mut Context<Self>,
    ) {
        let new_key = host.key.clone();
        let selected_project_on_old = self
            .state
            .selected_project
            .filter(|id| self.hosts.ownership.project(*id) == *existing_key);
        let was_collapsed = self.collapsed_hosts.contains(existing_key);
        self.retarget_pending_open_requests(existing_key, &new_key);
        self.disconnect_host(existing_key, cx);
        self.hosts.hosts.push(host);
        self.register_host_events(new_key.clone());
        if was_collapsed {
            self.collapsed_hosts.insert(new_key.clone());
            self.save_sidebar_collapsed_state();
        }
        self.apply_host_projects(new_key.clone(), projects, cx);
        if let Some(project_id) = selected_project_on_old
            && self
                .state
                .projects
                .iter()
                .any(|project| project.id == project_id)
        {
            self.select_project(project_id, cx);
        }
        self.process_pending_open_requests(cx);
        self.sync_gateway_catalog(cx);
    }
}
