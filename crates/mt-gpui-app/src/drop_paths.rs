//! External file drag-and-drop helpers.
//!
//! GPUI 0.3 delivers platform file drops as a drag of `ExternalPaths`; the root
//! view handles the drop and dispatches by the active surface. The pure plan
//! helpers here keep the path filtering testable.

use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropSurface {
    Terminal,
    Chat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropAction {
    /// Paste the paths into the active terminal as prompt-ready text.
    PasteTerminal(Vec<String>),
    /// Hand the paths to the chat composer as attachments or path text.
    QueueChat(Vec<String>),
    /// Nothing to do (empty list or no surface).
    Ignore,
}

/// Trim/drop empty paths and de-duplicate while preserving order.
pub fn normalize_paths(paths: &[PathBuf]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for path in paths {
        let text = path.to_string_lossy().trim().to_string();
        if text.is_empty() || out.iter().any(|existing| existing == &text) {
            continue;
        }
        out.push(text);
    }
    out
}

/// Decide what a platform file drop does on the active surface.
pub fn plan_drop(surface: Option<DropSurface>, paths: &[String]) -> DropAction {
    let paths: Vec<String> = paths
        .iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if paths.is_empty() {
        return DropAction::Ignore;
    }
    match surface {
        Some(DropSurface::Terminal) => DropAction::PasteTerminal(paths),
        Some(DropSurface::Chat) => DropAction::QueueChat(paths),
        None => DropAction::Ignore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_paths_trims_drops_empty_and_dedupes() {
        let paths = vec![
            PathBuf::from(" C:\\a.txt "),
            PathBuf::from(""),
            PathBuf::from("C:\\a.txt"),
            PathBuf::from("C:\\b"),
        ];
        assert_eq!(normalize_paths(&paths), vec!["C:\\a.txt", "C:\\b"]);
    }

    #[test]
    fn normalize_paths_keeps_case_distinct_windows_paths() {
        let paths = vec![PathBuf::from("C:\\A"), PathBuf::from("c:\\a")];
        assert_eq!(normalize_paths(&paths).len(), 2);
    }

    #[test]
    fn terminal_drop_pastes_paths_in_order() {
        let action = plan_drop(
            Some(DropSurface::Terminal),
            &["C:\\a".into(), "C:\\b".into()],
        );
        assert_eq!(
            action,
            DropAction::PasteTerminal(vec!["C:\\a".into(), "C:\\b".into()])
        );
    }

    #[test]
    fn chat_drop_queues_for_hook() {
        let action = plan_drop(Some(DropSurface::Chat), &["C:\\img.png".into()]);
        assert_eq!(action, DropAction::QueueChat(vec!["C:\\img.png".into()]));
    }

    #[test]
    fn empty_or_missing_surface_drop_is_ignored() {
        assert_eq!(plan_drop(None, &["C:\\a".into()]), DropAction::Ignore);
        assert_eq!(
            plan_drop(Some(DropSurface::Terminal), &[]),
            DropAction::Ignore
        );
        assert_eq!(
            plan_drop(Some(DropSurface::Terminal), &["   ".into()]),
            DropAction::Ignore
        );
    }
}
