//! Shared Graphite UI primitives, form state, avatar/mascot rendering,
//! formatting helpers and async bridges for MultiTerminals' GPUI crates.
//!
//! All colours come exclusively from [`mt_gpui_theme::GraphiteTheme`] so dark
//! and light themes stay consistent without per-crate style drift.

pub mod avatar;
pub mod badge;
pub mod bridge;
pub mod button;
pub mod card;
pub mod form;
pub mod format;
pub mod layout;
pub mod modal;

pub use avatar::{
    avatar_face_text, bot_fallback_initials, bot_initials, decode_upload_avatar_image,
    hash_mascot_id, is_bot_mascot_id, mascot_avatar, mascot_image, mascot_svg, parse_avatar,
    parse_bot_avatar, pickable_mascot_ids, random_mascot_avatar, resolve_avatar,
    template_default_avatar, template_default_mascot, AvatarCircle, MascotCache, ParsedAvatar,
    ParsedBotAvatar, ResolvedAvatar, BOT_MASCOT_IDS, RETIRED_MASCOTS,
};
pub use badge::{
    status_dot_color, status_dot_tone, tone_palette, CountBadge, KbdPill, PillBadge, StatusDot,
    Tone, TonePalette,
};
pub use bridge::{spawn_pump, AsyncBridge, BridgeError, BridgePump, ChannelBridge};
pub use button::{
    button_palette, ActionChip, Button, ButtonKind, ButtonPalette, ButtonSize, IconButton,
};
pub use card::{
    h_stack, v_stack, Callout, Card, EllipsisLine, Hairline, InsetRow, SectionHead, StatTile,
    CARD_RADIUS, CONTROL_RADIUS, INSET_RADIUS,
};
pub use form::{
    FormField, FormState, SegmentedControl, SegmentedOption, ValidateForm, ValidationErrors,
};
pub use format::{
    elide_path, format_bytes, format_cost_usd, format_count, format_duration_ms,
    format_relative_time, format_tokens,
};
pub use layout::{
    compute_split_layout, EmptyState, PageBody, PageHeader, SidebarNav, SidebarNavItem,
    SplitLayoutMetrics, SplitLayoutSpec, SplitWorkspace, PAGE_MAX_WIDTH,
};
pub use modal::{ModalShell, PopoverShell};
