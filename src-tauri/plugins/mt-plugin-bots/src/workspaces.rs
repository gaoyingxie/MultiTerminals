//! Per-bot `WORKSPACES.md`: what each linked project is *for*.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::store::atomic_write;

pub const FILE_NAME: &str = "WORKSPACES.md";
const MARKER_PREFIX: &str = "_updated:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Purpose {
    pub project_id: String,
    pub text: String,
    pub updated_ms: u64,
    pub source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Purposes {
    pub entries: Vec<Purpose>,
}

impl Purposes {
    pub fn purpose(&self, project_id: &str) -> Option<&Purpose> {
        self.entries.iter().find(|e| e.project_id == project_id)
    }
    pub fn unmatched<'a>(&'a self, linked: &'a [String]) -> Vec<&'a Purpose> {
        self.entries.iter().filter(|e| !linked.iter().any(|id| id == &e.project_id)).collect()
    }
}

fn path_for(bot_home: &Path) -> PathBuf { bot_home.join(FILE_NAME) }

pub fn read(bot_home: &Path) -> Purposes {
    fs::read_to_string(path_for(bot_home)).map(|raw| parse(&raw)).unwrap_or_default()
}

pub fn parse(raw: &str) -> Purposes {
    let (mut entries, mut current): (Vec<Purpose>, Option<(String, Vec<String>)>) = (Vec::new(), None);
    let flush = |cur: &mut Option<(String, Vec<String>)>, out: &mut Vec<Purpose>| {
        let Some((project_id, lines)) = cur.take() else { return };
        if out.iter().any(|e| e.project_id == project_id) { return; }
        let (text, updated_ms, source) = split_marker(&lines);
        out.push(Purpose { project_id, text, updated_ms, source });
    };
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("### ") {
            flush(&mut current, &mut entries);
            current = Some((rest.trim().trim_matches('`').trim().to_string(), Vec::new()));
        } else if let Some((_, lines)) = current.as_mut() {
            lines.push(line.to_string());
        }
    }
    flush(&mut current, &mut entries);
    entries.retain(|e| !e.project_id.is_empty());
    Purposes { entries }
}

fn split_marker(lines: &[String]) -> (String, u64, String) {
    let (mut text, mut updated_ms, mut source) = (Vec::new(), 0u64, String::new());
    for line in lines {
        let trimmed = line.trim();
        if updated_ms == 0 && trimmed.starts_with(MARKER_PREFIX) {
            let marker = trimmed.trim_start_matches(MARKER_PREFIX).trim().trim_end_matches('_').trim();
            let mut parts = marker.split_whitespace();
            if let Some(ms) = parts.next() { updated_ms = ms.parse::<u64>().unwrap_or(0); }
            source = parts.next().unwrap_or("").to_string();
        } else {
            text.push(line.clone());
        }
    }
    (text.join("\n").trim().to_string(), updated_ms, source)
}

pub fn render(purposes: &Purposes) -> String {
    let mut out = String::from("# Workspaces\n");
    if purposes.entries.is_empty() {
        out.push_str("\n_No workspace purposes recorded yet._\n");
        return out;
    }
    for e in &purposes.entries {
        out.push_str(&format!("\n### {}\n{MARKER_PREFIX} {} {}_\n",
            e.project_id, e.updated_ms, if e.source.is_empty() { "bot" } else { &e.source }));
        if !e.text.is_empty() { out.push_str(&e.text); out.push('\n'); }
    }
    out
}

pub fn set_purpose(bot_home: &Path, project_id: &str, text: &str, source: &str, now_ms: u64) -> Result<Purposes, String> {
    let project_id = project_id.trim();
    if project_id.is_empty() { return Err("missing required field 'projectId'".into()); }
    let body = text.trim();
    if body.is_empty() { return clear(bot_home, project_id); }
    let mut purposes = read(bot_home);
    let entry = Purpose { project_id: project_id.into(), text: body.into(), updated_ms: now_ms, source: source.trim().into() };
    match purposes.entries.iter_mut().find(|e| e.project_id == project_id) {
        Some(existing) => *existing = entry,
        None => purposes.entries.push(entry),
    }
    write(bot_home, &purposes)?;
    Ok(purposes)
}

pub fn clear(bot_home: &Path, project_id: &str) -> Result<Purposes, String> {
    let project_id = project_id.trim();
    if project_id.is_empty() { return Err("missing required field 'projectId'".into()); }
    let mut purposes = read(bot_home);
    let before = purposes.entries.len();
    purposes.entries.retain(|e| e.project_id != project_id);
    if purposes.entries.len() != before { write(bot_home, &purposes)?; }
    Ok(purposes)
}

fn write(bot_home: &Path, purposes: &Purposes) -> Result<(), String> {
    fs::create_dir_all(bot_home).map_err(|e| format!("failed to create {}: {e}", bot_home.display()))?;
    let path = path_for(bot_home);
    atomic_write(&path, render(purposes).as_bytes()).map_err(|e| format!("failed to write {}: {e}", path.display()))
}

pub fn humanize_age(now_ms: u64, updated_ms: u64) -> String {
    if updated_ms == 0 || updated_ms > now_ms { return String::new(); }
    let minutes = (now_ms - updated_ms) / 60_000;
    if minutes < 1 { return "just now".into(); }
    if minutes < 60 { return format!("{minutes}m ago"); }
    let hours = minutes / 60;
    if hours < 48 { format!("{hours}h ago") } else { format!("{}d ago", hours / 24) }
}
#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-workspaces-test-{}-{}-{}",
            std::process::id(),
            label,
            seq
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_file_is_an_empty_set() {
        let dir = temp_dir("missing");
        assert!(read(&dir).entries.is_empty());
    }

    #[test]
    fn writing_a_purpose_round_trips_through_the_file() {
        let dir = temp_dir("roundtrip");
        set_purpose(&dir, "proj_a", "盯构建与发版。\n", "bot", 1_000).unwrap();
        let text = fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        assert!(text.starts_with("# Workspaces\n"));
        assert!(text.contains("### proj_a\n_updated: 1000 bot_\n盯构建与发版。\n"));

        let reread = read(&dir);
        let entry = reread.purpose("proj_a").unwrap();
        assert_eq!(entry.text, "盯构建与发版。");
        assert_eq!(entry.updated_ms, 1_000);
        assert_eq!(entry.source, "bot");
    }

    #[test]
    fn a_second_project_appends_and_an_existing_one_is_replaced_in_place() {
        let dir = temp_dir("append");
        set_purpose(&dir, "proj_a", "first", "bot", 1_000).unwrap();
        set_purpose(&dir, "proj_b", "second", "owner", 2_000).unwrap();
        assert_eq!(
            read(&dir)
                .entries
                .iter()
                .map(|entry| entry.project_id.clone())
                .collect::<Vec<_>>(),
            vec!["proj_a".to_string(), "proj_b".to_string()]
        );

        set_purpose(&dir, "proj_a", "revised", "owner", 3_000).unwrap();
        let purposes = read(&dir);
        assert_eq!(
            purposes
                .entries
                .iter()
                .map(|entry| entry.project_id.clone())
                .collect::<Vec<_>>(),
            vec!["proj_a".to_string(), "proj_b".to_string()]
        );
        assert_eq!(purposes.purpose("proj_a").unwrap().text, "revised");
        assert_eq!(purposes.purpose("proj_a").unwrap().source, "owner");
    }

    #[test]
    fn an_empty_purpose_removes_the_section() {
        let dir = temp_dir("clear");
        set_purpose(&dir, "proj_a", "keep me", "bot", 1_000).unwrap();
        set_purpose(&dir, "proj_b", "remove me", "bot", 1_000).unwrap();
        set_purpose(&dir, "proj_b", "   ", "bot", 2_000).unwrap();
        let purposes = read(&dir);
        assert!(purposes.purpose("proj_b").is_none());
        assert_eq!(purposes.purpose("proj_a").unwrap().text, "keep me");
        clear(&dir, "proj_a").unwrap();
        assert!(read(&dir).entries.is_empty());
    }

    #[test]
    fn a_hand_edited_file_keeps_its_body_and_tolerates_junk() {
        let raw = "# Workspaces\n\n### proj_x\n_updated: not-a-number owner_\n\
                   line one\nline two\n\n### proj_y\nno marker at all\n\n### \norphan heading\n";
        let purposes = parse(raw);
        assert_eq!(purposes.entries.len(), 2);
        let x = purposes.purpose("proj_x").unwrap();
        assert_eq!(x.text, "line one\nline two");
        assert_eq!(x.updated_ms, 0);
        assert_eq!(x.source, "owner");
        let y = purposes.purpose("proj_y").unwrap();
        assert_eq!(y.text, "no marker at all");
        assert_eq!(y.source, "");
    }

    #[test]
    fn a_duplicated_heading_keeps_the_first_section() {
        let raw = "### proj_a\nfirst\n### proj_a\nsecond\n";
        let purposes = parse(raw);
        assert_eq!(purposes.entries.len(), 1);
        assert_eq!(purposes.purpose("proj_a").unwrap().text, "first");
    }

    #[test]
    fn unmatched_sections_are_the_ones_no_longer_linked() {
        let dir = temp_dir("unmatched");
        set_purpose(&dir, "proj_a", "a", "bot", 1_000).unwrap();
        set_purpose(&dir, "proj_gone", "gone", "bot", 2_000).unwrap();
        let purposes = read(&dir);
        let linked = vec!["proj_a".to_string()];
        let unmatched = purposes.unmatched(&linked);
        assert_eq!(unmatched.len(), 1);
        assert_eq!(unmatched[0].project_id, "proj_gone");
        assert_eq!(unmatched[0].text, "gone");
    }

    #[test]
    fn ages_read_the_way_a_preamble_line_needs_them() {
        assert_eq!(humanize_age(1_000, 900), "just now");
        assert_eq!(humanize_age(10 * 60_000, 0), "");
        assert_eq!(humanize_age(13 * 60_000, 60_000), "12m ago");
        assert_eq!(humanize_age(6 * 3_600_000, 3_600_000), "5h ago");
        assert_eq!(humanize_age(4 * 86_400_000, 86_400_000), "3d ago");
    }
}
