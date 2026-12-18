//! Main-chat member and task details.
//!
//! The main chat keeps its composer and transcript mounted while a detail is
//! open, so draft text, scroll position and input focus survive opening and
//! closing details. One local navigation stack drives both layouts: side by
//! side in the wide chat tab and an overlay over the conversation in narrow
//! layouts. Browser-style back (Alt+←, mouse back button, a driver's browser
//! back command) pops exactly one level and never leaves the current group.

use super::*;
use gpui::Focusable as _;

pub(in crate::gpui_shell::workspace) const DETAIL_KEY_CONTEXT: &str = "TeamsChatDetail";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ChatDetailView {
    Members,
    Tasks,
    Member(String),
    Task(String),
}

#[derive(Clone, Debug, Default)]
pub(super) struct ChatDetailState {
    /// Bottom of the stack is the list; the top is what the pane shows now.
    pub(super) stack: Vec<ChatDetailView>,
}

impl ChatDetailState {
    pub(super) fn is_open(&self) -> bool {
        !self.stack.is_empty()
    }

    pub(super) fn top(&self) -> Option<&ChatDetailView> {
        self.stack.last()
    }
}

impl TeamsPanel {
    /// Members or tasks that need the user's attention, shown on the title bar
    /// entries using data already in the snapshot.
    pub(super) fn chat_member_attention_count(&self) -> usize {
        let approvals = self
            .data
            .project
            .as_ref()
            .map(|project| self.pending_approvals(project).len())
            .unwrap_or(0);
        let members = self
            .data
            .members
            .iter()
            .filter(|member| member.quota_paused() || member.state == "failed")
            .count();
        approvals + members
    }

    pub(super) fn chat_task_attention_count(&self) -> usize {
        self.data.jobs.iter().filter(|job| job.state == "review").count()
    }

    /// Open a detail list from the title bar. Re-opening the same root keeps
    /// the existing navigation depth instead of collapsing it.
    pub(super) fn open_chat_detail(
        &mut self,
        root: ChatDetailView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chat_detail.stack.first() != Some(&root) {
            self.chat_detail.stack = vec![root];
        }
        self.detail_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn push_chat_detail(&mut self, view: ChatDetailView, cx: &mut Context<Self>) {
        self.chat_detail.stack.push(view);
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
        if self.chat_detail.stack.pop().is_none() {
            return false;
        }
        if self.chat_detail.stack.is_empty() {
            // Detail closed: the composer was never unmounted, so the draft
            // and transcript scroll position are intact; restore input focus.
            if let Some(input) = self.chat_input.clone() {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
        } else {
            self.detail_focus.focus(window, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn render_chat_detail(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let theme_border = theme.border;
        let theme_bg = theme.background;
        let Some(top) = self.chat_detail.top().cloned() else {
            return div().into_any_element();
        };
        let title = match &top {
            ChatDetailView::Members => format!("成员 ({})", self.data.members.len()),
            ChatDetailView::Tasks => format!("任务 ({})", self.data.jobs.len()),
            ChatDetailView::Member(id) => self
                .data
                .members
                .iter()
                .find(|member| &member.id == id)
                .map(|member| format!("{} · {}", format::member_name(member), id))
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
                panel.chat_detail.stack.clear();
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

        let body: gpui::AnyElement = match &top {
            ChatDetailView::Members => self.render_member_list(cx),
            ChatDetailView::Tasks => self.render_task_list(cx),
            ChatDetailView::Member(id) => self.render_member_detail(id, cx),
            ChatDetailView::Task(id) => self.render_task_detail(id, cx),
        };

        v_flex()
            .id("teams-chat-detail")
            .debug_selector(|| "teams-chat-detail".to_owned())
            .track_focus(&self.detail_focus)
            .key_context(DETAIL_KEY_CONTEXT)
            .on_action(cx.listener(|panel, _: &BackChatDetail, window, cx| {
                cx.stop_propagation();
                panel.navigate_chat_detail_back(window, cx);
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
            .child(div().flex_1().min_h_0().overflow_y_scrollbar().child(body))
            .into_any_element()
    }

    fn render_member_list(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let mut list = v_flex().w_full().gap_1();
        if self.data.members.is_empty() {
            list = list.child(div().text_xs().text_color(muted).child("暂无成员"));
        }
        for member in &self.data.members {
            let id = member.id.clone();
            let selector = format!("teams-detail-member-{id}");
            let station = station_state(member, &self.data.approval_config);
            let state = station_state_label(language, station);
            let job = self.job_title(member).map(|title| format!(" · {title}")).unwrap_or_default();
            list = list.child(
                Button::new(SharedString::from(selector.clone()))
                    .small()
                    .ghost()
                    .label(format!("{} · {state}{job}", format::member_name(member)))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.push_chat_detail(ChatDetailView::Member(id.clone()), cx);
                    })),
            );
        }
        list.into_any_element()
    }

    fn render_task_list(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut list = v_flex().w_full().gap_1();
        if self.data.jobs.is_empty() {
            list = list.child(div().text_xs().text_color(muted).child("暂无任务"));
        }
        for job in &self.data.jobs {
            let id = job.id.clone();
            let selector = format!("teams-detail-task-{id}");
            let title = if job.title.is_empty() { job.id.clone() } else { job.title.clone() };
            list = list.child(
                Button::new(SharedString::from(selector.clone()))
                    .small()
                    .ghost()
                    .label(format!("{title} · {}", job.state))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.push_chat_detail(ChatDetailView::Task(id.clone()), cx);
                    })),
            );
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
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.push_chat_detail(ChatDetailView::Task(job_id.clone()), cx);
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
        v_flex()
            .gap_1()
            .debug_selector(|| "teams-detail-task".to_owned())
            .child(views::detail_row("所属团队", team, muted))
            .child(self.render_job_detail(job, cx))
            .into_any_element()
    }
}
