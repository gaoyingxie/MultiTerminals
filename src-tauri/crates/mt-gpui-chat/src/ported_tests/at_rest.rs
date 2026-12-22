//! Ported from `tests/test-chat-at-rest.ts`.

use serde_json::json;

use crate::model::at_rest::{command_rows, AtRestAnswer, AtRestCatalog};

#[test]
fn probes_one_directory_once_and_allows_other_directories() {
    let mut catalog = AtRestCatalog::new();
    let mut asked: Vec<String> = Vec::new();

    fn ask(
        catalog: &mut AtRestCatalog,
        asked: &mut Vec<String>,
        cwd: &str,
    ) -> Option<AtRestAnswer> {
        if !catalog.should_ask(cwd) {
            return None;
        }
        asked.push(cwd.to_string());
        Some(catalog.accept::<String>(Ok(vec![
            json!({ "name": "review", "description": "Review a diff", "source": "extension" }),
            json!({ "name": "skill:brainstorm", "description": "", "source": "skill" }),
        ])))
    }

    let answer = ask(&mut catalog, &mut asked, r"C:\project")
        .expect("first ask for directory should probe");
    assert_eq!(asked, vec![r"C:\project"]);
    assert!(matches!(answer, AtRestAnswer::Ok { .. }));
    assert_eq!(answer.commands().len(), 2);
    assert_eq!(answer.commands()[0].name, "review");
    assert_eq!(answer.commands()[0].source, "extension");
    assert_eq!(answer.commands()[1].name, "skill:brainstorm");

    // Second ask for the same directory is refused and starts no second process.
    assert!(ask(&mut catalog, &mut asked, r"C:\project").is_none());
    assert_eq!(asked.len(), 1);

    // Another directory may still be asked.
    assert!(ask(&mut catalog, &mut asked, r"C:\other").is_some());
    assert_eq!(asked.len(), 2);
}

#[test]
fn nameless_or_malformed_rows_are_dropped_and_missing_fields_default_to_empty() {
    let rows = vec![
        json!({ "name": "ok", "description": "fine", "source": "prompt" }),
        json!({ "name": "", "source": "prompt" }),
        json!(null),
        json!("not a row"),
        json!({ "description": "no name at all" }),
        json!({ "name": 42 }),
    ];
    let commands = command_rows(&rows);
    assert_eq!(commands.len(), 1, "{commands:?}");
    assert_eq!(commands[0].name, "ok");
    assert_eq!(commands[0].description, "fine");
    assert_eq!(commands[0].source, "prompt");

    let minimal = command_rows(&[json!({ "name": "x" })]);
    assert_eq!(minimal.len(), 1);
    assert_eq!(minimal[0].description, "");
    assert_eq!(minimal[0].source, "");

    // Non-string description/source coerce to "".
    let coerced = command_rows(&[json!({ "name": "y", "description": 123, "source": false })]);
    assert_eq!(coerced.len(), 1);
    assert_eq!(coerced[0].description, "");
    assert_eq!(coerced[0].source, "");
}

#[test]
fn refusal_keeps_reason_classifies_signin_and_is_not_reprobed() {
    let mut catalog = AtRestCatalog::new();
    assert!(catalog.should_ask(r"C:\project"));
    let answer = catalog.accept(Err(
        "pi did not answer within 15s (pi said: No models available.)",
    ));
    match &answer {
        AtRestAnswer::Refused { reason, refusal } => {
            assert!(reason.contains("No models available."), "{reason}");
            assert_eq!(
                refusal.as_deref(),
                Some("pi has no model it can sign in to.")
            );
        }
        other => panic!("expected Refused, got {other:?}"),
    }
    // Failed directory is not probed again.
    assert!(!catalog.should_ask(r"C:\project"));
}

#[test]
fn non_credential_failure_and_bare_string_error() {
    let catalog = AtRestCatalog::new();

    let missing_dir = catalog.accept(Err(r"Working directory does not exist: C:\gone"));
    assert_eq!(missing_dir.refusal(), None);

    let bare = catalog.accept(Err("a bare string"));
    match bare {
        AtRestAnswer::Refused { reason, refusal } => {
            assert_eq!(reason, "a bare string");
            assert_eq!(refusal, None);
        }
        other => panic!("expected Refused, got {other:?}"),
    }
}

#[test]
fn empty_dir_is_never_probed_and_reset_reasks() {
    let mut catalog = AtRestCatalog::new();
    assert!(!catalog.should_ask(""));
    assert_eq!(catalog.asked(), "");

    assert!(catalog.should_ask(r"C:\project"));
    assert!(!catalog.should_ask(r"C:\project"));

    catalog.reset();
    assert!(catalog.should_ask(r"C:\project"));
}
