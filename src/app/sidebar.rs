use gpui::{KeyBinding, actions};

use super::*;

actions!(
    waku_sidebar,
    [
        CancelSessionRename,
        ConfirmSessionDelete,
        DismissSessionDelete
    ]
);

const SESSION_RENAME_PARENT_CONTEXT: &str = "SessionRename";
const SESSION_RENAME_FIELD_CONTEXT: &str = "SessionRename > TextInput";
const SESSION_DELETE_DIALOG_CONTEXT: &str = "SessionDeleteDialog";

/// Keep Escape inside the focused inline editor so it cancels the rename,
/// rather than falling through to the window-wide Stop action.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(
            "escape",
            CancelSessionRename,
            Some(SESSION_RENAME_FIELD_CONTEXT),
        ),
        KeyBinding::new(
            "secondary-enter",
            ConfirmSessionDelete,
            Some(SESSION_DELETE_DIALOG_CONTEXT),
        ),
        KeyBinding::new(
            "escape",
            DismissSessionDelete,
            Some(SESSION_DELETE_DIALOG_CONTEXT),
        ),
    ]);
}

/// The task whose destructive removal is awaiting explicit confirmation.
/// `row_focus` belongs to the menu handle's stable trigger, so cancellation can
/// return focus to the original virtualized row.
#[derive(Clone)]
pub(super) struct SessionDeleteConfirm {
    target: DeleteTarget,
    title: String,
    row_focus: FocusHandle,
}

#[derive(Clone, Copy)]
enum DeleteTarget {
    Session(Uuid),
    Project(Uuid),
}

/// Stable identity for a collapsible sidebar section under a host row.
/// `Projectless` is scoped to one host: its payload is the first member
/// session's projectless workspace id, which is unique per host.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum SidebarGroup {
    Project(Uuid),
    Projectless(Uuid),
}

impl SidebarGroup {
    fn element_key(self) -> SharedString {
        match self {
            Self::Project(project_id) => format!("project-{project_id}").into(),
            Self::Projectless(workspace_id) => format!("projectless-{workspace_id}").into(),
        }
    }

    fn persistence_key(self) -> String {
        match self {
            Self::Project(project_id) => format!("project:{project_id}"),
            Self::Projectless(workspace_id) => format!("projectless:{workspace_id}"),
        }
    }

    fn from_persistence_key(key: &str) -> Option<Self> {
        let (kind, id) = key.split_once(':')?;
        let id = Uuid::parse_str(id).ok()?;
        match kind {
            "project" => Some(Self::Project(id)),
            "projectless" => Some(Self::Projectless(id)),
            _ => None,
        }
    }

    fn mix_fingerprint(self, fingerprint: u64) -> u64 {
        match self {
            Self::Project(project_id) => mix_uuid(mix(fingerprint, 0x100), project_id),
            Self::Projectless(workspace_id) => mix_uuid(mix(fingerprint, 0x300), workspace_id),
        }
    }
}

pub(super) fn restore_collapsed_hosts(keys: &[String]) -> HashSet<waku_client::hosts::HostKey> {
    keys.iter()
        .filter_map(|key| {
            (key == "local")
                .then_some(waku_client::hosts::HostKey::Local)
                .or_else(|| {
                    key.strip_prefix("connection:")
                        .map(|id| waku_client::hosts::HostKey::Connection(id.to_owned()))
                })
        })
        .collect()
}

pub(super) fn restore_collapsed_groups(keys: &[String]) -> HashSet<SidebarGroup> {
    keys.iter()
        .filter_map(|key| SidebarGroup::from_persistence_key(key))
        .collect()
}

fn sidebar_host_persistence_key(host: &waku_client::hosts::HostKey) -> String {
    match host {
        waku_client::hosts::HostKey::Local => "local".to_owned(),
        waku_client::hosts::HostKey::Connection(id) => format!("connection:{id}"),
    }
}

fn sidebar_ordering_label(ordering: SidebarOrdering) -> String {
    match ordering {
        SidebarOrdering::Newest => tr!("sidebar.ordering_newest"),
        SidebarOrdering::Oldest => tr!("sidebar.ordering_oldest"),
    }
}

fn session_group_header(theme: &Theme) -> Div {
    div()
        .h(px(SIDEBAR_GROUP_HEADER_HEIGHT))
        .pl(px(SIDEBAR_GROUP_HEADER_INDENT))
        .pr(px(8.0))
        .flex()
        .items_center()
        .text_size(sp(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text_secondary)
}

fn append_sidebar_group_rows(
    rows: &mut Vec<SidebarRow>,
    group: SidebarGroup,
    sessions: &[Uuid],
    collapsed: bool,
    show_more: bool,
) {
    if sessions.is_empty() && !show_more {
        return;
    }

    rows.push(SidebarRow::Header(group));
    if !collapsed {
        rows.extend(sessions.iter().copied().map(SidebarRow::Session));
        if show_more {
            rows.push(SidebarRow::ShowMore(group));
        }
    }
    rows.push(SidebarRow::GroupSpacer);
}

fn updater_button_available_content(
    foreground: Hsla,
    label: SharedString,
    label_reveal: f32,
) -> Div {
    div()
        .relative()
        .size_full()
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .opacity(1.0 - label_reveal)
                .child(icon("icons/download.svg", 12.0, foreground)),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .whitespace_nowrap()
                .opacity(label_reveal)
                .child(label),
        )
}

/// Height of a session card plus the separation reserved beneath it in the
/// virtualized sidebar list. Keep the gap inside the list row so measured and
/// estimated heights stay identical for off-screen sessions. A session on its
/// own worktree adds a second line for that branch; every other session is a
/// single line because it shares the branch its project header already shows.
const SIDEBAR_SESSION_CARD_HEIGHT: f32 = 32.0;
const SIDEBAR_SESSION_DETAIL_CARD_HEIGHT: f32 = 51.0;
const SIDEBAR_SESSION_ROW_GAP: f32 = 1.0;
const SIDEBAR_SESSION_ROW_HEIGHT: f32 = SIDEBAR_SESSION_CARD_HEIGHT + SIDEBAR_SESSION_ROW_GAP;
const SIDEBAR_SESSION_DETAIL_ROW_HEIGHT: f32 =
    SIDEBAR_SESSION_DETAIL_CARD_HEIGHT + SIDEBAR_SESSION_ROW_GAP;
const SIDEBAR_NEW_TASK_BUTTON_HEIGHT: f32 = 34.0;
const SIDEBAR_SECTION_HEADER_HEIGHT: f32 = 28.0;
/// Host rows are section titles; every host after the first is preceded by a
/// hairline divider inside this gap.
pub(super) const SIDEBAR_HOST_ROW_HEIGHT: f32 = 36.0;
pub(super) const SIDEBAR_HOST_DIVIDER_GAP: f32 = 12.0;
const SIDEBAR_GROUP_HEADER_HEIGHT: f32 = 28.0;
const SIDEBAR_GROUP_HEADER_BOTTOM_GAP: f32 = 2.0;
const SIDEBAR_SHOW_MORE_ROW_HEIGHT: f32 = 30.0;
const SIDEBAR_GROUP_SPACER_HEIGHT: f32 = 10.0;
/// Indents a workspace header so its folder icon lines up with the host icon
/// above it (host row padding + chevron + gap).
const SIDEBAR_GROUP_HEADER_INDENT: f32 = 22.0;
/// The guide runs through the centre of the 14px folder icon.
const SIDEBAR_GROUP_GUIDE_X: f32 = SIDEBAR_GROUP_HEADER_INDENT + 7.0;
/// Session cards start right of the guide so their hover and selection fill
/// never covers it.
const SIDEBAR_SESSION_CARD_INSET: f32 = SIDEBAR_GROUP_GUIDE_X + 6.0;
/// Child text lines up with the workspace name (folder icon + gap).
const SIDEBAR_GROUP_CHILD_PADDING: f32 = SIDEBAR_GROUP_HEADER_INDENT + 14.0 + 5.0;
const SIDEBAR_PROJECT_RECENT_WINDOW_SECONDS: u64 = 3 * 24 * 60 * 60;
const SIDEBAR_PROJECT_REVEAL_BATCH: usize = 30;
const SIDEBAR_COMPACT_BRANCH_WIDTH: f32 = 240.0;

fn sidebar_omits_host_row(host_count: usize, host: &waku_client::hosts::HostKey) -> bool {
    host_count == 1 && *host == waku_client::hosts::HostKey::Local
}

fn sidebar_project_branch_visible(width: f32) -> bool {
    width >= SIDEBAR_COMPACT_BRANCH_WIDTH
}

/// Attention statuses use a recognizable glyph rather than a color-only dot.
/// Working and background states keep their existing spinner and hourglass.
fn sidebar_status_icon(status: SessionStatus) -> Option<&'static str> {
    match status {
        SessionStatus::Waiting => Some("icons/alert.svg"),
        SessionStatus::Failed => Some("icons/x.svg"),
        SessionStatus::Idle
        | SessionStatus::Connecting
        | SessionStatus::Working
        | SessionStatus::Background => None,
    }
}

fn sidebar_status_tooltip(status: SessionStatus) -> Option<String> {
    match status {
        SessionStatus::Waiting => Some(tr!("sidebar.status_waiting")),
        SessionStatus::Failed => Some(tr!("sidebar.status_failed")),
        _ => None,
    }
}

/// The session row's trailing time: how long the live turn has been working,
/// or how long ago the agent last replied. A session that has never replied
/// shows nothing.
pub(super) fn session_time_label(session: &AgentSession, now: u64) -> Option<String> {
    if session.status == SessionStatus::Background {
        return Some(tr!("sidebar.status_background"));
    }
    if session.is_busy()
        && let Some(turn) = session
            .turns
            .last()
            .filter(|turn| turn.status == TurnStatus::Running)
    {
        return Some(tr!(
            "sidebar.working",
            elapsed = format_working_elapsed(now.saturating_sub(turn.started_at))
        ));
    }
    session
        .last_reply_at
        .map(|last_reply_at| format_time_ago(now.saturating_sub(last_reply_at)))
}

/// Recency for sidebar ordering and date groups. A submitted turn promotes the
/// task immediately, while metadata edits such as a rename do not; a task with
/// no turns stays anchored to when it was created.
fn sidebar_session_timestamp(session: &AgentSession) -> u64 {
    session.last_reply_at.unwrap_or(session.created_at)
}

fn sort_sidebar_sessions(sessions: &mut Vec<&AgentSession>, ordering: SidebarOrdering) {
    match ordering {
        SidebarOrdering::Newest => {
            sessions.sort_by_key(|session| std::cmp::Reverse(sidebar_session_timestamp(session)))
        }
        SidebarOrdering::Oldest => {
            sessions.sort_by_key(|session| sidebar_session_timestamp(session))
        }
    }
}

fn prioritize_pinned_sessions(sessions: &mut [Uuid], pinned_sessions: &HashSet<Uuid>) {
    // Stable sorting keeps the requested timestamp order inside both partitions
    // without letting a pin in one project reorder the project groups themselves.
    sessions.sort_by_key(|session_id| std::cmp::Reverse(pinned_sessions.contains(session_id)));
}

fn sidebar_session_in_view(session: &AgentSession, show_archived: bool) -> bool {
    session.has_started() && session.archived == show_archived
}

fn nearest_active_session_in_project(sessions: &[AgentSession], project_id: Uuid) -> Option<Uuid> {
    sessions
        .iter()
        .filter(|session| {
            session.project_id == project_id && session.has_started() && !session.archived
        })
        .max_by_key(|session| sidebar_session_timestamp(session))
        .map(|session| session.id)
}

fn project_sidebar_groups(
    sessions: &[&AgentSession],
    projectless_project_ids: &HashSet<Uuid>,
) -> Vec<(SidebarGroup, Vec<Uuid>)> {
    let mut groups: Vec<(SidebarGroup, Vec<Uuid>)> = Vec::new();
    let mut indexes = HashMap::new();
    let mut projectless_workspace_id = None;
    let mut projectless_sessions = Vec::new();
    for session in sessions {
        if projectless_project_ids.contains(&session.project_id) {
            // One projectless group per host, keyed by the first member's
            // workspace id so hosts beside each other cannot collide.
            projectless_workspace_id.get_or_insert(session.project_id);
            projectless_sessions.push(session.id);
            continue;
        }
        let index = *indexes.entry(session.project_id).or_insert_with(|| {
            let index = groups.len();
            groups.push((SidebarGroup::Project(session.project_id), Vec::new()));
            index
        });
        groups[index].1.push(session.id);
    }
    if let Some(workspace_id) = projectless_workspace_id {
        groups.push((
            SidebarGroup::Projectless(workspace_id),
            projectless_sessions,
        ));
    }
    groups
}

fn visible_project_sessions(
    sessions: &[Uuid],
    session_timestamps: &HashMap<Uuid, u64>,
    pinned_sessions: &HashSet<Uuid>,
    recent_cutoff: u64,
    revealed_older_sessions: usize,
) -> (Vec<Uuid>, bool) {
    let mut visible = Vec::with_capacity(sessions.len());
    let mut older_seen = 0usize;
    for session_id in sessions {
        let recent = pinned_sessions.contains(session_id)
            || session_timestamps
                .get(session_id)
                .is_some_and(|timestamp| *timestamp >= recent_cutoff);
        if recent || older_seen < revealed_older_sessions {
            visible.push(*session_id);
        }
        if !recent {
            older_seen = older_seen.saturating_add(1);
        }
    }
    (visible, older_seen > revealed_older_sessions)
}

fn lexical_path_starts_with(path: &Path, root: &Path) -> bool {
    let path_text = path.to_string_lossy().replace('\\', "/");
    let root_text = root.to_string_lossy().replace('\\', "/");
    let (Some(parsed_path), Some(parsed_root)) = (
        waku_protocol::lexical_path::parse(&path_text),
        waku_protocol::lexical_path::parse(&root_text),
    ) else {
        return path.starts_with(root);
    };
    if parsed_root.segments.is_empty() {
        return false;
    }
    parsed_path.starts_with(&parsed_root)
}

fn sidebar_project_is_projectless(project: &Project, projectless_roots: &[PathBuf]) -> bool {
    project.is_projectless()
        || projectless_roots
            .iter()
            .any(|root| lexical_path_starts_with(&project.path, root))
}

pub(super) fn persisted_sidebar_branch_label(workspace: &SessionWorkspace) -> Option<&str> {
    match workspace {
        SessionWorkspace::Local => None,
        SessionWorkspace::NewWorktree { base_branch } => base_branch.as_deref(),
        SessionWorkspace::Worktree { branch, .. } => Some(branch.as_str()),
    }
    .filter(|branch| !branch.is_empty())
}

/// Compact "how long ago" for the sidebar: "just now", then one coarse unit —
/// "5m", "3h", "420d". Days are the largest unit so a glance still reads as a
/// count rather than a date.
pub(super) fn format_time_ago(seconds: u64) -> String {
    match seconds {
        0..=59 => tr!("sidebar.just_now"),
        60..=3_599 => tr!("sidebar.minutes_ago", count = seconds / 60),
        3_600..=86_399 => tr!("sidebar.hours_ago", count = seconds / 3_600),
        _ => tr!("sidebar.days_ago", count = seconds / 86_400),
    }
}

/// One row of the virtualized sidebar session history.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SidebarRow {
    Host(usize),
    /// Workspace group header.
    Header(SidebarGroup),
    /// A started session.
    Session(Uuid),
    /// Reveals the next batch of older sessions in a project section.
    ShowMore(SidebarGroup),
    /// Spacing between date groups.
    GroupSpacer,
}

fn sidebar_session_row_index(rows: &[SidebarRow], session_id: Uuid) -> Option<usize> {
    rows.iter()
        .position(|row| *row == SidebarRow::Session(session_id))
}

/// Fixed height of a sidebar row. `session_has_detail` reports whether a
/// session card carries the second (worktree branch) line.
fn sidebar_row_height(row: SidebarRow, session_has_detail: impl Fn(Uuid) -> bool) -> Pixels {
    px(match row {
        SidebarRow::Host(0) => SIDEBAR_HOST_ROW_HEIGHT,
        SidebarRow::Host(_) => SIDEBAR_HOST_DIVIDER_GAP + SIDEBAR_HOST_ROW_HEIGHT,
        SidebarRow::Header(_) => SIDEBAR_GROUP_HEADER_HEIGHT + SIDEBAR_GROUP_HEADER_BOTTOM_GAP,
        SidebarRow::Session(session_id) if session_has_detail(session_id) => {
            SIDEBAR_SESSION_DETAIL_ROW_HEIGHT
        }
        SidebarRow::Session(_) => SIDEBAR_SESSION_ROW_HEIGHT,
        SidebarRow::ShowMore(_) => SIDEBAR_SHOW_MORE_ROW_HEIGHT,
        SidebarRow::GroupSpacer => SIDEBAR_GROUP_SPACER_HEIGHT,
    })
}

fn sidebar_bottom_aligned_offset(
    rows: &[SidebarRow],
    target: usize,
    viewport_height: Pixels,
    session_has_detail: impl Fn(Uuid) -> bool,
) -> ListOffset {
    let mut item_ix = target;
    let mut height = sidebar_row_height(rows[target], &session_has_detail);
    while item_ix > 0 && height < viewport_height {
        item_ix -= 1;
        height += sidebar_row_height(rows[item_ix], &session_has_detail);
    }
    ListOffset {
        item_ix,
        offset_in_item: (height - viewport_height).max(Pixels::ZERO),
    }
}

fn reveal_sidebar_list_row(
    list: &ListState,
    rows: &[SidebarRow],
    index: usize,
    session_has_detail: impl Fn(Uuid) -> bool,
) {
    let viewport = list.viewport_bounds();
    if viewport.size.height <= Pixels::ZERO {
        return;
    }
    if let Some(item) = list.bounds_for_item(index) {
        if item.top() >= viewport.top() && item.bottom() <= viewport.bottom() {
            return;
        }
        list.scroll_to_reveal_item(index);
    } else if index <= list.logical_scroll_top().item_ix {
        list.scroll_to(ListOffset {
            item_ix: index,
            offset_in_item: Pixels::ZERO,
        });
    } else {
        // Off-screen rows have not necessarily been measured yet. Their
        // sidebar heights are fixed, so align a lower target to the viewport
        // bottom just like scrollIntoView({ block: "nearest" }).
        list.scroll_to(sidebar_bottom_aligned_offset(
            rows,
            index,
            viewport.size.height,
            session_has_detail,
        ));
    }
}

impl Waku {
    fn project_menu_items(&self, project_id: Uuid, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let archived = !self.state.project_is_open(project_id);
        let pending = self.project_deletions.contains(&project_id);
        let archive = cx.entity().downgrade();
        let delete = archive.clone();
        vec![
            MenuItem::new(
                tr!(if archived {
                    "project.restore"
                } else {
                    "project.archive"
                }),
                move |window, cx| {
                    let _ = archive.update(cx, |this, cx| {
                        if archived {
                            this.select_project(project_id, cx);
                        } else {
                            this.archive_project(project_id, window, cx);
                        }
                    });
                },
            )
            .icon(if archived {
                "icons/rotate-cw.svg"
            } else {
                "icons/archive.svg"
            })
            .disabled(pending),
            MenuItem::new(tr!("project.delete"), move |window, cx| {
                let _ = delete.update(cx, |this, cx| {
                    let Some(project) = this
                        .state
                        .projects
                        .iter()
                        .find(|project| project.id == project_id)
                    else {
                        return;
                    };
                    this.session_delete_confirm = Some(SessionDeleteConfirm {
                        target: DeleteTarget::Project(project_id),
                        title: project.display_name(),
                        row_focus: this.primary_workspace_focus(cx),
                    });
                    let focus = this.session_delete_cancel_focus.clone();
                    window.on_next_frame(move |window, _| {
                        window.on_next_frame(move |window, cx| window.focus(&focus, cx));
                    });
                    cx.notify();
                });
            })
            .icon("icons/trash.svg")
            .disabled(pending),
        ]
    }

    fn archived_project_menu_items(&self, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let weak = cx.entity().downgrade();
        let items = self
            .state
            .projects
            .iter()
            .filter(|project| !self.state.project_is_open(project.id))
            .map(|project| {
                let weak = weak.clone();
                let id = project.id;
                let host = self.hosts.for_project(id).name.clone();
                MenuItem::submenu_with_value(project.display_name(), host, move |cx| {
                    weak.update(cx, |this, cx| this.project_menu_items(id, cx))
                        .unwrap_or_default()
                })
            })
            .collect::<Vec<_>>();
        if items.is_empty() {
            vec![MenuItem::new(tr!("project.no_archived"), |_, _| {}).disabled(true)]
        } else {
            items
        }
    }

    pub(super) fn window_drag_region(
        &self,
        region: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        // Windows drags from the hit test, not from a mouse-move handler:
        // `DefWindowProc` moves the window once the region reports itself as
        // caption, and performs the user's configured double-click action.
        #[cfg(target_os = "windows")]
        let region = region.window_control_area(gpui::WindowControlArea::Drag);

        region
            .on_click(|event, window, _| {
                if event.click_count() == 2 {
                    crate::platform::titlebar_double_click(window);
                }
            })
            .on_mouse_down_out(cx.listener(|this, _, _, _| {
                this.header_drag_armed = false;
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.header_drag_armed = true;
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.header_drag_armed = false;
                }),
            )
            .on_mouse_move(cx.listener(|this, _, window, _| {
                if this.header_drag_armed {
                    this.header_drag_armed = false;
                    crate::platform::start_window_move(window);
                }
            }))
    }
    // ── Sidebar ────────────────────────────────────────────────────────────

    fn render_fps_counter(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let fps = self.fps_value;
        let dot = if fps == 0 {
            theme.text_ghost
        } else if fps >= 55 {
            theme.success
        } else if fps >= 30 {
            theme.warning
        } else {
            theme.danger
        };
        div()
            .flex_none()
            .h(px(26.0))
            .px(px(6.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(sp(12.5))
            .line_height(sp(0.0))
            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(dot))
            .child(
                div()
                    .text_color(theme.text_tertiary)
                    .font_family(crate::md::render::MONO_FAMILY)
                    .child(SharedString::from(format!("{fps} FPS"))),
            )
    }

    fn render_sidebar_toggle(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let focus = self.transcript_control_focus("toggle-sidebar", cx);
        let tooltip_label = if self.sidebar_visible {
            tr!("command_palette.hide_sidebar")
        } else {
            tr!("command_palette.show_sidebar")
        };
        div()
            .id("toggle-sidebar")
            .track_focus(&focus)
            .tab_index(0)
            .w(px(26.0))
            .h(px(26.0))
            .flex_none()
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .focus_visible(|style| {
                style
                    .bg(theme.overlay)
                    .border_1()
                    .border_color(theme.accent)
            })
            .hover(|element| element.bg(theme.overlay))
            .active(|element| element.bg(theme.overlay_strong))
            .child(icon("icons/panel-left.svg", 14.0, theme.text_tertiary))
            .tooltip(Tooltip::with_shortcut(
                tooltip_label,
                crate::platform::primary_shortcut("⌘B", "Ctrl+B"),
            ))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_sidebar(cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    this.toggle_sidebar(cx);
                    cx.stop_propagation();
                }
            }))
    }

    pub(super) fn render_history_button(
        &self,
        id: &'static str,
        icon_path: &'static str,
        enabled: bool,
        navigate_back: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let focus = self.transcript_control_focus(id, cx);
        div()
            .id(id)
            .track_focus(&focus)
            .tab_index(0)
            .tab_stop(enabled)
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .w(px(26.0))
            .h(px(26.0))
            .flex_none()
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .when(!enabled, |element| element.opacity(0.35))
            .when(enabled, |element| {
                element
                    .hover(|element| element.bg(theme.overlay))
                    .active(|element| element.bg(theme.overlay_strong))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        if navigate_back {
                            this.navigate_back_action(&NavigateBack, window, cx);
                        } else {
                            this.navigate_forward_action(&NavigateForward, window, cx);
                        }
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        if !event.keystroke.modifiers.modified()
                            && matches!(event.keystroke.key.as_str(), "enter" | "space")
                        {
                            if navigate_back {
                                this.navigate_back_action(&NavigateBack, window, cx);
                            } else {
                                this.navigate_forward_action(&NavigateForward, window, cx);
                            }
                            cx.stop_propagation();
                        }
                    }))
            })
            .child(icon(icon_path, 14.0, theme.text_tertiary))
    }

    fn render_sidebar_header_actions(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let menu = self.menu_handle("sidebar-options", cx);
        let menu_open = menu.is_open();
        let weak = cx.entity().downgrade();
        let ordering = self.state.sidebar_ordering;
        let show_archived = self.state.sidebar_show_archived;
        let options = dropdown_menu(
            div()
                .id("sidebar-options")
                .w(px(20.0))
                .h(px(20.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_default()
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .when(menu_open, |element| element.bg(theme.overlay_strong))
                .hover(|element| element.bg(theme.overlay))
                .active(|element| element.bg(theme.overlay_strong))
                .tooltip(Tooltip::text(tr!("sidebar.options")))
                .child(icon("icons/list-filter.svg", 14.0, theme.text_secondary)),
            "sidebar-options-menu",
            &menu,
            MenuAlign::BelowLeft,
            move |_| {
                let ordering_weak = weak.clone();
                let archive_view_weak = weak.clone();
                let workspaces_weak = weak.clone();
                vec![
                    MenuItem::submenu_with_value(
                        tr!("sidebar.ordering"),
                        sidebar_ordering_label(ordering),
                        move |_| {
                            let newest_weak = ordering_weak.clone();
                            let oldest_weak = ordering_weak.clone();
                            vec![
                                MenuItem::new(tr!("sidebar.ordering_newest"), move |_, cx| {
                                    let _ = newest_weak.update(cx, |this, cx| {
                                        this.set_sidebar_ordering(SidebarOrdering::Newest, cx);
                                    });
                                })
                                .selected(ordering == SidebarOrdering::Newest),
                                MenuItem::new(tr!("sidebar.ordering_oldest"), move |_, cx| {
                                    let _ = oldest_weak.update(cx, |this, cx| {
                                        this.set_sidebar_ordering(SidebarOrdering::Oldest, cx);
                                    });
                                })
                                .selected(ordering == SidebarOrdering::Oldest),
                            ]
                        },
                    ),
                    MenuItem::Separator,
                    MenuItem::new(
                        tr!(if show_archived {
                            "sidebar.show_active_tasks"
                        } else {
                            "sidebar.show_archived"
                        }),
                        move |_, cx| {
                            let _ = archive_view_weak.update(cx, |this, cx| {
                                this.set_sidebar_show_archived(!show_archived, cx);
                            });
                        },
                    )
                    .icon("icons/archive.svg")
                    .selected(show_archived),
                    MenuItem::submenu_with_value(
                        tr!("project.archived_workspaces"),
                        "",
                        move |cx| {
                            workspaces_weak
                                .update(cx, |this, cx| this.archived_project_menu_items(cx))
                                .unwrap_or_default()
                        },
                    ),
                ]
            },
        );
        let add_project = div()
            .id("add-project")
            .tab_index(0)
            .w(px(20.0))
            .h(px(22.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .hover(|element| element.bg(theme.overlay))
            .active(|element| element.bg(theme.overlay_strong))
            .tooltip(Tooltip::text(tr!("project.new_project")))
            .child(icon("icons/folder-new.svg", 14.0, theme.text_secondary))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.add_project(cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.add_project(cx);
                    cx.stop_propagation();
                }
            }));

        div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .child(options)
            .child(add_project)
    }

    fn render_header_search_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let focus = self.transcript_control_focus("sidebar-search", cx);
        div()
            .id("sidebar-search")
            .track_focus(&focus)
            .tab_index(0)
            .w(px(26.0))
            .h(px(26.0))
            .flex_none()
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .focus_visible(|style| {
                style
                    .bg(theme.overlay)
                    .border_1()
                    .border_color(theme.accent)
            })
            .hover(|element| element.bg(theme.overlay))
            .active(|element| element.bg(theme.overlay_strong))
            .child(icon("icons/search.svg", 14.0, theme.text_tertiary))
            .tooltip(Tooltip::with_shortcut(
                tr!("sidebar.search"),
                crate::platform::primary_shortcut("⌘K", "Ctrl+K"),
            ))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.toggle_command_palette_action(&ToggleCommandPalette, window, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    this.toggle_command_palette_action(&ToggleCommandPalette, window, cx);
                    cx.stop_propagation();
                }
            }))
    }

    fn render_header_new_session_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let focus = self.transcript_control_focus("header-new-session", cx);
        div()
            .id("header-new-session")
            .track_focus(&focus)
            .tab_index(0)
            .w(px(26.0))
            .h(px(26.0))
            .flex_none()
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .focus_visible(|style| {
                style
                    .bg(theme.overlay)
                    .border_1()
                    .border_color(theme.accent)
            })
            .hover(|element| element.bg(theme.overlay))
            .active(|element| element.bg(theme.overlay_strong))
            .child(icon("icons/plus.svg", 14.0, theme.text_tertiary))
            .tooltip(Tooltip::with_shortcut(
                tr!("menu.new_task"),
                crate::platform::primary_shortcut("⌘N", "Ctrl+N"),
            ))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.new_session_action(&NewSession, window, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    this.new_session_action(&NewSession, window, cx);
                    cx.stop_propagation();
                }
            }))
    }

    fn render_sidebar_new_task(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let focus = self.transcript_control_focus("conversation-new-session", cx);
        div()
            .id("conversation-new-session")
            .track_focus(&focus)
            .tab_index(0)
            .tab_stop(true)
            .w_full()
            .h(px(SIDEBAR_NEW_TASK_BUTTON_HEIGHT))
            .px(px(12.0))
            .flex_none()
            .rounded(px(8.0))
            .border_1()
            .border_color(theme.border_strong)
            .bg(theme.sidebar_item_background)
            .flex()
            .items_center()
            .gap(px(8.0))
            .cursor_default()
            .text_size(sp(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text)
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .hover(|element| element.bg(theme.overlay_strong))
            .active(|element| element.bg(theme.overlay))
            .tooltip(Tooltip::with_shortcut(
                tr!("menu.new_task"),
                crate::platform::primary_shortcut("⌘N", "Ctrl+N"),
            ))
            .child(icon("icons/plus.svg", 14.0, theme.text_secondary))
            .child(div().min_w_0().truncate().child(tr!("menu.new_task")))
            .on_click(cx.listener(|this, _, window, cx| {
                this.new_session_action(&NewSession, window, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.new_session_action(&NewSession, window, cx);
                    cx.stop_propagation();
                }
            }))
    }

    fn render_sidebar_top(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        div()
            .w_full()
            .pt(px(10.0))
            .pb(px(4.0))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(self.render_sidebar_new_task(cx))
            .child(
                div()
                    .w_full()
                    .h(px(SIDEBAR_SECTION_HEADER_HEIGHT))
                    .pl(px(4.0))
                    .pr(px(2.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(sp(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text_tertiary)
                            .child(tr!("usage.projects")),
                    )
                    .child(self.render_sidebar_header_actions(cx)),
            )
    }

    pub(super) fn start_available_update(&mut self, cx: &mut Context<Self>) {
        if self.updater_status != crate::updater::UpdateStatus::Available {
            return;
        }
        let started = cx
            .try_global::<crate::updater::UpdaterState>()
            .and_then(|state| state.0.as_ref())
            .is_some_and(|updater| updater.install_available_update());
        if started {
            self.updater_status = crate::updater::UpdateStatus::Updating;
            self.reset_updater_button_animation();
            cx.notify();
        }
    }

    fn render_updater_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let status = self.updater_status;
        if status == crate::updater::UpdateStatus::Idle {
            return None;
        }

        let theme = Theme::current(cx);
        let foreground = rgb(0xFFFFFF).into();
        let available = status == crate::updater::UpdateStatus::Available;
        let button = div()
            .id("sidebar-update")
            .track_focus(&self.updater_button_focus)
            .when(available, |button| button.tab_index(0))
            .w(px(UPDATER_BUTTON_COLLAPSED_WIDTH))
            .h(px(20.0))
            .flex_none()
            .overflow_hidden()
            .rounded_full()
            .relative()
            .cursor_default()
            .bg(theme.gauge)
            .text_color(foreground)
            .text_size(sp(12.5))
            .font_weight(FontWeight::MEDIUM)
            .when(available, |button| {
                button
                    .hover(|style| style.opacity(0.92))
                    .focus_visible(|style| style.border_1().border_color(rgb(0xFFFFFF)))
                    .active(|style| style.opacity(0.8))
                    .on_hover(cx.listener(|this, hovering: &bool, _, cx| {
                        this.set_updater_button_hovered(*hovering, cx);
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.start_available_update(cx);
                    }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.start_available_update(cx);
                            cx.stop_propagation();
                        }
                    }))
            });

        if !available {
            let indicator = motion::spin_slow(icon("icons/loader-circle.svg", 14.0, foreground));
            return Some(
                button
                    .tooltip(Tooltip::text(tr!("updater.updating")))
                    .child(
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(indicator),
                    )
                    .into_any_element(),
            );
        }

        let label: SharedString = tr_cow!("updater.update").into();
        let animation_generation = self.updater_button_animation_generation;
        if animation_generation == 0 {
            return Some(
                button
                    .child(updater_button_available_content(foreground, label, 0.0))
                    .into_any_element(),
            );
        }

        let from_width = self.updater_button_animation_from_width;
        let from_reveal = self.updater_button_animation_from_reveal;
        let target_width = if self.updater_button_expanded() {
            UPDATER_BUTTON_EXPANDED_WIDTH
        } else {
            UPDATER_BUTTON_COLLAPSED_WIDTH
        };
        let target_reveal = if self.updater_button_expanded() {
            1.0
        } else {
            0.0
        };
        let current_width = self.updater_button_width.clone();
        let current_reveal = self.updater_button_label_reveal.clone();

        Some(
            button
                .with_animation(
                    SharedString::from(format!("sidebar-updater-expand-{animation_generation}")),
                    Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
                    move |button, delta| {
                        let width = from_width + (target_width - from_width) * delta;
                        let reveal = from_reveal + (target_reveal - from_reveal) * delta;
                        current_width.set(width);
                        current_reveal.set(reveal);
                        button.w(px(width)).child(updater_button_available_content(
                            foreground,
                            label.clone(),
                            reveal,
                        ))
                    },
                )
                .into_any_element(),
        )
    }

    fn render_sidebar_footer(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        div()
            .flex_none()
            .h(px(40.0))
            .px(px(10.0))
            .flex()
            .items_center()
            .child(
                div()
                    .id("open-settings")
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .w(px(26.0))
                    .h(px(26.0))
                    .flex_none()
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_default()
                    .hover(|element| element.bg(theme.overlay))
                    .active(|element| element.bg(theme.overlay_strong))
                    .tooltip(Tooltip::text(tr_cow!("common.settings")))
                    .child(icon("icons/settings.svg", 14.0, theme.text_tertiary))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings_action(&OpenSettings, window, cx);
                    }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.open_settings_action(&OpenSettings, window, cx);
                            cx.stop_propagation();
                        }
                    })),
            )
            .when_some(self.render_remote_connection_chip(cx), |footer, chip| {
                footer.child(chip)
            })
            .child(div().flex_1())
            .when_some(self.render_updater_button(cx), |footer, button| {
                footer.child(button)
            })
    }

    /// Names the WSL or SSH host a remote window works on, and says so when
    /// the transport is down. Opens the Connections settings page.
    fn render_remote_connection_chip(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let name = self.remote_connection_name()?;
        let theme = Theme::current(cx);
        let disconnected = self.selected_host_disconnected();
        let label = if disconnected {
            SharedString::from(format!("{name} · {}", tr!("connections.reconnecting")))
        } else {
            name
        };
        Some(
            div()
                .id("remote-connection-chip")
                .tab_index(0)
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .ml(px(6.0))
                .h(px(24.0))
                .px(px(8.0))
                .min_w_0()
                .rounded(px(6.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_default()
                .text_size(sp(12.0))
                .text_color(if disconnected {
                    theme.warning
                } else {
                    theme.text_secondary
                })
                .hover(|element| element.bg(theme.overlay))
                .active(|element| element.bg(theme.overlay_strong))
                .child(icon(
                    if disconnected {
                        "icons/alert.svg"
                    } else {
                        "icons/server.svg"
                    },
                    12.0,
                    if disconnected {
                        theme.warning
                    } else {
                        theme.text_tertiary
                    },
                ))
                .child(div().truncate().child(label))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_settings_page(SettingsPage::Connections, cx);
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if !event.keystroke.modifiers.modified()
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        this.open_settings_page(SettingsPage::Connections, cx);
                        cx.stop_propagation();
                    }
                })),
        )
    }

    /// Resolve every ordinary local project's branch in one background pass.
    /// The render path only computes an allocation-free source fingerprint;
    /// collection building and daemon requests happen once when that moves.
    fn ensure_sidebar_branch_labels(&self, cx: &mut Context<Self>) {
        let mut fingerprint = 0xb4a7_c4e5_51de_ba11;
        for session in &self.state.sessions {
            if session.has_started() && matches!(&session.workspace, SessionWorkspace::Local) {
                fingerprint = mix_uuid(fingerprint, session.id);
                fingerprint = mix_uuid(fingerprint, session.project_id);
            }
        }
        for project in &self.state.projects {
            fingerprint = mix_uuid(fingerprint, project.id);
            fingerprint = mix(
                fingerprint,
                u64::from(self.state.project_is_open(project.id)),
            );
        }
        if self.sidebar_branch_scan_fingerprint.get() == Some(fingerprint) {
            return;
        }
        self.sidebar_branch_scan_fingerprint.set(Some(fingerprint));
        let generation = self.sidebar_branch_scan_generation.get().wrapping_add(1);
        self.sidebar_branch_scan_generation.set(generation);

        let local_project_ids = self
            .state
            .sessions
            .iter()
            .filter(|session| {
                session.has_started() && matches!(&session.workspace, SessionWorkspace::Local)
            })
            .map(|session| session.project_id)
            .collect::<HashSet<_>>();
        let projectless_roots = crate::projectless::workspace_roots();
        let paths = self
            .state
            .projects
            .iter()
            .filter(|project| local_project_ids.contains(&project.id))
            .filter(|project| self.state.project_is_open(project.id))
            .filter(|project| !sidebar_project_is_projectless(project, &projectless_roots))
            .map(|project| {
                (
                    project.id,
                    project.path.clone(),
                    self.daemon_for_project(project.id).clone(),
                )
            })
            .collect::<Vec<_>>();
        if paths.is_empty() {
            self.sidebar_branch_labels.borrow_mut().clear();
            return;
        }

        cx.spawn(async move |waku, cx| {
            let labels = cx
                .background_executor()
                .spawn(async move {
                    let mut labels = HashMap::new();
                    for (project_id, path, daemon) in paths {
                        let workspace = waku_client::WorkspaceClient::new(daemon.client());
                        let branch = match workspace.request(
                            waku_client::WorkspaceOperation::InspectBranches { cwd: path.clone() },
                        ) {
                            Ok(waku_client::WorkspaceResult::Branches {
                                snapshot: Some(snapshot),
                            }) => snapshot.display_branch().map(str::to_owned),
                            _ => None,
                        };
                        if let Some(branch) = branch {
                            labels.insert(project_id, branch);
                        }
                    }
                    labels
                })
                .await;
            let _ = waku.update(cx, |waku, cx| {
                if waku.sidebar_branch_scan_generation.get() != generation {
                    return;
                }
                *waku.sidebar_branch_labels.borrow_mut() = labels
                    .into_iter()
                    .map(|(id, branch)| (id, SharedString::from(branch)))
                    .collect();
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn cache_sidebar_branch_label(
        &self,
        host: &waku_client::hosts::HostKey,
        path: &Path,
        branch: Option<&str>,
    ) {
        let Some(project_id) = self
            .state
            .projects
            .iter()
            .find(|project| {
                project.path == path && &self.hosts.ownership.project(project.id) == host
            })
            .map(|project| project.id)
        else {
            return;
        };
        let mut labels = self.sidebar_branch_labels.borrow_mut();
        if let Some(branch) = branch.filter(|branch| !branch.is_empty()) {
            labels.insert(project_id, SharedString::from(branch.to_owned()));
        } else {
            labels.remove(&project_id);
        }
    }

    pub(super) fn render_sidebar(
        &self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        self.ensure_sidebar_branch_labels(cx);
        let is_resizing = self
            .panel_resize_drag
            .is_some_and(|drag| drag.target == PanelResizeTarget::Sidebar);

        let rows = self.sidebar_rows_cached(unix_time());
        self.sync_sidebar_rows(&rows);
        // Restored selection exists before ListState knows the viewport size.
        // Retry after the first layout so nearest-edge alignment has a height.
        if self.sidebar_list_state.viewport_bounds().size.height <= Pixels::ZERO
            && let Some(session_id) = self
                .pending_session_activation
                .map(|pending| pending.session_id)
                .or(self.state.selected_session)
        {
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = entity.update(cx, |this, cx| {
                    let selected_session = this
                        .pending_session_activation
                        .map(|pending| pending.session_id)
                        .or(this.state.selected_session);
                    if selected_session == Some(session_id) {
                        this.reveal_sidebar_session(session_id);
                        cx.notify();
                    }
                });
            });
        }
        let history_scrolled =
            self.sidebar_list_state.scroll_px_offset_for_scrollbar().y < px(-0.5);
        let entity = cx.entity().downgrade();

        div()
            .w(px(width))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(if is_resizing {
                theme.sidebar_drag_background
            } else {
                theme.sidebar
            })
            .child(
                div()
                    .flex_none()
                    .px(px(10.0))
                    .child(self.render_sidebar_top(cx)),
            )
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        div().px(px(10.0)).size_full().child(
                            list(
                                self.sidebar_list_state.clone(),
                                move |index, _window, cx| {
                                    entity
                                        .upgrade()
                                        .map(|entity| {
                                            entity.update(cx, |this, cx| {
                                                this.sidebar_row(index, &rows, width, cx)
                                            })
                                        })
                                        .unwrap_or_else(|| div().into_any_element())
                                },
                            )
                            .size_full(),
                        ),
                    )
                    .child(scrollbar::vertical(
                        &self.sidebar_list_state,
                        &self.sidebar_scrollbar,
                    ))
                    .when(history_scrolled, |scroll| {
                        scroll.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .w_full()
                                .h(px(1.0))
                                .bg(theme.border),
                        )
                    }),
            )
            .child(self.render_sidebar_footer(cx))
    }

    /// Un-collapse the host row and workspace group that own a session, so a
    /// selection made outside the sidebar (palette, task switcher) can still
    /// reveal its row in the host → workspace → session tree.
    pub(super) fn expand_sidebar_path_to_session(&mut self, session_id: Uuid) {
        let Some(session) = self
            .state
            .sessions
            .iter()
            .find(|session| session.id == session_id)
        else {
            return;
        };
        let mut changed = self
            .collapsed_hosts
            .remove(&self.hosts.ownership.session(session_id));
        let group = match self
            .state
            .projects
            .iter()
            .find(|project| project.id == session.project_id)
        {
            Some(project)
                if sidebar_project_is_projectless(
                    project,
                    &crate::projectless::workspace_roots(),
                ) =>
            {
                SidebarGroup::Projectless(session.project_id)
            }
            _ => SidebarGroup::Project(session.project_id),
        };
        changed |= self.sidebar_collapsed_groups.remove(&group);
        if changed {
            self.sidebar_rows_fingerprint.set(None);
            self.save_sidebar_collapsed_state();
        }
    }

    pub(super) fn save_sidebar_collapsed_state(&mut self) {
        self.state.sidebar_collapsed_hosts = self
            .collapsed_hosts
            .iter()
            .map(sidebar_host_persistence_key)
            .collect();
        self.state.sidebar_collapsed_hosts.sort();
        self.state.sidebar_collapsed_groups = self
            .sidebar_collapsed_groups
            .iter()
            .map(|group| group.persistence_key())
            .collect();
        self.state.sidebar_collapsed_groups.sort();
        self.save();
    }

    pub(super) fn set_sidebar_host_collapsed(
        &mut self,
        host: waku_client::hosts::HostKey,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = if collapsed {
            self.collapsed_hosts.insert(host)
        } else {
            self.collapsed_hosts.remove(&host)
        };
        if changed {
            self.sidebar_rows_fingerprint.set(None);
            self.save_sidebar_collapsed_state();
            cx.notify();
        }
    }

    pub(super) fn toggle_sidebar_host(
        &mut self,
        host: waku_client::hosts::HostKey,
        cx: &mut Context<Self>,
    ) {
        let collapsed = !self.collapsed_hosts.contains(&host);
        self.set_sidebar_host_collapsed(host, collapsed, cx);
    }

    /// Keep a newly selected task visible without disturbing the sidebar when
    /// its row is already fully inside the viewport.
    pub(super) fn reveal_sidebar_session(&self, session_id: Uuid) {
        let rows = self.sidebar_rows_cached(unix_time());
        self.sync_sidebar_rows(&rows);
        if let Some(index) = sidebar_session_row_index(&rows, session_id) {
            reveal_sidebar_list_row(&self.sidebar_list_state, &rows, index, |id| {
                self.sidebar_session_has_detail(id)
            });
        }
    }

    /// Whether a session card shows the second, worktree-branch line.
    fn sidebar_session_has_detail(&self, session_id: Uuid) -> bool {
        self.state
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .is_some_and(|session| persisted_sidebar_branch_label(&session.workspace).is_some())
    }

    /// The sidebar row snapshot, rebuilt only when its inputs move.
    ///
    /// The sidebar re-renders at pulse cadence whenever one of its session
    /// rows shows a working spinner, and rebuilding the snapshot sorts every
    /// started session — far too much per tick for values that move at most
    /// once per stream commit. The fingerprint is an allocation-free scan of
    /// exactly what [`Self::sidebar_rows`] reads: started sessions with their
    /// project and recency, the ordering preference, the collapsed-group set,
    /// and the moving project-recency boundary.
    fn sidebar_rows_cached(&self, now: u64) -> Rc<Vec<SidebarRow>> {
        let mut fingerprint = 0x51de_ba5e_5eed_c0de;
        fingerprint = mix(
            fingerprint,
            match self.state.sidebar_ordering {
                SidebarOrdering::Newest => 1,
                SidebarOrdering::Oldest => 2,
            },
        );
        fingerprint = mix(fingerprint, u64::from(self.state.sidebar_show_archived));
        fingerprint = mix(fingerprint, self.hosts.hosts.len() as u64);
        for (index, host) in self.hosts.hosts.iter().enumerate() {
            fingerprint = mix(fingerprint, host.generation);
            fingerprint = mix(fingerprint, index as u64);
            fingerprint = mix(
                fingerprint,
                u64::from(self.collapsed_hosts.contains(&host.key)),
            );
        }
        for session in &self.state.sessions {
            if !session.has_started() {
                continue;
            }
            fingerprint = mix_uuid(fingerprint, session.id);
            fingerprint = mix_uuid(fingerprint, session.project_id);
            fingerprint = mix(fingerprint, u64::from(session.pinned));
            fingerprint = mix(fingerprint, u64::from(session.archived));
            fingerprint = mix(fingerprint, sidebar_session_timestamp(session));
            fingerprint = mix(
                fingerprint,
                u64::from(
                    sidebar_session_timestamp(session)
                        >= now.saturating_sub(SIDEBAR_PROJECT_RECENT_WINDOW_SECONDS),
                ),
            );
        }
        for project in &self.state.projects {
            fingerprint = mix_uuid(fingerprint, project.id);
        }
        // A map has no stable iteration order; combine order-independently.
        let closed = self
            .state
            .closed_project_ids
            .iter()
            .fold(0u64, |hash, id| hash.wrapping_add(mix_uuid(0, *id)));
        fingerprint = mix(fingerprint, closed);
        let revealed = self
            .sidebar_project_reveal_counts
            .iter()
            .fold(0u64, |combined, (group, count)| {
                combined.wrapping_add(group.mix_fingerprint(*count as u64))
            });
        fingerprint = mix(
            mix(fingerprint, self.sidebar_project_reveal_counts.len() as u64),
            revealed,
        );
        // A set has no stable iteration order; combine order-independently.
        let collapsed = self
            .sidebar_collapsed_groups
            .iter()
            .fold(0u64, |combined, group| {
                combined.wrapping_add(group.mix_fingerprint(0))
            });
        fingerprint = mix(
            mix(fingerprint, self.sidebar_collapsed_groups.len() as u64),
            collapsed,
        );
        if self.sidebar_rows_fingerprint.get() != Some(fingerprint) {
            *self.sidebar_rows_snapshot.borrow_mut() = Rc::new(self.sidebar_rows(now));
            self.sidebar_rows_fingerprint.set(Some(fingerprint));
        }
        self.sidebar_rows_snapshot.borrow().clone()
    }

    /// Snapshot the session history as a flat list of lightweight rows in the
    /// fixed host → workspace → session hierarchy. Remote and multi-host
    /// windows keep their host rows; a lone local host goes straight to its
    /// workspace groups in first-seen order with projectless sessions last.
    fn sidebar_rows(&self, now: u64) -> Vec<SidebarRow> {
        let mut sorted_sessions = self
            .state
            .sessions
            .iter()
            .filter(|session| sidebar_session_in_view(session, self.state.sidebar_show_archived))
            .filter(|session| self.state.project_is_open(session.project_id))
            .collect::<Vec<_>>();
        sort_sidebar_sessions(&mut sorted_sessions, self.state.sidebar_ordering);

        let recent_cutoff = now.saturating_sub(SIDEBAR_PROJECT_RECENT_WINDOW_SECONDS);
        let session_timestamps = sorted_sessions
            .iter()
            .map(|session| (session.id, sidebar_session_timestamp(session)))
            .collect::<HashMap<_, _>>();
        let pinned_sessions = sorted_sessions
            .iter()
            .filter(|session| session.pinned && !session.archived)
            .map(|session| session.id)
            .collect::<HashSet<_>>();
        let projectless_roots = crate::projectless::workspace_roots();
        let projectless_project_ids = self
            .state
            .projects
            .iter()
            .filter(|project| sidebar_project_is_projectless(project, &projectless_roots))
            .map(|project| project.id)
            .collect::<HashSet<_>>();

        let mut rows = Vec::new();
        let omit_host_row = self
            .hosts
            .hosts
            .first()
            .is_some_and(|host| sidebar_omits_host_row(self.hosts.hosts.len(), &host.key));
        for (index, host) in self.hosts.hosts.iter().enumerate() {
            if !omit_host_row {
                rows.push(SidebarRow::Host(index));
                if self.collapsed_hosts.contains(&host.key) {
                    continue;
                }
            }
            let sessions = sorted_sessions
                .iter()
                .copied()
                .filter(|session| self.hosts.ownership.session(session.id) == host.key)
                .collect::<Vec<_>>();
            let mut groups = project_sidebar_groups(&sessions, &projectless_project_ids);
            for project in &self.state.projects {
                if !self.state.sidebar_show_archived
                    && self.state.project_is_open(project.id)
                    && self.hosts.ownership.project(project.id) == host.key
                    && !projectless_project_ids.contains(&project.id)
                    && !groups
                        .iter()
                        .any(|(group, _)| *group == SidebarGroup::Project(project.id))
                {
                    groups.push((SidebarGroup::Project(project.id), Vec::new()));
                }
            }
            for (_, sessions) in &mut groups {
                prioritize_pinned_sessions(sessions, &pinned_sessions);
            }
            for (group, sessions) in groups {
                let revealed = self
                    .sidebar_project_reveal_counts
                    .get(&group)
                    .copied()
                    .unwrap_or_default();
                let (visible, show_more) = visible_project_sessions(
                    &sessions,
                    &session_timestamps,
                    &pinned_sessions,
                    recent_cutoff,
                    revealed,
                );
                if visible.is_empty() && !show_more {
                    // A workspace with no visible sessions still shows its
                    // header so the hierarchy and its actions stay reachable.
                    rows.push(SidebarRow::Header(group));
                } else {
                    append_sidebar_group_rows(
                        &mut rows,
                        group,
                        &visible,
                        self.sidebar_collapsed_groups.contains(&group),
                        show_more,
                    );
                }
            }
        }
        rows
    }

    /// Keep the virtualized list in sync with the current row snapshot.
    /// Rows are cheap values, so only the minimal changed suffix is spliced,
    /// preserving scroll position and measured heights across unrelated churn
    /// (e.g. the active session's `updated_at` bumping on every stream tick).
    fn sync_sidebar_rows(&self, rows: &[SidebarRow]) {
        let mut cached = self.sidebar_row_cache.borrow_mut();
        if cached.as_slice() == rows {
            return;
        }
        let prefix = cached
            .iter()
            .zip(rows.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let old_count = cached.len();
        *cached = rows.to_vec();
        if old_count == 0 {
            self.sidebar_list_state
                .reset_with_uniform_height(rows.len(), px(SIDEBAR_SESSION_ROW_HEIGHT));
        } else {
            self.sidebar_list_state
                .splice(prefix..old_count, rows.len() - prefix);
            // Newly inserted rows have no measured height yet; give them the
            // uniform hint so the scrollbar keeps a correct total height.
            self.sidebar_list_state
                .clone()
                .with_uniform_item_height(px(SIDEBAR_SESSION_ROW_HEIGHT));
        }
    }

    fn sidebar_row(
        &self,
        index: usize,
        rows: &[SidebarRow],
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = rows.get(index) else {
            return div().into_any_element();
        };
        match *row {
            SidebarRow::Host(index) => self.render_sidebar_host(index, cx),
            SidebarRow::Header(group) => {
                let has_expanded_children = rows.get(index + 1).is_some_and(|row| {
                    matches!(row, SidebarRow::Session(_) | SidebarRow::ShowMore(_))
                });
                self.render_sidebar_group_header(
                    group,
                    has_expanded_children,
                    sidebar_project_branch_visible(width),
                    cx,
                )
                .into_any_element()
            }
            SidebarRow::Session(session_id) => self
                .render_sidebar_session_item(session_id, cx)
                .into_any_element(),
            SidebarRow::ShowMore(group) => {
                self.render_sidebar_show_more(group, cx).into_any_element()
            }
            SidebarRow::GroupSpacer => div()
                .w_full()
                .h(px(SIDEBAR_GROUP_SPACER_HEIGHT))
                .into_any_element(),
        }
    }

    fn render_sidebar_group_header(
        &self,
        group: SidebarGroup,
        has_expanded_children: bool,
        show_branch: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        let collapsed = self.sidebar_collapsed_groups.contains(&group);
        let group_key = group.element_key();
        let workspace_menu = self.menu_handle(format!("workspace-{group_key}"), cx);
        let keyboard_menu = workspace_menu.clone();
        let workspace_options = if let SidebarGroup::Project(project_id) = group {
            let menu = self.menu_handle(format!("workspace-options-{group_key}"), cx);
            let weak = cx.entity().downgrade();
            Some(dropdown_menu(
                div()
                    .id(SharedString::from(format!("workspace-options-{group_key}")))
                    .w(px(22.0))
                    .h(px(22.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.0))
                    .cursor_default()
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .hover(|style| style.bg(theme.overlay))
                    .tooltip(Tooltip::text(tr!("project.options")))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(icon("icons/ellipsis.svg", 14.0, theme.text_secondary)),
                SharedString::from(format!("workspace-options-menu-{group_key}")),
                &menu,
                MenuAlign::BelowRight,
                move |cx| {
                    weak.update(cx, |this, cx| this.project_menu_items(project_id, cx))
                        .unwrap_or_default()
                },
            ))
        } else {
            None
        };
        let group_name = SharedString::from(format!("sidebar-group-header-{group_key}"));
        let header_focus = self
            .sidebar_group_header_focuses
            .borrow_mut()
            .entry(group)
            .or_insert_with(|| cx.focus_handle())
            .clone();
        let folder_icon = if collapsed {
            "icons/folder.svg"
        } else {
            "icons/folder-open.svg"
        };
        let label = match group {
            SidebarGroup::Project(project_id) => self
                .state
                .projects
                .iter()
                .find(|project| project.id == project_id)
                .map(Project::display_name)
                .unwrap_or_else(|| tr!("project.no_project_name")),
            SidebarGroup::Projectless(_) => tr!("project.no_project_name"),
        };
        // The project's checked-out branch is shown once here instead of on
        // every session that shares it.
        let branch = match group {
            SidebarGroup::Project(project_id) => self
                .sidebar_branch_labels
                .borrow()
                .get(&project_id)
                .cloned(),
            SidebarGroup::Projectless(_) => None,
        };
        let tooltip = branch.as_ref().map_or_else(
            || label.clone(),
            |branch| format!("{label} · #{}", branch.as_ref()),
        );
        let empty = match group {
            SidebarGroup::Project(project_id) => !self.state.sessions.iter().any(|session| {
                session.project_id == project_id
                    && sidebar_session_in_view(session, self.state.sidebar_show_archived)
            }),
            SidebarGroup::Projectless(_) => false,
        };
        let active_terminal_project = self.is_terminal_primary_active()
            && matches!(
                group,
                SidebarGroup::Project(project_id) if self.state.selected_project == Some(project_id)
            );
        let label_color = if active_terminal_project {
            theme.text
        } else if empty {
            theme.text_tertiary
        } else {
            theme.text_secondary
        };
        let compose = {
            let compose_focus = self
                .sidebar_group_compose_focuses
                .borrow_mut()
                .entry(group)
                .or_insert_with(|| cx.focus_handle())
                .clone();
            div()
                .w(px(20.0))
                .h(px(22.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_end()
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "sidebar-group-compose-{group_key}"
                        )))
                        .track_focus(&compose_focus)
                        .tab_index(0)
                        .tab_stop(true)
                        .w_0()
                        .h(px(22.0))
                        .overflow_hidden()
                        .rounded(px(4.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_default()
                        .opacity(0.0)
                        .group_hover(group_name.clone(), |style| style.w(px(20.0)).opacity(1.0))
                        .focus_visible(|style| {
                            style
                                .w(px(20.0))
                                .opacity(1.0)
                                .border_1()
                                .border_color(theme.accent)
                        })
                        .hover(|style| style.bg(theme.overlay))
                        .active(|style| style.bg(theme.overlay_strong))
                        .tooltip(Tooltip::text(tr!("menu.new_task")))
                        .child(icon("icons/compose.svg", 14.0, theme.text_secondary))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.open_new_task_for_sidebar_group(group, window, cx);
                        }))
                        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                this.open_new_task_for_sidebar_group(group, window, cx);
                                cx.stop_propagation();
                            }
                        })),
                )
        };

        let header = session_group_header(&theme)
            .id(SharedString::from(format!(
                "sidebar-group-toggle-{group_key}"
            )))
            .track_focus(&header_focus)
            .tab_index(0)
            .tab_group()
            .tab_stop(true)
            .group(group_name)
            .relative()
            .w_full()
            .rounded(px(6.0))
            .cursor_default()
            .when(active_terminal_project, |style| {
                style.bg(theme.sidebar_item_background)
            })
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .hover(|style| style.bg(theme.sidebar_item_background))
            .active(|style| style.bg(theme.overlay_strong))
            .tooltip(Tooltip::text(tooltip))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(icon(folder_icon, 14.0, label_color))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .text_color(label_color)
                            .child(div().min_w_0().truncate().child(label)),
                    )
                    .child(div().flex_1())
                    .when_some(branch.filter(|_| show_branch), |element, branch| {
                        element.child(
                            div()
                                .flex_none()
                                .max_w(px(96.0))
                                .truncate()
                                .text_size(sp(12.0))
                                .font_weight(FontWeight::NORMAL)
                                .text_color(theme.text_ghost)
                                .child(branch),
                        )
                    }),
            )
            .child(compose)
            .when_some(workspace_options, |element, options| element.child(options))
            .when(has_expanded_children, |element| {
                element.child(
                    div()
                        .absolute()
                        .left(px(SIDEBAR_GROUP_GUIDE_X))
                        .top(px(19.0))
                        .bottom(px(-2.0))
                        .w(px(1.0))
                        .bg(theme.border),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.activate_or_toggle_sidebar_group(group, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "f10"
                    && event.keystroke.modifiers.shift
                    && matches!(group, SidebarGroup::Project(_))
                {
                    keyboard_menu.open_context_menu(window, cx);
                    cx.stop_propagation();
                    return;
                }
                match event.keystroke.key.as_str() {
                    "enter" | "space" => {
                        this.activate_or_toggle_sidebar_group(group, cx);
                        cx.stop_propagation();
                    }
                    "left" if !collapsed => {
                        this.set_sidebar_group_collapsed(group, true, cx);
                        cx.stop_propagation();
                    }
                    "right" if collapsed => {
                        this.set_sidebar_group_collapsed(group, false, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }));

        let header = if let SidebarGroup::Project(project_id) = group {
            let weak = cx.entity().downgrade();
            context_menu(
                div().w_full().child(header),
                SharedString::from(format!("workspace-menu-{group_key}")),
                &workspace_menu,
                move |cx| {
                    weak.update(cx, |this, cx| this.project_menu_items(project_id, cx))
                        .unwrap_or_default()
                },
            )
        } else {
            header.into_any_element()
        };
        div()
            .w_full()
            .pb(px(SIDEBAR_GROUP_HEADER_BOTTOM_GAP))
            .child(header)
    }

    fn open_new_task_for_sidebar_group(
        &mut self,
        group: SidebarGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_page = None;
        self.show_chat_surface(true, cx);
        match group {
            SidebarGroup::Project(project_id) => self.select_project(project_id, cx),
            SidebarGroup::Projectless(project_id) => {
                self.create_projectless_session_on_host(
                    self.hosts.ownership.project(project_id),
                    cx,
                );
            }
        }
        let focus = self.composer_focus(cx);
        window.focus(&focus, cx);
    }

    fn render_sidebar_show_more(&self, group: SidebarGroup, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let group_key = group.element_key();
        let focus = self
            .sidebar_show_more_focuses
            .borrow_mut()
            .entry(group)
            .or_insert_with(|| cx.focus_handle())
            .clone();
        let button = div()
            .id(SharedString::from(format!("sidebar-show-more-{group_key}")))
            .track_focus(&focus)
            .tab_index(0)
            .tab_stop(true)
            .flex_none()
            .cursor_default()
            .text_size(sp(12.5))
            .text_color(theme.text_tertiary)
            .focus_visible(|style| style.text_color(theme.text))
            .hover(|style| style.text_color(theme.text))
            .child(tr!("sidebar.show_more"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.show_more_project_sessions(group, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.show_more_project_sessions(group, cx);
                    cx.stop_propagation();
                }
            }));

        div()
            .relative()
            .w_full()
            .h(px(SIDEBAR_SHOW_MORE_ROW_HEIGHT))
            .pl(px(SIDEBAR_GROUP_CHILD_PADDING))
            .flex()
            .items_center()
            .child(button)
            .child(
                div()
                    .absolute()
                    .left(px(SIDEBAR_GROUP_GUIDE_X))
                    .top_0()
                    .w(px(SIDEBAR_GROUP_CHILD_PADDING
                        - SIDEBAR_GROUP_GUIDE_X
                        - 4.0))
                    .h(px(15.0))
                    .border_l_1()
                    .border_b_1()
                    .rounded_bl(px(4.0))
                    .border_color(theme.border),
            )
    }

    fn show_more_project_sessions(&mut self, group: SidebarGroup, cx: &mut Context<Self>) {
        let revealed = self.sidebar_project_reveal_counts.entry(group).or_default();
        *revealed = revealed.saturating_add(SIDEBAR_PROJECT_REVEAL_BATCH);
        self.sidebar_rows_fingerprint.set(None);
        cx.notify();
    }

    fn activate_or_toggle_sidebar_group(&mut self, group: SidebarGroup, cx: &mut Context<Self>) {
        if let SidebarGroup::Project(project_id) = group
            && self.is_terminal_primary_active()
            && self.state.selected_project != Some(project_id)
        {
            self.select_project(project_id, cx);
            return;
        }
        self.toggle_sidebar_group(group, cx);
    }

    fn toggle_sidebar_group(&mut self, group: SidebarGroup, cx: &mut Context<Self>) {
        let collapsed = !self.sidebar_collapsed_groups.contains(&group);
        self.set_sidebar_group_collapsed(group, collapsed, cx);
    }

    pub(super) fn collapse_all_sidebar_groups(&mut self, cx: &mut Context<Self>) {
        let groups = self
            .sidebar_rows_cached(unix_time())
            .iter()
            .filter_map(|row| match row {
                SidebarRow::Header(group) => Some(*group),
                _ => None,
            })
            .collect::<Vec<_>>();
        let mut collapse_changed = false;
        let mut reveal_changed = false;
        for group in groups {
            collapse_changed |= self.sidebar_collapsed_groups.insert(group);
            reveal_changed |= self.sidebar_project_reveal_counts.remove(&group).is_some();
        }
        if collapse_changed || reveal_changed {
            self.sidebar_rows_fingerprint.set(None);
            if collapse_changed {
                self.save_sidebar_collapsed_state();
            }
            cx.notify();
        }
    }

    fn set_sidebar_group_collapsed(
        &mut self,
        group: SidebarGroup,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        let collapse_changed = if collapsed {
            self.sidebar_collapsed_groups.insert(group)
        } else {
            self.sidebar_collapsed_groups.remove(&group)
        };
        let reveal_reset = collapsed && self.sidebar_project_reveal_counts.remove(&group).is_some();
        if collapse_changed || reveal_reset {
            self.sidebar_rows_fingerprint.set(None);
            if collapse_changed {
                self.save_sidebar_collapsed_state();
            }
            cx.notify();
        }
    }

    fn set_sidebar_show_archived(&mut self, show_archived: bool, cx: &mut Context<Self>) {
        if self.state.sidebar_show_archived == show_archived {
            return;
        }
        self.state.sidebar_show_archived = show_archived;
        self.sidebar_rows_fingerprint.set(None);
        self.sidebar_list_state.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: Pixels::ZERO,
        });
        self.save();
        cx.notify();
    }

    fn set_session_pinned(&mut self, session_id: Uuid, pinned: bool, cx: &mut Context<Self>) {
        if !self
            .state
            .session_mut(session_id)
            .is_some_and(|session| session.set_pinned(pinned))
        {
            return;
        }
        self.sidebar_rows_fingerprint.set(None);
        self.save();
        cx.notify();
    }

    fn set_session_archived(&mut self, session_id: Uuid, archived: bool, cx: &mut Context<Self>) {
        let Some(session) = self
            .state
            .sessions
            .iter()
            .find(|session| session.id == session_id)
        else {
            return;
        };
        if session.archived == archived {
            return;
        }
        let project_id = session.project_id;
        if archived && !self.state.sidebar_show_archived {
            if self.state.selected_session == Some(session_id)
                && let Some(focused_side) = self.chat_split.as_ref().map(|split| split.focused_side)
            {
                self.close_chat_pane(focused_side, cx);
            } else if self
                .chat_split
                .as_ref()
                .is_some_and(|split| split.session_id == session_id)
            {
                self.discard_unfocused_chat_pane(cx);
            }
        }
        let was_selected = self.state.selected_session == Some(session_id);
        if !self
            .state
            .session_mut(session_id)
            .is_some_and(|session| session.set_archived(archived))
        {
            return;
        }
        self.sidebar_rows_fingerprint.set(None);
        self.save();
        self.show_success_toast(tr!(if archived {
            "sidebar.archived_toast"
        } else {
            "sidebar.restored_toast"
        }));

        if was_selected && archived && !self.state.sidebar_show_archived {
            if let Some(next) = nearest_active_session_in_project(&self.state.sessions, project_id)
            {
                self.select_session(next, cx);
            } else {
                self.create_session_for(project_id, self.state.last_provider, cx);
            }
        } else {
            cx.notify();
        }
    }

    fn set_sidebar_ordering(&mut self, ordering: SidebarOrdering, cx: &mut Context<Self>) {
        if self.state.sidebar_ordering == ordering {
            return;
        }
        self.state.sidebar_ordering = ordering;
        self.sidebar_rows_fingerprint.set(None);
        self.sidebar_list_state.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: Pixels::ZERO,
        });
        self.save();
        cx.notify();
    }

    fn begin_session_rename(
        &mut self,
        session_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(title) = self
            .state
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .map(localized_session_title)
        else {
            return;
        };

        self.session_rename = Some(session_id);
        self.session_rename_input.update(cx, |input, cx| {
            input.set_content(title, cx);
            input.select_all_text(cx);
        });
        let focus = self.session_rename_input.read(cx).focus();
        window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        cx.notify();
    }

    pub(super) fn commit_session_rename(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.session_rename.take() else {
            return;
        };
        let title = self
            .session_rename_input
            .read(cx)
            .content()
            .trim()
            .to_owned();
        let should_update = !title.is_empty()
            && self
                .state
                .sessions
                .iter()
                .find(|session| session.id == session_id)
                .is_some_and(|session| session.title != title);
        if should_update
            && self
                .state
                .session_mut(session_id)
                .is_some_and(|session| session.set_title(&title))
        {
            self.save();
        }
        cx.notify();
    }

    fn cancel_session_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_rename.take().is_none() {
            return;
        }
        self.focus_primary_workspace(window, cx);
        cx.notify();
    }

    fn request_session_delete(
        &mut self,
        session_id: Uuid,
        row_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self
            .state
            .sessions
            .iter()
            .find(|session| session.id == session_id)
        else {
            return;
        };
        self.session_delete_confirm = Some(SessionDeleteConfirm {
            target: DeleteTarget::Session(session_id),
            title: localized_session_title(session),
            row_focus,
        });
        let focus = self.session_delete_cancel_focus.clone();
        // The context menu must leave the dispatch tree before the safe dialog
        // action takes focus, just like the Git confirmation dialogs.
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        });
        cx.notify();
    }

    fn dismiss_session_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.session_delete_confirm.take() else {
            return;
        };
        window.focus(&dialog.row_focus, cx);
        cx.notify();
    }

    fn confirm_session_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.session_delete_confirm.take() else {
            return;
        };
        match dialog.target {
            DeleteTarget::Session(id) => self.remove_session(id, cx),
            DeleteTarget::Project(id) => self.delete_project(id, window, cx),
        }
    }

    pub(super) fn render_session_delete_dialog(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.session_delete_confirm.clone()?;
        let project = matches!(dialog.target, DeleteTarget::Project(_));
        let theme = Theme::current(cx);
        let cancel = div()
            .id("session-delete-cancel")
            .track_focus(&self.session_delete_cancel_focus)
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
                    this.dismiss_session_delete(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                this.dismiss_session_delete(window, cx);
            }));
        let confirm = div()
            .id("session-delete-confirm")
            .track_focus(&self.session_delete_confirm_focus)
            .tab_index(0)
            .focus_visible(|style| style.border_1().border_color(theme.danger))
            .h(px(32.0))
            .px(px(14.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .cursor_default()
            .text_size(sp(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.danger)
            .bg(theme.danger_soft)
            .hover(|element| element.bg(theme.danger.opacity(0.16)))
            .child(icon("icons/trash.svg", 13.0, theme.danger))
            .child(tr!(if project {
                "project.delete"
            } else {
                "sidebar.delete_task"
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.confirm_session_delete(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                this.confirm_session_delete(window, cx);
            }));
        let card = div()
            .id("session-delete-dialog-card")
            .key_context(SESSION_DELETE_DIALOG_CONTEXT)
            .on_action(cx.listener(|this, _: &ConfirmSessionDelete, window, cx| {
                this.confirm_session_delete(window, cx);
            }))
            .on_action(cx.listener(|this, _: &DismissSessionDelete, window, cx| {
                this.dismiss_session_delete(window, cx);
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
                    .child(icon("icons/alert.svg", 15.0, theme.danger))
                    .child(tr!(if project {
                        "project.delete_confirm_title"
                    } else {
                        "sidebar.delete_confirm_title"
                    })),
            )
            .child(
                div()
                    .px(px(16.0))
                    .pb(px(14.0))
                    .text_size(sp(12.5))
                    .line_height(sp(17.0))
                    .text_color(theme.text_secondary)
                    .whitespace_normal()
                    .child(tr!(
                        if project {
                            "project.delete_confirm_message"
                        } else {
                            "sidebar.delete_confirm_message"
                        },
                        title = dialog.title
                    )),
            )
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
            .id("session-delete-dialog-layer")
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
                cx.listener(|this, _, window, cx| this.dismiss_session_delete(window, cx)),
            )
            .child(card);
        Some(gpui::deferred(layer).with_priority(4).into_any_element())
    }

    fn render_sidebar_session_item(&self, session_id: Uuid, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        let Some(session) = self
            .state
            .sessions
            .iter()
            .find(|session| session.id == session_id)
        else {
            return div().into_any_element();
        };
        let terminal_primary = self.is_terminal_primary_active();
        let selected = !terminal_primary
            && sidebar_session_selected(
                self.state.selected_session,
                self.pending_session_activation
                    .map(|pending| pending.session_id),
                session_id,
            );
        // Which split pane shows this task, and whether that pane has focus.
        let split_pane = (!terminal_primary)
            .then(|| {
                self.chat_split.as_ref().and_then(|split| {
                    if split.session_id == session_id {
                        Some((split.focused_side.other(), false))
                    } else if self.state.selected_session == Some(session_id) {
                        Some((split.focused_side, true))
                    } else {
                        None
                    }
                })
            })
            .flatten();
        let in_unfocused_pane = split_pane.is_some_and(|(_, focused)| !focused);
        let working = matches!(
            session.status,
            SessionStatus::Connecting | SessionStatus::Working
        );
        let left_padding = SIDEBAR_GROUP_CHILD_PADDING - SIDEBAR_SESSION_CARD_INSET;
        // Only a session on its own worktree names a branch; local sessions
        // share the one on their project header.
        let detail_label = persisted_sidebar_branch_label(&session.workspace)
            .map(|branch| SharedString::from(branch.to_owned()));
        let detail_icon = "icons/git-branch.svg";
        let status_indicator = sidebar_status_icon(session.status)
            .zip(sidebar_status_tooltip(session.status))
            .map(|(path, tooltip)| {
                div()
                    .id(SharedString::from(format!("session-status-{session_id}")))
                    .flex_none()
                    .size(px(14.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .tooltip(Tooltip::text(tooltip))
                    .child(icon(path, 12.0, status_color(&theme, session.status)))
            });
        let rename_input =
            (self.session_rename == Some(session_id)).then(|| self.session_rename_input.clone());
        let renaming = rename_input.is_some();
        let title = if let Some(rename_input) = rename_input {
            div()
                .id(SharedString::from(format!(
                    "session-rename-field-{session_id}"
                )))
                .key_context(SESSION_RENAME_PARENT_CONTEXT)
                .on_action(cx.listener(|this, _: &CancelSessionRename, window, cx| {
                    this.cancel_session_rename(window, cx);
                }))
                .h(px(18.0))
                .flex_1()
                .min_w_0()
                .px(px(4.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(theme.accent)
                .bg(theme.inset)
                .flex()
                .items_center()
                .text_size(sp(13.5))
                .text_color(theme.text)
                .child(rename_input)
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .line_clamp(1)
                .text_overflow(gpui::TextOverflow::Truncate("...".into()))
                .text_size(sp(13.5))
                .text_color(theme.text)
                .child(SharedString::from(localized_session_title(session)))
                .into_any_element()
        };
        let session_pinned = session.pinned;
        let session_archived = session.archived;
        let can_split = !session_archived && self.state.selected_session != Some(session_id);
        let waku = cx.entity().downgrade();
        let menu = self.menu_handle(format!("session-{session_id}"), cx);
        let row_focus = menu.trigger_focus_handle().clone();
        let keyboard_menu = menu.clone();
        let row = div()
            .id(SharedString::from(format!("session-{}", session.id)))
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .pl(px(left_padding))
            .pr(px(8.0))
            .py(px(7.0))
            .rounded(px(7.0))
            .cursor_default()
            .when(selected, |element| {
                element.bg(theme.sidebar_item_background)
            })
            .when(!selected && in_unfocused_pane, |element| {
                element.bg(theme.sidebar_item_background.opacity(0.5))
            })
            .hover(|element| element.bg(theme.sidebar_item_background))
            .active(|element| element.bg(theme.sidebar_item_background))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .line_height(sp(18.0))
                    .child(title)
                    .when_some(split_pane, |element, (side, focused)| {
                        element.child(
                            div()
                                .id(SharedString::from(format!("session-split-{session_id}")))
                                .flex_none()
                                .size(px(14.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .tooltip(Tooltip::text(tr!(match (side, focused) {
                                    (chat_split::ChatPaneSide::Left, true) => {
                                        "sidebar.split_left_focused"
                                    }
                                    (chat_split::ChatPaneSide::Left, false) => "sidebar.split_left",
                                    (chat_split::ChatPaneSide::Right, true) => {
                                        "sidebar.split_right_focused"
                                    }
                                    (chat_split::ChatPaneSide::Right, false) => {
                                        "sidebar.split_right"
                                    }
                                })))
                                .child(icon(
                                    side.icon(),
                                    12.0,
                                    if focused {
                                        theme.accent
                                    } else {
                                        theme.text_tertiary
                                    },
                                )),
                        )
                    })
                    .when(session.pinned, |element| {
                        element.child(
                            div()
                                .id(SharedString::from(format!("session-pinned-{session_id}")))
                                .flex_none()
                                .tooltip(Tooltip::text(tr!("sidebar.pinned")))
                                .child(icon("icons/pin.svg", 11.0, theme.text_tertiary)),
                        )
                    })
                    .when(working, |element| {
                        element.child(motion::spin_slow(icon(
                            "icons/loader-circle.svg",
                            12.0,
                            status_color(&theme, session.status),
                        )))
                    })
                    .when(session.status == SessionStatus::Background, |element| {
                        element.child(icon(
                            "icons/hourglass.svg",
                            12.0,
                            status_color(&theme, session.status),
                        ))
                    })
                    .when_some(status_indicator, |element, indicator| {
                        element.child(indicator)
                    })
                    .when_some(
                        session_time_label(session, unix_time()),
                        |element, label| {
                            element.child(
                                div()
                                    .flex_none()
                                    .text_size(sp(12.5))
                                    .text_color(if session.is_busy() {
                                        theme.text_tertiary
                                    } else {
                                        theme.text_ghost
                                    })
                                    .child(SharedString::from(label)),
                            )
                        },
                    ),
            )
            .when_some(detail_label, |element, label| {
                element.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(sp(12.5))
                        .line_height(sp(15.0))
                        .child(icon(detail_icon, 12.5, theme.text_tertiary))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(theme.text_tertiary)
                                .child(label),
                        ),
                )
            })
            .when(!renaming, |element| {
                element
                    .track_focus(&row_focus)
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        let key = event.keystroke.key.as_str();
                        if matches!(key, "enter" | "space") {
                            if event.keystroke.modifiers.secondary() {
                                this.open_in_split(session_id, window, cx);
                                cx.stop_propagation();
                            } else if !event.keystroke.modifiers.modified() {
                                this.open_chat_session(session_id, cx);
                                cx.stop_propagation();
                            }
                        } else if key == "f10" && event.keystroke.modifiers.shift {
                            keyboard_menu.open_context_menu(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .on_click(cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        if event.modifiers().secondary() {
                            this.open_in_split(session_id, window, cx);
                        } else {
                            this.open_chat_session(session_id, cx);
                        }
                    }))
            });
        let row = if renaming {
            div()
                .w_full()
                .child(row)
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    if this.session_rename == Some(session_id) {
                        this.commit_session_rename(cx);
                    }
                }))
                .into_any_element()
        } else {
            context_menu(
                div().w_full().child(row),
                SharedString::from(format!("session-menu-{session_id}")),
                &menu,
                move |_| {
                    let rename_waku = waku.clone();
                    let delete_waku = waku.clone();
                    let pin_waku = waku.clone();
                    let archive_waku = waku.clone();
                    let split_waku = waku.clone();
                    let delete_row_focus = row_focus.clone();
                    let mut items = Vec::new();
                    if session_archived {
                        items.push(
                            MenuItem::new(tr!("sidebar.unarchive"), move |_, cx| {
                                let _ = archive_waku.update(cx, |waku, cx| {
                                    waku.set_session_archived(session_id, false, cx);
                                });
                            })
                            .icon("icons/rotate-cw.svg"),
                        );
                    } else {
                        items.push(
                            MenuItem::new(
                                tr!(if session_pinned {
                                    "sidebar.unpin"
                                } else {
                                    "sidebar.pin"
                                }),
                                move |_, cx| {
                                    let _ = pin_waku.update(cx, |waku, cx| {
                                        let pinned = waku
                                            .state
                                            .sessions
                                            .iter()
                                            .find(|session| session.id == session_id)
                                            .is_some_and(|session| session.pinned);
                                        waku.set_session_pinned(session_id, !pinned, cx);
                                    });
                                },
                            )
                            .icon("icons/pin.svg"),
                        );
                        items.push(
                            MenuItem::new(tr!("sidebar.archive"), move |_, cx| {
                                let _ = archive_waku.update(cx, |waku, cx| {
                                    waku.set_session_archived(session_id, true, cx);
                                });
                            })
                            .icon("icons/archive.svg"),
                        );
                    }
                    if can_split {
                        items.push(
                            MenuItem::new(tr!("sidebar.open_in_split"), move |window, cx| {
                                let _ = split_waku.update(cx, |waku, cx| {
                                    waku.open_in_split(session_id, window, cx);
                                });
                            })
                            .icon("icons/split.svg")
                            .shortcut(tr!(
                                "sidebar.open_in_split_shortcut",
                                modifier = crate::platform::primary_shortcut("⌘", "Ctrl")
                            )),
                        );
                    }
                    items.extend([
                        MenuItem::Separator,
                        MenuItem::new(tr!("common.rename"), move |window, cx| {
                            let _ = rename_waku.update(cx, |waku, cx| {
                                waku.begin_session_rename(session_id, window, cx);
                            });
                        }),
                        MenuItem::new(tr!("sidebar.delete_task"), move |window, cx| {
                            let _ = delete_waku.update(cx, |waku, cx| {
                                waku.request_session_delete(
                                    session_id,
                                    delete_row_focus.clone(),
                                    window,
                                    cx,
                                );
                            });
                        })
                        .icon("icons/trash.svg"),
                    ]);
                    items
                },
            )
        };

        div()
            .relative()
            .w_full()
            .pl(px(SIDEBAR_SESSION_CARD_INSET))
            .pb(px(SIDEBAR_SESSION_ROW_GAP))
            .child(row)
            .child(
                div()
                    .absolute()
                    .left(px(SIDEBAR_GROUP_GUIDE_X))
                    .top_0()
                    .bottom_0()
                    .w(px(1.0))
                    .bg(theme.border),
            )
            .into_any_element()
    }

    // ── Header ─────────────────────────────────────────────────────────────

    pub(super) fn render_header(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = Theme::current(cx);
        let terminal_primary = self.is_terminal_primary_active();
        let session = self.selected_session();
        let (title, agent_preset_label) = if terminal_primary {
            let project_title = self
                .selected_project()
                .map(Project::display_name)
                .unwrap_or_else(|| tr!("right_panel.terminal"));
            let tab_subtitle = self.active_bottom_panel_terminal().and_then(|terminal| {
                let terminal = terminal.read(cx);
                let label = super::bottom_panel::bottom_panel_tab_label(
                    terminal.title(),
                    terminal.working_directory(),
                );
                (!label.is_empty() && label != project_title).then_some(label)
            });
            (project_title, tab_subtitle)
        } else {
            let title = session
                .map(localized_session_title)
                .unwrap_or_else(|| tr!("session.new_task"));
            let agent_preset_label = session
                .filter(|session| {
                    session.provider == ProviderKind::DeepSeek && session.has_started()
                })
                .and_then(|session| self.agent_preset_label_for_session(session));
            (title, agent_preset_label)
        };
        div()
            .id("window-header")
            .h(px(WINDOW_HEADER_HEIGHT))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.0))
            .pr(px(6.0))
            .bg(theme.surface)
            .border_b_1()
            .border_color(theme.border)
            .children(self.render_client_window_controls(
                super::window_chrome::WindowControlSide::Left,
                window,
                cx,
            ))
            .child(
                self.window_drag_region(
                    div()
                        .id("header-traffic-light-drag-region")
                        .w(px(TRAFFIC_LIGHT_CLEARANCE))
                        .h_full()
                        .flex_none(),
                    cx,
                ),
            )
            .child(
                div()
                    .id("header-navigation-controls")
                    .tab_group()
                    .tab_stop(false)
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(self.render_sidebar_toggle(cx))
                    .child(self.render_history_button(
                        "navigate-back",
                        "icons/arrow-left.svg",
                        !self.session_navigation.back.is_empty(),
                        true,
                        cx,
                    ))
                    .child(self.render_history_button(
                        "navigate-forward",
                        "icons/arrow-right.svg",
                        !self.session_navigation.forward.is_empty(),
                        false,
                        cx,
                    ))
                    .child(self.render_header_search_button(cx))
                    .when(!self.sidebar_visible, |controls| {
                        controls.child(self.render_header_new_session_button(cx))
                    }),
            )
            .child(
                self.window_drag_region(
                    div()
                        .id("header-title-drag-region")
                        .h_full()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(sp(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .child(SharedString::from(title)),
                        )
                        .children(agent_preset_label.map(|label| {
                            div()
                                .max_w(px(180.0))
                                .min_w_0()
                                .truncate()
                                .text_size(sp(12.5))
                                .text_color(theme.text_secondary)
                                .child(SharedString::from(label))
                        })),
                    cx,
                ),
            )
            .when(self.fps_counter_visible, |element| {
                element.child(self.render_fps_counter(cx))
            })
            .child(self.render_workspace_controls(cx))
            .child(
                div()
                    .id("header-panel-controls")
                    .tab_group()
                    .tab_stop(false)
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .when(!terminal_primary && self.state.selected_session.is_some(), |controls| {
                        controls.child(self.render_chat_split_toggle(cx))
                    })
                    .child(self.render_bottom_panel_toggle(cx))
                    .child(self.render_header_surface_buttons(cx))
                    .child(self.render_notifications_control(cx)),
            )
            .child(div().w(px(1.0)).h(px(18.0)).flex_none().bg(theme.border))
            .children(self.render_client_window_controls(
                super::window_chrome::WindowControlSide::Right,
                window,
                cx,
            ))
    }

    // ── Empty states ───────────────────────────────────────────────────────

    pub(super) fn render_empty_state(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        if self.selected_project().is_none() {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .px_8()
                .pb(px(46.0))
                .child(icon("icons/sparkle.svg", 24.0, theme.accent))
                .child(
                    div()
                        .mt(px(16.0))
                        .text_size(sp(20.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(tr_cow!("onboarding.open_project_to_begin")),
                )
                .child(
                    div()
                        .mt(px(8.0))
                        .max_w(px(380.0))
                        .text_center()
                        .text_size(sp(12.5))
                        .line_height(sp(19.0))
                        .text_color(theme.text_tertiary)
                        .child(match self.remote_connection_name().as_ref() {
                            Some(host) => SharedString::from(tr!(
                                "onboarding.remote_description",
                                host = host.as_ref()
                            )),
                            None => SharedString::from(tr_cow!("onboarding.description")),
                        }),
                )
                .child(
                    div()
                        .mt(px(20.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.0))
                        .tab_index(0)
                        .tab_group()
                        .tab_stop(false)
                        .child(
                            div()
                                .id("onboarding-add-project")
                                .track_focus(&self.onboarding_add_project_focus)
                                .tab_index(0)
                                .focus_visible(|style| style.border_1().border_color(theme.accent))
                                .h(px(32.0))
                                .px(px(14.0))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .cursor_default()
                                .bg(theme.inverse)
                                .text_color(theme.on_inverse)
                                .text_size(sp(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .hover(|element| element.opacity(0.9))
                                .active(|element| element.opacity(0.8))
                                .child(tr_cow!("onboarding.open_project_folder"))
                                .on_click(cx.listener(|this, _, _, cx| this.add_project(cx)))
                                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                        this.add_project(cx);
                                        cx.stop_propagation();
                                    }
                                })),
                        )
                        .child(
                            div()
                                .id("onboarding-projectless")
                                .track_focus(&self.onboarding_projectless_focus)
                                .tab_index(1)
                                .focus_visible(|style| style.border_1().border_color(theme.accent))
                                .h(px(30.0))
                                .px(px(12.0))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .cursor_default()
                                .text_color(theme.text_secondary)
                                .text_size(sp(12.5))
                                .hover(|element| element.bg(theme.overlay))
                                .active(|element| element.bg(theme.overlay_strong))
                                .child(icon("icons/x.svg", 11.0, theme.text_tertiary))
                                .child(tr_cow!("project.no_project"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.create_projectless_session(cx);
                                }))
                                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                        this.create_projectless_session(cx);
                                        cx.stop_propagation();
                                    }
                                })),
                        ),
                );
        }
        let projectless_selected = self.selected_project().is_some_and(Project::is_projectless);
        let project_name = self
            .selected_project()
            .map(|project| {
                if project.is_projectless() {
                    tr!("project.without_a_project")
                } else {
                    project.display_name()
                }
            })
            .unwrap_or_else(|| tr!("project.your_project"));
        let handle = self.project_picker_handle(ProjectPickerSite::EmptyState, cx);
        let project_selector = self.render_project_picker(
            ProjectNameSelector::new("empty-state-project", project_name)
                .selected(handle.is_open()),
            &handle,
            ProjectPickerSite::EmptyState,
            cx,
        );
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px_8()
            .pb(px(52.0))
            .child(icon("icons/sparkle.svg", 20.0, theme.accent))
            .child(
                div()
                    .mt(px(14.0))
                    .flex()
                    .items_baseline()
                    .text_size(sp(20.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .when(projectless_selected, |element| {
                        element.child(tr_cow!("onboarding.what_should_we_build"))
                    })
                    .when(!projectless_selected, |element| {
                        element
                            .child(tr_cow!("onboarding.what_should_we_build_in"))
                            .child(project_selector)
                            .child(tr_cow!("onboarding.question_mark"))
                    }),
            )
    }
}

pub(super) fn localized_session_title(session: &AgentSession) -> String {
    let title = session.display_title();
    if title == AgentSession::DEFAULT_TITLE {
        tr!("session.new_task")
    } else {
        title.to_owned()
    }
}

fn sidebar_session_selected(
    selected_session: Option<Uuid>,
    pending_session: Option<Uuid>,
    session_id: Uuid,
) -> bool {
    pending_session.map_or(selected_session == Some(session_id), |pending| {
        pending == session_id
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsed_sidebar_group_keeps_only_its_header_and_spacer() {
        let sessions = [Uuid::from_u128(1), Uuid::from_u128(2)];
        let group = SidebarGroup::Project(Uuid::from_u128(42));
        let mut expanded = Vec::new();
        append_sidebar_group_rows(&mut expanded, group, &sessions, false, false);
        assert_eq!(
            expanded,
            vec![
                SidebarRow::Header(group),
                SidebarRow::Session(sessions[0]),
                SidebarRow::Session(sessions[1]),
                SidebarRow::GroupSpacer,
            ]
        );

        let mut collapsed = Vec::new();
        append_sidebar_group_rows(&mut collapsed, group, &sessions, true, false);
        assert_eq!(
            collapsed,
            vec![SidebarRow::Header(group), SidebarRow::GroupSpacer,]
        );
    }

    #[test]
    fn hidden_project_sessions_keep_a_keyboard_reveal_row() {
        let group = SidebarGroup::Project(Uuid::from_u128(1));
        let mut expanded = Vec::new();
        append_sidebar_group_rows(&mut expanded, group, &[], false, true);
        assert_eq!(
            expanded,
            vec![
                SidebarRow::Header(group),
                SidebarRow::ShowMore(group),
                SidebarRow::GroupSpacer,
            ]
        );

        let mut collapsed = Vec::new();
        append_sidebar_group_rows(&mut collapsed, group, &[], true, true);
        assert_eq!(
            collapsed,
            vec![SidebarRow::Header(group), SidebarRow::GroupSpacer]
        );
    }

    #[test]
    fn project_sessions_reveal_older_history_in_thirty_item_batches() {
        let sessions = (1..=36).map(Uuid::from_u128).collect::<Vec<_>>();
        let recent_cutoff = 100;
        let timestamps = sessions
            .iter()
            .enumerate()
            .map(|(index, session_id)| {
                (
                    *session_id,
                    if index == 0 {
                        recent_cutoff
                    } else {
                        recent_cutoff - 1
                    },
                )
            })
            .collect::<HashMap<_, _>>();

        let (initial, show_more) =
            visible_project_sessions(&sessions, &timestamps, &HashSet::new(), recent_cutoff, 0);
        assert_eq!(initial, vec![sessions[0]]);
        assert!(show_more);

        let (first_batch, show_more) = visible_project_sessions(
            &sessions,
            &timestamps,
            &HashSet::new(),
            recent_cutoff,
            SIDEBAR_PROJECT_REVEAL_BATCH,
        );
        assert_eq!(first_batch, sessions[..31]);
        assert!(show_more);

        let (all_sessions, show_more) = visible_project_sessions(
            &sessions,
            &timestamps,
            &HashSet::new(),
            recent_cutoff,
            SIDEBAR_PROJECT_REVEAL_BATCH * 2,
        );
        assert_eq!(all_sessions, sessions);
        assert!(!show_more);
    }

    #[test]
    fn sidebar_recency_uses_last_reply_with_creation_fallback() {
        let project_id = Uuid::new_v4();
        let mut renamed_old_session = AgentSession::new(project_id, ProviderKind::Codex);
        renamed_old_session.created_at = 10;
        renamed_old_session.last_reply_at = Some(20);
        renamed_old_session.updated_at = 1_000;

        let mut newer_unanswered_session = AgentSession::new(project_id, ProviderKind::Codex);
        newer_unanswered_session.created_at = 30;
        newer_unanswered_session.last_reply_at = None;
        newer_unanswered_session.updated_at = 30;

        assert_eq!(sidebar_session_timestamp(&renamed_old_session), 20);
        assert_eq!(sidebar_session_timestamp(&newer_unanswered_session), 30);

        let mut sessions = vec![&renamed_old_session, &newer_unanswered_session];
        sort_sidebar_sessions(&mut sessions, SidebarOrdering::Newest);
        assert_eq!(sessions[0].id, newer_unanswered_session.id);

        sort_sidebar_sessions(&mut sessions, SidebarOrdering::Oldest);
        assert_eq!(sessions[0].id, renamed_old_session.id);
    }

    #[test]
    fn project_grouping_preserves_global_group_and_session_order() {
        let first_project = Uuid::from_u128(1);
        let second_project = Uuid::from_u128(2);
        let first = AgentSession::new(first_project, ProviderKind::Codex);
        let second = AgentSession::new(second_project, ProviderKind::Codex);
        let third = AgentSession::new(first_project, ProviderKind::Codex);

        let groups = project_sidebar_groups(&[&second, &first, &third], &HashSet::new());

        assert_eq!(
            groups,
            vec![
                (SidebarGroup::Project(second_project), vec![second.id]),
                (
                    SidebarGroup::Project(first_project),
                    vec![first.id, third.id]
                ),
            ]
        );
    }

    #[test]
    fn projectless_sessions_share_one_trailing_group() {
        let ordinary_project = Uuid::from_u128(1);
        let first_projectless_project = Uuid::from_u128(2);
        let second_projectless_project = Uuid::from_u128(3);
        let first_projectless = AgentSession::new(first_projectless_project, ProviderKind::Codex);
        let ordinary = AgentSession::new(ordinary_project, ProviderKind::Codex);
        let second_projectless = AgentSession::new(second_projectless_project, ProviderKind::Codex);

        let groups = project_sidebar_groups(
            &[&first_projectless, &ordinary, &second_projectless],
            &HashSet::from([first_projectless_project, second_projectless_project]),
        );

        assert_eq!(
            groups,
            vec![
                (SidebarGroup::Project(ordinary_project), vec![ordinary.id]),
                (
                    SidebarGroup::Projectless(first_projectless_project),
                    vec![first_projectless.id, second_projectless.id]
                ),
            ]
        );
    }

    #[test]
    fn projectless_sidebar_projects_are_paths_under_the_workspace_root() {
        let root = Path::new("/tmp/.narel/projects");
        let projectless = Project {
            id: Uuid::from_u128(1),
            name: "Task".to_owned(),
            path: root.join("2026-08-23/task"),
            created_at: 0,
        };
        let ordinary = Project {
            id: Uuid::from_u128(2),
            name: "Ordinary".to_owned(),
            path: PathBuf::from("/tmp/dev/ordinary"),
            created_at: 0,
        };

        let roots = [PathBuf::from("/home/me/.narel/projects"), root.to_owned()];
        assert!(sidebar_project_is_projectless(&projectless, &roots));
        assert!(!sidebar_project_is_projectless(&ordinary, &roots));
        assert!(!sidebar_project_is_projectless(&projectless, &[]));
    }

    #[test]
    fn projectless_roots_match_cross_os_paths_lexically() {
        let windows_projectless = Project {
            id: Uuid::from_u128(3),
            name: "WinTask".to_owned(),
            path: PathBuf::from(r"c:\Users\Me\.narel\projects\2026-08-23\task"),
            created_at: 0,
        };
        let win_roots = [PathBuf::from(r"C:\users\me\.narel\projects/")];
        assert!(sidebar_project_is_projectless(
            &windows_projectless,
            &win_roots
        ));

        let unc_projectless = Project {
            id: Uuid::from_u128(4),
            name: "UncTask".to_owned(),
            path: PathBuf::from(r"\\Host\Share\.narel\projects\2026-08-23\task"),
            created_at: 0,
        };
        let unc_roots = [PathBuf::from("//host/share/.narel/projects")];
        assert!(sidebar_project_is_projectless(&unc_projectless, &unc_roots));
    }

    #[test]
    fn persisted_worktree_branches_supply_sidebar_labels() {
        let local = SessionWorkspace::Local;
        let planned = SessionWorkspace::NewWorktree {
            base_branch: Some("develop".to_owned()),
        };
        let worktree = SessionWorkspace::Worktree {
            path: PathBuf::from("/tmp/worktree"),
            branch: "feature/sidebar".to_owned(),
        };

        assert_eq!(persisted_sidebar_branch_label(&local), None);
        assert_eq!(persisted_sidebar_branch_label(&planned), Some("develop"));
        assert_eq!(
            persisted_sidebar_branch_label(&worktree),
            Some("feature/sidebar")
        );
    }

    #[test]
    fn pending_session_replaces_sidebar_selection_immediately() {
        let current = Uuid::from_u128(1);
        let pending = Uuid::from_u128(2);

        assert!(!sidebar_session_selected(
            Some(current),
            Some(pending),
            current
        ));
        assert!(sidebar_session_selected(
            Some(current),
            Some(pending),
            pending
        ));
        assert!(sidebar_session_selected(Some(current), None, current));
    }

    #[test]
    fn pinned_sessions_lead_each_ordering_and_survive_the_recent_window() {
        let project_id = Uuid::from_u128(1);
        let mut pinned_old = AgentSession::new(project_id, ProviderKind::Codex);
        pinned_old.created_at = 10;
        pinned_old.pinned = true;
        let mut newest = AgentSession::new(project_id, ProviderKind::Codex);
        newest.created_at = 30;
        let mut oldest = AgentSession::new(project_id, ProviderKind::Codex);
        oldest.created_at = 5;
        let mut archived_pinned = AgentSession::new(project_id, ProviderKind::Codex);
        archived_pinned.created_at = 40;
        archived_pinned.pinned = true;
        archived_pinned.archived = true;

        let mut newest_first = vec![&oldest, &archived_pinned, &newest, &pinned_old];
        sort_sidebar_sessions(&mut newest_first, SidebarOrdering::Newest);
        let mut newest_ids = newest_first
            .iter()
            .map(|session| session.id)
            .collect::<Vec<_>>();
        prioritize_pinned_sessions(&mut newest_ids, &HashSet::from([pinned_old.id]));
        assert_eq!(
            newest_ids,
            vec![pinned_old.id, archived_pinned.id, newest.id, oldest.id]
        );
        let mut oldest_first = vec![&newest, &pinned_old, &oldest];
        sort_sidebar_sessions(&mut oldest_first, SidebarOrdering::Oldest);
        let mut oldest_ids = oldest_first
            .iter()
            .map(|session| session.id)
            .collect::<Vec<_>>();
        prioritize_pinned_sessions(&mut oldest_ids, &HashSet::from([pinned_old.id]));
        assert_eq!(oldest_ids[0], pinned_old.id);
        assert_eq!(oldest_ids[1], oldest.id);

        let ids = vec![pinned_old.id, newest.id, oldest.id];
        let timestamps = HashMap::from([(pinned_old.id, 10), (newest.id, 100), (oldest.id, 5)]);
        let (visible, show_more) =
            visible_project_sessions(&ids, &timestamps, &HashSet::from([pinned_old.id]), 50, 0);
        assert_eq!(visible, vec![pinned_old.id, newest.id]);
        assert!(show_more);
    }

    #[test]
    fn archiving_keeps_history_and_falls_back_to_nearest_active_project_task() {
        let project_id = Uuid::from_u128(1);
        let other_project = Uuid::from_u128(2);
        let mut older = AgentSession::new(project_id, ProviderKind::Codex);
        older.last_reply_at = Some(10);
        let mut nearest = AgentSession::new(project_id, ProviderKind::Codex);
        nearest.last_reply_at = Some(20);
        let mut archived = AgentSession::new(project_id, ProviderKind::Codex);
        archived.last_reply_at = Some(30);
        archived.archived = true;
        let mut elsewhere = AgentSession::new(other_project, ProviderKind::Codex);
        elsewhere.last_reply_at = Some(40);
        let mut sessions = vec![older, nearest, archived, elsewhere];
        for session in &mut sessions {
            session.detail_loaded = false;
        }
        let original_len = sessions.len();
        let archived_id = sessions[2].id;

        assert_eq!(
            nearest_active_session_in_project(&sessions, project_id),
            Some(sessions[1].id)
        );
        sessions[1].archived = true;
        assert_eq!(
            nearest_active_session_in_project(&sessions, project_id),
            Some(sessions[0].id)
        );
        sessions[0].archived = true;
        assert_eq!(
            nearest_active_session_in_project(&sessions, project_id),
            None
        );
        assert_eq!(sessions.len(), original_len);
        assert!(sessions.iter().any(|session| session.id == archived_id));
        assert!(!sidebar_session_in_view(&sessions[2], false));
        assert!(sidebar_session_in_view(&sessions[2], true));
        sessions[2].archived = false;
        assert!(sidebar_session_in_view(&sessions[2], false));
        assert!(!sidebar_session_in_view(&sessions[2], true));
    }

    #[test]
    fn collapsed_state_keys_are_stable_and_ignore_malformed_entries() {
        let project = SidebarGroup::Project(Uuid::from_u128(1));
        let projectless = SidebarGroup::Projectless(Uuid::from_u128(2));
        let keys = vec![project.persistence_key(), projectless.persistence_key()];
        assert_eq!(
            restore_collapsed_groups(&keys),
            HashSet::from([project, projectless])
        );
        assert!(restore_collapsed_groups(&["project:not-a-uuid".to_owned()]).is_empty());

        let hosts = restore_collapsed_hosts(&[
            "local".to_owned(),
            "connection:ssh-1".to_owned(),
            "unknown".to_owned(),
        ]);
        assert_eq!(
            hosts,
            HashSet::from([
                waku_client::hosts::HostKey::Local,
                waku_client::hosts::HostKey::Connection("ssh-1".to_owned()),
            ])
        );
    }

    #[test]
    fn only_a_lone_local_host_omits_its_host_row() {
        assert!(sidebar_omits_host_row(
            1,
            &waku_client::hosts::HostKey::Local
        ));
        assert!(!sidebar_omits_host_row(
            2,
            &waku_client::hosts::HostKey::Local
        ));
        assert!(!sidebar_omits_host_row(
            1,
            &waku_client::hosts::HostKey::Connection("ssh".to_owned())
        ));
    }

    #[test]
    fn narrow_sidebars_hide_only_the_project_header_branch() {
        assert!(!sidebar_project_branch_visible(239.0));
        assert!(sidebar_project_branch_visible(240.0));
    }

    #[test]
    fn attention_status_icons_are_mapped_without_changing_other_statuses() {
        assert_eq!(
            sidebar_status_icon(SessionStatus::Waiting),
            Some("icons/alert.svg")
        );
        assert_eq!(
            sidebar_status_icon(SessionStatus::Failed),
            Some("icons/x.svg")
        );
        for status in [
            SessionStatus::Idle,
            SessionStatus::Connecting,
            SessionStatus::Working,
            SessionStatus::Background,
        ] {
            assert_eq!(sidebar_status_icon(status), None);
        }
    }

    #[test]
    fn pinned_search_does_not_offset_session_rows_or_reveal_geometry() {
        let target = Uuid::from_u128(31);
        let group = SidebarGroup::Project(Uuid::from_u128(42));
        let mut rows = vec![SidebarRow::Header(group)];
        rows.extend((1..=40).map(|id| SidebarRow::Session(Uuid::from_u128(id))));
        rows.push(SidebarRow::GroupSpacer);

        let index = sidebar_session_row_index(&rows, target).unwrap();
        let offset = sidebar_bottom_aligned_offset(&rows, index, px(400.0), |_| true);

        assert_eq!(index, 31);
        assert_eq!(offset.item_ix, 24);
        assert_eq!(offset.offset_in_item, px(16.0));
        let visible_height = rows[offset.item_ix..=index]
            .iter()
            .copied()
            .map(|row| sidebar_row_height(row, |_| true))
            .fold(Pixels::ZERO, |height, row| height + row)
            - offset.offset_in_item;
        assert_eq!(visible_height, px(400.0));
        assert_eq!(sidebar_session_row_index(&rows, Uuid::from_u128(41)), None);
    }
}
