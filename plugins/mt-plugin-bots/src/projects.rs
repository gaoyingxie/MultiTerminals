//! Safe local discovery of linked project instructions and skills for Bot preambles.

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::skills_mount::{read_sorted_skill_subdirs, PROJECT_SKILL_ROOTS};
use super::types::BotLinkedProject;
use super::workspaces::{self, Purposes};

const MAX_SKILLS_PER_PROJECT: usize = 12;
const MAX_SKILL_READ_BYTES: u64 = 8 * 1024;
const MAX_SKILL_DESC_CHARS: usize = 160;
const MAX_PURPOSE_CHARS: usize = 400;
const TOP_LEVEL_INSTRUCTION_FILES: &[&str] = &["AGENTS.md", "CLAUDE.md", "README.md"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredSkill { pub name: String, pub description: String, pub path: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkedProjectContext {
    pub project_id: String, pub name: String, pub path: String, pub exists: bool,
    pub instruction_files: Vec<String>, pub skills: Vec<DiscoveredSkill>,
}

pub fn inspect_linked_projects(projects: &[BotLinkedProject]) -> Vec<LinkedProjectContext> {
    projects.iter().map(inspect_one_project).collect()
}

pub fn format_linked_projects_section(projects: &[BotLinkedProject], purposes: &Purposes, now_ms: u64) -> String {
    let mut out = String::from("## Linked Projects\n");
    if projects.is_empty() {
        out.push_str("- (No projects linked yet.)\n");
        out.push_str(&format_unmatched_section(projects, purposes, now_ms));
        return out;
    }
    for ctx in inspect_linked_projects(projects) {
        let missing = if ctx.exists { "" } else { " *(directory not found)*" };
        out.push_str(&format!("- **{}** (`{}`) [id: {}]{missing}\n", ctx.name, ctx.path, ctx.project_id));
        out.push_str(&format_purpose_line(purposes, &ctx.project_id, now_ms));
        if !ctx.exists { continue; }
        if !ctx.instruction_files.is_empty() {
            let files: Vec<String> = ctx.instruction_files.iter().map(|f| format!("`{f}`")).collect();
            out.push_str(&format!("  - Instruction files: {}\n", files.join(", ")));
        }
        if !ctx.skills.is_empty() {
            out.push_str("  - Skills:\n");
            for skill in &ctx.skills {
                let desc = truncate_chars(skill.description.trim(), MAX_SKILL_DESC_CHARS);
                if desc.is_empty() { out.push_str(&format!("    - `{}`\n", skill.name)); }
                else { out.push_str(&format!("    - `{}` — {desc}\n", skill.name)); }
            }
        }
    }
    out.push_str(&format_unmatched_section(projects, purposes, now_ms));
    out
}

fn purpose_stamp(source: &str, updated_ms: u64, now_ms: u64) -> String {
    let src = if source.is_empty() { "bot" } else { source };
    let age = workspaces::humanize_age(now_ms, updated_ms);
    if age.is_empty() { format!("({src})") } else { format!("({src}, {age})") }
}

fn format_purpose_line(purposes: &Purposes, project_id: &str, now_ms: u64) -> String {
    let Some(p) = purposes.purpose(project_id) else {
        return "  - Purpose: (no purpose recorded — ask the owner before assuming)\n".into();
    };
    let text = truncate_chars(&collapse_whitespace(&p.text), MAX_PURPOSE_CHARS);
    if text.is_empty() {
        return "  - Purpose: (no purpose recorded — ask the owner before assuming)\n".into();
    }
    format!("  - Purpose: {text} {}\n", purpose_stamp(&p.source, p.updated_ms, now_ms))
}

fn format_unmatched_section(projects: &[BotLinkedProject], purposes: &Purposes, now_ms: u64) -> String {
    let linked: Vec<String> = projects.iter().map(|p| p.project_id.clone()).collect();
    let unmatched = purposes.unmatched(&linked);
    if unmatched.is_empty() { return String::new(); }
    let mut out = String::from("\n### Unmatched workspace notes\nSections in `WORKSPACES.md` with no linked project. Ask the owner whether the workspace was removed or renamed before deleting or reassigning them.\n");
    for e in unmatched {
        let text = truncate_chars(&collapse_whitespace(&e.text), MAX_PURPOSE_CHARS);
        let stamp = purpose_stamp(&e.source, e.updated_ms, now_ms);
        if text.is_empty() { out.push_str(&format!("- `{}` {stamp}\n", e.project_id)); }
        else { out.push_str(&format!("- `{}` — {text} {stamp}\n", e.project_id)); }
    }
    out
}

fn inspect_one_project(project: &BotLinkedProject) -> LinkedProjectContext {
    let trimmed = project.path.trim();
    let root = Path::new(trimmed);
    let exists = !trimmed.is_empty() && root.is_dir();
    if !exists {
        return LinkedProjectContext {
            project_id: project.project_id.clone(), name: project.name.clone(), path: project.path.clone(),
            exists: false, instruction_files: Vec::new(), skills: Vec::new(),
        };
    }
    let instruction_files = TOP_LEVEL_INSTRUCTION_FILES.iter()
        .filter(|n| root.join(n).is_file()).map(|n| (*n).to_string()).collect();
    LinkedProjectContext {
        project_id: project.project_id.clone(), name: project.name.clone(), path: project.path.clone(),
        exists: true, instruction_files, skills: discover_skills(root),
    }
}

fn discover_skills(project_root: &Path) -> Vec<DiscoveredSkill> {
    let (mut skills, mut seen) = (Vec::new(), HashSet::new());
    for (top, sub) in PROJECT_SKILL_ROOTS {
        if skills.len() >= MAX_SKILLS_PER_PROJECT { break; }
        for (folder_name, dir_path) in read_sorted_skill_subdirs(&project_root.join(top).join(sub), false, false) {
            if skills.len() >= MAX_SKILLS_PER_PROJECT { break; }
            let skill_md = dir_path.join("SKILL.md");
            if !skill_md.is_file() { continue; }
            let raw = read_prefix_utf8_lossy(&skill_md, MAX_SKILL_READ_BYTES).unwrap_or_default();
            let (fm_name, fm_desc) = parse_skill_frontmatter(&raw);
            let name = fm_name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or(folder_name);
            if !seen.insert(name.to_ascii_lowercase()) { continue; }
            skills.push(DiscoveredSkill {
                name,
                description: fm_desc.map(|s| collapse_whitespace(&s)).unwrap_or_default(),
                path: skill_md.to_string_lossy().into_owned(),
            });
        }
    }
    skills
}

fn read_prefix_utf8_lossy(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    let mut buf = Vec::with_capacity(max_bytes.min(8 * 1024) as usize);
    File::open(path)?.take(max_bytes).read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn parse_skill_frontmatter(raw: &str) -> (Option<String>, Option<String>) {
    let mut lines = raw.strip_prefix('\u{feff}').unwrap_or(raw).lines();
    if lines.next().map(str::trim) != Some("---") { return (None, None); }
    let mut fm_lines = Vec::new();
    let mut closed = false;
    for line in lines {
        if matches!(line.trim(), "---" | "...") { closed = true; break; }
        fm_lines.push(line);
    }
    if !closed { return (None, None); }
    let (mut name, mut desc, mut i) = (None, None, 0usize);
    while i < fm_lines.len() {
        let line = fm_lines[i];
        if line.starts_with([' ', '\t']) || line.trim().is_empty() || line.trim_start().starts_with('#') { i += 1; continue; }
        let Some((k, rest)) = line.split_once(':') else { i += 1; continue };
        let key = k.trim();
        if key != "name" && key != "description" { i += 1; continue; }
        let vt = rest.trim();
        let value = if matches!(vt, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
            let (mut parts, mut j) = (Vec::new(), i + 1);
            while j < fm_lines.len() {
                let next = fm_lines[j];
                if next.starts_with([' ', '\t']) {
                    if !next.trim().is_empty() { parts.push(next.trim()); }
                    j += 1;
                } else if next.trim().is_empty() { j += 1; } else { break; }
            }
            i = j;
            parts.join(" ")
        } else {
            i += 1;
            unquote_yaml_scalar(vt)
        };
        let t = value.trim();
        if key == "name" && name.is_none() && !t.is_empty() { name = Some(t.to_string()); }
        else if key == "description" && desc.is_none() && !t.is_empty() { desc = Some(t.to_string()); }
    }
    (name, desc)
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let (mut out, mut chars) = (String::with_capacity(s.len() - 2), s[1..s.len() - 1].chars());
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n' | 't') => out.push(' '),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => { out.push('\\'); out.push(other); }
                    None => out.push('\\'),
                }
            } else { out.push(ch); }
        }
        return out;
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("''", "'");
    }
    s.to_string()
}

fn collapse_whitespace(input: &str) -> String { input.split_whitespace().collect::<Vec<_>>().join(" ") }

fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars { return input.to_string(); }
    let mut out: String = input.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}
#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use std::fs;
    use std::path::PathBuf;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-projects-test-{}-{}-{}",
            std::process::id(),
            label,
            seq
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn linked(id: &str, name: &str, path: &Path) -> BotLinkedProject {
        BotLinkedProject {
            project_id: id.into(),
            name: name.into(),
            path: path.to_string_lossy().into_owned(),
        }
    }

    #[test]
    fn format_empty_projects_shows_placeholder() {
        let md = format_linked_projects_section(&[], &Purposes::default(), 0);
        assert_eq!(md, "## Linked Projects\n- (No projects linked yet.)\n");
    }

    fn purpose(project_id: &str, text: &str, updated_ms: u64, source: &str) -> workspaces::Purpose {
        workspaces::Purpose {
            project_id: project_id.into(),
            text: text.into(),
            updated_ms,
            source: source.into(),
        }
    }

    #[test]
    fn a_purpose_line_rides_under_its_project_and_absence_is_a_rule() {
        let dir = temp_dir("purpose");
        let projects = vec![
            linked("proj_1", "MultiTerminals", &dir),
            linked("proj_2", "Untold", &dir),
        ];
        let purposes = Purposes {
            entries: vec![purpose("proj_1", "盯构建与发版。\n偶尔看一眼 ISSUE。", 1_000, "owner")],
        };

        let md = format_linked_projects_section(&projects, &purposes, 1_000 + 2 * 3_600_000);
        assert!(md.contains("[id: proj_1]\n  - Purpose: 盯构建与发版。 偶尔看一眼 ISSUE。 (owner, 2h ago)\n"));
        assert!(md.contains("[id: proj_2]\n  - Purpose: (no purpose recorded — ask the owner before assuming)\n"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_long_purpose_is_one_truncated_line() {
        let dir = temp_dir("long-purpose");
        let projects = vec![linked("proj_1", "Repo", &dir)];
        let long = "很长".repeat(400);
        let purposes = Purposes {
            entries: vec![purpose("proj_1", &long, 1_000, "bot")],
        };
        let md = format_linked_projects_section(&projects, &purposes, 1_000);
        let line = md
            .lines()
            .find(|line| line.contains("Purpose:"))
            .expect("purpose line");
        assert!(line.contains("..."));
        assert!(line.chars().count() < MAX_PURPOSE_CHARS + 60);
        assert!(!line.contains('\n'));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unmatched_sections_are_listed_after_the_projects() {
        let dir = temp_dir("unmatched-section");
        let projects = vec![linked("proj_1", "Repo", &dir)];
        let purposes = Purposes {
            entries: vec![
                purpose("proj_1", "still linked", 1_000, "bot"),
                purpose("proj_gone", "the release repo", 1_000, "bot"),
            ],
        };
        let md = format_linked_projects_section(&projects, &purposes, 1_000);
        assert!(md.contains("### Unmatched workspace notes"));
        assert!(md.contains("- `proj_gone` — the release repo (bot, just now)"));
        assert!(md.find("[id: proj_1]").unwrap() < md.find("### Unmatched").unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_directory_reports_exists_false() {
        let missing = std::env::temp_dir().join(format!(
            "mt-bots-projects-does-not-exist-{}",
            std::process::id()
        ));
        let projects = vec![linked("proj_missing", "Ghost Repo", &missing)];
        let inspected = inspect_linked_projects(&projects);
        assert_eq!(inspected.len(), 1);
        assert!(!inspected[0].exists);
        assert!(inspected[0].instruction_files.is_empty());
        assert!(inspected[0].skills.is_empty());

        let md = format_linked_projects_section(&projects, &Purposes::default(), 0);
        assert!(md.contains("## Linked Projects"));
        assert!(md.contains("**Ghost Repo**"));
        assert!(md.contains("proj_missing"));
        assert!(md.contains("directory not found"));
    }

    #[test]
    fn discovers_instruction_files_and_deduped_skills() {
        let dir = temp_dir("discover");
        fs::write(dir.join("AGENTS.md"), "# Agents\n").unwrap();
        fs::write(dir.join("README.md"), "# Readme\n").unwrap();
        // A directory named CLAUDE.md must not be reported as a file.
        fs::create_dir_all(dir.join("CLAUDE.md")).unwrap();

        let agents_review = dir.join(".agents").join("skills").join("code-review");
        fs::create_dir_all(&agents_review).unwrap();
        fs::write(
            agents_review.join("SKILL.md"),
            "\u{feff}---\r\nname: code-review\r\ndescription: \"Review diffs and catch \\\"subtle\\\" bugs\"\r\n---\r\n# Body\r\n",
        )
        .unwrap();

        // Duplicate skill in .claude/skills should be ignored in favor of .agents/skills.
        let claude_dup = dir.join(".claude").join("skills").join("code-review");
        fs::create_dir_all(&claude_dup).unwrap();
        fs::write(
            claude_dup.join("SKILL.md"),
            "---\nname: Code-Review\ndescription: Duplicate that should lose\n---\n",
        )
        .unwrap();

        // Skill with folded block scalar description in .claude/skills.
        let claude_deploy = dir.join(".claude").join("skills").join("deploy-helper");
        fs::create_dir_all(&claude_deploy).unwrap();
        fs::write(
            claude_deploy.join("SKILL.md"),
            "---\nname: deploy-helper\ndescription: >-\n  Verify build outputs\n  before packaging.\n---\nBody\n",
        )
        .unwrap();

        // Skill without frontmatter falls back to folder name.
        let fallback_dir = dir.join(".agents").join("skills").join("fallback-skill");
        fs::create_dir_all(&fallback_dir).unwrap();
        fs::write(fallback_dir.join("SKILL.md"), "# Just markdown without frontmatter\n").unwrap();

        let projects = vec![linked("proj_1", "MultiTerminals", &dir)];
        let inspected = inspect_linked_projects(&projects);
        assert_eq!(inspected.len(), 1);
        let ctx = &inspected[0];
        assert!(ctx.exists);
        assert_eq!(ctx.instruction_files, vec!["AGENTS.md", "README.md"]);
        assert_eq!(ctx.skills.len(), 3);

        assert_eq!(ctx.skills[0].name, "code-review");
        assert_eq!(ctx.skills[0].description, "Review diffs and catch \"subtle\" bugs");
        assert_eq!(ctx.skills[1].name, "fallback-skill");
        assert_eq!(ctx.skills[1].description, "");
        assert_eq!(ctx.skills[2].name, "deploy-helper");
        assert_eq!(ctx.skills[2].description, "Verify build outputs before packaging.");

        let md = format_linked_projects_section(&projects, &Purposes::default(), 0);
        assert!(md.contains("## Linked Projects"));
        assert!(md.contains("**MultiTerminals**"));
        assert!(md.contains("[id: proj_1]"));
        assert!(md.contains("`AGENTS.md`, `README.md`"));
        assert!(md.contains("`code-review` — Review diffs and catch \"subtle\" bugs"));
        assert!(md.contains("`deploy-helper` — Verify build outputs before packaging."));
        assert!(md.contains("`fallback-skill`\n"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn caps_skills_at_twelve_per_project_and_reads_at_most_8kb() {
        let dir = temp_dir("cap");
        for i in 1..=15 {
            let skill_dir = dir
                .join(".agents")
                .join("skills")
                .join(format!("skill-{i:02}"));
            fs::create_dir_all(&skill_dir).unwrap();
            let mut content = format!(
                "---\nname: skill-{i:02}\ndescription: 'Skill number {i}'\n---\n"
            );
            // Pad body well beyond 8 KB to ensure bounded reading works cleanly.
            content.push_str(&"x".repeat(20 * 1024));
            fs::write(skill_dir.join("SKILL.md"), content).unwrap();
        }

        let projects = vec![linked("proj_cap", "BigRepo", &dir)];
        let inspected = inspect_linked_projects(&projects);
        assert_eq!(inspected[0].skills.len(), MAX_SKILLS_PER_PROJECT);
        assert_eq!(inspected[0].skills[0].name, "skill-01");
        assert_eq!(inspected[0].skills[11].name, "skill-12");

        // Verify read_prefix_utf8_lossy strictly caps bytes read to 8 KB.
        let sample_path = dir.join(".agents").join("skills").join("skill-01").join("SKILL.md");
        let snippet = read_prefix_utf8_lossy(&sample_path, MAX_SKILL_READ_BYTES).unwrap();
        assert!(snippet.len() <= MAX_SKILL_READ_BYTES as usize);

        let _ = fs::remove_dir_all(&dir);
    }
}
