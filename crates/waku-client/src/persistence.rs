//! Desktop-owned preferences, layout state, and the daemon project catalog
//! transport.

use std::collections::HashSet;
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

use crate::{Command, DaemonExposureSettings, DaemonSupervisor, ResponsePayload};
use waku_protocol::i18n::AppLanguage;
use waku_protocol::identity::DATA_DIRECTORY_NAME;
use waku_protocol::model::Project;
use waku_protocol::theme::ThemePreference;

const APP_STATE_VERSION: u32 = 2;
/// Version 1 stored the same layout fields plus removed agent state; serde
/// ignores the extra keys, so reading it preserves windows, panels, and the
/// selected project across upgrades.
const OLDEST_READABLE_APP_STATE_VERSION: u32 = 1;

pub const DEFAULT_SIDEBAR_WIDTH: f32 = 252.0;
pub const DEFAULT_RIGHT_PANEL_WIDTH: f32 = 460.0;
pub const DEFAULT_BOTTOM_PANEL_HEIGHT: f32 = 260.0;
pub const DEFAULT_UI_FONT_SIZE: f32 = 14.0;
pub const DEFAULT_CODE_FONT_SIZE: f32 = 13.0;

fn default_sidebar_visibility() -> bool {
    true
}

fn default_right_panel_visibility() -> bool {
    false
}

fn default_bottom_panel_visibility() -> bool {
    false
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
    pub theme: ThemePreference,
    pub language: AppLanguage,
    /// Base text size for the interface, in pixels: chrome and prose are
    /// authored against the 14px default and scale from it. Hand-edited
    /// values are clamped when applied.
    pub ui_font_size: f32,
    /// Text size for code surfaces — the file editor, diffs and code blocks —
    /// in pixels. Hand-edited values are clamped when applied.
    pub code_font_size: f32,
    pub render_math: bool,
    pub terminal_copy_on_select: bool,
    pub daemon_exposure: DaemonExposureSettings,
    /// Preferred target of the header's "open project in app" control, by
    /// catalog id. `None` — and an id no longer installed — fall back to the
    /// platform file manager.
    pub open_in_app: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::Dark,
            language: AppLanguage::default(),
            ui_font_size: DEFAULT_UI_FONT_SIZE,
            code_font_size: DEFAULT_CODE_FONT_SIZE,
            render_math: true,
            terminal_copy_on_select: true,
            daemon_exposure: DaemonExposureSettings::default(),
            open_in_app: None,
        }
    }
}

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
    sidebar_collapsed_hosts: Vec<String>,
    /// Desktop-local workspace visibility; opening the same folder again
    /// restores it.
    #[serde(default)]
    closed_project_ids: HashSet<Uuid>,
    #[serde(default = "default_right_panel_width")]
    right_panel_width: f32,
    #[serde(default = "default_bottom_panel_height")]
    bottom_panel_height: f32,
    /// Whether markdown files in the right panel open as a rendered preview
    /// instead of source. One global mode, not per file.
    #[serde(default)]
    markdown_preview: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window_state: Option<PersistedWindowState>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            app_state_version: APP_STATE_VERSION,
            selected_project: None,
            sidebar_visible: default_sidebar_visibility(),
            right_panel_visible: default_right_panel_visibility(),
            files_panel_visible: false,
            files_panel_width: default_files_panel_width(),
            bottom_panel_visible: default_bottom_panel_visibility(),
            sidebar_width: default_sidebar_width(),
            sidebar_collapsed_hosts: Vec::new(),
            closed_project_ids: HashSet::new(),
            right_panel_width: default_right_panel_width(),
            bottom_panel_height: default_bottom_panel_height(),
            markdown_preview: false,
            window_state: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PersistedState {
    pub projects: Vec<Project>,
    pub selected_project: Option<Uuid>,
    pub theme: ThemePreference,
    pub language: AppLanguage,
    pub ui_font_size: f32,
    pub code_font_size: f32,
    pub render_math: bool,
    pub terminal_copy_on_select: bool,
    pub daemon_exposure: DaemonExposureSettings,
    pub open_in_app: Option<String>,
    pub sidebar_visible: bool,
    pub right_panel_visible: bool,
    pub files_panel_visible: bool,
    pub files_panel_width: f32,
    pub bottom_panel_visible: bool,
    pub sidebar_width: f32,
    pub sidebar_collapsed_hosts: Vec<String>,
    pub closed_project_ids: HashSet<Uuid>,
    /// Reject already queued catalog snapshots after a confirmed removal.
    pub deleted_project_ids: HashSet<Uuid>,
    pub right_panel_width: f32,
    pub bottom_panel_height: f32,
    /// Whether markdown files in the right panel open as a rendered preview
    /// instead of source. One global mode, not per file.
    pub markdown_preview: bool,
    pub window_state: Option<PersistedWindowState>,
}

impl PersistedState {
    pub fn empty() -> Self {
        let defaults = AppSettings::default();
        let app_state = AppState::default();
        Self {
            projects: Vec::new(),
            selected_project: app_state.selected_project,
            theme: defaults.theme,
            language: defaults.language,
            ui_font_size: defaults.ui_font_size,
            code_font_size: defaults.code_font_size,
            render_math: defaults.render_math,
            terminal_copy_on_select: defaults.terminal_copy_on_select,
            daemon_exposure: defaults.daemon_exposure,
            open_in_app: defaults.open_in_app,
            sidebar_visible: app_state.sidebar_visible,
            right_panel_visible: app_state.right_panel_visible,
            files_panel_visible: app_state.files_panel_visible,
            files_panel_width: app_state.files_panel_width,
            bottom_panel_visible: app_state.bottom_panel_visible,
            sidebar_width: app_state.sidebar_width,
            sidebar_collapsed_hosts: app_state.sidebar_collapsed_hosts,
            closed_project_ids: app_state.closed_project_ids,
            deleted_project_ids: HashSet::new(),
            right_panel_width: app_state.right_panel_width,
            bottom_panel_height: app_state.bottom_panel_height,
            markdown_preview: app_state.markdown_preview,
            window_state: app_state.window_state,
        }
    }

    pub fn fresh(cwd: PathBuf) -> Self {
        let project = Project::from_path(cwd);
        Self {
            selected_project: Some(project.id),
            projects: vec![project],
            ..Self::empty()
        }
    }

    pub fn project_is_open(&self, project_id: Uuid) -> bool {
        !self.closed_project_ids.contains(&project_id)
            && !self.deleted_project_ids.contains(&project_id)
    }

    pub fn selected_project(&self) -> Option<&Project> {
        let id = self.selected_project?;
        self.projects.iter().find(|project| project.id == id)
    }

    fn app_settings(&self) -> AppSettings {
        AppSettings {
            theme: self.theme,
            language: self.language,
            ui_font_size: self.ui_font_size,
            code_font_size: self.code_font_size,
            render_math: self.render_math,
            terminal_copy_on_select: self.terminal_copy_on_select,
            daemon_exposure: self.daemon_exposure.clone(),
            open_in_app: self.open_in_app.clone(),
        }
    }

    fn app_state(&self) -> AppState {
        AppState {
            app_state_version: APP_STATE_VERSION,
            selected_project: self.selected_project,
            sidebar_visible: self.sidebar_visible,
            right_panel_visible: self.right_panel_visible,
            files_panel_visible: self.files_panel_visible,
            files_panel_width: self.files_panel_width,
            bottom_panel_visible: self.bottom_panel_visible,
            sidebar_width: self.sidebar_width,
            sidebar_collapsed_hosts: self.sidebar_collapsed_hosts.clone(),
            closed_project_ids: self.closed_project_ids.clone(),
            right_panel_width: self.right_panel_width,
            bottom_panel_height: self.bottom_panel_height,
            markdown_preview: self.markdown_preview,
            window_state: self.window_state,
        }
    }

    fn apply_app_settings(&mut self, settings: AppSettings) {
        self.theme = settings.theme;
        self.language = settings.language;
        self.ui_font_size = sanitized_ui_font_size(settings.ui_font_size);
        self.code_font_size = sanitized_code_font_size(settings.code_font_size);
        self.render_math = settings.render_math;
        self.terminal_copy_on_select = settings.terminal_copy_on_select;
        self.daemon_exposure = settings.daemon_exposure;
        self.open_in_app = settings.open_in_app;
    }

    fn apply_app_state(&mut self, app_state: AppState) {
        self.selected_project = app_state.selected_project;
        self.sidebar_visible = app_state.sidebar_visible;
        self.right_panel_visible = app_state.right_panel_visible;
        self.files_panel_visible = app_state.files_panel_visible;
        self.files_panel_width = app_state.files_panel_width;
        self.bottom_panel_visible = app_state.bottom_panel_visible;
        self.sidebar_width = app_state.sidebar_width;
        self.sidebar_collapsed_hosts = app_state.sidebar_collapsed_hosts;
        self.closed_project_ids = app_state.closed_project_ids;
        self.right_panel_width = app_state.right_panel_width;
        self.bottom_panel_height = app_state.bottom_panel_height;
        self.markdown_preview = app_state.markdown_preview;
        self.window_state = app_state.window_state;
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

/// Embedded mobile remote gateway configuration and paired device hashes live
/// beside `app.json`, separate from desktop preferences and never synced to
/// remote daemons.
pub fn default_gateway_path() -> PathBuf {
    default_app_settings_path().with_file_name("gateway.json")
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
    let mut app_state = serde_json::from_slice::<AppState>(&bytes).ok()?;
    if !(OLDEST_READABLE_APP_STATE_VERSION..=APP_STATE_VERSION)
        .contains(&app_state.app_state_version)
    {
        return None;
    }
    app_state.app_state_version = APP_STATE_VERSION;
    Some(app_state)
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

/// Desktop state store: app files stay local, the project catalog crosses RPC.
pub struct StateStore {
    path: PathBuf,
    app_state_path: PathBuf,
    app_settings_path: PathBuf,
    legacy_settings_paths: Vec<PathBuf>,
    daemon: DaemonSupervisor,
    /// Off-thread coalesced writer for `app.json` and `state.json`. Several
    /// windows share `app.json`, so it rewrites that file only when this
    /// window changed a setting; an idle window must not revert another
    /// window's edit.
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
            app_file_writer,
        }
    }

    /// Load this daemon host's project catalog.
    pub fn load_projects(&self) -> io::Result<Vec<Project>> {
        match self
            .daemon
            .client()
            .request(Uuid::nil(), Uuid::nil(), Command::LoadProjects)
            .map_err(to_io_error)?
        {
            ResponsePayload::Projects { projects } => Ok(projects),
            _ => Err(io::Error::other(
                "Narel daemon returned an invalid project catalog response",
            )),
        }
    }

    /// Load local app preferences and layout together with the host catalog.
    /// `fallback_cwd` seeds a first project when the host has none (local
    /// desktops only; remote paths mean nothing on this machine).
    pub fn load_or_fresh(&self, fallback_cwd: Option<PathBuf>) -> PersistedState {
        let mut state = PersistedState::empty();
        let app_settings_missing = !self.app_settings_path.is_file();
        if let Ok(Some(settings)) = self.read_app_settings() {
            state.apply_app_settings(settings);
        }
        let app_state = read_app_state_file(&self.app_state_path);
        let app_state_missing = app_state.is_none();
        if let Some(app_state) = app_state {
            state.apply_app_state(app_state);
        }
        match self.load_projects() {
            Ok(mut projects) => {
                if projects.is_empty()
                    && let Some(cwd) = fallback_cwd
                    && cwd.parent().is_some()
                {
                    projects.push(Project::from_path(cwd));
                    if let Err(error) = self.save_projects(&projects) {
                        eprintln!("could not save the initial project: {error}");
                    }
                }
                state.projects = projects;
            }
            Err(error) => {
                eprintln!("could not load the project catalog: {error}");
            }
        }
        if state
            .selected_project
            .is_some_and(|id| !state.projects.iter().any(|project| project.id == id))
        {
            state.selected_project = None;
        }
        if state.selected_project.is_none() {
            state.selected_project = state
                .projects
                .iter()
                .find(|project| state.project_is_open(project.id))
                .map(|project| project.id);
        }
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
        state
    }

    /// Persist this host's project list on its daemon.
    pub fn save_projects(&self, projects: &[Project]) -> io::Result<()> {
        self.daemon
            .client()
            .notify(
                Uuid::nil(),
                Uuid::nil(),
                Command::SaveProjects {
                    projects: projects.to_vec(),
                },
            )
            .map_err(to_io_error)
    }

    /// Queue local `app.json` / `state.json` writes.
    pub fn save_app_files(&self, state: &PersistedState) -> io::Result<()> {
        self.app_file_writer
            .enqueue(state.app_settings(), state.app_state())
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

fn to_io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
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
/// saves coalesce into one atomic write.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_file_writer_keeps_unchanged_settings_from_other_windows() {
        let dir = std::env::temp_dir().join(format!("waku-app-file-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let settings_path = dir.join("app.json");
        let state_path = dir.join("state.json");

        let mut window_a = PersistedState::empty();
        let writer = AppFileWriter::new(settings_path.clone(), state_path.clone());
        writer.seed_last_settings(serde_json::to_vec(&window_a.app_settings()).ok());

        let mut window_b = PersistedState::empty();
        window_b.render_math = false;
        write_json_atomically(&settings_path, &window_b.app_settings()).unwrap();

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
    fn legacy_v1_app_state_keeps_window_and_panel_layout() {
        let dir = std::env::temp_dir().join(format!("waku-v1-state-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let state_path = dir.join("state.json");
        fs::write(
            &state_path,
            r##"{
                "app_state_version": 1,
                "selected_project": "09c353a8-e21d-4861-9d46-fa6337a79fc0",
                "selected_session": null,
                "sidebar_visible": true,
                "right_panel_visible": true,
                "files_panel_visible": true,
                "files_panel_width": 360.0,
                "bottom_panel_visible": false,
                "sidebar_width": 180.0,
                "right_panel_width": 1052.0,
                "bottom_panel_height": 805.0,
                "chat_split_ratio": 0.57,
                "markdown_preview": true,
                "window_state": {
                    "x": -1654.0,
                    "y": -19.0,
                    "width": 1380.0,
                    "height": 858.0,
                    "maximized": true
                }
            }"##,
        )
        .unwrap();

        let state = read_app_state_file(&state_path).expect("v1 state remains readable");
        assert_eq!(state.app_state_version, APP_STATE_VERSION);
        assert!(state.files_panel_visible);
        assert!(state.right_panel_visible);
        assert_eq!(state.files_panel_width, 360.0);
        assert_eq!(state.right_panel_width, 1052.0);
        assert!(state.window_state.is_some_and(|window| window.maximized));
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

    #[test]
    fn default_gateway_path_sits_beside_connections_file() {
        let gateway = default_gateway_path();
        let connections = default_connections_path();
        assert_eq!(
            gateway.file_name().and_then(|name| name.to_str()),
            Some("gateway.json")
        );
        assert_eq!(gateway.parent(), connections.parent());
    }
}
