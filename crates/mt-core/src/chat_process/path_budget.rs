//! Bounded child `PATH` for agent launches on Windows.
//!
//! Windows caps a child environment block at 32,767 UTF-16 units; an oversized
//! PATH (or duplicate `Path`/`PATH` aliases) can fail CreateProcess with
//! `0xC0000017`. Clean short paths pass through untouched.

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

pub(crate) const WINDOWS_SAFE_PATH_MAX_UNITS: usize = 30_720;
pub(crate) const WINDOWS_ENV_BLOCK_MAX_UNITS: usize = 32_767;

const TOOL_MARKERS: &[&str] = &[
    "node.exe", "npm.cmd", "npx.cmd", "pnpm.cmd", "yarn.cmd", "bun.exe", "git.exe",
    "pi.cmd", "pi.exe", "claude.exe", "claude.cmd", "codex.exe", "codex.cmd", "pwsh.exe",
];

fn clean_segment(segment: &str) -> &str {
    let trimmed = segment.trim();
    trimmed.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(trimmed).trim()
}
fn units(text: &str) -> usize { text.encode_utf16().count() }
fn joined_units(segments: &[String]) -> usize {
    segments.iter().map(|s| units(s)).sum::<usize>() + segments.len().saturating_sub(1)
}

/// Normalized Windows PATH entry identity: quotes, slash direction and trailing
/// separators ignored, case-folded; `C:` and `C:\` remain distinct.
pub(crate) fn normalize_windows_path_key(segment: &str) -> String {
    let unquoted = clean_segment(segment).replace('/', "\\");
    if unquoted.is_empty() { return String::new(); }
    let stripped = unquoted.trim_end_matches('\\');
    if stripped.is_empty() { return "\\".to_string(); }
    if stripped.len() == 2 && stripped.as_bytes()[1] == b':' && stripped.len() != unquoted.len() {
        format!("{stripped}\\").to_lowercase()
    } else {
        stripped.to_lowercase()
    }
}
fn normalized_set(dirs: &[String]) -> HashSet<String> {
    dirs.iter().map(|d| normalize_windows_path_key(d)).filter(|k| !k.is_empty()).collect()
}

pub(crate) struct PathFitOptions<'a> {
    pub max_units: usize,
    pub critical_dirs: &'a [String],
    pub protected_dirs: &'a [String],
    pub exists: &'a dyn Fn(&str) -> bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FittedPath {
    pub segments: Vec<String>,
    pub original_entries: usize,
    pub original_chars: usize,
    pub kept_chars: usize,
    pub trimmed: bool,
}

/// Deduplicates entries in first-seen order and trims only over `max_units`.
pub(crate) fn fit_windows_path_segments(segments: &[String], options: &PathFitOptions<'_>) -> FittedPath {
    let original_chars = joined_units(segments);
    let (critical, protected) = (normalized_set(options.critical_dirs), normalized_set(options.protected_dirs));
    let mut seen = HashSet::new();
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut total = 0usize;
    for raw in segments {
        let segment = raw.trim();
        let key = normalize_windows_path_key(segment);
        if key.is_empty() || !seen.insert(key.clone()) { continue; }
        total += units(segment) + usize::from(!entries.is_empty());
        entries.push((segment.to_string(), key));
    }
    if total <= options.max_units {
        return FittedPath {
            kept_chars: total, original_entries: segments.len(), original_chars,
            segments: entries.into_iter().map(|(segment, _)| segment).collect(), trimmed: false,
        };
    }
    // Nonexistent non-key dirs go first, then late non-key dirs, then tool dirs;
    // critical target/system dirs are kept longest.
    let ranks: Vec<u8> = entries.iter().map(|(segment, key)| {
        if critical.contains(key) { 0 }
        else if protected.contains(key) { 1 }
        else if (options.exists)(clean_segment(segment)) { 2 }
        else { 3 }
    }).collect();
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by(|&a, &b| ranks[b].cmp(&ranks[a]).then(b.cmp(&a)));
    let mut kept = vec![true; entries.len()];
    let mut count = entries.len();
    for idx in order {
        if total <= options.max_units { break; }
        kept[idx] = false;
        total = total.saturating_sub(units(&entries[idx].0) + usize::from(count > 1));
        count -= 1;
    }
    FittedPath {
        segments: entries.into_iter().zip(kept).filter_map(|((s, _), keep)| keep.then_some(s)).collect(),
        original_entries: segments.len(), original_chars, kept_chars: total, trimmed: true,
    }
}

pub(crate) struct PathBudgetOptions<'a> {
    pub max_units: usize,
    pub env_block_units: usize,
    pub critical_dirs: &'a [String],
    pub protected_dirs: &'a [String],
    pub exists: &'a dyn Fn(&str) -> bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BoundPathEnv {
    pub path_key: String,
    pub path_value: String,
    pub removed_keys: Vec<String>,
    pub changed: bool,
    pub fitted: FittedPath,
}

/// Collapses every case-insensitive PATH alias into one entry that leaves room
/// for the rest of the Windows environment block.
pub(crate) fn bound_windows_path_env(env: &[(String, String)], options: &PathBudgetOptions<'_>) -> Option<BoundPathEnv> {
    let aliases: Vec<(&str, &str)> = env.iter().filter(|(key, _)| key.eq_ignore_ascii_case("path"))
        .map(|(key, value)| (key.as_str(), value.as_str())).collect();
    let (path_key, canonical_value) = *aliases.first()?;
    let mut segments = Vec::new();
    for (_, value) in &aliases { segments.extend(value.split(';').map(str::to_string)); }
    let other_units: usize = env.iter().filter(|(key, _)| !key.eq_ignore_ascii_case("path"))
        .map(|(key, value)| units(key) + 1 + units(value) + 1).sum();
    let fixed = units(path_key).saturating_add(3); // '=' plus two trailing NULs
    let available = options.env_block_units.saturating_sub(other_units.saturating_add(fixed));
    let fitted = fit_windows_path_segments(&segments, &PathFitOptions {
        max_units: options.max_units.min(available),
        critical_dirs: options.critical_dirs, protected_dirs: options.protected_dirs, exists: options.exists,
    });
    let path_value = fitted.segments.join(";");
    let removed_keys: Vec<String> = aliases.iter().skip(1).map(|(key, _)| (*key).to_string()).collect();
    let changed = !removed_keys.is_empty() || path_value != canonical_value;
    Some(BoundPathEnv { path_key: path_key.to_string(), path_value, removed_keys, changed, fitted })
}

/// Writes a bounded plan into a `Command` using one PATH-like variable only.
pub(crate) fn apply_env_plan_to_command(command: &mut Command, env: &[(String, String)], plan: &BoundPathEnv) {
    if !plan.changed { return; }
    for (key, _) in env.iter().filter(|(key, _)| key.eq_ignore_ascii_case("path")) {
        command.env_remove(key);
    }
    command.env(&plan.path_key, &plan.path_value);
}

fn env_value<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter().find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim()).filter(|value| !value.is_empty())
}
fn join_path(base: &str, child: &str) -> String {
    let base = base.trim().trim_end_matches(['\\', '/']);
    let sep = if base.contains('\\') { '\\' } else { '/' };
    format!("{base}{sep}{child}")
}
fn program_dir(program: Option<&str>) -> Option<String> {
    let program = clean_segment(program?);
    let idx = program.rfind(['\\', '/'])?;
    let dir = program[..idx].trim_end_matches(['\\', '/']);
    if dir.is_empty() { None }
    else if dir.len() == 2 && dir.as_bytes()[1] == b':' { Some(format!("{dir}\\")) }
    else { Some(dir.to_string()) }
}
fn critical_dirs(program: Option<&str>, env: &[(String, String)]) -> Vec<String> {
    let mut dirs = Vec::new();
    if let Some(dir) = program_dir(program) { dirs.push(dir); }
    let root = env_value(env, "SystemRoot").or_else(|| env_value(env, "WINDIR")).unwrap_or("C:\\Windows");
    let system32 = join_path(root, "System32");
    dirs.push(root.to_string());
    dirs.push(system32.clone());
    dirs.push(join_path(&system32, "Wbem"));
    dirs.push(join_path(&join_path(&system32, "WindowsPowerShell"), "v1.0"));
    if let Some(pf) = env_value(env, "ProgramFiles") {
        dirs.push(join_path(&join_path(pf, "PowerShell"), "7"));
    }
    dirs
}
fn protected_dirs(env: &[(String, String)]) -> Vec<String> {
    let mut dirs = Vec::new();
    for name in ["NVM_SYMLINK", "NVM_HOME", "VOLTA_HOME", "FNM_DIR", "PNPM_HOME", "npm_config_prefix"] {
        if let Some(value) = env_value(env, name) { dirs.push(value.to_string()); }
    }
    for base in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(pf) = env_value(env, base) {
            for child in ["nodejs", "Git\\cmd", "Git\\bin", "PowerShell\\7", "PowerShell\\7-preview"] {
                dirs.push(join_path(pf, child));
            }
        }
    }
    for (name, child) in [
        ("APPDATA", "npm"), ("LOCALAPPDATA", "pnpm"), ("LOCALAPPDATA", "Yarn\\bin"),
        ("USERPROFILE", ".bun\\bin"), ("USERPROFILE", ".cargo\\bin"),
        ("USERPROFILE", "scoop\\shims"), ("ProgramData", "chocolatey\\bin"),
    ] {
        if let Some(base) = env_value(env, name) { dirs.push(join_path(base, child)); }
    }
    dirs
}

/// Windows-only launch hook: bounds inherited PATH on every agent child; no-op
/// on other platforms and untouched for clean short paths.
pub(crate) fn apply_path_budget_to_command(command: &mut Command, program: Option<&str>) {
    if !cfg!(windows) { return; }
    let env: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect();
    let critical = critical_dirs(program, &env);
    let mut protected = protected_dirs(&env);
    let block_units = env.iter().map(|(k, v)| units(k) + 1 + units(v) + 1).sum::<usize>() + 1;
    let path_units: usize = env.iter().filter(|(key, _)| key.eq_ignore_ascii_case("path"))
        .map(|(_, value)| units(value)).sum();
    if block_units > WINDOWS_ENV_BLOCK_MAX_UNITS || path_units > WINDOWS_SAFE_PATH_MAX_UNITS {
        let is_file = |path: &str| Path::new(path).is_file();
        for (_, value) in env.iter().filter(|(key, _)| key.eq_ignore_ascii_case("path")) {
            for dir in value.split(';') {
                let dir = clean_segment(dir);
                if !dir.is_empty() && TOOL_MARKERS.iter().any(|name| is_file(&join_path(dir, name))) {
                    protected.push(dir.to_string());
                }
            }
        }
    }
    let exists = |path: &str| Path::new(path).is_dir();
    let options = PathBudgetOptions {
        max_units: WINDOWS_SAFE_PATH_MAX_UNITS, env_block_units: WINDOWS_ENV_BLOCK_MAX_UNITS,
        critical_dirs: &critical, protected_dirs: &protected, exists: &exists,
    };
    let Some(plan) = bound_windows_path_env(&env, &options) else { return; };
    if plan.fitted.trimmed {
        crate::log::log("chat", "trimmed Windows PATH before starting agent process", Some(&format!(
            "entries={}->{} chars={}->{}",
            plan.fitted.original_entries, plan.fitted.segments.len(),
            plan.fitted.original_chars, plan.fitted.kept_chars
        )));
    }
    apply_env_plan_to_command(command, &env, &plan);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn fit_with(
        segments: &[&str],
        max_units: usize,
        critical: &[String],
        protected: &[String],
        exists: &dyn Fn(&str) -> bool,
    ) -> FittedPath {
        fit_windows_path_segments(
            &strings(segments),
            &PathFitOptions {
                max_units,
                critical_dirs: critical,
                protected_dirs: protected,
                exists,
            },
        )
    }

    fn always(_: &str) -> bool {
        true
    }

    #[test]
    fn short_windows_path_keeps_order_without_loss() {
        let input = ["C:\\Tools", "C:\\Windows\\System32", "C:\\Program Files\\Git\\cmd"];
        let out = fit_with(&input, 4096, &[], &[], &always);
        assert_eq!(out.segments, strings(&input));
        assert!(!out.trimmed);
        assert_eq!(out.original_entries, 3);
        assert_eq!(out.original_chars, out.kept_chars);
    }

    #[test]
    fn windows_path_dedupes_case_and_trailing_slashes_but_keeps_distinct_roots() {
        let out = fit_with(
            &[
                "C:\\Tools\\",
                "c:/tools",
                "\"C:/Tools/\"",
                "\\",
                "C:",
                "C:\\",
                "C:/Other/",
            ],
            4096,
            &[],
            &[],
            &always,
        );
        assert_eq!(
            out.segments,
            strings(&["C:\\Tools\\", "\\", "C:", "C:\\", "C:/Other/"])
        );
        assert!(!out.trimmed);
        assert_eq!(normalize_windows_path_key("C:"), "c:");
        assert_eq!(normalize_windows_path_key("C:\\"), "c:\\");
        assert_eq!(normalize_windows_path_key("\"C:/Tools/\""), "c:\\tools");
    }

    #[test]
    fn windows_env_collapses_path_aliases_and_preserves_short_values() {
        let critical: Vec<String> = Vec::new();
        let protected: Vec<String> = Vec::new();
        let options = PathBudgetOptions {
            max_units: WINDOWS_SAFE_PATH_MAX_UNITS,
            env_block_units: WINDOWS_ENV_BLOCK_MAX_UNITS,
            critical_dirs: &critical,
            protected_dirs: &protected,
            exists: &always,
        };
        let env = vec![
            ("Path".to_string(), "C:\\Tools;C:\\Other".to_string()),
            ("PATH".to_string(), "c:/tools;D:\\Extra".to_string()),
            ("KEEP".to_string(), "yes".to_string()),
        ];
        let plan = bound_windows_path_env(&env, &options).expect("plan");
        assert_eq!(plan.path_key, "Path");
        assert_eq!(plan.removed_keys, vec!["PATH".to_string()]);
        assert_eq!(plan.path_value, "C:\\Tools;C:\\Other;D:\\Extra");
        assert!(plan.changed);
        assert!(!plan.fitted.trimmed);

        let single = vec![("Path".to_string(), "C:\\Tools;C:\\Other".to_string())];
        let clean = bound_windows_path_env(&single, &options).expect("clean plan");
        assert!(!clean.changed);
        assert_eq!(clean.path_value, "C:\\Tools;C:\\Other");
        assert!(clean.removed_keys.is_empty());
    }

    #[test]
    fn windows_env_budget_leaves_room_for_the_rest_of_the_block() {
        let critical = strings(&["C:\\Windows\\System32"]);
        let protected: Vec<String> = Vec::new();
        let filler = "x".repeat(32_600);
        let env = vec![
            ("BIG".to_string(), filler),
            (
                "Path".to_string(),
                format!("C:\\Windows\\System32;C:\\junk\\{}", "z".repeat(5000)),
            ),
        ];
        let options = PathBudgetOptions {
            max_units: WINDOWS_SAFE_PATH_MAX_UNITS,
            env_block_units: WINDOWS_ENV_BLOCK_MAX_UNITS,
            critical_dirs: &critical,
            protected_dirs: &protected,
            exists: &always,
        };
        let plan = bound_windows_path_env(&env, &options).expect("plan");
        assert!(plan.fitted.trimmed);
        let block_total = 1
            + units("BIG")
            + 1
            + units(&env[0].1)
            + 1
            + units(&plan.path_key)
            + 1
            + units(&plan.path_value)
            + 1;
        assert!(block_total <= WINDOWS_ENV_BLOCK_MAX_UNITS, "{block_total}");
        assert!(plan.fitted.kept_chars <= 155);
        assert_eq!(plan.path_value, "C:\\Windows\\System32");
    }

    #[test]
    fn overlong_path_stays_within_budget_and_keeps_target_and_system_dirs() {
        let critical = strings(&[
            "C:\\Agents\\pi",
            "C:\\Windows",
            "C:\\Windows\\System32",
            "C:\\Windows\\System32\\Wbem",
            "C:\\Windows\\System32\\WindowsPowerShell\\v1.0",
        ]);
        let protected = strings(&["C:\\nodejs", "C:\\Git\\cmd"]);
        let mut segments = vec![
            "C:\\Agents\\pi".to_string(),
            "C:\\Windows\\System32".to_string(),
        ];
        for i in 0..200 {
            segments.push(format!("C:\\junk\\{i:03}\\{}", "z".repeat(40)));
        }
        segments.push("C:\\nodejs".to_string());
        segments.push("C:\\Git\\cmd".to_string());
        segments.push("C:\\Windows\\System32\\Wbem".to_string());
        segments
            .push("C:\\Windows\\System32\\WindowsPowerShell\\v1.0".to_string());
        segments.push("C:\\Windows".to_string());
        let input = segments.clone();
        let missing = |_: &str| false;
        let out = fit_windows_path_segments(
            &input,
            &PathFitOptions {
                max_units: 180,
                critical_dirs: &critical,
                protected_dirs: &protected,
                exists: &missing,
            },
        );
        assert!(out.trimmed);
        assert!(out.kept_chars <= 180);
        assert_eq!(joined_units(&out.segments), out.kept_chars);
        for dir in critical.iter().chain(protected.iter()) {
            assert!(
                out.segments
                    .iter()
                    .any(|segment| normalize_windows_path_key(segment)
                        == normalize_windows_path_key(dir)),
                "missing {dir}"
            );
        }
        assert!(!out.segments.iter().any(|segment| segment.contains("junk")));
        assert!(out.kept_chars < out.original_chars);
        let positions: Vec<usize> = out
            .segments
            .iter()
            .map(|segment| segments.iter().position(|item| item == segment).expect("in input"))
            .collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn missing_dirs_are_dropped_before_existing_ones() {
        let critical = strings(&["C:\\Windows\\System32"]);
        let protected: Vec<String> = Vec::new();
        let existing = strings(&["C:\\Real"]);
        let exists = |path: &str| {
            existing
                .iter()
                .any(|item| normalize_windows_path_key(item) == normalize_windows_path_key(path))
        };
        let input = ["C:\\Ghost-Long", "C:\\Real", "C:\\Windows\\System32"];
        let out = fit_with(&input, 27, &critical, &protected, &exists);
        assert!(out.trimmed);
        assert_eq!(out.segments, strings(&["C:\\Real", "C:\\Windows\\System32"]));
        assert_eq!(out.kept_chars, 27);

        let out = fit_with(&input, 19, &critical, &protected, &exists);
        assert_eq!(out.segments, strings(&["C:\\Windows\\System32"]));
        assert_eq!(out.kept_chars, 19);
    }

    #[test]
    fn extreme_values_and_empty_entries_stay_bounded() {
        let critical = strings(&["C:\\Windows\\System32"]);
        let protected: Vec<String> = Vec::new();
        let huge = format!("C:\\{}", "x".repeat(100_000));
        let input = vec![
            String::new(),
            "   ".to_string(),
            huge.clone(),
            "C:\\Windows\\System32".to_string(),
        ];
        let out = fit_windows_path_segments(
            &input,
            &PathFitOptions {
                max_units: 64,
                critical_dirs: &critical,
                protected_dirs: &protected,
                exists: &always,
            },
        );
        assert!(out.trimmed);
        assert_eq!(out.segments, strings(&["C:\\Windows\\System32"]));
        assert!(out.kept_chars <= 64);

        let huge_critical = strings(&[&huge]);
        let out = fit_with(&[&huge], 100, &huge_critical, &protected, &always);
        assert!(out.trimmed);
        assert!(out.segments.is_empty());
        assert_eq!(out.kept_chars, 0);

        let out = fit_with(&["C:\\a", "C:\\b"], 0, &[], &[], &always);
        assert!(out.segments.is_empty());

        let out = fit_with(&["", " ", "", "  "], 100, &[], &[], &always);
        assert!(out.segments.is_empty());
        assert!(!out.trimmed);

        // Windows budgets UTF-16 code units, not UTF-8 bytes or scalar count.
        let out = fit_with(&["C:\\😀😀😀😀"], 10, &[], &[], &always);
        assert!(out.trimmed);
        assert!(out.segments.is_empty());
    }

    #[test]
    fn default_critical_dirs_include_target_program_and_system_layout() {
        let env = vec![
            ("SystemRoot".to_string(), "D:\\Win".to_string()),
            ("ProgramFiles".to_string(), "D:\\Program Files".to_string()),
        ];
        let dirs = critical_dirs(Some("E:\\agents\\bin\\pi.cmd"), &env);
        let keys: Vec<String> = dirs
            .iter()
            .map(|dir| normalize_windows_path_key(dir))
            .collect();
        for expected in [
            "E:\\agents\\bin",
            "D:\\Win",
            "D:\\Win\\System32",
            "D:\\Win\\System32\\Wbem",
            "D:\\Win\\System32\\WindowsPowerShell\\v1.0",
        ] {
            assert!(
                keys.contains(&normalize_windows_path_key(expected)),
                "missing {expected}: {keys:?}"
            );
        }
    }

    #[test]
    fn apply_plan_writes_one_bounded_path_alias_to_command() {
        let critical = strings(&["C:\\Windows\\System32"]);
        let protected: Vec<String> = Vec::new();
        let env = vec![
            (
                "Path".to_string(),
                format!("C:\\Windows\\System32;C:\\junk\\{}", "z".repeat(5000)),
            ),
            ("PATH".to_string(), "c:/windows/system32".to_string()),
        ];
        let options = PathBudgetOptions {
            max_units: 256,
            env_block_units: WINDOWS_ENV_BLOCK_MAX_UNITS,
            critical_dirs: &critical,
            protected_dirs: &protected,
            exists: &always,
        };
        let plan = bound_windows_path_env(&env, &options).expect("plan");
        assert!(plan.fitted.trimmed);
        assert!(plan.path_value.encode_utf16().count() <= 256);
        assert!(plan.path_value.to_lowercase().contains("system32"));
        assert!(plan.fitted.kept_chars < plan.fitted.original_chars);
        assert!(plan.fitted.segments.len() < plan.fitted.original_entries);

        let mut command = Command::new("cmd");
        apply_env_plan_to_command(&mut command, &env, &plan);
        let path_entries: Vec<_> = command
            .get_envs()
            .filter(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case("path"))
            .collect();
        let present: Vec<_> = path_entries
            .iter()
            .filter(|(_, value)| value.is_some())
            .collect();
        assert_eq!(present.len(), 1);
        assert_eq!(present[0].0, std::ffi::OsStr::new(&plan.path_key));
        assert_eq!(
            present[0].1.and_then(|value| value.to_str()),
            Some(plan.path_value.as_str())
        );
    }

    #[cfg(windows)]
    #[test]
    fn agent_command_uses_windows_path_budget_hook() {
        let cwd = std::env::current_dir().expect("cwd");
        let command = super::super::spawn::agent_command(
            "C:\\Tools\\pi.cmd",
            &[],
            &cwd.to_string_lossy(),
        )
        .expect("agent command");
        let present = command
            .get_envs()
            .filter(|(key, value)| {
                key.to_string_lossy().eq_ignore_ascii_case("path") && value.is_some()
            })
            .count();
        assert!(present <= 1, "agent command must keep one PATH alias");
    }
}
