//! Desktop integration for the embedded asynchronous remote gateway
//! (`waku-gateway`).
//!
//! Strictly non-blocking on the GPUI UI thread:
//! - Loading `gateway.json`, starting/stopping `GatewayServer`, saving config,
//!   and revoking devices all execute on `cx.background_executor()`.
//! - Render frames read only cached in-memory snapshots (`cached_status`,
//!   `cached_devices`, precomputed `QrMatrix`) and never perform disk I/O,
//!   network calls, or blocking lock waits.
//! - `GatewayCatalog` snapshots are pushed via `GatewayHandle::update_catalog`
//!   from state-change hooks and the coalesced 1s timer; control commands
//!   (`ReconnectHost`, `AckSessionAttention`) are drained on the 100ms
//!   `poll_host_events` loop.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use chrono::Utc;
use gpui::{App, Context, Entity, Window};
use uuid::Uuid;
use waku_client::hosts::HostKey;
use waku_client::persistence::default_gateway_path;
use waku_client::remote::{ConnectionKind, LOCAL_CONNECTION_ID};
use waku_gateway::{
    AttentionKind, DEFAULT_GATEWAY_PORT, DesktopTerminalMeta, GatewayCatalog,
    GatewayControlCommand, GatewayHandle, GatewayRuntimeStatus, GatewayServer,
    GatewayServerOptions, HostCatalogEntry, HostConnectionState, HostKind, PairedDeviceInfo,
    PairingWindowInfo, PermissionTier, ProjectCatalogEntry, ResizeController,
};

use super::*;

/// Precomputed QR matrix built once when a pairing window opens so `render()`
/// only paints already-computed modules with zero encoding cost per frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct QrMatrix {
    pub(super) size: usize,
    pub(super) dark: Vec<bool>,
}

impl QrMatrix {
    pub(super) fn from_text(text: &str) -> Option<Self> {
        let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
        let size = code.width();
        let dark = code
            .to_colors()
            .into_iter()
            .map(|color| matches!(color, qrcode::Color::Dark))
            .collect();
        Some(Self { size, dark })
    }

    pub(super) fn is_dark(&self, row: usize, col: usize) -> bool {
        self.dark
            .get(row.saturating_mul(self.size).saturating_add(col))
            .copied()
            .unwrap_or(false)
    }
}

#[derive(Clone, Debug)]
pub(super) struct ActivePairingDisplay {
    pub(super) info: PairingWindowInfo,
    pub(super) qr_matrix: Option<QrMatrix>,
}

/// System sleep-prevention guard held while the remote gateway is running and
/// `prevent_sleep` is enabled.
///
/// Must be updated and dropped on the GPUI main thread on Windows because
/// `SetThreadExecutionState` applies per calling thread.
#[derive(Default)]
pub(super) struct SleepGuard {
    active: bool,
}

impl SleepGuard {
    pub(super) fn set_active(&mut self, should_prevent: bool) {
        if self.active == should_prevent {
            return;
        }
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::System::Power::{
                ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
            };
            let flags = if should_prevent {
                ES_CONTINUOUS | ES_SYSTEM_REQUIRED
            } else {
                ES_CONTINUOUS
            };
            // SAFETY: Plain Win32 thread execution-state API with no pointers.
            let prev = unsafe { SetThreadExecutionState(flags) };
            if prev != 0 {
                self.active = should_prevent;
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            self.active = should_prevent;
        }
    }

    pub(super) fn release(&mut self) {
        self.set_active(false);
    }
}

impl Drop for SleepGuard {
    fn drop(&mut self) {
        self.release();
    }
}

pub(super) struct GatewayUiState {
    pub(super) config_path: PathBuf,
    pub(super) config: waku_gateway::GatewayConfig,
    pub(super) loaded: bool,
    pub(super) pending: bool,
    pub(super) handle: Option<GatewayHandle>,
    pub(super) last_error: Option<String>,
    pub(super) port_input: Entity<TextInput>,
    pub(super) public_url_input: Entity<TextInput>,
    pub(super) trusted_proxy_header_input: Entity<TextInput>,
    pub(super) pairing_tier: PermissionTier,
    pub(super) active_pairing: Option<ActivePairingDisplay>,
    pub(super) cached_status: Option<GatewayRuntimeStatus>,
    pub(super) cached_devices: Vec<PairedDeviceInfo>,
    pub(super) sleep_guard: SleepGuard,
    pub(super) last_host_states: HashMap<String, HostConnectionState>,
    pub(super) last_terminal_sizes: HashMap<(String, Uuid), (u16, u16)>,
    pub(super) generation: u64,
}

impl GatewayUiState {
    pub(super) fn new(window: &mut Window, cx: &mut App) -> Self {
        let port_input = cx.new(|cx| {
            let mut input = TextInput::new(window, cx)
                .select_all_on_focus_click()
                .placeholder(tr!("gateway.port_placeholder"));
            input.set_content(DEFAULT_GATEWAY_PORT.to_string(), cx);
            input
        });
        let public_url_input = cx.new(|cx| {
            TextInput::new(window, cx)
                .select_all_on_focus_click()
                .placeholder(tr!("gateway.public_url_placeholder"))
        });
        let trusted_proxy_header_input = cx.new(|cx| {
            TextInput::new(window, cx)
                .select_all_on_focus_click()
                .placeholder(tr!("gateway.trusted_proxy_placeholder"))
        });

        Self {
            config_path: default_gateway_path(),
            config: waku_gateway::GatewayConfig::default(),
            loaded: false,
            pending: false,
            handle: None,
            last_error: None,
            port_input,
            public_url_input,
            trusted_proxy_header_input,
            pairing_tier: PermissionTier::ReadOnly,
            active_pairing: None,
            cached_status: None,
            cached_devices: Vec::new(),
            sleep_guard: SleepGuard::default(),
            last_host_states: HashMap::new(),
            last_terminal_sizes: HashMap::new(),
            generation: 0,
        }
    }

    pub(super) fn inputs(&self) -> [&Entity<TextInput>; 3] {
        [
            &self.port_input,
            &self.public_url_input,
            &self.trusted_proxy_header_input,
        ]
    }

    pub(super) fn sync_sleep_guard(&mut self) {
        let running = self.handle.is_some();
        self.sleep_guard
            .set_active(running && self.config.prevent_sleep);
    }

    pub(super) fn refresh_cached_runtime_views(&mut self) -> bool {
        let Some(handle) = &self.handle else {
            let had_status = self.cached_status.take().is_some();
            let had_pairing = self.active_pairing.take().is_some();
            let devices: Vec<PairedDeviceInfo> = self
                .config
                .devices
                .iter()
                .map(|dev| dev.to_info(false))
                .collect();
            let devices_changed = self.cached_devices != devices;
            self.cached_devices = devices;
            return had_status || had_pairing || devices_changed;
        };

        let status = handle.status();
        let devices = handle.list_devices();
        let mut changed =
            self.cached_status.as_ref() != Some(&status) || self.cached_devices != devices;
        self.cached_status = Some(status.clone());
        self.cached_devices = devices;

        if let Some(active) = &self.active_pairing {
            let expired = Utc::now().timestamp() >= active.info.expires_at;
            if !status.pairing_active || expired {
                self.active_pairing = None;
                changed = true;
            }
        }
        changed
    }
}

fn gateway_host_id(key: &HostKey) -> String {
    match key {
        HostKey::Local => LOCAL_CONNECTION_ID.to_string(),
        HostKey::Connection(id) => id.clone(),
    }
}

fn gateway_host_kind(
    key: &HostKey,
    saved_connections: &[waku_client::remote::Connection],
) -> HostKind {
    match key {
        HostKey::Local => HostKind::Local,
        HostKey::Connection(id) => saved_connections
            .iter()
            .find(|conn| conn.id == *id)
            .map(|conn| match conn.kind {
                ConnectionKind::Local => HostKind::Local,
                ConnectionKind::Wsl { .. } => HostKind::Wsl,
                ConnectionKind::Ssh { .. } => HostKind::Ssh,
            })
            .unwrap_or_else(|| {
                if id.starts_with("wsl:") {
                    HostKind::Wsl
                } else {
                    HostKind::Ssh
                }
            }),
    }
}

fn cwd_display_label(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn normalize_optional_field(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(super) fn validate_public_url(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let parsed = url::Url::parse(value).map_err(|err| err.to_string())?;
    match parsed.scheme() {
        "https" | "http" if parsed.host_str().is_some() => {
            Ok(Some(value.trim_end_matches('/').to_owned()))
        }
        _ => Err("URL must use https:// (or http:// for local testing)".to_string()),
    }
}

impl Waku {
    /// Load `gateway.json` off the UI thread and auto-start `GatewayServer`
    /// when `config.enabled` is true.
    pub(super) fn start_gateway_load(&mut self, cx: &mut Context<Self>) {
        let config_path = self.gateway.config_path.clone();
        self.gateway.generation = self.gateway.generation.wrapping_add(1);
        let generation = self.gateway.generation;
        self.gateway.pending = true;

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let config = waku_gateway::GatewayConfig::load_or_create(&config_path)
                        .map_err(|err| err.to_string())?;
                    if !config.enabled {
                        return Ok::<_, String>((config, None, None));
                    }
                    let options = GatewayServerOptions::with_config_path(&config_path);
                    match GatewayServer::start(options) {
                        Ok(server) => Ok((config, Some(server.into_handle()), None)),
                        Err(err) => Ok((config, None, Some(err.to_string()))),
                    }
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.gateway.generation != generation {
                    if let Ok((_, Some(handle), _)) = result {
                        cx.background_executor()
                            .spawn(async move { handle.shutdown() })
                            .detach();
                    }
                    return;
                }
                this.gateway.pending = false;
                this.gateway.loaded = true;
                match result {
                    Ok((config, handle, start_error)) => {
                        this.apply_loaded_gateway_config(config, cx);
                        this.gateway.handle = handle;
                        this.gateway.last_error = start_error;
                        this.gateway.sync_sleep_guard();
                        this.gateway.refresh_cached_runtime_views();
                        this.sync_gateway_catalog(cx);
                    }
                    Err(error) => {
                        this.gateway.last_error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_loaded_gateway_config(
        &mut self,
        config: waku_gateway::GatewayConfig,
        cx: &mut Context<Self>,
    ) {
        let port_text = config.port.to_string();
        let public_url = config.public_url.clone().unwrap_or_default();
        let proxy_header = config.trusted_proxy_header.clone().unwrap_or_default();
        self.gateway.config = config;
        self.gateway
            .port_input
            .update(cx, |input, cx| input.set_content(port_text, cx));
        self.gateway
            .public_url_input
            .update(cx, |input, cx| input.set_content(public_url, cx));
        self.gateway
            .trusted_proxy_header_input
            .update(cx, |input, cx| input.set_content(proxy_header, cx));
    }

    pub(super) fn gateway_fields_dirty(&self, cx: &App) -> bool {
        let port_text = self.gateway.port_input.read(cx).content().trim();
        let public_url = normalize_optional_field(self.gateway.public_url_input.read(cx).content());
        let proxy_header =
            normalize_optional_field(self.gateway.trusted_proxy_header_input.read(cx).content());
        port_text != self.gateway.config.port.to_string()
            || public_url != self.gateway.config.public_url
            || proxy_header != self.gateway.config.trusted_proxy_header
    }

    pub(super) fn set_gateway_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.gateway.pending {
            return;
        }
        let currently_running = self.gateway.handle.is_some();
        if enabled == currently_running && self.gateway.config.enabled == enabled {
            return;
        }

        let config_path = self.gateway.config_path.clone();
        let existing_handle = self.gateway.handle.take();
        if !enabled {
            self.gateway.active_pairing = None;
            self.gateway.sleep_guard.release();
        }
        self.gateway.config.enabled = enabled;
        self.gateway.pending = true;
        self.gateway.last_error = None;
        self.gateway.generation = self.gateway.generation.wrapping_add(1);
        let generation = self.gateway.generation;
        let desired_port = self.gateway.config.port;
        let desired_public_url = self.gateway.config.public_url.clone();
        let desired_prevent_sleep = self.gateway.config.prevent_sleep;
        let desired_proxy_header = self.gateway.config.trusted_proxy_header.clone();

        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if !enabled {
                        let mut config = if let Some(handle) = existing_handle {
                            let cfg = handle.config();
                            handle.shutdown();
                            cfg
                        } else {
                            waku_gateway::GatewayConfig::load_or_create(&config_path)
                                .unwrap_or_default()
                        };
                        config.enabled = false;
                        config
                            .save_atomic(&config_path)
                            .map_err(|err| err.to_string())?;
                        return Ok::<_, String>((config, None));
                    }

                    if let Some(handle) = existing_handle {
                        handle.shutdown();
                    }
                    let mut config = waku_gateway::GatewayConfig::load_or_create(&config_path)
                        .map_err(|err| err.to_string())?;
                    config.enabled = true;
                    config.port = desired_port;
                    config.public_url = desired_public_url;
                    config.prevent_sleep = desired_prevent_sleep;
                    config.trusted_proxy_header = desired_proxy_header;
                    config
                        .save_atomic(&config_path)
                        .map_err(|err| err.to_string())?;

                    let options = GatewayServerOptions::with_config_path(&config_path);
                    let server = GatewayServer::start(options).map_err(|err| err.to_string())?;
                    let handle = server.into_handle();
                    let latest = handle.config();
                    Ok((latest, Some(handle)))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.gateway.generation != generation {
                    if let Ok((_, Some(handle))) = outcome {
                        cx.background_executor()
                            .spawn(async move { handle.shutdown() })
                            .detach();
                    }
                    return;
                }
                this.gateway.pending = false;
                match outcome {
                    Ok((config, handle)) => {
                        this.gateway.config = config;
                        this.gateway.handle = handle;
                        this.gateway.last_error = None;
                        this.gateway.sync_sleep_guard();
                        this.gateway.refresh_cached_runtime_views();
                        this.sync_gateway_catalog(cx);
                        if enabled {
                            this.show_success_toast(tr!("gateway.started"));
                        } else {
                            this.show_success_toast(tr!("gateway.stopped"));
                        }
                    }
                    Err(error) => {
                        this.gateway.config.enabled = false;
                        this.gateway.handle = None;
                        this.gateway.last_error = Some(error.clone());
                        this.gateway.sync_sleep_guard();
                        this.gateway.refresh_cached_runtime_views();
                        this.show_toast(tr!("gateway.start_failed", error = error.as_str()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn set_gateway_prevent_sleep(
        &mut self,
        prevent_sleep: bool,
        cx: &mut Context<Self>,
    ) {
        if self.gateway.pending || self.gateway.config.prevent_sleep == prevent_sleep {
            return;
        }
        self.gateway.config.prevent_sleep = prevent_sleep;
        self.gateway.sync_sleep_guard();

        let config_path = self.gateway.config_path.clone();
        let handle = self.gateway.handle.clone();
        let public_url = self.gateway.config.public_url.clone();
        let trusted_proxy_header = self.gateway.config.trusted_proxy_header.clone();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if let Some(handle) = handle {
                        handle
                            .update_settings(public_url, prevent_sleep, trusted_proxy_header)
                            .map_err(|err| err.to_string())
                    } else {
                        let mut cfg = waku_gateway::GatewayConfig::load_or_create(&config_path)
                            .map_err(|err| err.to_string())?;
                        cfg.prevent_sleep = prevent_sleep;
                        cfg.save_atomic(&config_path)
                            .map_err(|err| err.to_string())?;
                        Ok(cfg)
                    }
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(config) => {
                        this.gateway.config = config;
                        this.gateway.sync_sleep_guard();
                        this.gateway.refresh_cached_runtime_views();
                    }
                    Err(error) => {
                        this.show_toast(tr!("gateway.save_failed", error = error.as_str()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn apply_gateway_settings(&mut self, cx: &mut Context<Self>) {
        if self.gateway.pending {
            return;
        }
        let port_text = self.gateway.port_input.read(cx).content().trim().to_owned();
        let port = match port_text.parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => {
                self.show_toast(tr!("daemon.invalid_port"));
                cx.notify();
                return;
            }
        };
        let raw_url = self.gateway.public_url_input.read(cx).content().to_owned();
        let public_url = match validate_public_url(Some(&raw_url)) {
            Ok(url) => url,
            Err(error) => {
                self.show_toast(tr!("gateway.invalid_public_url", error = error.as_str()));
                cx.notify();
                return;
            }
        };
        let trusted_proxy_header =
            normalize_optional_field(self.gateway.trusted_proxy_header_input.read(cx).content());

        let prevent_sleep = self.gateway.config.prevent_sleep;
        let port_changed = port != self.gateway.config.port;
        let was_running = self.gateway.handle.is_some();
        let config_path = self.gateway.config_path.clone();

        self.gateway.pending = true;
        self.gateway.last_error = None;
        self.gateway.generation = self.gateway.generation.wrapping_add(1);
        let generation = self.gateway.generation;

        // Only detach the live handle when we need to restart on a new port.
        let restart_handle = if was_running && port_changed {
            self.gateway.active_pairing = None;
            self.gateway.handle.take()
        } else {
            None
        };
        let live_handle = if was_running && !port_changed {
            self.gateway.handle.clone()
        } else {
            None
        };

        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if let Some(handle) = live_handle {
                        let config = handle
                            .update_settings(public_url, prevent_sleep, trusted_proxy_header)
                            .map_err(|err| err.to_string())?;
                        return Ok::<_, String>((config, None));
                    }

                    if let Some(old_handle) = restart_handle {
                        let mut config = old_handle.config();
                        old_handle.shutdown();
                        config.port = port;
                        config.public_url = public_url;
                        config.prevent_sleep = prevent_sleep;
                        config.trusted_proxy_header = trusted_proxy_header;
                        config.enabled = true;
                        config
                            .save_atomic(&config_path)
                            .map_err(|err| err.to_string())?;
                        let options = GatewayServerOptions::with_config_path(&config_path);
                        let server =
                            GatewayServer::start(options).map_err(|err| err.to_string())?;
                        let new_handle = server.into_handle();
                        let latest = new_handle.config();
                        return Ok((latest, Some(new_handle)));
                    }

                    let mut config = waku_gateway::GatewayConfig::load_or_create(&config_path)
                        .map_err(|err| err.to_string())?;
                    config.port = port;
                    config.public_url = public_url;
                    config.prevent_sleep = prevent_sleep;
                    config.trusted_proxy_header = trusted_proxy_header;
                    config
                        .save_atomic(&config_path)
                        .map_err(|err| err.to_string())?;
                    Ok((config, None))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.gateway.generation != generation {
                    if let Ok((_, Some(handle))) = outcome {
                        cx.background_executor()
                            .spawn(async move { handle.shutdown() })
                            .detach();
                    }
                    return;
                }
                this.gateway.pending = false;
                match outcome {
                    Ok((config, maybe_new_handle)) => {
                        this.apply_loaded_gateway_config(config, cx);
                        if let Some(new_handle) = maybe_new_handle {
                            this.gateway.handle = Some(new_handle);
                        }
                        this.gateway.last_error = None;
                        this.gateway.sync_sleep_guard();
                        this.gateway.refresh_cached_runtime_views();
                        this.sync_gateway_catalog(cx);
                        this.show_success_toast(tr!("gateway.settings_applied"));
                    }
                    Err(error) => {
                        this.gateway.last_error = Some(error.clone());
                        this.gateway.sync_sleep_guard();
                        this.gateway.refresh_cached_runtime_views();
                        this.show_toast(tr!("gateway.save_failed", error = error.as_str()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn set_gateway_pairing_tier(
        &mut self,
        tier: PermissionTier,
        cx: &mut Context<Self>,
    ) {
        if self.gateway.pairing_tier == tier {
            return;
        }
        self.gateway.pairing_tier = tier;
        cx.notify();
    }

    pub(super) fn open_gateway_pairing(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = &self.gateway.handle else {
            self.show_toast(tr!("gateway.enable_first"));
            cx.notify();
            return;
        };
        match handle.open_pairing_window(None, None, self.gateway.pairing_tier) {
            Ok(info) => {
                let qr_matrix = QrMatrix::from_text(&info.pairing_uri);
                self.gateway.active_pairing = Some(ActivePairingDisplay { info, qr_matrix });
                self.gateway.refresh_cached_runtime_views();
                cx.notify();
            }
            Err(error) => {
                self.show_toast(tr!(
                    "gateway.pairing_failed",
                    error = error.to_string().as_str()
                ));
                cx.notify();
            }
        }
    }

    pub(super) fn close_gateway_pairing(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = &self.gateway.handle {
            handle.close_pairing_window();
        }
        self.gateway.active_pairing = None;
        self.gateway.refresh_cached_runtime_views();
        cx.notify();
    }

    pub(super) fn revoke_gateway_device(&mut self, device_id: Uuid, cx: &mut Context<Self>) {
        let Some(handle) = self.gateway.handle.clone() else {
            let config_path = self.gateway.config_path.clone();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let mut config = waku_gateway::GatewayConfig::load_or_create(&config_path)
                            .map_err(|err| err.to_string())?;
                        config.devices.retain(|d| d.device_id != device_id);
                        config
                            .save_atomic(&config_path)
                            .map_err(|err| err.to_string())?;
                        Ok::<_, String>(config)
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(config) => {
                            this.gateway.config = config;
                            this.gateway.refresh_cached_runtime_views();
                            this.show_success_toast(tr!("gateway.device_revoked"));
                        }
                        Err(error) => {
                            this.show_toast(tr!("gateway.revoke_failed", error = error.as_str()));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        };

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    handle
                        .revoke_device(device_id)
                        .map_err(|err| err.to_string())?;
                    Ok::<_, String>(handle.config())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(config) => {
                        this.gateway.config = config;
                        this.gateway.refresh_cached_runtime_views();
                        this.show_success_toast(tr!("gateway.device_revoked"));
                    }
                    Err(error) => {
                        this.show_toast(tr!("gateway.revoke_failed", error = error.as_str()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Release the sleep guard and take the running handle so `on_app_quit`
    /// can shut the gateway down cleanly off the UI thread.
    pub(super) fn take_gateway_for_shutdown(&mut self) -> Option<GatewayHandle> {
        self.gateway.sleep_guard.release();
        self.gateway.active_pairing = None;
        self.gateway.handle.take()
    }

    /// Build a complete read-only `GatewayCatalog` snapshot from in-memory
    /// desktop state (zero I/O, zero locks) and push it to the gateway handle.
    /// Also emits incremental `HostStateChanged` and `TerminalResized` events
    /// when desktop host states or terminal dimensions change.
    pub(super) fn sync_gateway_catalog(&mut self, cx: &App) {
        let Some(handle) = self.gateway.handle.clone() else {
            return;
        };

        let catalog = self.build_gateway_catalog(cx);

        let mut next_host_states = HashMap::with_capacity(catalog.hosts.len());
        for host in &catalog.hosts {
            next_host_states.insert(host.id.clone(), host.state);
            if let Some(prev) = self.gateway.last_host_states.get(&host.id)
                && *prev != host.state
            {
                handle.notify_host_state_changed(host.id.clone(), host.state);
            }
        }
        self.gateway.last_host_states = next_host_states;

        let mut next_sizes = HashMap::with_capacity(catalog.terminals.len());
        for term in &catalog.terminals {
            let key = (term.host_id.clone(), term.session_id);
            let dims = (term.cols, term.rows);
            next_sizes.insert(key.clone(), dims);
            if let Some(prev) = self.gateway.last_terminal_sizes.get(&key)
                && *prev != dims
            {
                handle.notify_terminal_resized(
                    term.host_id.clone(),
                    term.session_id,
                    term.cols,
                    term.rows,
                    ResizeController::Desktop,
                );
            }
        }
        self.gateway.last_terminal_sizes = next_sizes;

        handle.update_catalog(catalog);
    }

    fn build_gateway_catalog(&self, cx: &App) -> GatewayCatalog {
        let saved_connections = &self.connections.file.connections;
        let saved_ids: HashSet<&str> = saved_connections
            .iter()
            .map(|conn| conn.id.as_str())
            .collect();

        let mut hosts = Vec::with_capacity(self.hosts.hosts.len() + saved_connections.len());
        let mut seen_host_ids = HashSet::new();

        for host in &self.hosts.hosts {
            let id = gateway_host_id(&host.key);
            seen_host_ids.insert(id.clone());
            let kind = gateway_host_kind(&host.key, saved_connections);
            let state =
                if self.host_disconnected.contains(&host.key) || host.daemon.is_disconnected() {
                    HostConnectionState::Reconnecting
                } else {
                    HostConnectionState::Connected
                };
            let saved = host.key == HostKey::Local || saved_ids.contains(id.as_str());
            let projects = self
                .state
                .projects
                .iter()
                .filter(|project| {
                    !self.project_deletions.contains(&project.id)
                        && !self.state.deleted_project_ids.contains(&project.id)
                        && self.hosts.ownership.project(project.id) == host.key
                })
                .map(|project| ProjectCatalogEntry {
                    id: project.id,
                    name: project.name.clone(),
                    root: project.path.clone(),
                })
                .collect();

            hosts.push(HostCatalogEntry {
                id,
                name: host.name.clone(),
                kind,
                state,
                saved,
                client: Some(host.daemon.client()),
                projects,
            });
        }

        // Include saved remote hosts that are currently disconnected so mobile
        // can inspect them and trigger `ReconnectHost`.
        for conn in saved_connections {
            if conn.is_local() || seen_host_ids.contains(&conn.id) {
                continue;
            }
            let kind = match conn.kind {
                ConnectionKind::Local => HostKind::Local,
                ConnectionKind::Wsl { .. } => HostKind::Wsl,
                ConnectionKind::Ssh { .. } => HostKind::Ssh,
            };
            let state = if self.connections.pending.contains(&conn.id) {
                HostConnectionState::Connecting
            } else {
                HostConnectionState::Disconnected
            };
            hosts.push(HostCatalogEntry {
                id: conn.id.clone(),
                name: conn.name.clone(),
                kind,
                state,
                saved: true,
                client: None,
                projects: Vec::new(),
            });
        }

        let mut terminals = Vec::new();
        let mut seen_sessions = HashSet::new();
        let active_scope = self.selected_panel_scope();

        // 1. Active workspace bottom-panel terminal groups (in tab & split order).
        if let Some(scope) = &active_scope {
            let project_id = self.project_id_for_scope(scope);
            let host_id = gateway_host_id(&scope.host);
            for (tab_idx, group) in self.bottom_panel_terminal_groups.iter().enumerate() {
                let viewing_group =
                    self.bottom_panel_visible && self.bottom_panel_active_group == Some(tab_idx);
                self.collect_group_terminals(
                    &host_id,
                    project_id,
                    group,
                    Some(tab_idx),
                    viewing_group,
                    &mut seen_sessions,
                    &mut terminals,
                    cx,
                );
            }

            // Active workspace right-panel terminal groups.
            let active_right_terminal = self
                .right_panel_active_surface
                .and_then(|idx| self.right_panel_surfaces.get(idx))
                .and_then(RightPanelSurface::terminal_id);
            for (idx, surface) in self.right_panel_surfaces.iter().enumerate() {
                if let RightPanelSurface::Terminal(id) = surface
                    && let Some(group) = self.right_panel_terminal_groups.get(id)
                {
                    let viewing_group =
                        self.right_panel_visible && active_right_terminal == Some(*id);
                    self.collect_group_terminals(
                        &host_id,
                        project_id,
                        group,
                        Some(self.bottom_panel_terminal_groups.len() + idx),
                        viewing_group,
                        &mut seen_sessions,
                        &mut terminals,
                        cx,
                    );
                }
            }
        }

        // 2. Inactive cached workspaces' bottom-panel terminal groups.
        for (scope, ws_state) in &self.bottom_panel_workspace_states {
            if active_scope.as_ref() == Some(scope) {
                continue;
            }
            let project_id = self.project_id_for_scope(scope);
            let host_id = gateway_host_id(&scope.host);
            for (tab_idx, group) in ws_state.groups.iter().enumerate() {
                self.collect_group_terminals(
                    &host_id,
                    project_id,
                    group,
                    Some(tab_idx),
                    false,
                    &mut seen_sessions,
                    &mut terminals,
                    cx,
                );
            }
        }

        GatewayCatalog { hosts, terminals }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_group_terminals(
        &self,
        host_id: &str,
        project_id: Option<Uuid>,
        group: &SplitGroup,
        tab_index: Option<usize>,
        desktop_viewing: bool,
        seen_sessions: &mut HashSet<(String, Uuid)>,
        out: &mut Vec<DesktopTerminalMeta>,
        cx: &App,
    ) {
        let panes = group.panes();
        let pane_count = panes.len();
        for (pane_idx, pane) in panes.into_iter().enumerate() {
            let view = pane.read(cx);
            let session_id = view.persistent_id;
            if !seen_sessions.insert((host_id.to_owned(), session_id)) {
                continue;
            }
            let (cols, rows) = view.grid_dimensions();
            let runtime_id = view.runtime_id().unwrap_or(session_id);
            let group_label = tab_index.map(|idx| {
                if pane_count > 1 {
                    format!("Tab {} · {}/{}", idx + 1, pane_idx + 1, pane_count)
                } else {
                    format!("Tab {}", idx + 1)
                }
            });
            out.push(DesktopTerminalMeta {
                host_id: host_id.to_owned(),
                project_id,
                session_id,
                runtime_id,
                cwd_display: cwd_display_label(view.working_directory()),
                title: view.has_custom_title().then(|| view.title().to_owned()),
                group_label,
                needs_attention: view.needs_attention(),
                failed_exit_code: view.failed_exit_code(),
                last_activity_at: None,
                last_output_preview: None,
                desktop_viewing,
                cols,
                rows,
                remote_desktop_locked: false,
            });
        }
    }

    fn project_id_for_scope(&self, scope: &PanelScope) -> Option<Uuid> {
        self.state
            .projects
            .iter()
            .find(|project| {
                project.path == scope.workspace
                    && self.hosts.ownership.project(project.id) == scope.host
            })
            .map(|project| project.id)
    }

    /// Push a `SessionAttention` event when a desktop terminal triggers a bell,
    /// OSC notification, or long-command failure.
    pub(super) fn notify_gateway_terminal_attention(
        &mut self,
        terminal: gpui::EntityId,
        title: &str,
        body: &str,
        cx: &App,
    ) {
        let Some(handle) = self.gateway.handle.clone() else {
            return;
        };
        let Some((project_id, pane)) = self.notification_terminal(terminal) else {
            return;
        };
        let host_key = self.hosts.ownership.project(project_id);
        let host_id = gateway_host_id(&host_key);
        let view = pane.read(cx);
        let session_id = view.persistent_id;
        let kind = if view.failed_exit_code().is_some() {
            AttentionKind::CommandFailed
        } else {
            AttentionKind::Notification
        };
        let summary = if !body.trim().is_empty() {
            Some(body.trim().to_owned())
        } else if !title.trim().is_empty() {
            Some(title.trim().to_owned())
        } else {
            None
        };
        handle.notify_session_attention(host_id, session_id, kind, summary);
        self.sync_gateway_catalog(cx);
    }

    /// Periodic 1s refresh: updates cached gateway status/device list (e.g.
    /// newly paired device or connection count change) and pushes a fresh
    /// `GatewayCatalog` snapshot without ever blocking `render()`.
    pub(super) fn tick_gateway_1s(&mut self, cx: &App) -> bool {
        if self.gateway.handle.is_none() {
            return false;
        }
        self.sync_gateway_catalog(cx);
        self.gateway.refresh_cached_runtime_views()
    }

    /// Drain non-blocking `GatewayControlCommand`s on the 100ms
    /// `poll_host_events` loop.
    pub(super) fn poll_gateway_events(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(handle) = self.gateway.handle.clone() else {
            return false;
        };
        let mut changed = false;
        let rx = handle.control_receiver();
        while let Ok(command) = rx.try_recv() {
            match command {
                GatewayControlCommand::ReconnectHost { host_id } => {
                    if self.handle_gateway_reconnect_host(&host_id, cx) {
                        changed = true;
                    }
                }
                GatewayControlCommand::AckSessionAttention {
                    host_id,
                    session_id,
                } => {
                    if self.handle_gateway_ack_attention(&host_id, session_id, cx) {
                        changed = true;
                    }
                }
            }
        }
        if let Some(active) = &self.gateway.active_pairing
            && Utc::now().timestamp() >= active.info.expires_at
        {
            self.gateway.active_pairing = None;
            changed = true;
        }
        if changed {
            self.sync_gateway_catalog(cx);
        }
        changed
    }

    fn handle_gateway_reconnect_host(&mut self, host_id: &str, cx: &mut Context<Self>) -> bool {
        if host_id == LOCAL_CONNECTION_ID {
            return false;
        }
        let Some(connection) = self
            .connections
            .file
            .connections
            .iter()
            .find(|conn| conn.id == host_id)
            .cloned()
        else {
            return false;
        };
        let key = HostKey::Connection(connection.id.clone());
        if self.hosts.get(&key).is_some() {
            // If already registered and disconnected, detach and trigger a fresh
            // saved-host connect attempt.
            if self.host_disconnected.contains(&key)
                || self
                    .hosts
                    .get(&key)
                    .is_some_and(|host| host.daemon.is_disconnected())
            {
                self.disconnect_host(&key, cx);
                self.open_connection_auto(connection, cx);
                return true;
            }
            return false;
        }
        self.open_connection_auto(connection, cx);
        true
    }

    fn handle_gateway_ack_attention(
        &mut self,
        host_id: &str,
        session_id: Uuid,
        cx: &mut Context<Self>,
    ) -> bool {
        let target_host = if host_id == LOCAL_CONNECTION_ID {
            HostKey::Local
        } else {
            HostKey::Connection(host_id.to_owned())
        };
        let mut matched_panes: Vec<Entity<TerminalView>> = Vec::new();
        let active_scope = self.selected_panel_scope();

        if let Some(scope) = &active_scope
            && scope.host == target_host
        {
            for group in self
                .bottom_panel_terminal_groups
                .iter()
                .chain(self.right_panel_terminal_groups.values())
            {
                for pane in group.panes() {
                    if pane.read(cx).persistent_id == session_id {
                        matched_panes.push(pane);
                    }
                }
            }
        }
        for (scope, ws_state) in &self.bottom_panel_workspace_states {
            if scope.host != target_host {
                continue;
            }
            for group in &ws_state.groups {
                for pane in group.panes() {
                    if pane.read(cx).persistent_id == session_id {
                        matched_panes.push(pane);
                    }
                }
            }
        }

        let mut cleared = false;
        for pane in matched_panes {
            let entity_id = pane.entity_id();
            if pane.update(cx, |view, cx| view.clear_attention(cx)) {
                cleared = true;
            }
            if self.app_notifications.clear_attention_by_entity(entity_id) {
                cleared = true;
            }
        }
        cleared
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_matrix_encodes_pairing_uri() {
        let uri = "narel-pair://v1?url=https%3A%2F%2Fnarel.example.com&secret=0123456789abcdef0123456789abcdef";
        let matrix = QrMatrix::from_text(uri).expect("QR code should encode pairing URI");
        assert!(matrix.size >= 21);
        assert_eq!(matrix.dark.len(), matrix.size * matrix.size);
        // Top-left finder pattern corner is always dark in standard QR codes.
        assert!(matrix.is_dark(0, 0));
    }

    #[test]
    fn validate_public_url_accepts_https_and_rejects_invalid() {
        assert_eq!(validate_public_url(None), Ok(None));
        assert_eq!(validate_public_url(Some("   ")), Ok(None));
        assert_eq!(
            validate_public_url(Some("https://narel.example.com/")),
            Ok(Some("https://narel.example.com".to_string()))
        );
        assert!(validate_public_url(Some("ftp://narel.example.com")).is_err());
        assert!(validate_public_url(Some("not-a-url")).is_err());
    }
}
