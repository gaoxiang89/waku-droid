//! Persisted project catalog for one daemon host.
//!
//! The catalog is the shared list of folders opened on a host. Each daemon
//! owns its own `projects.json`; desktop clients load it, merge edits, and save
//! the whole list back.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use waku_protocol::model::Project;

const PROJECTS_VERSION: u32 = 1;
/// Override the daemon data directory (used when a bridge runs a debug
/// daemon on a remote host whose checkout may be shared with this machine).
pub const DATA_DIRECTORY_ENV: &str = "WAKU_DATA_DIR";

#[derive(Deserialize, Serialize)]
struct ProjectsFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    projects: Vec<Project>,
}

pub struct ProjectStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl ProjectStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    /// Debug checkouts keep state under `temp/`, release builds under the
    /// platform data directory, matching the daemon's other state files.
    pub fn default_path() -> PathBuf {
        if let Some(directory) =
            std::env::var_os(DATA_DIRECTORY_ENV).filter(|value| !value.is_empty())
        {
            return PathBuf::from(directory).join("projects.json");
        }
        if cfg!(debug_assertions) {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .and_then(Path::parent)
                .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")))
                .join("temp")
                .join("projects.json")
        } else {
            dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join(waku_protocol::identity::DATA_DIRECTORY_NAME)
                .join("projects.json")
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> anyhow::Result<Vec<Project>> {
        let _guard = self.lock.lock();
        let current = self.read_catalog()?;
        let marker_path = self.path.with_file_name(".projects-legacy-migrated");
        if marker_path.try_exists()? {
            return Ok(current);
        }
        let Some(legacy_path) = self.legacy_database()? else {
            return Ok(current);
        };
        // A locked database or failed query is not an empty catalog. Keep
        // the existing JSON usable and retry migration on the next load.
        let legacy = match load_legacy_projects(&legacy_path) {
            Ok(legacy) => legacy,
            Err(error) => {
                eprintln!(
                    "could not read legacy projects from {}: {error}",
                    legacy_path.display()
                );
                return Ok(current);
            }
        };
        let merged = merge_legacy_projects(current, legacy);
        if let Err(error) = self.write_catalog(&merged) {
            eprintln!(
                "could not migrate projects from {}: {error}",
                legacy_path.display()
            );
            return Ok(merged);
        }
        if let Err(error) = fs::write(&marker_path, b"1\n") {
            eprintln!("could not mark project migration complete: {error}");
        }
        Ok(merged)
    }

    fn legacy_database(&self) -> anyhow::Result<Option<PathBuf>> {
        let sibling = self.path.with_file_name("app.db");
        if sibling.try_exists()? {
            return Ok(Some(sibling));
        }
        // Direct upgrades from Waku skipped the Narel SQLite release. The
        // general import deliberately excludes SQLite and live WAL files.
        if !cfg!(debug_assertions)
            && std::env::var_os(DATA_DIRECTORY_ENV).is_none_or(|value| value.is_empty())
            && let Some(data) = dirs::data_local_dir()
        {
            let (old, new) = waku_protocol::identity::legacy_local_data_pair(&data);
            let old_db = old.join("app.db");
            if self.path == new.join("projects.json") && old_db.try_exists()? {
                return Ok(Some(old_db));
            }
        }
        Ok(None)
    }

    fn read_catalog(&self) -> anyhow::Result<Vec<Project>> {
        if !self.path.try_exists()? {
            return Ok(Vec::new());
        }
        let bytes = fs::read(&self.path)
            .with_context(|| format!("could not read {}", self.path.display()))?;
        let file: ProjectsFile = serde_json::from_slice(&bytes)
            .with_context(|| format!("could not parse {}", self.path.display()))?;
        Ok(file.projects)
    }

    /// Only a changed catalog should invalidate other clients' project lists.
    pub fn save(&self, projects: &[Project]) -> anyhow::Result<bool> {
        let _guard = self.lock.lock();
        if self.read_catalog()? == projects {
            return Ok(false);
        }
        self.write_catalog(projects)?;
        Ok(true)
    }

    fn write_catalog(&self, projects: &[Project]) -> anyhow::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        let file = ProjectsFile {
            version: PROJECTS_VERSION,
            projects: projects.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&file)?;
        let temporary = self.path.with_extension("json.tmp");
        fs::write(&temporary, bytes)
            .with_context(|| format!("could not write {}", temporary.display()))?;
        fs::rename(&temporary, &self.path)
            .with_context(|| format!("could not replace {}", self.path.display()))?;
        Ok(())
    }
}

fn paths_match(left: &Path, right: &Path) -> bool {
    use waku_protocol::lexical_path::parse;
    match (
        left.to_str().and_then(parse),
        right.to_str().and_then(parse),
    ) {
        (Some(left), Some(right)) => left.lexical_eq(&right),
        _ => left == right,
    }
}

fn merge_legacy_projects(mut current: Vec<Project>, legacy: Vec<Project>) -> Vec<Project> {
    for project in legacy {
        if let Some(existing) = current.iter_mut().find(|existing| {
            existing.id == project.id || paths_match(&existing.path, &project.path)
        }) {
            *existing = project;
        } else {
            current.push(project);
        }
    }
    current
}

/// Read the complete legacy catalog without changing the original database.
fn load_legacy_projects(path: &Path) -> anyhow::Result<Vec<Project>> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let mut statement = connection.prepare(
        "SELECT id, name, path, COALESCE(created_at, 0) FROM projects ORDER BY position ASC, created_at ASC",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;
    let mut projects = Vec::new();
    for row in rows {
        let (id, name, path, created_at) = row?;
        projects.push(Project {
            id: Uuid::parse_str(&id)?,
            name,
            path: PathBuf::from(path),
            created_at: created_at.max(0) as u64,
        });
    }
    Ok(projects)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_compares_paths_by_their_own_platform_rules() {
        assert!(paths_match(
            Path::new(r"C:\Users\Ada"),
            Path::new("c:/users/ada/")
        ));
        assert!(!paths_match(
            Path::new(r"/home/a\b"),
            Path::new("/home/a/b")
        ));
    }

    #[test]
    fn retries_failed_legacy_read_then_migrates_sqlite_projects_once() {
        let directory = std::env::temp_dir().join(format!("waku-project-store-{}", Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let database_path = directory.join("app.db");
        let catalog_path = directory.join("projects.json");
        let connection = Connection::open(&database_path).unwrap();
        let store = ProjectStore::new(catalog_path.clone());
        // The database exists, but its projects table isn't readable yet.
        assert!(store.load().unwrap().is_empty());
        assert!(!directory.join(".projects-legacy-migrated").exists());
        assert!(!catalog_path.exists());
        connection
            .execute_batch(
                "CREATE TABLE projects (
                    id TEXT PRIMARY KEY NOT NULL,
                    name TEXT NOT NULL,
                    path TEXT NOT NULL,
                    position INTEGER NOT NULL,
                    created_at INTEGER NOT NULL
                );
                INSERT INTO projects (id, name, path, position, created_at) VALUES
                    ('09c353a8-e21d-4861-9d46-fa6337a79fc0', 'waku', 'C:\\Users\\ada\\waku', 0, 100),
                    ('5be7bb99-e5d3-46cd-80b9-494889280f81', 'app', '/home/ada/app', 1, 200);",
            )
            .unwrap();
        drop(connection);

        let projects = store.load().unwrap();
        assert_eq!(projects.len(), 2);
        assert_eq!(projects[0].name, "waku");
        assert_eq!(projects[0].path, PathBuf::from(r"C:\Users\ada\waku"));
        assert_eq!(
            projects[0].id,
            Uuid::parse_str("09c353a8-e21d-4861-9d46-fa6337a79fc0").unwrap()
        );
        assert_eq!(projects[1].name, "app");
        assert_eq!(projects[1].created_at, 200);
        assert!(catalog_path.is_file());

        // Subsequent loads read the JSON catalog rather than re-importing.
        assert_eq!(store.load().unwrap(), projects);
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_failed_catalog_read_cannot_be_overwritten_by_an_empty_save() {
        let directory =
            std::env::temp_dir().join(format!("waku-project-invalid-{}", Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("projects.json");
        fs::write(&path, b"invalid json").unwrap();
        let store = ProjectStore::new(path.clone());
        assert!(store.load().is_err());
        assert!(store.save(&[]).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"invalid json");
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn legacy_merge_replaces_matching_paths_and_runs_once() {
        let directory = std::env::temp_dir().join(format!("waku-project-merge-{}", Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let database_path = directory.join("app.db");
        let catalog_path = directory.join("projects.json");
        let legacy_id = Uuid::parse_str("09c353a8-e21d-4861-9d46-fa6337a79fc0").unwrap();
        let fallback = Project::from_path(PathBuf::from(r"C:\Program Files\Narel"));
        let existing = Project::from_path(PathBuf::from(r"C:\Users\ada\waku"));
        let connection = Connection::open(&database_path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE projects (
                    id TEXT PRIMARY KEY NOT NULL,
                    name TEXT NOT NULL,
                    path TEXT NOT NULL,
                    position INTEGER NOT NULL,
                    created_at INTEGER NOT NULL
                );
                INSERT INTO projects (id, name, path, position, created_at) VALUES
                    ('09c353a8-e21d-4861-9d46-fa6337a79fc0', 'waku', 'C:/Users/ada/waku/', 0, 100);",
            )
            .unwrap();
        drop(connection);
        let store = ProjectStore::new(catalog_path.clone());
        store
            .save(&[fallback.clone(), existing])
            .expect("seed existing catalog");

        let merged = store.load().unwrap();
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0], fallback);
        assert_eq!(merged[1].id, legacy_id);
        assert_eq!(merged[1].name, "waku");

        // A second launch must not resurrect rows the user removed after the
        // one-time migration.
        let connection = Connection::open(&database_path).unwrap();
        connection
            .execute_batch(
                "INSERT INTO projects (id, name, path, position, created_at) VALUES
                    ('5be7bb99-e5d3-46cd-80b9-494889280f81', 'removed', '/home/ada/removed', 1, 200);",
            )
            .unwrap();
        drop(connection);
        assert_eq!(store.load().unwrap(), merged);
        let _ = fs::remove_dir_all(&directory);
    }
}
