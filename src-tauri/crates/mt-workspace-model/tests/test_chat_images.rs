//! Port of `tests/test-chat-images.ts` (resolveImageSource / isDisplayableImagePath).

use mt_workspace_model::file_links::{is_displayable_image_path, resolve_image_source};

const CWD: &str = "C:\\work\\MultiTerminals";
const HOME: &str = "C:\\Users\\me";

fn expect(actual: Option<String>, want: Option<&str>) {
    assert_eq!(actual.as_deref(), want);
}

#[test]
fn non_local_sources_are_not_files() {
    expect(
        resolve_image_source("https://example.com/a.png", CWD, Some(HOME)),
        None,
    );
    expect(
        resolve_image_source("http://example.com/a.png", CWD, Some(HOME)),
        None,
    );
    expect(
        resolve_image_source("data:image/png;base64,iVBORw0KGgo=", CWD, Some(HOME)),
        None,
    );
    expect(
        resolve_image_source("blob:http://localhost/x", CWD, Some(HOME)),
        None,
    );
    expect(resolve_image_source("   ", CWD, Some(HOME)), None);
}

#[test]
fn file_urls_in_every_spelling() {
    expect(
        resolve_image_source("file:///C:/Users/me/card.png", CWD, Some(HOME)),
        Some("C:/Users/me/card.png"),
    );
    expect(
        resolve_image_source("file:/tmp/a.png", CWD, Some(HOME)),
        Some("/tmp/a.png"),
    );
    expect(
        resolve_image_source("file://C:/x.png", CWD, Some(HOME)),
        Some("C:/x.png"),
    );
    expect(
        resolve_image_source("file://localhost/tmp/a.png", CWD, Some(HOME)),
        Some("/tmp/a.png"),
    );
    expect(
        resolve_image_source("file://server/share/a.png", CWD, Some(HOME)),
        Some("//server/share/a.png"),
    );
    expect(
        resolve_image_source("file:///C:/a%20b/c.png", CWD, Some(HOME)),
        Some("C:/a b/c.png"),
    );
    expect(
        resolve_image_source("file:///C:/x.png?raw=true", CWD, Some(HOME)),
        Some("C:/x.png"),
    );
    expect(
        resolve_image_source("file:///C:/bad%ZZ.png", CWD, Some(HOME)),
        Some("C:/bad%ZZ.png"),
    );
}

#[test]
fn file_urls_extra_edges() {
    // Uppercase scheme, fragment, localhost case fold, no host.
    expect(
        resolve_image_source("FILE:///C:/x.png", CWD, Some(HOME)),
        Some("C:/x.png"),
    );
    expect(
        resolve_image_source("file:///tmp/a.png#frag", CWD, Some(HOME)),
        Some("/tmp/a.png"),
    );
    expect(
        resolve_image_source("file://LOCALHOST/tmp/a.png", CWD, Some(HOME)),
        Some("/tmp/a.png"),
    );
    expect(resolve_image_source("file:///", CWD, Some(HOME)), Some("/"));
    expect(resolve_image_source("file:", CWD, Some(HOME)), None);
    expect(resolve_image_source("file://", CWD, Some(HOME)), Some("/"));
    // UTF-8 percent escapes decode.
    expect(
        resolve_image_source("file:///C:/%E4%B8%AD%E6%96%87.png", CWD, Some(HOME)),
        Some("C:/中文.png"),
    );
    // Invalid UTF-8 escape keeps the original text.
    expect(
        resolve_image_source("file:///C:/%FF.png", CWD, Some(HOME)),
        Some("C:/%FF.png"),
    );
    // Drive with backslash after slash is accepted; bare drive host keeps drive.
    expect(
        resolve_image_source("file:///c:\\shots\\a.png", CWD, Some(HOME)),
        Some("C:/shots/a.png"),
    );
}

#[test]
fn plain_paths_the_way_an_agent_writes_them() {
    expect(
        resolve_image_source("C:\\shots\\a.png", CWD, Some(HOME)),
        Some("C:/shots/a.png"),
    );
    expect(
        resolve_image_source(".agent/tmp/card.png", CWD, Some(HOME)),
        Some("C:/work/MultiTerminals/.agent/tmp/card.png"),
    );
    expect(
        resolve_image_source("./card.png", CWD, Some(HOME)),
        Some("C:/work/MultiTerminals/card.png"),
    );
    expect(
        resolve_image_source("../x/a.png", CWD, Some(HOME)),
        Some("C:/work/x/a.png"),
    );
    expect(
        resolve_image_source("<C:\\my shots\\a.png>", CWD, Some(HOME)),
        Some("C:/my shots/a.png"),
    );
    expect(
        resolve_image_source("a.png", "/home/me", None),
        Some("/home/me/a.png"),
    );
    expect(
        resolve_image_source("/tmp/quote-card2.png", CWD, Some(HOME)),
        Some("/tmp/quote-card2.png"),
    );
}

#[test]
fn a_relative_path_with_no_cwd_is_nothing() {
    expect(resolve_image_source("card.png", "", Some(HOME)), None);
}

#[test]
fn tilde_paths() {
    expect(
        resolve_image_source("~/pics/a.png", CWD, Some(HOME)),
        Some("C:/Users/me/pics/a.png"),
    );
    expect(resolve_image_source("~/pics/a.png", CWD, None), None);
    // Bare `~` resolves to the home directory itself.
    expect(
        resolve_image_source("~", CWD, Some(HOME)),
        Some("C:/Users/me"),
    );
    expect(
        resolve_image_source("~\\a.png", CWD, Some(HOME)),
        Some("C:/Users/me/a.png"),
    );
    // Infer home from cwd when home is missing.
    expect(
        resolve_image_source("~/a.png", "C:/Users/me/proj", None),
        Some("C:/Users/me/a.png"),
    );
}

#[test]
fn which_paths_a_row_may_show_as_a_picture() {
    for path in [
        "C:/shots/a.png",
        "C:/shots/a.jpeg",
        "C:/shots/a.jpg",
        "C:/shots/a.gif",
        "C:/shots/a.webp",
        "C:/shots/a.bmp",
        "C:/shots/a.avif",
        "C:/shots/a.svg",
        "C:/shots/favicon.ico",
        "C:/shots/AFTER.PNG",
    ] {
        assert!(
            is_displayable_image_path(path),
            "{path} should be displayable"
        );
    }
    for path in [
        "C:/repo/README.md",
        "C:/repo/a.png/notes.txt",
        "C:/repo/images",
        "C:/repo/a.png.bak",
    ] {
        assert!(
            !is_displayable_image_path(path),
            "{path} should not be displayable"
        );
    }
}
