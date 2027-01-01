//! Terminal-first workspace state: projects, terminals, files, and Git.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use crossbeam_channel::{Receiver, Sender};
use gpui::{
    AnyElement, App, Axis, Bounds, ClipboardItem, Context, Div, Entity, ExternalPaths, FocusHandle,
    Focusable, FontWeight, Hsla, IntoElement, KeyDownEvent, ListAlignment, ListState, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathPromptOptions, Pixels, Render, ScrollHandle,
    SharedString, Stateful, StyleRefinement, TextRun, WeakEntity, Window, canvas, div, fill, font,
    img, linear_color_stop, linear_gradient, list, point, prelude::*, px, rgb,
};
use uuid::Uuid;
use waku_client::hosts::HostKey;
use waku_client::model::{Project, unix_time, unix_time_millis};

use crate::git_branch::BranchSnapshot;
use crate::input::{InputEvent, TextInput};
use crate::md;
use crate::md::render::{
    Ctx as MarkdownCtx, MarkdownView, Metrics as MarkdownMetrics, Palette as MarkdownPalette,
    TranscriptSelection,
};
use crate::persistence::{
    DEFAULT_BOTTOM_PANEL_HEIGHT, DEFAULT_RIGHT_PANEL_WIDTH, DEFAULT_SIDEBAR_WIDTH, PersistedState,
    PersistedWindowState, StateStore,
};
use crate::query::{Query, QueryCache};
use crate::review_diff::{Snapshot as ReviewDiffSnapshot, Source as ReviewDiffSource};
use crate::terminal::TerminalView;
use crate::theme::{Theme, ThemePreference, sp};
use crate::ui::menu::{
    ConfirmEntry, ContextMenuHandle, DismissMenu, MenuAlign, MenuItem, SelectNextEntry,
    SelectPreviousEntry, context_menu, dropdown_menu, popover,
};
use crate::ui::scrollbar::{self, ScrollbarState};
use crate::ui::text_field::TextField;
use crate::ui::tooltip::Tooltip;
use crate::ui::{MenuChip, file_icon, icon, icon_button, motion, toggle_switch};
use crate::{
    CloseFind, CloseTerminalPane, CloseWindow, CopySelection, FindNext, FindPrevious,
    FocusTerminalPaneDown, FocusTerminalPaneLeft, FocusTerminalPaneRight, FocusTerminalPaneUp,
    NewProject, NewTerminal, NextTerminal, OpenFind, OpenFindReplace, OpenSettings,
    PreviousTerminal, ReplaceAllMatches, ResizeTerminalPaneDown, ResizeTerminalPaneLeft,
    ResizeTerminalPaneRight, ResizeTerminalPaneUp, SaveFile, SplitTerminalDown, SplitTerminalRight,
    ToggleBottomPanel, ToggleBottomPanelMaximize, ToggleCommandPalette, ToggleFilesSurface,
    ToggleFindCaseSensitive, ToggleFindRegex, ToggleFindWholeWord, ToggleGitGraphSurface,
    ToggleRightPanel, ToggleSidebar,
};

/// Copy the non-empty selection among `selections` to the clipboard. Clicking
/// in one surface clears the others' spans, so at most one has text; when
/// nothing is selected the existing clipboard content is left untouched.
pub(super) fn copy_transcript_selection(selections: &[&TranscriptSelection], cx: &mut App) -> bool {
    let text = selections
        .iter()
        .find_map(|state| state.selection.borrow().selected_text());
    if let Some(text) = text {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    } else {
        false
    }
}

/// Collapse provider- or page-supplied text into a label that cannot contain
/// hard line breaks. GPUI's `truncate()` prevents wrapping, but explicit
/// newlines still produce multiple visual lines.
pub(super) fn single_line_label(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(target_os = "macos")]
const TRAFFIC_LIGHT_CLEARANCE: f32 = 86.0;
#[cfg(not(target_os = "macos"))]
const TRAFFIC_LIGHT_CLEARANCE: f32 = 8.0;
const BRANCH_PICKER_MENU_ID: &str = "workspace-branch-picker";
const BRANCH_PICKER_ROW_HEIGHT: f32 = 26.0;
const SIDEBAR_MIN_WIDTH: f32 = 180.0;
const SIDEBAR_MAX_WIDTH: f32 = 420.0;
const UPDATER_BUTTON_COLLAPSED_WIDTH: f32 = 20.0;
const UPDATER_BUTTON_EXPANDED_WIDTH: f32 = 58.0;
const RIGHT_PANEL_MIN_WIDTH: f32 = 280.0;
const WINDOW_HEADER_HEIGHT: f32 = 48.0;
pub(super) const PANEL_TOOLBAR_HEIGHT: f32 = 40.0;
const BOTTOM_PANEL_MIN_HEIGHT: f32 = 140.0;
const BOTTOM_PANEL_HEIGHT_RESERVE: f32 = 200.0;
const DEFAULT_FILE_TREE_WIDTH: f32 = 184.0;
const DEFAULT_FILES_PANEL_WIDTH: f32 = 240.0;
const FILES_PANEL_MIN_WIDTH: f32 = 180.0;
const FILE_TREE_MIN_WIDTH: f32 = 140.0;
const FILE_TREE_MAX_WIDTH: f32 = 360.0;
const FILE_EDITOR_MIN_WIDTH: f32 = 140.0;
const FILE_EDITOR_INITIAL_WIDTH: f32 = 500.0;
const REVIEW_INITIAL_WIDTH: f32 = 820.0;
const MAIN_PANEL_MIN_WIDTH: f32 = 360.0;
const DEFAULT_TOAST_DURATION: Duration = Duration::from_secs(5);
const MINIMUM_TOAST_RESUME_DURATION: Duration = Duration::from_millis(800);
const TOAST_ANIMATION_DURATION: Duration = Duration::from_millis(150);
const MAX_CACHED_WORKSPACES: usize = 8;
const OPEN_IN_MENU_ID: &str = "header-open-in-menu";
const NOTIFICATION_MENU_ID: &str = "notification-queue-menu";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum BranchPickerMode {
    #[default]
    Browse,
    Create,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum BranchPickerAction {
    Checkout(String),
    Create,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SettingsPage {
    General,
    Appearance,
    Daemon,
    Connections,
    Gateway,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PanelResizeTarget {
    Sidebar,
    RightPanel,
    BottomPanel,
    FileTree,
    FilesPanel,
    GitGraphColumn,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PanelResizeDrag {
    pub(super) target: PanelResizeTarget,
    pub(super) start_mouse_x: f32,
    pub(super) start_mouse_y: f32,
    pub(super) start_size: f32,
}

#[derive(Debug)]
pub(super) struct ToastState {
    pub(super) message: String,
    pub(super) tone: ToastTone,
    pub(super) id: u64,
    pub(super) timer_generation: u64,
    pub(super) duration_remaining: Duration,
    pub(super) timer_started: Option<Instant>,
    pub(super) hovered: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ToastTone {
    Alert,
    Success,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TransferKind {
    Download,
    Upload,
}

#[derive(Debug)]
pub(crate) struct ActiveDownload {
    pub(super) id: u64,
    pub(crate) kind: TransferKind,
    pub(super) name: String,
    pub(super) total_bytes: u64,
    pub(super) written: u64,
    pub(super) cancel: Arc<AtomicBool>,
}

fn paused_toast_duration(remaining: Duration, elapsed: Duration) -> Duration {
    remaining
        .saturating_sub(elapsed)
        .max(MINIMUM_TOAST_RESUME_DURATION)
}

pub(super) fn sanitize_panel_width(width: f32, default: f32, min: f32, max: f32) -> f32 {
    if width.is_finite() {
        width.clamp(min, max)
    } else {
        default
    }
}

pub(super) fn persisted_window_state(
    bounds: Bounds<Pixels>,
    maximized: bool,
    display: Option<Uuid>,
) -> PersistedWindowState {
    PersistedWindowState {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
        maximized,
        display,
    }
}

pub(super) fn fitted_file_tree_width(panel_width: f32, file_tree_width: f32) -> f32 {
    let maximum = FILE_TREE_MAX_WIDTH
        .min(panel_width - FILE_EDITOR_MIN_WIDTH)
        .max(FILE_TREE_MIN_WIDTH);
    sanitize_panel_width(
        file_tree_width,
        DEFAULT_FILE_TREE_WIDTH.clamp(FILE_TREE_MIN_WIDTH, maximum),
        FILE_TREE_MIN_WIDTH,
        maximum,
    )
}

pub(super) fn widened_panel_width_for_file_editor(panel_width: f32) -> f32 {
    let panel_width = sanitize_panel_width(
        panel_width,
        DEFAULT_RIGHT_PANEL_WIDTH,
        RIGHT_PANEL_MIN_WIDTH,
        f32::INFINITY,
    );
    panel_width.max(FILE_EDITOR_INITIAL_WIDTH)
}

pub(super) fn fitted_files_panel_width(
    viewport_width: f32,
    visible: bool,
    sidebar_visible: bool,
    right_panel_visible: bool,
    width: f32,
) -> f32 {
    if !visible {
        return 0.0;
    }
    let reserved = MAIN_PANEL_MIN_WIDTH
        + if sidebar_visible {
            SIDEBAR_MIN_WIDTH
        } else {
            0.0
        }
        + if right_panel_visible {
            RIGHT_PANEL_MIN_WIDTH
        } else {
            0.0
        };
    sanitize_panel_width(
        width,
        DEFAULT_FILES_PANEL_WIDTH,
        FILES_PANEL_MIN_WIDTH,
        FILE_TREE_MAX_WIDTH,
    )
    .min((viewport_width - reserved).max(0.0))
}

pub(super) fn widened_panel_width_for_review(panel_width: f32) -> f32 {
    sanitize_panel_width(
        panel_width,
        DEFAULT_RIGHT_PANEL_WIDTH,
        RIGHT_PANEL_MIN_WIDTH,
        f32::INFINITY,
    )
    .max(REVIEW_INITIAL_WIDTH)
}

pub(super) fn fitted_panel_widths(
    viewport_width: f32,
    sidebar_visible: bool,
    right_panel_visible: bool,
    sidebar_width: f32,
    right_panel_width: f32,
) -> (f32, f32) {
    let sidebar_min = if sidebar_visible {
        SIDEBAR_MIN_WIDTH
    } else {
        0.0
    };
    let right_panel_min = if right_panel_visible {
        RIGHT_PANEL_MIN_WIDTH
    } else {
        0.0
    };
    let mut sidebar = if sidebar_visible {
        sanitize_panel_width(
            sidebar_width,
            DEFAULT_SIDEBAR_WIDTH,
            SIDEBAR_MIN_WIDTH,
            SIDEBAR_MAX_WIDTH,
        )
    } else {
        0.0
    };
    let mut right_panel = if right_panel_visible {
        sanitize_panel_width(
            right_panel_width,
            DEFAULT_RIGHT_PANEL_WIDTH,
            RIGHT_PANEL_MIN_WIDTH,
            f32::INFINITY,
        )
    } else {
        0.0
    };

    let available = (viewport_width - MAIN_PANEL_MIN_WIDTH).max(0.0);
    let mut overflow = (sidebar + right_panel - available).max(0.0);
    let right_reduction = overflow.min((right_panel - right_panel_min).max(0.0));
    right_panel -= right_reduction;
    overflow -= right_reduction;
    let sidebar_reduction = overflow.min((sidebar - sidebar_min).max(0.0));
    sidebar -= sidebar_reduction;
    overflow -= sidebar_reduction;

    if overflow > 0.0 {
        let right_reduction = overflow.min(right_panel);
        right_panel -= right_reduction;
        overflow -= right_reduction;
        sidebar = (sidebar - overflow).max(0.0);
    }

    (sidebar, right_panel)
}

pub(super) fn fitted_bottom_panel_height(viewport_height: f32, height: f32) -> f32 {
    let maximum = (viewport_height - BOTTOM_PANEL_HEIGHT_RESERVE).max(BOTTOM_PANEL_MIN_HEIGHT);
    sanitize_panel_width(
        height,
        DEFAULT_BOTTOM_PANEL_HEIGHT.clamp(BOTTOM_PANEL_MIN_HEIGHT, maximum),
        BOTTOM_PANEL_MIN_HEIGHT,
        maximum,
    )
}

/// One tab of the right panel: a browser page, an integrated terminal, the
/// Files tree, the working-tree diff, a file editor, or the commit graph.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RightPanelSurface {
    Browser(Uuid),
    Terminal(Uuid),
    Files,
    Diff,
    File(String),
    GitGraph,
}

impl RightPanelSurface {
    pub(super) fn new_terminal() -> Self {
        Self::Terminal(Uuid::new_v4())
    }

    pub(super) fn new_browser() -> Self {
        Self::Browser(Uuid::new_v4())
    }

    pub(super) fn terminal_id(&self) -> Option<Uuid> {
        match self {
            Self::Terminal(id) => Some(*id),
            _ => None,
        }
    }

    pub(super) fn browser_id(&self) -> Option<Uuid> {
        match self {
            Self::Browser(id) => Some(*id),
            _ => None,
        }
    }

    pub(super) fn icon_path(&self) -> &'static str {
        match self {
            Self::Browser(_) => "icons/globe.svg",
            Self::Terminal(_) => "icons/terminal.svg",
            Self::Files => "icons/folder.svg",
            Self::Diff => "icons/file-diff.svg",
            Self::File(path) => right_panel::file_icon_for_path(path),
            Self::GitGraph => "icons/git-commit-horizontal.svg",
        }
    }
}

pub(super) struct WakuPane {
    pub(super) waku: Option<gpui::WeakEntity<Waku>>,
    pub(super) content: fn(&mut Waku, &mut Window, &mut Context<Waku>) -> AnyElement,
}

impl WakuPane {
    pub(super) fn new(
        content: fn(&mut Waku, &mut Window, &mut Context<Waku>) -> AnyElement,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|_| Self {
            waku: None,
            content,
        })
    }

    pub(super) fn bind(&mut self, waku: &Entity<Waku>, cx: &mut Context<Self>) {
        self.waku = Some(waku.downgrade());
        cx.observe(waku, |_, waku, cx| {
            if !waku.read(cx).panels_sliding() {
                cx.notify();
            }
        })
        .detach();
    }
}

impl Render for WakuPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(waku) = self.waku.as_ref().and_then(gpui::WeakEntity::upgrade) else {
            return gpui::div().into_any_element();
        };
        let content = self.content;
        waku.update(cx, |waku, cx| content(waku, window, cx))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LargeFileSlice {
    Head,
    Tail,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LargeFilePreview {
    pub(super) slice: LargeFileSlice,
    pub(super) shown_bytes: usize,
    pub(super) total_bytes: u64,
}

pub(crate) struct MarkdownPreviewState {
    pub(super) view: Rc<RefCell<md::render::MarkdownView>>,
    pub(super) list_state: ListState,
    pub(super) scrollbar: Rc<ScrollbarState>,
}

impl MarkdownPreviewState {
    pub(super) fn new() -> Self {
        Self {
            view: Rc::new(RefCell::new(md::render::MarkdownView::new())),
            list_state: ListState::new(0, ListAlignment::Top, px(360.0)),
            scrollbar: ScrollbarState::new(),
        }
    }
}

pub(super) struct RightPanelFileEditor {
    pub(super) state: Entity<TextInput>,
    pub(super) scroll_handle: ScrollHandle,
    pub(super) scrollbar: Rc<ScrollbarState>,
    pub(super) markdown_preview: Option<MarkdownPreviewState>,
    pub(super) csv_preview: Option<office::CsvPreview>,
    pub(super) image: Option<Arc<gpui::Image>>,
    pub(super) image_view: Option<Entity<image_viewer::ImageViewer>>,
    pub(super) show_svg_source: bool,
    pub(super) show_table_preview: bool,
    /// Side-by-side live preview (editor on the left, rendered preview on the
    /// right) for Markdown, HTML, SVG, and CSV/TSV files.
    pub(super) split_preview: bool,
    /// Debounce counter for live SVG/HTML preview updates while editing in
    /// split mode.
    pub(super) live_preview_epoch: u64,
    #[cfg(target_os = "windows")]
    pub(super) show_html_preview: bool,
    #[cfg(target_os = "windows")]
    pub(super) html_preview: Option<html_preview::HtmlFilePreview>,
    /// Read/format error shown in a dedicated placeholder instead of inside the
    /// code editor buffer.
    pub(super) error: Option<String>,
    /// Whether `error` came from the 8 MiB editable text limit, allowing the
    /// user to opt into a read-only head/tail slice preview.
    pub(super) error_too_large: bool,
    /// Active read-only slice preview for a file exceeding the 8 MiB edit cap.
    pub(super) large_file_preview: Option<LargeFilePreview>,
    pub(super) disk_content: String,
    /// Encoding the file was loaded with; saves write the same encoding back.
    pub(super) encoding: waku_client::workspace::TextFileEncoding,
    pub(super) writable: bool,
    pub(super) dirty: bool,
    /// A read is in flight on the background executor. Set from the moment the
    /// editor is created, because `render` may not touch the filesystem.
    pub(super) reading: bool,
    /// Bumped whenever the editor's idea of the file changes.
    pub(super) read_epoch: u64,
    /// Line and optional column to select and scroll into view once ready.
    pub(super) pending_goto: Option<(usize, Option<usize>)>,
    conflict: Option<right_panel::conflict::SaveConflict>,
}

/// The identity panels hang off: a directory on a host. Every project opens
/// one workspace scope, so Files, Terminal, and GitGraph keep their tabs while
/// switching between projects.
#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct PanelScope {
    pub(super) host: HostKey,
    pub(super) workspace: PathBuf,
}

pub(super) struct RightPanelWorkspaceState {
    pub(super) visible: bool,
    pub(super) surfaces: Vec<RightPanelSurface>,
    pub(super) pinned_files: HashSet<String>,
    pub(super) active_surface: Option<usize>,
    pub(super) tabs_scroll_handle: ScrollHandle,
    pub(super) pending_tab_reveal: Option<usize>,
    pub(super) expanded_paths: HashSet<PathBuf>,
    pub(super) files_selected_path: Option<String>,
    pub(super) file_tree_width: f32,
    pub(super) file_editors: HashMap<String, RightPanelFileEditor>,
    pub(super) office_previews: HashMap<String, office::CachedPreview>,
    pub(super) diff_source: ReviewDiffSource,
    pub(super) diff_snapshot: Option<Arc<ReviewDiffSnapshot>>,
    pub(super) diff_selected_file: Option<usize>,
    pub(super) diff_expanded_paths: HashSet<String>,
    pub(super) diff_view_mode: right_panel::ReviewDiffViewMode,
}

impl RightPanelWorkspaceState {
    pub(super) fn empty(visible: bool) -> Self {
        Self {
            visible,
            surfaces: Vec::new(),
            pinned_files: HashSet::new(),
            active_surface: None,
            tabs_scroll_handle: ScrollHandle::new(),
            pending_tab_reveal: None,
            expanded_paths: HashSet::new(),
            files_selected_path: None,
            file_tree_width: DEFAULT_FILE_TREE_WIDTH,
            file_editors: HashMap::new(),
            office_previews: HashMap::new(),
            diff_source: ReviewDiffSource::default(),
            diff_snapshot: None,
            diff_selected_file: None,
            diff_expanded_paths: HashSet::new(),
            diff_view_mode: right_panel::ReviewDiffViewMode::default(),
        }
    }

    pub(super) fn take_or_closed(
        states: &mut HashMap<PanelScope, Self>,
        scope: &PanelScope,
    ) -> Self {
        states.remove(scope).unwrap_or_else(|| Self::empty(false))
    }
}

/// The bottom panel's half of a workspace's panel state. Terminal tabs belong
/// to the directory they were opened in.
pub(super) struct BottomPanelWorkspaceState {
    pub(super) visible: bool,
    pub(super) maximized: bool,
    pub(super) groups: Vec<SplitGroup>,
    pub(super) active_group: Option<usize>,
    pub(super) tabs_scroll_handle: ScrollHandle,
    pub(super) pending_tab_reveal: Option<usize>,
}

impl BottomPanelWorkspaceState {
    pub(super) fn empty(visible: bool) -> Self {
        Self {
            visible,
            maximized: false,
            groups: Vec::new(),
            active_group: None,
            tabs_scroll_handle: ScrollHandle::new(),
            pending_tab_reveal: None,
        }
    }

    pub(super) fn take_or_closed(
        states: &mut HashMap<PanelScope, Self>,
        scope: &PanelScope,
    ) -> Self {
        states.remove(scope).unwrap_or_else(|| Self::empty(false))
    }
}

use terminal_split::{
    MAX_SPLIT_PANES, ResizeDirection, SPLIT_DIVIDER_SIZE, SplitDividerDrag, SplitGroup,
    SplitMember, SplitTarget, axis_child_sizes,
};

pub struct Waku {
    pub(super) daemon: waku_client::DaemonSupervisor,
    pub(super) daemon_hostname: String,
    pub(super) state: PersistedState,
    pub(super) hosts: waku_client::hosts::HostRegistry,
    pub(super) home_directory: Option<PathBuf>,
    pub(super) command_palette: CommandPaletteUi,
    pub(super) command_palette_open: bool,
    pub(super) settings_search: Entity<TextInput>,
    pub(super) daemon_port_input: Entity<TextInput>,
    pub(super) daemon_origins_input: Entity<TextInput>,
    pub(super) daemon_reconfigure_pending: bool,
    pub(super) daemon_token_revealed: bool,
    pub(super) connections: connections_page::ConnectionsUi,
    pub(super) gateway: gateway::GatewayUiState,
    pub(super) remote_folder_picker: Option<remote_folder_picker::RemoteFolderPicker>,
    pub(super) remote_folder_picker_generation: u64,
    pub(super) host_project_events: HashMap<HostKey, workspace::HostProjectEvents>,
    pub(super) host_disconnected: HashSet<HostKey>,
    pub(super) collapsed_hosts: HashSet<HostKey>,
    pub(super) host_focuses: RefCell<HashMap<HostKey, [FocusHandle; 2]>>,
    pub(super) remote_folder_path_input: Entity<TextInput>,
    pub(super) settings_focus: FocusHandle,
    pub(super) onboarding_add_project_focus: FocusHandle,
    pub(super) automatic_updates_enabled: bool,
    pub(crate) updater_available: bool,
    pub(super) updater_status: crate::updater::UpdateStatus,
    pub(super) updater_button_focus: FocusHandle,
    pub(super) updater_button_hovered: bool,
    pub(super) updater_button_focused: bool,
    pub(super) updater_button_width: Rc<Cell<f32>>,
    pub(super) updater_button_label_reveal: Rc<Cell<f32>>,
    pub(super) updater_button_animation_from_width: f32,
    pub(super) updater_button_animation_from_reveal: f32,
    pub(super) updater_button_animation_generation: u64,
    pub(super) open_in_apps: Rc<Vec<crate::platform::ExternalApp>>,
    pub(super) branch_search: Entity<TextInput>,
    pub(super) branch_create_input: Entity<TextInput>,
    pub(super) branch_picker_mode: BranchPickerMode,
    pub(super) branch_picker_highlight: Option<usize>,
    pub(super) branch_picker_list_state: ListState,
    pub(super) branch_picker_row_cache: RefCell<Vec<crate::git_branch::BranchEntry>>,
    pub(super) branch_snapshots:
        QueryCache<PanelScope, Result<Option<waku_client::git_branch::BranchSnapshot>, String>>,
    pub(super) visible_branch_snapshot:
        Option<(PanelScope, waku_client::git_branch::BranchSnapshot)>,
    pub(super) git_graph_snapshots:
        QueryCache<PanelScope, Result<Option<Arc<waku_client::git::GitGraphSnapshot>>, String>>,
    pub(super) visible_git_graph: Option<(PanelScope, Arc<waku_client::git::GitGraphSnapshot>)>,
    pub(super) git_graph_limits: HashMap<PanelScope, u32>,
    pub(super) git_commit_details:
        QueryCache<(PanelScope, String), Result<waku_client::git::GitCommitDetail, String>>,
    pub(super) git_graph_list_state: ListState,
    pub(super) git_graph_list_rows: usize,
    pub(super) git_graph_list_path: Option<PanelScope>,
    pub(super) git_graph_matches: Option<git_graph::GitGraphMatches>,
    pub(super) git_graph_refs_cache: Option<git_graph::GitGraphRefsCache>,
    pub(super) git_graph_column_ratio: Option<f32>,
    pub(super) git_graph_scrollbar: Rc<ScrollbarState>,
    pub(super) git_graph_search: Entity<TextInput>,
    pub(super) git_graph_focus: FocusHandle,
    pub(super) git_graph_refresh_focus: FocusHandle,
    pub(super) git_graph_refs_focus: FocusHandle,
    pub(super) git_graph_clear_search_focus: FocusHandle,
    pub(super) git_graph_prev_match_focus: FocusHandle,
    pub(super) git_graph_next_match_focus: FocusHandle,
    pub(super) git_graph_load_more_focus: FocusHandle,
    pub(super) git_graph_copy_focus: FocusHandle,
    pub(super) git_graph_detail_scroll: ScrollHandle,
    pub(super) git_graph_cursor: Option<(PanelScope, usize)>,
    pub(super) git_graph_ui: git_graph_actions::GitGraphUi,
    pub(super) git_commit_view: git_commit_view::GitCommitView,
    pub(super) branch_operation_pending: bool,
    pub(super) commit_dialog: Option<commit_dialog::CommitDialogState>,
    pub(super) commit_operation: Option<commit_dialog::CommitOperationState>,
    /// Local `openWorkspace` pushes from CLI clients waiting for a desktop.
    pub(super) open_workspace_tx: Sender<(HostKey, u64, waku_client::OpenWorkspaceRequest)>,
    pub(super) open_workspace_events: Receiver<(HostKey, u64, waku_client::OpenWorkspaceRequest)>,
    pub(super) pending_open_requests: Vec<PendingOpenRequest>,
    /// Project UUIDs currently being removed off the UI thread.
    pub(super) project_deletions: HashSet<Uuid>,
    pub(super) branch_project_snapshot:
        HashMap<PanelScope, Option<waku_client::git_branch::BranchSnapshot>>,
    pub(super) right_panel_file_rename: Option<right_panel::RightPanelFileRename>,
    pub(super) right_panel_file_rename_input: Entity<TextInput>,
    pub(super) right_panel_delete_confirm: Option<right_panel::RightPanelDeleteConfirm>,
    pub(super) right_panel_upload_confirm: Option<right_panel::RightPanelUploadConfirm>,
    pub(super) right_panel_files_drop_target: Option<right_panel::FilesDropTarget>,
    pub(super) right_panel_drag_out_candidate: Option<right_panel::DragOutCandidate>,
    pub(super) files_drag_out_active: bool,
    pub(super) sidebar_visible: bool,
    pub(super) sidebar_width: f32,
    pub(super) right_panel_visible: bool,
    pub(super) right_panel_width: f32,
    pub(super) files_panel_visible: bool,
    pub(super) files_panel_width: f32,
    pub(super) bottom_panel_visible: bool,
    pub(super) bottom_panel_maximized: bool,
    pub(super) bottom_panel_height: f32,
    pub(super) sidebar_slide: Option<motion::WidthTween>,
    pub(super) right_panel_slide: Option<motion::WidthTween>,
    pub(super) bottom_panel_slide: Option<motion::WidthTween>,
    pub(super) sidebar_rendered_width: f32,
    pub(super) right_panel_rendered_width: f32,
    pub(super) bottom_panel_rendered_height: f32,
    pub(super) fps_counter_visible: bool,
    pub(super) panel_resize_drag: Option<PanelResizeDrag>,
    pub(super) right_panel_workspace_states: HashMap<PanelScope, RightPanelWorkspaceState>,
    pub(super) bottom_panel_workspace_states: HashMap<PanelScope, BottomPanelWorkspaceState>,
    pub(super) right_panel_pinned_files: HashSet<String>,
    pub(super) right_panel_surfaces: Vec<RightPanelSurface>,
    pub(super) right_panel_active_surface: Option<usize>,
    pub(super) right_panel_tabs_scroll_handle: ScrollHandle,
    pub(super) right_panel_files_scroll_handle: ScrollHandle,
    pub(super) right_panel_files_scrollbar: Rc<ScrollbarState>,
    pub(super) right_panel_diff_filter: Entity<TextInput>,
    pub(super) right_panel_diff_list_state: ListState,
    pub(super) right_panel_diff_scrollbar: Rc<ScrollbarState>,
    pub(super) right_panel_diff_selection: TranscriptSelection,
    pub(super) right_panel_diff_tree_list_state: ListState,
    pub(super) right_panel_diff_tree_scrollbar: Rc<ScrollbarState>,
    pub(super) file_preview_selection: TranscriptSelection,
    image_viewer: Option<Entity<image_viewer::ImageViewer>>,
    pub(super) office_previews: HashMap<String, office::CachedPreview>,
    pub(super) right_panel_pending_tab_reveal: Option<usize>,
    pub(super) right_panel_pending_terminal_focus: Option<Uuid>,
    pub(super) right_panel_expanded_paths: HashSet<PathBuf>,
    pub(super) right_panel_files_selected_path: Option<String>,
    pub(super) right_panel_file_tree_width: f32,
    pub(super) right_panel_file_editors: HashMap<String, RightPanelFileEditor>,
    pub(super) right_panel_pending_goto: Option<(String, (usize, Option<usize>))>,
    pub(super) file_search: Option<file_search::FileSearch>,
    pub(super) right_panel_diff_source: ReviewDiffSource,
    pub(super) right_panel_diff_snapshot: Option<Arc<ReviewDiffSnapshot>>,
    pub(super) right_panel_diff_refresh: crate::query::RefreshQueue<(PanelScope, ReviewDiffSource)>,
    pub(super) right_panel_diff_error: Option<String>,
    pub(super) right_panel_diff_selected_file: Option<usize>,
    pub(super) right_panel_diff_expanded_paths: HashSet<String>,
    pub(super) right_panel_diff_view_mode: right_panel::ReviewDiffViewMode,
    pub(super) right_panel_diff_tree_rows: RefCell<Vec<right_panel::ReviewDiffTreeRow>>,
    pub(super) right_panel_diff_tree_cursor: Option<usize>,
    pub(super) right_panel_working_tree: Vec<right_panel::WorkingTreeEntry>,
    pub(super) right_panel_tree_refresh: crate::query::RefreshQueue<PanelScope>,
    pub(super) working_trees: QueryCache<PanelScope, Vec<right_panel::WorkingTreeEntry>>,
    pub(super) workspace_queries_stale: bool,
    pub(super) workspace_watch: workspace_watch::WorkspaceWatch,
    pub(super) right_panel_terminal_groups: HashMap<Uuid, SplitGroup>,
    pub(super) terminal_layouts: terminal_persistence::TerminalLayouts,
    pub(super) right_panel_browsers: HashMap<Uuid, Entity<crate::browser::BrowserView>>,
    pub(super) bottom_panel_terminal_groups: Vec<SplitGroup>,
    pub(super) bottom_panel_active_group: Option<usize>,
    pub(super) app_notifications: notifications::AppNotificationQueue,
    pub(super) split_divider_drag: Option<SplitDividerDrag>,
    pub(super) bottom_panel_tabs_scroll_handle: ScrollHandle,
    pub(super) bottom_panel_pending_tab_reveal: Option<usize>,
    pub(super) bottom_panel_pending_terminal_focus: bool,
    pub(super) right_panel_pending_browser_focus: Option<Uuid>,
    pub(super) scene_overlay_enabled: bool,
    pub(super) settings_page: Option<SettingsPage>,
    pub(super) settings_scroll: ScrollHandle,
    pub(super) header_drag_armed: bool,
    pub(super) toast: Option<ToastState>,
    pub(super) toast_generation: u64,
    pub(super) downloads: Vec<ActiveDownload>,
    pub(super) download_generation: u64,
    pub(super) copied_control_feedback: HashMap<String, u64>,
    pub(super) copied_control_generation: u64,
    pub(super) markdown_link_handler: md::render::LinkHandler,
    pub(super) toast_selection: TranscriptSelection,
    pub(super) control_focuses: RefCell<HashMap<String, FocusHandle>>,
    pub(super) sidebar_pane: Entity<WakuPane>,
    pub(super) right_panel_pane: Entity<WakuPane>,
    pub(super) files_panel_pane: Entity<WakuPane>,
    pub(super) bottom_panel_pane: Entity<WakuPane>,
    pub(super) fps_last_frame: Instant,
    pub(super) fps_frame_count: u64,
    pub(super) fps_value: u32,
    pub(super) sidebar_rename_input: Entity<TextInput>,
    pub(super) project_rename: Option<Uuid>,
    pub(super) project_delete_confirm: Option<ProjectDeleteConfirm>,
    pub(super) project_delete_cancel_focus: FocusHandle,
    pub(super) project_delete_confirm_focus: FocusHandle,
    pub(super) menus: RefCell<HashMap<SharedString, ContextMenuHandle>>,
}

#[derive(Clone)]
pub(super) struct ProjectDeleteConfirm {
    pub(super) project_id: Uuid,
    pub(super) title: String,
    pub(super) row_focus: FocusHandle,
}

#[derive(Clone, Debug)]
pub(super) enum OpenWorkspaceTarget {
    Host(HostKey),
    Spec(String),
}

/// A CLI `openWorkspace` request waiting for the host that owns its path.
#[derive(Clone, Debug)]
pub(super) struct PendingOpenRequest {
    pub(super) target: OpenWorkspaceTarget,
    pub(super) path: Option<String>,
    pub(super) path_resolved: bool,
}

impl PendingOpenRequest {
    pub(super) fn from_startup(request: crate::cli::StartupOpenRequest) -> Self {
        let explicit_host = request
            .host
            .map(|spec| spec.trim().to_owned())
            .filter(|spec| !spec.is_empty());
        let (target, path_resolved) = match explicit_host {
            Some(spec) if spec == waku_client::remote::LOCAL_CONNECTION_ID => {
                (OpenWorkspaceTarget::Host(HostKey::Local), false)
            }
            Some(spec) => (OpenWorkspaceTarget::Spec(spec), false),
            None => (OpenWorkspaceTarget::Host(HostKey::Local), false),
        };
        Self {
            target,
            path: request.path,
            path_resolved,
        }
    }
}

use command_palette::CommandPaletteUi;

mod bottom_panel;
mod branches;
mod command_palette;
mod commit_dialog;
mod connections_page;
mod file_search;
mod footer;
mod gateway;
mod git_commit_view;
mod git_graph;
mod git_graph_actions;
mod header;
mod hosts;
#[cfg(target_os = "windows")]
mod html_preview;
mod image_viewer;
mod markdown_images;
mod notifications;
mod office;
mod project_picker;
mod remote_folder_picker;
mod render;
mod right_panel;
mod settings;
mod sidebar;
mod terminal_persistence;
mod terminal_split;
mod window_chrome;
mod workspace;
mod workspace_watch;

pub use command_palette::init as init_command_palette;
pub use commit_dialog::init as init_commit_dialog_keys;
pub use connections_page::init as init_connection_keys;
pub use right_panel::init as init_right_panel_keys;
pub use settings::init as init_settings_keys;
pub use sidebar::init as init_sidebar_keys;

fn mix(mut hash: u64, value: u64) -> u64 {
    hash ^= value
        .wrapping_add(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(hash << 6)
        .wrapping_add(hash >> 2);
    hash
}

impl Waku {
    pub(super) fn menu_handle(
        &self,
        id: impl Into<SharedString>,
        cx: &mut App,
    ) -> ContextMenuHandle {
        self.menu_handle_with(id, cx, |_, _, _| {})
    }

    pub(super) fn menu_handle_with(
        &self,
        id: impl Into<SharedString>,
        cx: &mut App,
        extra: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> ContextMenuHandle {
        let id = id.into();
        if let Some(handle) = self.menus.borrow().get(&id) {
            return handle.clone();
        }
        let handle = ContextMenuHandle::new(cx).on_toggle(extra);
        self.menus.borrow_mut().insert(id, handle.clone());
        handle
    }

    pub(super) fn window_drag_region(
        &self,
        region: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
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

    pub(super) fn transcript_control_focus(
        &self,
        key: impl Into<String>,
        cx: &mut App,
    ) -> FocusHandle {
        self.control_focuses
            .borrow_mut()
            .entry(key.into())
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    pub(super) fn copy_selection_action(
        &mut self,
        _: &CopySelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Terminals, browsers, and text inputs handle copy inside their own
        // key contexts; the window-level binding exists for them to shadow.
        copy_transcript_selection(
            &[
                &self.right_panel_diff_selection,
                &self.git_graph_ui.selection,
                &self.file_preview_selection,
            ],
            cx,
        );
    }

    pub(super) fn primary_workspace_focus(&self, cx: &App) -> FocusHandle {
        if let Some(terminal) = self.active_bottom_panel_terminal() {
            return terminal.read(cx).focus_handle(cx);
        }
        self.onboarding_add_project_focus.clone()
    }

    pub(super) fn focus_primary_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = self.active_bottom_panel_terminal() {
            let focus = terminal.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            self.bottom_panel_pending_terminal_focus = false;
        } else {
            self.bottom_panel_pending_terminal_focus = true;
        }
    }

    pub(super) fn is_terminal_primary_active(&self) -> bool {
        self.selected_project().is_some()
    }

    pub(super) fn selected_project(&self) -> Option<&Project> {
        self.state.selected_project()
    }

    pub(super) fn selected_project_mut(&mut self) -> Option<&mut Project> {
        let id = self.state.selected_project?;
        self.state
            .projects
            .iter_mut()
            .find(|project| project.id == id)
    }

    pub(super) fn selected_host_key(&self) -> HostKey {
        self.state
            .selected_project
            .map(|id| self.hosts.ownership.project(id))
            .unwrap_or(HostKey::Local)
    }

    pub(super) fn remote_connection_name(&self) -> Option<SharedString> {
        match self.selected_host_key() {
            HostKey::Local => None,
            HostKey::Connection(_) => self
                .hosts
                .get(&self.selected_host_key())
                .map(|host| SharedString::from(host.name.clone())),
        }
    }

    pub(super) fn selected_host_disconnected(&self) -> bool {
        self.host_disconnected.contains(&self.selected_host_key())
    }

    pub(super) fn selected_daemon(&self) -> &waku_client::DaemonSupervisor {
        self.hosts
            .get(&self.selected_host_key())
            .map(|host| &host.daemon)
            .unwrap_or(&self.daemon)
    }

    pub(super) fn daemon_for_project(&self, id: Uuid) -> &waku_client::DaemonSupervisor {
        self.hosts
            .get(&self.hosts.ownership.project(id))
            .map(|host| &host.daemon)
            .unwrap_or(&self.daemon)
    }

    pub(super) fn selected_store(&self) -> &StateStore {
        self.hosts
            .get(&self.selected_host_key())
            .map(|host| &host.store)
            .unwrap_or_else(|| &self.hosts.hosts[0].store)
    }

    pub(super) fn selected_workspace_path(&self) -> Option<&Path> {
        self.selected_project()
            .map(|project| project.path.as_path())
    }

    pub(super) fn selected_panel_scope(&self) -> Option<PanelScope> {
        Some(PanelScope {
            host: self.selected_host_key(),
            workspace: self.selected_workspace_path()?.to_path_buf(),
        })
    }

    pub(super) fn workspace_client(&self) -> waku_client::WorkspaceClient {
        waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone())
    }

    pub(super) fn save(&mut self) {
        // Only project mutations write a daemon catalog. Saving preferences,
        // switching tabs or receiving a snapshot must not overwrite a host.
        if let Some(local) = self.hosts.get(&HostKey::Local)
            && let Err(error) = local.store.save_app_files(&self.state)
        {
            eprintln!("could not persist workspace state: {error}");
        }
    }

    fn updater_button_expanded(&self) -> bool {
        self.updater_button_hovered || self.updater_button_focused
    }

    fn begin_updater_button_animation(&mut self, cx: &mut Context<Self>) {
        self.updater_button_animation_from_width = self.updater_button_width.get();
        self.updater_button_animation_from_reveal = self.updater_button_label_reveal.get();
        self.updater_button_animation_generation = self
            .updater_button_animation_generation
            .wrapping_add(1)
            .max(1);
        cx.notify();
    }

    fn set_updater_button_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if self.updater_button_hovered == hovered {
            return;
        }
        let was_expanded = self.updater_button_expanded();
        self.updater_button_hovered = hovered;
        if was_expanded != self.updater_button_expanded() {
            self.begin_updater_button_animation(cx);
        }
    }

    fn set_updater_button_focused(&mut self, focused: bool, cx: &mut Context<Self>) {
        if self.updater_button_focused == focused {
            return;
        }
        let was_expanded = self.updater_button_expanded();
        self.updater_button_focused = focused;
        if was_expanded != self.updater_button_expanded() {
            self.begin_updater_button_animation(cx);
        }
    }

    fn reset_updater_button_animation(&mut self) {
        self.updater_button_hovered = false;
        self.updater_button_focused = false;
        self.updater_button_width
            .set(UPDATER_BUTTON_COLLAPSED_WIDTH);
        self.updater_button_label_reveal.set(0.0);
        self.updater_button_animation_from_width = UPDATER_BUTTON_COLLAPSED_WIDTH;
        self.updater_button_animation_from_reveal = 0.0;
        self.updater_button_animation_generation = 0;
    }

    fn handle_updater_event(
        &mut self,
        event: crate::updater::UpdaterEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            crate::updater::UpdaterEvent::StatusChanged(status) => {
                self.updater_status = status;
                self.reset_updater_button_animation();
                if status == crate::updater::UpdateStatus::Available {
                    self.show_toast_with_tone(tr!("updater.update_available"), ToastTone::Success);
                }
            }
            crate::updater::UpdaterEvent::UpToDate => {
                self.updater_status = crate::updater::UpdateStatus::Idle;
                self.reset_updater_button_animation();
                self.show_success_toast(tr!("updater.up_to_date"));
            }
            crate::updater::UpdaterEvent::Failed(error) => {
                self.updater_status = crate::updater::UpdateStatus::Idle;
                self.reset_updater_button_animation();
                self.show_toast(tr!("updater.failed", error = error));
            }
            #[cfg(target_os = "windows")]
            crate::updater::UpdaterEvent::QuitAndInstall => {
                // The installer changes only the desktop and the new runtime.
                // Quit normally so live shells stay attached to the old daemon.
                let launched = cx
                    .try_global::<crate::updater::UpdaterState>()
                    .and_then(|state| state.0.as_ref())
                    .is_some_and(|updater| updater.launch_staged_installer());
                if launched {
                    cx.quit();
                }
            }
            #[cfg(target_os = "linux")]
            crate::updater::UpdaterEvent::QuitAndInstall => {
                cx.quit();
            }
        }
        cx.notify();
    }

    pub(super) fn show_toast(&mut self, message: impl Into<String>) {
        self.show_toast_with_tone(message, ToastTone::Alert);
    }

    pub(super) fn show_success_toast(&mut self, message: impl Into<String>) {
        self.show_toast_with_tone(message, ToastTone::Success);
    }

    fn show_toast_with_tone(&mut self, message: impl Into<String>, tone: ToastTone) {
        self.toast_selection.selection.borrow_mut().clear();
        self.toast_selection.registry.borrow_mut().clear();
        self.toast_generation = self.toast_generation.wrapping_add(1);
        self.toast = Some(ToastState {
            message: message.into(),
            tone,
            id: self.toast_generation,
            timer_generation: self.toast_generation,
            duration_remaining: DEFAULT_TOAST_DURATION,
            timer_started: None,
            hovered: false,
        });
    }

    pub(super) fn begin_download(
        &mut self,
        name: String,
        cx: &mut Context<Self>,
    ) -> (u64, Arc<AtomicBool>) {
        self.begin_transfer(TransferKind::Download, name, 0, cx)
    }

    pub(super) fn begin_upload(
        &mut self,
        name: String,
        total_bytes: u64,
        cx: &mut Context<Self>,
    ) -> (u64, Arc<AtomicBool>) {
        self.begin_transfer(TransferKind::Upload, name, total_bytes, cx)
    }

    fn begin_transfer(
        &mut self,
        kind: TransferKind,
        name: String,
        total_bytes: u64,
        cx: &mut Context<Self>,
    ) -> (u64, Arc<AtomicBool>) {
        self.download_generation = self.download_generation.wrapping_add(1);
        let id = self.download_generation;
        let cancel = Arc::new(AtomicBool::new(false));
        self.downloads.push(ActiveDownload {
            id,
            kind,
            name,
            total_bytes,
            written: 0,
            cancel: cancel.clone(),
        });
        cx.notify();
        (id, cancel)
    }

    pub(super) fn update_download_progress(
        &mut self,
        id: u64,
        written: u64,
        total_bytes: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(download) = self.downloads.iter_mut().find(|download| download.id == id) {
            download.written = written;
            download.total_bytes = total_bytes;
            cx.notify();
        }
    }

    pub(super) fn end_download(&mut self, id: u64, cx: &mut Context<Self>) {
        let before = self.downloads.len();
        self.downloads.retain(|download| download.id != id);
        if self.downloads.len() != before {
            cx.notify();
        }
    }

    fn cancel_download(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(download) = self.downloads.iter().find(|download| download.id == id) {
            download.cancel.store(true, Ordering::Release);
        }
        self.end_download(id, cx);
    }

    pub(super) fn hide_toast(&mut self) {
        if self.toast.take().is_some() {
            self.toast_selection.selection.borrow_mut().clear();
            self.toast_selection.registry.borrow_mut().clear();
            self.toast_generation = self.toast_generation.wrapping_add(1);
        }
    }

    fn start_toast_dismiss_timer(&mut self, cx: &mut Context<Self>) {
        let Some(toast) = self.toast.as_mut() else {
            return;
        };
        if toast.hovered || toast.timer_started.is_some() {
            return;
        }

        let duration = toast.duration_remaining;
        let generation = toast.timer_generation;
        toast.timer_started = Some(Instant::now());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .toast
                    .as_ref()
                    .is_some_and(|toast| toast.timer_generation == generation && !toast.hovered)
                {
                    this.hide_toast();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn set_toast_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        let Some(toast) = self.toast.as_ref() else {
            return;
        };
        if toast.hovered == hovered {
            return;
        }

        self.toast_generation = self.toast_generation.wrapping_add(1);
        let generation = self.toast_generation;
        let toast = self.toast.as_mut().expect("toast checked above");
        toast.timer_generation = generation;
        toast.hovered = hovered;
        if hovered {
            if let Some(started) = toast.timer_started.take() {
                toast.duration_remaining =
                    paused_toast_duration(toast.duration_remaining, started.elapsed());
            }
        } else {
            toast.timer_started = None;
            self.start_toast_dismiss_timer(cx);
        }
    }

    pub fn new(
        window: &mut Window,
        cx: &mut App,
        daemon: waku_client::DaemonSupervisor,
        startup_open: Option<crate::cli::StartupOpenRequest>,
    ) -> Entity<Self> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let store = StateStore::remote(daemon.clone());
        let daemon_hostname = crate::daemon::local_hostname().unwrap_or_else(|| "this-mac".into());
        // Development checkouts open the repository they were launched from.
        // A packaged release launched from a shortcut has an arbitrary
        // working directory (often the install folder), so it must not seed
        // that directory as a project.
        let fallback_cwd = cfg!(debug_assertions).then_some(cwd);
        let mut state = store.load_or_fresh(fallback_cwd);
        let collapsed_hosts = sidebar::restore_collapsed_hosts(&state.sidebar_collapsed_hosts);
        let home_directory = dirs::home_dir();
        crate::i18n::set_language(state.language);
        window.set_rem_size(px(waku_client::persistence::sanitized_ui_font_size(
            state.ui_font_size,
        )));

        let command_palette_search = cx.new(|cx| {
            TextInput::new(window, cx)
                .clear_on_escape()
                .placeholder(tr!("command_palette.placeholder"))
        });
        let branch_search = cx.new(|cx| {
            TextInput::new(window, cx)
                .clear_on_escape()
                .placeholder(tr!("input.search_branches"))
        });
        let git_graph_search = cx.new(|cx| {
            TextInput::new(window, cx)
                .clear_on_escape()
                .placeholder(tr!("git_graph.search"))
        });
        let git_graph_ui = git_graph_actions::GitGraphUi::new(window, cx);
        let branch_create_input = cx.new(|cx| {
            TextInput::new(window, cx)
                .clear_on_escape()
                .placeholder(tr!("input.new_branch_name"))
        });
        let sidebar_rename_input = cx.new(|cx| TextInput::new(window, cx));
        let settings_search = cx.new(|cx| {
            TextInput::new(window, cx)
                .clear_on_escape()
                .placeholder(tr!("settings.search"))
        });
        let daemon_port = state.daemon_exposure.port.to_string();
        let daemon_origins = state.daemon_exposure.allowed_origins_text();
        let daemon_port_input = cx.new(|cx| {
            let mut input = TextInput::new(window, cx)
                .select_all_on_focus_click()
                .placeholder(tr!("daemon.port_placeholder"));
            input.set_content(daemon_port, cx);
            input
        });
        let daemon_origins_input = cx.new(|cx| {
            let mut input = TextInput::new(window, cx)
                .select_all_on_focus_click()
                .placeholder(tr!("daemon.allowed_origins_placeholder"));
            input.set_content(daemon_origins, cx);
            input
        });
        let connections = connections_page::ConnectionsUi::new(window, cx);
        let gateway = gateway::GatewayUiState::new(window, cx);
        let remote_folder_path_input = cx.new(|cx| TextInput::new(window, cx));
        let right_panel_file_rename_input = cx.new(|cx| TextInput::new(window, cx));
        let right_panel_diff_filter =
            cx.new(|cx| TextInput::new(window, cx).placeholder(tr!("diff.filter_files")));
        let sidebar_pane = WakuPane::new(Waku::sidebar_pane_content, cx);
        let right_panel_pane = WakuPane::new(Waku::right_panel_pane_content, cx);
        let files_panel_pane = WakuPane::new(Waku::files_panel_pane_content, cx);
        let bottom_panel_pane = WakuPane::new(Waku::bottom_panel_pane_content, cx);
        let sidebar_visible = state.sidebar_visible;
        let right_panel_visible = state.right_panel_visible;
        let files_panel_visible = state.files_panel_visible;
        let files_panel_width = sanitize_panel_width(
            state.files_panel_width,
            DEFAULT_FILES_PANEL_WIDTH,
            FILES_PANEL_MIN_WIDTH,
            FILE_TREE_MAX_WIDTH,
        );
        let bottom_panel_visible = state.bottom_panel_visible;
        let sidebar_width = sanitize_panel_width(
            state.sidebar_width,
            DEFAULT_SIDEBAR_WIDTH,
            SIDEBAR_MIN_WIDTH,
            SIDEBAR_MAX_WIDTH,
        );
        let right_panel_width = sanitize_panel_width(
            state.right_panel_width,
            DEFAULT_RIGHT_PANEL_WIDTH,
            RIGHT_PANEL_MIN_WIDTH,
            f32::INFINITY,
        );
        let bottom_panel_height = sanitize_panel_width(
            state.bottom_panel_height,
            DEFAULT_BOTTOM_PANEL_HEIGHT,
            BOTTOM_PANEL_MIN_HEIGHT,
            f32::INFINITY,
        );
        state.sidebar_width = sidebar_width;
        state.right_panel_width = right_panel_width;
        state.bottom_panel_height = bottom_panel_height;
        if state.window_state.is_none() {
            state.window_state = Some(persisted_window_state(
                window.bounds(),
                false,
                window.display(cx).and_then(|display| display.uuid().ok()),
            ));
        }
        crate::theme::apply_theme_preference(state.theme, window, cx);
        crate::platform::set_sidebar_material_width(window, sidebar_width);

        let (open_workspace_tx, open_workspace_events) = crossbeam_channel::unbounded();
        let pending_open_requests = startup_open
            .map(PendingOpenRequest::from_startup)
            .into_iter()
            .collect();
        let branch_picker_list_state = ListState::new(0, ListAlignment::Top, px(152.0));
        let git_graph_list_state =
            ListState::new(0, ListAlignment::Top, px(256.0)).with_uniform_item_height(px(48.0));
        let scene_overlay_enabled = window.enable_scene_overlay().is_ok();
        let (updater_status, updater_events) = cx
            .try_global::<crate::updater::UpdaterState>()
            .and_then(|state| state.0.as_ref())
            .map(|updater| (updater.status(), Some(updater.events())))
            .unwrap_or_default();
        let updater_available = cx
            .try_global::<crate::updater::UpdaterState>()
            .is_some_and(|updater| updater.0.is_some());
        let waku_holder: Rc<RefCell<Option<gpui::WeakEntity<Waku>>>> = Rc::new(RefCell::new(None));
        let link_handler: md::render::LinkHandler = {
            let holder = waku_holder.clone();
            Rc::new(move |target, _, cx| {
                let handled = holder
                    .borrow()
                    .as_ref()
                    .and_then(|waku| {
                        waku.update(cx, |waku, cx| waku.open_markdown_link(target, cx))
                            .ok()
                    })
                    .unwrap_or(false);
                if !handled {
                    cx.open_url(target);
                }
            })
        };
        let entity = cx.new(|cx| {
            let settings_focus = cx.focus_handle();
            let onboarding_add_project_focus = cx.focus_handle();
            let updater_button_focus = cx.focus_handle();
            let project_delete_cancel_focus = cx.focus_handle();
            let project_delete_confirm_focus = cx.focus_handle();
            let git_graph_focus = cx.focus_handle();
            let git_graph_refresh_focus = cx.focus_handle();
            let git_graph_refs_focus = cx.focus_handle();
            let git_graph_clear_search_focus = cx.focus_handle();
            let git_graph_prev_match_focus = cx.focus_handle();
            let git_graph_next_match_focus = cx.focus_handle();
            let git_graph_load_more_focus = cx.focus_handle();
            let git_graph_copy_focus = cx.focus_handle();
            cx.on_focus(&updater_button_focus, window, |this: &mut Self, _, cx| {
                this.set_updater_button_focused(true, cx);
            })
            .detach();
            cx.on_blur(&updater_button_focus, window, |this: &mut Self, _, cx| {
                this.set_updater_button_focused(false, cx);
            })
            .detach();
            if let Some(updater_events) = updater_events {
                cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
                    while let Ok(event) = updater_events.recv().await {
                        if this
                            .update(cx, |this: &mut Self, cx| {
                                this.handle_updater_event(event, cx)
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            cx.observe_window_appearance(window, |this: &mut Self, window, cx| {
                if this.state.theme == ThemePreference::System {
                    crate::theme::apply_theme_preference(this.state.theme, window, cx);
                    cx.notify();
                }
            })
            .detach();
            cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
                this.capture_window_state(window, cx);
            })
            .detach();
            cx.observe_window_activation(window, |this: &mut Self, window, cx| {
                this.workspace_watch.active = window.is_window_active();
                if window.is_window_active() {
                    this.reload_clean_right_panel_file_editors(cx);
                    this.invalidate_workspace_queries(cx);
                }
            })
            .detach();
            cx.on_focus_lost(window, |this: &mut Self, window, cx| {
                if this.command_palette_open {
                    window.focus(&this.command_palette.input.read(cx).focus_handle(cx), cx);
                } else if this.settings_page.is_some() {
                    window.focus(&this.settings_focus, cx);
                } else {
                    window.focus(&this.primary_workspace_focus(cx), cx);
                }
            })
            .detach();
            cx.on_app_quit(|this, cx| {
                let (terminal_done, terminal_wait) = crossbeam_channel::bounded(1);
                this.save_terminal_layouts(cx, Some(terminal_done));
                this.save();
                let gateway_handle = this.take_gateway_for_shutdown();
                let _ = terminal_wait.recv_timeout(Duration::from_secs(3));
                let flush = this
                    .hosts
                    .get(&HostKey::Local)
                    .map(|host| host.store.app_file_flusher());
                let task = cx.background_executor().spawn(async move {
                    if let Some(handle) = gateway_handle {
                        handle.shutdown();
                    }
                    if let Some(flush) = flush {
                        let _ = flush();
                    }
                });
                async move {
                    let _ = task.await;
                }
            })
            .detach();
            cx.subscribe(
                &command_palette_search,
                |this: &mut Self, search, event: &crate::input::InputEvent, cx| {
                    if matches!(event, crate::input::InputEvent::Edited) {
                        let query = search.read(cx).content().to_owned();
                        this.command_palette_query_edited(&query, cx);
                    }
                },
            )
            .detach();
            cx.subscribe(
                &branch_search,
                |this: &mut Self, search, event: &crate::input::InputEvent, cx| {
                    if matches!(event, crate::input::InputEvent::Edited)
                        && this.branch_picker_mode == BranchPickerMode::Browse
                    {
                        if search.read(cx).content().trim().is_empty() {
                            this.branch_picker_highlight = None;
                        } else {
                            this.branch_picker_highlight = Some(0);
                            this.branch_picker_list_state.scroll_to_reveal_item(0);
                        }
                        cx.notify();
                    }
                },
            )
            .detach();
            cx.subscribe(
                &branch_create_input,
                |_: &mut Self, _, event: &crate::input::InputEvent, cx| {
                    if matches!(event, crate::input::InputEvent::Edited) {
                        cx.notify();
                    }
                },
            )
            .detach();
            cx.subscribe(
                &settings_search,
                |_: &mut Self, _, event: &crate::input::InputEvent, cx| {
                    if matches!(event, crate::input::InputEvent::Edited) {
                        cx.notify();
                    }
                },
            )
            .detach();
            cx.subscribe(
                &sidebar_rename_input,
                |this: &mut Self, _, event: &crate::input::InputEvent, cx| match event {
                    crate::input::InputEvent::Submit(_) => this.commit_project_rename(cx),
                    crate::input::InputEvent::Edited if this.project_rename.is_some() => {
                        cx.notify()
                    }
                    _ => {}
                },
            )
            .detach();
            cx.subscribe(
                &remote_folder_path_input,
                |this: &mut Self, _, event: &crate::input::InputEvent, cx| {
                    if matches!(event, crate::input::InputEvent::Submit(_)) {
                        this.browse_typed_remote_folder(cx);
                    }
                },
            )
            .detach();
            for input in connections.inputs() {
                cx.subscribe(
                    input,
                    |this: &mut Self, _, event: &crate::input::InputEvent, cx| match event {
                        crate::input::InputEvent::Submit(_) => this.add_ssh_connection(cx),
                        crate::input::InputEvent::Edited => cx.notify(),
                        _ => {}
                    },
                )
                .detach();
            }
            for input in [&daemon_port_input, &daemon_origins_input] {
                cx.subscribe(
                    input,
                    |this: &mut Self, _, event: &crate::input::InputEvent, cx| match event {
                        crate::input::InputEvent::Submit(_) => {
                            this.apply_daemon_exposure_fields(cx)
                        }
                        crate::input::InputEvent::Edited => cx.notify(),
                        _ => {}
                    },
                )
                .detach();
            }
            for input in gateway.inputs() {
                cx.subscribe(
                    input,
                    |this: &mut Self, _, event: &crate::input::InputEvent, cx| match event {
                        crate::input::InputEvent::Submit(_) => this.apply_gateway_settings(cx),
                        crate::input::InputEvent::Edited => cx.notify(),
                        _ => {}
                    },
                )
                .detach();
            }
            git_graph_ui.subscribe(cx);
            cx.subscribe(
                &git_graph_search,
                |this: &mut Self, _, event: &crate::input::InputEvent, cx| {
                    if matches!(event, crate::input::InputEvent::Edited) {
                        this.on_git_graph_search_edited(cx);
                    }
                },
            )
            .detach();
            cx.subscribe(
                &right_panel_file_rename_input,
                |this: &mut Self, _, event: &crate::input::InputEvent, cx| match event {
                    crate::input::InputEvent::Submit(_) => this.commit_right_panel_file_rename(cx),
                    crate::input::InputEvent::Edited if this.right_panel_file_rename.is_some() => {
                        cx.notify()
                    }
                    _ => {}
                },
            )
            .detach();
            cx.subscribe(
                &right_panel_diff_filter,
                |this: &mut Self, _, event: &crate::input::InputEvent, cx| {
                    if matches!(event, crate::input::InputEvent::Edited) {
                        this.sync_right_panel_diff_tree_rows(cx);
                        cx.notify();
                    }
                },
            )
            .detach();

            #[cfg(target_os = "windows")]
            cx.spawn(async move |_, cx| {
                // Warm up the WebView2 loader and shared environment after
                // startup settles without spawning any renderer process yet.
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                crate::browser::prewarm_webview_runtime();
            })
            .detach();

            // Host connections and daemon disconnects feed the sidebar and the
            // workspace; poll at 1 Hz to avoid blocking the UI thread.
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this
                        .update(cx, |this, cx| {
                            let down = this
                                .hosts
                                .hosts
                                .iter()
                                .filter(|host| host.daemon.is_disconnected())
                                .map(|host| host.key.clone())
                                .collect::<HashSet<_>>();
                            if this.host_disconnected != down {
                                let recovered = this
                                    .host_disconnected
                                    .difference(&down)
                                    .cloned()
                                    .collect::<Vec<_>>();
                                this.host_disconnected = down;
                                for key in recovered {
                                    if key != HostKey::Local
                                        && let Some(identity) = this
                                            .hosts
                                            .get(&key)
                                            .and_then(|host| host.daemon.daemon_identity())
                                        && let Some(existing_key) =
                                            this.hosts.find_same_daemon(&key, &identity)
                                        && !this.host_disconnected.contains(&existing_key)
                                    {
                                        this.retarget_pending_open_requests(&key, &existing_key);
                                        this.disconnect_host(&key, cx);
                                        continue;
                                    }
                                    this.refresh_host_projects(key, cx);
                                }
                                this.sync_gateway_catalog(cx);
                                cx.notify();
                            } else if this.tick_gateway_1s(cx) {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();

            // CLI openWorkspace pushes and catalog changes arrive on
            // background channels; drain them off the frame path.
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                    if this
                        .update(cx, |this, cx| {
                            if this.poll_host_events(cx) {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();

            let hosts = waku_client::hosts::HostRegistry::local(daemon.clone(), &state);
            Self {
                daemon,
                daemon_hostname,
                state,
                hosts,
                home_directory,
                command_palette: CommandPaletteUi::new(command_palette_search),
                command_palette_open: false,
                settings_search,
                daemon_port_input,
                daemon_origins_input,
                daemon_reconfigure_pending: false,
                daemon_token_revealed: false,
                connections,
                gateway,
                remote_folder_picker: None,
                remote_folder_picker_generation: 0,
                host_project_events: HashMap::new(),
                host_disconnected: HashSet::new(),
                collapsed_hosts,
                host_focuses: RefCell::new(HashMap::new()),
                remote_folder_path_input,
                settings_focus,
                onboarding_add_project_focus,
                automatic_updates_enabled: cx
                    .try_global::<crate::updater::UpdaterState>()
                    .and_then(|updater| updater.0.as_ref())
                    .is_some_and(|updater| updater.automatically_checks_for_updates()),
                updater_available,
                updater_status,
                updater_button_focus,
                updater_button_hovered: false,
                updater_button_focused: false,
                updater_button_width: Rc::new(Cell::new(UPDATER_BUTTON_COLLAPSED_WIDTH)),
                updater_button_label_reveal: Rc::new(Cell::new(0.0)),
                updater_button_animation_from_width: UPDATER_BUTTON_COLLAPSED_WIDTH,
                updater_button_animation_from_reveal: 0.0,
                updater_button_animation_generation: 0,
                open_in_apps: Rc::new(Vec::new()),
                branch_search,
                branch_create_input,
                branch_picker_mode: BranchPickerMode::Browse,
                branch_picker_highlight: None,
                branch_picker_list_state,
                branch_picker_row_cache: RefCell::new(Vec::new()),
                branch_snapshots: QueryCache::new(MAX_CACHED_WORKSPACES),
                visible_branch_snapshot: None,
                git_graph_snapshots: QueryCache::new(MAX_CACHED_WORKSPACES),
                visible_git_graph: None,
                git_graph_limits: HashMap::new(),
                git_commit_details: QueryCache::new(32),
                git_graph_list_state,
                git_graph_list_rows: 0,
                git_graph_list_path: None,
                git_graph_matches: None,
                git_graph_refs_cache: None,
                git_graph_column_ratio: None,
                git_graph_scrollbar: ScrollbarState::new(),
                git_graph_search,
                git_graph_focus,
                git_graph_refresh_focus,
                git_graph_refs_focus,
                git_graph_clear_search_focus,
                git_graph_prev_match_focus,
                git_graph_next_match_focus,
                git_graph_load_more_focus,
                git_graph_copy_focus,
                git_graph_detail_scroll: ScrollHandle::new(),
                git_graph_cursor: None,
                git_graph_ui,
                git_commit_view: git_commit_view::GitCommitView::new(),
                branch_operation_pending: false,
                commit_dialog: None,
                commit_operation: None,
                open_workspace_tx,
                open_workspace_events,
                pending_open_requests,
                project_deletions: HashSet::new(),
                branch_project_snapshot: HashMap::new(),
                right_panel_file_rename: None,
                right_panel_file_rename_input,
                right_panel_delete_confirm: None,
                right_panel_upload_confirm: None,
                right_panel_files_drop_target: None,
                right_panel_drag_out_candidate: None,
                files_drag_out_active: false,
                sidebar_visible,
                sidebar_width,
                right_panel_visible,
                right_panel_width,
                files_panel_visible,
                files_panel_width,
                bottom_panel_visible,
                bottom_panel_maximized: false,
                bottom_panel_height,
                sidebar_slide: None,
                right_panel_slide: None,
                bottom_panel_slide: None,
                sidebar_rendered_width: if sidebar_visible { sidebar_width } else { 0.0 },
                right_panel_rendered_width: if right_panel_visible {
                    right_panel_width
                } else {
                    0.0
                },
                bottom_panel_rendered_height: 0.0,
                fps_counter_visible: false,
                panel_resize_drag: None,
                right_panel_workspace_states: HashMap::new(),
                bottom_panel_workspace_states: HashMap::new(),
                right_panel_pinned_files: HashSet::new(),
                right_panel_surfaces: Vec::new(),
                right_panel_active_surface: None,
                right_panel_tabs_scroll_handle: ScrollHandle::new(),
                right_panel_files_scroll_handle: ScrollHandle::new(),
                right_panel_files_scrollbar: ScrollbarState::new(),
                right_panel_diff_filter,
                right_panel_diff_list_state: ListState::new(0, ListAlignment::Top, px(512.0)),
                right_panel_diff_scrollbar: ScrollbarState::new(),
                right_panel_diff_selection: TranscriptSelection::default(),
                right_panel_diff_tree_list_state: ListState::new(0, ListAlignment::Top, px(180.0))
                    .with_uniform_item_height(px(30.0)),
                right_panel_diff_tree_scrollbar: ScrollbarState::new(),
                file_preview_selection: TranscriptSelection::default(),
                image_viewer: None,
                office_previews: HashMap::new(),
                right_panel_pending_tab_reveal: None,
                right_panel_pending_terminal_focus: None,
                right_panel_expanded_paths: HashSet::new(),
                right_panel_files_selected_path: None,
                right_panel_file_tree_width: DEFAULT_FILE_TREE_WIDTH,
                right_panel_file_editors: HashMap::new(),
                right_panel_pending_goto: None,
                file_search: None,
                right_panel_diff_source: ReviewDiffSource::default(),
                right_panel_diff_snapshot: None,
                right_panel_diff_refresh: Default::default(),
                right_panel_diff_error: None,
                right_panel_diff_selected_file: None,
                right_panel_diff_expanded_paths: HashSet::new(),
                right_panel_diff_view_mode: right_panel::ReviewDiffViewMode::default(),
                right_panel_diff_tree_rows: RefCell::new(Vec::new()),
                right_panel_diff_tree_cursor: None,
                right_panel_working_tree: Vec::new(),
                right_panel_tree_refresh: Default::default(),
                working_trees: QueryCache::new(MAX_CACHED_WORKSPACES),
                workspace_queries_stale: false,
                workspace_watch: workspace_watch::WorkspaceWatch::new(window.is_window_active()),
                right_panel_terminal_groups: HashMap::new(),
                terminal_layouts: terminal_persistence::TerminalLayouts::default(),
                right_panel_browsers: HashMap::new(),
                bottom_panel_terminal_groups: Vec::new(),
                bottom_panel_active_group: None,
                app_notifications: notifications::AppNotificationQueue::default(),
                split_divider_drag: None,
                bottom_panel_tabs_scroll_handle: ScrollHandle::new(),
                bottom_panel_pending_tab_reveal: None,
                bottom_panel_pending_terminal_focus: false,
                right_panel_pending_browser_focus: None,
                scene_overlay_enabled,
                settings_page: (cfg!(debug_assertions)
                    && std::env::var_os("NAREL_DEBUG_SETTINGS").is_some())
                .then_some(SettingsPage::General),
                settings_scroll: ScrollHandle::new(),
                header_drag_armed: false,
                toast: None,
                toast_generation: 0,
                downloads: Vec::new(),
                download_generation: 0,
                copied_control_feedback: HashMap::new(),
                copied_control_generation: 0,
                markdown_link_handler: link_handler,
                toast_selection: TranscriptSelection::default(),
                control_focuses: RefCell::new(HashMap::new()),
                sidebar_pane: sidebar_pane.clone(),
                right_panel_pane: right_panel_pane.clone(),
                files_panel_pane: files_panel_pane.clone(),
                bottom_panel_pane: bottom_panel_pane.clone(),
                fps_last_frame: Instant::now(),
                fps_frame_count: 0,
                fps_value: 0,
                sidebar_rename_input,
                project_rename: None,
                project_delete_confirm: None,
                project_delete_cancel_focus,
                project_delete_confirm_focus,
                menus: RefCell::new(HashMap::new()),
            }
        });
        *waku_holder.borrow_mut() = Some(entity.downgrade());
        for pane in [
            &sidebar_pane,
            &right_panel_pane,
            &files_panel_pane,
            &bottom_panel_pane,
        ] {
            pane.update(cx, |pane, cx| pane.bind(&entity, cx));
        }
        entity.update(cx, |this, cx| {
            this.start_terminal_persistence(cx);
            this.start_connections_load(cx);
            this.start_gateway_load(cx);
            this.detect_open_in_apps(cx);
            this.start_workspace_watch(cx);
            this.refresh_workspace_surfaces(cx);
            this.restore_selected_project_panels(cx);
            // Register every daemon's project-change subscription and load
            // remote host catalogs.
            this.reconnect_saved_hosts(cx);
            this.restart_open_workspace_sync();
            this.bottom_panel_pending_terminal_focus = true;
        });
        entity
    }
}
