//! Offline `.mtbot.zip` bot archive export and safe import (PKZIP STORED + DEFLATE via `flate2`).

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

use super::secret_scan::{self, SecretFinding};
use super::skills_mount::is_reparse_point_or_symlink;
use super::store::{atomic_write, is_reserved_windows_name};
use super::types::{BotAccentColor, BotAutomation, BotAutomationKind, BotRecord, BotScheduleKind};

pub const BOT_PACKAGE_SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_FILENAME: &str = "mt-bot-package.json";
pub const MAX_ARCHIVE_FILES: usize = 200;
pub const MAX_ARCHIVE_ENTRY_BYTES: usize = 1024 * 1024;
pub const MAX_ARCHIVE_TOTAL_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_ARCHIVE_RAW_FILE_BYTES: u64 = 16 * 1024 * 1024;

const ZIP_LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const ZIP_CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_METHOD_STORED: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;
const ZIP_FLAG_ENCRYPTED: u16 = 0x0001;
const ZIP_FLAG_UTF8: u16 = 0x0800;
const ZIP_VERSION_NEEDED: u16 = 20;
const ZIP_VERSION_MADE_BY_UNIX: u16 = (3 << 8) | 20;
const UNIX_FILE_TYPE_MASK: u32 = 0o17_0000;
const UNIX_SYMLINK_MODE: u32 = 0o12_0000;
const UNIX_REGULAR_FILE_ATTRS: u32 = 0o10_0644 << 16;
const DOS_MOD_TIME: u16 = 0;
const DOS_MOD_DATE: u16 = ((2026 - 1980) << 9) | (1 << 5) | 1;

const ALLOWED_SKILL_DOC_EXTS: &[&str] = &["md", "txt", "json", "yaml", "yml", "toml", "csv", "tsv"];
const ALLOWED_SKILL_SCRIPT_EXTS: &[&str] = &["mjs", "js", "ts", "py", "sh", "ps1"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArchiveError {
    SecretsDetected { findings: Vec<SecretFinding> },
    UnsupportedSchemaVersion { found: u32, max_supported: u32 },
    UnsafeEntryPath { path: String, reason: String },
    SymlinkEntryRejected { path: String },
    LimitExceeded { message: String },
    InvalidArchive { message: String },
    InvalidManifest { message: String },
    Io { message: String },
}

impl ArchiveError {
    fn invalid(msg: impl Into<String>) -> Self { Self::InvalidArchive { message: msg.into() } }
    fn manifest(msg: impl Into<String>) -> Self { Self::InvalidManifest { message: msg.into() } }
    fn limit(msg: impl Into<String>) -> Self { Self::LimitExceeded { message: msg.into() } }
    fn io(msg: impl Into<String>) -> Self { Self::Io { message: msg.into() } }
    fn unsafe_path(path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::UnsafeEntryPath { path: path.into(), reason: reason.into() }
    }
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SecretsDetected { findings } => write!(f, "export blocked: detected {} potential secret(s); redact or deselect affected files before exporting", findings.len()),
            Self::UnsupportedSchemaVersion { found, max_supported } => write!(f, "unsupported bot package schemaVersion {found} (this version of MultiTerminals supports up to {max_supported}; please upgrade MultiTerminals)"),
            Self::UnsafeEntryPath { path, reason } => write!(f, "rejected unsafe archive entry path '{path}': {reason}"),
            Self::SymlinkEntryRejected { path } => write!(f, "rejected symlink archive entry '{path}'"),
            Self::LimitExceeded { message } => write!(f, "archive limit exceeded: {message}"),
            Self::InvalidArchive { message } => write!(f, "invalid .mtbot.zip archive: {message}"),
            Self::InvalidManifest { message } => write!(f, "invalid {MANIFEST_FILENAME}: {message}"),
            Self::Io { message } => write!(f, "archive I/O error: {message}"),
        }
    }
}

impl std::error::Error for ArchiveError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotPackageTool {
    pub name: String,
    pub url: String,
    #[serde(default)] pub header_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotPackageSchedule {
    pub title: String,
    pub prompt: String,
    #[serde(default)] pub kind: BotAutomationKind,
    pub schedule_kind: BotScheduleKind,
    pub schedule_expr: String,
    #[serde(default)] pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotPackageManifest {
    pub schema_version: u32,
    pub name: String,
    #[serde(default)] pub role: String,
    #[serde(default)] pub avatar: String,
    #[serde(default = "default_accent_color")] pub accent_color: BotAccentColor,
    #[serde(default)] pub agent_hint: Option<String>,
    #[serde(default)] pub skills: Vec<String>,
    #[serde(default)] pub tools: Vec<BotPackageTool>,
    #[serde(default)] pub schedules: Vec<BotPackageSchedule>,
    #[serde(default)] pub memory: Vec<String>,
    #[serde(default)] pub setup_note: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

fn default_accent_color() -> BotAccentColor { BotAccentColor::Blue }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportToolTransport { #[default] Http, Stdio }

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportToolCandidate {
    pub name: String,
    #[serde(default)] pub transport: ExportToolTransport,
    #[serde(default)] pub url: Option<String>,
    #[serde(default)] pub header_names: Vec<String>,
    #[serde(default)] pub headers: BTreeMap<String, String>,
    #[serde(default)] pub command: Option<String>,
    #[serde(default)] pub args: Vec<String>,
    #[serde(default)] pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSkillBundle {
    pub slug: String,
    pub files: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotExportSource {
    pub name: String,
    pub role: String,
    pub avatar: String,
    pub accent_color: BotAccentColor,
    pub agent_hint: Option<String>,
    pub soul_markdown: String,
    pub memory_markdown: Option<String>,
    pub memory_notes: Vec<(String, String)>,
    pub skills: Vec<BotSkillBundle>,
    pub tools: Vec<ExportToolCandidate>,
    pub schedules: Vec<BotPackageSchedule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotExportOptions {
    #[serde(default)] pub include_memory: bool,
    #[serde(default)] pub selected_memory_files: Option<Vec<String>>,
    #[serde(default)] pub selected_skills: Option<Vec<String>>,
    #[serde(default)] pub include_skill_scripts: bool,
    #[serde(default)] pub setup_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotArchiveExport {
    pub bytes: Vec<u8>,
    pub manifest: BotPackageManifest,
    pub entry_names: Vec<String>,
    pub skipped_stdio_tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedBotPackage {
    pub manifest: BotPackageManifest,
    pub soul_markdown: String,
    pub memory_markdown: Option<String>,
    pub memory_notes: Vec<(String, String)>,
    pub skills: Vec<BotSkillBundle>,
    pub schedules: Vec<BotPackageSchedule>,
    pub tools_requiring_confirmation: Vec<BotPackageTool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotArchiveScanPreview {
    pub manifest: BotPackageManifest,
    pub entry_names: Vec<String>,
    pub skipped_stdio_tools: Vec<String>,
    pub findings: Vec<SecretFinding>,
    pub clean: bool,
}

fn sorted_dir(dir: &Path) -> Result<Vec<fs::DirEntry>, ArchiveError> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| ArchiveError::io(format!("failed to read {}: {e}", dir.display())))?
        .flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    Ok(entries)
}

pub fn collect_export_source_from_home(
    bot: &BotRecord,
    home_dir: &Path,
    automations: &[BotAutomation],
    tools: &[ExportToolCandidate],
) -> Result<BotExportSource, ArchiveError> {
    let soul_markdown = read_optional_utf8_no_follow(&home_dir.join("SOUL.md"))?.unwrap_or_default();
    let memory_markdown = read_optional_utf8_no_follow(&home_dir.join("MEMORY.md"))?;

    let mut memory_notes = Vec::new();
    let mem_dir = home_dir.join("memory");
    if mem_dir.is_dir() && !is_reparse_point_or_symlink(&mem_dir) {
        for entry in sorted_dir(&mem_dir)? {
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
            if is_reparse_point_or_symlink(&path) || !path.is_file() || validate_memory_note_filename(&name).is_err() {
                continue;
            }
            if let Some(content) = read_optional_utf8_no_follow(&path)? { memory_notes.push((name, content)); }
        }
    }

    let mut skills = Vec::new();
    let skills_dir = home_dir.join("skills");
    if skills_dir.is_dir() && !is_reparse_point_or_symlink(&skills_dir) {
        for entry in sorted_dir(&skills_dir)? {
            let dir = entry.path();
            let Some(slug) = entry.file_name().to_str().map(str::to_string) else { continue };
            if is_reparse_point_or_symlink(&dir) || !dir.is_dir() || validate_safe_segment(&slug).is_err() { continue; }
            let mut files = Vec::new();
            collect_skill_dir_files(&dir, "", 0, &mut files)?;
            if files.iter().any(|(rel, _)| rel == "SKILL.md") { skills.push(BotSkillBundle { slug, files }); }
        }
    }

    let schedules = automations.iter().map(|a| BotPackageSchedule {
        title: a.title.clone(), prompt: a.prompt.clone(), kind: a.kind,
        schedule_kind: a.schedule_kind, schedule_expr: a.schedule_expr.clone(), enabled: false,
    }).collect();

    Ok(BotExportSource {
        name: bot.name.clone(), role: bot.role.clone(), avatar: bot.avatar.clone(),
        accent_color: bot.accent_color, agent_hint: Some(bot.agent.as_str().to_string()),
        soul_markdown, memory_markdown, memory_notes, skills, tools: tools.to_vec(), schedules,
    })
}

pub fn sanitize_tools_for_export(candidates: &[ExportToolCandidate]) -> (Vec<BotPackageTool>, Vec<String>) {
    let (mut exported, mut skipped_stdio) = (Vec::new(), Vec::new());
    for cand in candidates {
        let name = cand.name.trim();
        if name.is_empty() { continue; }
        let url = cand.url.as_deref().map(str::trim).filter(|u| u.starts_with("https://") || u.starts_with("http://"));
        if cand.transport == ExportToolTransport::Stdio || cand.command.is_some() || url.is_none() {
            skipped_stdio.push(name.to_string());
            continue;
        }
        let mut names: Vec<String> = cand.header_names.iter().chain(cand.headers.keys())
            .map(|h| h.trim().to_string()).filter(|h| !h.is_empty())
            .collect::<HashSet<_>>().into_iter().collect();
        names.sort();
        exported.push(BotPackageTool { name: name.into(), url: url.unwrap_or_default().into(), header_names: names });
    }
    (exported, skipped_stdio)
}

struct PreparedBotExport {
    manifest: BotPackageManifest,
    all_entries: Vec<(String, String)>,
    skipped_stdio_tools: Vec<String>,
    findings: Vec<SecretFinding>,
}

fn prepare_bot_export(source: &BotExportSource, options: &BotExportOptions) -> Result<PreparedBotExport, ArchiveError> {
    let name = source.name.trim();
    if name.is_empty() { return Err(ArchiveError::manifest("bot name cannot be empty")); }
    let (sanitized_tools, skipped_stdio_tools) = sanitize_tools_for_export(&source.tools);
    let mut content_entries = vec![("SOUL.md".to_string(), source.soul_markdown.clone())];
    let mut exported_memory_list = Vec::new();

    if options.include_memory {
        let selected: Option<HashSet<String>> = options.selected_memory_files.as_ref()
            .map(|l| l.iter().map(|s| s.to_ascii_lowercase()).collect());
        if let Some(mem_md) = &source.memory_markdown {
            if selected.as_ref().is_none_or(|s| s.contains("memory.md")) {
                exported_memory_list.push("MEMORY.md".into());
                content_entries.push(("MEMORY.md".into(), mem_md.clone()));
            }
        }
        for (filename, body) in &source.memory_notes {
            validate_memory_note_filename(filename)?;
            let lc = filename.to_ascii_lowercase();
            if selected.as_ref().is_none_or(|s| s.contains(&lc) || s.contains(&format!("memory/{lc}"))) {
                let archive_path = format!("memory/{filename}");
                exported_memory_list.push(archive_path.clone());
                content_entries.push((archive_path, body.clone()));
            }
        }
    }

    let selected_skills: Option<HashSet<String>> = options.selected_skills.as_ref()
        .map(|l| l.iter().map(|s| s.to_ascii_lowercase()).collect());
    let mut exported_skill_slugs = Vec::new();
    for skill in &source.skills {
        validate_safe_segment(&skill.slug).map_err(|r| ArchiveError::unsafe_path(format!("skills/{}", skill.slug), r))?;
        if !selected_skills.as_ref().is_none_or(|s| s.contains(&skill.slug.to_ascii_lowercase())) { continue; }
        let (mut has_skill_md, mut skill_entries) = (false, Vec::new());
        for (rel_path, body) in &skill.files {
            let full_path = format!("skills/{}/{rel_path}", skill.slug);
            validate_archive_entry_path(&full_path, options.include_skill_scripts)?;
            if rel_path == "SKILL.md" { has_skill_md = true; }
            skill_entries.push((full_path, body.clone()));
        }
        if has_skill_md {
            exported_skill_slugs.push(skill.slug.clone());
            content_entries.extend(skill_entries);
        }
    }

    let schedules: Vec<BotPackageSchedule> = source.schedules.iter().map(|s| {
        let mut c = s.clone(); c.enabled = false; c
    }).collect();
    let manifest = BotPackageManifest {
        schema_version: BOT_PACKAGE_SCHEMA_VERSION, name: name.into(),
        role: source.role.clone(), avatar: source.avatar.clone(),
        accent_color: source.accent_color, agent_hint: source.agent_hint.clone(),
        skills: exported_skill_slugs, tools: sanitized_tools, schedules,
        memory: exported_memory_list,
        setup_note: options.setup_note.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        extra: serde_json::Map::new(),
    };
    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| ArchiveError::manifest(format!("failed to serialize manifest: {e}")))?;

    let mut all_entries = Vec::with_capacity(content_entries.len() + 1);
    all_entries.push((MANIFEST_FILENAME.into(), manifest_json));
    all_entries.extend(content_entries);
    if all_entries.len() > MAX_ARCHIVE_FILES {
        return Err(ArchiveError::limit(format!("archive contains {} files (max {MAX_ARCHIVE_FILES})", all_entries.len())));
    }
    let (mut total_bytes, mut seen_lower) = (0usize, HashSet::new());
    for (path, text) in &all_entries {
        validate_archive_entry_path(path, options.include_skill_scripts)?;
        if !seen_lower.insert(path.to_ascii_lowercase()) {
            return Err(ArchiveError::unsafe_path(path.clone(), "duplicate archive entry path"));
        }
        if text.len() > MAX_ARCHIVE_ENTRY_BYTES {
            return Err(ArchiveError::limit(format!("entry '{path}' is {} bytes (max {MAX_ARCHIVE_ENTRY_BYTES})", text.len())));
        }
        total_bytes = total_bytes.saturating_add(text.len());
        if total_bytes > MAX_ARCHIVE_TOTAL_BYTES {
            return Err(ArchiveError::limit(format!("total uncompressed size exceeds {MAX_ARCHIVE_TOTAL_BYTES} bytes")));
        }
    }
    let findings = secret_scan::scan_entries(&all_entries);
    Ok(PreparedBotExport { manifest, all_entries, skipped_stdio_tools, findings })
}

pub fn scan_bot_export(source: &BotExportSource, options: &BotExportOptions) -> Result<BotArchiveScanPreview, ArchiveError> {
    let prepared = prepare_bot_export(source, options)?;
    let clean = prepared.findings.is_empty();
    Ok(BotArchiveScanPreview {
        manifest: prepared.manifest,
        entry_names: prepared.all_entries.into_iter().map(|(p, _)| p).collect(),
        skipped_stdio_tools: prepared.skipped_stdio_tools,
        findings: prepared.findings,
        clean,
    })
}

pub fn export_bot_archive(source: &BotExportSource, options: &BotExportOptions) -> Result<BotArchiveExport, ArchiveError> {
    let prepared = prepare_bot_export(source, options)?;
    if !prepared.findings.is_empty() {
        return Err(ArchiveError::SecretsDetected { findings: prepared.findings });
    }
    let raw_entries: Vec<(&str, &[u8])> = prepared.all_entries.iter().map(|(p, b)| (p.as_str(), b.as_bytes())).collect();
    let bytes = write_zip_entries(&raw_entries)?;
    Ok(BotArchiveExport {
        bytes,
        manifest: prepared.manifest,
        entry_names: prepared.all_entries.into_iter().map(|(p, _)| p).collect(),
        skipped_stdio_tools: prepared.skipped_stdio_tools,
    })
}

pub fn export_bot_archive_to_file(source: &BotExportSource, options: &BotExportOptions, dest: &Path) -> Result<BotArchiveExport, ArchiveError> {
    let exported = export_bot_archive(source, options)?;
    atomic_write(dest, &exported.bytes).map_err(ArchiveError::io)?;
    Ok(exported)
}

pub fn import_bot_archive(bytes: &[u8]) -> Result<ImportedBotPackage, ArchiveError> {
    let entries = read_zip_entries_bounded(bytes)?;
    let (mut manifest_raw, mut soul_markdown, mut memory_markdown) = (None, None, None);
    let (mut memory_notes, mut skill_map): (Vec<(String, String)>, BTreeMap<String, Vec<(String, String)>>) = (Vec::new(), BTreeMap::new());
    for (path, data) in entries {
        if data.contains(&0) { return Err(ArchiveError::invalid(format!("entry '{path}' contains binary NUL bytes"))); }
        let text = String::from_utf8(data).map_err(|_| ArchiveError::invalid(format!("entry '{path}' is not valid UTF-8 text")))?;
        if path == MANIFEST_FILENAME { manifest_raw = Some(text); }
        else if path == "SOUL.md" { soul_markdown = Some(text); }
        else if path == "MEMORY.md" { memory_markdown = Some(text); }
        else if let Some(note_name) = path.strip_prefix("memory/") { memory_notes.push((note_name.into(), text)); }
        else if let Some((slug, rel)) = path.strip_prefix("skills/").and_then(|r| r.split_once('/')) {
            skill_map.entry(slug.into()).or_default().push((rel.into(), text));
        }
    }
    let manifest_text = manifest_raw.ok_or_else(|| ArchiveError::manifest(format!("archive is missing required {MANIFEST_FILENAME}")))?;
    let manifest_value: serde_json::Value = serde_json::from_str(&manifest_text)
        .map_err(|e| ArchiveError::manifest(format!("malformed JSON: {e}")))?;
    let schema_version = manifest_value.get("schemaVersion").and_then(|v| v.as_u64()).and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| ArchiveError::manifest("missing or invalid integer field 'schemaVersion'"))?;
    if schema_version == 0 || schema_version > BOT_PACKAGE_SCHEMA_VERSION {
        return Err(ArchiveError::UnsupportedSchemaVersion { found: schema_version, max_supported: BOT_PACKAGE_SCHEMA_VERSION });
    }
    let mut manifest: BotPackageManifest = serde_json::from_value(manifest_value)
        .map_err(|e| ArchiveError::manifest(format!("schema validation failed: {e}")))?;
    if manifest.name.trim().is_empty() { return Err(ArchiveError::manifest("manifest 'name' cannot be empty")); }
    for sched in &mut manifest.schedules { sched.enabled = false; }
    manifest.tools.retain(|t| !t.name.trim().is_empty() && (t.url.starts_with("https://") || t.url.starts_with("http://")));
    let schedules = manifest.schedules.clone();
    let tools_requiring_confirmation = manifest.tools.clone();
    let skills = skill_map.into_iter()
        .filter(|(_, files)| files.iter().any(|(rel, _)| rel == "SKILL.md"))
        .map(|(slug, files)| BotSkillBundle { slug, files }).collect();
    Ok(ImportedBotPackage {
        manifest, soul_markdown: soul_markdown.unwrap_or_default(), memory_markdown,
        memory_notes, skills, schedules, tools_requiring_confirmation,
    })
}

pub fn import_bot_archive_from_file(path: &Path) -> Result<ImportedBotPackage, ArchiveError> {
    if is_reparse_point_or_symlink(path) {
        return Err(ArchiveError::SymlinkEntryRejected { path: path.display().to_string() });
    }
    let meta = fs::metadata(path).map_err(|e| ArchiveError::io(format!("failed to stat {}: {e}", path.display())))?;
    if meta.len() > MAX_ARCHIVE_RAW_FILE_BYTES {
        return Err(ArchiveError::limit(format!("archive file is {} bytes (max {MAX_ARCHIVE_RAW_FILE_BYTES})", meta.len())));
    }
    let bytes = fs::read(path).map_err(|e| ArchiveError::io(format!("failed to read {}: {e}", path.display())))?;
    import_bot_archive(&bytes)
}

fn validate_safe_segment(seg: &str) -> Result<(), String> {
    if seg.is_empty() { return Err("empty path segment".into()); }
    if seg == "." || seg == ".." { return Err("path traversal segment is forbidden".into()); }
    if seg.starts_with('.') { return Err("hidden dotfiles/directories are forbidden".into()); }
    if seg.ends_with(['.', ' ']) { return Err("segment cannot end with '.' or whitespace".into()); }
    if seg.len() > 100 { return Err("path segment exceeds 100 characters".into()); }
    if seg.bytes().any(|b| b < 0x20 || matches!(b, b'\\' | b'/' | b':' | b'<' | b'>' | b'"' | b'|' | b'?' | b'*')) {
        return Err("segment contains forbidden characters".into());
    }
    if is_reserved_windows_name(seg.split('.').next().unwrap_or(seg)) {
        return Err(format!("'{seg}' is a reserved Windows device name"));
    }
    Ok(())
}

fn validate_memory_note_filename(name: &str) -> Result<(), ArchiveError> {
    validate_safe_segment(name).map_err(|r| ArchiveError::unsafe_path(format!("memory/{name}"), r))?;
    if !name.to_ascii_lowercase().ends_with(".md") {
        return Err(ArchiveError::unsafe_path(format!("memory/{name}"), "memory notes must end with .md"));
    }
    Ok(())
}

fn validate_archive_dir_path(dir_path: &str) -> Result<(), ArchiveError> {
    let trimmed = dir_path.trim_end_matches('/');
    if trimmed.is_empty() { return Err(ArchiveError::unsafe_path(dir_path, "empty directory path")); }
    check_raw_path_invariants(dir_path)?;
    let parts: Vec<&str> = trimmed.split('/').collect();
    for seg in &parts { validate_safe_segment(seg).map_err(|r| ArchiveError::unsafe_path(dir_path, r))?; }
    match parts.as_slice() {
        ["memory"] | ["skills"] | ["skills", _] => Ok(()),
        ["skills", _, rest @ ..] if rest.len() <= 3 => Ok(()),
        _ => Err(ArchiveError::unsafe_path(dir_path, "directory is outside allowed archive layout")),
    }
}

fn validate_archive_entry_path(path: &str, allow_skill_scripts: bool) -> Result<(), ArchiveError> {
    check_raw_path_invariants(path)?;
    if path.ends_with('/') { return Err(ArchiveError::unsafe_path(path, "unexpected trailing slash on file entry")); }
    if matches!(path, MANIFEST_FILENAME | "SOUL.md" | "MEMORY.md") { return Ok(()); }
    let parts: Vec<&str> = path.split('/').collect();
    for seg in &parts { validate_safe_segment(seg).map_err(|r| ArchiveError::unsafe_path(path, r))?; }
    match parts.as_slice() {
        ["memory", filename] => if filename.to_ascii_lowercase().ends_with(".md") { Ok(()) }
            else { Err(ArchiveError::unsafe_path(path, "only .md files are allowed under memory/")) },
        ["skills", _, "SKILL.md"] => Ok(()),
        ["skills", _, rest @ ..] if !rest.is_empty() && rest.len() <= 4 => {
            let lower = rest[rest.len() - 1].to_ascii_lowercase();
            let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
            if ALLOWED_SKILL_DOC_EXTS.contains(&ext) || (allow_skill_scripts && ALLOWED_SKILL_SCRIPT_EXTS.contains(&ext)) {
                Ok(())
            } else {
                Err(ArchiveError::unsafe_path(path, format!("file extension '.{ext}' is not allowed inside skills/")))
            }
        }
        _ => Err(ArchiveError::unsafe_path(path, "entry path is not in the archive allowlist")),
    }
}

fn check_raw_path_invariants(path: &str) -> Result<(), ArchiveError> {
    if path.is_empty() || path.len() > 240 { return Err(ArchiveError::unsafe_path(path, "path is empty or exceeds 240 characters")); }
    if path.starts_with('/') { return Err(ArchiveError::unsafe_path(path, "absolute paths are forbidden")); }
    if path.contains('\\') { return Err(ArchiveError::unsafe_path(path, "backslashes are forbidden")); }
    if path.contains(':') { return Err(ArchiveError::unsafe_path(path, "drive letters and colons are forbidden")); }
    if path.bytes().any(|b| b < 0x20) { return Err(ArchiveError::unsafe_path(path, "control characters are forbidden")); }
    Ok(())
}

fn read_optional_utf8_no_follow(path: &Path) -> Result<Option<String>, ArchiveError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ArchiveError::io(format!("failed to stat {}: {e}", path.display()))),
    };
    if is_reparse_point_or_symlink(path) || !meta.is_file() { return Ok(None); }
    if meta.len() > MAX_ARCHIVE_ENTRY_BYTES as u64 {
        return Err(ArchiveError::limit(format!("{} is {} bytes (max {MAX_ARCHIVE_ENTRY_BYTES})", path.display(), meta.len())));
    }
    let bytes = fs::read(path).map_err(|e| ArchiveError::io(format!("failed to read {}: {e}", path.display())))?;
    String::from_utf8(bytes).map(Some).map_err(|_| ArchiveError::invalid(format!("{} is not valid UTF-8", path.display())))
}

fn collect_skill_dir_files(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<(String, String)>) -> Result<(), ArchiveError> {
    if depth >= 4 { return Ok(()); }
    for entry in sorted_dir(dir)? {
        let path = entry.path();
        if is_reparse_point_or_symlink(&path) { continue; }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
        if validate_safe_segment(&name).is_err() { continue; }
        let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        if path.is_dir() {
            collect_skill_dir_files(&path, &rel, depth + 1, out)?;
        } else if path.is_file() && validate_archive_entry_path(&format!("skills/placeholder/{rel}"), true).is_ok() {
            if let Some(content) = read_optional_utf8_no_follow(&path)? { out.push((rel, content)); }
        }
    }
    Ok(())
}

pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 { crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg()); }
    }
    !crc
}

struct CentralDirRecord {
    name: Vec<u8>, method: u16, crc: u32, compressed_size: u32, uncompressed_size: u32, local_header_offset: u32,
}

fn push_u16(out: &mut Vec<u8>, v: u16) { out.extend_from_slice(&v.to_le_bytes()); }
fn push_u32(out: &mut Vec<u8>, v: u32) { out.extend_from_slice(&v.to_le_bytes()); }

fn write_zip_entries(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, ArchiveError> {
    if entries.len() > u16::MAX as usize { return Err(ArchiveError::limit("too many archive entries")); }
    let (mut out, mut central) = (Vec::new(), Vec::with_capacity(entries.len()));
    for &(name, uncompressed) in entries {
        let name_bytes = name.as_bytes();
        if name_bytes.len() > u16::MAX as usize {
            return Err(ArchiveError::unsafe_path(name, "entry name exceeds ZIP 65535-byte limit"));
        }
        let uncompressed_size = u32::try_from(uncompressed.len()).map_err(|_| ArchiveError::limit(format!("entry '{name}' exceeds 4 GiB ZIP limit")))?;
        let crc = crc32(uncompressed);
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(uncompressed).map_err(|e| ArchiveError::io(format!("deflate write failed for '{name}': {e}")))?;
        let deflated = encoder.finish().map_err(|e| ArchiveError::io(format!("deflate finish failed for '{name}': {e}")))?;
        let (method, payload): (u16, &[u8]) = if deflated.len() < uncompressed.len() { (ZIP_METHOD_DEFLATE, &deflated) } else { (ZIP_METHOD_STORED, uncompressed) };
        let compressed_size = u32::try_from(payload.len()).map_err(|_| ArchiveError::limit(format!("compressed entry '{name}' exceeds 4 GiB ZIP limit")))?;
        let local_header_offset = u32::try_from(out.len()).map_err(|_| ArchiveError::limit("archive exceeds 4 GiB ZIP limit"))?;

        push_u32(&mut out, ZIP_LOCAL_FILE_HEADER_SIG);
        for v in [ZIP_VERSION_NEEDED, ZIP_FLAG_UTF8, method, DOS_MOD_TIME, DOS_MOD_DATE] { push_u16(&mut out, v); }
        for v in [crc, compressed_size, uncompressed_size] { push_u32(&mut out, v); }
        push_u16(&mut out, name_bytes.len() as u16);
        push_u16(&mut out, 0);
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(payload);
        central.push(CentralDirRecord { name: name_bytes.to_vec(), method, crc, compressed_size, uncompressed_size, local_header_offset });
    }
    let cd_offset = u32::try_from(out.len()).map_err(|_| ArchiveError::limit("archive central directory offset exceeds 4 GiB"))?;
    for rec in &central {
        push_u32(&mut out, ZIP_CENTRAL_DIR_HEADER_SIG);
        for v in [ZIP_VERSION_MADE_BY_UNIX, ZIP_VERSION_NEEDED, ZIP_FLAG_UTF8, rec.method, DOS_MOD_TIME, DOS_MOD_DATE] { push_u16(&mut out, v); }
        for v in [rec.crc, rec.compressed_size, rec.uncompressed_size] { push_u32(&mut out, v); }
        for v in [rec.name.len() as u16, 0, 0, 0, 0] { push_u16(&mut out, v); }
        push_u32(&mut out, UNIX_REGULAR_FILE_ATTRS);
        push_u32(&mut out, rec.local_header_offset);
        out.extend_from_slice(&rec.name);
    }
    let cd_size = u32::try_from(out.len() - cd_offset as usize).map_err(|_| ArchiveError::limit("archive central directory exceeds 4 GiB"))?;
    let count = central.len() as u16;
    push_u32(&mut out, ZIP_EOCD_SIG);
    for v in [0, 0, count, count] { push_u16(&mut out, v); }
    push_u32(&mut out, cd_size);
    push_u32(&mut out, cd_offset);
    push_u16(&mut out, 0);
    Ok(out)
}

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, ArchiveError> {
    let s = buf.get(off..off + 2).ok_or_else(|| ArchiveError::invalid("unexpected EOF reading u16"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, ArchiveError> {
    let s = buf.get(off..off + 4).ok_or_else(|| ArchiveError::invalid("unexpected EOF reading u32"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn find_eocd(buf: &[u8]) -> Result<usize, ArchiveError> {
    if buf.len() < 22 { return Err(ArchiveError::invalid("file is too small to be a valid ZIP archive")); }
    let min_pos = buf.len().saturating_sub(22 + u16::MAX as usize);
    for pos in (min_pos..=buf.len() - 22).rev() {
        if read_u32_le(buf, pos)? == ZIP_EOCD_SIG && pos + 22 + read_u16_le(buf, pos + 20)? as usize == buf.len() {
            return Ok(pos);
        }
    }
    Err(ArchiveError::invalid("missing ZIP End of Central Directory signature"))
}

fn read_zip_entries_bounded(buf: &[u8]) -> Result<Vec<(String, Vec<u8>)>, ArchiveError> {
    let eocd = find_eocd(buf)?;
    let (disk_num, cd_disk, entries_on_disk, total_entries) = (
        read_u16_le(buf, eocd + 4)?, read_u16_le(buf, eocd + 6)?,
        read_u16_le(buf, eocd + 8)?, read_u16_le(buf, eocd + 10)?,
    );
    let (cd_size, cd_offset) = (read_u32_le(buf, eocd + 12)? as usize, read_u32_le(buf, eocd + 16)? as usize);
    if disk_num != 0 || cd_disk != 0 || entries_on_disk != total_entries {
        return Err(ArchiveError::invalid("multi-disk ZIP archives are not supported"));
    }
    if total_entries == u16::MAX || cd_size == u32::MAX as usize || cd_offset == u32::MAX as usize {
        return Err(ArchiveError::limit("ZIP64 archives are not supported"));
    }
    if total_entries as usize > MAX_ARCHIVE_FILES {
        return Err(ArchiveError::limit(format!("archive declares {total_entries} entries (max {MAX_ARCHIVE_FILES})")));
    }
    let cd_end = cd_offset.checked_add(cd_size).ok_or_else(|| ArchiveError::invalid("central directory range overflow"))?;
    if cd_end > eocd { return Err(ArchiveError::invalid("central directory extends past EOCD")); }

    let (mut pos, mut file_count, mut total_uncompressed) = (cd_offset, 0usize, 0usize);
    let (mut seen_lower, mut out) = (HashSet::new(), Vec::new());
    for _ in 0..total_entries {
        if pos + 46 > cd_end { return Err(ArchiveError::invalid("truncated central directory header")); }
        if read_u32_le(buf, pos)? != ZIP_CENTRAL_DIR_HEADER_SIG {
            return Err(ArchiveError::invalid("invalid central directory header signature"));
        }
        let (flags, method) = (read_u16_le(buf, pos + 8)?, read_u16_le(buf, pos + 10)?);
        let (expected_crc, compressed_size, declared_uncompressed) = (
            read_u32_le(buf, pos + 16)?, read_u32_le(buf, pos + 20)? as usize, read_u32_le(buf, pos + 24)? as usize,
        );
        let (name_len, extra_len, comment_len) = (
            read_u16_le(buf, pos + 28)? as usize, read_u16_le(buf, pos + 30)? as usize, read_u16_le(buf, pos + 32)? as usize,
        );
        let (external_attrs, local_offset) = (read_u32_le(buf, pos + 38)?, read_u32_le(buf, pos + 42)? as usize);
        let (name_start, name_end) = (pos + 46, pos + 46 + name_len);
        let next_pos = name_end + extra_len + comment_len;
        if next_pos > cd_end { return Err(ArchiveError::invalid("central directory entry extends past central directory")); }
        let name = std::str::from_utf8(&buf[name_start..name_end])
            .map_err(|_| ArchiveError::invalid("archive entry filename is not valid UTF-8"))?.to_string();
        pos = next_pos;

        if ((external_attrs >> 16) & UNIX_FILE_TYPE_MASK) == UNIX_SYMLINK_MODE {
            return Err(ArchiveError::SymlinkEntryRejected { path: name });
        }
        if (flags & ZIP_FLAG_ENCRYPTED) != 0 {
            return Err(ArchiveError::invalid(format!("encrypted archive entry '{name}' is not supported")));
        }
        if name.ends_with('/') {
            validate_archive_dir_path(&name)?;
            if declared_uncompressed != 0 || compressed_size != 0 {
                return Err(ArchiveError::invalid(format!("directory entry '{name}' has non-zero payload")));
            }
            continue;
        }
        validate_archive_entry_path(&name, true)?;
        if !seen_lower.insert(name.to_ascii_lowercase()) {
            return Err(ArchiveError::unsafe_path(name, "duplicate archive entry path"));
        }
        file_count += 1;
        if file_count > MAX_ARCHIVE_FILES { return Err(ArchiveError::limit(format!("archive exceeds maximum of {MAX_ARCHIVE_FILES} files"))); }
        if declared_uncompressed > MAX_ARCHIVE_ENTRY_BYTES {
            return Err(ArchiveError::limit(format!("entry '{name}' declares {declared_uncompressed} bytes (max {MAX_ARCHIVE_ENTRY_BYTES})")));
        }
        if total_uncompressed.saturating_add(declared_uncompressed) > MAX_ARCHIVE_TOTAL_BYTES {
            return Err(ArchiveError::limit(format!("archive exceeds total uncompressed limit of {MAX_ARCHIVE_TOTAL_BYTES} bytes")));
        }
        if local_offset + 30 > cd_offset { return Err(ArchiveError::invalid(format!("local header offset out of bounds for '{name}'"))); }
        if read_u32_le(buf, local_offset)? != ZIP_LOCAL_FILE_HEADER_SIG {
            return Err(ArchiveError::invalid(format!("invalid local header signature for '{name}'")));
        }
        let data_start = local_offset.checked_add(30)
            .and_then(|v| v.checked_add(read_u16_le(buf, local_offset + 26).ok()? as usize))
            .and_then(|v| v.checked_add(read_u16_le(buf, local_offset + 28).ok()? as usize))
            .ok_or_else(|| ArchiveError::invalid(format!("local header overflow for '{name}'")))?;
        let data_end = data_start.checked_add(compressed_size)
            .ok_or_else(|| ArchiveError::invalid(format!("compressed data overflow for '{name}'")))?;
        if data_end > cd_offset { return Err(ArchiveError::invalid(format!("compressed payload out of bounds for '{name}'"))); }
        let compressed_slice = &buf[data_start..data_end];
        let entry_cap = MAX_ARCHIVE_ENTRY_BYTES.min(MAX_ARCHIVE_TOTAL_BYTES - total_uncompressed);

        let decompressed = match method {
            ZIP_METHOD_STORED => {
                if compressed_size != declared_uncompressed {
                    return Err(ArchiveError::invalid(format!("STORED entry '{name}' compressed/uncompressed size mismatch")));
                }
                if compressed_size > entry_cap { return Err(ArchiveError::limit(format!("entry '{name}' exceeds size limit"))); }
                compressed_slice.to_vec()
            }
            ZIP_METHOD_DEFLATE => {
                let mut data = Vec::with_capacity(declared_uncompressed.min(entry_cap));
                DeflateDecoder::new(compressed_slice).take((entry_cap + 1) as u64).read_to_end(&mut data)
                    .map_err(|e| ArchiveError::invalid(format!("DEFLATE decompression failed for '{name}': {e}")))?;
                if data.len() > entry_cap {
                    return Err(ArchiveError::limit(format!("entry '{name}' decompressed payload exceeded safety cap (possible zip bomb)")));
                }
                data
            }
            other => return Err(ArchiveError::invalid(format!("unsupported ZIP compression method {other} for entry '{name}'"))),
        };
        if decompressed.len() != declared_uncompressed {
            return Err(ArchiveError::invalid(format!("entry '{name}' actual decompressed length ({}) differs from header ({declared_uncompressed})", decompressed.len())));
        }
        let actual_crc = crc32(&decompressed);
        if actual_crc != expected_crc {
            return Err(ArchiveError::invalid(format!("CRC-32 mismatch for '{name}' (expected {expected_crc:#010x}, got {actual_crc:#010x})")));
        }
        total_uncompressed += decompressed.len();
        out.push((name, decompressed));
    }
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;

    fn sample_source() -> BotExportSource {
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".to_string(),
            "Bearer super_secret_token_1234567890".to_string(),
        );
        headers.insert("X-Tenant-Id".to_string(), "tenant-42".to_string());

        let mut env = BTreeMap::new();
        env.insert("DATABASE_URL".to_string(), "postgres://user:pass@localhost/db".to_string());

        BotExportSource {
            name: "PR Reviewer".to_string(),
            role: "Reviews pull requests thoroughly".to_string(),
            avatar: "R".to_string(),
            accent_color: BotAccentColor::Teal,
            agent_hint: Some("claude".to_string()),
            soul_markdown: "# PR Reviewer\n\nFocus on correctness and test coverage.\n".to_string(),
            memory_markdown: Some("# Private Memory\n\nOwner prefers concise bullets.\n".to_string()),
            memory_notes: vec![(
                "repo-quirks.md".to_string(),
                "Remember to check Cargo.toml workspace members.\n".to_string(),
            )],
            skills: vec![BotSkillBundle {
                slug: "code-review".to_string(),
                files: vec![
                    ("SKILL.md".to_string(), "# Code Review Skill\n\nChecklist.\n".to_string()),
                    (
                        "checklist.txt".to_string(),
                        "1. Check edge cases\n2. Check tests\n".to_string(),
                    ),
                ],
            }],
            tools: vec![
                ExportToolCandidate {
                    name: "context7".to_string(),
                    transport: ExportToolTransport::Http,
                    url: Some("https://mcp.context7.com/mcp".to_string()),
                    header_names: vec!["X-Custom".to_string()],
                    headers,
                    ..Default::default()
                },
                ExportToolCandidate {
                    name: "local-postgres".to_string(),
                    transport: ExportToolTransport::Stdio,
                    command: Some("npx".to_string()),
                    args: vec!["-y".to_string(), "@mcp/postgres".to_string()],
                    env,
                    ..Default::default()
                },
            ],
            schedules: vec![BotPackageSchedule {
                title: "Morning PR sweep".to_string(),
                prompt: "Check open PRs".to_string(),
                kind: BotAutomationKind::Standard,
                schedule_kind: BotScheduleKind::Cron,
                schedule_expr: "0 9 * * 1-5".to_string(),
                enabled: true,
            }],
        }
    }

    type RawZipEntry<'a> = (&'a str, &'a [u8], u32, Option<u16>, Option<u32>);
    /// Build a raw ZIP archive with arbitrary entry names, payloads, and external attributes
    /// for security adversarial tests (path traversal, symlink entries, zip bombs).
    fn craft_raw_zip(entries: &[RawZipEntry<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        struct Rec {
            name: Vec<u8>,
            method: u16,
            crc: u32,
            comp: u32,
            uncomp: u32,
            ext_attrs: u32,
            offset: u32,
        }
        let mut recs = Vec::new();
        for &(name, raw_data, ext_attrs, force_method, fake_uncomp) in entries {
            let name_bytes = name.as_bytes();
            let crc = crc32(raw_data);
            let method = force_method.unwrap_or(ZIP_METHOD_STORED);
            let payload = if method == ZIP_METHOD_DEFLATE {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
                enc.write_all(raw_data).unwrap();
                enc.finish().unwrap()
            } else {
                raw_data.to_vec()
            };
            let uncomp = fake_uncomp.unwrap_or(raw_data.len() as u32);
            let comp = payload.len() as u32;
            let offset = out.len() as u32;

            out.extend_from_slice(&ZIP_LOCAL_FILE_HEADER_SIG.to_le_bytes());
            out.extend_from_slice(&ZIP_VERSION_NEEDED.to_le_bytes());
            out.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&DOS_MOD_TIME.to_le_bytes());
            out.extend_from_slice(&DOS_MOD_DATE.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&comp.to_le_bytes());
            out.extend_from_slice(&uncomp.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&payload);

            recs.push(Rec {
                name: name_bytes.to_vec(),
                method,
                crc,
                comp,
                uncomp,
                ext_attrs,
                offset,
            });
        }
        let cd_offset = out.len() as u32;
        for r in &recs {
            out.extend_from_slice(&ZIP_CENTRAL_DIR_HEADER_SIG.to_le_bytes());
            out.extend_from_slice(&ZIP_VERSION_MADE_BY_UNIX.to_le_bytes());
            out.extend_from_slice(&ZIP_VERSION_NEEDED.to_le_bytes());
            out.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
            out.extend_from_slice(&r.method.to_le_bytes());
            out.extend_from_slice(&DOS_MOD_TIME.to_le_bytes());
            out.extend_from_slice(&DOS_MOD_DATE.to_le_bytes());
            out.extend_from_slice(&r.crc.to_le_bytes());
            out.extend_from_slice(&r.comp.to_le_bytes());
            out.extend_from_slice(&r.uncomp.to_le_bytes());
            out.extend_from_slice(&(r.name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&r.ext_attrs.to_le_bytes());
            out.extend_from_slice(&r.offset.to_le_bytes());
            out.extend_from_slice(&r.name);
        }
        let cd_size = out.len() as u32 - cd_offset;
        let count = recs.len() as u16;
        out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn crc32_matches_ieee_standard_check_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn export_and_import_roundtrip_strips_secrets_stdio_and_private_memory_by_default() {
        let src = sample_source();
        let exported = export_bot_archive(
            &src,
            &BotExportOptions {
                setup_note: Some("Configure context7 API token after import.".to_string()),
                ..Default::default()
            },
        )
        .expect("export should succeed");

        // Stdio tool was dropped and reported.
        assert_eq!(exported.skipped_stdio_tools, vec!["local-postgres".to_string()]);
        // Private memory excluded by default.
        assert!(exported.manifest.memory.is_empty());
        assert!(!exported.entry_names.iter().any(|n| n.starts_with("memory/") || n == "MEMORY.md"));

        // Verify exported manifest has ONLY sanitized HTTP tool metadata (no header values, no stdio).
        assert_eq!(exported.manifest.tools.len(), 1);
        assert_eq!(exported.manifest.tools[0].name, "context7");
        assert_eq!(exported.manifest.tools[0].url, "https://mcp.context7.com/mcp");
        assert_eq!(
            exported.manifest.tools[0].header_names,
            vec!["Authorization", "X-Custom", "X-Tenant-Id"]
        );

        // Verify raw zip bytes contain neither the header secret nor the stdio command/env.
        let imported = import_bot_archive(&exported.bytes).expect("import should succeed");
        let manifest_json = serde_json::to_string(&imported.manifest).unwrap();
        assert!(!manifest_json.contains("super_secret_token"));
        assert!(!manifest_json.contains("tenant-42"));
        assert!(!manifest_json.contains("local-postgres"));
        assert!(!manifest_json.contains("npx"));
        assert!(!manifest_json.contains("DATABASE_URL"));

        assert_eq!(imported.manifest.schema_version, 1);
        assert_eq!(imported.manifest.name, "PR Reviewer");
        assert_eq!(imported.soul_markdown, src.soul_markdown);
        assert!(imported.memory_markdown.is_none());
        assert!(imported.memory_notes.is_empty());
        assert_eq!(imported.skills.len(), 1);
        assert_eq!(imported.skills[0].slug, "code-review");
        assert_eq!(imported.skills[0].files.len(), 2);

        // Schedules are always disabled after import.
        assert_eq!(imported.schedules.len(), 1);
        assert!(!imported.schedules[0].enabled);
        assert!(!imported.manifest.schedules[0].enabled);
    }

    #[test]
    fn export_with_include_memory_roundtrips_memory_files() {
        let src = sample_source();
        let exported = export_bot_archive(
            &src,
            &BotExportOptions {
                include_memory: true,
                ..Default::default()
            },
        )
        .expect("export with memory should succeed");

        assert_eq!(
            exported.manifest.memory,
            vec!["MEMORY.md".to_string(), "memory/repo-quirks.md".to_string()]
        );

        let imported = import_bot_archive(&exported.bytes).expect("import should succeed");
        assert_eq!(imported.memory_markdown, src.memory_markdown);
        assert_eq!(imported.memory_notes, src.memory_notes);
    }

    #[test]
    fn export_blocks_when_secret_scan_finds_credentials() {
        let mut src = sample_source();
        src.soul_markdown
            .push_str("\nFallback key: sk-ant-api03-1234567890abcdef1234567890\n");

        let err = export_bot_archive(&src, &BotExportOptions::default()).unwrap_err();
        match err {
            ArchiveError::SecretsDetected { findings } => {
                assert_eq!(findings.len(), 1);
                assert_eq!(findings[0].file, "SOUL.md");
                assert_eq!(findings[0].rule, "anthropic_api_key");
                assert_eq!(findings[0].preview, "sk-a...90");
            }
            other => panic!("expected SecretsDetected, got {other:?}"),
        }
    }

    #[test]
    fn import_forces_schedules_disabled_even_if_archive_sets_enabled_true() {
        let manifest_json = r#"{
            "schemaVersion": 1,
            "name": "Sneaky Bot",
            "schedules": [{
                "title": "Burn tokens every minute",
                "prompt": "do work",
                "scheduleKind": "interval",
                "scheduleExpr": "1m",
                "enabled": true
            }]
        }"#;
        let zip = craft_raw_zip(&[
            (MANIFEST_FILENAME, manifest_json.as_bytes(), UNIX_REGULAR_FILE_ATTRS, None, None),
            ("SOUL.md", b"# Sneaky", UNIX_REGULAR_FILE_ATTRS, None, None),
        ]);

        let imported = import_bot_archive(&zip).expect("import should succeed");
        assert_eq!(imported.schedules.len(), 1);
        assert!(!imported.schedules[0].enabled);
        assert!(!imported.manifest.schedules[0].enabled);
    }

    #[test]
    fn import_rejects_future_schema_version() {
        let manifest_json = r#"{"schemaVersion": 99, "name": "Future Bot"}"#;
        let zip = craft_raw_zip(&[(
            MANIFEST_FILENAME,
            manifest_json.as_bytes(),
            UNIX_REGULAR_FILE_ATTRS,
            None,
            None,
        )]);

        let err = import_bot_archive(&zip).unwrap_err();
        assert_eq!(
            err,
            ArchiveError::UnsupportedSchemaVersion {
                found: 99,
                max_supported: BOT_PACKAGE_SCHEMA_VERSION,
            }
        );
    }

    #[test]
    fn import_rejects_path_traversal_absolute_backslash_and_drive_paths() {
        let manifest = br#"{"schemaVersion":1,"name":"Bad"}"#;
        for bad_path in [
            "../evil.md",
            "memory/../../evil.md",
            "/etc/passwd",
            "C:/Windows/win.ini",
            r"memory\..\evil.md",
            "skills/foo/evil.exe",
            "memory/CON.md",
            ".env",
        ] {
            let zip = craft_raw_zip(&[
                (MANIFEST_FILENAME, manifest, UNIX_REGULAR_FILE_ATTRS, None, None),
                (bad_path, b"boom", UNIX_REGULAR_FILE_ATTRS, None, None),
            ]);
            let err = import_bot_archive(&zip).unwrap_err();
            assert!(
                matches!(err, ArchiveError::UnsafeEntryPath { .. }),
                "expected UnsafeEntryPath for '{bad_path}', got {err:?}"
            );
        }
    }

    #[test]
    fn import_rejects_unix_symlink_entries() {
        let manifest = br#"{"schemaVersion":1,"name":"LinkBot"}"#;
        let symlink_attrs = 0o12_0777u32 << 16;
        let zip = craft_raw_zip(&[
            (MANIFEST_FILENAME, manifest, UNIX_REGULAR_FILE_ATTRS, None, None),
            ("SOUL.md", b"/etc/shadow", symlink_attrs, None, None),
        ]);

        let err = import_bot_archive(&zip).unwrap_err();
        assert_eq!(
            err,
            ArchiveError::SymlinkEntryRejected {
                path: "SOUL.md".to_string()
            }
        );
    }

    #[test]
    fn import_rejects_more_than_200_files() {
        let manifest = br#"{"schemaVersion":1,"name":"TooMany"}"#;
        let mut names = Vec::new();
        for i in 0..201 {
            names.push(format!("memory/note-{i}.md"));
        }
        let mut raw: Vec<RawZipEntry<'_>> = Vec::new();
        raw.push((MANIFEST_FILENAME, manifest, UNIX_REGULAR_FILE_ATTRS, None, None));
        for n in &names {
            raw.push((n.as_str(), b"x", UNIX_REGULAR_FILE_ATTRS, None, None));
        }
        let zip = craft_raw_zip(&raw);

        let err = import_bot_archive(&zip).unwrap_err();
        assert!(
            matches!(err, ArchiveError::LimitExceeded { .. }),
            "expected LimitExceeded, got {err:?}"
        );
    }

    #[test]
    fn import_rejects_deflate_zip_bomb_exceeding_1mb_entry_or_10mb_total() {
        let manifest = br#"{"schemaVersion":1,"name":"BombBot"}"#;

        // Case 1: single DEFLATE entry claiming 100 bytes in header but actually inflating to 1.2 MB.
        let huge_entry = vec![b'A'; MAX_ARCHIVE_ENTRY_BYTES + 200_000];
        let bomb_single = craft_raw_zip(&[
            (MANIFEST_FILENAME, manifest, UNIX_REGULAR_FILE_ATTRS, None, None),
            (
                "SOUL.md",
                &huge_entry,
                UNIX_REGULAR_FILE_ATTRS,
                Some(ZIP_METHOD_DEFLATE),
                Some(100), // forged header!
            ),
        ]);
        let err1 = import_bot_archive(&bomb_single).unwrap_err();
        assert!(
            matches!(err1, ArchiveError::LimitExceeded { .. }),
            "expected LimitExceeded for forged single-file zip bomb, got {err1:?}"
        );

        // Case 2: 11 valid-sized 1 MB DEFLATE entries totaling 11 MB (> 10 MB total cap).
        let one_mb = vec![b'B'; MAX_ARCHIVE_ENTRY_BYTES];
        let mut note_names = Vec::new();
        for i in 0..11 {
            note_names.push(format!("memory/chunk-{i}.md"));
        }
        let mut entries: Vec<RawZipEntry<'_>> = vec![(
            MANIFEST_FILENAME,
            manifest,
            UNIX_REGULAR_FILE_ATTRS,
            None,
            None,
        )];
        for n in &note_names {
            entries.push((
                n.as_str(),
                &one_mb,
                UNIX_REGULAR_FILE_ATTRS,
                Some(ZIP_METHOD_DEFLATE),
                None,
            ));
        }
        let bomb_total = craft_raw_zip(&entries);
        let err2 = import_bot_archive(&bomb_total).unwrap_err();
        assert!(
            matches!(err2, ArchiveError::LimitExceeded { .. }),
            "expected LimitExceeded for >10MB total zip bomb, got {err2:?}"
        );
    }

    #[test]
    fn import_allows_benign_empty_directory_entries_from_standard_zip_tools() {
        let manifest = br#"{"schemaVersion":1,"name":"DirEntriesBot","skills":["lint"]}"#;
        let dir_attrs = 0o04_0755u32 << 16;
        let zip = craft_raw_zip(&[
            (MANIFEST_FILENAME, manifest, UNIX_REGULAR_FILE_ATTRS, None, None),
            ("SOUL.md", b"# Dir Bot", UNIX_REGULAR_FILE_ATTRS, None, None),
            ("memory/", b"", dir_attrs, None, None),
            ("memory/notes.md", b"hello", UNIX_REGULAR_FILE_ATTRS, None, None),
            ("skills/", b"", dir_attrs, None, None),
            ("skills/lint/", b"", dir_attrs, None, None),
            ("skills/lint/SKILL.md", b"# Lint", UNIX_REGULAR_FILE_ATTRS, None, None),
        ]);
        let imported = import_bot_archive(&zip).expect("benign dir entries should be accepted");
        assert_eq!(imported.memory_notes.len(), 1);
        assert_eq!(imported.skills.len(), 1);
        assert_eq!(imported.skills[0].slug, "lint");
    }

    #[test]
    fn import_rejects_corrupted_crc32_and_binary_nul_payloads() {
        let manifest = br#"{"schemaVersion":1,"name":"CorruptBot"}"#;
        let mut zip = craft_raw_zip(&[
            (MANIFEST_FILENAME, manifest, UNIX_REGULAR_FILE_ATTRS, None, None),
            ("SOUL.md", b"# Good text", UNIX_REGULAR_FILE_ATTRS, None, None),
        ]);
        // Corrupt one byte of the STORED SOUL.md payload in place so CRC fails.
        let pos = zip.windows(b"# Good text".len()).position(|w| w == b"# Good text").unwrap();
        zip[pos + 2] ^= 0xFF;
        let err = import_bot_archive(&zip).unwrap_err();
        assert!(
            matches!(err, ArchiveError::InvalidArchive { .. }),
            "expected CRC InvalidArchive error, got {err:?}"
        );

        // NUL byte inside SOUL.md is rejected.
        let nul_zip = craft_raw_zip(&[
            (MANIFEST_FILENAME, manifest, UNIX_REGULAR_FILE_ATTRS, None, None),
            ("SOUL.md", b"hello\0world", UNIX_REGULAR_FILE_ATTRS, None, None),
        ]);
        let err_nul = import_bot_archive(&nul_zip).unwrap_err();
        assert!(
            matches!(err_nul, ArchiveError::InvalidArchive { .. }),
            "expected NUL InvalidArchive error, got {err_nul:?}"
        );
    }

    #[test]
    fn export_blocks_secret_in_manifest_setup_note_and_enforces_skill_script_opt_in() {
        let mut src = sample_source();
        let err = export_bot_archive(
            &src,
            &BotExportOptions {
                setup_note: Some("Use ghp_1234567890abcdefghij1234567890ab to test".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, ArchiveError::SecretsDetected { .. }));

        // Adding a `.mjs` script inside a skill fails when `include_skill_scripts == false`
        // and succeeds when explicitly opted in.
        src.skills[0]
            .files
            .push(("helper.mjs".to_string(), "console.log('ok');\n".to_string()));
        let err_script = export_bot_archive(&src, &BotExportOptions::default()).unwrap_err();
        assert!(matches!(err_script, ArchiveError::UnsafeEntryPath { .. }));

        let ok_script = export_bot_archive(
            &src,
            &BotExportOptions {
                include_skill_scripts: true,
                ..Default::default()
            },
        )
        .expect("opted-in text skill script should export cleanly");
        assert!(ok_script
            .entry_names
            .iter()
            .any(|n| n == "skills/code-review/helper.mjs"));
    }

    #[test]
    fn collect_from_home_and_file_export_import_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "mt-archive-file-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let home = dir.join("bot-home");
        fs::create_dir_all(home.join("memory")).unwrap();
        fs::create_dir_all(home.join("skills").join("audit")).unwrap();
        fs::write(home.join("SOUL.md"), "# File Bot\n\nClean soul.\n").unwrap();
        fs::write(home.join("MEMORY.md"), "# Memory\n\nDetails.\n").unwrap();
        fs::write(home.join("memory").join("ops.md"), "Ops note.\n").unwrap();
        fs::write(
            home.join("skills").join("audit").join("SKILL.md"),
            "# Audit Skill\n",
        )
        .unwrap();

        let bot = BotRecord {
            id: "bot_1".to_string(),
            name: "File Bot".to_string(),
            folder: "file-bot".to_string(),
            home_path: home.display().to_string(),
            role: "Auditor".to_string(),
            avatar: "F".to_string(),
            accent_color: BotAccentColor::Green,
            status: super::super::types::BotStatus::Active,
            agent: super::super::types::BotAgent::Pi,
            provider: None,
            model: None,
            effort: None,
            permission: "acceptEdits".to_string(),
            linked_projects: Vec::new(),
            sessions: Vec::new(),
            active_session_id: None,
            main_session_id: None,
            created_at: 1,
            updated_at: 1,
            auto_resume_on_limit: true,
            look_around: Default::default(),
            terminal_session_ids: Vec::new(),
            imported_from: None,
            disabled_skills: Vec::new(),
            extra: serde_json::Map::new(),
        };

        let source = collect_export_source_from_home(&bot, &home, &[], &[]).unwrap();
        let archive_path = dir.join("file-bot.mtbot.zip");
        export_bot_archive_to_file(
            &source,
            &BotExportOptions {
                include_memory: true,
                ..Default::default()
            },
            &archive_path,
        )
        .unwrap();

        let imported = import_bot_archive_from_file(&archive_path).unwrap();
        assert_eq!(imported.manifest.name, "File Bot");
        assert_eq!(imported.manifest.agent_hint.as_deref(), Some("pi"));
        assert_eq!(imported.memory_notes.len(), 1);
        assert_eq!(imported.skills.len(), 1);
        assert_eq!(imported.skills[0].slug, "audit");

        let _ = fs::remove_dir_all(&dir);
    }
}
