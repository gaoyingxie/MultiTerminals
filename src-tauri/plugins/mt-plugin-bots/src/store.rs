//! On-disk persistence and per-bot home directory management (`<data_dir>/bots/`).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use mt_host::json_store::{set_aside_corrupt, JsonStore};
use serde::de::DeserializeOwned;
use serde::Serialize;

use super::types::{
    BotAutomation, BotAutomationRun, BotAutomationsFile, BotHandoffsFile, BotItemsFile,
    BotMemoryNote, BotProfileFiles, BotRecord, BotRegistryFile, BotStarterSkill, BotTriggersFile,
    BOTS_STORE_VERSION,
};

pub use mt_host::fs_atomic::atomic_write;

const REGISTRY_FILE: &str = "registry.json";
const ITEMS_FILE: &str = "items.json";
const AUTOMATIONS_FILE: &str = "automations.json";
const HANDOFFS_FILE: &str = "handoffs.json";
const TRIGGERS_FILE: &str = "triggers.json";

pub(crate) const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

pub(crate) fn is_reserved_windows_name(name: &str) -> bool {
    RESERVED_WINDOWS_NAMES.contains(&name.to_ascii_lowercase().as_str())
}

pub(crate) fn file_mtime_ms(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub type StoreMigrationFn =
    fn(&mut serde_json::Map<String, serde_json::Value>, u32) -> Result<(), String>;

/// Per-record resilient collection decoded from a JSON array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResilientCollection<T> {
    pub items: Vec<T>,
    pub preserved_raw: Vec<serde_json::Value>,
}

impl<T> Default for ResilientCollection<T> {
    fn default() -> Self {
        Self { items: Vec::new(), preserved_raw: Vec::new() }
    }
}

impl<T> ResilientCollection<T> {
    #[allow(dead_code)]
    pub fn from_items(items: Vec<T>) -> Self {
        Self { items, preserved_raw: Vec::new() }
    }

    #[allow(dead_code)]
    pub fn with_preserved(items: Vec<T>, preserved_raw: Vec<serde_json::Value>) -> Self {
        Self { items, preserved_raw }
    }

    pub fn decode_array(raw: Vec<serde_json::Value>, label: &str, field: &str) -> Self
    where
        T: DeserializeOwned,
    {
        let mut items = Vec::with_capacity(raw.len());
        let mut preserved_raw = Vec::new();
        for (idx, val) in raw.into_iter().enumerate() {
            match T::deserialize(&val) {
                Ok(parsed) => items.push(parsed),
                Err(err) => {
                    mt_host::log::log(
                        "bots",
                        &format!("preserved unrecognized record in {label}.{field}[{idx}]"),
                        Some(&err.to_string()),
                    );
                    preserved_raw.push(val);
                }
            }
        }
        Self { items, preserved_raw }
    }

    #[allow(dead_code)]
    pub fn encode_array(&self) -> Result<Vec<serde_json::Value>, String>
    where
        T: Serialize,
    {
        encode_collection_slice(&self.items, &self.preserved_raw)
    }
}

pub(crate) fn encode_collection_slice<T: Serialize>(
    items: &[T],
    preserved_raw: &[serde_json::Value],
) -> Result<Vec<serde_json::Value>, String> {
    let mut out = Vec::with_capacity(items.len() + preserved_raw.len());
    for item in items {
        out.push(
            serde_json::to_value(item)
                .map_err(|e| format!("failed to serialize collection record: {e}"))?,
        );
    }
    out.extend(preserved_raw.iter().cloned());
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct BotStore {
    bots_dir: PathBuf,
}

impl BotStore {
    pub fn new(data_dir: &Path) -> Self { Self { bots_dir: data_dir.join("bots") } }
    pub fn bots_dir(&self) -> &Path { &self.bots_dir }
    pub fn registry_path(&self) -> PathBuf { self.bots_dir.join(REGISTRY_FILE) }
    pub fn items_path(&self) -> PathBuf { self.bots_dir.join(ITEMS_FILE) }
    pub fn automations_path(&self) -> PathBuf { self.bots_dir.join(AUTOMATIONS_FILE) }
    pub fn triggers_path(&self) -> PathBuf { self.bots_dir.join(TRIGGERS_FILE) }
    #[allow(dead_code)]
    pub fn handoffs_path(&self) -> PathBuf { self.bots_dir.join(HANDOFFS_FILE) }

    pub fn load_registry(&self) -> BotRegistryFile {
        load_single_array(&self.registry_path(), REGISTRY_FILE, "bots")
            .map(|(version, c, extra)| BotRegistryFile {
                version, bots: c.items, preserved_bots: c.preserved_raw, extra,
            })
            .unwrap_or_default()
    }

    pub fn save_registry(&self, data: &BotRegistryFile) -> Result<(), String> {
        save_single_array(&self.registry_path(), data.version, &data.extra, "bots", &data.bots, &data.preserved_bots)
    }

    pub fn load_items(&self) -> BotItemsFile {
        load_single_array(&self.items_path(), ITEMS_FILE, "items")
            .map(|(version, c, extra)| BotItemsFile {
                version, items: c.items, preserved_items: c.preserved_raw, extra,
            })
            .unwrap_or_default()
    }

    pub fn save_items(&self, data: &BotItemsFile) -> Result<(), String> {
        save_single_array(&self.items_path(), data.version, &data.extra, "items", &data.items, &data.preserved_items)
    }

    pub fn load_automations(&self) -> BotAutomationsFile {
        let Some(mut obj) = load_resilient_object(
            &self.automations_path(), AUTOMATIONS_FILE, BOTS_STORE_VERSION, Some(migrate_store_noop),
        ) else {
            return BotAutomationsFile::default();
        };
        let automations = take_resilient_array::<BotAutomation>(&mut obj.map, "automations", AUTOMATIONS_FILE);
        let runs = take_resilient_array::<BotAutomationRun>(&mut obj.map, "runs", AUTOMATIONS_FILE);
        BotAutomationsFile {
            version: obj.version,
            automations: automations.items,
            runs: runs.items,
            preserved_automations: automations.preserved_raw,
            preserved_runs: runs.preserved_raw,
            extra: obj.map,
        }
    }

    pub fn save_automations(&self, data: &BotAutomationsFile) -> Result<(), String> {
        let automations = encode_collection_slice(&data.automations, &data.preserved_automations)?;
        let runs = encode_collection_slice(&data.runs, &data.preserved_runs)?;
        save_resilient_object(
            &self.automations_path(), data.version, &data.extra, &[("automations", automations), ("runs", runs)],
        )
    }

    pub fn load_triggers(&self) -> BotTriggersFile {
        load_single_array(&self.triggers_path(), TRIGGERS_FILE, "triggers")
            .map(|(version, c, extra)| BotTriggersFile {
                version, triggers: c.items, preserved_triggers: c.preserved_raw, extra,
            })
            .unwrap_or_default()
    }

    pub fn save_triggers(&self, data: &BotTriggersFile) -> Result<(), String> {
        save_single_array(&self.triggers_path(), data.version, &data.extra, "triggers", &data.triggers, &data.preserved_triggers)
    }

    #[allow(dead_code)]
    pub fn load_handoffs(&self) -> BotHandoffsFile { load_handoffs_from(&self.handoffs_path()) }
    #[allow(dead_code)]
    pub fn save_handoffs(&self, data: &BotHandoffsFile) -> Result<(), String> { save_handoffs_to(&self.handoffs_path(), data) }
}

pub(crate) fn load_handoffs_from(path: &Path) -> BotHandoffsFile {
    load_single_array(path, HANDOFFS_FILE, "handoffs")
        .map(|(version, c, extra)| BotHandoffsFile {
            version, handoffs: c.items, preserved_handoffs: c.preserved_raw, extra,
        })
        .unwrap_or_default()
}

pub(crate) fn save_handoffs_to(path: &Path, data: &BotHandoffsFile) -> Result<(), String> {
    save_single_array(path, data.version, &data.extra, "handoffs", &data.handoffs, &data.preserved_handoffs)
}

fn load_single_array<T: DeserializeOwned>(
    path: &Path,
    label: &str,
    field: &str,
) -> Option<(u32, ResilientCollection<T>, serde_json::Map<String, serde_json::Value>)> {
    let mut obj = load_resilient_object(path, label, BOTS_STORE_VERSION, Some(migrate_store_noop))?;
    let collection = take_resilient_array::<T>(&mut obj.map, field, label);
    Some((obj.version, collection, obj.map))
}

fn save_single_array<T: Serialize>(
    path: &Path,
    version: u32,
    extra: &serde_json::Map<String, serde_json::Value>,
    field: &str,
    items: &[T],
    preserved: &[serde_json::Value],
) -> Result<(), String> {
    let encoded = encode_collection_slice(items, preserved)?;
    save_resilient_object(path, version, extra, &[(field, encoded)])
}

fn migrate_store_noop(
    _map: &mut serde_json::Map<String, serde_json::Value>,
    _from_version: u32,
) -> Result<(), String> {
    Ok(())
}

pub(crate) fn save_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    JsonStore::new(path, "bots").save(value)
}

pub struct LoadedStoreObject {
    pub version: u32,
    pub map: serde_json::Map<String, serde_json::Value>,
}

pub fn load_resilient_object(
    path: &Path,
    label: &str,
    target_version: u32,
    migrate: Option<StoreMigrationFn>,
) -> Option<LoadedStoreObject> {
    if !path.exists() {
        return None;
    }
    let raw = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            mt_host::log::log("bots", &format!("failed to read {label}, falling back to empty store"), Some(&err.to_string()));
            return None;
        }
    };
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let value = match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(parsed) => parsed,
        Err(err) => {
            quarantine_corrupt(path, label, &err.to_string());
            return None;
        }
    };
    let mut map = match value {
        serde_json::Value::Object(map) => map,
        _ => {
            quarantine_corrupt(path, label, "root JSON value is not an object");
            return None;
        }
    };
    let mut version = match map.remove("version") {
        None => target_version,
        Some(v) => v.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or_else(|| {
            mt_host::log::log("bots", &format!("invalid version field in {label}, assuming v{target_version}"), Some(&v.to_string()));
            target_version
        }),
    };
    if version < target_version {
        let old = version;
        match write_version_backup(path, old, raw.as_bytes()) {
            Ok(bak) => match migrate.map(|f| f(&mut map, old)) {
                Some(Ok(())) | None => {
                    version = target_version;
                    if migrate.is_some() {
                        mt_host::log::log("bots", &format!("migrated {label} schema v{old} -> v{target_version}"), Some(&format!("backup: {}", bak.display())));
                    }
                }
                Some(Err(err)) => mt_host::log::log("bots", &format!("failed to migrate {label} schema v{old} -> v{target_version}; loading best-effort"), Some(&err)),
            },
            Err(err) => mt_host::log::log("bots", &format!("failed to write v{old} backup for {label}; skipping migration"), Some(&err)),
        }
    } else if version > target_version {
        mt_host::log::log("bots", &format!("{label} uses newer schema v{version} (current v{target_version}); preserving unknown fields/records"), None);
    }
    Some(LoadedStoreObject { version, map })
}

fn quarantine_corrupt(path: &Path, label: &str, err: &str) {
    let detail = match set_aside_corrupt(path, "bots") {
        Some(kept) => format!("{err} (kept as {})", kept.display()),
        None => err.to_string(),
    };
    mt_host::log::log("bots", &format!("corrupt {label}, falling back to empty store"), Some(&detail));
}

pub(crate) fn take_resilient_array<T: DeserializeOwned>(
    map: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
    label: &str,
) -> ResilientCollection<T> {
    match map.remove(field) {
        None | Some(serde_json::Value::Null) => ResilientCollection::default(),
        Some(serde_json::Value::Array(arr)) => ResilientCollection::decode_array(arr, label, field),
        Some(other) => {
            mt_host::log::log("bots", &format!("unexpected non-array field {label}.{field}, ignoring"), Some(&other.to_string()));
            ResilientCollection::default()
        }
    }
}

pub(crate) fn save_resilient_object(
    path: &Path,
    version: u32,
    extra: &serde_json::Map<String, serde_json::Value>,
    arrays: &[(&str, Vec<serde_json::Value>)],
) -> Result<(), String> {
    let mut map = extra.clone();
    map.insert("version".to_string(), serde_json::Value::from(version));
    for (key, values) in arrays {
        map.insert((*key).to_string(), serde_json::Value::Array(values.clone()));
    }
    save_json_atomic(path, &serde_json::Value::Object(map))
}

fn write_version_backup(path: &Path, old_version: u32, raw_bytes: &[u8]) -> Result<PathBuf, String> {
    let bak = PathBuf::from(format!("{}.v{old_version}.bak", path.display()));
    if !bak.exists() {
        atomic_write(&bak, raw_bytes)?;
    }
    Ok(bak)
}

pub fn slugify_folder(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let mut slug = slug.trim_matches('-').to_string();
    if slug.len() > 48 {
        slug.truncate(48);
        slug = slug.trim_end_matches('-').to_string();
    }
    if slug.is_empty() {
        slug = "bot".into();
    }
    if is_reserved_windows_name(&slug) {
        slug = format!("bot-{slug}");
    }
    slug
}

pub fn unique_folder_slug(bots_dir: &Path, existing_folders: &[String], name: &str) -> String {
    let base = slugify_folder(name);
    let is_taken = |candidate: &str| {
        existing_folders.iter().any(|f| f.eq_ignore_ascii_case(candidate))
            || bots_dir.join(candidate).exists()
    };
    if !is_taken(&base) {
        return base;
    }
    for suffix in 2u32.. {
        let candidate = format!("{base}-{suffix}");
        if !is_taken(&candidate) {
            return candidate;
        }
    }
    unreachable!("u32 suffix space exhausted")
}

fn bot_metadata_json(bot: &BotRecord) -> serde_json::Value {
    serde_json::json!({
        "id": bot.id, "name": bot.name, "folder": bot.folder,
        "role": bot.role, "createdAt": bot.created_at,
    })
}

pub fn ensure_bot_home(home_dir: &Path, bot: &BotRecord, soul: &str, memory: &str) -> Result<(), String> {
    fs::create_dir_all(home_dir).map_err(|e| format!("failed to create bot home {}: {e}", home_dir.display()))?;
    fs::create_dir_all(home_dir.join("memory")).map_err(|e| format!("failed to create bot memory dir: {e}"))?;
    fs::create_dir_all(home_dir.join("scripts")).map_err(|e| format!("failed to create bot scripts dir: {e}"))?;
    save_json_atomic(&home_dir.join("bot.json"), &bot_metadata_json(bot))?;

    let instructions = build_agent_instructions(bot);
    for (file, body) in [
        ("SOUL.md", soul),
        ("MEMORY.md", memory),
        ("AGENTS.md", instructions.as_str()),
        ("CLAUDE.md", instructions.as_str()),
    ] {
        let target = home_dir.join(file);
        if !target.exists() {
            atomic_write(&target, body.as_bytes())?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotLocalSkillInfo {
    pub name: String,
    pub description: Option<String>,
    pub rel_path: String,
}

pub fn validate_skill_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err(format!("invalid skill name length: '{name}'"));
    }
    if name.starts_with('.') || name.starts_with('-') {
        return Err(format!("skill name cannot start with '.' or '-': '{name}'"));
    }
    if !name.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '-' | '_')) {
        return Err(format!("skill name must contain only lowercase ASCII letters, digits, '-' or '_': '{name}'"));
    }
    if is_reserved_windows_name(name) {
        return Err(format!("reserved Windows device name not allowed for skill: '{name}'"));
    }
    Ok(())
}

pub fn write_starter_skills(home_dir: &Path, skills: &[BotStarterSkill]) -> Result<usize, String> {
    if skills.is_empty() {
        return Ok(0);
    }
    let skills_root = home_dir.join("skills");
    fs::create_dir_all(&skills_root)
        .map_err(|e| format!("failed to create bot skills dir {}: {e}", skills_root.display()))?;
    let mut written = 0usize;
    for skill in skills {
        validate_skill_name(&skill.name)?;
        let skill_dir = skills_root.join(&skill.name);
        fs::create_dir_all(&skill_dir)
            .map_err(|e| format!("failed to create starter skill dir {}: {e}", skill_dir.display()))?;
        let skill_file = skill_dir.join("SKILL.md");
        if !skill_file.exists() {
            atomic_write(&skill_file, skill.content.as_bytes())?;
            written += 1;
        }
    }
    Ok(written)
}

pub fn list_bot_local_skills(home_dir: &Path) -> Vec<BotLocalSkillInfo> {
    let Ok(entries) = fs::read_dir(home_dir.join("skills")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
        let skill_file = path.join("SKILL.md");
        let Ok(fmeta) = fs::symlink_metadata(&skill_file) else { continue };
        if !fmeta.is_file() || fmeta.file_type().is_symlink() {
            continue;
        }
        let description = fs::read_to_string(&skill_file)
            .ok()
            .and_then(|raw| extract_skill_frontmatter_description(&raw));
        out.push(BotLocalSkillInfo { rel_path: format!("skills/{name}/SKILL.md"), name, description });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn extract_skill_frontmatter_description(raw: &str) -> Option<String> {
    let mut lines = raw.strip_prefix('\u{feff}').unwrap_or(raw).lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        let t = line.trim();
        if t == "---" {
            break;
        }
        if let Some(rest) = t.strip_prefix("description:") {
            let val = rest.trim().trim_matches('"').trim_matches('\'').trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

pub fn sync_bot_metadata(bot: &BotRecord) -> Result<(), String> {
    let home_dir = Path::new(&bot.home_path);
    if !home_dir.exists() {
        return Ok(());
    }
    save_json_atomic(&home_dir.join("bot.json"), &bot_metadata_json(bot))
}

fn build_agent_instructions(bot: &BotRecord) -> String {
    format!(
        "# {name} — Bot Workspace Instructions\n\n\
         This directory is the persistent home of the MultiTerminals Bot **{name}** (`{id}`).\n\n\
         - `SOUL.md` defines your persona, scope, and working principles.\n\
         - `MEMORY.md` holds curated long-term memory across conversations.\n\
         - `memory/*.md` stores dated logs and research notes.\n\
         - `scripts/` holds helper scripts you maintain.\n\
         - `skills/` holds bot-local starter and custom skills (`skills/<name>/SKILL.md`).\n\n\
         Use `$MT_BOT_CMD` (backed by `mt-bot.mjs`) to manage work items, ask the owner\n\
         questions (`needs_you`), update memory, and inspect scheduled automations.\n",
        name = bot.name, id = bot.id,
    )
}

pub fn validate_profile_rel_path(rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() {
        return Err("profile path cannot be empty".into());
    }
    if rel.contains('\0') || rel.contains('\\') || rel.contains(':') || rel.contains("..") || rel.starts_with('/') {
        return Err(format!("invalid profile path: '{rel}'"));
    }
    if rel == "SOUL.md" || rel == "MEMORY.md" {
        return Ok(PathBuf::from(rel));
    }
    if let Some(name) = rel.strip_prefix("memory/") {
        validate_memory_note_filename(name)?;
        return Ok(PathBuf::from("memory").join(name));
    }
    Err(format!("profile path must be SOUL.md, MEMORY.md, or memory/<name>.md (got '{rel}')"))
}

fn validate_memory_note_filename(name: &str) -> Result<(), String> {
    if name.is_empty() || name == ".md" || name.starts_with('.') || !name.ends_with(".md")
        || name.contains('/') || name.contains('\\') || name.contains("..") || name.len() > 128
    {
        return Err(format!("invalid memory note filename: '{name}'"));
    }
    if let Some(ch) = name.chars().find(|ch| ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')) {
        return Err(format!("invalid character '{ch}' in memory note filename '{name}'"));
    }
    let stem = name.trim_end_matches(".md");
    if stem.is_empty() || is_reserved_windows_name(stem) {
        return Err(format!("reserved or empty memory note filename: '{name}'"));
    }
    Ok(())
}

pub fn normalize_memory_note_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("memory note name cannot be empty".into());
    }
    if trimmed.contains('\\') || trimmed.contains(':') || trimmed.contains("..") || trimmed.contains('\0') {
        return Err(format!("invalid memory note name: '{raw}'"));
    }
    let bare = trimmed.strip_prefix("memory/").unwrap_or(trimmed);
    let rel = if bare.ends_with(".md") { format!("memory/{bare}") } else { format!("memory/{bare}.md") };
    validate_profile_rel_path(&rel)?;
    Ok(rel)
}

pub fn read_profile_files(bot: &BotRecord) -> Result<BotProfileFiles, String> {
    let home = Path::new(&bot.home_path);
    Ok(BotProfileFiles {
        bot_id: bot.id.clone(),
        home_path: bot.home_path.clone(),
        soul: read_optional_utf8(&home.join("SOUL.md"))?,
        memory: read_optional_utf8(&home.join("MEMORY.md"))?,
        memory_notes: list_memory_notes(&home.join("memory"))?,
    })
}

#[allow(dead_code)]
pub fn read_profile_file(bot: &BotRecord, rel_path: &str) -> Result<String, String> {
    read_optional_utf8(&Path::new(&bot.home_path).join(validate_profile_rel_path(rel_path)?))
}

pub fn write_profile_file(bot: &BotRecord, rel_path: &str, content: &str) -> Result<BotProfileFiles, String> {
    let full = Path::new(&bot.home_path).join(validate_profile_rel_path(rel_path)?);
    atomic_write(&full, content.as_bytes())?;
    read_profile_files(bot)
}

fn append_markdown_block(existing: &mut String, snippet: &str) {
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    if !existing.is_empty() && !existing.ends_with("\n\n") {
        existing.push('\n');
    }
    existing.push_str(snippet);
    existing.push('\n');
}

pub fn append_memory(bot: &BotRecord, text: &str) -> Result<BotProfileFiles, String> {
    let snippet = text.trim();
    if snippet.is_empty() {
        return Err("memory text cannot be empty".into());
    }
    let path = Path::new(&bot.home_path).join("MEMORY.md");
    let mut existing = read_optional_utf8(&path)?;
    append_markdown_block(&mut existing, snippet);
    atomic_write(&path, existing.as_bytes())?;
    read_profile_files(bot)
}

pub fn write_memory_note(bot: &BotRecord, name: &str, content: &str, append: bool) -> Result<BotProfileFiles, String> {
    let safe_rel = validate_profile_rel_path(&normalize_memory_note_path(name)?)?;
    let full = Path::new(&bot.home_path).join(safe_rel);
    let next = if append {
        let mut existing = read_optional_utf8(&full)?;
        append_markdown_block(&mut existing, content.trim());
        existing
    } else {
        content.to_string()
    };
    atomic_write(&full, next.as_bytes())?;
    read_profile_files(bot)
}

pub fn delete_bot_home(bots_dir: &Path, home_path: &Path) -> Result<(), String> {
    if !home_path.exists() {
        return Ok(());
    }
    let canon_root = fs::canonicalize(bots_dir).map_err(|e| format!("failed to resolve bots directory: {e}"))?;
    let canon_home = fs::canonicalize(home_path).map_err(|e| format!("failed to resolve bot home directory: {e}"))?;
    if canon_home == canon_root || !canon_home.starts_with(&canon_root) {
        return Err(format!("refusing to delete directory outside bots root: {}", home_path.display()));
    }
    if let Err(err) = super::skills_mount::unmount_bot_skills(&canon_home) {
        mt_host::log::log("bots", "unmount_bot_skills reported warnings during delete_bot_home", Some(&err));
    }
    super::skills_mount::safe_remove_dir_all_no_follow(&canon_home)
        .map_err(|e| format!("failed to delete bot home {}: {e}", canon_home.display()))
}

fn read_optional_utf8(path: &Path) -> Result<String, String> {
    if !path.exists() {
        return Ok(String::new());
    }
    fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))
}

fn list_memory_notes(memory_dir: &Path) -> Result<Vec<BotMemoryNote>, String> {
    if !memory_dir.exists() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(memory_dir).map_err(|e| format!("failed to read {}: {e}", memory_dir.display()))?;
    let mut notes = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if validate_memory_note_filename(&name).is_err() {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        notes.push(BotMemoryNote {
            path: format!("memory/{name}"),
            name,
            updated_at: file_mtime_ms(&meta),
            size: meta.len(),
        });
    }
    notes.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.name.cmp(&b.name)));
    Ok(notes)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{BotAccentColor, BotAgent, BotStatus};
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-store-test-{}-{}-{}",
            std::process::id(),
            label,
            seq
        ));
        fs::create_dir_all(&dir).unwrap();
        // Redirect app.log away from the developer's real %APPDATA%.
        std::env::set_var("MT_USER_DATA_DIR", &dir);
        dir
    }

    fn sample_bot(home_dir: &Path) -> BotRecord {
        BotRecord {
            id: "bot_test1".into(),
            name: "Code Reviewer".into(),
            folder: "code-reviewer".into(),
            home_path: home_dir.to_string_lossy().into_owned(),
            role: "Code Review".into(),
            avatar: "CR".into(),
            accent_color: BotAccentColor::Blue,
            status: BotStatus::Active,
            agent: BotAgent::Pi,
            provider: None,
            model: None,
            effort: None,
            permission: "acceptEdits".into(),
            linked_projects: Vec::new(),
            sessions: Vec::new(),
            active_session_id: None,
            main_session_id: None,
            auto_resume_on_limit: true,
            look_around: Default::default(),
            terminal_session_ids: Vec::new(),
            imported_from: None,
            disabled_skills: Vec::new(),
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_000_000,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn atomic_persistence_round_trips_and_overwrites() {
        let dir = temp_dir("atomic");
        let store = BotStore::new(&dir);
        let home = store.bots_dir().join("code-reviewer");
        let mut bot = sample_bot(&home);

        let reg = BotRegistryFile {
            version: 1,
            bots: vec![bot.clone()],
            ..Default::default()
        };
        store.save_registry(&reg).unwrap();
        let loaded = store.load_registry();
        assert_eq!(loaded, reg);

        // Overwrite existing file cleanly on Windows.
        bot.name = "Code Reviewer v2".into();
        let reg2 = BotRegistryFile {
            version: 1,
            bots: vec![bot],
            ..Default::default()
        };
        store.save_registry(&reg2).unwrap();
        assert_eq!(store.load_registry(), reg2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_json_falls_back_to_empty_store() {
        let dir = temp_dir("corrupt");
        let store = BotStore::new(&dir);
        fs::create_dir_all(store.bots_dir()).unwrap();
        fs::write(store.registry_path(), "{ not valid json").unwrap();
        fs::write(store.items_path(), "[[[").unwrap();
        fs::write(store.automations_path(), "garbage").unwrap();

        assert!(store.load_registry().bots.is_empty());
        assert!(store.load_items().items.is_empty());
        let autos = store.load_automations();
        assert!(autos.automations.is_empty());
        assert!(autos.runs.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn slugify_and_unique_folder_suffixes() {
        let dir = temp_dir("slug");
        assert_eq!(slugify_folder("Code Reviewer!!"), "code-reviewer");
        assert_eq!(slugify_folder("   "), "bot");
        assert_eq!(slugify_folder("CON"), "bot-con");

        let existing = vec!["code-reviewer".to_string()];
        assert_eq!(
            unique_folder_slug(&dir, &existing, "Code Reviewer"),
            "code-reviewer-2"
        );
        fs::create_dir_all(dir.join("code-reviewer-2")).unwrap();
        assert_eq!(
            unique_folder_slug(&dir, &existing, "Code Reviewer"),
            "code-reviewer-3"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn home_dir_scaffolding_and_profile_rw() {
        let dir = temp_dir("scaffold");
        let home = dir.join("bots").join("code-reviewer");
        let bot = sample_bot(&home);

        ensure_bot_home(&home, &bot, "# Soul", "# Memory").unwrap();
        assert!(home.join("bot.json").exists());
        assert!(home.join("SOUL.md").exists());
        assert!(home.join("MEMORY.md").exists());
        assert!(home.join("AGENTS.md").exists());
        assert!(home.join("CLAUDE.md").exists());
        assert!(home.join("memory").is_dir());
        assert!(home.join("scripts").is_dir());

        // Write a memory note and verify listing.
        let files = write_profile_file(&bot, "memory/2026-05-01.md", "note 1").unwrap();
        assert_eq!(files.soul, "# Soul");
        assert_eq!(files.memory, "# Memory");
        assert_eq!(files.memory_notes.len(), 1);
        assert_eq!(files.memory_notes[0].name, "2026-05-01.md");
        assert_eq!(files.memory_notes[0].path, "memory/2026-05-01.md");

        // Append to MEMORY.md.
        let files2 = append_memory(&bot, "- Always run cargo test").unwrap();
        assert!(files2.memory.contains("# Memory"));
        assert!(files2.memory.contains("- Always run cargo test"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_traversal_and_illegal_profile_paths_are_rejected() {
        for ok in ["SOUL.md", "MEMORY.md", "memory/2026-05-01.md", "memory/notes_1.md"] {
            assert!(
                validate_profile_rel_path(ok).is_ok(),
                "expected '{ok}' to be accepted"
            );
        }

        for bad in [
            "",
            "../SOUL.md",
            "memory/../SOUL.md",
            "memory/sub/note.md",
            "memory\\note.md",
            "/SOUL.md",
            "C:\\SOUL.md",
            "C:SOUL.md",
            "SOUL.md\0.txt",
            "AGENTS.md",
            "bot.json",
            "memory/.md",
            "memory/.hidden.md",
            "memory/note.txt",
            "memory/con.md",
            "memory/bad?name.md",
        ] {
            assert!(
                validate_profile_rel_path(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    fn list_bad_backups(dir: &Path, file_name: &str) -> Vec<PathBuf> {
        let prefix = format!("{file_name}.bad-");
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with(&prefix))
                    .unwrap_or(false)
            })
            .collect()
    }

    #[test]
    fn resilient_decode_preserves_unknown_enum_records_across_all_four_stores() {
        let dir = temp_dir("resilient-unknown-enum");
        let store = BotStore::new(&dir);
        fs::create_dir_all(store.bots_dir()).unwrap();

        // 1. registry.json: 1 valid bot + 1 future agent enum ("future_agent") + 1 bot with future session source ("group")
        let home = store.bots_dir().join("code-reviewer");
        let valid_bot = sample_bot(&home);
        let future_acp_bot = serde_json::json!({
            "id": "bot_future_acp",
            "name": "Gemini Reviewer",
            "folder": "gemini-reviewer",
            "homePath": "/tmp/gemini-reviewer",
            "role": "Review",
            "avatar": "GR",
            "accentColor": "blue",
            "status": "active",
            "agent": "future_agent",
            "agentPreset": "gemini",
            "permission": "acceptEdits",
            "createdAt": 1_700_000_000_000u64,
            "updatedAt": 1_700_000_000_000u64
        });
        let future_session_bot = serde_json::json!({
            "id": "bot_future_sess",
            "name": "Group Host",
            "folder": "group-host",
            "homePath": "/tmp/group-host",
            "role": "Host",
            "avatar": "GH",
            "accentColor": "teal",
            "status": "active",
            "agent": "pi",
            "permission": "acceptEdits",
            "sessions": [{
                "id": "bsess_future",
                "botId": "bot_future_sess",
                "title": "Team Room",
                "agent": "pi",
                "sessionId": "bgrp-1-bot_future_sess",
                "createdAt": 1_700_000_000_000u64,
                "updatedAt": 1_700_000_000_000u64,
                "source": "group"
            }],
            "createdAt": 1_700_000_000_000u64,
            "updatedAt": 1_700_000_000_000u64
        });
        let reg_payload = serde_json::json!({
            "version": 1,
            "bots": [serde_json::to_value(&valid_bot).unwrap(), future_acp_bot, future_session_bot]
        });
        fs::write(store.registry_path(), serde_json::to_string_pretty(&reg_payload).unwrap()).unwrap();

        let loaded_reg = store.load_registry();
        assert_eq!(loaded_reg.bots.len(), 1);
        assert_eq!(loaded_reg.bots[0].id, valid_bot.id);
        assert_eq!(loaded_reg.preserved_bots.len(), 2);
        assert!(list_bad_backups(store.bots_dir(), REGISTRY_FILE).is_empty());

        store.save_registry(&loaded_reg).unwrap();
        let saved_reg: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.registry_path()).unwrap()).unwrap();
        let saved_bots = saved_reg["bots"].as_array().unwrap();
        assert_eq!(saved_bots.len(), 3);
        assert!(saved_bots.contains(&future_acp_bot));
        assert!(saved_bots.contains(&future_session_bot));

        // 2. items.json: 1 valid item + 1 future status enum ("queued_remote")
        let valid_item = serde_json::json!({
            "id": "item_ok",
            "botId": "bot_test1",
            "title": "Valid item",
            "status": "working",
            "priority": "normal",
            "createdAt": 1000,
            "updatedAt": 1000
        });
        let future_item = serde_json::json!({
            "id": "item_future",
            "botId": "bot_test1",
            "title": "Future item",
            "status": "queued_remote",
            "priority": "high",
            "createdAt": 2000,
            "updatedAt": 2000,
            "futureFlag": true
        });
        fs::write(
            store.items_path(),
            serde_json::to_string_pretty(&serde_json::json!({
                "version": 1,
                "items": [valid_item, future_item]
            }))
            .unwrap(),
        )
        .unwrap();

        let loaded_items = store.load_items();
        assert_eq!(loaded_items.items.len(), 1);
        assert_eq!(loaded_items.items[0].id, "item_ok");
        assert_eq!(loaded_items.preserved_items, vec![future_item.clone()]);
        assert!(list_bad_backups(store.bots_dir(), ITEMS_FILE).is_empty());

        store.save_items(&loaded_items).unwrap();
        let saved_items: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.items_path()).unwrap()).unwrap();
        let arr = saved_items["items"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert!(arr.contains(&future_item));

        // 3. automations.json: 1 valid + 1 unknown kind ("look_around"), 1 valid run + 1 unknown trigger ("webhook")
        let valid_auto = serde_json::json!({
            "id": "auto_ok",
            "botId": "bot_test1",
            "title": "Daily check",
            "prompt": "Check repo",
            "kind": "standard",
            "enabled": true,
            "scheduleKind": "interval",
            "scheduleExpr": "1h",
            "createdAt": 1000,
            "updatedAt": 1000
        });
        let future_auto = serde_json::json!({
            "id": "auto_look",
            "botId": "bot_test1",
            "title": "Look around",
            "prompt": "Patrol",
            "kind": "look_around",
            "enabled": true,
            "scheduleKind": "interval",
            "scheduleExpr": "4h",
            "createdAt": 2000,
            "updatedAt": 2000
        });
        let valid_run = serde_json::json!({
            "id": "run_ok",
            "automationId": "auto_ok",
            "botId": "bot_test1",
            "trigger": "schedule",
            "status": "completed",
            "startedAt": 1000
        });
        let future_run = serde_json::json!({
            "id": "run_future",
            "automationId": "auto_look",
            "botId": "bot_test1",
            "trigger": "webhook",
            "status": "completed",
            "startedAt": 2000,
            "hasTranscript": true
        });
        fs::write(
            store.automations_path(),
            serde_json::to_string_pretty(&serde_json::json!({
                "version": 1,
                "automations": [valid_auto, future_auto],
                "runs": [valid_run, future_run]
            }))
            .unwrap(),
        )
        .unwrap();

        let loaded_autos = store.load_automations();
        assert_eq!(loaded_autos.automations.len(), 1);
        assert_eq!(loaded_autos.automations[0].id, "auto_ok");
        assert_eq!(loaded_autos.preserved_automations, vec![future_auto.clone()]);
        assert_eq!(loaded_autos.runs.len(), 1);
        assert_eq!(loaded_autos.runs[0].id, "run_ok");
        assert_eq!(loaded_autos.preserved_runs, vec![future_run.clone()]);
        assert!(list_bad_backups(store.bots_dir(), AUTOMATIONS_FILE).is_empty());

        store.save_automations(&loaded_autos).unwrap();
        let saved_autos: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.automations_path()).unwrap()).unwrap();
        assert_eq!(saved_autos["automations"].as_array().unwrap().len(), 2);
        assert!(saved_autos["automations"].as_array().unwrap().contains(&future_auto));
        assert_eq!(saved_autos["runs"].as_array().unwrap().len(), 2);
        assert!(saved_autos["runs"].as_array().unwrap().contains(&future_run));

        // 4. handoffs.json: 1 valid + 1 unknown kind ("broadcast")
        let valid_handoff = serde_json::json!({
            "id": "ho_ok",
            "fromBotId": "bot_a",
            "fromBotName": "Bot A",
            "toBotId": "bot_b",
            "toBotName": "Bot B",
            "kind": "handoff",
            "title": "Check PR",
            "message": "Please review",
            "priority": "normal",
            "createdAt": 1000
        });
        let future_handoff = serde_json::json!({
            "id": "ho_future",
            "fromBotId": "bot_a",
            "fromBotName": "Bot A",
            "toBotId": "grp_1",
            "toBotName": "Core Group",
            "kind": "broadcast",
            "title": "Group sync",
            "message": "Hello group",
            "priority": "high",
            "createdAt": 2000
        });
        fs::write(
            store.handoffs_path(),
            serde_json::to_string_pretty(&serde_json::json!({
                "version": 1,
                "handoffs": [valid_handoff, future_handoff]
            }))
            .unwrap(),
        )
        .unwrap();

        let loaded_handoffs = store.load_handoffs();
        assert_eq!(loaded_handoffs.handoffs.len(), 1);
        assert_eq!(loaded_handoffs.handoffs[0].id, "ho_ok");
        assert_eq!(loaded_handoffs.preserved_handoffs, vec![future_handoff.clone()]);
        assert!(list_bad_backups(store.bots_dir(), HANDOFFS_FILE).is_empty());

        store.save_handoffs(&loaded_handoffs).unwrap();
        let saved_handoffs: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.handoffs_path()).unwrap()).unwrap();
        assert_eq!(saved_handoffs["handoffs"].as_array().unwrap().len(), 2);
        assert!(saved_handoffs["handoffs"].as_array().unwrap().contains(&future_handoff));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_fields_round_trip_on_all_core_persisted_structs() {
        let dir = temp_dir("extra-fields");
        let store = BotStore::new(&dir);
        fs::create_dir_all(store.bots_dir()).unwrap();

        // BotRecord + nested BotSessionRecord with future unknown fields.
        let reg_json = serde_json::json!({
            "version": 1,
            "bots": [{
                "id": "bot_1",
                "name": "Reviewer",
                "folder": "reviewer",
                "homePath": "/tmp/reviewer",
                "role": "Review",
                "avatar": "RV",
                "accentColor": "blue",
                "status": "active",
                "agent": "pi",
                "permission": "acceptEdits",
                "sessions": [{
                    "id": "bsess_1",
                    "botId": "bot_1",
                    "title": "Main",
                    "agent": "pi",
                    "sessionId": "bsess_1",
                    "createdAt": 1000,
                    "updatedAt": 1000,
                    "source": "chat",
                    "pinned": true,
                    "threadMeta": { "hop": 2, "tags": ["p0"] }
                }],
                "createdAt": 1000,
                "updatedAt": 1000,
                "lookAround": { "enabled": true, "everyHours": 4 },
                "importedFrom": { "app": "openclaw", "sourcePath": "C:/oc" },
                "futureBadge": { "tier": "pro" }
            }]
        });
        fs::write(store.registry_path(), serde_json::to_string_pretty(&reg_json).unwrap()).unwrap();
        let reg = store.load_registry();
        assert_eq!(reg.bots.len(), 1);
        assert!(reg.bots[0].look_around.enabled);
        assert_eq!(reg.bots[0].look_around.every_hours, 4);
        assert_eq!(
            reg.bots[0].imported_from.as_ref().map(|o| o.app.as_str()),
            Some("openclaw")
        );
        assert_eq!(reg.bots[0].extra["futureBadge"]["tier"], "pro");
        assert_eq!(reg.bots[0].sessions[0].extra["pinned"], true);
        assert_eq!(reg.bots[0].sessions[0].extra["threadMeta"]["hop"], 2);
        store.save_registry(&reg).unwrap();
        let reg_rt: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.registry_path()).unwrap()).unwrap();
        assert_eq!(reg_rt["bots"][0]["lookAround"]["everyHours"], 4);
        assert_eq!(reg_rt["bots"][0]["importedFrom"]["app"], "openclaw");
        assert_eq!(reg_rt["bots"][0]["futureBadge"]["tier"], "pro");
        assert_eq!(reg_rt["bots"][0]["sessions"][0]["pinned"], true);
        assert_eq!(reg_rt["bots"][0]["sessions"][0]["threadMeta"]["tags"][0], "p0");

        // BotItem with future unknown fields.
        let items_json = serde_json::json!({
            "version": 1,
            "items": [{
                "id": "item_1",
                "botId": "bot_1",
                "title": "Fix bug",
                "status": "waiting",
                "priority": "high",
                "createdAt": 1000,
                "updatedAt": 1000,
                "links": [{ "kind": "worker", "ref": "w_42" }],
                "waitingReason": "usage_limit",
                "resumeAt": 1_800_000_000_000u64
            }]
        });
        fs::write(store.items_path(), serde_json::to_string_pretty(&items_json).unwrap()).unwrap();
        let items = store.load_items();
        assert_eq!(items.items[0].extra["waitingReason"], "usage_limit");
        assert_eq!(items.items[0].links[0].r#ref, "w_42");
        store.save_items(&items).unwrap();
        let items_rt: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.items_path()).unwrap()).unwrap();
        assert_eq!(items_rt["items"][0]["waitingReason"], "usage_limit");
        assert_eq!(items_rt["items"][0]["links"][0]["ref"], "w_42");
        assert_eq!(items_rt["items"][0]["resumeAt"], 1_800_000_000_000u64);

        // BotAutomation + BotAutomationRun with future unknown fields.
        let autos_json = serde_json::json!({
            "version": 1,
            "automations": [{
                "id": "auto_1",
                "botId": "bot_1",
                "title": "Nightly",
                "prompt": "Check",
                "enabled": true,
                "scheduleKind": "cron",
                "scheduleExpr": "0 2 * * *",
                "createdAt": 1000,
                "updatedAt": 1000,
                "readOnlyPolicy": "strict",
                "cooldownSecs": 3600
            }],
            "runs": [{
                "id": "run_1",
                "automationId": "auto_1",
                "botId": "bot_1",
                "trigger": "schedule",
                "status": "completed",
                "startedAt": 1000,
                "hasTranscript": true,
                "usage": { "inputTokens": 1200, "outputTokens": 340 }
            }]
        });
        fs::write(
            store.automations_path(),
            serde_json::to_string_pretty(&autos_json).unwrap(),
        )
        .unwrap();
        let autos = store.load_automations();
        assert_eq!(autos.automations[0].extra["readOnlyPolicy"], "strict");
        assert!(autos.runs[0].has_transcript);
        assert_eq!(autos.runs[0].extra["usage"]["inputTokens"], 1200);
        store.save_automations(&autos).unwrap();
        let autos_rt: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.automations_path()).unwrap()).unwrap();
        assert_eq!(autos_rt["automations"][0]["readOnlyPolicy"], "strict");
        assert_eq!(autos_rt["automations"][0]["cooldownSecs"], 3600);
        assert_eq!(autos_rt["runs"][0]["hasTranscript"], true);
        assert_eq!(autos_rt["runs"][0]["usage"]["outputTokens"], 340);

        // BotHandoffRecord with future unknown fields.
        let handoffs_json = serde_json::json!({
            "version": 1,
            "handoffs": [{
                "id": "ho_1",
                "fromBotId": "bot_1",
                "fromBotName": "Reviewer",
                "toBotId": "bot_2",
                "toBotName": "Tester",
                "kind": "handoff",
                "title": "Run tests",
                "message": "Please verify",
                "priority": "normal",
                "createdAt": 1000,
                "groupId": "grp_main",
                "hopCount": 1
            }]
        });
        fs::write(
            store.handoffs_path(),
            serde_json::to_string_pretty(&handoffs_json).unwrap(),
        )
        .unwrap();
        let handoffs = store.load_handoffs();
        assert_eq!(handoffs.handoffs[0].extra["groupId"], "grp_main");
        store.save_handoffs(&handoffs).unwrap();
        let handoffs_rt: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.handoffs_path()).unwrap()).unwrap();
        assert_eq!(handoffs_rt["handoffs"][0]["groupId"], "grp_main");
        assert_eq!(handoffs_rt["handoffs"][0]["hopCount"], 1);

        // Verify empty `extra` emits no spurious `"extra"` key on wire JSON.
        let plain_bot = sample_bot(&store.bots_dir().join("plain"));
        let plain_val = serde_json::to_value(&plain_bot).unwrap();
        assert!(plain_val.get("extra").is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_and_malformed_json_is_quarantined_to_bad_backup() {
        let dir = temp_dir("quarantine-corrupt");
        let store = BotStore::new(&dir);
        fs::create_dir_all(store.bots_dir()).unwrap();

        let trunc_reg = r#"{"version": 1, "bots": [{"id": "bot_cut""#;
        let bad_items = "not json at all";
        let array_autos = r#"[{"id": "not-an-object-root"}]"#;
        let trunc_handoffs = r#"{"version": 1, "handoffs": [{"#;

        fs::write(store.registry_path(), trunc_reg).unwrap();
        fs::write(store.items_path(), bad_items).unwrap();
        fs::write(store.automations_path(), array_autos).unwrap();
        fs::write(store.handoffs_path(), trunc_handoffs).unwrap();

        assert!(store.load_registry().bots.is_empty());
        assert!(store.load_items().items.is_empty());
        let autos = store.load_automations();
        assert!(autos.automations.is_empty() && autos.runs.is_empty());
        assert!(store.load_handoffs().handoffs.is_empty());

        // Each corrupt file was moved aside to `*.bad-*` with its original payload intact.
        for (file_name, expected_raw) in [
            (REGISTRY_FILE, trunc_reg),
            (ITEMS_FILE, bad_items),
            (AUTOMATIONS_FILE, array_autos),
            (HANDOFFS_FILE, trunc_handoffs),
        ] {
            let backups = list_bad_backups(store.bots_dir(), file_name);
            assert_eq!(backups.len(), 1, "expected 1 corrupt backup for {file_name}");
            assert_eq!(fs::read_to_string(&backups[0]).unwrap(), expected_raw);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema_migration_hook_writes_version_backup_and_preserves_higher_versions() {
        let dir = temp_dir("migration-hook");
        let store = BotStore::new(&dir);
        fs::create_dir_all(store.bots_dir()).unwrap();

        // 1. Old version (v0 < BOTS_STORE_VERSION=1) writes `*.v0.bak` before migrating.
        let home = store.bots_dir().join("code-reviewer");
        let v0_raw = serde_json::to_string_pretty(&serde_json::json!({
            "version": 0,
            "bots": [sample_bot(&home)]
        }))
        .unwrap();
        fs::write(store.registry_path(), &v0_raw).unwrap();

        let loaded = store.load_registry();
        assert_eq!(loaded.version, BOTS_STORE_VERSION);
        assert_eq!(loaded.bots.len(), 1);
        let v0_bak = PathBuf::from(format!("{}.v0.bak", store.registry_path().display()));
        assert!(v0_bak.exists(), "expected v0 backup at {}", v0_bak.display());
        assert_eq!(fs::read_to_string(&v0_bak).unwrap(), v0_raw);

        // 2. Explicit v1 -> v2 migration hook transforms fields and writes `*.v1.bak` without overwriting it.
        fn migrate_v1_to_v2(
            map: &mut serde_json::Map<String, serde_json::Value>,
            from_version: u32,
        ) -> Result<(), String> {
            assert_eq!(from_version, 1);
            map.insert("migratedFrom".into(), serde_json::Value::from(from_version));
            Ok(())
        }

        let v1_path = store.bots_dir().join("custom-store.json");
        let v1_raw = r#"{"version":1,"items":[{"id":"x"}]}"#;
        fs::write(&v1_path, v1_raw).unwrap();

        let migrated = load_resilient_object(&v1_path, "custom-store.json", 2, Some(migrate_v1_to_v2))
            .expect("should load and migrate v1 -> v2");
        assert_eq!(migrated.version, 2);
        assert_eq!(migrated.map["migratedFrom"], 1);
        let v1_bak = PathBuf::from(format!("{}.v1.bak", v1_path.display()));
        assert_eq!(fs::read_to_string(&v1_bak).unwrap(), v1_raw);

        // Running migration again must not overwrite the original `*.v1.bak`.
        fs::write(&v1_path, r#"{"version":1,"items":[{"id":"modified"}]}"#).unwrap();
        let _ = load_resilient_object(&v1_path, "custom-store.json", 2, Some(migrate_v1_to_v2));
        assert_eq!(fs::read_to_string(&v1_bak).unwrap(), v1_raw);

        // 3. Future higher schema version + unknown top-level keys survive load -> save round-trip.
        let future_items_raw = serde_json::json!({
            "version": 99,
            "futureTopLevelFlag": { "enabled": true },
            "items": []
        });
        fs::write(
            store.items_path(),
            serde_json::to_string_pretty(&future_items_raw).unwrap(),
        )
        .unwrap();
        let loaded_future = store.load_items();
        assert_eq!(loaded_future.version, 99);
        assert_eq!(loaded_future.extra["futureTopLevelFlag"]["enabled"], true);
        store.save_items(&loaded_future).unwrap();
        let rt_future: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.items_path()).unwrap()).unwrap();
        assert_eq!(rt_future["version"], 99);
        assert_eq!(rt_future["futureTopLevelFlag"]["enabled"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_starter_skills_creates_files_preserves_existing_and_lists_descriptions() {
        let dir = temp_dir("starter-skills");
        let home = dir.join("bots").join("pr-reviewer");
        fs::create_dir_all(&home).unwrap();

        let skill_a = BotStarterSkill {
            name: "pr-review-checklist".into(),
            description: "Structured local PR review checklist.".into(),
            content: "---\nname: pr-review-checklist\ndescription: Structured local PR review checklist.\n---\n\n# PR Review\n".into(),
        };
        let skill_b = BotStarterSkill {
            name: "git-hygiene".into(),
            description: "Read-only git hygiene checks.".into(),
            content: "---\nname: git-hygiene\ndescription: Read-only git hygiene checks.\n---\n\n# Git Hygiene\n".into(),
        };

        let written = write_starter_skills(&home, &[skill_a.clone(), skill_b.clone()]).unwrap();
        assert_eq!(written, 2);

        // Customize one skill on disk and verify re-running write_starter_skills never clobbers it.
        let custom_content = "---\nname: git-hygiene\ndescription: Custom local version.\n---\n\n# Custom\n";
        let git_skill_path = home.join("skills").join("git-hygiene").join("SKILL.md");
        fs::write(&git_skill_path, custom_content).unwrap();

        let written_again = write_starter_skills(&home, &[skill_a, skill_b]).unwrap();
        assert_eq!(written_again, 0);
        assert_eq!(fs::read_to_string(&git_skill_path).unwrap(), custom_content);

        // Listing returns sorted local skills with parsed descriptions.
        let listed = list_bot_local_skills(&home);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].name, "git-hygiene");
        assert_eq!(listed[0].rel_path, "skills/git-hygiene/SKILL.md");
        assert_eq!(listed[0].description.as_deref(), Some("Custom local version."));
        assert_eq!(listed[1].name, "pr-review-checklist");
        assert_eq!(
            listed[1].description.as_deref(),
            Some("Structured local PR review checklist.")
        );

        // Invalid / traversal / reserved names are rejected.
        for bad in ["", "../escape", "sub/dir", "BadCase", ".hidden", "-dash", "con", "nul"] {
            assert!(
                validate_skill_name(bad).is_err(),
                "expected invalid skill name '{bad}' to be rejected"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
