use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::types::GroupError;

const MAX_GROUP_ID_LEN: usize = 128;
const MAX_ARTIFACT_TREE_DEPTH: usize = 32;

const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

fn path_err(msg: impl Into<String>) -> GroupError {
    GroupError::PathViolation(msg.into())
}

fn input_err(msg: impl Into<String>) -> GroupError {
    GroupError::InvalidInput(msg.into())
}

fn io_err(msg: impl Into<String>) -> GroupError {
    GroupError::Io(msg.into())
}

fn is_reserved_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    RESERVED_WINDOWS_NAMES.contains(&stem.as_str())
}

fn normalize_verbatim_path(path: &Path) -> PathBuf {
    path.to_string_lossy()
        .strip_prefix(r"\\?\")
        .map(PathBuf::from)
        .unwrap_or_else(|| path.to_path_buf())
}

fn canonicalize_norm(path: &Path, label: &str) -> Result<PathBuf, GroupError> {
    fs::canonicalize(path)
        .map(|p| normalize_verbatim_path(&p))
        .map_err(|e| io_err(format!("failed to canonicalize '{label}': {e}")))
}

pub(super) fn is_reparse_point_or_symlink_meta(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

pub(super) fn symlink_meta_or_not_found(
    path: &Path,
    not_found_msg: &str,
    stat_label: &str,
) -> Result<fs::Metadata, GroupError> {
    fs::symlink_metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            GroupError::NotFound(not_found_msg.to_string())
        } else {
            io_err(format!("failed to stat '{stat_label}': {e}"))
        }
    })
}

/// Validate `group_id` as a safe single directory name under `<user_data>/bots/groups/`.
pub fn validate_group_id(group_id: &str) -> Result<(), GroupError> {
    if group_id.is_empty() {
        return Err(input_err("group_id cannot be empty"));
    }
    if group_id.len() > MAX_GROUP_ID_LEN {
        return Err(input_err(format!("group_id exceeds {MAX_GROUP_ID_LEN} characters")));
    }
    if ['/', '\\', ':', '\0'].iter().any(|&c| group_id.contains(c)) || group_id.contains("..") {
        return Err(path_err(format!("group_id '{group_id}' contains forbidden path characters")));
    }
    if group_id.starts_with('.') || group_id.ends_with('.') {
        return Err(path_err(format!("group_id '{group_id}' must not start or end with '.'")));
    }
    if !group_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return Err(input_err(format!(
            "group_id '{group_id}' may only contain ASCII letters, digits, '-', and '_'"
        )));
    }
    if is_reserved_windows_name(group_id) {
        return Err(path_err(format!("group_id '{group_id}' uses a reserved Windows device name")));
    }
    Ok(())
}

/// Verify that `candidate` is strictly a direct non-symlink child directory inside `groups_root`.
pub fn ensure_path_inside_groups_root(groups_root: &Path, candidate: &Path) -> Result<PathBuf, GroupError> {
    if candidate.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(path_err(format!("group path '{}' contains parent traversal", candidate.display())));
    }
    let norm_root = normalize_verbatim_path(groups_root);
    let norm_cand = normalize_verbatim_path(candidate);
    let rel = norm_cand
        .strip_prefix(&norm_root)
        .ok()
        .filter(|_| norm_cand != norm_root)
        .ok_or_else(|| {
            path_err(format!(
                "group path '{}' is outside groups directory '{}'",
                candidate.display(),
                groups_root.display()
            ))
        })?;

    let mut comps = rel.components();
    let Some(Component::Normal(first_segment)) = comps.next() else {
        return Err(path_err(format!("group path '{}' is not a valid direct child of groups directory", candidate.display())));
    };
    if comps.next().is_some() {
        return Err(path_err(format!("group path '{}' must be a direct child of groups directory", candidate.display())));
    }
    validate_group_id(&first_segment.to_string_lossy())?;

    if candidate.exists() {
        let meta = fs::symlink_metadata(candidate)
            .map_err(|e| io_err(format!("failed to stat group directory '{}': {e}", candidate.display())))?;
        if is_reparse_point_or_symlink_meta(&meta) {
            return Err(path_err(format!("group path '{}' must not be a symlink or reparse point", candidate.display())));
        }
        let canon_root = canonicalize_norm(groups_root, &groups_root.to_string_lossy())?;
        let canon_cand = canonicalize_norm(candidate, &candidate.to_string_lossy())?;
        if !canon_cand.starts_with(&canon_root)
            || canon_cand == canon_root
            || canon_cand.parent() != Some(canon_root.as_path())
        {
            return Err(path_err(format!(
                "canonical group path '{}' escapes groups root '{}'",
                canon_cand.display(),
                canon_root.display()
            )));
        }
        return Ok(canon_cand);
    }
    Ok(norm_cand)
}

pub(super) fn validate_artifact_rel_path(raw: &str, allow_empty: bool) -> Result<Vec<String>, GroupError> {
    if raw.chars().any(char::is_control) {
        return Err(path_err("artifact path contains illegal control characters"));
    }
    if raw.is_empty() {
        return if allow_empty { Ok(Vec::new()) } else { Err(input_err("artifact path cannot be empty")) };
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(path_err(format!("absolute or UNC artifact path is not allowed: '{raw}'")));
    }
    let trimmed = if allow_empty {
        raw.strip_suffix('/').or_else(|| raw.strip_suffix('\\')).unwrap_or(raw)
    } else {
        raw
    };
    if trimmed.is_empty() {
        return Err(path_err(format!("invalid relative artifact path: '{raw}'")));
    }
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                return Err(path_err(format!("absolute or drive-prefixed artifact path is not allowed: '{raw}'")));
            }
            Component::ParentDir => return Err(path_err(format!("path traversal ('..') is not allowed: '{raw}'"))),
            Component::CurDir => return Err(path_err(format!("dot segment ('.') is not allowed: '{raw}'"))),
            Component::Normal(_) => {}
        }
    }
    trimmed
        .split(['/', '\\'])
        .map(|seg| validate_artifact_segment(seg, raw).map(|()| seg.to_string()))
        .collect()
}

fn validate_artifact_segment(seg: &str, full_raw: &str) -> Result<(), GroupError> {
    if seg.is_empty() {
        return Err(path_err(format!("empty path segment in '{full_raw}'")));
    }
    if seg == "." || seg == ".." {
        return Err(path_err(format!("path traversal segment '{seg}' is not allowed in '{full_raw}'")));
    }
    if seg.contains('\0') || seg.chars().any(|c| matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*')) {
        return Err(path_err(format!("invalid characters in artifact path segment '{seg}'")));
    }
    if seg.ends_with(' ') || seg.ends_with('.') {
        return Err(path_err(format!("artifact path segment '{seg}' cannot end with a space or dot")));
    }
    if is_reserved_windows_name(seg) {
        return Err(path_err(format!("reserved Windows filename is not allowed: '{seg}'")));
    }
    Ok(())
}

pub(super) fn verify_canonical_artifact_inside(
    canon_root: &Path,
    target: &Path,
    rel_label: &str,
) -> Result<PathBuf, GroupError> {
    let canon_target = canonicalize_norm(target, rel_label)?;
    if !canon_target.starts_with(canon_root) {
        return Err(path_err(format!("path escapes group directory boundary: '{rel_label}'")));
    }
    Ok(canon_target)
}

/// Walk `dir_segments` under `canon_root` without following symlinks or junctions.
pub(super) fn walk_artifact_dirs(
    canon_root: &Path,
    dir_segments: &[String],
    create_missing: bool,
) -> Result<PathBuf, GroupError> {
    let mut cur = canon_root.to_path_buf();
    let mut walked = Vec::with_capacity(dir_segments.len());

    for seg in dir_segments {
        walked.push(seg.as_str());
        let rel = walked.join("/");
        cur = cur.join(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if is_reparse_point_or_symlink_meta(&meta) => {
                return Err(path_err(format!("refusing to traverse symlink or junction: '{rel}'")));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(input_err(format!("path component is not a directory: '{rel}'")));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && create_missing => {
                fs::create_dir(&cur).map_err(|err| io_err(format!("failed to create directory '{rel}': {err}")))?;
                let meta = fs::symlink_metadata(&cur)
                    .map_err(|err| io_err(format!("failed to stat created directory '{rel}': {err}")))?;
                if is_reparse_point_or_symlink_meta(&meta) || !meta.is_dir() {
                    return Err(path_err(format!("unexpected non-directory or link at '{rel}'")));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(GroupError::NotFound(format!("directory not found: '{rel}'")));
            }
            Err(e) => return Err(io_err(format!("failed to stat '{rel}': {e}"))),
        }
        verify_canonical_artifact_inside(canon_root, &cur, &rel)?;
    }
    Ok(cur)
}

/// Recursively verify (`delete == false`) or remove (`delete == true`) an artifact tree safely.
pub(super) fn visit_artifact_tree(
    canon_root: &Path,
    dir: &Path,
    depth: usize,
    delete: bool,
) -> Result<(), GroupError> {
    if depth > MAX_ARTIFACT_TREE_DEPTH {
        return Err(path_err(format!("directory nesting exceeds maximum depth ({MAX_ARTIFACT_TREE_DEPTH})")));
    }
    let read_dir = fs::read_dir(dir)
        .map_err(|e| io_err(format!("failed to read directory '{}' for deletion: {e}", dir.display())))?;
    for entry_res in read_dir {
        let child_path = entry_res
            .map_err(|e| io_err(format!("failed to read directory entry: {e}")))?
            .path();
        let child_meta = fs::symlink_metadata(&child_path)
            .map_err(|e| io_err(format!("failed to stat '{}': {e}", child_path.display())))?;
        if is_reparse_point_or_symlink_meta(&child_meta) {
            return Err(path_err(format!(
                "refusing to delete directory containing symlink or junction: '{}'",
                child_path.display()
            )));
        }
        verify_canonical_artifact_inside(canon_root, &child_path, &child_path.to_string_lossy())?;
        if child_meta.is_dir() {
            visit_artifact_tree(canon_root, &child_path, depth + 1, delete)?;
        } else if delete {
            fs::remove_file(&child_path)
                .map_err(|e| io_err(format!("failed to delete artifact '{}': {e}", child_path.display())))?;
        }
    }
    if delete {
        fs::remove_dir(dir).map_err(|e| io_err(format!("failed to remove directory '{}': {e}", dir.display())))?;
    }
    Ok(())
}

pub(super) fn artifact_modified_ms(meta: &fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
}
