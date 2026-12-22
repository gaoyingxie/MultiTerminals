//! Data-driven form state with deferred (`dirty`/`touched`) validation, plus
//! Graphite [`FormField`] and [`SegmentedControl`] UI primitives.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, App, ElementId, FontWeight, IntoElement, RenderOnce, SharedString, Window,
};
use mt_gpui_theme::GraphiteTheme;

use crate::card::{h_stack, v_stack};

/// Field-keyed validation error bag collected by [`ValidateForm`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ValidationErrors {
    fields: BTreeMap<&'static str, String>,
}

impl ValidationErrors {
    pub fn new() -> Self { Self::default() }

    /// Record an error for `field`, preserving the first error per field.
    pub fn add(&mut self, field: &'static str, message: impl Into<String>) {
        self.fields.entry(field).or_insert_with(|| message.into());
    }

    pub fn add_if(&mut self, condition: bool, field: &'static str, message: impl Into<String>) {
        if condition {
            self.add(field, message);
        }
    }

    pub fn require_non_empty(&mut self, field: &'static str, value: &str, msg: impl Into<String>) {
        if value.trim().is_empty() {
            self.add(field, msg);
        }
    }

    pub fn max_len(
        &mut self,
        field: &'static str,
        value: &str,
        max_chars: usize,
        msg: impl Into<String>,
    ) {
        if value.trim().chars().count() > max_chars {
            self.add(field, msg);
        }
    }

    pub fn is_empty(&self) -> bool { self.fields.is_empty() }
    pub fn len(&self) -> usize { self.fields.len() }
    pub fn get(&self, field: &str) -> Option<&str> { self.fields.get(field).map(String::as_str) }
    pub fn as_map(&self) -> &BTreeMap<&'static str, String> { &self.fields }
    pub fn into_map(self) -> BTreeMap<&'static str, String> { self.fields }
}

/// Pure validation contract implemented by form draft structs.
pub trait ValidateForm {
    fn validate(&self, errors: &mut ValidationErrors);
}

/// Pure data-driven form controller with deferred error visibility.
///
/// Errors are computed eagerly so [`FormState::is_valid`] and
/// [`FormState::can_submit`] stay accurate, while [`FormState::visible_error`]
/// returns `None` until the user touches that field or attempts submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormState<T> {
    value: T,
    initial: T,
    dirty: bool,
    touched: BTreeSet<&'static str>,
    submitted: bool,
    submitting: bool,
    field_errors: BTreeMap<&'static str, String>,
    submit_error: Option<String>,
}

impl<T: Clone + ValidateForm> FormState<T> {
    pub fn new(initial: T) -> Self {
        let mut state = Self {
            value: initial.clone(),
            initial,
            dirty: false,
            touched: BTreeSet::new(),
            submitted: false,
            submitting: false,
            field_errors: BTreeMap::new(),
            submit_error: None,
        };
        state.revalidate();
        state
    }

    pub fn value(&self) -> &T { &self.value }
    pub fn initial(&self) -> &T { &self.initial }
    pub fn is_dirty(&self) -> bool { self.dirty }
    pub fn is_touched(&self, field: &str) -> bool { self.touched.contains(field) }
    pub fn is_submitted(&self) -> bool { self.submitted }
    pub fn is_submitting(&self) -> bool { self.submitting }
    pub fn is_valid(&self) -> bool { self.field_errors.is_empty() }
    pub fn can_submit(&self) -> bool { !self.submitting && self.field_errors.is_empty() }
    pub fn submit_error(&self) -> Option<&str> { self.submit_error.as_deref() }
    pub fn field_errors(&self) -> &BTreeMap<&'static str, String> { &self.field_errors }

    /// Raw validation error regardless of touched/submitted state.
    pub fn error(&self, field: &str) -> Option<&str> {
        self.field_errors.get(field).map(String::as_str)
    }

    /// Deferred UI error: `None` on untouched fields before first submit attempt.
    pub fn visible_error(&self, field: &str) -> Option<&str> {
        if self.submitted || self.touched.contains(field) {
            self.error(field)
        } else {
            None
        }
    }

    /// Mutate one field, mark form `dirty` + field `touched`, and revalidate.
    pub fn update(&mut self, field: &'static str, f: impl FnOnce(&mut T)) {
        f(&mut self.value);
        self.dirty = true;
        self.touched.insert(field);
        self.submit_error = None;
        self.revalidate();
    }

    /// Bulk-mutate draft values (e.g. template preset) without touching fields.
    pub fn mutate(&mut self, f: impl FnOnce(&mut T)) {
        f(&mut self.value);
        self.dirty = true;
        self.submit_error = None;
        self.revalidate();
    }

    /// Mark a single field as touched (e.g. on blur).
    pub fn touch(&mut self, field: &'static str) {
        self.touched.insert(field);
    }

    pub fn revalidate(&mut self) {
        let mut errs = ValidationErrors::new();
        self.value.validate(&mut errs);
        self.field_errors = errs.into_map();
    }

    /// Attempt to start submission; exposes all errors if invalid.
    pub fn try_submit(&mut self) -> Result<&T, &BTreeMap<&'static str, String>> {
        self.submitted = true;
        self.submit_error = None;
        self.revalidate();
        if self.field_errors.is_empty() {
            self.submitting = true;
            Ok(&self.value)
        } else {
            Err(&self.field_errors)
        }
    }

    /// Complete a successful submit and rebase `initial` onto `committed`.
    pub fn finish_submit_ok(&mut self, committed: T) {
        self.initial = committed.clone();
        self.value = committed;
        self.dirty = false;
        self.touched.clear();
        self.submitted = false;
        self.submitting = false;
        self.submit_error = None;
        self.revalidate();
    }

    /// Complete a failed submit with an inline backend error message.
    pub fn finish_submit_err(&mut self, error: impl Into<String>) {
        self.submitting = false;
        self.submit_error = Some(error.into());
    }

    /// Discard unsaved edits and restore `initial`.
    pub fn reset(&mut self) {
        self.value = self.initial.clone();
        self.dirty = false;
        self.touched.clear();
        self.submitted = false;
        self.submitting = false;
        self.submit_error = None;
        self.revalidate();
    }
}

/// Stacked Graphite form field: label, optional `*`, control, hint or error.
#[derive(IntoElement)]
pub struct FormField {
    theme: GraphiteTheme,
    label: SharedString,
    required: bool,
    hint: Option<SharedString>,
    error: Option<SharedString>,
    control: Option<AnyElement>,
}

impl FormField {
    pub fn new(theme: GraphiteTheme, label: impl Into<SharedString>) -> Self {
        Self { theme, label: label.into(), required: false, hint: None, error: None, control: None }
    }

    pub fn required(mut self, required: bool) -> Self { self.required = required; self }
    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self { self.hint = Some(hint.into()); self }
    pub fn error(mut self, error: Option<impl Into<SharedString>>) -> Self {
        self.error = error.map(Into::into);
        self
    }
    pub fn child(mut self, control: impl IntoElement) -> Self {
        self.control = Some(control.into_any_element());
        self
    }
}

impl RenderOnce for FormField {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut label_row = h_stack(3.).child(
            div()
                .text_size(px(self.theme.type_scale.small))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(self.theme.fg_faint.to_hsla())
                .child(self.label),
        );
        if self.required {
            label_row = label_row.child(
                div()
                    .text_size(px(self.theme.type_scale.small))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(self.theme.danger.to_hsla())
                    .child("*"),
            );
        }
        let mut col = v_stack(5.).min_w_0().child(label_row);
        if let Some(control) = self.control {
            col = col.child(control);
        }
        if let Some(err) = self.error {
            col = col.child(
                div()
                    .text_size(px(self.theme.type_scale.micro))
                    .text_color(self.theme.danger.to_hsla())
                    .child(err),
            );
        } else if let Some(hint) = self.hint {
            col = col.child(
                div()
                    .text_size(px(self.theme.type_scale.micro))
                    .text_color(self.theme.fg_faint.to_hsla())
                    .child(hint),
            );
        }
        col
    }
}

/// One option inside a [`SegmentedControl`].
#[derive(Debug, Clone)]
pub struct SegmentedOption<T: Copy + Eq> {
    pub value: T,
    pub label: SharedString,
}

impl<T: Copy + Eq> SegmentedOption<T> {
    pub fn new(value: T, label: impl Into<SharedString>) -> Self {
        Self { value, label: label.into() }
    }
}

type SelectHandler<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

/// Graphite segmented pill selector (canvas track, `tab_active` + `accent_ring` selected).
#[derive(IntoElement)]
pub struct SegmentedControl<T: Copy + Eq + 'static> {
    theme: GraphiteTheme,
    id_prefix: SharedString,
    options: Vec<SegmentedOption<T>>,
    selected: T,
    disabled: bool,
    on_select: Option<SelectHandler<T>>,
}

impl<T: Copy + Eq + 'static> SegmentedControl<T> {
    pub fn new(
        theme: GraphiteTheme,
        id_prefix: impl Into<SharedString>,
        options: Vec<SegmentedOption<T>>,
        selected: T,
    ) -> Self {
        Self {
            theme,
            id_prefix: id_prefix.into(),
            options,
            selected,
            disabled: false,
            on_select: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    pub fn on_select(mut self, handler: impl Fn(T, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl<T: Copy + Eq + 'static> RenderOnce for SegmentedControl<T> {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let (hover_bg, hover_fg) = (self.theme.row_hover.to_hsla(), self.theme.fg.to_hsla());
        let mut group = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(6.))
            .bg(self.theme.canvas.to_hsla())
            .border_1()
            .border_color(self.theme.rule.to_hsla());

        for (idx, opt) in self.options.into_iter().enumerate() {
            let is_selected = opt.value == self.selected;
            let seg_id = ElementId::Name(SharedString::from(format!("{}-{idx}", self.id_prefix)));
            let mut seg = div()
                .id(seg_id)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .h(px(24.))
                .px(px(8.))
                .rounded(px(4.))
                .border_1()
                .border_color(if is_selected { self.theme.accent_ring.to_hsla() } else { gpui::transparent_black() })
                .bg(if is_selected { self.theme.tab_active.to_hsla() } else { gpui::transparent_black() })
                .text_size(px(self.theme.type_scale.small))
                .font_weight(if is_selected { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                .text_color(if is_selected { self.theme.fg } else { self.theme.fg_dim }.to_hsla())
                .child(opt.label);
            if self.disabled {
                seg = seg.opacity(0.45);
            } else {
                seg = seg.cursor_pointer().when(!is_selected, |el| {
                    el.hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                });
                if let Some(handler) = self.on_select.clone() {
                    let value = opt.value;
                    seg = seg.on_click(move |_, window, cx| handler(value, window, cx));
                }
            }
            group = group.child(seg);
        }
        group
    }
}

