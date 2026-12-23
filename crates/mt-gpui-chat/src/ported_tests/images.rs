//! Ported from `tests/test-chat-images.ts`.

use mt_workspace_model::file_links::{is_displayable_image_path, resolve_image_source};

const CWD: &str = r"C:\work\MultiTerminals";
const HOME: &str = r"C:\Users\me";

#[test]
fn resolve_image_source_non_files_file_urls_paths_and_tilde() {
    // Non-local files return None.
    assert_eq!(resolve_image_source("https://example.com/a.png", CWD, Some(HOME)), None);
    assert_eq!(resolve_image_source("http://example.com/a.png", CWD, Some(HOME)), None);
    assert_eq!(
        resolve_image_source("data:image/png;base64,iVBORw0KGgo=", CWD, Some(HOME)),
        None
    );
    assert_eq!(resolve_image_source("blob:http://localhost/x", CWD, Some(HOME)), None);
    assert_eq!(resolve_image_source("   ", CWD, Some(HOME)), None);

    // file: URLs.
    assert_eq!(
        resolve_image_source("file:///C:/Users/me/card.png", CWD, Some(HOME)).as_deref(),
        Some("C:/Users/me/card.png")
    );
    assert_eq!(
        resolve_image_source("file:/tmp/a.png", CWD, Some(HOME)).as_deref(),
        Some("/tmp/a.png")
    );
    assert_eq!(
        resolve_image_source("file://C:/x.png", CWD, Some(HOME)).as_deref(),
        Some("C:/x.png")
    );
    assert_eq!(
        resolve_image_source("file://localhost/tmp/a.png", CWD, Some(HOME)).as_deref(),
        Some("/tmp/a.png")
    );
    assert_eq!(
        resolve_image_source("file://server/share/a.png", CWD, Some(HOME)).as_deref(),
        Some("//server/share/a.png")
    );
    assert_eq!(
        resolve_image_source("file:///C:/a%20b/c.png", CWD, Some(HOME)).as_deref(),
        Some("C:/a b/c.png")
    );
    assert_eq!(
        resolve_image_source("file:///C:/x.png?raw=true", CWD, Some(HOME)).as_deref(),
        Some("C:/x.png")
    );
    assert_eq!(
        resolve_image_source("file:///C:/bad%ZZ.png", CWD, Some(HOME)).as_deref(),
        Some("C:/bad%ZZ.png")
    );

    // Plain paths.
    assert_eq!(
        resolve_image_source(r"C:\shots\a.png", CWD, Some(HOME)).as_deref(),
        Some("C:/shots/a.png")
    );
    assert_eq!(
        resolve_image_source(".agent/tmp/card.png", CWD, Some(HOME)).as_deref(),
        Some("C:/work/MultiTerminals/.agent/tmp/card.png")
    );
    assert_eq!(
        resolve_image_source("./card.png", CWD, Some(HOME)).as_deref(),
        Some("C:/work/MultiTerminals/card.png")
    );
    assert_eq!(
        resolve_image_source("../x/a.png", CWD, Some(HOME)).as_deref(),
        Some("C:/work/x/a.png")
    );
    assert_eq!(
        resolve_image_source(r"<C:\my shots\a.png>", CWD, Some(HOME)).as_deref(),
        Some("C:/my shots/a.png")
    );
    assert_eq!(
        resolve_image_source("a.png", "/home/me", None).as_deref(),
        Some("/home/me/a.png")
    );
    assert_eq!(
        resolve_image_source("/tmp/quote-card2.png", CWD, Some(HOME)).as_deref(),
        Some("/tmp/quote-card2.png")
    );

    // Empty cwd and tilde.
    assert_eq!(resolve_image_source("card.png", "", Some(HOME)), None);
    assert_eq!(
        resolve_image_source("~/pics/a.png", CWD, Some(HOME)).as_deref(),
        Some("C:/Users/me/pics/a.png")
    );
    assert_eq!(resolve_image_source("~/pics/a.png", CWD, None), None);
}

#[test]
fn is_displayable_image_path_all_extensions_and_negatives() {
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
        assert!(is_displayable_image_path(path), "expected image: {path}");
    }
    for path in [
        "C:/repo/README.md",
        "C:/repo/a.png/notes.txt",
        "C:/repo/images",
    ] {
        assert!(!is_displayable_image_path(path), "expected non-image: {path}");
    }
}
