//! Session naming, command ranking, composer completion, prompt recall, and per-session drafts.

use std::sync::OnceLock;

use regex::Regex;

use super::types::ChatCommand;
use super::util::compile_regex;

fn re_cached(slot: &'static OnceLock<Option<Regex>>, pat: &str) -> Option<&'static Regex> {
    slot.get_or_init(|| compile_regex(pat)).as_ref()
}

pub fn auto_title(text: &str) -> String {
    let line = text.split('\n').map(str::trim).find(|e| !e.is_empty() && !e.starts_with('/')).unwrap_or("");
    static MENTION: OnceLock<Option<Regex>> = OnceLock::new();
    static HEADING: OnceLock<Option<Regex>> = OnceLock::new();
    static LINK: OnceLock<Option<Regex>> = OnceLock::new();
    let mut title = re_cached(&MENTION, r"^(?:@\S+\s*)+").map_or_else(|| line.to_string(), |r| r.replace(line, "").into_owned());
    if let Some(r) = re_cached(&HEADING, r"#{1,6}\s*") { title = r.replace_all(&title, "").into_owned(); }
    title.retain(|c| !matches!(c, '*' | '_' | '`' | '>' | '~'));
    if let Some(r) = re_cached(&LINK, r"\[([^\]]*)\]\([^)]*\)") { title = r.replace_all(&title, "$1").into_owned(); }
    let collapse = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = match collapse(&title) { s if !s.is_empty() => s, _ => collapse(line) };
    if title.is_empty() { return String::new(); }
    let chars: Vec<char> = title.chars().collect();
    if chars.len() > 40 { format!("{}…", chars[..40].iter().collect::<String>()) } else { title }
}

pub fn command_source_label(source: &str) -> &'static str {
    match source { "builtin" => "Built-in", "extension" => "Extension", "prompt" => "Prompt", "skill" => "Skill", _ => "" }
}

fn ordered_letters(needle: &str, value: &str) -> bool {
    let mut it = needle.chars();
    let Some(mut target) = it.next() else { return true; };
    for ch in value.chars() {
        if ch == target {
            match it.next() { Some(n) => target = n, None => return true }
        }
    }
    false
}

fn command_rank(command: &ChatCommand, needle: &str) -> Option<u8> {
    let name = command.name.to_lowercase();
    if name == needle { Some(0) }
    else if name.starts_with(needle) { Some(1) }
    else if name.contains(needle) { Some(2) }
    else if ordered_letters(needle, &name) { Some(3) }
    else if command.description.to_lowercase().contains(needle) { Some(4) }
    else { None }
}

pub fn rank_commands(commands: &[ChatCommand], query: &str) -> Vec<ChatCommand> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() { return commands.to_vec(); }
    let mut ranked: Vec<_> = commands.iter().enumerate()
        .filter_map(|(i, c)| command_rank(c, &needle).map(|r| (r, i, c.clone())))
        .collect();
    ranked.sort_by_key(|(r, i, _)| (*r, *i));
    ranked.into_iter().map(|(_, _, c)| c).collect()
}

fn builtin(name: &str, description: &str, hint: Option<&str>) -> ChatCommand {
    ChatCommand { name: name.into(), description: description.into(), source: "builtin".into(), argument_hint: hint.map(str::to_string) }
}

pub fn own_commands(agent: &str, resumable: bool) -> Vec<ChatCommand> {
    let mut cmds = Vec::new();
    if resumable { cmds.push(builtin("resume", "Switch to a past session in this directory", None)); }
    cmds.push(builtin("mcp", "Show this session's MCP servers and their status", None));
    cmds.push(builtin("btw", "Ask a side question in its own chat; the main conversation is untouched", Some("<question>")));
    cmds.push(builtin("side", "Ask a side question in its own chat (the same as /btw)", Some("<question>")));
    match agent {
        "pi" => cmds.extend([
            builtin("compact", "Compact the current context; optionally pass what the summary should focus on", Some("[instructions]")),
            builtin("model", "Pick a model", Some("[provider/model]")),
            builtin("thinking", "Set thinking effort", Some("[level]")),
            builtin("context", "Show context usage and what it is made of", Some("[usage]")),
            builtin("new", "Start a new session (the old one is still there via /resume)", None),
        ]),
        "codex" => cmds.extend([
            builtin("clear", "Start a new thread in this tab; the old one stays available through /resume", None),
            builtin("new", "Start a new thread in this tab; the old one stays available through /resume", None),
            builtin("compact", "Compact the current thread", None),
            builtin("review", "Review the working tree, or pass instructions for a custom review", Some("[instructions]")),
            builtin("fork", "Copy this thread into a new chat tab", None),
            builtin("model", "Pick a model", None),
        ]),
        _ => {}
    }
    cmds
}

pub fn with_own_commands(agent: &str, resumable: bool, reported: &[ChatCommand]) -> Vec<ChatCommand> {
    let own = own_commands(agent, resumable);
    let taken: std::collections::HashSet<String> = own.iter().map(|c| c.name.clone()).collect();
    own.into_iter().chain(reported.iter().filter(|c| !taken.contains(&c.name)).cloned()).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem { pub value: String, pub detail: String, pub hint: String, pub source: String }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionPrefix { File, Command }
impl CompletionPrefix {
    pub fn as_char(self) -> char { match self { Self::File => '@', Self::Command => '/' } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionUpdate { Close, NeedFiles, Show(CompletionState) }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionState {
    pub prefix: CompletionPrefix, pub at: usize, pub end: usize, pub items: Vec<CompletionItem>, pub index: usize,
}

impl CompletionState {
    pub fn is_open(&self) -> bool { !self.items.is_empty() }
    pub fn current(&self) -> Option<&CompletionItem> { self.items.get(self.index) }
    pub fn move_step(&mut self, delta: isize) {
        if !self.items.is_empty() {
            let n = self.items.len() as isize;
            self.index = ((self.index as isize + delta).rem_euclid(n)) as usize;
        }
    }
    pub fn accept(&self, text: &str) -> Option<(String, usize)> {
        let item = self.current()?;
        Some(super::quote::replace_token(text, self.at, self.end, &format!("{}{} ", self.prefix.as_char(), item.value)))
    }
}

pub fn file_completions(files: &[String], query: &str) -> Vec<String> {
    let needle = query.to_lowercase();
    let mut matches: Vec<_> = files.iter().enumerate()
        .filter(|(_, f)| f.to_lowercase().contains(&needle))
        .map(|(i, f)| (f.to_lowercase().starts_with(&needle), i, f.clone()))
        .collect();
    matches.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    matches.into_iter().take(8).map(|(_, _, f)| f).collect()
}

pub fn command_completion(before: &str, commands: &[ChatCommand]) -> CompletionState {
    let items = rank_commands(commands, before.trim_start_matches('/')).into_iter().take(40).map(|c| CompletionItem {
        value: c.name, detail: c.description, hint: c.argument_hint.unwrap_or_default(), source: command_source_label(&c.source).into(),
    }).collect();
    CompletionState { prefix: CompletionPrefix::Command, at: 0, end: before.len(), items, index: 0 }
}

fn is_command_prefix(before: &str) -> bool {
    before.starts_with('/') && !before.chars().any(char::is_whitespace)
}

fn file_mention(before: &str) -> Option<(usize, String)> {
    let at = before.rfind('@')?;
    if at > 0 && !before[..at].chars().next_back().is_some_and(char::is_whitespace) { return None; }
    let query = &before[at + 1..];
    if query.chars().any(|c| c.is_whitespace() || c == '@') { return None; }
    Some((at, query.to_string()))
}

pub fn update_completion(
    before_caret: &str, caret: usize, files: Option<&[String]>, commands: Option<&[ChatCommand]>, live_commands: bool,
) -> CompletionUpdate {
    let before = &before_caret[..before_caret.floor_char_boundary(caret.min(before_caret.len()))];
    if is_command_prefix(before) {
        if !live_commands { return CompletionUpdate::Close; }
        let Some(cmds) = commands else { return CompletionUpdate::Close; };
        let state = command_completion(before, cmds);
        return if state.items.is_empty() { CompletionUpdate::Close } else { CompletionUpdate::Show(state) };
    }
    let Some((at, query)) = file_mention(before) else { return CompletionUpdate::Close; };
    let Some(files) = files else { return CompletionUpdate::NeedFiles; };
    let items: Vec<_> = file_completions(files, &query).into_iter().map(|value| CompletionItem {
        value, detail: String::new(), hint: String::new(), source: String::new(),
    }).collect();
    if items.is_empty() { CompletionUpdate::Close }
    else { CompletionUpdate::Show(CompletionState { prefix: CompletionPrefix::File, at, end: before.len(), items, index: 0 }) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptHistory { items: Vec<String>, index: i64 }

impl PromptHistory {
    pub fn new() -> Self { Self::default() }
    pub fn items(&self) -> &[String] { &self.items }
    pub fn index(&self) -> i64 { self.index }
    pub fn seed(&mut self, prompts: &[String]) {
        if self.items.is_empty() {
            self.items = prompts.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            self.index = -1;
        }
    }
    pub fn recall(&mut self, step: i64, seed_from: &[String]) -> Option<String> {
        if self.items.is_empty() { self.seed(seed_from); }
        if self.items.is_empty() { return None; }
        let len = self.items.len() as i64;
        let next = (if self.index < 0 { len } else { self.index } + step).clamp(0, len);
        self.index = if next >= len { -1 } else { next };
        Some(if next >= len { String::new() } else { self.items[next as usize].clone() })
    }
    pub fn remember(&mut self, text: &str) {
        let clean = text.trim();
        if clean.is_empty() { return; }
        self.items.retain(|i| i != clean);
        self.items.push(clean.into());
        if self.items.len() > 50 { self.items.drain(0..self.items.len() - 50); }
        self.index = -1;
    }
    pub fn reset(&mut self) { self.items.clear(); self.index = -1; }
    pub fn reset_cursor(&mut self) { self.index = -1; }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatDrafts { tabs: Vec<String>, index: usize }

pub const MAX_DRAFTS: usize = 20;
pub const MAX_DRAFT_CHARS: usize = 100_000;

impl Default for ChatDrafts { fn default() -> Self { Self::new() } }

impl ChatDrafts {
    pub fn new() -> Self { Self { tabs: vec![String::new()], index: 0 } }
    pub fn restore(drafts: &[String], index: u32, fallback: Option<&str>) -> Self {
        let mut tabs = if drafts.is_empty() { vec![fallback.unwrap_or("").into()] } else { drafts.to_vec() };
        tabs.truncate(MAX_DRAFTS);
        let index = (index as usize).min(tabs.len() - 1);
        Self { tabs, index }
    }
    pub fn tabs(&self) -> &[String] { &self.tabs }
    pub fn index(&self) -> usize { self.index }
    pub fn current(&self) -> &str { self.tabs.get(self.index).map_or("", String::as_str) }
    pub fn set_current(&mut self, text: &str) { self.tabs[self.index] = text.chars().take(MAX_DRAFT_CHARS).collect(); }
    pub fn select(&mut self, index: usize) -> bool {
        if index == self.index || index >= self.tabs.len() { return false; }
        self.index = index;
        true
    }
    pub fn add(&mut self) -> bool {
        if self.tabs.len() >= MAX_DRAFTS { return false; }
        self.tabs.push(String::new());
        self.index = self.tabs.len() - 1;
        true
    }
    pub fn close(&mut self, index: usize) -> bool {
        if self.tabs.len() <= 1 || index >= self.tabs.len() { return false; }
        self.tabs.remove(index);
        if self.index >= self.tabs.len() { self.index = self.tabs.len() - 1; }
        else if self.index > index { self.index -= 1; }
        true
    }
    pub fn label(&self, index: usize) -> String {
        let first = self.tabs.get(index).map_or("", String::as_str).trim().split('\n').next().unwrap_or("").trim();
        if first.is_empty() { format!("Draft {}", index + 1) } else { first.chars().take(14).collect() }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, description: &str) -> ChatCommand {
        ChatCommand {
            name: name.to_string(),
            description: description.to_string(),
            source: String::new(),
            argument_hint: None,
        }
    }

    #[test]
    fn auto_title_strips_markdown_mentions_and_commands() {
        assert_eq!(auto_title("@docs/chat-mode.md fix the bug"), "fix the bug");
        assert_eq!(auto_title("\n/compact\n## **Hello** [world](http://x)"), "Hello world");
        assert_eq!(auto_title("/goal only commands\n\n"), "");
        let long = "a".repeat(50);
        let title = auto_title(&long);
        assert_eq!(title.chars().count(), 41);
        assert!(title.ends_with('…'));
    }


    #[test]
    fn rank_commands_orders_by_five_tiers() {
        let commands = vec![
            command("other", "mentions cmp"),
            command("compact", "subsequence only"),
            command("xcmp", "substring"),
            command("cmpx", "prefix"),
            command("cmp", "exact"),
        ];
        let ranked = rank_commands(&commands, "cmp");
        let names: Vec<&str> = ranked.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["cmp", "cmpx", "xcmp", "compact", "other"]);
        assert_eq!(rank_commands(&commands, "mentions").first().unwrap().name, "other");
        assert_eq!(rank_commands(&commands, "  ").len(), 5);
    }

    #[test]
    fn own_commands_follow_agent_and_resumable() {
        let pi = own_commands("pi", true);
        let names: Vec<&str> = pi.iter().map(|c| c.name.as_str()).collect();
        assert!(names.contains(&"resume"));
        assert!(names.contains(&"compact"));
        assert!(names.contains(&"context"));
        let claude = own_commands("claude", false);
        let names: Vec<&str> = claude.iter().map(|c| c.name.as_str()).collect();
        assert!(!names.contains(&"resume"));
        assert!(!names.contains(&"compact"));
        assert!(names.contains(&"btw") && names.contains(&"side") && names.contains(&"mcp"));
        let codex = own_commands("codex", true);
        let names: Vec<&str> = codex.iter().map(|c| c.name.as_str()).collect();
        assert!(names.contains(&"review") && names.contains(&"fork") && names.contains(&"clear"));
        let merged = with_own_commands(
            "claude",
            false,
            &[command("mcp", "agent mcp"), command("review", "agent review")],
        );
        let names: Vec<&str> = merged.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names.iter().filter(|n| **n == "mcp").count(), 1);
        assert!(names.contains(&"review"));
    }

    #[test]
    fn file_completions_prefer_prefix_and_cap_eight() {
        let files: Vec<String> = vec![
            "src/chat/app.rs".into(),
            "app/main.rs".into(),
            "docs/app.md".into(),
        ];
        let completions = file_completions(&files, "app");
        assert_eq!(completions.len(), 3);
        assert!(completions[0].starts_with("app/"));
        let many: Vec<String> = (0..20).map(|i| format!("file{i}.rs")).collect();
        assert_eq!(file_completions(&many, "file").len(), 8);
        assert!(file_completions(&files, "zzz").is_empty());
    }

    #[test]
    fn update_completion_handles_slash_at_and_limits() {
        let commands = vec![
            ChatCommand {
                name: "compact".into(),
                description: "Compact context".into(),
                source: "builtin".into(),
                argument_hint: Some("[instructions]".into()),
            },
            ChatCommand {
                name: "model".into(),
                description: "Pick model".into(),
                source: "builtin".into(),
                argument_hint: None,
            },
        ];
        let update = update_completion("/co", 3, None, Some(&commands), true);
        let CompletionUpdate::Show(state) = update else {
            panic!("expected command completion");
        };
        assert_eq!(state.prefix, CompletionPrefix::Command);
        assert_eq!(state.at, 0);
        assert_eq!(state.items[0].value, "compact");
        assert_eq!(state.items[0].hint, "[instructions]");
        assert_eq!(state.items[0].source, "Built-in");
        let (text, caret) = state.accept("/co").unwrap();
        assert_eq!(text, "/compact ");
        assert_eq!(caret, text.len());

        assert_eq!(
            update_completion("/co", 3, None, Some(&commands), false),
            CompletionUpdate::Close
        );
        assert_eq!(
            update_completion("see @src", 8, None, None, true),
            CompletionUpdate::NeedFiles
        );
        let files = vec!["src/main.rs".to_string(), "app.rs".to_string()];
        let CompletionUpdate::Show(state) =
            update_completion("see @src", 8, Some(&files), None, true)
        else {
            panic!("expected file completion");
        };
        assert_eq!(state.prefix, CompletionPrefix::File);
        assert_eq!(state.at, 4);
        assert_eq!(state.current().unwrap().value, "src/main.rs");
        let (text, _) = state.accept("see @src").unwrap();
        assert_eq!(text, "see @src/main.rs ");

        assert_eq!(
            update_completion("hello", 5, Some(&files), None, true),
            CompletionUpdate::Close
        );
        assert_eq!(
            update_completion("/x in path", 10, Some(&files), Some(&commands), true),
            CompletionUpdate::Close
        );
    }

    #[test]
    fn completion_state_navigation_wraps() {
        let mut state = CompletionState {
            prefix: CompletionPrefix::Command,
            at: 0,
            end: 1,
            items: vec![
                CompletionItem { value: "a".into(), detail: String::new(), hint: String::new(), source: String::new() },
                CompletionItem { value: "b".into(), detail: String::new(), hint: String::new(), source: String::new() },
            ],
            index: 0,
        };
        state.move_step(-1);
        assert_eq!(state.index, 1);
        state.move_step(1);
        assert_eq!(state.index, 0);
    }

    #[test]
    fn history_recall_walks_and_resets_at_live_draft() {
        let mut history = PromptHistory::new();
        let seeded = vec!["first".to_string(), "second".to_string()];
        assert_eq!(history.recall(-1, &seeded).as_deref(), Some("second"));
        assert_eq!(history.recall(-1, &seeded).as_deref(), Some("first"));
        assert_eq!(history.recall(-1, &seeded).as_deref(), Some("first"));
        assert_eq!(history.recall(1, &seeded).as_deref(), Some("second"));
        assert_eq!(history.recall(1, &seeded).as_deref(), Some(""));
        assert_eq!(history.index(), -1);
        history.remember(" third ");
        history.remember("second");
        assert_eq!(history.index(), -1);
        assert_eq!(history.items(), &["first".to_string(), "third".to_string(), "second".to_string()]);
        for i in 0..60 {
            history.remember(&format!("p{i}"));
        }
        assert_eq!(history.items().len(), 50);
    }

    #[test]
    fn drafts_restore_switch_add_close_and_cap() {
        let mut drafts = ChatDrafts::restore(&["one".into(), "two".into()], 5, None);
        assert_eq!(drafts.index(), 1);
        assert_eq!(drafts.current(), "two");
        drafts.set_current("two edited");
        assert!(drafts.select(0));
        assert_eq!(drafts.current(), "one");
        assert!(!drafts.select(0));
        assert!(drafts.add());
        assert_eq!(drafts.index(), 2);
        assert_eq!(drafts.current(), "");
        assert!(drafts.close(1));
        assert_eq!(drafts.tabs(), &["one".to_string(), String::new()]);
        assert_eq!(drafts.index(), 1);
        assert!(drafts.close(0));
        assert!(!drafts.close(0));
        assert!(!drafts.close(9));
        let fallback = ChatDrafts::restore(&[], 0, Some("legacy draft"));
        assert_eq!(fallback.current(), "legacy draft");
        let mut capped = ChatDrafts::new();
        for _ in 0..30 {
            capped.add();
        }
        assert_eq!(capped.tabs().len(), MAX_DRAFTS);
        assert!(!capped.add());
        let label = ChatDrafts::restore(&["  first line  \nsecond".into()], 0, None);
        assert_eq!(label.label(0), "first line");
        assert_eq!(label.label(5), "Draft 6");
    }

    #[test]
    fn at_rest_catalog_commands_complete_when_shell_marks_menu_ready() {
        let at_rest = vec![ChatCommand {
            name: "skill-one".into(),
            description: "At-rest skill".into(),
            source: "skill".into(),
            argument_hint: None,
        }];
        let local = own_commands("pi", true);
        let merged = with_own_commands("pi", true, &at_rest);
        assert!(merged.iter().any(|c| c.name == "skill-one"));
        assert!(merged.iter().any(|c| c.name == "compact"));
        assert_eq!(merged.len(), local.len() + 1);
        match update_completion("/ski", 4, None, Some(&merged), true) {
            CompletionUpdate::Show(state) => {
                assert_eq!(state.items.len(), 1);
                assert_eq!(state.items[0].value, "skill-one");
            }
            other => panic!("expected popup, got {other:?}"),
        }
        assert!(matches!(
            update_completion("/ski", 4, None, Some(&[]), true),
            CompletionUpdate::Close
        ));
        // Existing contract: a non-live menu stays closed.
        assert!(matches!(
            update_completion("/ski", 4, None, Some(&merged), false),
            CompletionUpdate::Close
        ));
    }
}
