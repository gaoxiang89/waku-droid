//! Desktop host ownership. Each daemon owns its project catalog; this registry
//! tracks which host owns each project UUID and partitions saves per host.

use std::collections::{HashMap, HashSet};
use std::io;

use uuid::Uuid;

use crate::DaemonSupervisor;
use crate::model::Project;
use crate::persistence::{PersistedState, StateStore};

#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum HostKey {
    Local,
    Connection(String),
}

pub struct Host {
    pub generation: u64,
    pub key: HostKey,
    pub name: String,
    pub daemon: DaemonSupervisor,
    pub store: StateStore,
}

impl Host {
    pub fn new(key: HostKey, name: String, daemon: DaemonSupervisor) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            generation: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            key,
            name,
            store: StateStore::remote(daemon.clone()),
            daemon,
        }
    }
}

#[derive(Default)]
pub struct HostOwnership {
    pub projects: HashMap<Uuid, HostKey>,
}

impl HostOwnership {
    pub fn register(&mut self, key: &HostKey, projects: &[Project]) {
        for project in projects {
            self.projects.insert(project.id, key.clone());
        }
    }

    pub fn project(&self, id: Uuid) -> HostKey {
        self.projects.get(&id).cloned().unwrap_or(HostKey::Local)
    }

    /// Projects always belong to an explicit host; unregistered entries fall
    /// back to the local host.
    pub fn register_projects(&mut self, state: &PersistedState) {
        for project in &state.projects {
            self.projects.entry(project.id).or_insert(HostKey::Local);
        }
    }

    pub fn partition(&self, key: &HostKey) -> HashSet<Uuid> {
        self.projects
            .iter()
            .filter(|(_, owner)| *owner == key)
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn forget_host(&mut self, key: &HostKey) {
        self.projects.retain(|_, owner| owner != key);
    }
}

pub struct HostRegistry {
    pub hosts: Vec<Host>,
    pub ownership: HostOwnership,
}

impl HostRegistry {
    pub fn local(daemon: DaemonSupervisor, state: &PersistedState) -> Self {
        let mut ownership = HostOwnership::default();
        ownership.register(&HostKey::Local, &state.projects);
        let store = StateStore::remote(daemon.clone());
        Self {
            hosts: vec![Host {
                generation: 0,
                key: HostKey::Local,
                name: "Local".into(),
                daemon,
                store,
            }],
            ownership,
        }
    }

    pub fn get(&self, key: &HostKey) -> Option<&Host> {
        self.hosts.iter().find(|host| &host.key == key)
    }

    /// Find another currently registered host attached to the same live daemon.
    pub fn find_same_daemon(
        &self,
        exclude: &HostKey,
        identity: &crate::DaemonIdentity,
    ) -> Option<HostKey> {
        self.hosts.iter().find_map(|host| {
            (&host.key != exclude
                && host
                    .daemon
                    .daemon_identity()
                    .is_some_and(|existing| existing.matches(identity)))
            .then(|| host.key.clone())
        })
    }

    /// Find another currently registered host that either shares the same live
    /// daemon identity or already owns any project UUID from this catalog
    /// (covering daemon restarts after idle-exit or SSH-to-localhost sharing a
    /// data directory).
    pub fn find_duplicate_host(
        &self,
        exclude: &HostKey,
        identity: Option<&crate::DaemonIdentity>,
        projects: &[Project],
    ) -> Option<HostKey> {
        if let Some(identity) = identity
            && let Some(existing) = self.find_same_daemon(exclude, identity)
        {
            return Some(existing);
        }
        for project in projects {
            if let Some(owner) = self.ownership.projects.get(&project.id)
                && owner != exclude
                && self.get(owner).is_some()
            {
                return Some(owner.clone());
            }
        }
        None
    }

    pub fn for_project(&self, id: Uuid) -> &Host {
        self.get(&self.ownership.project(id))
            .expect("project host must be registered")
    }

    /// Persist layout/settings locally once and each host's project partition
    /// on its own daemon.
    pub fn save(&mut self, state: &PersistedState) -> io::Result<()> {
        self.ownership.register_projects(state);
        let mut first_error = None;
        for (index, host) in self.hosts.iter().enumerate() {
            let ids = self.ownership.partition(&host.key);
            let projects = state
                .projects
                .iter()
                .filter(|project| ids.contains(&project.id))
                .cloned()
                .collect::<Vec<_>>();
            if let Err(error) = host.store.save_projects(&projects) {
                first_error.get_or_insert(error);
            }
            if index == 0
                && let Err(error) = host.store.save_app_files(state)
            {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_catalog_keeps_each_hosts_projects() {
        let local = Project::from_path("/local".into());
        let remote = Project::from_path("/remote".into());
        let key = HostKey::Connection("ssh:build".into());
        let mut owners = HostOwnership::default();
        owners.register(&HostKey::Local, &[local.clone()]);
        owners.register(&key, &[remote.clone()]);
        assert_eq!(owners.partition(&HostKey::Local), HashSet::from([local.id]));
        assert_eq!(owners.partition(&key), HashSet::from([remote.id]));
    }

    #[test]
    fn projects_inherit_host_even_when_hosts_use_the_same_path() {
        let local = Project::from_path("/code".into());
        let remote = Project::from_path("/code".into());
        let key = HostKey::Connection("wsl:Ubuntu".into());
        let mut owners = HostOwnership::default();
        owners.register(&HostKey::Local, &[local.clone()]);
        owners.register(&key, &[remote.clone()]);
        let mut state = PersistedState::empty();
        state.projects.push(remote.clone());
        owners.register_projects(&state);
        assert_eq!(owners.project(remote.id), key);
        assert_eq!(owners.project(local.id), HostKey::Local);
    }
}
