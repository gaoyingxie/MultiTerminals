//! Port of `tests/test-paste-format.ts` plus boundary checks.

use mt_workspace_model::paste::for_prompt;

// The far end's grammar, copied from the TypeScript test (Claude Code's parser).
fn splitter(text: &str) -> Vec<String> {
    // split(/ (?=\/|[A-Za-z]:\\)/) then split('\n'), filter(non-blank trim)
    let mut parts: Vec<String> = Vec::new();
    let bytes: Vec<char> = text.chars().collect();
    let mut current = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == ' '
            && i + 1 < bytes.len()
            && (bytes[i + 1] == '/'
                || (i + 3 < bytes.len()
                    && bytes[i + 1].is_ascii_alphabetic()
                    && bytes[i + 2] == ':'
                    && bytes[i + 3] == '\\'))
        {
            parts.push(std::mem::take(&mut current));
            i += 1;
            continue;
        }
        current.push(bytes[i]);
        i += 1;
    }
    parts.push(current);
    parts
        .into_iter()
        .flat_map(|line| line.split('\n').map(str::to_string).collect::<Vec<_>>())
        .filter(|line| !line.trim().is_empty())
        .collect()
}

fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        return String::from_utf8_lossy(&b[1..b.len() - 1]).to_string();
    }
    s.to_string()
}

fn is_image(s: &str) -> bool {
    let trimmed = unquote(s.trim()).to_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .any(|ext| trimmed.ends_with(ext))
}

fn round_trip(label: &str, paths: &[&str]) {
    let joined = for_prompt(paths);
    let seen: Vec<String> = splitter(&joined).iter().map(|s| unquote(s)).collect();
    let want: Vec<String> = paths.iter().map(|s| s.to_string()).collect();
    assert_eq!(seen, want, "{label}: from {joined:?}");
}

#[test]
fn one_path() {
    round_trip("one path", &["C:\\Temp\\a.png"]);
}

#[test]
fn one_path_with_a_space_in_the_name() {
    round_trip("spaced", &["C:\\Temp\\a file with spaces.png"]);
}

#[test]
fn two_plain_paths() {
    round_trip("two", &["C:\\Temp\\a.png", "C:\\Temp\\b.png"]);
}

#[test]
fn a_spaced_name_first() {
    round_trip(
        "first",
        &["C:\\Temp\\a file with spaces.png", "C:\\Temp\\b.png"],
    );
}

#[test]
fn a_spaced_name_in_the_middle() {
    round_trip(
        "middle",
        &["C:\\Temp\\a.png", "C:\\Temp\\b c.png", "C:\\Temp\\d.png"],
    );
}

#[test]
fn a_spaced_name_last() {
    round_trip("last", &["C:\\Temp\\a.png", "C:\\Temp\\b c.png"]);
}

#[test]
fn every_name_spaced() {
    round_trip("all spaced", &["C:\\Temp\\a b.png", "C:\\Temp\\c d.png"]);
}

#[test]
fn non_ascii_names() {
    round_trip(
        "non-ascii",
        &["C:\\Temp\\中文 截图.png", "C:\\Temp\\plain.png"],
    );
}

#[test]
fn a_lower_case_drive_letter() {
    round_trip("lowercase drive", &["c:\\temp\\a b.png", "c:\\temp\\c.png"]);
}

#[test]
fn every_path_still_reads_as_an_image_when_one_is_spaced() {
    let mixed = [
        "C:\\Temp\\a file with spaces.png",
        "C:\\Temp\\plain.png",
        "C:\\Temp\\中文 截图.png",
    ];
    let elements = splitter(&for_prompt(&mixed));
    assert_eq!(elements.len(), 3);
    assert!(
        elements.iter().all(|e| is_image(e)),
        "only {}/3 read as images",
        elements.iter().filter(|e| is_image(e)).count()
    );
}

#[test]
fn no_quotes_are_added_at_all() {
    let mixed = [
        "C:\\Temp\\a file with spaces.png",
        "C:\\Temp\\plain.png",
        "C:\\Temp\\中文 截图.png",
    ];
    assert!(!for_prompt(&mixed).contains('"'));
}

#[test]
fn nothing_is_separated_by_a_newline() {
    let mixed = ["C:\\Temp\\a file with spaces.png", "C:\\Temp\\plain.png"];
    assert!(!for_prompt(&mixed).contains('\n'));
}

#[test]
fn empty_and_single_inputs() {
    assert_eq!(for_prompt::<&str>(&[]), "");
    assert_eq!(for_prompt(&["a"]), "a");
    assert_eq!(for_prompt(&["a", "b", "c"]), "a b c");
    // POSIX paths survive the same far-end splitter.
    let paths = ["/tmp/a b.png", "/tmp/c.png"];
    let seen: Vec<String> = splitter(&for_prompt(&paths));
    let want: Vec<String> = paths.iter().map(|s| s.to_string()).collect();
    assert_eq!(seen, want);
}
