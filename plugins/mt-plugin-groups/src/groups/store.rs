use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use mt_host::fs_atomic::atomic_write;
use mt_host::json_store::{append_jsonl, JsonStore, LockedStore};
use mt_host::log::log;

use super::paths::{
    artifact_modified_ms, ensure_path_inside_groups_root, is_reparse_point_or_symlink_meta,
    symlink_meta_or_not_found, validate_artifact_rel_path, validate_group_id,
    verify_canonical_artifact_inside, visit_artifact_tree, walk_artifact_dirs,
};
use super::types::{
    BotGroupArtifactContent, BotGroupArtifactEntry, BotGroupMessage, BotGroupMessagesPage,
    BotGroupsFile, GroupError,
};
use super::{
    ARTIFACTS_DIR_NAME, DEFAULT_GROUP_MESSAGE_PAGE_SIZE, GROUPS_DIR_NAME, GROUPS_INDEX_FILE,
    GROUP_MD_FILE, MAX_GROUP_ARTIFACT_FILE_BYTES, MAX_GROUP_ARTIFACT_LIST_ENTRIES,
    MESSAGES_FILE_NAME,
};

#[derive(Debug, Clone)]
pub struct BotGroupStore {
    bots_dir: PathBuf,
    index: JsonStore<BotGroupsFile>,
}

impl BotGroupStore {
    pub fn new(data_dir: &Path) -> Self {
        let bots_dir = data_dir.join("bots");
        let index = JsonStore::new(bots_dir.join(GROUPS_INDEX_FILE), "groups");
        Self { bots_dir, index }
    }

    pub fn bots_dir(&self) -> &Path {
        &self.bots_dir
    }

    pub fn groups_index_path(&self) -> PathBuf {
        self.index.path().to_path_buf()
    }

    pub fn groups_root_dir(&self) -> PathBuf {
        self.bots_dir.join(GROUPS_DIR_NAME)
    }

    pub fn group_dir(&self, group_id: &str) -> Result<PathBuf, GroupError> {
        validate_group_id(group_id)?;
        Ok(self.groups_root_dir().join(group_id))
    }

    #[cfg(test)]
    pub fn group_artifacts_dir(&self, group_id: &str) -> Result<PathBuf, GroupError> {
        Ok(self.group_dir(group_id)?.join(ARTIFACTS_DIR_NAME))
    }

    pub(super) fn open_locked(&self) -> LockedStore<BotGroupsFile> {
        LockedStore::from_store(self.index.clone(), self.index.load())
    }

    pub fn load_groups(&self) -> BotGroupsFile {
        self.index.load()
    }

    pub fn save_groups(&self, file: &BotGroupsFile) -> Result<(), GroupError> {
        self.index.save(file).map_err(GroupError::Io)
    }

    pub fn ensure_group_dir(
        &self,
        group_id: &str,
        group_name: &str,
        initial_group_md: Option<&str>,
    ) -> Result<PathBuf, GroupError> {
        let dir = self.group_dir(group_id)?;
        fs::create_dir_all(dir.join(ARTIFACTS_DIR_NAME))
            .map_err(|e| GroupError::Io(format!("failed to create group directory '{}': {e}", dir.display())))?;
        let md_path = dir.join(GROUP_MD_FILE);
        if !md_path.exists() {
            let content = initial_group_md
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "# {group_name}\n\n\
                         Shared workspace instructions and context for this MultiTerminals Bot Group.\n"
                    )
                });
            atomic_write(&md_path, content.as_bytes()).map_err(GroupError::Io)?;
        }
        Ok(dir)
    }

    fn validated_group_dir(&self, group_id: &str, create_artifacts_dir: bool) -> Result<PathBuf, GroupError> {
        let dir = self.group_dir(group_id)?;
        let validated = ensure_path_inside_groups_root(&self.groups_root_dir(), &dir)?;
        if create_artifacts_dir {
            fs::create_dir_all(dir.join(ARTIFACTS_DIR_NAME))
                .map_err(|e| GroupError::Io(format!("failed to create group directory '{}': {e}", dir.display())))?;
            return ensure_path_inside_groups_root(&self.groups_root_dir(), &dir);
        }
        Ok(validated)
    }

    pub fn read_group_md(&self, group_id: &str) -> Result<String, GroupError> {
        let path = self.validated_group_dir(group_id, false)?.join(GROUP_MD_FILE);
        let Some(meta) = check_group_md_meta(&path, "read")? else {
            return Ok(String::new());
        };
        if meta.len() > MAX_GROUP_ARTIFACT_FILE_BYTES {
            return Err(GroupError::InvalidInput(format!(
                "'{GROUP_MD_FILE}' exceeds maximum allowed size of {MAX_GROUP_ARTIFACT_FILE_BYTES} bytes"
            )));
        }
        fs::read_to_string(&path)
            .map_err(|e| GroupError::Io(format!("failed to read '{}': {e}", path.display())))
    }

    pub fn write_group_md(&self, group_id: &str, content: &str) -> Result<(), GroupError> {
        if content.len() as u64 > MAX_GROUP_ARTIFACT_FILE_BYTES {
            return Err(GroupError::InvalidInput(format!(
                "'{GROUP_MD_FILE}' content exceeds maximum allowed size of {MAX_GROUP_ARTIFACT_FILE_BYTES} bytes (got {} bytes)",
                content.len()
            )));
        }
        let md_path = self.validated_group_dir(group_id, true)?.join(GROUP_MD_FILE);
        let _ = check_group_md_meta(&md_path, "write through")?;
        atomic_write(&md_path, content.as_bytes()).map_err(GroupError::Io)
    }

    fn validated_artifacts_root(&self, group_id: &str, create_if_missing: bool) -> Result<Option<PathBuf>, GroupError> {
        let dir = self.group_dir(group_id)?;
        let validated = ensure_path_inside_groups_root(&self.groups_root_dir(), &dir)?;
        let canon_group = if validated.exists() {
            validated
        } else if create_if_missing {
            fs::create_dir_all(&validated).map_err(|e| {
                GroupError::Io(format!("failed to create group directory '{}': {e}", validated.display()))
            })?;
            ensure_path_inside_groups_root(&self.groups_root_dir(), &dir)?
        } else {
            return Ok(None);
        };

        let artifacts_dir = canon_group.join(ARTIFACTS_DIR_NAME);
        match fs::symlink_metadata(&artifacts_dir) {
            Ok(meta) if is_reparse_point_or_symlink_meta(&meta) => {
                return Err(GroupError::PathViolation("group artifacts directory must not be a symlink or reparse point".into()));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(GroupError::PathViolation("group artifacts path exists and is not a directory".into()));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !create_if_missing => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(&artifacts_dir).map_err(|err| {
                    GroupError::Io(format!("failed to create artifacts directory '{}': {err}", artifacts_dir.display()))
                })?;
            }
            Err(e) => {
                return Err(GroupError::Io(format!("failed to stat artifacts directory '{}': {e}", artifacts_dir.display())));
            }
        }
        verify_canonical_artifact_inside(&canon_group, &artifacts_dir, ARTIFACTS_DIR_NAME).map(Some)
    }

    fn resolve_artifact_target(
        &self,
        group_id: &str,
        rel_path: &str,
        create_parents: bool,
    ) -> Result<(PathBuf, PathBuf, String, String), GroupError> {
        let segments = validate_artifact_rel_path(rel_path, false)?;
        let rel_norm = segments.join("/");
        let canon_root = self.validated_artifacts_root(group_id, create_parents)?.ok_or_else(|| {
            if create_parents {
                GroupError::Io("failed to initialize artifacts directory".into())
            } else {
                GroupError::NotFound(format!("artifact not found: '{rel_norm}'"))
            }
        })?;
        let parent_dir = walk_artifact_dirs(&canon_root, &segments[..segments.len() - 1], create_parents)?;
        let file_name = segments[segments.len() - 1].clone();
        Ok((canon_root, parent_dir.join(&file_name), rel_norm, file_name))
    }

    pub fn list_artifacts(&self, group_id: &str, rel_dir: Option<&str>) -> Result<Vec<BotGroupArtifactEntry>, GroupError> {
        let segments = validate_artifact_rel_path(rel_dir.unwrap_or(""), true)?;
        let Some(canon_root) = self.validated_artifacts_root(group_id, false)? else {
            return if segments.is_empty() {
                Ok(Vec::new())
            } else {
                Err(GroupError::NotFound(format!("directory not found: '{}'", segments.join("/"))))
            };
        };
        let target_dir = walk_artifact_dirs(&canon_root, &segments, false)?;
        let rel_prefix = segments.join("/");
        let read_dir = fs::read_dir(&target_dir)
            .map_err(|e| GroupError::Io(format!("failed to list artifacts directory '{}': {e}", target_dir.display())))?;

        let mut entries = Vec::new();
        for entry_res in read_dir {
            let entry = entry_res.map_err(|e| GroupError::Io(format!("failed to read artifacts directory entry: {e}")))?;
            let Ok(meta) = fs::symlink_metadata(entry.path()) else { continue };
            let is_dir = meta.is_dir();
            if is_reparse_point_or_symlink_meta(&meta) || (!is_dir && !meta.is_file()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel_path = if rel_prefix.is_empty() { name.clone() } else { format!("{rel_prefix}/{name}") };
            entries.push(BotGroupArtifactEntry {
                name,
                rel_path,
                is_dir,
                size: if is_dir { 0 } else { meta.len() },
                modified_at: artifact_modified_ms(&meta),
            });
            if entries.len() >= MAX_GROUP_ARTIFACT_LIST_ENTRIES {
                break;
            }
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(entries)
    }

    pub fn read_artifact(&self, group_id: &str, rel_path: &str) -> Result<BotGroupArtifactContent, GroupError> {
        let (canon_root, target, rel_norm, _) = self.resolve_artifact_target(group_id, rel_path, false)?;
        let meta = symlink_meta_or_not_found(&target, &format!("artifact not found: '{rel_norm}'"), &rel_norm)?;
        reject_symlink(&meta, "read through", &rel_norm)?;
        if meta.is_dir() {
            return Err(GroupError::InvalidInput(format!("path is a directory, not a file: '{rel_norm}'")));
        }
        if !meta.is_file() {
            return Err(GroupError::InvalidInput(format!("path is not a regular file: '{rel_norm}'")));
        }
        verify_canonical_artifact_inside(&canon_root, &target, &rel_norm)?;

        let make = |content, binary, size, truncated| BotGroupArtifactContent {
            rel_path: rel_norm.clone(),
            content,
            binary,
            size,
            truncated,
        };
        let reported_size = meta.len();
        if reported_size > MAX_GROUP_ARTIFACT_FILE_BYTES {
            return Ok(make(None, false, reported_size, true));
        }
        let file = File::open(&target).map_err(|e| GroupError::Io(format!("failed to open '{rel_norm}': {e}")))?;
        let mut buf = Vec::with_capacity((reported_size as usize).min(64 * 1024));
        file.take(MAX_GROUP_ARTIFACT_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| GroupError::Io(format!("failed to read '{rel_norm}': {e}")))?;

        let actual_size = buf.len() as u64;
        if actual_size > MAX_GROUP_ARTIFACT_FILE_BYTES {
            return Ok(make(None, false, actual_size, true));
        }
        if buf.contains(&0u8) {
            return Ok(make(None, true, actual_size, false));
        }
        match String::from_utf8(buf) {
            Ok(text) => Ok(make(Some(text), false, actual_size, false)),
            Err(_) => Ok(make(None, true, actual_size, false)),
        }
    }

    pub fn write_artifact(&self, group_id: &str, rel_path: &str, content: &str) -> Result<BotGroupArtifactEntry, GroupError> {
        let content_len = content.len() as u64;
        if content_len > MAX_GROUP_ARTIFACT_FILE_BYTES {
            return Err(GroupError::InvalidInput(format!(
                "artifact content exceeds maximum allowed size of {MAX_GROUP_ARTIFACT_FILE_BYTES} bytes (got {content_len} bytes)"
            )));
        }
        let (canon_root, target, rel_norm, file_name) = self.resolve_artifact_target(group_id, rel_path, true)?;
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                reject_symlink(&meta, "write through", &rel_norm)?;
                if meta.is_dir() {
                    return Err(GroupError::InvalidInput(format!("cannot overwrite directory with file: '{rel_norm}'")));
                }
                reject_readonly(&meta, "overwrite", &rel_norm)?;
                verify_canonical_artifact_inside(&canon_root, &target, &rel_norm)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(GroupError::Io(format!("failed to stat '{rel_norm}': {e}"))),
        }
        atomic_write(&target, content.as_bytes()).map_err(GroupError::Io)?;
        let meta = fs::symlink_metadata(&target)
            .map_err(|e| GroupError::Io(format!("failed to stat written artifact '{rel_norm}': {e}")))?;
        Ok(BotGroupArtifactEntry {
            name: file_name,
            rel_path: rel_norm,
            is_dir: false,
            size: meta.len(),
            modified_at: artifact_modified_ms(&meta),
        })
    }

    pub fn delete_artifact(&self, group_id: &str, rel_path: &str) -> Result<(), GroupError> {
        let (canon_root, target, rel_norm, _) = self.resolve_artifact_target(group_id, rel_path, false)?;
        let meta = symlink_meta_or_not_found(&target, &format!("artifact not found: '{rel_norm}'"), &rel_norm)?;
        reject_symlink(&meta, "delete", &rel_norm)?;
        if verify_canonical_artifact_inside(&canon_root, &target, &rel_norm)? == canon_root {
            return Err(GroupError::PathViolation("refusing to delete artifacts root directory".into()));
        }
        if meta.is_dir() {
            visit_artifact_tree(&canon_root, &target, 0, false)?;
            visit_artifact_tree(&canon_root, &target, 0, true)?;
        } else {
            reject_readonly(&meta, "delete", &rel_norm)?;
            fs::remove_file(&target).map_err(|e| GroupError::Io(format!("failed to delete '{rel_norm}': {e}")))?;
        }
        Ok(())
    }

    pub fn remove_group_dir_safe(&self, group_home: &Path) -> Result<(), GroupError> {
        let validated = ensure_path_inside_groups_root(&self.groups_root_dir(), group_home)?;
        if !validated.exists() {
            return Ok(());
        }
        fs::remove_dir_all(&validated)
            .map_err(|e| GroupError::Io(format!("failed to remove group directory '{}': {e}", validated.display())))
    }

    pub fn append_message(&self, group_home: &Path, message: &BotGroupMessage) -> Result<(), GroupError> {
        let _ = ensure_path_inside_groups_root(&self.groups_root_dir(), group_home)?;
        append_group_message_to(group_home, message)
    }

    pub fn read_messages_page(
        &self,
        group_id: &str,
        before_sequence: Option<u64>,
        limit: Option<usize>,
    ) -> Result<BotGroupMessagesPage, GroupError> {
        read_group_messages_page_from(&self.group_dir(group_id)?, before_sequence, limit)
    }
}

fn reject_symlink(meta: &fs::Metadata, action: &str, label: &str) -> Result<(), GroupError> {
    if is_reparse_point_or_symlink_meta(meta) {
        return Err(GroupError::PathViolation(format!("refusing to {action} symlink or junction: '{label}'")));
    }
    Ok(())
}

fn reject_readonly(meta: &fs::Metadata, action: &str, label: &str) -> Result<(), GroupError> {
    if meta.permissions().readonly() {
        return Err(GroupError::Io(format!("refusing to {action} read-only artifact: '{label}'")));
    }
    Ok(())
}

fn check_group_md_meta(path: &Path, verb: &str) -> Result<Option<fs::Metadata>, GroupError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_reparse_point_or_symlink_meta(&meta) => {
            Err(GroupError::PathViolation(format!("refusing to {verb} symlinked '{GROUP_MD_FILE}'")))
        }
        Ok(meta) if meta.is_dir() => Err(GroupError::PathViolation(format!("'{GROUP_MD_FILE}' is a directory, not a file"))),
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(GroupError::Io(format!("failed to stat '{}': {e}", path.display()))),
    }
}

pub fn append_group_message_to(group_home: &Path, message: &BotGroupMessage) -> Result<(), GroupError> {
    append_jsonl(&group_home.join(MESSAGES_FILE_NAME), message).map_err(GroupError::Io)
}

pub fn read_all_group_messages_from(group_home: &Path) -> Result<(Vec<BotGroupMessage>, usize), GroupError> {
    let path = group_home.join(MESSAGES_FILE_NAME);
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(e) => return Err(GroupError::Io(format!("failed to open '{}': {e}", path.display()))),
    };
    let mut reader = BufReader::new(file);
    let (mut raw, mut messages, mut skipped_corrupt) = (Vec::new(), Vec::new(), 0usize);
    loop {
        raw.clear();
        let n = reader
            .read_until(b'\n', &mut raw)
            .map_err(|e| GroupError::Io(format!("failed to read '{}': {e}", path.display())))?;
        if n == 0 {
            break;
        }
        while matches!(raw.last(), Some(b'\n' | b'\r')) {
            raw.pop();
        }
        if raw.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        let Ok(s) = std::str::from_utf8(&raw) else {
            skipped_corrupt += 1;
            log("groups", &format!("skipped invalid UTF-8 line in '{}'", path.display()), None);
            continue;
        };
        match serde_json::from_str::<BotGroupMessage>(s.strip_prefix('\u{feff}').unwrap_or(s)) {
            Ok(msg) => messages.push(msg),
            Err(err) => {
                skipped_corrupt += 1;
                log("groups", &format!("skipped corrupt JSON line in '{}'", path.display()), Some(&err.to_string()));
            }
        }
    }
    Ok((messages, skipped_corrupt))
}

pub fn read_group_messages_page_from(
    group_home: &Path,
    before_sequence: Option<u64>,
    limit: Option<usize>,
) -> Result<BotGroupMessagesPage, GroupError> {
    let page_size = limit.filter(|&n| n > 0).unwrap_or(DEFAULT_GROUP_MESSAGE_PAGE_SIZE);
    let (all, skipped_corrupt_lines) = read_all_group_messages_from(group_home)?;
    let total = all.len();
    let mut filtered: Vec<BotGroupMessage> = all
        .into_iter()
        .filter(|m| before_sequence.is_none_or(|before| m.sequence < before))
        .collect();
    filtered.reverse();
    let has_more = filtered.len() > page_size;
    filtered.truncate(page_size);
    let next_before_sequence = has_more.then(|| filtered.last().map(|m| m.sequence)).flatten();
    Ok(BotGroupMessagesPage {
        messages: filtered,
        total,
        has_more,
        next_before_sequence,
        skipped_corrupt_lines,
    })
}
