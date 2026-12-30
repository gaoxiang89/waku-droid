use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::git::{
    BranchSnapshot, CommitSnapshot, GitCommitDetail, GitDiffSpec, GitFileDiff, GitGraphAction,
    GitGraphFile, GitGraphSnapshot,
};

/// File-name prefix of the temporary sibling an upload writes before
/// `CommitFileUpload` moves it onto its destination.
pub const UPLOAD_TEMP_PREFIX: &str = ".narel-upload-";
/// File-name suffix of the temporary sibling an upload writes before
/// `CommitFileUpload` moves it onto its destination.
pub const UPLOAD_TEMP_SUFFIX: &str = ".partial";

/// Error substring returned when `WriteTextFile` detects that the file on disk
/// no longer matches the fingerprint of the content the editor loaded.
pub const TEXT_FILE_CONFLICT_ERROR: &str = "the file changed on disk since it was opened";

/// On-disk text encoding of an editable workspace file. The daemon decodes the
/// file with this encoding when it is opened and re-encodes with the same one
/// when it is saved, so legacy sources (for example GBK-encoded C files for
/// embedded toolchains) round-trip without being silently rewritten as UTF-8.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum TextFileEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Gb18030,
    Big5,
    ShiftJis,
    EucJp,
    EucKr,
    Windows1252,
    Windows1251,
}

/// Computes a stable content fingerprint (FNV-1a 64 over UTF-8 bytes) formatted
/// as `<byte_len>:<hex_hash>` for detecting external edits before saving.
pub fn text_fingerprint(content: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in content.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{}:{hash:016x}", content.len())
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ReviewDiffSource {
    Uncommitted,
    Unstaged,
    Staged,
    Committed,
    Branch,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ReviewDiffData {
    pub source: ReviewDiffSource,
    /// Immutable Git objects used to validate the file before a discard.
    pub from: String,
    pub to: String,
    pub numstat: String,
    pub patch: String,
    pub complete_context: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct WorkingTreeEntry {
    pub relative_path: String,
    #[ts(type = "string")]
    pub absolute_path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub expanded: bool,
    pub depth: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DownloadDirectoryEntry {
    pub name: String,
    /// A regular file's size, or `None` for a directory.
    pub file_bytes: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum WorkspaceOperation {
    /// Renew a short native-watch lease and read its in-memory change counters.
    WatchChanges {
        client_id: Uuid,
        #[ts(type = "string")]
        root: PathBuf,
        /// Non-recursive directories visible in Files, relative to root.
        #[ts(type = "string[]")]
        directories: Vec<PathBuf>,
        /// Live Review needs the non-ignored source tree; Files alone does not.
        recursive: bool,
        watch_git: bool,
    },
    ListTree {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string[]")]
        expanded_paths: Vec<PathBuf>,
    },
    BrowseDirectory {
        #[ts(type = "string | null")]
        path: Option<PathBuf>,
    },
    /// Resolve a user-supplied workspace path on the daemon host (expanding
    /// leading `~`, resolving a file to its parent directory, canonicalizing,
    /// and stripping any Windows verbatim prefix).
    ResolvePath { path: String },
    ReadTextFile {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        relative_path: PathBuf,
    },
    WriteTextFile {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        relative_path: PathBuf,
        content: String,
        /// Fingerprint of the content the editor loaded; the daemon refuses the
        /// write when the file on disk no longer matches; `None` overwrites
        /// unconditionally.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_fingerprint: Option<String>,
        /// Encoding the editor opened the file with; the daemon writes the
        /// saved text back in the same encoding.
        #[serde(default)]
        encoding: TextFileEncoding,
    },
    /// Reads one bounded chunk of a file starting at `offset`, so arbitrarily
    /// large files travel as many small messages instead of one that the wire
    /// limit rejects. `total_bytes` on the response carries the current file
    /// length, letting callers drive progress without a separate stat.
    ReadFileChunk {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        relative_path: PathBuf,
        offset: u64,
        /// Bytes requested; the daemon clamps this to its own per-chunk cap.
        length: u64,
    },
    /// List one directory for a download, without following links.
    ListDownloadDirectory {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        relative_path: PathBuf,
    },
    /// Like `ReadFileChunk`, but refuses links in the folder being downloaded.
    ReadDownloadFileChunk {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        relative_path: PathBuf,
        offset: u64,
        length: u64,
    },
    /// Checks which workspace-relative paths currently exist on the daemon host
    /// (using `symlink_metadata`, so broken symlinks also count as existing).
    CheckPathsExist {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string[]")]
        relative_paths: Vec<PathBuf>,
    },
    /// Ensures a directory exists inside the workspace. Idempotent when `path`
    /// is already a directory; replaces a file/symlink only when `overwrite` is true.
    EnsureDirectory {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        relative_path: PathBuf,
        overwrite: bool,
    },
    /// Writes one bounded chunk of a file starting at `offset`, creating parent
    /// directories as needed. `offset == 0` creates or truncates the file
    /// (refusing to replace an existing path unless `overwrite` is true); later
    /// offsets write at `offset` in the existing regular file.
    WriteFileChunk {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        relative_path: PathBuf,
        offset: u64,
        /// Base64-encoded chunk bytes, capped at `MAX_FILE_CHUNK_BYTES` (8 MiB) decoded.
        bytes: String,
        overwrite: bool,
    },
    /// Moves a completed upload from its temporary sibling (named
    /// `UPLOAD_TEMP_PREFIX…UPLOAD_TEMP_SUFFIX`, in the destination's directory)
    /// onto `relative_path`. An existing destination is replaced only when
    /// `overwrite` is true, and only after every chunk has landed, so a failed
    /// or canceled upload never truncates the file it was replacing.
    CommitFileUpload {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        temp_relative_path: PathBuf,
        #[ts(type = "string")]
        relative_path: PathBuf,
        overwrite: bool,
        /// Replace an existing directory at the destination; only for a top-level item the user confirmed.
        #[serde(default)]
        replace_directory: bool,
    },
    RenamePath {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        from_relative_path: PathBuf,
        #[ts(type = "string")]
        to_relative_path: PathBuf,
    },
    CreateFile {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        relative_path: PathBuf,
    },
    CreateDirectory {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        relative_path: PathBuf,
    },
    DeletePath {
        #[ts(type = "string")]
        root: PathBuf,
        #[ts(type = "string")]
        relative_path: PathBuf,
    },
    InspectBranches {
        #[ts(type = "string")]
        cwd: PathBuf,
    },
    CheckoutBranch {
        #[ts(type = "string")]
        cwd: PathBuf,
        branch: String,
        create: bool,
    },
    InspectCommit {
        #[ts(type = "string")]
        cwd: PathBuf,
    },
    Commit {
        #[ts(type = "string")]
        cwd: PathBuf,
        message: String,
        include_unstaged: bool,
        push: bool,
    },
    Push {
        #[ts(type = "string")]
        cwd: PathBuf,
    },
    CollectReviewDiff {
        #[ts(type = "string")]
        cwd: PathBuf,
        source: ReviewDiffSource,
    },
    /// Discard only the reviewed change, refusing newer or hidden edits.
    DiscardReviewFile {
        #[ts(type = "string")]
        cwd: PathBuf,
        source: ReviewDiffSource,
        path: String,
        from: String,
        to: String,
        /// The confirmation explicitly warned that the file will be removed.
        remove_file: bool,
    },
    /// Commit graph for the right-panel Git Graph. `limit` is a page size;
    /// the daemon clamps it.
    InspectGitGraph {
        #[ts(type = "string")]
        cwd: PathBuf,
        limit: u32,
    },
    /// Message body and name-status for one commit. The hash is a full object
    /// id; the daemon rejects anything that is not hex.
    InspectGitCommit {
        #[ts(type = "string")]
        cwd: PathBuf,
        hash: String,
    },
    /// Name-status between two commits, for the Git Graph's compare view.
    InspectGitCompare {
        #[ts(type = "string")]
        cwd: PathBuf,
        from: String,
        to: String,
    },
    /// One file's patch for the Git Graph's inline diff. `old_path` is the
    /// rename source, so the patch pairs both sides.
    InspectGitFileDiff {
        #[ts(type = "string")]
        cwd: PathBuf,
        spec: GitDiffSpec,
        path: String,
        old_path: Option<String>,
    },
    /// Runs one Git Graph context-menu action and answers with the fresh
    /// branch snapshot, since most actions move `HEAD` or a branch.
    RunGitGraphAction {
        #[ts(type = "string")]
        cwd: PathBuf,
        action: GitGraphAction,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum WorkspaceResult {
    Changes {
        state: WorkspaceWatchState,
    },
    Ack,
    WorkingTree {
        entries: Vec<WorkingTreeEntry>,
    },
    Directory {
        #[ts(type = "string")]
        path: PathBuf,
        #[ts(type = "string | null")]
        parent: Option<PathBuf>,
        #[ts(type = "string")]
        home: PathBuf,
        #[ts(type = "string")]
        filesystem_root: PathBuf,
        entries: Vec<WorkingTreeEntry>,
    },
    ResolvedPath {
        path: String,
    },
    TextFile {
        content: String,
        #[serde(default)]
        encoding: TextFileEncoding,
    },
    FileChunk {
        /// Base64-encoded file bytes at the requested offset, matching the
        /// blob command framing.
        bytes: String,
        /// File length in bytes when the chunk was read.
        total_bytes: u64,
    },
    DownloadDirectory {
        entries: Vec<DownloadDirectoryEntry>,
    },
    ExistingPaths {
        #[ts(type = "string[]")]
        relative_paths: Vec<PathBuf>,
    },
    Branches {
        snapshot: Option<BranchSnapshot>,
    },
    BranchChanged {
        snapshot: BranchSnapshot,
    },
    CommitSnapshot {
        snapshot: CommitSnapshot,
    },
    Bool {
        value: bool,
    },
    ReviewDiff {
        data: ReviewDiffData,
    },
    GitGraph {
        snapshot: Option<GitGraphSnapshot>,
    },
    GitCommit {
        detail: GitCommitDetail,
    },
    GitCompare {
        files: Vec<GitGraphFile>,
    },
    GitFileDiff {
        diff: GitFileDiff,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceWatchState {
    pub epoch: Uuid,
    pub tree: u64,
    pub content: u64,
    pub worktree: u64,
    pub git: u64,
    pub ready: bool,
    /// Native watching failed or reached its resource budget. Manual refresh
    /// and activation refresh remain available; no full-tree polling fallback.
    pub limited: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_fingerprint_is_stable_and_distinguishes_changes() {
        let a1 = text_fingerprint("hello\nworld\n");
        let a2 = text_fingerprint("hello\nworld\n");
        let b = text_fingerprint("hello\nworld!");
        let empty = text_fingerprint("");

        assert_eq!(a1, a2);
        assert_ne!(a1, b);
        assert_ne!(a1, empty);
        assert!(a1.starts_with("12:"));
        assert!(empty.starts_with("0:"));
    }
}
