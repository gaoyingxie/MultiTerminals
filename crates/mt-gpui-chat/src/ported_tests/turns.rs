//! Ported from `tests/test-chat-turns.ts`.

use crate::model::timeline::parse_diff;

#[test]
fn parse_diff_handles_quoted_paths_with_spaces_from_turns_oracle() {
    let spaced = [
        r#"diff --git "a/src/my file.ts" "b/src/my file.ts""#,
        r#"--- "a/src/my file.ts""#,
        r#"+++ "b/src/my file.ts""#,
        "@@ -1 +1,2 @@",
        " const x = 1",
        "+const y = 2",
    ]
    .join("\n");
    let files = parse_diff(&spaced).expect("diff parsed");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "src/my file.ts");
    assert_eq!(files[0].additions, 1);
}

