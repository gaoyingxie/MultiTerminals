//! Document validation, ZIP header check, and owning-project path resolution.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Maximum presentation size supported by the embedded renderer (64 MiB).
pub const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;

/// Supported OOXML PowerPoint extensions (lowercase, without leading dot).
pub const SUPPORTED_EXTENSIONS: [&str; 6] = ["pptx", "ppsx", "potx", "pptm", "ppsm", "potm"];

/// Minimal project descriptor used for longest-prefix path ownership matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    pub path: String,
}

/// Resolved identity of an open presentation, matching the editor's `resolveFile` wire format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentIdentity {
    pub workspace_id: Option<String>,
    pub workspace_path: Option<String>,
    pub relative_path: Option<String>,
    pub file_name: String,
    pub absolute_path: String,
    pub fallback_key: Option<String>,
    pub file_key: String,
    #[serde(rename = "match")]
    pub matched: bool,
}

/// Normalize a path string for comparison and key construction: forward slashes,
/// stripped trailing slashes (preserving drive roots like `c:`), and lowercase on Windows.
pub fn normalize_path_key(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let stripped = strip_extended_prefix(&replaced);
    let trimmed = stripped.trim_end_matches('/');
    #[cfg(windows)]
    {
        trimmed.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

/// Display-oriented normalized path (forward slashes, extended prefix removed, original case).
pub fn display_forward_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    strip_extended_prefix(&replaced)
        .trim_end_matches('/')
        .to_string()
}

fn strip_extended_prefix(path: &str) -> &str {
    if let Some(rest) = path.strip_prefix("//?/UNC/") {
        return rest;
    }
    if let Some(rest) = path.strip_prefix("//?/") {
        return rest;
    }
    path
}

/// True when `path` carries one of the supported OOXML PowerPoint extensions.
pub fn is_supported_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    SUPPORTED_EXTENSIONS.iter().any(|allowed| *allowed == lower)
}

/// True when `bytes` starts with a standard ZIP local-file-header, empty-archive,
/// or spanned-archive signature (`PK\x03\x04`, `PK\x05\x06`, `PK\x07\x08`).
pub fn has_zip_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 4
        && bytes[0] == b'P'
        && bytes[1] == b'K'
        && matches!((bytes[2], bytes[3]), (3, 4) | (5, 6) | (7, 8))
}

/// Validate a presentation file on disk (extension, regular file, 64 MiB cap).
pub fn validate_document_path(path: &Path) -> Result<u64, String> {
    if !is_supported_extension(path) {
        return Err(
            "Unsupported file type. Supported formats: .pptx, .ppsx, .potx, .pptm, .ppsm, .potm."
                .to_string(),
        );
    }
    let meta = std::fs::metadata(path)
        .map_err(|err| format!("Could not access presentation file: {err}"))?;
    if !meta.is_file() {
        return Err("Selected path is not a regular file.".to_string());
    }
    let len = meta.len();
    if len == 0 {
        return Err("Presentation file is empty.".to_string());
    }
    if len > MAX_DOCUMENT_BYTES {
        return Err("This presentation exceeds the 64 MiB preview limit.".to_string());
    }
    Ok(len)
}

/// Validate loaded presentation bytes (size cap and ZIP signature).
pub fn validate_document_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("Presentation file is empty.".to_string());
    }
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err("This presentation exceeds the 64 MiB preview limit.".to_string());
    }
    if !has_zip_magic(bytes) {
        return Err("Presentation file is not a valid OOXML (.pptx) ZIP package.".to_string());
    }
    Ok(())
}

/// Match `file_path` against registered projects using longest normalized prefix match.
///
/// - When the file lives inside a registered project, returns `matched = true`,
///   the owning project's id/path, the forward-slash relative path, and
///   `fileKey = "<normalized_project>::<relative_path>"`.
/// - When the file lies outside every registered project, returns `matched = false`,
///   `workspace_id = None`, `relative_path = None`, and a stable path-based key
///   `fileKey = "abs:<normalized_absolute_path>"` so saving modified versions of
///   the file preserves its comment ledger.
pub fn resolve_document_identity(file_path: &Path, projects: &[ProjectInfo]) -> DocumentIdentity {
    let raw_abs = file_path.to_string_lossy();
    let abs_display = display_forward_path(&raw_abs);
    let abs_norm = normalize_path_key(&raw_abs);
    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| abs_display.clone());

    let mut best: Option<(&ProjectInfo, String, usize)> = None;
    for project in projects {
        let proj_norm = normalize_path_key(&project.path);
        if proj_norm.is_empty() {
            continue;
        }
        let prefix = format!("{proj_norm}/");
        if abs_norm.starts_with(&prefix) {
            let rel_start = prefix.len();
            // Extract relative path preserving the file path's original casing.
            let rel_display = slice_relative_preserving_case(&abs_display, &project.path);
            if rel_display.is_empty() {
                continue;
            }
            let prefix_len = proj_norm.len();
            let replace = match &best {
                None => true,
                Some((_, _, best_len)) => prefix_len > *best_len,
            };
            if replace && rel_start <= abs_norm.len() {
                best = Some((project, rel_display, prefix_len));
            }
        }
    }

    if let Some((project, relative_path, _)) = best {
        let proj_norm = normalize_path_key(&project.path);
        let rel_key = {
            #[cfg(windows)]
            {
                relative_path.to_ascii_lowercase()
            }
            #[cfg(not(windows))]
            {
                relative_path.clone()
            }
        };
        let file_key = format!("{proj_norm}::{rel_key}");
        DocumentIdentity {
            workspace_id: Some(project.id.clone()),
            workspace_path: Some(display_forward_path(&project.path)),
            relative_path: Some(relative_path),
            file_name,
            absolute_path: abs_display,
            fallback_key: None,
            file_key,
            matched: true,
        }
    } else {
        let fallback = format!("abs:{abs_norm}");
        DocumentIdentity {
            workspace_id: None,
            workspace_path: None,
            relative_path: None,
            file_name,
            absolute_path: abs_display,
            fallback_key: Some(fallback.clone()),
            file_key: fallback,
            matched: false,
        }
    }
}

fn slice_relative_preserving_case(abs_display: &str, project_path: &str) -> String {
    let proj_display = display_forward_path(project_path);
    let abs_parts: Vec<&str> = abs_display.split('/').collect();
    let proj_parts: Vec<&str> = proj_display.split('/').collect();
    if abs_parts.len() <= proj_parts.len() {
        return String::new();
    }
    abs_parts[proj_parts.len()..].join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn supported_extensions_are_case_insensitive_and_reject_legacy_ppt() {
        assert!(is_supported_extension(Path::new("deck.pptx")));
        assert!(is_supported_extension(Path::new("DECK.PPTX")));
        assert!(is_supported_extension(Path::new("template.potm")));
        assert!(is_supported_extension(Path::new("show.ppsx")));
        assert!(!is_supported_extension(Path::new("legacy.ppt")));
        assert!(!is_supported_extension(Path::new("notes.pdf")));
    }

    #[test]
    fn zip_magic_and_size_validation() {
        assert!(has_zip_magic(b"PK\x03\x04rest"));
        assert!(!has_zip_magic(b"NOTZIP"));
        assert!(validate_document_bytes(b"PK\x03\x04abc").is_ok());
        assert!(validate_document_bytes(b"").is_err());
        assert!(validate_document_bytes(b"hello").is_err());
    }

    #[test]
    fn resolves_longest_matching_project_and_falls_back_to_stable_abs_key() {
        let projects = vec![
            ProjectInfo {
                id: "p_root".into(),
                name: "Work".into(),
                path: r"D:\work".into(),
            },
            ProjectInfo {
                id: "p_sub".into(),
                name: "Slides".into(),
                path: r"D:\work\slides-repo".into(),
            },
        ];

        let nested = resolve_document_identity(
            &PathBuf::from(r"D:\work\slides-repo\decks\Q3.pptx"),
            &projects,
        );
        assert!(nested.matched);
        assert_eq!(nested.workspace_id.as_deref(), Some("p_sub"));
        assert_eq!(nested.relative_path.as_deref(), Some("decks/Q3.pptx"));
        assert_eq!(nested.file_name, "Q3.pptx");
        assert!(nested.fallback_key.is_none());

        // Prefix collision safety: D:\work\slides-repo-2 must match p_root, not p_sub.
        let sibling = resolve_document_identity(
            &PathBuf::from(r"D:\work\slides-repo-2\demo.pptx"),
            &projects,
        );
        assert!(sibling.matched);
        assert_eq!(sibling.workspace_id.as_deref(), Some("p_root"));
        assert_eq!(sibling.relative_path.as_deref(), Some("slides-repo-2/demo.pptx"));

        // Outside every project: stable abs: key, not a byte-content fingerprint.
        let outside =
            resolve_document_identity(&PathBuf::from(r"E:\external\Pitch.pptx"), &projects);
        assert!(!outside.matched);
        assert!(outside.workspace_id.is_none());
        assert!(outside.relative_path.is_none());
        assert!(outside.file_key.starts_with("abs:"));
        assert_eq!(outside.fallback_key.as_deref(), Some(outside.file_key.as_str()));
        assert_eq!(outside.absolute_path, "E:/external/Pitch.pptx");
    }
}
