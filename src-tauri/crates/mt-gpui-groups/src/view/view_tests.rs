//! Pure unit tests for Groups view helpers and `mt-gpui-ui` primitive integration
//! (including all tests migrated from the removed duplicate `ui.rs`).

use mt_gpui_ui::{
    ButtonSize, Callout, EmptyState, FormField, Hairline, ModalShell, PillBadge, SegmentedControl,
    Tone,
};
use mt_plugin_bots::types::BotAccentColor;
use mt_plugin_groups::groups::BotGroupReplyMode;

use super::*;
use crate::state::{NewGroupDraft, RenameDraft};

#[test]
fn button_size_metrics_match_old_scale() {
    assert_eq!(ButtonSize::Md.metrics().0, 28.0);
    assert_eq!(ButtonSize::Sm.metrics().0, 25.0);
    assert_eq!(ButtonSize::Xs.metrics().0, 22.0);
}

#[test]
fn accent_colors_differ_between_dark_and_light() {
    let dark = accent_color(&mt_gpui_theme::DARK, Some(BotAccentColor::Blue));
    let light = accent_color(&mt_gpui_theme::LIGHT, Some(BotAccentColor::Blue));
    assert_ne!(dark.l, light.l);
    let fallback = accent_color(&mt_gpui_theme::DARK, None);
    assert_eq!(fallback, mt_gpui_theme::DARK.accent.to_hsla());
}

#[test]
fn notify_preview_parts_splits_will_reply_only() {
    assert_eq!(
        notify_preview_parts("Will reply: Alpha, Beta"),
        Some(("Will reply:", "Alpha, Beta"))
    );
    assert_eq!(notify_preview_parts("Mention a @bot to trigger a reply"), None);
}

#[test]
fn composer_hint_keeps_empty_idle_composer_neutral_and_warns_only_on_blockers() {
    assert_eq!(
        composer_hint(None),
        ("Enter to send · Shift+Enter for a new line", false)
    );
    assert_eq!(
        composer_hint(Some("Type a message to send.")),
        ("Enter to send · Shift+Enter for a new line", false)
    );
    assert_eq!(
        composer_hint(Some("All bots in this group are paused.")),
        ("All bots in this group are paused.", true)
    );
}

#[test]
fn reply_mode_segment_labels_are_explicit() {
    assert_eq!(reply_mode_segment_label(BotGroupReplyMode::Bot), "Single");
    assert_eq!(reply_mode_segment_label(BotGroupReplyMode::All), "All bots");
    assert_eq!(reply_mode_segment_label(BotGroupReplyMode::Mentions), "@Mentions");
    assert_eq!(reply_mode_options().len(), 3);
}

#[test]
fn new_primitives_build_in_both_themes() {
    for theme in [mt_gpui_theme::DARK, mt_gpui_theme::LIGHT] {
        let empty = EmptyState::new(theme, "No groups yet", "Create one to chat.")
            .icon(svg(ICON_USERS, 18., theme.fg_faint.to_hsla()));
        let badge = PillBadge::new(theme, "Active", Tone::Accent);
        let tag = identity_tag(&theme, "reviewer");
        let check = checkbox_box(&theme, true);
        let rule = Hairline::new(theme);
        let seg = SegmentedControl::new(theme, "mode", reply_mode_options(), BotGroupReplyMode::Bot);
        let stacked = FormField::new(theme, "Reply mode").child(seg);
        let callout = Callout::new(theme, Tone::Danger, "Failed");
        let modal = ModalShell::new(theme, "test-modal", "New Group").body(stacked);
        let _ = (empty, badge, tag, check, rule, callout, modal);
    }
}

#[test]
fn view_text_helpers_and_form_state_validation_work() {
    assert_eq!(initials("Core Engineering"), "CE");
    assert_eq!(initials("Solo"), "SO");
    assert_eq!(initials("   "), "#");
    assert_eq!(char_index_for_byte("hi 你好", 6), 4);

    let mut draft = NewGroupDraft::default();
    let mut form = draft.form_state();
    assert!(!form.is_valid());
    let errs = form.try_submit().unwrap_err();
    assert!(errs.contains_key("name"));
    assert!(errs.contains_key("members"));

    draft.name = "Room".into();
    draft.toggle_member("b1");
    assert!(draft.form_state().is_valid());

    let rename = RenameDraft {
        group_id: "g1".into(),
        value: "  ".into(),
        saving: false,
        error: None,
    };
    assert!(!rename.form_state().is_valid());
}

#[test]
fn right_panels_are_exclusive_and_both_headers_offer_close() {
    let inspector = include_str!("inspector.rs");
    let view = include_str!("mod.rs");
    // Members & Routing and Files & Charter both own a Close button in the header.
    assert!(inspector.contains("settings-close-{gid}"));
    assert!(inspector.contains("files-close-{gid}"));
    // Only one body is ever rendered, and the overlay scrim closes through the shared helper.
    assert!(view.contains("if settings_open { self.render_settings_panel(group, cx) } else { self.render_files_panel(&gid, cx) }"));
    assert!(!view.contains("if files_open { panel = panel.child"));
    assert!(view.contains("close_right_panels"));
}
