//! Conversation state and explicit navigation for the workspace Teams tab.

use super::*;
use crate::i18n::Message;

pub(super) struct ChannelView {
    scroll: gpui::ScrollHandle,
    tail: Option<String>,
    at_tail: bool,
    anchor: Option<u64>,
    detail: chat_details::ChatDetailState,
}

pub(super) struct TerminalRoute {
    notice: Message,
    projects: Vec<ProjectSummary>,
}

impl TeamsPanel {
    pub(in crate::gpui_shell::workspace) fn workspace_context_is_current(
        &self,
        (pane, cwd, group): &(Option<i64>, Option<PathBuf>, Option<String>),
    ) -> bool {
        self.active
            && self.active_pane_id == *pane
            && self.cwd == *cwd
            && self.active_group == *group
    }

    pub(in crate::gpui_shell::workspace) fn activate_workspace_chat(
        &mut self,
        (pane, cwd, group): (Option<i64>, Option<PathBuf>, Option<String>),
        cx: &mut Context<Self>,
    ) {
        // Team creation and start can target the last terminal. Chat queries
        // carry only a selected project and channel.
        self.active_pane_id = pane;
        self.cwd = cwd;
        self.active_group = group;
        if !self.active {
            self.set_active(true, self.cwd.clone(), cx);
        }
    }

    pub(in crate::gpui_shell::workspace) fn workspace_approvals(&self) -> &[Approval] {
        if self.online { &self.data.workspace_approvals } else { &[] }
    }

    pub(in crate::gpui_shell::workspace) fn next_workspace_approval(&self) -> Option<&Approval> {
        self.workspace_approvals().iter().max_by(|a, b| {
            (&a.created_at, &a.project_id, &a.id).cmp(&(&b.created_at, &b.project_id, &b.id))
        })
    }

    pub(in crate::gpui_shell::workspace) fn show_terminal_route(
        &mut self,
        outcome: TeamsFetchResult,
        cx: &mut Context<Self>,
    ) {
        let notice = if !outcome.online {
            Message::WorkspaceTeamsTerminalOffline
        } else if let Ok(snapshot) = outcome.snapshot {
            if let Some(project) = snapshot.project {
                self.open_workspace_project(project, cx);
                return;
            }
            if !snapshot.ambiguous_projects.is_empty() {
                let projects = snapshot
                    .all_projects
                    .into_iter()
                    .filter(|project| snapshot.ambiguous_projects.contains(&project.id))
                    .collect();
                self.terminal_route =
                    Some(TerminalRoute { notice: Message::WorkspaceTeamsMultiRepoHint, projects });
                cx.notify();
                return;
            }
            Message::WorkspaceTeamsTerminalUnresolved
        } else {
            Message::WorkspaceTeamsTerminalUnavailable
        };
        self.terminal_route = Some(TerminalRoute { notice, projects: Vec::new() });
        cx.notify();
    }

    fn open_workspace_project(&mut self, project: ProjectSummary, cx: &mut Context<Self>) {
        let id = project.id.clone();
        if !self.data.all_projects.iter().any(|project| project.id == id) {
            self.data.all_projects.push(project);
        }
        self.close_command_center();
        self.switch_project(id, cx);
    }

    pub(in crate::gpui_shell::workspace) fn open_workspace_approvals(
        &mut self,
        project_id: String,
        cx: &mut Context<Self>,
    ) {
        self.close_command_center();
        self.terminal_route = None;
        self.agent_stream = None;
        self.create_team = None;
        self.report_preview = None;
        self.local_preview = None;
        self.preview_media = None;
        self.report_task = None;
        if self.data.project.as_ref().is_none_or(|project| project.id != project_id) {
            self.show_project(project_id, cx);
        }
        self.project_picker_open = false;
        self.segment = Segment::Overview;
        self.approvals_expanded = true;
        cx.notify();
    }

    pub(super) fn render_terminal_route(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let route = self.terminal_route.as_ref()?;
        let language = crate::gpui_shell::config::ui_language(cx);
        let mut row = h_flex()
            .flex_wrap()
            .gap_2()
            .px_2()
            .debug_selector(|| "teams-terminal-route".to_owned())
            .child(language.text(route.notice));
        for project in &route.projects {
            let target = project.clone();
            row = row.child(
                Button::new(SharedString::from(format!("teams-open-{}", target.id)))
                    .small()
                    .label(target.name.clone())
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.open_workspace_project(target.clone(), cx);
                    })),
            );
        }
        Some(
            row.child(
                Button::new("dismiss-terminal-route")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Close)
                    .aria_label(language.text(Message::CommonClose))
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.terminal_route = None;
                        cx.notify();
                    })),
            )
            .into_any_element(),
        )
    }

    pub(super) fn stash_channel_view(&mut self) {
        if !self.wide_chat {
            return;
        }
        let Some(project) = &self.data.project else { return };
        let key = (project.id.clone(), self.active_thread_id());
        self.chat_detail.report_task = None;
        let at_tail = self.pending_chat_bottom
            || self.chat_scroll.max_offset().y + self.chat_scroll.offset().y <= px(0.);
        self.channel_views.insert(
            key,
            ChannelView {
                scroll: std::mem::take(&mut self.chat_scroll),
                tail: self.rendered_chat_tail.take(),
                at_tail,
                anchor: self.chat_anchor_rowid.take(),
                detail: std::mem::take(&mut self.chat_detail),
            },
        );
        self.chat_feed_dirty = true;
    }

    pub(super) fn restore_channel_view(&mut self, cx: &mut Context<Self>) {
        if !self.wide_chat {
            return;
        }
        let saved = self.data.project.as_ref().and_then(|project| {
            self.channel_views.remove(&(project.id.clone(), self.selected_thread_id.clone()))
        });
        if let Some(saved) = saved {
            self.chat_scroll = saved.scroll;
            self.rendered_chat_tail = saved.tail;
            self.chat_at_tail = saved.at_tail;
            self.pending_chat_bottom = saved.at_tail && saved.anchor.is_none();
            self.chat_anchor_rowid = saved.anchor;
            self.chat_detail = saved.detail;
        } else {
            self.chat_scroll = gpui::ScrollHandle::new();
            self.rendered_chat_tail = None;
            self.chat_at_tail = false;
            self.pending_chat_bottom = true;
            self.chat_anchor_rowid = None;
            self.chat_detail = Default::default();
        }
        if self.chat_detail.report_loading
            && let Some(chat_details::ChatDetailView::Report(target)) =
                self.chat_detail.top().cloned()
        {
            self.start_chat_report_load(target, cx);
        }
        self.chat_feed = None;
        self.chat_feed_dirty = true;
    }
}

#[cfg(all(test, feature = "gpui-test-support"))]
mod tests {
    use super::*;
    use crate::teams::ThreadInfo;

    #[gpui::test]
    fn restores_channel_view_by_project_and_thread(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let panel = cx.new(TeamsPanel::new);
            panel.update(cx, |panel, cx| {
                let projects = ["alpha", "beta"]
                    .map(|id| ProjectSummary { id: id.into(), ..Default::default() });
                panel.wide_chat = true;
                panel.online = true;
                panel.fetch = Arc::new(|_| Default::default());
                panel.data.all_projects = projects.to_vec();
                panel.data.project = Some(projects[0].clone());
                panel.data.threads = vec![ThreadInfo { id: "review".into(), ..Default::default() }];
                panel.selected_thread_id = "review".into();
                panel.pending_draft_restore = Some("alpha draft".into());
                panel.chat_scroll.set_offset(gpui::point(px(0.), px(-132.)));
                panel.chat_detail.stack.push(chat_details::ChatDetailView::Tasks);

                panel.select_thread("general".into(), cx);
                assert!(panel.chat_detail.stack.is_empty());
                panel.pending_draft_restore = Some("alpha general draft".into());
                panel.select_thread("review".into(), cx);
                assert_eq!(panel.current_draft_text(cx), "alpha draft");
                assert_eq!(panel.chat_scroll.offset().y, px(-132.));

                panel.reset_for_project("beta".into(), cx);
                panel.data.threads = vec![ThreadInfo { id: "review".into(), ..Default::default() }];
                panel.select_thread("review".into(), cx);
                assert!(panel.current_draft_text(cx).is_empty());
                assert!(panel.chat_detail.stack.is_empty());
                panel.pending_draft_restore = Some("beta draft".into());

                panel.reset_for_project("alpha".into(), cx);
                assert_eq!(panel.selected_thread_id, "review");
                assert_eq!(panel.current_draft_text(cx), "alpha draft");
                assert_eq!(panel.chat_scroll.offset().y, px(-132.));
                assert_eq!(panel.chat_detail.top(), Some(&chat_details::ChatDetailView::Tasks));
            });
        });
    }
}
