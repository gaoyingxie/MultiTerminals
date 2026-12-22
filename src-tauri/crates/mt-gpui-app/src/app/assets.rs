//! Selective Lucide SVG asset source for MultiTerminals.
//!
//! `gpui_kit::assets::AllAssets` embeds all 1,831 Lucide SVG icons (~985 KB in
//! `.rdata`). Composing `gpui_kit::assets::Assets` (the 107 default component
//! icons required by `gpui-component`, ~46 KB) with `icon_assets!` for only the
//! additional icons referenced by our workspace crates cuts ~0.9 MB of dead SVG
//! data while keeping every component and workspace icon available.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    ExtraAppIcons,
    [
        Activity,
        ArrowUpRight,
        AtSign,
        CalendarClock,
        ChartColumn,
        ChevronsDownUp,
        CircleStop,
        Clock,
        Columns2,
        CornerUpRight,
        Download,
        FilePlus,
        FolderPlus,
        GitBranch,
        GitFork,
        GitPullRequest,
        Import,
        Lightbulb,
        Link2,
        ListTodo,
        MessageSquare,
        Paperclip,
        Puzzle,
        Quote,
        Reply,
        Rows2,
        Send,
        Sparkles,
        Timer,
        Trash,
        Users,
        Wrench,
        X,
        Zap,
    ]
);
const AGENT_ICONS: [(&str, &[u8]); 3] = [
    ("icons/agent-claude.svg", include_bytes!("../../assets/icons/agent-claude.svg")),
    ("icons/agent-codex.svg", include_bytes!("../../assets/icons/agent-codex.svg")),
    ("icons/agent-pi.svg", include_bytes!("../../assets/icons/agent-pi.svg")),
];

/// Application asset source: checks workspace-specific icons first, then falls
/// back to `gpui_kit::assets::Assets` (the default `gpui-component` bundle).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path.is_empty() {
            return Ok(None);
        }
        if let Some((_, bytes)) = AGENT_ICONS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        if let Some(bytes) = ExtraAppIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut out = gpui_kit::assets::Assets.list(path)?;
        let custom = AGENT_ICONS.iter().filter(|(name, _)| name.starts_with(path)).map(|(name, _)| SharedString::from(*name));
        for entry in ExtraAppIcons.list(path)?.into_iter().chain(custom) {
            if !out.contains(&entry) { out.push(entry); }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::assets::IconName;

    #[test]
    fn app_assets_resolves_every_workspace_icon() {
        let variants = [
            IconName::ALargeSmall,
            IconName::Activity,
            IconName::ArrowRight,
            IconName::ArrowUp,
            IconName::ArrowUpRight,
            IconName::AtSign,
            IconName::BookOpen,
            IconName::Bot,
            IconName::CalendarClock,
            IconName::ChartColumn,
            IconName::Check,
            IconName::ChevronDown,
            IconName::ChevronRight,
            IconName::ChevronsDownUp,
            IconName::CircleAlert,
            IconName::CircleCheck,
            IconName::CircleStop,
            IconName::Clock,
            IconName::Close,
            IconName::Columns2,
            IconName::Copy,
            IconName::CornerUpRight,
            IconName::Cpu,
            IconName::Delete,
            IconName::Download,
            IconName::Ellipsis,
            IconName::ExternalLink,
            IconName::Eye,
            IconName::EyeOff,
            IconName::File,
            IconName::FilePlus,
            IconName::FileText,
            IconName::Folder,
            IconName::FolderOpen,
            IconName::FolderPlus,
            IconName::GitBranch,
            IconName::GitFork,
            IconName::GitPullRequest,
            IconName::Import,
            IconName::Inbox,
            IconName::Info,
            IconName::LayoutDashboard,
            IconName::Lightbulb,
            IconName::Link2,
            IconName::ListTodo,
            IconName::Loader,
            IconName::Maximize,
            IconName::MessageSquare,
            IconName::PanelLeft,
            IconName::PanelLeftClose,
            IconName::PanelLeftOpen,
            IconName::PanelRight,
            IconName::PanelRightClose,
            IconName::PanelRightOpen,
            IconName::Paperclip,
            IconName::Pause,
            IconName::Play,
            IconName::Plus,
            IconName::Puzzle,
            IconName::Quote,
            IconName::RefreshCw,
            IconName::Replace,
            IconName::Reply,
            IconName::RotateCw,
            IconName::Rows2,
            IconName::Search,
            IconName::Send,
            IconName::Settings,
            IconName::Sparkles,
            IconName::Square,
            IconName::SquareTerminal,
            IconName::Timer,
            IconName::Trash,
            IconName::TriangleAlert,
            IconName::Undo2,
            IconName::User,
            IconName::Users,
            IconName::Wrench,
            IconName::X,
            IconName::Zap,
        ];
        for icon in variants {
            let path = icon.path();
            let loaded = AppAssets
                .load(&path)
                .unwrap_or_else(|e| panic!("failed to load {path}: {e}"))
                .unwrap_or_else(|| panic!("missing icon asset {path}"));
            assert!(
                !loaded.is_empty() && loaded.starts_with(b"<svg"),
                "expected non-empty SVG bytes for {path}"
            );
        }

        let raw_paths = [
            "icons/quote.svg",
            "icons/reply.svg",
            "icons/git-fork.svg",
            "icons/paperclip.svg",
            "icons/users.svg",
            "icons/send.svg",
            "icons/trash.svg",
            "icons/circle-stop.svg",
            "icons/settings.svg",
            "icons/file-text.svg",
            "icons/book-open.svg",
            "icons/folder.svg",
            "icons/folder-open.svg",
            "icons/plus.svg",
            "icons/x.svg",
            "icons/check.svg",
            "icons/chevron-down.svg",
            "icons/at-sign.svg",
            "icons/refresh-cw.svg",
            "icons/arrow-up.svg",
            "icons/file-plus.svg",
            "icons/message-square.svg",
            "icons/circle-alert.svg",
            "icons/panel-left-close.svg",
            "icons/panel-left-open.svg",
        ];
        for path in raw_paths {
            let loaded = AppAssets
                .load(path)
                .unwrap_or_else(|e| panic!("failed to load raw path {path}: {e}"))
                .unwrap_or_else(|| panic!("missing raw icon asset {path}"));
            assert!(!loaded.is_empty(), "empty SVG for {path}");
        }
}

    #[test]
    fn agent_icons_are_registered_monochrome_svgs() {
        use crate::chat::AgentKind;
        for agent in AgentKind::ALL {
            let path = agent.icon();
            let loaded = AppAssets
                .load(&path)
                .unwrap_or_else(|e| panic!("failed to load {path}: {e}"))
                .unwrap_or_else(|| panic!("missing icon asset {path}"));
            let svg = std::str::from_utf8(&loaded)
                .unwrap_or_else(|e| panic!("invalid UTF-8 SVG {path}: {e}"));
            assert!(svg.starts_with("<svg"), "expected SVG root for {path}");
            assert!(
                svg.contains("viewBox=\"0 0 24 24\"") || svg.contains("viewBox=\"0 0 600 600\""),
                "expected 24x24 or 600x600 viewBox for {path}"
            );
            assert!(
                svg.contains("stroke=\"currentColor\"") || svg.contains("fill=\"currentColor\""),
                "expected currentColor paint for {path}"
            );
            assert!(svg.trim_end().ends_with("</svg>"), "expected closed SVG for {path}");
        }
    }
}
