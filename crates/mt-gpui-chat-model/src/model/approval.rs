//! Permission-dialog option types, key helpers, and Claude approval wording.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiPermissionOption {
    pub label: String,
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digit: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TuiPermissionMode { Arrow, Digit }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiPermissionPrompt {
    pub title: String,
    pub options: Vec<TuiPermissionOption>,
    pub selected: usize,
    pub mode: TuiPermissionMode,
}

pub fn tui_move_keys(prompt: &TuiPermissionPrompt, index: i64) -> String {
    match index - prompt.selected as i64 {
        d if d > 0 => "\x1b[B".repeat(d as usize),
        d if d < 0 => "\x1b[A".repeat((-d) as usize),
        _ => String::new(),
    }
}

pub fn tui_choice_keys(prompt: &TuiPermissionPrompt, index: i64) -> String {
    if prompt.mode == TuiPermissionMode::Digit {
        return usize::try_from(index).ok()
            .and_then(|i| prompt.options.get(i))
            .and_then(|o| o.digit)
            .map(|d| d.to_string())
            .unwrap_or_default();
    }
    tui_move_keys(prompt, index)
}

pub fn needs_approval(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("requires approval") || lower.contains("haven't granted")
}
#[cfg(test)]
mod tests {
    use super::*;

    fn arrow_prompt(labels: &[&str], selected: usize) -> TuiPermissionPrompt {
        TuiPermissionPrompt {
            title: "Permission required".into(),
            options: labels
                .iter()
                .enumerate()
                .map(|(index, label)| TuiPermissionOption {
                    label: (*label).to_string(),
                    index,
                    digit: None,
                })
                .collect(),
            selected,
            mode: TuiPermissionMode::Arrow,
        }
    }

    fn digit_prompt(labels: &[(&str, i64)], selected: usize) -> TuiPermissionPrompt {
        TuiPermissionPrompt {
            title: "Permission required".into(),
            options: labels
                .iter()
                .enumerate()
                .map(|(index, (label, digit))| TuiPermissionOption {
                    label: (*label).to_string(),
                    index,
                    digit: Some(*digit),
                })
                .collect(),
            selected,
            mode: TuiPermissionMode::Digit,
        }
    }

    #[test]
    fn selector_keys_walk_to_the_chosen_row() {
        let prompt = arrow_prompt(&["Allow once", "Allow always", "Deny"], 0);
        assert_eq!(tui_move_keys(&prompt, 0), "");
        assert_eq!(tui_move_keys(&prompt, 2), "\x1b[B\x1b[B");
        let second = arrow_prompt(&["Yes", "No"], 1);
        assert_eq!(tui_move_keys(&second, 0), "\x1b[A");
    }

    #[test]
    fn claude_numbered_choices_use_the_digit_itself() {
        let prompt = digit_prompt(
            &[("Yes", 1), ("Yes, and don't ask again", 2), ("No", 3)],
            0,
        );
        assert_eq!(tui_choice_keys(&prompt, 2), "3");
        assert_eq!(tui_choice_keys(&prompt, 0), "1");
    }

    #[test]
    fn arrow_choice_keys_are_the_move_keys() {
        let prompt = arrow_prompt(&["Yes", "No"], 1);
        assert_eq!(tui_choice_keys(&prompt, 0), "\x1b[A");
        assert_eq!(tui_choice_keys(&prompt, 1), "");
    }

    #[test]
    fn digit_choice_out_of_range_is_empty() {
        let prompt = digit_prompt(&[("Yes", 1), ("No", 2)], 0);
        assert_eq!(tui_choice_keys(&prompt, 5), "");
        assert_eq!(tui_choice_keys(&prompt, -1), "");
    }

    #[test]
    fn needs_approval_matches_claude_permission_prose() {
        assert!(needs_approval(
            "Claude requested permissions to write to a.txt, but you haven't granted it yet."
        ));
        assert!(needs_approval("This tool requires approval to run"));
        assert!(!needs_approval("src\npackage.json"));
    }
}
