//! Read-only local discovery and allowlist-only import from OpenClaw and Hermes.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::skills_mount::{display_clean_path, is_reparse_point_or_symlink};
use super::store::{is_reserved_windows_name, slugify_folder};

pub const MAX_IMPORT_FILE_BYTES: u64 = 256 * 1024;
const MAX_IMPORT_MEMORY_NOTES: usize = 100;
const MAX_IMPORT_SKILLS: usize = 64;
const SOUL_PREVIEW_CHARS: usize = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExternalBotApp {
    #[serde(rename = "openclaw")] OpenClaw,
    #[serde(rename = "hermes")] Hermes,
}

impl ExternalBotApp {
    pub fn as_str(self) -> &'static str {
        match self { Self::OpenClaw => "openclaw", Self::Hermes => "hermes" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotImportOrigin {
    pub app: ExternalBotApp,
    pub source_path: String,
    #[serde(default)] pub imported_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredExternalBot {
    pub app: ExternalBotApp,
    pub id: String,
    pub name: String,
    #[serde(default)] pub role: Option<String>,
    pub source_path: String,
    pub has_soul: bool,
    pub has_identity: bool,
    pub has_memory: bool,
    pub memory_note_count: usize,
    #[serde(default)] pub skill_names: Vec<String>,
    #[serde(default)] pub soul_preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedImportEntry {
    pub relative_path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSkillContent {
    pub slug: String,
    pub skill_markdown: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalBotImportPlan {
    pub app: ExternalBotApp,
    pub source_path: String,
    pub name: String,
    pub role: String,
    pub soul_markdown: String,
    pub memory_markdown: Option<String>,
    pub memory_notes: Vec<(String, String)>,
    pub skills: Vec<ExternalSkillContent>,
    pub skipped: Vec<SkippedImportEntry>,
    pub origin: BotImportOrigin,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedIdentity {
    pub name: Option<String>,
    pub role: Option<String>,
}

pub fn discover_all_external_bots() -> Vec<DiscoveredExternalBot> {
    discover_all_external_bots_in(
        env_path_nonempty("OPENCLAW_STATE_DIR").as_deref(),
        env_path_nonempty("HERMES_HOME").as_deref(),
        user_home_dir().as_deref(),
    )
}

pub fn discover_all_external_bots_in(
    openclaw_state_dir: Option<&Path>,
    hermes_home: Option<&Path>,
    home_dir: Option<&Path>,
) -> Vec<DiscoveredExternalBot> {
    let mut bots = discover_openclaw_in(openclaw_state_dir, home_dir);
    bots.extend(discover_hermes_in(hermes_home, home_dir));
    bots
}

#[allow(dead_code)]
pub fn discover_openclaw() -> Vec<DiscoveredExternalBot> {
    discover_openclaw_in(env_path_nonempty("OPENCLAW_STATE_DIR").as_deref(), user_home_dir().as_deref())
}

pub fn discover_openclaw_in(state_dir_override: Option<&Path>, home_dir: Option<&Path>) -> Vec<DiscoveredExternalBot> {
    let mut roots: Vec<PathBuf> = state_dir_override.map(Path::to_path_buf).into_iter().collect();
    if let Some(h) = home_dir {
        roots.extend([h.join(".openclaw"), h.join(".clawdbot"), h.join(".moltbot")]);
    }
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for root in roots {
        if !is_real_dir(&root) { continue; }
        let default_ws = root.join("workspace");
        if is_openclaw_bot_dir(&default_ws) {
            push_if_unique(&mut seen, &mut out, ExternalBotApp::OpenClaw, &default_ws, "OpenClaw");
        }
        for (name, path) in sorted_dir_entries(&root) {
            if let Some(suffix) = name.strip_prefix("workspace-").filter(|s| !s.is_empty()) {
                if is_openclaw_bot_dir(&path) {
                    push_if_unique(&mut seen, &mut out, ExternalBotApp::OpenClaw, &path, suffix);
                }
            }
        }
        for (agent_name, agent_root) in sorted_dir_entries(&root.join("agents")) {
            if !is_real_dir(&agent_root) || is_denylisted_name(&agent_name, true).is_some() { continue; }
            if let Some(bot_dir) = [agent_root.join("workspace"), agent_root.join("agent"), agent_root]
                .into_iter().find(|d| is_openclaw_bot_dir(d))
            {
                push_if_unique(&mut seen, &mut out, ExternalBotApp::OpenClaw, &bot_dir, &agent_name);
            }
        }
        if is_openclaw_bot_dir(&root) {
            let fallback = root.file_name().and_then(|s| s.to_str()).unwrap_or("OpenClaw");
            push_if_unique(&mut seen, &mut out, ExternalBotApp::OpenClaw, &root, fallback);
        }
    }
    out
}

#[allow(dead_code)]
pub fn discover_hermes() -> Vec<DiscoveredExternalBot> {
    discover_hermes_in(env_path_nonempty("HERMES_HOME").as_deref(), user_home_dir().as_deref())
}

pub fn discover_hermes_in(hermes_home_override: Option<&Path>, home_dir: Option<&Path>) -> Vec<DiscoveredExternalBot> {
    let mut roots: Vec<PathBuf> = hermes_home_override.map(Path::to_path_buf).into_iter().collect();
    if let Some(h) = home_dir { roots.push(h.join(".hermes")); }
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for root in roots {
        if !is_real_dir(&root) { continue; }
        if is_hermes_bot_dir(&root) {
            push_if_unique(&mut seen, &mut out, ExternalBotApp::Hermes, &root, "Hermes");
        }
        for (profile_name, profile_dir) in sorted_dir_entries(&root.join("profiles")) {
            if is_denylisted_name(&profile_name, true).is_none() && is_hermes_bot_dir(&profile_dir) {
                push_if_unique(&mut seen, &mut out, ExternalBotApp::Hermes, &profile_dir, &profile_name);
            }
        }
    }
    out
}

fn push_skipped(skipped: &mut Vec<SkippedImportEntry>, relative_path: impl Into<String>, reason: impl Into<String>) {
    skipped.push(SkippedImportEntry { relative_path: relative_path.into(), reason: reason.into() });
}

pub fn build_external_import_plan(app: ExternalBotApp, source_dir: &Path) -> Result<ExternalBotImportPlan, String> {
    if !source_dir.exists() { return Err(format!("external bot directory does not exist: {}", source_dir.display())); }
    if is_reparse_point_or_symlink(source_dir) {
        return Err(format!("refusing to import from symlink/junction directory: {}", source_dir.display()));
    }
    if !source_dir.is_dir() { return Err(format!("external bot source is not a directory: {}", source_dir.display())); }

    let mut skipped = Vec::new();
    for (name, path) in sorted_dir_entries(source_dir) {
        let is_dir = fs::symlink_metadata(&path).map(|m| m.is_dir()).unwrap_or(false);
        if is_reparse_point_or_symlink(&path) { push_skipped(&mut skipped, name, "symlink or junction rejected"); }
        else if let Some(rule) = is_denylisted_name(&name, is_dir) { push_skipped(&mut skipped, name, format!("blocked by denylist ({rule})")); }
        else if !matches!(name.as_str(), "SOUL.md" | "IDENTITY.md" | "MEMORY.md" | "memory" | "skills") {
            push_skipped(&mut skipped, name, "outside strict import allowlist");
        }
    }

    let identity_raw = read_allowlisted_file(&source_dir.join("IDENTITY.md"), "IDENTITY.md", &mut skipped);
    let soul_raw = read_allowlisted_file(&source_dir.join("SOUL.md"), "SOUL.md", &mut skipped);
    let memory_markdown = read_allowlisted_file(&source_dir.join("MEMORY.md"), "MEMORY.md", &mut skipped);

    let mut memory_notes = Vec::new();
    for (name, path) in sorted_dir_entries(&source_dir.join("memory")) {
        let rel = format!("memory/{name}");
        let is_dir = fs::symlink_metadata(&path).map(|m| m.is_dir()).unwrap_or(false);
        if is_reparse_point_or_symlink(&path) { push_skipped(&mut skipped, rel, "symlink or junction rejected"); }
        else if let Some(rule) = is_denylisted_name(&name, is_dir) { push_skipped(&mut skipped, rel, format!("blocked by denylist ({rule})")); }
        else if is_dir || !is_safe_segment(&name) || !name.to_ascii_lowercase().ends_with(".md") {
            push_skipped(&mut skipped, rel, "only safe .md files are allowed under memory/");
        } else if memory_notes.len() >= MAX_IMPORT_MEMORY_NOTES {
            push_skipped(&mut skipped, rel, format!("exceeds max {MAX_IMPORT_MEMORY_NOTES} memory notes"));
        } else if let Some(content) = read_allowlisted_file(&path, &rel, &mut skipped) {
            memory_notes.push((name, content));
        }
    }

    let mut skills = Vec::new();
    for (slug, dir) in sorted_dir_entries(&source_dir.join("skills")) {
        let rel_dir = format!("skills/{slug}");
        let is_dir = fs::symlink_metadata(&dir).map(|m| m.is_dir()).unwrap_or(false);
        if is_reparse_point_or_symlink(&dir) { push_skipped(&mut skipped, rel_dir, "symlink or junction rejected"); }
        else if let Some(rule) = is_denylisted_name(&slug, is_dir) { push_skipped(&mut skipped, rel_dir, format!("blocked by denylist ({rule})")); }
        else if !is_dir || !is_safe_segment(&slug) { push_skipped(&mut skipped, rel_dir, "not a valid skill directory"); }
        else if skills.len() >= MAX_IMPORT_SKILLS { push_skipped(&mut skipped, rel_dir, format!("exceeds max {MAX_IMPORT_SKILLS} skills")); }
        else if let Some(skill_markdown) = read_allowlisted_file(&dir.join("SKILL.md"), &format!("skills/{slug}/SKILL.md"), &mut skipped) {
            skills.push(ExternalSkillContent { slug, skill_markdown });
        }
    }

    let parsed_identity = identity_raw.as_deref().map(parse_identity_markdown).unwrap_or_default();
    let fallback_name = source_dir.file_name().and_then(|s| s.to_str()).filter(|s| !s.is_empty() && *s != "workspace")
        .or_else(|| source_dir.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()))
        .unwrap_or(match app { ExternalBotApp::OpenClaw => "OpenClaw Bot", ExternalBotApp::Hermes => "Hermes Bot" });
    let name = parsed_identity.name.or_else(|| soul_raw.as_deref().and_then(extract_markdown_h1))
        .unwrap_or_else(|| title_from_slug(fallback_name));
    let role = parsed_identity.role.unwrap_or_else(|| format!("Imported from {}", match app { ExternalBotApp::OpenClaw => "OpenClaw", ExternalBotApp::Hermes => "Hermes" }));
    let canonical_source = normalize_display_path(source_dir);
    let origin = BotImportOrigin { app, source_path: canonical_source.clone(), imported_at: super::now_ms() };

    Ok(ExternalBotImportPlan {
        app, source_path: canonical_source, name, role,
        soul_markdown: merge_identity_into_soul(identity_raw.as_deref(), soul_raw.as_deref()),
        memory_markdown, memory_notes, skills, skipped, origin,
    })
}

pub fn parse_identity_markdown(content: &str) -> ParsedIdentity {
    let mut parsed = ParsedIdentity::default();
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() { continue; }
        let body = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")).unwrap_or(trimmed).trim();
        if parsed.name.is_none() {
            if let Some(val) = extract_md_kv(body, "name") { parsed.name = Some(val); continue; }
        }
        if parsed.role.is_none() {
            parsed.role = ["role", "creature", "vibe"].iter().find_map(|k| extract_md_kv(body, k));
        }
    }
    parsed
}

pub fn merge_identity_into_soul(identity: Option<&str>, soul: Option<&str>) -> String {
    match (identity.map(str::trim).filter(|s| !s.is_empty()), soul.map(str::trim).filter(|s| !s.is_empty())) {
        (Some(id), Some(s)) => format!("<!-- Imported IDENTITY.md -->\n{id}\n\n---\n\n{s}\n"),
        (Some(id), None) => format!("{id}\n"),
        (None, Some(s)) => format!("{s}\n"),
        (None, None) => String::new(),
    }
}

pub fn is_denylisted_name(name: &str, is_dir: bool) -> Option<&'static str> {
    let l = name.to_ascii_lowercase();
    if l == ".env" || l.starts_with(".env.") || l.starts_with(".env_") { return Some(".env*"); }
    if is_dir && l == "sessions" { return Some("sessions/"); }
    if l == "config.yaml" || l == "config.yml" { return Some("config.yaml"); }
    if l.starts_with("auth") { return Some("auth*"); }
    if l.starts_with("credentials") || l.contains("credential") { return Some("credentials*"); }
    if l.contains("secret") { return Some("*secret*"); }
    if l.contains("token") { return Some("*token*"); }
    if l.contains("key") { return Some("*key*"); }
    if l.ends_with(".pem") { return Some("*.pem"); }
    if l.contains(".sqlite") { return Some("*.sqlite*"); }
    if l.ends_with(".db") { return Some("*.db"); }
    if l.ends_with(".log") { return Some("*.log"); }
    None
}

fn env_path_nonempty(var: &str) -> Option<PathBuf> { env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from) }
fn user_home_dir() -> Option<PathBuf> { env_path_nonempty("USERPROFILE").or_else(|| env_path_nonempty("HOME")) }

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| !is_reparse_point_or_symlink(path) && m.is_dir())
}

fn is_real_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| !is_reparse_point_or_symlink(path) && m.is_file())
}

fn sorted_dir_entries(dir: &Path) -> Vec<(String, PathBuf)> {
    if !is_real_dir(dir) { return Vec::new(); }
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut items: Vec<_> = rd.flatten().collect();
    items.sort_by_key(|e| e.file_name());
    items.into_iter().filter_map(|e| Some((e.file_name().to_str()?.to_string(), e.path()))).collect()
}

fn is_openclaw_bot_dir(dir: &Path) -> bool {
    is_real_dir(dir) && (is_real_file(&dir.join("SOUL.md")) || is_real_file(&dir.join("IDENTITY.md")))
}

fn is_hermes_bot_dir(dir: &Path) -> bool {
    is_real_dir(dir) && (is_real_file(&dir.join("SOUL.md")) || is_real_file(&dir.join("config.yaml")) || is_real_file(&dir.join("config.yml")))
}

fn normalize_display_path(path: &Path) -> String {
    display_clean_path(&fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
}

fn dedup_key(path: &Path) -> String {
    let norm = normalize_display_path(path);
    #[cfg(windows)] { norm.to_ascii_lowercase() }
    #[cfg(not(windows))] { norm }
}

fn push_if_unique(seen: &mut HashSet<String>, out: &mut Vec<DiscoveredExternalBot>, app: ExternalBotApp, dir: &Path, fallback_label: &str) {
    if !seen.insert(dedup_key(dir)) { return; }
    let mut ignored = Vec::new();
    let identity_raw = read_allowlisted_file(&dir.join("IDENTITY.md"), "IDENTITY.md", &mut ignored);
    let soul_raw = read_allowlisted_file(&dir.join("SOUL.md"), "SOUL.md", &mut ignored);
    let parsed_identity = identity_raw.as_deref().map(parse_identity_markdown).unwrap_or_default();
    let name = parsed_identity.name.or_else(|| soul_raw.as_deref().and_then(extract_markdown_h1))
        .unwrap_or_else(|| title_from_slug(fallback_label));
    let soul_preview = soul_raw.as_deref().map(|s| {
        let t = s.trim();
        let mut p: String = t.chars().take(SOUL_PREVIEW_CHARS).collect();
        if t.chars().count() > SOUL_PREVIEW_CHARS { p.push_str("..."); }
        p
    }).unwrap_or_default();
    out.push(DiscoveredExternalBot {
        app, id: format!("{}-{}", app.as_str(), slugify_folder(&name)), name,
        role: parsed_identity.role, source_path: normalize_display_path(dir),
        has_soul: soul_raw.is_some(), has_identity: identity_raw.is_some(),
        has_memory: is_real_file(&dir.join("MEMORY.md")),
        memory_note_count: count_safe_memory_notes(&dir.join("memory")),
        skill_names: list_safe_skill_names(&dir.join("skills")),
        soul_preview,
    });
}

fn count_safe_memory_notes(memory_dir: &Path) -> usize {
    sorted_dir_entries(memory_dir).into_iter()
        .filter(|(name, path)| is_real_file(path) && is_safe_segment(name)
            && is_denylisted_name(name, false).is_none() && name.to_ascii_lowercase().ends_with(".md"))
        .take(MAX_IMPORT_MEMORY_NOTES).count()
}

fn list_safe_skill_names(skills_dir: &Path) -> Vec<String> {
    sorted_dir_entries(skills_dir).into_iter()
        .filter(|(slug, dir)| is_real_dir(dir) && is_safe_segment(slug)
            && is_denylisted_name(slug, true).is_none() && is_real_file(&dir.join("SKILL.md")))
        .map(|(slug, _)| slug).take(MAX_IMPORT_SKILLS).collect()
}

fn read_allowlisted_file(path: &Path, rel_label: &str, skipped: &mut Vec<SkippedImportEntry>) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_reparse_point_or_symlink(path) { push_skipped(skipped, rel_label, "symlink or junction rejected"); return None; }
    if !meta.is_file() { return None; }
    if meta.len() > MAX_IMPORT_FILE_BYTES {
        push_skipped(skipped, rel_label, format!("file size {} bytes exceeds {MAX_IMPORT_FILE_BYTES}-byte limit", meta.len()));
        return None;
    }
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) => { push_skipped(skipped, rel_label, format!("unreadable file: {e}")); return None; }
    };
    if bytes.contains(&0) { push_skipped(skipped, rel_label, "binary NUL bytes rejected"); return None; }
    match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(_) => { push_skipped(skipped, rel_label, "non-UTF-8 file rejected"); None }
    }
}

fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty() && seg != "." && seg != ".." && !seg.starts_with('.') && seg.len() <= 100
        && !seg.ends_with(['.', ' '])
        && !seg.bytes().any(|b| b < 0x20 || matches!(b, b'\\' | b'/' | b':' | b'<' | b'>' | b'"' | b'|' | b'?' | b'*'))
        && !is_reserved_windows_name(seg.split('.').next().unwrap_or(seg))
}

fn extract_md_kv(line: &str, key: &str) -> Option<String> {
    let (cleaned, lower) = (line.trim(), line.trim().to_ascii_lowercase());
    for pat in [format!("**{key}:**"), format!("**{key}**:"), format!("__{key}:__"), format!("__{key}__:"), format!("{key}:")] {
        if lower.starts_with(&pat) {
            let val = clean_identity_value(cleaned[pat.len()..].trim());
            if !val.is_empty() { return Some(val); }
        }
    }
    None
}

fn clean_identity_value(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches(['*', '_', '`', '"', '\'']).trim();
    if trimmed.is_empty() || (trimmed.starts_with('(') && trimmed.ends_with(')'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || trimmed.eq_ignore_ascii_case("tbd") || trimmed.eq_ignore_ascii_case("none")
    { String::new() } else { trimmed.to_string() }
}

fn extract_markdown_h1(content: &str) -> Option<String> {
    content.lines().find_map(|l| {
        let clean = l.trim().strip_prefix("# ")?.trim();
        (!clean.is_empty() && !clean.eq_ignore_ascii_case("soul")).then(|| clean.to_string())
    })
}

fn title_from_slug(raw: &str) -> String {
    let cleaned = raw.trim().trim_start_matches('.');
    if cleaned.is_empty() { return "Imported Bot".into(); }
    cleaned.split(['-', '_', ' ']).filter(|p| !p.is_empty()).map(|part| {
        let mut chars = part.chars();
        chars.next().map(|c| format!("{}{}", c.to_uppercase(), chars.as_str())).unwrap_or_default()
    }).collect::<Vec<_>>().join(" ")
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_test_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "mt-import-sources-test-{}-{}-{seq}",
            label,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parse_identity_markdown_extracts_name_and_role_and_skips_placeholders() {
        let md = "\
# IDENTITY.md
- **Name:** Atlas
- **Creature:** Release Steward
- **Vibe:** Calm and methodical
";
        let parsed = parse_identity_markdown(md);
        assert_eq!(parsed.name.as_deref(), Some("Atlas"));
        assert_eq!(parsed.role.as_deref(), Some("Release Steward"));

        let placeholder = "\
- **Name:** _(pick something you like)_
- **Role:** [TBD]
";
        let parsed_empty = parse_identity_markdown(placeholder);
        assert_eq!(parsed_empty.name, None);
        assert_eq!(parsed_empty.role, None);
    }

    #[test]
    fn discover_openclaw_finds_state_dir_workspace_agents_and_legacy_dotfiles() {
        let root = temp_test_dir("openclaw");
        let fake_home = root.join("home");
        let state_override = root.join("custom-openclaw");

        // 1. Custom OPENCLAW_STATE_DIR default workspace + workspace-<agent>
        let ws_default = state_override.join("workspace");
        fs::create_dir_all(&ws_default).unwrap();
        fs::write(
            ws_default.join("IDENTITY.md"),
            "- **Name:** Claw Main\n- **Role:** Engineering Assistant\n",
        )
        .unwrap();
        fs::write(ws_default.join("SOUL.md"), "# Claw Main\n\nHelpful.\n").unwrap();

        let ws_ops = state_override.join("workspace-ops");
        fs::create_dir_all(&ws_ops).unwrap();
        fs::write(ws_ops.join("SOUL.md"), "# Ops Watcher\n\nMonitors alerts.\n").unwrap();

        // 2. Legacy `~/.clawdbot/agents/reviewer`
        let legacy_agent = fake_home.join(".clawdbot").join("agents").join("reviewer");
        fs::create_dir_all(&legacy_agent).unwrap();
        fs::write(
            legacy_agent.join("IDENTITY.md"),
            "- **Name**: Legacy Reviewer\n",
        )
        .unwrap();
        fs::write(legacy_agent.join("SOUL.md"), "Reviews code.\n").unwrap();

        // 3. Legacy `~/.moltbot/workspace`
        let molt_ws = fake_home.join(".moltbot").join("workspace");
        fs::create_dir_all(&molt_ws).unwrap();
        fs::write(molt_ws.join("SOUL.md"), "# Molt Helper\n").unwrap();

        let found = discover_openclaw_in(Some(&state_override), Some(&fake_home));
        let names: Vec<&str> = found.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Claw Main", "Ops Watcher", "Legacy Reviewer", "Molt Helper"]
        );
        assert_eq!(found[0].role.as_deref(), Some("Engineering Assistant"));
        assert!(found.iter().all(|b| b.app == ExternalBotApp::OpenClaw));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discover_hermes_finds_root_and_profiles_without_reading_config_yaml() {
        let root = temp_test_dir("hermes");
        let hermes_home = root.join("hermes-home");

        // Default Hermes profile with SOUL.md + secret-bearing config.yaml
        fs::create_dir_all(&hermes_home).unwrap();
        fs::write(hermes_home.join("SOUL.md"), "# Hermes Prime\n\nDefault persona.\n").unwrap();
        fs::write(
            hermes_home.join("config.yaml"),
            "openai_api_key: sk-proj-SECRET_NEVER_READ_1234567890\n",
        )
        .unwrap();

        // Sub-profile recognized even if only config.yaml exists (no SOUL.md yet)
        let prof_research = hermes_home.join("profiles").join("researcher");
        fs::create_dir_all(&prof_research).unwrap();
        fs::write(prof_research.join("config.yaml"), "token: ghp_1234567890abcdefghij\n").unwrap();

        // Sub-profile with SOUL.md + skill
        let prof_coder = hermes_home.join("profiles").join("coder");
        fs::create_dir_all(prof_coder.join("skills").join("tdd")).unwrap();
        fs::write(prof_coder.join("SOUL.md"), "# Coder Bot\n\nWrites tests first.\n").unwrap();
        fs::write(
            prof_coder.join("skills").join("tdd").join("SKILL.md"),
            "# TDD Skill\n",
        )
        .unwrap();

        let found = discover_hermes_in(Some(&hermes_home), None);
        let names: Vec<&str> = found.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, vec!["Hermes Prime", "Coder Bot", "Researcher"]);
        assert_eq!(found[1].skill_names, vec!["tdd".to_string()]);
        assert!(found.iter().all(|b| b.app == ExternalBotApp::Hermes));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn build_import_plan_extracts_allowlist_and_skips_100_percent_of_sensitive_files() {
        let root = temp_test_dir("allowlist");
        let bot_dir = root.join("openclaw-bot");
        fs::create_dir_all(bot_dir.join("memory")).unwrap();
        fs::create_dir_all(bot_dir.join("skills").join("review")).unwrap();
        fs::create_dir_all(bot_dir.join("sessions")).unwrap();

        // Allowlisted files
        fs::write(
            bot_dir.join("IDENTITY.md"),
            "- **Name:** Sentinel\n- **Role:** Security Auditor\n",
        )
        .unwrap();
        fs::write(bot_dir.join("SOUL.md"), "# Sentinel\n\nAudit carefully.\n").unwrap();
        fs::write(bot_dir.join("MEMORY.md"), "# Memory\n\nTrack releases.\n").unwrap();
        fs::write(
            bot_dir.join("memory").join("architecture.md"),
            "Pure local storage.\n",
        )
        .unwrap();
        fs::write(
            bot_dir.join("skills").join("review").join("SKILL.md"),
            "# Review Skill\n\nCheck diffs.\n",
        )
        .unwrap();

        // Sensitive / denylisted files that MUST NEVER be imported
        fs::write(bot_dir.join(".env"), "OPENAI_API_KEY=sk-proj-1234567890abcdef1234\n").unwrap();
        fs::write(bot_dir.join(".env.local"), "SECRET=abc\n").unwrap();
        fs::write(bot_dir.join("credentials.json"), r#"{"token":"ghp_abc"}"#).unwrap();
        fs::write(bot_dir.join("auth-profiles.json"), r#"{"auth":"secret"}"#).unwrap();
        fs::write(bot_dir.join("config.yaml"), "api_key: supersecret\n").unwrap();
        fs::write(bot_dir.join("private.pem"), "-----BEGIN RSA PRIVATE KEY-----\n").unwrap();
        fs::write(bot_dir.join("state.sqlite"), b"SQLite format 3\0").unwrap();
        fs::write(bot_dir.join("state.sqlite-wal"), b"wal").unwrap();
        fs::write(bot_dir.join("history.db"), b"db").unwrap();
        fs::write(bot_dir.join("debug.log"), "trace").unwrap();
        fs::write(bot_dir.join("sessions").join("chat1.jsonl"), "{}\n").unwrap();
        // Even inside memory/, denylist double-insurance blocks secret/token/key filenames!
        fs::write(
            bot_dir.join("memory").join("api-keys.md"),
            "sk-1234567890abcdefghij1234567890\n",
        )
        .unwrap();
        fs::write(bot_dir.join("memory").join("my-secret.md"), "secret stuff\n").unwrap();
        // Oversized (>256 KB) memory note must be skipped.
        let huge = "x".repeat((MAX_IMPORT_FILE_BYTES + 1024) as usize);
        fs::write(bot_dir.join("memory").join("too-big.md"), huge).unwrap();

        let plan = build_external_import_plan(ExternalBotApp::OpenClaw, &bot_dir)
            .expect("import plan should succeed");

        assert_eq!(plan.name, "Sentinel");
        assert_eq!(plan.role, "Security Auditor");
        assert!(plan.soul_markdown.contains("Imported IDENTITY.md"));
        assert!(plan.soul_markdown.contains("Sentinel"));
        assert!(plan.soul_markdown.contains("Audit carefully."));
        assert_eq!(
            plan.memory_markdown.as_deref(),
            Some("# Memory\n\nTrack releases.\n")
        );
        assert_eq!(
            plan.memory_notes,
            vec![("architecture.md".to_string(), "Pure local storage.\n".to_string())]
        );
        assert_eq!(plan.skills.len(), 1);
        assert_eq!(plan.skills[0].slug, "review");
        assert_eq!(plan.skills[0].skill_markdown, "# Review Skill\n\nCheck diffs.\n");
        assert_eq!(plan.origin.app, ExternalBotApp::OpenClaw);

        // Verify ALL sensitive files were recorded in `skipped` and none leaked into plan text.
        let skipped_paths: HashSet<&str> =
            plan.skipped.iter().map(|s| s.relative_path.as_str()).collect();
        for must_skip in [
            ".env",
            ".env.local",
            "credentials.json",
            "auth-profiles.json",
            "config.yaml",
            "private.pem",
            "state.sqlite",
            "state.sqlite-wal",
            "history.db",
            "debug.log",
            "sessions",
            "memory/api-keys.md",
            "memory/my-secret.md",
            "memory/too-big.md",
        ] {
            assert!(
                skipped_paths.contains(must_skip),
                "expected '{must_skip}' in skipped list, got {skipped_paths:?}"
            );
        }

        let serialized = serde_json::to_string(&plan).unwrap();
        assert!(!serialized.contains("sk-proj-"));
        assert!(!serialized.contains("supersecret"));
        assert!(!serialized.contains("RSA PRIVATE KEY"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn is_denylisted_name_blocks_all_required_patterns() {
        assert!(is_denylisted_name(".env", false).is_some());
        assert!(is_denylisted_name(".env.production", false).is_some());
        assert!(is_denylisted_name("my_secret.txt", false).is_some());
        assert!(is_denylisted_name("oauth_token.json", false).is_some());
        assert!(is_denylisted_name("master.key", false).is_some());
        assert!(is_denylisted_name("id_rsa.pem", false).is_some());
        assert!(is_denylisted_name("bots.sqlite", false).is_some());
        assert!(is_denylisted_name("bots.sqlite-shm", false).is_some());
        assert!(is_denylisted_name("store.db", false).is_some());
        assert!(is_denylisted_name("sessions", true).is_some());
        assert!(is_denylisted_name("auth.json", false).is_some());
        assert!(is_denylisted_name("credentials.json", false).is_some());
        assert!(is_denylisted_name("config.yaml", false).is_some());
        assert!(is_denylisted_name("daemon.log", false).is_some());

        // Safe allowlisted names are NOT denylisted.
        assert!(is_denylisted_name("SOUL.md", false).is_none());
        assert!(is_denylisted_name("IDENTITY.md", false).is_none());
        assert!(is_denylisted_name("MEMORY.md", false).is_none());
        assert!(is_denylisted_name("SKILL.md", false).is_none());
        assert!(is_denylisted_name("architecture.md", false).is_none());
    }

    #[test]
    fn discover_openclaw_deduplicates_identical_state_dir_and_home_dot_openclaw() {
        let root = temp_test_dir("dedup");
        let fake_home = root.join("home");
        let openclaw_dir = fake_home.join(".openclaw");
        let ws = openclaw_dir.join("workspace");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("SOUL.md"), "# Shared Bot\n").unwrap();

        let found = discover_openclaw_in(Some(&openclaw_dir), Some(&fake_home));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Shared Bot");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discover_all_combines_openclaw_and_hermes_results() {
        let root = temp_test_dir("combined");
        let fake_home = root.join("home");
        let oc_ws = fake_home.join(".openclaw").join("workspace");
        fs::create_dir_all(&oc_ws).unwrap();
        fs::write(oc_ws.join("SOUL.md"), "# OC Bot\n").unwrap();

        let hermes_dir = fake_home.join(".hermes");
        fs::create_dir_all(&hermes_dir).unwrap();
        fs::write(hermes_dir.join("SOUL.md"), "# Hermes Bot\n").unwrap();

        let all = discover_all_external_bots_in(None, None, Some(&fake_home));
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].app, ExternalBotApp::OpenClaw);
        assert_eq!(all[1].app, ExternalBotApp::Hermes);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn build_import_plan_rejects_missing_or_non_directory_source() {
        let root = temp_test_dir("invalid-src");
        let missing = root.join("does-not-exist");
        assert!(build_external_import_plan(ExternalBotApp::OpenClaw, &missing).is_err());

        let file = root.join("SOUL.md");
        fs::write(&file, "# Not a dir").unwrap();
        assert!(build_external_import_plan(ExternalBotApp::Hermes, &file).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_identity_into_soul_handles_all_combinations() {
        let both = merge_identity_into_soul(Some("- **Name:** Nova"), Some("# Nova\n\nHi"));
        assert!(both.starts_with("<!-- Imported IDENTITY.md -->\n- **Name:** Nova"));
        assert!(both.contains("---\n\n# Nova\n\nHi"));

        assert_eq!(
            merge_identity_into_soul(Some("- **Name:** OnlyId"), None),
            "- **Name:** OnlyId\n"
        );
        assert_eq!(
            merge_identity_into_soul(None, Some("# OnlySoul")),
            "# OnlySoul\n"
        );
        assert_eq!(merge_identity_into_soul(Some("   "), Some("")), "");
    }

    #[test]
    fn default_host_discovery_and_env_helpers_are_read_only_and_never_panic() {
        assert!(env_path_nonempty("MT_TEST_DEFINITELY_UNSET_ENV_VAR_99999").is_none());
        let _home = user_home_dir();
        let oc = discover_openclaw();
        let hm = discover_hermes();
        let all = discover_all_external_bots();
        assert_eq!(all.len(), oc.len() + hm.len());
    }
}
