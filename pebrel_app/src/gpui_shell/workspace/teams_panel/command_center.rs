use super::*;
use crate::teams::{InboxMessage, InboxPage};
use std::collections::{BTreeSet, HashSet};

struct CommandSnapshot {
    projects: Vec<ProjectSummary>,
    approvals: Result<Vec<Approval>, String>,
    inbox: Result<InboxPage, String>,
}

struct ReplyDraft {
    message: InboxMessage,
    input: Entity<InputState>,
}

#[derive(Default)]
pub(super) struct CommandCenter {
    pub(super) fetching: bool,
    projects: Vec<ProjectSummary>,
    approvals: Vec<Approval>,
    inbox: InboxPage,
    fetch_error: Option<String>,
    action_error: Option<String>,
    online_only: bool,
    group: Option<String>,
    expanded: HashSet<String>,
    cursor: Option<String>,
    reply: Option<ReplyDraft>,
    busy: Option<(String, String)>,
    action_task: Option<Task<()>>,
    #[cfg(all(test, feature = "gpui-test-support"))]
    pub(super) response_gate: Option<futures::channel::oneshot::Receiver<()>>,
}

impl CommandCenter {
    pub(super) fn find_approval(&self, project_id: &str, approval_id: &str) -> Option<Approval> {
        self.approvals
            .iter()
            .find(|approval| approval.project_id == project_id && approval.id == approval_id)
            .cloned()
    }

    pub(super) fn store_approval(&mut self, approval: Approval) {
        if let Some(existing) = self.approvals.iter_mut().find(|existing| {
            existing.project_id == approval.project_id && existing.id == approval.id
        }) {
            *existing = approval;
        } else {
            self.approvals.push(approval);
        }
    }

    pub(super) fn remove_approval(&mut self, project_id: &str, approval_id: &str) {
        self.approvals
            .retain(|approval| approval.project_id != project_id || approval.id != approval_id);
    }
}

fn project_online(project: &ProjectSummary) -> bool {
    project.daemon.as_ref().is_some_and(|daemon| daemon.online)
}

impl TeamsPanel {
    pub(super) fn command_center_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        div().px_2().child(
            Button::new("teams-command-center")
                .xsmall()
                .outline()
                .debug_selector(|| "teams-command-center".to_owned())
                .label(language.text(if self.command_center.is_some() && !self.wide_chat {
                    Message::WorkspaceTeamsCommandBack
                } else {
                    Message::WorkspaceTeamsCommandTitle
                }))
                .on_click(cx.listener(|panel, _, _, cx| panel.toggle_command_center(cx))),
        )
    }

    pub(super) fn compact_command_center_button(&self, cx: &mut Context<Self>) -> Button {
        let language = crate::gpui_shell::config::ui_language(cx);
        let label = language.text(Message::WorkspaceTeamsCommandTitle);
        Button::new("teams-command-center")
            .small()
            .ghost()
            .icon(IconName::PanelBottom)
            .tooltip(label)
            .aria_label(label)
            .debug_selector(|| "teams-command-center".to_owned())
            .on_click(cx.listener(|panel, _, _, cx| panel.toggle_command_center(cx)))
    }

    fn toggle_command_center(&mut self, cx: &mut Context<Self>) {
        self.create_team = None;
        self.workspace_team_list_open = false;
        self.report_preview = None;
        self.report_task = None;
        self.report_loading = None;
        if !self.close_command_center() {
            self.command_center = Some(CommandCenter::default());
        }
        self.start_fetch(cx);
        cx.notify();
    }

    pub(super) fn close_command_center(&mut self) -> bool {
        if self.command_center.take().is_none() {
            return false;
        }
        self.fetch_task = None;
        self.loading = false;
        self.loading_painted = false;
        true
    }

    pub(super) fn fetch_command_center(&mut self, cx: &mut Context<Self>) {
        let Some(center) = self.command_center.as_mut().filter(|center| !center.fetching) else {
            return;
        };
        center.fetching = true;
        self.loading = true;
        let active_endpoint = self.endpoint.clone();
        let online = center.online_only;
        let group = center.group.clone();
        let cursor = center.cursor.clone();
        #[cfg(all(test, feature = "gpui-test-support"))]
        let response_gate = center.response_gate.take();
        let request = cx.background_executor().spawn(async move {
            let endpoint = active_endpoint
                .or_else(|| crate::teams::discover_hub(crate::teams::default_home().as_deref()))
                .unwrap_or_else(|| HubEndpoint { url: fetch::FALLBACK_HUB_URL.to_owned() });
            let client = HubClient::new(endpoint.clone());
            let data = client.list_projects().map(|projects| CommandSnapshot {
                projects,
                approvals: client.list_actionable_approvals().map_err(|error| error.to_string()),
                inbox: client
                    .inbox(online, group.as_deref(), cursor.as_deref())
                    .map_err(|error| error.to_string()),
            });
            (endpoint, data)
        });
        self.fetch_task = Some(cx.spawn(async move |this, cx| {
            let (endpoint, data) = request.await;
            #[cfg(all(test, feature = "gpui-test-support"))]
            if let Some(gate) = response_gate {
                let _ = gate.await;
            }
            let _ = this.update(cx, |panel, cx| {
                let Some(center) = &mut panel.command_center else { return };
                panel.loading = false;
                panel.online = data.is_ok();
                panel.endpoint = Some(endpoint);
                center.fetching = false;
                center.fetch_error = None;
                match data {
                    Ok(data) => {
                        center.projects = data.projects;
                        match data.approvals {
                            Ok(approvals) => {
                                panel.data.workspace_approvals = approvals.clone();
                                center.approvals = approvals;
                            },
                            Err(error) => center.fetch_error = Some(error),
                        }
                        match data.inbox {
                            Ok(inbox) => center.inbox = inbox,
                            Err(error) => center.fetch_error = Some(error),
                        }
                    },
                    Err(error) => center.fetch_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
    }

    fn reload_command_inbox(&mut self, cursor: Option<String>, cx: &mut Context<Self>) {
        let Some(center) = &mut self.command_center else { return };
        center.cursor = cursor;
        center.fetching = false;
        center.inbox = InboxPage::default();
        self.fetch_task = None;
        self.fetch_command_center(cx);
        cx.notify();
    }

    fn open_command_project(&mut self, project: String, cx: &mut Context<Self>) {
        self.close_command_center();
        self.matches.clear();
        self.resolve_pending = false;
        self.segment = Segment::Overview;
        self.show_project(project, cx);
        cx.notify();
    }

    /// Jump from a reminder to its original team and channel, then reveal the
    /// channel's first unread message even when it sits outside the newest page.
    pub(super) fn open_command_channel(&mut self, message: InboxMessage, cx: &mut Context<Self>) {
        let thread_id = if message.thread_id.trim().is_empty() {
            "general".to_owned()
        } else {
            message.thread_id.trim().to_owned()
        };
        self.close_command_center();
        self.reset_for_project(message.project_id.clone(), cx);
        if self.data.project.is_some() && self.selected_thread_id != thread_id {
            self.select_channel(thread_id.clone(), cx);
        }
        self.enter_team_chat();
        self.sync_chat_feed(cx);
        self.pending_reminder_jump = Some(ReminderJump {
            project_id: message.project_id,
            thread_id,
        });
        self.start_fetch(cx);
        cx.notify();
    }

    fn open_command_reply(
        &mut self,
        message: InboxMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(center) = self.command_center.as_mut().filter(|center| center.busy.is_none())
        else {
            return;
        };
        if center.reply.as_ref().is_some_and(|draft| {
            draft.message.id == message.id && draft.message.project_id == message.project_id
        }) {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |input, cx| input.focus(window, cx));
        center.reply = Some(ReplyDraft { message, input });
        center.action_error = None;
        cx.notify();
    }

    fn command_inbox_action(
        &mut self,
        message: InboxMessage,
        text: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(endpoint) = self.endpoint.clone() else { return };
        let Some(center) = self.command_center.as_mut().filter(|center| center.busy.is_none())
        else {
            return;
        };
        let key = (message.project_id.clone(), message.id.clone());
        center.busy = Some(key.clone());
        center.action_error = None;
        let reply = text.is_some();
        let request = cx.background_executor().spawn(async move {
            let client = HubClient::new(endpoint);
            match text {
                Some(text) => client.reply_inbox(&message, &text),
                None => client.ack_inbox(&message),
            }
        });
        center.action_task = Some(cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |panel, cx| {
                let Some(center) = &mut panel.command_center else { return };
                if center.busy.as_ref() != Some(&key) {
                    return;
                }
                center.busy = None;
                match result {
                    Ok(()) => {
                        if reply {
                            center.reply = None;
                        }
                        for message in &mut center.inbox.messages {
                            if message.project_id == key.0 && message.id == key.1 {
                                message.unread = false;
                            }
                        }
                        center.fetching = false;
                        panel.fetch_task = None;
                        if panel.active {
                            panel.fetch_command_center(cx);
                        }
                    },
                    Err(error) => center.action_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn render_command_center(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let center = self.command_center.as_ref().expect("command view is open");
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let includes = |project: &ProjectSummary| {
            (!center.online_only || project_online(project))
                && (center.group.is_none() || center.group == project.group)
        };
        let mut projects: Vec<_> =
            center.projects.iter().filter(|project| includes(project)).collect();
        projects.sort_by(|left, right| {
            project_online(right)
                .cmp(&project_online(left))
                .then_with(|| left.name.cmp(&right.name))
        });
        let project_ids: HashSet<_> = projects.iter().map(|project| project.id.as_str()).collect();
        let mut approvals = v_flex()
            .gap_1()
            .child(section_title(language.text(Message::WorkspaceTeamsPendingApprovals)));
        let mut count = 0;
        for approval in center
            .approvals
            .iter()
            .filter(|approval| project_ids.contains(approval.project_id.as_str()))
        {
            count += 1;
            approvals = approvals.child(
                v_flex()
                    .id(SharedString::from(format!(
                        "command-approval-{}-{}",
                        approval.project_id, approval.id
                    )))
                    .child(self.render_approval(approval.clone(), cx)),
            );
        }
        if count == 0 {
            approvals = approvals.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsCommandNoApprovals)),
            );
        }
        let mut teams = v_flex()
            .gap_1()
            .child(section_title(language.text(Message::WorkspaceTeamsCommandTeams)));
        for project in projects {
            teams = teams.child(self.command_team_row(center, project, cx));
        }
        if project_ids.is_empty() {
            teams = teams.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsCommandNoTeams)),
            );
        }
        let filter = self.render_command_filters(center, cx).into_any_element();
        let inbox = self.render_command_inbox(center, cx).into_any_element();
        let back = Button::new("teams-command-back").small().ghost()
            .label(language.text(Message::WorkspaceTeamsCommandBack))
            .debug_selector(|| "teams-command-back".into())
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.close_command_center();
                if panel.conversation_visible() {
                    panel.workspace_conversation_focus_pending = true;
                } else {
                    panel.workspace_team_toggle_focus.focus(window, cx);
                }
                panel.start_fetch(cx);
                cx.notify();
            }));
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .debug_selector(|| "teams-command-view".to_owned())
            .child(div().px_2().child(back))
            .child(
                div().flex_1().min_h_0().overflow_y_scrollbar().child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .px_2()
                        .pb_2()
                        .child(filter)
                        .when_some(
                            center.fetch_error.as_ref().or(center.action_error.as_ref()),
                            |body, error| {
                                body.child(div().text_xs().text_color(danger).child(error.clone()))
                            },
                        )
                        .child(approvals)
                        .child(teams)
                        .child(inbox),
                ),
            )
    }

    fn render_command_filters(
        &self,
        center: &CommandCenter,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let mut controls = h_flex().gap_1().flex_wrap();
        for (online_only, id, label) in [
            (false, "command-all-teams", Message::WorkspaceTeamsCommandAllTeams),
            (true, "command-online-teams", Message::WorkspaceTeamsCommandOnlineTeams),
        ] {
            controls = controls.child(
                Button::new(id)
                    .xsmall()
                    .outline()
                    .debug_selector(move || id.to_owned())
                    .selected(center.online_only == online_only)
                    .label(language.text(label))
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        let Some(center) = &mut panel.command_center else { return };
                        center.online_only = online_only;
                        panel.reload_command_inbox(None, cx);
                    })),
            );
        }
        let mut groups = BTreeSet::new();
        groups.insert(center.group.as_deref());
        groups.extend(
            center.projects.iter().filter_map(|project| project.group.as_deref().map(Some)),
        );
        groups.insert(None);
        if groups.len() > 1 {
            let mut row = h_flex().gap_1().flex_wrap();
            for group in groups {
                let id = format!("command-group-{}", group.unwrap_or_default());
                let value = group.map(str::to_owned);
                row = row.child(
                    Button::new(SharedString::from(id.clone()))
                        .xsmall()
                        .ghost()
                        .debug_selector(move || id.clone())
                        .selected(value == center.group)
                        .label(value.clone().unwrap_or_else(|| {
                            language.text(Message::WorkspaceTeamsCommandAllGroups).to_owned()
                        }))
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            let Some(center) = &mut panel.command_center else { return };
                            center.group = value.clone();
                            panel.reload_command_inbox(None, cx);
                        })),
                );
            }
            v_flex().gap_1().child(controls).child(row)
        } else {
            v_flex().gap_1().child(controls)
        }
    }

    fn command_team_row(
        &self,
        center: &CommandCenter,
        project: &ProjectSummary,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let expanded = center.expanded.contains(&project.id);
        let id = project.id.clone();
        let detail = id.clone();
        let stats = language.format(
            Message::WorkspaceTeamsCommandStats,
            &[
                ("online", &project.members_online.to_string()),
                ("running", &project.jobs.running.to_string()),
                (
                    "queued",
                    &project
                        .jobs
                        .queued
                        .saturating_sub(project.jobs.todo)
                        .saturating_add(project.jobs.assigned)
                        .to_string(),
                ),
                ("todo", &project.jobs.todo.saturating_add(project.jobs.review).to_string()),
            ],
        );
        let toggle_id = format!("command-expand-{id}");
        let project_button = format!("command-project-{id}");
        v_flex()
            .gap_1()
            .p_2()
            .rounded_md()
            .bg(theme.secondary)
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .size(px(6.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(if project_online(project) { theme.success } else { muted }),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(project.name.clone()))
                    .when(project.alert_count > 0, |row| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(theme.danger)
                                .child(format!("● {}", project.alert_count)),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(toggle_id.clone()))
                            .xsmall()
                            .ghost()
                            .debug_selector(move || toggle_id.clone())
                            .label(language.text(if expanded {
                                Message::WorkspaceTeamsCollapse
                            } else {
                                Message::WorkspaceTeamsExpand
                            }))
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                let Some(center) = &mut panel.command_center else { return };
                                if !center.expanded.remove(&id) {
                                    center.expanded.insert(id.clone());
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(project_button.clone()))
                            .xsmall()
                            .ghost()
                            .debug_selector(move || project_button.clone())
                            .label(language.text(Message::WorkspaceTeamsCommandDetails))
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.open_command_project(detail.clone(), cx)
                            })),
                    ),
            )
            .child(div().text_xs().text_color(muted).child(stats))
            .when(expanded, |row| {
                if project.running_jobs.is_empty() {
                    row.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(language.text(Message::WorkspaceTeamsCommandNoJobs)),
                    )
                } else {
                    row.children(project.running_jobs.iter().map(|job| {
                        let debug = format!("command-running-job-{}", job.id);
                        div()
                            .text_xs()
                            .debug_selector(move || debug.clone())
                            .child(job.title.clone())
                    }))
                }
            })
    }

    fn render_command_inbox(
        &self,
        center: &CommandCenter,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let secondary = cx.theme().secondary;
        let foreground = cx.theme().foreground;
        let mut inbox = v_flex()
            .gap_1()
            .child(section_title(language.text(Message::WorkspaceTeamsCommandInbox)));
        if !center.inbox.unavailable_projects.is_empty() {
            inbox = inbox.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsCommandInboxPartial)),
            );
        }
        if center.inbox.messages.is_empty() {
            inbox = inbox.child(div().text_xs().text_color(muted).child(language.text(
                if center.fetching {
                    Message::CommonLoading
                } else {
                    Message::WorkspaceTeamsCommandNoMessages
                },
            )));
        }
        for message in &center.inbox.messages {
            let key = format!("{}-{}", message.project_id, message.id);
            let actions_disabled = center.busy.is_some()
                || !self.online
                || !center
                    .projects
                    .iter()
                    .any(|project| project.id == message.project_id && project_online(project));
            let reply = message.clone();
            let ack = message.clone();
            let jump = message.clone();
            let reply_id = format!("command-reply-{key}");
            let ack_id = format!("command-ack-{key}");
            let open_id = format!("command-open-{key}");
            let mut row = v_flex()
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(secondary)
                .child(
                    div()
                        .text_xs()
                        .text_color(if message.unread { foreground } else { muted })
                        .child(format!(
                            "[{}] {} · {}",
                            message.project_name,
                            participant_label(language, &self.data.members, &message.from_id),
                            short_time(&message.created_at),
                        )),
                )
                .child(div().text_xs().child(message.body.clone()))
                .child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .child(
                            Button::new(SharedString::from(open_id.clone()))
                                .xsmall()
                                .ghost()
                                .debug_selector(move || open_id.clone())
                                .label("前往频道")
                                .on_click(cx.listener(move |panel, _, _, cx| {
                                    panel.open_command_channel(jump.clone(), cx)
                                })),
                        )
                        .when(message.unread, |buttons| {
                            buttons.child(
                                Button::new(SharedString::from(ack_id.clone()))
                                    .xsmall()
                                    .ghost()
                                    .debug_selector(move || ack_id.clone())
                                    .disabled(actions_disabled)
                                    .label(language.text(Message::WorkspaceTeamsCommandRead))
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.command_inbox_action(ack.clone(), None, cx)
                                    })),
                            )
                        })
                        .child(
                            Button::new(SharedString::from(reply_id.clone()))
                                .xsmall()
                                .ghost()
                                .debug_selector(move || reply_id.clone())
                                .disabled(actions_disabled)
                                .label(language.text(Message::WorkspaceTeamsCommandReply))
                                .on_click(cx.listener(move |panel, _, window, cx| {
                                    panel.open_command_reply(reply.clone(), window, cx)
                                })),
                        ),
                );
            if let Some(draft) = center.reply.as_ref().filter(|draft| {
                draft.message.id == message.id && draft.message.project_id == message.project_id
            }) {
                let original = draft.message.clone();
                let input = draft.input.clone();
                row = row.child(Input::new(&draft.input).disabled(actions_disabled)).child(
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new("command-send-reply")
                                .xsmall()
                                .primary()
                                .debug_selector(|| "command-send-reply".to_owned())
                                .disabled(actions_disabled)
                                .label(language.text(Message::WorkspaceTeamsCommandSend))
                                .on_click(cx.listener(move |panel, _, _, cx| {
                                    let body = input.read(cx).value();
                                    if !body.trim().is_empty() {
                                        panel.command_inbox_action(
                                            original.clone(),
                                            Some(body.to_string()),
                                            cx,
                                        );
                                    }
                                })),
                        )
                        .child(
                            Button::new("command-cancel-reply")
                                .xsmall()
                                .ghost()
                                .disabled(center.busy.is_some())
                                .label(language.text(Message::CommonCancel))
                                .on_click(cx.listener(|panel, _, _, cx| {
                                    if let Some(center) = &mut panel.command_center {
                                        center.reply = None;
                                    }
                                    cx.notify();
                                })),
                        ),
                );
            }
            inbox = inbox.child(row);
        }
        let mut pages = h_flex().gap_1();
        if center.cursor.is_some() {
            pages = pages.child(
                Button::new("command-inbox-first")
                    .xsmall()
                    .ghost()
                    .label(language.text(Message::WorkspaceTeamsCommandLatest))
                    .on_click(cx.listener(|panel, _, _, cx| panel.reload_command_inbox(None, cx))),
            );
        }
        if let Some(cursor) = center.inbox.next_cursor.clone() {
            pages = pages.child(
                Button::new("command-inbox-next")
                    .xsmall()
                    .ghost()
                    .label(language.text(Message::WorkspaceTeamsCommandOlder))
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.reload_command_inbox(Some(cursor.clone()), cx)
                    })),
            );
        }
        inbox.child(pages)
    }
}

fn section_title(title: &str) -> gpui::Div {
    div().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).child(title.to_owned())
}
