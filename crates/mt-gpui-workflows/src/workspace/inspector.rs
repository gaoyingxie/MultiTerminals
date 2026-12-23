//! Run inspector Artifacts and Worktree panels, built with [`mt_gpui_ui`].

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, ElementId, SharedString};
use mt_gpui_theme::gpui_compat::{themed_textarea, ComponentIconName as IconName};
use mt_gpui_theme::MONO_FONT_FAMILY;
use mt_gpui_ui::format::format_bytes;
use mt_gpui_ui::{h_stack, v_stack, EllipsisLine, EmptyState, PillBadge, StatusDot, Tone};
use mt_plugin_workflows::types::{
    WorkflowRun, WorkflowStepRun, WorkflowStepSpec, WorkflowWorktreeDiff,
};

use crate::actions::WorkflowsAction;
use crate::state::{
    can_clean_merged_worktrees, can_merge_all, can_worktree_clean, can_worktree_diff,
    can_worktree_force_clean, can_worktree_merge, unmerged_worktree_steps, worktree_state_label,
    WorkflowsUiState,
};

use super::chrome::{
    body_copy, btn, callout, ghost_tab, hint, icon_px, mono_box, panel_body, panel_card,
    section_label,
};
use super::WorkflowsWorkspace;

impl WorkflowsWorkspace {
    pub(super) fn render_artifacts_panel(&mut self, run: &WorkflowRun, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let artifacts = if self.state.artifacts_run_id.as_deref() == Some(run.id.as_str()) {
            self.state.artifacts.clone()
        } else {
            Vec::new()
        };

        let mut list_card = panel_card(theme).child(
            h_stack(8.).justify_between()
                .child(section_label(theme, format!("Artifacts ({})", artifacts.len())))
                .child(
                    self.action_btn("wf-artifacts-refresh", "Refresh", cx, |s| s.list_artifacts_action())
                        .ghost().icon(icon_px(IconName::RefreshCw, 12.5)),
                ),
        );
        if artifacts.is_empty() {
            list_card = list_card.child(
                EmptyState::new(theme, "No artifacts yet", "Files produced by steps will appear here.")
                    .icon(icon_px(IconName::Inbox, 18.)),
            );
        } else {
            let mut list = v_stack(2.).id("wf-artifacts-list").max_h(px(180.)).overflow_y_scroll();
            for art in artifacts {
                let key = WorkflowsUiState::artifact_key(&art.step_id, &art.name);
                let selected = self.state.selected_artifact_key.as_deref() == Some(key.as_str());
                let (step_id, name) = (art.step_id.clone(), art.name.clone());
                list = list.child(
                    h_stack(8.)
                        .id(ElementId::Name(SharedString::from(format!("wf-artifact-{key}"))))
                        .justify_between().px(px(8.)).py(px(5.)).rounded(px(4.)).border_1().cursor_pointer()
                        .border_color(if selected { theme.rule } else { theme.canvas }.to_hsla())
                        .bg(if selected { theme.session_active } else { theme.canvas }.to_hsla())
                        .when(!selected, |d| d.hover(|s| s.bg(theme.row_hover.to_hsla())))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                            this.state.selected_artifact_key = Some(WorkflowsUiState::artifact_key(&step_id, &name));
                            if let Some(action) = this.state.read_artifact_action(&step_id, &name) { this.dispatch(action, cx); }
                            cx.notify();
                        }))
                        .child(div().flex_1().min_w_0().font_family(MONO_FONT_FAMILY).child(EllipsisLine::new(key, 11.5, theme.fg.to_hsla())))
                        .child(div().flex_none().text_size(px(10.5)).text_color(theme.fg_faint.to_hsla()).child(format_bytes(art.size_bytes))),
                );
            }
            list_card = list_card.child(list);
        }

        let selected_key = self.state.selected_artifact_key.clone();
        let has_selection = selected_key.is_some();
        let active_meta = selected_key.as_ref().and_then(|key| {
            self.state.artifacts.iter().find(|a| &WorkflowsUiState::artifact_key(&a.step_id, &a.name) == key).cloned()
        });
        let is_markdown = active_meta.as_ref().is_some_and(|a| {
            let l = a.name.to_ascii_lowercase();
            l.ends_with(".md") || l.ends_with(".markdown")
        });
        let show_preview = self.state.artifact_preview_active();

        let mut btns = h_stack(4.).flex_wrap();
        if is_markdown && active_meta.is_some() {
            btns = btns
                .child(ghost_tab(theme, "wf-artifact-preview", "Preview", show_preview).on_click(cx.listener(
                    |this, _: &ClickEvent, _w, cx| { if !this.state.artifact_dirty && this.state.set_artifact_preview_mode(true) { cx.notify(); } },
                )))
                .child(ghost_tab(theme, "wf-artifact-edit", "Edit", !show_preview).on_click(cx.listener(
                    |this, _: &ClickEvent, _w, cx| { if this.state.set_artifact_preview_mode(false) { cx.notify(); } },
                )));
        }
        if let Some(meta) = active_meta.as_ref() {
            let (open_path, reveal_path) = (meta.path.clone(), meta.path.clone());
            btns = btns
                .child(self.path_btn("wf-artifact-open", "Open File", open_path, false, Some(IconName::ExternalLink), cx))
                .child(self.path_btn("wf-artifact-reveal", "Reveal", reveal_path, true, None, cx));
        }
        if !show_preview {
            btns = btns.child(
                btn(theme, "wf-artifact-save", "Save Artifact").primary().disabled(!has_selection || !self.state.artifact_dirty)
                    .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                        this.state.artifact_draft = this.inputs.artifact_editor.read(cx).value().to_string();
                        this.state.artifact_dirty = false;
                        if let Some(action) = this.state.save_artifact_action() { this.dispatch(action, cx); }
                    })),
            );
        }
        btns = btns.child(
            self.action_btn("wf-artifact-delete", "Delete", cx, |s| s.delete_artifact_action()).danger().disabled(!has_selection),
        );

        let editor_head = v_stack(6.)
            .child(
                h_stack(6.).justify_between()
                    .child(
                        div().flex_1().min_w_0().font_family(MONO_FONT_FAMILY)
                            .child(EllipsisLine::new(selected_key.unwrap_or_else(|| "Select an artifact".into()), 11.5, theme.fg_dim.to_hsla())),
                    )
                    .when_some(self.state.artifact_status.clone(), |d, status| d.child(hint(theme, status))),
            )
            .child(btns);

        let mut editor_card = panel_card(theme).child(editor_head);
        if show_preview {
            let content = self.state.artifact_draft.clone();
            let link_cb = self.open_path_callback(cx);
            editor_card = editor_card.child(
                div().id("wf-artifact-preview").max_h(px(360.)).overflow_y_scroll()
                    .p(px(12.)).rounded(px(4.)).bg(theme.surface.to_hsla()).border_1().border_color(theme.rule.to_hsla())
                    .child(crate::markdown::render_markdown_with_links(&content, &theme, "wf-artifact-preview-md", link_cb)),
            );
        } else {
            editor_card = editor_card.child(themed_textarea(&theme, &self.inputs.artifact_editor, 240.).disabled(!has_selection));
        }

        panel_body().child(list_card).child(editor_card).into_any_element()
    }

    pub(super) fn render_worktree_panel(
        &mut self,
        run: &WorkflowRun,
        spec: &WorkflowStepSpec,
        sr: &WorkflowStepRun,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let mut col = panel_body();
        let Some(wt) = sr.worktree.clone() else {
            return col.child(panel_card(theme).child(
                EmptyState::new(theme, "No worktree yet", "A git worktree will be provisioned automatically when this step launches inside a git repository.")
                    .icon(icon_px(IconName::Folder, 18.)),
            )).into_any_element();
        };

        let wt_color = if wt.cleaned { theme.fg_faint } else if wt.merged { theme.ok } else { theme.accent };
        col = col.child(
            panel_card(theme)
                .child(
                    h_stack(8.)
                        .child(StatusDot::new(wt_color.to_hsla()).size(8.))
                        .child(div().flex_1().min_w_0().font_family(MONO_FONT_FAMILY).child(EllipsisLine::new(wt.branch.clone(), 12.5, theme.fg.to_hsla()).semibold()))
                        .child(PillBadge::new(theme, worktree_state_label(&wt), Tone::Neutral)),
                )
                .child(div().text_size(px(10.5)).font_family(MONO_FONT_FAMILY).text_color(theme.fg_faint.to_hsla()).child(wt.path.clone())),
        );

        let (open_path, reveal_path) = (wt.path.clone(), wt.path.clone());
        let mut actions = h_stack(5.).flex_wrap()
            .child(self.path_btn("wf-wt-open-folder", "Open Folder", open_path, false, Some(IconName::FolderOpen), cx))
            .child(self.path_btn("wf-wt-reveal", "Reveal", reveal_path, true, None, cx));
        if can_worktree_diff(sr) {
            actions = actions.child(self.action_btn("wf-wt-refresh", "Refresh Diff", cx, |s| s.worktree_diff_action()).icon(icon_px(IconName::RefreshCw, 12.5)));
        }
        if can_worktree_merge(sr) {
            actions = actions.child(self.action_btn("wf-wt-merge", "Merge to Main Repo", cx, |s| s.worktree_merge_action()).primary().icon(icon_px(IconName::Replace, 12.5)));
        }
        if can_worktree_clean(sr) {
            actions = actions.child(self.action_btn("wf-wt-clean", "Clean Worktree", cx, |s| s.worktree_clean_action(false)).danger());
        }
        if can_worktree_force_clean(sr) {
            actions = actions.child(self.action_btn("wf-wt-clean-force", "Discard & Clean (Force)", cx, |s| s.worktree_clean_action(true)).danger());
        }
        if can_merge_all(run) {
            actions = actions.child(self.action_btn("wf-wt-run-merge-all", format!("Merge All ({})", unmerged_worktree_steps(run).len()), cx, |s| s.worktree_merge_all_action()));
        }
        if !can_clean_merged_worktrees(run)
            && matches!(self.state.worktree_clean_run_action(true), Some(WorkflowsAction::WorktreeCleanRun { .. }))
        {
            actions = actions.child(self.action_btn("wf-wt-run-clean-force", "Clean Run (Force)", cx, |s| s.worktree_clean_run_action(true)).danger());
        }
        col = col.child(panel_card(theme).child(actions));

        if let Some(err) = self.state.worktree_error.clone() { col = col.child(callout(theme, Tone::Danger, err)); }
        if let Some(status) = self.state.worktree_status.clone() { col = col.child(hint(theme, status)); }
        if wt.cleaned {
            let msg = if wt.merged { "This worktree was merged into the main repository and cleaned up." }
                      else { "This worktree and its temporary branch have been removed." };
            return col.child(panel_card(theme).child(body_copy(theme, msg))).into_any_element();
        }

        let diff_here: Option<WorkflowWorktreeDiff> = self.state.worktree_diff_key.as_ref()
            .filter(|(r, s)| r == &run.id && s == &spec.id)
            .and_then(|_| self.state.worktree_diff.clone());

        if let Some(diff) = diff_here {
            col = col.child(
                h_stack(6.).flex_wrap()
                    .child(PillBadge::new(theme, format!("{} commit(s) ahead", diff.commit_count), Tone::Neutral))
                    .child(PillBadge::new(theme, format!("{} file(s)", diff.changed_files.len()), Tone::Neutral))
                    .when(diff.has_uncommitted, |d| d.child(PillBadge::new(theme, "uncommitted edits", Tone::Warn))),
            );
            if !diff.changed_files.is_empty() {
                let mut files = v_stack(2.);
                for file in &diff.changed_files {
                    let full = format!("{}/{}", wt.path.trim_end_matches(['/', '\\']), file.replace('\\', "/"));
                    files = files.child(self.path_btn(SharedString::from(format!("wf-wt-file-{file}")), format!("Open {file}"), full, false, Some(IconName::FileText), cx));
                }
                col = col.child(panel_card(theme).gap(px(5.)).child(section_label(theme, "Changed files")).child(files));
            }
            let stat_part = if diff.stat.trim().is_empty() { String::new() } else { format!("{}\n\n", diff.stat.trim()) };
            let body = if !diff.diff.trim().is_empty() {
                format!("{stat_part}{}{}", diff.diff.trim(), if diff.truncated { "\n\n… (diff truncated at 128 KB)" } else { "" })
            } else if !diff.changed_files.is_empty() {
                let list = diff.changed_files.iter().map(|f| format!("  {f}")).collect::<Vec<_>>().join("\n");
                format!("{stat_part}Changed files:\n{list}")
            } else {
                "No file changes detected in this worktree yet.".into()
            };
            col = col.child(panel_card(theme).gap(px(5.)).child(section_label(theme, "Diff")).child(mono_box(theme, "wf-wt-diff", Some(340.), body)));
        } else {
            col = col.child(panel_card(theme).child(hint(theme, "Click Refresh Diff to inspect worktree changes.")));
        }
        col.into_any_element()
    }
}
