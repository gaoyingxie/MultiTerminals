//! What pi's `auth.json` holds, read and never written.
//!
//! # Why the app reads it at all
//!
//! A chat that cannot reach a model says nothing until a prompt goes out, and
//! then the reader has already spent the message. `auth.json` is the one file on
//! disk that names the providers pi has credentials for, so it is the only
//! at-rest answer to "is this account signed in anywhere".
//!
//! It is a *fact*, not a verdict. pi authenticates in three more ways this module
//! cannot see — ambient environment variables (`ANTHROPIC_API_KEY` and friends,
//! `pi-ai`'s `resolveProviderAuth` falls back to env when nothing is stored),
//! credentials embedded in a custom provider in `models.json`, and ambient
//! credential chains (AWS profiles, Google ADC). A machine with an empty
//! `auth.json` and a working `models.json` provider is signed in. So nothing here
//! may claim "not signed in"; the caller decides what an empty set means, and pi
//! itself stays the authority.
//!
//! # Path resolution
//!
//! pi's own `getAuthPath()` (`config.js`) is `join(getAgentDir(), "auth.json")`,
//! and `getAgentDir()` is `PI_CODING_AGENT_DIR` when that variable is set and
//! non-empty, otherwise `join(homedir(), CONFIG_DIR_NAME, "agent")` with
//! `CONFIG_DIR_NAME = pkg.piConfig?.configDir || ".pi"`. The variable's name is
//! `${APP_NAME.toUpperCase()}_CODING_AGENT_DIR` and `APP_NAME` is
//! `pkg.piConfig?.name || "pi"`, so a fork that renames itself moves the file;
//! this module hard-codes the stock names, the same assumption `pi_session.rs`
//! already makes for the session directory. `--agent-dir` is the same variable —
//! pi's CLI sets it before the process starts, and the processes this app spawns
//! inherit this app's environment, so both halves read one profile.
//!
//! # Never written
//!
//! pi's `FileAuthStorageBackend` creates `auth.json` (`{}`) on first use and
//! rewrites it on every token refresh, under a lock. Touching that file from
//! here would race that lock, and a stray write is exactly the "config pollution"
//! this app must not commit. So: open read-only, never create, never repair.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::paths;

/// The environment variable pi's `getAgentDir()` reads.
const ENV_AGENT_DIR: &str = "PI_CODING_AGENT_DIR";

/// pi's `CONFIG_DIR_NAME` for a stock install.
const CONFIG_DIR_NAME: &str = ".pi";

/// pi's folder inside the config directory.
const AGENT_DIR_NAME: &str = "agent";

/// The file itself.
const AUTH_FILE: &str = "auth.json";

/// A credential file is a few hundred bytes per provider. Anything past this is
/// not an `auth.json` — a log, a database, a file the reader pointed at by
/// accident — and reading it would only cost memory.
const MAX_AUTH_BYTES: u64 = 1 << 20;

/// What `auth.json` says, as facts. `providers` is empty for "none stored",
/// "missing", "unreadable" and "not JSON" alike; `exists` and `readable` are
/// what tell those apart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiAuth {
    /// The file this answer came from, resolved the way pi resolves it.
    pub path: String,
    /// The directory it lives in, which is what a `/login` would write to.
    pub agent_dir: String,
    /// Whether the file is there at all. pi creates it on first run, so a
    /// missing one means pi has never authenticated *in this profile*.
    pub exists: bool,
    /// Provider ids with a stored credential, sorted. Only the ids — the values
    /// are secrets and never leave this function.
    pub providers: Vec<String>,
    /// Whether the file could be parsed. `false` with `error` set.
    pub readable: bool,
    /// Why it could not be read, in one line; `null` when it could.
    pub error: Option<String>,
}

impl PiAuth {
    /// "We learned nothing", with the reason. Used when even reading the file
    /// could not be attempted — the chat still opens, it just has no fact to show.
    pub fn unreadable(reason: String) -> Self {
        let dir = agent_dir();
        Self {
            path: dir.join(AUTH_FILE).to_string_lossy().into_owned(),
            agent_dir: dir.to_string_lossy().into_owned(),
            exists: false,
            providers: Vec::new(),
            readable: false,
            error: Some(reason),
        }
    }
}

/// pi's agent directory: `PI_CODING_AGENT_DIR`, else `~/.pi/agent`.
///
/// `env` and `home` are parameters rather than process state so the resolution is
/// testable without mutating the environment of a running test binary.
pub fn resolve_agent_dir(env: Option<&str>, home: &str) -> PathBuf {
    // pi tests the variable for truthiness, so an empty value falls through to
    // the home directory rather than resolving to the filesystem root.
    if let Some(dir) = env.map(str::trim).filter(|dir| !dir.is_empty()) {
        return PathBuf::from(expand_tilde(dir, home));
    }
    Path::new(home).join(CONFIG_DIR_NAME).join(AGENT_DIR_NAME)
}

/// The same answer for this process, from the environment it would hand pi.
pub fn agent_dir() -> PathBuf {
    let env = std::env::var(ENV_AGENT_DIR).ok();
    resolve_agent_dir(env.as_deref(), &paths::home_dir())
}


/// Read `auth.json`. Every failure mode is an answer, not an error: a chat that
/// cannot ask about credentials must still open.
pub fn auth() -> PiAuth {
    let dir = agent_dir();
    read_auth(&dir.join(AUTH_FILE), &dir)
}

fn read_auth(path: &Path, dir: &Path) -> PiAuth {
    let mut answer = PiAuth {
        path: path.to_string_lossy().into_owned(),
        agent_dir: dir.to_string_lossy().into_owned(),
        exists: false,
        providers: Vec::new(),
        readable: false,
        error: None,
    };
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // pi writes `{}` on first run, so "missing" and "empty" are the same
            // state to pi and the same state here.
            answer.readable = true;
            return answer;
        }
        Err(error) => {
            answer.error = Some(format!("Could not stat {}: {error}", AUTH_FILE));
            return answer;
        }
    };
    answer.exists = true;
    if !metadata.is_file() {
        answer.error = Some(format!("{} is not a file", AUTH_FILE));
        return answer;
    }
    if metadata.len() > MAX_AUTH_BYTES {
        answer.error = Some(format!("{} is larger than {MAX_AUTH_BYTES} bytes", AUTH_FILE));
        return answer;
    }
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(error) => {
            answer.error = Some(format!("Could not read {}: {error}", AUTH_FILE));
            return answer;
        }
    };
    match parse_providers(&raw) {
        Ok(providers) => {
            answer.providers = providers;
            answer.readable = true;
        }
        Err(error) => answer.error = Some(error),
    }
    answer
}

/// The provider ids in an `auth.json` body.
///
/// pi reads the file through `stripBom` and insists the top level is an object
/// whose every value is an object (`ReadOnlyAuthStorage.load`). This mirrors the
/// part that decides *which ids count*, and is deliberately more forgiving than
/// pi about the rest: one malformed entry must not hide the providers that are
/// fine, because the answer is only ever a hint.
fn parse_providers(raw: &[u8]) -> Result<Vec<String>, String> {
    let text = String::from_utf8_lossy(raw);
    // A BOM is what a Windows editor leaves behind; pi strips it, so we do too.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let value: Value =
        serde_json::from_str(text).map_err(|error| format!("{AUTH_FILE} is not JSON: {error}"))?;
    let Value::Object(entries) = value else {
        return Err(format!("{AUTH_FILE} is not an object"));
    };
    let mut providers: Vec<String> = entries
        .into_iter()
        // A credential is an object; a bare string or null is not one, and pi
        // would refuse the whole file. Counting it would be a lie about a
        // provider that cannot authenticate.
        .filter(|(_, credential)| credential.is_object())
        .map(|(provider, _)| provider)
        .collect();
    // Sorted so two reads of the same file are the same answer, and so a diff in
    // the UI is a real change rather than a reordering.
    providers.sort();
    Ok(providers)
}

/// pi's `expandTildePath` for the one case that matters here: a leading `~`.
///
/// `normalizePath` also decodes `file://` URLs, which this does not — such a
/// value resolves to a path that does not exist, and the answer says so instead
/// of guessing at a conversion that has platform-specific rules.
fn expand_tilde(value: &str, home: &str) -> String {
    if value == "~" {
        return home.to_string();
    }
    for prefix in ["~/", "~\\"] {
        if let Some(rest) = value.strip_prefix(prefix) {
            return Path::new(home).join(rest).to_string_lossy().into_owned();
        }
    }
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unset_variable_resolves_to_the_home_profile() {
        let dir = resolve_agent_dir(None, "C:\\Users\\me");
        assert_eq!(dir, Path::new("C:\\Users\\me").join(".pi").join("agent"));
    }

    #[test]
    fn an_empty_variable_is_unset_to_pi() {
        // `PI_CODING_AGENT_DIR=` in a shell script must not resolve to the drive
        // root: pi tests the value for truthiness and falls back.
        for value in ["", "   "] {
            let dir = resolve_agent_dir(Some(value), "C:\\Users\\me");
            assert_eq!(dir, Path::new("C:\\Users\\me").join(".pi").join("agent"));
        }
    }

    #[test]
    fn the_variable_wins_and_expands_a_tilde() {
        assert_eq!(
            resolve_agent_dir(Some("D:\\profiles\\pi"), "C:\\Users\\me"),
            PathBuf::from("D:\\profiles\\pi")
        );
        assert_eq!(
            resolve_agent_dir(Some("~/elsewhere"), "/home/me"),
            PathBuf::from("/home/me").join("elsewhere")
        );
        assert_eq!(
            resolve_agent_dir(Some("~\\elsewhere"), "C:\\Users\\me"),
            PathBuf::from("C:\\Users\\me").join("elsewhere")
        );
        assert_eq!(resolve_agent_dir(Some("~"), "/home/me"), PathBuf::from("/home/me"));
    }

    #[test]
    fn providers_are_the_object_keys_in_order() {
        let raw = br#"{"anthropic":{"type":"oauth"},"openai":{"type":"api_key","key":"x"}}"#;
        assert_eq!(parse_providers(raw).unwrap(), vec!["anthropic", "openai"]);
    }

    #[test]
    fn a_bom_does_not_hide_the_providers() {
        let mut raw = vec![0xef, 0xbb, 0xbf];
        raw.extend_from_slice(br#"{"anthropic":{}}"#);
        assert_eq!(parse_providers(&raw).unwrap(), vec!["anthropic"]);
    }

    #[test]
    fn an_empty_file_is_no_providers_and_no_error() {
        // pi's first run writes exactly this.
        assert_eq!(parse_providers(b"{}").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn a_credential_that_is_not_an_object_does_not_count() {
        // pi refuses the whole file for this; here it only costs the one entry,
        // because the answer is a hint and the other providers are real.
        let raw = br#"{"anthropic":{"type":"oauth"},"broken":"nope","null":null}"#;
        assert_eq!(parse_providers(raw).unwrap(), vec!["anthropic"]);
    }

    #[test]
    fn a_file_that_is_not_json_is_an_error_not_a_panic() {
        assert!(parse_providers(b"not json").is_err());
        assert!(parse_providers(b"[1,2]").is_err());
        assert!(parse_providers(b"\"text\"").is_err());
    }

    #[test]
    fn a_missing_file_reads_as_an_empty_first_run_profile() {
        let dir = std::env::temp_dir().join("mt-pi-auth-missing");
        let answer = read_auth(&dir.join("auth.json"), &dir);
        assert!(!answer.exists);
        assert!(answer.readable);
        assert!(answer.providers.is_empty());
        assert!(answer.error.is_none());
    }

    #[test]
    fn a_file_that_is_not_json_is_reported_and_never_repaired() {
        let dir = std::env::temp_dir().join("mt-pi-auth-broken");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("auth.json");
        std::fs::write(&path, b"{ this is not json").expect("write");
        let answer = read_auth(&path, &dir);
        assert!(answer.exists);
        assert!(!answer.readable);
        assert!(answer.error.is_some());
        assert!(answer.providers.is_empty());
        // Nothing was written back: the bytes are still the broken ones.
        assert_eq!(std::fs::read(&path).unwrap(), b"{ this is not json");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_oversized_file_is_refused_without_being_read() {
        let dir = std::env::temp_dir().join("mt-pi-auth-huge");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("auth.json");
        // Sparse-ish: the cap is on `metadata().len()`, so the content does not
        // have to be a megabyte of real bytes on every filesystem.
        let file = std::fs::File::create(&path).expect("create");
        file.set_len(MAX_AUTH_BYTES + 1).expect("extend");
        drop(file);
        let answer = read_auth(&path, &dir);
        assert!(answer.exists);
        assert!(!answer.readable);
        assert!(answer.error.as_deref().unwrap().contains("larger than"));
        let _ = std::fs::remove_file(&path);
    }
}
