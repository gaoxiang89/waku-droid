//! Core wire models shared by clients and the daemon.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: Uuid,
    pub name: String,
    pub path: PathBuf,
    /// When the project was added, unix seconds.
    #[serde(default)]
    pub created_at: u64,
}

impl Project {
    pub fn display_name(&self) -> String {
        self.name.clone()
    }

    pub fn from_path(path: PathBuf) -> Self {
        let raw = path.to_string_lossy();
        // A remote Windows workspace can be registered on a POSIX desktop, so
        // treat backslashes as separators for drive and UNC paths there. On
        // POSIX, a backslash in an ordinary path is a legal file-name byte and
        // must not split the project name.
        let windows = cfg!(windows) || crate::lexical_path::is_windows_absolute(&raw);
        let separators: &[char] = if windows { &['/', '\\'] } else { &['/'] };
        let trimmed = raw.trim_end_matches(separators);
        let name = trimmed
            .rsplit(separators)
            .next()
            .filter(|value| !value.is_empty() && !value.ends_with(':'))
            .unwrap_or("Project")
            .to_owned();
        Self {
            id: Uuid::new_v4(),
            name,
            path,
            created_at: unix_time(),
        }
    }
}

/// Current unix time in whole seconds.
pub fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Current unix time in milliseconds.
pub fn unix_time_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_from_path_names_the_leaf() {
        let project = Project::from_path(PathBuf::from("/home/ada/code/narel"));
        assert_eq!(project.name, "narel");
        assert_eq!(project.path, PathBuf::from("/home/ada/code/narel"));
    }
}
