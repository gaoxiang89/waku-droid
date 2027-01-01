use super::*;
use gpui::EntityId;

/// The queue keeps this many notifications; older ones fall off the end.
const MAX_APP_NOTIFICATIONS: usize = 30;

/// Where an in-app notification points, so clicking it can jump there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppNotificationTarget {
    Terminal(EntityId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppNotificationKind {
    Terminal,
}

impl AppNotificationKind {
    pub(super) fn icon_path(self) -> &'static str {
        match self {
            Self::Terminal => "icons/terminal-square.svg",
        }
    }

    pub(super) fn color(self, theme: Theme) -> Hsla {
        match self {
            Self::Terminal => theme.text_secondary,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct AppNotification {
    pub(super) id: u64,
    pub(super) target: AppNotificationTarget,
    pub(super) kind: AppNotificationKind,
    pub(super) title: String,
    pub(super) body: String,
    pub(super) created_at_ms: u64,
}

/// The in-app notification queue. Newest first; a pending notification for
/// the same target and kind is replaced rather than stacked.
#[derive(Default)]
pub(super) struct AppNotificationQueue {
    items: Vec<AppNotification>,
    next_id: u64,
    // Dismissing or evicting an alert doesn't clear the terminal's attention flag.
    observed: HashSet<EntityId>,
    attention: HashMap<Uuid, HashMap<EntityId, WeakEntity<TerminalView>>>,
}

impl AppNotificationQueue {
    fn clear_attention(&mut self, project: Uuid, terminal: EntityId) -> bool {
        let Some(panes) = self.attention.get_mut(&project) else {
            return false;
        };
        let removed = panes.remove(&terminal).is_some();
        if panes.is_empty() {
            self.attention.remove(&project);
        }
        removed
    }

    pub(super) fn clear_attention_by_entity(&mut self, terminal: EntityId) -> bool {
        let mut removed = false;
        self.attention.retain(|_, panes| {
            if panes.remove(&terminal).is_some() {
                removed = true;
            }
            !panes.is_empty()
        });
        let before = self.items.len();
        self.items
            .retain(|item| item.target != AppNotificationTarget::Terminal(terminal));
        removed || self.items.len() != before
    }

    fn forget_terminal(&mut self, project: Uuid, terminal: EntityId) {
        self.observed.remove(&terminal);
        self.clear_attention(project, terminal);
        self.items
            .retain(|item| item.target != AppNotificationTarget::Terminal(terminal));
    }

    pub(super) fn push(
        &mut self,
        target: AppNotificationTarget,
        kind: AppNotificationKind,
        title: String,
        body: String,
    ) {
        let created_at_ms = unix_time_millis();
        if let Some(index) = self
            .items
            .iter()
            .position(|notification| notification.target == target && notification.kind == kind)
        {
            let mut notification = self.items.remove(index);
            notification.title = title;
            notification.body = body;
            notification.created_at_ms = created_at_ms;
            self.items.insert(0, notification);
        } else {
            self.next_id += 1;
            self.items.insert(
                0,
                AppNotification {
                    id: self.next_id,
                    target,
                    kind,
                    title,
                    body,
                    created_at_ms,
                },
            );
            self.items.truncate(MAX_APP_NOTIFICATIONS);
        }
    }

    pub(super) fn dismiss(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|notification| notification.id != id);
        before != self.items.len()
    }

    pub(super) fn clear(&mut self) -> bool {
        let before = self.items.len();
        self.items.clear();
        before != self.items.len()
    }

    pub(super) fn find(&self, id: u64) -> Option<&AppNotification> {
        self.items.iter().find(|notification| notification.id == id)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &AppNotification> {
        self.items.iter()
    }
}

#[derive(Clone)]
pub(super) struct AppNotificationRow {
    pub(super) id: u64,
    pub(super) kind: AppNotificationKind,
    pub(super) title: String,
    pub(super) body: String,
    pub(super) age: String,
    pub(super) focus: FocusHandle,
}

pub(super) fn notification_age(created_at_ms: u64) -> String {
    let seconds = unix_time_millis().saturating_sub(created_at_ms) / 1_000;
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 60 * 60 {
        format!("{}m", seconds / 60)
    } else {
        format!("{}h", seconds / 3_600)
    }
}

fn notification_group<'a>(
    terminal: EntityId,
    bottom: &'a [SplitGroup],
    parked_bottom: &'a HashMap<PanelScope, BottomPanelWorkspaceState>,
    right: &'a HashMap<Uuid, SplitGroup>,
    surfaces: &[RightPanelSurface],
    parked_right: &'a HashMap<PanelScope, RightPanelWorkspaceState>,
) -> Option<(Option<&'a PanelScope>, &'a SplitGroup)> {
    if let Some(group) = bottom.iter().find(|group| group.contains(terminal)) {
        return Some((None, group));
    }
    for (scope, state) in parked_bottom {
        if let Some(group) = state.groups.iter().find(|group| group.contains(terminal)) {
            return Some((Some(scope), group));
        }
    }
    // Right groups are shared across workspaces; only the tab strip owns the tab.
    let (&id, group) = right.iter().find(|(_, group)| group.contains(terminal))?;
    let tab = RightPanelSurface::Terminal(id);
    if surfaces.contains(&tab) {
        return Some((None, group));
    }
    parked_right.iter().find_map(|(scope, state)| {
        state
            .surfaces
            .contains(&tab)
            .then_some((Some(scope), group))
    })
}

#[derive(Debug, PartialEq, Eq)]
enum NotificationTab {
    Bottom(usize),
    Right(usize),
}

fn activate_notification_pane(
    terminal: EntityId,
    bottom: &mut [SplitGroup],
    right: &mut HashMap<Uuid, SplitGroup>,
    surfaces: &[RightPanelSurface],
) -> Option<NotificationTab> {
    for (index, group) in bottom.iter_mut().enumerate() {
        if group.contains(terminal) {
            group.set_active(terminal);
            return Some(NotificationTab::Bottom(index));
        }
    }
    for (index, surface) in surfaces.iter().enumerate() {
        if let Some(id) = surface.terminal_id()
            && let Some(group) = right.get_mut(&id)
            && group.contains(terminal)
        {
            group.set_active(terminal);
            return Some(NotificationTab::Right(index));
        }
    }
    None
}

impl Waku {
    pub(super) fn notification_terminal(
        &self,
        terminal: EntityId,
    ) -> Option<(Uuid, Entity<TerminalView>)> {
        let (scope, group) = notification_group(
            terminal,
            &self.bottom_panel_terminal_groups,
            &self.bottom_panel_workspace_states,
            &self.right_panel_terminal_groups,
            &self.right_panel_surfaces,
            &self.right_panel_workspace_states,
        )?;
        let project = match scope {
            None => self.selected_project()?,
            Some(scope) => self.state.projects.iter().find(|project| {
                project.path == scope.workspace
                    && self.hosts.ownership.project(project.id) == scope.host
            })?,
        };
        if self.project_deletions.contains(&project.id)
            || self.state.deleted_project_ids.contains(&project.id)
        {
            return None;
        }
        let pane = group
            .panes()
            .into_iter()
            .find(|pane| pane.entity_id() == terminal)?;
        Some((project.id, pane))
    }

    pub(super) fn project_attention_count(&self, project: Uuid, cx: &App) -> usize {
        self.app_notifications
            .attention
            .get(&project)
            .map_or(0, |panes| {
                panes
                    .values()
                    .filter_map(WeakEntity::upgrade)
                    .filter(|pane| {
                        let view = pane.read(cx);
                        view.needs_attention() && !view.exited()
                    })
                    .count()
            })
    }

    pub(super) fn push_app_notification(
        &mut self,
        target: AppNotificationTarget,
        kind: AppNotificationKind,
        title: String,
        body: String,
        cx: &mut Context<Self>,
    ) {
        let AppNotificationTarget::Terminal(terminal) = target;
        let Some((project, pane)) = self.notification_terminal(terminal) else {
            return;
        };
        let queue = &mut self.app_notifications;
        if queue.observed.insert(terminal) {
            cx.subscribe(
                &pane,
                move |this, _, _: &crate::terminal::TerminalFocused, cx| {
                    if this.app_notifications.clear_attention(project, terminal) {
                        this.sync_gateway_catalog(cx);
                        cx.notify();
                    }
                },
            )
            .detach();
            cx.observe_release(&pane, move |this, _, cx| {
                this.app_notifications.forget_terminal(project, terminal);
                cx.notify();
            })
            .detach();
        }
        queue
            .attention
            .entry(project)
            .or_default()
            .insert(terminal, pane.downgrade());
        let gateway_title = title.clone();
        let gateway_body = body.clone();
        queue.push(target, kind, title, body);
        self.notify_gateway_terminal_attention(terminal, &gateway_title, &gateway_body, cx);
        cx.notify();
    }

    pub(super) fn dismiss_app_notification(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.app_notifications.dismiss(id) {
            cx.notify();
        }
    }

    pub(super) fn clear_app_notifications(&mut self, cx: &mut Context<Self>) {
        if self.app_notifications.clear() {
            cx.notify();
        }
    }

    pub(super) fn open_app_notification(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(notification) = self.app_notifications.find(id) else {
            return;
        };
        let AppNotificationTarget::Terminal(terminal) = notification.target;
        let Some((project, _)) = self.notification_terminal(terminal) else {
            self.dismiss_app_notification(id, cx);
            return;
        };
        if self.state.selected_project != Some(project) {
            self.select_project(project, cx);
            if self.state.selected_project != Some(project) {
                return;
            }
        }

        if self.focus_workspace_terminal(terminal, cx) {
            self.dismiss_app_notification(id, cx);
        }
    }

    pub(super) fn focus_workspace_terminal(
        &mut self,
        terminal: EntityId,
        cx: &mut Context<Self>,
    ) -> bool {
        match activate_notification_pane(
            terminal,
            &mut self.bottom_panel_terminal_groups,
            &mut self.right_panel_terminal_groups,
            &self.right_panel_surfaces,
        ) {
            Some(NotificationTab::Bottom(index)) => {
                self.bottom_panel_active_group = Some(index);
                self.reveal_bottom_panel_tab(index);
                self.set_bottom_panel_visible(true, cx);
                self.right_panel_pending_terminal_focus = None;
            }
            Some(NotificationTab::Right(index)) => {
                // open_right_panel_surface always creates another terminal tab.
                self.set_bottom_panel_maximized(false, cx);
                self.bottom_panel_pending_terminal_focus = false;
                self.right_panel_active_surface = Some(index);
                self.right_panel_pending_tab_reveal = Some(index);
                self.right_panel_tabs_scroll_handle.scroll_to_item(index);
                self.set_right_panel_visible(true, cx);
            }
            None => return false,
        }
        self.right_panel_pending_browser_focus = None;
        cx.notify();
        true
    }

    pub(super) fn app_notification_count(&self) -> usize {
        self.app_notifications.items.len()
    }

    pub(super) fn app_notification_rows(&self, cx: &mut App) -> Vec<AppNotificationRow> {
        self.app_notifications
            .iter()
            .map(|notification| AppNotificationRow {
                id: notification.id,
                kind: notification.kind,
                title: notification.title.clone(),
                body: notification.body.clone(),
                age: notification_age(notification.created_at_ms),
                focus: self.transcript_control_focus(
                    format!("app-notification-row-{}", notification.id),
                    cx,
                ),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split_with_inactive_target(cx: &mut gpui::TestAppContext) -> (SplitGroup, EntityId) {
        let target = cx.update(|cx| TerminalView::inert_test_view_entity(cx));
        let other = cx.update(|cx| TerminalView::inert_test_view_entity(cx));
        let id = target.entity_id();
        let mut group = SplitGroup::single(target);
        assert!(group.split_pane(id, other, Axis::Horizontal));
        assert_ne!(group.active_pane, Some(id));
        (group, id)
    }

    #[gpui::test]
    fn parked_primary_notification_selects_exact_tab_and_pane(cx: &mut gpui::TestAppContext) {
        let (group, target) = split_with_inactive_target(cx);
        let scope = PanelScope {
            host: HostKey::Local,
            workspace: "other".into(),
        };
        let mut state = BottomPanelWorkspaceState::empty(false);
        state.groups.push(SplitGroup::single(
            cx.update(|cx| TerminalView::inert_test_view_entity(cx)),
        ));
        state.groups.push(group);
        let mut parked = HashMap::from([(scope.clone(), state)]);
        let mut right = HashMap::new();
        assert_eq!(
            notification_group(target, &[], &parked, &right, &[], &HashMap::new())
                .unwrap()
                .0,
            Some(&scope)
        );
        let mut restored = BottomPanelWorkspaceState::take_or_closed(&mut parked, &scope);
        assert_eq!(
            activate_notification_pane(target, &mut restored.groups, &mut right, &[]),
            Some(NotificationTab::Bottom(1))
        );
        assert_eq!(restored.groups[1].active_pane, Some(target));
    }

    #[gpui::test]
    fn parked_right_notification_requires_owning_surface_and_reuses_tab(
        cx: &mut gpui::TestAppContext,
    ) {
        let (group, target) = split_with_inactive_target(cx);
        let id = Uuid::new_v4();
        let mut right = HashMap::from([(id, group)]);
        let scope = PanelScope {
            host: HostKey::Connection("remote".into()),
            workspace: "other".into(),
        };
        let mut state = RightPanelWorkspaceState::empty(false);
        state.surfaces = vec![RightPanelSurface::Diff, RightPanelSurface::Terminal(id)];
        let mut parked = HashMap::new();
        assert!(notification_group(target, &[], &HashMap::new(), &right, &[], &parked).is_none());
        parked.insert(scope.clone(), state);
        assert_eq!(
            notification_group(target, &[], &HashMap::new(), &right, &[], &parked)
                .unwrap()
                .0,
            Some(&scope)
        );
        assert!(activate_notification_pane(target, &mut [], &mut right, &[]).is_none());
        let restored = RightPanelWorkspaceState::take_or_closed(&mut parked, &scope);
        assert_eq!(
            activate_notification_pane(target, &mut [], &mut right, &restored.surfaces),
            Some(NotificationTab::Right(1))
        );
        assert_eq!(right[&id].active_pane, Some(target));
    }

    #[gpui::test]
    fn dismissed_alert_keeps_attention_until_focus_or_release(cx: &mut gpui::TestAppContext) {
        let pane = cx.update(|cx| TerminalView::inert_test_view_entity(cx));
        let project = Uuid::new_v4();
        let terminal = pane.entity_id();
        let mut queue = AppNotificationQueue::default();
        queue
            .attention
            .entry(project)
            .or_default()
            .insert(terminal, pane.downgrade());
        let notify = |queue: &mut AppNotificationQueue| {
            queue.push(
                AppNotificationTarget::Terminal(terminal),
                AppNotificationKind::Terminal,
                String::new(),
                String::new(),
            )
        };
        notify(&mut queue);
        assert!(queue.clear());
        assert_eq!(queue.attention[&project].len(), 1);
        notify(&mut queue);
        queue.forget_terminal(project, terminal);
        assert!(queue.items.is_empty());
        assert!(queue.attention.is_empty());
    }

    #[test]
    fn same_target_and_kind_replaces_instead_of_stacking() {
        let terminal = EntityId::from(7u64);
        let mut queue = AppNotificationQueue::default();
        queue.push(
            AppNotificationTarget::Terminal(terminal),
            AppNotificationKind::Terminal,
            "first".to_owned(),
            "body".to_owned(),
        );
        queue.push(
            AppNotificationTarget::Terminal(terminal),
            AppNotificationKind::Terminal,
            "second".to_owned(),
            "body".to_owned(),
        );
        let titles: Vec<_> = queue.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(titles, vec!["second"]);
        assert_eq!(queue.iter().count(), 1);
    }

    #[test]
    fn newest_notification_lands_first() {
        let mut queue = AppNotificationQueue::default();
        queue.push(
            AppNotificationTarget::Terminal(EntityId::from(1u64)),
            AppNotificationKind::Terminal,
            "older".to_owned(),
            "body".to_owned(),
        );
        queue.push(
            AppNotificationTarget::Terminal(EntityId::from(2u64)),
            AppNotificationKind::Terminal,
            "newer".to_owned(),
            "body".to_owned(),
        );
        assert_eq!(queue.iter().next().map(|n| n.title.as_str()), Some("newer"));
    }

    #[test]
    fn queue_is_bounded() {
        let mut queue = AppNotificationQueue::default();
        for index in 0..(MAX_APP_NOTIFICATIONS + 5) {
            queue.push(
                AppNotificationTarget::Terminal(EntityId::from(index as u64)),
                AppNotificationKind::Terminal,
                "title".to_owned(),
                "body".to_owned(),
            );
        }
        assert_eq!(queue.iter().count(), MAX_APP_NOTIFICATIONS);
    }

    #[test]
    fn dismiss_and_clear_report_whether_anything_changed() {
        let mut queue = AppNotificationQueue::default();
        queue.push(
            AppNotificationTarget::Terminal(EntityId::from(7u64)),
            AppNotificationKind::Terminal,
            "first".to_owned(),
            "body".to_owned(),
        );
        assert!(!queue.dismiss(999));
        let id = queue.iter().next().unwrap().id;
        assert!(queue.dismiss(id));
        assert!(!queue.clear());
        queue.push(
            AppNotificationTarget::Terminal(EntityId::from(8u64)),
            AppNotificationKind::Terminal,
            "again".to_owned(),
            "body".to_owned(),
        );
        assert!(queue.clear());
        assert_eq!(queue.iter().count(), 0);
    }
}
