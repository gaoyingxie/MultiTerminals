//! Menus, context menus and modal dialogs built on `mt_gpui_ui`.

mod settings_view;

use gpui::{
    canvas, div, px, AnyElement, ClickEvent, Context, FontWeight, Hsla, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, SharedString, Window,
};
use gpui_component::{Icon, Sizable};
use gpui_kit::assets::IconName;
use mt_core::types::{CloseAnswer, DefaultSurface};
use mt_gpui_chat::model::continuation::{has_full_context, ContinuationMode};
use mt_gpui_shell::update::UpdatePrompt;
use mt_gpui_theme::gpui_compat::{themed_input, tooltip_builder};
use mt_gpui_theme::{Color, GraphiteTheme};
use mt_gpui_ui::{h_stack, v_stack, Button, ButtonKind, Callout, FormField, Hairline, ModalShell, Tone};

use crate::actions;
use crate::close_flow::ClosePrompt;
use crate::context_menu;
use crate::menu_ui::{self, MenuNav, MenuOutcome};
use crate::updates;

use super::*;

// ---------------------------------------------------------------------------
// Shared helpers (also consumed by settings_view)
// ---------------------------------------------------------------------------

fn format_setting_number(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

fn surface_key(surface: DefaultSurface) -> &'static str {
    match surface {
        DefaultSurface::Chat => "chat",
        DefaultSurface::Tui => "tui",
    }
}

pub(super) fn capability_label(supported: bool) -> &'static str {
    if supported { "supported" } else { "unsupported" }
}

fn on_accent(theme: &GraphiteTheme) -> Hsla {
    if theme.scheme.is_dark() { Color::hex(0x101114).to_hsla() } else { Color::hex(0xffffff).to_hsla() }
}

fn segmented_choice_chip<F>(
    theme: &GraphiteTheme,
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    on_click: F,
) -> AnyElement
where
    F: Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
{
    let hover_bg = theme.row_hover.to_hsla();
    div()
        .id(id.into())
        .px(px(8.)).py(px(3.)).rounded(px(theme.metrics.radius))
        .text_size(px(theme.type_scale.small)).cursor_pointer().border_1()
        .child(label.into())
        .on_click(on_click)
        .when(selected, |el| {
            el.bg(theme.tab_active.to_hsla())
                .text_color(theme.fg.to_hsla())
                .font_weight(FontWeight::MEDIUM)
                .border_color(theme.tab_active_ring.to_hsla())
                .shadow(theme.tab_active_shadow.to_box_shadows())
        })
        .when(!selected, |el| {
            el.text_color(theme.fg_dim.to_hsla())
                .border_color(gpui::transparent_black())
                .hover(move |s| s.bg(hover_bg))
        })
        .into_any_element()
}

fn pill_group(theme: &GraphiteTheme, items: Vec<AnyElement>, wrap: bool) -> AnyElement {
    h_stack(2.)
        .p(px(2.)).rounded(px(theme.metrics.radius_lg))
        .bg(theme.canvas.to_hsla()).border_1().border_color(theme.rule.to_hsla())
        .when(wrap, |el| el.flex_wrap())
        .children(items)
        .into_any_element()
}

fn segmented_pill_group(theme: &GraphiteTheme, items: Vec<AnyElement>) -> AnyElement {
    pill_group(theme, items, false)
}

fn wrapping_pill_group(theme: &GraphiteTheme, items: Vec<AnyElement>) -> AnyElement {
    pill_group(theme, items, true)
}

fn icon_button(
    theme: &GraphiteTheme,
    id: impl Into<SharedString>,
    icon_name: IconName,
    size_px: f32,
    tooltip: Option<&'static str>,
    cx: &mut Context<AppView>,
    handler: impl Fn(&mut AppView, &ClickEvent, &mut Window, &mut Context<AppView>) + 'static,
) -> AnyElement {
    let hover_bg = theme.row_hover.to_hsla();
    div()
        .id(id.into())
        .flex_none().size(px(size_px)).flex().items_center().justify_center()
        .rounded(px(theme.metrics.radius)).text_color(theme.fg_faint.to_hsla())
        .cursor_pointer().hover(move |s| s.bg(hover_bg))
        .when_some(tooltip, |el, text| el.tooltip(tooltip_builder(text)))
        .on_click(cx.listener(handler))
        .child(Icon::new(icon_name).with_size(px((size_px * 0.55).max(10.0))))
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Text prompt helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptTone {
    Neutral,
    Warn,
}

fn prompt_field_label(purpose: &PromptPurpose) -> &'static str {
    match purpose {
        PromptPurpose::AddProjectPath { .. } | PromptPurpose::EditProjectPath(_) => "Folder path",
        PromptPurpose::RenameProject(_) | PromptPurpose::RenameWorkspace(_) | PromptPurpose::NewWorkspace => "Name",
    }
}

fn prompt_action_label(purpose: &PromptPurpose) -> &'static str {
    match purpose {
        PromptPurpose::AddProjectPath { .. } => "Add project",
        PromptPurpose::EditProjectPath(_) => "Save path",
        PromptPurpose::RenameProject(_) | PromptPurpose::RenameWorkspace(_) => "Rename",
        PromptPurpose::NewWorkspace => "Create",
    }
}

fn looks_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3 && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || path.starts_with("\\\\")
        || path.starts_with('/')
}

fn prompt_hint(purpose: &PromptPurpose, value: &str) -> Option<(PromptTone, String)> {
    let trimmed = value.trim();
    match purpose {
        PromptPurpose::AddProjectPath { .. } | PromptPurpose::EditProjectPath(_) => {
            if trimmed.is_empty() {
                Some((PromptTone::Warn, "Enter the full path to a folder.".to_string()))
            } else if !looks_absolute(trimmed) {
                Some((PromptTone::Neutral, "Tip: a full path such as C:\\path\\to\\project is unambiguous.".to_string()))
            } else {
                None
            }
        }
        PromptPurpose::RenameProject(_) | PromptPurpose::RenameWorkspace(_) => {
            trimmed.is_empty().then(|| (PromptTone::Warn, "A name is required.".to_string()))
        }
        PromptPurpose::NewWorkspace => None,
    }
}

fn menu_panel_est_height(items: &[mt_gpui_shell::menu::MenuItem], max_h: f32) -> f32 {
    let seps = items.iter().skip(1).filter(|i| i.group_start).count();
    (items.len() as f32 * menu_ui::MENU_ROW_EXTENT + seps as f32 * menu_ui::MENU_SEPARATOR_EXTENT + 14.0).min(max_h)
}

fn menu_panel_shell(
    theme: &GraphiteTheme,
    id: String,
    pos: (f32, f32),
    width: f32,
    max_h: f32,
    strong_shadow: bool,
) -> gpui::Stateful<gpui::Div> {
    let shadow = if strong_shadow { theme.shadow.to_box_shadows() } else { theme.shadow_sm.to_box_shadows() };
    div()
        .id(gpui::ElementId::Name(SharedString::from(id)))
        .absolute().left(px(pos.0)).top(px(pos.1)).w(px(width)).max_h(px(max_h))
        .overflow_y_scroll().flex().flex_col().gap(px(2.)).p(px(6.))
        .rounded(px(theme.metrics.radius_lg)).bg(theme.surface.to_hsla())
        .border_1().border_color(theme.rule_strong.to_hsla()).shadow(shadow).occlude()
        .text_size(px(theme.type_scale.small))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

impl AppView {
    fn render_slider_track(
        &self,
        theme: &GraphiteTheme,
        id: String,
        track_key: String,
        spec_id: String,
        frac: f32,
        inline_width: Option<f32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let store = self.slider_rects.clone();
        let canvas_key = track_key.clone();
        let drag_key = track_key;
        let drag_spec = spec_id;
        let (h, top, with_thumb) = if inline_width.is_some() { (14.0, 5.5, false) } else { (16.0, 6.5, true) };
        let mut track = div()
            .id(SharedString::from(id))
            .relative().h(px(h)).cursor_pointer()
            .when_some(inline_width, |el, w| el.w(px(w)).flex_none())
            .when(inline_width.is_none(), |el| el.w_full())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let Some(rect) = this.slider_rects.borrow().get(&drag_key).copied() else { return };
                    let Some(spec) = menu_ui::slider_spec(&drag_spec) else { return };
                    let t = if rect.w <= 0.0 { 0.0 } else { (event.position.x.as_f32() - rect.x) / rect.w };
                    let value = spec.value_at(t);
                    this.preview_settings(|s| menu_ui::apply_slider_value(s, &drag_spec, value), cx);
                    this.drag = Some(DragState::Slider { id: drag_spec.clone(), rect });
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        store.borrow_mut().insert(canvas_key.clone(), UiRect::from_bounds(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute().size_full(),
            )
            .child(div().absolute().left(px(0.)).right(px(0.)).top(px(top)).h(px(3.)).rounded_full().bg(theme.rule_strong.to_hsla()))
            .child(div().absolute().left(px(0.)).top(px(top)).h(px(3.)).w(gpui::relative(frac)).rounded_full().bg(theme.accent.to_hsla()));
        if with_thumb {
            track = track.child(
                div().absolute().left(px(5.)).right(px(5.)).top(px(0.)).bottom(px(0.)).child(
                    div()
                        .absolute().left(gpui::relative(frac)).ml(px(-5.)).top(px(3.))
                        .size(px(10.)).rounded_full().bg(theme.fg.to_hsla())
                        .border_1().border_color(theme.canvas.to_hsla()),
                ),
            );
        }
        track.into_any_element()
    }

    fn slider_control(
        &self,
        theme: &GraphiteTheme,
        track_key: &'static str,
        spec_id: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(spec) = menu_ui::slider_spec(spec_id) else {
            return div().into_any_element();
        };
        let value = menu_ui::slider_value(spec_id, &self.settings).unwrap_or(spec.min);
        self.render_slider_track(
            theme,
            format!("slider-{track_key}"),
            track_key.to_string(),
            spec_id.to_string(),
            spec.fraction(value).clamp(0.0, 1.0),
            None,
            cx,
        )
    }

    pub(super) fn render_menu_overlay(
        &mut self,
        window: &Window,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let items = self.gear_menu_items();
        if self.menu_nav.active.is_empty() {
            self.menu_nav = MenuNav::new(&items);
        }
        self.menu_nav.repair(&items);
        let levels: Vec<Vec<_>> = self.menu_nav.levels(&items).into_iter().map(|s| s.to_vec()).collect();
        let active_rows = self.menu_nav.active.clone();
        let viewport_w = window.viewport_size().width.as_f32();
        let viewport_h = window.viewport_size().height.as_f32();
        let panel_w = 264.0f32;
        let max_panel_h = (viewport_h - 52.0).clamp(120.0, 560.0);
        let anchor_bottom_left = self.settings.sidebar_visible;

        let mut overlay = div()
            .id("shell-menu-overlay")
            .absolute().top(px(0.)).left(px(0.)).size_full().occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.menu_open = false;
                cx.notify();
            }));

        let mut positions = Vec::with_capacity(levels.len());
        for (depth, level_items) in levels.iter().enumerate() {
            let est_h = menu_panel_est_height(level_items, max_panel_h);
            let pos = if depth == 0 {
                let x = if anchor_bottom_left { 8.0 } else { (viewport_w - 8.0 - panel_w).max(8.0) };
                let y = if anchor_bottom_left {
                    (viewport_h - 40.0 - est_h).max(42.0)
                } else {
                    42.0f32.min((viewport_h - est_h - 8.0).max(8.0))
                };
                (x, y)
            } else {
                let open_row = self.menu_nav.open_rows.get(depth - 1).copied().unwrap_or(0);
                menu_ui::flyout_origin(positions[depth - 1], panel_w, &levels[depth - 1], open_row, est_h, viewport_w, viewport_h)
            };
            positions.push(pos);

            let mut panel = menu_panel_shell(theme, format!("shell-menu-{depth}"), pos, panel_w, max_panel_h, true);
            let active_row = active_rows.get(depth).copied().unwrap_or(0);
            for (row, item) in level_items.iter().enumerate() {
                if item.group_start && row > 0 {
                    panel = panel.child(div().my(px(3.)).child(Hairline::new(*theme)));
                }
                let info = item.info;
                let danger = context_menu::is_danger_id(&item.id);
                let is_submenu = !item.submenu.is_empty();
                let right_text = item.shortcut.clone().or_else(|| item.value.clone().filter(|v| !v.is_empty()));
                let mut row_el = h_stack(6.)
                    .id(gpui::ElementId::Name(SharedString::from(format!("menu-{}", item.id))))
                    .relative().px(px(8.)).py(px(5.)).rounded(px(theme.metrics.radius))
                    .when(row == active_row, |el| el.bg(theme.row_hover.to_hsla()))
                    .when(!info, |el| el.cursor_pointer().hover(|s| s.bg(theme.row_hover.to_hsla())))
                    .text_color(if info { theme.fg_faint.to_hsla() } else if danger { theme.danger.to_hsla() } else { theme.fg.to_hsla() })
                    .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                        let items = this.gear_menu_items();
                        if menu_ui::hover_at(&items, &mut this.menu_nav, depth, row) {
                            cx.notify();
                        }
                    }))
                    .child(
                        div().w(px(14.)).flex_none().flex().items_center().justify_center().when(item.checked == Some(true), |el| {
                            el.child(Icon::new(IconName::Check).with_size(px(12.)).text_color(theme.accent.to_hsla()))
                        }),
                    )
                    .child(div().flex_1().min_w_0().text_ellipsis().child(item.label.clone()));

                if let (Some(spec), Some(value)) = (menu_ui::slider_spec(&item.id), menu_ui::slider_value(&item.id, &self.settings)) {
                    row_el = row_el
                        .child(div().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(spec.format(value)))
                        .child(self.render_slider_track(
                            theme,
                            format!("menu-slider-{}", item.id),
                            item.id.clone(),
                            item.id.clone(),
                            spec.fraction(value).clamp(0.0, 1.0),
                            Some(84.0),
                            cx,
                        ));
                } else if is_submenu {
                    row_el = row_el.child(Icon::new(IconName::ChevronRight).with_size(px(12.)).text_color(theme.fg_faint.to_hsla()));
                } else if let Some(right) = right_text {
                    row_el = row_el.child(div().flex_none().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(right));
                }

                if !info {
                    row_el = row_el.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        let items = this.gear_menu_items();
                        match menu_ui::activate_at(&items, &mut this.menu_nav, depth, row) {
                            MenuOutcome::Pick { id, action: _ } if id == "settings.panel" => {
                                this.menu_open = false;
                                this.settings_open = true;
                                cx.notify();
                            }
                            MenuOutcome::Pick { id, action } => {
                                this.apply_menu_effect(actions::menu_effect_for(&id, action), window, cx);
                            }
                            MenuOutcome::Close => {
                                this.menu_open = false;
                                cx.notify();
                            }
                            _ => cx.notify(),
                        }
                    }));
                }
                panel = panel.child(row_el);
            }
            overlay = overlay.child(panel);
        }
        overlay
    }

    pub(super) fn render_context_menu(
        &mut self,
        window: &mut Window,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(state) = self.context_menu.clone() else {
            return div().into_any_element();
        };
        let levels: Vec<Vec<_>> = state.nav.levels(&state.items).into_iter().map(|s| s.to_vec()).collect();
        let active_rows = state.nav.active.clone();
        let (px0, py0) = state.pos;
        let viewport_w = window.viewport_size().width.as_f32();
        let viewport_h = window.viewport_size().height.as_f32();
        let panel_w = 240.0f32;
        let max_h = (viewport_h - 16.0).max(60.0);

        let mut overlay = div()
            .id("context-menu-overlay")
            .absolute().top(px(0.)).left(px(0.)).size_full().occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.context_menu = None;
                cx.notify();
            }));

        let mut positions = Vec::with_capacity(levels.len());
        for (depth, level_items) in levels.iter().enumerate() {
            let est_h = menu_panel_est_height(level_items, max_h);
            let pos = if depth == 0 {
                let x = px0.min((viewport_w - panel_w - 6.0).max(6.0)).max(6.0);
                let y = if py0 + est_h > viewport_h - 6.0 { (py0 - est_h).max(6.0) } else { py0.max(6.0) };
                (x, y)
            } else {
                let open_row = state.nav.open_rows.get(depth - 1).copied().unwrap_or(0);
                menu_ui::flyout_origin(positions[depth - 1], panel_w, &levels[depth - 1], open_row, est_h, viewport_w, viewport_h)
            };
            positions.push(pos);

            let mut panel = menu_panel_shell(theme, format!("context-menu-{depth}"), pos, panel_w, max_h, false);
            let active_row = active_rows.get(depth).copied().unwrap_or(0);
            for (row, item) in level_items.iter().enumerate() {
                if item.group_start && row > 0 {
                    panel = panel.child(div().my(px(3.)).child(Hairline::new(*theme)));
                }
                let danger = context_menu::is_danger_id(&item.id) || item.id == "chat.close" || item.id == "chat.tab.close";
                let is_submenu = !item.submenu.is_empty();
                let right_text = item.shortcut.clone().or_else(|| context_menu::row_shortcut(item))
                    .or_else(|| item.value.clone().filter(|v| !v.is_empty()));
                let mut row_el = h_stack(8.)
                    .id(gpui::ElementId::Name(SharedString::from(format!("ctx-{}", item.id))))
                    .justify_between().px(px(8.)).py(px(5.)).rounded(px(theme.metrics.radius)).cursor_pointer()
                    .when(row == active_row, |el| el.bg(theme.row_hover.to_hsla()))
                    .hover(|s| s.bg(theme.row_hover.to_hsla()))
                    .text_color(if danger { theme.danger.to_hsla() } else { theme.fg.to_hsla() })
                    .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                        let changed = this.context_menu.as_mut().is_some_and(|st| {
                            let items = st.items.clone();
                            menu_ui::hover_at(&items, &mut st.nav, depth, row)
                        });
                        if changed {
                            cx.notify();
                        }
                    }))
                    .child(div().flex_1().min_w_0().text_ellipsis().child(item.label.clone()));

                if is_submenu {
                    row_el = row_el.child(Icon::new(IconName::ChevronRight).with_size(px(12.)).text_color(theme.fg_faint.to_hsla()));
                } else if let Some(right) = right_text {
                    row_el = row_el.child(div().flex_none().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(right));
                }

                row_el = row_el.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    let mut should_close = false;
                    let outcome = this.context_menu.as_mut().and_then(|st| match menu_ui::activate_at(&st.items, &mut st.nav, depth, row) {
                        MenuOutcome::Pick { id, .. } => Some((st.target.clone(), st.chat_session_id.clone(), id)),
                        MenuOutcome::Close => { should_close = true; None }
                        _ => None,
                    });
                    if should_close { this.context_menu = None; }
                    if let Some((tgt, chat_sid, id)) = outcome {
                        this.context_menu = None;
                        if let Some(chat_sid) = chat_sid {
                            this.execute_chat_context_action(&chat_sid, &id, window, cx);
                        } else if let Some(action) = context_menu::action_for(&tgt, &id) {
                            this.execute_context_action(&tgt, action, window, cx);
                        }
                    }
                    cx.notify();
                }));
                panel = panel.child(row_el);
            }
            overlay = overlay.child(panel);
        }
        overlay.into_any_element()
    }

    pub(super) fn render_update_modal(
        &self,
        theme: &GraphiteTheme,
        prompt: &UpdatePrompt,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut body = v_stack(10.);
        if !prompt.notes.trim().is_empty() {
            body = body.child(
                div()
                    .id("update-notes")
                    .max_h(px(200.)).overflow_y_scroll().p(px(10.)).rounded(px(theme.metrics.radius))
                    .bg(theme.canvas.to_hsla()).border_1().border_color(theme.rule.to_hsla())
                    .text_size(px(theme.type_scale.small)).text_color(theme.fg_dim.to_hsla())
                    .child(prompt.notes.clone()),
            );
        }
        if prompt.busy {
            body = body.child(Callout::new(*theme, Tone::Neutral, "Please wait..."));
        } else if prompt.is_error && updates::is_not_installed_error(&prompt.note) {
            body = body.child(Callout::new(
                *theme,
                Tone::Warn,
                "Not installed: this copy cannot replace itself; update from npm instead.",
            ));
        }

        let confirm_text = prompt.confirm_label.clone().unwrap_or_else(|| "OK".to_string());
        let mut modal = ModalShell::new(*theme, "update-modal", prompt.title.clone())
            .subtitle(prompt.note.clone())
            .width(460.0)
            .close_on_backdrop(false)
            .body(body);
        if !prompt.busy {
            modal = modal.on_close(cx.listener(|this, _, _, cx| this.dismiss_update(cx)));
            if prompt.is_error {
                if updates::retry_command(&self.update_phase).is_some() {
                    modal = modal.footer_action(
                        Button::new(*theme, "update-retry", "Retry")
                            .primary()
                            .on_click(cx.listener(|this, _, _, cx| this.retry_update(cx))),
                    );
                }
                modal = modal.footer_action(
                    Button::new(*theme, "update-dismiss", confirm_text)
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| this.dismiss_update(cx))),
                );
            } else {
                modal = modal.footer_action(
                    Button::new(*theme, "update-confirm", confirm_text)
                        .primary()
                        .on_click(cx.listener(|this, _, _, cx| this.confirm_update(cx))),
                );
            }
        }
        modal
    }

    pub(super) fn render_close_modal(
        &self,
        theme: &GraphiteTheme,
        prompt: &ClosePrompt,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut modal = ModalShell::new(*theme, "close-modal", prompt.title.clone())
            .subtitle(prompt.note.clone())
            .width(460.0)
            .close_on_backdrop(false)
            .on_close(cx.listener(|this, _, window, cx| this.answer_close(CloseAnswer::Cancel, window, cx)));
        for option in &prompt.options {
            let answer = option.answer;
            let kind = if option.primary {
                ButtonKind::Primary
            } else if option.danger {
                ButtonKind::Danger
            } else {
                ButtonKind::Ghost
            };
            modal = modal.footer_action(
                Button::new(*theme, SharedString::from(format!("close-option-{answer:?}")), option.label.clone())
                    .kind(kind)
                    .on_click(cx.listener(move |this, _, window, cx| this.answer_close(answer, window, cx))),
            );
        }
        modal.into_any_element()
    }

    pub(super) fn render_text_prompt_modal(
        &self,
        theme: &GraphiteTheme,
        prompt: &TextPrompt,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let typed = self.text_prompt_input.read(cx).value().to_string();
        let value = if typed.trim().is_empty() && !prompt.initial_text.trim().is_empty() {
            prompt.initial_text.clone()
        } else {
            typed
        };
        let mut field = FormField::new(*theme, prompt_field_label(&prompt.purpose))
            .child(div().w_full().child(themed_input(theme, &self.text_prompt_input)));
        field = match prompt_hint(&prompt.purpose, &value) {
            Some((PromptTone::Warn, text)) => field.error(Some(text)),
            Some((PromptTone::Neutral, text)) => field.hint(text),
            None => field.hint("Enter saves, Esc cancels"),
        };

        ModalShell::new(*theme, "text-prompt-modal", prompt.title.clone())
            .subtitle(prompt.note.clone())
            .width(460.0)
            .close_on_backdrop(false)
            .on_close(cx.listener(|this, _, _, cx| {
                this.text_prompt = None;
                this.pending_text_prompt_init = false;
                cx.notify();
            }))
            .body(field)
            .footer_action(
                Button::new(*theme, "text-prompt-cancel", "Cancel").ghost().on_click(cx.listener(|this, _, _, cx| {
                    this.text_prompt = None;
                    this.pending_text_prompt_init = false;
                    cx.notify();
                })),
            )
            .footer_action(
                Button::new(*theme, "text-prompt-save", prompt_action_label(&prompt.purpose))
                    .primary()
                    .on_click(cx.listener(|this, _, _, cx| this.submit_text_prompt(cx))),
            )
            .into_any_element()
    }

    pub(super) fn render_confirm_modal(
        &self,
        theme: &GraphiteTheme,
        dialog: &ConfirmDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        ModalShell::new(*theme, "confirm-modal", dialog.title.clone())
            .subtitle(dialog.note.clone())
            .width(460.0)
            .close_on_backdrop(false)
            .on_close(cx.listener(|this, _, _, cx| {
                this.confirm_dialog = None;
                cx.notify();
            }))
            .footer_action(
                Button::new(*theme, "confirm-cancel", "Cancel").ghost().on_click(cx.listener(|this, _, _, cx| {
                    this.confirm_dialog = None;
                    cx.notify();
                })),
            )
            .footer_action(
                Button::new(*theme, "confirm-remove", dialog.confirm_label.clone())
                    .danger()
                    .on_click(cx.listener(|this, _, _, cx| this.confirm_action(cx))),
            )
            .into_any_element()
    }

    pub(super) fn render_alert_modal(
        &self,
        theme: &GraphiteTheme,
        alert: &AlertDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        ModalShell::new(*theme, "alert-modal", alert.title.clone())
            .subtitle(alert.note.clone())
            .width(460.0)
            .close_on_backdrop(false)
            .on_close(cx.listener(|this, _, _, cx| {
                this.alert_dialog = None;
                cx.notify();
            }))
            .footer_action(
                Button::new(*theme, "alert-ok", "OK").primary().on_click(cx.listener(|this, _, _, cx| {
                    this.alert_dialog = None;
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    pub(super) fn render_continuation_modal(
        &self,
        theme: &GraphiteTheme,
        modal: &ContinuationModal,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let agents = self.continuation_agents();
        let full_context = has_full_context(&modal.source);
        let note = format!(
            "Hands this terminal’s work over to a new agent session. Nothing is summarized: the new session is {}This terminal keeps running.",
            if full_context {
                "pointed at this conversation’s transcript and told to inspect the repository to work out where things stand. "
            } else {
                "handed the last 36,000 characters this terminal printed and told to inspect the repository to work out where things stand. "
            }
        );

        let agent_row = h_stack(4.).flex_wrap().children(agents.into_iter().map(|agent| {
            let cmd = agent.command.clone();
            segmented_choice_chip(
                theme,
                format!("continuation-agent-{}", agent.command),
                agent.label,
                modal.agent == agent.command,
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(m) = this.continuation.as_mut() {
                        m.agent = cmd.clone();
                    }
                    cx.notify();
                }),
            )
        }));

        let mode_card = |id: &'static str, title: &'static str, desc: &'static str, mode: ContinuationMode, enabled: bool, cx: &mut Context<Self>| {
            let selected = modal.mode == mode;
            v_stack(2.)
                .id(id).p(px(10.)).rounded(px(theme.metrics.radius))
                .bg(if selected { theme.accent_wash.to_hsla() } else { theme.canvas.to_hsla() })
                .border_1().border_color(if selected { theme.accent_ring.to_hsla() } else { theme.rule.to_hsla() })
                .text_color(if enabled { theme.fg.to_hsla() } else { theme.fg_faint.to_hsla() })
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .hover(|s| s.bg(theme.row_hover.to_hsla()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if let Some(m) = this.continuation.as_mut() {
                                m.mode = mode;
                            }
                            cx.notify();
                        }))
                })
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(
                    div()
                        .text_size(px(theme.type_scale.small))
                        .text_color(if enabled { theme.fg_dim.to_hsla() } else { theme.fg_faint.to_hsla() })
                        .child(desc),
                )
        };

        let focused_desc = if full_context {
            "Points the new session at the transcript and lets it read only what it needs, starting from the latest status hints."
        } else {
            "Sends the last 36,000 characters this terminal printed, plus the current workspace."
        };
        let full_desc = if full_context {
            "Reads the transcript end to end before continuing. Slower, and it uses a lot more of the agent’s context and quota."
        } else {
            "Nothing to point at: this app could not name the conversation this terminal is having."
        };

        let body = v_stack(12.)
            .child(div().text_size(px(theme.type_scale.dialog)).text_color(theme.fg.to_hsla()).child(note))
            .child(FormField::new(*theme, "Agent").child(agent_row))
            .child(
                FormField::new(*theme, "Context").child(
                    v_stack(6.)
                        .child(mode_card("continuation-mode-focused", "Focused handoff (Recommended)", focused_desc, ContinuationMode::Focused, true, cx))
                        .child(mode_card("continuation-mode-full", "Full session transcript", full_desc, ContinuationMode::Full, full_context, cx)),
                ),
            );

        ModalShell::new(*theme, "continuation-modal", "Continue in a new session")
            .subtitle("This terminal keeps running.")
            .width(620.0)
            .max_height(760.0)
            .close_on_backdrop(false)
            .on_close(cx.listener(|this, _, _, cx| {
                this.continuation = None;
                cx.notify();
            }))
            .body(body)
            .footer_action(
                Button::new(*theme, "continuation-cancel", "Cancel").ghost().on_click(cx.listener(|this, _, _, cx| {
                    this.continuation = None;
                    cx.notify();
                })),
            )
            .footer_action(
                Button::new(*theme, "continuation-start", "Start session")
                    .primary()
                    .on_click(cx.listener(|this, _, _, cx| this.confirm_continuation_session(cx))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_labels_follow_the_purpose() {
        let path = PromptPurpose::AddProjectPath { workspace_id: "w".into() };
        assert_eq!(prompt_field_label(&path), "Folder path");
        assert_eq!(prompt_action_label(&path), "Add project");

        let rename = PromptPurpose::RenameProject("p".into());
        assert_eq!(prompt_field_label(&rename), "Name");
        assert_eq!(prompt_action_label(&rename), "Rename");

        assert_eq!(prompt_action_label(&PromptPurpose::NewWorkspace), "Create");
    }

    #[test]
    fn prompt_hints_flag_empty_values_and_tip_on_relative_paths() {
        let path = PromptPurpose::AddProjectPath { workspace_id: "w".into() };
        assert_eq!(
            prompt_hint(&path, "   "),
            Some((PromptTone::Warn, "Enter the full path to a folder.".to_string()))
        );
        assert!(matches!(prompt_hint(&path, "projects/app"), Some((PromptTone::Neutral, _))));
        assert_eq!(prompt_hint(&path, "C:\\work\\app"), None);
        assert_eq!(prompt_hint(&path, "\\\\server\\share"), None);

        let rename = PromptPurpose::RenameWorkspace("w".into());
        assert!(matches!(prompt_hint(&rename, ""), Some((PromptTone::Warn, _))));
        assert_eq!(prompt_hint(&rename, "Team"), None);

        assert_eq!(prompt_hint(&PromptPurpose::NewWorkspace, ""), None);
    }

    #[test]
    fn absolute_paths_are_recognised() {
        assert!(looks_absolute("C:\\work"));
        assert!(looks_absolute("d:/work"));
        assert!(looks_absolute("\\\\server\\share"));
        assert!(looks_absolute("/srv/app"));
        assert!(!looks_absolute("work"));
        assert!(!looks_absolute("C:"));
    }

    #[test]
    fn setting_numbers_drop_trailing_zeroes() {
        assert_eq!(format_setting_number(14.0), "14");
        assert_eq!(format_setting_number(14.5), "14.5");
        assert_eq!(format_setting_number(f64::NAN), "NaN");
    }

    #[test]
    fn surface_and_capability_labels_stay_stable() {
        assert_eq!(surface_key(DefaultSurface::Chat), "chat");
        assert_eq!(surface_key(DefaultSurface::Tui), "tui");
        assert_eq!(capability_label(true), "supported");
        assert_eq!(capability_label(false), "unsupported");
    }
}
