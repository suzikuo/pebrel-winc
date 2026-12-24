//! Expanded teams and lightweight discussion lists owned by the Teams tab.

use std::collections::HashMap;

use super::*;
use crate::teams::{HubClient, HubError, ThreadInfo};
use gpui_component::button::ButtonCustomVariant;

pub(super) fn sidebar_row(id: &str, selected: bool, cx: &App) -> Button {
    let theme = cx.theme();
    let background = if selected { theme.list_active } else { gpui::transparent_black() };
    let hover = if selected { theme.list_active } else { theme.list_hover };
    Button::new(SharedString::from(id.to_owned()))
        .small()
        .px_2()
        .justify_start()
        .text_size(theme.font_size * (13. / 14.))
        .line_height(theme.font_size * (20. / 14.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .custom(ButtonCustomVariant::new(cx)
            .color(background)
            .foreground(theme.foreground)
            .hover(hover)
            .active(theme.list_active))
        .toggled(selected)
}

pub(super) type ListDiscussions =
    Arc<dyn Fn(HubEndpoint, &str) -> Result<Vec<ThreadInfo>, HubError> + Send + Sync>;

pub(super) struct DiscussionSidebar {
    projects: HashMap<String, ProjectDiscussions>,
    pub(super) new_discussion_project: Option<String>,
    pub(super) list_threads: ListDiscussions,
    /// Docked left team rail collapsed into a 56px icon strip.
    pub(super) collapsed: bool,
}

impl Default for DiscussionSidebar {
    fn default() -> Self {
        Self {
            projects: HashMap::new(),
            new_discussion_project: None,
            list_threads: Arc::new(|endpoint, project_id| {
                HubClient::new(endpoint).list_threads(project_id)
            }),
            collapsed: false,
        }
    }
}

#[derive(Default)]
struct ProjectDiscussions {
    expanded: bool,
    threads: Option<Vec<ThreadInfo>>,
    failed: bool,
    request: Option<DiscussionRequest>,
}

struct DiscussionRequest {
    _task: Task<()>,
    superseded: bool,
}

pub(super) enum DiscussionList<'a> {
    Loading,
    Unavailable,
    Failed,
    Ready(&'a [ThreadInfo]),
}

impl DiscussionSidebar {
    pub(super) fn is_expanded(&self, project_id: &str) -> bool {
        self.projects.get(project_id).is_some_and(|entry| entry.expanded)
    }

    pub(super) fn expand(&mut self, project_id: &str) {
        self.projects.entry(project_id.to_owned()).or_default().expanded = true;
    }

    fn toggle(&mut self, project_id: &str) -> bool {
        let entry = self.projects.entry(project_id.to_owned()).or_default();
        entry.expanded = !entry.expanded;
        entry.expanded
    }

    pub(super) fn bind(&mut self, project_id: &str) {
        let entry = self
            .projects
            .entry(project_id.to_owned())
            .or_insert_with(|| ProjectDiscussions { expanded: true, ..Default::default() });
        if let Some(request) = &mut entry.request {
            request.superseded = true;
        }
    }

    pub(super) fn pause(&mut self) {
        for entry in self.projects.values_mut() {
            entry.request = None;
        }
    }

    /// Returns whether completion changed the visible sidebar.
    fn complete(
        &mut self,
        project_id: &str,
        available: bool,
        threads: Option<Vec<ThreadInfo>>,
    ) -> bool {
        let Some(entry) = self.projects.get_mut(project_id) else { return false };
        let Some(request) = entry.request.take() else { return false };
        available && !request.superseded && entry.finish(threads) && entry.expanded
    }

    pub(super) fn remove(&mut self, project_id: &str) {
        self.projects.remove(project_id);
        if self.new_discussion_project.as_deref() == Some(project_id) {
            self.new_discussion_project = None;
        }
    }
}

impl TeamsPanel {
    pub(super) fn open_project_discussion(
        &mut self,
        project_id: String,
        thread_id: String,
        cx: &mut Context<Self>,
    ) {
        self.workspace_team_list_open = false;
        self.workspace_team_search_pending = false;
        self.pending_approval_focus = None;
        self.workspace_conversation_focus_pending = self.wide_chat;
        if self.data.project.as_ref().is_some_and(|project| project.id == project_id) {
            self.select_thread(thread_id, cx);
        } else {
            self.close_workspace_overlays(cx);
            self.terminal_route = None;
            self.reset_for_project_channel(project_id, Some(thread_id), cx);
            self.enter_team_chat();
            self.start_fetch(cx);
            cx.notify();
        }
    }

    pub(super) fn open_project_new_discussion(
        &mut self,
        project_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bound = self.data.project.as_ref().is_some_and(|project| project.id == project_id);
        if self.wide_chat {
            self.close_workspace_overlays(cx);
            self.workspace_team_list_open = false;
            self.workspace_team_search_pending = false;
            self.terminal_route = None;
        }
        if bound && !self.loading && self.can_create_discussion(&project_id) {
            self.open_new_thread_dialog(window, cx);
            cx.notify();
            return;
        }
        if !bound {
            self.reset_for_project(project_id.clone(), cx);
            self.enter_team_chat();
        }
        self.discussion_sidebar.new_discussion_project = Some(project_id);
        if !bound || !self.loading {
            self.start_fetch(cx);
        }
        cx.notify();
    }

    pub(super) fn render_new_discussion_retry(
        &self,
        cx: &mut Context<'_, Self>,
    ) -> Option<gpui::AnyElement> {
        let target = self.discussion_sidebar.new_discussion_project.as_deref()?;
        if self.can_create_discussion(target) {
            return None;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let status = if self.loading {
            Message::CommonLoading
        } else {
            Message::WorkspaceTeamsChatNewThreadRosterUnavailable
        };
        Some(h_flex()
            .px_2()
            .gap_2()
            .flex_wrap()
            .debug_selector(|| "teams-new-thread-roster-feedback".into())
            .child(div().child(language.text(status)))
            .child(Button::new("teams-new-thread-roster-retry")
                .small()
                .disabled(self.loading)
                .debug_selector(|| "teams-new-thread-roster-retry".into())
                .label(language.text(Message::CommonRetry))
                .on_click(cx.listener(|panel, _, _, cx| {
                    if !panel.loading && panel.discussion_sidebar.new_discussion_project.is_some() {
                        panel.start_fetch(cx);
                        cx.notify();
                    }
                })))
            .child(Button::new("teams-new-thread-roster-cancel")
                .small()
                .ghost()
                .label(language.text(Message::CommonCancel))
                .on_click(cx.listener(|panel, _, _, cx| {
                    panel.discussion_sidebar.new_discussion_project = None;
                    cx.notify();
                })))
            .into_any_element())
    }

    pub(super) fn update_discussion_sidebar(&mut self) -> bool {
        let project = self.data.project.as_ref();
        let sidebar = &mut self.discussion_sidebar;
        sidebar.projects.retain(|id, _| {
            project.is_some_and(|project| project.id == *id)
                || self.data.all_projects.iter().any(|project| project.id == *id)
        });
        if sidebar
            .new_discussion_project
            .as_ref()
            .is_some_and(|target| project.is_none_or(|project| project.id != *target))
        {
            sidebar.new_discussion_project = None;
        }
        let Some(project) = project else { return false };
        sidebar.bind(&project.id);
        let entry = sidebar.projects.get_mut(&project.id).unwrap();
        let failed = self.data.discussion_list_failed;
        let mut changed = entry.failed != failed;
        entry.failed = failed;
        if !failed && entry.threads.as_ref() != Some(&self.data.threads) {
            entry.threads = Some(self.data.threads.clone());
            changed = true;
        }
        changed
    }

    pub(super) fn discussion_list(&self, project: &ProjectSummary) -> DiscussionList<'_> {
        if self.data.project.as_ref().is_some_and(|bound| bound.id == project.id)
            && !self.data.threads.is_empty()
            && !self.data.discussion_list_failed
        {
            return DiscussionList::Ready(&self.data.threads);
        }
        let entry = self.discussion_sidebar.projects.get(&project.id);
        if let Some(threads) = entry.and_then(|entry| entry.threads.as_deref()) {
            return DiscussionList::Ready(threads);
        }
        if !self.online || !discussion_daemon_available(project) {
            return DiscussionList::Unavailable;
        }
        if entry.is_some_and(|entry| entry.failed) {
            return DiscussionList::Failed;
        }
        DiscussionList::Loading
    }

    pub(super) fn toggle_project_discussions(&mut self, project_id: &str, cx: &mut Context<Self>) {
        if self.discussion_sidebar.toggle(project_id) {
            self.refresh_project_discussions(project_id, cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_expanded_discussions(&mut self, cx: &mut Context<Self>) {
        if !self.wide_chat || !self.active || !self.online {
            return;
        }
        let expanded: Vec<_> = self
            .discussion_sidebar
            .projects
            .iter()
            .filter(|(_, entry)| entry.expanded && entry.request.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        for id in expanded {
            self.refresh_project_discussions(&id, cx);
        }
    }

    pub(super) fn refresh_project_discussions(&mut self, project_id: &str, cx: &mut Context<Self>) {
        if !self.active
            || !self.online
            || self.data.project.as_ref().is_some_and(|bound| bound.id == project_id)
            || !self
                .data
                .all_projects
                .iter()
                .any(|project| project.id == project_id && discussion_daemon_available(project))
        {
            return;
        }
        let Some(endpoint) = self.endpoint.clone() else { return };
        let Some(entry) = self.discussion_sidebar.projects.get_mut(project_id) else { return };
        if !entry.expanded || entry.request.is_some() {
            return;
        }
        let id = project_id.to_owned();
        let list_threads = self.discussion_sidebar.list_threads.clone();
        let task = cx.background_executor().spawn({
            let id = id.clone();
            async move {
                list_threads(endpoint, &id).map(|mut threads| {
                    threads.retain(fetch::is_discussion);
                    threads
                })
            }
        });
        entry.request = Some(DiscussionRequest {
            superseded: false,
            _task: cx.spawn(async move |panel, cx| {
                let result = task.await;
                let _ = panel.update(cx, |panel, cx| {
                    let available =
                        panel.data.all_projects.iter().any(|project| {
                            project.id == id && discussion_daemon_available(project)
                        });
                    if panel.discussion_sidebar.complete(&id, available, result.ok()) {
                        cx.notify();
                    }
                });
            }),
        });
    }
}

impl ProjectDiscussions {
    fn finish(&mut self, threads: Option<Vec<ThreadInfo>>) -> bool {
        let failed = threads.is_none();
        let mut changed = self.failed != failed;
        self.failed = failed;
        if let Some(threads) = threads
            && self.threads.as_ref() != Some(&threads)
        {
            self.threads = Some(threads);
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
#[test]
fn discussion_sidebar_late_results_respect_fold_selection_and_removal() {
    let mut sidebar = DiscussionSidebar::default();
    let requested = || DiscussionRequest { _task: Task::ready(()), superseded: false };
    let thread = ThreadInfo { id: "recent".into(), ..Default::default() };

    sidebar.expand("alpha");
    sidebar.projects.get_mut("alpha").unwrap().request = Some(requested());
    assert!(!sidebar.toggle("alpha"));
    assert!(!sidebar.complete("alpha", true, Some(vec![thread.clone()])));
    assert_eq!(sidebar.projects["alpha"].threads.as_deref(), Some(std::slice::from_ref(&thread)));
    sidebar.bind("alpha");
    assert!(!sidebar.is_expanded("alpha"), "binding preserves a manual fold");

    sidebar.expand("beta");
    sidebar.projects.get_mut("beta").unwrap().request = Some(requested());
    sidebar.bind("beta");
    assert!(!sidebar.complete("beta", true, Some(vec![thread])));
    assert!(sidebar.projects["beta"].threads.is_none());
    assert!(sidebar.projects["beta"].request.is_none());

    sidebar.projects.get_mut("beta").unwrap().request = Some(requested());
    assert!(sidebar.complete("beta", true, Some(Vec::new())));
    assert_eq!(sidebar.projects["beta"].threads.as_deref(), Some([].as_slice()));
    sidebar.projects.get_mut("beta").unwrap().request = Some(requested());
    sidebar.remove("beta");
    assert!(!sidebar.complete("beta", true, None));
    assert!(!sidebar.is_expanded("beta"));
}

pub(super) fn discussion_daemon_available(project: &ProjectSummary) -> bool {
    !matches!(project.state.as_str(), "idle" | "stopped" | "offline")
        && project.daemon.as_ref().is_none_or(|daemon| daemon.online)
}
