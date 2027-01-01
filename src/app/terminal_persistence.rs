//! Persist terminal identities and split layouts, never terminal processes.
use super::terminal_split::{SplitAxis, SplitMember};
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
enum SavedPane {
    Pane {
        id: Uuid,
        cwd: PathBuf,
    },
    Split {
        horizontal: bool,
        children: Vec<SavedPane>,
        flexes: Vec<f32>,
    },
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct SavedGroup {
    root: SavedPane,
    active: Option<Uuid>,
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct SavedWorkspace {
    scope: PanelScope,
    bottom: Vec<SavedGroup>,
    bottom_active: Option<usize>,
    bottom_visible: bool,
    #[serde(default)]
    bottom_maximized: bool,
    right: Vec<(Uuid, SavedGroup)>,
    right_active: Option<Uuid>,
    right_visible: bool,
}
#[derive(Default)]
pub(super) struct TerminalLayouts {
    saved: Vec<SavedWorkspace>,
    restored: HashSet<PanelScope>,
    pending: Option<(PanelScope, Uuid)>,
    last_bytes: Vec<u8>,
    writer: Option<crossbeam_channel::Sender<(Vec<u8>, Option<crossbeam_channel::Sender<()>>)>>,
    pub(super) loaded: bool,
}

impl TerminalLayouts {
    pub(super) fn ready(&self) -> bool {
        self.loaded && self.pending.is_none()
    }
}

fn layout_path() -> PathBuf {
    StateStore::default_path().with_file_name("terminal-layouts.json")
}

fn cwd_within_workspace(cwd: &Path, workspace: &Path) -> bool {
    if cwd == workspace {
        return true;
    }
    let Some(cwd_str) = cwd.to_str() else {
        return false;
    };
    let Some(ws_str) = workspace.to_str() else {
        return false;
    };
    let Some(cwd_parsed) = waku_protocol::lexical_path::parse(cwd_str).map(|p| p.normalized())
    else {
        return false;
    };
    let Some(ws_parsed) = waku_protocol::lexical_path::parse(ws_str).map(|p| p.normalized()) else {
        return false;
    };
    cwd_parsed.strip_prefix(&ws_parsed).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_layout_preserves_live_splits_active_tabs_and_host_ownership() {
        let scope = PanelScope {
            host: HostKey::Connection("work".into()),
            workspace: "/repo".into(),
        };
        let [a, b, dead, right, right_tab] = [(); 5].map(|_| Uuid::new_v4());
        let pane = |id| SavedPane::Pane {
            id,
            cwd: "/outside".into(),
        };
        let group = |id| SavedGroup {
            root: pane(id),
            active: Some(id),
        };
        let host = SavedWorkspace {
            scope: PanelScope {
                host: HostKey::Local,
                workspace: "/repo".into(),
            },
            bottom: vec![
                group(dead),
                SavedGroup {
                    root: SavedPane::Split {
                        horizontal: true,
                        children: vec![pane(a), pane(dead), pane(b)],
                        flexes: vec![2., 1., 3.],
                    },
                    active: Some(b),
                },
                group(a),
            ],
            bottom_active: Some(1),
            bottom_visible: true,
            bottom_maximized: true,
            right: vec![(right_tab, group(right))],
            right_active: Some(right_tab),
            right_visible: true,
        };
        let infos = [a, b, dead, right].map(|id| waku_protocol::TerminalInfo {
            session_id: id,
            runtime_id: id,
            exited: id == dead,
            cwd: "/repo".into(),
        });
        let remote = SavedWorkspace::remote(
            &scope,
            infos.to_vec(),
            vec![serde_json::to_value(&host).unwrap()],
            None,
            &HashSet::new(),
        )
        .unwrap();
        assert_eq!(remote.scope, scope);
        assert_eq!(remote.bottom.len(), 1);
        assert_eq!(remote.bottom_active, Some(0));
        assert!(remote.bottom_maximized);
        assert_eq!(remote.bottom[0].active, Some(b));
        assert!(
            matches!(&remote.bottom[0].root, SavedPane::Split {children, flexes, ..}
            if *children == vec![pane(a), pane(b)] && flexes == &[2., 3.])
        );
        assert_eq!(remote.right_active, Some(right_tab));
        assert_eq!(remote.right[0].1.active, Some(right));
        let mut legacy = infos.to_vec();
        legacy[1].cwd = "/repo/nested".into();
        let fallback =
            SavedWorkspace::remote(&scope, legacy, vec![], None, &HashSet::from([right])).unwrap();
        assert_eq!(fallback.bottom.len(), 1);
        assert_eq!(fallback.bottom[0].active, Some(a));
        assert!(
            SavedWorkspace::remote(
                &scope,
                infos.to_vec(),
                vec![serde_json::to_value(&host).unwrap()],
                Some(remote),
                &HashSet::from([a, b, right]),
            )
            .is_none()
        );
    }

    #[test]
    fn layout_keeps_hosts_ids_and_split_weights() {
        let id = Uuid::new_v4();
        let pane = SavedPane::Pane {
            id,
            cwd: PathBuf::from("/work/project"),
        };
        let split = SavedPane::Split {
            horizontal: true,
            children: vec![pane.clone(), pane],
            flexes: vec![1.0, 2.0],
        };
        assert!(split.valid(0));
        let decoded: SavedPane =
            serde_json::from_slice(&serde_json::to_vec(&split).unwrap()).unwrap();
        let SavedPane::Split {
            children, flexes, ..
        } = decoded
        else {
            panic!("split lost")
        };
        assert_eq!(flexes, vec![1.0, 2.0]);
        assert!(matches!(&children[0], SavedPane::Pane { id: saved, .. } if *saved == id));
        let local = PanelScope {
            host: HostKey::Local,
            workspace: PathBuf::from("/work/project"),
        };
        let remote = PanelScope {
            host: HostKey::Connection("ssh-host".into()),
            workspace: local.workspace.clone(),
        };
        assert_ne!(local, remote);
        assert_eq!(
            serde_json::from_slice::<PanelScope>(&serde_json::to_vec(&remote).unwrap()).unwrap(),
            remote
        );
    }
    #[test]
    fn saved_workspace_defaults_bottom_maximized_and_round_trips_it() {
        let scope = PanelScope {
            host: HostKey::Local,
            workspace: PathBuf::from("/work/project"),
        };
        let legacy = serde_json::json!({
            "scope": scope,
            "bottom": [],
            "bottom_active": null,
            "bottom_visible": true,
            "right": [],
            "right_active": null,
            "right_visible": false
        });
        let decoded: SavedWorkspace = serde_json::from_value(legacy).unwrap();
        assert!(!decoded.bottom_maximized);

        let maximized = SavedWorkspace {
            bottom_maximized: true,
            ..decoded
        };
        let round_tripped: SavedWorkspace =
            serde_json::from_slice(&serde_json::to_vec(&maximized).unwrap()).unwrap();
        assert!(round_tripped.bottom_maximized);
    }
    #[test]
    fn malformed_split_is_not_restored() {
        assert!(
            !SavedPane::Split {
                horizontal: true,
                children: vec![],
                flexes: vec![]
            }
            .valid(0)
        );
        assert!(
            !SavedPane::Split {
                horizontal: true,
                children: vec![SavedPane::Pane {
                    id: Uuid::nil(),
                    cwd: PathBuf::new()
                }],
                flexes: vec![0.0]
            }
            .valid(0)
        );
    }

    #[test]
    fn cwd_within_workspace_matches_root_and_subdirectories_without_prefix_bleed() {
        assert!(cwd_within_workspace(
            Path::new("/work/repo"),
            Path::new("/work/repo")
        ));
        assert!(cwd_within_workspace(
            Path::new("/work/repo/apps/web"),
            Path::new("/work/repo")
        ));
        assert!(!cwd_within_workspace(
            Path::new("/work/repo-other"),
            Path::new("/work/repo")
        ));
        assert!(cwd_within_workspace(
            Path::new(r"C:\work\repo\sub"),
            Path::new(r"c:/work/repo")
        ));
        assert!(!cwd_within_workspace(
            Path::new(r"C:\work\repo2"),
            Path::new(r"C:\work\repo")
        ));
    }
}

impl SavedPane {
    fn keep_live(&mut self, live: &mut HashSet<Uuid>) -> bool {
        match self {
            Self::Pane { id, .. } => live.remove(id),
            Self::Split {
                children, flexes, ..
            } => {
                let mut weights = std::mem::take(flexes).into_iter();
                children.retain_mut(|child| {
                    let weight = weights.next().unwrap();
                    if !child.keep_live(live) {
                        return false;
                    }
                    flexes.push(weight);
                    true
                });
                if children.is_empty() {
                    return false;
                }
                if children.len() == 1 {
                    *self = children.remove(0);
                }
                true
            }
        }
    }
}

impl SavedWorkspace {
    fn valid(&self) -> bool {
        self.bottom.iter().all(|g| g.root.valid(0))
            && self.right.iter().all(|(_, g)| g.root.valid(0))
    }

    fn remote(
        scope: &PanelScope,
        terminals: Vec<waku_protocol::TerminalInfo>,
        layouts: Vec<serde_json::Value>,
        saved: Option<Self>,
        occupied: &HashSet<Uuid>,
    ) -> Option<Self> {
        // With no surviving shells, retain this client's normal restart
        // behaviour, not a different desktop's stale panes.
        if !terminals.iter().any(|t| !t.exited) {
            return saved;
        }
        let mut available = terminals
            .into_iter()
            .filter(|t| {
                !t.exited && t.session_id == t.runtime_id && !occupied.contains(&t.session_id)
            })
            .collect::<Vec<_>>();
        let mut live = available
            .iter()
            .map(|t| t.session_id)
            .collect::<HashSet<_>>();
        let host_layout = layouts
            .into_iter()
            .filter_map(|value| serde_json::from_value::<Self>(value).ok())
            .find(|s| {
                s.scope.host == HostKey::Local && s.scope.workspace == scope.workspace && s.valid()
            });
        let mut result = Self {
            scope: scope.clone(),
            bottom: Vec::new(),
            bottom_active: None,
            bottom_visible: true,
            bottom_maximized: false,
            right: Vec::new(),
            right_active: None,
            right_visible: false,
        };
        // Pane IDs are authoritative even after a shell has changed directory.
        // Never respawn a dead pane from another desktop's saved layout.
        for mut layout in host_layout.into_iter().chain(saved) {
            let mut active = None;
            for (index, mut group) in layout.bottom.into_iter().enumerate() {
                if group.root.keep_live(&mut live) {
                    if layout.bottom_active == Some(index) {
                        active = Some(result.bottom.len());
                    }
                    result.bottom.push(group);
                }
            }
            result.bottom_active = active.or((!result.bottom.is_empty()).then_some(0));
            result.bottom_visible = layout.bottom_visible;
            result.bottom_maximized = layout.bottom_maximized;
            for (id, mut group) in layout.right.drain(..) {
                if !result.right.iter().any(|(other, _)| *other == id)
                    && group.root.keep_live(&mut live)
                {
                    result.right.push((id, group));
                }
            }
            result.right_active = layout
                .right_active
                .filter(|id| result.right.iter().any(|(other, _)| other == id))
                .or_else(|| result.right.first().map(|(id, _)| *id));
            result.right_visible = layout.right_visible;
            if !result.bottom.is_empty() || !result.right.is_empty() {
                return Some(result);
            }
        }
        // Older daemons and headless hosts only publish the original cwd.
        // Nested workspaces may be open in their own tab, so automatic
        // discovery is exact; the explicit restore command includes children.
        available.sort_by_key(|t| t.session_id);
        for terminal in available {
            if terminal.cwd == scope.workspace && live.remove(&terminal.session_id) {
                result.bottom.push(SavedGroup {
                    root: SavedPane::Pane {
                        id: terminal.session_id,
                        cwd: terminal.cwd,
                    },
                    active: Some(terminal.session_id),
                });
            }
        }
        result.bottom_active = Some(0);
        result.bottom_visible = true;
        (!result.bottom.is_empty()).then_some(result)
    }
}

impl SavedPane {
    fn capture(member: &SplitMember, cx: &App) -> Self {
        match member {
            SplitMember::Pane(pane) => {
                let pane = pane.read(cx);
                Self::Pane {
                    id: pane.persistent_id,
                    cwd: pane.working_directory().to_path_buf(),
                }
            }
            SplitMember::Axis(axis) => Self::Split {
                horizontal: axis.axis == gpui::Axis::Horizontal,
                children: axis.members.iter().map(|m| Self::capture(m, cx)).collect(),
                flexes: axis.flexes.clone(),
            },
        }
    }
    fn restore(&self, app: &Waku, bottom: bool, cx: &mut Context<Waku>) -> SplitMember {
        match self {
            Self::Pane { id, cwd } => SplitMember::Pane(if bottom {
                app.bottom_terminal_with_identity(cwd, Some(*id), cx)
            } else {
                app.right_terminal_with_identity(cwd, Some(*id), cx)
            }),
            Self::Split {
                horizontal,
                children,
                flexes,
            } => SplitMember::Axis(SplitAxis {
                axis: if *horizontal {
                    gpui::Axis::Horizontal
                } else {
                    gpui::Axis::Vertical
                },
                members: children
                    .iter()
                    .map(|p| p.restore(app, bottom, cx))
                    .collect(),
                flexes: flexes.clone(),
            }),
        }
    }
    fn valid(&self, depth: usize) -> bool {
        if depth > 4 {
            return false;
        }
        match self {
            Self::Pane { .. } => true,
            Self::Split {
                children, flexes, ..
            } => {
                !children.is_empty()
                    && children.len() <= 4
                    && children.len() == flexes.len()
                    && flexes.iter().all(|f| f.is_finite() && *f > 0.0)
                    && children.iter().all(|p| p.valid(depth + 1))
            }
        }
    }
}
impl SavedGroup {
    fn capture(group: &SplitGroup, cx: &App) -> Self {
        Self {
            root: SavedPane::capture(&group.root, cx),
            active: group.active_or_first().map(|p| p.read(cx).persistent_id),
        }
    }
    fn restore(&self, app: &Waku, bottom: bool, cx: &mut Context<Waku>) -> SplitGroup {
        let mut group = SplitGroup {
            root: self.root.restore(app, bottom, cx),
            active_pane: None,
        };
        group.active_pane = group
            .panes()
            .iter()
            .find(|p| Some(p.read(cx).persistent_id) == self.active)
            .map(|p| p.entity_id());
        group
    }
}

impl Waku {
    pub(super) fn detach_host_terminals(&mut self, host: &HostKey, cx: &App) {
        self.save_terminal_layouts(cx, None);
        if self
            .terminal_layouts
            .pending
            .as_ref()
            .is_some_and(|(scope, _)| &scope.host == host)
        {
            self.terminal_layouts.pending = None;
        }
        self.terminal_layouts
            .restored
            .retain(|scope| &scope.host != host);
    }
    pub(super) fn remove_workspace_terminal_layouts(&mut self, scope: &PanelScope) {
        if self
            .terminal_layouts
            .pending
            .as_ref()
            .is_some_and(|(pending, _)| pending == scope)
        {
            self.terminal_layouts.pending = None;
        }
        self.terminal_layouts.restored.remove(scope);
        self.terminal_layouts
            .saved
            .retain(|saved| &saved.scope != scope);
    }
    fn attached_terminal_ids(&self, cx: &App) -> HashSet<Uuid> {
        self.bottom_panel_workspace_states
            .values()
            .flat_map(|state| state.groups.iter())
            .chain(&self.bottom_panel_terminal_groups)
            .chain(self.right_panel_terminal_groups.values())
            .flat_map(SplitGroup::panes)
            .map(|pane| pane.read(cx).persistent_id)
            .collect()
    }

    pub(super) fn restore_detached_terminals(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.selected_panel_scope() else {
            return;
        };
        let daemon = self.selected_daemon().clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    daemon.client().request(
                        Uuid::nil(),
                        Uuid::nil(),
                        waku_client::Command::ListTerminals,
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.selected_panel_scope().as_ref() != Some(&scope) {
                    return;
                }
                match result {
                    Ok(waku_client::ResponsePayload::Terminals { terminals, .. }) => {
                        let mut known = this.attached_terminal_ids(cx);
                        for terminal in terminals {
                            if !cwd_within_workspace(&terminal.cwd, &scope.workspace)
                                || terminal.exited
                                || !known.insert(terminal.session_id)
                            {
                                continue;
                            }
                            let pane = this.bottom_terminal_with_identity(
                                &terminal.cwd,
                                Some(terminal.session_id),
                                cx,
                            );
                            this.bottom_panel_terminal_groups
                                .push(SplitGroup::single(pane));
                        }
                        if !this.bottom_panel_terminal_groups.is_empty() {
                            this.bottom_panel_active_group.get_or_insert(0);
                            this.bottom_panel_visible = true;
                        }
                    }
                    Err(error) => this.show_toast(error.to_string()),
                    _ => {}
                }
                this.state.bottom_panel_visible = this.bottom_panel_visible;
                this.state.right_panel_visible = this.right_panel_visible;
                this.save_terminal_layouts(cx, None);
                this.sync_gateway_catalog(cx);
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn start_terminal_persistence(&mut self, cx: &mut Context<Self>) {
        let (tx, rx) =
            crossbeam_channel::unbounded::<(Vec<u8>, Option<crossbeam_channel::Sender<()>>)>();
        self.terminal_layouts.writer = Some(tx);
        std::thread::spawn(move || {
            let path = layout_path();
            while let Ok((bytes, done)) = rx.recv() {
                let result = (|| -> std::io::Result<()> {
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let temp = path.with_extension("json.tmp");
                    std::fs::write(&temp, bytes)?;
                    std::fs::rename(temp, &path)
                })();
                if let Err(error) = result {
                    eprintln!("could not save terminal layouts: {error}");
                }
                if let Some(done) = done {
                    let _ = done.send(());
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async {
                    let bytes = std::fs::read(layout_path()).unwrap_or_default();
                    if bytes.len() > 2 * 1024 * 1024 {
                        return Vec::new();
                    }
                    serde_json::from_slice::<Vec<SavedWorkspace>>(&bytes)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(SavedWorkspace::valid)
                        .collect()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.terminal_layouts.saved = saved;
                this.terminal_layouts.loaded = true;
                this.restore_persistent_terminals(cx);
                cx.notify();
            });
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this
                    .update(cx, |this, cx| this.save_terminal_layouts(cx, None))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn restore_persistent_terminals(&mut self, cx: &mut Context<Self>) {
        self.terminal_layouts.pending = None;
        if !self.terminal_layouts.loaded {
            return;
        }
        let Some(scope) = self.selected_panel_scope() else {
            return;
        };
        if self.terminal_layouts.restored.contains(&scope) {
            return;
        }
        let saved = self
            .terminal_layouts
            .saved
            .iter()
            .find(|s| s.scope == scope)
            .cloned();
        let Some(host) = self.hosts.get(&scope.host) else {
            return;
        };
        if !host.daemon.is_remote() || !self.bottom_panel_terminal_groups.is_empty() {
            self.terminal_layouts.restored.insert(scope);
            if let Some(saved) = saved {
                self.apply_terminal_layout(saved, cx);
            }
            return;
        }

        let daemon = host.daemon.clone();
        let generation = Uuid::new_v4();
        self.terminal_layouts.pending = Some((scope.clone(), generation));
        let occupied = self.attached_terminal_ids(cx);
        let target = scope.clone();
        cx.spawn(async move |this, cx| {
            let layout = cx
                .background_executor()
                .spawn(async move {
                    match daemon.client().request(
                        Uuid::nil(),
                        Uuid::nil(),
                        waku_client::Command::ListTerminals,
                    ) {
                        Ok(waku_client::ResponsePayload::Terminals {
                            terminals,
                            local_layouts,
                        }) => SavedWorkspace::remote(
                            &target,
                            terminals,
                            local_layouts,
                            saved,
                            &occupied,
                        ),
                        _ => saved,
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.terminal_layouts.pending.as_ref().map(|(_, id)| *id) != Some(generation)
                    || this.selected_panel_scope().as_ref() != Some(&scope)
                {
                    return;
                }
                this.terminal_layouts.pending = None;
                this.terminal_layouts.restored.insert(scope);
                if let Some(layout) = layout {
                    this.apply_terminal_layout(layout, cx);
                    this.bottom_panel_pending_terminal_focus = true;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_terminal_layout(&mut self, saved: SavedWorkspace, cx: &mut Context<Self>) {
        if self.bottom_panel_terminal_groups.is_empty() {
            self.bottom_panel_terminal_groups = saved
                .bottom
                .iter()
                .map(|g| g.restore(self, true, cx))
                .collect();
            self.bottom_panel_active_group = saved
                .bottom_active
                .filter(|i| *i < self.bottom_panel_terminal_groups.len())
                .or((!self.bottom_panel_terminal_groups.is_empty()).then_some(0));
            self.bottom_panel_visible = saved.bottom_visible;
            self.bottom_panel_maximized =
                saved.bottom_maximized && !self.bottom_panel_terminal_groups.is_empty();
        }
        for (id, group) in &saved.right {
            if !self.right_panel_terminal_groups.contains_key(id) {
                let group = group.restore(self, false, cx);
                self.right_panel_terminal_groups.insert(*id, group);
                self.right_panel_surfaces
                    .push(RightPanelSurface::Terminal(*id));
            }
        }
        if let Some(id) = saved.right_active {
            self.right_panel_active_surface = self
                .right_panel_surfaces
                .iter()
                .position(|s| s.terminal_id() == Some(id));
        }
        if !saved.right.is_empty() {
            self.right_panel_visible = saved.right_visible;
        }
        self.state.bottom_panel_visible = self.bottom_panel_visible;
        self.state.right_panel_visible = self.right_panel_visible;
        self.sync_gateway_catalog(cx);
    }

    pub(super) fn save_terminal_layouts(
        &mut self,
        cx: &App,
        done: Option<crossbeam_channel::Sender<()>>,
    ) {
        if !self.terminal_layouts.loaded {
            if let Some(done) = done {
                let _ = done.send(());
            }
            return;
        }
        let active = self.selected_panel_scope();
        let scopes: HashSet<_> = self
            .bottom_panel_workspace_states
            .keys()
            .chain(self.right_panel_workspace_states.keys())
            .cloned()
            .chain(active.clone())
            .collect();
        let mut changed = false;
        for scope in scopes {
            // A host may still be reconnecting, or navigation may have
            // happened before the asynchronous load completed. Empty live
            // placeholders must not overwrite an unrestored disk layout.
            if !self.terminal_layouts.restored.contains(&scope) {
                continue;
            }
            let is_active = active.as_ref() == Some(&scope);
            let bottom = self.bottom_panel_workspace_states.get(&scope);
            let right = self.right_panel_workspace_states.get(&scope);
            let groups = if is_active {
                &self.bottom_panel_terminal_groups
            } else {
                bottom
                    .map(|s| &s.groups)
                    .unwrap_or(&self.bottom_panel_terminal_groups)
            };
            let surfaces = if is_active {
                self.right_panel_surfaces.as_slice()
            } else {
                right.map(|s| s.surfaces.as_slice()).unwrap_or(&[])
            };
            let right_index = if is_active {
                self.right_panel_active_surface
            } else {
                right.and_then(|s| s.active_surface)
            };
            let state = SavedWorkspace {
                scope: scope.clone(),
                bottom: if is_active || bottom.is_some() {
                    groups.iter().map(|g| SavedGroup::capture(g, cx)).collect()
                } else {
                    Vec::new()
                },
                bottom_active: if is_active {
                    self.bottom_panel_active_group
                } else {
                    bottom.and_then(|s| s.active_group)
                },
                bottom_visible: if is_active {
                    self.bottom_panel_visible
                } else {
                    bottom.is_some_and(|s| s.visible)
                },
                bottom_maximized: if is_active {
                    self.bottom_panel_maximized
                } else {
                    bottom.is_some_and(|s| s.maximized)
                },
                right: surfaces
                    .iter()
                    .filter_map(|s| s.terminal_id())
                    .filter_map(|id| {
                        self.right_panel_terminal_groups
                            .get(&id)
                            .map(|g| (id, SavedGroup::capture(g, cx)))
                    })
                    .collect(),
                right_active: right_index
                    .and_then(|i| surfaces.get(i))
                    .and_then(RightPanelSurface::terminal_id),
                right_visible: if is_active {
                    self.right_panel_visible
                } else {
                    right.is_some_and(|s| s.visible)
                },
            };
            if let Some(old) = self
                .terminal_layouts
                .saved
                .iter_mut()
                .find(|s| s.scope == scope)
            {
                if *old != state {
                    *old = state;
                    changed = true;
                }
            } else {
                self.terminal_layouts.saved.push(state);
                changed = true;
            }
        }
        if !changed && done.is_none() {
            return;
        }
        let bytes = serde_json::to_vec(&self.terminal_layouts.saved).unwrap_or_default();
        if bytes != self.terminal_layouts.last_bytes || done.is_some() {
            self.terminal_layouts.last_bytes = bytes.clone();
            if let Some(writer) = &self.terminal_layouts.writer {
                let _ = writer.send((bytes, done));
            }
        }
    }
}
