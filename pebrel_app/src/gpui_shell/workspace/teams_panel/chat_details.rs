//! Main-chat member, task and report details.
//!
//! The drawer overlays the mounted conversation at every width.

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
    HeldMembers,
    Tasks,
    Approvals,
    RunReports,
    /// Team activity journal timeline (B12): mutually exclusive with the
    /// other drawer roots, reusing the same slot, breakpoints and Esc stack.
    Activity,
    Member(String),
    Task(String),
    Report(ChatReportRef),
}

#[derive(Default)]
pub(super) struct ChatDetailState {
    /// Bottom of the stack is the list; the top is what the pane shows now.
    pub stack: Vec<ChatDetailView>,
    pub scroll: gpui::ScrollHandle,
    pub pending: Option<pending::PendingView>,
    pub row_focus: HashMap<String, gpui::FocusHandle>,
    pub selection: usize,
    pub report_body: Option<String>,
    pub report_error: Option<String>,
    pub report_loading: bool,
    pub(super) report_task: Option<Task<()>>,
    pub(super) watchers_header_focus: Option<gpui::FocusHandle>,
    /// Stable `chat-detail` trigger handle so every close path returns focus
    /// to the top-bar button instead of the composer.
    trigger_focus: std::cell::OnceCell<gpui::FocusHandle>,
}

impl ChatDetailState {
    pub(super) fn is_open(&self) -> bool {
        !self.stack.is_empty()
    }

    pub(super) fn top(&self) -> Option<&ChatDetailView> {
        self.stack.last()
    }

    pub(super) fn trigger_focus(&self, cx: &App) -> gpui::FocusHandle {
        self.trigger_focus.get_or_init(|| cx.focus_handle()).clone()
    }

    fn preserve_trigger_from(&mut self, previous: &ChatDetailState) {
        if let Some(handle) = previous.trigger_focus.get() {
            let _ = self.trigger_focus.set(handle.clone());
        }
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
    pub(super) fn clear_chat_details(&mut self, cx: &App) {
        self.release_agent_stream(cx);
        if self.chat_detail.stack.contains(&ChatDetailView::RunReports) {
            self.reports_task = None;
            self.reports_loading = false;
        }
        self.activity.filter_open = false;
        let previous = std::mem::take(&mut self.chat_detail);
        self.chat_detail = ChatDetailState::default();
        self.chat_detail.preserve_trigger_from(&previous);
    }

    pub(super) fn show_chat_detail(&mut self, root: ChatDetailView, cx: &App) {
        if self.chat_detail.top() != Some(&root) {
            self.clear_chat_details(cx);
            let previous = std::mem::take(&mut self.chat_detail);
            self.chat_detail = ChatDetailState {
                stack: vec![root],
                ..ChatDetailState::default()
            };
            self.chat_detail.preserve_trigger_from(&previous);
        }
    }

    pub(super) fn focus_chat_detail_trigger(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat_detail.trigger_focus(cx).focus(window, cx);
    }

    pub(super) fn close_workspace_details(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_chat_details(cx);
        self.focus_chat_detail_trigger(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_workspace_details(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chat_detail.is_open() {
            self.close_workspace_details(window, cx);
        } else {
            self.open_workspace_details(window, cx);
        }
    }

    pub(super) fn open_chat_detail(
        &mut self,
        root: ChatDetailView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_chat_detail(root, cx);
        self.detail_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn open_workspace_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_chat_details(cx);
        self.push_chat_detail(ChatDetailView::Members, window, cx);
    }

    pub(super) fn push_chat_detail(
        &mut self,
        view: ChatDetailView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat_detail.pending = None;
        self.chat_detail.stack.push(view);
        self.detail_focus.focus(window, cx);
        cx.notify();
    }

    fn open_detail_row(&mut self, view: ChatDetailView, window: &mut Window, cx: &mut Context<Self>) {
        if let ChatDetailView::Member(id) = view {
            self.open_chat_member(id, window, cx);
        } else {
            self.push_chat_detail(view, window, cx);
        }
    }

    pub(super) fn open_chat_member(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.push_chat_detail(ChatDetailView::Member(id.clone()), window, cx);
        self.start_member_stream(&id, window, cx);
    }

    /// Pop one local navigation level (report → detail → list → chat).
    /// Returns false when already at the chat root so callers can leave the
    /// event to the terminal or whatever else is focused.
    pub(super) fn navigate_chat_detail_back(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.chat_detail.pending.take().is_some() {
            self.detail_focus.focus(window, cx);
            if self.current_agent_stream().is_none()
                && let Some(ChatDetailView::Member(id)) = self.chat_detail.top().cloned()
            {
                self.start_member_stream(&id, window, cx);
            }
            cx.notify();
            return true;
        }
        let Some(popped) = self.chat_detail.stack.pop() else { return false };
        if matches!(popped, ChatDetailView::Member(_)) {
            self.release_agent_stream(cx);
        }
        if matches!(popped, ChatDetailView::RunReports) {
            self.reports_task = None;
            self.reports_loading = false;
        }
        if matches!(popped, ChatDetailView::Activity) {
            self.activity.filter_open = false;
        }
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
            // Detail closed: return focus to the top-bar trigger rather than
            // stealing the composer; the draft and scroll stay intact.
            self.focus_chat_detail_trigger(window, cx);
        } else {
            let top = self.chat_detail.top().cloned().expect("non-empty stack");
            let mut focused_row = false;
            if matches!(top, ChatDetailView::Members | ChatDetailView::Tasks)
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
                if let ChatDetailView::Member(id) = top {
                    self.start_member_stream(&id, window, cx);
                }
            }
        }
        cx.notify();
        true
    }

    fn detail_rows(&self, list: &ChatDetailView) -> Vec<(String, ChatDetailView)> {
        match list {
            ChatDetailView::Members => self.data.members.iter()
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
        if !matches!(top, ChatDetailView::Members | ChatDetailView::Tasks) {
            return;
        }
        let rows = self.detail_rows(&top);
        let index = self.focused_detail_row(&rows, window).unwrap_or(self.chat_detail.selection);
        let Some((_, view)) = rows.get(index).cloned() else { return };
        self.chat_detail.selection = index;
        self.open_detail_row(view, window, cx);
    }

    fn move_chat_detail_selection(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(top) = self.chat_detail.top().cloned() else { return };
        if !matches!(top, ChatDetailView::Members | ChatDetailView::Tasks) {
            return;
        }
        let rows = self.detail_rows(&top);
        if rows.is_empty() {
            return;
        }
        let last = rows.len() - 1;
        let current = self.focused_detail_row(&rows, window).unwrap_or(self.chat_detail.selection);
        let next = if delta < 0 { current.saturating_sub(1) } else { (current + 1).min(last) };
        self.chat_detail.selection = next.min(last);
        let handle = self.chat_detail.row_focus_handle(&rows[self.chat_detail.selection].0, cx);
        handle.focus(window, cx);
        cx.notify();
    }

    fn focused_detail_row(&self, rows: &[(String, ChatDetailView)], window: &Window) -> Option<usize> {
        rows.iter().position(|(key, _)| {
            self.chat_detail.row_focus.get(key).is_some_and(|focus| focus.is_focused(window))
        })
    }

    fn detail_list_has_focus(&self, window: &Window) -> bool {
        matches!(self.chat_detail.top(), Some(ChatDetailView::Members | ChatDetailView::Tasks))
            && (self.detail_focus.is_focused(window)
                || self.chat_detail.row_focus.values().any(|focus| focus.is_focused(window)))
    }

    pub(super) fn render_chat_detail(
        &mut self,
        drawer_width: gpui::Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme();
        let theme_border = theme.border;
        let theme_bg = crate::gpui_shell::theme::teams_persistent_surface(theme.popover, 0.88, cx);
        let theme_text = theme.popover_foreground;
        let radius_lg = theme.radius_lg;
        let Some(top) = self.chat_detail.top().cloned() else {
            return div().into_any_element();
        };
        let language = crate::gpui_shell::config::ui_language(cx);
        let title = match &top {
            ChatDetailView::HeldMembers => "有暂缓投递的成员".to_owned(),
            ChatDetailView::Approvals => language.text(Message::WorkspaceTeamsPendingApprovals).to_owned(),
            ChatDetailView::RunReports => language.text(Message::WorkspaceTeamsWorkspaceReportsByRun).to_owned(),
            ChatDetailView::Activity => language.text(Message::WorkspaceTeamsActivityTitle).to_owned(),
            ChatDetailView::Members => {
                let thread = self.active_thread_id();
                self.data.threads.iter().find(|entry| entry.id == thread)
                    .map(|entry| chat::thread_display_title(language, entry, self.protocol_for_thread(&thread)))
                    .unwrap_or(thread)
            },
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
        let show_back = self.chat_detail.stack.len() > 1 || self.chat_detail.pending.is_some();
        let back = show_back.then(|| {
            Button::new("teams-detail-back")
                .xsmall()
                .ghost()
                .icon(IconName::ArrowLeft)
                .aria_label(language.text(Message::WorkspaceTeamsChatBack))
                .tooltip(language.text(Message::WorkspaceTeamsChatBack))
                .debug_selector(|| "teams-detail-back".to_owned())
                .on_click(cx.listener(|panel, _, window, cx| {
                    panel.navigate_chat_detail_back(window, cx);
                }))
        });
        let close = Button::new("teams-detail-close")
            .xsmall()
            .ghost()
            .icon(IconName::Close)
            .aria_label(language.text(Message::CommonClose))
            .tooltip(language.text(Message::CommonClose))
            .debug_selector(|| "teams-detail-close".to_owned())
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.close_workspace_details(window, cx);
            }));
        let header = h_flex()
            .w_full()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .children(back)
            .child(div().flex_1().min_w_0().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
            .child(close);
        let watcher_alert = self.render_watcher_alert_banner(cx);

        let stream_visible = matches!(top, ChatDetailView::Member(_))
            && self.chat_detail.pending.is_none()
            && self.current_agent_stream().is_some();
        let body = match &top {
            ChatDetailView::Members => vec![
                self.render_member_list(drawer_width, cx),
                self.render_group_section(cx),
                self.render_detail_team(cx),
                self.render_task_links(cx),
            ],
            ChatDetailView::Approvals => self.render_detail_approvals(window, cx),
            ChatDetailView::RunReports => vec![self.render_reports_view(cx)],
            ChatDetailView::Activity => vec![self.render_activity_timeline(cx)],
            ChatDetailView::Tasks => vec![self.render_task_list(cx)],
            ChatDetailView::HeldMembers => vec![self.render_held_members(cx)],
            ChatDetailView::Member(id) => vec![self.render_member_detail(id, cx)],
            ChatDetailView::Task(id) => vec![self.render_task_detail(id, cx)],
            ChatDetailView::Report(_) => vec![self.render_report_detail(cx)],
        };
        let (stream_header, body) = if stream_visible { (body, Vec::new()) } else { (Vec::new(), body) };
        let scroll = self.chat_detail.scroll.clone();
        let stream_header_max_h = ((window.viewport_size().height - px(160.0)) * 0.42).clamp(px(96.0), px(240.0));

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
                if panel.detail_list_has_focus(window) {
                    cx.stop_propagation();
                    panel.move_chat_detail_selection(-1, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|panel, _: &ChatDetailNext, window, cx| {
                if panel.detail_list_has_focus(window) {
                    cx.stop_propagation();
                    panel.move_chat_detail_selection(1, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|panel, _: &ChatDetailOpen, window, cx| {
                if panel.detail_list_has_focus(window) {
                    cx.stop_propagation();
                    panel.activate_chat_detail_selection(window, cx);
                } else {
                    cx.propagate();
                }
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
            .p_3()
            .rounded(radius_lg)
            .border_1()
            .border_color(theme_border)
            .bg(theme_bg)
            .text_color(theme_text)
            .shadow_sm()
            .text_sm()
            .child(header)
            .children(watcher_alert)
            .when(stream_visible, |drawer| {
                drawer
                    .child(
                        div()
                            .id("teams-detail-member-summary-scroll")
                            .w_full()
                            .min_w_0()
                            .max_h(stream_header_max_h)
                            .flex_shrink_0()
                            .overflow_y_scroll()
                            .children(stream_header),
                    )
                    .child(self.render_agent_stream(cx))
            })
            .when(!stream_visible, |drawer| drawer.child(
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
                            .gap_3()
                            .pr_2()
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
            ))
            .into_any_element()
    }

    fn detail_row(
        cx: &mut Context<Self>,
        focus: gpui::FocusHandle,
        selector: String,
        content: gpui::AnyElement,
        selected: bool,
        view: ChatDetailView,
        index: usize,
    ) -> gpui::AnyElement {
        let theme = cx.theme();
        let debug_selector = selector.clone();
        div()
            .id(SharedString::from(format!("{selector}-row")))
            .debug_selector(move || debug_selector.clone())
            .w_full()
            .min_w_0()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .cursor_pointer()
            .track_focus(&focus)
            .tab_index(0)
            .when(selected, |row| row.bg(theme.primary.opacity(0.15)))
            .role(gpui::Role::Button)
            .hover(|row| row.bg(theme.secondary))
            .active(|row| row.bg(theme.border))
            .focus(|row| row.bg(theme.primary.opacity(0.15)))
            .child(content)
            .on_click(cx.listener(move |panel, _, window, cx| {
                panel.chat_detail.selection = index;
                panel.open_detail_row(view.clone(), window, cx);
            }))
            .into_any_element()
    }

    fn render_member_list(&mut self, drawer_width: gpui::Pixels, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let hover_bg = theme.secondary;
        let selected_hover_bg = theme.list_hover;
        let selected_bg = theme.primary.opacity(0.15);
        let focus_bg = theme.primary.opacity(0.12);
        let ring = theme.ring;
        let capsule_width = if drawer_width > px(0.0) && drawer_width < px(360.0) {
            104.0
        } else {
            128.0
        };
        let members = &self.data.members;
        self.chat_detail.selection = self.chat_detail.selection.min(members.len().saturating_sub(1));
        let owner = cx.entity().downgrade();
        let heading = format!("{} · {}", language.text(Message::WorkspaceTeamsWorkspaceMembers), members.len());
        let mut list = v_flex().w_full().min_w_0().gap_1().child(
            div().text_xs().font_weight(gpui::FontWeight::MEDIUM).text_color(muted).child(heading)
        );
        if members.is_empty() {
            list = list.child(div().text_xs().text_color(muted).child("暂无成员"));
        }
        for (index, member) in members.iter().enumerate() {
            let id = &member.id;
            let member_id = id.clone();
            let key = format!("members/{id}");
            let selector = format!("teams-detail-member-{id}");
            let secondary_id = SharedString::from(format!("member-secondary-{id}"));
            let station = station_state(member, &self.data.approval_config);
            let state = format::member_status_label(language, member, &self.data.approval_config);
            let status_color = match station {
                format::StationState::Working => cx.theme().success,
                format::StationState::Pending => cx.theme().warning,
                format::StationState::Idle if format::is_approver(member) => cx.theme().success,
                format::StationState::Idle | format::StationState::OfflineOrLeave => muted,
            };
            let name = format::member_name(member);
            let title = self.job_title(member);
            let secondary = match title {
                Some(title) => Some(format!("{state} · {title}")),
                None if member.on_leave => Some(state.clone()),
                None if matches!(station, format::StationState::Working | format::StationState::Pending)
                    || (station == format::StationState::OfflineOrLeave && member.pane_id.is_some())
                    || format::is_approver(member) =>
                    Some(state.clone()),
                None => None,
            };
            let status_tip = format!("{name} · {state}");
            let name_tip = name.clone();
            let avatar = member_identity::avatar(&member_id, 20.0)
                .debug_selector(move || format!("teams-detail-member-avatar-{member_id}"));
            let status_group = h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .id(SharedString::from(format!("member-status-{id}")))
                        .size(px(7.))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(status_color)
                        .aria_label(state.clone())
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(status_tip.clone()).build(window, cx)
                        }),
                )
                .child(div().flex_shrink_0().text_color(muted).child("›"));
            let first_line = h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_1()
                .child(avatar)
                .child(
                    div()
                        .id(SharedString::from(format!("member-name-{id}")))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(name_tip.clone()).build(window, cx)
                        })
                        .child(name),
                )
                .child(status_group);
            let name_target_id = format!("{selector}-row");
            let name_focus = self.chat_detail.row_focus_handle(&key, cx);
            let row_focus = name_focus.clone();
            let view = ChatDetailView::Member(id.clone());
            let member_for_menu = member.clone();
            let name_area = div()
                .id(SharedString::from(name_target_id))
                .debug_selector(move || selector.clone())
                .flex_1()
                .min_w_0()
                .py_1()
                .rounded(theme.radius)
                .border_1()
                .border_color(gpui::transparent_black())
                .cursor_pointer()
                .track_focus(&name_focus)
                .tab_index(0)
                .role(gpui::Role::Button)
                .focus(move |style| style.border_color(ring))
                .child(first_line)
                .on_click(cx.listener(move |panel, _, window, cx| {
                    panel.chat_detail.selection = index;
                    panel.open_detail_row(view.clone(), window, cx);
                }));
            let capsule = Self::member_agent_button_sized(
                member,
                self.data.approval_config.approver_model.as_ref(),
                capsule_width,
                owner.clone(),
                cx,
            );
            let is_selected = index == self.chat_detail.selection;
            let row_selector = format!("teams-detail-member-row-{id}");
            let row_debug = row_selector.clone();
            let outer_row = v_flex()
                .id(SharedString::from(row_selector))
                .debug_selector(move || row_debug.clone())
                .track_focus(&row_focus)
                .w_full()
                .min_w_0()
                .px_2()
                .py_0p5()
                .rounded(theme.radius)
                .when(is_selected, |row| row.bg(selected_bg))
                .hover(move |row| {
                    row.bg(if is_selected { selected_hover_bg } else { hover_bg })
                })
                .in_focus(move |row| {
                    row.bg(if is_selected { selected_bg } else { focus_bg })
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |panel, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        panel.open_member_menu(member_for_menu.clone(), event.position, window, cx);
                    }),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(name_area)
                        .child(capsule),
                )
                .when_some(secondary, |row, text| {
                    let tooltip = text.clone();
                    row.child(
                        div()
                            .id(secondary_id)
                            .pl(px(24.0))
                            .pb_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                            })
                            .child(text),
                    )
                });
            list = list.child(outer_row);
        }
        list.into_any_element()
    }

    fn render_group_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let divider = theme.border;
        v_flex()
            .w_full()
            .min_w_0()
            .pt_2()
            .border_t_1()
            .border_color(divider)
            .gap_1()
            .child(div().text_xs().font_weight(gpui::FontWeight::MEDIUM).text_color(muted).child("群信息与操作"))
            .child(h_flex().w_full().flex_wrap().gap_1().child(self.render_current_group_settings(cx)))
            .into_any_element()
    }

    fn render_current_group_settings(&self, cx: &mut Context<Self>) -> Button {
        let thread = self.active_thread_id();
        let language = crate::gpui_shell::config::ui_language(cx);
        Button::new("teams-group-settings").small().outline()
            .label(language.text(Message::WorkspaceTeamsChatConfig))
            .debug_selector(|| "teams-group-settings".into())
            .disabled(!self.data.threads.iter().any(|entry| entry.id == thread))
            .on_click(cx.listener(move |panel, _, window, cx| {
                panel.open_group_dialog(thread.clone(), false, window, cx);
            }))
    }

    fn render_task_links(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let divider = theme.border;
        v_flex()
            .w_full()
            .min_w_0()
            .pt_2()
            .border_t_1()
            .border_color(divider)
            .gap_1()
            .child(div().text_xs().font_weight(gpui::FontWeight::MEDIUM).text_color(muted).child("任务与报告"))
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(Button::new("teams-detail-tasks").small().outline()
                        .label(language.text(Message::WorkspaceTeamsWorkspaceTasks))
                        .debug_selector(|| "teams-detail-tasks".into())
                        .on_click(cx.listener(|panel, _, window, cx| {
                            panel.chat_detail.selection = 0;
                            panel.push_chat_detail(ChatDetailView::Tasks, window, cx);
                        })))
                    .child(self.detail_reports_button(cx)),
            )
            .into_any_element()
    }

    fn detail_reports_button(&self, cx: &mut Context<Self>) -> Button {
        let language = crate::gpui_shell::config::ui_language(cx);
        Button::new("teams-detail-reports").small().outline()
            .label(language.text(Message::WorkspaceTeamsWorkspaceReportsByRun))
            .debug_selector(|| "teams-detail-reports".into())
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.push_chat_detail(ChatDetailView::RunReports, window, cx);
                panel.load_reports(cx);
            }))
    }

    fn render_detail_team_menu(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let team_json = self.team_json_path();
        let entity = cx.entity().downgrade();
        let open_label = language.text(Message::WorkspaceTeamsOpenTeamJson);
        let hint_label = language.text(Message::WorkspaceTeamsTeamJsonUnavailable);
        let project = self.data.project.clone();
        let online = self.online && self.endpoint.is_some();
        let busy = self.controlling.is_some() || self.hub_starting || self.disbanding.is_some() || self.ephemeral_busy();
        let menu_label = language.pick("团队管理", "Team");
        let disabled = project.is_none();

        Button::new("teams-detail-team-menu")
            .small()
            .outline()
            .label(menu_label)
            .dropdown_caret(true)
            .aria_label(menu_label)
            .tooltip(menu_label)
            .debug_selector(|| "teams-detail-team-menu".to_owned())
            .disabled(disabled)
            .dropdown_menu_with_anchor(gpui::Anchor::BottomRight, move |menu, _, _| {
                let mut menu = menu.external_link_icon(false);
                match team_json.clone() {
                    Some(path) => {
                        let entity = entity.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                div()
                                    .debug_selector(|| "teams-open-team-json".to_owned())
                                    .child(open_label)
                            })
                            .on_click(move |_, _, cx| {
                                if let Some(entity) = entity.upgrade() {
                                    let _ = entity.update(cx, |panel, cx| {
                                        panel.open_document(path.clone(), cx)
                                    });
                                }
                            }),
                        );
                    },
                    None => {
                        menu = menu
                            .item(
                                PopupMenuItem::element(move |_, _| {
                                    div()
                                        .debug_selector(|| "teams-open-team-json".to_owned())
                                        .child(open_label)
                                })
                                .disabled(true),
                            )
                            .item(
                                PopupMenuItem::element(move |_, cx| {
                                    div()
                                        .debug_selector(|| "teams-team-json-hint".to_owned())
                                        .text_xs()
                                        .text_color(cx.theme().danger)
                                        .child(hint_label)
                                })
                                .disabled(true),
                            );
                    },
                }
                if let Some(project) = project.clone() {
                    let team_name = if project.name.is_empty() { project.id.clone() } else { project.name.clone() };
                    let stopped = !project.ephemeral
                        && matches!(project.state.as_str(), "idle" | "stopped")
                        && project.daemon.as_ref().is_none_or(|daemon| !daemon.online);
                    if stopped {
                        let start_entity = entity.clone();
                        let start_label = format!("启动 {team_name}");
                        let start_pid = project.id.clone();
                        menu = menu.separator().item(
                            PopupMenuItem::element(move |_, _| {
                                div()
                                    .debug_selector(|| "teams-detail-team-start".to_owned())
                                    .child(start_label.clone())
                            })
                            .disabled(!online || busy)
                            .on_click(move |_, _, cx| {
                                if let Some(panel) = start_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        if panel.online && panel.data.project.as_ref().is_some_and(|p| p.id == start_pid) {
                                            panel.start_team(cx);
                                        }
                                    });
                                }
                            }),
                        );
                    } else if project.state == "running" && !project.ephemeral {
                        let stop_entity = entity.clone();
                        let stop_label = language.format(Message::WorkspaceTeamsWorkspaceStop, &[("team", &team_name)]);
                        let pid = project.id.clone();
                        let confirm_name = team_name.clone();
                        menu = menu.separator().item(
                            PopupMenuItem::element(move |_, _| {
                                div()
                                    .debug_selector(|| "teams-detail-team-stop".to_owned())
                                    .child(stop_label.clone())
                            })
                            .disabled(!online || busy)
                            .on_click(move |_, window, cx| {
                                if let Some(panel) = stop_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.open_stop_team_confirm_dialog(
                                            pid.clone(),
                                            confirm_name.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                    // Single disband entry: both regular and ephemeral teams go
                    // through an explicit confirmation modal naming the team.
                    let disband_entity = entity.clone();
                    let disband_label = if project.ephemeral {
                        format!("解散 {team_name}")
                    } else {
                        language.format(Message::WorkspaceTeamsDisbandTitle, &[("name", &team_name)])
                    };
                    let ephemeral = project.ephemeral;
                    let pid = project.id.clone();
                    let confirm_name = team_name.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::element(move |_, cx| {
                            div()
                                .debug_selector(|| "teams-disband-menu".to_owned())
                                .text_color(cx.theme().danger)
                                .child(disband_label.clone())
                        })
                        .disabled(!online || busy)
                        .on_click(move |_, window, cx| {
                            if let Some(panel) = disband_entity.upgrade() {
                                let _ = panel.update(cx, |panel, cx| {
                                    if ephemeral {
                                        panel.open_ephemeral_disband_confirm_dialog(
                                            pid.clone(),
                                            confirm_name.clone(),
                                            window,
                                            cx,
                                        );
                                    } else {
                                        panel.open_disband_dialog(window, cx);
                                    }
                                });
                            }
                        }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn open_stop_team_confirm_dialog(
        &mut self,
        project_id: String,
        team_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.online
            || self.controlling.is_some()
            || self.hub_starting
            || self.disbanding.is_some()
            || !self.data.project.as_ref().is_some_and(|p| p.id == project_id && p.state == "running")
        {
            return;
        }
        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        let title = format!("停止团队 · {team_name}");
        let body = format!("确定要停止团队「{team_name}」吗？运行中的成员会话将被关闭。");
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let confirm_owner = owner.clone();
            let confirm_pid = project_id.clone();
            teams_dialog(
                dialog,
                window,
                cx,
                220.0,
                &scroll,
                div()
                    .debug_selector(|| "teams-detail-team-stop-dialog".to_owned())
                    .text_sm()
                    .child(body.clone()),
            )
            .overlay_closable(true)
            .title(title.clone())
            .on_ok(|_, _, _| false)
            .footer(
                DialogFooter::new()
                    .child(div().flex_1())
                    .child(
                        Button::new("teams-detail-team-stop-cancel")
                            .debug_selector(|| "teams-detail-team-stop-cancel".to_owned())
                            .label("取消")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("teams-detail-team-stop-confirm")
                            .danger()
                            .debug_selector(|| "teams-detail-team-stop-confirm".to_owned())
                            .label("停止团队")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                if let Some(panel) = confirm_owner.upgrade() {
                                    panel.update(cx, |panel, cx| {
                                        let busy = panel.controlling.is_some()
                                            || panel.hub_starting
                                            || panel.disbanding.is_some();
                                        if panel.online
                                            && !busy
                                            && panel.data.project.as_ref().is_some_and(|p| {
                                                p.id == confirm_pid && p.state == "running"
                                            })
                                        {
                                            panel.stop_team(cx);
                                        }
                                    });
                                }
                            }),
                    ),
            )
        });
    }

    fn open_ephemeral_disband_confirm_dialog(
        &mut self,
        project_id: String,
        team_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.online
            || self.ephemeral_busy()
            || !self.data.project.as_ref().is_some_and(|p| p.id == project_id && p.ephemeral)
        {
            return;
        }
        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        let title = format!("解散临时团队 · {team_name}");
        let body = format!("确定要解散临时团队「{team_name}」吗？若解散失败，可依据提示重试。");
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let confirm_owner = owner.clone();
            let confirm_pid = project_id.clone();
            teams_dialog(
                dialog,
                window,
                cx,
                220.0,
                &scroll,
                div()
                    .debug_selector(|| "teams-ephemeral-disband-dialog".to_owned())
                    .text_sm()
                    .child(body.clone()),
            )
            .overlay_closable(true)
            .title(title.clone())
            .on_ok(|_, _, _| false)
            .footer(
                DialogFooter::new()
                    .child(div().flex_1())
                    .child(
                        Button::new("teams-ephemeral-disband-cancel")
                            .debug_selector(|| "teams-ephemeral-disband-cancel".to_owned())
                            .label("取消")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("teams-ephemeral-disband-confirm")
                            .danger()
                            .debug_selector(|| "teams-ephemeral-disband-confirm".to_owned())
                            .label("解散团队")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                if let Some(panel) = confirm_owner.upgrade() {
                                    panel.update(cx, |panel, cx| {
                                        if panel.online
                                            && !panel.ephemeral_busy()
                                            && panel.data.project.as_ref().is_some_and(|p| {
                                                p.id == confirm_pid && p.ephemeral
                                            })
                                        {
                                            panel.run_ephemeral(
                                                ephemeral::Request::Disband(confirm_pid.clone()),
                                                cx,
                                            );
                                        }
                                    });
                                }
                            }),
                    ),
            )
        });
    }

    fn render_detail_team(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let divider = theme.border;
        let disabled = self.adding_member || !self.online || self.data.daemon_offline
            || self.data.approval_config.daemon_offline;
        let team_menu = self.render_detail_team_menu(cx);
        v_flex()
            .w_full()
            .min_w_0()
            .pt_2()
            .border_t_1()
            .border_color(divider)
            .gap_2()
            .child(div().text_xs().font_weight(gpui::FontWeight::MEDIUM).text_color(muted).child("团队"))
            .child(self.render_team_status_controls(Some(team_menu), cx))
            .child(h_flex().gap_1().flex_wrap()
                .child(Button::new("teams-add-member").small().outline()
                    .debug_selector(|| "teams-add-member".into())
                    .label(language.text(Message::WorkspaceTeamsAddMember)).disabled(disabled)
                    .on_click(cx.listener(|panel, _, window, cx| panel.open_add_member_dialog(None, false, window, cx))))
                .child(Button::new("teams-adopt-pane").small().outline()
                    .debug_selector(|| "teams-adopt-pane".into())
                    .label(language.text(Message::WorkspaceTeamsAdoptPane)).disabled(disabled)
                    .on_click(cx.listener(|panel, _, window, cx| panel.open_add_member_dialog(None, true, window, cx)))))
            .child(self.render_watchers_section(cx))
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
            .child(self.detail_reports_button(cx)));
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
            let focus = self.chat_detail.row_focus_handle(&key, cx);
            list = list.child(Self::detail_row(
                cx,
                focus,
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
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let hover_bg = theme.secondary;
        let ring = theme.ring;
        let row_radius = theme.radius;
        let Some(member) = self.data.members.iter().find(|member| member.id == id).cloned()
        else {
            return div()
                .text_xs()
                .text_color(muted)
                .debug_selector(|| "teams-detail-member-missing".into())
                .child(language.text(Message::WorkspaceTeamsWorkspaceMemberMissing))
                .into_any_element();
        };
        let team = self
            .data
            .project
            .as_ref()
            .map(|project| if project.name.is_empty() { project.id.clone() } else { project.name.clone() })
            .unwrap_or_default();
        let status_label = format::member_status_label(language, &member, &self.data.approval_config);
        let mut column = v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .debug_selector(|| "teams-detail-member".to_owned())
            .child(
                h_flex().w_full().justify_start().child(
                    Self::member_agent_button(
                        &member,
                        self.data.approval_config.approver_model.as_ref(),
                        cx.entity().downgrade(),
                        cx,
                    ),
                ),
            )
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(views::detail_row(language.text(Message::WorkspaceTeamsWorkspaceMemberTeam), team, muted))
                    .child(views::detail_row(language.text(Message::WorkspaceTeamsMemberId), member.id.clone(), muted))
                    .child(views::detail_row(language.text(Message::WorkspaceTeamsMemberRole), member.role.clone(), muted))
                    .child(views::detail_row(language.text(Message::WorkspaceTeamsWorkspaceMemberStatus), status_label, muted))
                    .child(views::detail_row(
                        language.text(Message::WorkspaceTeamsWorkspaceAgentChannel),
                        format::member_channel_label(language, &member).to_owned(),
                        muted,
                    )),
            );
        if self.is_approver_id(id) || format::is_approver(&member) {
            let theme = cx.theme();
            let engine = views::approval_engine_state_label(
                language,
                &self.data.approval_config.approval_engine.state,
            );
            let mode = self.effective_approval_mode().unwrap_or("");
            let mode_label = format::approval_mode_label(language, mode);
            let model = super::settings_dialog::approver_model_capsule_label(
                self.data.approval_config.approver_model.as_ref(),
            );
            let note = language.text(Message::WorkspaceTeamsApprovalEngineNote);
            let can_settings = self.data.project.is_some();
            return column
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_1()
                        .p_2()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .debug_selector(|| "teams-detail-approver-engine".to_owned())
                        .child(div().text_xs().text_color(muted).child(note))
                        .child(views::detail_row("审批引擎", engine.to_owned(), muted))
                        .child(views::detail_row("审批模式", mode_label, muted))
                        .child(views::detail_row("审批模型", model, muted))
                        .when(can_settings, |card| {
                            card.child(
                                h_flex().w_full().justify_start().child(
                                    Button::new("teams-detail-approver-settings")
                                        .small()
                                        .outline()
                                        .label("审批设置")
                                        .debug_selector(|| {
                                            "teams-detail-approver-settings".to_owned()
                                        })
                                        .on_click(cx.listener(|panel, _, window, cx| {
                                            panel.open_team_settings_dialog(window, cx);
                                        })),
                                ),
                            )
                        }),
                )
                .into_any_element();
        }
        if let Some(actions) = self.render_member_actions(&member, cx) {
            column = column.child(actions);
        }
        if let Some(job_id) = member.current_job_id.clone() && self.chat_detail.is_open() {
            let title = self.job_title(&member).unwrap_or("").to_owned();
            let job_tip = if title.is_empty() { job_id.clone() } else { format!("{title}\n{job_id}") };
            let primary_label = if title.is_empty() { job_id.clone() } else { title };
            let id_label = job_id.clone();
            column = column.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(language.text(Message::WorkspaceTeamsCurrentJob)),
                    )
                    .child(
                        v_flex()
                            .id("teams-detail-open-job")
                            .w_full()
                            .min_w_0()
                            .px_1p5()
                            .py_1()
                            .rounded(row_radius)
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .cursor_pointer()
                            .role(gpui::Role::Button)
                            .tab_index(0)
                            .aria_label(job_tip.clone())
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(job_tip.clone()).build(window, cx)
                            })
                            .hover(move |style| style.bg(hover_bg))
                            .focus(move |style| style.border_color(ring))
                            .debug_selector(|| "teams-detail-open-job".to_owned())
                            .on_key_down({
                                let job_id = job_id.clone();
                                cx.listener(move |panel, event, window, cx| {
                                    if selectors::is_activate_key(event, false) {
                                        cx.stop_propagation();
                                        panel.release_agent_stream(cx);
                                        panel.push_chat_detail(
                                            ChatDetailView::Task(job_id.clone()),
                                            window,
                                            cx,
                                        );
                                    }
                                })
                            })
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                panel.release_agent_stream(cx);
                                panel.push_chat_detail(ChatDetailView::Task(job_id.clone()), window, cx);
                            }))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .line_clamp(2)
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(primary_label),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(id_label),
                            ),
                    ),
            );
        }
        if let Some(pane_id) = member.pane_id {
            let window_id = member.window_id;
            column = column.child(
                h_flex().w_full().justify_start().child(
                    Button::new("teams-detail-focus-pane")
                        .small()
                        .outline()
                        .label(language.text(Message::WorkspaceTeamsWorkspaceMemberLocate))
                        .debug_selector(|| "teams-detail-focus-pane".to_owned())
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.request_focus(pane_id, window_id, cx);
                        })),
                ),
            );
        }
        if self.current_agent_stream().is_none() {
            let (selector, message) = if format::member_channel(&member) == "terminal" && member.pane_id.is_some() {
                ("teams-detail-member-terminal", Message::WorkspaceTeamsWorkspaceTerminalSessionHint)
            } else {
                ("teams-detail-member-session-unavailable", Message::WorkspaceTeamsWorkspaceMemberSessionUnavailable)
            };
            column = column.child(div().text_xs().text_color(muted)
                .debug_selector(move || selector.into())
                .child(language.text(message)));
        }
        if !self.is_approver_id(id)
            && matches!(self.chat_detail.top(), Some(ChatDetailView::Member(current)) if current == id)
        {
            column = column.child(self.render_pending_section(id, cx));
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
        let thread_id = self.active_thread_id();
        let content = self.report_content_fn.clone();
        let load_target = target.clone();
        let request_project = project_id.clone();
        let task = cx.background_executor().spawn(async move {
            let path = PathBuf::from(&load_target.path);
            if path.is_file()
                && let Ok(body) = std::fs::read_to_string(&path)
            {
                return Ok(body);
            }
            (content)(&request_project, &load_target.run_id, &load_target.name)
        });
        self.chat_detail.report_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if !panel.active
                    || panel.active_thread_id() != thread_id
                    || panel.data.project.as_ref().is_none_or(|project| project.id != project_id)
                    || panel.chat_detail.top() != Some(&ChatDetailView::Report(target))
                {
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
            Some(SidebarMemberDetail { member_id: member_id.clone(), previous_segment });
        self.member_menu = None;
        self.sidebar_detail_focus.focus(window, cx);
        self.start_member_stream(&member_id, window, cx);
        cx.notify();
    }

    pub(super) fn navigate_sidebar_member_back(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(detail) = self.sidebar_member_detail.take() else { return false };
        self.release_agent_stream(cx);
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
        let theme = cx.theme().clone();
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
        let language = crate::gpui_shell::config::ui_language(cx);
        let back = Button::new("teams-sidebar-member-back")
            .xsmall()
            .ghost()
            .label("←")
            .aria_label(language.text(Message::WorkspaceTeamsAgentBack))
            .tooltip(language.text(Message::WorkspaceTeamsAgentBack))
            .debug_selector(|| "teams-sidebar-member-back".to_owned())
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.navigate_sidebar_member_back(window, cx);
            }));
        let body = div().debug_selector(|| "teams-sidebar-member-detail-body".into())
            .child(self.render_member_detail(&id, cx));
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
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .shadow_sm()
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
            .child(body)
            .when(self.current_agent_stream().is_some(), |page| page.child(self.render_agent_stream(cx)))
            .into_any_element()
    }
}
