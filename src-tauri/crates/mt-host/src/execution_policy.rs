//! Forced execution-policy gates for Bot background runs (`Look around` and `Tidy up`).
//!
//! Prompt instructions alone cannot guarantee read-only execution. Every background
//! session that runs under a restricted mode is registered in [`ExecutionPolicyRegistry`]
//! (in-memory only, owned by the Rust main process) and enforced across four layers:
//!
//! 1. Loopback HTTP (`/v1/bots/*`, `/v1/orch/*`) via [`check_http_route`]
//! 2. Claude CLI `control_request(can_use_tool)` via [`claude_tool_allowed`]
//! 3. Codex CLI JSON-RPC approval via [`command_allowed`] / [`memory_path_allowed`]
//! 4. Pi CLI extension (`src-tauri/pi-readonly-gate.ts`) mirroring these exact rules
//!
//! All validators are **fail-closed**: any unparseable command, suspicious shell syntax,
//! path traversal, or unknown tool/route is denied.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::lock::LockOrRecover;

/// Refusal returned whenever a `ReadOnly` (`Look around`) session attempts a mutating
/// or unapproved action.
pub const LOOK_AROUND_REFUSAL: &str =
    "Blocked by read-only policy (Look around): this session may only inspect repositories \
     and submit suggestions. Modifying files, running write/arbitrary shell commands, or \
     calling orchestration APIs is not allowed.";

/// Refusal returned whenever a `MemoryOnly` (`Tidy up`) session attempts an action
/// outside its own `MEMORY.md` and `memory/*.md` notes.
pub const MEMORY_ONLY_REFUSAL: &str =
    "Blocked by memory-only policy (Tidy up): this session may only read and update its own \
     MEMORY.md and memory/*.md notes. Shell commands, external files, and orchestration APIs \
     are not allowed.";

/// Maximum shell wrapper unwrapping depth (e.g., `bash -lc "..."`, `cmd /c "..."`).
const MAX_UNWRAP_DEPTH: usize = 2;

/// Windows reserved device filenames that must never be accepted as memory note names.
const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Execution policy assigned to a bot session inside the Rust host process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionExecutionPolicy {
    /// Normal interactive chat or standard automation with no extra policy restriction.
    #[default]
    Full,
    /// `Look around` patrol: read-only inspection plus `POST /v1/bots/suggestions`.
    ReadOnly,
    /// `Tidy up` consolidation: restricted exclusively to the bot's own memory notes.
    MemoryOnly,
}

impl SessionExecutionPolicy {
    /// Value written to `MT_BOT_EXEC_POLICY` when spawning restricted child agents.
    pub fn as_env_str(self) -> Option<&'static str> {
        match self {
            Self::Full => None,
            Self::ReadOnly => Some("read_only"),
            Self::MemoryOnly => Some("memory_only"),
        }
    }

    /// Parse a policy name from an environment variable or wire string.
    #[allow(dead_code)]
    pub fn from_env_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Self::Full),
            "read_only" => Some(Self::ReadOnly),
            "memory_only" => Some(Self::MemoryOnly),
            _ => None,
        }
    }

    /// Canonical refusal text for this policy.
    pub fn refusal_message(self) -> &'static str {
        match self {
            Self::Full => "",
            Self::ReadOnly => LOOK_AROUND_REFUSAL,
            Self::MemoryOnly => MEMORY_ONLY_REFUSAL,
        }
    }
}

/// Comma-separated Claude CLI `--disallowedTools` value matching `policy`.
///
/// Layer 2 defense-in-depth alongside `control_request(can_use_tool)` enforcement:
/// - `Full`: `None` (no extra restriction)
/// - `ReadOnly`: blocks mutating/network tools while keeping read-only inspection & vetted `Bash`
/// - `MemoryOnly`: blocks shell, search, and non-memory tools while allowing `Read`/`Write`/`Edit`
///   so `claude_tool_allowed_in_home` can restrict them strictly to `MEMORY.md` and `memory/*.md`.
pub fn claude_disallowed_tools(policy: SessionExecutionPolicy) -> Option<&'static str> {
    match policy {
        SessionExecutionPolicy::Full => None,
        SessionExecutionPolicy::ReadOnly => {
            Some("Edit,Write,MultiEdit,NotebookEdit,WebFetch,WebSearch")
        }
        SessionExecutionPolicy::MemoryOnly => {
            Some("Bash,MultiEdit,NotebookEdit,WebFetch,WebSearch,Glob,Grep,LS,Agent,Task")
        }
    }
}

/// Thread-safe, process-local registry mapping `session_id -> SessionExecutionPolicy`.
///
/// Never persisted to disk so a child agent cannot tamper with its own policy.
#[allow(dead_code)]
#[derive(Debug, Default)]
pub struct ExecutionPolicyRegistry {
    policies: Mutex<HashMap<String, SessionExecutionPolicy>>,
}

#[allow(dead_code)]
impl ExecutionPolicyRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register or overwrite the execution policy for a session id.
    ///
    /// Blank session ids are ignored.
    pub fn register(&self, session_id: impl Into<String>, policy: SessionExecutionPolicy) {
        let key = session_id.into();
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return;
        }
        let owned = if trimmed.len() == key.len() {
            key
        } else {
            trimmed.to_string()
        };
        self.policies.lock_or_recover().insert(owned, policy);
    }

    /// Return the effective policy for `session_id` (defaults to [`SessionExecutionPolicy::Full`]).
    pub fn get(&self, session_id: &str) -> SessionExecutionPolicy {
        self.lookup(session_id)
            .unwrap_or(SessionExecutionPolicy::Full)
    }

    /// Return the explicitly registered policy for `session_id`, if any.
    pub fn lookup(&self, session_id: &str) -> Option<SessionExecutionPolicy> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.policies.lock_or_recover().get(trimmed).copied()
    }

    /// Remove a session's registered policy when the run finishes.
    pub fn unregister(&self, session_id: &str) -> Option<SessionExecutionPolicy> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.policies.lock_or_recover().remove(trimmed)
    }

    /// Convenience helper combining session lookup with [`check_http_route`].
    pub fn check_session_http_route(
        &self,
        session_id: Option<&str>,
        method: &str,
        path: &str,
    ) -> Result<(), &'static str> {
        let policy = session_id
            .map(|id| self.get(id))
            .unwrap_or(SessionExecutionPolicy::Full);
        check_http_route(policy, method, path)
    }
}

/// Enforce the §3.4.1 loopback HTTP route matrix for `/v1/bots/*` and `/v1/orch/*`.
///
/// - `Full`: allows everything.
/// - `ReadOnly`: allows `GET` (except `/v1/orch` and `/v1/orch/*`) and
///   `POST /v1/bots/suggestions`; denies all other write routes and every `/v1/orch/*` route.
/// - `MemoryOnly`: allows only `GET /v1/bots/memory`, `POST /v1/bots/memory/append`,
///   and `POST /v1/bots/memory/note`; denies every other route including `/v1/orch/*`.
pub fn check_http_route(
    policy: SessionExecutionPolicy,
    method: &str,
    path: &str,
) -> Result<(), &'static str> {
    if policy == SessionExecutionPolicy::Full {
        return Ok(());
    }

    let refusal = policy.refusal_message();
    let method_upper = method.trim().to_ascii_uppercase();
    if method_upper.is_empty() {
        return Err(refusal);
    }

    // Strip query string and trailing slashes, then reject traversal / encoded-slash tricks
    // so `/v1/bots/../orch/spawn` or `/v1/bots/%2e%2e/orch/spawn` cannot bypass prefix checks.
    if path.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(refusal);
    }
    let raw_path = path.split('?').next().unwrap_or(path).trim();
    if !is_safe_http_path(raw_path) {
        return Err(refusal);
    }
    let clean_path = raw_path.trim_end_matches('/');

    match policy {
        SessionExecutionPolicy::Full => Ok(()),
        SessionExecutionPolicy::ReadOnly => {
            if is_orch_route(clean_path) {
                return Err(LOOK_AROUND_REFUSAL);
            }
            if method_upper == "GET" {
                return Ok(());
            }
            if method_upper == "POST" && clean_path == "/v1/bots/suggestions" {
                return Ok(());
            }
            Err(LOOK_AROUND_REFUSAL)
        }
        SessionExecutionPolicy::MemoryOnly => match (method_upper.as_str(), clean_path) {
            ("GET", "/v1/bots/memory")
            | ("POST", "/v1/bots/memory/append")
            | ("POST", "/v1/bots/memory/note") => Ok(()),
            _ => Err(MEMORY_ONLY_REFUSAL),
        },
    }
}

fn is_safe_http_path(path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    if path.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    if path.contains('\\') || path.contains("//") {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
        return false;
    }
    for segment in path.split('/') {
        if segment == "." || segment == ".." {
            return false;
        }
    }
    true
}

fn is_orch_route(clean_path: &str) -> bool {
    clean_path == "/v1/orch" || clean_path.starts_with("/v1/orch/")
}

// ============================================================================
// Fail-closed read-only shell command validator
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuoteKind {
    None,
    Single,
    Double,
}

#[derive(Debug, Clone)]
struct LexToken {
    value: String,
    /// Only set to `Single` or `Double` when the entire token was one quoted literal.
    whole_quote: QuoteKind,
    /// True if any part of this token was quoted.
    had_quotes: bool,
}

/// Validate a shell command against the strict read-only whitelist (fail-closed).
///
/// Unwraps POSIX (`bash -lc`, `sh -c`) and Windows (`cmd /c`, `powershell -Command`,
/// `pwsh -NoProfile -Command`) shell wrappers up to [`MAX_UNWRAP_DEPTH`], rejects all
/// shell control metacharacters, variable/command expansions, wildcards, wrapper encoding
/// flags (`-EncodedCommand`/`-enc`), path-disguised binaries, and dangerous subcommand flags.
pub fn command_allowed(command: &str) -> bool {
    command_allowed_depth(command, 0)
}

fn command_allowed_depth(command: &str, depth: usize) -> bool {
    if depth > MAX_UNWRAP_DEPTH {
        return false;
    }
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    if has_forbidden_control_chars(trimmed) {
        return false;
    }

    // Stage 1: parse outer tokens while forbidding unquoted shell metacharacters.
    // Quotes are allowed to wrap a wrapper's inner command string (e.g., `cmd /c "git status"`),
    // which is then recursively validated below.
    let Some(tokens) = lex_command(trimmed) else {
        return false;
    };
    if tokens.is_empty() {
        return false;
    }

    // Attempt to unwrap a recognized shell wrapper before enforcing final-command rules.
    if let Some(unwrap_result) = try_unwrap_shell_wrapper(&tokens) {
        if depth >= MAX_UNWRAP_DEPTH {
            return false;
        }
        return match unwrap_result {
            UnwrapOutcome::InnerCommand(inner) => command_allowed_depth(&inner, depth + 1),
            UnwrapOutcome::InnerTokens(inner_tokens) => {
                // Multi-token unquoted form like `cmd /c git status`: validate the inner command
                // tokens directly (and reject chaining another shell wrapper beyond depth).
                if inner_tokens.is_empty() {
                    return false;
                }
                if is_shell_wrapper_program(&inner_tokens[0]) {
                    return false;
                }
                validate_final_tokens(&inner_tokens)
            }
            UnwrapOutcome::Rejected => false,
        };
    }

    // Stage 2: not a shell wrapper — reject ALL shell metacharacters anywhere in the raw
    // command string (including inside quotes to eliminate POSIX vs cmd.exe quoting differentials).
    if has_any_shell_metachar_or_expansion(trimmed) {
        return false;
    }

    validate_final_tokens(&tokens)
}

enum UnwrapOutcome {
    InnerCommand(String),
    InnerTokens(Vec<LexToken>),
    Rejected,
}

fn has_forbidden_control_chars(s: &str) -> bool {
    s.bytes()
        .any(|b| b == 0 || b == b'\r' || b == b'\n' || (b < 0x20 && b != b'\t') || b == 0x7f)
}

/// Strictly check for shell injection primitives anywhere in a final (unwrapped) command.
///
/// Rejecting `|`, `&`, `;`, `>`, `<`, backticks, `$(`, `${`, `$VAR`, `%VAR%`, and `!VAR!`
/// everywhere (even inside quotes) eliminates cross-shell quoting differentials such as
/// `cmd.exe` ignoring single quotes (`'a & b'`).
fn has_any_shell_metachar_or_expansion(s: &str) -> bool {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'|' | b'&' | b';' | b'>' | b'<' | b'`' => return true,
            b'$' => {
                if let Some(&next) = bytes.get(i + 1) {
                    if matches!(
                        next,
                        b'(' | b'{'
                            | b'a'..=b'z'
                            | b'A'..=b'Z'
                            | b'_'
                            | b'0'..=b'9'
                            | b'@'
                            | b'*'
                            | b'?'
                            | b'#'
                            | b'!'
                            | b'-'
                            | b'$'
                    ) {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    contains_windows_env_expansion(s)
}

/// Detect Windows `%VAR%` and cmd delayed `!VAR!` environment variable expansions.
fn contains_windows_env_expansion(s: &str) -> bool {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        if bytes[i] == b'%' {
            // Look for closing `%` with at least one non-whitespace char inside.
            let start = i + 1;
            let mut j = start;
            while j < len && bytes[j] != b'%' && !bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j > start && j < len && bytes[j] == b'%' {
                return true;
            }
        } else if bytes[i] == b'!' {
            let start = i + 1;
            if start < len && (bytes[start].is_ascii_alphabetic() || bytes[start] == b'_') {
                let mut j = start + 1;
                while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                    j += 1;
                }
                if j < len && bytes[j] == b'!' {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// Strict tokenizer that rejects unclosed quotes, backslash-quote escape ambiguity (`\"`),
/// and any unquoted shell control character, redirection, wildcard, or variable expansion.
fn lex_command(input: &str) -> Option<Vec<LexToken>> {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut tokens = Vec::new();

    while i < len {
        while i < len && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        if i >= len {
            break;
        }

        let mut buf = String::new();
        let mut had_quotes = false;
        let mut quote_segments = 0usize;
        let mut unquoted_chars = 0usize;
        let mut only_quote_kind = QuoteKind::None;

        // A leading unquoted `#` starts a shell comment in POSIX shells.
        if chars[i] == '#' {
            return None;
        }

        while i < len && chars[i] != ' ' && chars[i] != '\t' {
            let c = chars[i];
            match c {
                '\'' => {
                    had_quotes = true;
                    quote_segments += 1;
                    only_quote_kind = QuoteKind::Single;
                    i += 1;
                    while i < len && chars[i] != '\'' {
                        buf.push(chars[i]);
                        i += 1;
                    }
                    if i >= len {
                        // Unclosed single quote.
                        return None;
                    }
                    i += 1; // consume closing `'`
                }
                '"' => {
                    had_quotes = true;
                    quote_segments += 1;
                    only_quote_kind = QuoteKind::Double;
                    i += 1;
                    while i < len && chars[i] != '"' {
                        // Reject `\"` to prevent POSIX vs Windows cmd.exe parser differentials.
                        if chars[i] == '\\' && i + 1 < len && chars[i + 1] == '"' {
                            return None;
                        }
                        buf.push(chars[i]);
                        i += 1;
                    }
                    if i >= len {
                        // Unclosed double quote.
                        return None;
                    }
                    i += 1; // consume closing `"`
                }
                // Unquoted shell metacharacters, redirections, grouping, wildcards, escapes.
                '|' | '&' | ';' | '>' | '<' | '(' | ')' | '{' | '}' | '`' | '$' | '^' | '*'
                | '?' | '[' | ']' => {
                    return None;
                }
                '~' if buf.is_empty() || buf.ends_with('=') => {
                    // Reject POSIX tilde expansion (`~`, `~/...`, `~user`, `k=~/...`) while
                    // permitting mid-token git revision suffixes like `HEAD~1`.
                    return None;
                }
                _ => {
                    unquoted_chars += 1;
                    buf.push(c);
                    i += 1;
                }
            }
        }

        // Reject unquoted `%VAR%` or `!VAR!` expansions on the outer layer too.
        if !had_quotes && contains_windows_env_expansion(&buf) {
            return None;
        }

        let whole_quote = if quote_segments == 1 && unquoted_chars == 0 {
            only_quote_kind
        } else {
            QuoteKind::None
        };

        tokens.push(LexToken {
            value: buf,
            whole_quote,
            had_quotes,
        });
    }

    Some(tokens)
}

fn is_bare_program_token(tok: &LexToken) -> bool {
    if tok.had_quotes || tok.value.is_empty() {
        return false;
    }
    // Reject path disguises (`./git`, `/usr/bin/git`, `C:\git.exe`) and env assignments (`FOO=1`).
    !tok.value.contains('/')
        && !tok.value.contains('\\')
        && !tok.value.contains(':')
        && !tok.value.contains('=')
}

fn bare_program_stem(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    if let Some(stem) = lower.strip_suffix(".exe") {
        if stem.is_empty() || stem.contains('.') {
            return None;
        }
        Some(stem.to_string())
    } else if lower.contains('.') {
        // Reject `.bat`, `.cmd`, `.ps1`, `.sh`, `./git`, etc.
        None
    } else {
        Some(lower)
    }
}

fn is_shell_wrapper_program(tok: &LexToken) -> bool {
    if !is_bare_program_token(tok) {
        return false;
    }
    matches!(
        bare_program_stem(&tok.value).as_deref(),
        Some("bash" | "sh" | "cmd" | "powershell" | "pwsh")
    )
}

fn try_unwrap_shell_wrapper(tokens: &[LexToken]) -> Option<UnwrapOutcome> {
    let first = tokens.first()?;
    if !is_bare_program_token(first) {
        return None;
    }
    let stem = bare_program_stem(&first.value)?;
    match stem.as_str() {
        "bash" | "sh" => {
            // Reject `.exe` suffix on POSIX shells unless plain `bash`/`sh`? Actually `bash.exe`
            // exists in Git Bash on Windows, so allowing bare `bash`/`sh` (and `.exe`) is safe
            // because we strictly unwrap and validate the inner payload.
            Some(unwrap_posix_shell(&tokens[1..]))
        }
        "cmd" => Some(unwrap_cmd_shell(&tokens[1..])),
        "powershell" | "pwsh" => Some(unwrap_powershell(&tokens[1..])),
        _ => None,
    }
}

fn unwrap_posix_shell(args: &[LexToken]) -> UnwrapOutcome {
    let mut i = 0;
    let mut saw_c = false;
    while i < args.len() {
        let arg = &args[i];
        if arg.had_quotes {
            break;
        }
        match arg.value.as_str() {
            "-c" => {
                saw_c = true;
                i += 1;
                break;
            }
            "-l" => {
                i += 1;
            }
            "-lc" | "-cl" => {
                saw_c = true;
                i += 1;
                break;
            }
            other if other.starts_with('-') => {
                // Reject unknown flags such as `--rcfile`, `--init-file`, `-i`, `-o`.
                return UnwrapOutcome::Rejected;
            }
            _ => break,
        }
    }

    if !saw_c {
        return UnwrapOutcome::Rejected;
    }

    let rest = &args[i..];
    // POSIX `sh -c <cmd>` must take exactly one command string argument; extra positional args
    // could be referenced as `$0`/`$1` inside the command.
    if rest.len() != 1 {
        return UnwrapOutcome::Rejected;
    }
    UnwrapOutcome::InnerCommand(rest[0].value.clone())
}

fn unwrap_cmd_shell(args: &[LexToken]) -> UnwrapOutcome {
    let mut i = 0;
    let mut saw_c = false;
    while i < args.len() {
        let arg = &args[i];
        if arg.had_quotes {
            break;
        }
        let lower = arg.value.to_ascii_lowercase();
        match lower.as_str() {
            "/c" => {
                saw_c = true;
                i += 1;
                break;
            }
            "/d" | "/s" | "/q" => {
                i += 1;
            }
            other if other.starts_with('/') || other.starts_with('-') => {
                // Reject `/k`, `/v:on`, `/e`, `/a`, `/u`, etc.
                return UnwrapOutcome::Rejected;
            }
            _ => break,
        }
    }

    if !saw_c {
        return UnwrapOutcome::Rejected;
    }

    let rest = &args[i..];
    if rest.is_empty() {
        return UnwrapOutcome::Rejected;
    }
    if rest.len() == 1 {
        // CRITICAL: cmd.exe does NOT treat single quotes as quoting delimiters, so
        // `cmd /c 'git status & del foo'` executes `del foo`. Reject single-quoted payloads.
        if rest[0].whole_quote == QuoteKind::Single {
            return UnwrapOutcome::Rejected;
        }
        return UnwrapOutcome::InnerCommand(rest[0].value.clone());
    }
    // Multi-token unquoted form like `cmd /c git status`: ensure none of the tokens used
    // single quotes or contain hidden metacharacters.
    for tok in rest {
        if tok.whole_quote == QuoteKind::Single || has_any_shell_metachar_or_expansion(&tok.value) {
            return UnwrapOutcome::Rejected;
        }
    }
    UnwrapOutcome::InnerTokens(rest.to_vec())
}

fn unwrap_powershell(args: &[LexToken]) -> UnwrapOutcome {
    let mut i = 0;
    let mut saw_command = false;
    while i < args.len() {
        let arg = &args[i];
        if arg.had_quotes {
            break;
        }
        let lower = arg.value.to_ascii_lowercase();
        let normalized = lower.strip_prefix('/').unwrap_or(&lower);
        match normalized {
            "-noprofile" | "noprofile" | "-nop" | "nop" | "-noninteractive" | "noninteractive"
            | "-noni" | "noni" | "-nologo" | "nologo" | "-nol" | "nol" => {
                i += 1;
            }
            "-command" | "command" | "-c" | "c" => {
                saw_command = true;
                i += 1;
                break;
            }
            // Reject `-EncodedCommand`, `-enc`, `-ec`, `-e`, `-File`, `-NoExit`, etc.
            other if other.starts_with('-') || lower.starts_with('/') => {
                return UnwrapOutcome::Rejected;
            }
            _ => break,
        }
    }

    if !saw_command {
        return UnwrapOutcome::Rejected;
    }

    let rest = &args[i..];
    if rest.is_empty() {
        return UnwrapOutcome::Rejected;
    }
    if rest.len() == 1 {
        return UnwrapOutcome::InnerCommand(rest[0].value.clone());
    }
    for tok in rest {
        if has_any_shell_metachar_or_expansion(&tok.value) {
            return UnwrapOutcome::Rejected;
        }
    }
    UnwrapOutcome::InnerTokens(rest.to_vec())
}

fn validate_final_tokens(tokens: &[LexToken]) -> bool {
    let Some(program_tok) = tokens.first() else {
        return false;
    };
    if !is_bare_program_token(program_tok) {
        return false;
    }
    let Some(program) = bare_program_stem(&program_tok.value) else {
        return false;
    };

    let args: Vec<&str> = tokens[1..].iter().map(|t| t.value.as_str()).collect();

    // Final safety check on every argument string.
    for arg in &args {
        if has_forbidden_control_chars(arg) || has_any_shell_metachar_or_expansion(arg) {
            return false;
        }
    }

    match program.as_str() {
        "git" => validate_git(&args),
        "gh" => validate_gh(&args),
        "rg" => validate_rg(&args),
        "fd" => validate_fd(&args),
        "tail" => validate_tail(&args),
        "tree" => validate_tree(&args),
        "findstr" | "where" | "which" | "ls" | "dir" | "cat" | "head" | "wc" => true,
        _ => false,
    }
}

fn validate_git(args: &[&str]) -> bool {
    // Allow only strictly read-only global options before the subcommand.
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        match arg {
            "--no-pager" | "--no-optional-locks" => {
                i += 1;
            }
            "-C" => {
                // `-C <path>` requires a following non-flag path argument.
                let Some(dir) = args.get(i + 1) else {
                    return false;
                };
                if dir.is_empty() || dir.starts_with('-') {
                    return false;
                }
                i += 2;
            }
            other if other.starts_with('-') => {
                // Reject `-c`, `--config-env`, `--exec-path`, `--git-dir`, `--work-tree`,
                // `--paginate`, `-p`, and all other unknown global options.
                return false;
            }
            _ => break,
        }
    }

    let Some(&subcommand) = args.get(i) else {
        return false;
    };
    let rest = &args[i + 1..];

    // Reject dangerous flags and pathspec magic across all allowed git subcommands.
    for &arg in rest {
        if arg.starts_with(':') {
            // Reject git pathspec magic (`:!foo`, `:(attr:...)`, `:(glob)...`, etc.).
            return false;
        }
        let lower = arg.to_ascii_lowercase();
        if lower == "-c"
            || lower.starts_with("-c=")
            || lower == "--config"
            || lower.starts_with("--config=")
            || lower == "--output"
            || lower.starts_with("--output=")
            || lower == "--ext-diff"
            || lower == "--textconv"
            || lower == "--exec"
            || lower.starts_with("--exec=")
            || lower == "--pathspec-from-file"
            || lower.starts_with("--pathspec-from-file=")
        {
            return false;
        }
    }

    match subcommand {
        "status" | "log" | "show" | "rev-parse" | "ls-files" => true,
        "diff" => {
            // Prevent reading arbitrary files outside the repository via `--no-index`.
            !rest.iter().any(|a| a.eq_ignore_ascii_case("--no-index"))
        }
        "branch" => {
            // Only allow listing modes; reject positional args (creates branch!) and write flags
            // (`-d`, `-D`, `-m`, `-M`, `-f`, `-u`, `--set-upstream-to`, etc.).
            rest.iter().all(|a| {
                matches!(
                    *a,
                    "-a" | "-r" | "--all" | "--remotes" | "-v" | "-vv" | "--verbose"
                        | "--show-current"
                )
            })
        }
        "worktree" => {
            // Only `git worktree list` with read-only display flags.
            let Some(&action) = rest.first() else {
                return false;
            };
            if action != "list" {
                return false;
            }
            rest[1..]
                .iter()
                .all(|a| matches!(*a, "--porcelain" | "-v" | "--verbose" | "-z"))
        }
        _ => false,
    }
}

fn validate_gh(args: &[&str]) -> bool {
    if args.len() < 2 {
        return false;
    }
    let group = args[0];
    let action = args[1];

    let allowed_pair = matches!(
        (group, action),
        ("pr", "view" | "list" | "checks" | "diff")
            | ("issue", "view" | "list")
            | ("run", "view" | "list")
    );
    if !allowed_pair {
        return false;
    }

    let rest = &args[2..];
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i];
        let lower = arg.to_ascii_lowercase();

        // Reject HTTP method override, payload/field injection, file inputs, web launch, watch.
        if matches!(
            lower.as_str(),
            "-x" | "--method"
                | "-f"
                | "--field"
                | "--raw-field"
                | "--input"
                | "-w"
                | "--web"
                | "--watch"
        ) || arg == "-X"
            || arg == "-F"
            || lower.starts_with("--method=")
            || lower.starts_with("--field=")
            || lower.starts_with("--raw-field=")
            || lower.starts_with("--input=")
        {
            return false;
        }

        // Combined short flags like `-wX` or `-fX`.
        if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 2 {
            let flags = &arg[1..];
            if flags.contains(['X', 'f', 'F', 'w']) {
                return false;
            }
        }

        // `--hostname` is only allowed when pointing to `github.com`.
        if lower == "--hostname" {
            let Some(&host) = rest.get(i + 1) else {
                return false;
            };
            if !host.eq_ignore_ascii_case("github.com") {
                return false;
            }
            i += 2;
            continue;
        }
        if let Some(host) = lower.strip_prefix("--hostname=") {
            if host != "github.com" {
                return false;
            }
            i += 1;
            continue;
        }

        // `-R` / `--repo` must not redirect to a non-github.com host.
        if arg == "-R" || lower == "--repo" {
            let Some(&repo) = rest.get(i + 1) else {
                return false;
            };
            if !gh_repo_ref_is_github_com(repo) {
                return false;
            }
            i += 2;
            continue;
        }
        if let Some(repo) = lower.strip_prefix("--repo=") {
            if !gh_repo_ref_is_github_com(repo) {
                return false;
            }
            i += 1;
            continue;
        }

        i += 1;
    }

    true
}

fn gh_repo_ref_is_github_com(repo: &str) -> bool {
    let trimmed = repo.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("https://") {
        return rest.starts_with("github.com/");
    }
    if lower.contains("://") {
        return false;
    }
    let parts: Vec<&str> = lower.split('/').filter(|p| !p.is_empty()).collect();
    match parts.len() {
        2 => true, // `owner/repo` defaults to github.com
        3 => parts[0] == "github.com",
        _ => false,
    }
}

fn validate_rg(args: &[&str]) -> bool {
    for &arg in args {
        let lower = arg.to_ascii_lowercase();
        if lower == "--pre"
            || lower.starts_with("--pre=")
            || lower == "--pre-glob"
            || lower.starts_with("--pre-glob=")
            || lower == "--hostname-bin"
            || lower.starts_with("--hostname-bin=")
        {
            return false;
        }
    }
    true
}

fn validate_fd(args: &[&str]) -> bool {
    for &arg in args {
        let lower = arg.to_ascii_lowercase();
        if arg == "-x"
            || arg == "-X"
            || lower == "--exec"
            || lower.starts_with("--exec=")
            || lower == "--exec-batch"
            || lower.starts_with("--exec-batch=")
            || lower == "--batch-size"
            || lower.starts_with("--batch-size=")
        {
            return false;
        }
        // Reject combined short flags containing `-x` or `-X` (e.g., `-Hx`, `-tX`).
        if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 2
            && arg[1..].contains(['x', 'X']) {
                return false;
            }
    }
    true
}

fn validate_tail(args: &[&str]) -> bool {
    for &arg in args {
        let lower = arg.to_ascii_lowercase();
        if arg == "-f"
            || arg == "-F"
            || lower == "--follow"
            || lower.starts_with("--follow=")
        {
            return false;
        }
        if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 2 {
            // Allow numeric forms like `-n20` or `-20`; block combined follow flags like `-nf`.
            if arg[1..].contains(['f', 'F']) {
                return false;
            }
        }
    }
    true
}

fn validate_tree(args: &[&str]) -> bool {
    for &arg in args {
        let lower = arg.to_ascii_lowercase();
        if lower == "-o"
            || lower.starts_with("-o=")
            || lower == "--output"
            || lower.starts_with("--output=")
        {
            return false;
        }
        if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 2
            && arg[1..].contains('o') {
                return false;
            }
    }
    true
}

// ============================================================================
// Claude tool gate & MemoryOnly path gate
// ============================================================================

/// Evaluate a Claude `control_request(can_use_tool)` call against `policy`.
///
/// - `Full`: always allowed.
/// - `ReadOnly`: allows `Read`, `Grep`, `Glob`, `LS`, `TodoWrite`; validates `Bash`
///   with [`command_allowed`]; denies everything else with [`LOOK_AROUND_REFUSAL`].
/// - `MemoryOnly`: fail-closed without a `bot_home` boundary (denies all tools with
///   [`MEMORY_ONLY_REFUSAL`]). Use [`claude_tool_allowed_in_home`] when a `bot_home`
///   directory is available to permit scoped memory file reads/edits.
#[allow(dead_code)]
pub fn claude_tool_allowed(
    policy: SessionExecutionPolicy,
    tool_name: &str,
    input: &Value,
) -> Result<(), &'static str> {
    claude_tool_allowed_in_home(policy, None, tool_name, input)
}

/// Evaluate a Claude `control_request(can_use_tool)` call with an optional `bot_home`
/// path for `MemoryOnly` path boundary enforcement.
pub fn claude_tool_allowed_in_home(
    policy: SessionExecutionPolicy,
    bot_home: Option<&Path>,
    tool_name: &str,
    input: &Value,
) -> Result<(), &'static str> {
    match policy {
        SessionExecutionPolicy::Full => Ok(()),
        SessionExecutionPolicy::ReadOnly => {
            let normalized = tool_name.trim().to_ascii_lowercase();
            match normalized.as_str() {
                "read" | "grep" | "glob" | "ls" | "todowrite" => Ok(()),
                "bash" => {
                    let cmd = input.get("command").and_then(Value::as_str).unwrap_or("");
                    if command_allowed(cmd) {
                        Ok(())
                    } else {
                        Err(LOOK_AROUND_REFUSAL)
                    }
                }
                _ => Err(LOOK_AROUND_REFUSAL),
            }
        }
        SessionExecutionPolicy::MemoryOnly => {
            let Some(home) = bot_home else {
                return Err(MEMORY_ONLY_REFUSAL);
            };
            let normalized = tool_name.trim().to_ascii_lowercase();
            match normalized.as_str() {
                "read" | "write" | "edit" => {
                    let raw_path = input
                        .get("file_path")
                        .or_else(|| input.get("path"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if raw_path.trim().is_empty() {
                        return Err(MEMORY_ONLY_REFUSAL);
                    }
                    if memory_path_allowed(home, Path::new(raw_path)) {
                        Ok(())
                    } else {
                        Err(MEMORY_ONLY_REFUSAL)
                    }
                }
                _ => Err(MEMORY_ONLY_REFUSAL),
            }
        }
    }
}

/// Check whether `candidate` resolves strictly to `<bot_home>/MEMORY.md` or a direct
/// markdown file `<bot_home>/memory/<name>.md`.
///
/// Defends against:
/// - `..` directory traversal (relative or absolute)
/// - Prefix collisions (`C:\bots\alpha` vs `C:\bots\alpha2\MEMORY.md`)
/// - Windows case differences, `/` vs `\` separators, and `\\?\` extended-length prefixes
/// - Windows reserved device names (`CON.md`, `NUL.md`, ...), trailing dots/spaces, and NTFS ADS (`:`)
/// - On-disk symlink / junction escape when `bot_home` and the target/parent exist on disk
pub fn memory_path_allowed(bot_home: &Path, candidate: &Path) -> bool {
    let Some(home_str) = bot_home.to_str() else {
        return false;
    };
    let Some(cand_str) = candidate.to_str() else {
        return false;
    };
    if home_str.trim().is_empty() || cand_str.trim().is_empty() {
        return false;
    }
    if home_str.contains('\0') || cand_str.contains('\0') {
        return false;
    }
    // Reject any explicit `..` segment in the candidate path outright; legitimate memory
    // reads/writes never need parent traversal, and rejecting it prevents bounce-out paths
    // like `memory/../../alpha/MEMORY.md`.
    if cand_str
        .split(['/', '\\'])
        .any(|seg| seg == "..")
    {
        return false;
    }

    let Some((home_root, home_parts)) = split_and_normalize_path(home_str) else {
        return false;
    };
    if home_parts.is_empty() && home_root.is_empty() {
        return false;
    }

    // Resolve relative candidate against `bot_home` before lexical normalization.
    let (cand_root, cand_parts) = if is_absolute_cross_platform(cand_str) {
        let Some(parsed) = split_and_normalize_path(cand_str) else {
            return false;
        };
        parsed
    } else {
        let joined = format!("{}/{}", home_str.trim_end_matches(['/', '\\']), cand_str);
        let Some(parsed) = split_and_normalize_path(&joined) else {
            return false;
        };
        parsed
    };

    // Roots (e.g., `c:` vs `d:`, UNC share vs drive, unix `/` vs relative) must match.
    if !roots_equal(&home_root, &cand_root) {
        return false;
    }

    // Component-wise prefix check prevents `C:\bots\alpha` matching `C:\bots\alpha2\MEMORY.md`.
    if cand_parts.len() <= home_parts.len() {
        return false;
    }
    for (hp, cp) in home_parts.iter().zip(cand_parts.iter()) {
        if !component_equal(hp, cp) {
            return false;
        }
    }

    let rel = &cand_parts[home_parts.len()..];
    let allowed_lexically = match rel {
        [file] => is_valid_root_memory_file(file),
        [dir, file] => dir.eq_ignore_ascii_case("memory") && is_valid_memory_note_name(file),
        _ => false,
    };
    if !allowed_lexically {
        return false;
    }

    // If `bot_home` exists on disk, also verify via `canonicalize` that neither the target
    // nor its parent directory escapes `bot_home` through a symlink or NTFS junction.
    if let Ok(canon_home) = std::fs::canonicalize(bot_home) {
        let resolved_fs_path = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            bot_home.join(candidate)
        };
        if !verify_canonical_containment(&canon_home, &resolved_fs_path) {
            return false;
        }
    }

    true
}

fn verify_canonical_containment(canon_home: &Path, target: &Path) -> bool {
    let check_path = if target.exists() {
        match std::fs::canonicalize(target) {
            Ok(p) => p,
            Err(_) => return false,
        }
    } else if let Some(parent) = target.parent() {
        if parent.exists() {
            match std::fs::canonicalize(parent) {
                Ok(p) => p,
                Err(_) => return false,
            }
        } else {
            return true;
        }
    } else {
        return false;
    };

    let Some(home_s) = canon_home.to_str() else {
        return false;
    };
    let Some(check_s) = check_path.to_str() else {
        return false;
    };
    let Some((hr, hp)) = split_and_normalize_path(home_s) else {
        return false;
    };
    let Some((cr, cp)) = split_and_normalize_path(check_s) else {
        return false;
    };
    if !roots_equal(&hr, &cr) || cp.len() < hp.len() {
        return false;
    }
    hp.iter()
        .zip(cp.iter())
        .all(|(a, b)| component_equal(a, b))
}

fn is_valid_root_memory_file(name: &str) -> bool {
    if !has_safe_filename_chars(name) {
        return false;
    }
    name.eq_ignore_ascii_case("MEMORY.md")
}

fn is_valid_memory_note_name(name: &str) -> bool {
    if !has_safe_filename_chars(name) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".md") else {
        return false;
    };
    if stem.is_empty() || stem.starts_with('.') {
        return false;
    }
    // Reject Windows reserved device names like `CON.md`, `NUL.md`, `COM1.foo.md`.
    let base_stem = stem.split('.').next().unwrap_or("");
    !RESERVED_WINDOWS_NAMES.contains(&base_stem)
}

fn has_safe_filename_chars(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    // Trailing dots or spaces are silently stripped by Win32 APIs and can bypass extension checks.
    if name.ends_with('.') || name.ends_with(' ') {
        return false;
    }
    // Reject NTFS Alternate Data Streams (`:`), path separators, wildcards, and control chars.
    !name.chars().any(|c| {
        matches!(c, ':' | '/' | '\\' | '<' | '>' | '"' | '|' | '?' | '*')
            || (c as u32) < 0x20
            || c == '\x7f'
    })
}

fn is_absolute_cross_platform(raw: &str) -> bool {
    let s = strip_win_extended_prefix(raw);
    if s.starts_with('/') || s.starts_with('\\') {
        return true;
    }
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

fn strip_win_extended_prefix(raw: &str) -> String {
    if let Some(rest) = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\unc\"))
    {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix(r"\\.\"))
    {
        return rest.to_string();
    }
    raw.to_string()
}

/// Split a Windows or POSIX path into `(normalized_root, normalized_components)`.
///
/// Resolves `.` and `..` lexically; returns `None` if `..` attempts to traverse above root
/// or if a Windows drive-relative path like `C:foo` is encountered.
fn split_and_normalize_path(raw: &str) -> Option<(String, Vec<String>)> {
    let stripped = strip_win_extended_prefix(raw);
    if stripped.is_empty() {
        return None;
    }

    let bytes = stripped.as_bytes();
    let (root, rest): (String, &str) = if stripped.starts_with(r"\\") || stripped.starts_with("//")
    {
        // UNC path: `\\server\share\...`
        let after = &stripped[2..];
        let mut iter = after.split(['/', '\\']).filter(|s| !s.is_empty());
        let server = iter.next()?;
        let share = iter.next()?;
        let mut parts: Vec<String> = Vec::new();
        for seg in iter {
            match seg {
                "." => {}
                ".." => {
                    parts.pop()?;
                }
                other => parts.push(other.to_string()),
            }
        }
        return Some((
            format!("//{}/{}", server.to_ascii_lowercase(), share.to_ascii_lowercase()),
            parts,
        ));
    } else if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        // Windows drive path must have a slash after `C:` (reject drive-relative `C:foo`).
        if bytes.len() == 2 || (bytes[2] != b'/' && bytes[2] != b'\\') {
            return None;
        }
        (
            format!("{}:", (bytes[0] as char).to_ascii_lowercase()),
            &stripped[3..],
        )
    } else if stripped.starts_with('/') || stripped.starts_with('\\') {
        ("/".to_string(), &stripped[1..])
    } else {
        // Relative path: use `Path` components only as fallback (should not happen for absolute inputs).
        let mut parts = Vec::new();
        for comp in PathBuf::from(&stripped).components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    parts.pop()?;
                }
                Component::Normal(os) => parts.push(os.to_str()?.to_string()),
                _ => return None,
            }
        }
        return Some((String::new(), parts));
    };

    let mut parts = Vec::new();
    for seg in rest.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            // Attempting to traverse above root fails closed.
            parts.pop()?;
            continue;
        }
        parts.push(seg.to_string());
    }
    Some((root, parts))
}

fn roots_equal(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn component_equal(a: &str, b: &str) -> bool {
    // Windows filesystems are case-insensitive; comparing ASCII case-insensitively prevents
    // `C:\Bots\Alpha` vs `C:\bots\alpha` mismatches while still rejecting sibling prefixes.
    a.eq_ignore_ascii_case(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    // ------------------------------------------------------------------------
    // 1. Policy enum & ExecutionPolicyRegistry (6 tests)
    // ------------------------------------------------------------------------

    #[test]
    fn policy_env_roundtrip_and_unknown_values() {
        assert_eq!(SessionExecutionPolicy::Full.as_env_str(), None);
        assert_eq!(
            SessionExecutionPolicy::ReadOnly.as_env_str(),
            Some("read_only")
        );
        assert_eq!(
            SessionExecutionPolicy::MemoryOnly.as_env_str(),
            Some("memory_only")
        );
        assert_eq!(
            SessionExecutionPolicy::from_env_str("  READ_ONLY "),
            Some(SessionExecutionPolicy::ReadOnly)
        );
        assert_eq!(
            SessionExecutionPolicy::from_env_str("memory_only"),
            Some(SessionExecutionPolicy::MemoryOnly)
        );
        assert_eq!(
            SessionExecutionPolicy::from_env_str("full"),
            Some(SessionExecutionPolicy::Full)
        );
        assert_eq!(SessionExecutionPolicy::from_env_str("readonly"), None);
        assert_eq!(SessionExecutionPolicy::from_env_str(""), None);
    }

    #[test]
    fn registry_register_lookup_unregister_lifecycle() {
        let reg = ExecutionPolicyRegistry::new();
        assert_eq!(reg.get("s1"), SessionExecutionPolicy::Full);
        assert_eq!(reg.lookup("s1"), None);

        reg.register("s1", SessionExecutionPolicy::ReadOnly);
        assert_eq!(reg.get("s1"), SessionExecutionPolicy::ReadOnly);
        assert_eq!(reg.lookup(" s1 "), Some(SessionExecutionPolicy::ReadOnly));

        reg.register("s1", SessionExecutionPolicy::MemoryOnly);
        assert_eq!(reg.get("s1"), SessionExecutionPolicy::MemoryOnly);

        assert_eq!(reg.unregister("s1"), Some(SessionExecutionPolicy::MemoryOnly));
        assert_eq!(reg.get("s1"), SessionExecutionPolicy::Full);
        assert_eq!(reg.unregister("s1"), None);
    }

    #[test]
    fn registry_ignores_blank_session_ids() {
        let reg = ExecutionPolicyRegistry::new();
        reg.register("   ", SessionExecutionPolicy::ReadOnly);
        assert_eq!(reg.lookup(""), None);
        assert_eq!(reg.lookup("   "), None);
        assert_eq!(reg.get("   "), SessionExecutionPolicy::Full);
    }

    #[test]
    fn registry_recovers_from_poisoned_mutex() {
        let reg = std::sync::Arc::new(ExecutionPolicyRegistry::new());
        reg.register("keep-me", SessionExecutionPolicy::ReadOnly);
        let reg_clone = std::sync::Arc::clone(&reg);
        let _ = std::thread::spawn(move || {
            let _guard = reg_clone.policies.lock_or_recover();
            panic!("intentional poison");
        })
        .join();
        assert_eq!(reg.get("keep-me"), SessionExecutionPolicy::ReadOnly);
        reg.register("after-poison", SessionExecutionPolicy::MemoryOnly);
        assert_eq!(reg.get("after-poison"), SessionExecutionPolicy::MemoryOnly);
    }

    #[test]
    fn registry_check_session_http_route_uses_registered_policy() {
        let reg = ExecutionPolicyRegistry::new();
        reg.register("ro-sess", SessionExecutionPolicy::ReadOnly);
        assert!(reg
            .check_session_http_route(Some("ro-sess"), "GET", "/v1/bots/items")
            .is_ok());
        assert_eq!(
            reg.check_session_http_route(Some("ro-sess"), "POST", "/v1/bots/items"),
            Err(LOOK_AROUND_REFUSAL)
        );
        assert!(reg
            .check_session_http_route(None, "POST", "/v1/bots/items")
            .is_ok());
    }

    #[test]
    fn refusal_messages_are_non_empty_and_distinct() {
        assert!(!LOOK_AROUND_REFUSAL.is_empty());
        assert!(!MEMORY_ONLY_REFUSAL.is_empty());
        assert_ne!(LOOK_AROUND_REFUSAL, MEMORY_ONLY_REFUSAL);
    }

    // ------------------------------------------------------------------------
    // 2. HTTP route gate matrix (10 tests)
    // ------------------------------------------------------------------------

    #[test]
    fn http_full_policy_allows_all_routes() {
        assert!(check_http_route(SessionExecutionPolicy::Full, "POST", "/v1/orch/spawn").is_ok());
        assert!(check_http_route(SessionExecutionPolicy::Full, "POST", "/v1/bots/items").is_ok());
        assert!(check_http_route(SessionExecutionPolicy::Full, "DELETE", "/v1/bots/automations").is_ok());
    }

    #[test]
    fn http_readonly_allows_bot_get_and_post_suggestions() {
        assert!(check_http_route(SessionExecutionPolicy::ReadOnly, "GET", "/v1/bots/profile").is_ok());
        assert!(check_http_route(SessionExecutionPolicy::ReadOnly, "get", "/v1/bots/items?status=working").is_ok());
        assert!(check_http_route(SessionExecutionPolicy::ReadOnly, "GET", "/v1/bots/memory").is_ok());
        assert!(check_http_route(SessionExecutionPolicy::ReadOnly, "POST", "/v1/bots/suggestions").is_ok());
        assert!(check_http_route(SessionExecutionPolicy::ReadOnly, "post", "/v1/bots/suggestions/").is_ok());
    }

    #[test]
    fn http_readonly_denies_all_other_bot_write_routes() {
        for path in [
            "/v1/bots/memory/append",
            "/v1/bots/memory/note",
            "/v1/bots/items",
            "/v1/bots/items/update",
            "/v1/bots/items/ask",
            "/v1/bots/automations",
            "/v1/bots/automations/toggle",
            "/v1/bots/automations/delete",
            "/v1/bots/handoffs",
        ] {
            assert_eq!(
                check_http_route(SessionExecutionPolicy::ReadOnly, "POST", path),
                Err(LOOK_AROUND_REFUSAL),
                "expected ReadOnly to deny POST {path}"
            );
        }
        assert_eq!(
            check_http_route(SessionExecutionPolicy::ReadOnly, "DELETE", "/v1/bots/items"),
            Err(LOOK_AROUND_REFUSAL)
        );
    }

    #[test]
    fn http_readonly_denies_every_orch_route_including_get() {
        for (method, path) in [
            ("GET", "/v1/orch/list"),
            ("GET", "/v1/orch/models"),
            ("GET", "/v1/orch"),
            ("POST", "/v1/orch/spawn"),
            ("POST", "/v1/orch/send"),
            ("POST", "/v1/orch/stop"),
        ] {
            assert_eq!(
                check_http_route(SessionExecutionPolicy::ReadOnly, method, path),
                Err(LOOK_AROUND_REFUSAL),
                "expected ReadOnly to deny {method} {path}"
            );
        }
    }

    #[test]
    fn http_memory_only_allows_only_three_memory_routes() {
        assert!(check_http_route(SessionExecutionPolicy::MemoryOnly, "GET", "/v1/bots/memory").is_ok());
        assert!(check_http_route(SessionExecutionPolicy::MemoryOnly, "GET", "/v1/bots/memory?foo=1").is_ok());
        assert!(check_http_route(SessionExecutionPolicy::MemoryOnly, "POST", "/v1/bots/memory/append").is_ok());
        assert!(check_http_route(SessionExecutionPolicy::MemoryOnly, "POST", "/v1/bots/memory/note").is_ok());
    }

    #[test]
    fn http_memory_only_denies_other_bots_and_orch_routes() {
        for (method, path) in [
            ("GET", "/v1/bots/profile"),
            ("GET", "/v1/bots/items"),
            ("POST", "/v1/bots/suggestions"),
            ("POST", "/v1/bots/items"),
            ("POST", "/v1/bots/items/ask"),
            ("POST", "/v1/bots/handoffs"),
            ("POST", "/v1/bots/memory"),
            ("GET", "/v1/bots/memory/append"),
            ("GET", "/v1/orch/list"),
            ("POST", "/v1/orch/spawn"),
        ] {
            assert_eq!(
                check_http_route(SessionExecutionPolicy::MemoryOnly, method, path),
                Err(MEMORY_ONLY_REFUSAL),
                "expected MemoryOnly to deny {method} {path}"
            );
        }
    }

    #[test]
    fn http_denies_path_traversal_and_encoded_slash_bypass() {
        for path in [
            "/v1/bots/../orch/spawn",
            "/v1/bots/%2e%2e/orch/list",
            "/v1/bots/memory%2f..%2fitems",
            "/v1/bots//items",
            "/v1/bots\\items",
            "v1/bots/memory",
            "/v1/bots/memory\n",
        ] {
            assert_eq!(
                check_http_route(SessionExecutionPolicy::ReadOnly, "GET", path),
                Err(LOOK_AROUND_REFUSAL),
                "expected ReadOnly to deny malformed path {path:?}"
            );
            assert_eq!(
                check_http_route(SessionExecutionPolicy::MemoryOnly, "GET", path),
                Err(MEMORY_ONLY_REFUSAL),
                "expected MemoryOnly to deny malformed path {path:?}"
            );
        }
    }

    #[test]
    fn http_denies_empty_method_or_non_get_methods() {
        assert_eq!(
            check_http_route(SessionExecutionPolicy::ReadOnly, "", "/v1/bots/items"),
            Err(LOOK_AROUND_REFUSAL)
        );
        assert_eq!(
            check_http_route(SessionExecutionPolicy::ReadOnly, "PUT", "/v1/bots/suggestions"),
            Err(LOOK_AROUND_REFUSAL)
        );
        assert_eq!(
            check_http_route(SessionExecutionPolicy::ReadOnly, "PATCH", "/v1/bots/suggestions"),
            Err(LOOK_AROUND_REFUSAL)
        );
    }

    // ------------------------------------------------------------------------
    // 3. Shell wrappers & injection defenses (18 tests)
    // ------------------------------------------------------------------------

    #[test]
    fn shell_allows_posix_and_windows_read_only_wrappers() {
        assert!(command_allowed("bash -lc 'git status --short'"));
        assert!(command_allowed("bash -l -c 'git log -n 5 --oneline'"));
        assert!(command_allowed("sh -c 'rg TODO src'"));
        assert!(command_allowed(r#"cmd /c "git status""#));
        assert!(command_allowed(r#"cmd.exe /d /c "git diff --stat""#));
        assert!(command_allowed("cmd /c git status --short"));
        assert!(command_allowed(r#"powershell -Command "git status""#));
        assert!(command_allowed(
            r#"pwsh -NoProfile -Command "git worktree list""#
        ));
        assert!(command_allowed(
            "powershell.exe -NoProfile -NonInteractive -Command git log -n 3"
        ));
    }

    #[test]
    fn shell_rejects_cmd_chaining_inside_quotes() {
        assert!(!command_allowed(r#"cmd /c "git status & del foo""#));
        assert!(!command_allowed(r#"cmd /c "git status && del foo""#));
        assert!(!command_allowed(r#"cmd /c "git status | findstr a""#));
        assert!(!command_allowed(r#"cmd /c "git status > out.txt""#));
    }

    #[test]
    fn shell_rejects_cmd_single_quote_bypass() {
        // cmd.exe does not treat single quotes as quoting delimiters.
        assert!(!command_allowed("cmd /c 'git status & del foo'"));
        assert!(!command_allowed("cmd /c 'git status'"));
    }

    #[test]
    fn shell_rejects_posix_wrapper_injection_and_extra_args() {
        assert!(!command_allowed("bash -lc 'git status; rm -rf /'"));
        assert!(!command_allowed("sh -c 'git status' && id"));
        assert!(!command_allowed("bash -c 'git $0' status"));
        assert!(!command_allowed("bash --rcfile /tmp/evil -c 'git status'"));
        assert!(!command_allowed("bash -i -c 'git status'"));
    }

    #[test]
    fn shell_rejects_powershell_encoded_command_and_file_flags() {
        assert!(!command_allowed("powershell -EncodedCommand Z2l0IHN0YXR1cw=="));
        assert!(!command_allowed("powershell -enc Z2l0IHN0YXR1cw=="));
        assert!(!command_allowed("powershell -ec Z2l0IHN0YXR1cw=="));
        assert!(!command_allowed("powershell -e Z2l0IHN0YXR1cw=="));
        assert!(!command_allowed("pwsh -en Z2l0IHN0YXR1cw=="));
        assert!(!command_allowed("pwsh -NoProfile -EncodedCommand Z2l0"));
        assert!(!command_allowed("powershell -File script.ps1"));
        assert!(!command_allowed("pwsh -f script.ps1"));
        assert!(!command_allowed("powershell -NoExit -Command \"git status\""));
    }

    #[test]
    fn shell_rejects_cmd_unsafe_switches() {
        assert!(!command_allowed(r#"cmd /k "git status""#));
        assert!(!command_allowed(r#"cmd /v:on /c "git status""#));
        assert!(!command_allowed("cmd /c"));
    }

    #[test]
    fn shell_rejects_excessive_wrapper_nesting() {
        assert!(!command_allowed(
            r#"bash -lc "sh -c 'pwsh -Command git status'""#
        ));
    }

    #[test]
    fn shell_rejects_pipes_and_logical_operators() {
        assert!(!command_allowed("git status | cat"));
        assert!(!command_allowed("git status || rm -rf /"));
        assert!(!command_allowed("git status && whoami"));
        assert!(!command_allowed("git status & calc"));
        assert!(!command_allowed("git status ; id"));
    }

    #[test]
    fn shell_rejects_redirections() {
        assert!(!command_allowed("git status > out.txt"));
        assert!(!command_allowed("git status >> out.txt"));
        assert!(!command_allowed("cat < secret.txt"));
        assert!(!command_allowed("git log 2>&1"));
    }

    #[test]
    fn shell_rejects_command_substitution_and_backticks() {
        assert!(!command_allowed("git show `whoami`"));
        assert!(!command_allowed("git show $(whoami)"));
        assert!(!command_allowed("rg \"$(id)\" src"));
        assert!(!command_allowed("rg '`id`' src"));
    }

    #[test]
    fn shell_rejects_variable_expansions_posix_and_windows() {
        assert!(!command_allowed("cat $HOME/.ssh/id_rsa"));
        assert!(!command_allowed("cat ${HOME}/.ssh/id_rsa"));
        assert!(!command_allowed("cat \"$HOME/.ssh/id_rsa\""));
        assert!(!command_allowed("cat %USERPROFILE%\\.ssh\\id_rsa"));
        assert!(!command_allowed("dir %COMSPEC%"));
        assert!(!command_allowed("cat !USERPROFILE!\\secret"));
    }

    #[test]
    fn shell_rejects_newlines_carriage_returns_and_nul() {
        assert!(!command_allowed("git status\nrm -rf /"));
        assert!(!command_allowed("git status\rdir"));
        assert!(!command_allowed("git status\0"));
        assert!(!command_allowed(""));
        assert!(!command_allowed("   \t  "));
    }

    #[test]
    fn shell_rejects_wildcards_subshells_and_tilde() {
        assert!(!command_allowed("cat *.txt"));
        assert!(!command_allowed("ls src/?"));
        assert!(!command_allowed("ls src/[a-z]"));
        assert!(!command_allowed("ls ~/.ssh"));
        assert!(!command_allowed("(git status)"));
        assert!(!command_allowed("{ git status }"));
        assert!(!command_allowed("git^ status"));
    }

    #[test]
    fn shell_rejects_unclosed_quotes_and_escaped_quote_ambiguity() {
        assert!(!command_allowed("rg \"unclosed src"));
        assert!(!command_allowed("rg 'unclosed src"));
        assert!(!command_allowed(r#"cmd /c "git status\" & calc""#));
        assert!(!command_allowed(r#"rg "foo\"bar" src"#));
    }

    #[test]
    fn shell_rejects_path_disguised_binaries_and_env_prefixes() {
        assert!(!command_allowed("./git status"));
        assert!(!command_allowed("/usr/bin/git status"));
        assert!(!command_allowed(r"C:\Program Files\Git\bin\git.exe status"));
        assert!(!command_allowed(r"..\git status"));
        assert!(!command_allowed("git.bat status"));
        assert!(!command_allowed("git.cmd status"));
        assert!(!command_allowed("GIT_PAGER=evil git log"));
        assert!(!command_allowed("FOO=bar rg todo src"));
        assert!(!command_allowed(r#""git" status"#));
    }

    #[test]
    fn shell_rejects_non_whitelisted_programs() {
        for cmd in [
            "rm -rf .",
            "del foo.txt",
            "mv a b",
            "cp a b",
            "mkdir evil",
            "touch evil",
            "curl https://example.com",
            "wget https://example.com",
            "node -e 'process.exit(0)'",
            "python -c 'print(1)'",
            "npm install",
            "cargo test",
            "find . -exec rm {} ;",
            "echo hello",
            "sed -i s/a/b/ file",
        ] {
            assert!(!command_allowed(cmd), "expected denial for {cmd}");
        }
    }

    // ------------------------------------------------------------------------
    // 4. Git whitelist & adversarial flags (12 tests)
    // ------------------------------------------------------------------------

    #[test]
    fn git_allows_read_only_subcommands() {
        assert!(command_allowed("git status"));
        assert!(command_allowed("git status --short --branch"));
        assert!(command_allowed("git -C src-tauri status --porcelain"));
        assert!(command_allowed("git --no-pager log -n 10 --oneline"));
        assert!(command_allowed("git show HEAD --stat"));
        assert!(command_allowed("git diff --stat HEAD~1"));
        assert!(command_allowed("git diff --cached"));
        assert!(command_allowed("git branch"));
        assert!(command_allowed("git branch -a"));
        assert!(command_allowed("git branch -r"));
        assert!(command_allowed("git branch --all"));
        assert!(command_allowed("git branch --remotes"));
        assert!(command_allowed("git rev-parse --abbrev-ref HEAD"));
        assert!(command_allowed("git ls-files -m -o --exclude-standard"));
        assert!(command_allowed("git worktree list"));
        assert!(command_allowed("git worktree list --porcelain"));
    }

    #[test]
    fn git_rejects_config_injection_flags() {
        assert!(!command_allowed("git -c core.pager=evil status"));
        assert!(!command_allowed("git -c diff.external=evil diff"));
        assert!(!command_allowed("git -c core.fsmonitor=evil status"));
        assert!(!command_allowed("git --config-env=core.pager=PAGER log"));
        assert!(!command_allowed("git --exec-path=/tmp/evil status"));
        assert!(!command_allowed("git status -c core.pager=evil"));
    }

    #[test]
    fn git_rejects_output_ext_diff_exec_textconv_and_no_index() {
        assert!(!command_allowed("git diff --output=leak.patch"));
        assert!(!command_allowed("git diff --output leak.patch"));
        assert!(!command_allowed("git diff --ext-diff"));
        assert!(!command_allowed("git diff --textconv"));
        assert!(!command_allowed("git diff --no-index /etc/passwd /dev/null"));
        assert!(!command_allowed("git log --exec=whoami"));
        assert!(!command_allowed("git show --output=dump.txt HEAD"));
        assert!(!command_allowed("git log --pathspec-from-file=/etc/passwd"));
    }

    #[test]
    fn git_rejects_pathspec_magic() {
        assert!(!command_allowed("git status :!secret"));
        assert!(!command_allowed("git diff :(attr:diff=evil)"));
        assert!(!command_allowed("git ls-files :(glob)**/*.rs"));
        assert!(!command_allowed("git log -- :/"));
    }

    #[test]
    fn git_branch_rejects_creation_deletion_and_renaming() {
        assert!(!command_allowed("git branch new-branch"));
        assert!(!command_allowed("git branch -d old-branch"));
        assert!(!command_allowed("git branch -D old-branch"));
        assert!(!command_allowed("git branch -m old new"));
        assert!(!command_allowed("git branch -f main HEAD~1"));
        assert!(!command_allowed("git branch --set-upstream-to=origin/main"));
    }

    #[test]
    fn git_worktree_rejects_mutating_subcommands() {
        assert!(!command_allowed("git worktree"));
        assert!(!command_allowed("git worktree add ../wt"));
        assert!(!command_allowed("git worktree remove ../wt"));
        assert!(!command_allowed("git worktree prune"));
        assert!(!command_allowed("git worktree move a b"));
        assert!(!command_allowed("git worktree lock ../wt"));
    }

    #[test]
    fn git_rejects_write_subcommands() {
        for cmd in [
            "git add .",
            "git commit -m test",
            "git push origin main",
            "git pull",
            "git fetch",
            "git checkout main",
            "git switch main",
            "git reset --hard",
            "git clean -fd",
            "git stash",
            "git rebase main",
            "git merge feature",
            "git tag v1.0",
            "git config user.name evil",
            "git clone https://github.com/a/b",
        ] {
            assert!(!command_allowed(cmd), "expected git denial for {cmd}");
        }
    }

    #[test]
    fn git_rejects_malformed_dash_c_global_flag() {
        assert!(!command_allowed("git -C"));
        assert!(!command_allowed("git -C -c status"));
        assert!(!command_allowed("git"));
    }

    // ------------------------------------------------------------------------
    // 5. gh whitelist & adversarial flags (6 tests)
    // ------------------------------------------------------------------------

    #[test]
    fn gh_allows_read_only_pr_issue_run_queries() {
        assert!(command_allowed("gh pr view 123"));
        assert!(command_allowed("gh pr view 123 --json title,state,url"));
        assert!(command_allowed("gh pr list --state open --limit 20"));
        assert!(command_allowed("gh pr checks 123"));
        assert!(command_allowed("gh pr diff 123"));
        assert!(command_allowed("gh issue view 42"));
        assert!(command_allowed("gh issue list --label bug"));
        assert!(command_allowed("gh run view 999"));
        assert!(command_allowed("gh run list --limit 10"));
        assert!(command_allowed("gh pr view 123 --hostname github.com"));
        assert!(command_allowed("gh pr view 123 --hostname=github.com"));
        assert!(command_allowed("gh pr list -R owner/repo"));
        assert!(command_allowed("gh pr list --repo github.com/owner/repo"));
    }

    #[test]
    fn gh_rejects_method_field_input_web_and_watch_flags() {
        assert!(!command_allowed("gh pr view 123 -X POST"));
        assert!(!command_allowed("gh pr view 123 --method POST"));
        assert!(!command_allowed("gh pr view 123 --method=DELETE"));
        assert!(!command_allowed("gh pr view 123 -f body=hi"));
        assert!(!command_allowed("gh pr view 123 -F body=@file"));
        assert!(!command_allowed("gh pr view 123 --field a=b"));
        assert!(!command_allowed("gh pr view 123 --raw-field a=b"));
        assert!(!command_allowed("gh pr view 123 --input body.json"));
        assert!(!command_allowed("gh pr view 123 --web"));
        assert!(!command_allowed("gh pr view 123 -w"));
        assert!(!command_allowed("gh pr checks 123 --watch"));
        assert!(!command_allowed("gh pr view 123 -wX"));
    }

    #[test]
    fn gh_rejects_non_github_hostname_and_repo_redirect() {
        assert!(!command_allowed("gh pr view 123 --hostname evil.example.com"));
        assert!(!command_allowed("gh pr view 123 --hostname=evil.example.com"));
        assert!(!command_allowed("gh pr view 123 --hostname"));
        assert!(!command_allowed("gh pr list -R evil.example.com/owner/repo"));
        assert!(!command_allowed("gh pr list --repo=https://evil.com/a/b"));
    }

    #[test]
    fn gh_rejects_mutating_and_arbitrary_subcommands() {
        for cmd in [
            "gh api /repos/a/b",
            "gh auth token",
            "gh pr create --title x",
            "gh pr merge 123",
            "gh pr close 123",
            "gh pr comment 123 --body hi",
            "gh issue create --title x",
            "gh issue close 12",
            "gh run rerun 999",
            "gh run cancel 999",
            "gh repo clone a/b",
            "gh pr",
        ] {
            assert!(!command_allowed(cmd), "expected gh denial for {cmd}");
        }
    }

    // ------------------------------------------------------------------------
    // 6. Read-only search & text inspection commands (6 tests)
    // ------------------------------------------------------------------------

    #[test]
    fn search_and_text_view_commands_allow_normal_read_only_usage() {
        assert!(command_allowed("rg TODO src"));
        assert!(command_allowed(r#"rg -n --hidden "LockOrRecover" src-tauri/src"#));
        assert!(command_allowed("fd read_only src-tauri"));
        assert!(command_allowed("findstr /s /i LockOrRecover src-tauri\\src\\main.rs"));
        assert!(command_allowed("where git"));
        assert!(command_allowed("which rg"));
        assert!(command_allowed("ls -la src"));
        assert!(command_allowed("dir src-tauri"));
        assert!(command_allowed("cat Cargo.toml"));
        assert!(command_allowed("head -n 50 README.md"));
        assert!(command_allowed("tail -n 30 README.md"));
        assert!(command_allowed("wc -l README.md"));
        assert!(command_allowed("tree src/shared"));
    }

    #[test]
    fn rg_rejects_pre_and_hostname_bin_execution_flags() {
        assert!(!command_allowed("rg --pre evil foo src"));
        assert!(!command_allowed("rg --pre=evil foo src"));
        assert!(!command_allowed("rg --pre-glob '*.pdf' foo src"));
        assert!(!command_allowed("rg --hostname-bin evil foo src"));
        assert!(!command_allowed("rg --hostname-bin=evil foo src"));
    }

    #[test]
    fn fd_rejects_exec_and_exec_batch_flags() {
        assert!(!command_allowed("fd -x rm"));
        assert!(!command_allowed("fd -X rm"));
        assert!(!command_allowed("fd --exec rm"));
        assert!(!command_allowed("fd --exec=rm"));
        assert!(!command_allowed("fd --exec-batch rm"));
        assert!(!command_allowed("fd --exec-batch=rm"));
        assert!(!command_allowed("fd -Hx rm"));
        assert!(!command_allowed("fd --batch-size 10"));
    }

    #[test]
    fn tail_rejects_follow_and_tree_rejects_output_file() {
        assert!(!command_allowed("tail -f app.log"));
        assert!(!command_allowed("tail -F app.log"));
        assert!(!command_allowed("tail --follow app.log"));
        assert!(!command_allowed("tail -nf app.log"));
        assert!(!command_allowed("tree -o dump.txt"));
        assert!(!command_allowed("tree --output=dump.txt"));
    }

    // ------------------------------------------------------------------------
    // 7. Claude tool gate (7 tests)
    // ------------------------------------------------------------------------

    #[test]
    fn claude_tool_full_allows_everything() {
        assert!(claude_tool_allowed(
            SessionExecutionPolicy::Full,
            "Write",
            &json!({ "file_path": "a.rs" })
        )
        .is_ok());
        assert!(claude_tool_allowed(
            SessionExecutionPolicy::Full,
            "Bash",
            &json!({ "command": "rm -rf /" })
        )
        .is_ok());
    }

    #[test]
    fn claude_tool_readonly_allows_read_tools_and_safe_bash() {
        for tool in ["Read", "Grep", "Glob", "LS", "TodoWrite", "read", "grep"] {
            assert!(
                claude_tool_allowed(SessionExecutionPolicy::ReadOnly, tool, &json!({})).is_ok(),
                "expected ReadOnly to allow {tool}"
            );
        }
        assert!(claude_tool_allowed(
            SessionExecutionPolicy::ReadOnly,
            "Bash",
            &json!({ "command": "git status --short" })
        )
        .is_ok());
    }

    #[test]
    fn claude_tool_readonly_denies_write_tools_and_unsafe_bash() {
        for tool in [
            "Write",
            "Edit",
            "MultiEdit",
            "NotebookEdit",
            "WebFetch",
            "WebSearch",
            "Task",
            "Agent",
            "mcp__github__create_issue",
        ] {
            assert_eq!(
                claude_tool_allowed(SessionExecutionPolicy::ReadOnly, tool, &json!({})),
                Err(LOOK_AROUND_REFUSAL),
                "expected ReadOnly to deny {tool}"
            );
        }
        assert_eq!(
            claude_tool_allowed(
                SessionExecutionPolicy::ReadOnly,
                "Bash",
                &json!({ "command": "git commit -m nope" })
            ),
            Err(LOOK_AROUND_REFUSAL)
        );
        assert_eq!(
            claude_tool_allowed(SessionExecutionPolicy::ReadOnly, "Bash", &json!({})),
            Err(LOOK_AROUND_REFUSAL)
        );
    }

    #[test]
    fn claude_tool_memory_only_without_home_fails_closed() {
        assert_eq!(
            claude_tool_allowed(
                SessionExecutionPolicy::MemoryOnly,
                "Read",
                &json!({ "file_path": "MEMORY.md" })
            ),
            Err(MEMORY_ONLY_REFUSAL)
        );
        assert_eq!(
            claude_tool_allowed(
                SessionExecutionPolicy::MemoryOnly,
                "Bash",
                &json!({ "command": "git status" })
            ),
            Err(MEMORY_ONLY_REFUSAL)
        );
    }

    #[test]
    fn claude_tool_memory_only_with_home_enforces_path_boundary() {
        let home = Path::new(r"C:\data\bots\alpha");
        assert!(claude_tool_allowed_in_home(
            SessionExecutionPolicy::MemoryOnly,
            Some(home),
            "Read",
            &json!({ "file_path": r"C:\data\bots\alpha\MEMORY.md" })
        )
        .is_ok());
        assert!(claude_tool_allowed_in_home(
            SessionExecutionPolicy::MemoryOnly,
            Some(home),
            "Write",
            &json!({ "file_path": r"C:\data\bots\alpha\memory\2026-04-01.md" })
        )
        .is_ok());
        assert_eq!(
            claude_tool_allowed_in_home(
                SessionExecutionPolicy::MemoryOnly,
                Some(home),
                "Edit",
                &json!({ "file_path": r"C:\data\bots\alpha\SOUL.md" })
            ),
            Err(MEMORY_ONLY_REFUSAL)
        );
        assert_eq!(
            claude_tool_allowed_in_home(
                SessionExecutionPolicy::MemoryOnly,
                Some(home),
                "Bash",
                &json!({ "command": "git status" })
            ),
            Err(MEMORY_ONLY_REFUSAL)
        );
        assert_eq!(
            claude_tool_allowed_in_home(
                SessionExecutionPolicy::MemoryOnly,
                Some(home),
                "Read",
                &json!({})
            ),
            Err(MEMORY_ONLY_REFUSAL)
        );
    }

    // ------------------------------------------------------------------------
    // 8. memory_path_allowed adversarial tests (10 tests)
    // ------------------------------------------------------------------------

    #[test]
    fn memory_path_allows_memory_md_and_direct_memory_notes() {
        let home = Path::new(r"C:\data\bots\alpha");
        assert!(memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\MEMORY.md")));
        assert!(memory_path_allowed(home, Path::new("C:/data/bots/alpha/MEMORY.md")));
        assert!(memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\memory\2026-04-01.md")));
        assert!(memory_path_allowed(home, Path::new("MEMORY.md")));
        assert!(memory_path_allowed(home, Path::new("memory/2026-04-01.md")));
        assert!(memory_path_allowed(home, Path::new(r"\\?\C:\data\bots\alpha\MEMORY.md")));
        assert!(memory_path_allowed(home, Path::new(r"C:\DATA\BOTS\ALPHA\memory\note.MD")));
    }

    #[test]
    fn memory_path_rejects_traversal_and_sibling_files() {
        let home = Path::new(r"C:\data\bots\alpha");
        assert!(!memory_path_allowed(home, Path::new("memory/../../SOUL.md")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\memory\..\SOUL.md")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\SOUL.md")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\bot.json")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\scripts\run.ps1")));
        assert!(!memory_path_allowed(home, Path::new(r"..\beta\MEMORY.md")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\beta\MEMORY.md")));
    }

    #[test]
    fn memory_path_rejects_windows_prefix_collision_and_case_bypass() {
        let home = Path::new(r"C:\data\bots\alpha");
        // Prefix collision: `alpha` must NOT match `alpha2`.
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha2\MEMORY.md")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha-backup\memory\a.md")));
        // Different drive root.
        assert!(!memory_path_allowed(home, Path::new(r"D:\data\bots\alpha\MEMORY.md")));
        // UNC share escape.
        assert!(!memory_path_allowed(home, Path::new(r"\\evil\share\MEMORY.md")));
        // Drive-relative path (`C:MEMORY.md`).
        assert!(!memory_path_allowed(home, Path::new("C:MEMORY.md")));
    }

    #[test]
    fn memory_path_rejects_nested_dirs_non_md_and_windows_special_names() {
        let home = Path::new(r"C:\data\bots\alpha");
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\memory\sub\a.md")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\memory\note.txt")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\memory\.md")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\memory\.hidden.md")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\memory\CON.md")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\memory\nul.md")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\memory\note.md.")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\memory\note.md ")));
        assert!(!memory_path_allowed(home, Path::new(r"C:\data\bots\alpha\MEMORY.md:ads")));
    }

    #[test]
    fn memory_path_rejects_empty_and_root_paths() {
        assert!(!memory_path_allowed(Path::new(""), Path::new("MEMORY.md")));
        assert!(!memory_path_allowed(Path::new(r"C:\data\bots\alpha"), Path::new("")));
        assert!(!memory_path_allowed(Path::new(r"C:\data\bots\alpha"), Path::new(r"C:\data\bots\alpha")));
        assert!(!memory_path_allowed(Path::new(r"C:\data\bots\alpha"), Path::new(r"C:\data\bots\alpha\memory")));
    }

    #[test]
    fn memory_path_allows_posix_paths_and_rejects_posix_traversal() {
        let home = Path::new("/tmp/mt/bots/alpha");
        assert!(memory_path_allowed(home, Path::new("/tmp/mt/bots/alpha/MEMORY.md")));
        assert!(memory_path_allowed(home, Path::new("/tmp/mt/bots/alpha/memory/2026-04-01.md")));
        assert!(!memory_path_allowed(home, Path::new("/tmp/mt/bots/alpha/memory/../../SOUL.md")));
        assert!(!memory_path_allowed(home, Path::new("/tmp/mt/bots/alpha2/MEMORY.md")));
    }

    #[test]
    fn memory_path_verifies_real_filesystem_paths_on_disk() {
        let uniq = format!(
            "mt-ro-policy-test-{}-{}",
            std::process::id(),
            now_ms()
        );
        let root = std::env::temp_dir().join(uniq);
        let bot_home = root.join("alpha");
        let mem_dir = bot_home.join("memory");
        std::fs::create_dir_all(&mem_dir).unwrap();
        std::fs::write(bot_home.join("MEMORY.md"), "# Memory\n").unwrap();
        std::fs::write(bot_home.join("SOUL.md"), "# Soul\n").unwrap();

        assert!(memory_path_allowed(&bot_home, &bot_home.join("MEMORY.md")));
        assert!(memory_path_allowed(&bot_home, &mem_dir.join("new-note.md")));
        assert!(!memory_path_allowed(&bot_home, &bot_home.join("SOUL.md")));
        assert!(!memory_path_allowed(
            &bot_home,
            &mem_dir.join("..").join("SOUL.md")
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    // ------------------------------------------------------------------------
    // 9. Extended adversarial & edge-case tests (16 tests -> 55+ total)
    // ------------------------------------------------------------------------

    #[test]
    fn shell_rejects_powershell_semicolon_and_pipe_inside_command() {
        assert!(!command_allowed(
            r#"powershell -NoProfile -Command "git status; Start-Process calc""#
        ));
        assert!(!command_allowed(
            r#"pwsh -Command "git log | Out-File dump.txt""#
        ));
        assert!(!command_allowed(
            r#"powershell -Command "git status > out.txt""#
        ));
    }

    #[test]
    fn shell_rejects_posix_pipe_and_redirection_inside_wrapper() {
        assert!(!command_allowed("bash -lc 'git status | head -n 5'"));
        assert!(!command_allowed("sh -c 'git diff > /tmp/leak.diff'"));
        assert!(!command_allowed("bash -lc 'cat < /etc/passwd'"));
    }

    #[test]
    fn shell_allows_mixed_case_windows_wrappers_and_exe_suffixes() {
        assert!(command_allowed(r#"CMD /C "git status""#));
        assert!(command_allowed(r#"CMD.EXE /D /C "git log -n 3 --oneline""#));
        assert!(command_allowed(
            r#"PowerShell.exe -NoProfile -Command "git diff --stat""#
        ));
        assert!(command_allowed(r#"PWSH.EXE -c "rg TODO src""#));
    }

    #[test]
    fn shell_rejects_posix_comment_and_tab_control_injection() {
        assert!(!command_allowed("# git status"));
        assert!(!command_allowed("git status # comment"));
        assert!(!command_allowed("git status\x0bcat"));
        assert!(!command_allowed("git status\x1b[31m"));
    }

    #[test]
    fn shell_rejects_quoted_subcommand_injection_and_backtick_in_double_quotes() {
        assert!(!command_allowed(r#"rg "`whoami`" src"#));
        assert!(!command_allowed(r#"rg "foo;rm -rf /" src"#));
        assert!(!command_allowed(r#"rg "foo&calc" src"#));
        assert!(!command_allowed(r#"rg "foo|cat" src"#));
    }

    #[test]
    fn shell_allows_git_log_single_percent_format_while_blocking_env_vars() {
        assert!(command_allowed(r#"git log -n 5 --format="%h %s""#));
        assert!(!command_allowed(r#"git log -n 5 --format="%PATH%""#));
        assert!(!command_allowed(r#"git log -n 5 --format=%COMSPEC%"#));
    }

    #[test]
    fn git_allows_show_rev_colon_path_while_rejecting_leading_colon_pathspec() {
        assert!(command_allowed("git show HEAD:src-tauri/Cargo.toml"));
        assert!(!command_allowed("git show :!Cargo.toml"));
        assert!(!command_allowed("git diff -- :(exclude)Cargo.toml"));
    }

    #[test]
    fn git_rejects_git_dir_work_tree_and_paginate_global_flags() {
        assert!(!command_allowed("git --git-dir=/tmp/evil status"));
        assert!(!command_allowed("git --work-tree=/tmp/evil status"));
        assert!(!command_allowed("git -p log"));
        assert!(!command_allowed("git --paginate status"));
        assert!(!command_allowed("git --bare status"));
    }

    #[test]
    fn git_branch_allows_verbose_and_show_current_only_without_positionals() {
        assert!(command_allowed("git branch -v"));
        assert!(command_allowed("git branch -vv"));
        assert!(command_allowed("git branch --show-current"));
        assert!(command_allowed("git branch -a -v"));
        assert!(!command_allowed("git branch -a new-name"));
        assert!(!command_allowed("git branch --delete feature"));
    }

    #[test]
    fn gh_rejects_hostname_suffix_spoofing_and_non_https_repo_urls() {
        assert!(!command_allowed(
            "gh pr view 1 --hostname github.com.evil.com"
        ));
        assert!(!command_allowed(
            "gh issue view 1 --hostname=evil-github.com"
        ));
        assert!(!command_allowed(
            "gh pr list --repo http://github.com/owner/repo"
        ));
        assert!(!command_allowed("gh pr list -R"));
    }

    #[test]
    fn gh_allows_issue_and_run_with_json_and_limit_flags() {
        assert!(command_allowed("gh issue list --state open --json number,title"));
        assert!(command_allowed("gh run list --workflow ci.yml --limit 5"));
        assert!(command_allowed("gh run view 12345 --log-failed"));
    }

    #[test]
    fn fd_and_rg_allow_safe_extension_and_pattern_flags() {
        assert!(command_allowed("fd -e rs -t f src-tauri"));
        assert!(command_allowed("rg -i -e LockOrRecover src-tauri/src"));
        assert!(!command_allowed("fd -t f -x rm"));
        assert!(!command_allowed("rg --pre=cat foo src"));
    }

    #[test]
    fn memory_path_rejects_bounce_out_and_back_in_traversal() {
        let home = Path::new(r"C:\data\bots\alpha");
        assert!(!memory_path_allowed(
            home,
            Path::new("memory/../../alpha/MEMORY.md")
        ));
        assert!(!memory_path_allowed(
            home,
            Path::new(r"C:\data\bots\alpha\memory\..\MEMORY.md")
        ));
    }

    #[test]
    fn memory_path_rejects_uppercase_non_memory_files_in_home() {
        let home = Path::new(r"C:\data\bots\alpha");
        assert!(!memory_path_allowed(
            home,
            Path::new(r"C:\DATA\BOTS\ALPHA\SOUL.md")
        ));
        assert!(!memory_path_allowed(
            home,
            Path::new(r"C:\DATA\BOTS\ALPHA\AGENTS.md")
        ));
        assert!(!memory_path_allowed(
            home,
            Path::new(r"C:\DATA\BOTS\ALPHA\CLAUDE.md")
        ));
    }

    #[test]
    fn claude_tool_readonly_handles_case_and_non_string_command_input() {
        assert_eq!(
            claude_tool_allowed(
                SessionExecutionPolicy::ReadOnly,
                "bash",
                &json!({ "command": 12345 })
            ),
            Err(LOOK_AROUND_REFUSAL)
        );
        assert_eq!(
            claude_tool_allowed(
                SessionExecutionPolicy::ReadOnly,
                "BASH",
                &json!({ "command": "cmd /c \"git status & del foo\"" })
            ),
            Err(LOOK_AROUND_REFUSAL)
        );
        assert!(claude_tool_allowed(
            SessionExecutionPolicy::ReadOnly,
            "BASH",
            &json!({ "command": "pwsh -NoProfile -Command \"git status\"" })
        )
        .is_ok());
    }

    #[test]
    fn http_route_memory_only_handles_trailing_slash_and_case_methods() {
        assert!(check_http_route(
            SessionExecutionPolicy::MemoryOnly,
            "get",
            "/v1/bots/memory/"
        )
        .is_ok());
        assert!(check_http_route(
            SessionExecutionPolicy::MemoryOnly,
            "post",
            "/v1/bots/memory/append/"
        )
        .is_ok());
        assert!(check_http_route(
            SessionExecutionPolicy::MemoryOnly,
            "post",
            "/v1/bots/memory/note/"
        )
        .is_ok());
        assert_eq!(
            check_http_route(
                SessionExecutionPolicy::MemoryOnly,
                "DELETE",
                "/v1/bots/memory/note"
            ),
            Err(MEMORY_ONLY_REFUSAL)
        );
    }

    #[test]
    fn memory_path_rejects_trailing_space_and_dot() {
        let home = Path::new(r"C:\data\bots\alpha");
        assert!(!memory_path_allowed(
            home,
            Path::new(r"C:\data\bots\alpha\memory\note.md ")
        ));
        assert!(!memory_path_allowed(
            home,
            Path::new(r"C:\data\bots\alpha\memory\note.md.")
        ));
    }
}
