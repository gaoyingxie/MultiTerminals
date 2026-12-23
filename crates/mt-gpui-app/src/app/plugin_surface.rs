//! Unified host wiring for the built-in plugin surfaces (Bots, Groups, Workflows).

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{AnyElement, AppContext, Context, Entity, IntoElement, Subscription, Window};
use mt_gpui_bots::{BotsView, BotsViewEvent};
use mt_gpui_groups::{GroupsBackend, GroupsView, GroupsViewEvent};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_workflows::{WorkflowsBackend, WorkflowsViewEvent, WorkflowsWorkspace};
use mt_plugin_bots::{types::BotAgent, BotsService};

use crate::chat::ChatWorkspace;
use crate::plugins::PluginBackends;
use crate::settings::SettingsState;

use super::{AppMessage, AppView, MainTab};

/// Built-in plugin surface hosted inside [`AppView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PluginSurface {
    Bots,
    Groups,
    Workflows,
}

impl PluginSurface {
    pub(super) fn from_tab(tab: MainTab) -> Option<Self> {
        match tab {
            MainTab::Bots => Some(Self::Bots),
            MainTab::Groups => Some(Self::Groups),
            MainTab::Workflows => Some(Self::Workflows),
            MainTab::Terminal | MainTab::Chat => None,
        }
    }

    pub(super) fn from_plugin_id(id: &str) -> Option<Self> {
        match id {
            "bots" => Some(Self::Bots),
            "groups" => Some(Self::Groups),
            "workflows" => Some(Self::Workflows),
            _ => None,
        }
    }

    pub(super) fn tab(self) -> MainTab {
        match self {
            Self::Bots => MainTab::Bots,
            Self::Groups => MainTab::Groups,
            Self::Workflows => MainTab::Workflows,
        }
    }

    pub(super) fn label(self) -> &'static str { self.tab().label() }
}

/// Mounted GPUI entity, its host subscription, and any initialization error.
pub(super) struct PluginSlot<V> {
    view: Option<Entity<V>>,
    sub: Option<Subscription>,
    error: Option<String>,
}

impl<V> Default for PluginSlot<V> {
    fn default() -> Self { Self { view: None, sub: None, error: None } }
}

impl<V: 'static> PluginSlot<V> {
    pub(super) fn mount(&mut self, view: Entity<V>, sub: Subscription) {
        self.view = Some(view);
        self.sub = Some(sub);
        self.error = None;
    }

    pub(super) fn unmount(&mut self) {
        self.view = None;
        self.sub = None;
        self.error = None;
    }

    pub(super) fn set_error(&mut self, error: String) { self.error = Some(error); }
    pub(super) fn clear_error(&mut self) { self.error = None; }
    pub(super) fn is_mounted(&self) -> bool { self.view.is_some() }
    pub(super) fn cloned(&self) -> Option<Entity<V>> { self.view.clone() }
    pub(super) fn error(&self) -> Option<&str> { self.error.as_deref() }

    pub(super) fn read<R>(&self, cx: &Context<AppView>, f: impl FnOnce(&V) -> R) -> Option<R> {
        self.view.as_ref().map(|v| f(v.read(cx)))
    }

    pub(super) fn update<R>(&self, cx: &mut Context<AppView>, f: impl FnOnce(&mut V, &mut Context<V>) -> R) -> Option<R> {
        self.view.as_ref().map(|v| v.update(cx, f))
    }

    fn dismiss(&self, cx: &mut Context<AppView>, close: impl FnOnce(&mut V) -> bool) -> bool {
        self.update(cx, |v, cx| {
            let closed = close(v);
            if closed { cx.notify(); }
            closed
        }).unwrap_or(false)
    }
}

/// Host container owning all three plugin slots and dispatching shared shell hooks.
#[derive(Default)]
pub(super) struct PluginSurfaces {
    pub(super) bots: PluginSlot<BotsView>,
    pub(super) groups: PluginSlot<GroupsView>,
    pub(super) workflows: PluginSlot<WorkflowsWorkspace>,
}

impl PluginSurfaces {
    pub(super) fn element(&self, surface: PluginSurface) -> Option<AnyElement> {
        match surface {
            PluginSurface::Bots => self.bots.cloned().map(IntoElement::into_any_element),
            PluginSurface::Groups => self.groups.cloned().map(IntoElement::into_any_element),
            PluginSurface::Workflows => self.workflows.cloned().map(IntoElement::into_any_element),
        }
    }

    pub(super) fn error(&self, surface: PluginSurface) -> Option<&str> {
        match surface {
            PluginSurface::Bots => self.bots.error(),
            PluginSurface::Groups => self.groups.error(),
            PluginSurface::Workflows => self.workflows.error(),
        }
    }

    pub(super) fn set_theme(&self, graphite: GraphiteTheme, cx: &mut Context<AppView>) {
        self.bots.update(cx, |v, cx| v.set_theme(graphite, cx));
        self.groups.update(cx, |v, cx| v.set_theme(graphite, cx));
        self.workflows.update(cx, |v, cx| v.set_theme(graphite, cx));
    }

    pub(super) fn set_host_sidebar_width(&self, width: f32, cx: &mut Context<AppView>) {
        self.bots.update(cx, |v, cx| v.set_host_sidebar_width(width, cx));
        self.workflows.update(cx, |v, cx| v.set_host_sidebar_width(width, cx));
    }

    pub(super) fn refresh(&self, surface: PluginSurface, cx: &mut Context<AppView>) {
        match surface {
            PluginSurface::Bots => {}
            PluginSurface::Groups => { self.groups.update(cx, |v, cx| v.refresh(cx)); }
            PluginSurface::Workflows => { self.workflows.update(cx, |v, cx| v.refresh(cx)); }
        }
    }

    pub(super) fn refresh_all(&self, cx: &mut Context<AppView>) {
        self.refresh(PluginSurface::Workflows, cx);
        self.refresh(PluginSurface::Groups, cx);
    }

    pub(super) fn dismiss_overlay(&self, surface: PluginSurface, cx: &mut Context<AppView>) -> bool {
        match surface {
            PluginSurface::Bots => self.bots.dismiss(cx, BotsView::close_any_modal),
            PluginSurface::Groups => self.groups.dismiss(cx, GroupsView::close_any_modal),
            PluginSurface::Workflows => self.workflows.dismiss(cx, WorkflowsWorkspace::close_any_overlay),
        }
    }

    pub(super) fn render_titlebar_tabs(&self, surface: PluginSurface, cx: &mut Context<AppView>) -> Option<AnyElement> {
        match surface {
            PluginSurface::Bots => self.bots.update(cx, |v, cx| v.render_titlebar_threads(cx)),
            PluginSurface::Groups | PluginSurface::Workflows => None,
        }
    }

    pub(super) fn render_sidebar_sections(
        &self,
        settings: &SettingsState,
        active_tab: MainTab,
        cx: &mut Context<AppView>,
    ) -> Vec<AnyElement> {
        let mut sections = Vec::with_capacity(2);
        if settings.plugin_tab_visible(MainTab::Bots) {
            let (ba, ga) = (active_tab == MainTab::Bots, active_tab == MainTab::Groups);
            if let Some(s) = self.bots.update(cx, |v, cx| v.render_sidebar_section_active(ba, ga, cx)) {
                sections.push(s);
            }
        }
        if settings.plugin_tab_visible(MainTab::Workflows) {
            let active = active_tab == MainTab::Workflows;
            if let Some(s) = self.workflows.update(cx, |v, cx| v.render_sidebar_section_active(active, cx)) {
                sections.push(s);
            }
        }
        sections
    }
}

fn install_bots_event_handler(view: &Entity<BotsView>, sender: flume::Sender<AppMessage>, cx: &mut gpui::App) {
    view.update(cx, |view, _| {
        view.set_view_event_handler(Arc::new(move |event: &BotsViewEvent| {
            let _ = sender.send(AppMessage::BotsEvent(event.clone()));
        }));
    });
}

fn install_bots_chat_slot(view: &mut BotsView, chat: &Entity<ChatWorkspace>, cx: &mut Context<BotsView>) {
    let chat_entity = chat.clone();
    let renderer: mt_gpui_bots::BotChatSlotRenderer = Rc::new(move |bot_id, _session_id, _window, app| {
        let chat = chat_entity.read(app);
        let active = chat.active_tab_id()?;
        chat.bot_bindings()
            .iter()
            .any(|(bid, tab, ..)| bid == bot_id && tab == &active)
            .then(|| chat_entity.clone().into_any_element())
    });
    view.set_chat_slot_renderer(Some(renderer), cx);
}

impl AppView {
    pub(super) fn mount_initial_plugins(&mut self, backends: PluginBackends, window: &mut Window, cx: &mut Context<Self>) {
        self.fixture_dir = backends.fixture_dir;
        self.workflows_fixture_dir = backends.workflows_fixture_dir;
        match backends.bots {
            Ok(b) => self.mount_bots_view(b, window, cx),
            Err(e) => self.plugins.bots.set_error(e),
        }
        match backends.groups {
            Ok(b) => self.mount_groups_view(b, window, cx),
            Err(e) => self.plugins.groups.set_error(e),
        }
        match backends.workflows {
            Ok(b) => self.mount_workflows_view(b, window, cx),
            Err(e) => self.plugins.workflows.set_error(e),
        }
    }

    pub(super) fn mount_bots_view(&mut self, backend: Arc<BotsService>, window: &mut Window, cx: &mut Context<Self>) {
        let graphite = *self.settings.theme.graphite();
        let view = cx.new(|cx| BotsView::new(window, cx, backend, graphite));
        install_bots_event_handler(&view, self.bridge.sender(), cx);
        if self.live_plugins { view.update(cx, |v, cx| v.set_model_catalog_loader(Arc::new(|agent| crate::chat::load_agent_models_cached(match agent { BotAgent::Pi => crate::chat::AgentKind::Pi, BotAgent::Claude => crate::chat::AgentKind::Claude, BotAgent::Codex => crate::chat::AgentKind::Codex })), cx)); }
        self.chat.update(cx, |chat, cx| chat.set_bots_view(view.downgrade(), cx));
        let sub = cx.observe(&view, |_, _, cx| cx.notify());
        self.plugins.bots.mount(view, sub);
        self.sync_bots_projects(cx);
        self.sync_bots_agents(cx);
    }

    pub(super) fn mount_groups_view(&mut self, backend: GroupsBackend, window: &mut Window, cx: &mut Context<Self>) {
        let graphite = *self.settings.theme.graphite();
        let view = cx.new(|cx| GroupsView::new(backend, graphite, window, cx));
        let sub = cx.subscribe(&view, |this, _, event: &GroupsViewEvent, cx| this.handle_groups_event(event, cx));
        self.plugins.groups.mount(view, sub);
    }

    pub(super) fn mount_workflows_view(&mut self, backend: Arc<dyn WorkflowsBackend>, window: &mut Window, cx: &mut Context<Self>) {
        let (graphite, host_width) = (*self.settings.theme.graphite(), self.host_sidebar_width());
        let view = cx.new(|cx| WorkflowsWorkspace::new(window, cx, backend, graphite));
        view.update(cx, |v, cx| {
            v.set_theme(graphite, cx);
            v.set_host_sidebar_width(host_width, cx);
        });
        let sub = cx.subscribe(&view, |this, _, event: &WorkflowsViewEvent, cx| this.handle_workflows_event(event, cx));
        self.plugins.workflows.mount(view, sub);
    }

    /// Keep Bots wired to the host ChatWorkspace and Groups sidebar section.
    pub(super) fn configure_bots_host(&mut self, cx: &mut Context<Self>) {
        self.plugins.groups.update(cx, |v, cx| v.set_embed_in_bots_sidebar(true, cx));
        let (chat, groups, width) = (self.chat.clone(), self.plugins.groups.cloned(), self.host_sidebar_width());
        self.plugins.bots.update(cx, move |view, cx| {
            view.set_host_sidebar_width(width, cx);
            match groups {
                Some(groups) => view.set_groups_sidebar(groups, cx),
                None => view.clear_groups_sidebar(cx),
            }
            install_bots_chat_slot(view, &chat, cx);
        });
    }

    pub(super) fn host_sidebar_width(&self) -> f32 {
        if self.settings.sidebar_visible { self.settings.sidebar_width as f32 } else { 0.0 }
    }

    pub(super) fn sync_plugin_host_width(&mut self, cx: &mut Context<Self>) {
        self.plugins.set_host_sidebar_width(self.host_sidebar_width(), cx);
    }

    fn sync_live_groups(&mut self, data_dir: &Path, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        match crate::plugins::live_toggle_groups(data_dir, true, enabled) {
            Ok(backend) if enabled && !self.plugins.groups.is_mounted() => self.mount_groups_view(backend, window, cx),
            Ok(_) => self.plugins.groups.clear_error(),
            Err(error) if enabled => self.plugins.groups.set_error(error),
            Err(_) => {}
        }
    }

    pub(super) fn toggle_plugin(&mut self, surface: PluginSurface, window: &mut Window, cx: &mut Context<Self>) {
        let data_dir = mt_core::paths::user_data_dir();
        let enabled = match surface {
            PluginSurface::Bots => {
                let enabled = !self.settings.plugins.bots;
                self.update_settings(cx, |s| s.plugins.bots = enabled);
                if !enabled {
                    if self.live_plugins {
                        mt_plugin_bots::set_enabled(false);
                        mt_plugin_groups::set_enabled(false);
                        let _ = crate::plugins::live_toggle_groups(&data_dir, false, false);
                    }
                    self.plugins.groups.unmount();
                    self.plugins.bots.update(cx, |v, cx| v.clear_groups_sidebar(cx));
                } else if self.live_plugins {
                    mt_plugin_bots::set_enabled(true);
                    if !self.plugins.bots.is_mounted() {
                        match crate::plugins::live_toggle_bots(true) {
                            Ok(backend) => self.mount_bots_view(backend, window, cx),
                            Err(error) => self.plugins.bots.set_error(error),
                        }
                    } else {
                        self.sync_bots_projects(cx);
                        self.sync_bots_agents(cx);
                    }
                    self.sync_bot_workers(cx);
                    let groups_on = self.settings.plugins.groups;
                    self.sync_live_groups(&data_dir, groups_on, window, cx);
                }
                self.configure_bots_host(cx);
                enabled
            }
            PluginSurface::Groups => {
                if !self.settings.plugins.bots {
                    self.status = "Groups requires Bots".to_string();
                    self.set_toast("Groups requires Bots", true);
                    cx.notify();
                    return;
                }
                let enabled = !self.settings.plugins.groups;
                self.update_settings(cx, |s| s.plugins.groups = enabled);
                if self.live_plugins { self.sync_live_groups(&data_dir, enabled, window, cx); }
                if !enabled { self.plugins.groups.unmount(); }
                self.configure_bots_host(cx);
                enabled
            }
            PluginSurface::Workflows => {
                let enabled = !self.settings.plugins.workflows;
                self.update_settings(cx, |s| s.plugins.workflows = enabled);
                if enabled && !self.plugins.workflows.is_mounted() && self.live_plugins {
                    match crate::plugins::live_workflows_backend(&data_dir) {
                        Ok(backend) => self.mount_workflows_view(backend, window, cx),
                        Err(error) => self.plugins.workflows.set_error(error),
                    }
                }
                if !enabled {
                    if self.live_plugins { mt_plugin_workflows::set_enabled(false); }
                    self.plugins.workflows.unmount();
                }
                enabled
            }
        };
        if !self.settings.plugin_tab_visible(self.active_tab) {
            self.select_tab(MainTab::Terminal, cx);
        }
        self.status = format!("{} {}", surface.label(), if enabled { "enabled" } else { "disabled" });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_surface_round_trips_tabs_and_ids() {
        for tab in MainTab::PLUGIN_TABS {
            let surface = PluginSurface::from_tab(tab).expect("plugin tab");
            assert_eq!(surface.tab(), tab);
            assert_eq!(surface.label(), tab.label());
            assert_eq!(PluginSurface::from_plugin_id(tab.key()), Some(surface));
        }
        assert_eq!(PluginSurface::from_tab(MainTab::Terminal), None);
        assert_eq!(PluginSurface::from_tab(MainTab::Chat), None);
        assert_eq!(PluginSurface::from_plugin_id("unknown"), None);
    }
}
