//! Main-chat member, task and report details.
//!
//! The main chat keeps its composer and transcript mounted while a detail is
//! open, so draft text, scroll position and input focus survive opening and
//! closing details. One local navigation stack drives both layouts: side by
//! side in the wide chat tab and an overlay over the conversation in narrow
//! layouts. Browser-style back (Alt+←, mouse back button, the native Windows
//! browser-back hook) pops exactly one level and never leaves the current
//! group. Lists support arrow navigation and restore the row focus on return.

use super::*;
use std::collections::HashMap;

pub(in crate::gpui_shell::workspace) const DETAIL_KEY_CONTEXT: &str = "TeamsChatDetail";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChatReportRef {
    pub job_id: String,
    pub run_id: String,
    pub name: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ChatDetailView {
    Members,
    Group,
    Team,
    Tasks,
    Approvals,
    RunReports,
    Member(String),
    Task(String),
    Report(ChatReportRef),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DetailPage {
    #[default]
    Group,
    Team,
    Tasks,
}

impl DetailPage {
    fn view(self) -> ChatDetailView {
        match self {
            Self::Group => ChatDetailView::Group,
            Self::Team => ChatDetailView::Team,
            Self::Tasks => ChatDetailView::Tasks,
        }
    }
}

#[derive(Default)]
pub(super) struct ChatDetailState {
    /// Bottom of the stack is the list; the top is what the pane shows now.
    pub stack: Vec<ChatDetailView>,
    pub(super) page: DetailPage,
    /// Shared by every detail level so switching wide/narrow keeps position.
    pub scroll: gpui::ScrollHandle,
    pub row_focus: HashMap<String, gpui::FocusHandle>,
    pub selection: usize,
    pub report_body: Option<String>,
    pub report_error: Option<String>,
    pub report_loading: bool,
    pub(super) report_task: Option<Task<()>>,
}

impl ChatDetailState {
    pub(super) fn is_open(&self) -> bool {
        !self.stack.is_empty()
    }

    pub(super) fn top(&self) -> Option<&ChatDetailView> {
        self.stack.last()
    }

    fn row_focus_handle(&mut self, key: &str, cx: &App) -> gpui::FocusHandle {
        self.row_focus.entry(key.to_owned()).or_insert_with(|| cx.focus_handle()).clone()
    }
}

fn detail_row_key(view: &ChatDetailView) -> Option<String> {
    match view {
        ChatDetailView::Member(id) => Some(format!("members/{id}")),
        ChatDetailView::Task(id) => Some(format!("tasks/{id}")),
        _ => None,
    }
}

impl TeamsPanel {
    pub(super) fn show_chat_detail(&mut self, root: ChatDetailView) {
        if self.chat_detail.top() != Some(&root) {
            self.chat_detail = ChatDetailState {
                stack: vec![root],
                page: self.chat_detail.page,
                ..ChatDetailState::default()
            };
        }
    }

    pub(super) fn open_chat_detail(
        &mut self,
        root: ChatDetailView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_chat_detail(root);
        self.detail_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn open_workspace_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_chat_detail(self.chat_detail.page.view(), window, cx);
    }

    pub(super) fn push_chat_detail(
        &mut self,
        view: ChatDetailView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat_detail.stack.push(view);
        self.detail_focus.focus(window, cx);
        cx.notify();
    }

    /// Pop one local navigation level (report → detail → list → chat).
    /// Returns false when already at the chat root so callers can leave the
    /// event to the terminal or whatever else is focused.
    pub(super) fn navigate_chat_detail_back(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(popped) = self.chat_detail.stack.pop() else { return false };
        if self.chat_detail.report_body.is_some()
            || self.chat_detail.report_error.is_some()
            || self.chat_detail.report_loading
        {
            self.chat_detail.report_body = None;
            self.chat_detail.report_error = None;
            self.chat_detail.report_loading = false;
            self.chat_detail.report_task = None;
        }
        if self.chat_detail.stack.is_empty() {
            // Detail closed: the composer was never unmounted, so the draft
            // and transcript scroll position are intact; restore input focus.
            if let Some(input) = self.chat_input.clone() {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
        } else {
            let top = self.chat_detail.top().cloned().expect("non-empty stack");
            let mut focused_row = false;
            if matches!(top, ChatDetailView::Members | ChatDetailView::Group | ChatDetailView::Tasks)
                && let Some(key) = detail_row_key(&popped)
            {
                let rows = self.detail_rows(&top);
                if let Some(index) = rows.iter().position(|(row_key, _)| row_key == &key) {
                    self.chat_detail.selection = index;
                }
                let handle = self.chat_detail.row_focus_handle(&key, cx);
                handle.focus(window, cx);
                focused_row = true;
            }
            if !focused_row {
                self.detail_focus.focus(window, cx);
            }
        }
        cx.notify();
        true
    }

    fn detail_rows(&self, list: &ChatDetailView) -> Vec<(String, ChatDetailView)> {
        match list {
            ChatDetailView::Members | ChatDetailView::Group => self
                .data
                .members
                .iter()
                .filter(|member| list != &ChatDetailView::Group || self.is_group_participant(&member.id))
                .map(|member| {
                    (format!("members/{}", member.id), ChatDetailView::Member(member.id.clone()))
                })
                .collect(),
            ChatDetailView::Tasks => self
                .data
                .jobs
                .iter()
                .map(|job| (format!("tasks/{}", job.id), ChatDetailView::Task(job.id.clone())))
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(super) fn activate_chat_detail_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(top) = self.chat_detail.top().cloned() else { return };
        if !matches!(top, ChatDetailView::Members | ChatDetailView::Group | ChatDetailView::Tasks) {
            return;
        }
        let rows = self.detail_rows(&top);
        let Some((_, view)) = rows.get(self.chat_detail.selection).cloned() else { return };
        self.push_chat_detail(view, window, cx);
    }

    fn move_chat_detail_selection(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(top) = self.chat_detail.top().cloned() else { return };
        if !matches!(top, ChatDetailView::Members | ChatDetailView::Group | ChatDetailView::Tasks) {
            return;
        }
        let rows = self.detail_rows(&top);
        if rows.is_empty() {
            return;
        }
        let last = rows.len() - 1;
        let next = if delta < 0 {
            self.chat_detail.selection.saturating_sub(1)
        } else {
            (self.chat_detail.selection + 1).min(last)
        };
        self.chat_detail.selection = next.min(last);
        let handle = self.chat_detail.row_focus_handle(&rows[self.chat_detail.selection].0, cx);
        handle.focus(window, cx);
        cx.notify();
    }

    pub(super) fn render_chat_detail(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let theme_border = theme.border;
        let theme_bg = theme.background;
        let Some(top) = self.chat_detail.top().cloned() else {
            return div().into_any_element();
        };
        let language = crate::gpui_shell::config::ui_language(cx);
        let title = match &top {
            ChatDetailView::Group => language.text(Message::WorkspaceTeamsWorkspaceGroup).to_owned(),
            ChatDetailView::Team => language.text(Message::WorkspaceTeamsWorkspaceTeam).to_owned(),
            ChatDetailView::Approvals => language.text(Message::WorkspaceTeamsPendingApprovals).to_owned(),
            ChatDetailView::RunReports => language.text(Message::WorkspaceTeamsWorkspaceReportsByRun).to_owned(),
            ChatDetailView::Members => format!("成员 ({})", self.data.members.len()),
            ChatDetailView::Tasks => format!("任务 ({})", self.data.jobs.len()),
            ChatDetailView::Member(id) => self
                .data
                .members
                .iter()
                .find(|member| &member.id == id)
                .map(format::member_name)
                .unwrap_or_else(|| id.clone()),
            ChatDetailView::Task(id) => self
                .data
                .jobs
                .iter()
                .find(|job| &job.id == id)
                .map(|job| {
                    if job.title.is_empty() {
                        job.id.clone()
                    } else {
                        format!("{} · {}", job.id, job.title)
                    }
                })
                .unwrap_or_else(|| id.clone()),
            ChatDetailView::Report(report) => format!("报告 · {}", report.name),
        };
        let back = Button::new("teams-detail-back")
            .xsmall()
            .ghost()
            .label("←")
            .tooltip("返回上一级")
            .debug_selector(|| "teams-detail-back".to_owned())
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.navigate_chat_detail_back(window, cx);
            }));
        let close = Button::new("teams-detail-close")
            .xsmall()
            .ghost()
            .label("×")
            .tooltip("关闭详情")
            .debug_selector(|| "teams-detail-close".to_owned())
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.chat_detail = ChatDetailState {
                    page: panel.chat_detail.page,
                    ..Default::default()
                };
                if let Some(input) = panel.chat_input.clone() {
                    input.update(cx, |state, cx| state.focus(window, cx));
                }
                cx.notify();
            }));
        let header = h_flex()
            .w_full()
            .items_center()
            .gap_1()
            .child(back)
            .child(div().flex_1().min_w_0().truncate().font_weight(gpui::FontWeight::MEDIUM).child(title))
            .child(close);

        let body = match &top {
            ChatDetailView::Members => vec![self.render_member_list(&top, cx)],
            ChatDetailView::Group => vec![self.render_detail_group(cx)],
            ChatDetailView::Team => vec![self.render_detail_team(cx)],
            ChatDetailView::Approvals => self.render_detail_approvals(window, cx),
            ChatDetailView::RunReports => vec![self.render_reports_view(cx)],
            ChatDetailView::Tasks => vec![self.render_task_list(cx)],
            ChatDetailView::Member(id) => vec![self.render_member_detail(id, cx)],
            ChatDetailView::Task(id) => vec![self.render_task_detail(id, cx)],
            ChatDetailView::Report(_) => vec![self.render_report_detail(cx)],
        };
        let scroll = self.chat_detail.scroll.clone();

        v_flex()
            .id("teams-chat-detail")
            .debug_selector(|| "teams-chat-detail".to_owned())
            .track_focus(&self.detail_focus)
            .key_context(DETAIL_KEY_CONTEXT)
            .on_action(cx.listener(|panel, _: &BackChatDetail, window, cx| {
                cx.stop_propagation();
                panel.navigate_chat_detail_back(window, cx);
            }))
            .on_action(cx.listener(|panel, _: &ChatDetailPrevious, window, cx| {
                cx.stop_propagation();
                panel.move_chat_detail_selection(-1, window, cx);
            }))
            .on_action(cx.listener(|panel, _: &ChatDetailNext, window, cx| {
                cx.stop_propagation();
                panel.move_chat_detail_selection(1, window, cx);
            }))
            .on_action(cx.listener(|panel, _: &ChatDetailOpen, window, cx| {
                cx.stop_propagation();
                panel.activate_chat_detail_selection(window, cx);
            }))
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(|panel, _, window, cx| {
                    cx.stop_propagation();
                    panel.navigate_chat_detail_back(window, cx);
                }),
            )
            .size_full()
            .min_h_0()
            .gap_2()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(theme_border)
            .bg(theme_bg)
            .text_sm()
            .child(header)
            .when(self.chat_detail.stack.first().is_some_and(|root| matches!(root,
                ChatDetailView::Group | ChatDetailView::Team | ChatDetailView::Tasks)),
                |drawer| drawer.child(self.render_detail_tabs(cx)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("teams-chat-detail-scroll")
                            .size_full()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .children(body),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .bottom_0()
                            .w(px(12.0))
                            .child(gpui_component::scroll::Scrollbar::vertical(&scroll)),
                    ),
            )
            .into_any_element()
    }

    fn detail_row(
        &mut self,
        cx: &mut Context<Self>,
        key: String,
        selector: String,
        content: gpui::AnyElement,
        selected: bool,
        view: ChatDetailView,
        index: usize,
    ) -> gpui::AnyElement {
        let theme = cx.theme();
        let focus = self.chat_detail.row_focus_handle(&key, cx);
        let debug_selector = selector.clone();
        div()
            .id(SharedString::from(format!("{selector}-row")))
            .debug_selector(move || debug_selector.clone())
            .w_full()
            .min_w_0()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .track_focus(&focus)
            .tab_index(0)
            .when(selected, |row| row.bg(theme.primary.opacity(0.15)))
            .hover(|row| row.bg(theme.secondary))
            .child(content)
            .on_click(cx.listener(move |panel, _, window, cx| {
                panel.chat_detail.selection = index;
                panel.push_chat_detail(view.clone(), window, cx);
            }))
            .into_any_element()
    }

    fn render_member_list(&mut self, root: &ChatDetailView, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let rows = self.detail_rows(root);
        if self.chat_detail.selection >= rows.len() {
            self.chat_detail.selection = rows.len().saturating_sub(1);
        }
        let mut list = v_flex().w_full().gap_1();
        if rows.is_empty() {
            list = list.child(div().text_xs().text_color(muted).child("暂无成员"));
        }
        let members = self.data.members.clone();
        for (index, (key, view)) in rows.into_iter().enumerate() {
            let ChatDetailView::Member(id) = &view else { continue };
            let Some(member) = members.iter().find(|member| &member.id == id) else { continue };
            let member_id = id.clone();
            let selector = format!("teams-detail-member-{id}");
            let secondary_id = SharedString::from(format!("member-secondary-{id}"));
            let station = station_state(member, &self.data.approval_config);
            let state = station_state_label(language, station);
            let status_color = match station {
                format::StationState::Working => cx.theme().success,
                format::StationState::Pending => cx.theme().warning,
                format::StationState::Idle | format::StationState::OfflineOrLeave => muted,
            };
            let name = format::member_name(member);
            let title = self.job_title(member);
            let secondary = match title {
                Some(title) => Some(format!("{state} · {title}")),
                None if member.on_leave => Some("休假中".to_owned()),
                None if matches!(station, format::StationState::Working | format::StationState::Pending)
                    || (station == format::StationState::OfflineOrLeave && member.pane_id.is_some()) =>
                    Some(state.to_owned()),
                None => None,
            };
            let status_tip = format!("{name} · {state}");
            let avatar = member_identity::avatar(&member_id, 20.0)
                .debug_selector(move || format!("teams-detail-member-avatar-{member_id}"));
            let first_line = h_flex().w_full().min_w_0().gap_1().items_center()
                .child(avatar)
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(div().id("member-status").size(px(7.)).rounded_full().flex_shrink_0()
                    .bg(status_color)
                    .aria_label(state)
                    .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(status_tip.clone()).build(window, cx)));
            let row = self.detail_row(cx, key, selector, first_line.into_any_element(),
                index == self.chat_detail.selection, view, index);
            let editor = self.member_agent_button(member, cx);
            list = list.child(v_flex().w_full().min_w_0()
                .child(h_flex().gap_1().w_full().min_w_0()
                    .child(div().flex_1().min_w_0().child(row)).child(editor))
                .when_some(secondary, |row, text| {
                    let tooltip = text.clone();
                    row.child(div().id(secondary_id).pl_8().min_w_0().truncate().text_xs()
                        .text_color(muted)
                        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx))
                        .child(text))
                }));
        }
        list.into_any_element()
    }

    fn render_detail_tabs(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let mut tabs = h_flex().gap_1();
        for (page, id, label) in [
            (DetailPage::Group, "teams-detail-group-tab", Message::WorkspaceTeamsWorkspaceGroup),
            (DetailPage::Team, "teams-detail-team-tab", Message::WorkspaceTeamsWorkspaceTeam),
            (DetailPage::Tasks, "teams-detail-tasks-tab", Message::WorkspaceTeamsWorkspaceTasks),
        ] {
            tabs = tabs.child(selectors::selectable_chip(id, self.chat_detail.page == page)
                .label(language.text(label)).debug_selector(move || id.to_owned())
                .on_click(cx.listener(move |panel, _, window, cx| {
                    panel.chat_detail.page = page;
                    panel.open_workspace_details(window, cx);
                })));
        }
        tabs.into_any_element()
    }

    fn is_group_participant(&self, member: &str) -> bool {
        let thread = self.active_thread_id();
        if let Some(protocol) = self.protocol_for_thread(&thread) {
            return protocol.participants.contains_key(member);
        }
        self.data.threads.iter().find(|entry| entry.id == thread)
            .is_none_or(|entry| entry.members.is_empty() || entry.members.iter().any(|id| id == member))
    }

    fn render_detail_group(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let thread = self.active_thread_id();
        let language = crate::gpui_shell::config::ui_language(cx);
        v_flex().gap_2()
            .child(Button::new("teams-group-settings").small().outline()
                .label(language.text(Message::WorkspaceTeamsChatConfig))
                .debug_selector(|| "teams-group-settings".into())
                .disabled(!self.data.threads.iter().any(|entry| entry.id == thread))
                .on_click(cx.listener(move |panel, _, window, cx| {
                    panel.open_group_dialog(thread.clone(), false, window, cx);
                })))
            .child(self.render_member_list(&ChatDetailView::Group, cx))
            .into_any_element()
    }

    fn render_detail_team(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let disabled = self.adding_member || !self.online || self.data.daemon_offline
            || self.data.approval_config.daemon_offline;
        v_flex().gap_2()
            .child(self.render_overview_status_bar(cx))
            .child(h_flex().gap_1().flex_wrap()
                .children(self.data.project.as_ref().and_then(|project| self.workspace_team_control(project, cx)))
                .child(self.render_more_menu(cx)))
            .child(h_flex().gap_1().flex_wrap()
                .child(Button::new("teams-add-member").small().ghost()
                    .debug_selector(|| "teams-add-member".into())
                    .label(language.text(Message::WorkspaceTeamsAddMember)).disabled(disabled)
                    .on_click(cx.listener(|panel, _, window, cx| panel.open_add_member_dialog(None, false, window, cx))))
                .child(Button::new("teams-adopt-pane").small().ghost()
                    .debug_selector(|| "teams-adopt-pane".into())
                    .label(language.text(Message::WorkspaceTeamsAdoptPane)).disabled(disabled)
                    .on_click(cx.listener(|panel, _, window, cx| panel.open_add_member_dialog(None, true, window, cx)))))
            .into_any_element()
    }

    fn render_detail_approvals(&self, window: &Window, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let approvals = self.data.project.as_ref().map(|project| self.pending_approvals(project)).unwrap_or_default();
        if approvals.is_empty() {
            let language = crate::gpui_shell::config::ui_language(cx);
            return vec![div().child(language.text(Message::WorkspaceTeamsWorkspaceApprovalEmpty)).into_any_element()];
        }
        // Reserve the title, metadata, and two button rows on a narrow card.
        let viewport = self.chat_detail.scroll.bounds().size.height;
        let available = if viewport > px(0.) { viewport } else { window.viewport_size().height - px(142.) };
        let command_height = (available - px(132.)).clamp(px(0.), px(180.));
        approvals.into_iter().enumerate().map(|(index, approval)| {
            self.render_approval_card(approval, Some((index, command_height)), cx)
        }).collect()
    }

    fn render_task_list(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let muted = cx.theme().muted_foreground;
        let rows = self.detail_rows(&ChatDetailView::Tasks);
        if self.chat_detail.selection >= rows.len() {
            self.chat_detail.selection = rows.len().saturating_sub(1);
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let mut list = v_flex().w_full().gap_1().child(h_flex().gap_1().flex_wrap()
            .child(Button::new("teams-detail-board").small().ghost()
                .label(language.text(Message::WorkspaceTeamsOpenTaskBoard))
                .debug_selector(|| "teams-detail-board".into())
                .on_click(cx.listener(|panel, _, _, cx| {
                    if let Some(project) = panel.data.project.clone() { panel.open_task_board(&project, cx); }
                })))
            .child(Button::new("teams-detail-reports").small().ghost()
                .label(language.text(Message::WorkspaceTeamsWorkspaceReportsByRun))
                .debug_selector(|| "teams-detail-reports".into())
                .on_click(cx.listener(|panel, _, window, cx| {
                    panel.push_chat_detail(ChatDetailView::RunReports, window, cx);
                    panel.load_reports(cx);
                }))));
        if rows.is_empty() {
            list = list.child(div().text_xs().text_color(muted).child("暂无任务"));
        }
        let jobs = self.data.jobs.clone();
        for (index, (key, view)) in rows.into_iter().enumerate() {
            let ChatDetailView::Task(id) = &view else { continue };
            let Some(job) = jobs.iter().find(|job| &job.id == id) else { continue };
            let selector = format!("teams-detail-task-{id}");
            let title = if job.title.is_empty() { job.id.clone() } else { job.title.clone() };
            let label = format!("{title} · {}", job.state);
            list = list.child(self.detail_row(
                cx,
                key,
                selector,
                div().w_full().min_w_0().truncate().child(label).into_any_element(),
                index == self.chat_detail.selection,
                view,
                index,
            ));
        }
        list.into_any_element()
    }

    fn render_member_detail(&self, id: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let Some(member) = self.data.members.iter().find(|member| member.id == id).cloned()
        else {
            return div().text_xs().text_color(muted).child("成员已不在当前团队").into_any_element();
        };
        let team = self
            .data
            .project
            .as_ref()
            .map(|project| if project.name.is_empty() { project.id.clone() } else { project.name.clone() })
            .unwrap_or_default();
        let station = station_state(&member, &self.data.approval_config);
        let mut column = v_flex()
            .gap_1()
            .debug_selector(|| "teams-detail-member".to_owned())
            .child(views::detail_row("所属团队", team, muted))
            .child(views::detail_row("成员 ID", member.id.clone(), muted))
            .child(views::detail_row("角色", member.role.clone(), muted))
            .child(views::detail_row("状态", station_state_label(language, station).to_owned(), muted))
            .child(views::detail_row(
                "通道",
                format::member_channel_label(language, &member).to_owned(),
                muted,
            ));
        if let Some(job_id) = member.current_job_id.clone() {
            let title = self.job_title(&member).unwrap_or("").to_owned();
            column = column.child(
                Button::new("teams-detail-open-job")
                    .small()
                    .ghost()
                    .label(if title.is_empty() {
                        format!("当前任务 {job_id}")
                    } else {
                        format!("当前任务 {job_id} · {title}")
                    })
                    .debug_selector(|| "teams-detail-open-job".to_owned())
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.push_chat_detail(
                            ChatDetailView::Task(job_id.clone()),
                            window,
                            cx,
                        );
                    })),
            );
        }
        if let Some(pane_id) = member.pane_id {
            let window_id = member.window_id;
            column = column.child(
                Button::new("teams-detail-focus-pane")
                    .small()
                    .ghost()
                    .label("定位终端窗格")
                    .debug_selector(|| "teams-detail-focus-pane".to_owned())
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.request_focus(pane_id, window_id, cx);
                    })),
            );
        }
        column.into_any_element()
    }

    fn render_task_detail(&self, id: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let muted = cx.theme().muted_foreground;
        let Some(job) = self.data.jobs.iter().find(|job| job.id == id) else {
            return div().text_xs().text_color(muted).child("任务已不在当前团队").into_any_element();
        };
        let team = self
            .data
            .project
            .as_ref()
            .map(|project| if project.name.is_empty() { project.id.clone() } else { project.name.clone() })
            .unwrap_or_default();
        let report_job = job.id.clone();
        let has_report = job.report_path.as_deref().is_some_and(|path| !path.trim().is_empty());
        v_flex()
            .gap_1()
            .debug_selector(|| "teams-detail-task".to_owned())
            .child(views::detail_row("所属团队", team, muted))
            .when(has_report, |column| {
                column.child(
                    Button::new(SharedString::from(format!("teams-detail-open-report-{id}")))
                        .small()
                        .ghost()
                        .label("查看报告")
                        .debug_selector({
                            let job_id = report_job.clone();
                            move || format!("teams-detail-open-report-{job_id}")
                        })
                        .on_click(cx.listener(move |panel, _, window, cx| {
                            panel.open_chat_report_for_job(&report_job, window, cx);
                        })),
                )
            })
            .child(self.render_job_detail(job, cx))
            .into_any_element()
    }

    pub(super) fn open_chat_report_for_job(
        &mut self,
        job_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(job) = self.data.jobs.iter().find(|job| job.id == job_id).cloned() else {
            return;
        };
        let Some(path) = job
            .report_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
        else {
            return;
        };
        let name = Path::new(&path)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or(&path)
            .to_owned();
        let run_id = if !job.run_id.trim().is_empty() {
            job.run_id.clone()
        } else {
            Path::new(&path)
                .components()
                .collect::<Vec<_>>()
                .windows(2)
                .find_map(|parts| {
                    (parts[0].as_os_str() == "runs")
                        .then(|| parts[1].as_os_str().to_string_lossy().into_owned())
                })
                .unwrap_or_default()
        };
        let target = ChatReportRef { job_id: job.id.clone(), run_id, name, path };
        self.chat_detail.report_body = None;
        self.chat_detail.report_error = None;
        self.chat_detail.report_loading = true;
        self.chat_detail.scroll.set_offset(gpui::point(px(0.), px(0.)));
        self.chat_detail.stack.push(ChatDetailView::Report(target.clone()));
        self.detail_focus.focus(window, cx);
        self.start_chat_report_load(target, cx);
        cx.notify();
    }

    pub(super) fn start_chat_report_load(&mut self, target: ChatReportRef, cx: &mut Context<Self>) {
        let project_id = self
            .data
            .project
            .as_ref()
            .map(|project| project.id.clone())
            .unwrap_or_default();
        let content = self.report_content_fn.clone();
        let load_target = target.clone();
        let task = cx.background_executor().spawn(async move {
            let path = PathBuf::from(&load_target.path);
            if path.is_file()
                && let Ok(body) = std::fs::read_to_string(&path)
            {
                return Ok(body);
            }
            (content)(&project_id, &load_target.run_id, &load_target.name)
        });
        self.chat_detail.report_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.chat_detail.top() != Some(&ChatDetailView::Report(target)) {
                    return;
                }
                panel.chat_detail.report_loading = false;
                match result {
                    Ok(body) => {
                        panel.chat_detail.report_body = Some(body);
                        panel.chat_detail.report_error = None;
                    },
                    Err(error) => {
                        panel.chat_detail.report_body = None;
                        panel.chat_detail.report_error = Some(error);
                    },
                }
                cx.notify();
            });
        }));
    }

    fn render_report_detail(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let team = self
            .data
            .project
            .as_ref()
            .map(|project| if project.name.is_empty() { project.id.clone() } else { project.name.clone() })
            .unwrap_or_default();
        let Some(ChatDetailView::Report(report)) = self.chat_detail.top() else {
            return div().into_any_element();
        };
        let mut column = v_flex()
            .gap_1()
            .debug_selector(|| "teams-detail-report".to_owned())
            .child(views::detail_row("所属团队", team, muted))
            .child(views::detail_row("任务", report.job_id.clone(), muted));
        if self.chat_detail.report_loading {
            column = column.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .debug_selector(|| "teams-detail-report-loading".to_owned())
                    .child(language.pick("正在加载报告…", "Loading report…")),
            );
        }
        if let Some(error) = &self.chat_detail.report_error {
            column = column.child(
                div()
                    .text_xs()
                    .text_color(theme.danger)
                    .debug_selector(|| "teams-detail-report-error".to_owned())
                    .child(error.clone()),
            );
        }
        let body = self.chat_detail.report_body.clone().unwrap_or_default();
        let mut lines = v_flex()
            .w_full()
            .gap_1()
            .debug_selector(|| "teams-detail-report-body".to_owned());
        for line in body.lines() {
            lines = lines.child(
                div()
                    .text_xs()
                    .font_family(mono.clone())
                    .child(line.to_owned()),
            );
        }
        column.child(lines).into_any_element()
    }

    /// Right-sidebar member detail (Overview). Its own entry/exit stack keeps
    /// the team view underneath and restores the member row focus on back.
    pub(super) fn open_sidebar_member_detail(
        &mut self,
        member_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_segment = self.segment;
        self.sidebar_member_detail =
            Some(SidebarMemberDetail { member_id, previous_segment });
        self.member_menu = None;
        self.sidebar_detail_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn navigate_sidebar_member_back(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(detail) = self.sidebar_member_detail.take() else { return false };
        self.segment = detail.previous_segment;
        let handle = {
            let mut map = self.member_row_focus.borrow_mut();
            map.entry(detail.member_id.clone())
                .or_insert_with(|| cx.focus_handle())
                .clone()
        };
        handle.focus(window, cx);
        cx.notify();
        true
    }

    pub(super) fn member_row_focus(
        &self,
        member_id: &str,
        cx: &Context<Self>,
    ) -> gpui::FocusHandle {
        let mut map = self.member_row_focus.borrow_mut();
        map.entry(member_id.to_owned()).or_insert_with(|| cx.focus_handle()).clone()
    }

    pub(super) fn render_sidebar_member_detail(
        &mut self,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let Some(detail) = self.sidebar_member_detail.as_ref() else {
            return div().into_any_element();
        };
        let id = detail.member_id.clone();
        let name = self
            .data
            .members
            .iter()
            .find(|member| member.id == id)
            .map(format::member_name)
            .unwrap_or_else(|| id.clone());
        let back = Button::new("teams-sidebar-member-back")
            .xsmall()
            .ghost()
            .label("←")
            .tooltip("返回团队视图")
            .debug_selector(|| "teams-sidebar-member-back".to_owned())
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.navigate_sidebar_member_back(window, cx);
            }));
        let body = match self.data.members.iter().find(|member| member.id == id).cloned() {
            Some(member) => {
                let team = self
                    .data
                    .project
                    .as_ref()
                    .map(|project| {
                        if project.name.is_empty() { project.id.clone() } else { project.name.clone() }
                    })
                    .unwrap_or_default();
                let station = station_state(&member, &self.data.approval_config);
                let job = self
                    .job_title(&member)
                    .map(str::to_owned)
                    .or_else(|| member.current_job_id.clone())
                    .unwrap_or_else(|| "暂无任务".to_owned());
                let pane_id = member.pane_id;
                let window_id = member.window_id;
                let member_id = member.id.clone();
                v_flex()
                    .gap_1()
                    .debug_selector(|| "teams-sidebar-member-detail-body".to_owned())
                    .child(views::detail_row("所属团队", team, muted))
                    .child(views::detail_row("成员 ID", member.id.clone(), muted))
                    .child(views::detail_row("角色", member.role.clone(), muted))
                    .child(views::detail_row(
                        "状态",
                        station_state_label(language, station).to_owned(),
                        muted,
                    ))
                    .child(views::detail_row(
                        "通道",
                        format::member_channel_label(language, &member).to_owned(),
                        muted,
                    ))
                    .child(views::detail_row("当前任务", job, muted))
                    .when(format::member_channel(&member) != "terminal", |column| {
                        column.child(
                            Button::new("teams-sidebar-member-output")
                                .small()
                                .ghost()
                                .label("进入内部消息 / 查看输出")
                                .debug_selector(|| "teams-sidebar-member-output".to_owned())
                                .on_click(cx.listener(move |panel, _, window, cx| {
                                    panel.member_menu = None;
                                    panel.open_agent_stream(member_id.clone(), pane_id, window, cx);
                                })),
                        )
                    })
                    .when_some(pane_id, |column, pane_id| {
                        column.child(
                            Button::new("teams-sidebar-member-focus-pane")
                                .small()
                                .ghost()
                                .label("定位终端窗格")
                                .debug_selector(|| "teams-sidebar-member-focus-pane".to_owned())
                                .on_click(cx.listener(move |panel, _, _, cx| {
                                    panel.member_menu = None;
                                    panel.request_focus(pane_id, window_id, cx);
                                })),
                        )
                    })
                    .into_any_element()
            },
            None => div().text_xs().text_color(muted).child("成员已不在当前团队").into_any_element(),
        };
        v_flex()
            .id("teams-sidebar-member-detail")
            .debug_selector(|| "teams-sidebar-member-detail".to_owned())
            .track_focus(&self.sidebar_detail_focus)
            .key_context(DETAIL_KEY_CONTEXT)
            .on_action(cx.listener(|panel, _: &BackChatDetail, window, cx| {
                cx.stop_propagation();
                panel.navigate_sidebar_member_back(window, cx);
            }))
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(|panel, _, window, cx| {
                    cx.stop_propagation();
                    panel.navigate_sidebar_member_back(window, cx);
                }),
            )
            .size_full()
            .min_h_0()
            .gap_2()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .text_sm()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_1()
                    .child(back)
                    .when_some(
                        self.data.members.iter().find(|member| member.id == id),
                        |row, member| {
                            let member_id = member.id.clone();
                            row.child(member_identity::avatar(&member.id, 24.0).debug_selector(
                                move || format!("teams-sidebar-member-avatar-{member_id}"),
                            ))
                        },
                    )
                    .child(div().flex_1().min_w_0().truncate().font_weight(gpui::FontWeight::MEDIUM).child(name)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(body),
            )
            .into_any_element()
    }
}
