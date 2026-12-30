//! Daemon-owned workspace filesystem and Git API.
//!
//! Paths in this module always name resources on the daemon host. A client
//! may display them, but must never reinterpret them against its own machine.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Output;

use anyhow::{Context as _, anyhow, bail};
use base64::Engine as _;
use waku_protocol::workspace::{
    DownloadDirectoryEntry, TEXT_FILE_CONFLICT_ERROR, TextFileEncoding, UPLOAD_TEMP_PREFIX,
    UPLOAD_TEMP_SUFFIX, text_fingerprint,
};

const MAX_HYDRATED_PATCH_BYTES: usize = 32 * 1024 * 1024;
/// One chunk of a streamed file download, before base64. The 4/3 inflation
/// plus the JSON envelope keeps even a maximum chunk far below the daemon
/// wire's per-message cap, so no whole-file read can ever be assembled into
/// a single oversized response.
const MAX_FILE_CHUNK_BYTES: usize = 8 * 1024 * 1024;
/// Maximum file size opened directly in the text editor.
const MAX_EDITABLE_TEXT_BYTES: u64 = 8 * 1024 * 1024;
const BINARY_SNIFF_BYTES: usize = 8 * 1024;
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

pub use waku_protocol::workspace::{
    ReviewDiffData, ReviewDiffSource, WorkingTreeEntry, WorkspaceOperation, WorkspaceResult,
};

pub fn execute(operation: WorkspaceOperation) -> anyhow::Result<WorkspaceResult> {
    Ok(match operation {
        WorkspaceOperation::WatchChanges {
            client_id,
            root,
            directories,
            recursive,
            watch_git,
        } => WorkspaceResult::Changes {
            state: crate::workspace_watch::poll(
                client_id,
                root,
                directories,
                recursive,
                watch_git,
            )?,
        },
        WorkspaceOperation::ListTree {
            root,
            expanded_paths,
        } => WorkspaceResult::WorkingTree {
            entries: list_tree(&root, &expanded_paths.into_iter().collect()),
        },
        WorkspaceOperation::BrowseDirectory { path } => {
            let home = dirs::home_dir().ok_or_else(|| anyhow!("home directory is unavailable"))?;
            #[cfg(windows)]
            if path.as_deref() == Some(Path::new("")) {
                return Ok(WorkspaceResult::Directory {
                    path: PathBuf::new(),
                    parent: None,
                    entries: list_logical_drives(),
                    home,
                    filesystem_root: PathBuf::new(),
                });
            }
            #[cfg(windows)]
            let requested = path.as_deref().map(|candidate| {
                let raw = candidate.to_string_lossy();
                let bytes = raw.as_bytes();
                if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                    PathBuf::from(format!("{raw}\\"))
                } else {
                    candidate.to_path_buf()
                }
            });
            #[cfg(not(windows))]
            let requested = path;
            let target = requested.as_deref().unwrap_or(&home);
            let path = strip_windows_verbatim(
                fs::canonicalize(target)
                    .with_context(|| format!("could not open directory {}", target.display()))?,
            );
            if !fs::metadata(&path)?.is_dir() {
                bail!("not a directory: {}", path.display());
            }
            let filesystem_root = path
                .ancestors()
                .last()
                .map(Path::to_owned)
                .unwrap_or_else(|| path.clone());
            #[cfg(windows)]
            let parent = Some(path.parent().map(Path::to_owned).unwrap_or_default());
            #[cfg(not(windows))]
            let parent = path.parent().map(Path::to_owned);
            WorkspaceResult::Directory {
                parent,
                entries: list_directory(&path)?,
                path,
                home,
                filesystem_root,
            }
        }
        WorkspaceOperation::ResolvePath { path } => WorkspaceResult::ResolvedPath {
            path: resolve_workspace_directory(&path)?
                .to_string_lossy()
                .into_owned(),
        },
        WorkspaceOperation::ReadTextFile {
            root,
            relative_path,
        } => {
            let (content, encoding) =
                read_editable_text(&resolve_workspace_path(&root, &relative_path)?)?;
            WorkspaceResult::TextFile { content, encoding }
        }
        WorkspaceOperation::WriteTextFile {
            root,
            relative_path,
            content,
            expected_fingerprint,
            encoding,
        } => {
            write_text_file(
                &resolve_workspace_path(&root, &relative_path)?,
                &content,
                expected_fingerprint.as_deref(),
                encoding,
            )?;
            WorkspaceResult::Ack
        }
        WorkspaceOperation::ReadFileChunk {
            root,
            relative_path,
            offset,
            length,
        } => read_file_chunk(
            &resolve_workspace_path(&root, &relative_path)?,
            offset,
            length,
            false,
        )?,
        WorkspaceOperation::ListDownloadDirectory {
            root,
            relative_path,
        } => WorkspaceResult::DownloadDirectory {
            entries: list_download_directory(&resolve_non_symlink_parents(&root, &relative_path)?)?,
        },
        WorkspaceOperation::ReadDownloadFileChunk {
            root,
            relative_path,
            offset,
            length,
        } => read_file_chunk(
            &resolve_non_symlink_parents(&root, &relative_path)?,
            offset,
            length,
            true,
        )?,
        WorkspaceOperation::CheckPathsExist {
            root,
            relative_paths,
        } => WorkspaceResult::ExistingPaths {
            relative_paths: check_paths_exist(&root, relative_paths)?,
        },
        WorkspaceOperation::EnsureDirectory {
            root,
            relative_path,
            overwrite,
        } => {
            ensure_directory(&root, &relative_path, overwrite)?;
            WorkspaceResult::Ack
        }
        WorkspaceOperation::WriteFileChunk {
            root,
            relative_path,
            offset,
            bytes,
            overwrite,
        } => {
            write_file_chunk(&root, &relative_path, offset, &bytes, overwrite)?;
            WorkspaceResult::Ack
        }
        WorkspaceOperation::CommitFileUpload {
            root,
            temp_relative_path,
            relative_path,
            overwrite,
            replace_directory,
        } => {
            commit_file_upload(
                &root,
                &temp_relative_path,
                &relative_path,
                overwrite,
                replace_directory,
            )?;
            WorkspaceResult::Ack
        }
        WorkspaceOperation::RenamePath {
            root,
            from_relative_path,
            to_relative_path,
        } => {
            let from = resolve_workspace_path(&root, &from_relative_path)?;
            let to = resolve_workspace_path(&root, &to_relative_path)?;
            if fs::symlink_metadata(&to).is_ok() && !is_case_only_rename(&from, &to) {
                bail!(
                    "{} already exists in the destination directory",
                    to.display()
                );
            }
            fs::rename(&from, &to)
                .with_context(|| format!("could not rename {}", from.display()))?;
            WorkspaceResult::Ack
        }
        WorkspaceOperation::CreateFile {
            root,
            relative_path,
        } => {
            let path = resolve_workspace_path(&root, &relative_path)?;
            if fs::symlink_metadata(&path).is_ok() {
                bail!("{} already exists", path.display());
            }
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("could not create directory {}", parent.display()))?;
            }
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .with_context(|| format!("could not create file {}", path.display()))?;
            WorkspaceResult::Ack
        }
        WorkspaceOperation::CreateDirectory {
            root,
            relative_path,
        } => {
            let path = resolve_workspace_path(&root, &relative_path)?;
            if fs::symlink_metadata(&path).is_ok() {
                bail!("{} already exists", path.display());
            }
            fs::create_dir_all(&path)
                .with_context(|| format!("could not create directory {}", path.display()))?;
            WorkspaceResult::Ack
        }
        WorkspaceOperation::DeletePath {
            root,
            relative_path,
        } => {
            let path = resolve_workspace_path(&root, &relative_path)?;
            let metadata = fs::symlink_metadata(&path)
                .with_context(|| format!("could not inspect {}", path.display()))?;
            if metadata.file_type().is_dir() {
                fs::remove_dir_all(&path)
                    .with_context(|| format!("could not remove directory {}", path.display()))?;
            } else {
                // Links (including Windows directory symlinks and junctions) are removed, never followed.
                remove_non_dir(&path, &metadata)?;
            }
            WorkspaceResult::Ack
        }
        WorkspaceOperation::InspectBranches { cwd } => WorkspaceResult::Branches {
            snapshot: crate::git_branch::inspect(&cwd)?,
        },
        WorkspaceOperation::CheckoutBranch {
            cwd,
            branch,
            create,
        } => WorkspaceResult::BranchChanged {
            snapshot: if create {
                crate::git_branch::create_and_checkout(&cwd, &branch)?
            } else {
                crate::git_branch::checkout(&cwd, &branch)?
            },
        },
        WorkspaceOperation::InspectCommit { cwd } => WorkspaceResult::CommitSnapshot {
            snapshot: crate::git_commit::inspect(&cwd)?,
        },
        WorkspaceOperation::Commit {
            cwd,
            message,
            include_unstaged,
            push,
        } => {
            crate::git_commit::commit(&cwd, &message, include_unstaged)?;
            if push {
                crate::git_commit::push(&cwd)?;
            }
            WorkspaceResult::Ack
        }
        WorkspaceOperation::Push { cwd } => {
            crate::git_commit::push(&cwd)?;
            WorkspaceResult::Ack
        }
        WorkspaceOperation::CollectReviewDiff { cwd, source } => WorkspaceResult::ReviewDiff {
            data: collect_review_diff(&cwd, source)?,
        },
        WorkspaceOperation::DiscardReviewFile {
            cwd,
            source,
            path,
            from,
            to,
            remove_file,
        } => {
            discard_review_file(&cwd, source, &path, &from, &to, remove_file)?;
            WorkspaceResult::Ack
        }
        WorkspaceOperation::InspectGitGraph { cwd, limit } => WorkspaceResult::GitGraph {
            snapshot: crate::git_graph::inspect(&cwd, limit)?,
        },
        WorkspaceOperation::InspectGitCommit { cwd, hash } => WorkspaceResult::GitCommit {
            detail: crate::git_graph::commit_detail(&cwd, &hash)?,
        },
        WorkspaceOperation::InspectGitCompare { cwd, from, to } => WorkspaceResult::GitCompare {
            files: crate::git_graph_ops::compare_files(&cwd, &from, &to)?,
        },
        WorkspaceOperation::InspectGitFileDiff {
            cwd,
            spec,
            path,
            old_path,
        } => WorkspaceResult::GitFileDiff {
            diff: crate::git_graph_ops::file_diff(&cwd, &spec, &path, old_path.as_deref())?,
        },
        WorkspaceOperation::RunGitGraphAction { cwd, action } => WorkspaceResult::Branches {
            snapshot: crate::git_graph_ops::run_action(&cwd, &action)?,
        },
    })
}

fn resolve_workspace_path(root: &Path, relative: &Path) -> anyhow::Result<PathBuf> {
    if relative.as_os_str().is_empty() || relative.is_absolute() {
        bail!("workspace path must be a non-empty relative path");
    }
    let mut resolved = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            bail!("workspace path must be a non-empty relative path");
        };
        resolved.push(part);
    }
    Ok(resolved)
}

/// Resolves `relative` inside `root` while refusing to traverse any existing
/// intermediate parent directory that is a symbolic link.
fn resolve_non_symlink_parents(root: &Path, relative: &Path) -> anyhow::Result<PathBuf> {
    let path = resolve_workspace_path(root, relative)?;
    let mut current = root.to_path_buf();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        if components.peek().is_none() {
            break;
        }
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!("refusing to traverse symlink outside workspace");
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(path)
}

fn list_download_directory(path: &Path) -> anyhow::Result<Vec<DownloadDirectoryEntry>> {
    let inspect = || format!("could not inspect {}", path.display());
    if !fs::symlink_metadata(path).with_context(inspect)?.is_dir() {
        bail!("not a regular directory: {}", path.display());
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(path).with_context(inspect)? {
        let entry = entry.with_context(inspect)?;
        let metadata = entry
            .metadata()
            .with_context(|| format!("could not inspect {}", entry.path().display()))?;
        let file_bytes = if metadata.is_dir() {
            None
        } else if metadata.is_file() {
            Some(metadata.len())
        } else {
            continue;
        };
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow!("a name in {} is not valid UTF-8", path.display()))?;
        entries.push(DownloadDirectoryEntry { name, file_bytes });
    }
    Ok(entries)
}

fn editable_text_too_large(path: &Path, byte_len: u64) -> anyhow::Error {
    anyhow!(
        "{} is too large to open in the editor ({:.1} MB; the limit is 8 MB)",
        path.display(),
        byte_len as f64 / (1024.0 * 1024.0),
    )
}

/// Reads a text file for the editor, rejecting directories, files over
/// `MAX_EDITABLE_TEXT_BYTES`, binary files (NUL in the first 8 KiB), and bytes
/// that decode as neither UTF-8 nor GB18030. Returns the decoded text together
/// with the encoding it was stored in so a save can write it back unchanged.
fn read_editable_text(path: &Path) -> anyhow::Result<(String, TextFileEncoding)> {
    use std::io::Read as _;

    let metadata =
        fs::metadata(path).with_context(|| format!("could not open file {}", path.display()))?;
    if metadata.is_dir() {
        bail!("not a file: {}", path.display());
    }
    if metadata.len() > MAX_EDITABLE_TEXT_BYTES {
        return Err(editable_text_too_large(path, metadata.len()));
    }

    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    fs::File::open(path)
        .with_context(|| format!("could not open file {}", path.display()))?
        .take(MAX_EDITABLE_TEXT_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("could not read file {}", path.display()))?;
    if bytes.len() as u64 > MAX_EDITABLE_TEXT_BYTES {
        return Err(editable_text_too_large(path, bytes.len() as u64));
    }

    decode_editable_text(path, bytes)
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> Option<String> {
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| {
            if little_endian {
                u16::from_le_bytes([chunk[0], chunk[1]])
            } else {
                u16::from_be_bytes([chunk[0], chunk[1]])
            }
        })
        .collect();
    String::from_utf16(&units).ok()
}

/// Fallback candidates when chardetng's guess is outside `TextFileEncoding`.
/// Single-byte windows-1252 goes last because it decodes every byte sequence.
const LEGACY_TEXT_ENCODINGS: &[(&encoding_rs::Encoding, TextFileEncoding)] = &[
    (encoding_rs::GB18030, TextFileEncoding::Gb18030),
    (encoding_rs::BIG5, TextFileEncoding::Big5),
    (encoding_rs::SHIFT_JIS, TextFileEncoding::ShiftJis),
    (encoding_rs::EUC_KR, TextFileEncoding::EucKr),
    (encoding_rs::EUC_JP, TextFileEncoding::EucJp),
    (encoding_rs::WINDOWS_1251, TextFileEncoding::Windows1251),
    (encoding_rs::WINDOWS_1252, TextFileEncoding::Windows1252),
];

fn legacy_encoding_for(encoding: TextFileEncoding) -> Option<&'static encoding_rs::Encoding> {
    match encoding {
        TextFileEncoding::Gb18030 => Some(encoding_rs::GB18030),
        TextFileEncoding::Big5 => Some(encoding_rs::BIG5),
        TextFileEncoding::ShiftJis => Some(encoding_rs::SHIFT_JIS),
        TextFileEncoding::EucJp => Some(encoding_rs::EUC_JP),
        TextFileEncoding::EucKr => Some(encoding_rs::EUC_KR),
        TextFileEncoding::Windows1252 => Some(encoding_rs::WINDOWS_1252),
        TextFileEncoding::Windows1251 => Some(encoding_rs::WINDOWS_1251),
        _ => None,
    }
}

/// Asks `chardetng` (the detector Firefox uses) which legacy encoding the
/// bytes look like, mapping its answer to one of the encodings we can write
/// back. Returns `None` when the guess is not one of the supported encodings.
fn detect_legacy_encoding(bytes: &[u8]) -> Option<(&'static encoding_rs::Encoding, TextFileEncoding)> {
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    let guessed = detector.guess(None, chardetng::Utf8Detection::Deny);
    let label = match guessed.name() {
        "GBK" | "gb18030" => TextFileEncoding::Gb18030,
        "Big5" => TextFileEncoding::Big5,
        "Shift_JIS" => TextFileEncoding::ShiftJis,
        "EUC-JP" => TextFileEncoding::EucJp,
        "EUC-KR" => TextFileEncoding::EucKr,
        "windows-1252" => TextFileEncoding::Windows1252,
        "windows-1251" => TextFileEncoding::Windows1251,
        _ => return None,
    };
    legacy_encoding_for(label).map(|encoding| (encoding, label))
}

/// Decodes editor bytes, honouring a BOM for UTF-8/UTF-16 and falling back to
/// common legacy encodings when the bytes are not valid UTF-8.
fn decode_editable_text(
    path: &Path,
    bytes: Vec<u8>,
) -> anyhow::Result<(String, TextFileEncoding)> {
    if let Some(rest) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        let content = String::from_utf8(rest.to_vec())
            .map_err(|_| anyhow!("{} is not valid UTF-8 text", path.display()))?;
        return Ok((content, TextFileEncoding::Utf8Bom));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let content = decode_utf16(rest, true).ok_or_else(|| {
            anyhow!(
                "{} is not UTF-8 or a supported legacy text encoding",
                path.display()
            )
        })?;
        return Ok((content, TextFileEncoding::Utf16Le));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        let content = decode_utf16(rest, false).ok_or_else(|| {
            anyhow!(
                "{} is not UTF-8 or a supported legacy text encoding",
                path.display()
            )
        })?;
        return Ok((content, TextFileEncoding::Utf16Be));
    }

    let sniff_len = bytes.len().min(BINARY_SNIFF_BYTES);
    if bytes[..sniff_len].contains(&0) {
        bail!("{} looks like a binary file", path.display());
    }

    match String::from_utf8(bytes) {
        Ok(content) => Ok((content, TextFileEncoding::Utf8)),
        Err(error) => {
            let bytes = error.into_bytes();
            let mut candidates = Vec::with_capacity(LEGACY_TEXT_ENCODINGS.len() + 1);
            if let Some(detected) = detect_legacy_encoding(&bytes) {
                candidates.push(detected);
            }
            candidates.extend_from_slice(LEGACY_TEXT_ENCODINGS);
            for (encoding, label) in candidates {
                let (decoded, _, had_errors) = encoding.decode(&bytes);
                if !had_errors {
                    return Ok((decoded.into_owned(), label));
                }
            }
            bail!(
                "{} is not UTF-8 or a supported legacy text encoding",
                path.display()
            );
        }
    }
}

fn encode_editable_text(
    path: &Path,
    content: &str,
    encoding: TextFileEncoding,
) -> anyhow::Result<Vec<u8>> {
    let with_bom = |bom: [u8; 2], body: Vec<u8>| {
        let mut out = Vec::with_capacity(bom.len() + body.len());
        out.extend_from_slice(&bom);
        out.extend_from_slice(&body);
        out
    };
    match encoding {
        TextFileEncoding::Utf8 => Ok(content.as_bytes().to_vec()),
        TextFileEncoding::Utf8Bom => {
            let mut out = Vec::with_capacity(content.len() + 3);
            out.extend_from_slice(&[0xef, 0xbb, 0xbf]);
            out.extend_from_slice(content.as_bytes());
            Ok(out)
        }
        TextFileEncoding::Utf16Le => Ok(with_bom(
            [0xff, 0xfe],
            content
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect(),
        )),
        TextFileEncoding::Utf16Be => Ok(with_bom(
            [0xfe, 0xff],
            content
                .encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect(),
        )),
        legacy => {
            let encoding = legacy_encoding_for(legacy).expect("legacy encoding has a mapping");
            let (encoded, _, had_errors) = encoding.encode(content);
            if had_errors {
                bail!(
                    "{} contains characters that cannot be encoded as {:?}",
                    path.display(),
                    legacy
                );
            }
            Ok(encoded.into_owned())
        }
    }
}

fn write_text_file(
    path: &Path,
    content: &str,
    expected: Option<&str>,
    encoding: TextFileEncoding,
) -> anyhow::Result<()> {
    if let Some(expected) = expected {
        match fs::read(path) {
            Ok(bytes) => {
                let matches = decode_editable_text(path, bytes)
                    .is_ok_and(|(current, _)| text_fingerprint(&current) == expected);
                if !matches {
                    bail!("{TEXT_FILE_CONFLICT_ERROR}: {}", path.display());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                bail!("{TEXT_FILE_CONFLICT_ERROR}: {}", path.display());
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("could not read file {}", path.display()));
            }
        }
    }

    // Resolve symlinks to their target so atomic rename updates the target
    // rather than replacing the link itself.
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let parent = real.parent().ok_or_else(|| {
        anyhow!(
            "cannot save file without a parent directory: {}",
            real.display()
        )
    })?;
    let encoded = encode_editable_text(path, content, encoding)?;
    let temp = parent.join(format!(".narel-save-{}.tmp", uuid::Uuid::new_v4()));

    if let Err(error) = fs::write(&temp, &encoded) {
        let _ = fs::remove_file(&temp);
        return Err(error)
            .with_context(|| format!("could not write temporary file {}", temp.display()));
    }
    if let Ok(metadata) = fs::metadata(&real) {
        let _ = fs::set_permissions(&temp, metadata.permissions());
    }
    if fs::rename(&temp, &real).is_err() {
        let _ = fs::remove_file(&temp);
        fs::write(&real, &encoded)
            .with_context(|| format!("could not write file {}", path.display()))?;
    }
    Ok(())
}

fn read_file_chunk(
    path: &Path,
    offset: u64,
    length: u64,
    regular_only: bool,
) -> anyhow::Result<WorkspaceResult> {
    use std::io::{Read as _, Seek as _, SeekFrom};

    let open_error = || format!("could not open file {}", path.display());
    let metadata = if regular_only {
        fs::symlink_metadata(path)
    } else {
        fs::metadata(path)
    }
    .with_context(open_error)?;
    if metadata.is_dir() || (regular_only && !metadata.is_file()) {
        bail!("not a file: {}", path.display());
    }
    let total_bytes = metadata.len();
    let wanted = length
        .min(MAX_FILE_CHUNK_BYTES as u64)
        .min(total_bytes.saturating_sub(offset)) as usize;
    let mut buffer = vec![0u8; wanted];
    let mut file = fs::File::open(path).with_context(open_error)?;
    file.seek(SeekFrom::Start(offset))
        .with_context(|| format!("could not seek in file {}", path.display()))?;
    let mut filled = 0;
    while filled < wanted {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                return Err(anyhow!(error))
                    .with_context(|| format!("could not read file {}", path.display()));
            }
        }
    }
    buffer.truncate(filled);
    Ok(WorkspaceResult::FileChunk {
        bytes: base64::engine::general_purpose::STANDARD.encode(buffer),
        total_bytes,
    })
}

/// Removes a regular file or symlink (including directory symlinks on Windows)
/// without traversing into a symlink target.
fn remove_non_dir(path: &Path, metadata: &fs::Metadata) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt as _;
        if metadata.file_type().is_symlink_dir() {
            fs::remove_dir(path)
                .with_context(|| format!("could not remove symlink {}", path.display()))?;
            return Ok(());
        }
    }
    #[cfg(not(windows))]
    let _ = metadata;
    fs::remove_file(path).with_context(|| format!("could not remove {}", path.display()))?;
    Ok(())
}

fn check_paths_exist(root: &Path, relative_paths: Vec<PathBuf>) -> anyhow::Result<Vec<PathBuf>> {
    let mut existing = Vec::new();
    for relative_path in relative_paths {
        let path = resolve_workspace_path(root, &relative_path)?;
        if fs::symlink_metadata(&path).is_ok() {
            existing.push(relative_path);
        }
    }
    Ok(existing)
}

fn ensure_directory(root: &Path, relative_path: &Path, overwrite: bool) -> anyhow::Result<()> {
    let path = resolve_non_symlink_parents(root, relative_path)?;
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_dir() => return Ok(()),
        Ok(_) if !overwrite => bail!("{} already exists", path.display()),
        Ok(metadata) => {
            remove_non_dir(&path, &metadata)?;
            fs::create_dir_all(&path)
                .with_context(|| format!("could not create directory {}", path.display()))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(&path)
                .with_context(|| format!("could not create directory {}", path.display()))?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn write_file_chunk(
    root: &Path,
    relative_path: &Path,
    offset: u64,
    bytes: &str,
    overwrite: bool,
) -> anyhow::Result<()> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(bytes.trim())
        .context("invalid base64 file chunk")?;
    if decoded.len() > MAX_FILE_CHUNK_BYTES {
        bail!(
            "file chunk of {} bytes exceeds maximum {} bytes",
            decoded.len(),
            MAX_FILE_CHUNK_BYTES
        );
    }
    let path = resolve_non_symlink_parents(root, relative_path)?;
    use std::io::{Seek, SeekFrom, Write};
    if offset == 0 {
        match fs::symlink_metadata(&path) {
            Ok(_) if !overwrite => bail!("{} already exists", path.display()),
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    remove_non_dir(&path, &metadata)?;
                } else if metadata.file_type().is_dir() {
                    fs::remove_dir_all(&path).with_context(|| {
                        format!("could not remove directory {}", path.display())
                    })?;
                } else if !metadata.file_type().is_file() {
                    bail!("not a regular file: {}", path.display());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create directory {}", parent.display()))?;
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .with_context(|| format!("could not open file {}", path.display()))?;
        file.write_all(&decoded)
            .with_context(|| format!("could not write file {}", path.display()))?;
        return Ok(());
    }

    let metadata = fs::symlink_metadata(&path)
        .with_context(|| format!("could not open file {}", path.display()))?;
    if !metadata.file_type().is_file() {
        bail!("not a regular file: {}", path.display());
    }
    if metadata.len() != offset {
        bail!(
            "upload offset {offset} does not match current file length {}",
            metadata.len()
        );
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .with_context(|| format!("could not open file {}", path.display()))?;
    file.seek(SeekFrom::Start(offset))
        .with_context(|| format!("could not seek in file {}", path.display()))?;
    file.write_all(&decoded)
        .with_context(|| format!("could not write file {}", path.display()))?;
    Ok(())
}

fn commit_file_upload(
    root: &Path,
    temp_relative: &Path,
    relative: &Path,
    overwrite: bool,
    replace_directory: bool,
) -> anyhow::Result<()> {
    let temp = resolve_non_symlink_parents(root, temp_relative)?;
    let path = resolve_non_symlink_parents(root, relative)?;
    let is_upload_temp = temp
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(UPLOAD_TEMP_PREFIX) && n.ends_with(UPLOAD_TEMP_SUFFIX));
    if !is_upload_temp || temp.parent() != path.parent() {
        bail!("invalid upload temporary path");
    }
    let temp_metadata = fs::symlink_metadata(&temp)
        .with_context(|| format!("could not open file {}", temp.display()))?;
    if !temp_metadata.file_type().is_file() {
        bail!("not a regular file: {}", temp.display());
    }
    match fs::symlink_metadata(&path) {
        Ok(_) if !overwrite => bail!("{} already exists", path.display()),
        Ok(m) if m.file_type().is_dir() => {
            if replace_directory {
                fs::remove_dir_all(&path)
                    .with_context(|| format!("could not remove directory {}", path.display()))?;
            } else {
                bail!("{} is a folder and was not replaced", path.display());
            }
        }
        Ok(m) if m.file_type().is_symlink() => remove_non_dir(&path, &m)?,
        Ok(m) => {
            // keep e.g. the executable bit
            let _ = fs::set_permissions(&temp, m.permissions());
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    fs::rename(&temp, &path).with_context(|| format!("could not replace {}", path.display()))?;
    Ok(())
}

/// True when `to` differs from `from` only by letter case and the directory
/// has no separate entry named `to` — a case-insensitive filesystem (macOS,
/// Windows) reporting `to` as existing only because it is `from` itself.
fn is_case_only_rename(from: &Path, to: &Path) -> bool {
    let (Some(parent), Some(to_parent)) = (from.parent(), to.parent()) else {
        return false;
    };
    let (Some(from_name), Some(to_name)) = (from.file_name(), to.file_name()) else {
        return false;
    };
    if parent != to_parent || from_name == to_name {
        return false;
    }
    let (Some(a), Some(b)) = (from_name.to_str(), to_name.to_str()) else {
        return false;
    };
    if a.to_lowercase() != b.to_lowercase() {
        return false;
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return false;
    };
    !entries
        .filter_map(Result::ok)
        .any(|entry| entry.file_name() == to_name)
}

fn list_tree(root: &Path, expanded_paths: &HashSet<PathBuf>) -> Vec<WorkingTreeEntry> {
    fn visit(
        directory: &Path,
        relative_directory: &Path,
        depth: usize,
        expanded_paths: &HashSet<PathBuf>,
        output: &mut Vec<WorkingTreeEntry>,
    ) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        let mut children = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == ".git" {
                    return None;
                }
                let file_type = entry.file_type().ok()?;
                // Follow directory symlinks and Windows junctions so linked folders
                // appear as expandable directories; dangling links stay files.
                // `visit` only descends into `expanded_paths` (a finite, user-driven
                // set), so link cycles cannot loop forever.
                let is_dir = file_type.is_dir()
                    || (file_type.is_symlink()
                        && fs::metadata(entry.path()).is_ok_and(|m| m.is_dir()));
                Some((entry.path(), name, is_dir))
            })
            .collect::<Vec<_>>();
        children.sort_by_key(|(_, name, is_dir)| (!*is_dir, name.to_lowercase()));
        for (absolute_path, name, is_dir) in children {
            let relative_path = relative_directory.join(&name);
            let expanded = is_dir && expanded_paths.contains(&absolute_path);
            output.push(WorkingTreeEntry {
                relative_path: relative_path.to_string_lossy().into_owned(),
                absolute_path: absolute_path.clone(),
                name,
                is_dir,
                expanded,
                depth,
            });
            if expanded {
                visit(
                    &absolute_path,
                    &relative_path,
                    depth + 1,
                    expanded_paths,
                    output,
                );
            }
        }
    }
    let mut output = Vec::new();
    visit(root, Path::new(""), 0, expanded_paths, &mut output);
    output
}

fn list_directory(directory: &Path) -> anyhow::Result<Vec<WorkingTreeEntry>> {
    let mut entries = fs::read_dir(directory)
        .with_context(|| format!("could not read directory {}", directory.display()))?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = fs::metadata(entry.path()).ok()?.is_dir();
            Some(WorkingTreeEntry {
                relative_path: name.clone(),
                absolute_path: entry.path(),
                name,
                is_dir,
                expanded: false,
                depth: 0,
            })
        })
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    Ok(entries)
}

#[derive(Clone, Debug)]
struct DiffRange {
    from: String,
    to: String,
}

fn collect_review_diff(cwd: &Path, source: ReviewDiffSource) -> anyhow::Result<ReviewDiffData> {
    ensure_repository(cwd)?;
    let range = resolve_diff_range(cwd, source)?;
    // Ask Git for both views in one pass. Separate invocations recompute the
    // same diff, which is especially costly for large files and on Windows.
    let mut numstat = diff_output(
        cwd,
        &range,
        &["--numstat", "--patch", "--unified=2147483647"],
    )?;
    let hydrated = if let Some(boundary) = numstat.find("\ndiff --git ") {
        let patch = numstat.split_off(boundary + 1);
        // Drop the separator, retaining numstat's own final newline.
        numstat.truncate(boundary);
        patch
    } else {
        String::new()
    };
    let (patch, complete_context) = if hydrated.len() <= MAX_HYDRATED_PATCH_BYTES {
        (hydrated, true)
    } else {
        (diff_output(cwd, &range, &["--unified=3"])?, false)
    };
    Ok(ReviewDiffData {
        source,
        from: range.from,
        to: range.to,
        numstat,
        patch,
        complete_context,
    })
}

/// Validate the single, literal file the user saw, even if other files have
/// changed since Review loaded. The snapshot includes untracked files, so
/// checking the real index alone cannot establish what is on disk.
fn discard_review_file(
    cwd: &Path,
    source: ReviewDiffSource,
    path: &str,
    from: &str,
    to: &str,
    remove_file: bool,
) -> anyhow::Result<()> {
    use crate::git_graph::is_commit_hash;

    if matches!(
        source,
        ReviewDiffSource::Committed | ReviewDiffSource::Branch
    ) {
        bail!("cannot discard a historical comparison");
    }
    // A Git-quoted name or a lossy decoding might name a different file.
    if !is_commit_hash(from)
        || !is_commit_hash(to)
        || path.contains(['"', '\\', '\u{fffd}'])
        || path.chars().any(char::is_control)
    {
        bail!("invalid review file or snapshot");
    }
    let target = resolve_non_symlink_parents(cwd, Path::new(path))?;
    if source != ReviewDiffSource::Unstaged
        && resolve(cwd, "HEAD").as_deref().unwrap_or(EMPTY_TREE) != from
    {
        bail!("HEAD changed. Refresh Review and try again.");
    }

    // Raw diffs include both modes and full object ids. Using the same base
    // to inspect the index lets us detect any staged version hidden by the
    // combined worktree diff, including staged additions and deletions.
    let raw_diff = |tip: &str| {
        git(
            cwd,
            [
                "--literal-pathspecs",
                "diff",
                "--raw",
                "-z",
                "--relative",
                "--no-abbrev",
                "--no-renames",
                "--no-ext-diff",
                from,
                tip,
                "--",
                path,
            ],
        )
    };
    let expected = raw_diff(to)?;
    let Some((header, name)) = expected.split_once('\0') else {
        bail!("file is not in this review");
    };
    let fields = header.split(' ').collect::<Vec<_>>();
    let [old_mode, new_mode, _, oid, _] = fields[..] else {
        bail!("invalid review diff");
    };
    if name.strip_suffix('\0') != Some(path)
        || !matches!(old_mode, ":000000" | ":100644" | ":100755")
        || !matches!(new_mode, "000000" | "100644" | "100755")
        || remove_file != (old_mode == ":000000")
    {
        bail!("can only discard one confirmed regular file");
    }
    let staged = raw_diff("--cached")?;
    let index_matches = match source {
        ReviewDiffSource::Unstaged => staged.is_empty(),
        ReviewDiffSource::Staged => staged == expected,
        ReviewDiffSource::Uncommitted => staged.is_empty() || staged == expected,
        _ => unreachable!(),
    };
    if !index_matches {
        bail!("the staged version differs. Review staged and unstaged changes separately.");
    }
    let untracked = remove_file && staged.is_empty();
    if untracked {
        let others = git(
            cwd,
            [
                "--literal-pathspecs",
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
                path,
            ],
        )?;
        if others.strip_suffix('\0') != Some(path) {
            bail!("file is no longer untracked. Refresh Review and try again.");
        }
    }

    let unchanged = match fs::symlink_metadata(&target) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => new_mode == "000000",
        Err(err) => return Err(err.into()),
        Ok(meta) if meta.is_file() && new_mode != "000000" => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if (meta.permissions().mode() & 0o100 != 0) != (new_mode == "100755")
                    && git(cwd, ["config", "--bool", "--default=true", "core.filemode"])?.trim()
                        == "true"
                {
                    bail!("file mode changed. Refresh Review and try again.");
                }
            }
            git(cwd, ["hash-object", "--", path])?.trim() == oid
        }
        _ => false,
    };
    if !unchanged {
        bail!("file differs from the reviewed version. Review unstaged changes first.");
    }

    if untracked {
        // Never use a recursive git clean for a single file.
        fs::remove_file(target)?;
    } else {
        let src = format!("--source={from}");
        let mut args = vec!["--literal-pathspecs", "restore", &src, "--worktree"];
        if source != ReviewDiffSource::Unstaged {
            args.push("--staged");
        }
        args.extend(["--", path]);
        git(cwd, args)?;
    }
    Ok(())
}

fn resolve_diff_range(cwd: &Path, source: ReviewDiffSource) -> anyhow::Result<DiffRange> {
    let head = resolve(cwd, "HEAD").unwrap_or_else(|| EMPTY_TREE.to_owned());
    Ok(match source {
        ReviewDiffSource::Uncommitted => DiffRange {
            from: head,
            to: crate::git_snapshot::capture_worktree_commit(cwd)?,
        },
        ReviewDiffSource::Unstaged => DiffRange {
            from: index_tree(cwd)?,
            to: crate::git_snapshot::capture_worktree_commit(cwd)?,
        },
        ReviewDiffSource::Staged => DiffRange {
            from: head,
            to: index_tree(cwd)?,
        },
        ReviewDiffSource::Committed => DiffRange {
            from: branch_base(cwd)?,
            to: head,
        },
        ReviewDiffSource::Branch => DiffRange {
            from: branch_base(cwd)?,
            to: crate::git_snapshot::capture_worktree_commit(cwd)?,
        },
    })
}

fn branch_base(cwd: &Path) -> anyhow::Result<String> {
    let Some(snapshot) = crate::git_branch::inspect(cwd)? else {
        bail!("the workspace is not a Git repository");
    };
    let Some(head) = resolve(cwd, "HEAD") else {
        return Ok(EMPTY_TREE.to_owned());
    };
    let current = snapshot.current.as_deref();
    let default_branch = snapshot
        .default_branch
        .filter(|branch| current != Some(branch.as_str()))
        .or_else(|| {
            ["main", "master"]
                .into_iter()
                .find(|candidate| {
                    current != Some(*candidate)
                        && snapshot
                            .branches
                            .iter()
                            .any(|branch| branch.name == *candidate)
                })
                .map(str::to_owned)
        });
    let Some(default_branch) = default_branch else {
        return Ok(head);
    };
    let output = git(cwd, ["merge-base", "HEAD", default_branch.as_str()])?;
    let base = output.trim();
    Ok(if base.is_empty() {
        head
    } else {
        base.to_owned()
    })
}

fn index_tree(cwd: &Path) -> anyhow::Result<String> {
    let output = crate::command_env::plain_command("git")
        .args(["write-tree"])
        .current_dir(cwd)
        .output()
        .context("failed to snapshot the Git index")?;
    if output.status.success() {
        let tree = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !tree.is_empty() {
            return Ok(tree);
        }
    }
    if resolve(cwd, "HEAD").is_none() {
        Ok(EMPTY_TREE.to_owned())
    } else {
        bail!("{}", command_error(&output))
    }
}

fn diff_output(cwd: &Path, range: &DiffRange, modes: &[&str]) -> anyhow::Result<String> {
    let output = crate::command_env::plain_command("git")
        .args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--relative",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--no-ext-diff",
            "--no-color",
        ])
        .args(modes)
        .arg("--no-renames")
        .arg(&range.from)
        .arg(&range.to)
        .args(["--", "."])
        .current_dir(cwd)
        .output()
        .context("failed to generate Git diff")?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        bail!("{}", command_error(&output))
    }
}

fn ensure_repository(cwd: &Path) -> anyhow::Result<()> {
    let output = crate::command_env::plain_command("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(cwd)
        .output()
        .context("failed to inspect Git workspace")?;
    if output.status.success() {
        Ok(())
    } else {
        bail!("the workspace is not a Git repository")
    }
}

fn resolve(cwd: &Path, revision: &str) -> Option<String> {
    let output = crate::command_env::plain_command("git")
        .args(["rev-parse", "--verify", &format!("{revision}^{{commit}}")])
        .current_dir(cwd)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn git<I, S>(cwd: &Path, args: I) -> anyhow::Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let output = crate::command_env::plain_command("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .context("failed to execute git")?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        bail!("{}", command_error(&output))
    }
}

fn command_error(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if stderr.is_empty() {
        format!("git exited with {}", output.status)
    } else {
        stderr
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use uuid::Uuid;

    fn git_ok(cwd: &Path, args: &[&str]) {
        let output = crate::command_env::plain_command("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", command_error(&output));
    }

    fn repository() -> PathBuf {
        let root = std::env::temp_dir().join(format!("waku-workspace-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-b", "main"]);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "fn baseline() {}\n").unwrap();
        git_ok(&root, &["add", "."]);
        git_ok(
            &root,
            &[
                "-c",
                "user.name=Waku Tests",
                "-c",
                "user.email=waku@example.com",
                "commit",
                "-m",
                "baseline",
            ],
        );
        root
    }

    fn collect(root: &Path, source: ReviewDiffSource) -> ReviewDiffData {
        let WorkspaceResult::ReviewDiff { data } = execute(WorkspaceOperation::CollectReviewDiff {
            cwd: root.to_path_buf(),
            source,
        })
        .unwrap() else {
            panic!("unexpected workspace response")
        };
        data
    }

    fn numstat_summary(numstat: &str) -> (usize, u64, u64) {
        let mut files = 0;
        let mut additions = 0;
        let mut deletions = 0;
        for line in numstat.lines().filter(|line| !line.is_empty()) {
            let mut fields = line.splitn(3, '\t');
            additions += fields
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            deletions += fields
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            assert!(fields.next().is_some(), "numstat row is missing its path");
            files += 1;
        }
        (files, additions, deletions)
    }

    #[test]
    fn directory_browser_lists_an_arbitrary_daemon_directory() {
        let directory =
            std::env::temp_dir().join(format!("waku-directory-browser-{}", Uuid::new_v4()));
        fs::create_dir_all(directory.join("folder")).unwrap();
        fs::create_dir_all(directory.join(".git")).unwrap();
        fs::write(directory.join("notes.txt"), "notes").unwrap();

        let WorkspaceResult::Directory {
            path,
            parent,
            entries,
            ..
        } = execute(WorkspaceOperation::BrowseDirectory {
            path: Some(directory.clone()),
        })
        .unwrap()
        else {
            panic!("unexpected workspace response")
        };

        assert_eq!(
            path,
            strip_windows_verbatim(fs::canonicalize(&directory).unwrap())
        );
        assert_eq!(parent, path.parent().map(Path::to_owned));
        assert_eq!(
            entries
                .iter()
                .map(|entry| (&*entry.name, entry.is_dir))
                .collect::<Vec<_>>(),
            [(".git", true), ("folder", true), ("notes.txt", false)]
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn file_reader_keeps_the_complete_disk_content() {
        let root = std::env::temp_dir().join(format!("waku-editor-file-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let content = "line\n".repeat(10_000);
        fs::write(root.join("large.txt"), &content).unwrap();

        let WorkspaceResult::TextFile {
            content: restored, ..
        } =
            execute(WorkspaceOperation::ReadTextFile {
                root: root.clone(),
                relative_path: PathBuf::from("large.txt"),
            })
            .unwrap()
        else {
            panic!("unexpected workspace response")
        };
        assert_eq!(restored, content);
        assert!(
            execute(WorkspaceOperation::ReadTextFile {
                root: root.clone(),
                relative_path: PathBuf::from("missing.txt"),
            })
            .is_err()
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn read_text_file_rejects_large_binary_and_non_utf8_files() {
        let root = std::env::temp_dir().join(format!("waku-editor-guards-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(root.join("subdir")).unwrap();

        let huge = fs::File::create(root.join("huge.txt")).unwrap();
        huge.set_len(MAX_EDITABLE_TEXT_BYTES + 1).unwrap();
        drop(huge);

        fs::write(root.join("binary.bin"), b"abc\0def").unwrap();
        fs::write(root.join("latin1.txt"), [0xff, 0xfe, b'a']).unwrap();
        fs::write(root.join("valid.txt"), "hello\nworld\n").unwrap();

        let read = |relative_path: &str| {
            execute(WorkspaceOperation::ReadTextFile {
                root: root.clone(),
                relative_path: PathBuf::from(relative_path),
            })
        };

        let dir_err = read("subdir").unwrap_err().to_string();
        assert!(dir_err.contains("not a file"), "{dir_err}");

        let huge_err = read("huge.txt").unwrap_err().to_string();
        assert!(huge_err.contains("too large"), "{huge_err}");

        let binary_err = read("binary.bin").unwrap_err().to_string();
        assert!(binary_err.contains("binary"), "{binary_err}");

        let utf8_err = read("latin1.txt").unwrap_err().to_string();
        assert!(utf8_err.contains("UTF-8"), "{utf8_err}");

        let WorkspaceResult::TextFile { content, encoding } = read("valid.txt").unwrap() else {
            panic!("unexpected workspace response");
        };
        assert_eq!(content, "hello\nworld\n");
        assert_eq!(encoding, TextFileEncoding::Utf8);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_encodings_round_trip_through_the_editor() {
        let root = std::env::temp_dir().join(format!("waku-editor-encoding-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let text = "// \u{4e2d}\u{6587}\u{6ce8}\u{91ca}\nint main(void) { return 0; }\n";

        let (gbk, _, had_errors) = encoding_rs::GB18030.encode(text);
        assert!(!had_errors);
        fs::write(root.join("gbk.c"), &gbk).unwrap();

        let mut bom_utf8 = vec![0xef, 0xbb, 0xbf];
        bom_utf8.extend_from_slice(text.as_bytes());
        fs::write(root.join("bom_utf8.c"), &bom_utf8).unwrap();

        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(root.join("utf16.c"), &utf16).unwrap();

        let read = |relative_path: &str| {
            let WorkspaceResult::TextFile { content, encoding } =
                execute(WorkspaceOperation::ReadTextFile {
                    root: root.clone(),
                    relative_path: PathBuf::from(relative_path),
                })
                .unwrap()
            else {
                panic!("unexpected workspace response");
            };
            (content, encoding)
        };

        for (name, expected_encoding) in [
            ("gbk.c", TextFileEncoding::Gb18030),
            ("bom_utf8.c", TextFileEncoding::Utf8Bom),
            ("utf16.c", TextFileEncoding::Utf16Le),
        ] {
            let (content, encoding) = read(name);
            assert_eq!(content, text, "{name}");
            assert_eq!(encoding, expected_encoding, "{name}");

            let updated = format!("{text}// saved\n");
            execute(WorkspaceOperation::WriteTextFile {
                root: root.clone(),
                relative_path: PathBuf::from(name),
                content: updated.clone(),
                expected_fingerprint: Some(text_fingerprint(text)),
                encoding,
            })
            .unwrap();

            // Saving keeps the original encoding and BOM instead of silently
            // converting the file to plain UTF-8.
            let (reloaded, reloaded_encoding) = read(name);
            assert_eq!(reloaded, updated, "{name}");
            assert_eq!(reloaded_encoding, expected_encoding, "{name}");
            let bytes = fs::read(root.join(name)).unwrap();
            match expected_encoding {
                TextFileEncoding::Gb18030 => {
                    assert!(!bytes.starts_with(&[0xef, 0xbb, 0xbf]));
                    assert_eq!(bytes, encoding_rs::GB18030.encode(&updated).0.as_ref());
                }
                TextFileEncoding::Utf8Bom => assert!(bytes.starts_with(&[0xef, 0xbb, 0xbf])),
                TextFileEncoding::Utf16Le => assert!(bytes.starts_with(&[0xff, 0xfe])),
                _ => unreachable!(),
            }
        }

        // Other common legacy encodings decode without mojibake and round-trip.
        for (name, encoding, sample, rs_encoding) in [
            (
                "big5.txt",
                TextFileEncoding::Big5,
                "// \u{9019}\u{662f}\u{4e00}\u{500b}\u{6e2c}\u{8a66}\u{6a94}\u{6848}\u{ff0c}\u{7528}\u{4f86}\u{6aa2}\u{67e5}\u{7e41}\u{9ad4}\u{4e2d}\u{6587}\u{8a3b}\u{89e3}\u{662f}\u{5426}\u{6703}\u{986f}\u{793a}\u{6b63}\u{5e38}\u{3002}\n// \u{7b2c}\u{4e8c}\u{884c}\u{ff1a}\u{958b}\u{767c}\u{677f}\u{539f}\u{578b}\u{6309}\u{9375}\u{4ea4}\u{4e92}\u{8207}\u{9078}\u{55ae}\u{4ecb}\u{9762}\u{65b9}\u{6848}\u{3002}\nint main(void) { return 0; }\n",
                encoding_rs::BIG5,
            ),
            (
                "sjis.txt",
                TextFileEncoding::ShiftJis,
                "// \u{3053}\u{308c}\u{306f}\u{30c6}\u{30b9}\u{30c8}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{3067}\u{3059}\u{3002}\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30b3}\u{30e1}\u{30f3}\u{30c8}\u{304c}\u{6b63}\u{3057}\u{304f}\u{8868}\u{793a}\u{3055}\u{308c}\u{308b}\u{304b}\u{78ba}\u{8a8d}\u{3057}\u{307e}\u{3059}\u{3002}\nint main(void) { return 0; }\n",
                encoding_rs::SHIFT_JIS,
            ),
            (
                "euckr.txt",
                TextFileEncoding::EucKr,
                "// \u{c774}\u{ac83}\u{c740} \u{d14c}\u{c2a4}\u{d2b8} \u{d30c}\u{c77c}\u{c785}\u{b2c8}\u{b2e4}. \u{d55c}\u{ad6d}\u{c5b4} \u{c8fc}\u{c11d}\u{c774} \u{c62c}\u{bc14}\u{b974}\u{ac8c} \u{d45c}\u{c2dc}\u{b418}\u{b294}\u{c9c0} \u{d655}\u{c778}\u{d569}\u{b2c8}\u{b2e4}.\nint main(void) { return 0; }\n",
                encoding_rs::EUC_KR,
            ),
            (
                "cp1252.txt",
                TextFileEncoding::Windows1252,
                "// caf\u{e9} na\u{ef}ve\n",
                encoding_rs::WINDOWS_1252,
            ),
        ] {
            let (encoded, _, had_errors) = rs_encoding.encode(sample);
            assert!(!had_errors, "{name}");
            fs::write(root.join(name), &encoded).unwrap();

            let (content, detected) = read(name);
            assert_eq!(content, sample, "{name}");
            assert_eq!(detected, encoding, "{name}");

            let updated = format!("{sample}// saved\n");
            execute(WorkspaceOperation::WriteTextFile {
                root: root.clone(),
                relative_path: PathBuf::from(name),
                content: updated.clone(),
                expected_fingerprint: Some(text_fingerprint(sample)),
                encoding: detected,
            })
            .unwrap();
            assert_eq!(
                fs::read(root.join(name)).unwrap(),
                rs_encoding.encode(&updated).0.as_ref(),
                "{name}"
            );
        }

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn folder_download_lists_hidden_files_and_empty_directories_without_following_links() {
        let root = std::env::temp_dir().join(format!("waku-folder-download-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("folder/empty")).unwrap();
        fs::write(root.join("folder/.hidden"), b"data").unwrap();
        let has_link = try_symlink(&root.join("folder"), &root.join("folder/loop"));

        let list = |relative_path: &str| {
            execute(WorkspaceOperation::ListDownloadDirectory {
                root: root.clone(),
                relative_path: PathBuf::from(relative_path),
            })
        };
        let WorkspaceResult::DownloadDirectory { entries } = list("folder").unwrap() else {
            panic!("unexpected workspace response");
        };
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .any(|entry| entry.name == "empty" && entry.file_bytes.is_none())
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry.name == ".hidden" && entry.file_bytes == Some(4))
        );
        assert!(
            matches!(list("folder/empty").unwrap(), WorkspaceResult::DownloadDirectory { entries } if entries.is_empty())
        );
        assert!(list("missing").is_err());
        assert!(list("../outside").is_err());

        let read = |relative_path: &str| {
            execute(WorkspaceOperation::ReadDownloadFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from(relative_path),
                offset: 1,
                length: 2,
            })
        };
        let WorkspaceResult::FileChunk {
            bytes,
            total_bytes: 4,
        } = read("folder/.hidden").unwrap()
        else {
            panic!("unexpected workspace response");
        };
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(bytes)
                .unwrap(),
            b"at"
        );
        if has_link {
            assert!(list("folder/loop").is_err());
            assert!(read("folder/loop/.hidden").is_err());
        }

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_chunks_round_trip_arbitrary_bytes() {
        let root = std::env::temp_dir().join(format!("waku-binary-read-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let bytes: Vec<u8> = (0..=u8::MAX).cycle().take(100_000).collect();
        fs::write(root.join("blob.bin"), &bytes).unwrap();

        // Walking the file in chunks of an odd size reassembles it exactly,
        // with the final short chunk and the total length reported throughout.
        let mut offset = 0;
        let mut restored = Vec::new();
        loop {
            let WorkspaceResult::FileChunk {
                bytes: encoded,
                total_bytes,
            } = execute(WorkspaceOperation::ReadFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("blob.bin"),
                offset,
                length: 1021,
            })
            .unwrap()
            else {
                panic!("unexpected workspace response")
            };
            assert_eq!(total_bytes, bytes.len() as u64);
            let chunk = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            if chunk.is_empty() {
                break;
            }
            assert!(chunk.len() <= 1021);
            restored.extend_from_slice(&chunk);
            offset += chunk.len() as u64;
        }
        assert_eq!(restored, bytes);

        // Reads past the end answer with an empty chunk, not an error, and an
        // offset inside the file returns only the remaining bytes.
        let WorkspaceResult::FileChunk { bytes: encoded, .. } =
            execute(WorkspaceOperation::ReadFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("blob.bin"),
                offset: bytes.len() as u64,
                length: 1021,
            })
            .unwrap()
        else {
            panic!("unexpected workspace response")
        };
        assert!(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap()
                .is_empty()
        );
        let WorkspaceResult::FileChunk {
            bytes: encoded,
            total_bytes: _,
        } = execute(WorkspaceOperation::ReadFileChunk {
            root: root.clone(),
            relative_path: PathBuf::from("blob.bin"),
            offset: bytes.len() as u64 - 10,
            length: 1021,
        })
        .unwrap()
        else {
            panic!("unexpected workspace response")
        };
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap(),
            &bytes[bytes.len() - 10..]
        );
        assert!(
            execute(WorkspaceOperation::ReadFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("missing.bin"),
                offset: 0,
                length: 1021,
            })
            .is_err()
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_chunk_requests_are_capped_per_message() {
        let root = std::env::temp_dir().join(format!("waku-chunk-cap-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("big.bin"), [0u8; 128]).unwrap();

        // However much a caller asks for, one response stays small enough to
        // fit the wire budget after base64.
        let WorkspaceResult::FileChunk { bytes: encoded, .. } =
            execute(WorkspaceOperation::ReadFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("big.bin"),
                offset: 0,
                length: u64::MAX,
            })
            .unwrap()
        else {
            panic!("unexpected workspace response")
        };
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap(),
            [0u8; 128]
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn path_mutations_stay_inside_the_workspace() {
        let root = std::env::temp_dir().join(format!("waku-path-mutations-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "fn main() {}\n").unwrap();

        execute(WorkspaceOperation::RenamePath {
            root: root.clone(),
            from_relative_path: PathBuf::from("src/lib.rs"),
            to_relative_path: PathBuf::from("src/main.rs"),
        })
        .unwrap();
        assert!(root.join("src/main.rs").is_file());
        assert!(!root.join("src/lib.rs").exists());

        execute(WorkspaceOperation::DeletePath {
            root: root.clone(),
            relative_path: PathBuf::from("src/main.rs"),
        })
        .unwrap();
        assert!(!root.join("src/main.rs").exists());

        fs::create_dir_all(root.join("src/nested")).unwrap();
        fs::write(root.join("src/nested/deep.txt"), "deep").unwrap();
        execute(WorkspaceOperation::DeletePath {
            root: root.clone(),
            relative_path: PathBuf::from("src/nested"),
        })
        .unwrap();
        assert!(!root.join("src/nested").exists());

        // Renaming onto an existing entry is refused instead of silently
        // replacing it, and traversal outside the root never reaches the FS.
        fs::write(root.join("occupied.txt"), "occupied").unwrap();
        fs::write(root.join("other.txt"), "other").unwrap();
        assert!(
            execute(WorkspaceOperation::RenamePath {
                root: root.clone(),
                from_relative_path: PathBuf::from("other.txt"),
                to_relative_path: PathBuf::from("occupied.txt"),
            })
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(root.join("occupied.txt")).unwrap(),
            "occupied"
        );
        for operation in [
            WorkspaceOperation::RenamePath {
                root: root.clone(),
                from_relative_path: PathBuf::from("other.txt"),
                to_relative_path: PathBuf::from("../escape.txt"),
            },
            WorkspaceOperation::DeletePath {
                root: root.clone(),
                relative_path: PathBuf::from("../escape.txt"),
            },
            WorkspaceOperation::DeletePath {
                root: root.clone(),
                relative_path: PathBuf::from(""),
            },
        ] {
            assert!(execute(operation).is_err());
        }
        assert!(root.join("other.txt").is_file());
        assert!(!root.parent().unwrap().join("escape.txt").exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn combined_review_output_matches_separate_git_views() {
        let root = repository();
        let clean = collect(&root, ReviewDiffSource::Uncommitted);
        assert!(clean.numstat.is_empty());
        assert!(clean.patch.is_empty());

        fs::write(root.join("src/lib.rs"), "fn changed() {}\n").unwrap();
        fs::write(root.join("binary.dat"), b"\0\x01\x02").unwrap();
        fs::write(root.join("space name.txt"), "diff --git is file content\n").unwrap();
        fs::write(root.join("empty.txt"), "").unwrap();
        let range = resolve_diff_range(&root, ReviewDiffSource::Uncommitted).unwrap();
        let expected_numstat = diff_output(&root, &range, &["--numstat"]).unwrap();
        let expected_patch = diff_output(&root, &range, &["--unified=2147483647"]).unwrap();
        let combined = collect(&root, ReviewDiffSource::Uncommitted);
        assert_eq!(combined.numstat, expected_numstat);
        assert_eq!(combined.patch, expected_patch);
        assert!(combined.complete_context);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn source_modes_compare_consistent_git_snapshots() {
        let root = repository();
        git_ok(&root, &["switch", "-c", "feature"]);
        fs::write(root.join("src/lib.rs"), "fn committed() {}\n").unwrap();
        git_ok(&root, &["add", "src/lib.rs"]);
        git_ok(
            &root,
            &[
                "-c",
                "user.name=Waku Tests",
                "-c",
                "user.email=waku@example.com",
                "commit",
                "-m",
                "feature",
            ],
        );
        fs::write(
            root.join("src/lib.rs"),
            "fn committed() {}\nfn staged() {}\n",
        )
        .unwrap();
        git_ok(&root, &["add", "src/lib.rs"]);
        fs::write(
            root.join("src/lib.rs"),
            "fn committed() {}\nfn staged() {}\nfn unstaged() {}\n",
        )
        .unwrap();
        fs::write(root.join("new file.txt"), "untracked\n").unwrap();

        let committed = collect(&root, ReviewDiffSource::Committed);
        let staged = collect(&root, ReviewDiffSource::Staged);
        let unstaged = collect(&root, ReviewDiffSource::Unstaged);
        let uncommitted = collect(&root, ReviewDiffSource::Uncommitted);
        let branch = collect(&root, ReviewDiffSource::Branch);

        assert_eq!(numstat_summary(&committed.numstat), (1, 1, 1));
        assert_eq!(numstat_summary(&staged.numstat), (1, 1, 0));
        assert_eq!(
            numstat_summary(&unstaged.numstat),
            (2, 2, 0),
            "unstaged includes untracked files"
        );
        assert_eq!(numstat_summary(&uncommitted.numstat), (2, 3, 0));
        assert_eq!(numstat_summary(&branch.numstat), (2, 4, 1));
        fs::remove_dir_all(root).ok();
    }

    fn discard(
        root: &Path,
        review: &ReviewDiffData,
        path: &str,
        remove_file: bool,
    ) -> anyhow::Result<()> {
        let result = execute(WorkspaceOperation::DiscardReviewFile {
            cwd: root.to_owned(),
            source: review.source,
            path: path.to_owned(),
            from: review.from.clone(),
            to: review.to.clone(),
            remove_file,
        })?;
        assert!(matches!(result, WorkspaceResult::Ack));
        Ok(())
    }

    #[test]
    fn review_discard_protects_partially_staged_files() {
        let root = repository();
        let path = "src/lib.rs";
        let file = root.join(path);
        fs::write(&file, "staged").unwrap();
        git_ok(&root, &["add", path]);
        let staged = collect(&root, ReviewDiffSource::Staged);
        fs::write(&file, "newer").unwrap();
        let combined = collect(&root, ReviewDiffSource::Uncommitted);
        assert!(discard(&root, &combined, path, false).is_err());
        assert!(discard(&root, &staged, path, false).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "newer");

        let unstaged = collect(&root, ReviewDiffSource::Unstaged);
        discard(&root, &unstaged, path, false).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "staged");
        assert_eq!(git(&root, ["show", ":src/lib.rs"]).unwrap(), "staged");
        discard(&root, &staged, path, false).unwrap();
        assert!(git(&root, ["status", "--porcelain"]).unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_discard_is_literal_and_relative_to_the_workspace() {
        let root = repository();
        let cwd = root.join("src");
        let name = "-new [1].bin";
        fs::write(cwd.join(name), b"\0binary").unwrap();
        fs::write(cwd.join("-new 1.bin"), "keep").unwrap();
        fs::write(root.join(name), "outside").unwrap();
        git_ok(&root, &["config", "diff.noprefix", "true"]);
        let review = collect(&cwd, ReviewDiffSource::Uncommitted);
        assert!(
            review
                .patch
                .contains("diff --git a/-new [1].bin b/-new [1].bin")
        );
        assert!(discard(&cwd, &review, "../-new [1].bin", true).is_err());
        assert!(discard(&cwd, &review, ".", true).is_err());
        assert!(discard(&cwd, &review, name, false).is_err());
        discard(&cwd, &review, name, true).unwrap();
        assert!(!cwd.join(name).exists());
        assert!(cwd.join("-new 1.bin").exists());
        assert!(root.join(name).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_discard_refuses_stale_or_historical_changes() {
        let root = repository();
        let path = "src/lib.rs";
        let file = root.join(path);
        fs::write(&file, "first").unwrap();
        let mut review = collect(&root, ReviewDiffSource::Uncommitted);
        fs::write(&file, "later").unwrap();
        assert!(discard(&root, &review, path, false).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "later");
        fs::write(&file, "first").unwrap();
        for source in [ReviewDiffSource::Branch, ReviewDiffSource::Committed] {
            review.source = source;
            assert!(discard(&root, &review, path, false).is_err());
        }
        review.source = ReviewDiffSource::Uncommitted;
        fs::write(root.join("unrelated"), "keep").unwrap();
        discard(&root, &review, path, false).unwrap();
        assert!(root.join("unrelated").exists());
        git_ok(&root, &["diff", "--exit-code", "HEAD", "--", path]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_discard_protects_recreated_files_and_restores_deletions() {
        let root = repository();
        let path = "src/lib.rs";
        git_ok(&root, &["rm", path]);
        let review = collect(&root, ReviewDiffSource::Staged);
        fs::create_dir_all(root.join(path)).unwrap();
        fs::write(root.join(path).join("child"), "keep").unwrap();
        assert!(discard(&root, &review, path, false).is_err());
        assert!(root.join(path).join("child").exists());
        fs::remove_dir_all(root.join(path)).unwrap();
        fs::write(root.join(path), "recreated").unwrap();
        assert!(discard(&root, &review, path, false).is_err());
        assert_eq!(fs::read_to_string(root.join(path)).unwrap(), "recreated");
        fs::remove_file(root.join(path)).unwrap();
        discard(&root, &review, path, false).unwrap();
        assert!(root.join(path).is_file());
        assert!(git(&root, ["status", "--porcelain"]).unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_discard_removes_only_confirmed_staged_additions_without_head() {
        let root = std::env::temp_dir().join(format!("waku-workspace-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-b", "main"]);
        fs::write(root.join("new"), "staged").unwrap();
        git_ok(&root, &["add", "new"]);
        let review = collect(&root, ReviewDiffSource::Staged);
        assert!(discard(&root, &review, "new", false).is_err());
        fs::write(root.join("new"), "newer").unwrap();
        assert!(discard(&root, &review, "new", true).is_err());
        fs::write(root.join("new"), "staged").unwrap();
        discard(&root, &review, "new", true).unwrap();
        assert!(!root.join("new").exists());
        assert!(git(&root, ["status", "--porcelain"]).unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn strip_windows_verbatim_removes_drive_and_unc_prefixes() {
        assert_eq!(
            strip_windows_verbatim(PathBuf::from(r"\\?\C:\Users\Brainco\repo")),
            PathBuf::from(r"C:\Users\Brainco\repo")
        );
        assert_eq!(
            strip_windows_verbatim(PathBuf::from(r"\\?\UNC\server\share\repo")),
            PathBuf::from(r"\\server\share\repo")
        );
        assert_eq!(
            strip_windows_verbatim(PathBuf::from("/home/user/repo")),
            PathBuf::from("/home/user/repo")
        );
    }

    #[cfg(windows)]
    #[test]
    fn browse_directory_supports_windows_drives_and_bare_drive_letters() {
        let WorkspaceResult::Directory {
            path,
            parent,
            entries,
            filesystem_root,
            ..
        } = execute(WorkspaceOperation::BrowseDirectory {
            path: Some(PathBuf::new()),
        })
        .unwrap()
        else {
            panic!("expected directory result");
        };
        assert!(path.as_os_str().is_empty());
        assert!(parent.is_none());
        assert!(filesystem_root.as_os_str().is_empty());
        assert!(
            entries
                .iter()
                .any(|entry| entry.absolute_path == Path::new(r"C:\")),
            "expected C:\\ in logical drives: {entries:?}"
        );

        let WorkspaceResult::Directory { path, parent, .. } =
            execute(WorkspaceOperation::BrowseDirectory {
                path: Some(PathBuf::from("C:")),
            })
            .unwrap()
        else {
            panic!("expected directory result");
        };
        assert_eq!(path, Path::new(r"C:\"));
        assert_eq!(parent, Some(PathBuf::new()));
    }

    fn try_symlink(original: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            crate::fs_ext::symlink(original, link).unwrap();
            true
        }
        #[cfg(not(unix))]
        {
            crate::fs_ext::symlink(original, link).is_ok()
        }
    }

    fn encode_chunk(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn write_file_chunk_round_trips_multi_chunk_binary_and_empty_files() {
        let root = std::env::temp_dir().join(format!("waku-upload-chunks-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();

        let bytes: Vec<u8> = (0..=u8::MAX).cycle().take(50_000).collect();
        let relative = PathBuf::from("nested/sub/blob.bin");
        let mut offset = 0usize;
        let chunk_size = 7_919usize;
        while offset < bytes.len() {
            let end = (offset + chunk_size).min(bytes.len());
            execute(WorkspaceOperation::WriteFileChunk {
                root: root.clone(),
                relative_path: relative.clone(),
                offset: offset as u64,
                bytes: encode_chunk(&bytes[offset..end]),
                overwrite: false,
            })
            .unwrap();
            offset = end;
        }

        let mut restored = Vec::new();
        let mut read_offset = 0u64;
        loop {
            let WorkspaceResult::FileChunk {
                bytes: encoded,
                total_bytes,
            } = execute(WorkspaceOperation::ReadFileChunk {
                root: root.clone(),
                relative_path: relative.clone(),
                offset: read_offset,
                length: 4_096,
            })
            .unwrap()
            else {
                panic!("unexpected workspace response");
            };
            assert_eq!(total_bytes, bytes.len() as u64);
            let chunk = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            if chunk.is_empty() {
                break;
            }
            restored.extend_from_slice(&chunk);
            read_offset += chunk.len() as u64;
        }
        assert_eq!(restored, bytes);

        execute(WorkspaceOperation::WriteFileChunk {
            root: root.clone(),
            relative_path: PathBuf::from("nested/empty.txt"),
            offset: 0,
            bytes: String::new(),
            overwrite: false,
        })
        .unwrap();
        assert_eq!(fs::read(root.join("nested/empty.txt")).unwrap(), b"");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn write_file_chunk_rejects_oversized_payload_without_mutating_existing_file() {
        let root = std::env::temp_dir().join(format!("waku-upload-cap-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let target = root.join("existing.bin");
        fs::write(&target, b"keep-existing").unwrap();

        let oversized = encode_chunk(&vec![0xAB; MAX_FILE_CHUNK_BYTES + 1]);
        let error = execute(WorkspaceOperation::WriteFileChunk {
            root: root.clone(),
            relative_path: PathBuf::from("existing.bin"),
            offset: 0,
            bytes: oversized.clone(),
            overwrite: true,
        })
        .unwrap_err();
        assert!(error.to_string().contains("exceeds maximum"));
        assert_eq!(fs::read(&target).unwrap(), b"keep-existing");

        let offset_error = execute(WorkspaceOperation::WriteFileChunk {
            root: root.clone(),
            relative_path: PathBuf::from("existing.bin"),
            offset: 13,
            bytes: oversized,
            overwrite: false,
        })
        .unwrap_err();
        assert!(offset_error.to_string().contains("exceeds maximum"));
        assert_eq!(fs::read(&target).unwrap(), b"keep-existing");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn write_file_chunk_enforces_overwrite_and_offset_rules() {
        let root = std::env::temp_dir().join(format!("waku-upload-overwrite-{}", Uuid::new_v4()));
        let outside = std::env::temp_dir().join(format!("waku-upload-outside-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        fs::write(root.join("file.txt"), b"longer-previous-content").unwrap();
        assert!(
            execute(WorkspaceOperation::WriteFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("file.txt"),
                offset: 0,
                bytes: encode_chunk(b"new"),
                overwrite: false,
            })
            .is_err()
        );
        assert_eq!(
            fs::read(root.join("file.txt")).unwrap(),
            b"longer-previous-content"
        );

        execute(WorkspaceOperation::WriteFileChunk {
            root: root.clone(),
            relative_path: PathBuf::from("file.txt"),
            offset: 0,
            bytes: encode_chunk(b"new"),
            overwrite: true,
        })
        .unwrap();
        assert_eq!(fs::read(root.join("file.txt")).unwrap(), b"new");

        fs::create_dir_all(root.join("dir_target/inner")).unwrap();
        fs::write(root.join("dir_target/inner/a.txt"), "data").unwrap();
        assert!(
            execute(WorkspaceOperation::WriteFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("dir_target"),
                offset: 0,
                bytes: encode_chunk(b"replaced"),
                overwrite: false,
            })
            .is_err()
        );
        assert!(root.join("dir_target/inner/a.txt").is_file());

        execute(WorkspaceOperation::WriteFileChunk {
            root: root.clone(),
            relative_path: PathBuf::from("dir_target"),
            offset: 0,
            bytes: encode_chunk(b"replaced"),
            overwrite: true,
        })
        .unwrap();
        assert_eq!(fs::read(root.join("dir_target")).unwrap(), b"replaced");

        // Later offsets must target an existing regular file at exact length.
        assert!(
            execute(WorkspaceOperation::WriteFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("missing.bin"),
                offset: 5,
                bytes: encode_chunk(b"tail"),
                overwrite: false,
            })
            .is_err()
        );
        assert!(
            execute(WorkspaceOperation::WriteFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("file.txt"),
                offset: 2,
                bytes: encode_chunk(b"tail"),
                overwrite: false,
            })
            .is_err()
        );
        assert!(
            execute(WorkspaceOperation::WriteFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("file.txt"),
                offset: 10,
                bytes: encode_chunk(b"tail"),
                overwrite: false,
            })
            .is_err()
        );
        assert_eq!(fs::read(root.join("file.txt")).unwrap(), b"new");

        let outside_file = outside.join("secret.txt");
        fs::write(&outside_file, b"untouched").unwrap();
        let file_link = root.join("file_link.txt");
        if try_symlink(&outside_file, &file_link) {
            assert!(
                execute(WorkspaceOperation::WriteFileChunk {
                    root: root.clone(),
                    relative_path: PathBuf::from("file_link.txt"),
                    offset: 0,
                    bytes: encode_chunk(b"local"),
                    overwrite: false,
                })
                .is_err()
            );
            assert!(
                execute(WorkspaceOperation::WriteFileChunk {
                    root: root.clone(),
                    relative_path: PathBuf::from("file_link.txt"),
                    offset: 9,
                    bytes: encode_chunk(b"append"),
                    overwrite: true,
                })
                .is_err()
            );
            execute(WorkspaceOperation::WriteFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("file_link.txt"),
                offset: 0,
                bytes: encode_chunk(b"local"),
                overwrite: true,
            })
            .unwrap();
            assert!(
                !fs::symlink_metadata(&file_link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(fs::read(&file_link).unwrap(), b"local");
            assert_eq!(fs::read(&outside_file).unwrap(), b"untouched");
        }

        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn ensure_directory_is_idempotent_and_handles_conflicts() {
        let root = std::env::temp_dir().join(format!("waku-ensure-dir-{}", Uuid::new_v4()));
        let outside = std::env::temp_dir().join(format!("waku-ensure-outside-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        execute(WorkspaceOperation::EnsureDirectory {
            root: root.clone(),
            relative_path: PathBuf::from("a/b/c"),
            overwrite: false,
        })
        .unwrap();
        assert!(root.join("a/b/c").is_dir());

        fs::write(root.join("a/b/c/keep.txt"), "keep").unwrap();
        execute(WorkspaceOperation::EnsureDirectory {
            root: root.clone(),
            relative_path: PathBuf::from("a/b/c"),
            overwrite: false,
        })
        .unwrap();
        execute(WorkspaceOperation::EnsureDirectory {
            root: root.clone(),
            relative_path: PathBuf::from("a/b/c"),
            overwrite: true,
        })
        .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("a/b/c/keep.txt")).unwrap(),
            "keep"
        );

        fs::write(root.join("occupied"), "file-bytes").unwrap();
        assert!(
            execute(WorkspaceOperation::EnsureDirectory {
                root: root.clone(),
                relative_path: PathBuf::from("occupied"),
                overwrite: false,
            })
            .is_err()
        );
        assert!(root.join("occupied").is_file());

        execute(WorkspaceOperation::EnsureDirectory {
            root: root.clone(),
            relative_path: PathBuf::from("occupied"),
            overwrite: true,
        })
        .unwrap();
        assert!(root.join("occupied").is_dir());

        fs::write(outside.join("keep.txt"), "outside").unwrap();
        let dir_link = root.join("dir_link");
        if try_symlink(&outside, &dir_link) {
            assert!(
                execute(WorkspaceOperation::EnsureDirectory {
                    root: root.clone(),
                    relative_path: PathBuf::from("dir_link"),
                    overwrite: false,
                })
                .is_err()
            );
            execute(WorkspaceOperation::EnsureDirectory {
                root: root.clone(),
                relative_path: PathBuf::from("dir_link"),
                overwrite: true,
            })
            .unwrap();
            let meta = fs::symlink_metadata(&dir_link).unwrap();
            assert!(meta.file_type().is_dir());
            assert!(!meta.file_type().is_symlink());
            assert_eq!(
                fs::read_to_string(outside.join("keep.txt")).unwrap(),
                "outside"
            );
        }

        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn upload_operations_check_existence_and_block_escapes_and_symlinks() {
        let root = std::env::temp_dir().join(format!("waku-upload-guards-{}", Uuid::new_v4()));
        let outside = std::env::temp_dir().join(format!("waku-upload-escape-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("existing_dir")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("existing.txt"), "ok").unwrap();
        fs::write(outside.join("outside.txt"), "secret").unwrap();

        let broken_link = root.join("broken_link");
        let has_broken_link = try_symlink(&outside.join("does_not_exist"), &broken_link);

        let mut query = vec![
            PathBuf::from("existing.txt"),
            PathBuf::from("missing.txt"),
            PathBuf::from("existing_dir"),
        ];
        let mut expected = vec![PathBuf::from("existing.txt"), PathBuf::from("existing_dir")];
        if has_broken_link {
            query.push(PathBuf::from("broken_link"));
            expected.push(PathBuf::from("broken_link"));
        }

        let WorkspaceResult::ExistingPaths { relative_paths } =
            execute(WorkspaceOperation::CheckPathsExist {
                root: root.clone(),
                relative_paths: query,
            })
            .unwrap()
        else {
            panic!("unexpected workspace response");
        };
        assert_eq!(relative_paths, expected);

        let absolute_path = if cfg!(windows) {
            PathBuf::from(r"C:\outside\evil.txt")
        } else {
            PathBuf::from("/outside/evil.txt")
        };
        for invalid in [
            PathBuf::from("../outside"),
            PathBuf::from("a/../../outside"),
            PathBuf::new(),
            absolute_path,
        ] {
            assert!(
                execute(WorkspaceOperation::CheckPathsExist {
                    root: root.clone(),
                    relative_paths: vec![invalid.clone()],
                })
                .is_err()
            );
            assert!(
                execute(WorkspaceOperation::EnsureDirectory {
                    root: root.clone(),
                    relative_path: invalid.clone(),
                    overwrite: true,
                })
                .is_err()
            );
            assert!(
                execute(WorkspaceOperation::WriteFileChunk {
                    root: root.clone(),
                    relative_path: invalid,
                    offset: 0,
                    bytes: encode_chunk(b"x"),
                    overwrite: true,
                })
                .is_err()
            );
        }

        let linked_dir = root.join("linked_dir");
        if try_symlink(&outside, &linked_dir) {
            let dir_err = execute(WorkspaceOperation::EnsureDirectory {
                root: root.clone(),
                relative_path: PathBuf::from("linked_dir/sub"),
                overwrite: true,
            })
            .unwrap_err();
            assert!(dir_err.to_string().contains("symlink"));
            assert!(!outside.join("sub").exists());

            let write_err = execute(WorkspaceOperation::WriteFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("linked_dir/nested/pwn.txt"),
                offset: 0,
                bytes: encode_chunk(b"pwn"),
                overwrite: true,
            })
            .unwrap_err();
            assert!(write_err.to_string().contains("symlink"));
            assert!(!outside.join("nested").exists());

            let append_err = execute(WorkspaceOperation::WriteFileChunk {
                root: root.clone(),
                relative_path: PathBuf::from("linked_dir/outside.txt"),
                offset: 6,
                bytes: encode_chunk(b"!"),
                overwrite: true,
            })
            .unwrap_err();
            assert!(append_err.to_string().contains("symlink"));
            assert_eq!(fs::read(outside.join("outside.txt")).unwrap(), b"secret");
        }

        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn resolve_path_handles_directories_files_tilde_and_missing_paths() {
        let root = std::env::temp_dir().join(format!("waku-resolve-path-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("nested")).unwrap();
        let file = root.join("nested").join("readme.md");
        fs::write(&file, "hello").unwrap();

        let expected_nested =
            strip_windows_verbatim(fs::canonicalize(root.join("nested")).unwrap())
                .to_string_lossy()
                .into_owned();

        let WorkspaceResult::ResolvedPath { path: dir_resolved } =
            execute(WorkspaceOperation::ResolvePath {
                path: root.join("nested").to_string_lossy().into_owned(),
            })
            .unwrap()
        else {
            panic!("expected ResolvedPath");
        };
        assert_eq!(dir_resolved, expected_nested);
        assert!(!dir_resolved.starts_with(r"\\?\"));

        let WorkspaceResult::ResolvedPath {
            path: file_resolved,
        } = execute(WorkspaceOperation::ResolvePath {
            path: file.to_string_lossy().into_owned(),
        })
        .unwrap()
        else {
            panic!("expected ResolvedPath");
        };
        assert_eq!(file_resolved, expected_nested);

        if let Some(home) = dirs::home_dir() {
            let expected_home = strip_windows_verbatim(fs::canonicalize(&home).unwrap())
                .to_string_lossy()
                .into_owned();
            let WorkspaceResult::ResolvedPath {
                path: tilde_resolved,
            } = execute(WorkspaceOperation::ResolvePath { path: "~".into() }).unwrap()
            else {
                panic!("expected ResolvedPath");
            };
            assert_eq!(tilde_resolved, expected_home);
        }

        let missing = root.join("does-not-exist");
        let missing_err = execute(WorkspaceOperation::ResolvePath {
            path: missing.to_string_lossy().into_owned(),
        })
        .unwrap_err();
        assert!(
            missing_err.to_string().contains("does not exist"),
            "unexpected error: {missing_err}"
        );
        assert!(execute(WorkspaceOperation::ResolvePath { path: "   ".into() }).is_err());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn commit_file_upload_replaces_only_after_the_upload_completes() {
        let root = std::env::temp_dir().join(format!("waku-commit-upload-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("data.txt"), b"original").unwrap();

        let temp_a = PathBuf::from(format!("{UPLOAD_TEMP_PREFIX}a{UPLOAD_TEMP_SUFFIX}"));
        execute(WorkspaceOperation::WriteFileChunk {
            root: root.clone(),
            relative_path: temp_a.clone(),
            offset: 0,
            bytes: encode_chunk(b"new-"),
            overwrite: false,
        })
        .unwrap();
        execute(WorkspaceOperation::WriteFileChunk {
            root: root.clone(),
            relative_path: temp_a.clone(),
            offset: 4,
            bytes: encode_chunk(b"content"),
            overwrite: false,
        })
        .unwrap();
        assert_eq!(fs::read(root.join("data.txt")).unwrap(), b"original");

        assert!(
            execute(WorkspaceOperation::CommitFileUpload {
                root: root.clone(),
                temp_relative_path: temp_a.clone(),
                relative_path: PathBuf::from("data.txt"),
                overwrite: false,
                replace_directory: false,
            })
            .is_err()
        );
        assert_eq!(fs::read(root.join("data.txt")).unwrap(), b"original");
        assert!(root.join(&temp_a).is_file());

        execute(WorkspaceOperation::CommitFileUpload {
            root: root.clone(),
            temp_relative_path: temp_a.clone(),
            relative_path: PathBuf::from("data.txt"),
            overwrite: true,
            replace_directory: false,
        })
        .unwrap();
        assert_eq!(fs::read(root.join("data.txt")).unwrap(), b"new-content");
        assert!(!root.join(&temp_a).exists());

        let temp_b = PathBuf::from(format!("nested/{UPLOAD_TEMP_PREFIX}b{UPLOAD_TEMP_SUFFIX}"));
        execute(WorkspaceOperation::WriteFileChunk {
            root: root.clone(),
            relative_path: temp_b.clone(),
            offset: 0,
            bytes: encode_chunk(b"fresh"),
            overwrite: false,
        })
        .unwrap();
        execute(WorkspaceOperation::CommitFileUpload {
            root: root.clone(),
            temp_relative_path: temp_b.clone(),
            relative_path: PathBuf::from("nested/a.txt"),
            overwrite: false,
            replace_directory: false,
        })
        .unwrap();
        assert_eq!(fs::read(root.join("nested/a.txt")).unwrap(), b"fresh");
        assert!(!root.join(&temp_b).exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn commit_file_upload_rejects_foreign_paths_and_replaces_directories() {
        let root = std::env::temp_dir().join(format!("waku-commit-guard-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("other")).unwrap();
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::create_dir_all(root.join("dir_target")).unwrap();
        fs::write(root.join("dir_target/inner.txt"), b"inside").unwrap();

        let temp_other = PathBuf::from(format!("other/{UPLOAD_TEMP_PREFIX}c{UPLOAD_TEMP_SUFFIX}"));
        execute(WorkspaceOperation::WriteFileChunk {
            root: root.clone(),
            relative_path: temp_other.clone(),
            offset: 0,
            bytes: encode_chunk(b"cross-dir"),
            overwrite: false,
        })
        .unwrap();
        assert!(
            execute(WorkspaceOperation::CommitFileUpload {
                root: root.clone(),
                temp_relative_path: temp_other,
                relative_path: PathBuf::from("nested/a.txt"),
                overwrite: true,
                replace_directory: false,
            })
            .is_err()
        );

        fs::write(root.join("plain.txt"), b"keep").unwrap();
        assert!(
            execute(WorkspaceOperation::CommitFileUpload {
                root: root.clone(),
                temp_relative_path: PathBuf::from("plain.txt"),
                relative_path: PathBuf::from("renamed.txt"),
                overwrite: true,
                replace_directory: false,
            })
            .is_err()
        );
        assert_eq!(fs::read(root.join("plain.txt")).unwrap(), b"keep");

        let temp_dir_replace = PathBuf::from(format!("{UPLOAD_TEMP_PREFIX}d{UPLOAD_TEMP_SUFFIX}"));
        execute(WorkspaceOperation::WriteFileChunk {
            root: root.clone(),
            relative_path: temp_dir_replace.clone(),
            offset: 0,
            bytes: encode_chunk(b"replaced-dir"),
            overwrite: false,
        })
        .unwrap();
        execute(WorkspaceOperation::CommitFileUpload {
            root: root.clone(),
            temp_relative_path: temp_dir_replace,
            relative_path: PathBuf::from("dir_target"),
            overwrite: true,
            replace_directory: true,
        })
        .unwrap();
        assert!(root.join("dir_target").is_file());
        assert_eq!(fs::read(root.join("dir_target")).unwrap(), b"replaced-dir");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn commit_file_upload_preserves_directory_when_replace_directory_is_false() {
        let root = std::env::temp_dir().join(format!("waku-commit-dir-guard-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("nested/dir_target")).unwrap();
        fs::write(root.join("nested/dir_target/inner.txt"), b"keep-inside").unwrap();

        let temp = PathBuf::from(format!("nested/{UPLOAD_TEMP_PREFIX}e{UPLOAD_TEMP_SUFFIX}"));
        execute(WorkspaceOperation::WriteFileChunk {
            root: root.clone(),
            relative_path: temp.clone(),
            offset: 0,
            bytes: encode_chunk(b"would-clobber"),
            overwrite: false,
        })
        .unwrap();

        let err = execute(WorkspaceOperation::CommitFileUpload {
            root: root.clone(),
            temp_relative_path: temp.clone(),
            relative_path: PathBuf::from("nested/dir_target"),
            overwrite: true,
            replace_directory: false,
        })
        .unwrap_err();
        assert!(err.to_string().contains("is a folder and was not replaced"));
        assert!(root.join("nested/dir_target").is_dir());
        assert_eq!(
            fs::read(root.join("nested/dir_target/inner.txt")).unwrap(),
            b"keep-inside"
        );
        assert!(root.join(&temp).is_file());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rename_allows_case_only_changes_but_not_distinct_entries() {
        let root = std::env::temp_dir().join(format!("waku-case-rename-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("readme.md"), b"hello").unwrap();

        execute(WorkspaceOperation::RenamePath {
            root: root.clone(),
            from_relative_path: PathBuf::from("readme.md"),
            to_relative_path: PathBuf::from("README.md"),
        })
        .unwrap();
        let names = fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(names.iter().any(|name| name == "README.md"));
        assert!(!names.iter().any(|name| name == "readme.md"));

        fs::write(root.join("x.txt"), b"lower").unwrap();
        if fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(root.join("X.txt"))
            .is_ok()
        {
            fs::write(root.join("X.txt"), b"upper").unwrap();
            assert!(
                execute(WorkspaceOperation::RenamePath {
                    root: root.clone(),
                    from_relative_path: PathBuf::from("x.txt"),
                    to_relative_path: PathBuf::from("X.txt"),
                })
                .is_err()
            );
            assert_eq!(fs::read(root.join("x.txt")).unwrap(), b"lower");
            assert_eq!(fs::read(root.join("X.txt")).unwrap(), b"upper");
        }

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delete_removes_a_directory_link_without_touching_its_target() {
        let root = std::env::temp_dir().join(format!("waku-delete-link-{}", Uuid::new_v4()));
        let outside = std::env::temp_dir().join(format!("waku-delete-target-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "keep").unwrap();

        let link = root.join("link");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, &link).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(&outside, &link).is_ok();
        if !linked {
            fs::remove_dir_all(root).unwrap();
            fs::remove_dir_all(outside).unwrap();
            return;
        }

        execute(WorkspaceOperation::DeletePath {
            root: root.clone(),
            relative_path: PathBuf::from("link"),
        })
        .unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(
            fs::read_to_string(outside.join("keep.txt")).unwrap(),
            "keep"
        );

        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn write_text_file_checks_fingerprint_and_cleans_up_temp_files() {
        let root = std::env::temp_dir().join(format!("waku-write-text-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let file = root.join("note.txt");
        fs::write(&file, "initial").unwrap();
        let initial_fp = text_fingerprint("initial");

        // (a) Matching fingerprint writes.
        execute(WorkspaceOperation::WriteTextFile {
            root: root.clone(),
            relative_path: PathBuf::from("note.txt"),
            content: "updated".to_owned(),
            expected_fingerprint: Some(initial_fp.clone()),
            encoding: TextFileEncoding::Utf8,
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "updated");

        // (b) Stale fingerprint returns TEXT_FILE_CONFLICT_ERROR and leaves file unchanged.
        let err = execute(WorkspaceOperation::WriteTextFile {
            root: root.clone(),
            relative_path: PathBuf::from("note.txt"),
            content: "clobbered".to_owned(),
            expected_fingerprint: Some(initial_fp),
            encoding: TextFileEncoding::Utf8,
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains(TEXT_FILE_CONFLICT_ERROR), "{err}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "updated");

        // Missing file with expected fingerprint also triggers conflict error.
        let missing_err = execute(WorkspaceOperation::WriteTextFile {
            root: root.clone(),
            relative_path: PathBuf::from("missing.txt"),
            content: "new".to_owned(),
            expected_fingerprint: Some(text_fingerprint("")),
            encoding: TextFileEncoding::Utf8,
        })
        .unwrap_err()
        .to_string();
        assert!(
            missing_err.contains(TEXT_FILE_CONFLICT_ERROR),
            "{missing_err}"
        );

        // Non-UTF-8 file on disk with expected fingerprint is treated as a mismatch.
        fs::write(root.join("nonutf8.txt"), [0xff, 0xfe, b'a']).unwrap();
        let nonutf8_err = execute(WorkspaceOperation::WriteTextFile {
            root: root.clone(),
            relative_path: PathBuf::from("nonutf8.txt"),
            content: "utf8".to_owned(),
            expected_fingerprint: Some(text_fingerprint("\u{fffd}\u{fffd}a")),
            encoding: TextFileEncoding::Utf8,
        })
        .unwrap_err()
        .to_string();
        assert!(
            nonutf8_err.contains(TEXT_FILE_CONFLICT_ERROR),
            "{nonutf8_err}"
        );

        // (c) None overwrites unconditionally.
        execute(WorkspaceOperation::WriteTextFile {
            root: root.clone(),
            relative_path: PathBuf::from("note.txt"),
            content: "forced".to_owned(),
            expected_fingerprint: None,
            encoding: TextFileEncoding::Utf8,
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "forced");

        // (d) No .narel-save- files are left behind.
        let leftover_temps = fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".narel-save-")
            })
            .count();
        assert_eq!(leftover_temps, 0);

        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn write_text_file_through_symlink_updates_target_and_preserves_link() {
        let root = std::env::temp_dir().join(format!("waku-write-symlink-{}", Uuid::new_v4()));
        let outside = std::env::temp_dir().join(format!("waku-write-target-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let target = outside.join("target.txt");
        let link = root.join("link.txt");
        fs::write(&target, "before").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        execute(WorkspaceOperation::WriteTextFile {
            root: root.clone(),
            relative_path: PathBuf::from("link.txt"),
            content: "after".to_owned(),
            expected_fingerprint: Some(text_fingerprint("before")),
            encoding: TextFileEncoding::Utf8,
        })
        .unwrap();

        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "after");

        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn list_tree_treats_directory_links_as_directories() {
        let root = std::env::temp_dir().join(format!("waku-tree-links-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("real")).unwrap();
        fs::write(root.join("real/inner.txt"), "hello\n").unwrap();

        #[cfg(unix)]
        let link_created = std::os::unix::fs::symlink(root.join("real"), root.join("link")).is_ok();
        #[cfg(windows)]
        let link_created =
            std::os::windows::fs::symlink_dir(root.join("real"), root.join("link")).is_ok();
        if !link_created {
            let _ = fs::remove_dir_all(&root);
            return;
        }

        #[cfg(unix)]
        let dangling_created =
            std::os::unix::fs::symlink(root.join("missing"), root.join("dangling")).is_ok();
        #[cfg(windows)]
        let dangling_created =
            std::os::windows::fs::symlink_dir(root.join("missing"), root.join("dangling")).is_ok();

        let collapsed = list_tree(&root, &HashSet::new());
        let link_entry = collapsed
            .iter()
            .find(|entry| entry.name == "link")
            .expect("link entry should be listed");
        assert!(link_entry.is_dir);
        assert!(!link_entry.expanded);

        if dangling_created {
            let dangling_entry = collapsed
                .iter()
                .find(|entry| entry.name == "dangling")
                .expect("dangling link entry should be listed");
            assert!(!dangling_entry.is_dir);
        }

        let expanded = HashSet::from([root.join("link")]);
        let expanded_tree = list_tree(&root, &expanded);
        let expected_inner_rel = Path::new("link")
            .join("inner.txt")
            .to_string_lossy()
            .into_owned();
        let inner_entry = expanded_tree
            .iter()
            .find(|entry| entry.relative_path == expected_inner_rel)
            .expect("inner.txt under expanded link should be listed");
        assert_eq!(inner_entry.depth, 1);
        assert!(!inner_entry.is_dir);

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(windows)]
fn list_logical_drives() -> Vec<WorkingTreeEntry> {
    let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    (0..26_u8)
        .filter(|bit| mask & (1_u32 << bit) != 0)
        .map(|bit| {
            let drive = format!("{}:\\", (b'A' + bit) as char);
            WorkingTreeEntry {
                relative_path: drive.clone(),
                absolute_path: PathBuf::from(&drive),
                name: drive,
                is_dir: true,
                expanded: false,
                depth: 0,
            }
        })
        .collect()
}

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

/// Resolve a user-supplied workspace path on this daemon host:
/// - expands a leading `~` or `~/` (`~\` on Windows) to the host's home dir;
/// - checks that the path exists;
/// - if it names a regular file, resolves to its parent directory;
/// - canonicalizes and strips any Windows `\\?\` verbatim prefix.
pub fn resolve_workspace_directory(raw: &str) -> anyhow::Result<PathBuf> {
    if raw.trim().is_empty() {
        bail!("workspace path must not be empty");
    }
    let expanded = expand_leading_tilde(raw)?;
    let metadata = fs::metadata(&expanded).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            anyhow!("workspace path does not exist: {}", expanded.display())
        } else {
            anyhow!(
                "could not access workspace path {}: {error}",
                expanded.display()
            )
        }
    })?;
    let target = if metadata.is_dir() {
        expanded
    } else if metadata.is_file() {
        expanded
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    } else {
        bail!(
            "workspace path is not a directory or file: {}",
            expanded.display()
        );
    };
    let canonical = fs::canonicalize(&target)
        .with_context(|| format!("could not resolve workspace path: {}", target.display()))?;
    Ok(strip_windows_verbatim(canonical))
}

fn expand_leading_tilde(raw: &str) -> anyhow::Result<PathBuf> {
    if raw == "~" {
        return dirs::home_dir().ok_or_else(|| anyhow!("home directory is unavailable"));
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        let home = dirs::home_dir().ok_or_else(|| anyhow!("home directory is unavailable"))?;
        return Ok(home.join(rest));
    }
    #[cfg(windows)]
    {
        let bytes = raw.as_bytes();
        if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Ok(PathBuf::from(format!("{raw}\\")));
        }
    }
    Ok(PathBuf::from(raw))
}
