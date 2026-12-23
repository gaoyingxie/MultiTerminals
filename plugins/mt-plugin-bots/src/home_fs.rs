//! Sandboxed filesystem operations for a Bot's persistent home directory.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::skills_mount::{
    is_reparse_point_or_symlink_meta, normalize_path_key, paths_equal_normalized,
};
use super::store::{atomic_write, file_mtime_ms, is_reserved_windows_name};

#[allow(dead_code)]
pub const MAX_FILE_BYTES: u64 = 512 * 1024;
#[allow(dead_code)]
pub const MAX_LIST_ENTRIES: usize = 500;
const MAX_LIST_SCAN: usize = 5_000;
const MAX_PATH_DEPTH: usize = 32;
const MAX_COMPONENT_LEN: usize = 255;
const SYSTEM_NOISE_NAMES: &[&str] = &[".ds_store", "thumbs.db", "desktop.ini"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotHomeEntry {
    pub name: String,
    pub rel_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_at: u64,
    pub is_symlink: bool,
    pub readonly: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotHomeFileContent {
    pub rel_path: String,
    pub content: Option<String>,
    pub binary: bool,
    pub size: u64,
    pub truncated: bool,
    pub readonly: bool,
}

#[allow(dead_code)]
pub fn list_dir(bot_home: &Path, rel_dir: Option<&str>) -> Result<Vec<BotHomeEntry>, String> {
    let canon_home = canonicalize_bot_home(bot_home)?;
    let prefix_segments = match rel_dir {
        None => Vec::new(),
        Some(raw) => validate_rel_path(raw, true)?,
    };
    let target_dir = if prefix_segments.is_empty() {
        canon_home.clone()
    } else {
        walk_existing_dirs_no_follow(&canon_home, &prefix_segments)?
    };
    let read_dir = fs::read_dir(&target_dir)
        .map_err(|e| format!("failed to read directory {}: {e}", target_dir.display()))?;
    let prefix_str = prefix_segments.join("/");
    let mut entries = Vec::new();
    for raw_entry in read_dir.take(MAX_LIST_SCAN) {
        let Ok(entry) = raw_entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() || is_system_noise(&name) { continue; }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else { continue };
        let is_symlink = is_reparse_point_or_symlink_meta(&meta);
        let is_dir = is_dir_without_following(&meta, is_symlink);
        let size = if is_dir || is_symlink { 0 } else { meta.len() };
        let mut child_segments = prefix_segments.clone();
        child_segments.push(name.clone());
        let rel_path = if prefix_str.is_empty() { name.clone() } else { format!("{prefix_str}/{name}") };
        let os_file_readonly = !is_dir && !is_symlink && meta.permissions().readonly();
        let readonly = is_symlink || is_readonly_rel_path(&child_segments) || os_file_readonly;
        entries.push(BotHomeEntry {
            name, rel_path, is_dir, size, modified_at: file_mtime_ms(&meta), is_symlink, readonly,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    entries.truncate(MAX_LIST_ENTRIES);
    Ok(entries)
}

#[allow(dead_code)]
pub fn read_file(bot_home: &Path, rel_path: &str) -> Result<BotHomeFileContent, String> {
    let canon_home = canonicalize_bot_home(bot_home)?;
    let segments = validate_rel_path(rel_path, false)?;
    let rel_norm = segments.join("/");
    let parent_dir = walk_existing_dirs_no_follow(&canon_home, &segments[..segments.len() - 1])?;
    let target = parent_dir.join(&segments[segments.len() - 1]);
    let meta = fs::symlink_metadata(&target).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound { format!("file not found: '{rel_norm}'") }
        else { format!("failed to stat '{rel_norm}': {e}") }
    })?;
    if is_reparse_point_or_symlink_meta(&meta) {
        return Err(format!("refusing to read through symlink or junction: '{rel_norm}'"));
    }
    if meta.is_dir() { return Err(format!("path is a directory, not a file: '{rel_norm}'")); }
    if !meta.is_file() { return Err(format!("path is not a regular file: '{rel_norm}'")); }
    verify_canonical_inside(&canon_home, &target, &rel_norm)?;

    let readonly = is_readonly_rel_path(&segments) || meta.permissions().readonly();
    let mk = |content, binary, size, truncated| BotHomeFileContent {
        rel_path: rel_norm.clone(), content, binary, size, truncated, readonly,
    };
    let reported_size = meta.len();
    if reported_size > MAX_FILE_BYTES {
        return Ok(mk(None, false, reported_size, true));
    }
    let file = File::open(&target).map_err(|e| format!("failed to open '{rel_norm}': {e}"))?;
    let mut buf = Vec::with_capacity((reported_size as usize).min(64 * 1024));
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut buf)
        .map_err(|e| format!("failed to read '{rel_norm}': {e}"))?;
    let actual_size = buf.len() as u64;
    if actual_size > MAX_FILE_BYTES { return Ok(mk(None, false, actual_size, true)); }
    if buf.contains(&0u8) { return Ok(mk(None, true, actual_size, false)); }
    match String::from_utf8(buf) {
        Ok(text) => Ok(mk(Some(text), false, actual_size, false)),
        Err(_) => Ok(mk(None, true, actual_size, false)),
    }
}

#[allow(dead_code)]
pub fn write_file(bot_home: &Path, rel_path: &str, content: &str) -> Result<BotHomeEntry, String> {
    let segments = validate_rel_path(rel_path, false)?;
    let rel_norm = segments.join("/");
    if is_readonly_rel_path(&segments) {
        return Err(format!("refusing to write protected read-only path: '{rel_norm}'"));
    }
    let content_len = content.len() as u64;
    if content_len > MAX_FILE_BYTES {
        return Err(format!("file content exceeds maximum allowed size of {MAX_FILE_BYTES} bytes (got {content_len} bytes)"));
    }
    let canon_home = canonicalize_bot_home(bot_home)?;
    let parent_dir = ensure_parent_dirs_no_follow(&canon_home, &segments[..segments.len() - 1])?;
    let file_name = &segments[segments.len() - 1];
    let target = parent_dir.join(file_name);
    match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if is_reparse_point_or_symlink_meta(&meta) {
                return Err(format!("refusing to write through symlink or junction: '{rel_norm}'"));
            }
            if meta.is_dir() { return Err(format!("cannot overwrite directory with file: '{rel_norm}'")); }
            if meta.permissions().readonly() {
                return Err(format!("refusing to overwrite read-only file: '{rel_norm}'"));
            }
            verify_canonical_inside(&canon_home, &target, &rel_norm)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("failed to stat '{rel_norm}': {e}")),
    }
    atomic_write(&target, content.as_bytes())?;
    let meta = fs::symlink_metadata(&target).map_err(|e| format!("failed to stat written file '{rel_norm}': {e}"))?;
    Ok(BotHomeEntry {
        name: file_name.clone(), rel_path: rel_norm, is_dir: false,
        size: meta.len(), modified_at: file_mtime_ms(&meta), is_symlink: false, readonly: false,
    })
}

#[allow(dead_code)]
pub fn delete_entry(bot_home: &Path, rel_path: &str) -> Result<(), String> {
    let segments = validate_rel_path(rel_path, false)?;
    let rel_norm = segments.join("/");
    if is_readonly_rel_path(&segments) {
        return Err(format!("refusing to delete protected read-only path: '{rel_norm}'"));
    }
    if is_delete_protected_rel_path(&segments) {
        return Err(format!("refusing to delete protected core file: '{rel_norm}'"));
    }
    let canon_home = canonicalize_bot_home(bot_home)?;
    let parent_dir = walk_existing_dirs_no_follow(&canon_home, &segments[..segments.len() - 1])?;
    let target = parent_dir.join(&segments[segments.len() - 1]);
    let meta = fs::symlink_metadata(&target).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound { format!("path not found: '{rel_norm}'") }
        else { format!("failed to stat '{rel_norm}': {e}") }
    })?;
    if is_reparse_point_or_symlink_meta(&meta) {
        return Err(format!("refusing to delete symlink or junction: '{rel_norm}'"));
    }
    let canon_target = verify_canonical_inside(&canon_home, &target, &rel_norm)?;
    if paths_equal_normalized(&canon_home, &canon_target) {
        return Err("refusing to delete bot home root directory".into());
    }
    if meta.is_dir() {
        verify_dir_tree_deletable(&canon_home, &target, &segments, 0)?;
        remove_dir_tree_no_follow(&canon_home, &target, 0)?;
    } else {
        if meta.permissions().readonly() {
            return Err(format!("refusing to delete read-only file: '{rel_norm}'"));
        }
        fs::remove_file(&target).map_err(|e| format!("failed to delete file '{rel_norm}': {e}"))?;
    }
    Ok(())
}

fn validate_rel_path(raw: &str, allow_empty: bool) -> Result<Vec<String>, String> {
    if raw.chars().any(char::is_control) { return Err("path contains illegal control characters".into()); }
    if raw.is_empty() { return if allow_empty { Ok(Vec::new()) } else { Err("path cannot be empty".into()) }; }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(format!("absolute or UNC path is not allowed: '{raw}'"));
    }
    let trimmed = if allow_empty { raw.strip_suffix('/').or_else(|| raw.strip_suffix('\\')).unwrap_or(raw) } else { raw };
    if trimmed.is_empty() { return Err(format!("invalid relative path: '{raw}'")); }
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => return Err(format!("absolute or drive-prefixed path is not allowed: '{raw}'")),
            Component::ParentDir => return Err(format!("path traversal ('..') is not allowed: '{raw}'")),
            Component::CurDir => return Err(format!("dot segment ('.') is not allowed: '{raw}'")),
            Component::Normal(_) => {}
        }
    }
    let mut segments = Vec::new();
    for seg in trimmed.split(['/', '\\']) {
        validate_segment(seg, raw)?;
        segments.push(seg.to_string());
    }
    if segments.is_empty() { return Err(format!("path cannot be empty: '{raw}'")); }
    if segments.len() > MAX_PATH_DEPTH {
        return Err(format!("path exceeds maximum nesting depth of {MAX_PATH_DEPTH}: '{raw}'"));
    }
    Ok(segments)
}

fn validate_segment(seg: &str, full_raw: &str) -> Result<(), String> {
    if seg.is_empty() { return Err(format!("path contains an empty segment: '{full_raw}'")); }
    if seg == "." || seg == ".." { return Err(format!("path segment '{seg}' is not allowed: '{full_raw}'")); }
    if seg.len() > MAX_COMPONENT_LEN { return Err(format!("path segment exceeds {MAX_COMPONENT_LEN} bytes: '{seg}'")); }
    if seg.ends_with('.') || seg.ends_with(' ') {
        return Err(format!("path segment cannot end with a dot or space: '{seg}'"));
    }
    if let Some(ch) = seg.chars().find(|ch| ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')) {
        return Err(format!("path segment contains illegal character '{ch}': '{full_raw}'"));
    }
    let stem = seg.split('.').next().unwrap_or("").trim_end_matches(' ');
    if is_reserved_windows_name(stem) {
        return Err(format!("Windows reserved device name is not allowed: '{seg}'"));
    }
    Ok(())
}

fn is_readonly_rel_path(segments: &[String]) -> bool {
    let Some(first) = segments.first() else { return false };
    (segments.len() == 1 && (first.eq_ignore_ascii_case("bot.json") || first.eq_ignore_ascii_case(".mt-mounted-skills.json")))
        || first.eq_ignore_ascii_case(".agents")
        || first.eq_ignore_ascii_case(".claude")
        || first.eq_ignore_ascii_case("runs")
}

fn is_delete_protected_rel_path(segments: &[String]) -> bool {
    segments.len() == 1 && (segments[0].eq_ignore_ascii_case("SOUL.md") || segments[0].eq_ignore_ascii_case("MEMORY.md"))
}

fn is_system_noise(name: &str) -> bool {
    SYSTEM_NOISE_NAMES.iter().any(|n| n.eq_ignore_ascii_case(name)) || is_atomic_temp_name(name)
}

fn is_atomic_temp_name(name: &str) -> bool {
    let Some(without_tmp) = name.strip_suffix(".tmp") else { return false };
    let Some((before_seq, seq)) = without_tmp.rsplit_once('.') else { return false };
    let Some((orig, pid)) = before_seq.rsplit_once('.') else { return false };
    !orig.is_empty() && !pid.is_empty() && !seq.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit()) && seq.bytes().all(|b| b.is_ascii_digit())
}

fn canonicalize_bot_home(bot_home: &Path) -> Result<PathBuf, String> {
    let meta = fs::metadata(bot_home)
        .map_err(|e| format!("bot home directory is not accessible ({}): {e}", bot_home.display()))?;
    if !meta.is_dir() { return Err(format!("bot home path is not a directory: {}", bot_home.display())); }
    fs::canonicalize(bot_home).map_err(|e| format!("failed to canonicalize bot home ({}): {e}", bot_home.display()))
}

fn walk_existing_dirs_no_follow(canon_home: &Path, segments: &[String]) -> Result<PathBuf, String> {
    let (mut cur, mut walked) = (canon_home.to_path_buf(), Vec::with_capacity(segments.len()));
    for seg in segments {
        walked.push(seg.as_str());
        cur.push(seg);
        let label = walked.join("/");
        let meta = fs::symlink_metadata(&cur).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound { format!("directory not found: '{label}'") }
            else { format!("failed to stat '{label}': {e}") }
        })?;
        if is_reparse_point_or_symlink_meta(&meta) { return Err(format!("refusing to traverse symlink or junction: '{label}'")); }
        if !meta.is_dir() { return Err(format!("path component is not a directory: '{label}'")); }
        verify_canonical_inside(canon_home, &cur, &label)?;
    }
    Ok(cur)
}

fn ensure_parent_dirs_no_follow(canon_home: &Path, segments: &[String]) -> Result<PathBuf, String> {
    let (mut cur, mut walked) = (canon_home.to_path_buf(), Vec::with_capacity(segments.len()));
    for seg in segments {
        walked.push(seg.as_str());
        cur.push(seg);
        let label = walked.join("/");
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_reparse_point_or_symlink_meta(&meta) { return Err(format!("refusing to traverse symlink or junction: '{label}'")); }
                if !meta.is_dir() { return Err(format!("cannot create directory under non-directory path: '{label}'")); }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cur).map_err(|err| format!("failed to create directory '{label}': {err}"))?;
                let created_meta = fs::symlink_metadata(&cur).map_err(|err| format!("failed to stat created directory '{label}': {err}"))?;
                if is_reparse_point_or_symlink_meta(&created_meta) || !created_meta.is_dir() {
                    return Err(format!("created directory failed safety verification: '{label}'"));
                }
            }
            Err(e) => return Err(format!("failed to stat '{label}': {e}")),
        }
        verify_canonical_inside(canon_home, &cur, &label)?;
    }
    Ok(cur)
}

fn is_within_canonical_home(canon_home: &Path, canon_target: &Path) -> bool {
    let (home, t) = (normalize_path_key(canon_home), normalize_path_key(canon_target));
    t == home || t.strip_prefix(&home).is_some_and(|r| r.starts_with('/'))
}

fn verify_canonical_inside(canon_home: &Path, target: &Path, label: &str) -> Result<PathBuf, String> {
    let canon_target = fs::canonicalize(target).map_err(|e| format!("failed to canonicalize '{label}': {e}"))?;
    if !is_within_canonical_home(canon_home, &canon_target) {
        return Err(format!("path escapes bot home boundary after canonicalization: '{label}'"));
    }
    Ok(canon_target)
}

fn verify_dir_tree_deletable(canon_home: &Path, dir: &Path, dir_segments: &[String], depth: usize) -> Result<(), String> {
    if depth > MAX_PATH_DEPTH { return Err(format!("refusing to delete directory deeper than {MAX_PATH_DEPTH} levels")); }
    for entry in fs::read_dir(dir).map_err(|e| format!("failed to read directory {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("failed to iterate directory: {e}"))?;
        let child_path = entry.path();
        let meta = fs::symlink_metadata(&child_path).map_err(|e| format!("failed to stat {}: {e}", child_path.display()))?;
        let mut child_segments = dir_segments.to_vec();
        child_segments.push(entry.file_name().to_string_lossy().into_owned());
        let child_label = child_segments.join("/");
        if is_reparse_point_or_symlink_meta(&meta) {
            return Err(format!("refusing to delete directory containing symlink or junction: '{child_label}'"));
        }
        if is_readonly_rel_path(&child_segments) || is_delete_protected_rel_path(&child_segments) {
            return Err(format!("refusing to delete directory containing protected path: '{child_label}'"));
        }
        if meta.is_dir() {
            verify_canonical_inside(canon_home, &child_path, &child_label)?;
            verify_dir_tree_deletable(canon_home, &child_path, &child_segments, depth + 1)?;
        } else if meta.permissions().readonly() {
            return Err(format!("refusing to delete directory containing read-only file: '{child_label}'"));
        }
    }
    Ok(())
}

fn remove_dir_tree_no_follow(canon_home: &Path, dir: &Path, depth: usize) -> Result<(), String> {
    if depth > MAX_PATH_DEPTH { return Err(format!("refusing to delete directory deeper than {MAX_PATH_DEPTH} levels")); }
    let dir_meta = fs::symlink_metadata(dir).map_err(|e| format!("failed to stat {} before removal: {e}", dir.display()))?;
    if is_reparse_point_or_symlink_meta(&dir_meta) {
        return Err(format!("refusing to follow symlink or junction during removal: {}", dir.display()));
    }
    if !dir_meta.is_dir() { return Err(format!("expected directory for removal: {}", dir.display())); }
    for entry in fs::read_dir(dir).map_err(|e| format!("failed to read directory {}: {e}", dir.display()))? {
        let child = entry.map_err(|e| format!("failed to read entry in {}: {e}", dir.display()))?.path();
        let meta = match fs::symlink_metadata(&child) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("failed to stat {} before removal: {e}", child.display())),
        };
        if is_reparse_point_or_symlink_meta(&meta) {
            return Err(format!("refusing to delete symlink or junction encountered during removal: {}", child.display()));
        }
        if meta.is_dir() {
            verify_canonical_inside(canon_home, &child, &child.display().to_string())?;
            remove_dir_tree_no_follow(canon_home, &child, depth + 1)?;
        } else {
            fs::remove_file(&child).map_err(|e| format!("failed to delete file {}: {e}", child.display()))?;
        }
    }
    fs::remove_dir(dir).map_err(|e| format!("failed to delete directory {}: {e}", dir.display()))
}

#[cfg(windows)]
fn is_dir_without_following(meta: &fs::Metadata, is_symlink: bool) -> bool {
    use std::os::windows::fs::MetadataExt;
    if is_symlink { (meta.file_attributes() & 0x0000_0010) != 0 } else { meta.is_dir() }
}

#[cfg(not(windows))]
fn is_dir_without_following(meta: &fs::Metadata, is_symlink: bool) -> bool { !is_symlink && meta.is_dir() }
// ------------------------------------------------------------------ Tests

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    fn strip_windows_extended_prefix_str(raw: &str) -> String { crate::skills_mount::display_clean_path(Path::new(raw)) }

    use super::*;
    use crate::skills_mount::{safe_remove_dir_all_no_follow, sync_bot_skills};
    use crate::types::BotLinkedProject;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-home-fs-{}-{}-{}",
            std::process::id(),
            label,
            seq
        ));
        let _ = safe_remove_dir_all_no_follow(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seed_bot_home(root: &Path) -> PathBuf {
        let home = root.join("bot-home");
        fs::create_dir_all(home.join("memory")).unwrap();
        fs::create_dir_all(home.join("scripts")).unwrap();
        fs::write(home.join("bot.json"), r#"{"id":"bot_1","name":"Alpha"}"#).unwrap();
        fs::write(home.join("SOUL.md"), "# Soul\n").unwrap();
        fs::write(home.join("MEMORY.md"), "# Memory\n").unwrap();
        home
    }

    /// Create an NTFS directory junction (Windows, no admin required) or POSIX directory symlink.
    #[cfg(windows)]
    fn create_dir_link(target_dir: &Path, link_path: &Path) {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::null_mut;

        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        };
        use windows_sys::Win32::System::IO::DeviceIoControl;

        const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
        const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

        let canon_target = fs::canonicalize(target_dir).unwrap();
        let target_str = canon_target.to_string_lossy();
        let stripped = target_str.strip_prefix(r"\\?\").unwrap_or(&target_str);
        let print_name = if stripped.len() > 3 {
            stripped.trim_end_matches('\\')
        } else {
            stripped
        };
        let substitute_name = format!(r"\??\{print_name}");

        let sub_u16: Vec<u16> = OsStr::new(&substitute_name).encode_wide().collect();
        let print_u16: Vec<u16> = OsStr::new(print_name).encode_wide().collect();
        let sub_byte_len = sub_u16.len() * 2;
        let print_byte_len = print_u16.len() * 2;
        let reparse_data_len = 8 + sub_byte_len + 2 + print_byte_len + 2;

        let mut buf = Vec::with_capacity(8 + reparse_data_len);
        buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buf.extend_from_slice(&(reparse_data_len as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(sub_byte_len as u16).to_le_bytes());
        buf.extend_from_slice(&((sub_byte_len + 2) as u16).to_le_bytes());
        buf.extend_from_slice(&(print_byte_len as u16).to_le_bytes());
        for unit in &sub_u16 {
            buf.extend_from_slice(&unit.to_le_bytes());
        }
        buf.extend_from_slice(&0u16.to_le_bytes());
        for unit in &print_u16 {
            buf.extend_from_slice(&unit.to_le_bytes());
        }
        buf.extend_from_slice(&0u16.to_le_bytes());

        if let Some(parent) = link_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::create_dir(link_path).unwrap();

        let wide_link: Vec<u16> = link_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let handle = unsafe {
            CreateFileW(
                wide_link.as_ptr(),
                FILE_GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        assert_ne!(handle, INVALID_HANDLE_VALUE);
        assert!(!handle.is_null());

        let mut returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_SET_REPARSE_POINT,
                buf.as_ptr() as *const _,
                buf.len() as u32,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
            )
        };
        unsafe {
            CloseHandle(handle);
        }
        assert_ne!(
            ok,
            0,
            "failed to create NTFS junction: {}",
            std::io::Error::last_os_error()
        );
    }

    #[cfg(not(windows))]
    fn create_dir_link(target_dir: &Path, link_path: &Path) {
        if let Some(parent) = link_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        std::os::unix::fs::symlink(target_dir, link_path).unwrap();
    }

    #[test]
    fn list_dir_sorts_dirs_first_case_insensitive_and_filters_system_noise() {
        let root = temp_dir("list-sort");
        let home = seed_bot_home(&root);
        fs::create_dir_all(home.join("AlphaDir")).unwrap();
        fs::write(home.join("zebra.txt"), "z").unwrap();
        fs::write(home.join("alpha.txt"), "a").unwrap();
        fs::write(home.join(".DS_Store"), "noise").unwrap();
        fs::write(home.join("Thumbs.db"), "noise").unwrap();
        fs::write(home.join("desktop.ini"), "noise").unwrap();
        fs::write(home.join("SOUL.md.12345.0.tmp"), "atomic-temp").unwrap();
        // User-authored `.tmp` file without `.<pid>.<seq>.tmp` pattern stays visible.
        fs::write(home.join("notes.tmp"), "keep").unwrap();

        let entries = list_dir(&home, None).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();

        assert_eq!(
            names,
            vec![
                "AlphaDir",
                "memory",
                "scripts",
                "alpha.txt",
                "bot.json",
                "MEMORY.md",
                "notes.tmp",
                "SOUL.md",
                "zebra.txt",
            ]
        );

        let dir_count = entries.iter().filter(|e| e.is_dir).count();
        assert_eq!(dir_count, 3);
        assert!(entries[..3].iter().all(|e| e.is_dir && e.size == 0));
        assert!(entries[3..].iter().all(|e| !e.is_dir && !e.is_symlink));

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn list_dir_nested_subdirectory_and_trailing_slash() {
        let root = temp_dir("list-nested");
        let home = seed_bot_home(&root);
        fs::write(home.join("memory").join("2026-01-01.md"), "day 1").unwrap();
        fs::write(home.join("memory").join("2026-01-02.md"), "day 2").unwrap();

        let a = list_dir(&home, Some("memory")).unwrap();
        let b = list_dir(&home, Some("memory/")).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].rel_path, "memory/2026-01-01.md");
        assert_eq!(a[1].rel_path, "memory/2026-01-02.md");

        let root_empty = list_dir(&home, Some("")).unwrap();
        assert_eq!(root_empty, list_dir(&home, None).unwrap());

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn list_dir_enforces_max_entries_cap() {
        let root = temp_dir("list-cap");
        let home = seed_bot_home(&root);
        let bulk = home.join("bulk");
        fs::create_dir_all(&bulk).unwrap();

        for idx in 0..(MAX_LIST_ENTRIES + 25) {
            let file_name = format!("item-{idx:04}.txt");
            fs::write(bulk.join(file_name), "x").unwrap();
        }

        let entries = list_dir(&home, Some("bulk")).unwrap();
        assert_eq!(entries.len(), MAX_LIST_ENTRIES);
        assert_eq!(entries[0].name, "item-0000.txt");
        assert_eq!(
            entries[MAX_LIST_ENTRIES - 1].name,
            format!("item-{:04}.txt", MAX_LIST_ENTRIES - 1)
        );

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn list_dir_and_read_file_annotate_readonly_flags_correctly() {
        let root = temp_dir("readonly-flags");
        let home = seed_bot_home(&root);
        fs::write(home.join(".mt-mounted-skills.json"), "{}").unwrap();
        fs::create_dir_all(home.join("runs")).unwrap();
        fs::write(home.join("runs").join("run-1.jsonl"), "{\"ok\":true}\n").unwrap();

        let root_entries = list_dir(&home, None).unwrap();
        let by_name = |n: &str| root_entries.iter().find(|e| e.name == n).unwrap().clone();

        assert!(by_name("bot.json").readonly);
        assert!(by_name(".mt-mounted-skills.json").readonly);
        assert!(by_name("runs").readonly);
        assert!(!by_name("SOUL.md").readonly);
        assert!(!by_name("MEMORY.md").readonly);
        assert!(!by_name("memory").readonly);

        let bot_json = read_file(&home, "bot.json").unwrap();
        assert!(bot_json.readonly);
        assert!(bot_json.content.unwrap().contains("Alpha"));

        let run_log = read_file(&home, "runs/run-1.jsonl").unwrap();
        assert!(run_log.readonly);
        assert_eq!(run_log.content.as_deref(), Some("{\"ok\":true}\n"));

        let soul = read_file(&home, "SOUL.md").unwrap();
        assert!(!soul.readonly);
        assert_eq!(soul.content.as_deref(), Some("# Soul\n"));

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn write_and_read_file_roundtrip_creates_parents_and_supports_unicode() {
        let root = temp_dir("write-read");
        let home = seed_bot_home(&root);

        let body = "# Helper\nWrite-Output 'hello 世界 🚀'\n";
        let entry = write_file(&home, "scripts/deep/nested/helper.ps1", body).unwrap();
        assert_eq!(entry.name, "helper.ps1");
        assert_eq!(entry.rel_path, "scripts/deep/nested/helper.ps1");
        assert!(!entry.is_dir);
        assert!(!entry.is_symlink);
        assert!(!entry.readonly);
        assert_eq!(entry.size, body.len() as u64);

        let loaded = read_file(&home, "scripts/deep/nested/helper.ps1").unwrap();
        assert_eq!(loaded.rel_path, "scripts/deep/nested/helper.ps1");
        assert_eq!(loaded.content.as_deref(), Some(body));
        assert!(!loaded.binary);
        assert!(!loaded.truncated);
        assert!(!loaded.readonly);
        assert_eq!(loaded.size, body.len() as u64);

        // Overwrite atomically and confirm updated text.
        let updated = "updated content";
        let entry2 = write_file(&home, "scripts/deep/nested/helper.ps1", updated).unwrap();
        assert_eq!(entry2.size, updated.len() as u64);
        assert_eq!(
            read_file(&home, "scripts/deep/nested/helper.ps1")
                .unwrap()
                .content
                .as_deref(),
            Some(updated)
        );

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn read_file_handles_empty_and_exact_512kb_boundary() {
        let root = temp_dir("boundary-512k");
        let home = seed_bot_home(&root);

        write_file(&home, "empty.txt", "").unwrap();
        let empty = read_file(&home, "empty.txt").unwrap();
        assert_eq!(empty.content.as_deref(), Some(""));
        assert!(!empty.binary);
        assert!(!empty.truncated);
        assert_eq!(empty.size, 0);

        let exact = "a".repeat(MAX_FILE_BYTES as usize);
        write_file(&home, "exact.txt", &exact).unwrap();
        let loaded = read_file(&home, "exact.txt").unwrap();
        assert!(!loaded.truncated);
        assert!(!loaded.binary);
        assert_eq!(loaded.size, MAX_FILE_BYTES);
        assert_eq!(loaded.content.as_deref(), Some(exact.as_str()));

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn read_file_over_512kb_returns_truncated_and_none_content() {
        let root = temp_dir("over-512k");
        let home = seed_bot_home(&root);

        let oversize = vec![b'x'; (MAX_FILE_BYTES + 1) as usize];
        fs::write(home.join("huge.log"), &oversize).unwrap();

        let res = read_file(&home, "huge.log").unwrap();
        assert!(res.truncated);
        assert!(!res.binary);
        assert!(res.content.is_none());
        assert_eq!(res.size, MAX_FILE_BYTES + 1);

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn write_file_rejects_content_over_512kb() {
        let root = temp_dir("write-over-512k");
        let home = seed_bot_home(&root);

        let oversize = "a".repeat((MAX_FILE_BYTES + 1) as usize);
        let err = write_file(&home, "too-big.txt", &oversize).unwrap_err();
        assert!(err.contains("524288") || err.contains("maximum"));
        assert!(!home.join("too-big.txt").exists());

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn read_file_detects_nul_bytes_as_binary() {
        let root = temp_dir("binary-nul");
        let home = seed_bot_home(&root);

        fs::write(home.join("image.bin"), b"PNG\x00\x01\x02hello").unwrap();
        let res = read_file(&home, "image.bin").unwrap();
        assert!(res.binary);
        assert!(!res.truncated);
        assert!(res.content.is_none());
        assert_eq!(res.size, 11);

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn read_file_detects_invalid_utf8_as_binary() {
        let root = temp_dir("binary-utf8");
        let home = seed_bot_home(&root);

        fs::write(home.join("raw.dat"), [0xffu8, 0xfe, 0x80, 0x81, 0x99]).unwrap();
        let res = read_file(&home, "raw.dat").unwrap();
        assert!(res.binary);
        assert!(!res.truncated);
        assert!(res.content.is_none());
        assert_eq!(res.size, 5);

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn read_file_rejects_directory_and_missing_path() {
        let root = temp_dir("read-errors");
        let home = seed_bot_home(&root);

        assert!(read_file(&home, "memory").is_err());
        assert!(read_file(&home, "does-not-exist.md").is_err());

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn delete_entry_removes_regular_file_and_normal_subdirectory() {
        let root = temp_dir("delete-ok");
        let home = seed_bot_home(&root);

        write_file(&home, "memory/scratch.md", "temp note").unwrap();
        delete_entry(&home, "memory/scratch.md").unwrap();
        assert!(!home.join("memory").join("scratch.md").exists());

        write_file(&home, "scratch/a/b/c.txt", "nested").unwrap();
        delete_entry(&home, "scratch").unwrap();
        assert!(!home.join("scratch").exists());

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn delete_entry_never_deletes_bot_home_root() {
        let root = temp_dir("delete-root");
        let home = seed_bot_home(&root);

        for bad in ["", ".", "..", "/", "\\"] {
            assert!(
                delete_entry(&home, bad).is_err(),
                "expected delete_entry('{bad}') to fail"
            );
        }
        assert!(home.is_dir());
        assert!(home.join("SOUL.md").is_file());

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn protected_core_files_and_internal_metadata_enforcement() {
        let root = temp_dir("protected-files");
        let home = seed_bot_home(&root);
        fs::write(home.join(".mt-mounted-skills.json"), "{}").unwrap();
        fs::create_dir_all(home.join("runs")).unwrap();
        fs::write(home.join("runs").join("r1.jsonl"), "{}\n").unwrap();

        // Core profile files: editable, but CANNOT be deleted.
        write_file(&home, "SOUL.md", "# Updated Soul\n").unwrap();
        write_file(&home, "MEMORY.md", "# Updated Memory\n").unwrap();
        for core in ["SOUL.md", "soul.md", "MEMORY.md", "memory.md"] {
            assert!(
                delete_entry(&home, core).is_err(),
                "expected protected core file '{core}' delete to be rejected"
            );
        }
        assert_eq!(
            fs::read_to_string(home.join("SOUL.md")).unwrap(),
            "# Updated Soul\n"
        );

        // Internal metadata & runs: CANNOT be written or deleted.
        for ro in [
            "bot.json",
            "BOT.JSON",
            ".mt-mounted-skills.json",
            "runs/r1.jsonl",
            "runs/new.jsonl",
        ] {
            assert!(
                write_file(&home, ro, "tamper").is_err(),
                "expected write_file('{ro}') to be rejected"
            );
        }
        for ro in [
            "bot.json",
            "BOT.JSON",
            ".mt-mounted-skills.json",
            "runs",
            "runs/r1.jsonl",
        ] {
            assert!(
                delete_entry(&home, ro).is_err(),
                "expected delete_entry('{ro}') to be rejected"
            );
        }
        assert!(home.join("bot.json").is_file());
        assert!(home.join(".mt-mounted-skills.json").is_file());
        assert!(home.join("runs").join("r1.jsonl").is_file());

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn rejects_path_traversal_variants() {
        let root = temp_dir("traversal");
        let home = seed_bot_home(&root);
        fs::write(root.join("outside.txt"), "secret").unwrap();

        let bad_paths = [
            "../outside.txt",
            "..\\outside.txt",
            "memory/../../outside.txt",
            "a/b/../../../outside.txt",
            "memory/..",
            "./SOUL.md",
            "memory/./note.md",
            "memory//note.md",
            "memory\\\\note.md",
        ];

        for bad in bad_paths {
            assert!(
                list_dir(&home, Some(bad)).is_err(),
                "list_dir should reject '{bad}'"
            );
            assert!(
                read_file(&home, bad).is_err(),
                "read_file should reject '{bad}'"
            );
            assert!(
                write_file(&home, bad, "x").is_err(),
                "write_file should reject '{bad}'"
            );
            assert!(
                delete_entry(&home, bad).is_err(),
                "delete_entry should reject '{bad}'"
            );
        }
        assert_eq!(fs::read_to_string(root.join("outside.txt")).unwrap(), "secret");

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn rejects_absolute_unc_and_drive_prefixed_paths() {
        let root = temp_dir("absolute");
        let home = seed_bot_home(&root);

        let bad_paths = [
            "/etc/passwd",
            "\\Windows\\System32\\drivers\\etc\\hosts",
            "C:\\Users\\secret.txt",
            "C:/Users/secret.txt",
            "C:relative.txt",
            r"\\server\share\file.txt",
            r"\\?\C:\Windows\win.ini",
            "//server/share/file.txt",
        ];

        for bad in bad_paths {
            assert!(
                list_dir(&home, Some(bad)).is_err(),
                "list_dir should reject '{bad}'"
            );
            assert!(
                read_file(&home, bad).is_err(),
                "read_file should reject '{bad}'"
            );
            assert!(
                write_file(&home, bad, "x").is_err(),
                "write_file should reject '{bad}'"
            );
            assert!(
                delete_entry(&home, bad).is_err(),
                "delete_entry should reject '{bad}'"
            );
        }

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn rejects_windows_reserved_device_names_and_allows_safe_lookalikes() {
        let root = temp_dir("reserved-win");
        let home = seed_bot_home(&root);

        let reserved = [
            "CON",
            "con",
            "PRN",
            "AUX",
            "NUL",
            "nul.txt",
            "NUL.tar.gz",
            "NUL .txt",
            "COM1",
            "com9.log",
            "LPT1",
            "lpt9.md",
            "scripts/CON.ps1",
            "PRN/file.txt",
        ];

        for bad in reserved {
            assert!(
                write_file(&home, bad, "x").is_err(),
                "write_file should reject reserved name '{bad}'"
            );
            assert!(
                read_file(&home, bad).is_err(),
                "read_file should reject reserved name '{bad}'"
            );
            assert!(
                delete_entry(&home, bad).is_err(),
                "delete_entry should reject reserved name '{bad}'"
            );
        }

        // Safe lookalikes that are NOT DOS devices must still work.
        for ok_name in ["console.log", "null.txt", "auxiliary.md", "com10.txt"] {
            write_file(&home, ok_name, "ok").unwrap();
            assert_eq!(
                read_file(&home, ok_name).unwrap().content.as_deref(),
                Some("ok")
            );
        }

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn rejects_illegal_and_control_characters() {
        let root = temp_dir("illegal-chars");
        let home = seed_bot_home(&root);

        let bad_names = [
            "a<b.txt",
            "a>b.txt",
            "SOUL.md:hidden",
            "a\"b.txt",
            "a|b.txt",
            "a?b.txt",
            "a*b.txt",
            "nul\0byte.txt",
            "line\nbreak.txt",
            "cr\rchar.txt",
            "tab\tchar.txt",
            "ctrl\x1f.txt",
        ];

        for bad in bad_names {
            assert!(
                write_file(&home, bad, "x").is_err(),
                "write_file should reject illegal name '{bad:?}'"
            );
            assert!(
                read_file(&home, bad).is_err(),
                "read_file should reject illegal name '{bad:?}'"
            );
        }

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn rejects_trailing_dots_and_spaces_in_any_segment() {
        let root = temp_dir("trailing-dot-space");
        let home = seed_bot_home(&root);

        let bad_names = [
            "SOUL.md.",
            "SOUL.md ",
            "bot.json.",
            "bot.json ",
            "memory./note.md",
            "memory /note.md",
            "scripts/foo...",
            "scripts/bar   ",
        ];

        for bad in bad_names {
            assert!(
                write_file(&home, bad, "x").is_err(),
                "write_file should reject trailing dot/space '{bad}'"
            );
            assert!(
                read_file(&home, bad).is_err(),
                "read_file should reject trailing dot/space '{bad}'"
            );
            assert!(
                delete_entry(&home, bad).is_err(),
                "delete_entry should reject trailing dot/space '{bad}'"
            );
        }

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn strips_windows_extended_prefix_and_enforces_strict_boundary() {
        assert_eq!(
            strip_windows_extended_prefix_str(r"\\?\C:\Users\Alice\bots\alpha"),
            r"C:\Users\Alice\bots\alpha"
        );
        assert_eq!(
            strip_windows_extended_prefix_str(r"\\?\UNC\fileserver\share\bots"),
            r"\\fileserver\share\bots"
        );
        assert_eq!(
            strip_windows_extended_prefix_str("/tmp/bots/alpha"),
            "/tmp/bots/alpha"
        );

        let home = Path::new(r"\\?\C:\Users\Alice\bots\alpha");
        let inside = Path::new(r"C:\Users\Alice\bots\alpha\memory\note.md");
        let sibling_evil = Path::new(r"\\?\C:\Users\Alice\bots\alpha-evil\note.md");
        let parent_evil = Path::new(r"C:\Users\Alice\bots\other\note.md");

        assert!(is_within_canonical_home(home, home));
        assert!(is_within_canonical_home(home, inside));
        assert!(!is_within_canonical_home(home, sibling_evil));
        assert!(!is_within_canonical_home(home, parent_evil));
    }

    #[test]
    fn rejects_junction_or_symlink_escape_across_list_read_write_delete() {
        let root = temp_dir("link-escape");
        let home = seed_bot_home(&root);
        let outside = root.join("outside-secret");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "top secret").unwrap();

        let link = home.join("escape");
        create_dir_link(&outside, &link);

        // Listing root shows the link entry annotated as symlink + readonly without traversing.
        let entries = list_dir(&home, None).unwrap();
        let escape_entry = entries.iter().find(|e| e.name == "escape").unwrap();
        assert!(escape_entry.is_symlink);
        assert!(escape_entry.readonly);

        // Traversing into or operating through the junction/symlink MUST fail on all ops.
        assert!(list_dir(&home, Some("escape")).is_err());
        assert!(read_file(&home, "escape/secret.txt").is_err());
        assert!(write_file(&home, "escape/pwned.txt", "hijack").is_err());
        assert!(write_file(&home, "escape/sub/pwned.txt", "hijack").is_err());
        assert!(delete_entry(&home, "escape/secret.txt").is_err());
        assert!(delete_entry(&home, "escape").is_err());

        // External target directory remains 100% untouched.
        assert_eq!(
            fs::read_to_string(outside.join("secret.txt")).unwrap(),
            "top secret"
        );
        assert!(!outside.join("pwned.txt").exists());
        assert!(!outside.join("sub").exists());

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn delete_entry_refuses_directory_containing_nested_junction_or_symlink() {
        let root = temp_dir("delete-nested-link");
        let home = seed_bot_home(&root);
        let outside = root.join("outside-precious");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "do not touch").unwrap();

        let container = home.join("container");
        fs::create_dir_all(&container).unwrap();
        fs::write(container.join("normal.txt"), "normal").unwrap();
        create_dir_link(&outside, &container.join("nested-link"));

        // Pre-flight check must reject BEFORE removing even normal sibling files.
        assert!(delete_entry(&home, "container").is_err());
        assert!(container.join("normal.txt").is_file());
        assert_eq!(
            fs::read_to_string(outside.join("keep.txt")).unwrap(),
            "do not touch"
        );

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn mounted_skills_junction_is_listed_readonly_and_cannot_be_traversed_or_mutated() {
        let root = temp_dir("mounted-skills");
        let home = seed_bot_home(&root);
        let repo = root.join("linked-repo");
        let skill_dir = repo.join(".agents").join("skills").join("code-review");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "# Precious Repo Skill\n").unwrap();

        let projects = vec![BotLinkedProject {
            project_id: "proj_1".into(),
            name: "Linked Repo".into(),
            path: repo.to_string_lossy().into_owned(),
        }];
        let report = sync_bot_skills(&home, &projects).unwrap();
        assert_eq!(report.added, 1);

        // `.agents/skills` can be listed read-only, showing the mounted skill as symlink + readonly.
        let mounted_entries = list_dir(&home, Some(".agents/skills")).unwrap();
        assert_eq!(mounted_entries.len(), 1);
        assert_eq!(mounted_entries[0].name, "code-review");
        assert_eq!(mounted_entries[0].rel_path, ".agents/skills/code-review");
        assert!(mounted_entries[0].is_symlink);
        assert!(mounted_entries[0].readonly);

        // Cannot recurse, read, write, or delete into `.agents/skills` or `.claude/skills`.
        assert!(list_dir(&home, Some(".agents/skills/code-review")).is_err());
        assert!(read_file(&home, ".agents/skills/code-review/SKILL.md").is_err());
        assert!(write_file(&home, ".agents/skills/code-review/SKILL.md", "hijack").is_err());
        assert!(write_file(&home, ".claude/skills/code-review/SKILL.md", "hijack").is_err());
        assert!(delete_entry(&home, ".agents/skills/code-review").is_err());
        assert!(delete_entry(&home, ".agents/skills").is_err());
        assert!(delete_entry(&home, ".agents").is_err());
        assert!(delete_entry(&home, ".claude").is_err());

        // Linked repository skill file is completely untouched.
        assert_eq!(
            fs::read_to_string(skill_dir.join("SKILL.md")).unwrap(),
            "# Precious Repo Skill\n"
        );

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn write_file_cannot_overwrite_existing_directory_or_readonly_file() {
        let root = temp_dir("write-guards");
        let home = seed_bot_home(&root);

        assert!(write_file(&home, "memory", "nope").is_err());

        let ro_file = home.join("locked.txt");
        fs::write(&ro_file, "immutable").unwrap();
        let mut perms = fs::metadata(&ro_file).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro_file, perms).unwrap();

        assert!(write_file(&home, "locked.txt", "overwrite").is_err());
        assert!(delete_entry(&home, "locked.txt").is_err());

        let loaded = read_file(&home, "locked.txt").unwrap();
        assert!(loaded.readonly);
        assert_eq!(loaded.content.as_deref(), Some("immutable"));

        // Clear readonly bit before temp cleanup.
        let mut cleanup_perms = fs::metadata(&ro_file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        cleanup_perms.set_readonly(false);
        let _ = fs::set_permissions(&ro_file, cleanup_perms);
        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn serde_serializes_entries_and_content_in_camel_case() {
        let entry = BotHomeEntry {
            name: "note.md".into(),
            rel_path: "memory/note.md".into(),
            is_dir: false,
            size: 42,
            modified_at: 1_700_000_000_000,
            is_symlink: false,
            readonly: false,
        };
        let entry_val = serde_json::to_value(&entry).unwrap();
        assert_eq!(entry_val["name"], "note.md");
        assert_eq!(entry_val["relPath"], "memory/note.md");
        assert_eq!(entry_val["isDir"], false);
        assert_eq!(entry_val["size"], 42);
        assert_eq!(entry_val["modifiedAt"], 1_700_000_000_000u64);
        assert_eq!(entry_val["isSymlink"], false);
        assert_eq!(entry_val["readonly"], false);

        let content = BotHomeFileContent {
            rel_path: "SOUL.md".into(),
            content: Some("# Soul".into()),
            binary: false,
            size: 6,
            truncated: false,
            readonly: false,
        };
        let content_val = serde_json::to_value(&content).unwrap();
        assert_eq!(content_val["relPath"], "SOUL.md");
        assert_eq!(content_val["content"], "# Soul");
        assert_eq!(content_val["binary"], false);
        assert_eq!(content_val["size"], 6);
        assert_eq!(content_val["truncated"], false);
        assert_eq!(content_val["readonly"], false);
    }
}
