//! Integration & pure-data unit tests for `mt-gpui-ui`.

use std::sync::Arc;

use gpui::{div, ImageFormat};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::avatar::{
    avatar_face_text, bot_fallback_initials, bot_initials, hash_mascot_id, mascot_avatar,
    mascot_image, mascot_svg, parse_avatar, pickable_mascot_ids, random_mascot_avatar,
    resolve_avatar, template_default_avatar, AvatarCircle, MascotCache, ParsedAvatar,
    BOT_MASCOT_IDS,
};
use mt_gpui_ui::form::{
    FormField, FormState, SegmentedControl, SegmentedOption, ValidateForm, ValidationErrors,
};
use mt_gpui_ui::layout::{
    compute_split_layout, EmptyState, PageBody, PageHeader, SidebarNav, SidebarNavItem,
    SplitLayoutSpec, SplitWorkspace,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct SampleDraft {
    name: String,
    limit: usize,
}

impl ValidateForm for SampleDraft {
    fn validate(&self, errors: &mut ValidationErrors) {
        errors.require_non_empty("name", &self.name, "Name is required");
        errors.max_len("name", &self.name, 12, "Name is too long");
        errors.add_if(self.limit == 0, "limit", "Limit must be > 0");
    }
}

#[test]
fn form_state_defers_errors_until_touched_or_submitted() {
    let mut form = FormState::new(SampleDraft {
        name: String::new(),
        limit: 0,
    });
    assert!(!form.is_dirty());
    assert!(!form.is_valid());
    assert!(!form.can_submit());
    assert_eq!(form.error("name"), Some("Name is required"));
    assert_eq!(form.visible_error("name"), None);
    assert_eq!(form.visible_error("limit"), None);

    form.touch("name");
    assert_eq!(form.visible_error("name"), Some("Name is required"));
    assert_eq!(form.visible_error("limit"), None);

    form.update("name", |d| d.name = "Alpha".into());
    assert!(form.is_dirty());
    assert!(form.is_touched("name"));
    assert_eq!(form.visible_error("name"), None);
    assert_eq!(form.visible_error("limit"), None);

    let err = form.try_submit().expect_err("limit should block submit");
    assert_eq!(err.get("limit").map(String::as_str), Some("Limit must be > 0"));
    assert!(!form.is_submitting());
    assert_eq!(form.visible_error("limit"), Some("Limit must be > 0"));

    form.update("name", |d| d.name = "TooLongBotNameHere".into());
    assert_eq!(form.visible_error("name"), Some("Name is too long"));

    form.update("name", |d| d.name = "Alpha".into());
    form.update("limit", |d| d.limit = 5);
    assert!(form.can_submit());

    let first = form.try_submit().expect("valid submit").clone();
    assert_eq!(first.limit, 5);
    assert!(form.is_submitting());
    assert!(!form.can_submit());

    form.finish_submit_err("backend unavailable");
    assert!(!form.is_submitting());
    assert_eq!(form.submit_error(), Some("backend unavailable"));

    form.mutate(|d| d.limit = 6);
    assert_eq!(form.submit_error(), None);
    let committed = form.try_submit().expect("valid retry").clone();
    form.finish_submit_ok(committed);
    assert!(!form.is_dirty());
    assert!(!form.is_submitted());
    assert!(!form.is_submitting());
    assert_eq!(form.initial().limit, 6);

    form.update("name", |d| d.name = "Temp".into());
    form.reset();
    assert_eq!(form.value().name, "Alpha");
    assert!(!form.is_dirty());
}

#[test]
fn validation_errors_preserves_first_error_per_field() {
    let mut errs = ValidationErrors::new();
    assert!(errs.is_empty());
    errs.add("name", "First");
    errs.add("name", "Second");
    assert_eq!(errs.get("name"), Some("First"));
    assert_eq!(errs.len(), 1);
    assert!(!errs.as_map().is_empty());
}

#[test]
fn form_primitives_build_in_both_themes() {
    for theme in [GraphiteTheme::dark(), GraphiteTheme::light()] {
        let seg = SegmentedControl::new(
            theme,
            "mode",
            vec![
                SegmentedOption::new(0u8, "Auto"),
                SegmentedOption::new(1u8, "Manual"),
            ],
            0u8,
        );
        let _field = FormField::new(theme, "Mode")
            .required(true)
            .hint("Controls dispatch mode")
            .error(Option::<&str>::None)
            .child(seg);
    }
}

#[test]
fn all_twenty_mascots_rasterize_and_cache_reuses_arc() {
    assert_eq!(BOT_MASCOT_IDS.len(), 20);
    assert_eq!(pickable_mascot_ids().len(), 19);
    assert!(!pickable_mascot_ids().contains(&"S2"));

    let renderer = gpui::SvgRenderer::new(Arc::new(()));
    for id in BOT_MASCOT_IDS {
        let svg = mascot_svg(id).unwrap_or_else(|| panic!("missing svg {id}"));
        assert!(svg.starts_with("<svg ") && !svg.contains("var(--"));
        let img = mascot_image(id).unwrap_or_else(|| panic!("missing img {id}"));
        assert_eq!(img.format(), ImageFormat::Svg);
        let size = img.to_image_data(renderer.clone()).unwrap().size(0);
        assert!(i32::from(size.width) >= 128 && i32::from(size.height) >= 128);
    }
    assert!(Arc::ptr_eq(
        &mascot_image("A1").unwrap(),
        &mascot_image("A1").unwrap()
    ));
    assert!(mascot_image("UNKNOWN").is_none());
}

#[test]
fn mascot_cache_and_avatar_resolution_cover_all_variants() {
    let cache = MascotCache::new(2);
    let url1 = "data:image/png;base64,iVBORw0KGgo=";
    let first = cache.decode_upload(url1).expect("png decode");
    assert!(Arc::ptr_eq(&first, &cache.decode_upload(url1).unwrap()));
    assert!(cache.decode_upload("data:image/jpeg;base64,/9j/4AAQ").is_some());
    assert!(cache.decode_upload("data:image/webp;base64,UklGRg==").is_some());
    assert!(cache.decode_upload("data:image/tiff;base64,AAAA").is_none());
    assert!(cache.decode_upload("not-a-data-url").is_none());

    assert_eq!(parse_avatar("mascot:E1"), Some(ParsedAvatar::Mascot("E1".into())));
    assert_eq!(parse_avatar("mascot:BAD"), None);
    assert_eq!(parse_avatar("text:ab"), Some(ParsedAvatar::Initials("AB".into())));
    assert_eq!(bot_initials("code-reviewer"), "CR");
    assert_eq!(bot_fallback_initials("Alpha Beta", None), "AB");
    assert_eq!(template_default_avatar(Some("release-shepherd")), mascot_avatar("E1"));
    assert_eq!(hash_mascot_id("bot_1"), hash_mascot_id("bot_1"));
    assert_ne!(random_mascot_avatar(Some("mascot:A1"), || 0.5), "mascot:A1");

    let m = resolve_avatar(Some("b1"), "Reviewer", Some("mascot:E1"), None);
    assert_eq!((m.kind, avatar_face_text(&m).as_str()), ("mascot", "E1"));
    let e = resolve_avatar(Some("b2"), "Helper", Some("🚀"), None);
    assert_eq!((e.kind, avatar_face_text(&e).as_str()), ("emoji", "🚀"));
    let i = resolve_avatar(Some("b3"), "Helper", Some("text:xy"), None);
    assert_eq!((i.kind, i.fallback.as_str()), ("initials", "XY"));

    let dark = GraphiteTheme::dark();
    let _circle = AvatarCircle::new(dark, m, dark.accent.to_hsla(), 28.0);
}

#[test]
fn split_layout_and_layout_builders_work_across_widths_and_themes() {
    let spec = SplitLayoutSpec::default();
    let wide = compute_split_layout(1296.0, spec, false, true, false);
    assert!(!wide.inspector_overlay && wide.show_inspector);
    assert!(1296.0 - 258.0 - wide.sidebar_width - wide.inspector_width >= 420.0);

    let narrow = compute_split_layout(1024.0, spec, false, true, false);
    assert!(narrow.inspector_overlay && !narrow.show_inspector);
    assert_eq!(narrow.sidebar_width, spec.sidebar_narrow_width);

    let open = compute_split_layout(1024.0, spec, true, false, true);
    assert!(open.inspector_overlay && open.show_inspector);
    assert_eq!(open.sidebar_width, spec.sidebar_collapsed_width);
    assert!(!compute_split_layout(f32::NAN, spec, false, true, false).inspector_overlay);

    for theme in [GraphiteTheme::dark(), GraphiteTheme::light()] {
        let _h = PageHeader::new(theme, "Workflows")
            .count(4)
            .subtitle("Templates and runs");
        let _b = PageBody::new("wf-body").child(EmptyState::new(
            theme,
            "No runs yet",
            "Start a template to see live steps here.",
        ));
        let nav = SidebarNav::new(theme)
            .heading("Workspace")
            .item(SidebarNavItem::new(theme, "nav-1", "Overview").active(true).count(2));
        let _s = SplitWorkspace::new(theme, div())
            .sidebar(220.0, nav)
            .inspector(320.0, false, div());
    }
}
