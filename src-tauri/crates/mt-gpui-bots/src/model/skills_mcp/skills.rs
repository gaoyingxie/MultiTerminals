//! Skill slug validation, YAML frontmatter parsing, default templates, and scope filtering.

use mt_plugin_bots::skills_manage::{BotSkillScope, BotSkillSummary};

const SKILL_SLUG_MAX_LEN: usize = 64;
const WINDOWS_RESERVED_SLUGS: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

pub fn slugify_skill_name(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-' {
            if ch == '-' {
                if last_dash { continue; }
                last_dash = true;
            } else {
                last_dash = false;
            }
            out.push(ch);
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches(['-', '_']);
    if trimmed.chars().count() <= SKILL_SLUG_MAX_LEN {
        trimmed.to_string()
    } else {
        trimmed.chars().take(SKILL_SLUG_MAX_LEN).collect::<String>().trim_end_matches(['-', '_']).to_string()
    }
}

pub fn validate_skill_slug(raw: &str) -> Result<String, String> {
    let slug = raw.trim().to_lowercase();
    if slug.is_empty() { return Err("Skill slug is required.".into()); }
    if slug == "." || slug == ".." || slug.contains("..") {
        return Err("Skill slug cannot be \".\" or \"..\" or contain \"..\".".into());
    }
    if slug.contains(['/', '\\']) {
        return Err("Skill slug cannot contain path separators.".into());
    }
    if slug.chars().count() > SKILL_SLUG_MAX_LEN {
        return Err(format!("Skill slug must be {SKILL_SLUG_MAX_LEN} characters or fewer."));
    }
    let mut chars = slug.chars();
    let first = chars.next().ok_or_else(|| "Skill slug is required.".to_string())?;
    let valid_char = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_';
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) || !chars.all(valid_char) {
        return Err("Skill slug must start with a lowercase letter or digit and use only a-z, 0-9, \"-\", or \"_\".".into());
    }
    if WINDOWS_RESERVED_SLUGS.contains(&slug.as_str()) {
        return Err(format!("\"{slug}\" is a reserved Windows device name."));
    }
    Ok(slug)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSkillFrontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
    pub body: String,
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let chars: Vec<char> = s[1..s.len() - 1].chars().collect();
        let (mut out, mut i) = (String::new(), 0);
        while i < chars.len() {
            if chars[i] == '\\' && i + 1 < chars.len() {
                match chars[i + 1] {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    other => { out.push('\\'); out.push(other); }
                }
                i += 2;
            } else {
                out.push(chars[i]);
                i += 1;
            }
        }
        return out;
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("''", "'");
    }
    s.to_string()
}

fn extract_first_heading(markdown: &str) -> Option<String> {
    let mut in_fence = false;
    for line in markdown.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            if let Some(h) = line.strip_prefix("# ") {
                let cleaned = h.trim().trim_end_matches('#').trim();
                if !cleaned.is_empty() { return Some(cleaned.to_string()); }
            }
        }
    }
    None
}

fn parse_yaml_block_scalar(lines: &[&str], start: usize, indicator: &str) -> (String, usize) {
    let mut collected: Vec<(String, bool)> = Vec::new();
    let (mut base_indent, mut j) = (None, start);
    while j < lines.len() {
        let line = lines[j];
        if line.trim().is_empty() {
            collected.push((String::new(), true));
            j += 1;
            continue;
        }
        let indent = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        if indent == 0 { break; }
        let base = *base_indent.get_or_insert(indent);
        collected.push((line[base.min(indent)..].to_string(), false));
        j += 1;
    }
    while collected.last().is_some_and(|(_, blank)| *blank) { collected.pop(); }
    if collected.is_empty() { return (String::new(), j); }
    let value = if indicator.starts_with('|') {
        collected.iter().map(|(t, b)| if *b { "" } else { t.as_str() }).collect::<Vec<_>>().join("\n")
    } else {
        let (mut paras, mut cur) = (Vec::new(), Vec::new());
        for (text, blank) in &collected {
            if *blank {
                if !cur.is_empty() { paras.push(cur.join(" ")); cur.clear(); }
            } else {
                cur.push(text.trim().to_string());
            }
        }
        if !cur.is_empty() { paras.push(cur.join(" ")); }
        paras.join("\n")
    };
    (value.trim().to_string(), j)
}

pub fn parse_skill_frontmatter(markdown: &str) -> ParsedSkillFrontmatter {
    let normalized = markdown.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let close_idx = if lines.first().map(|l| l.trim()) == Some("---") {
        lines.iter().enumerate().skip(1).find(|(_, l)| matches!(l.trim(), "---" | "...")).map(|(i, _)| i)
    } else {
        None
    };
    let Some(close_idx) = close_idx else {
        return ParsedSkillFrontmatter { name: extract_first_heading(&normalized), description: None, body: normalized };
    };
    let fm = &lines[1..close_idx];
    let (mut name, mut description, mut i) = (None, None, 0);
    while i < fm.len() {
        let line = fm[i];
        if line.starts_with([' ', '\t']) || line.trim().is_empty() || line.trim_start().starts_with('#') {
            i += 1;
            continue;
        }
        let Some((key, rest)) = line.split_once(':').filter(|(k, _)| !k.is_empty()) else {
            i += 1;
            continue;
        };
        let (key, rest) = (key.trim(), rest.trim());
        if key != "name" && key != "description" { i += 1; continue; }
        let value = if matches!(rest, "|" | ">" | "|-" | ">-" | "|+" | ">+") {
            let (v, next) = parse_yaml_block_scalar(fm, i + 1, rest);
            i = next;
            v
        } else {
            i += 1;
            unquote_yaml_scalar(rest)
        };
        let cleaned = value.trim();
        if !cleaned.is_empty() {
            if key == "name" && name.is_none() { name = Some(cleaned.to_string()); }
            else if key == "description" && description.is_none() { description = Some(cleaned.to_string()); }
        }
    }
    let body = lines[close_idx + 1..].join("\n").trim_start_matches('\n').to_string();
    ParsedSkillFrontmatter { name, description, body }
}

fn format_title_from_slug(slug: &str) -> String {
    let words: Vec<String> = slug.trim().split(['-', '_']).filter(|w| !w.is_empty()).map(|w| {
        let mut c = w.chars();
        c.next().map(|f| format!("{}{}", f.to_uppercase(), c.as_str())).unwrap_or_default()
    }).collect();
    if words.is_empty() { "New Skill".into() } else { words.join(" ") }
}

fn format_yaml_scalar(value: &str) -> String {
    let single = value.replace(['\r', '\n'], " ").trim().to_string();
    let needs_quotes = single != value.trim()
        || single.chars().any(|c| matches!(c, ':' | '#' | '"' | '\'' | '{' | '}' | '[' | ']' | ',' | '&' | '*' | '!' | '|' | '>' | '%' | '@' | '`'));
    if needs_quotes { format!("\"{}\"", single.replace('\\', "\\\\").replace('"', "\\\"")) } else { single }
}

pub fn build_default_skill_markdown(slug: &str, display_name: Option<&str>, description: Option<&str>) -> String {
    let s = slug.trim().to_lowercase();
    let norm = if s.is_empty() { "new-skill".to_string() } else { s };
    let title = display_name.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
        .unwrap_or_else(|| format_title_from_slug(&norm));
    let desc = description.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
        .unwrap_or_else(|| format!("Guide the bot through {} tasks with repeatable checks.", title.to_lowercase()));
    format!(
        "---\nname: {}\ndescription: {}\n---\n\n# {title}\n\n## When to use\n- Use this skill when handling tasks related to {title}.\n\n## Workflow\n1. Inspect the relevant repository files and context before editing.\n2. Apply focused changes and verify the output against project checks.\n\n## Rules\n- Keep changes minimal and explain any assumptions or skipped checks.\n",
        format_yaml_scalar(&norm),
        format_yaml_scalar(&desc),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SkillScopeCounts {
    pub all: usize,
    pub bot: usize,
    pub project: usize,
    pub global: usize,
    pub enabled: usize,
    pub disabled: usize,
}

pub fn count_skills_by_scope(skills: &[BotSkillSummary]) -> SkillScopeCounts {
    let mut c = SkillScopeCounts { all: skills.len(), ..Default::default() };
    for s in skills {
        match s.scope {
            BotSkillScope::Bot => c.bot += 1,
            BotSkillScope::Project => c.project += 1,
            BotSkillScope::Global => c.global += 1,
        }
        if s.enabled { c.enabled += 1; } else { c.disabled += 1; }
    }
    c
}

fn skill_scope_rank(scope: BotSkillScope) -> u8 {
    match scope { BotSkillScope::Bot => 0, BotSkillScope::Project => 1, BotSkillScope::Global => 2 }
}

pub fn filter_bot_skills(skills: &[BotSkillSummary], scope: Option<BotSkillScope>, query: &str) -> Vec<BotSkillSummary> {
    let q = query.trim().to_lowercase();
    let mut out: Vec<BotSkillSummary> = skills.iter().filter(|s| {
        scope.is_none_or(|sc| s.scope == sc) && (q.is_empty() || [
            s.name.as_str(), s.slug.as_str(), s.description.as_str(),
            s.project_name.as_deref().unwrap_or(""), s.source_label.as_deref().unwrap_or(""),
        ].iter().any(|f| f.to_lowercase().contains(&q)))
    }).cloned().collect();
    out.sort_by(|a, b| {
        skill_scope_rank(a.scope).cmp(&skill_scope_rank(b.scope))
            .then_with(|| b.enabled.cmp(&a.enabled))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.slug.to_lowercase().cmp(&b.slug.to_lowercase()))
            .then_with(|| a.key.cmp(&b.key))
    });
    out
}
