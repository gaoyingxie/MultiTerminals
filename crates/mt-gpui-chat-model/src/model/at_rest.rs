//! The `/` commands of a directory with no pi process to ask, as the composer
//! sees them.
//!
//! Port of `src/renderer/chat-at-rest.ts`. `get_commands` is a question only a
//! live pi answers, and a tab only gets a live pi once something is sent — so
//! the empty composer, the moment the menu is most useful, asked nothing. The
//! shell answers with a probe that sends `get_commands` and nothing else
//! (`mt-core::pi_at_rest`); this is the renderer half: ask once per directory,
//! hand the rows to the popup, and turn a refusal into the sentence the reader
//! needs.
//!
//! One probe per directory: the composer asks on every keystroke, and holding
//! `/` must not start a pi process per character. A failed ask is remembered
//! too, so a directory pi cannot serve does not re-probe either. Reopening the
//! chat surface clears it.

use serde_json::Value;

use super::signin::sign_in_refusal;
use super::types::ChatCommand;

/// What a probe came back with. `refusal` is none unless pi blamed credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtRestAnswer {
    Ok { commands: Vec<ChatCommand> },
    Refused { reason: String, refusal: Option<String> },
}

impl AtRestAnswer {
    pub fn commands(&self) -> &[ChatCommand] {
        match self {
            AtRestAnswer::Ok { commands } => commands,
            AtRestAnswer::Refused { .. } => &[],
        }
    }

    pub fn refusal(&self) -> Option<&str> {
        match self {
            AtRestAnswer::Refused { refusal, .. } => refusal.as_deref(),
            _ => None,
        }
    }

    /// The line the composer prints for a refusal (empty when there is nothing
    /// to say: a cancelled/failed probe with no credential hint is not a warning).
    pub fn notice(&self) -> String {
        match self {
            AtRestAnswer::Ok { .. } => String::new(),
            AtRestAnswer::Refused { refusal, .. } => refusal.clone().unwrap_or_default(),
        }
    }
}

/// The renderer's one-ask-per-directory guard.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AtRestCatalog {
    asked: String,
}

impl AtRestCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Probe `cwd`, or `false` when this directory was already asked. `true`
    /// means the caller should start the probe (so a keystroke storm asks once).
    pub fn should_ask(&mut self, cwd: &str) -> bool {
        if cwd.is_empty() || cwd == self.asked {
            return false;
        }
        self.asked = cwd.to_string();
        true
    }

    /// The directory already asked about (empty before the first ask).
    pub fn asked(&self) -> &str {
        &self.asked
    }

    /// Fold the probe's result into an answer; a refusal keeps the credential
    /// sentence when pi blamed credentials.
    pub fn accept<T: std::fmt::Display>(&self, result: Result<Vec<Value>, T>) -> AtRestAnswer {
        match result {
            Ok(rows) => AtRestAnswer::Ok {
                commands: command_rows(&rows),
            },
            Err(error) => {
                let reason = error.to_string();
                let refusal = sign_in_refusal(&reason);
                AtRestAnswer::Refused { reason, refusal }
            }
        }
    }

    /// A new chat surface asks again.
    pub fn reset(&mut self) {
        self.asked.clear();
    }
}

/// The rows the shell reported, as the popup's own type. Fields are re-read
/// rather than trusted: this crosses a process boundary, and a row without a
/// name would become an empty label.
pub fn command_rows(rows: &[Value]) -> Vec<ChatCommand> {
    let mut commands = Vec::new();
    for row in rows {
        let Some(object) = row.as_object() else {
            continue;
        };
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .trim_start_matches('/')
            .to_string();
        if name.is_empty() {
            continue;
        }
        commands.push(ChatCommand {
            name,
            description: object
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            source: object
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            argument_hint: object
                .get("argumentHint")
                .and_then(Value::as_str)
                .map(str::to_string),
        });
    }
    commands
}

/// Merge at-rest commands with the local/reported catalog for the `/` menu.
/// Local entries win on the same name (own commands cannot be shadowed by a
/// project extension), then the catalog order is kept.
pub fn merge_commands(base: &[ChatCommand], at_rest: &[ChatCommand]) -> Vec<ChatCommand> {
    let mut merged = base.to_vec();
    for command in at_rest {
        if !merged.iter().any(|existing| existing.name == command.name) {
            merged.push(command.clone());
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn should_ask_once_per_directory_and_reset_reasks() {
        let mut catalog = AtRestCatalog::new();
        assert!(!catalog.should_ask(""));
        assert!(catalog.should_ask("C:/work"));
        assert!(!catalog.should_ask("C:/work"));
        assert!(catalog.should_ask("C:/other"));
        assert_eq!(catalog.asked(), "C:/other");
        catalog.reset();
        assert!(catalog.should_ask("C:/work"));
    }

    #[test]
    fn failed_ask_is_remembered_until_reset() {
        let mut catalog = AtRestCatalog::new();
        assert!(catalog.should_ask("/a"));
        let _ = catalog.accept::<String>(Err("No models available.".into()));
        assert!(!catalog.should_ask("/a"));
        catalog.reset();
        assert!(catalog.should_ask("/a"));
    }

    #[test]
    fn command_rows_skip_bad_rows_and_normalize_names() {
        let rows = vec![
            json!({"name": "/skill-one", "description": "desc", "source": "skill", "argumentHint": "<x>"}),
            json!({"name": "  "}),
            json!({"description": "nameless"}),
            json!("garbage"),
            json!({"name": "extra"}),
        ];
        let commands = command_rows(&rows);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].name, "skill-one");
        assert_eq!(commands[0].argument_hint.as_deref(), Some("<x>"));
        assert_eq!(commands[1].name, "extra");
        assert_eq!(commands[1].description, "");
    }

    #[test]
    fn accept_ok_parses_rows_and_refusal_folds_sign_in() {
        let catalog = AtRestCatalog::new();
        let answer = catalog.accept::<String>(Ok(vec![json!({"name": "review", "description": "Code review"})]));
        assert_eq!(answer.commands().len(), 1);
        assert_eq!(answer.commands()[0].name, "review");
        assert!(answer.notice().is_empty());
    }

    #[test]
    fn accept_refusal_detects_credentials_sentence() {
        let catalog = AtRestCatalog::new();
        let answer = catalog.accept::<String>(Err("pi failed: No API key found for openai".into()));
        assert!(matches!(answer, AtRestAnswer::Refused { .. }));
        assert_eq!(answer.refusal(), Some("pi has no API key for the selected model."));
        assert_eq!(answer.notice(), "pi has no API key for the selected model.");
        let plain = catalog.accept::<String>(Err("timed out".into()));
        assert_eq!(plain.refusal(), None);
        assert_eq!(plain.notice(), "");
        assert!(plain.commands().is_empty());
    }

    #[test]
    fn merge_commands_keeps_local_wins_and_catalog_order() {
        let local = vec![ChatCommand {
            name: "compact".into(),
            description: "Compact context".into(),
            source: "builtin".into(),
            argument_hint: None,
        }];
        let at_rest = vec![
            ChatCommand {
                name: "compact".into(),
                description: "extension duplicate".into(),
                source: "extension".into(),
                argument_hint: None,
            },
            ChatCommand {
                name: "skill-a".into(),
                description: "Skill".into(),
                source: "skill".into(),
                argument_hint: None,
            },
        ];
        let merged = merge_commands(&local, &at_rest);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].description, "Compact context");
        assert_eq!(merged[1].name, "skill-a");
    }
}
