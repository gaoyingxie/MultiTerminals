//! Real filesystem mounting of linked-project skills into a Bot's home directory.
//!
//! Uses NTFS Directory Junctions on Windows, symlinks on Unix, with bounded Copy-Sync fallback.
//! Never traverses through junctions/symlinks when unmounting or deleting directories.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use mt_host::json_store::JsonStore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::skills_manage::read_skill_frontmatter_name;
use super::store::{file_mtime_ms, is_reserved_windows_name, slugify_folder};
use super::types::BotLinkedProject;

pub const MOUNTED_SKILLS_MANIFEST_FILE: &str = ".mt-mounted-skills.json";
pub const MOUNTED_SKILLS_MANIFEST_VERSION: u32 = 1;
pub const PROJECT_SKILL_ROOTS: &[(&str, &str)] = &[(".agents", "skills"), (".claude", "skills"), (".pi", "skills")];

const PRIMARY_MOUNT_ROOT: (&str, &str) = (".agents", "skills");
const MIRROR_MOUNT_ROOTS: &[(&str, &str)] = &[(".claude", "skills")];
const MAX_SKILLS_PER_PROJECT: usize = 64;
pub(crate) const COPY_MAX_FILES: usize = 50;
const COPY_MAX_FILE_BYTES: u64 = 256 * 1024;
const COPY_MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024;
pub(crate) const COPY_MAX_DEPTH: usize = 8;
pub(crate) const COPY_SKIP_DIRS: &[&str] = &[".git", "node_modules", "target"];

fn default_manifest_version() -> u32 { MOUNTED_SKILLS_MANIFEST_VERSION }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillMountMode { Junction, Symlink, Copy }

impl SkillMountMode {
    pub fn as_str(self) -> &'static str {
        match self { Self::Junction => "junction", Self::Symlink => "symlink", Self::Copy => "copy" }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountPreference { Auto, ForceCopy }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MountedSkillEntry {
    pub mount_name: String,
    pub skill_name: String,
    pub mode: SkillMountMode,
    pub source_path: String,
    pub target_path: String,
    #[serde(default)]
    pub mirror_paths: Vec<String>,
    pub content_digest: String,
    pub source_mtime_ms: u64,
    pub project_id: String,
    #[serde(default)]
    pub project_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    pub synced_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MountedSkillsManifest {
    #[serde(default = "default_manifest_version")]
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<MountedSkillEntry>,
}

impl Default for MountedSkillsManifest {
    fn default() -> Self { Self { version: MOUNTED_SKILLS_MANIFEST_VERSION, entries: Vec::new() } }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillSyncReport {
    pub mounted: Vec<MountedSkillEntry>,
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct CandidateSkill {
    source_kind: &'static str,
    skill_key: String,
    folder_name: String,
    skill_name: String,
    source_dir: PathBuf,
    project_id: String,
    project_name: String,
}

#[derive(Debug, Clone)]
struct PlannedMount {
    mount_name: String,
    candidate: CandidateSkill,
    target_path: PathBuf,
    mirror_paths: Vec<PathBuf>,
}

pub fn manifest_path(bot_home: &Path) -> PathBuf { bot_home.join(MOUNTED_SKILLS_MANIFEST_FILE) }

fn manifest_store(bot_home: &Path) -> JsonStore<MountedSkillsManifest> {
    JsonStore::new(manifest_path(bot_home), "bots")
}

pub fn read_mounted_skills(bot_home: &Path) -> Vec<MountedSkillEntry> {
    manifest_store(bot_home).load_strict().ok().flatten().unwrap_or_default().entries
}

pub(crate) fn normalize_skill_key(key: &str) -> String { key.trim().to_ascii_lowercase() }

pub(crate) fn normalize_disabled_skills(keys: &[String]) -> Vec<String> {
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for k in keys {
        let norm = normalize_skill_key(k);
        if !norm.is_empty() && seen.insert(norm.clone()) { out.push(norm); }
    }
    out
}

pub(crate) fn bot_skill_key(slug: &str) -> String { format!("bot:{}", slug.trim().to_ascii_lowercase()) }

pub(crate) fn project_slug_for_project(project: &BotLinkedProject) -> String {
    let raw = if !project.name.trim().is_empty() { project.name.as_str() } else { project.project_id.as_str() };
    slugify_folder(raw)
}

pub(crate) fn project_skill_key(project: &BotLinkedProject, folder_name: &str) -> String {
    format!("project:{}:{}", project_slug_for_project(project), folder_name.trim().to_ascii_lowercase())
}

pub(crate) fn is_valid_skill_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    !bytes.is_empty() && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
        && !is_reserved_windows_name(slug)
}

pub(crate) fn validate_skill_slug(slug: &str) -> Result<String, String> {
    if slug.is_empty() { return Err("skill slug cannot be empty".into()); }
    if slug.contains('/') || slug.contains('\\') || slug.contains("..") {
        return Err(format!("invalid skill slug '{slug}': path separators are not allowed"));
    }
    if !is_valid_skill_slug(slug) {
        return Err(format!("invalid skill slug '{slug}': must match ^[a-z0-9][a-z0-9-_]{{0,63}}$ and not be a reserved Windows name"));
    }
    Ok(slug.to_string())
}

/// Shared sorted skill-subdirectory listing used by both `skills_mount` and `skills_manage`.
pub(crate) fn read_sorted_skill_subdirs(
    root: &Path,
    reject_links: bool,
    require_valid_slug: bool,
) -> Vec<(String, PathBuf)> {
    if !root.is_dir() || (reject_links && is_reparse_point_or_symlink(root)) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(root) else { return Vec::new() };
    let mut subdirs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if !path.is_dir() || (reject_links && is_reparse_point_or_symlink(&path)) { return None; }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.is_empty() || name.starts_with('.') { return None; }
            if require_valid_slug && !is_valid_skill_slug(&name) { return None; }
            Some((name, path))
        })
        .collect();
    subdirs.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()).then_with(|| a.0.cmp(&b.0)));
    subdirs
}

/// Shared bounded non-following recursive file walker used for fingerprinting and skill file listing.
pub(crate) fn walk_skill_files_bounded(
    root: &Path,
    limit: usize,
    mut on_file: impl FnMut(String, PathBuf, &fs::Metadata),
) {
    fn rec(root: &Path, rel: &Path, depth: usize, limit: usize, count: &mut usize, on_file: &mut impl FnMut(String, PathBuf, &fs::Metadata)) {
        if depth > COPY_MAX_DEPTH || *count >= limit { return; }
        let dir = if rel.as_os_str().is_empty() { root.to_path_buf() } else { root.join(rel) };
        let Ok(entries) = fs::read_dir(&dir) else { return };
        let mut items: Vec<(String, PathBuf)> = entries.flatten()
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect();
        items.sort_by_key(|a| a.0.to_ascii_lowercase());
        for (name, path) in items {
            if *count >= limit { break; }
            if COPY_SKIP_DIRS.iter().any(|skip| skip.eq_ignore_ascii_case(&name)) { continue; }
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if is_reparse_point_or_symlink_meta(&meta) { continue; }
            let child_rel = if rel.as_os_str().is_empty() { PathBuf::from(&name) } else { rel.join(&name) };
            if meta.is_dir() {
                rec(root, &child_rel, depth + 1, limit, count, on_file);
            } else if meta.is_file() {
                *count += 1;
                on_file(child_rel.to_string_lossy().replace('\\', "/"), path, &meta);
            }
        }
    }
    let mut count = 0usize;
    rec(root, Path::new(""), 0, limit, &mut count, &mut on_file);
}

#[allow(dead_code)]
pub fn sync_bot_skills(bot_home: &Path, projects: &[BotLinkedProject]) -> Result<SkillSyncReport, String> {
    sync_bot_skills_with_disabled(bot_home, projects, &[])
}

pub fn sync_bot_skills_with_disabled(
    bot_home: &Path,
    projects: &[BotLinkedProject],
    disabled_skills: &[String],
) -> Result<SkillSyncReport, String> {
    sync_bot_skills_with_options(bot_home, projects, disabled_skills, MountPreference::Auto)
}

#[allow(dead_code)]
pub fn sync_bot_skills_with_preference(
    bot_home: &Path,
    projects: &[BotLinkedProject],
    preference: MountPreference,
) -> Result<SkillSyncReport, String> {
    sync_bot_skills_with_options(bot_home, projects, &[], preference)
}

fn sync_bot_skills_with_options(
    bot_home: &Path,
    projects: &[BotLinkedProject],
    disabled_skills: &[String],
    preference: MountPreference,
) -> Result<SkillSyncReport, String> {
    if !bot_home.is_dir() {
        return Err(format!("bot home directory does not exist: {}", bot_home.display()));
    }
    let old_entries = read_mounted_skills(bot_home);
    let old_by_lower: HashMap<String, MountedSkillEntry> =
        old_entries.iter().map(|e| (e.mount_name.to_ascii_lowercase(), e.clone())).collect();
    let disabled_set: HashSet<String> = normalize_disabled_skills(disabled_skills).into_iter().collect();

    let mut report = SkillSyncReport::default();
    let (all_bot, all_bot_slugs_lower) = discover_bot_owned_skills(bot_home);
    let bot_candidates: Vec<_> = all_bot.into_iter().filter(|c| !disabled_set.contains(&c.skill_key)).collect();
    let project_candidates: Vec<_> = discover_project_skills(bot_home, projects, &mut report.warnings)
        .into_iter().filter(|c| !disabled_set.contains(&c.skill_key)).collect();

    let mut used_lower = collect_unmanaged_mount_names(bot_home, &old_by_lower);
    let mut planned = plan_mounts(bot_home, bot_candidates, &mut used_lower);
    used_lower.extend(all_bot_slugs_lower);
    planned.extend(plan_mounts(bot_home, project_candidates, &mut used_lower));
    planned.retain(|p| !disabled_set.contains(&p.mount_name.to_ascii_lowercase()));

    let planned_keys: HashSet<String> = planned.iter().map(|p| p.mount_name.to_ascii_lowercase()).collect();
    for old in &old_entries {
        if !planned_keys.contains(&old.mount_name.to_ascii_lowercase()) {
            match unmount_single_entry(bot_home, old) {
                Ok(true) => report.removed += 1,
                Ok(false) => {}
                Err(err) => report.warnings.push(format!("failed to unmount stale skill '{}': {err}", old.mount_name)),
            }
        }
    }

    let now = super::now_ms();
    let mut next_entries = Vec::with_capacity(planned.len());
    for plan in planned {
        let key = plan.mount_name.to_ascii_lowercase();
        let old_entry = old_by_lower.get(&key);
        let (digest, mtime_ms) = compute_skill_fingerprint(&plan.candidate.source_dir);
        if let Some(prev) = old_entry {
            if can_reuse_mount(prev, &plan, &digest, mtime_ms, preference) {
                let mut reused = prev.clone();
                reused.skill_name = plan.candidate.skill_name.clone();
                reused.project_id = plan.candidate.project_id.clone();
                reused.project_name = plan.candidate.project_name.clone();
                reused.content_digest = digest;
                reused.source_mtime_ms = mtime_ms;
                next_entries.push(reused);
                report.unchanged += 1;
                continue;
            }
            if let Err(err) = unmount_single_entry(bot_home, prev) {
                report.warnings.push(format!("failed to clear previous mount for '{}': {err}", plan.mount_name));
                continue;
            }
        }
        match materialize_planned_mount(&plan, preference, &mut report.warnings) {
            Ok((mode, mirror_paths)) => {
                next_entries.push(MountedSkillEntry {
                    mount_name: plan.mount_name.clone(),
                    skill_name: plan.candidate.skill_name.clone(),
                    mode,
                    source_path: display_clean_path(&plan.candidate.source_dir),
                    target_path: display_clean_path(&plan.target_path),
                    mirror_paths: mirror_paths.iter().map(|p| display_clean_path(p)).collect(),
                    content_digest: digest,
                    source_mtime_ms: mtime_ms,
                    project_id: plan.candidate.project_id.clone(),
                    project_name: plan.candidate.project_name.clone(),
                    source_kind: Some(plan.candidate.source_kind.to_string()),
                    synced_at: now,
                });
                if old_entry.is_some() { report.updated += 1; } else { report.added += 1; }
            }
            Err(err) => report.warnings.push(format!(
                "failed to mount skill '{}' from {}: {err}", plan.mount_name, plan.candidate.source_dir.display()
            )),
        }
    }

    let store = manifest_store(bot_home);
    if next_entries.is_empty() {
        let _ = store.remove();
        cleanup_empty_mount_roots(bot_home);
    } else {
        store.save(&MountedSkillsManifest { version: MOUNTED_SKILLS_MANIFEST_VERSION, entries: next_entries.clone() })?;
    }
    report.mounted = next_entries;
    Ok(report)
}

pub fn unmount_bot_skills(bot_home: &Path) -> Result<usize, String> {
    if !bot_home.exists() { return Ok(0); }
    let (mut removed_count, mut errors) = (0usize, Vec::new());
    for entry in &read_mounted_skills(bot_home) {
        match unmount_single_entry(bot_home, entry) {
            Ok(true) => removed_count += 1,
            Ok(false) => {}
            Err(err) => errors.push(format!("{}: {err}", entry.mount_name)),
        }
    }
    for root in all_mount_roots(bot_home) {
        if let Ok(entries) = fs::read_dir(&root) {
            for item in entries.flatten() {
                let path = item.path();
                if let Ok(meta) = fs::symlink_metadata(&path) {
                    if is_reparse_point_or_symlink_meta(&meta) {
                        match remove_link_only(&path, &meta) {
                            Ok(()) => removed_count += 1,
                            Err(err) => errors.push(format!("{}: {err}", path.display())),
                        }
                    }
                }
            }
        }
    }
    let _ = manifest_store(bot_home).remove();
    cleanup_empty_mount_roots(bot_home);
    if !errors.is_empty() {
        return Err(format!("unmount_bot_skills encountered errors: {}", errors.join("; ")));
    }
    Ok(removed_count)
}

pub fn is_reparse_point_or_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).map(|meta| is_reparse_point_or_symlink_meta(&meta)).unwrap_or(false)
}

pub(crate) fn safe_remove_dir_all_no_follow(dir: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("failed to stat {} before removal: {err}", dir.display())),
    };
    if is_reparse_point_or_symlink_meta(&meta) {
        return remove_link_only(dir, &meta);
    }
    if !meta.is_dir() {
        return fs::remove_file(dir).map_err(|e| format!("failed to remove file {}: {e}", dir.display()));
    }
    for entry in fs::read_dir(dir).map_err(|e| format!("failed to read directory {}: {e}", dir.display()))? {
        let child = entry.map_err(|e| format!("failed to read entry in {}: {e}", dir.display()))?.path();
        let child_meta = match fs::symlink_metadata(&child) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("failed to stat {} before removal: {err}", child.display())),
        };
        if is_reparse_point_or_symlink_meta(&child_meta) {
            remove_link_only(&child, &child_meta)?;
        } else if child_meta.is_dir() {
            safe_remove_dir_all_no_follow(&child)?;
        } else {
            clear_readonly_if_needed(&child, &child_meta);
            fs::remove_file(&child).map_err(|e| format!("failed to remove file {}: {e}", child.display()))?;
        }
    }
    clear_readonly_if_needed(dir, &meta);
    fs::remove_dir(dir).map_err(|e| format!("failed to remove directory {}: {e}", dir.display()))
}

fn discover_bot_owned_skills(bot_home: &Path) -> (Vec<CandidateSkill>, HashSet<String>) {
    let (mut out, mut all_slugs_lower) = (Vec::new(), HashSet::new());
    for (slug, dir_path) in read_sorted_skill_subdirs(&bot_home.join("skills"), true, true) {
        let skill_md = dir_path.join("SKILL.md");
        if !skill_md.is_file() || is_reparse_point_or_symlink(&skill_md) { continue; }
        all_slugs_lower.insert(slug.to_ascii_lowercase());
        let skill_name = read_skill_frontmatter_name(&skill_md).unwrap_or_else(|| slug.clone());
        out.push(CandidateSkill {
            source_kind: "bot",
            skill_key: bot_skill_key(&slug),
            folder_name: slug,
            skill_name,
            source_dir: fs::canonicalize(&dir_path).unwrap_or(dir_path),
            project_id: String::new(),
            project_name: String::new(),
        });
    }
    (out, all_slugs_lower)
}

fn discover_project_skills(
    bot_home: &Path,
    projects: &[BotLinkedProject],
    warnings: &mut Vec<String>,
) -> Vec<CandidateSkill> {
    let canon_home = fs::canonicalize(bot_home).ok();
    let mut out = Vec::new();
    for project in projects {
        let trimmed = project.path.trim();
        let project_root = Path::new(trimmed);
        if trimmed.is_empty() || !project_root.is_dir() { continue; }
        if let (Some(ch), Ok(cp)) = (canon_home.as_ref(), fs::canonicalize(project_root)) {
            if paths_equal_normalized(ch, &cp) {
                warnings.push(format!("skipped self-referential linked project '{}' ({})", project.name, project.path));
                continue;
            }
        }
        let (mut seen, mut count) = (HashSet::new(), 0usize);
        for (top_dir, sub_dir) in PROJECT_SKILL_ROOTS {
            if count >= MAX_SKILLS_PER_PROJECT { break; }
            for (folder_name, dir_path) in read_sorted_skill_subdirs(&project_root.join(top_dir).join(sub_dir), false, false) {
                if count >= MAX_SKILLS_PER_PROJECT { break; }
                let skill_md = dir_path.join("SKILL.md");
                if !skill_md.is_file() || !seen.insert(folder_name.to_ascii_lowercase()) { continue; }
                let skill_name = read_skill_frontmatter_name(&skill_md).unwrap_or_else(|| folder_name.clone());
                out.push(CandidateSkill {
                    source_kind: "project",
                    skill_key: project_skill_key(project, &folder_name),
                    folder_name,
                    skill_name,
                    source_dir: fs::canonicalize(&dir_path).unwrap_or(dir_path),
                    project_id: project.project_id.clone(),
                    project_name: project.name.clone(),
                });
                count += 1;
            }
        }
    }
    out
}

fn collect_unmanaged_mount_names(
    bot_home: &Path,
    old_managed_lower: &HashMap<String, MountedSkillEntry>,
) -> HashSet<String> {
    let mut reserved = HashSet::new();
    for root in all_mount_roots(bot_home) {
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if !old_managed_lower.contains_key(&lower) { reserved.insert(lower); }
            }
        }
    }
    reserved
}

fn plan_mounts(
    bot_home: &Path,
    candidates: Vec<CandidateSkill>,
    used_lower: &mut HashSet<String>,
) -> Vec<PlannedMount> {
    let primary_root = bot_home.join(PRIMARY_MOUNT_ROOT.0).join(PRIMARY_MOUNT_ROOT.1);
    let mirror_roots: Vec<PathBuf> = MIRROR_MOUNT_ROOTS.iter().map(|(a, b)| bot_home.join(a).join(b)).collect();
    candidates.into_iter().map(|candidate| {
        let base = sanitize_mount_name(&candidate.folder_name);
        let mount_name = allocate_unique_mount_name(&base, &candidate.project_name, &candidate.project_id, used_lower);
        PlannedMount {
            target_path: primary_root.join(&mount_name),
            mirror_paths: mirror_roots.iter().map(|r| r.join(&mount_name)).collect(),
            mount_name,
            candidate,
        }
    }).collect()
}

fn allocate_unique_mount_name(base: &str, project_name: &str, project_id: &str, used_lower: &mut HashSet<String>) -> String {
    if used_lower.insert(base.to_ascii_lowercase()) { return base.to_string(); }
    let proj_slug = short_project_slug(project_name, project_id);
    if !proj_slug.is_empty() {
        let with_proj = format!("{base}-{proj_slug}");
        if used_lower.insert(with_proj.to_ascii_lowercase()) { return with_proj; }
        for n in 2u32.. {
            let candidate = format!("{base}-{proj_slug}-{n}");
            if used_lower.insert(candidate.to_ascii_lowercase()) { return candidate; }
        }
    }
    for n in 2u32.. {
        let candidate = format!("{base}-{n}");
        if used_lower.insert(candidate.to_ascii_lowercase()) { return candidate; }
    }
    unreachable!("u32 suffix space exhausted")
}

fn short_project_slug(project_name: &str, project_id: &str) -> String {
    let mut slug = slugify_folder(if !project_name.trim().is_empty() { project_name } else { project_id });
    if slug.len() > 16 {
        slug.truncate(16);
        slug = slug.trim_end_matches('-').to_string();
    }
    slug
}

fn sanitize_mount_name(raw: &str) -> String {
    let (mut out, mut prev_dash) = (String::new(), false);
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
            prev_dash = ch == '-';
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let mut out = out.trim_matches(['-', '.']).to_string();
    if out.len() > 64 {
        out.truncate(64);
        out = out.trim_end_matches(['-', '.']).to_string();
    }
    if out.is_empty() { out = "skill".into(); }
    if is_reserved_windows_name(&out) { out = format!("skill-{out}"); }
    out
}

fn can_reuse_mount(
    prev: &MountedSkillEntry,
    plan: &PlannedMount,
    digest: &str,
    mtime_ms: u64,
    preference: MountPreference,
) -> bool {
    if (preference == MountPreference::ForceCopy && prev.mode != SkillMountMode::Copy)
        || prev.source_kind.as_deref().unwrap_or("project") != plan.candidate.source_kind
        || !paths_equal_normalized(Path::new(&prev.source_path), &plan.candidate.source_dir)
        || !paths_equal_normalized(Path::new(&prev.target_path), &plan.target_path)
        || prev.mirror_paths.len() != plan.mirror_paths.len()
        || !prev.mirror_paths.iter().zip(&plan.mirror_paths).all(|(o, n)| paths_equal_normalized(Path::new(o), n))
    {
        return false;
    }
    let mut all_targets = std::iter::once(plan.target_path.as_path())
        .chain(plan.mirror_paths.iter().map(PathBuf::as_path));
    match prev.mode {
        SkillMountMode::Junction | SkillMountMode::Symlink => all_targets.all(|t| {
            is_reparse_point_or_symlink(t)
                && fs::canonicalize(t).ok().is_some_and(|r| paths_equal_normalized(&r, &plan.candidate.source_dir))
        }),
        SkillMountMode::Copy => prev.content_digest == digest
            && prev.source_mtime_ms == mtime_ms
            && all_targets.all(|t| !is_reparse_point_or_symlink(t) && t.join("SKILL.md").is_file()),
    }
}

fn materialize_planned_mount(
    plan: &PlannedMount,
    preference: MountPreference,
    warnings: &mut Vec<String>,
) -> Result<(SkillMountMode, Vec<PathBuf>), String> {
    let primary_mode = mount_one_target(&plan.candidate.source_dir, &plan.target_path, preference, warnings)?;
    let mirror_pref = if primary_mode == SkillMountMode::Copy { MountPreference::ForceCopy } else { preference };
    let mut created_mirrors = Vec::new();
    for mirror in &plan.mirror_paths {
        match mount_one_target(&plan.candidate.source_dir, mirror, mirror_pref, warnings) {
            Ok(_) => created_mirrors.push(mirror.clone()),
            Err(err) => warnings.push(format!("mirror mount failed for '{}' at {}: {err}", plan.mount_name, mirror.display())),
        }
    }
    Ok((primary_mode, created_mirrors))
}

fn mount_one_target(
    source_dir: &Path,
    target_dir: &Path,
    preference: MountPreference,
    warnings: &mut Vec<String>,
) -> Result<SkillMountMode, String> {
    if let Some(parent) = target_dir.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create mount root {}: {e}", parent.display()))?;
    }
    if preference == MountPreference::Auto {
        match create_platform_link(source_dir, target_dir) {
            Ok(mode) => return Ok(mode),
            Err(link_err) => warnings.push(format!(
                "link mount failed for {} -> {}, falling back to copy-sync: {link_err}",
                target_dir.display(), source_dir.display()
            )),
        }
    }
    copy_skill_dir_bounded(source_dir, target_dir)?;
    Ok(SkillMountMode::Copy)
}

#[cfg(windows)]
fn create_platform_link(source_dir: &Path, target_dir: &Path) -> Result<SkillMountMode, String> {
    create_windows_junction(source_dir, target_dir)?;
    Ok(SkillMountMode::Junction)
}

#[cfg(not(windows))]
fn create_platform_link(source_dir: &Path, target_dir: &Path) -> Result<SkillMountMode, String> {
    std::os::unix::fs::symlink(source_dir, target_dir)
        .map_err(|e| format!("failed to create symlink {} -> {}: {e}", target_dir.display(), source_dir.display()))?;
    Ok(SkillMountMode::Symlink)
}

#[cfg(windows)]
fn create_windows_junction(source_dir: &Path, mount_point: &Path) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const MAXIMUM_REPARSE_DATA_BUFFER_SIZE: usize = 16 * 1024;

    let canon_source = fs::canonicalize(source_dir)
        .map_err(|e| format!("failed to canonicalize junction target {}: {e}", source_dir.display()))?;
    let source_str = canon_source.to_string_lossy();
    if source_str.starts_with(r"\\?\UNC\") || (source_str.starts_with(r"\\") && !source_str.starts_with(r"\\?\")) {
        return Err(format!("UNC/network path is not supported for NTFS junction: {source_str}"));
    }
    let stripped = source_str.strip_prefix(r"\\?\").unwrap_or(&source_str);
    let print_name = if stripped.len() > 3 { stripped.trim_end_matches('\\') } else { stripped };
    let bytes = print_name.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return Err(format!("non-drive path is not supported for NTFS junction: {print_name}"));
    }
    let sub_u16: Vec<u16> = OsStr::new(&format!(r"\??\{print_name}")).encode_wide().collect();
    let print_u16: Vec<u16> = OsStr::new(print_name).encode_wide().collect();
    let (sub_len, print_len) = (sub_u16.len() * 2, print_u16.len() * 2);
    let data_len = 8 + sub_len + 2 + print_len + 2;
    let total_len = 8 + data_len;
    if total_len > MAXIMUM_REPARSE_DATA_BUFFER_SIZE || data_len > u16::MAX as usize {
        return Err("junction target path exceeds Windows reparse buffer limit".into());
    }
    let mut buf = Vec::with_capacity(total_len);
    buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buf.extend_from_slice(&(data_len as u16).to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&(sub_len as u16).to_le_bytes());
    buf.extend_from_slice(&((sub_len + 2) as u16).to_le_bytes());
    buf.extend_from_slice(&(print_len as u16).to_le_bytes());
    for u in &sub_u16 { buf.extend_from_slice(&u.to_le_bytes()); }
    buf.extend_from_slice(&0u16.to_le_bytes());
    for u in &print_u16 { buf.extend_from_slice(&u.to_le_bytes()); }
    buf.extend_from_slice(&0u16.to_le_bytes());

    fs::create_dir(mount_point)
        .map_err(|e| format!("failed to create junction directory {}: {e}", mount_point.display()))?;
    let wide_mount: Vec<u16> = mount_point.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let handle = unsafe {
        CreateFileW(
            wide_mount.as_ptr(), FILE_GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null_mut(), OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        let err = std::io::Error::last_os_error();
        let _ = fs::remove_dir(mount_point);
        return Err(format!("CreateFileW failed for junction {}: {err}", mount_point.display()));
    }
    let mut bytes_returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(handle, FSCTL_SET_REPARSE_POINT, buf.as_ptr() as *const _, buf.len() as u32, null_mut(), 0, &mut bytes_returned, null_mut())
    };
    let os_err = (ok == 0).then(std::io::Error::last_os_error);
    unsafe { CloseHandle(handle); }
    if let Some(err) = os_err {
        let _ = fs::remove_dir(mount_point);
        return Err(format!("DeviceIoControl(FSCTL_SET_REPARSE_POINT) failed for {}: {err}", mount_point.display()));
    }
    Ok(())
}

struct CopyBudget { files_copied: usize, bytes_copied: u64 }

pub(crate) fn copy_skill_dir_bounded(source_dir: &Path, target_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(target_dir)
        .map_err(|e| format!("failed to create copy-sync destination {}: {e}", target_dir.display()))?;
    let mut budget = CopyBudget { files_copied: 0, bytes_copied: 0 };
    if let Err(err) = copy_dir_recursive(source_dir, target_dir, 0, &mut budget) {
        let _ = safe_remove_dir_all_no_follow(target_dir);
        return Err(err);
    }
    if !target_dir.join("SKILL.md").is_file() {
        let _ = safe_remove_dir_all_no_follow(target_dir);
        return Err(format!("copy-sync finished without SKILL.md from {}", source_dir.display()));
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path, depth: usize, budget: &mut CopyBudget) -> Result<(), String> {
    if depth > COPY_MAX_DEPTH { return Ok(()); }
    let mut entries: Vec<(String, PathBuf)> = fs::read_dir(src)
        .map_err(|e| format!("failed to read skill dir {}: {e}", src.display()))?
        .flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect();
    entries.sort_by_key(|a| a.0.to_ascii_lowercase());
    for (name, child_src) in entries {
        if COPY_SKIP_DIRS.iter().any(|s| s.eq_ignore_ascii_case(&name)) { continue; }
        let Ok(meta) = fs::symlink_metadata(&child_src) else { continue };
        if is_reparse_point_or_symlink_meta(&meta) { continue; }
        let child_dst = dst.join(&name);
        if meta.is_dir() {
            fs::create_dir_all(&child_dst).map_err(|e| format!("failed to create subdir {}: {e}", child_dst.display()))?;
            copy_dir_recursive(&child_src, &child_dst, depth + 1, budget)?;
        } else if meta.is_file() {
            let size = meta.len();
            if budget.files_copied >= COPY_MAX_FILES || size > COPY_MAX_FILE_BYTES
                || budget.bytes_copied.saturating_add(size) > COPY_MAX_TOTAL_BYTES
            {
                continue;
            }
            fs::copy(&child_src, &child_dst)
                .map_err(|e| format!("failed to copy {} -> {}: {e}", child_src.display(), child_dst.display()))?;
            budget.files_copied += 1;
            budget.bytes_copied = budget.bytes_copied.saturating_add(size);
        }
    }
    Ok(())
}

fn unmount_single_entry(bot_home: &Path, entry: &MountedSkillEntry) -> Result<bool, String> {
    let mut removed_any = false;
    for path in std::iter::once(PathBuf::from(&entry.target_path)).chain(entry.mirror_paths.iter().map(PathBuf::from)) {
        if !path_entry_is_inside_home(bot_home, &path) {
            return Err(format!("refusing to unmount path outside bot home: {}", path.display()));
        }
        if safe_remove_mounted_path(&path, entry.mode)? { removed_any = true; }
    }
    Ok(removed_any)
}

fn safe_remove_mounted_path(path: &Path, recorded_mode: SkillMountMode) -> Result<bool, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(format!("failed to stat {}: {err}", path.display())),
    };
    if is_reparse_point_or_symlink_meta(&meta) {
        remove_link_only(path, &meta)?;
        return Ok(true);
    }
    if recorded_mode == SkillMountMode::Copy && meta.is_dir() {
        safe_remove_dir_all_no_follow(path)?;
        return Ok(true);
    }
    mt_host::log::log("bots", "skipped removing real directory where a skill link was expected", Some(&path.display().to_string()));
    Ok(false)
}

#[cfg(windows)]
pub(crate) fn is_reparse_point_or_symlink_meta(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    (meta.file_attributes() & 0x0000_0400) != 0 || meta.file_type().is_symlink()
}

#[cfg(not(windows))]
pub(crate) fn is_reparse_point_or_symlink_meta(meta: &fs::Metadata) -> bool { meta.file_type().is_symlink() }

#[cfg(windows)]
fn remove_link_only(path: &Path, meta: &fs::Metadata) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    if (meta.file_attributes() & 0x0000_0010) != 0 || meta.is_dir() {
        fs::remove_dir(path).map_err(|e| format!("failed to remove junction/dir-symlink {}: {e}", path.display()))
    } else {
        fs::remove_file(path).map_err(|e| format!("failed to remove file symlink {}: {e}", path.display()))
    }
}

#[cfg(not(windows))]
fn remove_link_only(path: &Path, _meta: &fs::Metadata) -> Result<(), String> {
    fs::remove_file(path).map_err(|e| format!("failed to unlink symlink {}: {e}", path.display()))
}

#[cfg(windows)]
fn clear_readonly_if_needed(path: &Path, meta: &fs::Metadata) {
    let mut perms = meta.permissions();
    if perms.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
    }
}

#[cfg(not(windows))]
fn clear_readonly_if_needed(_path: &Path, _meta: &fs::Metadata) {}

fn path_entry_is_inside_home(bot_home: &Path, entry_path: &Path) -> bool {
    if entry_path.components().any(|c| matches!(c, Component::ParentDir)) { return false; }
    let (Some(parent), Some(file_name)) = (entry_path.parent(), entry_path.file_name()) else { return false };
    if file_name.is_empty() { return false; }
    let Ok(canon_home) = fs::canonicalize(bot_home) else { return false };
    let (home_key, parent_key) = match fs::canonicalize(parent) {
        Ok(cp) => (normalize_path_key(&canon_home), normalize_path_key(&cp)),
        Err(_) => (normalize_path_key(bot_home), normalize_path_key(parent)),
    };
    parent_key == home_key || parent_key.starts_with(&format!("{home_key}/"))
}

fn all_mount_roots(bot_home: &Path) -> Vec<PathBuf> {
    std::iter::once(PRIMARY_MOUNT_ROOT).chain(MIRROR_MOUNT_ROOTS.iter().copied())
        .map(|(a, b)| bot_home.join(a).join(b)).collect()
}

fn cleanup_empty_mount_roots(bot_home: &Path) {
    for root in all_mount_roots(bot_home) {
        let _ = fs::remove_dir(&root);
        if let Some(parent) = root.parent().filter(|p| *p != bot_home) {
            let _ = fs::remove_dir(parent);
        }
    }
}

fn compute_skill_fingerprint(source_dir: &Path) -> (String, u64) {
    let (mut files, mut latest_mtime_ms) = (Vec::new(), 0u64);
    walk_skill_files_bounded(source_dir, COPY_MAX_FILES, |rel, abs, meta| {
        latest_mtime_ms = latest_mtime_ms.max(file_mtime_ms(meta));
        files.push((rel, abs, meta.len()));
    });
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let (mut hasher, mut total_hashed) = (Sha256::new(), 0u64);
    for (rel, abs, size) in files.into_iter().take(COPY_MAX_FILES) {
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        if size <= COPY_MAX_FILE_BYTES && total_hashed.saturating_add(size) <= COPY_MAX_TOTAL_BYTES {
            if let Ok(f) = File::open(&abs) {
                let mut buf = Vec::with_capacity(size.min(64 * 1024) as usize);
                if f.take(COPY_MAX_FILE_BYTES).read_to_end(&mut buf).is_ok() {
                    hasher.update(&buf);
                    total_hashed = total_hashed.saturating_add(buf.len() as u64);
                }
            }
        } else {
            hasher.update(size.to_le_bytes());
        }
        hasher.update([0xffu8]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest { let _ = write!(&mut hex, "{b:02x}"); }
    (hex, latest_mtime_ms)
}
pub(crate) fn display_clean_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") { return format!(r"\\{unc}"); }
        if let Some(stripped) = raw.strip_prefix(r"\\?\") { return stripped.to_string(); }
    }
    raw.into_owned()
}

pub(crate) fn normalize_path_key(path: &Path) -> String {
    let cleaned = display_clean_path(path).replace('\\', "/");
    let trimmed = cleaned.trim_end_matches('/');
    #[cfg(windows)]
    { trimmed.to_ascii_lowercase() }
    #[cfg(not(windows))]
    { trimmed.to_string() }
}

pub(crate) fn paths_equal_normalized(a: &Path, b: &Path) -> bool {
    normalize_path_key(a) == normalize_path_key(b)
}
#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    fn save_manifest(path: &Path, manifest: &MountedSkillsManifest) -> Result<(), String> {
        JsonStore::new(path, "bots").save(manifest)
    }

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-skills-mount-{}-{}-{}",
            std::process::id(),
            label,
            seq
        ));
        let _ = safe_remove_dir_all_no_follow(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_skill(project_root: &Path, root_kind: (&str, &str), folder: &str, body: &str) -> PathBuf {
        let skill_dir = project_root.join(root_kind.0).join(root_kind.1).join(folder);
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), body).unwrap();
        skill_dir
    }

    fn linked(id: &str, name: &str, path: &Path) -> BotLinkedProject {
        BotLinkedProject {
            project_id: id.into(),
            name: name.into(),
            path: path.to_string_lossy().into_owned(),
        }
    }

    #[test]
    fn mounts_all_supported_roots_and_unmounts_safely_without_touching_source() {
        let root = temp_dir("junction-and-safe-unmount");
        let bot_home = root.join("bot-home");
        let proj = root.join("proj-alpha");
        fs::create_dir_all(&bot_home).unwrap();
        fs::create_dir_all(&proj).unwrap();

        let agents_src = write_skill(
            &proj,
            (".agents", "skills"),
            "code-review",
            "---\nname: code-review\n---\n# Code Review Skill\n",
        );
        let claude_src = write_skill(
            &proj,
            (".claude", "skills"),
            "release-prep",
            "---\nname: release-prep\n---\n# Release Prep\n",
        );
        let pi_src = write_skill(
            &proj,
            (".pi", "skills"),
            "pi-debug",
            "---\nname: pi-debug\n---\n# Pi Debug\n",
        );
        // Add an extra helper script in source to verify full directory accessibility & preservation.
        fs::write(agents_src.join("check.ps1"), "Write-Output 'ok'\n").unwrap();

        let projects = vec![linked("proj_a", "Alpha Repo", &proj)];
        let report = sync_bot_skills(&bot_home, &projects).unwrap();

        assert_eq!(report.added, 3);
        assert_eq!(report.mounted.len(), 3);
        assert!(report.warnings.is_empty(), "unexpected warnings: {:?}", report.warnings);

        #[cfg(windows)]
        let expected_mode = SkillMountMode::Junction;
        #[cfg(not(windows))]
        let expected_mode = SkillMountMode::Symlink;

        for entry in &report.mounted {
            assert_eq!(entry.mode, expected_mode);
            assert_eq!(entry.project_id, "proj_a");
            assert!(!entry.content_digest.is_empty());
            assert!(is_reparse_point_or_symlink(Path::new(&entry.target_path)));
            assert_eq!(entry.mirror_paths.len(), 1);
            assert!(is_reparse_point_or_symlink(Path::new(&entry.mirror_paths[0])));
        }

        // Verify mounted SKILL.md and extra file are readable through both .agents/skills and .claude/skills.
        let mounted_review = bot_home.join(".agents").join("skills").join("code-review");
        let mounted_review_claude = bot_home.join(".claude").join("skills").join("code-review");
        assert!(fs::read_to_string(mounted_review.join("SKILL.md"))
            .unwrap()
            .contains("# Code Review Skill"));
        assert!(fs::read_to_string(mounted_review_claude.join("SKILL.md"))
            .unwrap()
            .contains("# Code Review Skill"));
        assert_eq!(
            fs::read_to_string(mounted_review.join("check.ps1")).unwrap(),
            "Write-Output 'ok'\n"
        );
        assert!(bot_home
            .join(".agents")
            .join("skills")
            .join("pi-debug")
            .join("SKILL.md")
            .is_file());

        // Manifest written to `<bot_home>/.mt-mounted-skills.json`.
        assert!(manifest_path(&bot_home).is_file());
        assert_eq!(read_mounted_skills(&bot_home).len(), 3);

        // Second sync should be an unchanged no-op.
        let report2 = sync_bot_skills(&bot_home, &projects).unwrap();
        assert_eq!(report2.unchanged, 3);
        assert_eq!(report2.added, 0);
        assert_eq!(report2.updated, 0);
        assert_eq!(report2.removed, 0);

        // Safe unmount: mounted directories disappear, source repos & SKILL.md remain 100% intact!
        let unmounted = unmount_bot_skills(&bot_home).unwrap();
        assert_eq!(unmounted, 3);
        assert!(!mounted_review.exists());
        assert!(!mounted_review_claude.exists());
        assert!(!manifest_path(&bot_home).exists());

        // CRITICAL SAFETY ASSERTION: source files MUST still exist and be unchanged.
        assert!(agents_src.join("SKILL.md").is_file());
        assert!(agents_src.join("check.ps1").is_file());
        assert!(claude_src.join("SKILL.md").is_file());
        assert!(pi_src.join("SKILL.md").is_file());
        assert!(fs::read_to_string(agents_src.join("SKILL.md"))
            .unwrap()
            .contains("# Code Review Skill"));

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn resolves_duplicate_and_case_insensitive_skill_name_conflicts_deterministically() {
        let root = temp_dir("conflicts");
        let bot_home = root.join("bot-home");
        let proj_a = root.join("proj-a");
        let proj_b = root.join("proj-b");
        let proj_c = root.join("proj-c");
        fs::create_dir_all(&bot_home).unwrap();

        // User-authored unmanaged skill inside bot home must never be overwritten.
        let manual_skill = bot_home.join(".agents").join("skills").join("custom-local");
        fs::create_dir_all(&manual_skill).unwrap();
        fs::write(manual_skill.join("SKILL.md"), "# Owner Manual Skill\n").unwrap();

        // Case-insensitive conflict across projects: "Deploy" vs "deploy" vs "DEPLOY"
        write_skill(&proj_a, (".agents", "skills"), "Deploy", "# Deploy A\n");
        write_skill(&proj_a, (".agents", "skills"), "custom-local", "# Repo Custom\n");
        write_skill(&proj_b, (".claude", "skills"), "deploy", "# Deploy B\n");
        write_skill(&proj_c, (".pi", "skills"), "DEPLOY", "# Deploy C\n");

        let projects = vec![
            linked("p1", "Frontend App", &proj_a),
            linked("p2", "Backend API", &proj_b),
            linked("p3", "Backend API", &proj_c), // Same display name as p2 to test numeric tie-breaker
        ];

        let report = sync_bot_skills(&bot_home, &projects).unwrap();
        let names: Vec<&str> = report.mounted.iter().map(|e| e.mount_name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "custom-local-frontend-app",
                "Deploy",
                "deploy-backend-api",
                "DEPLOY-backend-api-2",
            ]
        );

        // All mount names are unique under case-insensitive comparison.
        let lower_set: HashSet<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
        assert_eq!(lower_set.len(), names.len());

        // Owner's manual skill is completely untouched.
        assert_eq!(
            fs::read_to_string(manual_skill.join("SKILL.md")).unwrap(),
            "# Owner Manual Skill\n"
        );

        // Unmounting must also leave the owner's manual skill untouched.
        unmount_bot_skills(&bot_home).unwrap();
        assert_eq!(
            fs::read_to_string(manual_skill.join("SKILL.md")).unwrap(),
            "# Owner Manual Skill\n"
        );
        assert!(proj_a.join(".agents/skills/Deploy/SKILL.md").is_file());
        assert!(proj_b.join(".claude/skills/deploy/SKILL.md").is_file());
        assert!(proj_c.join(".pi/skills/DEPLOY/SKILL.md").is_file());

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn copy_sync_fallback_updates_on_change_and_cleans_up_safely() {
        let root = temp_dir("copy-sync");
        let bot_home = root.join("bot-home");
        let proj = root.join("proj-copy");
        fs::create_dir_all(&bot_home).unwrap();

        let src = write_skill(&proj, (".agents", "skills"), "lint-fix", "# Lint v1\n");
        // Put ignored directories inside the skill source to verify bounded copy skips them.
        fs::create_dir_all(src.join("node_modules").join("huge")).unwrap();
        fs::write(src.join("node_modules").join("huge").join("a.js"), "ignored").unwrap();
        fs::create_dir_all(src.join(".git")).unwrap();
        fs::write(src.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let projects = vec![linked("p_copy", "Copy Repo", &proj)];
        let report1 =
            sync_bot_skills_with_preference(&bot_home, &projects, MountPreference::ForceCopy)
                .unwrap();

        assert_eq!(report1.added, 1);
        assert_eq!(report1.mounted[0].mode, SkillMountMode::Copy);
        let dst = bot_home.join(".agents").join("skills").join("lint-fix");
        assert!(!is_reparse_point_or_symlink(&dst));
        assert_eq!(fs::read_to_string(dst.join("SKILL.md")).unwrap(), "# Lint v1\n");
        assert!(!dst.join("node_modules").exists());
        assert!(!dst.join(".git").exists());

        // Re-sync without edits -> unchanged.
        let report2 =
            sync_bot_skills_with_preference(&bot_home, &projects, MountPreference::ForceCopy)
                .unwrap();
        assert_eq!(report2.unchanged, 1);

        // Modify source SKILL.md -> content digest changes -> Copy-Sync refreshes destination.
        fs::write(src.join("SKILL.md"), "# Lint v2 updated\n").unwrap();
        let report3 =
            sync_bot_skills_with_preference(&bot_home, &projects, MountPreference::ForceCopy)
                .unwrap();
        assert_eq!(report3.updated, 1);
        assert_eq!(
            fs::read_to_string(dst.join("SKILL.md")).unwrap(),
            "# Lint v2 updated\n"
        );

        // Unlinking project removes copied directory cleanly while preserving source.
        let report4 =
            sync_bot_skills_with_preference(&bot_home, &[], MountPreference::ForceCopy).unwrap();
        assert_eq!(report4.removed, 1);
        assert!(report4.mounted.is_empty());
        assert!(!dst.exists());
        assert!(!manifest_path(&bot_home).exists());
        assert_eq!(
            fs::read_to_string(src.join("SKILL.md")).unwrap(),
            "# Lint v2 updated\n"
        );

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn safe_remove_dir_all_no_follow_never_traverses_mounted_junction() {
        let root = temp_dir("no-follow-delete");
        let bot_home = root.join("bot-home");
        let proj = root.join("proj-precious");
        fs::create_dir_all(&bot_home).unwrap();

        let src = write_skill(&proj, (".agents", "skills"), "precious", "# Precious Source\n");
        let projects = vec![linked("p_precious", "Precious", &proj)];
        sync_bot_skills(&bot_home, &projects).unwrap();

        // Even if the manifest is deleted before `safe_remove_dir_all_no_follow` runs,
        // deleting the entire bot home MUST NOT touch the linked project's source files.
        fs::remove_file(manifest_path(&bot_home)).unwrap();
        safe_remove_dir_all_no_follow(&bot_home).unwrap();

        assert!(!bot_home.exists());
        assert!(src.join("SKILL.md").is_file());
        assert_eq!(
            fs::read_to_string(src.join("SKILL.md")).unwrap(),
            "# Precious Source\n"
        );

        let _ = safe_remove_dir_all_no_follow(&root);
    }

    #[test]
    fn unmount_refuses_to_delete_real_directory_when_manifest_claims_link() {
        let root = temp_dir("real-dir-guard");
        let bot_home = root.join("bot-home");
        let real_skill = bot_home.join(".agents").join("skills").join("hand-crafted");
        fs::create_dir_all(&real_skill).unwrap();
        fs::write(real_skill.join("SKILL.md"), "# Hand Crafted\n").unwrap();

        let fake_manifest = MountedSkillsManifest {
            version: MOUNTED_SKILLS_MANIFEST_VERSION,
            entries: vec![MountedSkillEntry {
                mount_name: "hand-crafted".to_string(),
                skill_name: "hand-crafted".to_string(),
                mode: SkillMountMode::Junction,
                source_path: root.join("somewhere").to_string_lossy().into_owned(),
                target_path: real_skill.to_string_lossy().into_owned(),
                mirror_paths: Vec::new(),
                content_digest: "deadbeef".to_string(),
                source_mtime_ms: 0,
                project_id: "p1".to_string(),
                project_name: "Repo".to_string(),
                synced_at: 0,
                source_kind: None,
            }],
        };
        save_manifest(&manifest_path(&bot_home), &fake_manifest).unwrap();

        let removed = unmount_bot_skills(&bot_home).unwrap();
        assert_eq!(removed, 0);
        // Real user directory MUST survive because runtime metadata is not a reparse point / symlink.
        assert_eq!(
            fs::read_to_string(real_skill.join("SKILL.md")).unwrap(),
            "# Hand Crafted\n"
        );

    }

    #[test]
    fn sync_mirrors_bot_owned_skills_and_unmounts_disabled_skills() {
        let root = temp_dir("bot-owned-and-disabled");
        let bot_home = root.join("bot-home");
        let proj = root.join("proj-repo");
        fs::create_dir_all(&bot_home).unwrap();

        let bot_skill = bot_home.join("skills").join("my-bot-skill");
        fs::create_dir_all(&bot_skill).unwrap();
        fs::write(
            bot_skill.join("SKILL.md"),
            "---\nname: my-bot-skill\ndescription: Bot owned\n---\n# Body\n",
        )
        .unwrap();

        let proj_skill = write_skill(&proj, (".agents", "skills"), "proj-skill", "# Project Skill\n");
        let projects = vec![linked("p1", "Repo", &proj)];

        let report1 = sync_bot_skills_with_disabled(&bot_home, &projects, &[]).unwrap();
        assert_eq!(report1.mounted.len(), 2);

        let agents_bot = bot_home.join(".agents").join("skills").join("my-bot-skill");
        let claude_bot = bot_home.join(".claude").join("skills").join("my-bot-skill");
        let agents_proj = bot_home.join(".agents").join("skills").join("proj-skill");
        assert!(agents_bot.join("SKILL.md").is_file());
        assert!(claude_bot.join("SKILL.md").is_file());
        assert!(agents_proj.join("SKILL.md").is_file());

        let bot_entry = report1
            .mounted
            .iter()
            .find(|e| e.mount_name == "my-bot-skill")
            .unwrap();
        assert_eq!(bot_entry.source_kind.as_deref(), Some("bot"));
        let proj_entry = report1
            .mounted
            .iter()
            .find(|e| e.mount_name == "proj-skill")
            .unwrap();
        assert_eq!(proj_entry.source_kind.as_deref(), Some("project"));

        // Disable the bot-owned skill; its mirrors must be unmounted while source remains intact.
        let report2 = sync_bot_skills_with_disabled(
            &bot_home,
            &projects,
            &["BOT:My-Bot-Skill".to_string()],
        )
        .unwrap();
        assert_eq!(report2.mounted.len(), 1);
        assert!(!agents_bot.exists());
        assert!(!claude_bot.exists());
        assert!(bot_skill.join("SKILL.md").is_file());
        assert!(agents_proj.join("SKILL.md").is_file());

        // Disable the project skill by project:<project_slug>:<slug>.
        let report3 = sync_bot_skills_with_disabled(
            &bot_home,
            &projects,
            &[
                "bot:my-bot-skill".to_string(),
                "project:repo:proj-skill".to_string(),
            ],
        )
        .unwrap();
        assert!(report3.mounted.is_empty());
        assert!(!agents_proj.exists());
        assert!(proj_skill.join("SKILL.md").is_file());

        let _ = safe_remove_dir_all_no_follow(&root);
    }
}
