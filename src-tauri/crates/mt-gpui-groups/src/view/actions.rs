//! Background backend actions, turn poller and panel input synchronisation for [`GroupsView`].

use std::time::Duration;

use gpui::{Context, Entity, Window};
use mt_gpui_theme::gpui_compat::{InputState, TextareaState};
use mt_plugin_groups::groups::{BotGroup, BotGroupArtifactEntry};

use crate::backend::{MessagesPage, UpdateGroupRequest};
use crate::model::{join_artifact_path, parent_artifact_dir, validate_group_artifact_rel_path};
use crate::state::DrawerTab;

use super::{GroupsView, GroupsViewEvent};

impl GroupsView {
    fn spawn_job<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> T + Send + 'static,
        apply: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let (tx, rx) = flume::bounded::<T>(1);
        std::thread::spawn(move || { let _ = tx.send(job()); });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv_async().await else { return; };
            let _ = this.update_in(cx, |view, w, cx| { apply(view, result, w, cx); cx.notify(); });
        })
        .detach();
        cx.notify();
    }

    fn spawn_group_mutation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        err_prefix: String,
        job: impl FnOnce() -> Result<BotGroup, String> + Send + 'static,
    ) {
        self.spawn_job(window, cx, job, move |v, res, _, _| match res {
            Ok(group) => { v.state.upsert_group(group); v.state.clear_error(); }
            Err(err) => v.state.set_error(format!("{err_prefix}: {err}")),
        });
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let (backend, selected) = (self.backend.clone(), self.state.selected_group_id.clone());
        let (tx, rx) = flume::bounded(1);
        std::thread::spawn(move || {
            let page = selected.as_deref().map(|gid| backend.messages_page(gid, None, Some(50)));
            let _ = tx.send((backend.list_groups(), backend.list_bots(), page));
        });
        cx.spawn(async move |this, cx| {
            let Ok((groups_res, bots, page_res)) = rx.recv_async().await else { return; };
            let _ = this.update(cx, |v, cx| {
                match groups_res {
                    Ok(groups) => v.state.apply_snapshot(groups, bots),
                    Err(err) => v.state.set_error(format!("Failed to load groups: {err}")),
                }
                if let Some(Ok(page)) = page_res { v.state.apply_latest_page(page); }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn refresh_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        self.spawn_job(window, cx, move || (backend.list_groups(), backend.list_bots()), |v, (groups_res, bots), w, cx| {
            match groups_res {
                Ok(groups) => v.state.apply_snapshot(groups, bots),
                Err(err) => v.state.set_error(format!("Failed to load groups: {err}")),
            }
            if let Some(gid) = v.state.selected_group_id.clone() { v.load_latest_page(&gid, w, cx); }
        });
    }

    pub(super) fn start_turn_poller(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(1200)).await;
            let selected = this.update(cx, |v, _| {
                let gid = v.state.selected_group_id.clone()?;
                v.state.has_active_turns(&gid).then(|| (v.backend.clone(), gid))
            });
            let Ok(Some((backend, gid))) = selected else {
                if selected.is_err() { break; }
                continue;
            };
            let (tx, rx) = flume::bounded::<Result<MessagesPage, String>>(1);
            std::thread::spawn(move || { let _ = tx.send(backend.messages_page(&gid, None, Some(50))); });
            let Ok(result) = rx.recv_async().await else { break; };
            let alive = this.update(cx, |v, cx| {
                match result {
                    Ok(page) => v.state.apply_latest_page(page),
                    Err(err) => v.state.set_error(format!("Failed to refresh group: {err}")),
                }
                cx.notify();
            }).is_ok();
            if !alive { break; }
        })
        .detach();
    }

    fn set_composer_value(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let val = text.to_string();
        self.composer_input.update(cx, |input, cx| input.set_value(val, window, cx));
    }

    pub(super) fn sync_panel_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sync_in = |e: &Entity<InputState>, target: &str, w: &mut Window, cx: &mut Context<Self>| {
            if e.read(cx).value().as_ref() != target {
                let val = target.to_string();
                e.update(cx, |input, cx| input.set_value(val, w, cx));
            }
        };
        let sync_ta = |e: &Entity<TextareaState>, target: &str, w: &mut Window, cx: &mut Context<Self>| {
            if e.read(cx).value().as_ref() != target {
                let val = target.to_string();
                e.update(cx, |input, cx| input.set_value(val, w, cx));
            }
        };
        sync_in(&self.new_name_input, &self.state.new_group.name.clone(), window, cx);
        if let Some(r) = self.state.rename.clone() { sync_in(&self.rename_input, &r.value, window, cx); }
        let Some(gid) = self.state.selected_group_id.clone() else { return; };
        let Some(files) = self.state.files_state(&gid).cloned() else { return; };
        if !files.open { return; }
        if files.charter_loaded { sync_ta(&self.charter_input, &files.charter_draft, window, cx); }
        if files.selected_path.is_some() && files.file_data.is_some() {
            sync_ta(&self.artifact_input, &files.file_draft, window, cx);
        }
        sync_in(&self.new_artifact_input, &files.new_file_path, window, cx);
    }

    pub(super) fn select_group_and_load(&mut self, group_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.state.select_group(group_id);
        let draft = self.state.draft(group_id).to_string();
        self.set_composer_value(&draft, window, cx);
        self.sync_panel_inputs(window, cx);
        self.load_latest_page(group_id, window, cx);
        if self.state.files_state(group_id).is_some_and(|f| f.open) {
            self.ensure_files_loaded(group_id, window, cx);
        }
        cx.emit(GroupsViewEvent::GroupSelected { group_id: group_id.to_string() });
        cx.notify();
    }

    fn load_latest_page(&mut self, group_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.ensure_chat_state(group_id);
        if state.loading { return; }
        state.loading = true;
        let (backend, gid, gid_apply) = (self.backend.clone(), group_id.to_string(), group_id.to_string());
        self.spawn_job(window, cx, move || backend.messages_page(&gid, None, Some(50)), move |v, res, _, _| match res {
            Ok(page) => v.state.apply_latest_page(page),
            Err(err) => v.state.apply_page_error(&gid_apply, err, false),
        });
    }

    pub(super) fn load_older_page(&mut self, group_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(before_seq) = self.state.chat_state(group_id)
            .filter(|s| !s.loading_older && s.has_more)
            .and_then(|s| s.next_before_sequence.or_else(|| s.messages.first().map(|m| m.sequence)))
        else { return; };
        self.state.ensure_chat_state(group_id).loading_older = true;
        let (backend, gid, gid_apply) = (self.backend.clone(), group_id.to_string(), group_id.to_string());
        self.spawn_job(window, cx, move || backend.messages_page(&gid, Some(before_seq), Some(40)), move |v, res, _, _| match res {
            Ok(page) => v.state.apply_older_page(&gid_apply, page),
            Err(err) => v.state.apply_page_error(&gid_apply, err, true),
        });
    }

    pub(super) fn send_active_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gid) = self.state.selected_group_id.clone() else { return; };
        let (text, cid, rev) = match self.state.begin_send(&gid) {
            Ok(v) => v,
            Err(err) => {
                if err != "Type a message to send." { self.state.set_error(err); cx.notify(); }
                return;
            }
        };
        let (backend, gid_job) = (self.backend.clone(), gid.clone());
        self.spawn_job(window, cx, move || backend.send(&gid_job, &text, Some(&cid), Some(rev)), move |v, res, w, cx| match res {
            Ok(outcome) => { v.state.apply_send_outcome(outcome); v.set_composer_value("", w, cx); }
            Err(err) => v.state.apply_send_error(&gid, err),
        });
    }

    pub(super) fn accept_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gid) = self.state.selected_group_id.clone() else { return; };
        if let Some(res) = self.state.accept_mention(&gid) {
            self.composer_input.update(cx, |input, cx| {
                input.set_value(res.text, window, cx);
                input.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn stop_group_turns(&mut self, group_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.ensure_chat_state(group_id);
        if state.stopping { return; }
        state.stopping = true;
        let (backend, gid, gid_apply) = (self.backend.clone(), group_id.to_string(), group_id.to_string());
        self.spawn_job(window, cx, move || backend.stop(&gid, None), move |v, res, w, cx| match res {
            Ok(outcome) => { v.state.apply_stop_outcome(outcome); v.load_latest_page(&gid_apply, w, cx); }
            Err(err) => v.state.apply_stop_error(&gid_apply, err),
        });
    }

    pub(super) fn update_group_settings(&mut self, group_id: &str, patch: UpdateGroupRequest, window: &mut Window, cx: &mut Context<Self>) {
        let (backend, gid) = (self.backend.clone(), group_id.to_string());
        self.spawn_group_mutation(window, cx, "Failed to update group".into(), move || backend.update_group(&gid, patch));
    }

    pub(super) fn add_member(&mut self, group_id: &str, bot_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (backend, gid, bid) = (self.backend.clone(), group_id.to_string(), bot_id.to_string());
        self.spawn_group_mutation(window, cx, "Failed to add member".into(), move || backend.add_member(&gid, &bid));
    }

    pub(super) fn remove_member(&mut self, group_id: &str, bot_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (backend, gid, bid) = (self.backend.clone(), group_id.to_string(), bot_id.to_string());
        let name = self.state.bot_display_name(bot_id);
        self.spawn_group_mutation(window, cx, format!("Failed to remove {name}"), move || backend.remove_member(&gid, &bid));
    }

    pub(super) fn save_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.state.rename.clone() else { return; };
        let patch = match self.state.rename_request(&rename.group_id, &rename.value) {
            Ok(p) => p,
            Err(err) => { if let Some(r) = self.state.rename.as_mut() { r.error = Some(err); } cx.notify(); return; }
        };
        if let Some(r) = self.state.rename.as_mut() { r.saving = true; r.error = None; }
        let (backend, gid) = (self.backend.clone(), rename.group_id);
        self.spawn_job(window, cx, move || backend.update_group(&gid, patch), |v, res: Result<BotGroup, String>, _, _| match res {
            Ok(group) => v.state.apply_renamed(group),
            Err(err) => if let Some(r) = v.state.rename.as_mut() { r.saving = false; r.error = Some(err); },
        });
    }

    pub(super) fn open_new_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.open_new_group_draft();
        self.new_name_input.update(cx, |input, cx| { input.set_value("", window, cx); input.focus(window, cx); });
        cx.emit(GroupsViewEvent::CreateGroupRequested);
        cx.notify();
    }

    pub(super) fn close_new_group(&mut self) { self.state.new_group.reset(); }

    pub(super) fn submit_new_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let req = match self.state.new_group.build_request() {
            Ok(req) => req,
            Err(err) => { self.state.new_group.error = Some(err); cx.notify(); return; }
        };
        if self.state.new_group.submitting { return; }
        self.state.new_group.submitting = true;
        self.state.new_group.error = None;
        let backend = self.backend.clone();
        self.spawn_job(window, cx, move || backend.create_group(req), |v, res: Result<BotGroup, String>, w, cx| match res {
            Ok(group) => {
                let id = group.id.clone();
                v.state.new_group.reset();
                v.state.upsert_group(group);
                v.state.selected_group_id = Some(id.clone());
                v.load_latest_page(&id, w, cx);
            }
            Err(err) => {
                v.state.new_group.submitting = false;
                v.state.new_group.error = Some(format!("Failed to create group: {err}"));
            }
        });
    }

    pub(super) fn confirm_delete(&mut self, group_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.deleting_group { return; }
        self.state.deleting_group = true;
        let (backend, gid, gid_apply) = (self.backend.clone(), group_id.to_string(), group_id.to_string());
        self.spawn_job(window, cx, move || backend.delete_group(&gid, true), move |v, res: Result<(), String>, _, _| {
            v.state.deleting_group = false;
            match res {
                Ok(()) => v.state.remove_group(&gid_apply),
                Err(err) => v.state.set_error(format!("Failed to delete group: {err}")),
            }
        });
    }

    pub(super) fn ensure_files_loaded(&mut self, group_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(files) = self.state.files_state(group_id).cloned() else { return; };
        if !files.open { return; }
        match files.tab {
            DrawerTab::Charter if !files.charter_loaded && !files.charter_loading => self.load_charter(group_id, window, cx),
            DrawerTab::Artifacts if !files.dir_entries.contains_key(&files.current_dir) && !files.dir_loading => {
                self.load_artifacts_dir(group_id, files.current_dir, window, cx);
            }
            _ => {}
        }
    }

    fn load_charter(&mut self, group_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let f = self.state.ensure_files_state(group_id);
        f.charter_loading = true;
        f.charter_error = None;
        f.charter_saved_notice = false;
        let (backend, gid, gid_apply) = (self.backend.clone(), group_id.to_string(), group_id.to_string());
        self.spawn_job(window, cx, move || backend.read_group_md(&gid), move |v, res: Result<String, String>, w, cx| match res {
            Ok(content) => {
                v.state.apply_charter_loaded(&gid_apply, content.clone());
                if v.state.selected_group_id.as_deref() == Some(gid_apply.as_str()) {
                    v.charter_input.update(cx, |input, cx| input.set_value(content, w, cx));
                }
            }
            Err(err) => v.state.apply_charter_error(&gid_apply, err, false),
        });
    }

    pub(super) fn save_charter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gid) = self.state.selected_group_id.clone() else { return; };
        let content = match self.state.begin_charter_save(&gid) {
            Ok(c) => c,
            Err(err) => { self.state.set_error(format!("Failed to save GROUP.md: {err}")); cx.notify(); return; }
        };
        let (backend, gid_job) = (self.backend.clone(), gid.clone());
        self.spawn_job(window, cx, move || backend.write_group_md(&gid_job, &content), move |v, res: Result<(), String>, _, _| match res {
            Ok(()) => v.state.apply_charter_saved(&gid),
            Err(err) => {
                v.state.apply_charter_error(&gid, err.clone(), true);
                v.state.set_error(format!("Failed to save GROUP.md: {err}"));
            }
        });
    }

    pub(super) fn load_artifacts_dir(&mut self, group_id: &str, dir: String, window: &mut Window, cx: &mut Context<Self>) {
        let f = self.state.ensure_files_state(group_id);
        f.dir_loading = true;
        f.dir_error = None;
        let (backend, gid, gid_apply, dir_apply) =
            (self.backend.clone(), group_id.to_string(), group_id.to_string(), dir.clone());
        self.spawn_job(
            window, cx,
            move || backend.list_artifacts(&gid, (!dir.trim().is_empty()).then_some(dir.as_str())),
            move |v, res: Result<Vec<BotGroupArtifactEntry>, String>, _, _| match res {
                Ok(entries) => v.state.apply_artifacts_dir(&gid_apply, dir_apply, entries),
                Err(err) => v.state.apply_artifacts_error(&gid_apply, err, false),
            },
        );
    }

    pub(super) fn open_artifact_file(&mut self, group_id: &str, rel_path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let f = self.state.ensure_files_state(group_id);
        f.selected_path = Some(rel_path.to_string());
        f.file_loading = true;
        f.file_error = None;
        f.file_saved_notice = false;
        f.confirm_delete_path = None;
        let (backend, gid, gid_apply) = (self.backend.clone(), group_id.to_string(), group_id.to_string());
        let (path, path_apply) = (rel_path.to_string(), rel_path.to_string());
        self.spawn_job(window, cx, move || backend.read_artifact(&gid, &path), move |v, res, w, cx| match res {
            Ok(data) => {
                let content = data.content.clone().unwrap_or_default();
                v.state.apply_artifact_file(&gid_apply, &path_apply, data);
                if v.state.selected_group_id.as_deref() == Some(gid_apply.as_str()) {
                    v.artifact_input.update(cx, |input, cx| input.set_value(content, w, cx));
                }
            }
            Err(err) => v.state.apply_artifacts_error(&gid_apply, err, true),
        });
    }

    pub(super) fn save_artifact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gid) = self.state.selected_group_id.clone() else { return; };
        let Some(files) = self.state.files_state(&gid).cloned() else { return; };
        let Some(rel_path) = files.selected_path else { return; };
        if files.file_saving { return; }
        let content = files.file_draft;
        self.state.ensure_files_state(&gid).file_saving = true;
        let (backend, gid_job, path_job, content_job) =
            (self.backend.clone(), gid.clone(), rel_path.clone(), content.clone());
        self.spawn_job(
            window, cx,
            move || backend.write_artifact(&gid_job, &path_job, &content_job).map(|_| ()),
            move |v, res: Result<(), String>, _, _| match res {
                Ok(()) => v.state.apply_artifact_saved(&gid, &rel_path, content),
                Err(err) => {
                    v.state.apply_artifacts_error(&gid, err.clone(), true);
                    v.state.set_error(format!("Failed to save artifact: {err}"));
                }
            },
        );
    }

    pub(super) fn create_artifact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gid) = self.state.selected_group_id.clone() else { return; };
        let dir = self.state.files_state(&gid).map(|f| f.current_dir.clone()).unwrap_or_default();
        let raw = self.new_artifact_input.read(cx).value().to_string();
        let normalized = match validate_group_artifact_rel_path(&raw) {
            Ok(p) => p,
            Err(err) => { self.state.ensure_files_state(&gid).new_file_error = Some(err); cx.notify(); return; }
        };
        let full_path = join_artifact_path(&dir, &normalized);
        let (backend, gid_job, path_job) = (self.backend.clone(), gid.clone(), full_path.clone());
        self.spawn_job(window, cx, move || backend.write_artifact(&gid_job, &path_job, "").map(|_| ()), move |v, res: Result<(), String>, w, cx| match res {
            Ok(()) => {
                let f = v.state.ensure_files_state(&gid);
                f.new_file_open = false;
                f.new_file_path.clear();
                f.new_file_error = None;
                v.new_artifact_input.update(cx, |input, cx| input.set_value("", w, cx));
                v.load_artifacts_dir(&gid, dir.clone(), w, cx);
                v.open_artifact_file(&gid, &full_path, w, cx);
            }
            Err(err) => v.state.ensure_files_state(&gid).new_file_error = Some(err),
        });
    }

    pub(super) fn delete_artifact(&mut self, group_id: &str, rel_path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let f = self.state.ensure_files_state(group_id);
        if f.deleting { return; }
        f.deleting = true;
        let dir = parent_artifact_dir(rel_path);
        let (backend, gid, gid_apply) = (self.backend.clone(), group_id.to_string(), group_id.to_string());
        let (path, path_apply) = (rel_path.to_string(), rel_path.to_string());
        self.spawn_job(window, cx, move || backend.delete_artifact(&gid, &path), move |v, res: Result<(), String>, w, cx| match res {
            Ok(()) => {
                v.state.apply_artifact_deleted(&gid_apply, &path_apply);
                v.load_artifacts_dir(&gid_apply, dir.clone(), w, cx);
            }
            Err(err) => {
                let f = v.state.ensure_files_state(&gid_apply);
                f.deleting = false;
                f.file_error = Some(err);
            }
        });
    }
}
