//! On-demand member delivery projection. Its task is owned by the detail page.
use super::chat_details::ChatDetailView;
use super::*;
use crate::teams::{HeldMember, HubError, PendingAction, PendingPage, PendingTarget};
use fetch::spawn_polish_request;

#[derive(Default)]
pub(super) struct PendingView {
    page: Option<PendingPage>,
    expanded: Option<String>,
    error: Option<String>,
    notice: Option<String>,
    task: Option<Task<()>>,
}

impl TeamsPanel {
    pub(super) fn is_approver_id(&self, id: &str) -> bool {
        id == "approver"
            || self.data.members.iter().any(|member| member.id == id && format::is_approver(member))
    }

    fn visible_held_members(&self) -> Vec<&HeldMember> {
        self.data
            .pending_held
            .members
            .iter()
            .filter(|held| !self.is_approver_id(&held.member_id))
            .collect()
    }

    pub(super) fn pending_held_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        let total: u64 = self.visible_held_members().into_iter().map(|item| item.held_total).sum();
        (total > 0).then(|| {
            Button::new("teams-held-entry")
                .small()
                .ghost()
                .label(format!("暂缓投递 ({total})"))
                .debug_selector(|| "teams-held-entry".into())
                .on_click(cx.listener(|panel, _, window, cx| {
                    panel.open_chat_detail(ChatDetailView::HeldMembers, window, cx);
                }))
        })
    }

    pub(super) fn render_held_members(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let visible = self.visible_held_members();
        let empty = visible.is_empty();
        let mut list = v_flex().w_full().gap_1();
        for held in visible {
            let id = held.member_id.clone();
            let name = self
                .data
                .members
                .iter()
                .find(|member| member.id == id)
                .map(format::member_name)
                .unwrap_or_else(|| id.clone());
            list = list.child(
                Button::new(SharedString::from(format!("teams-held-member-{id}")))
                    .outline()
                    .debug_selector({
                        let id = id.clone();
                        move || format!("teams-held-member-{id}")
                    })
                    .label(format!("{name} ({})", held.held_total))
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        if panel.is_approver_id(&id) {
                            return;
                        }
                        panel.push_chat_detail(ChatDetailView::Member(id.clone()), window, cx);
                        panel.open_pending(&id, cx);
                    })),
            );
        }
        list.when(empty, |list| list.child("当前没有暂缓投递"))
            .into_any_element()
    }

    fn open_pending(&mut self, member: &str, cx: &mut Context<Self>) {
        if self.is_approver_id(member) {
            self.chat_detail.pending = None;
            return;
        }
        self.chat_detail.pending = Some(PendingView::default());
        self.load_pending(member, None, cx);
    }

    fn pending_target(&self, member: &str) -> Option<(u64, String)> {
        if self.is_approver_id(member) {
            return None;
        }
        if !matches!(self.chat_detail.top(), Some(ChatDetailView::Member(id)) if id == member) {
            return None;
        }
        Some((self.generation, self.data.project.as_ref()?.id.clone()))
    }

    fn load_pending(&mut self, member: &str, cursor: Option<String>, cx: &mut Context<Self>) {
        let Some((generation, project)) = self.pending_target(member) else { return };
        let Some(view) = self.chat_detail.pending.as_mut() else { return };
        if view.task.is_some() {
            return;
        }
        view.error = None;
        let member = member.to_owned();
        let lookup = member.clone();
        let request_project = project.clone();
        let previous_batch = cursor.as_ref().and(view.page.as_ref()).map(|page| page.batch_version);
        let endpoint = self.endpoint.clone();
        let request = spawn_polish_request(cx, move || {
            let client = endpoint
                .map(crate::teams::HubClient::new)
                .unwrap_or_else(fetch::default_hub_client);
            client.pending_messages(&request_project, &lookup, cursor.as_deref())
        });
        view.task = Some(cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.pending_target(&member) != Some((generation, project)) {
                    return;
                }
                let Some(view) = panel.chat_detail.pending.as_mut() else { return };
                view.task = None;
                match result {
                    Ok(mut page) if page.member_id == member => {
                        if previous_batch.is_some_and(|batch| batch != page.batch_version) {
                            panel.reload_pending_batch(&member, cx);
                            return;
                        }
                        if previous_batch.is_some()
                            && let Some(previous) = view.page.as_mut()
                        {
                            page.messages.retain(|message| {
                                !previous.messages.iter().any(|old| old.id == message.id)
                            });
                            previous.messages.append(&mut page.messages);
                            page.messages = std::mem::take(&mut previous.messages);
                        }
                        page.messages.sort_by_key(|message| !message.held);
                        let held_total = page.held_total;
                        let batch_version = page.batch_version;
                        view.page = Some(page);
                        panel.update_pending_summary(&member, held_total, batch_version);
                    },
                    Ok(_) => view.error = Some("响应中的成员与当前成员不一致".into()),
                    Err(error) => view.error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn reload_pending_batch(&mut self, member: &str, cx: &mut Context<Self>) {
        if let Some(view) = self.chat_detail.pending.as_mut() {
            view.page = None;
            view.expanded = None;
            view.notice = Some("暂缓批次已变更".into());
            self.load_pending(member, None, cx);
        }
    }

    fn update_pending_summary(&mut self, member: &str, held_total: u64, batch_version: u64) {
        let summary = &mut self.data.pending_held;
        summary.members.retain(|item| item.member_id != member);
        if held_total > 0 {
            summary.members.push(HeldMember {
                member_id: member.to_owned(),
                held_total,
                batch_version,
            });
        }
        summary.total = summary.members.iter().map(|item| item.held_total).sum();
    }

    fn resolve_pending(
        &mut self,
        member: &str,
        action: PendingAction,
        target: PendingTarget,
        cx: &mut Context<Self>,
    ) {
        let Some((generation, project)) = self.pending_target(member) else { return };
        let Some(view) = self.chat_detail.pending.as_mut() else { return };
        if view.task.is_some() {
            return;
        }
        view.error = None;
        view.notice = None;
        let member = member.to_owned();
        let lookup = member.clone();
        let request_project = project.clone();
        let endpoint = self.endpoint.clone();
        let request = spawn_polish_request(cx, move || {
            let client = endpoint
                .map(crate::teams::HubClient::new)
                .unwrap_or_else(fetch::default_hub_client);
            client.resolve_pending(&request_project, &lookup, action, target)
        });
        view.task = Some(cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.pending_target(&member) != Some((generation, project)) {
                    return;
                }
                let Some(view) = panel.chat_detail.pending.as_mut() else { return };
                view.task = None;
                match result {
                    Ok(result) if result.member_id == member => {
                        if let Some(page) = view.page.as_mut() {
                            page.held_total = result.held_total;
                            page.batch_version = result.batch_version;
                            for message in &mut page.messages {
                                if let Some(change) =
                                    result.changed.iter().find(|item| item.message_id == message.id)
                                {
                                    message.held = false;
                                    message.status.clone_from(&change.status);
                                }
                            }
                            page.messages.sort_by_key(|message| !message.held);
                        }
                        view.notice = Some(format!("已处理 {} 条消息", result.processed));
                        panel.update_pending_summary(
                            &member,
                            result.held_total,
                            result.batch_version,
                        );
                        panel.start_fetch(cx);
                        panel.load_pending(&member, None, cx);
                    },
                    Err(HubError::Rejected { status: 409, message })
                        if message == "stale_batch_version" =>
                    {
                        panel.reload_pending_batch(&member, cx);
                    },
                    Ok(_) => view.error = Some("响应中的成员与当前成员不一致".into()),
                    Err(error) => view.error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn confirm_skip_batch(
        &mut self,
        member: String,
        batch_version: u64,
        count: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.pending_target(&member);
        let name = self
            .data
            .members
            .iter()
            .find(|seat| seat.id == member)
            .map(format::member_name)
            .unwrap_or_else(|| member.clone());
        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let owner = owner.clone();
            let target = target.clone();
            let member = member.clone();
            teams_dialog(
                dialog,
                window,
                cx,
                220.,
                &scroll,
                div().child(format!("跳过 {name} 当前批次的 {count} 条暂缓消息？")),
            )
            .title("跳过本批次")
            .on_ok(|_, _, _| false)
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("teams-pending-cancel")
                            .label("取消")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("teams-pending-confirm")
                            .danger()
                            .label("全部跳过")
                            .debug_selector(|| "teams-pending-confirm".into())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                if let Some(panel) = owner.upgrade() {
                                    panel.update(cx, |panel, cx| {
                                        if panel.pending_target(&member) == target {
                                            panel.resolve_pending(
                                                &member,
                                                PendingAction::Skip,
                                                PendingTarget::Batch { batch_version },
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

    pub(super) fn render_pending_section(
        &self,
        member: &str,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if self.is_approver_id(member) {
            return div().into_any_element();
        }
        let Some(view) = &self.chat_detail.pending else {
            let member = member.to_owned();
            let theme = cx.theme();
            let hover_bg = theme.secondary;
            let muted = theme.muted_foreground;
            let ring = theme.ring;
            return h_flex()
                .id("teams-member-pending")
                .w_full()
                .min_w_0()
                .items_center()
                .justify_start()
                .gap_1()
                .px_1()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(gpui::transparent_black())
                .cursor_pointer()
                .role(gpui::Role::Button)
                .tab_index(0)
                .aria_label("待处理")
                .hover(move |style| style.bg(hover_bg))
                .focus(move |style| style.border_color(ring))
                .debug_selector(|| "teams-member-pending".into())
                .on_key_down({
                    let member = member.clone();
                    cx.listener(move |panel, event, window, cx| {
                        if selectors::is_activate_key(event, false) {
                            cx.stop_propagation();
                            panel.detail_focus.focus(window, cx);
                            panel.open_pending(&member, cx);
                        }
                    })
                })
                .on_click(cx.listener(move |panel, _, window, cx| {
                    panel.detail_focus.focus(window, cx);
                    panel.open_pending(&member, cx);
                }))
                .child(div().flex_shrink_0().text_xs().text_color(muted).child("▸"))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child("待处理"),
                )
                .into_any_element();
        };
        let busy = view.task.is_some();
        let member = member.to_owned();
        let refresh_member = member.clone();
        let mut section =
            v_flex().gap_2().w_full().min_w_0().debug_selector(|| "teams-pending-section".into()).child(
                h_flex().w_full().min_w_0().items_center().gap_2()
                    .child(div().flex_shrink_0().text_xs().text_color(cx.theme().muted_foreground).child("▾"))
                    .child(div().flex_1().min_w_0().text_xs().font_weight(gpui::FontWeight::MEDIUM).child("待处理"))
                    .child(
                        Button::new("teams-pending-refresh")
                            .small()
                            .ghost()
                            .debug_selector(|| "teams-pending-refresh".into())
                            .label(if view.error.is_some() { "重试" } else { "刷新" })
                            .disabled(busy)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.load_pending(&refresh_member, None, cx);
                            })),
                    ),
            );
        if busy {
            section = section.child(
                div()
                    .text_xs()
                    .debug_selector(|| "teams-pending-loading".into())
                    .child("正在处理…"),
            );
        }
        if let Some(error) = &view.error {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .debug_selector(|| "teams-pending-error".into())
                    .child(error.clone()),
            );
        }
        if let Some(notice) = &view.notice {
            section = section.child(div().text_xs().child(notice.clone()));
        }
        let Some(page) = &view.page else { return section.into_any_element() };
        if page.held_total > 0 {
            let id = member.clone();
            let count = page.held_total;
            let batch_version = page.batch_version;
            section = section.child(
                Button::new("teams-pending-skip-batch")
                    .small()
                    .outline()
                    .debug_selector(|| "teams-pending-skip-batch".into())
                    .label(format!("全部跳过 ({count})"))
                    .disabled(busy)
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.confirm_skip_batch(id.clone(), batch_version, count, window, cx);
                    })),
            );
        }
        let turn = page
            .current_turn
            .as_ref()
            .map(|turn| format!("#{} · {}", turn.turn_epoch, turn.thread_id))
            .unwrap_or_else(|| "无".into());
        section = section
            .child(div().text_xs().child(format!("当前轮次 · {turn}")))
            .child(div().text_xs().child(format!("开放义务 ({})", page.obligations.len())));
        for obligation in &page.obligations {
            section = section.child(div().text_xs().child(format!(
                "{} · {} · {}",
                obligation.kind,
                obligation.subject_id,
                obligation.actions.join(" / ")
            )));
        }
        if page.messages.is_empty() {
            section = section.child(div().text_xs().child("当前没有待处理消息"));
        }
        for message in &page.messages {
            let item = message.id.clone();
            let expanded = view.expanded.as_ref() == Some(&item);
            let status = match message.status.as_str() {
                "held" => "暂缓",
                "queued" => "排队中",
                "delivered" => "已投递",
                "seen" => "已读",
                "skipped" => "已跳过",
                other => other,
            };
            let thread = message.thread_title.as_deref().unwrap_or(&message.thread_id);
            let mut row = v_flex()
                .gap_1()
                .w_full()
                .child(
                    Button::new(SharedString::from(format!("teams-pending-item-{item}")))
                        .small()
                        .outline()
                        .debug_selector({
                            let item = item.clone();
                            move || format!("teams-pending-item-{item}")
                        })
                        .label(format!("{status} · {} · {thread}", message.from_id))
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            if let Some(view) = panel.chat_detail.pending.as_mut() {
                                view.expanded =
                                    (view.expanded.as_ref() != Some(&item)).then(|| item.clone());
                                cx.notify();
                            }
                        })),
                )
                .child(div().text_xs().whitespace_normal().child(if expanded {
                    message.body.clone()
                } else {
                    message.summary.clone()
                }));
            if expanded && message.held {
                let mut actions = h_flex().gap_1();
                for (action, label) in
                    [(PendingAction::Resume, "继续投递"), (PendingAction::Skip, "跳过")]
                {
                    let item = message.id.clone();
                    let id = member.clone();
                    let batch_version = page.batch_version;
                    actions = actions.child(
                        Button::new(SharedString::from(format!("{item}-{label}")))
                            .small()
                            .outline()
                            .label(label)
                            .disabled(busy)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.resolve_pending(
                                    &id,
                                    action,
                                    PendingTarget::Item { batch_version, item_ids: [item.clone()] },
                                    cx,
                                );
                            })),
                    );
                }
                row = row.child(actions);
            }
            section = section.child(row);
        }
        if let Some(cursor) = page.page.next_cursor.clone() {
            section = section.child(
                Button::new("teams-pending-more")
                    .small()
                    .ghost()
                    .debug_selector(|| "teams-pending-more".into())
                    .label("加载更多")
                    .disabled(busy)
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.load_pending(&member, Some(cursor.clone()), cx);
                    })),
            );
        }
        section.into_any_element()
    }
}
