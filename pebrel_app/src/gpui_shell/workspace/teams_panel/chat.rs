//! Native group chat ("群聊") segment: discussion switcher, protocol-driven
//! single-line status, noise-filtered conversation stream, @member composer and
//! decision ("拍板") confirmation dialog.

use super::*;
use crate::i18n::UiLanguage;
use crate::teams::{CreateThreadRequest, ThreadInfo, ThreadPreset, ThreadProtocol};
use std::cell::{Cell, RefCell};

const CHAT_STREAM_LIMIT: usize = 50;

impl TeamsPanel {
    pub(super) fn active_thread_id(&self) -> String {
        let current = self.selected_thread_id.trim();
        if current.is_empty() || current == "general" {
            return "general".to_owned();
        }
        if self.available_threads().iter().any(|thread| thread.id == current) {
            current.to_owned()
        } else {
            "general".to_owned()
        }
    }

    pub(super) fn available_threads(&self) -> Vec<ThreadInfo> {
        let mut list = self.data.threads.clone();
        fetch::ensure_general_thread(&mut list);
        for protocol in &self.data.protocols {
            if !protocol.thread_id.trim().is_empty()
                && !list.iter().any(|thread| thread.id == protocol.thread_id)
            {
                list.push(ThreadInfo {
                    id: protocol.thread_id.clone(),
                    title: protocol.title.clone().unwrap_or_else(|| protocol.thread_id.clone()),
                    kind: "protocol".to_owned(),
                    run_id: protocol.run_id.clone(),
                    ..ThreadInfo::default()
                });
            }
        }
        for message in &self.data.recent_messages {
            let tid = message.thread_id.trim();
            if !tid.is_empty() && !list.iter().any(|thread| thread.id == tid) {
                list.push(ThreadInfo {
                    id: tid.to_owned(),
                    title: tid.to_owned(),
                    kind: if tid.starts_with("run:") { "run" } else { "team" }.to_owned(),
                    ..ThreadInfo::default()
                });
            }
        }
        list.sort_by(|left, right| {
            let left_rank = thread_sort_rank(left, self.protocol_for_thread(&left.id));
            let right_rank = thread_sort_rank(right, self.protocol_for_thread(&right.id));
            left_rank
                .cmp(&right_rank)
                .then_with(|| right.updated_at.cmp(&left.updated_at))
                .then_with(|| left.id.cmp(&right.id))
        });
        list
    }

    pub(super) fn protocol_for_thread(&self, thread_id: &str) -> Option<&ThreadProtocol> {
        self.data.protocols.iter().find(|protocol| protocol.thread_id == thread_id)
    }

    pub(super) fn select_thread(&mut self, thread_id: String, cx: &mut Context<Self>) {
        if self.selected_thread_id == thread_id {
            return;
        }
        self.selected_thread_id = thread_id;
        self.expanded_messages.clear();
        self.chat_scroll.scroll_to_bottom();
        self.start_fetch(cx);
        cx.notify();
    }

    fn thread_messages_for(&self, thread_id: &str, language: UiLanguage) -> Vec<&TeamMessage> {
        let source: Vec<&TeamMessage> = if self.data.active_thread_id.as_deref() == Some(thread_id)
            && (!self.data.thread_messages.is_empty() || !self.data.daemon_offline)
        {
            if self.data.thread_messages.is_empty() {
                self.data
                    .recent_messages
                    .iter()
                    .filter(|message| {
                        message.thread_id == thread_id
                            || (thread_id == "general" && message.thread_id.trim().is_empty())
                    })
                    .collect()
            } else {
                self.data.thread_messages.iter().collect()
            }
        } else {
            self.data
                .recent_messages
                .iter()
                .filter(|message| {
                    message.thread_id == thread_id
                        || (thread_id == "general" && message.thread_id.trim().is_empty())
                })
                .collect()
        };
        let mut filtered: Vec<&TeamMessage> = source
            .into_iter()
            .filter(|message| !format::is_noise_message(message, language))
            .collect();
        if filtered.len() > CHAT_STREAM_LIMIT {
            let skip = filtered.len() - CHAT_STREAM_LIMIT;
            filtered.drain(0..skip);
        }
        filtered
    }

    pub(super) fn render_group_chat_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let active_id = self.active_thread_id();
        let threads = self.available_threads();
        let active_protocol = self.protocol_for_thread(&active_id).cloned();
        let messages = self.thread_messages_for(&active_id, language);

        let mut switcher = h_flex()
            .items_center()
            .gap_1()
            .flex_wrap()
            .pt_1()
            .debug_selector(|| "teams-chat-threads".to_owned());

        for thread in &threads {
            let tid = thread.id.clone();
            let selected = tid == active_id;
            let protocol = self.protocol_for_thread(&tid);
            let title = thread_display_title(language, thread, protocol);
            let badge = protocol.map(|proto| format::protocol_short_badge(language, proto));
            let selector = format!("teams-chat-thread-{}", tid);
            let mut label_row = h_flex().items_center().gap_1().child(title);
            if let Some((badge_text, state_key)) = badge {
                let badge_color = match state_key {
                    "done" => theme.success,
                    "aborted" => theme.muted_foreground,
                    "paused" => theme.warning,
                    _ => theme.primary,
                };
                label_row = label_row.child(
                    div()
                        .text_xs()
                        .text_color(badge_color)
                        .child(format!("· {badge_text}")),
                );
            }
            switcher = switcher.child(
                Button::new(SharedString::from(selector.clone()))
                    .xsmall()
                    .ghost()
                    .toggled(selected)
                    .debug_selector(move || selector.clone())
                    .child(label_row)
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.select_thread(tid.clone(), cx);
                    })),
            );
        }

        let can_create_thread = self.online
            && !self.data.daemon_offline
            && self.data.project.is_some()
            && !self.creating_thread;
        switcher = switcher.child(
            Button::new("teams-chat-new-thread")
                .xsmall()
                .ghost()
                .icon(IconName::Plus)
                .label(language.text(Message::WorkspaceTeamsChatNewThread))
                .debug_selector(|| "teams-chat-new-thread".to_owned())
                .disabled(!can_create_thread)
                .on_click(cx.listener(|panel, _, window, cx| {
                    panel.open_new_thread_dialog(window, cx);
                })),
        );

        let status_text =
            format::protocol_progress_line(language, active_protocol.as_ref(), &self.data.members);
        let status_dot = match active_protocol.as_ref() {
            Some(proto) if proto.state == "aborted" => theme.muted_foreground,
            Some(proto) if proto.is_terminal() => theme.success,
            Some(proto) if proto.paused => theme.warning,
            Some(_) => theme.primary,
            None => theme.success,
        };

        let status_bar = h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme.secondary)
            .debug_selector(|| "teams-chat-protocol-status".to_owned())
            .child(div().flex_shrink_0().w(px(7.0)).h(px(7.0)).rounded_full().bg(status_dot))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(status_text),
            );

        let mut feed = v_flex().w_full().gap_1().pr_1();
        if messages.is_empty() {
            feed = feed.child(
                div()
                    .py_3()
                    .px_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .debug_selector(|| "teams-messages-empty".to_owned())
                    .child(language.text(Message::WorkspaceTeamsChatEmptyStream)),
            );
        } else {
            for message in messages {
                feed = feed.child(self.render_chat_message_card(message, cx));
            }
        }

        let stream = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div()
                    .id("teams-chat-stream")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.chat_scroll)
                    .debug_selector(|| "teams-chat-stream".to_owned())
                    .child(feed),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .bottom_0()
                    .w(px(12.0))
                    .child(gpui_component::scroll::Scrollbar::vertical(&self.chat_scroll)),
            );

        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .debug_selector(|| "teams-view-messages".to_owned())
            .child(switcher)
            .child(status_bar)
            .child(stream)
            .child(self.render_group_chat_composer(active_protocol.as_ref(), cx))
            .into_any_element()
    }

    fn render_chat_message_card(
        &self,
        message: &TeamMessage,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let expanded = self.expanded_messages.contains(&message.id);
        let from = participant_label(language, &self.data.members, &message.from_id);
        let to_trimmed = message.to_id.trim();
        let target_tag = (!to_trimmed.is_empty() && to_trimmed != "all")
            .then(|| format!("@{}", participant_label(language, &self.data.members, to_trimmed)));
        let kind_lower = message.kind.trim().to_ascii_lowercase();
        let show_kind = !kind_lower.is_empty() && kind_lower != "chat";
        let kind_label = message_kind_label(language, &message.kind);
        let kind_color = if kind_lower == "decision" || kind_lower == "override" {
            theme.primary
        } else {
            super::views::message_kind_color(theme, &message.kind)
        };
        let body = sanitize_message_body(&message.body, language);
        let time = message.created_at.as_deref().map(short_time).unwrap_or_default().to_owned();
        let is_human = message.from_id == "human";
        let card_bg = if kind_lower == "decision" || kind_lower == "override" {
            theme.primary.opacity(0.08)
        } else if is_human {
            theme.secondary.opacity(0.85)
        } else {
            theme.secondary.opacity(0.45)
        };

        let mut card = v_flex()
            .id(SharedString::from(format!("teams-message-row-{}", message.id)))
            .gap_1()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(card_bg)
            .cursor_pointer()
            .hover(|card| card.bg(theme.secondary))
            .debug_selector({
                let id = message.id.clone();
                move || format!("teams-message-{}", id)
            })
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(if is_human { theme.primary } else { theme.foreground })
                            .child(from),
                    )
                    .when_some(target_tag, |row, tag| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(tag),
                        )
                    })
                    .when(show_kind, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .px_1()
                                .rounded_full()
                                .bg(kind_color.opacity(0.15))
                                .text_color(kind_color)
                                .debug_selector({
                                    let id = message.id.clone();
                                    move || format!("teams-message-kind-{}", id)
                                })
                                .child(kind_label),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(time),
                    ),
            );

        let multi_line = body.lines().count() > 3;
        if expanded || !multi_line {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(theme.foreground)
                    .debug_selector({
                        let id = message.id.clone();
                        move || format!("teams-message-full-{}", id)
                    })
                    .child(body),
            );
        } else {
            let mut summary = v_flex().min_w_0().debug_selector({
                let id = message.id.clone();
                move || format!("teams-message-summary-{}", id)
            });
            for line in body.lines().take(2) {
                summary = summary.child(
                    div().text_xs().text_color(theme.foreground).truncate().child(line.to_owned()),
                );
            }
            card = card.child(summary);
        }

        card.on_click(cx.listener({
            let id = message.id.clone();
            move |panel, _, _, cx| panel.toggle_message(id.clone(), cx)
        }))
        .into_any_element()
    }

    fn render_group_chat_composer(
        &self,
        active_protocol: Option<&ThreadProtocol>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let recipient = self.resolve_chat_recipient();
        let sending = self.chat_sending;
        let offline = self.data.daemon_offline || self.data.approval_config.daemon_offline;
        let draft = self
            .chat_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let can_send = !sending && !offline && !draft.is_empty() && self.online;
        let can_decide_protocol = active_protocol
            .filter(|proto| !proto.is_terminal() && !proto.terminals.is_empty())
            .cloned();

        let mut target_row = h_flex()
            .items_center()
            .gap_1()
            .flex_wrap()
            .text_xs()
            .debug_selector(|| "teams-chat-targets".to_owned())
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsChatTarget)),
            )
            .child(
                Button::new("teams-chat-target-all")
                    .xsmall()
                    .ghost()
                    .toggled(recipient == "all")
                    .debug_selector(|| "teams-chat-target-all".to_owned())
                    .label(language.text(Message::WorkspaceTeamsChatTargetAll))
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.set_chat_recipient("all".to_owned(), cx);
                    })),
            );

        for member in self
            .data
            .members
            .iter()
            .filter(|member| !member.id.trim().is_empty() && !member.is_approver && member.id != "approver")
        {
            let id = member.id.clone();
            let selected = recipient == member.id;
            let label = if member.role.trim().is_empty() {
                format!("@{}", member.id)
            } else {
                format!("@{}", member.role.trim())
            };
            let selector = format!("teams-chat-target-{}", member.id);
            target_row = target_row.child(
                Button::new(SharedString::from(selector.clone()))
                    .xsmall()
                    .ghost()
                    .toggled(selected)
                    .debug_selector(move || selector.clone())
                    .label(label)
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.set_chat_recipient(id.clone(), cx);
                    })),
            );
        }

        let mut composer = v_flex()
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .debug_selector(|| "teams-chat-composer".to_owned())
            .child(target_row);

        if let Some(input) = &self.chat_input {
            let mut action_row = h_flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(|| "teams-chat-input".to_owned())
                        .child(Input::new(input).w_full().accessibility_id("teams-chat-message")),
                )
                .child(
                    Button::new("teams-chat-send")
                        .small()
                        .debug_selector(|| "teams-chat-send".to_owned())
                        .label(language.text(if sending {
                            Message::WorkspaceTeamsChatSending
                        } else {
                            Message::WorkspaceTeamsChatSend
                        }))
                        .disabled(!can_send)
                        .on_click(cx.listener(|panel, _, window, cx| {
                            panel.send_chat(window, cx);
                        })),
                );
            if let Some(proto) = can_decide_protocol {
                let decide_disabled = self.overriding_thread || !self.online || offline;
                action_row = action_row.child(
                    Button::new("teams-chat-decide")
                        .small()
                        .primary()
                        .debug_selector(|| "teams-chat-decide".to_owned())
                        .label(language.text(Message::WorkspaceTeamsChatDecide))
                        .disabled(decide_disabled)
                        .on_click(cx.listener(move |panel, _, window, cx| {
                            panel.open_decide_dialog(proto.clone(), window, cx);
                        })),
                );
            }
            composer = composer.child(action_row);
        }
        composer.into_any_element()
    }

    pub(super) fn open_new_thread_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.creating_thread || !self.online || self.data.daemon_offline {
            return;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let title = language.text(Message::WorkspaceTeamsChatNewThreadTitle).to_owned();
        let topic_label = language.text(Message::WorkspaceTeamsChatThreadTopic).to_owned();
        let topic_placeholder =
            language.text(Message::WorkspaceTeamsChatThreadTopicPlaceholder).to_owned();
        let type_label = language.text(Message::WorkspaceTeamsChatThreadType).to_owned();
        let members_label = language.text(Message::WorkspaceTeamsChatThreadMembers).to_owned();
        let cancel_label = language.text(Message::CommonCancel).to_owned();
        let confirm_label = language.text(Message::WorkspaceTeamsChatThreadCreateConfirm).to_owned();

        let title_input = cx.new(|cx| InputState::new(window, cx).placeholder(topic_placeholder));
        let preset_cell = Rc::new(Cell::new(ThreadPreset::PairChat));
        let candidates: Vec<Member> = self
            .data
            .members
            .iter()
            .filter(|member| {
                !member.id.trim().is_empty() && !member.is_approver && member.id != "approver"
            })
            .cloned()
            .collect();
        let mut initial_selected: Vec<String> = Vec::new();
        if let Some(coord) = candidates.iter().find(|member| member.is_coordinator) {
            initial_selected.push(coord.id.clone());
        }
        for member in &candidates {
            if initial_selected.len() >= 2 {
                break;
            }
            if !initial_selected.contains(&member.id) {
                initial_selected.push(member.id.clone());
            }
        }
        let selected_cell = Rc::new(RefCell::new(initial_selected));
        let owner = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, window, cx| {
            let language = crate::gpui_shell::config::ui_language(cx);
            let theme = cx.theme();
            let muted = theme.muted_foreground;
            let danger = theme.danger;
            let topic = title_input.read(cx).value().trim().to_owned();
            let preset = preset_cell.get();
            let selected = selected_cell.borrow().clone();
            let min_required = preset.min_participants();
            let validation_error = if topic.is_empty() {
                Some(language.text(Message::WorkspaceTeamsChatThreadNeedTitle).to_owned())
            } else if selected.len() < min_required {
                Some(
                    language
                        .text(if min_required >= 2 {
                            Message::WorkspaceTeamsChatThreadNeedTwo
                        } else {
                            Message::WorkspaceTeamsChatThreadNeedOne
                        })
                        .to_owned(),
                )
            } else {
                None
            };
            let can_submit = validation_error.is_none();

            let mut preset_row = h_flex().items_center().gap_1().flex_wrap();
            for (kind, selector, msg) in [
                (
                    ThreadPreset::PairChat,
                    "teams-new-thread-preset-pair-chat",
                    Message::WorkspaceTeamsChatPresetPairChat,
                ),
                (
                    ThreadPreset::ReviewPair,
                    "teams-new-thread-preset-review-pair",
                    Message::WorkspaceTeamsChatPresetReviewPair,
                ),
                (
                    ThreadPreset::Brainstorm,
                    "teams-new-thread-preset-brainstorm",
                    Message::WorkspaceTeamsChatPresetBrainstorm,
                ),
            ] {
                let preset_state = preset_cell.clone();
                preset_row = preset_row.child(
                    Button::new(selector)
                        .xsmall()
                        .ghost()
                        .toggled(preset == kind)
                        .debug_selector(move || selector.to_owned())
                        .label(language.text(msg))
                        .on_click(move |_, window, _| {
                            preset_state.set(kind);
                            window.refresh();
                        }),
                );
            }

            let mut members_row = h_flex().items_center().gap_1().flex_wrap();
            for member in &candidates {
                let id = member.id.clone();
                let checked = selected.contains(&id);
                let label = if member.role.trim().is_empty() {
                    id.clone()
                } else {
                    format!("{} ({})", member.role.trim(), id)
                };
                let selector = format!("teams-new-thread-member-{}", id);
                let selected_state = selected_cell.clone();
                members_row = members_row.child(
                    Button::new(SharedString::from(selector.clone()))
                        .xsmall()
                        .ghost()
                        .toggled(checked)
                        .debug_selector(move || selector.clone())
                        .label(label)
                        .on_click(move |_, window, _| {
                            let mut list = selected_state.borrow_mut();
                            if let Some(pos) = list.iter().position(|item| item == &id) {
                                list.remove(pos);
                            } else {
                                list.push(id.clone());
                            }
                            window.refresh();
                        }),
                );
            }

            let confirm_owner = owner.clone();
            let confirm_title = title_input.clone();
            let confirm_preset = preset_cell.clone();
            let confirm_selected = selected_cell.clone();

            let mut form = v_flex()
                .w_full()
                .gap_2()
                .debug_selector(|| "teams-new-thread-dialog".to_owned())
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child(topic_label.clone()))
                        .child(
                            div()
                                .debug_selector(|| "teams-new-thread-title".to_owned())
                                .w_full()
                                .child(
                                    Input::new(&title_input)
                                        .w_full()
                                        .accessibility_id("teams-new-thread-title-input"),
                                ),
                        ),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child(type_label.clone()))
                        .child(preset_row),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child(members_label.clone()))
                        .child(members_row),
                );
            if let Some(err) = validation_error {
                form = form.child(
                    div()
                        .text_xs()
                        .text_color(danger)
                        .debug_selector(|| "teams-new-thread-error".to_owned())
                        .child(err),
                );
            }

            center_modal_dialog(dialog, window, 420.0)
                .close_button(false)
                .overlay_closable(true)
                .keyboard(true)
                .title(title.clone())
                .child(form)
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-new-thread-cancel")
                                .debug_selector(|| "teams-new-thread-cancel".to_owned())
                                .label(cancel_label.clone())
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-new-thread-confirm")
                                .debug_selector(|| "teams-new-thread-confirm".to_owned())
                                .primary()
                                .disabled(!can_submit)
                                .label(confirm_label.clone())
                                .on_click(move |_, window, cx| {
                                    let topic = confirm_title.read(cx).value().trim().to_owned();
                                    let preset = confirm_preset.get();
                                    let participant_ids = confirm_selected.borrow().clone();
                                    if topic.is_empty()
                                        || participant_ids.len() < preset.min_participants()
                                    {
                                        return;
                                    }
                                    let req = CreateThreadRequest {
                                        title: topic,
                                        preset,
                                        participant_ids,
                                    };
                                    if let Some(panel) = confirm_owner.upgrade() {
                                        panel.update(cx, |panel, cx| {
                                            panel.create_discussion_thread(req, cx);
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
                .on_ok(|_, _, _| false)
        });
    }

    pub(super) fn create_discussion_thread(
        &mut self,
        request: CreateThreadRequest,
        cx: &mut Context<Self>,
    ) {
        if self.creating_thread {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        if self.feedback.is_some() {
            self.feedback = None;
        }
        self.creating_thread = true;
        let create_fn = self.create_thread_fn.clone();
        let roster = self.data.members.clone();
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { (create_fn)(&project_id, request, roster) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.creating_thread = false;
                if panel.generation != generation {
                    cx.notify();
                    return;
                }
                let language = crate::gpui_shell::config::ui_language(cx);
                match result {
                    Ok(outcome) => {
                        let new_id = outcome.thread.id.clone();
                        if !panel.data.threads.iter().any(|t| t.id == new_id) {
                            panel.data.threads.push(outcome.thread);
                        }
                        if let Some(proto) = outcome.protocol {
                            panel.data.protocols.retain(|p| p.thread_id != proto.thread_id);
                            panel.data.protocols.push(proto);
                        }
                        panel.selected_thread_id = new_id;
                        panel.feedback_success(Message::WorkspaceTeamsChatThreadCreated, cx);
                        panel.start_fetch(cx);
                    }
                    Err(detail) => {
                        let formatted = format::format_hub_action_error(language, &detail);
                        panel.feedback_error(FeedbackSource::Chat, formatted);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn open_decide_dialog(
        &mut self,
        protocol: ThreadProtocol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overriding_thread || protocol.is_terminal() || protocol.terminals.is_empty() {
            return;
        }
        self.decide_dialog_error = None;
        let language = crate::gpui_shell::config::ui_language(cx);
        let title = language.text(Message::WorkspaceTeamsChatDecideTitle).to_owned();
        let group_label = language.text(Message::WorkspaceTeamsChatDecideGroup).to_owned();
        let outcome_label = language.text(Message::WorkspaceTeamsChatDecideOutcome).to_owned();
        let note_label = language.text(Message::WorkspaceTeamsChatDecideNote).to_owned();
        let note_placeholder =
            language.text(Message::WorkspaceTeamsChatDecideNotePlaceholder).to_owned();
        let cancel_label = language.text(Message::CommonCancel).to_owned();
        let confirm_label = language.text(Message::WorkspaceTeamsChatDecideConfirm).to_owned();
        let submitting_label =
            language.text(Message::WorkspaceTeamsChatDecideSubmitting).to_owned();

        let group_name = protocol
            .title
            .clone()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| protocol.thread_id.clone());
        let initial_draft = self
            .chat_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let note_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(note_placeholder).default_value(initial_draft)
        });
        let default_outcome = protocol
            .terminals
            .iter()
            .find(|terminal| *terminal != "aborted")
            .or_else(|| protocol.terminals.first())
            .cloned()
            .unwrap_or_else(|| "done".to_owned());
        let selected_outcome = Rc::new(RefCell::new(default_outcome));
        let thread_id = protocol.thread_id.clone();
        let terminals = protocol.terminals.clone();
        let owner = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, window, cx| {
            let language = crate::gpui_shell::config::ui_language(cx);
            let theme = cx.theme();
            let muted = theme.muted_foreground;
            let danger = theme.danger;

            let (busy, dialog_error, latest_proto) = owner
                .upgrade()
                .map(|panel| {
                    let panel = panel.read(cx);
                    (
                        panel.overriding_thread,
                        panel.decide_dialog_error.clone(),
                        panel.protocol_for_thread(&thread_id).cloned(),
                    )
                })
                .unwrap_or((false, None, None));
            let active_proto = latest_proto.as_ref().unwrap_or(&protocol);
            let status_summary =
                format::protocol_progress_line(language, Some(active_proto), &[]);

            let chosen = selected_outcome.borrow().clone();
            let mut outcome_row = h_flex().items_center().gap_1().flex_wrap();
            for terminal in &terminals {
                let value = terminal.clone();
                let is_selected = chosen == value;
                let selector = format!("teams-decide-outcome-{}", value);
                let outcome_cell = selected_outcome.clone();
                outcome_row = outcome_row.child(
                    Button::new(SharedString::from(selector.clone()))
                        .xsmall()
                        .ghost()
                        .toggled(is_selected)
                        .disabled(busy)
                        .debug_selector(move || selector.clone())
                        .label(format::terminal_action_label(language, &value))
                        .on_click(move |_, window, _| {
                            *outcome_cell.borrow_mut() = value.clone();
                            window.refresh();
                        }),
                );
            }

            let confirm_owner = owner.clone();
            let confirm_thread = thread_id.clone();
            let confirm_revision = active_proto.revision;
            let confirm_outcome = selected_outcome.clone();
            let confirm_note = note_input.clone();

            let mut body = v_flex()
                .w_full()
                .gap_2()
                .debug_selector(|| "teams-decide-dialog".to_owned())
                .child(
                    v_flex()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .bg(theme.secondary)
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(format!("{group_label}：{group_name}")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .debug_selector(|| "teams-decide-thread-title".to_owned())
                                .child(status_summary),
                        ),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child(outcome_label.clone()))
                        .child(outcome_row),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child(note_label.clone()))
                        .child(
                            div()
                                .debug_selector(|| "teams-decide-note-input".to_owned())
                                .w_full()
                                .child(
                                    Input::new(&note_input)
                                        .w_full()
                                        .accessibility_id("teams-decide-note"),
                                ),
                        ),
                );
            if let Some(error) = dialog_error {
                body = body.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(danger.opacity(0.10))
                        .text_xs()
                        .text_color(danger)
                        .debug_selector(|| "teams-decide-error".to_owned())
                        .child(error),
                );
            }

            center_modal_dialog(dialog, window, 400.0)
                .close_button(false)
                .overlay_closable(!busy)
                .keyboard(true)
                .title(title.clone())
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-decide-cancel")
                                .debug_selector(|| "teams-decide-cancel".to_owned())
                                .disabled(busy)
                                .label(cancel_label.clone())
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-decide-confirm")
                                .debug_selector(|| "teams-decide-confirm".to_owned())
                                .primary()
                                .disabled(busy)
                                .label(if busy {
                                    submitting_label.clone()
                                } else {
                                    confirm_label.clone()
                                })
                                .on_click(move |_, window, cx| {
                                    let target_state = confirm_outcome.borrow().clone();
                                    let note = confirm_note.read(cx).value().trim().to_owned();
                                    let note_opt = (!note.is_empty()).then_some(note);
                                    if let Some(panel) = confirm_owner.upgrade() {
                                        panel.update(cx, |panel, cx| {
                                            panel.submit_thread_decision(
                                                confirm_thread.clone(),
                                                confirm_revision,
                                                target_state,
                                                note_opt,
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                }),
                        ),
                )
                .on_ok(|_, _, _| false)
        });
    }

    pub(super) fn submit_thread_decision(
        &mut self,
        thread_id: String,
        revision: u64,
        target_state: String,
        note: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overriding_thread {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        self.overriding_thread = true;
        self.decide_dialog_error = None;
        let override_fn = self.override_thread_fn.clone();
        let generation = self.generation;
        let tid = thread_id.clone();
        let task = cx.background_executor().spawn(async move {
            (override_fn)(&project_id, &tid, revision, &target_state, note.as_deref())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.overriding_thread = false;
                if panel.generation != generation {
                    cx.notify();
                    return;
                }
                let language = crate::gpui_shell::config::ui_language(cx);
                match result {
                    Ok(updated) => {
                        panel.decide_dialog_error = None;
                        panel.data.protocols.retain(|proto| proto.thread_id != updated.thread_id);
                        panel.data.protocols.push(updated);
                        if let Some(input) = panel.chat_input.clone() {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        panel.feedback_success(Message::WorkspaceTeamsChatDecideDone, cx);
                        panel.start_fetch(cx);
                        window.close_dialog(cx);
                    }
                    Err(raw) => {
                        // Failure protection: never clear chat_input or note_input;
                        // keep dialog open with an explicit localized error.
                        let formatted = format::format_hub_action_error(language, &raw);
                        panel.decide_dialog_error = Some(formatted.clone());
                        let banner = language.format(
                            Message::WorkspaceTeamsChatDecideFailed,
                            &[("error", &formatted)],
                        );
                        panel.feedback_error(FeedbackSource::Chat, banner);
                        if raw.to_ascii_lowercase().contains("stale_protocol_revision") {
                            panel.start_fetch(cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn thread_sort_rank(thread: &ThreadInfo, protocol: Option<&ThreadProtocol>) -> u8 {
    if thread.id == "general" {
        0
    } else if let Some(proto) = protocol {
        if proto.is_terminal() { 3 } else { 1 }
    } else {
        2
    }
}

fn thread_display_title(
    language: UiLanguage,
    thread: &ThreadInfo,
    protocol: Option<&ThreadProtocol>,
) -> String {
    if thread.id == "general" {
        return language.text(Message::WorkspaceTeamsChatGeneralThread).to_owned();
    }
    let title = protocol
        .and_then(|proto| proto.title.as_deref())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| thread.title.trim());
    if !title.is_empty() && title != thread.id {
        return title.to_owned();
    }
    if let Some(run_id) = thread.id.strip_prefix("run:") {
        return language.format(Message::WorkspaceTeamsRunLabel, &[("run", run_id)]);
    }
    thread.id.clone()
}
