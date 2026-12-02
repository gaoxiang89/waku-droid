//! Desktop-owned preferences and RPC proxies for daemon-owned task state.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Command, DaemonExposureSettings, DaemonSettings, DaemonSupervisor, ResponsePayload};
use waku_protocol::computer_use::ComputerAppGrant;
use waku_protocol::i18n::AppLanguage;
use waku_protocol::identity::DATA_DIRECTORY_NAME;
use waku_protocol::model::{
    AgentSession, FavoriteModel, Project, ProviderKind, ProviderResumeCursor,
    ProviderSessionHistory, ProviderSessionSummary, RuntimeMode,
};
use waku_protocol::theme::ThemePreference;

pub use waku_protocol::persistence::{
    ComposerDraft, ComposerDraftAttachment, ComposerDraftChange, ComposerDraftKey,
    ComposerDraftTarget, ComposerDrafts, SessionMessageMatch,
};

const STATE_VERSION: u32 = 5;
const APP_STATE_VERSION: u32 = 1;

pub const DEFAULT_SIDEBAR_WIDTH: f32 = 252.0;
pub const DEFAULT_RIGHT_PANEL_WIDTH: f32 = 460.0;
pub const DEFAULT_BOTTOM_PANEL_HEIGHT: f32 = 260.0;

/// Direction of task history inside each sidebar workspace group.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarOrdering {
    #[default]
    Newest,
    Oldest,
}

/// Saved center-column preference. A later launch opens in this mode.
/// Showing the other column for the rest of the current session does not
/// write a new value here.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    /// Chat transcript and composer occupy the center column, with the
    /// terminal available as a bottom drawer.
    #[default]
    Chat,
    /// The terminal fills the center column directly, deferring unused chat
    /// provider and billing background probes until the chat column is shown.
    TerminalFirst,
}

impl WorkspaceMode {
    pub const ALL: [Self; 2] = [Self::Chat, Self::TerminalFirst];
}

fn default_sidebar_visibility() -> bool {
    true
}

fn default_right_panel_visibility() -> bool {
    false
}

fn default_bottom_panel_visibility() -> bool {
    false
}

fn default_computer_use_enabled() -> bool {
    false
}

fn default_ui_font_size() -> f32 {
    DEFAULT_UI_FONT_SIZE
}

fn default_code_font_size() -> f32 {
    DEFAULT_CODE_FONT_SIZE
}

fn default_render_math() -> bool {
    true
}

fn default_terminal_copy_on_select() -> bool {
    true
}

fn default_provider() -> ProviderKind {
    ProviderKind::Codex
}

fn default_sidebar_width() -> f32 {
    DEFAULT_SIDEBAR_WIDTH
}

fn default_right_panel_width() -> f32 {
    DEFAULT_RIGHT_PANEL_WIDTH
}

fn default_files_panel_width() -> f32 {
    240.0
}

fn default_bottom_panel_height() -> f32 {
    DEFAULT_BOTTOM_PANEL_HEIGHT
}

fn default_chat_split_ratio() -> f32 {
    0.5
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RememberedModelTraits {
    provider: ProviderKind,
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    service_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_window: Option<String>,
}

/// Remote composer-draft proxy. Draft bytes and attachments remain owned by
/// the daemon even though the desktop keeps an in-memory editing snapshot.
#[derive(Clone)]
pub struct ComposerDraftStore {
    daemon: DaemonSupervisor,
    save_state: Arc<Mutex<ComposerDraftSaveState>>,
}

#[derive(Default)]
struct ComposerDraftSaveState {
    snapshot: ComposerDrafts,
    latest_generation: u64,
}

impl ComposerDraftStore {
    pub fn remote(daemon: DaemonSupervisor) -> Self {
        Self {
            daemon,
            save_state: Arc::new(Mutex::new(ComposerDraftSaveState::default())),
        }
    }

    pub fn load(&self) -> io::Result<ComposerDrafts> {
        match self
            .daemon
            .client()
            .request(Uuid::nil(), Uuid::nil(), Command::LoadComposerDrafts)
            .map_err(to_io_error)?
        {
            ResponsePayload::ComposerDrafts { drafts } => {
                self.save_state.lock().snapshot = drafts.clone();
                Ok(drafts)
            }
            _ => Err(io::Error::other(
                "Waku daemon returned an invalid composer-drafts response",
            )),
        }
    }

    pub fn save(&self, drafts: ComposerDrafts, generation: u64) -> io::Result<()> {
        // Serialize this client's detached background saves and compare only
        // against its last local snapshot. A second client may add or remove
        // other keys without those changes being interpreted as ours.
        let mut state = self.save_state.lock();
        if generation < state.latest_generation {
            return Ok(());
        }
        let changes = composer_draft_changes(&state.snapshot, &drafts);
        if changes.is_empty() {
            state.latest_generation = generation;
            return Ok(());
        }
        match self
            .daemon
            .client()
            .request(
                Uuid::nil(),
                Uuid::nil(),
                Command::ApplyComposerDraftChanges { changes },
            )
            .map_err(to_io_error)?
        {
            ResponsePayload::Ack => {
                state.snapshot = drafts;
                state.latest_generation = generation;
                Ok(())
            }
            _ => Err(io::Error::other(
                "Waku daemon returned an invalid composer-drafts save response",
            )),
        }
    }
}

fn composer_draft_changes(
    previous: &ComposerDrafts,
    next: &ComposerDrafts,
) -> Vec<ComposerDraftChange> {
    let mut changes = Vec::new();
    collect_composer_draft_changes(
        &previous.new_sessions,
        &next.new_sessions,
        |project_id| ComposerDraftTarget::NewSession { project_id },
        &mut changes,
    );
    collect_composer_draft_changes(
        &previous.sessions,
        &next.sessions,
        |session_id| ComposerDraftTarget::Session { session_id },
        &mut changes,
    );
    changes
}

fn collect_composer_draft_changes(
    previous: &HashMap<Uuid, ComposerDraft>,
    next: &HashMap<Uuid, ComposerDraft>,
    target: impl Fn(Uuid) -> ComposerDraftTarget,
    changes: &mut Vec<ComposerDraftChange>,
) {
    for (id, draft) in next {
        if previous.get(id) != Some(draft) {
            changes.push(ComposerDraftChange {
                target: target(*id),
                draft: Some(draft.clone()),
            });
        }
    }
    for id in previous.keys() {
        if !next.contains_key(id) {
            changes.push(ComposerDraftChange {
                target: target(*id),
                draft: None,
            });
        }
    }
}

/// Last observed main-window frame in logical pixels. GPUI window bounds are
/// relative to the display the window sits on, so the frame only means
/// something together with `display` — the stable display UUID (Zed persists
/// the same pair; display *ids* renumber across reboots and replugs). While
/// the window is maximized or fullscreen these bounds keep the floating frame
/// the window returns to, not the screen-filling one.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct PersistedWindowState {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct AppSettings {
    pub favorite_models: Vec<FavoriteModel>,
    pub theme: ThemePreference,
    pub language: AppLanguage,
    /// Base text size for the interface, in pixels: chrome and prose are
    /// authored against the 14px default and scale from it. Hand-edited
    /// values are clamped when applied.
    pub ui_font_size: f32,
    /// Text size for code surfaces — the file editor, diffs, code blocks,
    /// and tool output — in pixels. Hand-edited values are clamped when
    /// applied.
    pub code_font_size: f32,
    pub render_math: bool,
    pub terminal_copy_on_select: bool,
    pub workspace_mode: WorkspaceMode,
    pub daemon_exposure: DaemonExposureSettings,
    /// Preferred target of the header's "open project in app" control, by
    /// catalog id. `None` — and an id no longer installed — fall back to the
    /// platform file manager.
    pub open_in_app: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            favorite_models: Vec::new(),
            theme: ThemePreference::System,
            language: AppLanguage::default(),
            ui_font_size: DEFAULT_UI_FONT_SIZE,
            code_font_size: DEFAULT_CODE_FONT_SIZE,
            render_math: true,
            terminal_copy_on_select: true,
            workspace_mode: WorkspaceMode::default(),
            daemon_exposure: DaemonExposureSettings::default(),
            open_in_app: None,
        }
    }
}

pub const DEFAULT_UI_FONT_SIZE: f32 = 14.0;
pub const DEFAULT_CODE_FONT_SIZE: f32 = 13.0;

/// Bounds a possibly hand-edited font size to something the layout survives.
fn sanitized_font_size(size: f32, fallback: f32) -> f32 {
    if size.is_finite() {
        size.clamp(9.0, 24.0)
    } else {
        fallback
    }
}

pub fn sanitized_ui_font_size(size: f32) -> f32 {
    sanitized_font_size(size, DEFAULT_UI_FONT_SIZE)
}

pub fn sanitized_code_font_size(size: f32) -> f32 {
    sanitized_font_size(size, DEFAULT_CODE_FONT_SIZE)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct AppState {
    app_state_version: u32,
    #[serde(default)]
    selected_project: Option<Uuid>,
    #[serde(default)]
    selected_session: Option<Uuid>,
    #[serde(default = "default_provider")]
    last_provider: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_account_id: Option<String>,
    #[serde(default)]
    last_runtime_mode: RuntimeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_service_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_context_window: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    remembered_model_traits: Vec<RememberedModelTraits>,
    #[serde(default = "default_sidebar_visibility")]
    sidebar_visible: bool,
    #[serde(default = "default_right_panel_visibility")]
    right_panel_visible: bool,
    #[serde(default)]
    files_panel_visible: bool,
    #[serde(default = "default_files_panel_width")]
    files_panel_width: f32,
    #[serde(default = "default_bottom_panel_visibility")]
    bottom_panel_visible: bool,
    #[serde(default = "default_sidebar_width")]
    sidebar_width: f32,
    #[serde(default)]
    sidebar_ordering: SidebarOrdering,
    #[serde(default)]
    sidebar_show_archived: bool,
    #[serde(default)]
    sidebar_collapsed_hosts: Vec<String>,
    #[serde(default)]
    sidebar_collapsed_groups: Vec<String>,
    /// Desktop-local workspace visibility; daemon history remains intact.
    #[serde(default)]
    closed_project_ids: HashSet<Uuid>,
    #[serde(default = "default_right_panel_width")]
    right_panel_width: f32,
    #[serde(default = "default_bottom_panel_height")]
    bottom_panel_height: f32,
    #[serde(default = "default_chat_split_ratio")]
    chat_split_ratio: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chat_split_session: Option<Uuid>,
    #[serde(default)]
    chat_split_focused_right: bool,
    /// Whether markdown files in the right panel open as a rendered preview
    /// instead of source. One global mode, not per file.
    #[serde(default)]
    markdown_preview: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window_state: Option<PersistedWindowState>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PersistedState {
    pub version: u32,
    pub projects: Vec<Project>,
    pub sessions: Vec<AgentSession>,
    pub selected_project: Option<Uuid>,
    pub selected_session: Option<Uuid>,
    pub last_provider: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_account_id: Option<String>,
    #[serde(default)]
    pub last_runtime_mode: RuntimeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_service_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_context_window: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remembered_model_traits: Vec<RememberedModelTraits>,
    #[serde(default)]
    pub favorite_models: Vec<FavoriteModel>,
    #[serde(default)]
    pub theme: ThemePreference,
    #[serde(default)]
    pub language: AppLanguage,
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: f32,
    #[serde(default = "default_code_font_size")]
    pub code_font_size: f32,
    #[serde(default = "default_render_math")]
    pub render_math: bool,
    #[serde(default = "default_terminal_copy_on_select")]
    pub terminal_copy_on_select: bool,
    #[serde(default)]
    pub workspace_mode: WorkspaceMode,
    #[serde(default)]
    pub daemon_exposure: DaemonExposureSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_in_app: Option<String>,
    #[serde(default = "default_sidebar_visibility")]
    pub sidebar_visible: bool,
    #[serde(default = "default_right_panel_visibility")]
    pub right_panel_visible: bool,
    #[serde(default)]
    pub files_panel_visible: bool,
    #[serde(default = "default_files_panel_width")]
    pub files_panel_width: f32,
    #[serde(default = "default_bottom_panel_visibility")]
    pub bottom_panel_visible: bool,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f32,
    #[serde(default)]
    pub sidebar_ordering: SidebarOrdering,
    #[serde(default)]
    pub sidebar_show_archived: bool,
    #[serde(default)]
    pub sidebar_collapsed_hosts: Vec<String>,
    #[serde(default)]
    pub sidebar_collapsed_groups: Vec<String>,
    #[serde(default)]
    pub closed_project_ids: HashSet<Uuid>,
    /// Reject already queued catalog snapshots after a confirmed deletion.
    #[serde(skip)]
    pub deleted_project_ids: HashSet<Uuid>,
    #[serde(default = "default_right_panel_width")]
    pub right_panel_width: f32,
    #[serde(default = "default_bottom_panel_height")]
    pub bottom_panel_height: f32,
    /// Share of the chat column the left pane takes in a split chat.
    #[serde(default = "default_chat_split_ratio")]
    pub chat_split_ratio: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_split_session: Option<Uuid>,
    #[serde(default)]
    pub chat_split_focused_right: bool,
    /// Whether markdown files in the right panel open as a rendered preview
    /// instead of source. One global mode, not per file.
    #[serde(default)]
    pub markdown_preview: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_state: Option<PersistedWindowState>,
    #[serde(default = "default_computer_use_enabled")]
    pub computer_use_enabled: bool,
    #[serde(default)]
    pub computer_use_allowed_apps: Vec<ComputerAppGrant>,
    #[serde(default)]
    pub disabled_providers: Vec<ProviderKind>,
    #[serde(default)]
    pub provider_binary_overrides: HashMap<ProviderKind, String>,
    #[serde(default)]
    pub provider_accounts: Vec<waku_protocol::ProviderAccount>,
    #[serde(skip)]
    daemon_settings_extra: BTreeMap<String, serde_json::Value>,
    #[serde(skip)]
    dirty_sessions: HashSet<Uuid>,
}

impl PersistedState {
    pub fn session_mut(&mut self, id: Uuid) -> Option<&mut AgentSession> {
        let session = self.sessions.iter_mut().find(|session| session.id == id)?;
        self.dirty_sessions.insert(id);
        Some(session)
    }

    pub fn mark_session_dirty(&mut self, id: Uuid) {
        self.dirty_sessions.insert(id);
    }

    pub fn push_session(&mut self, session: AgentSession) {
        self.dirty_sessions.insert(session.id);
        self.sessions.push(session);
    }

    pub fn empty() -> Self {
        Self {
            version: STATE_VERSION,
            projects: Vec::new(),
            sessions: Vec::new(),
            selected_project: None,
            selected_session: None,
            last_provider: ProviderKind::Codex,
            last_account_id: None,
            last_runtime_mode: RuntimeMode::default(),
            last_model: None,
            last_reasoning_effort: None,
            last_service_tier: None,
            last_context_window: None,
            remembered_model_traits: Vec::new(),
            favorite_models: Vec::new(),
            theme: ThemePreference::System,
            language: AppLanguage::default(),
            ui_font_size: DEFAULT_UI_FONT_SIZE,
            code_font_size: DEFAULT_CODE_FONT_SIZE,
            render_math: true,
            terminal_copy_on_select: true,
            workspace_mode: WorkspaceMode::default(),
            daemon_exposure: DaemonExposureSettings::default(),
            open_in_app: None,
            sidebar_visible: true,
            right_panel_visible: false,
            files_panel_visible: false,
            files_panel_width: default_files_panel_width(),
            bottom_panel_visible: false,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            sidebar_ordering: SidebarOrdering::Newest,
            sidebar_show_archived: false,
            sidebar_collapsed_hosts: Vec::new(),
            sidebar_collapsed_groups: Vec::new(),
            closed_project_ids: HashSet::new(),
            deleted_project_ids: HashSet::new(),
            right_panel_width: DEFAULT_RIGHT_PANEL_WIDTH,
            bottom_panel_height: DEFAULT_BOTTOM_PANEL_HEIGHT,
            chat_split_ratio: default_chat_split_ratio(),
            chat_split_session: None,
            chat_split_focused_right: false,
            markdown_preview: false,
            window_state: None,
            computer_use_enabled: false,
            computer_use_allowed_apps: Vec::new(),
            disabled_providers: Vec::new(),
            provider_binary_overrides: HashMap::new(),
            provider_accounts: Vec::new(),
            daemon_settings_extra: BTreeMap::new(),
            dirty_sessions: HashSet::new(),
        }
    }

    pub fn fresh(cwd: PathBuf) -> Self {
        let project = Project::from_path(cwd);
        let session = AgentSession::new(project.id, ProviderKind::Codex);
        Self {
            selected_project: Some(project.id),
            selected_session: Some(session.id),
            projects: vec![project],
            sessions: vec![session],
            ..Self::empty()
        }
    }

    pub fn new_session(&self, project_id: Uuid, provider: ProviderKind) -> AgentSession {
        let mut session = AgentSession::new(project_id, provider);
        session.runtime_mode = self.last_runtime_mode;
        if provider == self.last_provider {
            if provider.supports_multiple_accounts() {
                session.account_id.clone_from(&self.last_account_id);
            }
            session.model.clone_from(&self.last_model);
            session
                .reasoning_effort
                .clone_from(&self.last_reasoning_effort);
            session.service_tier.clone_from(&self.last_service_tier);
            session.context_window.clone_from(&self.last_context_window);
        }
        session
    }

    pub fn project_is_open(&self, project_id: Uuid) -> bool {
        !self.closed_project_ids.contains(&project_id)
            && !self.deleted_project_ids.contains(&project_id)
    }

    pub fn remember_model_traits(
        &mut self,
        provider: ProviderKind,
        model: &str,
        reasoning_effort: Option<String>,
        service_tier: Option<String>,
        context_window: Option<String>,
    ) {
        let existing = self
            .remembered_model_traits
            .iter()
            .position(|traits| traits.provider == provider && traits.model == model);
        if reasoning_effort.is_none() && service_tier.is_none() && context_window.is_none() {
            if let Some(index) = existing {
                self.remembered_model_traits.remove(index);
            }
            return;
        }
        if let Some(index) = existing {
            let traits = &mut self.remembered_model_traits[index];
            traits.reasoning_effort = reasoning_effort;
            traits.service_tier = service_tier;
            traits.context_window = context_window;
        } else {
            self.remembered_model_traits.push(RememberedModelTraits {
                provider,
                model: model.to_owned(),
                reasoning_effort,
                service_tier,
                context_window,
            });
        }
    }

    pub fn model_traits_for(
        &self,
        provider: ProviderKind,
        model: &str,
    ) -> (Option<String>, Option<String>, Option<String>) {
        self.remembered_model_traits
            .iter()
            .find(|traits| traits.provider == provider && traits.model == model)
            .map(|traits| {
                (
                    traits.reasoning_effort.clone(),
                    traits.service_tier.clone(),
                    traits.context_window.clone(),
                )
            })
            .unwrap_or_default()
    }

    pub fn daemon_settings(&self) -> DaemonSettings {
        DaemonSettings {
            computer_use_enabled: self.computer_use_enabled,
            computer_use_allowed_apps: self.computer_use_allowed_apps.clone(),
            disabled_providers: self.disabled_providers.clone(),
            provider_binary_overrides: self.provider_binary_overrides.clone(),
            provider_accounts: self.provider_accounts.clone(),
            extra: self.daemon_settings_extra.clone(),
        }
    }

    pub fn apply_daemon_settings(&mut self, settings: DaemonSettings) {
        // Computer Use is prohibited, so a stored enablement cannot leave
        // this client believing it is on.
        self.computer_use_enabled =
            crate::computer_use::resolve_enabled(settings.computer_use_enabled);
        self.computer_use_allowed_apps = settings.computer_use_allowed_apps;
        self.disabled_providers = settings.disabled_providers;
        self.provider_binary_overrides = settings.provider_binary_overrides;
        self.provider_accounts = settings.provider_accounts;
        self.daemon_settings_extra = settings.extra;
    }

    fn app_settings(&self) -> AppSettings {
        AppSettings {
            favorite_models: self.favorite_models.clone(),
            theme: self.theme,
            language: self.language,
            ui_font_size: self.ui_font_size,
            code_font_size: self.code_font_size,
            render_math: self.render_math,
            terminal_copy_on_select: self.terminal_copy_on_select,
            workspace_mode: self.workspace_mode,
            daemon_exposure: self.daemon_exposure.clone(),
            open_in_app: self.open_in_app.clone(),
        }
    }

    fn app_state(&self) -> AppState {
        AppState {
            app_state_version: APP_STATE_VERSION,
            selected_project: self.selected_project,
            selected_session: self.persistable_selected_session(),
            last_provider: self.last_provider,
            last_account_id: self.last_account_id.clone(),
            last_runtime_mode: self.last_runtime_mode,
            last_model: self.last_model.clone(),
            last_reasoning_effort: self.last_reasoning_effort.clone(),
            last_service_tier: self.last_service_tier.clone(),
            last_context_window: self.last_context_window.clone(),
            remembered_model_traits: self.remembered_model_traits.clone(),
            sidebar_visible: self.sidebar_visible,
            right_panel_visible: self.right_panel_visible,
            files_panel_visible: self.files_panel_visible,
            files_panel_width: self.files_panel_width,
            bottom_panel_visible: self.bottom_panel_visible,
            sidebar_width: self.sidebar_width,
            sidebar_ordering: self.sidebar_ordering,
            sidebar_show_archived: self.sidebar_show_archived,
            sidebar_collapsed_hosts: self.sidebar_collapsed_hosts.clone(),
            sidebar_collapsed_groups: self.sidebar_collapsed_groups.clone(),
            closed_project_ids: self.closed_project_ids.clone(),
            right_panel_width: self.right_panel_width,
            bottom_panel_height: self.bottom_panel_height,
            chat_split_ratio: self.chat_split_ratio,
            chat_split_session: self.persistable_chat_split_session(),
            chat_split_focused_right: self.persistable_chat_split_session().is_some()
                && self.chat_split_focused_right,
            markdown_preview: self.markdown_preview,
            window_state: self.window_state,
        }
    }

    fn apply_app_settings(&mut self, settings: AppSettings) {
        self.favorite_models = settings.favorite_models;
        self.theme = settings.theme;
        self.language = settings.language;
        self.ui_font_size = sanitized_ui_font_size(settings.ui_font_size);
        self.code_font_size = sanitized_code_font_size(settings.code_font_size);
        self.render_math = settings.render_math;
        self.terminal_copy_on_select = settings.terminal_copy_on_select;
        self.workspace_mode = settings.workspace_mode;
        self.daemon_exposure = settings.daemon_exposure;
        self.open_in_app = settings.open_in_app;
    }

    fn apply_app_state(&mut self, app_state: AppState) {
        self.selected_project = app_state.selected_project;
        self.selected_session = app_state.selected_session;
        self.last_provider = app_state.last_provider;
        self.last_account_id = app_state.last_account_id;
        self.last_runtime_mode = app_state.last_runtime_mode;
        self.last_model = app_state.last_model;
        self.last_reasoning_effort = app_state.last_reasoning_effort;
        self.last_service_tier = app_state.last_service_tier;
        self.last_context_window = app_state.last_context_window;
        self.remembered_model_traits = app_state.remembered_model_traits;
        self.sidebar_visible = app_state.sidebar_visible;
        self.right_panel_visible = app_state.right_panel_visible;
        self.files_panel_visible = app_state.files_panel_visible;
        self.files_panel_width = app_state.files_panel_width;
        self.bottom_panel_visible = app_state.bottom_panel_visible;
        self.sidebar_width = app_state.sidebar_width;
        self.sidebar_ordering = app_state.sidebar_ordering;
        self.sidebar_show_archived = app_state.sidebar_show_archived;
        self.sidebar_collapsed_hosts = app_state.sidebar_collapsed_hosts;
        self.sidebar_collapsed_groups = app_state.sidebar_collapsed_groups;
        self.closed_project_ids = app_state.closed_project_ids;
        self.right_panel_width = app_state.right_panel_width;
        self.chat_split_ratio = app_state.chat_split_ratio;
        self.chat_split_session = app_state.chat_split_session;
        self.chat_split_focused_right = app_state.chat_split_focused_right;
        self.bottom_panel_height = app_state.bottom_panel_height;
        self.markdown_preview = app_state.markdown_preview;
        self.window_state = app_state.window_state;
    }

    fn persistable_selected_session(&self) -> Option<Uuid> {
        self.selected_session.filter(|selected| {
            self.sessions
                .iter()
                .any(|session| session.id == *selected && session.has_started())
        })
    }

    fn persistable_chat_split_session(&self) -> Option<Uuid> {
        let selected = self.persistable_selected_session()?;
        self.chat_split_session.filter(|split_id| {
            *split_id != selected
                && self.sessions.iter().any(|session| {
                    session.id == *split_id
                        && !session.archived
                        && session.has_started()
                        && self.project_is_open(session.project_id)
                })
        })
    }

    fn ensure_runtime_session(&mut self) {
        if self
            .selected_project
            .is_some_and(|id| !self.project_is_open(id))
        {
            self.selected_project = None;
            self.selected_session = None;
        }
        // A saved selection may belong to a host that has not reconnected yet.
        // Preserve its identity until that host's catalog joins the window.
        if self.selected_session.is_some()
            && self
                .selected_project
                .is_some_and(|id| !self.projects.iter().any(|project| project.id == id))
        {
            return;
        }
        if self
            .selected_session
            .is_some_and(|selected| self.sessions.iter().any(|session| session.id == selected))
        {
            self.reconcile_persisted_chat_split();
            return;
        }
        self.selected_session = None;
        let Some(project_id) = self
            .selected_project
            .filter(|selected| self.projects.iter().any(|project| project.id == *selected))
        else {
            self.reconcile_persisted_chat_split();
            return;
        };
        let session = self.new_session(project_id, self.last_provider);
        self.selected_session = Some(session.id);
        self.sessions.push(session);
        self.reconcile_persisted_chat_split();
    }

    fn reconcile_persisted_chat_split(&mut self) {
        let valid = self.selected_session.is_some()
            && self.chat_split_session != self.selected_session
            && self.chat_split_session.is_some_and(|split_id| {
                self.sessions.iter().find(|s| s.id == split_id).is_none_or(|session| {
                    !session.archived && self.project_is_open(session.project_id)
                })
            });
        if !valid {
            self.chat_split_session = None;
            self.chat_split_focused_right = false;
        }
    }

    fn migrate_loaded(&mut self) {
        for session in &mut self.sessions {
            let checkpoint_totals_current = session.turns.iter().all(|turn| {
                turn.checkpoint
                    .as_ref()
                    .is_none_or(waku_protocol::model::Checkpoint::totals_are_current)
            });
            let before = (
                session.turns.len(),
                session.last_reply_at,
                session.provider_cursor.is_some(),
            );
            session.migrate_legacy_state();
            session.backfill_last_reply_at();
            if !checkpoint_totals_current
                || before
                    != (
                        session.turns.len(),
                        session.last_reply_at,
                        session.provider_cursor.is_some(),
                    )
            {
                self.dirty_sessions.insert(session.id);
            }
        }
        self.version = STATE_VERSION;
        normalize_computer_app_grants(&mut self.computer_use_allowed_apps);
        self.backfill_remembered_selection();
    }

    fn backfill_remembered_selection(&mut self) {
        let Some(session) = self
            .selected_session
            .and_then(|selected| self.sessions.iter().find(|session| session.id == selected))
            .cloned()
        else {
            return;
        };
        if self.last_model.is_none() {
            self.last_model = session.model;
        }
        if self.last_reasoning_effort.is_none() {
            self.last_reasoning_effort = session.reasoning_effort;
        }
        if self.last_service_tier.is_none() {
            self.last_service_tier = session.service_tier;
        }
        if self.last_context_window.is_none() {
            self.last_context_window = session.context_window;
        }
    }
}

fn configuration_directory() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(".narel")
}

/// Saved WSL and SSH connections live beside `app.json`; they describe how
/// this desktop reaches other hosts and never cross to a daemon.
pub(crate) fn default_connections_path() -> PathBuf {
    default_app_settings_path().with_file_name("connections.json")
}

fn default_app_settings_path() -> PathBuf {
    if cfg!(debug_assertions) {
        StateStore::default_path().with_file_name("app.json")
    } else {
        configuration_directory().join("app.json")
    }
}

fn default_app_state_path() -> PathBuf {
    StateStore::default_path().with_file_name("state.json")
}

fn read_app_state_file(path: &Path) -> Option<AppState> {
    let bytes = fs::read(path).ok()?;
    let app_state = serde_json::from_slice::<AppState>(&bytes).ok()?;
    (app_state.app_state_version == APP_STATE_VERSION).then_some(app_state)
}

/// Read the last persisted window frame ahead of the full state load. The
/// main window opens before the daemon connection and `StateStore` exist, and
/// `WindowOptions` needs its frame at `open_window` time.
pub fn load_window_state() -> Option<PersistedWindowState> {
    read_app_state_file(&default_app_state_path())?.window_state
}

fn default_legacy_settings_paths() -> Vec<PathBuf> {
    if cfg!(debug_assertions) {
        vec![StateStore::default_path().with_file_name("settings.json")]
    } else {
        vec![configuration_directory().join("settings.json")]
    }
}

fn read_app_settings_source(
    app_settings_path: &Path,
    legacy_settings_paths: &[PathBuf],
) -> io::Result<Option<(Vec<u8>, bool)>> {
    match fs::read(app_settings_path) {
        Ok(bytes) => return Ok(Some((bytes, true))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    for path in legacy_settings_paths {
        match fs::read(path) {
            Ok(bytes) => return Ok(Some((bytes, false))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// Load the app-owned launch settings before the managed daemon starts.
/// Missing settings are initialized immediately so its bearer token remains
/// stable between this process launch and the later UI state load.
pub fn load_or_create_app_settings() -> io::Result<AppSettings> {
    let path = default_app_settings_path();
    let source = read_app_settings_source(&path, &default_legacy_settings_paths())?;
    let loaded_from_primary = source.as_ref().is_some_and(|(_, primary)| *primary);
    let token_was_persisted = source
        .as_ref()
        .and_then(|(bytes, _)| serde_json::from_slice::<serde_json::Value>(bytes).ok())
        .and_then(|value| {
            value
                .get("daemon_exposure")
                .and_then(|daemon| daemon.get("token"))
                .and_then(serde_json::Value::as_str)
                .map(|token| !token.trim().is_empty())
        })
        .unwrap_or(false);
    let mut settings: AppSettings = source
        .map(|(bytes, _)| serde_json::from_slice::<AppSettings>(&bytes).map_err(to_io_error))
        .transpose()?
        .unwrap_or_default();
    let generated_token = settings.daemon_exposure.ensure_token();
    if !loaded_from_primary || !token_was_persisted || generated_token {
        write_json_atomically(&path, &settings)?;
    }
    Ok(settings)
}

/// A write gate and load ticket share one atomic so an old result cannot
/// reopen persistence after a newer reconnect/load has started.
#[derive(Clone, Default)]
pub struct TaskStateLoadGate(Arc<AtomicU64>);

impl TaskStateLoadGate {
    pub fn begin(&self) -> u64 {
        let previous = self
            .0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                Some((value | 1).wrapping_add(1))
            })
            .expect("load generation update cannot fail");
        (previous | 1).wrapping_add(1)
    }

    pub fn complete(&self, ticket: u64) -> bool {
        self.0
            .compare_exchange(ticket, ticket | 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn loaded(&self) -> bool {
        self.0.load(Ordering::Acquire) & 1 == 1
    }
}

struct AppFileQueue {
    pending_settings: Option<AppSettings>,
    pending_state: Option<AppState>,
    last_settings_bytes: Option<Vec<u8>>,
    enqueued_seq: u64,
    completed_seq: u64,
    last_error: Option<String>,
    shutdown: bool,
    exited: bool,
}

struct AppFileWriterShared {
    app_settings_path: PathBuf,
    app_state_path: PathBuf,
    queue: Mutex<AppFileQueue>,
    wake: Condvar,
    flushed: Condvar,
}

/// Coalesced single-writer background thread for local desktop JSON files
/// (`app.json` and `state.json`). Enqueueing from the UI thread swaps the
/// latest pending snapshot under a brief lock and never touches disk; rapid
/// saves (such as 1 Hz streaming checkpoints) coalesce into one atomic write.
struct AppFileWriter {
    shared: Arc<AppFileWriterShared>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl AppFileWriter {
    fn new(app_settings_path: PathBuf, app_state_path: PathBuf) -> Self {
        Self {
            shared: Arc::new(AppFileWriterShared {
                app_settings_path,
                app_state_path,
                queue: Mutex::new(AppFileQueue {
                    pending_settings: None,
                    pending_state: None,
                    last_settings_bytes: None,
                    enqueued_seq: 0,
                    completed_seq: 0,
                    last_error: None,
                    shutdown: false,
                    exited: false,
                }),
                wake: Condvar::new(),
                flushed: Condvar::new(),
            }),
            thread: Mutex::new(None),
        }
    }

    fn seed_last_settings(&self, encoded: Option<Vec<u8>>) {
        self.shared.queue.lock().last_settings_bytes = encoded;
    }

    fn ensure_started(&self) -> io::Result<()> {
        let mut handle = self.thread.lock();
        if handle.is_some() {
            return Ok(());
        }
        let shared = Arc::clone(&self.shared);
        let spawned = std::thread::Builder::new()
            .name("waku-app-file-writer".into())
            .spawn(move || run_app_file_writer(shared))?;
        *handle = Some(spawned);
        Ok(())
    }

    fn enqueue(&self, settings: AppSettings, state: AppState) -> io::Result<()> {
        if self.ensure_started().is_err() {
            // Extreme fallback if OS thread creation fails: persist inline so
            // state is never silently dropped.
            return self.write_inline(settings, state);
        }
        let previous_error = {
            let mut queue = self.shared.queue.lock();
            queue.pending_settings = Some(settings);
            queue.pending_state = Some(state);
            queue.enqueued_seq = queue.enqueued_seq.saturating_add(1);
            self.shared.wake.notify_one();
            queue.last_error.take()
        };
        previous_error.map_or(Ok(()), |message| Err(io::Error::other(message)))
    }

    fn write_inline(&self, settings: AppSettings, state: AppState) -> io::Result<()> {
        let encoded = serde_json::to_vec(&settings).map_err(to_io_error)?;
        let should_write_settings =
            self.shared.queue.lock().last_settings_bytes.as_deref() != Some(encoded.as_slice());
        if should_write_settings {
            write_json_atomically(&self.shared.app_settings_path, &settings)?;
            self.shared.queue.lock().last_settings_bytes = Some(encoded);
        }
        write_json_atomically(&self.shared.app_state_path, &state)
    }

    fn flush(&self) -> io::Result<()> {
        flush_app_file_writer(&self.shared)
    }

    fn flusher(&self) -> impl FnOnce() -> io::Result<()> + Send + 'static {
        let shared = Arc::clone(&self.shared);
        move || flush_app_file_writer(&shared)
    }
}

impl Drop for AppFileWriter {
    fn drop(&mut self) {
        {
            let mut queue = self.shared.queue.lock();
            queue.shutdown = true;
            self.shared.wake.notify_one();
        }
        if let Some(handle) = self.thread.lock().take() {
            let _ = handle.join();
        }
    }
}

fn flush_app_file_writer(shared: &AppFileWriterShared) -> io::Result<()> {
    let mut queue = shared.queue.lock();
    let target = queue.enqueued_seq;
    while queue.completed_seq < target && !queue.exited {
        shared.flushed.wait(&mut queue);
    }
    queue
        .last_error
        .take()
        .map_or(Ok(()), |message| Err(io::Error::other(message)))
}

fn run_app_file_writer(shared: Arc<AppFileWriterShared>) {
    loop {
        let (settings, state, seq, prev_settings_bytes) = {
            let mut queue = shared.queue.lock();
            while queue.pending_settings.is_none()
                && queue.pending_state.is_none()
                && !queue.shutdown
            {
                shared.wake.wait(&mut queue);
            }
            if queue.pending_settings.is_none() && queue.pending_state.is_none() && queue.shutdown {
                queue.exited = true;
                shared.flushed.notify_all();
                return;
            }
            (
                queue.pending_settings.take(),
                queue.pending_state.take(),
                queue.enqueued_seq,
                queue.last_settings_bytes.clone(),
            )
        };

        let mut updated_settings_bytes = None;
        let mut write_error: Option<io::Error> = None;

        if let Some(settings) = settings {
            match serde_json::to_vec(&settings).map_err(to_io_error) {
                Ok(encoded) => {
                    if prev_settings_bytes.as_deref() != Some(encoded.as_slice()) {
                        match write_json_atomically(&shared.app_settings_path, &settings) {
                            Ok(()) => updated_settings_bytes = Some(encoded),
                            Err(error) => write_error = Some(error),
                        }
                    }
                }
                Err(error) => write_error = Some(error),
            }
        }
        if let Some(state) = state
            && let Err(error) = write_json_atomically(&shared.app_state_path, &state)
        {
            write_error.get_or_insert(error);
        }

        let mut queue = shared.queue.lock();
        if let Some(encoded) = updated_settings_bytes {
            queue.last_settings_bytes = Some(encoded);
        }
        if let Some(error) = write_error {
            eprintln!("could not persist local desktop state: {error}");
            queue.last_error = Some(error.to_string());
        }
        if seq > queue.completed_seq {
            queue.completed_seq = seq;
        }
        shared.flushed.notify_all();
    }
}

/// Desktop state store: app files stay local, task data crosses RPC.
pub struct StateStore {
    path: PathBuf,
    app_state_path: PathBuf,
    app_settings_path: PathBuf,
    legacy_settings_paths: Vec<PathBuf>,
    daemon: DaemonSupervisor,
    remote_default_cwd: Mutex<Option<PathBuf>>,
    /// A task snapshot may only be written after this client has successfully
    /// loaded the daemon's authoritative state. Falling back to an empty UI
    /// after a transient RPC failure must never turn the next ordinary save
    /// into a destructive replacement of the daemon database.
    task_state_loaded: TaskStateLoadGate,
    /// Off-thread coalesced writer for `app.json` and `state.json`. Several
    /// windows share `app.json`, so it rewrites that file only when this window
    /// changed a setting; an idle window must not revert another window's edit.
    app_file_writer: AppFileWriter,
}

impl StateStore {
    pub fn default_path() -> PathBuf {
        if cfg!(debug_assertions) {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .and_then(Path::parent)
                .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")))
                .join("temp")
                .join("app.db")
        } else {
            dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join(DATA_DIRECTORY_NAME)
                .join("app.db")
        }
    }

    pub fn remote(daemon: DaemonSupervisor) -> Self {
        let app_state_path = default_app_state_path();
        let app_settings_path = default_app_settings_path();
        let app_file_writer = AppFileWriter::new(app_settings_path.clone(), app_state_path.clone());
        Self {
            app_state_path,
            app_settings_path,
            legacy_settings_paths: default_legacy_settings_paths(),
            path: Self::default_path(),
            daemon,
            remote_default_cwd: Mutex::new(None),
            task_state_loaded: TaskStateLoadGate::default(),
            app_file_writer,
        }
    }

    pub fn session_message_search(
        &self,
        query: String,
        limit: usize,
    ) -> impl FnOnce() -> io::Result<Vec<SessionMessageMatch>> + Send + 'static {
        let daemon = self.daemon.clone();
        move || match daemon
            .client()
            .request(
                Uuid::nil(),
                Uuid::nil(),
                Command::SearchSessionMessages { query, limit },
            )
            .map_err(to_io_error)?
        {
            ResponsePayload::SessionMessageMatches { matches } => Ok(matches),
            _ => Err(io::Error::other(
                "Waku daemon returned an invalid message-search response",
            )),
        }
    }

    pub fn provider_sessions(
        &self,
        provider: ProviderKind,
        account_id: Option<String>,
        limit: usize,
    ) -> impl FnOnce() -> io::Result<Vec<ProviderSessionSummary>> + Send + 'static {
        let daemon = self.daemon.clone();
        move || match daemon
            .client()
            .request(
                Uuid::nil(),
                Uuid::nil(),
                Command::ListProviderSessions {
                    provider,
                    limit,
                    account_id,
                },
            )
            .map_err(to_io_error)?
        {
            ResponsePayload::ProviderSessions { sessions } => Ok(sessions),
            _ => Err(io::Error::other(
                "Waku daemon returned an invalid provider-session response",
            )),
        }
    }

    pub fn provider_session_history(
        &self,
        cursor: ProviderResumeCursor,
        cwd: PathBuf,
        account_id: Option<String>,
    ) -> impl FnOnce() -> io::Result<ProviderSessionHistory> + Send + 'static {
        let daemon = self.daemon.clone();
        move || match daemon
            .client()
            .request(
                Uuid::nil(),
                Uuid::nil(),
                Command::LoadProviderSession {
                    cursor,
                    cwd,
                    account_id,
                },
            )
            .map_err(to_io_error)?
        {
            ResponsePayload::ProviderSessionHistory { history } => Ok(history),
            _ => Err(io::Error::other(
                "Waku daemon returned an invalid provider-session history response",
            )),
        }
    }

    pub fn load_or_fresh(&self, cwd: PathBuf) -> PersistedState {
        let mut state = match self.load() {
            Ok(state) => {
                self.mark_task_state_loaded();
                state
            }
            Err(_) if cwd.parent().is_none() => PersistedState::empty(),
            Err(_) => PersistedState::fresh(cwd),
        };
        if state.projects.is_empty()
            && state.deleted_project_ids.is_empty()
            && let Some(cwd) = self.remote_default_cwd.lock().clone()
            && cwd.parent().is_some()
        {
            let project = Project::from_path(cwd);
            let session = state.new_session(project.id, state.last_provider);
            state.selected_project = Some(project.id);
            state.selected_session = Some(session.id);
            state.projects.push(project);
            state.push_session(session);
        }
        state.ensure_runtime_session();
        if let Some(selected) = state.selected_session
            && let Some(session) = state
                .sessions
                .iter_mut()
                .find(|session| session.id == selected)
        {
            let _ = self.hydrate(session);
        }
        if let Some(split_id) = state.chat_split_session
            && let Some(session) = state
                .sessions
                .iter_mut()
                .find(|session| session.id == split_id)
        {
            let _ = self.hydrate(session);
        }
        state
    }

    pub fn load(&self) -> io::Result<PersistedState> {
        let (projects, mut sessions, default_cwd, deleted_project_ids) = match self
            .daemon
            .client()
            .request(Uuid::nil(), Uuid::nil(), Command::LoadTaskState)
            .map_err(to_io_error)?
        {
            ResponsePayload::TaskState {
                projects,
                sessions,
                default_cwd,
                projectless_root,
                deleted_project_ids,
            } => {
                // A window on a WSL or SSH daemon adds that host's root
                // instead of replacing the local one other windows rely on.
                match projectless_root {
                    Some(root) if self.daemon.connection().is_some() => {
                        waku_protocol::projectless::add_workspace_root(root);
                    }
                    root => waku_protocol::projectless::set_workspace_root(root),
                }
                (projects, sessions, default_cwd, deleted_project_ids)
            }
            _ => {
                return Err(io::Error::other(
                    "Waku daemon returned an invalid task-state response",
                ));
            }
        };
        restore_task_state_skeletons(&mut sessions);
        *self.remote_default_cwd.lock() = Some(default_cwd);
        let mut state = PersistedState::empty();
        state.deleted_project_ids.extend(deleted_project_ids);
        state.projects = projects;
        state.sessions = sessions;
        let app_settings_missing = !self.app_settings_path.is_file();
        if let Some(settings) = self.read_app_settings()? {
            state.apply_app_settings(settings);
        }
        let app_state = read_app_state_file(&self.app_state_path);
        let app_state_missing = app_state.is_none();
        if let Some(app_state) = app_state {
            state.apply_app_state(app_state);
        }
        state.migrate_loaded();
        if app_settings_missing {
            let settings = state.app_settings();
            if write_json_atomically(&self.app_settings_path, &settings).is_ok() {
                self.app_file_writer
                    .seed_last_settings(serde_json::to_vec(&settings).ok());
            }
        } else {
            self.app_file_writer
                .seed_last_settings(serde_json::to_vec(&state.app_settings()).ok());
        }
        if app_state_missing {
            let _ = write_json_atomically(&self.app_state_path, &state.app_state());
        }
        Ok(state)
    }

    pub fn hydrate(&self, session: &mut AgentSession) -> io::Result<()> {
        if session.detail_loaded {
            return Ok(());
        }
        match hydrate_session(&self.daemon, session.id)? {
            Some(stored) => {
                *session = stored;
                Ok(())
            }
            None => {
                session.detail_loaded = true;
                Ok(())
            }
        }
    }

    pub fn save(&self, state: &mut PersistedState) -> io::Result<()> {
        let projects = state.projects.iter().map(|project| project.id).collect();
        let sessions = state.sessions.iter().map(|session| session.id).collect();
        self.save_partition(state, &projects, &sessions, true)
    }

    /// Blocks until every queued `app.json` / `state.json` write has landed on
    /// disk. Intended for graceful shutdown and tests.
    pub fn flush_app_files(&self) -> io::Result<()> {
        self.app_file_writer.flush()
    }

    /// Returns a sendable closure that flushes queued app-file writes off the
    /// UI thread (for example inside GPUI's `on_app_quit` background task).
    pub fn app_file_flusher(&self) -> impl FnOnce() -> io::Result<()> + Send + 'static {
        self.app_file_writer.flusher()
    }

    pub fn task_state_loaded(&self) -> bool {
        self.task_state_loaded.loaded()
    }

    /// Call only after the host's complete catalog has been merged. An RPC
    /// failure never grants permission to replace its authoritative snapshot.
    pub fn mark_task_state_loaded(&self) {
        let ticket = self.task_state_loaded.begin();
        self.task_state_loaded.complete(ticket);
    }

    pub fn task_state_load_gate(&self) -> TaskStateLoadGate {
        self.task_state_loaded.clone()
    }

    pub fn save_partition(
        &self,
        state: &mut PersistedState,
        project_ids: &HashSet<Uuid>,
        session_ids: &HashSet<Uuid>,
        write_app_files: bool,
    ) -> io::Result<()> {
        if write_app_files {
            self.app_file_writer
                .enqueue(state.app_settings(), state.app_state())?;
        }
        let (command, dirty_ids) =
            task_state_save_command(state, project_ids, session_ids, self.task_state_loaded())?;
        self.daemon
            .client()
            .notify(Uuid::nil(), Uuid::nil(), command)
            .map_err(to_io_error)?;
        state.dirty_sessions.retain(|id| !dirty_ids.contains(id));
        Ok(())
    }

    pub fn remove_session(&self, session_id: Uuid) -> io::Result<()> {
        self.daemon
            .client()
            .notify(session_id, Uuid::nil(), Command::RemoveSession)
            .map_err(to_io_error)
    }

    pub fn blob_sweep(&self) -> impl FnOnce() + Send + 'static {
        let daemon = self.daemon.clone();
        move || {
            let _ = daemon
                .client()
                .request(Uuid::nil(), Uuid::nil(), Command::SweepBlobs);
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read_app_settings(&self) -> io::Result<Option<AppSettings>> {
        let source =
            read_app_settings_source(&self.app_settings_path, &self.legacy_settings_paths)?;
        source
            .map(|(bytes, _)| serde_json::from_slice(&bytes).map_err(to_io_error))
            .transpose()
    }
}

fn task_state_save_command(
    state: &PersistedState,
    project_ids: &HashSet<Uuid>,
    session_ids: &HashSet<Uuid>,
    loaded: bool,
) -> io::Result<(Command, HashSet<Uuid>)> {
    if !loaded {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "task state was not loaded; refusing to overwrite daemon data",
        ));
    }
    let dirty_ids = state
        .dirty_sessions
        .intersection(session_ids)
        .copied()
        .collect::<HashSet<_>>();
    let sessions = state
        .sessions
        .iter()
        .filter(|session| dirty_ids.contains(&session.id))
        .cloned()
        .collect();
    let live_session_ids = state
        .sessions
        .iter()
        .filter(|session| session_ids.contains(&session.id))
        .map(|session| session.id)
        .collect();
    Ok((
        Command::SaveTaskState {
            projects: state
                .projects
                .iter()
                .filter(|project| project_ids.contains(&project.id))
                .cloned()
                .collect(),
            live_session_ids,
            sessions,
        },
        dirty_ids,
    ))
}

/// Fetches one daemon-owned session. Remote image materialization is kept
/// separate so presentation code can show the transcript before large blobs
/// finish crossing the daemon boundary.
pub fn hydrate_session(
    daemon: &DaemonSupervisor,
    session_id: Uuid,
) -> io::Result<Option<AgentSession>> {
    match daemon
        .client()
        .request(
            Uuid::nil(),
            Uuid::nil(),
            Command::HydrateSession { session_id },
        )
        .map_err(to_io_error)?
    {
        ResponsePayload::Session { session } => Ok(session),
        _ => Err(io::Error::other(
            "Waku daemon returned an invalid session-hydration response",
        )),
    }
}

pub(crate) fn write_json_atomically(path: &Path, value: &impl Serialize) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec_pretty(value).map_err(to_io_error)?;
    let temporary = unique_temp_path(path);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let result = (|| -> io::Result<()> {
        let mut file = options.open(&temporary)?;
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn unique_temp_path(path: &Path) -> PathBuf {
    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".tmp.{}.{seq}", std::process::id()));
    PathBuf::from(os)
}

fn restore_task_state_skeletons(sessions: &mut [AgentSession]) {
    for session in sessions {
        session.detail_loaded = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn superseded_load_cannot_reopen_the_host_write_gate() {
        let gate = TaskStateLoadGate::default();
        assert!(!gate.loaded());
        let first = gate.begin();
        assert!(gate.complete(first));
        assert!(gate.loaded());
        let old_load = gate.begin();
        let reconnect = gate.begin();
        assert!(!gate.complete(old_load));
        assert!(!gate.loaded());
        assert!(gate.complete(reconnect));
        assert!(gate.loaded());
    }

    #[test]
    fn failed_host_load_cannot_produce_a_replacement_snapshot() {
        let mut state = PersistedState::fresh("/local".into());
        let id = state.sessions[0].id;
        state.mark_session_dirty(id);
        let result = task_state_save_command(&state, &HashSet::new(), &HashSet::new(), false);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotConnected);
        assert!(state.dirty_sessions.contains(&id));
    }

    #[test]
    fn save_partition_excludes_other_hosts_and_keeps_clean_live_sessions() {
        let mut state = PersistedState::fresh("/local".into());
        let local = state.projects[0].id;
        let local_session = state.sessions[0].id;
        let remote = Project::from_path("/remote".into());
        let remote_session = AgentSession::new(remote.id, ProviderKind::Codex);
        state.mark_session_dirty(local_session);
        state.push_session(remote_session.clone());
        state.projects.push(remote.clone());
        let (command, dirty) = task_state_save_command(
            &state,
            &HashSet::from([remote.id]),
            &HashSet::from([remote_session.id]),
            true,
        )
        .unwrap();
        let Command::SaveTaskState {
            projects,
            live_session_ids,
            sessions,
        } = command
        else {
            panic!("wrong command")
        };
        assert_eq!(
            projects
                .iter()
                .map(|project| project.id)
                .collect::<Vec<_>>(),
            vec![remote.id]
        );
        assert!(!projects.iter().any(|project| project.id == local));
        assert_eq!(live_session_ids, vec![remote_session.id]);
        assert_eq!(
            sessions
                .iter()
                .map(|session| session.id)
                .collect::<Vec<_>>(),
            vec![remote_session.id]
        );
        assert_eq!(dirty, HashSet::from([remote_session.id]));
        state.dirty_sessions.remove(&remote_session.id);
        let (command, _) = task_state_save_command(
            &state,
            &HashSet::from([remote.id]),
            &HashSet::from([remote_session.id]),
            true,
        )
        .unwrap();
        let Command::SaveTaskState {
            live_session_ids,
            sessions,
            ..
        } = command
        else {
            panic!("wrong command")
        };
        assert_eq!(live_session_ids, vec![remote_session.id]);
        assert!(sessions.is_empty());
        assert!(state.dirty_sessions.contains(&local_session));
    }

    #[test]
    fn loaded_host_can_save_an_empty_catalog_after_its_last_project_is_removed() {
        let (command, _) = task_state_save_command(
            &PersistedState::empty(),
            &HashSet::new(),
            &HashSet::new(),
            true,
        )
        .unwrap();
        assert!(
            matches!(command, Command::SaveTaskState { projects, live_session_ids, sessions } if projects.is_empty() && live_session_ids.is_empty() && sessions.is_empty())
        );
    }

    #[test]
    fn math_rendering_defaults_on_and_persists_as_an_app_preference() {
        let defaults: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(defaults.render_math);
        let mut state = PersistedState::empty();
        assert!(state.render_math);
        state.render_math = false;
        let settings = serde_json::to_value(state.app_settings()).unwrap();
        assert_eq!(settings["render_math"], false);
        assert!(
            serde_json::to_value(state.app_state())
                .unwrap()
                .get("render_math")
                .is_none()
        );
        let mut restored = PersistedState::empty();
        restored.apply_app_settings(serde_json::from_value(settings).unwrap());
        assert!(!restored.render_math);
    }

    #[test]
    fn terminal_copy_on_select_defaults_on_and_persists_as_an_app_preference() {
        let defaults: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(defaults.terminal_copy_on_select);
        let mut state = PersistedState::empty();
        assert!(state.terminal_copy_on_select);
        state.terminal_copy_on_select = false;
        let settings = serde_json::to_value(state.app_settings()).unwrap();
        assert_eq!(settings["terminal_copy_on_select"], false);
        assert!(
            serde_json::to_value(state.app_state())
                .unwrap()
                .get("terminal_copy_on_select")
                .is_none()
        );
        let mut restored = PersistedState::empty();
        restored.apply_app_settings(serde_json::from_value(settings).unwrap());
        assert!(!restored.terminal_copy_on_select);
    }

    #[test]
    fn workspace_mode_defaults_to_chat_and_persists_as_an_app_preference() {
        let defaults: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults.workspace_mode, WorkspaceMode::Chat);
        let mut state = PersistedState::empty();
        assert_eq!(state.workspace_mode, WorkspaceMode::Chat);
        state.workspace_mode = WorkspaceMode::TerminalFirst;
        let settings = serde_json::to_value(state.app_settings()).unwrap();
        assert_eq!(settings["workspace_mode"], "terminal_first");
        assert!(
            serde_json::to_value(state.app_state())
                .unwrap()
                .get("workspace_mode")
                .is_none()
        );
        let mut restored = PersistedState::empty();
        restored.apply_app_settings(serde_json::from_value(settings).unwrap());
        assert_eq!(restored.workspace_mode, WorkspaceMode::TerminalFirst);
    }

    #[test]
    fn desktop_settings_paths_are_build_specific() {
        let app_settings_path = default_app_settings_path();
        let legacy_settings_paths = default_legacy_settings_paths();

        #[cfg(debug_assertions)]
        {
            let state_path = StateStore::default_path();
            assert_eq!(app_settings_path, state_path.with_file_name("app.json"));
            assert_eq!(
                legacy_settings_paths,
                [state_path.with_file_name("settings.json")]
            );
        }

        #[cfg(not(debug_assertions))]
        {
            assert_eq!(
                app_settings_path,
                configuration_directory().join("app.json")
            );
            assert_eq!(
                legacy_settings_paths,
                [configuration_directory().join("settings.json")]
            );
        }
    }

    #[test]
    fn legacy_app_state_defaults_sidebar_presentation() {
        let state: AppState = serde_json::from_str(r#"{"app_state_version":1}"#).unwrap();

        assert_eq!(state.sidebar_ordering, SidebarOrdering::Newest);
        assert_eq!(state.last_runtime_mode, RuntimeMode::FullAccess);
        assert!(!state.sidebar_show_archived);
        assert!(state.sidebar_collapsed_hosts.is_empty());
        assert!(state.sidebar_collapsed_groups.is_empty());
        assert!(state.closed_project_ids.is_empty());
        assert!(!state.files_panel_visible);
        assert_eq!(state.files_panel_width, default_files_panel_width());
    }

    #[test]
    fn independent_files_panel_layout_roundtrips() {
        let mut state = PersistedState::empty();
        state.files_panel_visible = true;
        state.files_panel_width = 310.0;
        state.right_panel_visible = false;
        let encoded = serde_json::to_value(state.app_state()).unwrap();
        let mut restored = PersistedState::empty();
        restored.apply_app_state(serde_json::from_value(encoded).unwrap());
        assert!(restored.files_panel_visible);
        assert_eq!(restored.files_panel_width, 310.0);
        assert!(!restored.right_panel_visible);
    }

    #[test]
    fn chat_split_ratio_roundtrips_and_defaults() {
        let mut state = PersistedState::empty();
        assert_eq!(state.chat_split_ratio, default_chat_split_ratio());
        state.chat_split_ratio = 0.62;
        let encoded = serde_json::to_value(state.app_state()).unwrap();
        let mut restored = PersistedState::empty();
        restored.apply_app_state(serde_json::from_value(encoded).unwrap());
        assert_eq!(restored.chat_split_ratio, 0.62);
    }

    #[test]
    fn chat_split_session_roundtrips_only_for_distinct_started_open_task() {
        let mut state = PersistedState::fresh(PathBuf::from("/tmp/project"));
        let project_id = state.projects[0].id;
        let first_id = state.sessions[0].id;
        state.sessions[0].detail_loaded = false;

        let mut second = state.new_session(project_id, ProviderKind::Codex);
        second.detail_loaded = false;
        let second_id = second.id;
        state.sessions.push(second);

        let draft = state.new_session(project_id, ProviderKind::Codex);
        let draft_id = draft.id;
        state.sessions.push(draft);

        state.selected_session = Some(first_id);
        state.chat_split_session = Some(second_id);
        state.chat_split_focused_right = true;
        let encoded = serde_json::to_value(state.app_state()).unwrap();
        let mut restored = PersistedState::empty();
        restored.projects = state.projects.clone();
        restored.sessions = state.sessions.clone();
        restored.apply_app_state(serde_json::from_value(encoded).unwrap());
        restored.ensure_runtime_session();
        assert_eq!(restored.chat_split_session, Some(second_id));
        assert!(restored.chat_split_focused_right);

        // Draft, self-split, and archived split targets must not persist.
        state.chat_split_session = Some(draft_id);
        assert_eq!(state.app_state().chat_split_session, None);
        assert!(!state.app_state().chat_split_focused_right);

        state.chat_split_session = Some(first_id);
        assert_eq!(state.app_state().chat_split_session, None);

        state.chat_split_session = Some(second_id);
        state.sessions[1].archived = true;
        assert_eq!(state.app_state().chat_split_session, None);
    }

    #[test]
    fn removed_workspace_survives_restart_without_deleting_history() {
        let mut state = PersistedState::fresh(PathBuf::from("/tmp/project"));
        let project_id = state.projects[0].id;
        let session_id = state.sessions[0].id;
        state.sessions[0].archived = true;
        state.closed_project_ids.insert(project_id);
        let encoded = serde_json::to_vec(&state.app_state()).unwrap();

        let mut restored = PersistedState::empty();
        // The daemon still returns the complete catalog after reconnecting.
        restored.projects = state.projects.clone();
        restored.sessions = state.sessions.clone();
        restored.apply_app_state(serde_json::from_slice(&encoded).unwrap());
        restored.ensure_runtime_session();
        assert!(!restored.project_is_open(project_id));
        assert_eq!(restored.selected_project, None);
        assert_eq!(restored.selected_session, None);
        assert_eq!(restored.projects.len(), 1);
        assert_eq!(restored.sessions.len(), 1);
        assert_eq!(restored.sessions[0].id, session_id);
        assert!(restored.sessions[0].archived);

        restored.closed_project_ids.remove(&project_id);
        assert!(restored.project_is_open(project_id));
        assert_eq!(restored.sessions[0].id, session_id);
        assert!(restored.sessions[0].archived);
    }

    #[test]
    fn sidebar_view_and_collapsed_paths_roundtrip_through_app_state() {
        let mut state = PersistedState::empty();
        state.sidebar_show_archived = true;
        state.sidebar_collapsed_hosts = vec!["local".to_owned(), "connection:ssh-1".to_owned()];
        state.sidebar_collapsed_groups = vec![
            "project:00000000-0000-0000-0000-000000000001".to_owned(),
            "projectless:00000000-0000-0000-0000-000000000002".to_owned(),
        ];

        let encoded = serde_json::to_value(state.app_state()).unwrap();
        let mut restored = PersistedState::empty();
        restored.apply_app_state(serde_json::from_value(encoded).unwrap());

        assert!(restored.sidebar_show_archived);
        assert_eq!(
            restored.sidebar_collapsed_hosts,
            state.sidebar_collapsed_hosts
        );
        assert_eq!(
            restored.sidebar_collapsed_groups,
            state.sidebar_collapsed_groups
        );
    }

    #[test]
    fn new_tasks_inherit_the_remembered_access_mode() {
        let mut state = PersistedState::fresh(PathBuf::from("/tmp/project"));
        state.last_runtime_mode = RuntimeMode::Ask;

        let session = state.new_session(state.projects[0].id, ProviderKind::OpenCode);

        assert_eq!(session.runtime_mode, RuntimeMode::Ask);
        assert_eq!(state.app_state().last_runtime_mode, RuntimeMode::Ask);
    }

    #[test]
    fn daemon_task_state_becomes_list_only_after_crossing_the_client_boundary() {
        let mut session = AgentSession::new(Uuid::new_v4(), ProviderKind::Codex);
        session.detail_loaded = false;
        assert!(
            session.has_started(),
            "a stored skeleton is visible history"
        );

        let encoded = serde_json::to_vec(&ResponsePayload::TaskState {
            deleted_project_ids: vec![],
            projects: Vec::new(),
            sessions: vec![session],
            default_cwd: PathBuf::from("/daemon/project"),
            projectless_root: None,
        })
        .unwrap();
        let ResponsePayload::TaskState { mut sessions, .. } =
            serde_json::from_slice(&encoded).unwrap()
        else {
            panic!("task state response changed shape");
        };

        assert!(
            !sessions[0].detail_loaded,
            "the skeleton marker now survives wire serialization"
        );
        assert!(sessions[0].has_started());
        // Still force skeleton mode for compatibility with older daemons that
        // omitted `detail_loaded`.
        sessions[0].detail_loaded = true;
        restore_task_state_skeletons(&mut sessions);
        assert!(!sessions[0].detail_loaded);
        assert!(sessions[0].has_started());
    }

    #[test]
    fn task_state_save_command_preserves_skeleton_marker_on_pin_archive_rename() {
        let mut state = PersistedState::fresh(PathBuf::from("/local"));
        let project_id = state.projects[0].id;
        let session_id = state.sessions[0].id;
        state.sessions[0].detail_loaded = false;

        {
            let skeleton = state.session_mut(session_id).unwrap();
            assert!(skeleton.set_pinned(true));
            assert!(skeleton.set_archived(true));
            assert!(skeleton.set_title("Renamed skeleton"));
        }

        let (command, _) = task_state_save_command(
            &state,
            &HashSet::from([project_id]),
            &HashSet::from([session_id]),
            true,
        )
        .unwrap();
        let wire = serde_json::to_vec(&command).unwrap();
        let Command::SaveTaskState { sessions, .. } = serde_json::from_slice(&wire).unwrap() else {
            panic!("expected SaveTaskState command");
        };
        assert_eq!(sessions.len(), 1);
        assert!(!sessions[0].detail_loaded);
        assert_eq!(sessions[0].title, "Renamed skeleton");
        assert!(sessions[0].pinned);
        assert!(sessions[0].archived);
    }

    #[test]
    fn write_json_atomically_handles_concurrent_writes_without_temp_collisions() {
        let dir = std::env::temp_dir().join(format!("waku-atomic-write-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("app.json");

        let mut handles = Vec::new();
        for worker in 0..4 {
            let path = target.clone();
            handles.push(std::thread::spawn(move || {
                for iter in 0..10 {
                    let payload = serde_json::json!({ "worker": worker, "iter": iter });
                    // On Windows, concurrent rename onto the same live destination
                    // can transiently return PermissionDenied while another thread
                    // swaps it; what must never happen is a shared `.json.tmp`
                    // collision or a corrupt file left behind.
                    for attempt in 0..10 {
                        match write_json_atomically(&path, &payload) {
                            Ok(()) => break,
                            Err(error)
                                if cfg!(windows)
                                    && error.kind() == io::ErrorKind::PermissionDenied
                                    && attempt < 9 =>
                            {
                                std::thread::sleep(std::time::Duration::from_millis(2));
                            }
                            Err(error) => panic!("atomic write failed: {error}"),
                        }
                    }
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let final_value: serde_json::Value =
            serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
        assert!(final_value.get("worker").is_some());
        assert!(final_value.get("iter").is_some());
        assert!(
            fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .all(|entry| !entry.file_name().to_string_lossy().contains(".tmp."))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_file_writer_coalesces_rapid_saves_and_flushes_latest_state() {
        let dir = std::env::temp_dir().join(format!("waku-app-file-writer-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let settings_path = dir.join("app.json");
        let state_path = dir.join("state.json");
        let writer = AppFileWriter::new(settings_path.clone(), state_path.clone());

        let mut persisted = PersistedState::empty();
        for width in 260..320 {
            persisted.sidebar_width = width as f32;
            persisted.render_math = width % 2 == 0;
            writer
                .enqueue(persisted.app_settings(), persisted.app_state())
                .unwrap();
        }
        writer.flush().unwrap();

        let saved_settings: AppSettings =
            serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
        let saved_state: AppState =
            serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
        assert_eq!(saved_state.sidebar_width, 319.0);
        assert!(!saved_settings.render_math);
        assert!(
            fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .all(|entry| !entry.file_name().to_string_lossy().contains(".tmp."))
        );
        drop(writer);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_file_writer_preserves_other_windows_settings_when_unchanged() {
        let dir = std::env::temp_dir().join(format!("waku-app-file-unchanged-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let settings_path = dir.join("app.json");
        let state_path = dir.join("state.json");

        let mut window_a = PersistedState::empty();
        let writer = AppFileWriter::new(settings_path.clone(), state_path.clone());
        writer.seed_last_settings(serde_json::to_vec(&window_a.app_settings()).ok());

        // Simulate another window writing a different setting to `app.json`.
        let mut window_b = PersistedState::empty();
        window_b.render_math = false;
        write_json_atomically(&settings_path, &window_b.app_settings()).unwrap();

        // Window A saves a UI-layout change only; its unchanged settings must
        // not overwrite window B's `app.json`.
        window_a.sidebar_width = 333.0;
        writer
            .enqueue(window_a.app_settings(), window_a.app_state())
            .unwrap();
        writer.flush().unwrap();

        let on_disk_settings: AppSettings =
            serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
        assert!(!on_disk_settings.render_math);
        let on_disk_state: AppState =
            serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
        assert_eq!(on_disk_state.sidebar_width, 333.0);

        // Once window A explicitly changes a setting, `app.json` is written.
        window_a.theme = ThemePreference::Dark;
        writer
            .enqueue(window_a.app_settings(), window_a.app_state())
            .unwrap();
        writer.flush().unwrap();
        let updated_settings: AppSettings =
            serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
        assert_eq!(updated_settings.theme, ThemePreference::Dark);

        drop(writer);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_file_writer_flushes_pending_writes_on_drop() {
        let dir = std::env::temp_dir().join(format!("waku-app-file-drop-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let settings_path = dir.join("app.json");
        let state_path = dir.join("state.json");

        {
            let writer = AppFileWriter::new(settings_path.clone(), state_path.clone());
            let mut persisted = PersistedState::empty();
            persisted.files_panel_width = 412.0;
            writer
                .enqueue(persisted.app_settings(), persisted.app_state())
                .unwrap();
        }

        let on_disk_state: AppState =
            serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
        assert_eq!(on_disk_state.files_panel_width, 412.0);
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Reads one daemon-owned binary payload. Clients decide how to present the
/// bytes; this transport layer deliberately creates no client-side files.
pub fn read_remote_reference(
    reference: &str,
    daemon_path: Option<&Path>,
    daemon: &DaemonSupervisor,
) -> Option<Vec<u8>> {
    let command = if waku_protocol::blob::is_reference(reference) {
        Command::ReadBlob {
            reference: reference.to_owned(),
        }
    } else if reference.starts_with(waku_protocol::attachments::ATTACHMENT_SCHEME) {
        let path = daemon_path?;
        Command::ReadAttachment {
            reference: reference.to_owned(),
            path: path.to_owned(),
        }
    } else {
        return None;
    };
    let Ok(ResponsePayload::BlobData { bytes }) =
        daemon.client().request(Uuid::nil(), Uuid::nil(), command)
    else {
        return None;
    };
    Some(bytes)
}

fn normalize_computer_app_grants(grants: &mut Vec<ComputerAppGrant>) {
    let mut seen_bundle_ids = HashSet::new();
    grants.retain(|grant| {
        !grant.bundle_id.trim().is_empty() && seen_bundle_ids.insert(grant.bundle_id.clone())
    });
}

fn to_io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}
