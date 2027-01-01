use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use anyhow::Context as _;
use base64::Engine as _;
use gpui::{ClipboardEntry, KeyBinding, actions};
use waku_protocol::lexical_path;

use super::*;
use crate::ui::ActivationExt as _;

pub(super) mod conflict;
mod download;
mod drag_out;
mod reference;
mod review_discard;
mod review_state;

pub(in crate::app) use drag_out::DragOutCandidate;
pub(super) use review_discard::ReviewDiscard;

actions!(
    waku_right_panel,
    [
        CancelRightPanelFileRename,
        ConfirmRightPanelFileDelete,
        DismissRightPanelFileDelete,
        ConfirmRightPanelFileUpload,
        DismissRightPanelFileUpload
    ]
);

const FILE_RENAME_PARENT_CONTEXT: &str = "RightPanelFileRename";
const FILE_RENAME_FIELD_CONTEXT: &str = "RightPanelFileRename > TextInput";
const FILE_DELETE_DIALOG_CONTEXT: &str = "RightPanelFileDeleteDialog";
const FILE_UPLOAD_DIALOG_CONTEXT: &str = "RightPanelFileUploadDialog";

/// Bytes encoded per chunk of a streamed upload. Stays safely under the
/// daemon's 8 MiB per-chunk decoded cap after base64 framing.
const UPLOAD_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Keep Escape inside the focused inline editor so it cancels the rename,
/// and give the delete and upload confirm dialogs their confirm/dismiss keys.
pub fn init(cx: &mut App) {
    super::git_graph::init(cx);
    cx.bind_keys([
        KeyBinding::new(
            "escape",
            CancelRightPanelFileRename,
            Some(FILE_RENAME_FIELD_CONTEXT),
        ),
        KeyBinding::new(
            "secondary-enter",
            ConfirmRightPanelFileDelete,
            Some(FILE_DELETE_DIALOG_CONTEXT),
        ),
        KeyBinding::new(
            "escape",
            DismissRightPanelFileDelete,
            Some(FILE_DELETE_DIALOG_CONTEXT),
        ),
        KeyBinding::new(
            "secondary-enter",
            ConfirmRightPanelFileUpload,
            Some(FILE_UPLOAD_DIALOG_CONTEXT),
        ),
        KeyBinding::new(
            "escape",
            DismissRightPanelFileUpload,
            Some(FILE_UPLOAD_DIALOG_CONTEXT),
        ),
    ]);
}

pub(super) const TAB_SCROLL_FADE_WIDTH: f32 = 24.0;
const REVIEW_DIFF_FILE_HEADER_HEIGHT: f32 = 36.0;
/// The tab strip above every right panel surface. Terminal panes size their
/// grids from the room left below it.
const RIGHT_PANEL_HEADER_HEIGHT: f32 = PANEL_TOOLBAR_HEIGHT;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct WorkingTreeEntry {
    relative_path: String,
    absolute_path: PathBuf,
    name: String,
    is_dir: bool,
    file_icon: Option<&'static str>,
    expanded: bool,
    depth: usize,
}

/// The working-tree row an inline rename or create is editing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RightPanelFileRename {
    Rename {
        relative_path: String,
        absolute_path: PathBuf,
    },
    Create {
        parent_relative_path: String,
        depth: usize,
        is_dir: bool,
    },
}

/// A delete parked behind the confirm dialog until the user approves it.
#[derive(Clone, Debug)]
pub(super) struct RightPanelDeleteConfirm {
    pub(super) relative_path: String,
    pub(super) name: String,
    pub(super) is_dir: bool,
    /// Keyboard focus for the safe choice, so Enter cannot confirm by accident.
    pub(super) cancel_focus: FocusHandle,
    pub(super) confirm_focus: FocusHandle,
}

/// Which directory in the working tree an active OS drag will drop into.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum FilesDropTarget {
    Root,
    Directory(String),
}

/// An upload with destination collisions parked behind a replace prompt.
#[derive(Clone, Debug)]
pub(super) struct RightPanelUploadConfirm {
    pub(super) target_dir: String,
    pub(super) paths: Vec<PathBuf>,
    pub(super) conflict_count: usize,
    pub(super) first_conflict_name: String,
    pub(super) project_path: PathBuf,
    pub(super) host_key: waku_client::hosts::HostKey,
    pub(super) cancel_focus: FocusHandle,
    pub(super) confirm_focus: FocusHandle,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum TranscriptLinkRoute {
    ProjectFile(String),
    Finder(PathBuf),
    External,
    /// Recognized as a workspace file, but no project is selected to open it in.
    NoWorkspace,
}

/// Directories that must be expanded so `relative_path` is visible in a
/// working tree that starts collapsed. The file itself is not included.
pub(super) fn ancestor_directories(workspace: &Path, relative_path: &str) -> Vec<PathBuf> {
    if let Some(workspace) = posix_workspace(workspace) {
        let mut directory = workspace.trim_end_matches('/').to_owned();
        let mut ancestors = Vec::new();
        let mut parts = relative_path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            directory.push('/');
            directory.push_str(part);
            ancestors.push(PathBuf::from(&directory));
        }
        return ancestors;
    }
    if let Some(workspace) = windows_workspace(workspace) {
        let normalized = normalized_windows_path(workspace).unwrap_or_else(|| workspace.to_owned());
        let mut directory = normalized.trim_end_matches(['\\', '/']).to_owned();
        let mut ancestors = Vec::new();
        let mut parts = relative_path
            .split(['\\', '/'])
            .filter(|part| !part.is_empty() && *part != ".")
            .peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            directory.push('\\');
            directory.push_str(part);
            ancestors.push(PathBuf::from(&directory));
        }
        return ancestors;
    }
    let mut directory = workspace.to_path_buf();
    let mut ancestors = Vec::new();
    let mut components = Path::new(relative_path).components().peekable();
    while let Some(component) = components.next() {
        if components.peek().is_none() {
            break;
        }
        if let std::path::Component::Normal(part) = component {
            directory.push(part);
            ancestors.push(directory.clone());
        }
    }
    ancestors
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_file_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(index + 1).copied().and_then(hex_value),
                bytes.get(index + 2).copied().and_then(hex_value),
            )
        {
            decoded.push(high << 4 | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).unwrap_or_else(|_| path.to_owned())
}

fn markdown_file_link_path(target: &str) -> Option<PathBuf> {
    let target = crate::md::parser::strip_file_location(target.trim());
    if target
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
    {
        return url::Url::parse(target)
            .ok()?
            .to_file_path()
            .ok()
            .or_else(|| windows_file_url_path(target).map(PathBuf::from));
    }

    let decoded = percent_decode_file_path(target);
    let path = PathBuf::from(&decoded);
    if path.is_absolute() {
        Some(path)
    } else {
        normalized_windows_path(&decoded).map(PathBuf::from)
    }
}

fn normalized_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

fn workspace_relative_file_path(workspace: &Path, target: &Path) -> Option<String> {
    fn relative(workspace: &Path, target: &Path) -> Option<String> {
        let relative = target.strip_prefix(workspace).ok()?;
        if relative.as_os_str().is_empty() {
            return None;
        }
        Some(relative.to_string_lossy().into_owned())
    }

    let workspace = normalized_path(workspace);
    let target = normalized_path(target);
    // These are daemon-host paths. Routing is intentionally lexical: probing
    // the desktop filesystem would reinterpret a remote workspace locally.
    relative(&workspace, &target)
}

/// A workspace path in POSIX form, as SSH and WSL hosts report it.
///
/// A Windows desktop's `std::path` reads `/home/me` as relative and joins
/// with `\`, which a Linux daemon takes as part of a file name, so paths on
/// these hosts are routed as strings instead.
fn posix_workspace(workspace: &Path) -> Option<&str> {
    workspace.to_str().filter(|path| path.starts_with('/'))
}

fn windows_workspace(workspace: &Path) -> Option<&str> {
    workspace
        .to_str()
        .filter(|path| lexical_path::parse(path).is_some_and(|path| path.is_windows()))
}

fn workspace_separator(workspace: &Path) -> char {
    if posix_workspace(workspace).is_some() {
        '/'
    } else if windows_workspace(workspace).is_some() {
        '\\'
    } else {
        std::path::MAIN_SEPARATOR
    }
}

fn join_workspace_path(workspace: &Path, relative_path: &str) -> PathBuf {
    if let Some(workspace) = posix_workspace(workspace) {
        let mut joined = workspace.trim_end_matches('/').to_owned();
        for part in relative_path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
        {
            if !joined.ends_with('/') {
                joined.push('/');
            }
            joined.push_str(part);
        }
        return PathBuf::from(joined);
    }
    if let Some(workspace) = windows_workspace(workspace) {
        let mut joined = workspace.trim_end_matches(['\\', '/']).to_owned();
        for part in relative_path
            .split(['\\', '/'])
            .filter(|part| !part.is_empty() && *part != ".")
        {
            if !joined.ends_with(['\\', '/']) {
                joined.push('\\');
            }
            joined.push_str(part);
        }
        return PathBuf::from(normalized_windows_path(&joined).unwrap_or(joined));
    }
    workspace.join(relative_path)
}

/// Resolves which directory a working-tree row accepts OS drops into,
/// matching Zed's project panel: folders accept into themselves, files
/// accept into their parent folder (or the workspace root for top-level files).
pub(super) fn files_drop_target_for_entry(relative_path: &str, is_dir: bool) -> FilesDropTarget {
    if is_dir {
        FilesDropTarget::Directory(relative_path.to_owned())
    } else {
        match relative_path.rfind(['/', '\\']) {
            Some(index) if index > 0 => {
                FilesDropTarget::Directory(relative_path[..index].to_owned())
            }
            _ => FilesDropTarget::Root,
        }
    }
}

/// Joins `child_name` onto `base_relative` while normalizing path separators
/// to `sep`, keeping POSIX remote paths free of Windows backslashes.
pub(super) fn join_workspace_relative_path(
    base_relative: &str,
    child_name: &str,
    sep: char,
) -> String {
    let mut joined = String::new();
    for segment in base_relative
        .split(['/', '\\'])
        .chain(child_name.split(['/', '\\']))
        .filter(|part| !part.is_empty() && *part != ".")
    {
        if !joined.is_empty() {
            joined.push(sep);
        }
        joined.push_str(segment);
    }
    joined
}

fn normalized_windows_path(path: &str) -> Option<String> {
    let parsed = lexical_path::parse(path)?;
    parsed
        .is_windows()
        .then(|| parsed.normalized().to_path_string())
}

fn windows_file_url_path(trimmed: &str) -> Option<String> {
    let url = url::Url::parse(trimmed).ok()?;
    if !url.scheme().eq_ignore_ascii_case("file") {
        return None;
    }
    match url.host_str() {
        None | Some("" | "localhost") => {
            let decoded = percent_decode_file_path(url.path());
            let bytes = decoded.as_bytes();
            let candidate = if bytes.len() >= 3
                && bytes[0] == b'/'
                && bytes[1].is_ascii_alphabetic()
                && bytes[2] == b':'
            {
                &decoded[1..]
            } else {
                &decoded
            };
            normalized_windows_path(candidate)
        }
        Some(server) => {
            let decoded_tail = percent_decode_file_path(url.path());
            normalized_windows_path(&format!(r"\\{server}{decoded_tail}"))
        }
    }
}

/// Home directory of a Windows daemon host, derived from a registered
/// projectless root on that host. On non-Windows desktops we must never fall back
/// to `dirs::home_dir()`, because that would inject the local POSIX path.
fn daemon_windows_home(_workspace: &str) -> Option<String> {
    #[cfg(windows)]
    {
        dirs::home_dir().and_then(|home| normalized_windows_path(&home.to_string_lossy()))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn windows_workspace_relative_file_path(workspace: &str, target: &str) -> Option<String> {
    let workspace = lexical_path::parse(workspace)?.normalized();
    let target = lexical_path::parse(target)?.normalized();
    if !workspace.is_windows() {
        return None;
    }
    let rest = target.strip_prefix(&workspace)?;
    (!rest.is_empty()).then(|| rest.join(r"\"))
}

fn windows_transcript_link_route(target: &str, workspace: &str) -> TranscriptLinkRoute {
    let trimmed = crate::md::parser::strip_file_location(target.trim());
    let path = if trimmed
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
    {
        let Some(url_path) = windows_file_url_path(trimmed) else {
            return TranscriptLinkRoute::External;
        };
        url_path
    } else if let Some(direct) = normalized_windows_path(&percent_decode_file_path(trimmed)) {
        direct
    } else {
        let Some(reference) = crate::md::parser::file_reference_link(target) else {
            return TranscriptLinkRoute::External;
        };
        let relative = percent_decode_file_path(crate::md::parser::strip_file_location(reference));
        if relative.is_empty() {
            return TranscriptLinkRoute::NoWorkspace;
        }
        if let Some(rest) = home_relative_path(&relative) {
            return match daemon_windows_home(workspace) {
                Some(home) => {
                    let joined = format!("{}\\{rest}", home.trim_end_matches(['\\', '/']));
                    let path = normalized_windows_path(&joined).unwrap_or(joined);
                    match windows_workspace_relative_file_path(workspace, &path) {
                        Some(relative_path) => TranscriptLinkRoute::ProjectFile(relative_path),
                        None => TranscriptLinkRoute::Finder(PathBuf::from(path)),
                    }
                }
                None => TranscriptLinkRoute::Finder(PathBuf::from(relative)),
            };
        }
        format!("{}\\{relative}", workspace.trim_end_matches(['\\', '/']))
    };
    let path = normalized_windows_path(&path).unwrap_or(path);
    match windows_workspace_relative_file_path(workspace, &path) {
        Some(relative_path) => TranscriptLinkRoute::ProjectFile(relative_path),
        None => TranscriptLinkRoute::Finder(PathBuf::from(path)),
    }
}

fn normalized_posix_path(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// The path after `~/` (or `~\`) when `text` names a user's home. Such
/// references must be expanded against a home directory, never joined onto
/// the workspace.
fn home_relative_path(text: &str) -> Option<&str> {
    text.strip_prefix("~/")
        .or_else(|| text.strip_prefix("~\\"))
        .filter(|rest| !rest.is_empty())
}

/// Home directory of a POSIX daemon host, derived from registered
/// projectless roots on that host whose home prefixes `workspace` (or, for the
/// local host, the first POSIX root / local home).
fn daemon_posix_home_for_host(_workspace: &str, is_remote: bool) -> Option<PathBuf> {
    if is_remote {
        return None;
    }
    #[cfg(unix)]
    {
        dirs::home_dir().filter(|home| home.to_string_lossy().starts_with('/'))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn posix_workspace_relative_file_path(workspace: &str, target: &str) -> Option<String> {
    let workspace = normalized_posix_path(workspace);
    let relative = if workspace == "/" {
        target.strip_prefix('/')
    } else {
        target.strip_prefix(workspace.as_str())?.strip_prefix('/')
    }?;
    (!relative.is_empty()).then(|| relative.to_owned())
}

fn posix_transcript_link_route(
    target: &str,
    workspace: &str,
    is_remote: bool,
) -> TranscriptLinkRoute {
    let trimmed = crate::md::parser::strip_file_location(target.trim());
    let path = if trimmed
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
    {
        let Some(url) = url::Url::parse(trimmed)
            .ok()
            .filter(|url| matches!(url.host_str(), None | Some("" | "localhost")))
        else {
            return TranscriptLinkRoute::External;
        };
        percent_decode_file_path(url.path())
    } else if trimmed.starts_with('/') {
        percent_decode_file_path(trimmed)
    } else {
        let Some(reference) = crate::md::parser::file_reference_link(target) else {
            return TranscriptLinkRoute::External;
        };
        let relative = percent_decode_file_path(crate::md::parser::strip_file_location(reference));
        if relative.is_empty() {
            return TranscriptLinkRoute::NoWorkspace;
        }
        // `~/x` names the daemon user's home. Joining it under the workspace
        // would open a nonexistent `<workspace>/~/x`; expand it against the
        // home derived from a matching registered projectless root instead.
        if let Some(rest) = home_relative_path(&relative) {
            return match daemon_posix_home_for_host(workspace, is_remote) {
                Some(home) => {
                    let home = home.to_string_lossy().trim_end_matches('/').to_owned();
                    let path = normalized_posix_path(&format!("{home}/{rest}"));
                    match posix_workspace_relative_file_path(workspace, &path) {
                        Some(relative_path) => TranscriptLinkRoute::ProjectFile(relative_path),
                        None => TranscriptLinkRoute::Finder(PathBuf::from(path)),
                    }
                }
                // The daemon's home is unknown; admit it rather than open a
                // bogus workspace-relative path or leak local `$HOME`.
                None => TranscriptLinkRoute::Finder(PathBuf::from(relative)),
            };
        }
        format!("{workspace}/{relative}")
    };
    let path = normalized_posix_path(&path);
    match posix_workspace_relative_file_path(workspace, &path) {
        Some(relative_path) => TranscriptLinkRoute::ProjectFile(relative_path),
        None => TranscriptLinkRoute::Finder(PathBuf::from(path)),
    }
}

fn transcript_link_route_for_host(
    target: &str,
    workspace: Option<&Path>,
    is_remote: bool,
) -> TranscriptLinkRoute {
    if let Some(workspace) = workspace.and_then(posix_workspace) {
        return posix_transcript_link_route(target, workspace, is_remote);
    }
    if let Some(workspace) = workspace.and_then(windows_workspace) {
        return windows_transcript_link_route(target, workspace);
    }
    transcript_link_route(target, workspace)
}

fn transcript_link_route(target: &str, workspace: Option<&Path>) -> TranscriptLinkRoute {
    if let Some(workspace) = workspace.and_then(posix_workspace) {
        return posix_transcript_link_route(target, workspace, false);
    }
    if let Some(workspace) = workspace.and_then(windows_workspace) {
        return windows_transcript_link_route(target, workspace);
    }
    if let Some(path) = markdown_file_link_path(target) {
        let path = normalized_path(&path);
        return if let Some(relative_path) =
            workspace.and_then(|workspace| workspace_relative_file_path(workspace, &path))
        {
            TranscriptLinkRoute::ProjectFile(relative_path)
        } else {
            TranscriptLinkRoute::Finder(path)
        };
    }

    let Some(reference) = crate::md::parser::file_reference_link(target) else {
        return TranscriptLinkRoute::External;
    };
    let stripped = percent_decode_file_path(crate::md::parser::strip_file_location(reference));
    // `~/x` names the user's home, not a workspace-relative path; joining it
    // onto the workspace opens a nonexistent `<workspace>/~/x`.
    if let Some(rest) = home_relative_path(&stripped)
        && let Some(home) = dirs::home_dir()
    {
        let joined = normalized_path(&home.join(rest));
        return if let Some(relative_path) =
            workspace.and_then(|workspace| workspace_relative_file_path(workspace, &joined))
        {
            TranscriptLinkRoute::ProjectFile(relative_path)
        } else {
            TranscriptLinkRoute::Finder(joined)
        };
    }
    let Some(workspace) = workspace else {
        return TranscriptLinkRoute::NoWorkspace;
    };
    let relative = PathBuf::from(stripped);
    if relative.as_os_str().is_empty() {
        return TranscriptLinkRoute::NoWorkspace;
    }
    let joined = normalized_path(&workspace.join(relative));
    if let Some(relative_path) = workspace_relative_file_path(workspace, &joined) {
        TranscriptLinkRoute::ProjectFile(relative_path)
    } else {
        TranscriptLinkRoute::Finder(joined)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ReviewDiffViewMode {
    #[default]
    Tree,
    List,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ReviewDiffTreeRow {
    Directory {
        path: String,
        name: String,
        depth: usize,
        expanded: bool,
    },
    File {
        file_index: usize,
        depth: usize,
    },
}

/// Select from a compact, embedded subset of Material Icon Theme rather than
/// shipping its entire icon catalog. The SVG path is resolved once per entry
/// during the directory scan, not on every row paint.
pub(super) fn file_icon_for_path(path: &str) -> &'static str {
    let name = path
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(path);
    file_icon_for_name(name)
}

fn review_diff_gap_icon_path(direction: crate::review_diff::ExpansionDirection) -> &'static str {
    match direction {
        // Pierre's direction attributes and rendered chevrons are inverted by
        // CSS. Waku names the data operation directly, so encode the resulting
        // visual here: reveal-from-start points down; reveal-from-end points up.
        crate::review_diff::ExpansionDirection::Start => "icons/chevron-down.svg",
        crate::review_diff::ExpansionDirection::End => "icons/chevron-up.svg",
        crate::review_diff::ExpansionDirection::Both
        | crate::review_diff::ExpansionDirection::All => "icons/chevrons-up-down.svg",
    }
}

fn review_diff_gap_tooltip(direction: crate::review_diff::ExpansionDirection) -> String {
    match direction {
        crate::review_diff::ExpansionDirection::Start => tr!("diff.expand_context_below"),
        crate::review_diff::ExpansionDirection::End => tr!("diff.expand_context_above"),
        crate::review_diff::ExpansionDirection::Both => tr!("diff.expand_context"),
        crate::review_diff::ExpansionDirection::All => tr!("diff.expand_all_context"),
    }
}

fn review_diff_gap_directions(
    position: crate::review_diff::GapPosition,
    chunked: bool,
) -> &'static [crate::review_diff::ExpansionDirection] {
    use crate::review_diff::{ExpansionDirection, GapPosition};

    match (position, chunked) {
        (GapPosition::Leading, _) => &[ExpansionDirection::End],
        (GapPosition::Trailing, _) => &[ExpansionDirection::Start],
        (GapPosition::Between, false) => &[ExpansionDirection::Both],
        (GapPosition::Between, true) => &[ExpansionDirection::Start, ExpansionDirection::End],
    }
}

pub(super) fn diff_tree_directory_paths<'a>(
    file_paths: impl IntoIterator<Item = &'a str>,
) -> HashSet<String> {
    let mut paths = HashSet::new();
    for file_path in file_paths {
        let parts = file_path.split('/').collect::<Vec<_>>();
        let mut path = String::new();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(part);
            paths.insert(path.clone());
        }
    }
    paths
}

fn review_diff_directory_paths(files: &[crate::review_diff::File]) -> HashSet<String> {
    diff_tree_directory_paths(files.iter().map(|file| file.path.as_str()))
}

struct DiffTreeBuilderNode<'a> {
    name: &'a str,
    path: String,
    directories: Vec<DiffTreeBuilderNode<'a>>,
    files: Vec<(usize, &'a str, &'a str)>,
}

impl<'a> DiffTreeBuilderNode<'a> {
    fn new(name: &'a str, path: String) -> Self {
        Self {
            name,
            path,
            directories: Vec::new(),
            files: Vec::new(),
        }
    }

    fn insert(&mut self, file_index: usize, full_path: &'a str, parts: &[&'a str]) {
        match parts {
            [] => {}
            [file_name] => {
                self.files.push((file_index, *file_name, full_path));
            }
            [dir_name, rest @ ..] => {
                let child = if let Some(pos) = self
                    .directories
                    .iter()
                    .position(|dir| dir.name == *dir_name)
                {
                    &mut self.directories[pos]
                } else {
                    let child_path = if self.path.is_empty() {
                        (*dir_name).to_owned()
                    } else {
                        format!("{}/{dir_name}", self.path)
                    };
                    self.directories
                        .push(DiffTreeBuilderNode::new(dir_name, child_path));
                    self.directories.last_mut().expect("inserted child")
                };
                child.insert(file_index, full_path, rest);
            }
        }
    }

    fn emit_children(
        &mut self,
        depth: usize,
        expanded_paths: &HashSet<String>,
        filtering: bool,
        rows: &mut Vec<ReviewDiffTreeRow>,
    ) {
        self.directories.sort_by(|left, right| {
            left.name
                .to_ascii_lowercase()
                .cmp(&right.name.to_ascii_lowercase())
                .then_with(|| left.name.cmp(right.name))
        });
        self.files
            .sort_by(|(_, left_name, left_path), (_, right_name, right_path)| {
                left_name
                    .to_ascii_lowercase()
                    .cmp(&right_name.to_ascii_lowercase())
                    .then_with(|| left_name.cmp(right_name))
                    .then_with(|| left_path.cmp(right_path))
            });

        for dir in &mut self.directories {
            dir.emit_directory(depth, expanded_paths, filtering, rows);
        }
        for &(file_index, _, _) in &self.files {
            rows.push(ReviewDiffTreeRow::File { file_index, depth });
        }
    }

    fn emit_directory(
        &mut self,
        depth: usize,
        expanded_paths: &HashSet<String>,
        filtering: bool,
        rows: &mut Vec<ReviewDiffTreeRow>,
    ) {
        let mut compacted_name = self.name.to_owned();
        let mut current = self;
        while current.files.is_empty() && current.directories.len() == 1 {
            current = &mut current.directories[0];
            compacted_name.push('/');
            compacted_name.push_str(current.name);
        }
        let path = current.path.clone();
        let expanded = filtering || expanded_paths.contains(&path);
        rows.push(ReviewDiffTreeRow::Directory {
            path,
            name: compacted_name,
            depth,
            expanded,
        });
        if expanded {
            current.emit_children(depth + 1, expanded_paths, filtering, rows);
        }
    }
}

pub(super) fn diff_tree_rows_for_paths(
    file_paths: &[&str],
    expanded_paths: &HashSet<String>,
    filter: &str,
    view_mode: ReviewDiffViewMode,
) -> Vec<ReviewDiffTreeRow> {
    let filter = filter.trim().to_ascii_lowercase();
    let filtering = !filter.is_empty();
    let mut indexes = file_paths
        .iter()
        .enumerate()
        .filter(|(_, path)| {
            filtering
                .then(|| path.to_ascii_lowercase().contains(&filter))
                .unwrap_or(true)
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();

    match view_mode {
        ReviewDiffViewMode::List => {
            indexes.sort_by(|&left, &right| {
                let left_path = file_paths[left];
                let right_path = file_paths[right];
                let left_name = left_path.rsplit(['/', '\\']).next().unwrap_or(left_path);
                let right_name = right_path.rsplit(['/', '\\']).next().unwrap_or(right_path);
                left_name
                    .to_ascii_lowercase()
                    .cmp(&right_name.to_ascii_lowercase())
                    .then_with(|| {
                        left_path
                            .to_ascii_lowercase()
                            .cmp(&right_path.to_ascii_lowercase())
                    })
                    .then_with(|| left_path.cmp(right_path))
            });
            indexes
                .into_iter()
                .map(|file_index| ReviewDiffTreeRow::File {
                    file_index,
                    depth: 0,
                })
                .collect()
        }
        ReviewDiffViewMode::Tree => {
            let mut root = DiffTreeBuilderNode::new("", String::new());
            for file_index in indexes {
                let path = file_paths[file_index];
                let parts = path.split('/').collect::<Vec<_>>();
                root.insert(file_index, path, &parts);
            }
            let mut rows = Vec::new();
            root.emit_children(0, expanded_paths, filtering, &mut rows);
            rows
        }
    }
}

fn review_diff_tree_rows(
    files: &[crate::review_diff::File],
    expanded_paths: &HashSet<String>,
    filter: &str,
    view_mode: ReviewDiffViewMode,
) -> Vec<ReviewDiffTreeRow> {
    let paths = files
        .iter()
        .map(|file| file.path.as_str())
        .collect::<Vec<_>>();
    diff_tree_rows_for_paths(&paths, expanded_paths, filter, view_mode)
}

/// How wide and tall a diff row is drawn. The Review panel is a reading
/// surface; the copy embedded in a transcript activity is a summary and gives
/// its space back to the code.
#[derive(Clone, Copy)]
pub(super) struct DiffRowStyle {
    gutter_width: f32,
    row_height: f32,
    text_size: f32,
    /// What to put in the gutter of a row that has no line number. Git always
    /// reports positions, so this only comes up on a diff synthesized from a
    /// provider's before/after text: there the `+`/`-` marker stands in, which
    /// keeps the gutter from going blank and the meaning off color alone.
    marker_fallback: bool,
}

impl DiffRowStyle {
    /// Review-tab rows at the user's code font size. The gutter holds a
    /// right-aligned line number: ~0.6em per mono digit, five digits, plus
    /// its padding and border.
    pub(super) fn review(text_size: f32) -> Self {
        Self {
            gutter_width: (text_size * 3.0 + 14.0).round(),
            row_height: (text_size * 1.5).round(),
            text_size,
            marker_fallback: false,
        }
    }

    /// The same rows the Review tab draws, so an edit reads the same wherever
    /// it is opened.
    pub(super) fn activity(text_size: f32) -> Self {
        Self {
            marker_fallback: true,
            ..Self::review(text_size)
        }
    }

    pub(super) fn gutter_width(&self) -> f32 {
        self.gutter_width
    }
}

/// Selection identity for one diff code row. Selection resolves a drag by
/// looking rows up by key, so every row must have its own.
///
/// Rows with line numbers key on them: they survive Review's gap expansion,
/// where a revealed gap shifts every later row's index. Rows without them — a
/// diff synthesized from a provider's before/after text — key on the row index
/// instead, which is stable there because an activity diff is only ever
/// rebuilt whole. Keying those on their (absent) numbers gave every added row
/// the same key, and a drag resolved against whichever duplicate registered
/// first: selections jumped rows, skipped wrapped lines, and collapsed when
/// the head crossed into context.
fn diff_row_selection_key(
    key_prefix: &str,
    line: &crate::review_diff::Line,
    index: usize,
) -> String {
    let kind = match &line.kind {
        crate::review_diff::LineKind::Context => "context",
        crate::review_diff::LineKind::Addition => "addition",
        crate::review_diff::LineKind::Deletion => "deletion",
        _ => "other",
    };
    match (line.old_line, line.new_line) {
        (None, None) => format!("{key_prefix}-line-{}-{kind}-i{index}", line.file_index),
        (old, new) => format!(
            "{key_prefix}-line-{}-{kind}-{}-{}",
            line.file_index,
            old.unwrap_or(0),
            new.unwrap_or(0),
        ),
    }
}

/// Right-click actions for Review's diff text. An empty selection offers no
/// menu, and the chosen text is snapshotted so closing the menu or clicking it
/// cannot clear the spans before they are copied.
fn review_diff_selection_menu_items(selection: &TranscriptSelection) -> Vec<MenuItem> {
    let Some(text) = selection.selection.borrow().selected_text() else {
        return Vec::new();
    };
    vec![
        MenuItem::new(tr!("common.copy_selection"), move |_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        })
        .icon("icons/copy.svg")
        .shortcut(crate::platform::primary_shortcut("⌘C", "Ctrl+C")),
    ]
}

/// One context, addition, or deletion row, shared by the Review panel and the
/// diff inside an expanded file-change activity so the two never drift.
pub(super) fn render_diff_code_row(
    line: &crate::review_diff::Line,
    index: usize,
    key_prefix: &str,
    selection: &TranscriptSelection,
    focus: Option<&FocusHandle>,
    style: DiffRowStyle,
    theme: &Theme,
) -> AnyElement {
    let semantic_body_opacity = if theme.is_dark { 0.20 } else { 0.12 };
    let semantic_gutter_opacity = if theme.is_dark { 0.15 } else { 0.09 };
    let (marker, body_background, gutter_background, edge, number_color) = match &line.kind {
        crate::review_diff::LineKind::Addition => (
            "+",
            Some(theme.success.opacity(semantic_body_opacity)),
            Some(theme.success.opacity(semantic_gutter_opacity)),
            Some(theme.success),
            theme.success,
        ),
        crate::review_diff::LineKind::Deletion => (
            "-",
            Some(theme.danger.opacity(semantic_body_opacity)),
            Some(theme.danger.opacity(semantic_gutter_opacity)),
            Some(theme.danger),
            theme.danger,
        ),
        _ => (" ", None, None, None, theme.text_tertiary),
    };
    let shown_line = line.new_line.or(line.old_line);
    let flat = review_diff_flat_text(line, theme);
    let selectable = md::render::selectable_flat_text(
        &flat,
        crate::md::selection::TextKey::new(diff_row_selection_key(key_prefix, line, index), index),
        selection.clone(),
        theme.code_wash,
        theme.selection,
        false,
    );
    let gutter = div()
        .w(px(style.gutter_width))
        .min_h(px(style.row_height))
        .self_stretch()
        .flex_none()
        .pr(px(9.0))
        .flex()
        .items_start()
        .justify_end()
        .border_r_1()
        .border_color(theme.border)
        .text_color(number_color)
        .when_some(gutter_background, |gutter, background| {
            gutter.bg(background)
        })
        .child(
            shown_line
                .map(|line| line.to_string())
                .or_else(|| style.marker_fallback.then(|| marker.to_owned()))
                .unwrap_or_default(),
        );
    let body = div()
        .min_h(px(style.row_height))
        .self_stretch()
        .min_w_0()
        .flex_1()
        .pl(px(12.0))
        .flex()
        .items_start()
        .when_some(body_background, |body, background| body.bg(background))
        .child(
            div()
                .id(SharedString::from(format!(
                    "{key_prefix}-line-content-{index}"
                )))
                .min_h(px(style.row_height))
                .min_w_0()
                .flex_1()
                .pr(px(10.0))
                .flex()
                .items_start()
                .overflow_hidden()
                .whitespace_normal()
                .child(selectable),
        );
    div()
        .id(SharedString::from(format!("{key_prefix}-row-{index}")))
        .w_full()
        .min_w_0()
        .min_h(px(style.row_height))
        // A wrapped line makes the row taller than one line. Stacked in a
        // scrolling column, a shrinkable row would be squeezed back to one
        // and paint its overflow over the row beneath it.
        .flex_none()
        .flex()
        .items_stretch()
        .font_family(md::render::MONO_FAMILY)
        .text_size(px(style.text_size))
        .line_height(px(style.row_height))
        .when_some(edge, |row, edge| row.border_l_2().border_color(edge))
        // Clicking a code row hands focus to the diff pane rather than leaving
        // it in a filter input or terminal that would shadow Ctrl+C. Rows with
        // their own focus handle (e.g. git commit view) keep their own wiring.
        .when_some(focus.cloned(), |row, focus| {
            row.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.focus(&focus, cx);
            })
        })
        .child(gutter)
        .child(body)
        .into_any_element()
}

fn review_diff_flat_text(line: &crate::review_diff::Line, theme: &Theme) -> md::render::FlatText {
    let text = line.content.clone();
    let palette = MarkdownPalette::from_theme(theme);
    let code_font = font(md::render::MONO_FAMILY);
    let mut runs = Vec::with_capacity(line.tokens.len() * 2 + 1);
    let mut offset = 0;
    let mut push = |len: usize, color: Hsla| {
        if len > 0 {
            runs.push(TextRun {
                len,
                font: code_font.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            });
        }
    };
    for token in &line.tokens {
        if token.range.start > offset {
            push(token.range.start - offset, theme.text_secondary);
        }
        push(token.range.len(), palette.token(token.class));
        offset = token.range.end;
    }
    if offset < text.len() {
        push(text.len() - offset, theme.text_secondary);
    }
    md::render::FlatText {
        text: text.into(),
        runs,
        ..Default::default()
    }
}

fn file_icon_for_name(name: &str) -> &'static str {
    let name = name.to_ascii_lowercase();
    let named_icon = if name.starts_with("readme") {
        Some("icons/file-types/readme.svg")
    } else if name.starts_with("license")
        || name.starts_with("licence")
        || name.starts_with("copying")
    {
        Some("icons/file-types/certificate.svg")
    } else if name.starts_with("dockerfile") || name.starts_with("compose.") {
        Some("icons/file-types/docker.svg")
    } else if name == "cmakelists.txt" || name.starts_with("cmake.") {
        Some("icons/file-types/cmake.svg")
    } else if name == "makefile" || name.starts_with("makefile.") || name == "justfile" {
        Some("icons/file-types/makefile.svg")
    } else if matches!(
        name.as_str(),
        "cargo.toml" | "cargo.lock" | "rust-toolchain.toml"
    ) {
        Some("icons/file-types/rust.svg")
    } else if matches!(name.as_str(), "go.mod" | "go.sum" | "go.work") {
        Some("icons/file-types/go.svg")
    } else if name == "pyproject.toml" || name == "pipfile" || name.starts_with("requirements") {
        Some("icons/file-types/python.svg")
    } else if matches!(name.as_str(), "bun.lock" | "bun.lockb" | "bunfig.toml") {
        Some("icons/file-types/bun.svg")
    } else if name.starts_with("pnpm-") || name == ".pnpmfile.cjs" {
        Some("icons/file-types/pnpm.svg")
    } else if name == "yarn.lock" || name.starts_with(".yarnrc") {
        Some("icons/file-types/yarn.svg")
    } else if name == "package.json" {
        Some("icons/file-types/nodejs.svg")
    } else if name == "package-lock.json" {
        Some("icons/file-types/npm.svg")
    } else if name.starts_with("tsconfig.") || name == "tsconfig.json" {
        Some("icons/file-types/typescript.svg")
    } else if name.starts_with("jsconfig.") || name == "jsconfig.json" {
        Some("icons/file-types/javascript.svg")
    } else if name == ".gitignore"
        || name == ".gitattributes"
        || name == ".gitmodules"
        || name == ".gitconfig"
    {
        Some("icons/file-types/git.svg")
    } else if name == ".editorconfig" {
        Some("icons/file-types/editorconfig.svg")
    } else if name.starts_with(".env") {
        Some("icons/file-types/settings.svg")
    } else if name.starts_with(".prettier") || name.starts_with("prettier.config.") {
        Some("icons/file-types/prettier.svg")
    } else if name.starts_with(".eslint") || name.starts_with("eslint.config.") {
        Some("icons/file-types/eslint.svg")
    } else if name.starts_with("biome.json") {
        Some("icons/file-types/biome.svg")
    } else if name.starts_with(".babel") || name.starts_with("babel.config.") {
        Some("icons/file-types/babel.svg")
    } else if name.starts_with(".stylelint") || name.starts_with("stylelint.config.") {
        Some("icons/file-types/stylelint.svg")
    } else if name.starts_with("vite.config.") {
        Some("icons/file-types/vite.svg")
    } else if name.starts_with("vitest.config.") || name.starts_with("vitest.workspace.") {
        Some("icons/file-types/vitest.svg")
    } else if name.starts_with("webpack.") {
        Some("icons/file-types/webpack.svg")
    } else if name.starts_with("rollup.config.") {
        Some("icons/file-types/rollup.svg")
    } else if name.starts_with("next.config.") {
        Some("icons/file-types/next.svg")
    } else if name == "next-env.d.ts" {
        Some("icons/file-types/next.svg")
    } else if name.starts_with("nuxt.config.") || name == ".nuxtrc" {
        Some("icons/file-types/nuxt.svg")
    } else if name.starts_with("astro.config.") {
        Some("icons/file-types/astro.svg")
    } else if name == "angular.json" || name.ends_with(".component.ts") {
        Some("icons/file-types/angular.svg")
    } else if name == "nest-cli.json" {
        Some("icons/file-types/nest.svg")
    } else if name.starts_with("tailwind.config.") {
        Some("icons/file-types/tailwindcss.svg")
    } else if name.starts_with("svelte.config.") {
        Some("icons/file-types/svelte.svg")
    } else if name.starts_with("vue.config.") {
        Some("icons/file-types/vue.svg")
    } else if name == "firebase.json" || name == ".firebaserc" {
        Some("icons/file-types/firebase.svg")
    } else if name == "supabase.toml" {
        Some("icons/file-types/supabase.svg")
    } else if name.starts_with("prisma.config.") {
        Some("icons/file-types/prisma.svg")
    } else if name == "turbo.json" {
        Some("icons/file-types/turborepo.svg")
    } else if name.starts_with("deno.json") || name == "deno.lock" {
        Some("icons/file-types/deno.svg")
    } else if name == ".gitlab-ci.yml" || name == ".gitlab-ci.yaml" {
        Some("icons/file-types/gitlab.svg")
    } else if name == "kustomization.yaml" || name == "kustomization.yml" {
        Some("icons/file-types/kubernetes.svg")
    } else if name == "chart.yaml" || name == "values.yaml" {
        Some("icons/file-types/helm.svg")
    } else if name == "nginx.conf" {
        Some("icons/file-types/nginx.svg")
    } else if name == ".nvmrc" || name == ".node-version" {
        Some("icons/file-types/nodejs.svg")
    } else if name == "build.gradle"
        || name == "settings.gradle"
        || name == "gradlew"
        || name == "gradlew.bat"
    {
        Some("icons/file-types/gradle.svg")
    } else if name.contains(".stories.") || name.contains(".story.") {
        Some("icons/file-types/storybook.svg")
    } else if name == "gemfile" || name == "gemfile.lock" {
        Some("icons/file-types/ruby.svg")
    } else if name == "pom.xml" {
        Some("icons/file-types/java.svg")
    } else {
        None
    };
    if let Some(icon) = named_icon {
        return icon;
    }

    let extension = Path::new(&name)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("");
    match extension {
        "rs" => "icons/file-types/rust.svg",
        "js" | "mjs" | "cjs" => "icons/file-types/javascript.svg",
        "ts" | "mts" | "cts" => "icons/file-types/typescript.svg",
        "jsx" | "tsx" => "icons/file-types/react.svg",
        "py" | "pyi" | "pyw" => "icons/file-types/python.svg",
        "go" => "icons/file-types/go.svg",
        "c" | "h" | "m" => "icons/file-types/c.svg",
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" | "mm" => "icons/file-types/cpp.svg",
        "cs" => "icons/file-types/csharp.svg",
        "swift" => "icons/file-types/swift.svg",
        "kt" | "kts" => "icons/file-types/kotlin.svg",
        "java" | "class" => "icons/file-types/java.svg",
        "rb" => "icons/file-types/ruby.svg",
        "php" => "icons/file-types/php.svg",
        "html" | "htm" => "icons/file-types/html.svg",
        "css" | "less" => "icons/file-types/css.svg",
        "scss" | "sass" => "icons/file-types/sass.svg",
        "json" | "jsonc" | "jsonl" => "icons/file-types/json.svg",
        "yaml" | "yml" => "icons/file-types/yaml.svg",
        "toml" | "ini" | "cfg" | "conf" | "config" => "icons/file-types/settings.svg",
        "xml" | "xsl" | "plist" => "icons/file-types/xml.svg",
        "md" | "mdx" | "markdown" => "icons/file-types/markdown.svg",
        "sh" | "bash" | "zsh" | "fish" => "icons/file-types/console.svg",
        "ps1" | "psm1" => "icons/file-types/powershell.svg",
        "sql" | "db" | "sqlite" | "sqlite3" | "csv" | "xls" | "xlsx" => {
            "icons/file-types/database.svg"
        }
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "ico" | "tiff" => {
            "icons/file-types/image.svg"
        }
        "svg" => "icons/file-types/svg.svg",
        "pdf" => "icons/file-types/pdf.svg",
        "mp3" | "wav" | "flac" | "ogg" | "m4a" => "icons/file-types/audio.svg",
        "mp4" | "mov" | "avi" | "webm" | "mkv" => "icons/file-types/video.svg",
        "zip" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "tar" | "jar" => {
            "icons/file-types/zip.svg"
        }
        "wasm" | "wat" => "icons/file-types/webassembly.svg",
        "svelte" => "icons/file-types/svelte.svg",
        "vue" => "icons/file-types/vue.svg",
        "tf" | "tfvars" => "icons/file-types/terraform.svg",
        "graphql" | "gql" => "icons/file-types/graphql.svg",
        "lua" => "icons/file-types/lua.svg",
        "dart" => "icons/file-types/dart.svg",
        "astro" => "icons/file-types/astro.svg",
        "coffee" | "cson" => "icons/file-types/coffee.svg",
        "cr" => "icons/file-types/crystal.svg",
        "ex" | "exs" => "icons/file-types/elixir.svg",
        "elm" => "icons/file-types/elm.svg",
        "erl" | "hrl" => "icons/file-types/erlang.svg",
        "clj" | "cljs" | "cljc" | "edn" => "icons/file-types/clojure.svg",
        "hs" | "lhs" => "icons/file-types/haskell.svg",
        "hx" | "hxml" => "icons/file-types/haxe.svg",
        "jinja" | "jinja2" | "j2" => "icons/file-types/jinja.svg",
        "jl" => "icons/file-types/julia.svg",
        "ml" | "mli" => "icons/file-types/ocaml.svg",
        "pl" | "pm" => "icons/file-types/perl.svg",
        "prisma" => "icons/file-types/prisma.svg",
        "pug" | "jade" => "icons/file-types/pug.svg",
        "scala" | "sbt" | "sc" => "icons/file-types/scala.svg",
        "sol" => "icons/file-types/solidity.svg",
        "tex" | "sty" | "cls" => "icons/file-types/tex.svg",
        "xaml" => "icons/file-types/xaml.svg",
        "zig" => "icons/file-types/zig.svg",
        "nix" => "icons/file-types/nix.svg",
        "proto" => "icons/file-types/proto.svg",
        "diff" | "patch" => "icons/file-types/diff.svg",
        "exe" | "dll" | "so" | "dylib" => "icons/file-types/exe.svg",
        "lock" => "icons/file-types/lock.svg",
        _ => "icons/file-types/file.svg",
    }
}

#[cfg(test)]
fn visible_working_tree_entries(
    root: &Path,
    expanded_paths: &HashSet<PathBuf>,
) -> Vec<WorkingTreeEntry> {
    fn visit(
        directory: &Path,
        relative_directory: &Path,
        depth: usize,
        expanded_paths: &HashSet<PathBuf>,
        entries: &mut Vec<WorkingTreeEntry>,
    ) {
        let Ok(read_dir) = std::fs::read_dir(directory) else {
            return;
        };
        let mut children = read_dir
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == ".git" {
                    return None;
                }
                let file_type = entry.file_type().ok()?;
                // Follow directory symlinks and Windows junctions; `visit` only
                // descends into `expanded_paths` (a finite, user-driven set), so
                // link cycles cannot loop forever.
                let is_dir = file_type.is_dir()
                    || (file_type.is_symlink()
                        && std::fs::metadata(entry.path()).is_ok_and(|m| m.is_dir()));
                Some((entry.path(), name, is_dir))
            })
            .collect::<Vec<_>>();
        children.sort_by_key(|(_, name, is_dir)| (!*is_dir, name.to_lowercase()));

        for (absolute_path, name, is_dir) in children {
            let relative_path = relative_directory.join(&name);
            let expanded = is_dir && expanded_paths.contains(&absolute_path);
            let file_icon = (!is_dir).then(|| file_icon_for_name(&name));
            entries.push(WorkingTreeEntry {
                relative_path: relative_path.to_string_lossy().into_owned(),
                absolute_path: absolute_path.clone(),
                name,
                is_dir,
                file_icon,
                expanded,
                depth,
            });
            if expanded {
                visit(
                    &absolute_path,
                    &relative_path,
                    depth + 1,
                    expanded_paths,
                    entries,
                );
            }
        }
    }

    let mut entries = Vec::new();
    visit(root, Path::new(""), 0, expanded_paths, &mut entries);
    entries
}

/// The language name for a file, as understood by [`crate::md::highlight`].
/// Names the lexer does not know simply render unhighlighted.
pub(super) fn file_highlighter_language(relative_path: &str) -> &'static str {
    let file_name = relative_path
        .rsplit(['/', '\\'])
        .find(|segment| !segment.is_empty())
        .unwrap_or("");
    let normalized_file_name = file_name.to_ascii_lowercase();

    // Lockfiles often have a generic `.lock` suffix (or no useful extension),
    // so resolve their actual serialization format before extension fallback.
    let lockfile_language = match normalized_file_name.as_str() {
        "bun.lock"
        | "composer.lock"
        | "conan.lock"
        | "deno.lock"
        | "flake.lock"
        | "npm-shrinkwrap.json"
        | "package-lock.json"
        | "package.resolved"
        | "packages.lock.json"
        | "pipfile.lock" => Some("json"),
        "cargo.lock" | "pdm.lock" | "poetry.lock" | "uv.lock" => Some("toml"),
        "chart.lock" | "gemfile.lock" | "pnpm-lock.yaml" | "podfile.lock" | "pubspec.lock"
        | "yarn.lock" => Some("yaml"),
        "mix.lock" => Some("elixir"),
        _ => None,
    };
    if let Some(language) = lockfile_language {
        return language;
    }

    if file_name == "Makefile" || file_name.starts_with("Makefile.") {
        return "make";
    }
    if normalized_file_name == "dockerfile" || normalized_file_name.starts_with("dockerfile.") {
        return "dockerfile";
    }

    match Path::new(file_name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("rs") => "rust",
        Some("ts" | "mts" | "cts") => "typescript",
        Some("tsx") => "tsx",
        Some("js" | "jsx" | "mjs" | "cjs") => "javascript",
        Some("py" | "pyi") => "python",
        Some("go") => "go",
        Some("c") => "c",
        Some("h" | "hpp" | "hh" | "hxx" | "cc" | "cpp" | "cxx") => "cpp",
        Some("m" | "mm") => "objc",
        Some("java" | "kt" | "kts") => "java",
        Some("cs") => "csharp",
        Some("scala" | "sc") => "scala",
        Some("rb" | "rake" | "gemspec") => "ruby",
        Some("swift") => "swift",
        Some("json" | "jsonc" | "json5") => "json",
        Some("yaml" | "yml") => "yaml",
        Some("toml") => "toml",
        Some("ini" | "cfg" | "conf") => "ini",
        Some("sh" | "bash" | "zsh" | "fish") => "bash",
        Some("css" | "scss" | "sass" | "less") => "css",
        Some("html" | "htm" | "xml" | "svg" | "vue" | "svelte") => "html",
        Some("sql") => "sql",
        Some("diff" | "patch") => "diff",
        Some("md" | "markdown" | "mdx") => "markdown",
        _ => "text",
    }
}

fn svg_preview(source: &str) -> Arc<gpui::Image> {
    Arc::new(gpui::Image::from_bytes(
        gpui::ImageFormat::Svg,
        source.as_bytes().to_vec(),
    ))
}

/// Lightweight well-formedness check used during live split SVG editing so
/// half-typed tags keep showing the previous valid render instead of flashing
/// an error frame.
fn is_valid_svg_xml(source: &str) -> bool {
    roxmltree::Document::parse(source).is_ok_and(|doc| {
        doc.root_element()
            .tag_name()
            .name()
            .eq_ignore_ascii_case("svg")
    })
}

fn encoding_label(encoding: waku_client::workspace::TextFileEncoding) -> &'static str {
    use waku_client::workspace::TextFileEncoding;
    match encoding {
        TextFileEncoding::Utf8 => "UTF-8",
        TextFileEncoding::Utf8Bom => "UTF-8 BOM",
        TextFileEncoding::Utf16Le => "UTF-16 LE",
        TextFileEncoding::Utf16Be => "UTF-16 BE",
        TextFileEncoding::Gb18030 => "GB18030",
        TextFileEncoding::Big5 => "Big5",
        TextFileEncoding::ShiftJis => "Shift_JIS",
        TextFileEncoding::EucJp => "EUC-JP",
        TextFileEncoding::EucKr => "EUC-KR",
        TextFileEncoding::Windows1252 => "Windows-1252",
        TextFileEncoding::Windows1251 => "Windows-1251",
    }
}

/// Maximum bytes read into the editor for a read-only head or tail slice of a
/// file exceeding the 8 MiB editable text limit.
const LARGE_FILE_PREVIEW_BYTES: u64 = 256 * 1024;

fn format_byte_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Decodes a bounded byte slice from the head or tail of an oversized file for
/// read-only preview. Rejects binary slices (NUL in the first 8 KiB) and trims
/// incomplete UTF-8 sequences at the sliced boundary.
fn decode_large_file_slice(
    bytes: &[u8],
    slice: LargeFileSlice,
    offset: u64,
) -> Result<String, String> {
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return Err(tr!("files.large_file_binary"));
    }
    let trimmed = match slice {
        LargeFileSlice::Head => {
            // Trim up to 3 trailing bytes if they form an incomplete UTF-8 char.
            let mut end = bytes.len();
            if end > 0 {
                let scan_start = end.saturating_sub(4);
                if let Err(err) = std::str::from_utf8(&bytes[scan_start..end])
                    && err.error_len().is_none()
                {
                    end = scan_start + err.valid_up_to();
                }
            }
            &bytes[..end]
        }
        LargeFileSlice::Tail => {
            let mut start = 0;
            // Skip up to 3 leading UTF-8 continuation bytes (`10xxxxxx`).
            while start < bytes.len() && start < 3 && (bytes[start] & 0xC0) == 0x80 {
                start += 1;
            }
            let slice_bytes = &bytes[start..];
            // When slicing mid-file, skip the partial first line if a newline
            // appears near the start so the tail begins on a clean line.
            if offset > 0
                && let Some(pos) = slice_bytes.iter().take(4096).position(|&b| b == b'\n')
            {
                &slice_bytes[pos + 1..]
            } else {
                slice_bytes
            }
        }
    };
    Ok(String::from_utf8_lossy(trimmed).into_owned())
}

enum PanelFile {
    Text(
        String,
        Option<Arc<gpui::Image>>,
        waku_client::workspace::TextFileEncoding,
    ),
    Image(Arc<gpui::Image>),
    #[cfg(target_os = "windows")]
    Pdf,
    Error {
        message: String,
        too_large: bool,
    },
}

/// SVG stays editable. All other image formats bypass the text reader.
fn binary_image_format(path: &str) -> Option<gpui::ImageFormat> {
    markdown_images::image_format_for_name(path).filter(|format| *format != gpui::ImageFormat::Svg)
}

fn read_right_panel_file(
    workspace: &waku_client::WorkspaceClient,
    project_path: &Path,
    relative_path: &str,
) -> PanelFile {
    #[cfg(target_os = "windows")]
    if html_preview::is_pdf_file(relative_path) {
        return PanelFile::Pdf;
    }
    if let Some(format) = binary_image_format(relative_path) {
        return match markdown_images::read_workspace_bytes(
            workspace,
            project_path,
            relative_path,
            markdown_images::MAX_IMAGE_BYTES,
        ) {
            Ok(bytes) => PanelFile::Image(Arc::new(gpui::Image::from_bytes(format, bytes))),
            Err(error) => PanelFile::Error {
                message: format!("{}\n{error}", tr!("files.image_unavailable")),
                too_large: false,
            },
        };
    }
    match workspace.request(waku_client::WorkspaceOperation::ReadTextFile {
        root: project_path.to_path_buf(),
        relative_path: PathBuf::from(relative_path),
    }) {
        Ok(waku_client::WorkspaceResult::TextFile { content, encoding }) => {
            let image = (markdown_images::image_format_for_name(relative_path)
                == Some(gpui::ImageFormat::Svg))
            .then(|| svg_preview(&content));
            PanelFile::Text(content, image, encoding)
        }
        Ok(_) => PanelFile::Error {
            message: tr!(
                "files.unable_to_edit",
                error = "the daemon returned an invalid file response"
            ),
            too_large: false,
        },
        Err(error) => {
            let raw = error.to_string();
            let too_large = raw.contains("is too large to open in the editor");
            PanelFile::Error {
                message: tr!("files.unable_to_edit", error = raw),
                too_large,
            }
        }
    }
}

impl RightPanelSurface {
    fn label(&self) -> String {
        match self {
            Self::Browser(_) => tr!("right_panel.browser"),
            Self::Terminal(_) => tr!("right_panel.terminal"),
            Self::Files => tr!("right_panel.files"),
            Self::Diff => tr!("right_panel.diff"),
            Self::GitGraph => tr!("right_panel.git_graph"),
            Self::File(path) => path
                .rsplit(['/', '\\'])
                .find(|segment| !segment.is_empty())
                .unwrap_or(path)
                .to_owned(),
        }
    }
}

fn right_panel_tab_label(surface: &RightPanelSurface, files_selected_path: Option<&str>) -> String {
    let label = match surface {
        RightPanelSurface::Files => files_selected_path
            .and_then(|path| path.rsplit(['/', '\\']).find(|segment| !segment.is_empty()))
            .map(str::to_owned)
            .unwrap_or_else(|| tr!("right_panel.files")),
        _ => surface.label(),
    };
    single_line_label(&label)
}

fn right_panel_tab_icon(
    surface: &RightPanelSurface,
    files_selected_path: Option<&str>,
) -> &'static str {
    match surface {
        RightPanelSurface::Files => files_selected_path
            .map(file_icon_for_path)
            .unwrap_or_else(|| surface.icon_path()),
        _ => surface.icon_path(),
    }
}

/// What the header's right-panel terminal button should do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RightPanelTerminalToggle {
    /// A terminal is already the surface on screen.
    Hide,
    /// Reveal this existing terminal tab.
    Show(usize),
    /// No terminal tab yet.
    OpenNew,
}

/// Files and Git are single-instance surfaces. A terminal tab is not, so the
/// header button hides the panel only while a terminal is showing, and
/// otherwise reveals the active terminal tab, the first one, or a new one.
fn right_panel_terminal_toggle(
    visible: bool,
    surfaces: &[RightPanelSurface],
    active: Option<usize>,
) -> RightPanelTerminalToggle {
    let active_terminal = active.filter(|index| {
        surfaces
            .get(*index)
            .is_some_and(|surface| matches!(surface, RightPanelSurface::Terminal(_)))
    });
    if visible && active_terminal.is_some() {
        return RightPanelTerminalToggle::Hide;
    }
    if let Some(index) = active_terminal.or_else(|| {
        surfaces
            .iter()
            .position(|surface| matches!(surface, RightPanelSurface::Terminal(_)))
    }) {
        return RightPanelTerminalToggle::Show(index);
    }
    RightPanelTerminalToggle::OpenNew
}

fn reusable_surface_index(
    surfaces: &[RightPanelSurface],
    requested: &RightPanelSurface,
) -> Option<usize> {
    match requested {
        RightPanelSurface::Browser(_) | RightPanelSurface::Terminal(_) => None,
        RightPanelSurface::Files
        | RightPanelSurface::Diff
        | RightPanelSurface::File(_)
        | RightPanelSurface::GitGraph => surfaces.iter().position(|surface| surface == requested),
    }
}

#[derive(Clone, Copy)]
pub(super) enum TabScrollFadeSide {
    Left,
    Right,
}

/// Which panel a tab scroll helper addresses; the two panels keep separate
/// pending-reveal state.
#[derive(Clone, Copy)]
pub(super) enum PanelTabs {
    RightPanel,
    BottomPanel,
}

fn tab_scroll_fade_visibility(offset_x: Pixels, max_offset: Pixels) -> (bool, bool) {
    let scrolled = -offset_x;
    let threshold = px(0.5);
    (scrolled > threshold, max_offset - scrolled > threshold)
}

fn fade_safe_tab_offset(
    current_offset: Pixels,
    max_offset: Pixels,
    item_left: Pixels,
    item_right: Pixels,
    viewport_left: Pixels,
    viewport_right: Pixels,
) -> Pixels {
    let inset = px(TAB_SCROLL_FADE_WIDTH);
    let mut offset = current_offset;
    let visible_left = item_left + offset;
    let visible_right = item_right + offset;
    if visible_left < viewport_left + inset {
        offset += viewport_left + inset - visible_left;
    } else if visible_right > viewport_right - inset {
        offset -= visible_right - (viewport_right - inset);
    }
    offset.clamp(-max_offset, px(0.0))
}

pub(super) fn tab_scroll_reveal_guard(
    scroll_handle: ScrollHandle,
    tab_index: usize,
    waku: WeakEntity<Waku>,
    panel: PanelTabs,
) -> impl IntoElement {
    canvas(
        move |_, window, _| {
            if let Some(item) = scroll_handle.bounds_for_item(tab_index) {
                let viewport = scroll_handle.bounds();
                let offset = scroll_handle.offset();
                let safe_offset = fade_safe_tab_offset(
                    offset.x,
                    scroll_handle.max_offset().x,
                    item.left(),
                    item.right(),
                    viewport.left(),
                    viewport.right(),
                );
                if safe_offset != offset.x {
                    scroll_handle.set_offset(point(safe_offset, offset.y));
                }
            }

            window.on_next_frame(move |_, cx| {
                let _ = waku.update(cx, |this, cx| {
                    let pending = match panel {
                        PanelTabs::RightPanel => &mut this.right_panel_pending_tab_reveal,
                        PanelTabs::BottomPanel => &mut this.bottom_panel_pending_tab_reveal,
                    };
                    if *pending == Some(tab_index) {
                        *pending = None;
                        cx.notify();
                    }
                });
            });
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

pub(super) fn tab_scroll_fade(
    scroll_handle: ScrollHandle,
    side: TabScrollFadeSide,
    surface: Hsla,
) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            let (show_left, show_right) =
                tab_scroll_fade_visibility(scroll_handle.offset().x, scroll_handle.max_offset().x);
            let visible = match side {
                TabScrollFadeSide::Left => show_left,
                TabScrollFadeSide::Right => show_right,
            };
            visible.then(|| {
                let transparent = surface.opacity(0.0);
                let background = match side {
                    TabScrollFadeSide::Left => linear_gradient(
                        90.0,
                        linear_color_stop(surface, 0.0),
                        linear_color_stop(transparent, 1.0),
                    ),
                    TabScrollFadeSide::Right => linear_gradient(
                        90.0,
                        linear_color_stop(transparent, 0.0),
                        linear_color_stop(surface, 1.0),
                    ),
                };
                fill(bounds, background)
            })
        },
        |_, fade, window, _| {
            if let Some(fade) = fade {
                window.paint_quad(fade);
            }
        },
    )
    .absolute()
    .top_0()
    .bottom_0()
    .when(matches!(side, TabScrollFadeSide::Left), |element| {
        element.left_0()
    })
    .when(matches!(side, TabScrollFadeSide::Right), |element| {
        element.right_0()
    })
    .w(px(TAB_SCROLL_FADE_WIDTH))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct UploadTopLevelCandidate {
    source_path: PathBuf,
    name: String,
    is_dir: bool,
    ui_rel: String,
    rpc_rel: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum PlannedUploadOp {
    EnsureDir {
        rpc_rel: PathBuf,
        overwrite: bool,
    },
    WriteFile {
        local_path: PathBuf,
        rpc_rel: PathBuf,
        size: u64,
        overwrite: bool,
        replace_directory: bool,
    },
}

#[derive(Debug)]
struct UploadPlan {
    ops: Vec<PlannedUploadOp>,
    total_bytes: u64,
    display_name: String,
    item_count: usize,
    single_uploaded_dir_rel: Option<String>,
}

fn upload_display_label(candidates: &[UploadTopLevelCandidate]) -> String {
    match candidates {
        [] => String::new(),
        [single] => single.name.clone(),
        [first, rest @ ..] => tr!(
            "files.upload_many_label",
            name = first.name,
            rest = rest.len()
        ),
    }
}

fn expand_workspace_directory_and_ancestors(
    workspace: &Path,
    dir_relative: &str,
    expanded_paths: &mut HashSet<PathBuf>,
) {
    let sep = workspace_separator(workspace);
    let mut prefix = String::new();
    for segment in dir_relative
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".")
    {
        if !prefix.is_empty() {
            prefix.push(sep);
        }
        prefix.push_str(segment);
        expanded_paths.insert(join_workspace_path(workspace, &prefix));
    }
}

/// Moves expanded-directory keys — absolute daemon paths — under a renamed entry.
fn retarget_expanded_paths(
    expanded: &mut HashSet<PathBuf>,
    project_path: &Path,
    from_relative: &str,
    to_relative: &str,
) {
    let from = join_workspace_path(project_path, from_relative)
        .to_string_lossy()
        .into_owned();
    let to = join_workspace_path(project_path, to_relative)
        .to_string_lossy()
        .into_owned();
    let moves: Vec<(PathBuf, PathBuf)> = expanded
        .iter()
        .filter_map(|path| {
            let key = path.to_string_lossy();
            if key == from {
                return Some((path.clone(), PathBuf::from(&to)));
            }
            ['/', '\\'].into_iter().find_map(|sep| {
                key.strip_prefix(&format!("{from}{sep}"))
                    .map(|rest| (path.clone(), PathBuf::from(format!("{to}{sep}{rest}"))))
            })
        })
        .collect();
    for (old, new) in moves {
        expanded.remove(&old);
        expanded.insert(new);
    }
}

fn prepare_upload_candidates(
    paths: &[PathBuf],
    project_path: &Path,
    target_dir: &str,
    is_local: bool,
) -> anyhow::Result<Vec<UploadTopLevelCandidate>> {
    let sep = workspace_separator(project_path);
    let normalized_target = join_workspace_relative_path("", target_dir, sep);
    let dest_dir_canon = if is_local {
        let dest_dir_path = if normalized_target.is_empty() {
            project_path.to_path_buf()
        } else {
            join_workspace_path(project_path, &normalized_target)
        };
        std::fs::canonicalize(&dest_dir_path).ok()
    } else {
        None
    };

    let mut candidates: Vec<UploadTopLevelCandidate> = Vec::new();
    for source_path in paths {
        let Some(name) = source_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty() && name != "." && name != "..")
        else {
            continue;
        };
        // Follow symlinks for top-level dropped items so a dragged alias/symlink
        // uploads its target file or directory cleanly.
        let source_meta = std::fs::metadata(source_path)
            .with_context(|| format!("could not read {}", source_path.display()))?;
        if !source_meta.is_dir() && !source_meta.is_file() {
            anyhow::bail!("unsupported file type: {}", source_path.display());
        }
        if is_local
            && let Some(dest_dir_canon) = &dest_dir_canon
            && let Ok(source_canon) = std::fs::canonicalize(source_path)
        {
            if source_canon == dest_dir_canon.join(&name) {
                continue;
            }
            if source_meta.is_dir()
                && dest_dir_canon.starts_with(&source_canon)
                && *dest_dir_canon != source_canon
            {
                anyhow::bail!("{}", tr!("files.upload_into_self_failed"));
            }
        }
        let ui_rel = join_workspace_relative_path(&normalized_target, &name, sep);
        let rpc_rel = PathBuf::from(&ui_rel);
        let candidate = UploadTopLevelCandidate {
            source_path: source_path.clone(),
            name: name.clone(),
            is_dir: source_meta.is_dir(),
            ui_rel,
            rpc_rel,
        };
        if let Some(existing_index) = candidates.iter().position(|existing| {
            if sep == '\\' {
                existing.name.eq_ignore_ascii_case(&name)
            } else {
                existing.name == name
            }
        }) {
            candidates[existing_index] = candidate;
        } else {
            candidates.push(candidate);
        }
    }
    Ok(candidates)
}

fn collect_directory_upload_ops(
    local_dir: &Path,
    rel_dir: &str,
    sep: char,
    overwrite: bool,
    ops: &mut Vec<PlannedUploadOp>,
    total_bytes: &mut u64,
) -> anyhow::Result<()> {
    let mut entries = std::fs::read_dir(local_dir)
        .with_context(|| format!("could not read directory {}", local_dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("could not read directory {}", local_dir.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let file_type = entry
            .file_type()
            .with_context(|| format!("could not inspect {}", entry.path().display()))?;
        if file_type.is_symlink() {
            // Skip symlinks inside directories so cyclic links cannot recurse
            // and outside files are never pulled into the workspace.
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        let child_rel = join_workspace_relative_path(rel_dir, &name, sep);
        let child_path = entry.path();
        if file_type.is_dir() {
            ops.push(PlannedUploadOp::EnsureDir {
                rpc_rel: PathBuf::from(&child_rel),
                overwrite: false,
            });
            collect_directory_upload_ops(
                &child_path,
                &child_rel,
                sep,
                overwrite,
                ops,
                total_bytes,
            )?;
        } else if file_type.is_file() {
            let meta = entry
                .metadata()
                .with_context(|| format!("could not inspect {}", child_path.display()))?;
            let size = meta.len();
            *total_bytes = total_bytes
                .checked_add(size)
                .context("upload total size overflowed")?;
            ops.push(PlannedUploadOp::WriteFile {
                local_path: child_path,
                rpc_rel: PathBuf::from(&child_rel),
                size,
                overwrite,
                replace_directory: false,
            });
        }
    }
    Ok(())
}

fn build_upload_plan(
    candidates: &[UploadTopLevelCandidate],
    sep: char,
    overwrite_top_level: bool,
) -> anyhow::Result<UploadPlan> {
    let mut ops = Vec::new();
    let mut total_bytes: u64 = 0;
    for candidate in candidates {
        if candidate.is_dir {
            ops.push(PlannedUploadOp::EnsureDir {
                rpc_rel: candidate.rpc_rel.clone(),
                overwrite: overwrite_top_level,
            });
            collect_directory_upload_ops(
                &candidate.source_path,
                &candidate.ui_rel,
                sep,
                overwrite_top_level,
                &mut ops,
                &mut total_bytes,
            )?;
        } else {
            let meta = std::fs::metadata(&candidate.source_path)
                .with_context(|| format!("could not read {}", candidate.source_path.display()))?;
            let size = meta.len();
            total_bytes = total_bytes
                .checked_add(size)
                .context("upload total size overflowed")?;
            ops.push(PlannedUploadOp::WriteFile {
                local_path: candidate.source_path.clone(),
                rpc_rel: candidate.rpc_rel.clone(),
                size,
                overwrite: overwrite_top_level,
                replace_directory: overwrite_top_level,
            });
        }
    }
    let single_uploaded_dir_rel = match candidates {
        [single] if single.is_dir => Some(single.ui_rel.clone()),
        _ => None,
    };
    Ok(UploadPlan {
        ops,
        total_bytes,
        display_name: upload_display_label(candidates),
        item_count: candidates.len(),
        single_uploaded_dir_rel,
    })
}

fn check_workspace_paths_exist(
    workspace: &waku_client::WorkspaceClient,
    project_path: PathBuf,
    relative_paths: Vec<PathBuf>,
) -> anyhow::Result<Vec<PathBuf>> {
    if relative_paths.is_empty() {
        return Ok(Vec::new());
    }
    match workspace.request(waku_client::WorkspaceOperation::CheckPathsExist {
        root: project_path,
        relative_paths,
    })? {
        waku_client::WorkspaceResult::ExistingPaths { relative_paths } => Ok(relative_paths),
        _ => anyhow::bail!("the daemon returned an invalid path check response"),
    }
}

fn prepare_and_check_upload_paths(
    workspace: &waku_client::WorkspaceClient,
    paths: &[PathBuf],
    project_path: &Path,
    target_dir: &str,
    is_local: bool,
) -> anyhow::Result<Option<(Vec<UploadTopLevelCandidate>, Vec<PathBuf>)>> {
    let candidates = prepare_upload_candidates(paths, project_path, target_dir, is_local)?;
    if candidates.is_empty() {
        return Ok(None);
    }
    let top_level_candidates = candidates
        .iter()
        .map(|candidate| candidate.rpc_rel.clone())
        .collect::<Vec<_>>();
    let existing =
        check_workspace_paths_exist(workspace, project_path.to_path_buf(), top_level_candidates)?;
    Ok(Some((candidates, existing)))
}

/// A unique temporary sibling of `rpc_rel`, keeping the tree's own separator.
fn upload_temp_relative_path(rpc_rel: &Path) -> PathBuf {
    let rel = rpc_rel.to_string_lossy();
    let name = format!(
        "{}{}{}",
        waku_protocol::workspace::UPLOAD_TEMP_PREFIX,
        Uuid::new_v4(),
        waku_protocol::workspace::UPLOAD_TEMP_SUFFIX
    );
    match rel.rfind(['/', '\\']) {
        Some(index) => PathBuf::from(format!("{}{name}", &rel[..=index])),
        None => PathBuf::from(name),
    }
}

fn commit_uploaded_file(
    workspace: &waku_client::WorkspaceClient,
    project_path: PathBuf,
    temp_rel: PathBuf,
    rpc_rel: PathBuf,
    overwrite: bool,
    replace_directory: bool,
) -> anyhow::Result<()> {
    match workspace.request(waku_client::WorkspaceOperation::CommitFileUpload {
        root: project_path,
        temp_relative_path: temp_rel,
        relative_path: rpc_rel,
        overwrite,
        replace_directory,
    })? {
        waku_client::WorkspaceResult::Ack => Ok(()),
        _ => anyhow::bail!("the daemon returned an invalid upload response"),
    }
}

fn upload_file_chunk(
    workspace: &waku_client::WorkspaceClient,
    project_path: PathBuf,
    local_path: &Path,
    temp_rel: PathBuf,
    expected_size: u64,
    file_offset: u64,
) -> anyhow::Result<u64> {
    let mut file = std::fs::File::open(local_path)
        .with_context(|| format!("could not open {}", local_path.display()))?;
    let actual_len = file
        .metadata()
        .with_context(|| format!("could not inspect {}", local_path.display()))?
        .len();
    if actual_len != expected_size {
        anyhow::bail!(
            "the file {} changed size from {expected_size} to {actual_len} bytes while uploading",
            local_path.display()
        );
    }
    let remaining = expected_size.saturating_sub(file_offset);
    let want = remaining.min(UPLOAD_CHUNK_BYTES as u64) as usize;
    let mut buffer = vec![0u8; want];
    if want > 0 {
        use std::io::{Read as _, Seek as _, SeekFrom};
        file.seek(SeekFrom::Start(file_offset))?;
        file.read_exact(&mut buffer).with_context(|| {
            format!("the file {} changed while uploading", local_path.display())
        })?;
    }
    let bytes = base64::engine::general_purpose::STANDARD.encode(&buffer);
    match workspace.request(waku_client::WorkspaceOperation::WriteFileChunk {
        root: project_path,
        relative_path: temp_rel,
        offset: file_offset,
        bytes,
        overwrite: false,
    })? {
        waku_client::WorkspaceResult::Ack => Ok(want as u64),
        _ => anyhow::bail!("the daemon returned an invalid upload response"),
    }
}

#[allow(clippy::items_after_test_module)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_image_routing_preserves_svg_source_and_binary_checks_for_other_files() {
        assert_eq!(
            binary_image_format("docs/diagrams/NRH01-SDD-001-hardware-interaction.png"),
            Some(gpui::ImageFormat::Png)
        );
        assert_eq!(
            binary_image_format("photos/TEST.JPEG"),
            Some(gpui::ImageFormat::Jpeg)
        );
        assert_eq!(binary_image_format("diagram.SVG"), None);
        assert_eq!(binary_image_format("firmware.bin"), None);
        assert_eq!(binary_image_format("image.png.md"), None);
    }

    #[test]
    fn svg_preview_uses_current_source_and_decodes() {
        let source = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4"><rect width="8" height="4"/></svg>"#;
        let image = svg_preview(source);
        assert_eq!(image.bytes(), source.as_bytes());
        image
            .to_image_data(gpui::SvgRenderer::new(Arc::new(())))
            .unwrap();
    }

    #[test]
    fn transcript_file_links_route_by_the_active_workspace() {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
        let project_file = workspace.join("src/app/right_panel.rs");
        let project_file_with_line = format!("{}:1596", project_file.display());
        let project_file_with_column = format!("{}:1596:8", project_file.display());
        let relative_project_file = Path::new("src")
            .join("app")
            .join("right_panel.rs")
            .to_string_lossy()
            .into_owned();

        assert_eq!(
            transcript_link_route(&project_file_with_line, Some(workspace)),
            TranscriptLinkRoute::ProjectFile(relative_project_file.clone())
        );
        assert_eq!(
            transcript_link_route(&project_file_with_column, Some(workspace)),
            TranscriptLinkRoute::ProjectFile(relative_project_file)
        );

        let encoded_file_url =
            url::Url::from_file_path(workspace.join("My File.rs")).expect("absolute file path");
        assert_eq!(
            transcript_link_route(&format!("{encoded_file_url}#L12C4"), Some(workspace)),
            TranscriptLinkRoute::ProjectFile("My File.rs".into())
        );

        let outside_file = workspace.join("../kero/src/app.rs");
        let outside_file_with_line = format!("{}:20", outside_file.display());
        assert_eq!(
            transcript_link_route(&outside_file_with_line, Some(workspace)),
            TranscriptLinkRoute::Finder(normalized_path(&outside_file))
        );
        assert_eq!(
            transcript_link_route("https://example.com/file.rs:12", Some(workspace)),
            TranscriptLinkRoute::External
        );
    }

    #[test]
    fn relative_file_references_open_in_the_project_even_before_files_exists() {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
        let scheme = Path::new("docs")
            .join("可编程刺激发送器方案.md")
            .to_string_lossy()
            .into_owned();
        let source = Path::new("src")
            .join("app.rs")
            .to_string_lossy()
            .into_owned();

        assert_eq!(
            transcript_link_route("docs/可编程刺激发送器方案.md", Some(workspace)),
            TranscriptLinkRoute::ProjectFile(scheme.clone())
        );
        assert_eq!(
            transcript_link_route("`docs/可编程刺激发送器方案.md`", Some(workspace)),
            TranscriptLinkRoute::ProjectFile(scheme)
        );
        assert_eq!(
            transcript_link_route("src/app.rs:12:8", Some(workspace)),
            TranscriptLinkRoute::ProjectFile(source.clone())
        );
        assert_eq!(
            transcript_link_route("src/app.rs#L12C4", Some(workspace)),
            TranscriptLinkRoute::ProjectFile(source)
        );
        assert_eq!(
            transcript_link_route("0x47", Some(workspace)),
            TranscriptLinkRoute::External
        );
        assert_eq!(
            transcript_link_route("docs/可编程刺激发送器方案.md", None),
            TranscriptLinkRoute::NoWorkspace
        );

        let outside = normalized_path(&workspace.join("../kero/src/app.rs"));
        assert_eq!(
            transcript_link_route("../kero/src/app.rs", Some(workspace)),
            TranscriptLinkRoute::Finder(outside)
        );

        let ancestors = ancestor_directories(workspace, "docs/可编程刺激发送器方案.md");
        assert_eq!(ancestors, vec![workspace.join("docs")]);
        assert!(ancestor_directories(workspace, "README.md").is_empty());
    }

    #[test]
    fn home_references_expand_to_the_user_home_not_the_workspace() {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
        let home = dirs::home_dir().expect("a home directory");
        let dotfile = normalized_path(&home.join(".zshrc"));

        for reference in ["~/.zshrc", "~/.zshrc:12", "`~/.zshrc`"] {
            assert_eq!(
                transcript_link_route(reference, Some(workspace)),
                TranscriptLinkRoute::Finder(dotfile.clone())
            );
        }
    }

    #[test]
    fn document_relative_links_route_to_the_document_directory() {
        let target = "previews/01_system_architecture.png";

        let win_root = Path::new(r"C:\Users\me\SWM34S_LanData");
        let win_base = crate::md::image_path::ImageBase::document(
            &win_root.to_string_lossy(),
            r"Docs\Architecture\架构与模块分析.md",
        );
        let resolved = crate::md::image_path::resolve_relative_link(&win_base, target).unwrap();
        assert_eq!(
            transcript_link_route_for_host(&resolved, Some(win_root), false),
            TranscriptLinkRoute::ProjectFile(
                r"Docs\Architecture\previews\01_system_architecture.png".into()
            )
        );

        let posix_root = Path::new("/home/me/SWM34S_LanData");
        let posix_base = crate::md::image_path::ImageBase::document(
            &posix_root.to_string_lossy(),
            "Docs/Architecture/架构与模块分析.md",
        );
        let resolved = crate::md::image_path::resolve_relative_link(&posix_base, target).unwrap();
        assert_eq!(
            transcript_link_route_for_host(&resolved, Some(posix_root), true),
            TranscriptLinkRoute::ProjectFile(
                "Docs/Architecture/previews/01_system_architecture.png".into()
            )
        );
    }

    #[test]
    fn remote_posix_workspaces_route_with_forward_slashes_on_every_desktop() {
        let workspace = Path::new("/home/me/proj");

        assert_eq!(
            transcript_link_route("docs/guide.md", Some(workspace)),
            TranscriptLinkRoute::ProjectFile("docs/guide.md".into())
        );
        assert_eq!(
            transcript_link_route("/home/me/proj/docs/guide.md:12", Some(workspace)),
            TranscriptLinkRoute::ProjectFile("docs/guide.md".into())
        );
        assert_eq!(
            transcript_link_route("/home/me/proj/docs/My%20Guide.md", Some(workspace)),
            TranscriptLinkRoute::ProjectFile("docs/My Guide.md".into())
        );
        assert_eq!(
            transcript_link_route("file:///home/me/proj/docs/guide.md#L3", Some(workspace)),
            TranscriptLinkRoute::ProjectFile("docs/guide.md".into())
        );
        assert_eq!(
            transcript_link_route("../other/notes.md", Some(workspace)),
            TranscriptLinkRoute::Finder(PathBuf::from("/home/me/other/notes.md"))
        );
        assert_eq!(
            transcript_link_route("/home/me/proj", Some(workspace)),
            TranscriptLinkRoute::Finder(PathBuf::from("/home/me/proj"))
        );
        assert_eq!(
            transcript_link_route("https://example.com/guide.md", Some(workspace)),
            TranscriptLinkRoute::External
        );
        // `~/x` names the daemon user's home; it must never be joined onto
        // the workspace as a relative path.
        #[cfg(windows)]
        assert_eq!(
            transcript_link_route("~/.zshrc", Some(workspace)),
            TranscriptLinkRoute::Finder(PathBuf::from("~/.zshrc"))
        );
        #[cfg(not(windows))]
        assert_eq!(
            transcript_link_route("~/.zshrc", Some(workspace)),
            TranscriptLinkRoute::Finder(dirs::home_dir().unwrap().join(".zshrc"))
        );

        // Remote POSIX workspaces must never fall back to local desktop $HOME.
        assert_eq!(
            transcript_link_route_for_host("~/.zshrc", Some(Path::new("/home/remote/proj")), true),
            TranscriptLinkRoute::Finder(PathBuf::from("~/.zshrc"))
        );

        // Expanded rows are keyed by the daemon's own absolute paths.
        assert_eq!(
            ancestor_directories(Path::new("/home/me/proj/"), "docs/api/guide.md"),
            vec![
                PathBuf::from("/home/me/proj/docs"),
                PathBuf::from("/home/me/proj/docs/api"),
            ]
        );
        assert!(ancestor_directories(workspace, "README.md").is_empty());
    }

    #[test]
    fn remote_windows_workspaces_route_with_backslashes_on_every_desktop() {
        let workspace = Path::new(r"C:\Users\me\proj");

        assert_eq!(
            transcript_link_route("docs/guide.md", Some(workspace)),
            TranscriptLinkRoute::ProjectFile(r"docs\guide.md".into())
        );
        assert_eq!(
            transcript_link_route(r"docs\guide.md", Some(workspace)),
            TranscriptLinkRoute::ProjectFile(r"docs\guide.md".into())
        );
        assert_eq!(
            transcript_link_route(r"C:\Users\me\proj\docs\guide.md:12", Some(workspace)),
            TranscriptLinkRoute::ProjectFile(r"docs\guide.md".into())
        );
        assert_eq!(
            transcript_link_route("c:/users/me/proj/docs/My%20Guide.md", Some(workspace)),
            TranscriptLinkRoute::ProjectFile(r"docs\My Guide.md".into())
        );
        assert_eq!(
            transcript_link_route("file:///C:/Users/me/proj/docs/guide.md#L3", Some(workspace)),
            TranscriptLinkRoute::ProjectFile(r"docs\guide.md".into())
        );
        assert_eq!(
            transcript_link_route(r"..\other\notes.md", Some(workspace)),
            TranscriptLinkRoute::Finder(PathBuf::from(r"C:\Users\me\other\notes.md"))
        );

        let unc = Path::new(r"\\srv\share\proj");
        assert_eq!(
            transcript_link_route(r"docs\guide.md", Some(unc)),
            TranscriptLinkRoute::ProjectFile(r"docs\guide.md".into())
        );
        assert_eq!(
            transcript_link_route(r"..\outside.txt", Some(unc)),
            TranscriptLinkRoute::Finder(PathBuf::from(r"\\srv\share\outside.txt"))
        );

        assert_eq!(
            ancestor_directories(Path::new(r"C:\Users\me\proj\"), r"docs\api\guide.md"),
            vec![
                PathBuf::from(r"C:\Users\me\proj\docs"),
                PathBuf::from(r"C:\Users\me\proj\docs\api"),
            ]
        );
        assert_eq!(
            join_workspace_path(Path::new(r"C:\Users\me\proj\"), "src/main.rs"),
            PathBuf::from(r"C:\Users\me\proj\src\main.rs")
        );
        assert_eq!(
            file_icon_for_path(r"src\main.rs"),
            file_icon_for_path("src/main.rs")
        );
    }

    /// Selection resolves rows by key, so a repeated key makes a drag jump
    /// between the duplicates. Numbered rows keep their number-derived keys
    /// (stable across Review's gap expansion); rows a provider never
    /// positioned fall back to the row index.
    #[test]
    fn diff_row_selection_keys_are_unique_even_without_line_numbers() {
        let positionless = crate::review_diff::parse_collected(
            ReviewDiffSource::Uncommitted,
            "0\t3\ta.md\n",
            "@@\n+one\n+two\n \n+three\n",
            true,
        );
        let keys = positionless
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| {
                matches!(
                    line.kind,
                    crate::review_diff::LineKind::Context
                        | crate::review_diff::LineKind::Addition
                        | crate::review_diff::LineKind::Deletion
                )
            })
            .map(|(index, line)| diff_row_selection_key("activity", line, index))
            .collect::<Vec<_>>();
        let unique = keys.iter().collect::<HashSet<_>>();
        assert_eq!(unique.len(), keys.len(), "{keys:?}");

        let numbered = crate::review_diff::Line {
            file_index: 0,
            old_line: Some(4),
            new_line: Some(6),
            kind: crate::review_diff::LineKind::Context,
            content: "kept".into(),
            tokens: Vec::new(),
        };
        assert_eq!(
            diff_row_selection_key("review-diff", &numbered, 9),
            "review-diff-line-0-context-4-6",
        );
    }

    #[gpui::test]
    fn copy_transcript_selection_leaves_clipboard_untouched_when_empty(
        cx: &mut gpui::TestAppContext,
    ) {
        let review = TranscriptSelection::default();
        let preview = TranscriptSelection::default();
        cx.update(|cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()));
            assert!(!copy_transcript_selection(&[&review, &preview], cx));
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("sentinel")
            );

            preview.selection.borrow_mut().begin_with_span(
                crate::md::selection::TextKey::new("preview", 0),
                std::rc::Rc::from("let answer = 42;"),
                4..10,
            );
            assert!(copy_transcript_selection(&[&review, &preview], cx));
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("answer")
            );
        });
    }

    struct ReviewSelectionHarness {
        selection: TranscriptSelection,
        menu: ContextMenuHandle,
        lines: Vec<crate::review_diff::Line>,
        focus: FocusHandle,
    }

    impl ReviewSelectionHarness {
        fn on_copy_selection(
            &mut self,
            _: &crate::CopySelection,
            _: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) {
            copy_transcript_selection(&[&self.selection], cx);
        }
    }

    impl gpui::Render for ReviewSelectionHarness {
        fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
            let selection = self.selection.clone();
            let input_selection = self.selection.clone();
            let menu_selection = self.selection.clone();
            let theme = Theme::dark();
            let style = DiffRowStyle::review(13.0);
            context_menu(
                div()
                    .key_context("Waku")
                    .track_focus(&self.focus)
                    .on_action(cx.listener(Self::on_copy_selection))
                    .size_full()
                    .font_family(md::render::MONO_FAMILY)
                    .text_size(px(13.0))
                    .line_height(px(20.0))
                    .child(md::render::frame_reset(self.selection.clone()))
                    .children(
                        self.lines
                            .iter()
                            .enumerate()
                            .map(|(index, line)| {
                                render_diff_code_row(
                                    line,
                                    index,
                                    "test-review-diff",
                                    &selection,
                                    Some(&self.focus),
                                    style,
                                    &theme,
                                )
                            })
                            .collect::<Vec<_>>(),
                    )
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |_, _, window, _| {
                                md::render::install_selection_input(window, &input_selection)
                            },
                        )
                        .absolute()
                        .w(px(0.0))
                        .h(px(0.0)),
                    ),
                "test-review-diff-context",
                &self.menu,
                move |_| review_diff_selection_menu_items(&menu_selection),
            )
        }
    }

    #[gpui::test]
    fn review_diff_selection_copies_via_shortcut_and_context_menu(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.bind_keys([gpui::KeyBinding::new(
                "secondary-c",
                crate::CopySelection,
                Some("Waku"),
            )])
        });
        let diff = crate::review_diff::parse_collected(
            ReviewDiffSource::Uncommitted,
            "0\t2\ta.rs\n",
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,1 +1,2 @@\n fn alpha() {}\n+fn beta() {}\n",
            true,
        );
        let code_lines = diff
            .lines
            .into_iter()
            .filter(|line| {
                matches!(
                    line.kind,
                    crate::review_diff::LineKind::Context | crate::review_diff::LineKind::Addition
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(code_lines.len(), 2);
        let expected = format!("{}\n{}", code_lines[0].content, code_lines[1].content);
        let menu = cx.update(ContextMenuHandle::new);
        let (view, cx) = cx.add_window_view(|_, cx| ReviewSelectionHarness {
            selection: TranscriptSelection::default(),
            menu: menu.clone(),
            lines: code_lines,
            focus: cx.focus_handle(),
        });
        cx.run_until_parked();

        let (start, end) = view.read_with(cx, |view, _| {
            let registry = view.selection.registry.borrow();
            assert_eq!(registry.entries().len(), 2, "two code rows painted");
            let entry_point = |index: usize, offset: usize, dx: Pixels| {
                let entry = &registry.entries()[index];
                let md::render::TextGeometry::Text(layout) = &entry.geometry else {
                    panic!("expected laid-out text")
                };
                let glyph = layout.position_for_index(offset).unwrap();
                point(glyph.x + dx, layout.bounds().top() + px(10.0))
            };
            let start = entry_point(0, 0, px(1.0));
            let end = entry_point(1, registry.entries()[1].text.len(), px(0.0));
            for (index, position, expected_offset) in
                [(0, start, 0), (1, end, registry.entries()[1].text.len())]
            {
                let md::render::TextGeometry::Text(layout) = &registry.entries()[index].geometry
                else {
                    unreachable!()
                };
                assert!(layout.bounds().contains(&position));
                let hit = layout.index_for_position(position);
                assert!(
                    matches!(hit, Ok(offset) | Err(offset) if offset == expected_offset),
                    "expected offset {expected_offset}, got {hit:?}"
                );
            }
            (start, end)
        });

        // Right-click before selecting offers no menu.
        cx.simulate_mouse_down(start, MouseButton::Right, gpui::Modifiers::none());
        assert!(!menu.is_open());
        cx.simulate_mouse_up(start, MouseButton::Right, gpui::Modifiers::none());

        cx.simulate_mouse_down(start, MouseButton::Left, gpui::Modifiers::none());
        cx.update(|window, cx| {
            assert_eq!(
                window.focused(cx),
                Some(view.read(cx).focus.clone()),
                "clicking a diff code row focuses the diff pane"
            );
        });
        view.read_with(cx, |view, _| {
            assert!(
                view.selection.selection.borrow().anchor().is_some(),
                "mouse down anchors a selection in a diff row"
            );
        });
        cx.simulate_mouse_move(end, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_up(end, MouseButton::Left, gpui::Modifiers::none());
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.selection.selection.borrow().selected_text().as_deref(),
                Some(expected.as_str())
            );
        });

        // Keyboard: Ctrl+C (Cmd+C on macOS) copies the active selection.
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-c"
        });
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(expected.as_str())
            );
        });

        // Mouse: right-click keeps the selection and Copy Selection puts it on
        // the clipboard through the menu's keyboard action.
        cx.update(|_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("before-menu".to_owned()))
        });
        cx.simulate_mouse_down(start, MouseButton::Right, gpui::Modifiers::none());
        assert!(menu.is_open());
        cx.update(|window, cx| window.focus(menu.focus_handle(), cx));
        cx.simulate_keystrokes("down enter");
        assert!(!menu.is_open());
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(expected.as_str())
            );
        });
    }

    fn review_file(path: &str) -> crate::review_diff::File {
        crate::review_diff::File {
            path: path.into(),
            additions: 1,
            deletions: 0,
            status: crate::review_diff::FileStatus::Modified,
            diff_line: None,
        }
    }

    fn review_files() -> Vec<crate::review_diff::File> {
        [
            "README.md",
            "src/app/runtime.rs",
            "src/app/view.rs",
            "src/lib.rs",
            "tests/review.rs",
        ]
        .into_iter()
        .map(review_file)
        .collect()
    }

    #[test]
    fn review_gap_expansion_icons_match_pierre_visual_directions() {
        use crate::review_diff::{ExpansionDirection, GapPosition};

        assert_eq!(
            review_diff_gap_directions(GapPosition::Leading, true),
            &[ExpansionDirection::End]
        );
        assert_eq!(
            review_diff_gap_directions(GapPosition::Trailing, true),
            &[ExpansionDirection::Start]
        );
        assert_eq!(
            review_diff_gap_directions(GapPosition::Between, false),
            &[ExpansionDirection::Both]
        );
        assert_eq!(
            review_diff_gap_directions(GapPosition::Between, true),
            &[ExpansionDirection::Start, ExpansionDirection::End]
        );

        assert_eq!(
            review_diff_gap_icon_path(ExpansionDirection::Start),
            "icons/chevron-down.svg"
        );
        assert_eq!(
            review_diff_gap_icon_path(ExpansionDirection::End),
            "icons/chevron-up.svg"
        );
        assert_eq!(
            review_diff_gap_icon_path(ExpansionDirection::Both),
            "icons/chevrons-up-down.svg"
        );
    }

    #[test]
    fn review_tree_builds_shared_directories_once() {
        let files = review_files();
        let expanded = review_diff_directory_paths(&files);
        assert_eq!(
            review_diff_tree_rows(&files, &expanded, "", ReviewDiffViewMode::Tree),
            vec![
                ReviewDiffTreeRow::Directory {
                    path: "src".into(),
                    name: "src".into(),
                    depth: 0,
                    expanded: true,
                },
                ReviewDiffTreeRow::Directory {
                    path: "src/app".into(),
                    name: "app".into(),
                    depth: 1,
                    expanded: true,
                },
                ReviewDiffTreeRow::File {
                    file_index: 1,
                    depth: 2,
                },
                ReviewDiffTreeRow::File {
                    file_index: 2,
                    depth: 2,
                },
                ReviewDiffTreeRow::File {
                    file_index: 3,
                    depth: 1,
                },
                ReviewDiffTreeRow::Directory {
                    path: "tests".into(),
                    name: "tests".into(),
                    depth: 0,
                    expanded: true,
                },
                ReviewDiffTreeRow::File {
                    file_index: 4,
                    depth: 1,
                },
                ReviewDiffTreeRow::File {
                    file_index: 0,
                    depth: 0,
                },
            ]
        );
    }

    #[test]
    fn review_tree_collapse_hides_only_descendants() {
        let files = review_files();
        let expanded = HashSet::from(["src".to_owned()]);
        let rows = review_diff_tree_rows(&files, &expanded, "", ReviewDiffViewMode::Tree);

        assert!(rows.contains(&ReviewDiffTreeRow::Directory {
            path: "src/app".into(),
            name: "app".into(),
            depth: 1,
            expanded: false,
        }));
        assert!(rows.contains(&ReviewDiffTreeRow::File {
            file_index: 3,
            depth: 1,
        }));
        assert!(!rows.iter().any(|row| {
            matches!(
                row,
                ReviewDiffTreeRow::File { file_index, .. } if *file_index == 1 || *file_index == 2
            )
        }));
    }

    #[test]
    fn review_tree_filter_reveals_matching_path_and_ancestors() {
        let rows = review_diff_tree_rows(
            &review_files(),
            &HashSet::new(),
            "RUNTIME",
            ReviewDiffViewMode::Tree,
        );
        assert_eq!(
            rows,
            vec![
                ReviewDiffTreeRow::Directory {
                    path: "src/app".into(),
                    name: "src/app".into(),
                    depth: 0,
                    expanded: true,
                },
                ReviewDiffTreeRow::File {
                    file_index: 1,
                    depth: 1,
                },
            ]
        );
    }

    #[test]
    fn review_tree_compacts_single_child_directory_chains() {
        let files = [
            "crates/waku-core/src/lib.rs",
            "crates/waku-core/src/ui/tree.rs",
        ]
        .into_iter()
        .map(review_file)
        .collect::<Vec<_>>();
        let expanded = review_diff_directory_paths(&files);
        assert_eq!(
            review_diff_tree_rows(&files, &expanded, "", ReviewDiffViewMode::Tree),
            vec![
                ReviewDiffTreeRow::Directory {
                    path: "crates/waku-core/src".into(),
                    name: "crates/waku-core/src".into(),
                    depth: 0,
                    expanded: true,
                },
                ReviewDiffTreeRow::Directory {
                    path: "crates/waku-core/src/ui".into(),
                    name: "ui".into(),
                    depth: 1,
                    expanded: true,
                },
                ReviewDiffTreeRow::File {
                    file_index: 1,
                    depth: 2,
                },
                ReviewDiffTreeRow::File {
                    file_index: 0,
                    depth: 1,
                },
            ]
        );
    }

    #[test]
    fn review_tree_list_mode_flattens_and_sorts_by_file_name() {
        let files = review_files();
        let expanded = review_diff_directory_paths(&files);
        assert_eq!(
            review_diff_tree_rows(&files, &expanded, "", ReviewDiffViewMode::List),
            vec![
                ReviewDiffTreeRow::File {
                    file_index: 3, // src/lib.rs ("lib.rs")
                    depth: 0,
                },
                ReviewDiffTreeRow::File {
                    file_index: 0, // README.md ("README.md")
                    depth: 0,
                },
                ReviewDiffTreeRow::File {
                    file_index: 4, // tests/review.rs ("review.rs")
                    depth: 0,
                },
                ReviewDiffTreeRow::File {
                    file_index: 1, // src/app/runtime.rs ("runtime.rs")
                    depth: 0,
                },
                ReviewDiffTreeRow::File {
                    file_index: 2, // src/app/view.rs ("view.rs")
                    depth: 0,
                },
            ]
        );
    }

    #[test]
    fn review_render_path_only_reads_the_in_memory_snapshot() {
        let source = include_str!("right_panel.rs");
        let start = source
            .find("\n    fn render_right_panel_diff(")
            .expect("review render fn");
        let body = &source[start + 1..];
        let end = body
            .find("\n    pub(super) fn render_right_panel_empty_message(")
            .expect("review render end");
        let body = &body[..end];

        for forbidden in [
            "Command::new",
            "std::fs::",
            "review_diff::collect",
            "capture_worktree_commit",
        ] {
            assert!(
                !body.contains(forbidden),
                "Review rendering must not call `{forbidden}`; prepare it in refresh_right_panel_diff"
            );
        }
    }

    /// A wrapped diff line must grow its row rather than be clipped by it.
    /// Both the panel's own rows and the shared code row have to hold this,
    /// and the shared one is also what the transcript's diff paints with.
    #[test]
    fn diff_text_rows_soft_wrap() {
        let source = include_str!("right_panel.rs");
        let panel = source
            .split_once("\n    fn render_right_panel_diff_line(")
            .expect("review diff line renderer")
            .1
            .split_once("\n    #[allow(clippy::too_many_arguments)]")
            .expect("review diff line renderer end")
            .0;
        let shared = source
            .split_once("\npub(super) fn render_diff_code_row(")
            .expect("shared diff code row")
            .1
            .split_once("\nfn review_diff_flat_text(")
            .expect("shared diff code row end")
            .0;

        for body in [panel, shared] {
            assert!(!body.contains(".whitespace_nowrap()"));
        }
        assert!(panel.matches(".whitespace_normal()").count() >= 2);
        assert!(shared.contains(".whitespace_normal()"));
        assert!(shared.contains(".min_h(px(style.row_height))"));
        assert!(!shared.contains(".h(px(style.row_height))"));
    }

    /// The render path must never reach the filesystem. This reads the source
    /// rather than the behaviour, because the cost of a regression here is a
    /// syscall per directory entry on every frame — invisible until a project
    /// is large or its volume is slow.
    #[test]
    fn the_working_tree_render_path_does_no_filesystem_work() {
        let source = include_str!("right_panel.rs");
        // Anchored on the definition's indentation so this test does not match
        // its own string literals.
        let start = source
            .find("\n    fn render_right_panel_working_tree(")
            .expect("render fn");
        let body = &source[start + 1..];
        let end = body.find("\n    fn ").unwrap_or(body.len());
        let body = &body[..end];

        for forbidden in [
            "visible_working_tree_entries",
            "read_dir",
            "std::fs::",
            "metadata(",
        ] {
            assert!(
                !body.contains(forbidden),
                "render_right_panel_working_tree must not call `{forbidden}`; \
                 walk the tree in refresh_right_panel_working_tree instead"
            );
        }
    }

    /// Same guard for the file editor, which `render_right_panel_file` reaches
    /// on every frame that draws a file tab. Opening a large file used to read
    /// it inline, so the frame that revealed the tab paid for the whole file.
    #[test]
    fn the_file_editor_render_path_does_no_filesystem_work() {
        let source = include_str!("right_panel.rs");
        let start = source
            .find("\n    fn ensure_right_panel_file_editor(")
            .expect("ensure fn");
        let body = &source[start + 1..];
        let end = body
            .find("\n    /// Reads a file into its editor")
            .unwrap_or(body.len());
        let body = &body[..end];

        for forbidden in ["read_right_panel_file(", "std::fs::", "metadata("] {
            assert!(
                !body.contains(forbidden),
                "ensure_right_panel_file_editor must not call `{forbidden}`; \
                 read the file in read_right_panel_file_into_editor instead"
            );
        }
    }

    #[test]
    fn working_tree_only_descends_into_expanded_directories() {
        let root = std::env::temp_dir().join(format!("waku-working-tree-{}", Uuid::new_v4()));
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("README.md"), "# Waku\n").unwrap();

        let collapsed = visible_working_tree_entries(&root, &HashSet::new());
        assert_eq!(
            collapsed
                .iter()
                .map(|entry| entry.relative_path.clone())
                .collect::<Vec<_>>(),
            vec!["src".to_owned(), "README.md".to_owned()]
        );

        let expanded = HashSet::from([root.join("src")]);
        let visible = visible_working_tree_entries(&root, &expanded);
        let nested = Path::new("src")
            .join("nested")
            .to_string_lossy()
            .into_owned();
        let main_rs = Path::new("src")
            .join("main.rs")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            visible
                .iter()
                .map(|entry| (entry.relative_path.clone(), entry.depth))
                .collect::<Vec<_>>(),
            vec![
                ("src".to_owned(), 0),
                (nested, 1),
                (main_rs, 1),
                ("README.md".to_owned(), 0)
            ]
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_highlighter_language_follows_file_name_and_extension() {
        assert_eq!(file_highlighter_language("src/app.rs"), "rust");
        assert_eq!(file_highlighter_language("ui/panel.tsx"), "tsx");
        assert_eq!(file_highlighter_language("Sources/App.swift"), "swift");
        assert_eq!(file_highlighter_language("Makefile"), "make");
        assert_eq!(file_highlighter_language("src/native.hpp"), "cpp");
        assert_eq!(file_highlighter_language("LICENSE"), "text");
        assert_eq!(file_highlighter_language("src\\app\\mod.rs"), "rust");
        assert_eq!(
            file_highlighter_language("deploy\\v1.0\\Dockerfile"),
            "dockerfile"
        );
        assert_eq!(file_highlighter_language("crates\\sub\\Cargo.lock"), "toml");
        assert_eq!(
            RightPanelSurface::File("src\\app\\mod.rs".into()).label(),
            "mod.rs"
        );
        assert_eq!(
            right_panel_tab_label(&RightPanelSurface::Files, Some("src\\app\\mod.rs")),
            "mod.rs"
        );

        for (path, expected_language) in [
            ("bun.lock", "json"),
            ("package-lock.json", "json"),
            ("deno.lock", "json"),
            ("composer.lock", "json"),
            ("Pipfile.lock", "json"),
            ("Package.resolved", "json"),
            ("Cargo.lock", "toml"),
            ("uv.lock", "toml"),
            ("poetry.lock", "toml"),
            ("pnpm-lock.yaml", "yaml"),
            ("yarn.lock", "yaml"),
            ("Podfile.lock", "yaml"),
            ("Gemfile.lock", "yaml"),
            ("mix.lock", "elixir"),
        ] {
            assert_eq!(file_highlighter_language(path), expected_language, "{path}");
        }
    }

    /// The editor colours code with the in-house lexer, so what matters is that
    /// the names `file_highlighter_language` produces are ones the lexer knows.
    /// The few it does not are listed here deliberately: they render as plain
    /// monospace rather than silently looking broken.
    #[test]
    fn mapped_languages_resolve_in_the_in_house_lexer() {
        use crate::md::highlight::{Lang, lang_for_tag};

        for (language, expected) in [
            ("rust", Some(Lang::Rust)),
            ("tsx", Some(Lang::Script)),
            ("swift", Some(Lang::Swift)),
            ("json", Some(Lang::Json)),
            ("toml", Some(Lang::Toml)),
            ("yaml", Some(Lang::Yaml)),
            ("make", Some(Lang::Shell)),
            ("cpp", Some(Lang::C)),
            ("markdown", Some(Lang::Markdown)),
            // Not yet lexed; these fall back to unhighlighted monospace.
            ("elixir", None),
            ("text", None),
        ] {
            assert_eq!(lang_for_tag(language), expected, "{language}");
        }
    }

    #[test]
    fn the_editor_lexer_colours_code_it_recognises() {
        use crate::md::highlight::{Carry, Lang, TokenClass, tokenize_line};

        let line = r#"export function Card({ title }: { title: string }) {"#;
        let spans = tokenize_line(Lang::Script, line, Carry::None)
            .0
            .into_iter()
            .map(|token| (&line[token.range], token.class))
            .collect::<Vec<_>>();

        assert!(spans.contains(&("export", TokenClass::Keyword)));
        assert!(spans.contains(&("function", TokenClass::Keyword)));
        assert!(spans.contains(&("Card", TokenClass::Function)));
    }

    #[test]
    fn working_tree_file_icons_follow_names_and_extensions() {
        assert_eq!(file_icon_for_name("main.rs"), "icons/file-types/rust.svg");
        assert_eq!(
            file_icon_for_name("Panel.tsx"),
            "icons/file-types/react.svg"
        );
        assert_eq!(
            file_icon_for_name("README.md"),
            "icons/file-types/readme.svg"
        );
        assert_eq!(
            file_icon_for_name("Dockerfile.dev"),
            "icons/file-types/docker.svg"
        );
        assert_eq!(file_icon_for_name("bun.lock"), "icons/file-types/bun.svg");
        assert_eq!(
            file_icon_for_name("pnpm-lock.yaml"),
            "icons/file-types/pnpm.svg"
        );
        assert_eq!(
            file_icon_for_name("vite.config.ts"),
            "icons/file-types/vite.svg"
        );
        assert_eq!(
            file_icon_for_name("unknown.data"),
            "icons/file-types/file.svg"
        );
    }

    #[test]
    fn files_tab_uses_the_selected_file_name_and_icon() {
        let files = RightPanelSurface::Files;
        assert_eq!(right_panel_tab_label(&files, None), "Files");
        assert_eq!(
            right_panel_tab_label(&files, Some("packages/desktop/bun.lock")),
            "bun.lock"
        );
        assert_eq!(
            right_panel_tab_icon(&files, Some("packages/desktop/bun.lock")),
            "icons/file-types/bun.svg"
        );

        let file = RightPanelSurface::File("src/main.rs".into());
        assert_eq!(right_panel_tab_label(&file, None), "main.rs");
        assert_eq!(
            right_panel_tab_icon(&file, None),
            "icons/file-types/rust.svg"
        );
    }

    #[test]
    fn right_panel_tab_titles_stay_on_one_line() {
        let source = include_str!("right_panel.rs");
        let header = source
            .split_once("\n    fn render_right_panel_header(")
            .expect("right panel header renderer")
            .1
            .split_once("\n    fn render_right_panel_chooser(")
            .expect("right panel header renderer end")
            .0;

        assert!(header.contains(".truncate()"));
        assert!(!header.contains(".line_clamp(1)"));
    }

    #[test]
    fn only_reuses_single_instance_surface_tabs() {
        let browser = RightPanelSurface::new_browser();
        let terminal = RightPanelSurface::new_terminal();
        let surfaces = vec![
            browser,
            terminal,
            RightPanelSurface::Files,
            RightPanelSurface::Diff,
            RightPanelSurface::GitGraph,
        ];

        assert_eq!(
            reusable_surface_index(&surfaces, &RightPanelSurface::new_browser()),
            None
        );
        assert_eq!(
            reusable_surface_index(&surfaces, &RightPanelSurface::new_terminal()),
            None
        );
        assert_eq!(
            reusable_surface_index(&surfaces, &RightPanelSurface::Files),
            Some(2)
        );
        assert_eq!(
            reusable_surface_index(&surfaces, &RightPanelSurface::Diff),
            Some(3)
        );
        assert_eq!(
            reusable_surface_index(&surfaces, &RightPanelSurface::GitGraph),
            Some(4)
        );
    }

    #[test]
    fn header_terminal_button_reuses_a_terminal_tab() {
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let surfaces = vec![
            RightPanelSurface::Files,
            RightPanelSurface::Terminal(first),
            RightPanelSurface::GitGraph,
            RightPanelSurface::Terminal(second),
        ];

        assert_eq!(
            right_panel_terminal_toggle(true, &surfaces, Some(1)),
            RightPanelTerminalToggle::Hide
        );
        // Hidden while a terminal is active: show that same tab, not a new one.
        assert_eq!(
            right_panel_terminal_toggle(false, &surfaces, Some(3)),
            RightPanelTerminalToggle::Show(3)
        );
        // Another surface is showing: jump to the first terminal tab.
        assert_eq!(
            right_panel_terminal_toggle(true, &surfaces, Some(0)),
            RightPanelTerminalToggle::Show(1)
        );
        assert_eq!(
            right_panel_terminal_toggle(false, &[RightPanelSurface::Files], Some(0)),
            RightPanelTerminalToggle::OpenNew
        );
    }

    #[test]
    fn right_panel_state_isolated_by_workspace() {
        let scope = PanelScope {
            host: HostKey::Local,
            workspace: PathBuf::from("/repos/waku"),
        };
        let other_scope = PanelScope {
            host: HostKey::Local,
            workspace: PathBuf::from("/repos/other"),
        };
        let terminal_id = Uuid::new_v4();
        let mut states = HashMap::new();
        let mut terminal_state = RightPanelWorkspaceState::empty(true);
        terminal_state.surfaces = vec![RightPanelSurface::Terminal(terminal_id)];
        terminal_state.active_surface = Some(0);
        terminal_state.file_tree_width = 248.0;
        states.insert(scope.clone(), terminal_state);

        // A workspace with no stored panel state opens closed.
        let other_state = RightPanelWorkspaceState::take_or_closed(&mut states, &other_scope);
        assert!(!other_state.visible);
        assert!(other_state.surfaces.is_empty());
        assert_eq!(other_state.active_surface, None);
        assert_eq!(other_state.file_tree_width, DEFAULT_FILE_TREE_WIDTH);

        // Sessions of the same workspace all find the same state, which is
        // the point: creating or switching sessions keeps the panels.
        let restored = RightPanelWorkspaceState::take_or_closed(&mut states, &scope);
        assert!(restored.visible);
        assert_eq!(
            restored.surfaces,
            vec![RightPanelSurface::Terminal(terminal_id)]
        );
        assert_eq!(restored.active_surface, Some(0));
        assert_eq!(restored.file_tree_width, 248.0);
    }

    #[test]
    fn encoding_labels_cover_supported_encodings() {
        use waku_client::workspace::TextFileEncoding;
        assert_eq!(encoding_label(TextFileEncoding::Utf8), "UTF-8");
        assert_eq!(encoding_label(TextFileEncoding::Utf8Bom), "UTF-8 BOM");
        assert_eq!(encoding_label(TextFileEncoding::Utf16Le), "UTF-16 LE");
        assert_eq!(encoding_label(TextFileEncoding::Gb18030), "GB18030");
        assert_eq!(encoding_label(TextFileEncoding::ShiftJis), "Shift_JIS");
    }

    #[test]
    fn large_file_slice_handles_utf8_boundaries_tail_lines_and_binary() {
        // Head trims an incomplete trailing multi-byte UTF-8 character (`中` = E4 B8 AD).
        let head = b"hello \xe4\xb8";
        assert_eq!(
            decode_large_file_slice(head, LargeFileSlice::Head, 0).unwrap(),
            "hello "
        );

        // Tail skips leading UTF-8 continuation bytes and the partial first line when offset > 0.
        let tail = b"\xb8\xadpartial\nline2\nline3";
        assert_eq!(
            decode_large_file_slice(tail, LargeFileSlice::Tail, 1024).unwrap(),
            "line2\nline3"
        );
        // When offset == 0 (whole file fits in slice), keep the first line intact.
        assert_eq!(
            decode_large_file_slice(b"line1\nline2", LargeFileSlice::Tail, 0).unwrap(),
            "line1\nline2"
        );

        // Binary slice with NUL byte is rejected cleanly.
        assert!(decode_large_file_slice(b"abc\0def", LargeFileSlice::Head, 0).is_err());

        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(256 * 1024), "256 KB");
        assert_eq!(format_byte_size(12 * 1024 * 1024), "12.0 MB");
    }

    #[test]
    fn valid_svg_xml_rejects_partial_edits() {
        assert!(is_valid_svg_xml(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10"/></svg>"#
        ));
        assert!(!is_valid_svg_xml(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="10""#
        ));
        assert!(!is_valid_svg_xml("<div>not svg</div>"));
    }

    #[test]
    fn tab_scroll_fades_only_show_toward_hidden_content() {
        assert_eq!(
            tab_scroll_fade_visibility(px(0.0), px(120.0)),
            (false, true)
        );
        assert_eq!(
            tab_scroll_fade_visibility(px(-40.0), px(120.0)),
            (true, true)
        );
        assert_eq!(
            tab_scroll_fade_visibility(px(-120.0), px(120.0)),
            (true, false)
        );
        assert_eq!(tab_scroll_fade_visibility(px(0.0), px(0.0)), (false, false));
    }

    #[test]
    fn selected_tab_offset_clears_fade_overlays() {
        assert_eq!(
            fade_safe_tab_offset(
                px(-100.0),
                px(300.0),
                px(90.0),
                px(190.0),
                px(0.0),
                px(300.0),
            ),
            px(-66.0)
        );
        assert_eq!(
            fade_safe_tab_offset(
                px(-100.0),
                px(324.0),
                px(300.0),
                px(400.0),
                px(0.0),
                px(300.0),
            ),
            px(-124.0)
        );
        assert_eq!(
            fade_safe_tab_offset(px(0.0), px(0.0), px(0.0), px(100.0), px(0.0), px(300.0),),
            px(0.0)
        );
    }

    #[test]
    fn files_drop_target_resolves_directories_and_parent_folders() {
        assert_eq!(
            files_drop_target_for_entry("src/ui", true),
            FilesDropTarget::Directory("src/ui".into())
        );
        assert_eq!(
            files_drop_target_for_entry("src\\ui", true),
            FilesDropTarget::Directory("src\\ui".into())
        );
        assert_eq!(
            files_drop_target_for_entry("src/ui/menu.rs", false),
            FilesDropTarget::Directory("src/ui".into())
        );
        assert_eq!(
            files_drop_target_for_entry("src\\ui\\menu.rs", false),
            FilesDropTarget::Directory("src\\ui".into())
        );
        assert_eq!(
            files_drop_target_for_entry("Cargo.toml", false),
            FilesDropTarget::Root
        );
    }

    #[test]
    fn join_workspace_relative_path_follows_target_workspace_separator() {
        let posix_sep = workspace_separator(Path::new("/home/dev/repo"));
        assert_eq!(posix_sep, '/');
        assert_eq!(
            join_workspace_relative_path("", "Cargo.toml", posix_sep),
            "Cargo.toml"
        );
        assert_eq!(
            join_workspace_relative_path("src\\ui", "menu.rs", posix_sep),
            "src/ui/menu.rs"
        );
        assert_eq!(
            join_workspace_relative_path("src/ui/", "nested\\file.txt", posix_sep),
            "src/ui/nested/file.txt"
        );

        let win_sep = workspace_separator(Path::new(r"C:\repo"));
        assert_eq!(win_sep, '\\');
        assert_eq!(
            join_workspace_relative_path("", "Cargo.toml", win_sep),
            "Cargo.toml"
        );
        assert_eq!(
            join_workspace_relative_path("src/ui", "menu.rs", win_sep),
            r"src\ui\menu.rs"
        );
        assert_eq!(
            join_workspace_relative_path(r"src\ui\", "nested/file.txt", win_sep),
            r"src\ui\nested\file.txt"
        );
    }

    #[test]
    fn upload_planner_handles_self_copy_into_self_and_nested_directories() {
        let root = std::env::temp_dir().join(format!("waku-upload-plan-{}", Uuid::new_v4()));
        let workspace = root.join("workspace");
        let external = root.join("external");
        let outside = root.join("outside");
        std::fs::create_dir_all(workspace.join("dir_a/sub")).unwrap();
        std::fs::write(workspace.join("existing.txt"), "keep").unwrap();
        std::fs::create_dir_all(external.join("bundle/empty_sub")).unwrap();
        std::fs::create_dir_all(external.join("bundle/nested")).unwrap();
        std::fs::write(external.join("bundle/nested/hello.txt"), "hello").unwrap();
        std::fs::write(external.join("bundle/root.bin"), "1234567").unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();

        let symlink_path = external.join("bundle/linked_sub");
        #[cfg(unix)]
        let symlink_created = std::os::unix::fs::symlink(&outside, &symlink_path).is_ok();
        #[cfg(windows)]
        let symlink_created = std::os::windows::fs::symlink_dir(&outside, &symlink_path).is_ok();

        // Identical source == target is skipped as a no-op.
        let self_copy =
            prepare_upload_candidates(&[workspace.join("existing.txt")], &workspace, "", true)
                .unwrap();
        assert!(self_copy.is_empty());

        // Copying a directory into its own subdirectory fails with the localized error.
        let err =
            prepare_upload_candidates(&[workspace.join("dir_a")], &workspace, "dir_a/sub", true)
                .unwrap_err();
        assert!(
            err.to_string()
                .contains(&*tr!("files.upload_into_self_failed"))
        );

        // Nested files and empty directories are collected with accurate byte total,
        // and any symlinked subdirectory inside the folder is skipped.
        let candidates =
            prepare_upload_candidates(&[external.join("bundle")], &workspace, "dir_a", true)
                .unwrap();
        assert_eq!(candidates.len(), 1);
        assert!(candidates[0].is_dir);

        let sep = workspace_separator(&workspace);
        let plan = build_upload_plan(&candidates, sep, false).unwrap();
        assert_eq!(plan.total_bytes, 12);
        assert_eq!(
            plan.single_uploaded_dir_rel.as_deref(),
            Some(if sep == '\\' {
                r"dir_a\bundle"
            } else {
                "dir_a/bundle"
            })
        );

        let expected_rel =
            |sub: &str| PathBuf::from(join_workspace_relative_path("dir_a", sub, sep));
        assert!(plan.ops.contains(&PlannedUploadOp::EnsureDir {
            rpc_rel: expected_rel("bundle"),
            overwrite: false,
        }));
        assert!(plan.ops.contains(&PlannedUploadOp::EnsureDir {
            rpc_rel: expected_rel("bundle/empty_sub"),
            overwrite: false,
        }));
        assert!(plan.ops.contains(&PlannedUploadOp::EnsureDir {
            rpc_rel: expected_rel("bundle/nested"),
            overwrite: false,
        }));
        assert!(plan.ops.contains(&PlannedUploadOp::WriteFile {
            local_path: external.join("bundle/nested/hello.txt"),
            rpc_rel: expected_rel("bundle/nested/hello.txt"),
            size: 5,
            overwrite: false,
            replace_directory: false,
        }));
        assert!(plan.ops.contains(&PlannedUploadOp::WriteFile {
            local_path: external.join("bundle/root.bin"),
            rpc_rel: expected_rel("bundle/root.bin"),
            size: 7,
            overwrite: false,
            replace_directory: false,
        }));
        if symlink_created {
            assert!(!plan.ops.iter().any(|op| match op {
                PlannedUploadOp::EnsureDir { rpc_rel, .. }
                | PlannedUploadOp::WriteFile { rpc_rel, .. } => {
                    rpc_rel.to_string_lossy().contains("linked_sub")
                        || rpc_rel.to_string_lossy().contains("secret.txt")
                }
            }));
        }

        // Check deduplication, overwrite flags, and ancestor expansion as well.
        std::fs::write(external.join("dup_a.txt"), "first").unwrap();
        std::fs::create_dir_all(external.join("other")).unwrap();
        std::fs::write(external.join("other/dup_a.txt"), "second").unwrap();
        let deduped = prepare_upload_candidates(
            &[external.join("dup_a.txt"), external.join("other/dup_a.txt")],
            &workspace,
            "dir_a",
            true,
        )
        .unwrap();
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].source_path, external.join("other/dup_a.txt"));

        let overwrite_plan = build_upload_plan(&candidates, sep, true).unwrap();
        assert!(overwrite_plan.ops.iter().all(|op| match op {
            PlannedUploadOp::EnsureDir { rpc_rel, overwrite } => {
                *overwrite == (*rpc_rel == expected_rel("bundle"))
            }
            PlannedUploadOp::WriteFile {
                overwrite,
                replace_directory,
                ..
            } => *overwrite && !*replace_directory,
        }));
        let top_level_file_overwrite = build_upload_plan(&deduped, sep, true).unwrap();
        assert!(matches!(
            top_level_file_overwrite.ops.as_slice(),
            [PlannedUploadOp::WriteFile {
                overwrite: true,
                replace_directory: true,
                ..
            }]
        ));

        let mut posix_expanded = HashSet::new();
        expand_workspace_directory_and_ancestors(
            Path::new("/home/dev/repo"),
            "src\\ui\\icons",
            &mut posix_expanded,
        );
        assert!(posix_expanded.contains(&PathBuf::from("/home/dev/repo/src")));
        assert!(posix_expanded.contains(&PathBuf::from("/home/dev/repo/src/ui")));
        assert!(posix_expanded.contains(&PathBuf::from("/home/dev/repo/src/ui/icons")));

        let mut win_expanded = HashSet::new();
        expand_workspace_directory_and_ancestors(
            Path::new(r"C:\repo"),
            "src/ui",
            &mut win_expanded,
        );
        assert!(win_expanded.contains(&PathBuf::from(r"C:\repo\src")));
        assert!(win_expanded.contains(&PathBuf::from(r"C:\repo\src\ui")));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn upload_temp_paths_stay_beside_their_destination() {
        let posix = upload_temp_relative_path(Path::new("a/b/c.txt"));
        let posix_str = posix.to_string_lossy();
        assert!(posix_str.starts_with("a/b/.narel-upload-"));
        assert!(posix_str.ends_with(".partial"));

        let windows = upload_temp_relative_path(Path::new(r"a\b.txt"));
        let windows_str = windows.to_string_lossy();
        assert!(windows_str.starts_with(r"a\.narel-upload-"));
        assert!(windows_str.ends_with(".partial"));

        let top = upload_temp_relative_path(Path::new("top.txt"));
        let top_str = top.to_string_lossy();
        assert!(top_str.starts_with(".narel-upload-"));
        assert!(top_str.ends_with(".partial"));
        assert!(!top_str.contains(['/', '\\']));
    }

    #[test]
    fn rename_retargets_expanded_directories() {
        let posix_root = Path::new("/home/dev/repo");
        let mut posix_expanded = HashSet::from([
            PathBuf::from("/home/dev/repo/src"),
            PathBuf::from("/home/dev/repo/src/ui"),
            PathBuf::from("/home/dev/repo/srcx"),
            PathBuf::from("/home/dev/repo/other"),
        ]);
        retarget_expanded_paths(&mut posix_expanded, posix_root, "src", "lib");
        assert_eq!(
            posix_expanded,
            HashSet::from([
                PathBuf::from("/home/dev/repo/lib"),
                PathBuf::from("/home/dev/repo/lib/ui"),
                PathBuf::from("/home/dev/repo/srcx"),
                PathBuf::from("/home/dev/repo/other"),
            ])
        );

        let win_root = Path::new(r"C:\repo");
        let mut win_expanded = HashSet::from([
            join_workspace_path(win_root, "src"),
            join_workspace_path(win_root, r"src\ui"),
            join_workspace_path(win_root, r"src\ui\icons"),
        ]);
        retarget_expanded_paths(&mut win_expanded, win_root, r"src\ui", r"src\view");
        assert_eq!(
            win_expanded,
            HashSet::from([
                join_workspace_path(win_root, "src"),
                join_workspace_path(win_root, r"src\view"),
                join_workspace_path(win_root, r"src\view\icons"),
            ])
        );
    }
}

impl Waku {
    pub(super) fn open_transcript_link(&mut self, target: &str, cx: &mut Context<Self>) -> bool {
        let location =
            crate::md::parser::parse_file_location(target.trim().trim_matches(['"', '\'', '`'])).1;
        let is_remote = self.selected_daemon().is_remote();
        match transcript_link_route_for_host(target, self.selected_workspace_path(), is_remote) {
            TranscriptLinkRoute::ProjectFile(relative_path) => {
                // Reveal the independent tree and expand every parent, then
                // open the file in the neighboring work panel.
                if let Some(workspace) = self.selected_workspace_path().map(Path::to_path_buf) {
                    for directory in ancestor_directories(&workspace, &relative_path) {
                        self.right_panel_expanded_paths.insert(directory);
                    }
                }
                self.open_right_panel_surface(RightPanelSurface::Files, cx);
                self.open_right_panel_file_at(relative_path, location, cx);
            }
            TranscriptLinkRoute::Finder(path) => {
                if self.selected_daemon().is_remote() {
                    self.show_toast(tr!("errors.remote_host_path"));
                    cx.notify();
                } else {
                    crate::platform::reveal_in_file_manager(&path, cx);
                }
            }
            TranscriptLinkRoute::NoWorkspace => {
                self.show_toast(tr!("files.no_project_open"));
                cx.notify();
            }
            TranscriptLinkRoute::External => return false,
        }
        true
    }

    /// Open a path a tool reported, from an activity in the transcript.
    ///
    /// Providers name a changed file however they like — absolute, or relative
    /// to the session's workspace — so resolve it before routing. Inside the
    /// workspace it opens in the file viewer; anywhere else it goes to the file
    /// manager, the same split a file link in the transcript takes.
    pub(super) fn open_activity_file(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(workspace) = self.selected_workspace_path().and_then(posix_workspace) {
            let path = path.trim();
            let resolved = if path.starts_with('/') {
                path.to_owned()
            } else {
                format!("{}/{path}", workspace.trim_end_matches('/'))
            };
            self.open_transcript_link(&resolved, cx);
            return;
        }
        if let Some(workspace) = self.selected_workspace_path().and_then(windows_workspace) {
            let path = path.trim();
            let resolved = if normalized_windows_path(path).is_some()
                || path
                    .get(..5)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
            {
                path.to_owned()
            } else {
                format!("{}\\{path}", workspace.trim_end_matches(['\\', '/']))
            };
            self.open_transcript_link(&resolved, cx);
            return;
        }
        let path = Path::new(path.trim());
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else if let Some(workspace) = self.selected_workspace_path() {
            workspace.join(path)
        } else {
            return;
        };
        self.open_transcript_link(&resolved.to_string_lossy(), cx);
    }

    /// Route a file path clicked in a terminal: files inside the workspace
    /// open in the Files panel; directories or external paths open in the
    /// system file manager. A daemon terminal has already resolved the path
    /// against its own host, so never apply local filesystem semantics to it.
    pub(super) fn open_terminal_file(
        &mut self,
        path: &Path,
        location: Option<(usize, Option<usize>)>,
        local_terminal: bool,
        cx: &mut Context<Self>,
    ) {
        let suffix = match location {
            Some((line, Some(column))) => format!(":{line}:{column}"),
            Some((line, None)) => format!(":{line}"),
            None => String::new(),
        };
        if !local_terminal {
            self.open_transcript_link(&format!("{}{suffix}", path.to_string_lossy()), cx);
        } else if !path.is_dir() && self.selected_workspace_path().is_some() {
            self.open_activity_file(&format!("{}{suffix}", path.to_string_lossy()), cx);
        } else {
            crate::platform::reveal_in_file_manager(path, cx);
        }
    }

    /// Park the selected workspace's panel state under its scope. Terminal
    /// and browser entities move into the map, so their processes keep
    /// running off screen while another workspace is shown.
    pub(super) fn store_selected_right_panel_state(&mut self) {
        let Some(scope) = self.selected_panel_scope() else {
            return;
        };
        let state = self.take_active_right_panel_state();
        self.right_panel_workspace_states.insert(scope, state);
    }

    pub(super) fn clear_right_panel_state(&mut self, cx: &mut Context<Self>) {
        self.replace_active_right_panel_state(RightPanelWorkspaceState::empty(false));
        self.sync_right_panel_diff_tree_rows(cx);
        self.reset_file_search_for_project(cx);
        self.state.right_panel_visible = false;
    }

    fn take_active_right_panel_state(&mut self) -> RightPanelWorkspaceState {
        RightPanelWorkspaceState {
            visible: self.right_panel_visible,
            surfaces: std::mem::take(&mut self.right_panel_surfaces),
            pinned_files: std::mem::take(&mut self.right_panel_pinned_files),
            active_surface: self.right_panel_active_surface.take(),
            tabs_scroll_handle: std::mem::replace(
                &mut self.right_panel_tabs_scroll_handle,
                ScrollHandle::new(),
            ),
            pending_tab_reveal: self.right_panel_pending_tab_reveal.take(),
            expanded_paths: std::mem::take(&mut self.right_panel_expanded_paths),
            files_selected_path: self.right_panel_files_selected_path.take(),
            file_tree_width: self.right_panel_file_tree_width,
            file_editors: std::mem::take(&mut self.right_panel_file_editors),
            office_previews: std::mem::take(&mut self.office_previews),
            diff_source: self.right_panel_diff_source,
            diff_snapshot: self.right_panel_diff_snapshot.take(),
            diff_selected_file: self.right_panel_diff_selected_file.take(),
            diff_expanded_paths: std::mem::take(&mut self.right_panel_diff_expanded_paths),
            diff_view_mode: self.right_panel_diff_view_mode,
        }
    }

    pub(super) fn replace_active_right_panel_state(&mut self, state: RightPanelWorkspaceState) {
        // The pinned tree must never show paths from the workspace we left
        // while the new workspace's background read is in flight.
        self.right_panel_working_tree.clear();
        self.right_panel_tree_refresh.reset();
        self.workspace_watch.reset();
        self.right_panel_visible = state.visible;
        self.right_panel_pinned_files = state.pinned_files;
        self.right_panel_surfaces = state.surfaces;
        self.right_panel_active_surface = state.active_surface;
        self.right_panel_tabs_scroll_handle = state.tabs_scroll_handle;
        self.right_panel_pending_tab_reveal = state.pending_tab_reveal;
        self.right_panel_expanded_paths = state.expanded_paths;
        self.right_panel_files_selected_path = state.files_selected_path;
        self.right_panel_file_tree_width = state.file_tree_width;
        self.right_panel_file_editors = state.file_editors;
        self.office_previews = state.office_previews;
        // A rename or delete/upload confirm belongs to the tree it was opened
        // on; switching sessions abandons it rather than retargeting the wrong
        // row or workspace.
        self.right_panel_file_rename = None;
        self.right_panel_delete_confirm = None;
        self.right_panel_upload_confirm = None;
        self.right_panel_files_drop_target = None;
        self.right_panel_diff_refresh.reset();
        self.right_panel_diff_selection.clear();
        self.right_panel_diff_source = state.diff_source;
        self.right_panel_diff_snapshot = state.diff_snapshot;
        self.right_panel_diff_error = None;
        self.right_panel_diff_selected_file = state.diff_selected_file;
        self.right_panel_diff_expanded_paths = state.diff_expanded_paths;
        self.right_panel_diff_view_mode = state.diff_view_mode;
        self.right_panel_diff_tree_cursor = None;
        self.right_panel_diff_tree_rows.borrow_mut().clear();
        self.right_panel_diff_tree_list_state.reset(0);
        let line_count = self
            .right_panel_diff_snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.lines.len());
        self.right_panel_diff_list_state.reset(line_count);
    }

    fn reveal_right_panel_tab(&mut self, index: usize) {
        self.right_panel_pending_tab_reveal = Some(index);
        self.right_panel_tabs_scroll_handle.scroll_to_item(index);
    }

    pub(super) fn active_right_panel_surface(&self) -> Option<&RightPanelSurface> {
        self.right_panel_active_surface
            .and_then(|index| self.right_panel_surfaces.get(index))
    }

    pub(super) fn request_active_terminal_focus(&mut self) {
        self.right_panel_pending_terminal_focus = self
            .active_right_panel_surface()
            .and_then(RightPanelSurface::terminal_id);
    }

    pub(super) fn request_active_browser_focus(&mut self) {
        self.right_panel_pending_browser_focus = self
            .active_right_panel_surface()
            .and_then(RightPanelSurface::browser_id);
    }

    /// The file the active editor surface is showing, whether via a File tab
    /// or the Files browser's selection — regardless of whether the panel is
    /// currently visible, which is a per-caller decision: save works on a
    /// hidden panel, find does not.
    pub(super) fn visible_right_panel_file_path(&self) -> Option<String> {
        match self.active_right_panel_surface() {
            Some(RightPanelSurface::Files) => self.right_panel_files_selected_path.clone(),
            Some(RightPanelSurface::File(path)) => Some(path.clone()),
            _ => None,
        }
    }

    fn right_panel_file_is_dirty(&self, relative_path: &str) -> bool {
        self.right_panel_file_editors
            .get(relative_path)
            .is_some_and(|editor| editor.dirty)
    }

    fn right_panel_surface_is_dirty(&self, surface: &RightPanelSurface) -> bool {
        match surface {
            RightPanelSurface::Files => self
                .right_panel_files_selected_path
                .as_deref()
                .is_some_and(|path| self.right_panel_file_is_dirty(path)),
            RightPanelSurface::File(path) => self.right_panel_file_is_dirty(path),
            _ => false,
        }
    }

    fn ensure_initial_right_panel_file_editor_width(&mut self) {
        if self.right_panel_file_editors.is_empty() {
            self.right_panel_width = widened_panel_width_for_file_editor(self.right_panel_width);
        }
    }

    pub(super) fn open_right_panel_surface(
        &mut self,
        surface: RightPanelSurface,
        cx: &mut Context<Self>,
    ) {
        self.set_bottom_panel_maximized(false, cx);
        if surface == RightPanelSurface::Files {
            self.set_files_panel_visible(true, cx);
            return;
        }
        if let RightPanelSurface::File(path) = &surface {
            self.right_panel_files_selected_path = Some(path.clone());
        }
        let reusable_index = reusable_surface_index(&self.right_panel_surfaces, &surface);
        if matches!(&surface, RightPanelSurface::File(_)) {
            self.ensure_initial_right_panel_file_editor_width();
        }
        if surface == RightPanelSurface::Diff {
            if reusable_index.is_none() {
                self.right_panel_width = widened_panel_width_for_review(self.right_panel_width);
            }
            self.refresh_right_panel_diff(cx);
        }
        if surface == RightPanelSurface::GitGraph {
            if reusable_index.is_none() {
                self.right_panel_width = widened_panel_width_for_review(self.right_panel_width);
            }
            if let Some(scope) = self.selected_panel_scope() {
                self.git_graph_snapshots.invalidate(&scope);
            }
        }
        if matches!(
            surface,
            RightPanelSurface::Files | RightPanelSurface::File(_)
        ) {
            self.refresh_right_panel_working_tree(cx);
        }
        if let Some(terminal_id) = surface.terminal_id() {
            self.ensure_right_panel_terminal(terminal_id, cx);
        }
        // Browser views are created on the surface's first render, which has
        // the `Window` their webview must attach to.
        let index = match reusable_index {
            Some(index) => index,
            None => {
                self.right_panel_surfaces.push(surface);
                self.right_panel_surfaces.len() - 1
            }
        };
        self.right_panel_active_surface = Some(index);
        self.reveal_right_panel_tab(index);
        self.request_active_terminal_focus();
        self.request_active_browser_focus();
        self.set_right_panel_visible(true, cx);
        cx.notify();
    }

    /// Zed-style panel-button semantics: bring the surface up, or put the
    /// panel away when it is already the one showing.
    pub(super) fn toggle_right_panel_surface(
        &mut self,
        surface: RightPanelSurface,
        cx: &mut Context<Self>,
    ) {
        if self.is_bottom_panel_maximized() {
            self.set_bottom_panel_maximized(false, cx);
            if surface == RightPanelSurface::Files {
                self.set_files_panel_visible(true, cx);
            } else {
                self.open_right_panel_surface(surface, cx);
            }
            return;
        }
        if surface == RightPanelSurface::Files {
            self.set_files_panel_visible(!self.files_panel_visible, cx);
            return;
        }
        let showing =
            self.right_panel_visible && self.active_right_panel_surface() == Some(&surface);
        if showing {
            self.set_right_panel_visible(false, cx);
        } else {
            self.open_right_panel_surface(surface, cx);
        }
    }

    pub(super) fn open_right_panel_file(&mut self, relative_path: String, cx: &mut Context<Self>) {
        self.open_right_panel_file_at(relative_path, None, cx);
    }

    pub(super) fn open_right_panel_file_at(
        &mut self,
        relative_path: String,
        location: Option<(usize, Option<usize>)>,
        cx: &mut Context<Self>,
    ) {
        self.right_panel_files_selected_path = Some(relative_path.clone());
        self.ensure_initial_right_panel_file_editor_width();
        if let Some(location) = location {
            if self.state.markdown_preview
                && file_highlighter_language(&relative_path) == "markdown"
            {
                self.state.markdown_preview = false;
                self.refresh_file_search_for_preview_toggle(cx);
            }
            if let Some(editor) = self.right_panel_file_editors.get_mut(&relative_path) {
                editor.pending_goto = Some(location);
                editor.show_svg_source = markdown_images::image_format_for_name(&relative_path)
                    == Some(gpui::ImageFormat::Svg);
                if !editor.reading {
                    let state = editor.state.clone();
                    let range = state.read(cx).line_column_range(location.0, location.1);
                    state.update(cx, |state, cx| state.select_range(range.clone(), cx));
                    self.reveal_file_search_match(&state, range.start, cx);
                }
            } else {
                self.right_panel_pending_goto = Some((relative_path.clone(), location));
            }
        }
        let Some(active) = self.right_panel_active_surface else {
            self.open_right_panel_surface(RightPanelSurface::File(relative_path), cx);
            return;
        };
        match self.right_panel_surfaces.get(active).cloned() {
            Some(RightPanelSurface::File(current_path)) => {
                if current_path == relative_path {
                    self.set_right_panel_visible(true, cx);
                    return;
                }
                if self.right_panel_file_is_dirty(&current_path)
                    || self.right_panel_pinned_files.contains(&current_path)
                {
                    self.open_right_panel_surface(RightPanelSurface::File(relative_path), cx);
                    return;
                }

                let requested = RightPanelSurface::File(relative_path);
                if let Some(existing) =
                    reusable_surface_index(&self.right_panel_surfaces, &requested)
                {
                    self.right_panel_surfaces.remove(active);
                    let existing = if existing > active {
                        existing - 1
                    } else {
                        existing
                    };
                    self.right_panel_active_surface = Some(existing);
                    self.reveal_right_panel_tab(existing);
                } else {
                    self.right_panel_surfaces[active] = requested;
                    self.reveal_right_panel_tab(active);
                }
                self.prune_unused_right_panel_file_editors(cx);
                self.set_right_panel_visible(true, cx);
                cx.notify();
            }
            _ => self.open_right_panel_surface(RightPanelSurface::File(relative_path), cx),
        }
    }

    /// Drops file editors and cached Office previews (and any embedded WebView2
    /// previews or large image/spreadsheet buffers they hold) once no open tab
    /// in the active workspace refers to their path.
    pub(super) fn prune_unused_right_panel_file_editors(&mut self, cx: &mut Context<Self>) {
        let mut retained = HashSet::new();
        for surface in &self.right_panel_surfaces {
            match surface {
                RightPanelSurface::File(path) => {
                    retained.insert(path.as_str());
                }
                RightPanelSurface::Files => {
                    if let Some(path) = self.right_panel_files_selected_path.as_deref() {
                        retained.insert(path);
                    }
                }
                _ => {}
            }
        }
        let retained: HashSet<String> = retained.into_iter().map(str::to_owned).collect();
        self.right_panel_pinned_files
            .retain(|path| retained.contains(path));
        self.right_panel_file_editors
            .retain(|path, _| retained.contains(path));
        let stale_office: Vec<String> = self
            .office_previews
            .keys()
            .filter(|path| !retained.contains(*path))
            .cloned()
            .collect();
        for path in stale_office {
            self.remove_office_preview(&path, cx);
        }
    }

    fn close_right_panel_surface(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.right_panel_surfaces.len() {
            return;
        }
        if let Some(terminal_id) = self.right_panel_surfaces[index].terminal_id()
            && let Some(group) = self.right_panel_terminal_groups.remove(&terminal_id)
        {
            for pane in group.panes() {
                if pane.read(cx).exited() {
                    pane.read(cx).close_daemon_session();
                }
            }
        }
        if let Some(browser_id) = self.right_panel_surfaces[index].browser_id() {
            self.right_panel_browsers.remove(&browser_id);
        }
        if let RightPanelSurface::File(path) = self.right_panel_surfaces.remove(index) {
            self.right_panel_pinned_files.remove(&path);
        }
        self.prune_unused_right_panel_file_editors(cx);
        self.right_panel_active_surface = if self.right_panel_surfaces.is_empty() {
            None
        } else {
            Some(match self.right_panel_active_surface {
                Some(active) if active > index => active - 1,
                Some(active) if active == index => index.saturating_sub(1),
                Some(active) => active.min(self.right_panel_surfaces.len() - 1),
                None => 0,
            })
        };
        if let Some(active) = self.right_panel_active_surface {
            self.reveal_right_panel_tab(active);
            self.request_active_terminal_focus();
            self.request_active_browser_focus();
        } else {
            self.right_panel_pending_tab_reveal = None;
            self.right_panel_pending_terminal_focus = None;
            self.right_panel_pending_browser_focus = None;
            self.set_right_panel_visible(false, cx);
        }
        cx.notify();
    }

    /// ⌘W converges layer by layer: the right panel's tab first, then the
    /// bottom panel's terminal, and only then the window itself.
    pub(super) fn close_window_or_right_panel_tab_action(
        &mut self,
        _: &CloseWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(active) = self.right_panel_active_surface {
            self.close_right_panel_surface(active, cx);
            if self.right_panel_surfaces.is_empty() {
                self.focus_primary_workspace(window, cx);
            }
        } else if (self.bottom_panel_visible || self.is_terminal_primary_active())
            && let Some(active) = self.bottom_panel_active_group
        {
            self.close_bottom_panel_group(active, cx);
            if self.bottom_panel_terminal_groups.is_empty() {
                self.focus_primary_workspace(window, cx);
            }
        } else {
            self.close_or_hide_window(window);
        }
    }

    pub(super) fn close_or_hide_window(&self, window: &mut Window) {
        crate::platform::hide_window(window);
    }

    /// The header's one-click surface shortcuts. They skip the open-panel
    /// then pick-a-tab round trip, and stay visible while the panel is open
    /// so they double as tab switching and as the mouse way out.
    pub(super) fn render_header_surface_buttons(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .child(self.render_header_right_terminal_button(cx))
            .child(self.render_header_surface_button(
                "header-git-graph-button",
                RightPanelSurface::GitGraph,
                "right_panel.git_graph",
                crate::platform::primary_shortcut("⇧⌘G", "Ctrl+Shift+G"),
                cx,
            ))
            .child(self.render_header_surface_button(
                "header-diff-button",
                RightPanelSurface::Diff,
                "right_panel.diff",
                "",
                cx,
            ))
            .child(self.render_header_surface_button(
                "header-files-button",
                RightPanelSurface::Files,
                "right_panel.files",
                crate::platform::primary_shortcut("⇧⌘E", "Ctrl+Shift+E"),
                cx,
            ))
    }

    /// The header shortcut for the right panel's terminal. Unlike Files and
    /// Git it is not a single-instance surface, so the click reveals an
    /// existing terminal tab — or opens the first one — and hides the panel
    /// only when a terminal is already what is showing.
    fn render_header_right_terminal_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let active = !self.is_bottom_panel_maximized()
            && self.right_panel_visible
            && matches!(
                self.active_right_panel_surface(),
                Some(RightPanelSurface::Terminal(_))
            );
        let needs_attention = !active
            && self
                .right_panel_surfaces
                .iter()
                .filter_map(RightPanelSurface::terminal_id)
                .any(|id| self.right_panel_terminal_needs_attention(id, cx));
        let tooltip_label = if needs_attention {
            format!(
                "{} · {}",
                tr!("right_panel.toggle_terminal"),
                tr!("terminal.needs_attention")
            )
        } else {
            tr!("right_panel.toggle_terminal")
        };
        let focus = self.transcript_control_focus("header-right-terminal-button", cx);
        div()
            .id("header-right-terminal-button")
            .track_focus(&focus)
            .tab_index(0)
            .relative()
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
            .when(active, |element| element.bg(theme.overlay_strong))
            .when(!active, |element| {
                element.hover(|element| element.bg(theme.overlay))
            })
            .active(|element| element.bg(theme.overlay_strong))
            .child(icon(
                "icons/terminal-square.svg",
                14.0,
                if active {
                    theme.text
                } else {
                    theme.text_tertiary
                },
            ))
            .when(needs_attention, |element| {
                element.child(
                    div()
                        .id("header-right-terminal-attention")
                        .absolute()
                        .top(px(3.0))
                        .right(px(3.0))
                        .size(px(6.0))
                        .rounded_full()
                        .bg(theme.warning),
                )
            })
            .tooltip(Tooltip::text(tooltip_label))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_right_panel_terminal(cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    this.toggle_right_panel_terminal(cx);
                    cx.stop_propagation();
                }
            }))
    }

    fn right_panel_terminal_needs_attention(&self, terminal_id: Uuid, cx: &App) -> bool {
        self.right_panel_terminal_groups
            .get(&terminal_id)
            .is_some_and(|group| {
                group.panes().iter().any(|pane| {
                    let terminal = pane.read(cx);
                    !terminal.exited() && terminal.needs_attention()
                })
            })
    }

    pub(super) fn toggle_right_panel_terminal(&mut self, cx: &mut Context<Self>) {
        let was_maximized = self.is_bottom_panel_maximized();
        if was_maximized {
            self.set_bottom_panel_maximized(false, cx);
        }
        match right_panel_terminal_toggle(
            self.right_panel_visible && !was_maximized,
            &self.right_panel_surfaces,
            self.right_panel_active_surface,
        ) {
            RightPanelTerminalToggle::Hide => self.set_right_panel_visible(false, cx),
            RightPanelTerminalToggle::Show(index) => {
                self.right_panel_active_surface = Some(index);
                self.reveal_right_panel_tab(index);
                self.request_active_terminal_focus();
                self.set_right_panel_visible(true, cx);
                cx.notify();
            }
            RightPanelTerminalToggle::OpenNew => {
                self.open_right_panel_surface(RightPanelSurface::new_terminal(), cx);
            }
        }
    }

    fn render_header_surface_button(
        &self,
        id: &'static str,
        surface: RightPanelSurface,
        tooltip_key: &'static str,
        shortcut: &'static str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let active = !self.is_bottom_panel_maximized()
            && if surface == RightPanelSurface::Files {
                self.files_panel_visible
            } else {
                self.right_panel_visible && self.active_right_panel_surface() == Some(&surface)
            };
        let focus = self.transcript_control_focus(id, cx);
        let key_surface = surface.clone();
        div()
            .id(id)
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
            .when(active, |element| element.bg(theme.overlay_strong))
            .when(!active, |element| {
                element.hover(|element| element.bg(theme.overlay))
            })
            .active(|element| element.bg(theme.overlay_strong))
            .child(icon(
                surface.icon_path(),
                14.0,
                if active {
                    theme.text
                } else {
                    theme.text_tertiary
                },
            ))
            .when(shortcut.is_empty(), |element| {
                element.tooltip(Tooltip::text(tr!(tooltip_key)))
            })
            .when(!shortcut.is_empty(), |element| {
                element.tooltip(Tooltip::with_shortcut(tr!(tooltip_key), shortcut))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_right_panel_surface(surface.clone(), cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    this.toggle_right_panel_surface(key_surface.clone(), cx);
                    cx.stop_propagation();
                }
            }))
    }

    pub(super) fn set_files_panel_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible {
            self.set_bottom_panel_maximized(false, cx);
            self.refresh_right_panel_working_tree(cx);
        }
        if self.files_panel_visible == visible {
            return;
        }
        self.files_panel_visible = visible;
        self.persist_panel_layout();
        cx.notify();
    }

    pub(super) fn render_files_panel(&self, width: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let selected_path = self
            .visible_right_panel_file_path()
            .or_else(|| self.right_panel_files_selected_path.clone());
        div()
            .id("files-panel")
            .w(px(width))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .min_w_0()
            .relative()
            .border_l_1()
            .border_color(theme.border_strong)
            .bg(theme.surface)
            .child(self.render_right_panel_working_tree(selected_path.as_deref(), true, cx))
            .child(
                self.render_panel_resize_handle(
                    "files-panel-resize-handle",
                    PanelResizeTarget::FilesPanel,
                    cx,
                )
                .track_focus(&self.transcript_control_focus("files-panel-resize-handle", cx))
                .tab_index(0)
                .focus_visible(|style| style.bg(theme.resize_handle))
                .on_key_down(cx.listener(
                    |this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers.modified() {
                            return;
                        }
                        let width = this.effective_files_panel_width(window);
                        let width = match event.keystroke.key.as_str() {
                            "left" => width + 16.0,
                            "right" => width - 16.0,
                            "home" => FILES_PANEL_MIN_WIDTH,
                            "end" => FILE_TREE_MAX_WIDTH,
                            _ => return,
                        };
                        this.files_panel_width =
                            width.clamp(FILES_PANEL_MIN_WIDTH, FILE_TREE_MAX_WIDTH);
                        this.persist_panel_layout();
                        cx.notify();
                        cx.stop_propagation();
                    },
                )),
            )
    }

    pub(super) fn render_right_panel(
        &mut self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let active_terminal_id = self
            .active_right_panel_surface()
            .and_then(RightPanelSurface::terminal_id);
        if self.right_panel_pending_terminal_focus == active_terminal_id
            && let Some(terminal_id) = active_terminal_id
            && let Some(terminal) = self
                .right_panel_terminal_groups
                .get(&terminal_id)
                .and_then(SplitGroup::active_or_first)
        {
            let focus_handle = terminal.read(cx).focus_handle(cx);
            window.focus(&focus_handle, cx);
            self.right_panel_pending_terminal_focus = None;
        }
        let body = match self.active_right_panel_surface().cloned() {
            None => self.render_right_panel_chooser(cx).into_any_element(),
            Some(RightPanelSurface::Files) => self
                .render_right_panel_files(width, window, cx)
                .into_any_element(),
            Some(RightPanelSurface::Diff) => self
                .render_right_panel_diff(width, window, cx)
                .into_any_element(),
            Some(RightPanelSurface::GitGraph) => self.render_git_graph(width, cx),
            Some(RightPanelSurface::Terminal(terminal_id)) => {
                let content_height = (f32::from(window.viewport_size().height)
                    - WINDOW_HEADER_HEIGHT
                    - RIGHT_PANEL_HEADER_HEIGHT)
                    .max(0.0);
                match self.right_panel_terminal_groups.get(&terminal_id) {
                    Some(group) => {
                        let member = &group.root;
                        self.render_terminal_split(
                            SplitTarget::Right(terminal_id),
                            member,
                            1.0,
                            width,
                            content_height,
                            &[],
                            cx,
                        )
                    }
                    None => self
                        .render_right_panel_empty_message(
                            tr!("right_panel.terminal_unavailable"),
                            tr!("right_panel.terminal_unavailable_description"),
                            cx,
                        )
                        .into_any_element(),
                }
            }
            Some(RightPanelSurface::File(path)) => self
                .render_right_panel_file(path, width, window, cx)
                .into_any_element(),
            Some(RightPanelSurface::Browser(browser_id)) => {
                let browser = self.ensure_right_panel_browser(browser_id, window, cx);
                if self
                    .right_panel_pending_browser_focus
                    .take_if(|pending| *pending == browser_id)
                    .is_some()
                {
                    browser.update(cx, |view, cx| view.focus_default(window, cx));
                }
                browser.into_any_element()
            }
        };

        div()
            .id("right-panel")
            .w(px(width))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .min_w_0()
            .border_l_1()
            .border_color(theme.border_strong)
            .bg(theme.surface)
            .relative()
            .child(self.render_right_panel_header(cx))
            .child(body)
            .child(self.render_panel_resize_handle(
                "right-panel-resize-handle",
                PanelResizeTarget::RightPanel,
                cx,
            ))
    }

    fn ensure_right_panel_browser(
        &mut self,
        browser_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::browser::BrowserView> {
        if let Some(browser) = self.right_panel_browsers.get(&browser_id) {
            return browser.clone();
        }
        let browser = cx.new(|cx| crate::browser::BrowserView::new(window, cx));
        // Tab titles and toolbar state live on the browser entity; the panel
        // chrome re-renders when they move.
        cx.observe(&browser, |_, _, cx| cx.notify()).detach();
        self.right_panel_browsers
            .insert(browser_id, browser.clone());
        browser
    }

    /// Drop browser views whose tab no longer exists in any session.
    pub(super) fn retain_right_panel_browsers(&mut self) {
        let retained_browser_ids = self
            .right_panel_surfaces
            .iter()
            .filter_map(RightPanelSurface::browser_id)
            .chain(
                self.right_panel_workspace_states
                    .values()
                    .flat_map(|state| {
                        state
                            .surfaces
                            .iter()
                            .filter_map(RightPanelSurface::browser_id)
                    }),
            )
            .collect::<HashSet<_>>();
        self.right_panel_browsers
            .retain(|browser_id, _| retained_browser_ids.contains(browser_id));
    }

    /// Whether any GPUI overlay that could float above the right panel is
    /// open. The native webview always draws over GPUI, so while this holds
    /// the live page swaps for a frozen snapshot.
    pub(super) fn any_overlay_open(&self, cx: &App) -> bool {
        self.menus.borrow().values().any(ContextMenuHandle::is_open)
            || self.command_palette_open
            || self.commit_dialog.is_some()
            || self.project_delete_confirm.is_some()
            || self.right_panel_delete_confirm.is_some()
            || self.right_panel_upload_confirm.is_some()
            || self.connections.has_dialog()
            || self.git_graph_ui.has_dialog()
            || self.remote_folder_picker.is_some()
            || self.image_viewer.is_some()
            || self
                .right_panel_browsers
                .values()
                .any(|browser| browser.read(cx).overlay_open(cx))
    }

    /// Once per frame, from the very top of the app's render: push down to
    /// every browser whether its native view belongs on screen. This is the
    /// single authority — tab switches, panel toggles, session switches, the
    /// settings page and overlay menus all funnel through here, so a webview
    /// can never linger over unrelated UI.
    pub(super) fn sync_browser_webviews(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "windows")]
        let has_html_previews = self
            .right_panel_file_editors
            .values()
            .any(|editor| editor.html_preview.is_some())
            || self.right_panel_workspace_states.values().any(|state| {
                state
                    .file_editors
                    .values()
                    .any(|editor| editor.html_preview.is_some())
            });
        #[cfg(not(target_os = "windows"))]
        let has_html_previews = false;
        if self.right_panel_browsers.is_empty() && !has_html_previews {
            return;
        }
        // With the scene overlay compositing GPUI's deferred draws above
        // native views, open menus never occlude the webview — the snapshot
        // swap is purely the fallback for a window where enabling it failed.
        let overlay_open = !self.scene_overlay_enabled && self.any_overlay_open(cx);
        // A webview composites above the GPUI scene, so the panel's clip does
        // not apply to it: shown mid-slide it would hang over the transcript
        // at full width. Keep it down until the panel has finished moving.
        let panel_usable = self.settings_page.is_none()
            && self.image_viewer.is_none()
            && !self.is_bottom_panel_maximized()
            && self.right_panel_visible
            && self.right_panel_slide.is_none();
        let active_browser = if panel_usable {
            self.active_right_panel_surface()
                .and_then(RightPanelSurface::browser_id)
        } else {
            None
        };
        for (browser_id, browser) in &self.right_panel_browsers {
            let surface_visible = active_browser == Some(*browser_id);
            browser.update(cx, |view, cx| {
                view.sync_native_state(surface_visible, overlay_open, cx);
            });
        }
        // Embedded HTML previews live inside File surfaces and stashed
        // workspace states; every one not currently on screen is hidden so
        // its DirectComposition visual can never linger over other UI.
        #[cfg(target_os = "windows")]
        {
            let active_file = if panel_usable {
                self.visible_right_panel_file_path()
            } else {
                None
            };
            for (path, editor) in &self.right_panel_file_editors {
                if let Some(preview) = &editor.html_preview {
                    let surface_visible = active_file.as_deref() == Some(path.as_str())
                        && (editor.show_html_preview || editor.split_preview);
                    preview.view.update(cx, |view, cx| {
                        view.sync_native_state(surface_visible, overlay_open, cx);
                    });
                }
            }
            for state in self.right_panel_workspace_states.values() {
                for editor in state.file_editors.values() {
                    if let Some(preview) = &editor.html_preview {
                        preview.view.update(cx, |view, cx| {
                            view.sync_native_state(false, overlay_open, cx);
                        });
                    }
                }
            }
        }
    }

    fn ensure_right_panel_terminal(&mut self, terminal_id: Uuid, cx: &mut Context<Self>) {
        if !self.terminal_layouts.loaded {
            return;
        }
        let Some(working_directory) = self
            .selected_workspace_path()
            .map(std::path::Path::to_path_buf)
        else {
            self.right_panel_terminal_groups.remove(&terminal_id);
            return;
        };
        let missing_group = self
            .right_panel_terminal_groups
            .get(&terminal_id)
            .and_then(SplitGroup::first_pane)
            .is_none();
        if missing_group {
            let mut group =
                SplitGroup::single(self.new_right_panel_terminal(&working_directory, cx));
            if let Some(first) = group.first_pane() {
                group.set_active(first.entity_id());
            }
            self.right_panel_terminal_groups.insert(terminal_id, group);
        }
    }

    /// A terminal for a right panel tab. Unlike the bottom panel's, it keeps
    /// its own toolbar — the right panel's tab strip names the tab, not each
    /// pane — and tracks the pane the user clicked, so the split chords act
    /// on the pane being looked at.
    fn new_right_panel_terminal(
        &self,
        working_directory: &Path,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        self.right_terminal_with_identity(working_directory, None, cx)
    }

    pub(super) fn right_terminal_with_identity(
        &self,
        working_directory: &Path,
        id: Option<Uuid>,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        // A desktop PTY would interpret a remote daemon's working directory on
        // the wrong machine, so remote windows run the shell on the daemon
        // host.
        let launcher = crate::terminal::TerminalLauncher::Daemon(self.selected_daemon().clone());
        let fallback_cwd = self.selected_workspace_path().map(Path::to_path_buf);
        let copy_on_select = self.state.terminal_copy_on_select;
        let terminal = cx.new(|cx| {
            match id {
                Some(id) => TerminalView::restore_with_fallback(
                    working_directory.to_path_buf(),
                    fallback_cwd,
                    launcher,
                    id,
                    cx,
                ),
                None => TerminalView::new_with_fallback(
                    working_directory.to_path_buf(),
                    fallback_cwd,
                    launcher,
                    cx,
                ),
            }
            .with_can_split()
            .with_copy_on_select(copy_on_select)
        });
        cx.subscribe(
            &terminal,
            |this, terminal, _: &crate::terminal::TerminalFocused, cx| {
                let focused = terminal.entity_id();
                for group in this.right_panel_terminal_groups.values_mut() {
                    if !group.contains(focused) {
                        continue;
                    }
                    // The tab label names the tracked pane, so only a change
                    // of the shown pane needs a repaint.
                    let shown = group.active_or_first().map(|pane| pane.entity_id());
                    group.set_active(focused);
                    if shown != Some(focused) {
                        cx.notify();
                    }
                    break;
                }
            },
        )
        .detach();
        Self::show_terminal_notices(&terminal, cx);
        terminal
    }

    /// Split one right panel tab's pane in two, the way the bottom panel
    /// does. The new pane takes the focus so consecutive splits stack where
    /// the user is looking.
    pub(super) fn split_right_panel_terminal_pane(
        &mut self,
        terminal_id: Uuid,
        pane: &Entity<TerminalView>,
        axis: Axis,
        cx: &mut Context<Self>,
    ) {
        let working_directory = pane.read(cx).working_directory().to_path_buf();
        let can_split = self
            .right_panel_terminal_groups
            .get(&terminal_id)
            .is_some_and(|group| {
                group.pane_count() < MAX_SPLIT_PANES && group.contains(pane.entity_id())
            });
        if !can_split {
            return;
        }
        let new_pane = self.new_right_panel_terminal(&working_directory, cx);
        let Some(group) = self.right_panel_terminal_groups.get_mut(&terminal_id) else {
            return;
        };
        if !group.split_pane(pane.entity_id(), new_pane, axis) {
            return;
        }
        self.right_panel_pending_terminal_focus = Some(terminal_id);
        cx.notify();
    }

    /// Close one pane of a right panel tab. Closing the last pane closes the
    /// tab, the way the bottom panel closes the tab with its last pane.
    pub(super) fn close_right_panel_terminal_pane(
        &mut self,
        terminal_id: Uuid,
        pane: &Entity<TerminalView>,
        cx: &mut Context<Self>,
    ) {
        let removed = self
            .right_panel_terminal_groups
            .get_mut(&terminal_id)
            .map(|group| group.remove_pane(pane.entity_id()));
        match removed {
            Some(true) => {
                if pane.read(cx).exited() {
                    pane.read(cx).close_daemon_session();
                }
                self.right_panel_pending_terminal_focus = Some(terminal_id);
                cx.notify();
            }
            _ => {
                if let Some(index) = self
                    .right_panel_surfaces
                    .iter()
                    .position(|surface| surface.terminal_id() == Some(terminal_id))
                {
                    self.close_right_panel_surface(index, cx);
                }
            }
        }
    }

    /// Resize one split pane along the chosen direction.
    pub(super) fn resize_right_panel_terminal_pane(
        &mut self,
        terminal_id: Uuid,
        pane: &Entity<TerminalView>,
        direction: ResizeDirection,
        cx: &mut Context<Self>,
    ) {
        if self
            .right_panel_terminal_groups
            .get_mut(&terminal_id)
            .is_some_and(|group| group.resize_pane(pane.entity_id(), direction))
        {
            cx.notify();
        }
    }

    pub(super) fn focus_right_panel_terminal_pane(
        &mut self,
        terminal_id: Uuid,
        pane: &Entity<TerminalView>,
        direction: ResizeDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(group) = self.right_panel_terminal_groups.get_mut(&terminal_id) else {
            return;
        };
        if let Some(next) = group.adjacent_pane(pane.entity_id(), direction) {
            group.set_active(next.entity_id());
            let focus = next.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            cx.notify();
        }
    }

    pub(super) fn ensure_right_panel_terminals(&mut self, cx: &mut Context<Self>) {
        let active_terminal_ids = self
            .right_panel_surfaces
            .iter()
            .filter_map(RightPanelSurface::terminal_id)
            .collect::<Vec<_>>();
        let retained_terminal_ids = active_terminal_ids
            .iter()
            .copied()
            .chain(
                self.right_panel_workspace_states
                    .values()
                    .flat_map(|state| {
                        state
                            .surfaces
                            .iter()
                            .filter_map(RightPanelSurface::terminal_id)
                    }),
            )
            .collect::<HashSet<_>>();
        self.right_panel_terminal_groups
            .retain(|terminal_id, _| retained_terminal_ids.contains(terminal_id));
        for terminal_id in active_terminal_ids {
            self.ensure_right_panel_terminal(terminal_id, cx);
        }
    }

    fn render_right_panel_header(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let active_surface = self.right_panel_active_surface;
        let mut tabs = div()
            .id("right-panel-tabs")
            .h_full()
            .min_w_0()
            .flex_1()
            .flex()
            .items_center()
            .gap(px(4.0))
            .overflow_x_scroll()
            .track_scroll(&self.right_panel_tabs_scroll_handle);
        for (index, surface) in self.right_panel_surfaces.iter().cloned().enumerate() {
            let active = active_surface == Some(index);
            let dirty = self.right_panel_surface_is_dirty(&surface);
            let needs_attention = surface
                .terminal_id()
                .is_some_and(|id| self.right_panel_terminal_needs_attention(id, cx));
            let mut label = match &surface {
                // Browser tabs read like browser tabs: the page title once
                // known, the address until then.
                RightPanelSurface::Browser(browser_id) => self
                    .right_panel_browsers
                    .get(browser_id)
                    .and_then(|browser| browser.read(cx).tab_label())
                    .unwrap_or_else(|| surface.label()),
                _ => {
                    right_panel_tab_label(&surface, self.right_panel_files_selected_path.as_deref())
                }
            };
            // A split terminal tab names how many panes it holds, as the
            // bottom panel's tabs do.
            let pane_count = surface
                .terminal_id()
                .and_then(|id| self.right_panel_terminal_groups.get(&id))
                .map_or(0, SplitGroup::pane_count);
            if pane_count > 1 {
                label.push_str(&format!(" · {pane_count}"));
            }
            let label = SharedString::from(label);
            let icon_path =
                right_panel_tab_icon(&surface, self.right_panel_files_selected_path.as_deref());
            let uses_file_icon = matches!(&surface, RightPanelSurface::File(_))
                || matches!(&surface, RightPanelSurface::Files)
                    && self.right_panel_files_selected_path.is_some();
            let activate_weak = cx.entity().downgrade();
            let key_activate_weak = activate_weak.clone();
            let close_weak = cx.entity().downgrade();
            let close_key_weak = close_weak.clone();
            let tab_focus = self.transcript_control_focus(format!("right-panel-tab-{index}"), cx);
            let close_focus =
                self.transcript_control_focus(format!("close-right-panel-tab-{index}"), cx);
            let pin = if let RightPanelSurface::File(path) = &surface {
                let pinned = self.right_panel_pinned_files.contains(path);
                let focus = self.transcript_control_focus(format!("pin-file-tab-{index}"), cx);
                let path = path.clone();
                Some(
                    div()
                        .id(("pin-file-tab", index))
                        .track_focus(&focus)
                        .tab_index(0)
                        .size(px(18.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .focus_visible(|style| style.border_1().border_color(theme.accent))
                        .hover(|style| style.bg(theme.overlay_strong))
                        .child(icon(
                            "icons/pin.svg",
                            12.,
                            if pinned {
                                theme.accent
                            } else {
                                theme.text_tertiary
                            },
                        ))
                        .when(pinned, |d| {
                            d.bg(theme.overlay_strong)
                                .border_b_1()
                                .border_color(theme.accent)
                        })
                        .tooltip(move |window, cx| {
                            Tooltip::new(if pinned {
                                tr!("files.unpin_tab")
                            } else {
                                tr!("files.pin_tab")
                            })
                            .build(window, cx)
                        })
                        .on_activation(cx, move |this, _, cx| {
                            cx.stop_propagation();
                            if !this.right_panel_pinned_files.remove(&path) {
                                this.right_panel_pinned_files.insert(path.clone());
                            }
                            cx.notify();
                        }),
                )
            } else {
                None
            };
            let surface_count = self.right_panel_surfaces.len();
            tabs = tabs.child(
                div()
                    .id(SharedString::from(format!("right-panel-tab-{index}")))
                    .track_focus(&tab_focus)
                    .tab_index(0)
                    .tab_stop(true)
                    .h(px(28.0))
                    .min_w(px(100.0))
                    .max_w(px(176.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_default()
                    .focus_visible(|style| style.border_color(theme.accent))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .when(active, |element| element.bg(theme.overlay_strong))
                    .when(!active, |element| {
                        element.hover(|element| element.bg(theme.overlay))
                    })
                    .child(if uses_file_icon {
                        file_icon(icon_path, 13.0).into_any_element()
                    } else {
                        icon(icon_path, 13.0, theme.text_secondary).into_any_element()
                    })
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(sp(12.5))
                            .text_color(if active {
                                theme.text
                            } else {
                                theme.text_secondary
                            })
                            .child(label),
                    )
                    .children(pin)
                    .when(dirty, |element| {
                        element.child(
                            div()
                                .id(SharedString::from(format!("right-panel-tab-dirty-{index}")))
                                .size(px(7.0))
                                .flex_none()
                                .rounded_full()
                                .bg(theme.warning)
                                .tooltip(|window, cx| {
                                    Tooltip::new(tr!(
                                        "files.unsaved_changes",
                                        shortcut =
                                            crate::platform::primary_shortcut("⌘S", "Ctrl+S")
                                    ))
                                    .build(window, cx)
                                }),
                        )
                    })
                    .when(needs_attention, |element| {
                        element.child(
                            div()
                                .id(SharedString::from(format!(
                                    "right-panel-tab-attention-{index}"
                                )))
                                .size(px(10.0))
                                .flex_none()
                                .rounded_full()
                                .bg(theme.warning)
                                .border_2()
                                .border_color(theme.warning.opacity(0.35))
                                .tooltip(|window, cx| {
                                    Tooltip::new(tr!("terminal.needs_attention")).build(window, cx)
                                }),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("close-right-panel-tab-{index}")))
                            .track_focus(&close_focus)
                            .tab_index(0)
                            .tab_stop(true)
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .flex()
                            .items_center()
                            .justify_center()
                            .focus_visible(|style| style.border_color(theme.accent))
                            .hover(|element| element.bg(theme.overlay_strong))
                            .child(icon("icons/x.svg", 10.0, theme.text_tertiary))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                let _ = close_weak.update(cx, |this, cx| {
                                    this.close_right_panel_surface(index, cx);
                                });
                            })
                            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                                if !event.keystroke.modifiers.modified()
                                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                                {
                                    cx.stop_propagation();
                                    let _ = close_key_weak.update(cx, |this, cx| {
                                        this.close_right_panel_surface(index, cx);
                                    });
                                }
                            }),
                    )
                    .on_click(move |event, _, cx| {
                        let _ = activate_weak.update(cx, |this, cx| {
                            if event.click_count() == 2
                                && let Some(RightPanelSurface::File(path)) =
                                    this.right_panel_surfaces.get(index)
                            {
                                this.right_panel_pinned_files.insert(path.clone());
                            }
                            this.right_panel_active_surface = Some(index);
                            this.reveal_right_panel_tab(index);
                            this.request_active_terminal_focus();
                            cx.notify();
                        });
                    })
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers.modified() || surface_count == 0 {
                            return;
                        }
                        let target_idx = match event.keystroke.key.as_str() {
                            "enter" | "space" => index,
                            "left" => {
                                if index == 0 {
                                    surface_count - 1
                                } else {
                                    index - 1
                                }
                            }
                            "right" => (index + 1) % surface_count,
                            "home" => 0,
                            "end" => surface_count - 1,
                            _ => return,
                        };
                        let _ = key_activate_weak.update(cx, |this, cx| {
                            this.right_panel_active_surface = Some(target_idx);
                            this.reveal_right_panel_tab(target_idx);
                            this.request_active_terminal_focus();
                            if target_idx != index {
                                let focus = this.transcript_control_focus(
                                    format!("right-panel-tab-{target_idx}"),
                                    cx,
                                );
                                window.focus(&focus, cx);
                            }
                            cx.notify();
                        });
                        cx.stop_propagation();
                    }),
            );
        }
        tabs = tabs.child(div().w(px(TAB_SCROLL_FADE_WIDTH)).h(px(1.0)).flex_none());

        let mut header = div()
            .id("right-panel-header")
            .h(px(RIGHT_PANEL_HEADER_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.0))
            .pl(px(10.0))
            .pr(px(14.0))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .relative()
                    .h_full()
                    .min_w_0()
                    .flex_1()
                    .max_w(px(
                        self.right_panel_surfaces.len() as f32 * 180.0 + TAB_SCROLL_FADE_WIDTH
                    ))
                    .overflow_hidden()
                    .child(tabs)
                    .when_some(self.right_panel_pending_tab_reveal, |element, tab_index| {
                        element.child(tab_scroll_reveal_guard(
                            self.right_panel_tabs_scroll_handle.clone(),
                            tab_index,
                            cx.entity().downgrade(),
                            PanelTabs::RightPanel,
                        ))
                    })
                    .child(tab_scroll_fade(
                        self.right_panel_tabs_scroll_handle.clone(),
                        TabScrollFadeSide::Left,
                        theme.surface,
                    ))
                    .child(tab_scroll_fade(
                        self.right_panel_tabs_scroll_handle.clone(),
                        TabScrollFadeSide::Right,
                        theme.surface,
                    )),
            );

        if !self.right_panel_surfaces.is_empty() {
            let weak = cx.entity().downgrade();
            let existing_surfaces = self.right_panel_surfaces.clone();
            let options = vec![
                RightPanelSurface::new_browser(),
                RightPanelSurface::new_terminal(),
                RightPanelSurface::Diff,
                RightPanelSurface::GitGraph,
            ];
            let handle = self.menu_handle("add-right-panel-surface", cx);
            header = header.child(
                div()
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(dropdown_menu(
                        icon_button("add-right-panel-surface", "icons/plus.svg", theme),
                        "add-right-panel-surface-menu",
                        &handle,
                        MenuAlign::BelowRight,
                        move |_| {
                            options
                                .clone()
                                .into_iter()
                                .map(|surface| {
                                    let weak = weak.clone();
                                    let open_surface = surface.clone();
                                    let already_open =
                                        reusable_surface_index(&existing_surfaces, &surface)
                                            .is_some();
                                    MenuItem::new(surface.label(), move |_, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.open_right_panel_surface(open_surface.clone(), cx);
                                        });
                                    })
                                    .icon(surface.icon_path())
                                    .selected(already_open)
                                })
                                .collect()
                        },
                    )),
            );
        }

        header = header.child(div().flex_1());

        // Splitting mirrors the bottom panel's tab strip: the buttons act on
        // the pane the user is looking at, and only a terminal tab has panes
        // to split.
        if let Some((terminal_id, pane)) = self
            .active_right_panel_surface()
            .and_then(RightPanelSurface::terminal_id)
            .and_then(|terminal_id| {
                self.right_panel_terminal_groups
                    .get(&terminal_id)
                    .and_then(SplitGroup::active_or_first)
                    .map(|pane| (terminal_id, pane))
            })
        {
            header =
                header.child(self.render_right_panel_split_buttons(terminal_id, pane, theme, cx));
        }

        header
    }

    /// The split buttons for the active terminal tab — the same pair, order,
    /// and shortcuts as the bottom panel's tab strip. Both act on the tracked
    /// pane, so consecutive splits stack where the user is looking.
    fn render_right_panel_split_buttons(
        &self,
        terminal_id: Uuid,
        pane: Entity<TerminalView>,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let down_pane = pane.clone();
        div()
            .id("right-panel-terminal-splits")
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                icon_button("split-right-panel-terminal", "icons/split.svg", theme)
                    .tooltip(Tooltip::with_shortcut(
                        tr!("bottom_panel.split_right"),
                        crate::platform::primary_shortcut("⇧⌘D", "Ctrl+Shift+D"),
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.split_right_panel_terminal_pane(
                            terminal_id,
                            &pane,
                            Axis::Horizontal,
                            cx,
                        );
                    })),
            )
            .child(
                icon_button(
                    "split-down-right-panel-terminal",
                    "icons/panel-bottom.svg",
                    theme,
                )
                .tooltip(Tooltip::with_shortcut(
                    tr!("bottom_panel.split_down"),
                    crate::platform::primary_shortcut("⇧⌥-", "Shift+Alt+-"),
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.split_right_panel_terminal_pane(
                        terminal_id,
                        &down_pane,
                        Axis::Vertical,
                        cx,
                    );
                })),
            )
    }

    fn render_right_panel_chooser(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::current(cx);
        div()
            .id("right-panel-chooser")
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .px(px(20.0))
            .pb(px(32.0))
            .child(
                div()
                    .w_full()
                    .max_w(px(420.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .text_size(sp(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(tr!("right_panel.open_surface")),
                    )
                    .child(
                        div()
                            .mt(px(5.0))
                            .text_size(sp(12.5))
                            .text_color(theme.text_tertiary)
                            .child(tr!("right_panel.choose_surface")),
                    )
                    .child(
                        div()
                            .mt(px(18.0))
                            .w_full()
                            .flex()
                            .gap(px(8.0))
                            .child(self.render_right_panel_card(
                                RightPanelSurface::new_browser(),
                                tr!("right_panel.browser_description"),
                                cx,
                            ))
                            .child(self.render_right_panel_card(
                                RightPanelSurface::new_terminal(),
                                tr!("right_panel.terminal_description"),
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .mt(px(8.0))
                            .w_full()
                            .flex()
                            .gap(px(8.0))
                            .child(self.render_right_panel_card(
                                RightPanelSurface::Files,
                                tr!("right_panel.files_description"),
                                cx,
                            ))
                            .child(self.render_right_panel_card(
                                RightPanelSurface::Diff,
                                tr!("right_panel.diff_description"),
                                cx,
                            )),
                    )
                    .child(div().mt(px(8.0)).w_full().flex().gap(px(8.0)).child(
                        self.render_right_panel_card(
                            RightPanelSurface::GitGraph,
                            tr!("right_panel.git_graph_description"),
                            cx,
                        ),
                    )),
            )
    }

    fn render_right_panel_card(
        &self,
        surface: RightPanelSurface,
        description: String,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let icon_path = surface.icon_path();
        let label = surface.label();
        let id_str = format!("right-panel-card-{}", label.to_lowercase());
        let focus = self.transcript_control_focus(id_str.clone(), cx);
        div()
            .id(SharedString::from(id_str))
            .track_focus(&focus)
            .tab_index(0)
            .tab_stop(true)
            .h(px(112.0))
            .flex_1()
            .min_w_0()
            .p(px(14.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(theme.border_strong)
            .bg(theme.composer)
            .flex()
            .flex_col()
            .items_start()
            .cursor_default()
            .focus_visible(|style| style.border_color(theme.accent))
            .hover(|element| element.bg(theme.raised).border_color(theme.text_ghost))
            .active(|element| element.bg(theme.overlay_strong))
            .child(icon(icon_path, 18.0, theme.text_secondary))
            .child(
                div()
                    .mt(px(12.0))
                    .text_size(sp(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(label),
            )
            .child(
                div()
                    .mt(px(4.0))
                    .text_size(sp(12.5))
                    .line_height(sp(15.0))
                    .text_color(theme.text_tertiary)
                    .whitespace_normal()
                    .line_clamp(2)
                    .text_overflow(gpui::TextOverflow::Truncate("...".into()))
                    .child(description),
            )
            .on_activation(cx, move |this, _, cx| {
                this.open_right_panel_surface(surface.clone(), cx);
            })
    }

    fn render_right_panel_files(
        &mut self,
        panel_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if let Some(relative_path) = self.right_panel_files_selected_path.clone() {
            self.render_right_panel_file(relative_path, panel_width, window, cx)
        } else {
            self.render_right_panel_working_tree(None, false, cx)
        }
    }

    /// The header above the file tree: the project, the create actions, and —
    /// for the standalone Files pane only — its close button. As a right-panel
    /// tab the tab strip already closes it, so `closable` stays false there.
    fn render_files_panel_header(
        &self,
        title: SharedString,
        closable: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut header = div()
            .h(px(PANEL_TOOLBAR_HEIGHT))
            .flex_none()
            .px(px(16.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .border_b_1()
            .border_color(theme.border)
            .child(icon("icons/folder.svg", 13.0, theme.text_tertiary))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(sp(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_secondary)
                    .child(title),
            )
            .child({
                let focus = self.transcript_control_focus("files-refresh", cx);
                let refresh_icon = if self.right_panel_tree_refresh.is_loading() {
                    motion::spin(icon("icons/loader-circle.svg", 13.0, theme.text_tertiary))
                } else {
                    icon("icons/rotate-cw.svg", 13.0, theme.text_tertiary).into_any_element()
                };
                div()
                    .id("files-refresh")
                    .track_focus(&focus)
                    .tab_index(0)
                    .size(px(24.0))
                    .flex_none()
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_default()
                    .hover(|style| style.bg(theme.overlay))
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .child(refresh_icon)
                    .tooltip(Tooltip::text(tr!("files.refresh")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.refresh_right_panel_working_tree(cx);
                        this.reload_clean_right_panel_file_editors(cx);
                    }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if !event.keystroke.modifiers.modified()
                            && matches!(event.keystroke.key.as_str(), "enter" | "space")
                        {
                            this.refresh_right_panel_working_tree(cx);
                            this.reload_clean_right_panel_file_editors(cx);
                            cx.stop_propagation();
                        }
                    }))
            })
            .child(
                icon_button("files-new-file", "icons/file.svg", *theme)
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .tooltip(Tooltip::text(tr!("files.new_file")))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.begin_right_panel_file_create(
                            String::new(),
                            0,
                            false,
                            None,
                            window,
                            cx,
                        );
                    })),
            )
            .child(
                icon_button("files-new-folder", "icons/folder-new.svg", *theme)
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .tooltip(Tooltip::text(tr!("files.new_folder")))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.begin_right_panel_file_create(
                            String::new(),
                            0,
                            true,
                            None,
                            window,
                            cx,
                        );
                    })),
            )
            .when(self.selected_project().is_some(), |header| {
                let focus = self.transcript_control_focus("files-upload", cx);
                header.child(
                    icon_button("files-upload", "icons/cloud-upload.svg", *theme)
                        .track_focus(&focus)
                        .tab_index(0)
                        .focus_visible(|style| style.border_1().border_color(theme.accent))
                        .tooltip(Tooltip::text(tr!("files.upload")))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.prompt_upload_to_right_panel(String::new(), window, cx);
                        }))
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            if !event.keystroke.modifiers.modified()
                                && matches!(event.keystroke.key.as_str(), "enter" | "space")
                            {
                                this.prompt_upload_to_right_panel(String::new(), window, cx);
                                cx.stop_propagation();
                            }
                        })),
                )
            });
        if closable {
            let focus = self.transcript_control_focus("close-files-panel", cx);
            header = header.child(
                div()
                    .id("close-files-panel")
                    .track_focus(&focus)
                    .tab_index(0)
                    .size(px(22.0))
                    .flex_none()
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_default()
                    .hover(|style| style.bg(theme.overlay))
                    .active(|style| style.bg(theme.overlay_strong))
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .child(icon("icons/x.svg", 13.0, theme.text_tertiary))
                    .tooltip(Tooltip::with_shortcut(
                        tr!("right_panel.close_tab", title = tr!("right_panel.files")),
                        crate::platform::primary_shortcut("⇧⌘E", "Ctrl+Shift+E"),
                    ))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_files_panel_visible(false, cx);
                        this.focus_primary_workspace(window, cx);
                    }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if !event.keystroke.modifiers.modified()
                            && matches!(event.keystroke.key.as_str(), "enter" | "space")
                        {
                            this.set_files_panel_visible(false, cx);
                            this.focus_primary_workspace(window, cx);
                            cx.stop_propagation();
                        }
                    })),
            );
        }
        header
    }

    fn render_right_panel_working_tree(
        &self,
        selected_path: Option<&str>,
        closable: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        let Some(project) = self.selected_project() else {
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(self.render_files_panel_header(
                    SharedString::from(tr!("right_panel.files")),
                    closable,
                    &theme,
                    cx,
                ))
                .child(self.render_right_panel_empty_message(
                    tr!("files.no_project_open"),
                    tr!("files.no_project_open_description"),
                    cx,
                ));
        };
        let project_name = project.display_name();
        // Read only. The walk runs off-thread in
        // `refresh_right_panel_working_tree`, never in a frame.
        let entries = self.right_panel_working_tree.clone();
        let active_drop_target = cx
            .has_active_drag()
            .then_some(self.right_panel_files_drop_target.as_ref())
            .flatten()
            .cloned();

        let mut list = div().flex().flex_col();
        list = list.child(
            self.attach_files_drop_handlers(
                div()
                    .id("right-panel-files-drop-top-spacer")
                    .w_full()
                    .h(px(6.0))
                    .flex_none(),
                FilesDropTarget::Root,
                cx,
            ),
        );
        if let Some(RightPanelFileRename::Create {
            parent_relative_path,
            depth,
            is_dir,
        }) = &self.right_panel_file_rename
            && parent_relative_path.is_empty()
        {
            list = list.child(
                self.attach_files_drop_handlers(div().w_full(), FilesDropTarget::Root, cx)
                    .child(
                        self.render_right_panel_file_create_row("", *depth, *is_dir, &theme, cx),
                    ),
            );
        }
        for entry in entries {
            let relative_path = entry.relative_path.clone();
            let absolute_path = entry.absolute_path.clone();
            let name = entry.name.clone();
            let is_dir = entry.is_dir;
            let entry_depth = entry.depth;
            let selected = selected_path == Some(relative_path.as_str());
            let drop_target = files_drop_target_for_entry(&relative_path, is_dir);
            let target_dir = match &drop_target {
                FilesDropTarget::Root => String::new(),
                FilesDropTarget::Directory(dir) => dir.clone(),
            };
            let drop_highlighted = is_dir
                && active_drop_target.as_ref()
                    == Some(&FilesDropTarget::Directory(relative_path.clone()));
            let renaming = matches!(
                self.right_panel_file_rename.as_ref(),
                Some(RightPanelFileRename::Rename {
                    relative_path: target,
                    ..
                }) if target == &relative_path
            );
            let rename_input = renaming.then(|| self.right_panel_file_rename_input.clone());
            let waku = cx.entity().downgrade();
            let menu = self.menu_handle(
                SharedString::from(format!("right-panel-file-menu-{relative_path}")),
                cx,
            );
            let keyboard_menu = menu.clone();
            let key_relative_path = relative_path.clone();
            let key_absolute_path = absolute_path.clone();
            let paste_target_dir = target_dir.clone();
            let click_relative_path = relative_path.clone();
            let click_absolute_path = absolute_path.clone();
            let menu_relative_path = relative_path.clone();
            let menu_absolute_path = absolute_path.clone();
            let drag_relative_path = relative_path.clone();
            let drag_absolute_path = absolute_path.clone();
            let drag_name = name.clone();
            let move_relative_path = relative_path.clone();
            let row_focus = menu.trigger_focus_handle().clone();
            let row = div()
                .id(SharedString::from(format!(
                    "right-panel-file-{relative_path}"
                )))
                .h(px(30.0))
                .mx(px(8.0))
                .pl(px(8.0 + entry.depth as f32 * 16.0))
                .pr(px(8.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_default()
                .when(selected, |element| element.bg(theme.overlay_strong))
                .when(drop_highlighted, |element| {
                    element
                        .bg(theme.accent.opacity(0.14))
                        .border_1()
                        .border_color(theme.accent.opacity(0.7))
                })
                .hover(|element| element.bg(theme.overlay))
                .child(if is_dir {
                    icon(
                        if entry.expanded {
                            "icons/chevron-down.svg"
                        } else {
                            "icons/chevron-right.svg"
                        },
                        10.0,
                        theme.text_ghost,
                    )
                    .into_any_element()
                } else {
                    div().w(px(10.0)).h(px(10.0)).flex_none().into_any_element()
                })
                .when_some(entry.file_icon, |element, file_icon_path| {
                    element.child(file_icon(file_icon_path, 14.0))
                })
                .child(if let Some(rename_input) = rename_input {
                    div()
                        .id(SharedString::from(format!(
                            "right-panel-file-rename-{relative_path}"
                        )))
                        .key_context(FILE_RENAME_PARENT_CONTEXT)
                        .on_action(cx.listener(
                            |this, _: &CancelRightPanelFileRename, window, cx| {
                                this.cancel_right_panel_file_rename(window, cx);
                            },
                        ))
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
                        .text_size(sp(12.0))
                        .text_color(theme.text)
                        .child(rename_input)
                        .into_any_element()
                } else {
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(sp(12.5))
                        .text_color(theme.text_secondary)
                        .child(name.clone())
                        .into_any_element()
                })
                .when(!renaming, |element| {
                    element
                        .track_focus(&row_focus)
                        .tab_index(0)
                        .focus_visible(|style| style.border_1().border_color(theme.accent))
                        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                            let key = event.keystroke.key.as_str();
                            if matches!(key, "enter" | "space") {
                                if is_dir {
                                    if !this.right_panel_expanded_paths.remove(&key_absolute_path) {
                                        this.right_panel_expanded_paths
                                            .insert(key_absolute_path.clone());
                                    }
                                    this.refresh_right_panel_working_tree(cx);
                                    cx.notify();
                                } else {
                                    this.open_right_panel_file(key_relative_path.clone(), cx);
                                }
                                cx.stop_propagation();
                            } else if key == "f10" && event.keystroke.modifiers.shift {
                                keyboard_menu.open_context_menu(window, cx);
                                cx.stop_propagation();
                            } else if key.eq_ignore_ascii_case("v")
                                && event.keystroke.modifiers.secondary()
                                && !event.keystroke.modifiers.shift
                                && !event.keystroke.modifiers.alt
                                && let Some(paths) =
                                    cx.read_from_clipboard().and_then(|clipboard| {
                                        clipboard.entries().iter().find_map(|entry| match entry {
                                            ClipboardEntry::ExternalPaths(external)
                                                if !external.paths().is_empty() =>
                                            {
                                                Some(external.paths().to_vec())
                                            }
                                            _ => None,
                                        })
                                    })
                            {
                                this.drop_external_paths_to_right_panel(
                                    paths,
                                    paste_target_dir.clone(),
                                    window,
                                    cx,
                                );
                                cx.stop_propagation();
                            }
                        }))
                        .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                            if is_dir {
                                if !this.right_panel_expanded_paths.remove(&click_absolute_path) {
                                    this.right_panel_expanded_paths
                                        .insert(click_absolute_path.clone());
                                }
                                this.refresh_right_panel_working_tree(cx);
                                cx.notify();
                            } else {
                                this.open_right_panel_file(click_relative_path.clone(), cx);
                                if event.click_count() == 2 {
                                    this.right_panel_pinned_files
                                        .insert(click_relative_path.clone());
                                    cx.notify();
                                }
                            }
                        }))
                        .when(cfg!(windows), |element| {
                            element
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &MouseDownEvent, _, _| {
                                        this.right_panel_drag_out_candidate =
                                            Some(DragOutCandidate {
                                                relative_path: drag_relative_path.clone(),
                                                absolute_path: drag_absolute_path.clone(),
                                                name: drag_name.clone(),
                                                is_dir,
                                                origin: event.position,
                                            });
                                    }),
                                )
                                .on_mouse_move(cx.listener(
                                    move |this, event: &MouseMoveEvent, _, cx| {
                                        if event.pressed_button != Some(MouseButton::Left) {
                                            return;
                                        }
                                        let Some(candidate) =
                                            this.right_panel_drag_out_candidate.as_ref()
                                        else {
                                            return;
                                        };
                                        if candidate.relative_path == move_relative_path
                                            && drag_out::drag_threshold_exceeded(
                                                candidate.origin,
                                                event.position,
                                            )
                                            && let Some(candidate) =
                                                this.right_panel_drag_out_candidate.take()
                                        {
                                            this.begin_right_panel_drag_out(candidate, cx);
                                        }
                                    },
                                ))
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, _| {
                                        this.right_panel_drag_out_candidate = None;
                                    }),
                                )
                                .on_mouse_up_out(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, _| {
                                        this.right_panel_drag_out_candidate = None;
                                    }),
                                )
                        })
                });
            let row_wrapper = self
                .attach_files_drop_handlers(div().w_full(), drop_target, cx)
                .child(row);
            let row_relative = relative_path.clone();
            let row = if renaming {
                row_wrapper
                    .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                        if matches!(
                            this.right_panel_file_rename.as_ref(),
                            Some(RightPanelFileRename::Rename {
                                relative_path: target,
                                ..
                            }) if target == &row_relative
                        ) {
                            this.commit_right_panel_file_rename(cx);
                        }
                    }))
                    .into_any_element()
            } else {
                context_menu(
                    row_wrapper,
                    SharedString::from(format!("right-panel-file-menu-{relative_path}")),
                    &menu,
                    move |_| {
                        let new_file_waku = waku.clone();
                        let new_folder_waku = waku.clone();
                        let copy_rel_waku = waku.clone();
                        let copy_abs_waku = waku.clone();
                        let upload_waku = waku.clone();
                        let download_waku = waku.clone();
                        let rename_waku = waku.clone();
                        let delete_waku = waku.clone();
                        let parent_for_create = if is_dir {
                            menu_relative_path.clone()
                        } else {
                            menu_relative_path
                                .rfind(['/', '\\'])
                                .map(|idx| menu_relative_path[..idx].to_owned())
                                .unwrap_or_default()
                        };
                        let upload_parent_dir = parent_for_create.clone();
                        let create_depth = if is_dir { entry_depth + 1 } else { entry_depth };
                        let expand_dir = is_dir.then(|| menu_absolute_path.clone());
                        let reference_owner = waku.clone();
                        let reference_path =
                            reference::Source::File(menu_relative_path.clone(), false);
                        let mut items = Vec::new();
                        {
                            let parent = parent_for_create.clone();
                            let expand = expand_dir.clone();
                            items.push(
                                MenuItem::new(tr!("files.new_file"), move |window, cx| {
                                    let _ = new_file_waku.update(cx, |waku, cx| {
                                        waku.begin_right_panel_file_create(
                                            parent.clone(),
                                            create_depth,
                                            false,
                                            expand.clone(),
                                            window,
                                            cx,
                                        )
                                    });
                                })
                                .icon("icons/file.svg"),
                            );
                        }
                        {
                            let parent = parent_for_create;
                            let expand = expand_dir;
                            items.push(
                                MenuItem::new(tr!("files.new_folder"), move |window, cx| {
                                    let _ = new_folder_waku.update(cx, |waku, cx| {
                                        waku.begin_right_panel_file_create(
                                            parent.clone(),
                                            create_depth,
                                            true,
                                            expand.clone(),
                                            window,
                                            cx,
                                        )
                                    });
                                })
                                .icon("icons/folder-new.svg"),
                            );
                        }
                        items.push(MenuItem::Separator);
                        items.push(MenuItem::submenu_with_value(
                            tr!("files.reference"),
                            "",
                            move |cx| Self::reference_items(&reference_owner, &reference_path, cx),
                        ));
                        {
                            let rel = menu_relative_path.clone();
                            items.push(
                                MenuItem::new(tr!("files.copy_relative_path"), move |_, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(rel.clone()));
                                    let _ = copy_rel_waku.update(cx, |waku, cx| {
                                        waku.show_success_toast(tr!("files.path_copied"));
                                        cx.notify();
                                    });
                                })
                                .icon("icons/copy.svg"),
                            );
                        }
                        {
                            let abs = menu_absolute_path.to_string_lossy().into_owned();
                            items.push(
                                MenuItem::new(tr!("files.copy_path"), move |_, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(abs.clone()));
                                    let _ = copy_abs_waku.update(cx, |waku, cx| {
                                        waku.show_success_toast(tr!("files.path_copied"));
                                        cx.notify();
                                    });
                                })
                                .icon("icons/copy.svg"),
                            );
                        }
                        items.push(MenuItem::Separator);
                        {
                            let target_dir = upload_parent_dir;
                            items.push(
                                MenuItem::new(tr!("files.upload"), move |window, cx| {
                                    let _ = upload_waku.update(cx, |waku, cx| {
                                        waku.prompt_upload_to_right_panel(
                                            target_dir.clone(),
                                            window,
                                            cx,
                                        )
                                    });
                                })
                                .icon("icons/cloud-upload.svg"),
                            );
                        }
                        {
                            let relative_path = menu_relative_path.clone();
                            let item_name = name.clone();
                            items.push(
                                MenuItem::new(tr!("files.download"), move |_, cx| {
                                    let _ = download_waku.update(cx, |waku, cx| {
                                        waku.download_right_panel_path(
                                            relative_path.clone(),
                                            item_name.clone(),
                                            is_dir,
                                            cx,
                                        )
                                    });
                                })
                                .icon("icons/download.svg"),
                            );
                        }
                        items.push(MenuItem::Separator);
                        let rename_relative_path = menu_relative_path.clone();
                        items.push(
                            MenuItem::new(tr!("common.rename"), move |window, cx| {
                                let _ = rename_waku.update(cx, |waku, cx| {
                                    waku.begin_right_panel_file_rename(
                                        rename_relative_path.clone(),
                                        window,
                                        cx,
                                    )
                                });
                            })
                            .icon("icons/pencil.svg"),
                        );
                        let delete_relative_path = menu_relative_path.clone();
                        let delete_name = name.clone();
                        items.push(
                            MenuItem::new(tr!("files.delete"), move |window, cx| {
                                let _ = delete_waku.update(cx, |waku, cx| {
                                    waku.request_right_panel_file_delete(
                                        delete_relative_path.clone(),
                                        delete_name.clone(),
                                        is_dir,
                                        window,
                                        cx,
                                    )
                                });
                            })
                            .icon("icons/trash.svg"),
                        );
                        items
                    },
                )
                .into_any_element()
            };
            list = list.child(row);
            if let Some(RightPanelFileRename::Create {
                parent_relative_path,
                depth,
                is_dir: create_is_dir,
            }) = &self.right_panel_file_rename
                && is_dir
                && parent_relative_path == &relative_path
            {
                list = list.child(
                    self.attach_files_drop_handlers(
                        div().w_full(),
                        FilesDropTarget::Directory(parent_relative_path.clone()),
                        cx,
                    )
                    .child(self.render_right_panel_file_create_row(
                        parent_relative_path,
                        *depth,
                        *create_is_dir,
                        &theme,
                        cx,
                    )),
                );
            }
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.render_files_panel_header(
                SharedString::from(project_name),
                closable,
                &theme,
                cx,
            ))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        div()
                            .id("right-panel-files-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.right_panel_files_scroll_handle)
                            .flex()
                            .flex_col()
                            .when(active_drop_target == Some(FilesDropTarget::Root), |el| {
                                el.bg(theme.accent.opacity(0.06))
                                    .border_1()
                                    .border_color(theme.accent.opacity(0.65))
                            })
                            .on_drag_move::<ExternalPaths>(cx.listener(
                                |this, event: &gpui::DragMoveEvent<ExternalPaths>, _, cx| {
                                    if !event.bounds.contains(&event.event.position)
                                        && this.right_panel_files_drop_target.take().is_some()
                                    {
                                        cx.notify();
                                    }
                                },
                            ))
                            .on_drop::<ExternalPaths>(cx.listener(
                                |this, paths: &ExternalPaths, window, cx| {
                                    this.right_panel_files_drop_target = None;
                                    this.drop_external_paths_to_right_panel(
                                        paths.paths().to_vec(),
                                        String::new(),
                                        window,
                                        cx,
                                    );
                                    cx.stop_propagation();
                                },
                            ))
                            .child(list)
                            .child(
                                self.attach_files_drop_handlers(
                                    div()
                                        .id("right-panel-files-drop-filler")
                                        .w_full()
                                        .flex_1()
                                        .min_h(px(16.0)),
                                    FilesDropTarget::Root,
                                    cx,
                                ),
                            ),
                    )
                    .child(scrollbar::vertical(
                        &self.right_panel_files_scroll_handle,
                        &self.right_panel_files_scrollbar,
                    )),
            )
    }

    fn attach_files_drop_handlers<E>(
        &self,
        element: E,
        drop_target: FilesDropTarget,
        cx: &mut Context<Self>,
    ) -> E
    where
        E: InteractiveElement,
    {
        let target_dir = match &drop_target {
            FilesDropTarget::Root => String::new(),
            FilesDropTarget::Directory(dir) => dir.clone(),
        };
        let move_target = drop_target;
        element
            .on_drag_move::<ExternalPaths>(cx.listener(
                move |this, event: &gpui::DragMoveEvent<ExternalPaths>, _, cx| {
                    if !this.files_drag_out_active
                        && this
                            .right_panel_files_scroll_handle
                            .bounds()
                            .contains(&event.event.position)
                        && event.bounds.contains(&event.event.position)
                        && this.right_panel_files_drop_target.as_ref() != Some(&move_target)
                    {
                        this.right_panel_files_drop_target = Some(move_target.clone());
                        cx.notify();
                    }
                },
            ))
            .on_drop::<ExternalPaths>(cx.listener(
                move |this, paths: &ExternalPaths, window, cx| {
                    this.right_panel_files_drop_target = None;
                    this.drop_external_paths_to_right_panel(
                        paths.paths().to_vec(),
                        target_dir.clone(),
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                },
            ))
    }

    fn render_right_panel_file_create_row(
        &self,
        parent_relative_path: &str,
        depth: usize,
        is_dir: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let create_input = self.right_panel_file_rename_input.clone();
        let parent_owned = parent_relative_path.to_owned();
        let row = div()
            .id(SharedString::from(format!(
                "right-panel-file-create-{parent_relative_path}"
            )))
            .h(px(30.0))
            .mx(px(8.0))
            .pl(px(8.0 + depth as f32 * 16.0))
            .pr(px(8.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(icon(
                if is_dir {
                    "icons/folder-new.svg"
                } else {
                    "icons/file.svg"
                },
                12.0,
                theme.text_tertiary,
            ))
            .child(
                div()
                    .id(SharedString::from(format!(
                        "right-panel-file-create-field-{parent_relative_path}"
                    )))
                    .key_context(FILE_RENAME_PARENT_CONTEXT)
                    .on_action(
                        cx.listener(|this, _: &CancelRightPanelFileRename, window, cx| {
                            this.cancel_right_panel_file_rename(window, cx);
                        }),
                    )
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
                    .text_size(sp(12.0))
                    .text_color(theme.text)
                    .child(create_input),
            );
        div()
            .w_full()
            .child(row)
            .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                if matches!(
                    this.right_panel_file_rename.as_ref(),
                    Some(RightPanelFileRename::Create {
                        parent_relative_path: target,
                        ..
                    }) if target == &parent_owned
                ) {
                    this.commit_right_panel_file_rename(cx);
                }
            }))
            .into_any_element()
    }

    /// The delete confirm dialog: a deferred scrim layer, so a destructive
    /// remote delete always needs a second explicit action.
    pub(super) fn render_right_panel_delete_confirm(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm_state = self.right_panel_delete_confirm.clone()?;
        let theme = Theme::current(cx);

        let cancel = self.render_right_panel_confirm_cancel_button(
            "right-panel-delete-cancel",
            confirm_state.cancel_focus,
            &theme,
            |this, cx| {
                this.right_panel_delete_confirm = None;
                cx.notify();
            },
            cx,
        );
        let confirm = div()
            .id("right-panel-delete-confirm")
            .track_focus(&confirm_state.confirm_focus)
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
            .child(tr_cow!("files.delete"))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.confirm_right_panel_file_delete_action(
                        &ConfirmRightPanelFileDelete,
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.confirm_right_panel_file_delete_action(
                    &ConfirmRightPanelFileDelete,
                    window,
                    cx,
                );
            }));

        let message = if confirm_state.is_dir {
            tr!(
                "files.delete_confirm_message_dir",
                name = confirm_state.name
            )
        } else {
            tr!("files.delete_confirm_message", name = confirm_state.name)
        };
        let card = self
            .render_right_panel_confirm_card(
                "right-panel-delete-confirm-card",
                FILE_DELETE_DIALOG_CONTEXT,
                theme.danger,
                tr_cow!("files.delete_confirm_title"),
                message,
                cancel,
                confirm,
                &theme,
            )
            .on_action(
                cx.listener(|waku, _: &ConfirmRightPanelFileDelete, window, cx| {
                    waku.confirm_right_panel_file_delete_action(
                        &ConfirmRightPanelFileDelete,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|waku, _: &DismissRightPanelFileDelete, window, cx| {
                    waku.dismiss_right_panel_file_delete_action(
                        &DismissRightPanelFileDelete,
                        window,
                        cx,
                    );
                }),
            );

        Some(self.render_right_panel_confirm_scrim(
            "right-panel-delete-confirm-layer",
            card,
            &theme,
            cx.listener(|waku, _, window, cx| {
                waku.dismiss_right_panel_file_delete_action(
                    &DismissRightPanelFileDelete,
                    window,
                    cx,
                );
            }),
        ))
    }

    /// The upload replace confirm dialog: a deferred scrim layer shown when
    /// dropped or selected items collide with existing entries at the target.
    pub(super) fn render_right_panel_upload_confirm(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm_state = self.right_panel_upload_confirm.clone()?;
        let theme = Theme::current(cx);

        let cancel = self.render_right_panel_confirm_cancel_button(
            "right-panel-upload-cancel",
            confirm_state.cancel_focus,
            &theme,
            |this, cx| {
                this.right_panel_upload_confirm = None;
                cx.notify();
            },
            cx,
        );
        let confirm = div()
            .id("right-panel-upload-confirm")
            .track_focus(&confirm_state.confirm_focus)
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
            .child(icon("icons/replace.svg", 13.0, theme.danger))
            .child(tr_cow!("files.upload_replace"))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.confirm_right_panel_file_upload_action(
                        &ConfirmRightPanelFileUpload,
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.confirm_right_panel_file_upload_action(
                    &ConfirmRightPanelFileUpload,
                    window,
                    cx,
                );
            }));

        let message = if confirm_state.conflict_count > 1 {
            tr!(
                "files.upload_replace_confirm_message_many",
                count = confirm_state.conflict_count,
                name = confirm_state.first_conflict_name
            )
        } else {
            tr!(
                "files.upload_replace_confirm_message",
                name = confirm_state.first_conflict_name
            )
        };
        let card = self
            .render_right_panel_confirm_card(
                "right-panel-upload-confirm-card",
                FILE_UPLOAD_DIALOG_CONTEXT,
                theme.warning,
                tr_cow!("files.upload_replace_confirm_title"),
                message,
                cancel,
                confirm,
                &theme,
            )
            .on_action(
                cx.listener(|waku, _: &ConfirmRightPanelFileUpload, window, cx| {
                    waku.confirm_right_panel_file_upload_action(
                        &ConfirmRightPanelFileUpload,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|waku, _: &DismissRightPanelFileUpload, window, cx| {
                    waku.dismiss_right_panel_file_upload_action(
                        &DismissRightPanelFileUpload,
                        window,
                        cx,
                    );
                }),
            );

        Some(self.render_right_panel_confirm_scrim(
            "right-panel-upload-confirm-layer",
            card,
            &theme,
            cx.listener(|waku, _, window, cx| {
                waku.dismiss_right_panel_file_upload_action(
                    &DismissRightPanelFileUpload,
                    window,
                    cx,
                );
            }),
        ))
    }

    fn render_right_panel_confirm_cancel_button(
        &self,
        id: &'static str,
        focus_handle: FocusHandle,
        theme: &Theme,
        on_cancel: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let on_cancel = std::rc::Rc::new(on_cancel);
        let on_key = on_cancel.clone();
        div()
            .id(id)
            .track_focus(&focus_handle)
            .tab_index(0)
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .h(px(32.0))
            .px(px(14.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .cursor_default()
            .text_size(sp(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text_secondary)
            .bg(theme.overlay)
            .hover(|element| element.bg(theme.overlay_strong))
            .child(tr_cow!("common.cancel"))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    on_key(this, cx);
                    cx.stop_propagation();
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| on_cancel(this, cx)))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_right_panel_confirm_card(
        &self,
        id: &'static str,
        key_context: &'static str,
        icon_color: Hsla,
        title: std::borrow::Cow<'static, str>,
        message: String,
        cancel: impl IntoElement,
        confirm: impl IntoElement,
        theme: &Theme,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .key_context(key_context)
            .tab_group()
            .tab_stop(false)
            .w_full()
            .max_w(px(400.0))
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
                    .child(icon("icons/alert.svg", 15.0, icon_color))
                    .child(title),
            )
            .child(
                div()
                    .px(px(16.0))
                    .pb(px(14.0))
                    .text_size(sp(12.5))
                    .line_height(sp(17.0))
                    .text_color(theme.text_secondary)
                    .child(message),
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
            )
    }

    fn render_right_panel_confirm_scrim(
        &self,
        id: &'static str,
        card: impl IntoElement,
        theme: &Theme,
        on_scrim_down: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let scrim = if theme.is_dark {
            gpui::hsla(0.0, 0.0, 0.0, 0.34)
        } else {
            gpui::hsla(0.0, 0.0, 0.0, 0.16)
        };
        let layer = div()
            .id(id)
            .absolute()
            .inset_0()
            .occlude()
            .bg(scrim)
            .p(px(24.0))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, on_scrim_down)
            .child(card);
        gpui::deferred(layer).with_priority(4).into_any_element()
    }

    pub(super) fn render_file_error_placeholder(
        &self,
        relative_path: &str,
        message: &str,
        too_large: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        let file_name = relative_path
            .rsplit(['/', '\\'])
            .find(|segment| !segment.is_empty())
            .unwrap_or(relative_path)
            .to_owned();
        let local_path = (!self.selected_daemon().is_remote())
            .then(|| {
                self.selected_workspace_path()
                    .map(|root| root.join(relative_path))
            })
            .flatten();
        let preview_head_button = too_large.then(|| {
            let path = relative_path.to_owned();
            let focus = self.transcript_control_focus("file-error-preview-head", cx);
            div()
                .id("file-error-preview-head")
                .track_focus(&focus)
                .tab_index(0)
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(7.0))
                .bg(theme.inverse)
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_default()
                .text_size(sp(12.0))
                .text_color(theme.on_inverse)
                .hover(|s| s.opacity(0.9))
                .focus_visible(|s| s.border_1().border_color(theme.accent))
                .child(icon("icons/eye.svg", 12.0, theme.on_inverse))
                .child(tr!("files.large_file_preview_head"))
                .on_activation(cx, move |this, _, cx| {
                    this.load_large_file_preview(path.clone(), LargeFileSlice::Head, cx);
                })
        });
        let preview_tail_button = too_large.then(|| {
            let path = relative_path.to_owned();
            let focus = self.transcript_control_focus("file-error-preview-tail", cx);
            div()
                .id("file-error-preview-tail")
                .track_focus(&focus)
                .tab_index(0)
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(7.0))
                .bg(theme.overlay)
                .border_1()
                .border_color(theme.border)
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_default()
                .text_size(sp(12.0))
                .text_color(theme.text)
                .hover(|s| s.bg(theme.overlay_strong))
                .focus_visible(|s| s.border_color(theme.accent))
                .child(icon("icons/eye.svg", 12.0, theme.text_secondary))
                .child(tr!("files.large_file_preview_tail"))
                .on_activation(cx, move |this, _, cx| {
                    this.load_large_file_preview(path.clone(), LargeFileSlice::Tail, cx);
                })
        });
        let open_button = local_path.map(|abs_path| {
            let focus = self.transcript_control_focus("file-error-open-external", cx);
            div()
                .id("file-error-open-external")
                .track_focus(&focus)
                .tab_index(0)
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(7.0))
                .bg(theme.overlay)
                .border_1()
                .border_color(theme.border)
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_default()
                .text_size(sp(12.0))
                .text_color(theme.text)
                .hover(|s| s.bg(theme.overlay_strong))
                .focus_visible(|s| s.border_color(theme.accent))
                .child(icon("icons/external-link.svg", 12.0, theme.text_secondary))
                .child(tr!("files.open_externally"))
                .on_activation(cx, move |_, _, cx| {
                    crate::platform::open_with_default_app(&abs_path, cx);
                })
        });
        let download_path = relative_path.to_owned();
        let download_name = file_name.clone();
        let download_focus = self.transcript_control_focus("file-error-download", cx);
        let download_button = div()
            .id("file-error-download")
            .track_focus(&download_focus)
            .tab_index(0)
            .h(px(30.0))
            .px(px(12.0))
            .rounded(px(7.0))
            .bg(theme.overlay)
            .border_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .gap(px(6.0))
            .cursor_default()
            .text_size(sp(12.0))
            .text_color(theme.text)
            .hover(|s| s.bg(theme.overlay_strong))
            .focus_visible(|s| s.border_color(theme.accent))
            .child(icon("icons/download.svg", 12.0, theme.text_secondary))
            .child(tr!("files.download_file"))
            .on_activation(cx, move |this, _, cx| {
                this.download_right_panel_path(
                    download_path.clone(),
                    download_name.clone(),
                    false,
                    cx,
                );
            });
        let retry_path = relative_path.to_owned();
        let retry_focus = self.transcript_control_focus("file-error-retry", cx);
        let retry_button = div()
            .id("file-error-retry")
            .track_focus(&retry_focus)
            .tab_index(0)
            .h(px(30.0))
            .px(px(12.0))
            .rounded(px(7.0))
            .bg(theme.overlay)
            .border_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .gap(px(6.0))
            .cursor_default()
            .text_size(sp(12.0))
            .text_color(theme.text)
            .hover(|s| s.bg(theme.overlay_strong))
            .focus_visible(|s| s.border_color(theme.accent))
            .child(icon("icons/rotate-cw.svg", 12.0, theme.text_secondary))
            .child(tr!("common.refresh"))
            .on_activation(cx, move |this, _, cx| {
                if office::supports(&retry_path) {
                    this.reload_office_preview(&retry_path, cx);
                } else {
                    if let Some(editor) = this.right_panel_file_editors.get_mut(&retry_path) {
                        editor.error = None;
                        editor.error_too_large = false;
                        editor.large_file_preview = None;
                    }
                    this.read_right_panel_file_into_editor(retry_path.clone(), cx);
                    cx.notify();
                }
            });

        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(theme.surface)
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .child(
                div()
                    .max_w(px(460.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(12.0))
                    .p(px(20.0))
                    .rounded(px(10.0))
                    .bg(theme.canvas)
                    .border_1()
                    .border_color(theme.border)
                    .child(file_icon(file_icon_for_path(relative_path), 28.0))
                    .child(
                        div()
                            .text_size(sp(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(file_name),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(sp(12.0))
                            .text_color(theme.text_secondary)
                            .child(message.to_owned()),
                    )
                    .child(
                        div()
                            .pt(px(4.0))
                            .flex()
                            .flex_wrap()
                            .justify_center()
                            .gap(px(8.0))
                            .children(preview_head_button)
                            .children(preview_tail_button)
                            .children(open_button)
                            .child(download_button)
                            .child(retry_button),
                    ),
            )
    }

    fn load_large_file_preview(
        &mut self,
        relative_path: String,
        slice: LargeFileSlice,
        cx: &mut Context<Self>,
    ) {
        let Some(project_path) = self
            .selected_workspace_path()
            .map(std::path::Path::to_path_buf)
        else {
            return;
        };
        let Some(editor) = self.right_panel_file_editors.get_mut(&relative_path) else {
            return;
        };
        if editor.reading {
            return;
        }
        editor.reading = true;
        editor.read_epoch += 1;
        let epoch = editor.read_epoch;
        let editor_id = editor.state.entity_id();
        let workspace = waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
        cx.notify();

        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let project_path = project_path.clone();
                    let relative_path = relative_path.clone();
                    async move {
                        let (offset, bytes, total_bytes) = match slice {
                            LargeFileSlice::Head => {
                                let resp = workspace.request(
                                    waku_client::WorkspaceOperation::ReadFileChunk {
                                        root: project_path,
                                        relative_path: PathBuf::from(&relative_path),
                                        offset: 0,
                                        length: LARGE_FILE_PREVIEW_BYTES,
                                    },
                                )?;
                                let waku_client::WorkspaceResult::FileChunk { bytes, total_bytes } =
                                    resp
                                else {
                                    anyhow::bail!("the daemon returned an invalid file response");
                                };
                                let decoded = base64::engine::general_purpose::STANDARD
                                    .decode(bytes.trim())?;
                                (0u64, decoded, total_bytes)
                            }
                            LargeFileSlice::Tail => {
                                let probe = workspace.request(
                                    waku_client::WorkspaceOperation::ReadFileChunk {
                                        root: project_path.clone(),
                                        relative_path: PathBuf::from(&relative_path),
                                        offset: 0,
                                        length: 1,
                                    },
                                )?;
                                let waku_client::WorkspaceResult::FileChunk { total_bytes, .. } =
                                    probe
                                else {
                                    anyhow::bail!("the daemon returned an invalid file response");
                                };
                                let offset = total_bytes.saturating_sub(LARGE_FILE_PREVIEW_BYTES);
                                let resp = workspace.request(
                                    waku_client::WorkspaceOperation::ReadFileChunk {
                                        root: project_path,
                                        relative_path: PathBuf::from(&relative_path),
                                        offset,
                                        length: LARGE_FILE_PREVIEW_BYTES,
                                    },
                                )?;
                                let waku_client::WorkspaceResult::FileChunk { bytes, total_bytes } =
                                    resp
                                else {
                                    anyhow::bail!("the daemon returned an invalid file response");
                                };
                                let decoded = base64::engine::general_purpose::STANDARD
                                    .decode(bytes.trim())?;
                                (offset, decoded, total_bytes)
                            }
                        };
                        let shown_bytes = bytes.len();
                        let text = decode_large_file_slice(&bytes, slice, offset)
                            .map_err(anyhow::Error::msg)?;
                        Ok::<_, anyhow::Error>((text, shown_bytes, total_bytes))
                    }
                })
                .await;
            waku.update(cx, |waku, cx| {
                let same_project = waku
                    .selected_workspace_path()
                    .is_some_and(|path| path == project_path);
                let Some(editor) = waku.right_panel_file_editors.get_mut(&relative_path) else {
                    return;
                };
                if editor.state.entity_id() != editor_id || editor.read_epoch != epoch {
                    return;
                }
                editor.reading = false;
                if !same_project {
                    return;
                }
                match result {
                    Ok((text, shown_bytes, total_bytes)) => {
                        editor.error = None;
                        editor.error_too_large = false;
                        editor.writable = false;
                        editor.dirty = false;
                        editor.disk_content = text.clone();
                        editor.large_file_preview = Some(LargeFilePreview {
                            slice,
                            shown_bytes,
                            total_bytes,
                        });
                        editor.scroll_handle.set_offset(point(px(0.0), px(0.0)));
                        let state = editor.state.clone();
                        state.update(cx, |state, cx| {
                            state.set_read_only(true);
                            state.set_content(text, cx);
                        });
                        waku.refresh_file_search_for_edit(&relative_path, cx);
                    }
                    Err(error) => {
                        editor.error = Some(error.to_string());
                        editor.error_too_large = false;
                        editor.large_file_preview = None;
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn ensure_inline_image_viewer(
        &mut self,
        relative_path: &str,
        image: Arc<gpui::Image>,
        default_checkerboard: bool,
        cx: &mut Context<Self>,
    ) -> Entity<image_viewer::ImageViewer> {
        if let Some(viewer) = self
            .right_panel_file_editors
            .get(relative_path)
            .and_then(|editor| editor.image_view.clone())
        {
            return viewer;
        }
        let owner = cx.entity().downgrade();
        let source = gpui::ImageSource::from(image);
        let viewer = cx.new(|cx| {
            image_viewer::ImageViewer::new_inline(owner, source, default_checkerboard, cx)
        });
        if let Some(editor) = self.right_panel_file_editors.get_mut(relative_path) {
            editor.image_view = Some(viewer.clone());
        }
        viewer
    }

    fn render_right_panel_file(
        &mut self,
        relative_path: String,
        panel_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        if office::supports(&relative_path) {
            return self.render_office_preview(relative_path, panel_width, window, cx);
        }
        let (editor_state, writable, _) =
            self.ensure_right_panel_file_editor(&relative_path, window, cx);

        let is_svg = writable
            && markdown_images::image_format_for_name(&relative_path)
                == Some(gpui::ImageFormat::Svg);
        let is_markdown = file_highlighter_language(&relative_path) == "markdown";
        let is_table = writable && office::is_delimited_table(&relative_path);
        #[cfg(target_os = "windows")]
        let is_html = writable && html_preview::is_html_file(&relative_path);
        #[cfg(not(target_os = "windows"))]
        let is_html = false;
        #[cfg(target_os = "windows")]
        let is_pdf = html_preview::is_pdf_file(&relative_path);
        #[cfg(not(target_os = "windows"))]
        let is_pdf = false;
        let supports_split = writable && (is_markdown || is_svg || is_html || is_table);

        let (
            split_preview,
            html_preview_active,
            table_preview_active,
            show_svg_source,
            image,
            error,
            error_too_large,
            encoding,
            html_can_go_back,
            html_away_from_entry,
        ) = {
            let editor = &self.right_panel_file_editors[&relative_path];
            let split_preview = supports_split && editor.split_preview;
            #[cfg(target_os = "windows")]
            let html_preview_active =
                is_pdf || (is_html && (editor.show_html_preview || split_preview));
            #[cfg(not(target_os = "windows"))]
            let html_preview_active = false;
            #[cfg(target_os = "windows")]
            let (html_can_go_back, html_away_from_entry) = editor
                .html_preview
                .as_ref()
                .map(|preview| {
                    let view = preview.view.read(cx);
                    let away = view
                        .current_page_url()
                        .is_some_and(|url| url != preview.entry_url);
                    (view.can_go_back_page(), away)
                })
                .unwrap_or((false, false));
            #[cfg(not(target_os = "windows"))]
            let (html_can_go_back, html_away_from_entry) = (false, false);
            (
                split_preview,
                html_preview_active,
                is_table && editor.show_table_preview,
                editor.show_svg_source,
                editor.image.clone(),
                editor.error.clone(),
                editor.error_too_large,
                editor.encoding,
                html_can_go_back,
                html_away_from_entry,
            )
        };
        let preview = !split_preview
            && (html_preview_active
                || table_preview_active
                || (is_markdown && self.state.markdown_preview)
                || (is_svg && !show_svg_source));
        let body = if split_preview {
            let half_width = (panel_width * 0.5).max(200.0);
            let left_editor = self.render_file_editor_body(
                &relative_path,
                &editor_state,
                half_width,
                writable,
                window,
                cx,
            );
            let right_preview = if is_html {
                #[cfg(target_os = "windows")]
                let html = self.render_file_html_preview_body(
                    &relative_path,
                    half_width,
                    false,
                    window,
                    cx,
                );
                #[cfg(not(target_os = "windows"))]
                let html = div();
                html
            } else if is_svg {
                let img = image.unwrap_or_else(|| svg_preview(editor_state.read(cx).content()));
                let viewer = self.ensure_inline_image_viewer(&relative_path, img, true, cx);
                div().flex_1().min_h_0().min_w_0().child(viewer)
            } else if is_table {
                self.render_delimited_table_preview(
                    &relative_path,
                    &editor_state,
                    half_width,
                    false,
                    window,
                    cx,
                )
            } else {
                self.render_file_markdown_preview(
                    &relative_path,
                    &editor_state,
                    half_width,
                    false,
                    window,
                    cx,
                )
            };
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .flex()
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .flex()
                        .border_r_1()
                        .border_color(theme.border)
                        .child(left_editor),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .flex()
                        .child(right_preview),
                )
        } else if html_preview_active {
            #[cfg(target_os = "windows")]
            let html = self.render_file_html_preview_body(
                &relative_path,
                panel_width,
                is_html,
                window,
                cx,
            );
            #[cfg(not(target_os = "windows"))]
            let html = self.render_file_editor_body(
                &relative_path,
                &editor_state,
                panel_width,
                writable,
                window,
                cx,
            );
            html
        } else if let Some(error) = error {
            self.render_file_error_placeholder(&relative_path, &error, error_too_large, cx)
        } else if let Some(image) = image.filter(|_| !show_svg_source) {
            let viewer = self.ensure_inline_image_viewer(&relative_path, image, is_svg, cx);
            div().flex_1().min_h_0().min_w_0().child(viewer)
        } else if table_preview_active {
            self.render_delimited_table_preview(
                &relative_path,
                &editor_state,
                panel_width,
                true,
                window,
                cx,
            )
        } else if is_markdown && preview {
            self.render_file_markdown_preview(
                &relative_path,
                &editor_state,
                panel_width,
                true,
                window,
                cx,
            )
        } else {
            self.render_file_editor_body(
                &relative_path,
                &editor_state,
                panel_width,
                writable,
                window,
                cx,
            )
        };
        let preview_toggle = (is_markdown || is_svg || is_html || is_table).then(|| {
            let path = relative_path.clone();
            let toggle = move |this: &mut Self, cx: &mut Context<Self>| {
                let was_split = this
                    .right_panel_file_editors
                    .get_mut(&path)
                    .map(|editor| std::mem::replace(&mut editor.split_preview, false))
                    .unwrap_or(false);
                #[cfg(target_os = "windows")]
                if is_html {
                    if was_split {
                        if let Some(editor) = this.right_panel_file_editors.get_mut(&path) {
                            editor.show_html_preview = true;
                        }
                        this.sync_html_preview_document(&path, cx);
                        cx.notify();
                    } else {
                        this.toggle_html_preview(&path, cx);
                    }
                    this.refresh_file_search_for_preview_toggle(cx);
                    return;
                }
                if is_table {
                    if let Some(editor) = this.right_panel_file_editors.get_mut(&path) {
                        editor.show_table_preview = if was_split {
                            true
                        } else {
                            !editor.show_table_preview
                        };
                        this.refresh_file_search_for_preview_toggle(cx);
                        cx.notify();
                    }
                    return;
                }
                if is_svg {
                    if let Some(editor) = this.right_panel_file_editors.get_mut(&path) {
                        editor.show_svg_source = if was_split {
                            false
                        } else {
                            !editor.show_svg_source
                        };
                        if !editor.show_svg_source {
                            let img = svg_preview(editor.state.read(cx).content());
                            editor.image = Some(img.clone());
                            if let Some(viewer) = &editor.image_view {
                                let source = gpui::ImageSource::from(img);
                                viewer.update(cx, |v, cx| v.set_source(source, cx));
                            }
                        }
                        this.refresh_file_search_for_preview_toggle(cx);
                        cx.notify();
                    }
                } else if was_split {
                    this.state.markdown_preview = true;
                    this.refresh_file_search_for_preview_toggle(cx);
                    this.save();
                    cx.notify();
                } else {
                    this.toggle_markdown_preview(cx);
                }
            };
            let click = toggle.clone();
            let focus = self.transcript_control_focus("file-markdown-preview-toggle", cx);
            let (icon_path, label) = if preview {
                ("icons/pencil.svg", tr!("files.edit_markdown_source"))
            } else if is_svg {
                ("icons/eye.svg", tr!("files.preview_image"))
            } else if is_html {
                ("icons/eye.svg", tr!("files.preview_html"))
            } else if is_table {
                ("icons/list.svg", tr!("files.preview_table"))
            } else {
                ("icons/eye.svg", tr!("files.preview_markdown"))
            };
            div()
                .id("file-markdown-preview-toggle")
                .track_focus(&focus)
                .tab_index(0)
                .size(px(26.0))
                .rounded(px(7.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_default()
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .hover(|style| style.bg(theme.overlay))
                .child(icon(icon_path, 12.0, theme.text_tertiary))
                .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| click(this, cx)))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        toggle(this, cx);
                        cx.stop_propagation();
                    }
                }))
        });

        let split_toggle = supports_split.then(|| {
            let path = relative_path.clone();
            let focus = self.transcript_control_focus("file-split-preview-toggle", cx);
            div()
                .id("file-split-preview-toggle")
                .track_focus(&focus)
                .tab_index(0)
                .size(px(26.0))
                .rounded(px(7.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_default()
                .when(split_preview, |s| s.bg(theme.overlay_strong))
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .hover(|style| style.bg(theme.overlay))
                .child(icon(
                    "icons/split.svg",
                    12.0,
                    if split_preview {
                        theme.text
                    } else {
                        theme.text_tertiary
                    },
                ))
                .tooltip(|window, cx| Tooltip::new(tr!("files.split_preview")).build(window, cx))
                .on_activation(cx, move |this, _, cx| {
                    let mut entering_split = false;
                    if let Some(editor) = this.right_panel_file_editors.get_mut(&path) {
                        editor.split_preview = !editor.split_preview;
                        entering_split = editor.split_preview;
                        if entering_split && is_svg {
                            let img = svg_preview(editor.state.read(cx).content());
                            editor.image = Some(img.clone());
                            if let Some(viewer) = &editor.image_view {
                                let source = gpui::ImageSource::from(img);
                                viewer.update(cx, |v, cx| v.set_source(source, cx));
                            }
                        }
                    }
                    if entering_split {
                        if this.right_panel_width < 760.0 {
                            this.right_panel_width = 760.0;
                        }
                        #[cfg(target_os = "windows")]
                        if is_html {
                            this.sync_html_preview_document(&path, cx);
                        }
                    }
                    this.refresh_file_search_for_preview_toggle(cx);
                    cx.notify();
                })
        });

        #[cfg(target_os = "windows")]
        let html_back = (is_html && html_preview_active && html_can_go_back).then(|| {
            let path = relative_path.clone();
            let focus = self.transcript_control_focus("file-html-preview-back", cx);
            div()
                .id("file-html-preview-back")
                .track_focus(&focus)
                .tab_index(0)
                .size(px(26.0))
                .rounded(px(7.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_default()
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .hover(|style| style.bg(theme.overlay))
                .child(icon("icons/arrow-left.svg", 12.0, theme.text_tertiary))
                .tooltip(|window, cx| {
                    Tooltip::new(tr!("files.html_preview_back")).build(window, cx)
                })
                .on_activation(cx, move |this, _, cx| {
                    this.go_back_html_preview(&path, cx);
                })
        });
        #[cfg(not(target_os = "windows"))]
        let html_back: Option<Div> = None;

        #[cfg(target_os = "windows")]
        let html_home = (is_html && html_preview_active && html_away_from_entry).then(|| {
            let path = relative_path.clone();
            let focus = self.transcript_control_focus("file-html-preview-home", cx);
            div()
                .id("file-html-preview-home")
                .track_focus(&focus)
                .tab_index(0)
                .size(px(26.0))
                .rounded(px(7.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_default()
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .hover(|style| style.bg(theme.overlay))
                .child(icon("icons/rewind.svg", 12.0, theme.text_tertiary))
                .tooltip(|window, cx| {
                    Tooltip::new(tr!("files.html_preview_home")).build(window, cx)
                })
                .on_activation(cx, move |this, _, cx| {
                    this.reset_html_preview_home(&path, cx);
                })
        });
        #[cfg(not(target_os = "windows"))]
        let html_home: Option<Div> = None;

        #[cfg(target_os = "windows")]
        let html_refresh = ((is_html || is_pdf) && html_preview_active).then(|| {
            let path = relative_path.clone();
            let focus = self.transcript_control_focus("file-html-preview-refresh", cx);
            div()
                .id("file-html-preview-refresh")
                .track_focus(&focus)
                .tab_index(0)
                .size(px(26.0))
                .rounded(px(7.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_default()
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .hover(|style| style.bg(theme.overlay))
                .child(icon("icons/rotate-cw.svg", 12.0, theme.text_tertiary))
                .tooltip(|window, cx| {
                    Tooltip::new(tr!("files.refresh_html_preview")).build(window, cx)
                })
                .on_activation(cx, move |this, _, cx| {
                    this.refresh_html_preview(&path, cx);
                })
        });
        #[cfg(not(target_os = "windows"))]
        let html_refresh: Option<Div> = None;

        #[cfg(target_os = "windows")]
        let html_devtools = (is_html && html_preview_active).then(|| {
            let path = relative_path.clone();
            let focus = self.transcript_control_focus("file-html-preview-devtools", cx);
            div()
                .id("file-html-preview-devtools")
                .track_focus(&focus)
                .tab_index(0)
                .size(px(26.0))
                .rounded(px(7.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_default()
                .focus_visible(|style| style.border_1().border_color(theme.accent))
                .hover(|style| style.bg(theme.overlay))
                .child(icon("icons/wrench.svg", 12.0, theme.text_tertiary))
                .tooltip(|window, cx| {
                    Tooltip::new(tr!("files.html_preview_devtools")).build(window, cx)
                })
                .on_activation(cx, move |this, _, cx| {
                    this.open_html_preview_devtools(&path, cx);
                })
        });
        #[cfg(not(target_os = "windows"))]
        let html_devtools: Option<Div> = None;

        let encoding_badge = (writable && !preview).then(|| {
            div()
                .flex_none()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(theme.overlay)
                .text_size(sp(11.0))
                .text_color(theme.text_tertiary)
                .child(encoding_label(encoding))
        });

        let conflict_banner = self
            .right_panel_file_editors
            .get(&relative_path)
            .filter(|e| e.conflict.is_some())
            .map(|_| {
                let path = relative_path.clone();
                let focus = self.transcript_control_focus("review-save-conflict", cx);
                div()
                    .id("review-save-conflict")
                    .track_focus(&focus)
                    .tab_index(0)
                    .flex_none()
                    .px(px(12.))
                    .py(px(6.))
                    .text_size(sp(12.))
                    .bg(theme.warning.opacity(0.1))
                    .text_color(theme.text)
                    .cursor_pointer()
                    .focus_visible(|s| s.border_1().border_color(theme.accent))
                    .hover(|s| s.bg(theme.warning.opacity(0.2)))
                    .child(tr!("files.review_conflict"))
                    .on_activation(cx, move |this, window, cx| {
                        this.review_save_conflict(path.clone(), window, cx)
                    })
            });
        let reference =
            self.reference_menu(reference::Source::File(relative_path.clone(), !preview), cx);
        let editor = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(PANEL_TOOLBAR_HEIGHT))
                    .flex_none()
                    .px(px(16.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(file_icon(file_icon_for_path(&relative_path), 13.0))
                    .child(
                        div()
                            .id("workspace-file-drag")
                            .when_some(self.selected_workspace_path(), |el, root| {
                                let drag = crate::terminal::WorkspaceFileDrag {
                                    daemon: self.selected_daemon().clone(),
                                    path: join_workspace_path(root, &relative_path),
                                };
                                el.on_drag(drag, |file, _, _, cx| cx.new(|_| file.clone()))
                            })
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(sp(12.5))
                            .text_color(theme.text_secondary)
                            .child(relative_path.clone()),
                    )
                    .child(reference)
                    .children(encoding_badge)
                    .children(html_back)
                    .children(html_home)
                    .children(split_toggle)
                    .children(preview_toggle)
                    .children(html_refresh)
                    .children(html_devtools),
            )
            .children(conflict_banner)
            .child(body);

        div().flex_1().min_h_0().min_w_0().flex().child(editor)
    }

    fn ensure_right_panel_file_editor(
        &mut self,
        relative_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<TextInput>, bool, bool) {
        if let Some(editor) = self.right_panel_file_editors.get(relative_path) {
            return (editor.state.clone(), editor.writable, editor.dirty);
        }

        // Reached from `render`, so the file cannot be read here. The editor
        // starts empty and locked, and `read_right_panel_file_into_editor`
        // fills it in from the background executor a frame or two later.
        let language = file_highlighter_language(relative_path);
        let state = cx.new(|cx| {
            TextInput::new(window, cx)
                .multi_line()
                .syntax(Some(language))
                .read_only(true)
        });

        let pending_goto = self
            .right_panel_pending_goto
            .as_ref()
            .filter(|(path, _)| path == relative_path)
            .map(|(_, location)| *location);
        if pending_goto.is_some() {
            self.right_panel_pending_goto = None;
        }
        self.right_panel_file_editors.insert(
            relative_path.to_owned(),
            RightPanelFileEditor {
                scroll_handle: ScrollHandle::new(),
                scrollbar: ScrollbarState::new(),
                markdown_preview: None,
                csv_preview: None,
                image: None,
                image_view: None,
                show_svg_source: pending_goto.is_some()
                    && markdown_images::image_format_for_name(relative_path)
                        == Some(gpui::ImageFormat::Svg),
                show_table_preview: false,
                split_preview: false,
                live_preview_epoch: 0,
                #[cfg(target_os = "windows")]
                show_html_preview: html_preview::is_pdf_file(relative_path),
                #[cfg(target_os = "windows")]
                html_preview: None,
                error: None,
                error_too_large: false,
                large_file_preview: None,
                state: state.clone(),
                disk_content: String::new(),
                encoding: waku_client::workspace::TextFileEncoding::Utf8,
                writable: false,
                dirty: false,
                reading: false,
                read_epoch: 0,
                pending_goto,
                conflict: None,
            },
        );

        cx.subscribe(
            &state,
            move |this: &mut Self, state, event: &InputEvent, cx| {
                if !matches!(event, InputEvent::Edited | InputEvent::Focus) {
                    return;
                }
                // Renames move the editor without replacing its input. The old
                // path may already belong to a different file or workspace.
                let editor_id = state.entity_id();
                let Some((subscribed_path, editor)) = this
                    .right_panel_file_editors
                    .iter_mut()
                    .find(|(_, editor)| editor.state.entity_id() == editor_id)
                else {
                    return;
                };
                if matches!(event, InputEvent::Focus) {
                    let path = subscribed_path.clone();
                    this.reload_right_panel_file_if_clean(&path, cx);
                    return;
                }
                let value = state.read(cx).content();
                let mut debounce_live: Option<u64> = None;
                let dirty = editor.writable && value != editor.disk_content;
                if editor.dirty != dirty {
                    editor.dirty = dirty;
                    cx.notify();
                }
                if editor.split_preview {
                    let is_svg = markdown_images::image_format_for_name(subscribed_path)
                        == Some(gpui::ImageFormat::Svg);
                    #[cfg(target_os = "windows")]
                    let is_html = html_preview::is_html_file(subscribed_path);
                    #[cfg(not(target_os = "windows"))]
                    let is_html = false;
                    if is_svg || is_html {
                        editor.live_preview_epoch = editor.live_preview_epoch.wrapping_add(1);
                        debounce_live = Some(editor.live_preview_epoch);
                    } else {
                        // Markdown and CSV split previews read content_shared on render.
                        cx.notify();
                    }
                }
                if let Some(epoch) = debounce_live {
                    let path = subscribed_path.clone();
                    cx.spawn(async move |weak, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(180))
                            .await;
                        weak.update(cx, |this, cx| {
                            let is_svg = markdown_images::image_format_for_name(&path)
                                == Some(gpui::ImageFormat::Svg);
                            #[cfg(target_os = "windows")]
                            let mut sync_html = false;
                            if let Some(editor) = this.right_panel_file_editors.get_mut(&path)
                                && editor.state.entity_id() == editor_id
                                && editor.split_preview
                                && editor.live_preview_epoch == epoch
                            {
                                if is_svg {
                                    let text = editor.state.read(cx).content();
                                    if is_valid_svg_xml(text) {
                                        let img = svg_preview(text);
                                        editor.image = Some(img.clone());
                                        if let Some(viewer) = &editor.image_view {
                                            let source = gpui::ImageSource::from(img);
                                            viewer.update(cx, |v, cx| v.set_source(source, cx));
                                        }
                                        cx.notify();
                                    }
                                }
                                #[cfg(target_os = "windows")]
                                if html_preview::is_html_file(&path)
                                    && editor.html_preview.is_some()
                                {
                                    sync_html = true;
                                }
                            }
                            #[cfg(target_os = "windows")]
                            if sync_html {
                                this.sync_html_preview_document(&path, cx);
                            }
                        })
                        .ok();
                    })
                    .detach();
                }
                // Any content change — typing, a replace, a reload from disk —
                // moves the text out from under an open find's match list.
                let path = subscribed_path.clone();
                this.refresh_file_search_for_edit(&path, cx);
            },
        )
        .detach();

        self.read_right_panel_file_into_editor(relative_path.to_owned(), cx);
        (state, false, false)
    }

    /// Reads a file into its editor off the UI thread.
    ///
    /// The editor keeps its current contents until the read lands.
    ///
    /// The result is applied only if the same session is still selected and the
    /// editor is still the one that asked, so a read started before a project
    /// or session switch cannot write another workspace's text into the view.
    fn read_right_panel_file_into_editor(&mut self, relative_path: String, cx: &mut Context<Self>) {
        let project_path = self
            .selected_workspace_path()
            .map(std::path::Path::to_path_buf);
        let Some(project_path) = project_path else {
            // Nothing to read from. Say so in the editor rather than leaving it
            // looking like an empty file.
            if let Some(editor) = self.right_panel_file_editors.get_mut(&relative_path) {
                editor.reading = false;
                editor.disk_content = tr!("files.no_project_is_open");
                editor.writable = false;
                let state = editor.state.clone();
                let content = editor.disk_content.clone();
                state.update(cx, |state, cx| state.set_content(content, cx));
            }
            return;
        };
        let Some(editor) = self.right_panel_file_editors.get_mut(&relative_path) else {
            return;
        };
        // A second asker would only duplicate the read and race to apply it.
        if editor.reading {
            return;
        }
        editor.reading = true;
        editor.read_epoch += 1;
        let epoch = editor.read_epoch;
        let editor_id = editor.state.entity_id();
        let workspace = waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());

        cx.spawn(async move |waku, cx| {
            let read = cx
                .background_executor()
                .spawn({
                    let project_path = project_path.clone();
                    let relative_path = relative_path.clone();
                    async move { read_right_panel_file(&workspace, &project_path, &relative_path) }
                })
                .await;
            waku.update(cx, |waku, cx| {
                if waku
                    .right_panel_file_editors
                    .get(&relative_path)
                    .is_none_or(|editor| editor.state.entity_id() != editor_id)
                {
                    return;
                }
                if waku
                    .selected_workspace_path()
                    .is_none_or(|path| path != project_path)
                {
                    // The editor moved into another session's stored state, or
                    // the project changed. Clear the flag so a later reload can
                    // ask again, and drop the text.
                    if let Some(editor) = waku.right_panel_file_editors.get_mut(&relative_path) {
                        editor.reading = false;
                    }
                    return;
                }
                let (content, writable, image, encoding, error, error_too_large) = match read {
                    PanelFile::Text(text, image, encoding) => {
                        (text, true, image, encoding, None, false)
                    }
                    PanelFile::Image(image) => (
                        String::new(),
                        false,
                        Some(image),
                        waku_client::workspace::TextFileEncoding::Utf8,
                        None,
                        false,
                    ),
                    #[cfg(target_os = "windows")]
                    PanelFile::Pdf => (
                        String::new(),
                        false,
                        None,
                        waku_client::workspace::TextFileEncoding::Utf8,
                        None,
                        false,
                    ),
                    PanelFile::Error { message, too_large } => (
                        String::new(),
                        false,
                        None,
                        waku_client::workspace::TextFileEncoding::Utf8,
                        Some(message),
                        too_large,
                    ),
                };
                let Some(editor) = waku.right_panel_file_editors.get_mut(&relative_path) else {
                    return;
                };
                // A save landed while the read was in flight, so this text
                // describes the file as it was before that save.
                if editor.read_epoch != epoch {
                    return;
                }
                editor.reading = false;
                // An edit landed while the read was in flight; the user's text
                // wins over the copy on disk.
                if editor.dirty {
                    return;
                }
                // Preserve an explicit large-file head/tail slice preview when
                // a background clean-reload re-encounters the 8 MiB limit.
                if error_too_large && editor.large_file_preview.is_some() {
                    return;
                }
                if editor.disk_content == content
                    && editor.encoding == encoding
                    && editor.writable == writable
                    && editor.error == error
                    && editor.error_too_large == error_too_large
                    && editor.image.as_ref().map(|i| i.id()) == image.as_ref().map(|i| i.id())
                {
                    return;
                }
                editor.show_svg_source &= writable && image.is_some();
                if let (Some(viewer), Some(new_image)) = (&editor.image_view, &image) {
                    let source = gpui::ImageSource::from(new_image.clone());
                    viewer.update(cx, |v, cx| v.set_source(source, cx));
                } else if image.is_none() {
                    editor.image_view = None;
                }
                editor.image = image;
                editor.error = error;
                editor.error_too_large = error_too_large;
                editor.large_file_preview = None;
                editor.disk_content = content.clone();
                editor.encoding = encoding;
                editor.writable = writable;
                editor.dirty = false;
                editor.conflict = None;
                let pending_goto = editor.pending_goto;
                let state = editor.state.clone();
                #[cfg(target_os = "windows")]
                let should_sync_html = (editor.show_html_preview || editor.split_preview)
                    && editor.html_preview.is_some();
                state.update(cx, |state, cx| {
                    state.set_read_only(!writable);
                    state.set_content(content, cx);
                    if let Some((line, column)) = pending_goto {
                        let range = state.line_column_range(line, column);
                        state.select_range(range, cx);
                    }
                });
                #[cfg(target_os = "windows")]
                if should_sync_html {
                    waku.sync_html_preview_document(&relative_path, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The editor body: a line-number gutter beside soft-wrapped text.
    ///
    /// The gutter is *painted*, not laid out — one canvas that shapes only the
    /// numbers currently on screen, the way Zed's editor element does. A div per
    /// line would put one layout node per line of the file in every frame, which
    /// is what made large files crawl.
    ///
    /// Row heights come from the text's measured layout rather than a nominal
    /// line height, so a soft-wrapped line still gets exactly one number and the
    /// two columns cannot drift apart down a long file.
    fn render_file_editor_body(
        &mut self,
        relative_path: &str,
        editor_state: &Entity<TextInput>,
        pane_width: f32,
        writable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        const GUTTER_PAD_RIGHT: f32 = 8.0;
        const CONTENT_PAD_TOP: f32 = 6.0;

        let text_size = self.state.code_font_size;
        let line_height = (text_size * 1.5).round();

        // An open find bar follows whichever file this body is showing; a
        // cheap comparison every frame, one recompute on the frame after the
        // visible file actually changes.
        self.sync_file_search_target(relative_path, cx);
        let find_bar = self.render_file_search_bar(pane_width, writable, window, cx);
        if self
            .right_panel_file_editors
            .get(relative_path)
            .is_some_and(|editor| !editor.reading && editor.pending_goto.is_some())
        {
            let target_path = relative_path.to_owned();
            let weak = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    let Some((state, location)) = this
                        .right_panel_file_editors
                        .get_mut(&target_path)
                        .filter(|editor| !editor.reading)
                        .and_then(|editor| {
                            Some((editor.state.clone(), editor.pending_goto.take()?))
                        })
                    else {
                        return;
                    };
                    let range = state.read(cx).line_column_range(location.0, location.1);
                    state.update(cx, |state, cx| state.select_range(range.clone(), cx));
                    this.reveal_file_search_match(&state, range.start, cx);
                    cx.notify();
                });
            });
        }

        let theme = Theme::current(cx);
        let field = editor_state.read(cx);
        let line_count = field.content().split('\n').count().max(1);
        let heights = field.wrapped_line_heights();
        // A mono digit advances ~0.6em, so the gutter tracks the font size.
        let digit_width = (text_size * 0.6).ceil();
        let gutter_width = 20.0 + digit_width * (line_count.to_string().len() as f32);
        let content_height = if heights.is_empty() {
            px(line_height) * line_count as f32
        } else {
            heights.iter().fold(Pixels::ZERO, |total, h| total + *h)
        };

        let (scroll_handle, scrollbar, large_file_preview) = {
            let editor = &self.right_panel_file_editors[relative_path];
            (
                editor.scroll_handle.clone(),
                editor.scrollbar.clone(),
                editor.large_file_preview,
            )
        };
        let large_file_banner = large_file_preview.map(|info| {
            let shown_kb = (info.shown_bytes / 1024).max(1);
            let total_label = format_byte_size(info.total_bytes);
            let text = match info.slice {
                LargeFileSlice::Head => tr!(
                    "files.large_file_banner_head",
                    shown = shown_kb,
                    total = total_label
                ),
                LargeFileSlice::Tail => tr!(
                    "files.large_file_banner_tail",
                    shown = shown_kb,
                    total = total_label
                ),
            };
            let next_slice = match info.slice {
                LargeFileSlice::Head => LargeFileSlice::Tail,
                LargeFileSlice::Tail => LargeFileSlice::Head,
            };
            let switch_label = match info.slice {
                LargeFileSlice::Head => tr!("files.large_file_switch_tail"),
                LargeFileSlice::Tail => tr!("files.large_file_switch_head"),
            };
            let switch_path = relative_path.to_owned();
            let switch_focus = self.transcript_control_focus("large-file-switch", cx);
            let reload_path = relative_path.to_owned();
            let reload_slice = info.slice;
            let reload_focus = self.transcript_control_focus("large-file-reload", cx);
            div()
                .flex_none()
                .px(px(12.0))
                .py(px(5.0))
                .bg(theme.overlay)
                .border_b_1()
                .border_color(theme.border)
                .font_family(".SystemUIFont")
                .text_size(sp(11.5))
                .text_color(theme.text_secondary)
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_1().min_w_0().truncate().child(text))
                .child(
                    div()
                        .id("large-file-switch")
                        .track_focus(&switch_focus)
                        .tab_index(0)
                        .flex_none()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(theme.surface)
                        .border_1()
                        .border_color(theme.border)
                        .text_color(theme.text)
                        .cursor_default()
                        .hover(|s| s.bg(theme.overlay_strong))
                        .focus_visible(|s| s.border_color(theme.accent))
                        .child(switch_label)
                        .on_activation(cx, move |this, _, cx| {
                            this.load_large_file_preview(switch_path.clone(), next_slice, cx);
                        }),
                )
                .child(
                    div()
                        .id("large-file-reload")
                        .track_focus(&reload_focus)
                        .tab_index(0)
                        .flex_none()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(theme.surface)
                        .border_1()
                        .border_color(theme.border)
                        .text_color(theme.text)
                        .cursor_default()
                        .hover(|s| s.bg(theme.overlay_strong))
                        .focus_visible(|s| s.border_color(theme.accent))
                        .child(tr!("common.refresh"))
                        .on_activation(cx, move |this, _, cx| {
                            this.load_large_file_preview(reload_path.clone(), reload_slice, cx);
                        }),
                )
        });

        let viewport = scroll_handle.clone();
        let number_color = theme.text_ghost;
        let gutter = canvas(
            |_, _, _| (),
            move |bounds: gpui::Bounds<Pixels>, _, window: &mut Window, cx: &mut App| {
                let visible = viewport.bounds();
                let mut y = bounds.origin.y;
                for number in 1..=line_count {
                    let height = heights
                        .get(number - 1)
                        .copied()
                        .unwrap_or_else(|| px(line_height));
                    // Everything below the viewport is unreachable from here on.
                    if y > visible.bottom() {
                        break;
                    }
                    if y + height >= visible.top() {
                        let text = SharedString::from(number.to_string());
                        let run = gpui::TextRun {
                            len: text.len(),
                            font: gpui::font(md::render::MONO_FAMILY),
                            color: number_color,
                            ..Default::default()
                        };
                        let line =
                            window
                                .text_system()
                                .shape_line(text, px(text_size), &[run], None);
                        let origin = point(bounds.right() - line.width, y);
                        let _ = line.paint(
                            origin,
                            px(line_height),
                            gpui::TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                    y += height;
                }
            },
        )
        .flex_none()
        .w(px(gutter_width - GUTTER_PAD_RIGHT))
        .h(content_height);

        // The find bar sits in normal flow above the scroll region — Zed's
        // buffer-search arrangement — so an open bar pushes the content and
        // its line-number gutter down instead of covering the first lines.
        div()
            .key_context("FileEditorPane")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme.surface)
            .font_family(md::render::MONO_FAMILY)
            .text_size(px(text_size))
            .line_height(px(line_height))
            .children(large_file_banner)
            .children(find_bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        div()
                            .id(SharedString::from(format!("file-editor-{relative_path}")))
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&scroll_handle)
                            .child(
                                div()
                                    .w_full()
                                    .pt(px(CONTENT_PAD_TOP))
                                    .pb(px(CONTENT_PAD_TOP))
                                    .flex()
                                    .items_start()
                                    .child(gutter)
                                    .child(div().w(px(GUTTER_PAD_RIGHT)).flex_none())
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .pr(px(10.0))
                                            .child(editor_state.clone()),
                                    ),
                            ),
                    )
                    .child(scrollbar::vertical(&scroll_handle, &scrollbar)),
            )
    }

    /// Flips the global markdown source/preview mode and persists it, so the
    /// choice follows the user across files and sessions.
    fn toggle_markdown_preview(&mut self, cx: &mut Context<Self>) {
        self.state.markdown_preview = !self.state.markdown_preview;
        self.refresh_file_search_for_preview_toggle(cx);
        self.save();
        cx.notify();
    }

    /// The rendered-markdown alternative to the editor body, shown while the
    /// global preview toggle or split preview is on. Each file owns its own
    /// cached `MarkdownView` and `ListState`, so switching between Markdown
    /// tabs preserves both parsed layout and scroll position.
    fn render_file_markdown_preview(
        &mut self,
        relative_path: &str,
        editor_state: &Entity<TextInput>,
        pane_width: f32,
        show_find_bar: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if show_find_bar {
            self.sync_file_search_target(relative_path, cx);
        }
        let find_bar = if show_find_bar {
            self.render_file_search_bar(pane_width, false, window, cx)
        } else {
            None
        };

        let theme = Theme::current(cx);
        let palette = MarkdownPalette::from_theme(&theme);
        let content_shared = editor_state.read(cx).content_shared();
        let (text_changed, block_count, view_rc, list_state, scrollbar) = {
            let editor = self
                .right_panel_file_editors
                .get_mut(relative_path)
                .expect("editor ensured before rendering preview");
            let newly_created = editor.markdown_preview.is_none();
            let preview = editor
                .markdown_preview
                .get_or_insert_with(MarkdownPreviewState::new);
            let (text_changed, block_count) = {
                let mut view = preview.view.borrow_mut();
                let text_changed = view.set_shared_text(&content_shared, false);
                (text_changed, view.block_count())
            };
            if newly_created {
                preview.list_state.reset(block_count);
            } else if text_changed || preview.list_state.item_count() != block_count {
                let keep = preview.list_state.logical_scroll_top();
                preview.list_state.reset(block_count);
                if block_count > 0 {
                    preview.list_state.scroll_to(gpui::ListOffset {
                        item_ix: keep.item_ix.min(block_count - 1),
                        offset_in_item: keep.offset_in_item,
                    });
                }
            }
            (
                text_changed,
                block_count,
                preview.view.clone(),
                preview.list_state.clone(),
                preview.scrollbar.clone(),
            )
        };
        if text_changed && show_find_bar {
            self.refresh_file_search_for_edit(relative_path, cx);
        }

        // Links and images resolve the way VS Code's preview resolves them:
        // `#anchor` targets scroll to the matching heading or footnote,
        // relative paths resolve against the document's directory, and
        // everything else falls back to the workspace link handler.
        let base = self.selected_workspace_path().map(|workspace| {
            md::image_path::ImageBase::document(&workspace.to_string_lossy(), relative_path)
        });
        let link_handler: md::render::LinkHandler = {
            let owner = cx.entity().downgrade();
            let view_rc = view_rc.clone();
            let list_for_anchor = list_state.clone();
            let base = base.clone();
            let fallback = self.markdown_link_handler.clone();
            Rc::new(move |target, window, cx| {
                let trimmed = target.trim();
                if trimmed.starts_with('#') {
                    let anchor_block = view_rc.borrow().anchor_block_index(trimmed);
                    if let Some(item_ix) = anchor_block {
                        let _ = owner.update(cx, |_, cx| {
                            list_for_anchor.scroll_to(gpui::ListOffset {
                                item_ix,
                                offset_in_item: px(0.0),
                            });
                            cx.notify();
                        });
                    }
                    return;
                }
                let resolved = base
                    .as_ref()
                    .and_then(|base| md::image_path::resolve_relative_link(base, target));
                let handled = resolved.and_then(|resolved| {
                    owner.upgrade().map(|owner| {
                        owner.update(cx, |this, cx| this.open_transcript_link(&resolved, cx))
                    })
                });
                if !handled.unwrap_or(false) {
                    fallback(target, window, cx);
                }
            })
        };

        let row_id: Rc<str> = Rc::from(format!("file-preview-{relative_path}"));
        let metrics = MarkdownMetrics::document(self.state.ui_font_size, self.state.code_font_size);
        let content_width = (pane_width - 32.0).max(200.0);
        let selection = self.file_preview_selection.clone();
        let search = show_find_bar
            .then(|| self.markdown_search_highlights(relative_path))
            .flatten();
        let math_enabled = self.state.render_math;
        let math_menu = self.menu_handle("file-preview-math", cx);
        let image_handler = Self::image_preview_handler(cx);
        let loader = self
            .selected_workspace_path()
            .and_then(|_| self.markdown_image_loader(&self.selected_host_key()));
        let text_color = theme.text;
        let menu_for_row = math_menu.clone();

        let blocks_list = gpui::list(list_state.clone(), move |ix, _, _| {
            let view = view_rc.borrow();
            let mut ctx = MarkdownCtx::new(row_id.clone(), &palette, metrics, selection.clone())
                .with_content_width(content_width)
                .with_math_enabled(math_enabled)
                .with_context_menu(menu_for_row.clone())
                .with_image_handler(image_handler.clone())
                .with_link_handler(link_handler.clone());
            if let Some(highlights) = &search {
                ctx = ctx.with_search_highlights(highlights.clone());
            }
            if let (Some(base), Some(loader)) = (&base, &loader) {
                ctx = ctx.with_images(base.clone(), loader.clone());
            }
            let Some(block) = view.render_top_block(ix, &ctx) else {
                return div().into_any_element();
            };
            div()
                .w_full()
                .min_w_0()
                .px(px(16.0))
                .when(ix == 0, |el| el.pt(px(14.0)))
                .when(ix + 1 == block_count, |el| el.pb(px(24.0)))
                .text_color(text_color)
                .child(block)
                .into_any_element()
        })
        .size_full();

        let list_body: AnyElement = if math_enabled {
            context_menu(
                div().size_full().child(blocks_list),
                SharedString::from(format!("file-preview-math-{relative_path}")),
                &math_menu,
                |_| Vec::new(),
            )
        } else {
            blocks_list.into_any_element()
        };

        let selection_input = {
            let selection = self.file_preview_selection.clone();
            canvas(
                |_, _, _| (),
                move |_, _, window, _| md::render::install_selection_input(window, &selection),
            )
            .absolute()
            .w(px(0.0))
            .h(px(0.0))
        };

        let focus = self.transcript_control_focus("markdown-preview-body", cx);
        let focus_click = focus.clone();
        let key_list = list_state.clone();
        div()
            .key_context("FileEditorPane")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme.surface)
            .children(find_bar)
            .child(
                div()
                    .id("markdown-preview-body")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .track_focus(&focus)
                    .tab_index(0)
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        window.focus(&focus_click, cx);
                    })
                    .on_key_down(cx.listener(move |_, event: &KeyDownEvent, _, cx| {
                        let page = f32::from(key_list.viewport_bounds().size.height).max(240.0);
                        match event.keystroke.key.as_str() {
                            "up" => key_list.scroll_by(px(-48.0)),
                            "down" => key_list.scroll_by(px(48.0)),
                            "pageup" => key_list.scroll_by(px(-page * 0.85)),
                            "space" if event.keystroke.modifiers.shift => {
                                key_list.scroll_by(px(-page * 0.85))
                            }
                            "pagedown" | "space" => key_list.scroll_by(px(page * 0.85)),
                            "home" => key_list.scroll_to(gpui::ListOffset {
                                item_ix: 0,
                                offset_in_item: px(0.0),
                            }),
                            "end" => key_list.scroll_to_end(),
                            _ => return,
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    // Painted before the virtualized list, so the frame's
                    // selection registry holds exactly this frame's elements.
                    .child(md::render::frame_reset(self.file_preview_selection.clone()))
                    .child(list_body)
                    .child(selection_input)
                    .child(scrollbar::vertical(&list_state, &scrollbar)),
            )
    }

    /// Picks up an external edit to a file the user has not modified here.
    ///
    /// Reaches the filesystem, so it queues a background read rather than
    /// blocking; the editor keeps showing its current text until that lands.
    pub(super) fn reload_right_panel_file_if_clean(
        &mut self,
        relative_path: &str,
        cx: &mut Context<Self>,
    ) {
        if self
            .right_panel_file_editors
            .get(relative_path)
            .is_none_or(|editor| editor.dirty)
        {
            return;
        }
        self.read_right_panel_file_into_editor(relative_path.to_owned(), cx);
    }

    pub(super) fn reload_clean_right_panel_file_editors(&mut self, cx: &mut Context<Self>) {
        let paths = self
            .right_panel_file_editors
            .iter()
            .filter(|(_, editor)| !editor.dirty)
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        for path in paths {
            self.reload_right_panel_file_if_clean(&path, cx);
        }
    }

    pub(super) fn save_right_panel_file_action(
        &mut self,
        _: &SaveFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(relative_path) = self.visible_right_panel_file_path() else {
            return;
        };
        let Some(editor) = self.right_panel_file_editors.get(&relative_path) else {
            return;
        };
        if !editor.writable {
            self.show_toast(if editor.reading {
                tr!("files.could_not_save_opening", path = relative_path)
            } else {
                tr!("files.could_not_save_read_only", path = relative_path)
            });
            cx.notify();
            return;
        }

        if editor.conflict.is_some() {
            self.review_save_conflict(relative_path, window, cx);
            return;
        }
        let expected = waku_client::workspace::text_fingerprint(&editor.disk_content);
        self.save_file_checked(relative_path, expected, cx);
    }

    fn save_file_checked(
        &mut self,
        relative_path: String,
        expected: String,
        cx: &mut Context<Self>,
    ) {
        let Some(project_path) = self.selected_workspace_path().map(Path::to_path_buf) else {
            return;
        };
        let Some(editor) = self.right_panel_file_editors.get_mut(&relative_path) else {
            return;
        };
        let editor_id = editor.state.entity_id();
        let content = editor.state.read(cx).content().to_owned();
        let encoding = editor.encoding;
        editor.reading = false;
        editor.read_epoch += 1;
        let epoch = editor.read_epoch;
        let workspace = waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let project_path = project_path.clone();
                    let relative_path = relative_path.clone();
                    let content = content.clone();
                    async move {
                        match workspace.request(waku_client::WorkspaceOperation::WriteTextFile {
                            root: project_path.clone(),
                            relative_path: PathBuf::from(&relative_path),
                            content,
                            expected_fingerprint: Some(expected),
                            encoding,
                        }) {
                            Ok(waku_client::WorkspaceResult::Ack) => Ok(None),
                            Ok(_) => anyhow::bail!("the daemon returned an invalid file response"),
                            Err(error)
                                if error
                                    .to_string()
                                    .contains(waku_client::workspace::TEXT_FILE_CONFLICT_ERROR) =>
                            {
                                conflict::SaveConflict::read(
                                    &workspace,
                                    project_path,
                                    relative_path.into(),
                                )
                                .map(Some)
                            }
                            Err(error) => Err(error),
                        }
                    }
                })
                .await;
            let _ = waku.update(cx, |waku, cx| {
                if waku
                    .selected_workspace_path()
                    .is_none_or(|path| path != project_path)
                {
                    return;
                }
                if waku
                    .right_panel_file_editors
                    .get(&relative_path)
                    .is_none_or(|editor| {
                        editor.state.entity_id() != editor_id || editor.read_epoch != epoch
                    })
                {
                    return;
                }
                match result {
                    Ok(None) => {
                        #[cfg(target_os = "windows")]
                        let mut sync_html = false;
                        if let Some(editor) = waku.right_panel_file_editors.get_mut(&relative_path)
                            && editor.read_epoch == epoch
                        {
                            let current = editor.state.read(cx).content();
                            editor.disk_content = content.clone();
                            editor.dirty = current != content;
                            editor.conflict = None;
                            #[cfg(target_os = "windows")]
                            {
                                sync_html = (editor.show_html_preview || editor.split_preview)
                                    && editor.html_preview.is_some();
                            }
                        }
                        #[cfg(target_os = "windows")]
                        if sync_html {
                            waku.sync_html_preview_document(&relative_path, cx);
                        }
                    }
                    Ok(Some(conflict)) => {
                        if let Some(editor) = waku.right_panel_file_editors.get_mut(&relative_path)
                        {
                            editor.conflict = Some(conflict);
                        }
                        waku.show_toast(tr!("files.save_conflict", path = relative_path));
                    }
                    Err(error) => {
                        waku.show_toast(tr!(
                            "files.could_not_save",
                            path = relative_path,
                            error = error.to_string()
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn begin_right_panel_file_create(
        &mut self,
        parent_relative_path: String,
        depth: usize,
        is_dir: bool,
        expand_directory: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dir) = expand_directory
            && self.right_panel_expanded_paths.insert(dir)
        {
            self.refresh_right_panel_working_tree(cx);
        }
        self.right_panel_file_rename = Some(RightPanelFileRename::Create {
            parent_relative_path,
            depth,
            is_dir,
        });
        let placeholder = if is_dir {
            tr!("files.new_folder_placeholder")
        } else {
            tr!("files.new_file_placeholder")
        };
        self.right_panel_file_rename_input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, cx);
            input.clear(cx);
        });
        let focus = self.right_panel_file_rename_input.read(cx).focus();
        window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        cx.notify();
    }

    /// Starts the inline rename for a working-tree row. Renaming stays inside
    /// the entry's directory: the field edits the name only.
    pub(super) fn begin_right_panel_file_rename(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self
            .right_panel_working_tree
            .iter()
            .find(|entry| entry.relative_path == relative_path)
            .cloned()
        else {
            return;
        };
        self.right_panel_file_rename = Some(RightPanelFileRename::Rename {
            relative_path,
            absolute_path: entry.absolute_path,
        });
        self.right_panel_file_rename_input.update(cx, |input, cx| {
            input.set_content(entry.name, cx);
            input.select_all_text(cx);
        });
        let focus = self.right_panel_file_rename_input.read(cx).focus();
        window.on_next_frame(move |window, cx| window.focus(&focus, cx));
        cx.notify();
    }

    pub(super) fn commit_right_panel_file_rename(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.right_panel_file_rename.take() else {
            return;
        };
        let new_name = self
            .right_panel_file_rename_input
            .read(cx)
            .content()
            .trim()
            .to_owned();
        match edit {
            RightPanelFileRename::Create {
                parent_relative_path,
                is_dir,
                ..
            } => {
                if new_name.is_empty() {
                    cx.notify();
                    return;
                }
                if new_name.contains(['/', '\\', '\0']) || new_name == "." || new_name == ".." {
                    self.show_toast(tr!("files.invalid_name"));
                    cx.notify();
                    return;
                }
                let relative_path = if parent_relative_path.is_empty() {
                    new_name
                } else {
                    let sep = self
                        .selected_workspace_path()
                        .map(workspace_separator)
                        .unwrap_or_else(|| {
                            if parent_relative_path.contains('\\') {
                                '\\'
                            } else {
                                '/'
                            }
                        });
                    format!("{parent_relative_path}{sep}{new_name}")
                };
                let Some(project_path) = self.selected_workspace_path().map(Path::to_path_buf)
                else {
                    return;
                };
                let workspace =
                    waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
                cx.spawn(async move |waku, cx| {
                    let result = cx
                        .background_executor()
                        .spawn({
                            let project_path = project_path.clone();
                            let relative_path = relative_path.clone();
                            async move {
                                let op = if is_dir {
                                    waku_client::WorkspaceOperation::CreateDirectory {
                                        root: project_path,
                                        relative_path: PathBuf::from(relative_path),
                                    }
                                } else {
                                    waku_client::WorkspaceOperation::CreateFile {
                                        root: project_path,
                                        relative_path: PathBuf::from(relative_path),
                                    }
                                };
                                match workspace.request(op)? {
                                    waku_client::WorkspaceResult::Ack => Ok(()),
                                    _ => anyhow::bail!("the daemon returned an invalid response"),
                                }
                            }
                        })
                        .await;
                    let _ = waku.update(cx, |waku, cx| {
                        if waku
                            .selected_workspace_path()
                            .is_none_or(|path| path != project_path)
                        {
                            return;
                        }
                        match result {
                            Ok(()) => {
                                if is_dir {
                                    waku.right_panel_expanded_paths
                                        .insert(join_workspace_path(&project_path, &relative_path));
                                }
                                waku.refresh_right_panel_working_tree(cx);
                                if !is_dir {
                                    waku.open_right_panel_file(relative_path, cx);
                                }
                                cx.notify();
                            }
                            Err(error) => {
                                waku.show_toast(tr!(
                                    "files.create_failed",
                                    path = relative_path,
                                    error = error.to_string()
                                ));
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
            RightPanelFileRename::Rename { relative_path, .. } => {
                let old_name = relative_path
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                if new_name.is_empty() || new_name == old_name {
                    cx.notify();
                    return;
                }
                if new_name.contains(['/', '\\', '\0']) || new_name == "." || new_name == ".." {
                    self.show_toast(tr!("files.invalid_name"));
                    cx.notify();
                    return;
                }
                // Preserve whatever separator convention the tree itself carries.
                let to_relative = match relative_path.rfind(['/', '\\']) {
                    Some(index) => format!("{}{}", &relative_path[..=index], new_name),
                    None => new_name.clone(),
                };

                let Some(project_path) = self.selected_workspace_path().map(Path::to_path_buf)
                else {
                    return;
                };
                let workspace =
                    waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
                let from_relative = relative_path;
                cx.spawn(async move |waku, cx| {
                    let result = cx
                        .background_executor()
                        .spawn({
                            let project_path = project_path.clone();
                            let from_relative = from_relative.clone();
                            let to_relative = to_relative.clone();
                            async move {
                                match workspace.request(
                                    waku_client::WorkspaceOperation::RenamePath {
                                        root: project_path,
                                        from_relative_path: PathBuf::from(from_relative),
                                        to_relative_path: PathBuf::from(to_relative),
                                    },
                                )? {
                                    waku_client::WorkspaceResult::Ack => Ok(()),
                                    _ => anyhow::bail!(
                                        "the daemon returned an invalid rename response"
                                    ),
                                }
                            }
                        })
                        .await;
                    let _ = waku.update(cx, |waku, cx| {
                        if waku
                            .selected_workspace_path()
                            .is_none_or(|path| path != project_path)
                        {
                            return;
                        }
                        match result {
                            Ok(()) => {
                                waku.retarget_right_panel_file_paths(
                                    &project_path,
                                    &from_relative,
                                    &to_relative,
                                );
                                waku.refresh_right_panel_working_tree(cx);
                                cx.notify();
                            }
                            Err(error) => {
                                waku.show_toast(tr!(
                                    "files.rename_failed",
                                    path = from_relative,
                                    error = error.to_string()
                                ));
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
        }
    }

    pub(super) fn cancel_right_panel_file_rename(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.right_panel_file_rename.take().is_none() {
            return;
        }
        self.focus_primary_workspace(window, cx);
        cx.notify();
    }

    /// Moves every reference to a just-renamed entry — open editors, tabs, the
    /// selected file, and the expanded-directory set — onto its new path.
    fn retarget_right_panel_file_paths(
        &mut self,
        project_path: &Path,
        from_relative: &str,
        to_relative: &str,
    ) {
        fn retarget(key: &str, from: &str, to: &str) -> Option<String> {
            if key == from {
                return Some(to.to_owned());
            }
            for separator in ['/', '\\'] {
                if let Some(rest) = key.strip_prefix(&format!("{from}{separator}")) {
                    return Some(format!("{to}{separator}{rest}"));
                }
            }
            None
        }
        if let Some(mut editor) = self.right_panel_file_editors.remove(from_relative) {
            #[cfg(target_os = "windows")]
            {
                editor.html_preview = None;
            }
            self.right_panel_file_editors
                .insert(to_relative.to_owned(), editor);
        } else {
            let editor_moves: Vec<(String, String)> = self
                .right_panel_file_editors
                .keys()
                .filter_map(|key| {
                    retarget(key, from_relative, to_relative).map(|to| (key.clone(), to))
                })
                .collect();
            for (from, to) in editor_moves {
                if let Some(mut editor) = self.right_panel_file_editors.remove(&from) {
                    #[cfg(target_os = "windows")]
                    {
                        editor.html_preview = None;
                    }
                    self.right_panel_file_editors.insert(to, editor);
                }
            }
        }
        self.office_previews
            .retain(|key, _| retarget(key, from_relative, to_relative).is_none());
        for surface in &mut self.right_panel_surfaces {
            if let RightPanelSurface::File(path) = surface
                && let Some(retargeted) = retarget(path, from_relative, to_relative)
            {
                if self.right_panel_pinned_files.remove(path) {
                    self.right_panel_pinned_files.insert(retargeted.clone());
                }
                *path = retargeted;
            }
        }
        if let Some(selected) = self.right_panel_files_selected_path.as_mut()
            && let Some(retargeted) = retarget(selected, from_relative, to_relative)
        {
            *selected = retargeted;
        }
        if let Some(RightPanelFileRename::Rename {
            relative_path,
            absolute_path,
        }) = self.right_panel_file_rename.as_ref()
            && let Some(retargeted) = retarget(relative_path, from_relative, to_relative)
        {
            self.right_panel_file_rename = Some(RightPanelFileRename::Rename {
                relative_path: retargeted,
                absolute_path: absolute_path.clone(),
            });
        }
        retarget_expanded_paths(
            &mut self.right_panel_expanded_paths,
            project_path,
            from_relative,
            to_relative,
        );
    }

    /// Parks a delete behind the confirm dialog. Remote deletion is
    /// unrecoverable, so it never runs straight from the menu.
    pub(super) fn request_right_panel_file_delete(
        &mut self,
        relative_path: String,
        name: String,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cancel_focus = cx.focus_handle();
        let confirm_focus = cx.focus_handle();
        self.right_panel_delete_confirm = Some(RightPanelDeleteConfirm {
            relative_path,
            name,
            is_dir,
            cancel_focus: cancel_focus.clone(),
            confirm_focus,
        });
        // Like the other deferred layers, the dialog joins the dispatch tree
        // only after it has drawn; focus the safe choice two frames later so
        // keys cannot fall through to the transcript beneath it.
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| window.focus(&cancel_focus, cx));
        });
        cx.notify();
    }

    pub(super) fn confirm_right_panel_file_delete_action(
        &mut self,
        _: &ConfirmRightPanelFileDelete,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(confirm) = self.right_panel_delete_confirm.take() else {
            return;
        };
        let Some(project_path) = self.selected_workspace_path().map(Path::to_path_buf) else {
            return;
        };
        let workspace = waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let project_path = project_path.clone();
                    let relative_path = confirm.relative_path.clone();
                    async move {
                        match workspace.request(waku_client::WorkspaceOperation::DeletePath {
                            root: project_path,
                            relative_path: PathBuf::from(relative_path),
                        })? {
                            waku_client::WorkspaceResult::Ack => Ok(()),
                            _ => anyhow::bail!("the daemon returned an invalid delete response"),
                        }
                    }
                })
                .await;
            let _ = waku.update(cx, |waku, cx| {
                if waku
                    .selected_workspace_path()
                    .is_none_or(|path| path != project_path)
                {
                    return;
                }
                match result {
                    Ok(()) => {
                        waku.close_right_panel_paths_under(
                            &confirm.relative_path,
                            confirm.is_dir,
                            cx,
                        );
                        if let Some(absolute) = waku
                            .right_panel_working_tree
                            .iter()
                            .find(|entry| entry.relative_path == confirm.relative_path)
                            .map(|entry| entry.absolute_path.clone())
                        {
                            waku.right_panel_expanded_paths
                                .retain(|path| path != &absolute && !path.starts_with(&absolute));
                        }
                        waku.refresh_right_panel_working_tree(cx);
                        cx.notify();
                    }
                    Err(error) => {
                        waku.show_toast(tr!(
                            "files.delete_failed",
                            path = confirm.relative_path,
                            error = error.to_string()
                        ));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn dismiss_right_panel_file_delete_action(
        &mut self,
        _: &DismissRightPanelFileDelete,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.right_panel_delete_confirm = None;
        cx.notify();
    }

    pub(super) fn drop_external_paths_to_right_panel(
        &mut self,
        paths: Vec<PathBuf>,
        target_dir: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.files_drag_out_active || paths.is_empty() {
            return;
        }
        let window_handle = window.window_handle();
        self.start_right_panel_upload_paths(paths, target_dir, Some(window_handle), cx);
    }

    pub(super) fn prompt_upload_to_right_panel(
        &mut self,
        target_dir: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_workspace_path().is_none() {
            return;
        }
        let window_handle = window.window_handle();
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |waku, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            let _ = waku.update(cx, |waku, cx| {
                waku.start_right_panel_upload_paths(paths, target_dir, Some(window_handle), cx);
            });
        })
        .detach();
    }

    fn start_right_panel_upload_paths(
        &mut self,
        paths: Vec<PathBuf>,
        target_dir: String,
        window_handle: Option<gpui::AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) {
        let Some(project_path) = self.selected_workspace_path().map(Path::to_path_buf) else {
            return;
        };
        let host_key = self.selected_host_key();
        let daemon = self.selected_daemon().clone();
        let is_local = !daemon.is_remote();
        let workspace = waku_client::WorkspaceClient::for_daemon(daemon.clone());
        cx.spawn(async move |waku, cx| {
            let phase1 = cx
                .background_executor()
                .spawn({
                    let workspace = workspace.clone();
                    let paths = paths.clone();
                    let target_dir = target_dir.clone();
                    let project_path = project_path.clone();
                    async move {
                        prepare_and_check_upload_paths(
                            &workspace,
                            &paths,
                            &project_path,
                            &target_dir,
                            is_local,
                        )
                    }
                })
                .await;

            let confirm_focus = waku.update(cx, |waku, cx| -> Option<FocusHandle> {
                if waku.selected_host_key() != host_key
                    || waku
                        .selected_workspace_path()
                        .is_none_or(|path| path != project_path)
                {
                    return None;
                }
                match phase1 {
                    Ok(None) => None,
                    Ok(Some((candidates, existing))) => {
                        if existing.is_empty() {
                            waku.execute_right_panel_upload(
                                candidates,
                                target_dir,
                                project_path,
                                host_key,
                                daemon,
                                false,
                                cx,
                            );
                            None
                        } else {
                            let first_conflict_name = candidates
                                .iter()
                                .find(|candidate| candidate.rpc_rel == existing[0])
                                .map(|candidate| candidate.name.clone())
                                .or_else(|| {
                                    existing[0]
                                        .file_name()
                                        .and_then(|name| name.to_str())
                                        .map(str::to_owned)
                                })
                                .unwrap_or_else(|| existing[0].to_string_lossy().into_owned());
                            let cancel_focus = cx.focus_handle();
                            let confirm_focus = cx.focus_handle();
                            let deduped_paths = candidates
                                .into_iter()
                                .map(|candidate| candidate.source_path)
                                .collect();
                            waku.right_panel_upload_confirm = Some(RightPanelUploadConfirm {
                                target_dir,
                                paths: deduped_paths,
                                conflict_count: existing.len(),
                                first_conflict_name,
                                project_path,
                                host_key,
                                cancel_focus,
                                confirm_focus: confirm_focus.clone(),
                            });
                            cx.notify();
                            Some(confirm_focus)
                        }
                    }
                    Err(error) => {
                        waku.show_toast(tr!("files.upload_failed", error = error.to_string()));
                        cx.notify();
                        None
                    }
                }
            });

            if let Ok(Some(confirm_focus)) = confirm_focus
                && let Some(window_handle) = window_handle
            {
                let _ = window_handle.update(cx, |_, window, _cx| {
                    window.on_next_frame(move |window, _| {
                        window.on_next_frame(move |window, cx| window.focus(&confirm_focus, cx));
                    });
                });
            }
        })
        .detach();
    }

    pub(super) fn confirm_right_panel_file_upload_action(
        &mut self,
        _: &ConfirmRightPanelFileUpload,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(confirm) = self.right_panel_upload_confirm.take() else {
            return;
        };
        if self.selected_host_key() != confirm.host_key
            || self
                .selected_workspace_path()
                .is_none_or(|path| path != confirm.project_path)
        {
            cx.notify();
            return;
        }
        let daemon = self.selected_daemon().clone();
        let is_local = !daemon.is_remote();
        let workspace = waku_client::WorkspaceClient::for_daemon(daemon.clone());
        cx.spawn(async move |waku, cx| {
            let prepared = cx
                .background_executor()
                .spawn({
                    let paths = confirm.paths.clone();
                    let project_path = confirm.project_path.clone();
                    let target_dir = confirm.target_dir.clone();
                    async move {
                        prepare_and_check_upload_paths(
                            &workspace,
                            &paths,
                            &project_path,
                            &target_dir,
                            is_local,
                        )
                    }
                })
                .await;
            let _ = waku.update(cx, |waku, cx| {
                if waku.selected_host_key() != confirm.host_key
                    || waku
                        .selected_workspace_path()
                        .is_none_or(|path| path != confirm.project_path)
                {
                    return;
                }
                match prepared {
                    Ok(Some((candidates, _existing))) => {
                        waku.execute_right_panel_upload(
                            candidates,
                            confirm.target_dir,
                            confirm.project_path,
                            confirm.host_key,
                            daemon,
                            true,
                            cx,
                        );
                    }
                    Ok(None) => cx.notify(),
                    Err(error) => {
                        waku.show_toast(tr!("files.upload_failed", error = error.to_string()));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn dismiss_right_panel_file_upload_action(
        &mut self,
        _: &DismissRightPanelFileUpload,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.right_panel_upload_confirm = None;
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_right_panel_upload(
        &mut self,
        candidates: Vec<UploadTopLevelCandidate>,
        target_dir: String,
        project_path: PathBuf,
        host_key: waku_client::hosts::HostKey,
        daemon: waku_client::DaemonSupervisor,
        overwrite_top_level: bool,
        cx: &mut Context<Self>,
    ) {
        if candidates.is_empty() {
            return;
        }
        let workspace = waku_client::WorkspaceClient::for_daemon(daemon);
        cx.spawn(async move |waku, cx| {
            let sep = workspace_separator(&project_path);
            let plan_result = cx
                .background_executor()
                .spawn(async move { build_upload_plan(&candidates, sep, overwrite_top_level) })
                .await;

            let plan = match plan_result {
                Ok(plan) => plan,
                Err(error) => {
                    let _ = waku.update(cx, |waku, cx| {
                        waku.show_toast(tr!("files.upload_failed", error = error.to_string()));
                        cx.notify();
                    });
                    return;
                }
            };

            let Ok((upload_id, cancel)) = waku.update(cx, |waku, cx| {
                waku.begin_upload(plan.display_name.clone(), plan.total_bytes, cx)
            }) else {
                return;
            };

            enum Outcome {
                Complete,
                Canceled,
                Failed(anyhow::Error),
            }

            let mut total_written: u64 = 0;
            let mut any_mutated = false;
            let mut partial_to_delete: Option<PathBuf> = None;
            let mut outcome = Outcome::Complete;

            'ops: for op in plan.ops {
                if cancel.load(Ordering::Acquire) {
                    outcome = Outcome::Canceled;
                    break 'ops;
                }
                match op {
                    PlannedUploadOp::EnsureDir { rpc_rel, overwrite } => {
                        let step = cx
                            .background_executor()
                            .spawn({
                                let workspace = workspace.clone();
                                let project_path = project_path.clone();
                                async move {
                                    match workspace.request(
                                        waku_client::WorkspaceOperation::EnsureDirectory {
                                            root: project_path,
                                            relative_path: rpc_rel,
                                            overwrite,
                                        },
                                    )? {
                                        waku_client::WorkspaceResult::Ack => Ok(()),
                                        _ => anyhow::bail!(
                                            "the daemon returned an invalid directory response"
                                        ),
                                    }
                                }
                            })
                            .await;
                        match step {
                            Ok(()) => any_mutated = true,
                            Err(error) => {
                                outcome = Outcome::Failed(error);
                                break 'ops;
                            }
                        }
                    }
                    PlannedUploadOp::WriteFile {
                        local_path,
                        rpc_rel,
                        size,
                        overwrite,
                        replace_directory,
                    } => {
                        let temp_rel = upload_temp_relative_path(&rpc_rel);
                        let mut file_offset: u64 = 0;
                        loop {
                            if cancel.load(Ordering::Acquire) {
                                if file_offset > 0 {
                                    partial_to_delete = Some(temp_rel.clone());
                                }
                                outcome = Outcome::Canceled;
                                break 'ops;
                            }
                            let step = cx
                                .background_executor()
                                .spawn({
                                    let workspace = workspace.clone();
                                    let project_path = project_path.clone();
                                    let local_path = local_path.clone();
                                    let temp_rel = temp_rel.clone();
                                    async move {
                                        upload_file_chunk(
                                            &workspace,
                                            project_path,
                                            &local_path,
                                            temp_rel,
                                            size,
                                            file_offset,
                                        )
                                    }
                                })
                                .await;
                            match step {
                                Ok(chunk_bytes) => {
                                    file_offset += chunk_bytes;
                                    total_written += chunk_bytes;
                                    if waku
                                        .update(cx, |waku, cx| {
                                            waku.update_download_progress(
                                                upload_id,
                                                total_written,
                                                plan.total_bytes,
                                                cx,
                                            )
                                        })
                                        .is_err()
                                    {
                                        partial_to_delete = Some(temp_rel.clone());
                                        outcome = Outcome::Canceled;
                                        break 'ops;
                                    }
                                    if file_offset >= size {
                                        break;
                                    }
                                }
                                Err(error) => {
                                    partial_to_delete = Some(temp_rel.clone());
                                    outcome = Outcome::Failed(error);
                                    break 'ops;
                                }
                            }
                        }
                        if cancel.load(Ordering::Acquire) {
                            partial_to_delete = Some(temp_rel);
                            outcome = Outcome::Canceled;
                            break 'ops;
                        }
                        let commit = cx
                            .background_executor()
                            .spawn({
                                let workspace = workspace.clone();
                                let project_path = project_path.clone();
                                let temp_rel = temp_rel.clone();
                                let rpc_rel = rpc_rel.clone();
                                async move {
                                    commit_uploaded_file(
                                        &workspace,
                                        project_path,
                                        temp_rel,
                                        rpc_rel,
                                        overwrite,
                                        replace_directory,
                                    )
                                }
                            })
                            .await;
                        match commit {
                            Ok(()) => any_mutated = true,
                            Err(error) => {
                                partial_to_delete = Some(temp_rel);
                                outcome = Outcome::Failed(error);
                                break 'ops;
                            }
                        }
                    }
                }
            }

            if let Some(partial_rel) = partial_to_delete {
                cx.background_executor()
                    .spawn({
                        let workspace = workspace.clone();
                        let project_path = project_path.clone();
                        async move {
                            let _ =
                                workspace.request(waku_client::WorkspaceOperation::DeletePath {
                                    root: project_path,
                                    relative_path: partial_rel,
                                });
                        }
                    })
                    .await;
            }

            let _ = waku.update(cx, |waku, cx| {
                waku.end_download(upload_id, cx);
                let same_workspace = waku.selected_host_key() == host_key
                    && waku
                        .selected_workspace_path()
                        .is_some_and(|path| path == project_path);
                if same_workspace {
                    if matches!(outcome, Outcome::Complete) {
                        expand_workspace_directory_and_ancestors(
                            &project_path,
                            &target_dir,
                            &mut waku.right_panel_expanded_paths,
                        );
                        if let Some(dir_rel) = &plan.single_uploaded_dir_rel {
                            expand_workspace_directory_and_ancestors(
                                &project_path,
                                dir_rel,
                                &mut waku.right_panel_expanded_paths,
                            );
                        }
                    }
                    if matches!(outcome, Outcome::Complete) || any_mutated {
                        waku.refresh_right_panel_working_tree(cx);
                        waku.reload_clean_right_panel_file_editors(cx);
                    }
                }
                match outcome {
                    Outcome::Complete => {
                        if plan.item_count == 1 {
                            waku.show_success_toast(tr!(
                                "files.upload_completed",
                                name = plan.display_name
                            ));
                        } else {
                            waku.show_success_toast(tr!(
                                "files.upload_completed_many",
                                count = plan.item_count
                            ));
                        }
                    }
                    Outcome::Canceled => {
                        waku.show_toast(tr!("files.upload_canceled", name = plan.display_name));
                    }
                    Outcome::Failed(error) => {
                        waku.show_toast(tr!("files.upload_failed", error = error.to_string()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Closes every open editor and tab that a deleted path leaves dangling:
    /// the entry itself, and — for a directory — everything under it.
    fn close_right_panel_paths_under(
        &mut self,
        relative_path: &str,
        is_dir: bool,
        cx: &mut Context<Self>,
    ) {
        fn path_matches(key: &str, relative_path: &str, is_dir: bool) -> bool {
            if key == relative_path {
                return true;
            }
            is_dir
                && ['/', '\\']
                    .iter()
                    .any(|separator| key.starts_with(&format!("{relative_path}{separator}")))
        }
        loop {
            let index = self
                .right_panel_surfaces
                .iter()
                .position(|surface| match surface {
                    RightPanelSurface::File(path) => path_matches(path, relative_path, is_dir),
                    _ => false,
                });
            match index {
                Some(index) => self.close_right_panel_surface(index, cx),
                None => break,
            }
        }
        self.right_panel_file_editors
            .retain(|key, _| !path_matches(key, relative_path, is_dir));
        let dropped_office: Vec<String> = self
            .office_previews
            .keys()
            .filter(|key| path_matches(key, relative_path, is_dir))
            .cloned()
            .collect();
        for key in dropped_office {
            self.remove_office_preview(&key, cx);
        }
        if self
            .right_panel_files_selected_path
            .as_deref()
            .is_some_and(|path| path_matches(path, relative_path, is_dir))
        {
            self.right_panel_files_selected_path = None;
        }
    }

    fn render_right_panel_diff(
        &mut self,
        panel_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        let toolbar = self.render_right_panel_diff_toolbar(cx);
        let content = match self.right_panel_diff_snapshot.clone() {
            Some(snapshot) => {
                let tree_width = fitted_file_tree_width(
                    panel_width,
                    self.right_panel_file_tree_width.max(220.0),
                );
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .child(self.render_right_panel_unified_diff(snapshot.clone(), cx))
                    .child(
                        div()
                            .w(px(tree_width))
                            .min_w(px(FILE_TREE_MIN_WIDTH))
                            .h_full()
                            .flex_none()
                            .relative()
                            .border_l_1()
                            .border_color(theme.border_strong)
                            .child(self.render_right_panel_diff_tree(window, cx))
                            .child(self.render_panel_resize_handle(
                                "right-panel-diff-tree-resize-handle",
                                PanelResizeTarget::FileTree,
                                cx,
                            )),
                    )
                    .into_any_element()
            }
            None if self.right_panel_diff_refresh.is_loading() => self
                .render_right_panel_empty_message(
                    tr!("diff.loading"),
                    tr!("diff.loading_description"),
                    cx,
                )
                .into_any_element(),
            None if self.right_panel_diff_error.is_some() => self
                .render_right_panel_empty_message(
                    tr!("diff.unavailable"),
                    self.right_panel_diff_error.clone().unwrap_or_default(),
                    cx,
                )
                .into_any_element(),
            None => self
                .render_right_panel_empty_message(
                    tr!("diff.no_changes"),
                    tr!("diff.no_changes_description"),
                    cx,
                )
                .into_any_element(),
        };

        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .relative()
            .flex()
            .flex_col()
            .child(md::render::frame_reset(
                self.right_panel_diff_selection.clone(),
            ))
            .child(toolbar)
            .child(content)
            .child(self.right_panel_diff_selection_input())
    }

    fn render_right_panel_diff_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::current(cx);
        let selected = self.right_panel_diff_source;
        let source_label = self.review_diff_source_label(selected);
        let weak = cx.entity().downgrade();
        let handle = self.menu_handle("right-panel-diff-source", cx);
        let source = dropdown_menu(
            MenuChip::new("right-panel-diff-source")
                .label(source_label)
                .height(px(28.0))
                .background(theme.surface)
                .selected(handle.is_open()),
            "right-panel-diff-source-menu",
            &handle,
            MenuAlign::BelowLeft,
            move |_| {
                let mut items = Vec::new();
                for (choice, label) in [
                    (
                        ReviewDiffSource::Uncommitted,
                        tr!("diff.source_uncommitted"),
                    ),
                    (ReviewDiffSource::Unstaged, tr!("diff.source_unstaged")),
                    (ReviewDiffSource::Staged, tr!("diff.source_staged")),
                ] {
                    let choice_weak = weak.clone();
                    items.push(
                        MenuItem::new(label, move |_, cx| {
                            let _ = choice_weak.update(cx, |this, cx| {
                                this.set_right_panel_diff_source(choice, cx)
                            });
                        })
                        .selected(choice == selected),
                    );
                }
                items.push(MenuItem::Separator);
                for (choice, label) in [
                    (ReviewDiffSource::Committed, tr!("diff.source_committed")),
                    (ReviewDiffSource::Branch, tr!("diff.source_branch")),
                ] {
                    let choice_weak = weak.clone();
                    items.push(
                        MenuItem::new(label, move |_, cx| {
                            let _ = choice_weak.update(cx, |this, cx| {
                                this.set_right_panel_diff_source(choice, cx)
                            });
                        })
                        .selected(choice == selected),
                    );
                }
                items
            },
        );

        let (additions, deletions, truncated) = self
            .right_panel_diff_snapshot
            .as_ref()
            .map_or((0, 0, false), |snapshot| {
                (snapshot.additions, snapshot.deletions, snapshot.truncated)
            });
        let refresh_focus = self.transcript_control_focus("right-panel-diff-refresh", cx);
        let refresh_icon: AnyElement = if self.right_panel_diff_refresh.is_loading() {
            motion::spin(icon("icons/loader-circle.svg", 12.0, theme.text_tertiary))
        } else {
            icon("icons/rotate-cw.svg", 12.0, theme.text_tertiary).into_any_element()
        };
        let refresh = div()
            .id("right-panel-diff-refresh")
            .track_focus(&refresh_focus)
            .tab_index(0)
            .size(px(28.0))
            .rounded(px(7.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .hover(|style| style.bg(theme.overlay))
            .child(refresh_icon)
            .tooltip(|window, cx| Tooltip::new(tr!("diff.refresh")).build(window, cx))
            .on_click(cx.listener(|this, _, _, cx| this.refresh_right_panel_diff(cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    this.refresh_right_panel_diff(cx);
                    cx.stop_propagation();
                }
            }));

        div()
            .h(px(44.0))
            .flex_none()
            .px(px(12.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .border_b_1()
            .border_color(theme.border)
            .child(source)
            .child(
                div()
                    .text_size(sp(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.success)
                    .child(format!("+{additions}")),
            )
            .child(
                div()
                    .text_size(sp(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.danger)
                    .child(format!("-{deletions}")),
            )
            .when(truncated, |row| {
                row.child(
                    div()
                        .text_size(sp(12.5))
                        .text_color(theme.warning)
                        .child(tr!("diff.truncated")),
                )
            })
            .child(div().flex_1())
            .child(self.reference_menu(reference::Source::Review, cx))
            .child(refresh)
            .into_any_element()
    }

    fn render_right_panel_unified_diff(
        &self,
        snapshot: Arc<ReviewDiffSnapshot>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if snapshot.files.is_empty() {
            return self
                .render_right_panel_empty_message(
                    tr!("diff.no_changes"),
                    tr!("diff.no_changes_description"),
                    cx,
                )
                .into_any_element();
        }
        let sticky_header = self.render_right_panel_diff_sticky_header(&snapshot, cx);
        let entity = cx.entity().downgrade();
        let selection = self.right_panel_diff_selection.clone();
        let owner = entity.clone();
        let menu = self.menu_handle("review-diff-context", cx);
        let focus = self.transcript_control_focus("right-panel-diff", cx);
        context_menu(
            div()
                .track_focus(&focus)
                .tab_stop(false)
                .flex_1()
                .min_h_0()
                .min_w_0()
                .relative()
                .overflow_hidden()
                .child(
                    list(
                        self.right_panel_diff_list_state.clone(),
                        move |index, _window, cx| {
                            entity
                                .upgrade()
                                .map(|entity| {
                                    entity.update(cx, |this, cx| {
                                        this.render_right_panel_diff_line(index, cx)
                                    })
                                })
                                .unwrap_or_else(|| div().into_any_element())
                        },
                    )
                    .size_full(),
                )
                .when_some(sticky_header, |container, header| container.child(header))
                .child(scrollbar::vertical(
                    &self.right_panel_diff_list_state,
                    &self.right_panel_diff_scrollbar,
                )),
            "review-diff-context",
            &menu,
            move |cx| {
                let mut items = review_diff_selection_menu_items(&selection);
                if !items.is_empty() {
                    items.extend(Self::reference_items(
                        &owner,
                        &reference::Source::Review,
                        cx,
                    ));
                }
                items
            },
        )
    }

    fn render_right_panel_diff_sticky_header(
        &self,
        snapshot: &ReviewDiffSnapshot,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let scroll_top = self.right_panel_diff_list_state.logical_scroll_top();
        let (header_index, next_header_index) = snapshot.file_headers_around(scroll_top.item_ix)?;
        let needs_sticky = header_index < scroll_top.item_ix
            || (header_index == scroll_top.item_ix && scroll_top.offset_in_item > px(0.));
        if !needs_sticky {
            return None;
        }

        let line = snapshot.lines.get(header_index)?;
        let file = snapshot.files.get(line.file_index)?;
        let top_offset = next_header_index
            .and_then(|next_header_index| {
                let bounds = self
                    .right_panel_diff_list_state
                    .bounds_for_item(next_header_index)?;
                let viewport = self.right_panel_diff_list_state.viewport_bounds();
                let y_in_viewport = bounds.origin.y - viewport.origin.y;
                (y_in_viewport < bounds.size.height).then_some(y_in_viewport - bounds.size.height)
            })
            .unwrap_or(px(0.));

        Some(
            div()
                .absolute()
                .top(top_offset)
                .left_0()
                .w_full()
                .child(self.render_right_panel_diff_file_header(header_index, file, true, cx))
                .into_any_element(),
        )
    }

    fn render_right_panel_diff_file_header(
        &self,
        index: usize,
        file: &crate::review_diff::File,
        sticky: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::current(cx);
        let id_prefix = if sticky {
            "review-diff-sticky-file"
        } else {
            "review-diff-file"
        };
        div()
            .id(SharedString::from(format!("{id_prefix}-{index}")))
            .w_full()
            .min_w_0()
            .h(px(REVIEW_DIFF_FILE_HEADER_HEIGHT))
            .px(px(12.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .when(sticky, |header| header.block_mouse_except_scroll())
            .child(file_icon(file_icon_for_path(&file.path), 14.0))
            .child(
                div()
                    .id(SharedString::from(format!("{id_prefix}-path-{index}")))
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_secondary)
                    .tooltip(Tooltip::text(file.path.clone()))
                    .child(file.path.clone()),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(theme.success)
                    .child(format!("+{}", file.additions)),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(theme.danger)
                    .child(format!("-{}", file.deletions)),
            )
            .children(self.review_discard_button(id_prefix, index, file, &theme, cx))
            .into_any_element()
    }

    fn render_right_panel_diff_line(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(snapshot) = self.right_panel_diff_snapshot.as_ref() else {
            return div().into_any_element();
        };
        let Some(line) = snapshot.lines.get(index) else {
            return div().into_any_element();
        };
        let Some(file) = snapshot.files.get(line.file_index) else {
            return div().into_any_element();
        };
        let theme = Theme::current(cx);
        let style = DiffRowStyle::review(self.state.code_font_size);
        // Chrome rows keep their gutters flush with the code rows'.
        let gutter_width = style.gutter_width();

        match &line.kind {
            crate::review_diff::LineKind::FileHeader => {
                self.render_right_panel_diff_file_header(index, file, false, cx)
            }
            crate::review_diff::LineKind::Gap(gap) => {
                let expandable = gap.is_expandable();
                let chunked = gap.count() > crate::review_diff::DEFAULT_EXPANSION_LINE_COUNT as u32;
                let directions = review_diff_gap_directions(gap.position, chunked);
                let two_directions = directions.len() > 1;
                let gutter = div()
                    .w(px(gutter_width))
                    .h_full()
                    .flex_none()
                    .flex()
                    .when(two_directions, |gutter| gutter.flex_col())
                    .border_r_1()
                    .border_color(theme.border)
                    .bg(theme.overlay)
                    .when(expandable, |mut gutter| {
                        for (button_index, direction) in directions.iter().copied().enumerate() {
                            gutter = gutter.child(self.render_right_panel_diff_gap_action(
                                index,
                                gap.id,
                                direction,
                                review_diff_gap_icon_path(direction),
                                review_diff_gap_tooltip(direction),
                                two_directions,
                                two_directions && button_index == 0,
                                cx,
                            ));
                        }
                        gutter
                    });
                let label_focus = self
                    .transcript_control_focus(format!("right-panel-diff-gap-{}-label", gap.id), cx);
                let label = div()
                    .id(SharedString::from(format!(
                        "right-panel-diff-gap-{}-label",
                        gap.id
                    )))
                    .track_focus(&label_focus)
                    .h_full()
                    .min_w_0()
                    .flex_1()
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .bg(theme.overlay)
                    .child(tr!("diff.unmodified_lines", count = gap.count()))
                    .when(expandable, |label| {
                        label
                            .tab_index(0)
                            .cursor_default()
                            .focus_visible(|style| style.border_1().border_color(theme.accent))
                            .hover(|style| {
                                style
                                    .bg(theme.overlay_strong)
                                    .text_color(theme.text_secondary)
                            })
                            .active(|style| style.bg(theme.overlay))
                            .tooltip(Tooltip::text(tr!("diff.expand_context")))
                            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                                let direction = if event.modifiers().shift {
                                    crate::review_diff::ExpansionDirection::All
                                } else {
                                    crate::review_diff::ExpansionDirection::Both
                                };
                                this.expand_right_panel_diff_gap(index, direction, cx);
                                cx.stop_propagation();
                            }))
                            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                    let direction = if event.keystroke.modifiers.shift {
                                        crate::review_diff::ExpansionDirection::All
                                    } else {
                                        crate::review_diff::ExpansionDirection::Both
                                    };
                                    this.expand_right_panel_diff_gap(index, direction, cx);
                                    cx.stop_propagation();
                                }
                            }))
                    });
                div()
                    .h(px(32.0))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .text_size(px(12.5))
                    .text_color(theme.text_tertiary)
                    .child(gutter)
                    .child(label)
                    .into_any_element()
            }
            crate::review_diff::LineKind::HunkHeader => div()
                .min_h(px(24.0))
                .w_full()
                .min_w_0()
                .flex()
                .items_stretch()
                .font_family(md::render::MONO_FAMILY)
                .text_size(px(12.5))
                .line_height(px(16.0))
                .text_color(theme.text_tertiary)
                .child(
                    div()
                        .w(px(gutter_width))
                        .min_h(px(24.0))
                        .self_stretch()
                        .flex_none()
                        .border_r_1()
                        .border_color(theme.border)
                        .bg(theme.overlay),
                )
                .child(
                    div()
                        .min_h(px(24.0))
                        .min_w_0()
                        .flex_1()
                        .px(px(12.0))
                        .py(px(4.0))
                        .flex()
                        .items_start()
                        .overflow_hidden()
                        .whitespace_normal()
                        .bg(theme.overlay)
                        .child(line.content.clone()),
                )
                .into_any_element(),
            crate::review_diff::LineKind::Meta => div()
                .min_h(px(24.0))
                .w_full()
                .min_w_0()
                .flex()
                .items_stretch()
                .font_family(md::render::MONO_FAMILY)
                .text_size(px(12.5))
                .line_height(px(16.0))
                .text_color(theme.text_tertiary)
                .child(
                    div()
                        .w(px(gutter_width))
                        .min_h(px(24.0))
                        .self_stretch()
                        .flex_none(),
                )
                .child(
                    div()
                        .min_h(px(24.0))
                        .min_w_0()
                        .flex_1()
                        .py(px(4.0))
                        .overflow_hidden()
                        .whitespace_normal()
                        .pr(px(10.0))
                        .child(line.content.clone()),
                )
                .into_any_element(),
            crate::review_diff::LineKind::Context
            | crate::review_diff::LineKind::Addition
            | crate::review_diff::LineKind::Deletion => {
                let focus = self.transcript_control_focus("right-panel-diff", cx);
                render_diff_code_row(
                    line,
                    index,
                    "review-diff",
                    &self.right_panel_diff_selection,
                    Some(&focus),
                    style,
                    &theme,
                )
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_right_panel_diff_gap_action(
        &self,
        line_index: usize,
        gap_id: u64,
        direction: crate::review_diff::ExpansionDirection,
        icon_path: &'static str,
        tooltip: String,
        compact_half: bool,
        border_bottom: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = Theme::current(cx);
        let direction_name = match direction {
            crate::review_diff::ExpansionDirection::Start => "start",
            crate::review_diff::ExpansionDirection::End => "end",
            crate::review_diff::ExpansionDirection::Both => "both",
            crate::review_diff::ExpansionDirection::All => "all",
        };
        let focus = self.transcript_control_focus(
            format!("right-panel-diff-gap-{gap_id}-button-{direction_name}"),
            cx,
        );
        div()
            .id(SharedString::from(format!(
                "right-panel-diff-gap-{gap_id}-button-{direction_name}"
            )))
            .track_focus(&focus)
            .tab_index(0)
            .w_full()
            .h_full()
            .min_w_0()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .cursor_default()
            .when(compact_half, |button| button.h(px(16.0)).flex_none())
            .when(border_bottom, |button| {
                button.border_b_1().border_color(theme.border)
            })
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .hover(|style| style.bg(theme.overlay_strong))
            .active(|style| style.bg(theme.overlay))
            .tooltip(Tooltip::text(tooltip))
            .child(icon(icon_path, 11.0, theme.text_tertiary))
            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                let direction = if event.modifiers().shift {
                    crate::review_diff::ExpansionDirection::All
                } else {
                    direction
                };
                this.expand_right_panel_diff_gap(line_index, direction, cx);
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    let direction = if event.keystroke.modifiers.shift {
                        crate::review_diff::ExpansionDirection::All
                    } else {
                        direction
                    };
                    this.expand_right_panel_diff_gap(line_index, direction, cx);
                    cx.stop_propagation();
                }
            }))
    }

    fn expand_right_panel_diff_gap(
        &mut self,
        line_index: usize,
        direction: crate::review_diff::ExpansionDirection,
        cx: &mut Context<Self>,
    ) {
        let expansion = self
            .right_panel_diff_snapshot
            .as_mut()
            .and_then(|snapshot| Arc::make_mut(snapshot).expand_gap(line_index, direction));
        let Some(expansion) = expansion else {
            return;
        };
        let inserted = expansion.replacement_count.saturating_sub(1);
        if inserted > 0
            && let Some(snapshot) = self.right_panel_diff_snapshot.as_ref()
        {
            let selection = &self.right_panel_diff_selection;
            let mut spans = selection.selection.borrow().spans().to_vec();
            for span in &mut spans {
                if span.key.index > line_index {
                    let index = span.key.index + inserted;
                    span.key = md::selection::TextKey::new(
                        diff_row_selection_key("review-diff", &snapshot.lines[index], index),
                        index,
                    );
                }
            }
            selection.clear();
            selection.selection.borrow_mut().set_spans(spans);
        }
        self.right_panel_diff_list_state
            .splice(line_index..line_index + 1, expansion.replacement_count);
        cx.notify();
    }

    /// One listener set covers every selectable code line registered while
    /// the virtualized Review list paints this frame.
    fn right_panel_diff_selection_input(&self) -> impl IntoElement {
        let selection = self.right_panel_diff_selection.clone();
        canvas(
            |_, _, _| (),
            move |_, _, window, _| md::render::install_selection_input(window, &selection),
        )
        .absolute()
        .w(px(0.0))
        .h(px(0.0))
    }

    fn render_right_panel_diff_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let focus = self.transcript_control_focus("right-panel-diff-tree", cx);
        let tree_focused = focus.is_focused(window);
        let view_mode = self.right_panel_diff_view_mode;
        let (has_directories, any_expanded) = {
            let rows = self.right_panel_diff_tree_rows.borrow();
            let has_directories = rows
                .iter()
                .any(|row| matches!(row, ReviewDiffTreeRow::Directory { .. }));
            let any_expanded = rows
                .iter()
                .any(|row| matches!(row, ReviewDiffTreeRow::Directory { expanded: true, .. }));
            (has_directories, any_expanded)
        };
        let view_mode_focus = self.transcript_control_focus("right-panel-diff-view-mode", cx);
        let (view_mode_icon, view_mode_tooltip) = match view_mode {
            ReviewDiffViewMode::Tree => ("icons/list.svg", tr!("diff.view_as_list")),
            ReviewDiffViewMode::List => ("icons/list-tree.svg", tr!("diff.view_as_tree")),
        };
        let view_mode_button = div()
            .id("right-panel-diff-view-mode")
            .track_focus(&view_mode_focus)
            .tab_index(0)
            .w(px(26.0))
            .h(px(26.0))
            .flex_none()
            .rounded(px(5.0))
            .flex()
            .items_center()
            .justify_center()
            .hover(|style| style.bg(theme.overlay))
            .focus_visible(|style| style.border_1().border_color(theme.accent))
            .tooltip(Tooltip::text(view_mode_tooltip))
            .child(icon(view_mode_icon, 13.0, theme.text_secondary))
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_right_panel_diff_view_mode(cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    this.toggle_right_panel_diff_view_mode(cx);
                    cx.stop_propagation();
                }
            }));
        let collapse_all_button =
            (view_mode == ReviewDiffViewMode::Tree && has_directories).then(|| {
                let collapse_focus =
                    self.transcript_control_focus("right-panel-diff-collapse-all", cx);
                let (collapse_icon, collapse_tooltip) = if any_expanded {
                    ("icons/chevrons-down-up.svg", tr!("diff.collapse_all"))
                } else {
                    ("icons/chevrons-up-down.svg", tr!("diff.expand_all"))
                };
                div()
                    .id("right-panel-diff-collapse-all")
                    .track_focus(&collapse_focus)
                    .tab_index(0)
                    .w(px(26.0))
                    .h(px(26.0))
                    .flex_none()
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(|style| style.bg(theme.overlay))
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .tooltip(Tooltip::text(collapse_tooltip))
                    .child(icon(collapse_icon, 13.0, theme.text_secondary))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_right_panel_diff_expand_all(cx);
                    }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if !event.keystroke.modifiers.modified()
                            && matches!(event.keystroke.key.as_str(), "enter" | "space")
                        {
                            this.toggle_right_panel_diff_expand_all(cx);
                            cx.stop_propagation();
                        }
                    }))
            });
        let entity = cx.entity().downgrade();
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(44.0))
                    .flex_none()
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div().flex_1().min_w_0().child(
                            TextField::new(
                                "right-panel-diff-filter",
                                self.right_panel_diff_filter.clone(),
                            )
                            .icon("icons/search.svg", 13.0)
                            .w_full(),
                        ),
                    )
                    .when_some(collapse_all_button, |bar, button| bar.child(button))
                    .child(view_mode_button),
            )
            .child(
                div()
                    .id("right-panel-diff-tree")
                    .track_focus(&focus)
                    .tab_index(0)
                    .key_context("ReviewDiffTree")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .focus_visible(|style| style.border_1().border_color(theme.accent))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        this.right_panel_diff_tree_key_down(event, window, cx)
                    }))
                    .child(
                        list(
                            self.right_panel_diff_tree_list_state.clone(),
                            move |index, _window, cx| {
                                entity
                                    .upgrade()
                                    .map(|entity| {
                                        entity.update(cx, |this, cx| {
                                            this.render_right_panel_diff_tree_row(
                                                index,
                                                tree_focused,
                                                cx,
                                            )
                                        })
                                    })
                                    .unwrap_or_else(|| div().into_any_element())
                            },
                        )
                        .size_full()
                        .py(px(4.0)),
                    )
                    .child(scrollbar::vertical(
                        &self.right_panel_diff_tree_list_state,
                        &self.right_panel_diff_tree_scrollbar,
                    )),
            )
    }

    pub(super) fn render_diff_tree_indent_guides(
        mut container: Div,
        depth: usize,
        theme: &Theme,
    ) -> Div {
        for guide_depth in 0..depth {
            container = container.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(18.0 + guide_depth as f32 * 14.0))
                    .w(px(1.0))
                    .bg(theme.border),
            );
        }
        container
    }

    fn render_right_panel_diff_tree_row(
        &self,
        index: usize,
        tree_focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.right_panel_diff_tree_rows.borrow().get(index).cloned() else {
            return div().h(px(30.0)).into_any_element();
        };
        let theme = Theme::current(cx);
        let cursor = tree_focused && self.right_panel_diff_tree_cursor == Some(index);
        let view_mode = self.right_panel_diff_view_mode;
        match row {
            ReviewDiffTreeRow::Directory {
                path,
                name,
                depth,
                expanded,
            } => {
                let outer = Self::render_diff_tree_indent_guides(
                    div()
                        .w_full()
                        .h(px(30.0))
                        .px(px(6.0))
                        .relative()
                        .flex()
                        .items_center(),
                    depth,
                    &theme,
                );
                outer
                    .child(
                        div()
                            .id(SharedString::from(format!("review-diff-directory-{path}")))
                            .h(px(26.0))
                            .flex_1()
                            .min_w_0()
                            .pl(px(7.0 + depth as f32 * 14.0))
                            .pr(px(7.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_default()
                            .when(cursor, |row| row.bg(theme.overlay_strong))
                            .when(!cursor, |row| row.hover(|row| row.bg(theme.overlay)))
                            .child(icon(
                                if expanded {
                                    "icons/chevron-down.svg"
                                } else {
                                    "icons/chevron-right.svg"
                                },
                                10.0,
                                theme.text_ghost,
                            ))
                            .child(icon(
                                if expanded {
                                    "icons/folder-open.svg"
                                } else {
                                    "icons/folder.svg"
                                },
                                13.0,
                                theme.text_tertiary,
                            ))
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "review-diff-directory-label-{path}"
                                    )))
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_size(sp(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_secondary)
                                    .tooltip(Tooltip::text(path.clone()))
                                    .child(name),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let focus =
                                    this.transcript_control_focus("right-panel-diff-tree", cx);
                                focus.focus(window, cx);
                                this.right_panel_diff_tree_cursor = Some(index);
                                this.toggle_right_panel_diff_directory(path.clone(), cx);
                            })),
                    )
                    .into_any_element()
            }
            ReviewDiffTreeRow::File { file_index, depth } => {
                let Some(snapshot) = self.right_panel_diff_snapshot.as_ref() else {
                    return div().h(px(30.0)).into_any_element();
                };
                let Some(file) = snapshot.files.get(file_index) else {
                    return div().h(px(30.0)).into_any_element();
                };
                let path = file.path.clone();
                let (parent_dir, name) = match path.rsplit_once('/') {
                    Some((dir, file_name)) => (Some(dir.to_owned()), file_name.to_owned()),
                    None => (None, path.clone()),
                };
                let selected = self.right_panel_diff_selected_file == Some(file_index);
                let (status, status_color) = match file.status {
                    crate::review_diff::FileStatus::Added => ("A", theme.success),
                    crate::review_diff::FileStatus::Deleted => ("D", theme.danger),
                    crate::review_diff::FileStatus::Binary => ("B", theme.warning),
                    crate::review_diff::FileStatus::Modified => ("M", theme.warning),
                };
                let left_padding = match view_mode {
                    ReviewDiffViewMode::Tree => 23.0 + depth as f32 * 14.0,
                    ReviewDiffViewMode::List => 8.0,
                };
                let outer = Self::render_diff_tree_indent_guides(
                    div()
                        .w_full()
                        .h(px(30.0))
                        .px(px(6.0))
                        .relative()
                        .flex()
                        .items_center(),
                    depth,
                    &theme,
                );
                outer
                    .child(
                        div()
                            .id(SharedString::from(format!("review-diff-tree-file-{path}")))
                            .h(px(26.0))
                            .flex_1()
                            .min_w_0()
                            .pl(px(left_padding))
                            .pr(px(7.0))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_default()
                            .when(selected && cursor, |row| row.bg(theme.overlay_strong))
                            .when(selected ^ cursor, |row| row.bg(theme.overlay))
                            .when(!selected && !cursor, |row| {
                                row.hover(|row| row.bg(theme.overlay))
                            })
                            .child(file_icon(file_icon_for_path(&path), 13.0))
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "review-diff-tree-file-path-{file_index}"
                                    )))
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .items_baseline()
                                    .gap(px(6.0))
                                    .overflow_hidden()
                                    .tooltip(Tooltip::text(path.clone()))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(sp(12.5))
                                            .text_color(if selected {
                                                theme.text
                                            } else {
                                                theme.text_secondary
                                            })
                                            .child(name),
                                    )
                                    .when_some(
                                        (view_mode == ReviewDiffViewMode::List)
                                            .then_some(parent_dir)
                                            .flatten(),
                                        |label, dir| {
                                            label.child(
                                                div()
                                                    .min_w_0()
                                                    .flex_1()
                                                    .truncate()
                                                    .text_size(sp(11.5))
                                                    .text_color(theme.text_tertiary)
                                                    .child(dir),
                                            )
                                        },
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .flex_none()
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(status_color.opacity(0.65))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(sp(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(status_color)
                                    .child(status),
                            )
                            .children(self.review_discard_button(
                                "review-diff-tree",
                                file_index,
                                file,
                                &theme,
                                cx,
                            ))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let focus =
                                    this.transcript_control_focus("right-panel-diff-tree", cx);
                                focus.focus(window, cx);
                                this.right_panel_diff_tree_cursor = Some(index);
                                this.select_right_panel_diff_file(file_index, cx);
                            })),
                    )
                    .into_any_element()
            }
        }
    }

    pub(super) fn render_right_panel_empty_message(
        &self,
        title: String,
        description: String,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::current(cx);
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .pb(px(32.0))
            .child(
                div()
                    .text_size(sp(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(title),
            )
            .child(
                div()
                    .mt(px(6.0))
                    .max_w(px(300.0))
                    .text_center()
                    .text_size(sp(12.5))
                    .line_height(sp(17.0))
                    .text_color(theme.text_tertiary)
                    .child(description),
            )
    }

    /// Re-reads whichever workspace surface is on screen.
    pub(super) fn refresh_workspace_surfaces(&mut self, cx: &mut Context<Self>) {
        if self.files_panel_visible {
            self.refresh_right_panel_working_tree(cx);
        }
        match self.active_right_panel_surface() {
            Some(RightPanelSurface::Diff) => self.refresh_right_panel_diff(cx),
            Some(RightPanelSurface::GitGraph) => {
                if let Some(scope) = self.selected_panel_scope() {
                    self.git_graph_snapshots.invalidate(&scope);
                }
                cx.notify();
            }
            Some(RightPanelSurface::Files | RightPanelSurface::File(_))
                if !self.files_panel_visible =>
            {
                self.refresh_right_panel_working_tree(cx)
            }
            _ => {}
        }
    }

    /// Re-walks the project's working tree.
    ///
    /// `read_dir` plus a `stat` per entry, recursively over expanded
    /// directories — filesystem I/O, so it runs on the background executor and
    /// the panel keeps drawing the previous listing until the result lands.
    /// Called when the tree's inputs change, never from a frame.
    pub(super) fn refresh_right_panel_working_tree(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.selected_panel_scope() else {
            self.right_panel_working_tree.clear();
            self.right_panel_tree_refresh.reset();
            return;
        };
        let Some(generation) = self.right_panel_tree_refresh.begin(scope.clone()) else {
            return;
        };
        cx.notify();
        // The tree on disk moves under us, and the expanded set may just have
        // changed, so a cached listing is only good until something asks again.
        self.working_trees.invalidate(&scope);
        match self.working_trees.read(&scope) {
            Query::Ready(entries) => self.right_panel_working_tree = (*entries).clone(),
            Query::Pending => {}
            Query::Missing(token) => {
                let expanded = self.right_panel_expanded_paths.clone();
                let workspace =
                    waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
                cx.spawn(async move |waku, cx| {
                    let result = cx
                        .background_executor()
                        .spawn({
                            let path = scope.workspace.clone();
                            async move {
                                match workspace.request(
                                    waku_client::WorkspaceOperation::ListTree {
                                        root: path,
                                        expanded_paths: expanded.into_iter().collect(),
                                    },
                                )? {
                                    waku_client::WorkspaceResult::WorkingTree { entries } => {
                                        Ok(entries
                                            .into_iter()
                                            .map(|entry| WorkingTreeEntry {
                                                file_icon: (!entry.is_dir)
                                                    .then(|| file_icon_for_name(&entry.name)),
                                                relative_path: entry.relative_path,
                                                absolute_path: entry.absolute_path,
                                                name: entry.name,
                                                is_dir: entry.is_dir,
                                                expanded: entry.expanded,
                                                depth: entry.depth,
                                            })
                                            .collect::<Vec<_>>())
                                    }
                                    _ => anyhow::bail!(
                                        "the daemon returned an invalid file tree response"
                                    ),
                                }
                            }
                        })
                        .await;
                    waku.update(cx, |waku, cx| {
                        let Some(refresh_again) = waku.right_panel_tree_refresh.finish(generation)
                        else {
                            waku.working_trees.abandon(token);
                            return;
                        };
                        if waku.selected_panel_scope().as_ref() != Some(&scope) {
                            waku.working_trees.abandon(token);
                            return;
                        }
                        match result {
                            Ok(entries) => {
                                if waku.working_trees.fulfill(token, entries.clone())
                                    && !refresh_again
                                {
                                    waku.right_panel_working_tree = entries;
                                }
                            }
                            Err(error) => {
                                waku.working_trees.abandon(token);
                                waku.show_toast(tr!(
                                    "files.refresh_failed",
                                    error = error.to_string()
                                ));
                            }
                        }
                        if refresh_again {
                            // Use the latest expanded paths, including clicks made during the read.
                            waku.refresh_right_panel_working_tree(cx);
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    fn review_diff_source_label(&self, source: ReviewDiffSource) -> String {
        match source {
            ReviewDiffSource::Uncommitted => tr!("diff.source_uncommitted"),
            ReviewDiffSource::Unstaged => tr!("diff.source_unstaged"),
            ReviewDiffSource::Staged => tr!("diff.source_staged"),
            ReviewDiffSource::Committed => tr!("diff.source_committed"),
            ReviewDiffSource::Branch => tr!("diff.source_branch"),
        }
    }

    pub(super) fn set_right_panel_diff_source(
        &mut self,
        source: ReviewDiffSource,
        cx: &mut Context<Self>,
    ) {
        if self.right_panel_diff_source != source {
            self.right_panel_diff_selection.clear();
            self.right_panel_diff_source = source;
            self.right_panel_diff_snapshot = None;
            self.right_panel_diff_error = None;
            self.right_panel_diff_selected_file = None;
            self.right_panel_diff_expanded_paths.clear();
            self.right_panel_diff_tree_cursor = None;
            self.right_panel_diff_tree_rows.borrow_mut().clear();
            self.right_panel_diff_tree_list_state.reset(0);
            self.right_panel_diff_list_state.reset(0);
        }
        self.open_right_panel_surface(RightPanelSurface::Diff, cx);
    }

    /// Captures one stable Git range and turns it into render-ready rows. Git,
    /// patch parsing, and syntax tokenization all stay off the UI thread; the
    /// generation check prevents an old source or session from landing late.
    pub(super) fn refresh_right_panel_diff(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.selected_panel_scope() else {
            self.right_panel_diff_selection.clear();
            self.right_panel_diff_snapshot = None;
            self.right_panel_diff_refresh.reset();
            self.right_panel_diff_error = Some(tr!("diff.unavailable"));
            return;
        };

        let source = self.right_panel_diff_source;
        let project_path = scope.workspace.clone();
        let Some(generation) = self.right_panel_diff_refresh.begin((scope, source)) else {
            return;
        };
        let previous = self.right_panel_diff_snapshot.clone();
        self.right_panel_diff_error = None;
        cx.notify();

        let workspace = waku_client::WorkspaceClient::for_daemon(self.selected_daemon().clone());
        cx.spawn(async move |waku, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let project_path = project_path.clone();
                    async move {
                        match workspace.request(
                            waku_client::WorkspaceOperation::CollectReviewDiff {
                                cwd: project_path,
                                source: crate::review_diff::wire_source(source),
                            },
                        )? {
                            waku_client::WorkspaceResult::ReviewDiff { data } => {
                                let snapshot = crate::review_diff::parse_review(source, data);
                                // Identical results must not reset scrolling or erase selected text.
                                Ok(previous
                                    .as_ref()
                                    .is_none_or(|old| !old.same_review(&snapshot))
                                    .then_some(snapshot))
                            }
                            _ => anyhow::bail!("the daemon returned an invalid diff response"),
                        }
                    }
                })
                .await;
            waku.update(cx, |waku, cx| {
                let Some(refresh_again) = waku.right_panel_diff_refresh.finish(generation) else {
                    return;
                };
                let still_current = waku.right_panel_diff_source == source
                    && waku
                        .selected_workspace_path()
                        .is_some_and(|path| path == project_path);
                if !still_current {
                    return;
                }

                match result {
                    Ok(Some(snapshot)) => waku.apply_review_refresh(snapshot, cx),
                    Ok(None) => {}
                    Err(error) => {
                        let message = error.to_string();
                        if waku.right_panel_diff_snapshot.is_some() {
                            waku.show_toast(tr!("diff.refresh_failed", error = message));
                        } else {
                            waku.right_panel_diff_error = Some(message);
                        }
                    }
                }
                if refresh_again {
                    waku.refresh_right_panel_diff(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn sync_right_panel_diff_tree_rows(&mut self, cx: &mut Context<Self>) {
        let filter = self.right_panel_diff_filter.read(cx).content().to_owned();
        let previous_cursor_row = self
            .right_panel_diff_tree_cursor
            .and_then(|index| self.right_panel_diff_tree_rows.borrow().get(index).cloned());
        let rows = self
            .right_panel_diff_snapshot
            .as_ref()
            .map_or_else(Vec::new, |snapshot| {
                review_diff_tree_rows(
                    &snapshot.files,
                    &self.right_panel_diff_expanded_paths,
                    &filter,
                    self.right_panel_diff_view_mode,
                )
            });
        let cursor = previous_cursor_row
            .as_ref()
            .and_then(|previous| {
                rows.iter().position(|row| match (previous, row) {
                    (
                        ReviewDiffTreeRow::Directory { path: left, .. },
                        ReviewDiffTreeRow::Directory { path: right, .. },
                    ) => left == right,
                    (
                        ReviewDiffTreeRow::File {
                            file_index: left, ..
                        },
                        ReviewDiffTreeRow::File {
                            file_index: right, ..
                        },
                    ) => left == right,
                    _ => false,
                })
            })
            .or_else(|| {
                self.right_panel_diff_selected_file.and_then(|selected| {
                    rows.iter().position(|row| {
                        matches!(
                            row,
                            ReviewDiffTreeRow::File { file_index, .. }
                                if *file_index == selected
                        )
                    })
                })
            })
            .or_else(|| (!rows.is_empty()).then_some(0));
        let row_count = rows.len();
        *self.right_panel_diff_tree_rows.borrow_mut() = rows;
        self.right_panel_diff_tree_cursor = cursor;
        self.right_panel_diff_tree_list_state
            .reset_with_uniform_height(row_count, px(30.0));
    }

    fn toggle_right_panel_diff_view_mode(&mut self, cx: &mut Context<Self>) {
        self.right_panel_diff_view_mode = match self.right_panel_diff_view_mode {
            ReviewDiffViewMode::Tree => ReviewDiffViewMode::List,
            ReviewDiffViewMode::List => ReviewDiffViewMode::Tree,
        };
        self.sync_right_panel_diff_tree_rows(cx);
        cx.notify();
    }

    fn toggle_right_panel_diff_expand_all(&mut self, cx: &mut Context<Self>) {
        let any_expanded = self
            .right_panel_diff_tree_rows
            .borrow()
            .iter()
            .any(|row| matches!(row, ReviewDiffTreeRow::Directory { expanded: true, .. }));
        if any_expanded {
            self.right_panel_diff_expanded_paths.clear();
        } else if let Some(snapshot) = &self.right_panel_diff_snapshot {
            self.right_panel_diff_expanded_paths = review_diff_directory_paths(&snapshot.files);
        }
        self.sync_right_panel_diff_tree_rows(cx);
        cx.notify();
    }

    fn toggle_right_panel_diff_directory(&mut self, path: String, cx: &mut Context<Self>) {
        if !self.right_panel_diff_expanded_paths.remove(&path) {
            self.right_panel_diff_expanded_paths.insert(path);
        }
        self.sync_right_panel_diff_tree_rows(cx);
        cx.notify();
    }

    fn select_right_panel_diff_file(&mut self, file_index: usize, cx: &mut Context<Self>) {
        self.right_panel_diff_selected_file = Some(file_index);
        if let Some(line) = self
            .right_panel_diff_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.files.get(file_index))
            .and_then(|file| file.diff_line)
        {
            // `scroll_to_reveal_item` bottom-aligns targets below the viewport,
            // which can reveal only the file header and leave its diff body
            // off-screen. A tree selection is an explicit jump, so top-anchor
            // the header and expose the content immediately below it.
            self.right_panel_diff_list_state
                .scroll_to(gpui::ListOffset {
                    item_ix: line,
                    offset_in_item: px(0.0),
                });
        }
        cx.notify();
    }

    fn right_panel_diff_tree_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.right_panel_diff_tree_rows.borrow().clone();
        if rows.is_empty() {
            return;
        }
        let current = self
            .right_panel_diff_tree_cursor
            .filter(|index| *index < rows.len())
            .unwrap_or(0);
        let key = event.keystroke.key.as_str();
        let target = match key {
            "up" => Some(current.saturating_sub(1)),
            "down" => Some((current + 1).min(rows.len() - 1)),
            "home" => Some(0),
            "end" => Some(rows.len() - 1),
            "left" => match &rows[current] {
                ReviewDiffTreeRow::Directory {
                    path,
                    expanded: true,
                    ..
                } => {
                    self.toggle_right_panel_diff_directory(path.clone(), cx);
                    None
                }
                ReviewDiffTreeRow::Directory { depth, .. }
                | ReviewDiffTreeRow::File { depth, .. } => {
                    rows[..current].iter().rposition(|row| {
                        matches!(
                            row,
                            ReviewDiffTreeRow::Directory {
                                depth: parent_depth,
                                ..
                            } if *parent_depth < *depth
                        )
                    })
                }
            },
            "right" => match &rows[current] {
                ReviewDiffTreeRow::Directory {
                    path,
                    expanded: false,
                    ..
                } => {
                    self.toggle_right_panel_diff_directory(path.clone(), cx);
                    None
                }
                ReviewDiffTreeRow::Directory { depth, .. }
                    if rows.get(current + 1).is_some_and(|row| match row {
                        ReviewDiffTreeRow::Directory {
                            depth: child_depth, ..
                        }
                        | ReviewDiffTreeRow::File {
                            depth: child_depth, ..
                        } => child_depth > depth,
                    }) =>
                {
                    Some(current + 1)
                }
                _ => None,
            },
            "enter" | "space" => {
                match &rows[current] {
                    ReviewDiffTreeRow::Directory { path, .. } => {
                        self.toggle_right_panel_diff_directory(path.clone(), cx)
                    }
                    ReviewDiffTreeRow::File { file_index, .. } => {
                        self.select_right_panel_diff_file(*file_index, cx)
                    }
                }
                None
            }
            _ => return,
        };
        if let Some(target) = target {
            self.right_panel_diff_tree_cursor = Some(target);
            self.right_panel_diff_tree_list_state
                .scroll_to_reveal_item(target);
            cx.notify();
        }
        cx.stop_propagation();
    }
}
