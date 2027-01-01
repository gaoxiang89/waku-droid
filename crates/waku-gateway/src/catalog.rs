//! Non-blocking desktop state bridge (`GatewayCatalog`) and control commands.
//!
//! The desktop UI thread (`Entity<Waku>`) updates [`GatewayCatalog`] snapshots
//! via [`crate::GatewayHandle::update_catalog`] without ever blocking on
//! Tokio or daemon I/O, and drains [`GatewayControlCommand`] asynchronously.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use waku_client::DaemonClient;
use waku_gateway_protocol::{HostConnectionState, HostKind};

/// Minimal project catalog entry owned by one host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectCatalogEntry {
    pub id: Uuid,
    pub name: String,
    pub root: PathBuf,
}

/// Host snapshot published by the desktop `HostRegistry`.
#[derive(Clone)]
pub struct HostCatalogEntry {
    pub id: String,
    pub name: String,
    pub kind: HostKind,
    pub state: HostConnectionState,
    pub saved: bool,
    pub client: Option<DaemonClient>,
    pub projects: Vec<ProjectCatalogEntry>,
}

impl std::fmt::Debug for HostCatalogEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostCatalogEntry")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("state", &self.state)
            .field("saved", &self.saved)
            .field("has_client", &self.client.is_some())
            .field("projects", &self.projects)
            .finish()
    }
}

impl HostCatalogEntry {
    /// Find the project whose `root` is the deepest ancestor (or exact match)
    /// of `cwd`, used to attribute mobile-opened or unmounted terminals.
    pub fn match_project_for_cwd(&self, cwd: &Path) -> Option<&ProjectCatalogEntry> {
        let mut best: Option<&ProjectCatalogEntry> = None;
        let mut best_len = 0usize;
        for project in &self.projects {
            if cwd == project.root || cwd.starts_with(&project.root) {
                let len = project.root.as_os_str().len();
                if len >= best_len {
                    best_len = len;
                    best = Some(project);
                }
            }
        }
        best
    }
}

/// Desktop terminal layout and view metadata published into [`GatewayCatalog`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DesktopTerminalMeta {
    pub host_id: String,
    pub project_id: Option<Uuid>,
    pub session_id: Uuid,
    pub runtime_id: Uuid,
    pub cwd_display: String,
    pub title: Option<String>,
    pub group_label: Option<String>,
    pub needs_attention: bool,
    pub failed_exit_code: Option<i32>,
    pub last_activity_at: Option<i64>,
    pub last_output_preview: Option<String>,
    pub desktop_viewing: bool,
    pub cols: u16,
    pub rows: u16,
    /// True when the target remote host also has a local desktop attached, so
    /// the remote daemon's `mirrors_desktop()` ignores `ResizeTerminal`.
    pub remote_desktop_locked: bool,
}

/// Thread-safe read-only catalog snapshot shared between the desktop UI and
/// the embedded gateway runtime via `Arc<RwLock<GatewayCatalog>>`.
#[derive(Clone, Debug, Default)]
pub struct GatewayCatalog {
    pub hosts: Vec<HostCatalogEntry>,
    pub terminals: Vec<DesktopTerminalMeta>,
}

impl GatewayCatalog {
    pub fn find_host(&self, host_id: &str) -> Option<&HostCatalogEntry> {
        self.hosts.iter().find(|host| host.id == host_id)
    }

    pub fn find_project(
        &self,
        project_id: Uuid,
    ) -> Option<(&HostCatalogEntry, &ProjectCatalogEntry)> {
        for host in &self.hosts {
            if let Some(project) = host.projects.iter().find(|p| p.id == project_id) {
                return Some((host, project));
            }
        }
        None
    }

    pub fn find_terminal(&self, host_id: &str, session_id: Uuid) -> Option<&DesktopTerminalMeta> {
        self.terminals
            .iter()
            .find(|meta| meta.host_id == host_id && meta.session_id == session_id)
    }
}

/// Non-blocking control commands forwarded from the gateway to the desktop UI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GatewayControlCommand {
    /// Request the desktop `HostRegistry` to reconnect a saved remote host.
    ReconnectHost { host_id: String },
    /// Clear desktop notification / attention badges for a CLI session.
    AckSessionAttention { host_id: String, session_id: Uuid },
}

/// Live status snapshot returned synchronously by [`crate::GatewayHandle::status`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GatewayRuntimeStatus {
    pub running: bool,
    pub gateway_id: Uuid,
    pub listen_addr: Option<SocketAddr>,
    pub port: u16,
    pub public_url: Option<String>,
    pub prevent_sleep: bool,
    pub trusted_proxy_header: Option<String>,
    pub active_connections: usize,
    pub connected_device_ids: Vec<Uuid>,
    pub paired_device_count: usize,
    pub pairing_active: bool,
    pub pairing_expires_at: Option<i64>,
}
