//! Unified Bot Skills management: listing (`bot` / `project` / `global`), reading,
//! authoring, deleting, toggling (`disabled_skills`), copying into a bot, and syncing mounts.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::skills_mount::{
    bot_skill_key, copy_skill_dir_bounded, display_clean_path, is_reparse_point_or_symlink,
    is_reparse_point_or_symlink_meta, is_valid_skill_slug, normalize_disabled_skills,
    normalize_skill_key, paths_equal_normalized, project_skill_key, read_mounted_skills,
    read_sorted_skill_subdirs, safe_remove_dir_all_no_follow, validate_skill_slug,
    walk_skill_files_bounded, MountedSkillEntry, SkillMountMode, SkillSyncReport, COPY_MAX_FILES,
    PROJECT_SKILL_ROOTS,
};
use super::store::{atomic_write, file_mtime_ms, is_reserved_windows_name, slugify_folder};
use super::types::BotRecord;

pub const MAX_SKILL_MARKDOWN_BYTES: usize = 512 * 1024;
const MAX_READ_FILES_LIST: usize = 100;
const MAX_DESCRIPTION_CHARS: usize = 240;

const GLOBAL_SKILL_ROOTS: &[(&[&str], &str, &str)] = &[
    (&[".agents", "skills"], "~/.agents/skills", "agents"),
    (&[".claude", "skills"], "~/.claude/skills", "claude"),
    (&[".pi", "agent", "skills"], "~/.pi/agent/skills", "pi"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BotSkillScope { Bot, Project, Global }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSkillSummary {
    pub key: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub scope: BotSkillScope,
    pub enabled: bool,
    pub editable: bool,
    pub toggleable: bool,
    pub mounted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_mode: Option<SkillMountMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    pub source_path: String,
    pub file_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSkillContent {
    pub skill: BotSkillSummary,
    pub markdown: String,
    pub files: Vec<String>,
    pub readonly: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSkillUpsertInput {
    pub bot_id: String,
    pub slug: String,
    pub markdown: String,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSkillCopyInput {
    pub bot_id: String,
    pub source_scope: BotSkillScope,
    pub source_slug: String,
    pub source_path: String,
    #[serde(default)]
    pub target_slug: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSkillSyncSummary {
    pub mounted_count: usize,
    pub bot_count: usize,
    pub project_count: usize,
    pub warnings: Vec<String>,
}

impl From<SkillSyncReport> for BotSkillSyncSummary {
    fn from(report: SkillSyncReport) -> Self {
        let bot_count = report.mounted.iter().filter(|e| e.source_kind.as_deref() == Some("bot")).count();
        Self {
            mounted_count: report.mounted.len(),
            bot_count,
            project_count: report.mounted.len() - bot_count,
            warnings: report.warnings,
        }
    }
}

/// Read just the frontmatter `name` field from the first 4 KiB of `SKILL.md` (used by `skills_mount`).
pub(crate) fn read_skill_frontmatter_name(skill_md: &Path) -> Option<String> {
    let mut buf = Vec::with_capacity(4096);
    File::open(skill_md).ok()?.take(4096).read_to_end(&mut buf).ok()?;
    let raw = String::from_utf8_lossy(&buf);
    parse_frontmatter_fields(&raw).0
}

/// Parse `(name, description, body_start_line)` from optional YAML frontmatter.
fn parse_frontmatter_fields(markdown: &str) -> (Option<String>, Option<String>, usize) {
    let lines: Vec<&str> = markdown.strip_prefix('\u{feff}').unwrap_or(markdown).lines().collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return (None, None, 0);
    }
    let (mut fm_name, mut fm_desc, mut idx) = (None, None, 1usize);
    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            return (fm_name, fm_desc, idx + 1);
        }
        if !line.starts_with([' ', '\t']) && !trimmed.is_empty() && !trimmed.starts_with('#') {
            if let Some((key, rest)) = line.split_once(':') {
                let (k, v) = (key.trim(), rest.trim());
                if k == "name" {
                    let cleaned = unquote_yaml_scalar(v);
                    if !cleaned.is_empty() { fm_name = Some(cleaned); }
                } else if k == "description" {
                    if matches!(v, "|" | ">" | "|-" | ">-") {
                        let (mut block, mut next) = (Vec::new(), idx + 1);
                        while next < lines.len() {
                            let sub = lines[next];
                            let st = sub.trim();
                            if st == "---" || st == "..." || (!st.is_empty() && !sub.starts_with([' ', '\t'])) { break; }
                            if !st.is_empty() { block.push(st); }
                            next += 1;
                        }
                        let joined = block.join(" ");
                        if !joined.is_empty() { fm_desc = Some(joined); }
                        idx = next;
                        continue;
                    } else {
                        let cleaned = unquote_yaml_scalar(v);
                        if !cleaned.is_empty() { fm_desc = Some(cleaned); }
                    }
                }
            }
        }
        idx += 1;
    }
    (None, None, 0)
}

pub fn parse_skill_metadata(markdown: &str, fallback_slug: &str) -> (String, String) {
    let content = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let lines: Vec<&str> = content.lines().collect();
    let (fm_name, fm_desc, body_start) = parse_frontmatter_fields(content);
    let (mut heading_name, mut para_lines, mut in_code_fence, mut in_para) = (None, Vec::new(), false, false);

    for raw in &lines[body_start.min(lines.len())..] {
        let trimmed = raw.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            if in_para { break; }
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence || (trimmed.starts_with("<!--") && trimmed.ends_with("-->")) { continue; }
        if trimmed.is_empty() || matches!(trimmed, "---" | "***" | "___") {
            if in_para { break; }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let h = rest.trim();
            if heading_name.is_none() && !h.is_empty() { heading_name = Some(h.to_string()); }
            if in_para { break; }
            continue;
        }
        if trimmed.starts_with('#') {
            if in_para { break; }
            continue;
        }
        in_para = true;
        para_lines.push(trimmed.to_string());
    }
    let name = fm_name.or(heading_name).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| fallback_slug.to_string());
    let description = fm_desc.unwrap_or_else(|| para_lines.join(" ")).trim().to_string();
    (name, truncate_chars(&description, MAX_DESCRIPTION_CHARS))
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && ((trimmed.starts_with('"') && trimmed.ends_with('"')) || (trimmed.starts_with('\'') && trimmed.ends_with('\''))) {
        trimmed[1..trimmed.len() - 1].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars { return text.to_string(); }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn read_skill_md_bounded(skill_md: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(skill_md).map_err(|e| format!("failed to stat {}: {e}", skill_md.display()))?;
    if is_reparse_point_or_symlink_meta(&meta) || !meta.is_file() {
        return Err(format!("invalid SKILL.md target: {}", skill_md.display()));
    }
    if meta.len() > MAX_SKILL_MARKDOWN_BYTES as u64 {
        return Err(format!("SKILL.md exceeds max allowed size of {MAX_SKILL_MARKDOWN_BYTES} bytes"));
    }
    let file = File::open(skill_md).map_err(|e| format!("failed to open {}: {e}", skill_md.display()))?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    file.take((MAX_SKILL_MARKDOWN_BYTES + 1) as u64).read_to_end(&mut buf)
        .map_err(|e| format!("failed to read {}: {e}", skill_md.display()))?;
    if buf.len() > MAX_SKILL_MARKDOWN_BYTES {
        return Err(format!("SKILL.md exceeds max allowed size of {MAX_SKILL_MARKDOWN_BYTES} bytes"));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn collect_skill_files_bounded(skill_dir: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    walk_skill_files_bounded(skill_dir, limit, |rel, _, _| out.push(rel));
    out.sort();
    out
}

fn path_mtime_ms(path: &Path) -> Option<u64> {
    fs::symlink_metadata(path).ok().map(|m| file_mtime_ms(&m)).filter(|&ts| ts > 0)
}

fn mount_target_is_live(entry: &MountedSkillEntry) -> bool {
    let target = Path::new(&entry.target_path);
    is_reparse_point_or_symlink(target) || target.is_dir()
}

fn validate_safe_folder_segment(slug: &str) -> Result<(), String> {
    if slug.is_empty() { return Err("skill slug cannot be empty".into()); }
    if slug == "." || slug == ".." || slug.contains('/') || slug.contains('\\') || slug.contains('\0') {
        return Err(format!("invalid skill slug '{slug}'"));
    }
    let mut comps = Path::new(slug).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(format!("invalid skill slug '{slug}'")),
    }
}

fn is_canonical_child_of(root: &Path, child: &Path) -> Option<PathBuf> {
    let (canon_root, canon_child) = (fs::canonicalize(root).ok()?, fs::canonicalize(child).ok()?);
    (canon_child.starts_with(&canon_root) && !paths_equal_normalized(&canon_root, &canon_child)).then_some(canon_child)
}

fn find_mount_for_source<'a>(mounts: &'a [MountedSkillEntry], canon_source: &Path, expected_kind: &str) -> Option<&'a MountedSkillEntry> {
    mounts.iter().find(|e| {
        e.source_kind.as_deref().unwrap_or("project") == expected_kind
            && paths_equal_normalized(Path::new(&e.source_path), canon_source)
            && mount_target_is_live(e)
    })
}

fn ensure_safe_dir(dir: &Path, err_unsafe: &str, err_create: &str) -> Result<(), String> {
    if dir.exists() {
        if is_reparse_point_or_symlink(dir) || !dir.is_dir() {
            return Err(err_unsafe.to_string());
        }
    } else {
        fs::create_dir_all(dir).map_err(|e| format!("{err_create}: {e}"))?;
    }
    Ok(())
}

pub fn list_skills_for_bot(bot: &BotRecord, user_home: Option<&Path>) -> Vec<BotSkillSummary> {
    let bot_home = Path::new(&bot.home_path);
    let mounts = read_mounted_skills(bot_home);
    let disabled_set: HashSet<String> = normalize_disabled_skills(&bot.disabled_skills).into_iter().collect();
    let mut out = Vec::new();

    // 1. Bot-owned skills
    let bot_skills_root = bot_home.join("skills");
    for (slug, dir_path) in read_sorted_skill_subdirs(&bot_skills_root, true, true) {
        let skill_md = dir_path.join("SKILL.md");
        if !skill_md.is_file() || is_reparse_point_or_symlink(&skill_md) { continue; }
        let (Some(canon_dir), Ok(md)) = (is_canonical_child_of(&bot_skills_root, &dir_path), read_skill_md_bounded(&skill_md)) else { continue };
        let (name, description) = parse_skill_metadata(&md, &slug);
        let key = bot_skill_key(&slug);
        let mount = find_mount_for_source(&mounts, &canon_dir, "bot");
        out.push(BotSkillSummary {
            enabled: !disabled_set.contains(&key), key, slug, name, description,
            scope: BotSkillScope::Bot, editable: true, toggleable: true,
            mounted: mount.is_some(), mount_mode: mount.map(|m| m.mode), mount_name: mount.map(|m| m.mount_name.clone()),
            project_name: None, project_path: None, source_label: Some("Bot".into()),
            source_path: display_clean_path(&canon_dir),
            file_count: collect_skill_files_bounded(&dir_path, COPY_MAX_FILES).len(),
            updated_at: path_mtime_ms(&skill_md),
        });
    }

    // 2. Linked-project skills
    for project in &bot.linked_projects {
        let trimmed = project.path.trim();
        let proj_root = Path::new(trimmed);
        if trimmed.is_empty() || !proj_root.is_dir() { continue; }
        let mut seen = HashSet::new();
        for (top_dir, sub_dir) in PROJECT_SKILL_ROOTS {
            let skills_root = proj_root.join(top_dir).join(sub_dir);
            for (folder_name, dir_path) in read_sorted_skill_subdirs(&skills_root, true, false) {
                let skill_md = dir_path.join("SKILL.md");
                if !skill_md.is_file() || is_reparse_point_or_symlink(&skill_md) || !seen.insert(folder_name.to_ascii_lowercase()) { continue; }
                let (Some(canon_dir), Ok(md)) = (is_canonical_child_of(&skills_root, &dir_path), read_skill_md_bounded(&skill_md)) else { continue };
                let (name, description) = parse_skill_metadata(&md, &folder_name);
                let key = project_skill_key(project, &folder_name);
                let mount = find_mount_for_source(&mounts, &canon_dir, "project");
                let mount_disabled = mount.is_some_and(|m| disabled_set.contains(&m.mount_name.to_ascii_lowercase()));
                out.push(BotSkillSummary {
                    enabled: !disabled_set.contains(&key) && !mount_disabled,
                    key, slug: folder_name, name, description,
                    scope: BotSkillScope::Project, editable: false, toggleable: true,
                    mounted: mount.is_some(), mount_mode: mount.map(|m| m.mode), mount_name: mount.map(|m| m.mount_name.clone()),
                    project_name: Some(project.name.clone()), project_path: Some(project.path.clone()),
                    source_label: Some(format!("{top_dir}/{sub_dir}")),
                    source_path: display_clean_path(&canon_dir),
                    file_count: collect_skill_files_bounded(&dir_path, COPY_MAX_FILES).len(),
                    updated_at: path_mtime_ms(&skill_md),
                });
            }
        }
    }

    // 3. Global skills (read-only)
    if let Some(home) = user_home {
        out.extend(discover_global_skills_from_home(home));
    }
    out
}

pub fn discover_global_skills_from_home(user_home: &Path) -> Vec<BotSkillSummary> {
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for (segments, source_label, root_label) in GLOBAL_SKILL_ROOTS {
        let root = segments.iter().fold(user_home.to_path_buf(), |p, seg| p.join(seg));
        for (folder_name, dir_path) in read_sorted_skill_subdirs(&root, true, false) {
            let slug_lower = folder_name.to_ascii_lowercase();
            let skill_md = dir_path.join("SKILL.md");
            if seen.contains(&slug_lower) || !skill_md.is_file() || is_reparse_point_or_symlink(&skill_md) { continue; }
            let (Some(canon_dir), Ok(md)) = (is_canonical_child_of(&root, &dir_path), read_skill_md_bounded(&skill_md)) else { continue };
            let (name, description) = parse_skill_metadata(&md, &folder_name);
            seen.insert(slug_lower.clone());
            out.push(BotSkillSummary {
                key: format!("global:{root_label}:{slug_lower}"), slug: folder_name, name, description,
                scope: BotSkillScope::Global, enabled: true, editable: false, toggleable: false,
                mounted: false, mount_mode: None, mount_name: None, project_name: None, project_path: None,
                source_label: Some((*source_label).to_string()),
                source_path: display_clean_path(&canon_dir),
                file_count: collect_skill_files_bounded(&dir_path, COPY_MAX_FILES).len(),
                updated_at: path_mtime_ms(&skill_md),
            });
        }
    }
    out
}

pub fn read_skill_for_bot(
    bot: &BotRecord,
    user_home: Option<&Path>,
    scope: BotSkillScope,
    slug: &str,
    source_path: Option<&str>,
) -> Result<BotSkillContent, String> {
    validate_safe_folder_segment(slug)?;
    if scope == BotSkillScope::Bot { validate_skill_slug(slug)?; }
    let source_filter = source_path.map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from);
    let summary = list_skills_for_bot(bot, user_home)
        .into_iter()
        .find(|s| s.scope == scope && s.slug == slug
            && source_filter.as_ref().is_none_or(|w| paths_equal_normalized(Path::new(&s.source_path), w)))
        .ok_or_else(|| format!("skill '{slug}' not found in requested scope"))?;
    let dir_path = PathBuf::from(&summary.source_path);
    verify_skill_dir_in_scope(bot, user_home, scope, &dir_path)?;
    Ok(BotSkillContent {
        markdown: read_skill_md_bounded(&dir_path.join("SKILL.md"))?,
        files: collect_skill_files_bounded(&dir_path, MAX_READ_FILES_LIST),
        readonly: scope != BotSkillScope::Bot,
        skill: summary,
    })
}

fn verify_skill_dir_in_scope(bot: &BotRecord, user_home: Option<&Path>, scope: BotSkillScope, dir_path: &Path) -> Result<(), String> {
    if is_reparse_point_or_symlink(dir_path) || !dir_path.is_dir() {
        return Err("skill directory is missing or is a symlink/junction".into());
    }
    let contains_in_root = |root: &Path| {
        root.is_dir() && !is_reparse_point_or_symlink(root) && is_canonical_child_of(root, dir_path).is_some()
    };
    match scope {
        BotSkillScope::Bot => is_canonical_child_of(&Path::new(&bot.home_path).join("skills"), dir_path)
            .map(|_| ()).ok_or_else(|| "skill path escapes bot skills directory".into()),
        BotSkillScope::Project => {
            for project in &bot.linked_projects {
                let p = project.path.trim();
                if !p.is_empty() && PROJECT_SKILL_ROOTS.iter().any(|(t, s)| contains_in_root(&Path::new(p).join(t).join(s))) {
                    return Ok(());
                }
            }
            Err("skill path is not inside any linked project skill directory".into())
        }
        BotSkillScope::Global => {
            let home = user_home.ok_or_else(|| "user home directory unavailable".to_string())?;
            if GLOBAL_SKILL_ROOTS.iter().any(|(segs, _, _)| contains_in_root(&segs.iter().fold(home.to_path_buf(), |p, s| p.join(s)))) {
                return Ok(());
            }
            Err("skill path is not inside any allowed global skill directory".into())
        }
    }
}

pub fn upsert_bot_skill_files(bot_home: &Path, slug: &str, markdown: &str) -> Result<PathBuf, String> {
    validate_skill_slug(slug)?;
    if markdown.trim().is_empty() { return Err("skill markdown content cannot be empty".into()); }
    if markdown.len() > MAX_SKILL_MARKDOWN_BYTES {
        return Err(format!("skill markdown exceeds max allowed size of {MAX_SKILL_MARKDOWN_BYTES} bytes"));
    }
    let skills_root = bot_home.join("skills");
    ensure_safe_dir(&skills_root, "bot skills root is not a safe directory", "failed to create bot skills dir")?;
    let skill_dir = skills_root.join(slug);
    ensure_safe_dir(&skill_dir, &format!("skill directory '{slug}' is not a safe directory"), &format!("failed to create skill directory '{slug}'"))?;
    is_canonical_child_of(&skills_root, &skill_dir).ok_or_else(|| format!("unsafe skill directory path for '{slug}'"))?;
    let skill_md = skill_dir.join("SKILL.md");
    if skill_md.exists() && is_reparse_point_or_symlink(&skill_md) {
        return Err(format!("refusing to write through symlinked SKILL.md in '{slug}'"));
    }
    atomic_write(&skill_md, markdown.as_bytes())?;
    Ok(skill_dir)
}

pub fn delete_bot_skill_files(bot_home: &Path, slug: &str) -> Result<(), String> {
    validate_skill_slug(slug)?;
    let skills_root = bot_home.join("skills");
    if !skills_root.is_dir() || is_reparse_point_or_symlink(&skills_root) {
        return Err(format!("bot skill '{slug}' not found"));
    }
    let skill_dir = skills_root.join(slug);
    if !skill_dir.exists() { return Err(format!("bot skill '{slug}' not found")); }
    if is_reparse_point_or_symlink(&skill_dir) || !skill_dir.is_dir() {
        return Err(format!("refusing to delete unsafe skill entry '{slug}'"));
    }
    is_canonical_child_of(&skills_root, &skill_dir).ok_or_else(|| format!("unsafe skill directory path for '{slug}'"))?;
    safe_remove_dir_all_no_follow(&skill_dir)
}

pub fn copy_skill_to_bot_files(bot: &BotRecord, user_home: Option<&Path>, input: &BotSkillCopyInput) -> Result<(String, PathBuf), String> {
    if input.source_scope == BotSkillScope::Bot {
        return Err("sourceScope 'bot' cannot be copied to the same bot".into());
    }
    validate_safe_folder_segment(&input.source_slug)?;
    let source_path_trimmed = input.source_path.trim();
    if source_path_trimmed.is_empty() { return Err("sourcePath cannot be empty".into()); }
    let matched = list_skills_for_bot(bot, user_home)
        .into_iter()
        .find(|s| s.scope == input.source_scope && s.slug == input.source_slug
            && paths_equal_normalized(Path::new(&s.source_path), Path::new(source_path_trimmed)))
        .ok_or_else(|| "source skill not found inside allowed project or global skill directories".to_string())?;
    let source_dir = PathBuf::from(&matched.source_path);
    verify_skill_dir_in_scope(bot, user_home, input.source_scope, &source_dir)?;
    if !source_dir.join("SKILL.md").is_file() {
        return Err("source skill does not contain SKILL.md".into());
    }
    let skills_root = Path::new(&bot.home_path).join("skills");
    ensure_safe_dir(&skills_root, "bot skills root is not a safe directory", "failed to create bot skills dir")?;
    let target_slug = match input.target_slug.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => {
            let valid = validate_skill_slug(explicit)?;
            if skills_root.join(&valid).exists() { return Err(format!("skill '{valid}' already exists in bot")); }
            valid
        }
        None => allocate_copy_slug(&skills_root, &input.source_slug),
    };
    let target_dir = skills_root.join(&target_slug);
    copy_skill_dir_bounded(&source_dir, &target_dir)?;
    Ok((target_slug, target_dir))
}

fn allocate_copy_slug(skills_root: &Path, raw_slug: &str) -> String {
    let mut base = slugify_folder(raw_slug);
    if !is_valid_skill_slug(&base) { base = "skill".into(); }
    if is_reserved_windows_name(&base) { base = format!("skill-{base}"); }
    if base.len() > 64 {
        base.truncate(64);
        base = base.trim_end_matches(['-', '_']).to_string();
        if base.is_empty() { base = "skill".into(); }
    }
    if !skills_root.join(&base).exists() { return base; }
    for n in 2u32.. {
        let suffix = format!("-{n}");
        let max_prefix = 64usize.saturating_sub(suffix.len());
        let mut prefix = base.clone();
        if prefix.len() > max_prefix {
            prefix.truncate(max_prefix);
            prefix = prefix.trim_end_matches(['-', '_']).to_string();
        }
        let candidate = format!("{prefix}{suffix}");
        if is_valid_skill_slug(&candidate) && !skills_root.join(&candidate).exists() { return candidate; }
    }
    unreachable!("u32 suffix space exhausted")
}

pub fn apply_skill_toggle(current_disabled: &[String], skill_key: &str, enabled: bool) -> Result<Vec<String>, String> {
    let norm = normalize_skill_key(skill_key);
    if norm.is_empty() { return Err("skillKey cannot be empty".into()); }
    if norm.starts_with("global:") {
        return Err("Global skills are read-only and cannot be toggled. Copy the skill to the bot first.".into());
    }
    if !norm.starts_with("bot:") && !norm.starts_with("project:") {
        return Err(format!("invalid skillKey '{skill_key}': expected 'bot:<slug>' or 'project:<project_slug>:<slug>'"));
    }
    let mut next = normalize_disabled_skills(current_disabled);
    if enabled { next.retain(|k| k != &norm); } else if !next.contains(&norm) { next.push(norm); }
    next.sort();
    Ok(next)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{BotAccentColor, BotAgent, BotLinkedProject, BotStatus};

    #[test]
    fn parses_frontmatter_and_markdown_fallbacks() {
        let with_fm = "---\nname: \"pr-review\"\ndescription: 'Review pull requests safely'\n---\n# Ignored\n";
        assert_eq!(
            parse_skill_metadata(with_fm, "fallback"),
            (
                "pr-review".to_string(),
                "Review pull requests safely".to_string()
            )
        );

        let multiline_fm = "---\nname: triage\ndescription: |\n  First line\n  second line\n---\nBody\n";
        assert_eq!(
            parse_skill_metadata(multiline_fm, "fallback"),
            ("triage".to_string(), "First line second line".to_string())
        );

        let no_fm = "# Release Audit\n\nCheck changelog and run tests.\nSecond line of para.\n\n## Details\nMore text.\n";
        assert_eq!(
            parse_skill_metadata(no_fm, "release-audit"),
            (
                "Release Audit".to_string(),
                "Check changelog and run tests. Second line of para.".to_string()
            )
        );
    }

    #[test]
    fn toggle_rejects_global_and_normalizes_bot_and_project_keys() {
        let err = apply_skill_toggle(&[], "global:agents:my-skill", false).unwrap_err();
        assert!(err.to_lowercase().contains("read-only"));

        let next = apply_skill_toggle(&[], "  BOT:My-Skill  ", false).unwrap();
        assert_eq!(next, vec!["bot:my-skill".to_string()]);

        let next2 = apply_skill_toggle(&next, "project:repo-a:audit", false).unwrap();
        assert_eq!(
            next2,
            vec![
                "bot:my-skill".to_string(),
                "project:repo-a:audit".to_string()
            ]
        );

        let reenabled = apply_skill_toggle(&next2, "bot:my-skill", true).unwrap();
        assert_eq!(reenabled, vec!["project:repo-a:audit".to_string()]);
    }

    #[test]
    fn path_traversal_and_invalid_slugs_are_rejected() {
        let dir = std::env::temp_dir().join(format!("mt-skills-manage-sec-{}", std::process::id()));
        let _ = safe_remove_dir_all_no_follow(&dir);
        let bot_home = dir.join("bot");
        let outside = dir.join("outside");
        fs::create_dir_all(bot_home.join("skills")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("SKILL.md"), "# Secret\n").unwrap();

        assert!(upsert_bot_skill_files(&bot_home, "../escape", "# Bad").is_err());
        assert!(upsert_bot_skill_files(&bot_home, "CON", "# Bad").is_err());
        assert!(upsert_bot_skill_files(&bot_home, "BadSlug", "# Bad").is_err());
        assert!(delete_bot_skill_files(&bot_home, "../outside").is_err());

        let bot = BotRecord {
            id: "b1".to_string(),
            name: "B".to_string(),
            folder: "b".to_string(),
            home_path: bot_home.to_string_lossy().into_owned(),
            role: "R".to_string(),
            avatar: "B".to_string(),
            accent_color: BotAccentColor::Blue,
            status: BotStatus::Active,
            agent: BotAgent::Pi,
            provider: None,
            model: None,
            effort: None,
            permission: "acceptEdits".to_string(),
            linked_projects: vec![BotLinkedProject {
                project_id: "p1".to_string(),
                name: "P".to_string(),
                path: dir.join("proj").to_string_lossy().into_owned(),
            }],
            sessions: Vec::new(),
            active_session_id: None,
            main_session_id: None,
            auto_resume_on_limit: true,
            look_around: Default::default(),
            terminal_session_ids: Vec::new(),
            imported_from: None,
            disabled_skills: Vec::new(),
            created_at: 1,
            updated_at: 1,
            extra: serde_json::Map::new(),
        };

        assert!(
            read_skill_for_bot(&bot, Some(&dir), BotSkillScope::Bot, "../outside", None).is_err()
        );
        assert!(read_skill_for_bot(
            &bot,
            Some(&dir),
            BotSkillScope::Project,
            "outside",
            Some(&outside.to_string_lossy())
        )
        .is_err());

    }

    #[test]
    fn copy_to_bot_lists_scopes_skips_ignored_dirs_and_handles_collisions() {
        let dir = std::env::temp_dir().join(format!("mt-skills-manage-copy-{}", std::process::id()));
        let _ = safe_remove_dir_all_no_follow(&dir);
        let bot_home = dir.join("bot");
        let proj_dir = dir.join("proj");
        let user_home = dir.join("user-home");

        let proj_skill = proj_dir.join(".claude").join("skills").join("lint-check");
        fs::create_dir_all(proj_skill.join("scripts")).unwrap();
        fs::create_dir_all(proj_skill.join(".git")).unwrap();
        fs::create_dir_all(proj_skill.join("node_modules")).unwrap();
        fs::write(
            proj_skill.join("SKILL.md"),
            "---\nname: Lint Check\ndescription: Run repo lint\n---\n# Lint\n",
        )
        .unwrap();
        fs::write(proj_skill.join("scripts").join("run.py"), "print('ok')\n").unwrap();
        fs::write(proj_skill.join(".git").join("config"), "[core]\n").unwrap();
        fs::write(proj_skill.join("node_modules").join("dep.js"), "module.exports={}\n").unwrap();

        let global_skill = user_home.join(".agents").join("skills").join("global-tool");
        fs::create_dir_all(&global_skill).unwrap();
        fs::write(global_skill.join("SKILL.md"), "# Global Tool\n\nHelpful utility.\n").unwrap();

        fs::create_dir_all(&bot_home).unwrap();
        let bot = BotRecord {
            id: "b1".to_string(),
            name: "B".to_string(),
            folder: "b".to_string(),
            home_path: bot_home.to_string_lossy().into_owned(),
            role: "R".to_string(),
            avatar: "B".to_string(),
            accent_color: BotAccentColor::Blue,
            status: BotStatus::Active,
            agent: BotAgent::Pi,
            provider: None,
            model: None,
            effort: None,
            permission: "acceptEdits".to_string(),
            linked_projects: vec![BotLinkedProject {
                project_id: "p1".to_string(),
                name: "My Repo".to_string(),
                path: proj_dir.to_string_lossy().into_owned(),
            }],
            sessions: Vec::new(),
            active_session_id: None,
            main_session_id: None,
            auto_resume_on_limit: true,
            look_around: Default::default(),
            terminal_session_ids: Vec::new(),
            imported_from: None,
            disabled_skills: Vec::new(),
            created_at: 1,
            updated_at: 1,
            extra: serde_json::Map::new(),
        };

        let listed = list_skills_for_bot(&bot, Some(&user_home));
        assert!(listed.iter().any(|s| s.scope == BotSkillScope::Project
            && s.key == "project:my-repo:lint-check"
            && !s.editable
            && s.toggleable));
        assert!(listed.iter().any(|s| s.scope == BotSkillScope::Global
            && s.key == "global:agents:global-tool"
            && !s.editable
            && !s.toggleable
            && s.source_label.as_deref() == Some("~/.agents/skills")));

        let (slug1, target1) = copy_skill_to_bot_files(
            &bot,
            Some(&user_home),
            &BotSkillCopyInput {
                bot_id: bot.id.clone(),
                source_scope: BotSkillScope::Project,
                source_slug: "lint-check".to_string(),
                source_path: proj_skill.to_string_lossy().into_owned(),
                target_slug: None,
            },
        )
        .unwrap();
        assert_eq!(slug1, "lint-check");
        assert!(target1.join("SKILL.md").is_file());
        assert!(target1.join("scripts").join("run.py").is_file());
        assert!(!target1.join(".git").exists());
        assert!(!target1.join("node_modules").exists());

        // Auto-suffix when target_slug is omitted and slug already exists.
        let (slug2, _) = copy_skill_to_bot_files(
            &bot,
            Some(&user_home),
            &BotSkillCopyInput {
                bot_id: bot.id.clone(),
                source_scope: BotSkillScope::Project,
                source_slug: "lint-check".to_string(),
                source_path: proj_skill.to_string_lossy().into_owned(),
                target_slug: None,
            },
        )
        .unwrap();
        assert_eq!(slug2, "lint-check-2");

        // Explicit colliding target_slug fails cleanly.
        assert!(copy_skill_to_bot_files(
            &bot,
            Some(&user_home),
            &BotSkillCopyInput {
                bot_id: bot.id.clone(),
                source_scope: BotSkillScope::Global,
                source_slug: "global-tool".to_string(),
                source_path: global_skill.to_string_lossy().into_owned(),
                target_slug: Some("lint-check".to_string()),
            },
        )
        .is_err());

        let _ = safe_remove_dir_all_no_follow(&dir);
    }
}
