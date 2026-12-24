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
        self.workspace_team_list_open = false;
        let (notice, projects) = if !outcome.online {
            (Message::WorkspaceTeamsTerminalOffline, Vec::new())
        } else if let Ok(snapshot) = outcome.snapshot {
            if let Some(project) = snapshot.project {
                self.open_workspace_project(project, cx);
                return;
            }
            if snapshot.ambiguous_projects.is_empty() {
                (Message::WorkspaceTeamsTerminalUnresolved, Vec::new())
            } else {
                let projects = snapshot
                    .all_projects
                    .into_iter()
                    .filter(|project| snapshot.ambiguous_projects.contains(&project.id))
                    .collect();
                (Message::WorkspaceTeamsMultiRepoHint, projects)
            }
        } else {
            (Message::WorkspaceTeamsTerminalUnavailable, Vec::new())
        };
        self.close_workspace_overlays(cx);
        self.terminal_route = Some(TerminalRoute { notice, projects });
        cx.notify();
    }

    fn open_workspace_project(&mut self, project: ProjectSummary, cx: &mut Context<Self>) {
        let id = project.id.clone();
        if !self.data.all_projects.iter().any(|project| project.id == id) {
            self.data.all_projects.push(project);
        }
        self.close_workspace_overlays(cx);
        self.switch_project(id, cx);
    }

    pub(in crate::gpui_shell::workspace) fn open_workspace_approvals(
        &mut self,
        project_id: String,
        cx: &mut Context<Self>,
    ) {
        self.close_workspace_overlays(cx);
        self.workspace_team_list_open = false;
        self.terminal_route = None;
        let switching = self.data.project.as_ref().is_none_or(|project| project.id != project_id);
        if switching {
            self.show_project(project_id.clone(), cx);
        }
        self.project_picker_open = false;
        if self.wide_chat {
            self.pending_approval_focus = Some(project_id);
            self.enter_team_chat();
            if !switching {
                self.show_chat_detail(chat_details::ChatDetailView::Approvals, cx);
            }
        } else {
            self.segment = Segment::Overview;
        }
        self.approvals_expanded = true;
        cx.notify();
    }

    pub(super) fn conversation_visible(&self) -> bool {
        !self.project_picker_open
            && self.data.project.is_some()
            && self.command_center.is_none()
            && self.create_team.is_none()
            && (!self.wide_chat || self.online)
            && (self.wide_chat || self.segment == Segment::Messages)
            && self.report_preview.is_none()
            && (self.wide_chat || self.in_conversation)
    }

    pub(super) fn apply_workspace_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_component::{Root, WindowExt as _};

        if self.loading || (window.root::<Root>().flatten().is_some() && window.has_active_dialog(cx)) {
            return;
        }
        if self.discussion_sidebar.new_discussion_project.as_deref().is_some_and(|target| {
            !self.creating_thread && self.can_create_discussion(target)
        }) {
            cx.defer_in(window, |panel, window, cx| {
                if !panel.loading && !panel.creating_thread
                    && panel.discussion_sidebar.new_discussion_project.as_deref()
                        .is_some_and(|target| panel.can_create_discussion(target))
                {
                    panel.discussion_sidebar.new_discussion_project = None;
                    panel.workspace_conversation_focus_pending = false;
                    panel.open_new_thread_dialog(window, cx);
                }
            });
            return;
        }
        if self.pending_approval_focus.as_ref().is_some_and(|target| {
            self.data.project.as_ref().is_some_and(|project| &project.id == target)
        }) {
            self.pending_approval_focus = None;
            self.workspace_conversation_focus_pending = false;
            self.open_chat_detail(chat_details::ChatDetailView::Approvals, window, cx);
        } else if std::mem::take(&mut self.workspace_conversation_focus_pending) {
            if self.chat_detail.is_open() {
                self.detail_focus.focus(window, cx);
            } else if let Some(input) = &self.chat_input {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
        }
    }

    /// Clear views that can cover explicit workspace navigation and route feedback.
    pub(super) fn close_workspace_overlays(&mut self, cx: &App) {
        self.close_command_center();
        self.discussion_sidebar.new_discussion_project = None;
        self.pending_approval_focus = None;
        self.release_agent_stream(cx);
        self.sidebar_member_detail = None;
        if let Some(index) = self.chat_detail.stack.iter().position(|view| matches!(view, chat_details::ChatDetailView::Member(_))) {
            self.chat_detail.stack.truncate(index);
        }
        self.create_team = None;
        self.close_report_preview();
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

    pub(super) fn stash_channel_view(&mut self, cx: &App) {
        self.release_agent_stream(cx);
        if !self.wide_chat {
            self.clear_chat_details(cx);
            return;
        }
        let Some(project) = &self.data.project else { return };
        let key = (project.id.clone(), self.active_thread_id());
        self.chat_detail.pending = None;
        self.chat_detail.report_task = None;
        if self.chat_detail.stack.contains(&chat_details::ChatDetailView::RunReports) {
            self.reports_task = None;
            self.reports_loading = false;
        }
        if let Some(index) = self.chat_detail.stack.iter().position(|view| matches!(
            view, chat_details::ChatDetailView::Member(_) | chat_details::ChatDetailView::RunReports
        )) {
            self.chat_detail.stack.truncate(index);
        }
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
        self.chat_anchor_live = None;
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
        self.chat_anchor_live = None;
        self.chat_jump_visible = false;
        self.chat_unseen_count = 0;
    }
}

#[cfg(all(test, feature = "gpui-test-support"))]
mod tests {
    use super::*;
    use crate::gpui_shell::workspace::{
        NebulaWorkspace, pane_header::native_tests::open_split_fixture,
    };
    use crate::teams::ThreadInfo;
    use gpui::{TestAppContext, VisualTestContext};

    fn draw_workspace(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn open_terminal_route_fixture(
        cx: &mut TestAppContext,
        root: &Path,
        terminal_online: bool,
    ) -> (Entity<NebulaWorkspace>, Entity<TeamsPanel>, VisualTestContext) {
        let (workspace, mut cx, _) =
            open_split_fixture(cx, pebrel_settings::TabsPositionName::Top, root);
        cx.simulate_resize(gpui::size(px(1200.), px(900.)));
        let panel = cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                let panel = workspace.ensure_teams_panel(window, cx);
                let project = ProjectSummary {
                    id: "alpha".into(),
                    name: "Alpha".into(),
                    root: root.display().to_string(),
                    ..Default::default()
                };
                panel.update(cx, |panel, cx| {
                    panel.fetch = Arc::new(move |query| {
                        if query.resolve && !terminal_online {
                            return TeamsFetchResult::default();
                        }
                        let thread = query.thread_id.unwrap_or_else(|| "general".to_owned());
                        TeamsFetchResult {
                            endpoint: Some(HubEndpoint { url: "http://127.0.0.1:0".into() }),
                            online: true,
                            snapshot: Ok(TeamsSnapshot {
                                project: Some(project.clone()),
                                all_projects: vec![project.clone()],
                                members: vec![Member {
                                    id: "member".into(),
                                    channel: Some("acp".into()),
                                    state: "idle".into(),
                                    ..Default::default()
                                }],
                                threads: vec![ThreadInfo {
                                    id: "review".into(),
                                    ..Default::default()
                                }],
                                thread_messages: (1..=35)
                                    .map(|seq| TeamMessage {
                                        seq,
                                        id: format!("message-{seq}"),
                                        thread_id: thread.clone(),
                                        from_id: "pm".into(),
                                        to_id: "all".into(),
                                        kind: "chat".into(),
                                        body: format!("Message {seq}"),
                                        ..Default::default()
                                    })
                                    .collect(),
                                active_thread_id: Some(thread),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }
                    });
                    panel.refresh(cx);
                });
                workspace.open_chat_tab(window, cx);
                panel
            })
        });
        draw_workspace(&mut cx);
        (workspace, panel, cx)
    }

    fn reopen_from_terminal(workspace: &Entity<NebulaWorkspace>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.activate_tab(0, window, cx);
                assert!(!workspace.chat_in_main());
            })
        });
        draw_workspace(cx);
        cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                let origin = workspace.tabs[0].focused_view().unwrap().entity_id();
                workspace.open_terminal_team(origin, window, cx);
            })
        });
        draw_workspace(cx);
        assert!(workspace.read_with(cx, |workspace, _| workspace.chat_in_main()));
    }

    #[gpui::test]
    fn terminal_team_reopens_same_conversation_from_member_stream(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (workspace, panel, mut cx) = open_terminal_route_fixture(cx, root.path(), true);
        panel.update(&mut cx, |panel, cx| panel.select_thread("review".into(), cx));
        draw_workspace(&mut cx);
        let input = cx.debug_bounds("teams-chat-input").unwrap();
        cx.simulate_click(input.center(), gpui::Modifiers::default());
        cx.simulate_input("review draft");
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                assert!(panel.chat_scroll.max_offset().y > px(132.));
                panel.chat_scroll.set_offset(gpui::point(px(0.), px(-132.)));
                panel.show_chat_detail(chat_details::ChatDetailView::Members, cx);
                panel.open_chat_member("member".into(), window, cx);
            })
        });
        draw_workspace(&mut cx);
        assert!(cx.debug_bounds("teams-agent-reset").is_some());
        assert!(cx.debug_bounds("teams-chat-input").is_some());

        reopen_from_terminal(&workspace, &mut cx);
        assert!(cx.debug_bounds("teams-agent-reset").is_none());
        assert!(cx.debug_bounds("teams-chat-input").is_some());
        assert!(cx.debug_bounds("teams-chat-detail").is_some());
        panel.update(&mut cx, |panel, cx| {
            assert_eq!(panel.selected_project.as_deref(), Some("alpha"));
            assert_eq!(panel.selected_thread_id, "review");
            assert_eq!(panel.current_draft_text(cx), "review draft");
            assert_eq!(panel.chat_scroll.offset().y, px(-132.));
            assert_eq!(panel.chat_detail.top(), Some(&chat_details::ChatDetailView::Members));
        });
    }

    #[gpui::test]
    fn terminal_team_feedback_is_visible_from_member_stream_and_local_preview(
        cx: &mut TestAppContext,
    ) {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("report.md"), "# Local report").unwrap();
        let (workspace, panel, mut cx) = open_terminal_route_fixture(cx, root.path(), false);
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.show_chat_detail(chat_details::ChatDetailView::Members, cx);
                panel.open_chat_member("member".into(), window, cx);
            })
        });
        draw_workspace(&mut cx);
        assert!(cx.debug_bounds("teams-agent-reset").is_some());

        reopen_from_terminal(&workspace, &mut cx);
        assert!(cx.debug_bounds("teams-terminal-route").is_some());
        assert!(cx.debug_bounds("teams-agent-reset").is_none());

        panel.update(&mut cx, |panel, cx| panel.open_chat_path("report.md", cx));
        draw_workspace(&mut cx);
        assert!(cx.debug_bounds("teams-report-preview").is_some());
        assert!(cx.debug_bounds("teams-terminal-route").is_none());

        reopen_from_terminal(&workspace, &mut cx);
        assert!(cx.debug_bounds("teams-terminal-route").is_some());
        assert!(cx.debug_bounds("teams-report-preview").is_none());
        panel.read_with(&cx, |panel, _| {
            assert_eq!(panel.selected_project.as_deref(), Some("alpha"));
            assert_eq!(
                panel.terminal_route.as_ref().unwrap().notice,
                Message::WorkspaceTeamsTerminalOffline
            );
        });
    }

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
