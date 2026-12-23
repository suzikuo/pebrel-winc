//! Discussion creation and protocol decisions.
use super::*;
use crate::teams::{CreateThreadRequest, ThreadProtocol};
use std::cell::RefCell;

fn discussion_candidate(member: &Member) -> bool {
    !member.id.trim().is_empty() && !member.is_approver && member.id != "approver"
}

impl TeamsPanel {
    pub(super) fn can_create_discussion(&self, project_id: &str) -> bool {
        self.online
            && !self.data.project_snapshot_unavailable
            && !self.data.daemon_offline
            && self.data.source != "local"
            && self.data.project.as_ref().is_some_and(|project| project.id == project_id)
            && self.data.members.iter().any(discussion_candidate)
    }

    pub(super) fn open_new_thread_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        if self.creating_thread || !self.can_create_discussion(&project_id) {
            return;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let title = language.text(Message::WorkspaceTeamsChatNewThreadTitle).to_owned();
        let topic_label = "群名";
        let topic_placeholder = "输入群名，回车开聊";
        let members_label = language.text(Message::WorkspaceTeamsChatThreadMembers).to_owned();
        let cancel_label = language.text(Message::CommonCancel).to_owned();
        let confirm_label =
            language.text(Message::WorkspaceTeamsChatThreadCreateConfirm).to_owned();

        let title_input = cx.new(|cx| InputState::new(window, cx).placeholder(topic_placeholder));
        let candidates: Vec<Member> = self
            .data
            .members
            .iter()
            .filter(|member| discussion_candidate(member))
            .cloned()
            .collect();
        let selected_cell = Rc::new(RefCell::new(Vec::<String>::new()));
        let owner = cx.entity().downgrade();
        let selection = selected_cell.clone();
        let generation = self.generation;
        let enter_project = project_id.clone();
        cx.subscribe_in(&title_input, window, move |panel, input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) && panel.generation == generation {
                panel.submit_group(&enter_project, input.read(cx).value().trim().to_owned(), selection.borrow().clone(), window, cx);
            }
        }).detach();
        let focus = title_input.clone();

        let scroll = gpui::ScrollHandle::new();
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let language = crate::gpui_shell::config::ui_language(cx);
            let theme = cx.theme();
            let muted = theme.muted_foreground;
            let danger = theme.danger;
            let topic = title_input.read(cx).value().trim().to_owned();
            let selected = selected_cell.borrow().clone();
            let validation_error = if topic.is_empty() {
                Some("请输入群名".to_owned())
            } else if selected.is_empty() {
                Some(language.text(Message::WorkspaceTeamsChatThreadNeedOne).to_owned())
            } else {
                None
            };
            let can_submit = validation_error.is_none();


            let mut members_row = h_flex().items_center().gap_1().flex_wrap();
            for member in &candidates {
                let id = member.id.clone();
                let checked = selected.contains(&id);
                let label = format::invite_label(member);
                let selector = format!("teams-new-thread-member-{}", id);
                let selected_state = selected_cell.clone();
                members_row = members_row.child(
                    selectors::selectable_chip(SharedString::from(selector.clone()), checked)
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
            let confirm_project = project_id.clone();
            let confirm_title = title_input.clone();
            let confirm_selected = selected_cell.clone();

            let mut form = v_flex()
                .w_full()
                .gap_2()
                .debug_selector(|| "teams-new-thread-dialog".to_owned())
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child(topic_label))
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

            teams_dialog(dialog, window, cx, 420.0, &scroll, form)
                .overlay_closable(true)
                .title(title.clone())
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
                                    if let Some(panel) = confirm_owner.upgrade() {
                                        panel.update(cx, |panel, cx| {
                                            if panel.generation == generation { panel.submit_group(&confirm_project, topic, confirm_selected.borrow().clone(), window, cx); }
                                        });
                                    }
                                }),
                        ),
                )
                .on_ok(|_, _, _| false)
        });
        focus.update(cx, |input, cx| input.focus(window, cx));
    }

    fn submit_group(
        &mut self,
        project_id: &str,
        title: String,
        participant_ids: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.creating_thread || title.is_empty() || participant_ids.is_empty()
            || self.data.project.as_ref().is_none_or(|project| project.id != project_id)
        {
            return;
        }
        let project_id = project_id.to_owned();
        let request = CreateThreadRequest { title, participant_ids };
        window.close_dialog(cx);
        if self.feedback.is_some() {
            self.feedback = None;
        }
        self.creating_thread = true;
        let create_fn = self.create_thread_fn.clone();
        let roster = self.data.members.clone();
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn({
                let project_id = project_id.clone();
                async move { (create_fn)(&project_id, request, roster) }
            });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.creating_thread = false;
                if panel.generation != generation
                    || panel.data.project.as_ref().is_none_or(|project| project.id != project_id)
                {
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
                        panel.select_thread(new_id, cx);
                        panel.ensure_chat_input(window, cx);
                        if let Some(input) = &panel.chat_input { input.update(cx, |state, cx| state.focus(window, cx)); }
                        panel.feedback_success(Message::WorkspaceTeamsChatThreadCreated, cx);
                    },
                    Err(detail) => {
                        let formatted = format::format_hub_action_error(language, &detail);
                        panel.feedback_error(FeedbackSource::Chat, formatted);
                    },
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
        cx: &mut Context<'_, Self>,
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
        let terminals: Vec<_> = protocol.terminals.iter().filter(|s| *s != "aborted").cloned().collect();
        let owner = cx.entity().downgrade();

        let scroll = gpui::ScrollHandle::new();
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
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
            let status_summary = format::protocol_progress_line(language, Some(active_proto), &[]);

            let chosen = selected_outcome.borrow().clone();
            let mut outcome_row = h_flex().items_center().gap_1().flex_wrap();
            for terminal in &terminals {
                let value = terminal.clone();
                let is_selected = chosen == value;
                let selector = format!("teams-decide-outcome-{}", value);
                let outcome_cell = selected_outcome.clone();
                outcome_row = outcome_row.child(
                    selectors::selectable_chip(SharedString::from(selector.clone()), is_selected)
                        .disabled(busy)
                        .debug_selector(move || selector.clone())
                        .label(format::terminal_action_label(&value))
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

            teams_dialog(dialog, window, cx, 400.0, &scroll, body)
                .overlay_closable(!busy)
                .title(title.clone())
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
                                            panel.submit_thread_change(
                                                confirm_thread.clone(),
                                                confirm_revision,
                                                Some(ThreadChange::Decision { state: target_state, note: note_opt }),
                                                None,
                                                vec![],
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

    pub(super) fn submit_thread_change(
        &mut self,
        thread_id: String,
        revision: u64,
        change: Option<ThreadChange>,
        patch: Option<crate::teams::ThreadPatch>,
        stop_members: Vec<String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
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
        let patch_fn = self.patch_thread_fn.clone();
        let decision = matches!(&change, Some(ThreadChange::Decision { state, .. }) if state != "aborted");
        // Older role-based groups only expose human_override, which does not start seats.
        let start_ids: Vec<_> = if let Some(ThreadChange::Members { participants, .. }) = &change {
            let old = self.protocol_for_thread(&thread_id);
            self.data.members.iter().filter(|m| (m.on_leave || m.state == "offline") && participants.contains_key(&m.id) && old.is_none_or(|p| !p.participants.contains_key(&m.id))).map(|m| m.id.clone()).collect()
        } else { vec![] };
        let start = self.restart_member_fn.clone();
        let stop = self.stop_member_fn.clone();
        let task = cx.background_executor().spawn(async move {
            let updated = change.as_ref().map(|change| {
                override_fn(&project_id, &thread_id, revision, change)
            }).transpose()?;
            let mut failed = start_ids.into_iter().filter(|id| start(&project_id, id).is_err())
                .map(|id| format!("{id} 上线")).collect::<Vec<_>>();
            failed.extend(stop_members.into_iter().filter(|id| stop(&project_id, id).is_err())
                .map(|id| format!("{id} 下线")));
            let settings = match patch.map(|p| patch_fn(&project_id, &thread_id, &p)).transpose() {
                Ok(thread) => thread,
                Err(error) if updated.is_some() => {
                    failed.push(format!("保存群设置（{error}）"));
                    None
                }
                Err(error) => return Err(error),
            };
            Ok((updated, settings, failed))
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
                    Ok((updated, settings, failed)) => {
                        panel.decide_dialog_error = None;
                        if let Some(updated) = updated {
                            panel.data.protocols.retain(|proto| proto.thread_id != updated.thread_id);
                            panel.data.protocols.push(updated);
                            panel.reply = None;
                        }
                        if let Some(thread) = settings
                            && let Some(current) = panel.data.threads.iter_mut().find(|t| t.id == thread.id)
                        {
                            current.title = thread.title;
                            current.pinned_target_id = thread.pinned_target_id;
                            current.default_target_id = thread.default_target_id;
                        }
                        fetch::normalize_discussions(&mut panel.data.threads, &mut panel.data.protocols);
                        let active = panel.active_thread_id();
                        if panel.selected_thread_id != active {
                            panel.pending_chat_bottom = true;
                            panel.selected_thread_id = active;
                        }
                        if decision && let Some(input) = panel.chat_input.clone() {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        if failed.is_empty() {
                            panel.feedback_success(if decision { Message::WorkspaceTeamsChatDecideDone } else { Message::CommonSaved }, cx);
                        } else {
                            panel.feedback_warn(format!("群聊已更新，以下操作失败：{}", failed.join("、")), cx);
                        }
                        panel.start_fetch(cx);
                        window.close_dialog(cx);
                    },
                    Err(raw) => {
                        // Failure protection: never clear chat_input or note_input;
                        // keep dialog open with an explicit localized error.
                        let formatted = format::format_hub_action_error(language, &raw);
                        panel.decide_dialog_error = Some(formatted.clone());
                        let banner = if decision { language.format(
                            Message::WorkspaceTeamsChatDecideFailed,
                            &[("error", &formatted)],
                        ) } else { formatted };
                        panel.feedback_error(FeedbackSource::Chat, banner);
                        panel.start_fetch(cx);
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
