//! Interactive actions layered on the read-only panel: direct chat, common
//! approval settings and roster additions/adoptions. All network calls go
//! through the hub seams in `fetch`; the panel keeps only re-entry guards and
//! displays the hub's returned state.

use super::*;
use crate::teams::{ApprovalConfigUpdate, NewTeamMember, valid_member_id};

const TIMEOUT_MAX_SEC: u64 = 86_400;

pub(super) fn parse_timeout_sec(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u64>().ok().filter(|seconds| *seconds <= TIMEOUT_MAX_SEC)
}

pub(super) fn parse_member_pane(value: &str) -> Result<Option<i64>, ()> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(());
    }
    trimmed.parse::<i64>().ok().filter(|pane_id| *pane_id > 0).map(Some).ok_or(())
}

pub(super) fn suggest_member_id(existing: &[Member], pane_id: Option<i64>) -> String {
    let base = match pane_id {
        Some(pane_id) if pane_id > 0 => format!("seat-{pane_id}"),
        _ => "member".to_owned(),
    };
    if !existing.iter().any(|member| member.id == base) {
        return base;
    }
    (2..1000)
        .map(|index| format!("{base}-{index}"))
        .find(|candidate| {
            valid_member_id(candidate)
                && !existing.iter().any(|member| member.id == *candidate)
        })
        .unwrap_or(base)
}

pub(super) fn normalize_approval_mode(mode: &str) -> &str {
    match mode.trim() {
        "auto_all" => "auto-all",
        "auto_safe" => "auto-safe",
        other => other,
    }
}

fn member_field(
    label: String,
    selector: &'static str,
    accessibility: &'static str,
    input: Option<&Entity<InputState>>,
    picker: Option<gpui::AnyElement>,
    muted: gpui::Hsla,
) -> gpui::AnyElement {
    v_flex()
        .w_full()
        .gap_1()
        .child(div().text_xs().text_color(muted).child(label))
        .child(
            h_flex()
                .gap_1()
                .debug_selector(move || selector.to_owned())
                .w_full()
                .when_some(input, |row, input| {
                    row.child(div().flex_1().min_w_0().child(Input::new(input).w_full().accessibility_id(accessibility)))
                })
                .children(picker),
        )
        .into_any_element()
}

impl TeamsPanel {
    pub(super) fn ensure_chat_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = self.chat_placeholder();
        if let Some(input) = self.chat_input.clone() {
            if self.chat_placeholder != placeholder {
                self.chat_placeholder = placeholder.clone();
                input.update(cx, |state, cx| state.set_placeholder(placeholder, window, cx));
            }
            if let Some(text) = self.pending_draft_restore.take() {
                if input.read(cx).value() != text {
                    input.update(cx, |state, cx| state.set_value(text, window, cx));
                }
                self.chat_draft = self.draft_state(cx);
            }
            return;
        }
        self.chat_placeholder = placeholder.clone();
        let input = cx.new(|cx| InputState::new(window, cx)
            .multi_line(true)
            .submit_on_enter(true)
            .placeholder(placeholder));
        cx.subscribe_in(&input, window, |panel, source, event: &InputEvent, window, cx| {
            if panel.chat_input.as_ref() != Some(source) {
                return;
            }
            if matches!(event, InputEvent::Change) {
                let next = panel.draft_state(cx);
                if panel.chat_draft != next || panel.mention_index != 0 {
                    panel.chat_draft = next;
                    panel.mention_index = 0;
                    cx.notify();
                }
                // Emptying the draft releases the deferred auto-follow.
                if panel.follow_deferred
                    && !panel.project_pinned
                    && !panel.chat_input_has_text(cx)
                {
                    panel.follow_deferred = false;
                    panel.selected_project = None;
                    panel.start_fetch(cx);
                }
            } else if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                // An open picker (even with zero matches) owns Enter: confirm the
                // highlighted candidate or consume the key, never send a half-typed
                // `@term`. Closed pickers keep the plain send path.
                if !panel.accept_mention_candidate(window, cx) {
                    panel.send_chat(window, cx);
                }
            }
        }).detach();
        if let Some(text) = self.pending_draft_restore.take() {
            input.update(cx, |state, cx| state.set_value(text, window, cx));
        }
        self.chat_draft = self.draft_state(cx);
        self.chat_input = Some(input);
    }

    pub(super) fn chat_targets(&self) -> impl Iterator<Item = &Member> {
        let id = self.active_thread_id();
        let protocol = self.protocol_for_thread(&id);
        let thread = self.data.threads.iter().find(|t| t.id == id);
        self.data.members.iter().filter(move |m| {
            !m.id.trim().is_empty() && !m.is_approver && m.id != "approver"
                && (id == "general" || protocol.map_or_else(
                    || thread.is_some_and(|t| t.members.contains(&m.id)),
                    |p| p.participants.contains_key(&m.id),
                ))
        })
    }

    pub(super) fn send_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_sending || !self.online || self.data.daemon_offline || self.data.approval_config.daemon_offline {
            return;
        }
        let Some(input) = self.chat_input.clone() else {
            return;
        };
        let body = {
            let value = input.read(cx).value();
            value.trim().to_owned()
        };
        let attachments = self.chat_files.clone();
        if body.is_empty() && attachments.is_empty() {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        let thread_id = self.active_thread_id();
        let reply = self.reply.clone();
        let reply_id = reply.as_ref().map(|r| r.0.clone());
        let joint = chat_joint::sends_joint(
            self.multi_mention_default,
            self.draft_joint_override,
            &self.draft_state(cx).mentioned,
        );
        if self.feedback.is_some() {
            self.feedback = None;
        }
        self.chat_sending = true;
        let submitted = body.clone();
        let send_thread = self.send_thread_message_fn.clone();
        let generation = self.generation;
        let sent_thread = thread_id.clone();
        let sent_files = attachments.clone();
        let task = cx.background_executor().spawn(async move {
            let body = if body.is_empty() { "请查看附件" } else { &body };
            (send_thread)(&project_id, &thread_id, body, reply_id.as_deref(), &attachments, joint)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.chat_sending = false;
                if panel.generation != generation {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(created) => {
                        if panel.active_thread_id() != sent_thread {
                            panel.start_fetch(cx);
                            cx.notify();
                            return;
                        }
                        panel.chat_files.retain(|file| !sent_files.contains(file));
                        if panel.reply == reply { panel.reply = None; }
                        if let Some(input) = panel.chat_input.clone().filter(|i| i.read(cx).value().trim() == submitted) {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                            panel.chat_draft = Default::default();
                            panel.mention_index = 0;
                            panel.mention_dismissed = None;
                            panel.draft_joint_override = None;
                        }
                        if panel.follow_deferred
                            && !panel.project_pinned
                            && !panel.chat_input_has_text(cx)
                        {
                            panel.follow_deferred = false;
                            panel.selected_project = None;
                        }
                        panel.chat_anchor_rowid = None;
                        panel.chat_anchor_scroll_pending = false;
                        panel.chat_read_retry_pending = false;
                        panel.pending_chat_bottom = true;
                        panel.feedback_success(Message::WorkspaceTeamsChatSent, cx);
                        // Show the created message at once so Undo is reachable
                        // before the next poll confirms it.
                        if let Some(created) = created {
                            panel.merge_message(created);
                        }
                        panel.start_fetch(cx);
                    }
                    Err(detail) => {
                        let language = crate::gpui_shell::config::ui_language(cx);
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

    /// Advance the personal read cursor for the visible channel. Only runs
    /// while the transcript is rendered at its tail in an active window;
    /// backgrounded windows, hidden panels and history views keep unread.
    /// The request pins the rendered tail's server `seq`, so messages that
    /// arrive before the server handles it remain unread. A failed request is
    /// not remembered as advanced: the next render retries the same tail, and
    /// the poll loop asks for one retry instead of spinning immediately.
    pub(super) fn maybe_advance_thread_read(
        &mut self,
        tail: Option<(String, u64)>,
        cx: &mut Context<Self>,
    ) {
        if !self.active
            || !self.window_active
            || !self.chat_at_tail
            || self.chat_anchor_rowid.is_some()
        {
            return;
        }
        if self.chat_read_inflight.is_some() {
            return;
        }
        if !self.online || self.data.daemon_offline {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        let thread_id = self.active_thread_id();
        let Some(thread) = self.data.threads.iter().find(|thread| thread.id == thread_id) else {
            return;
        };
        if thread.unread_count == 0 {
            return;
        }
        let Some((tail_id, tail_seq)) = tail else { return };
        if tail_seq == 0 {
            return;
        }
        let tail_key = format!("{tail_id}#{tail_seq}");
        if self.chat_read_tail.as_deref() == Some(tail_key.as_str()) {
            return;
        }
        self.chat_read_inflight = Some(thread_id.clone());
        self.chat_read_retry_pending = false;
        let generation = self.generation;
        let mark = self.mark_thread_read_fn.clone();
        let read_thread = thread_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { mark(&project_id, &thread_id, "human", tail_seq) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.chat_read_inflight.as_deref() == Some(read_thread.as_str()) {
                    panel.chat_read_inflight = None;
                }
                if panel.generation != generation {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(cursor) => {
                        if let Some(thread) =
                            panel.data.threads.iter_mut().find(|thread| thread.id == read_thread)
                        {
                            thread.unread_count = cursor.unread_count;
                        }
                        if panel.active
                            && panel.window_active
                            && panel.active_thread_id() == read_thread
                            && panel.chat_anchor_rowid.is_none()
                        {
                            panel.chat_read_tail = Some(tail_key);
                        }
                        panel.chat_read_retry_pending = false;
                        cx.notify();
                    },
                    Err(_) => {
                        // Keep the tail unremembered so a later render retries;
                        // the poll applies the retry flag without a tight loop.
                        panel.chat_read_retry_pending = true;
                    },
                }
            });
        })
        .detach();
    }

    pub(super) fn effective_approval_mode(&self) -> Option<&str> {
        let config = &self.data.approval_config;
        [
            config.mode.as_str(),
            config.approval_mode.as_str(),
            config.approval_engine.mode.as_str(),
        ]
        .into_iter()
        .map(str::trim)
        .find(|mode| !mode.is_empty())
    }

    pub(super) fn approval_params_locked(&self) -> bool {
        self.approval_saving || !self.online || self.data.project.is_none()
    }

    pub(super) fn request_approval_mode(
        &mut self,
        mode: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.approval_saving {
            return;
        }
        if !self.online || self.data.project.is_none() {
            let language = crate::gpui_shell::config::ui_language(cx);
            let msg = format::format_hub_action_error(language, "daemon_unreachable");
            self.settings_feedback = Some((false, msg.clone()));
            self.feedback_error(FeedbackSource::Approval, msg);
            cx.notify();
            return;
        }
        if self
            .effective_approval_mode()
            .is_some_and(|current| normalize_approval_mode(current) == mode)
        {
            return;
        }
        if mode == "auto-all" {
            self.open_auto_all_confirm_dialog(window, cx);
            return;
        }
        self.save_approval_config(
            ApprovalConfigUpdate { mode: Some(mode.to_owned()), ..Default::default() },
            cx,
        );
    }

    /// `auto-all` approves every command without asking, so it only submits
    /// after an explicit danger-confirm dialog. Enter is a no-op.
    fn open_auto_all_confirm_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let language = crate::gpui_shell::config::ui_language(cx);
        let title = language.text(Message::WorkspaceTeamsAutoAllDialogTitle);
        let body = language.text(Message::WorkspaceTeamsAutoAllDialogBody);
        let cancel_label = language.text(Message::CommonCancel);
        let confirm_label = language.text(Message::WorkspaceTeamsAutoAllDialogConfirm);
        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, _| {
            let confirm_owner = owner.clone();
            teams_dialog(dialog, window, 240.0, &scroll, div()
                        .debug_selector(|| "teams-auto-all-dialog".to_owned())
                        .text_sm()
                        .child(body))
                .overlay_closable(true)
                .title(title)
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-auto-all-cancel")
                                .debug_selector(|| "teams-auto-all-cancel".to_owned())
                                .label(cancel_label)
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-auto-all-confirm")
                                .debug_selector(|| "teams-auto-all-confirm".to_owned())
                                .danger()
                                .label(confirm_label)
                                .on_click(move |_, window, cx| {
                                    if let Some(owner) = confirm_owner.upgrade() {
                                        owner.update(cx, |panel, cx| {
                                            panel.save_approval_config(
                                                ApprovalConfigUpdate {
                                                    mode: Some("auto-all".to_owned()),
                                                    ..Default::default()
                                                },
                                                cx,
                                            );
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
                .on_ok(|_, _, _| false)
        });
    }

    pub(super) fn save_approval_config(
        &mut self,
        update: ApprovalConfigUpdate,
        cx: &mut Context<Self>,
    ) {
        if self.approval_saving {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        if self.feedback.is_some() {
            self.feedback = None;
        }
        self.settings_feedback = None;
        self.approval_saving = true;
        let requested_mode = update.mode.clone();
        self.pending_mode = requested_mode.clone();
        let update_fn = self.update_approval_fn.clone();
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { (update_fn)(&project_id, update) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.approval_saving = false;
                panel.pending_mode = None;
                if panel.generation != generation {
                    cx.notify();
                    return;
                }
                let language = crate::gpui_shell::config::ui_language(cx);
                match result {
                    Ok(config) => {
                        let applied = config.applied.clone();
                        let active_mode = [
                            config.mode.as_str(),
                            config.approval_mode.as_str(),
                            config.approval_engine.mode.as_str(),
                        ]
                        .into_iter()
                        .map(str::trim)
                        .find(|m| !m.is_empty())
                        .or(requested_mode.as_deref())
                        .unwrap_or("")
                        .to_owned();
                        panel.data.approval_config = config;
                        let detail = if applied.as_deref() == Some("next_start") {
                            language.text(Message::WorkspaceTeamsSettingsSavedNextStart).to_owned()
                        } else if requested_mode.is_some() && !active_mode.is_empty() {
                            let mode_label = format::approval_mode_label(language, &active_mode);
                            language.format(
                                Message::WorkspaceTeamsSettingsModeUpdated,
                                &[("mode", &mode_label)],
                            )
                        } else {
                            language.text(Message::CommonSaved).to_owned()
                        };
                        panel.settings_feedback = Some((true, detail.clone()));
                        panel.feedback_success_detail(detail, cx);
                        panel.start_fetch(cx);
                    }
                    Err(detail) => {
                        let formatted = format::format_hub_action_error(language, &detail);
                        panel.settings_feedback = Some((false, formatted.clone()));
                        panel.feedback_error(FeedbackSource::Approval, formatted);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn toggle_unattended(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.approval_saving || !self.online || self.data.project.is_none() {
            return;
        }
        self.save_approval_config(
            ApprovalConfigUpdate { unattended_mode: Some(enabled), ..Default::default() },
            cx,
        );
    }

    pub(super) fn open_add_member_dialog(
        &mut self,
        pane_id: Option<i64>,
        adopt: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.adding_member
            || self.data.daemon_offline
            || self.data.approval_config.daemon_offline
            || self.data.project.is_none()
        {
            return;
        }
        self.ensure_cli_catalog(cx);
        let language = crate::gpui_shell::config::ui_language(cx);
        let title = language.text(if adopt {
            Message::WorkspaceTeamsAdoptMemberTitle
        } else {
            Message::WorkspaceTeamsAddMemberTitle
        });
        let confirm_label = language.text(if adopt {
            Message::WorkspaceTeamsAdoptPane
        } else {
            Message::WorkspaceTeamsAddMember
        });
        let cancel_label = language.text(Message::CommonCancel);
        let id_label = language.text(Message::WorkspaceTeamsMemberId).to_owned();
        let role_label = language.text(Message::WorkspaceTeamsMemberRole).to_owned();
        let cli_label = language.text(Message::WorkspaceTeamsCreateCli).to_owned();
        let model_label = language.text(Message::WorkspaceTeamsCreateModel).to_owned();
        let pane_label = language.text(Message::WorkspaceTeamsMemberPane).to_owned();
        let pane_hint = language.text(if adopt {
            Message::WorkspaceTeamsConnectHint
        } else {
            Message::WorkspaceTeamsMemberPaneHint
        }).to_owned();
        let invalid_id = language.text(Message::WorkspaceTeamsMemberInvalidId).to_owned();
        let duplicate_id = language.text(Message::WorkspaceTeamsMemberDuplicateId).to_owned();
        let invalid_pane = language.text(Message::WorkspaceTeamsMemberInvalidPane).to_owned();
        let required_fields = language
            .pick("成员 ID、角色与 CLI 不能为空", "Member ID, role and CLI are required")
            .to_owned();
        let id_placeholder = language.pick("例如 seat-9", "e.g. seat-9");
        let pane_placeholder = language.pick("留空仅加入名册", "Blank for roster only");
        let model_placeholder = language.pick("默认模型", "default");

        let members = self.data.members.clone();
        let existing_ids: Vec<String> = members.iter().map(|member| member.id.clone()).collect();
        let id_initial = if adopt { suggest_member_id(&members, pane_id) } else { String::new() };
        let role_initial = language.text(Message::WorkspaceTeamsMemberDefaultRole).to_owned();
        let cli_initial = members
            .iter()
            .find(|member| member.is_coordinator && !member.cli.trim().is_empty())
            .or_else(|| members.iter().find(|member| !member.cli.trim().is_empty()))
            .map(|member| member.cli.trim().to_owned())
            .unwrap_or_else(|| "qodercli".to_owned());
        let pane_initial = if adopt {
            pane_id.map(|id| id.to_string()).unwrap_or_default()
        } else {
            String::new()
        };

        let id_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(id_placeholder).default_value(id_initial)
        });
        let role_input = cx.new(|cx| {
            InputState::new(window, cx).default_value(role_initial)
        });
        let cli_input = cx.new(|cx| InputState::new(window, cx).default_value(cli_initial));
        let model_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(model_placeholder)
                .default_value("default")
        });
        let pane_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(pane_placeholder)
                .default_value(pane_initial)
        });

        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        // The pane provider reads NebulaWorkspace, which renders this dialog.
        let mut panes = self.pane_choices.as_ref().map(|list| list(cx));
        if !adopt && let Some(choices) = &mut panes {
            choices.insert(0, (String::new(), language.text(Message::WorkspaceTeamsRosterOnly).to_owned()));
        }
        window.open_dialog(cx, move |dialog, window, cx| {
            let muted = cx.theme().muted_foreground;
            let danger = cx.theme().danger;
            let id = id_input.read(cx).value();
            let id = id.trim().to_owned();
            let role = role_input.read(cx).value();
            let role_empty = role.trim().is_empty();
            let cli = cli_input.read(cx).value();
            let panel = owner.upgrade();
            let panel = panel.as_ref().map(|panel| panel.read(cx));
            let catalog = panel.and_then(|panel| panel.cli_catalog.as_deref()).unwrap_or_default();
            let cli_choices = selectors::clis(catalog);
            let cli_empty = !cli_choices.iter().any(|(id, _)| id.eq_ignore_ascii_case(cli.trim()));
            let pane = pane_input.read(cx).value();
            let pane_parsed = parse_member_pane(&pane);
            let invalid_selection = (adopt && pane.is_empty())
                || (!pane.is_empty() && panes.as_ref().is_some_and(|choices| {
                    !choices.iter().any(|(id, _)| id.as_str() == &*pane)
                }));
            let duplicate = !id.is_empty()
                && existing_ids.iter().any(|existing| existing == &id);
            let form_error = if !id.is_empty() && !valid_member_id(&id) {
                Some(invalid_id.clone())
            } else if duplicate {
                Some(duplicate_id.clone())
            } else if cli_empty {
                Some(language.text(Message::WorkspaceTeamsChooseCli).to_owned())
            } else if !id.is_empty() && role_empty {
                Some(required_fields.clone())
            } else if invalid_selection {
                Some(language.text(Message::WorkspaceTeamsConnectHint).to_owned())
            } else if pane_parsed.is_err() {
                Some(invalid_pane.clone())
            } else {
                None
            };
            let can_confirm = valid_member_id(&id)
                && !duplicate
                && !role_empty
                && !cli_empty
                && !invalid_selection
                && pane_parsed.is_ok();

            let confirm_owner = owner.clone();
            let confirm_id = id_input.clone();
            let confirm_role = role_input.clone();
            let confirm_cli = cli_input.clone();
            let confirm_model = model_input.clone();
            let confirm_pane = pane_input.clone();
            let confirm_existing = existing_ids.clone();

            let mut form = v_flex()
                .w_full()
                .gap_2()
                .debug_selector(|| "teams-member-dialog".to_owned())
                .child(member_field(
                    id_label.clone(),
                    "teams-member-id-input",
                    "teams-member-id",
                    Some(&id_input),
                    None,
                    muted,
                ))
                .child(member_field(
                    role_label.clone(),
                    "teams-member-role-input",
                    "teams-member-role",
                    Some(&role_input),
                    Some(selectors::picker("teams-member-role-picker".into(), &role_input,
                        selectors::roles(language), None, true, cx)),
                    muted,
                ))
                .child(member_field(
                    cli_label.clone(),
                    "teams-member-cli-input",
                    "teams-member-cli",
                    None,
                    Some(selectors::picker("teams-member-cli-picker".into(), &cli_input,
                        cli_choices, Some(&model_input), false, cx)),
                    muted,
                ))
                .child(member_field(
                    model_label.clone(),
                    "teams-member-model-input",
                    "teams-member-model",
                    Some(&model_input),
                    Some(selectors::picker("teams-member-model-picker".into(), &model_input,
                        selectors::models(catalog, &cli, language), None, true, cx)),
                    muted,
                ))
                .child(member_field(
                    pane_label.clone(),
                    "teams-member-pane-input",
                    "teams-member-pane",
                    panes.is_none().then_some(&pane_input),
                    panes.clone().map(|choices| selectors::picker("teams-member-pane-picker".into(),
                        &pane_input, choices, None, false, cx)),
                    muted,
                ))
                .child(div().text_xs().text_color(muted).child(pane_hint.clone()));
            if let Some(error) = form_error {
                form = form.child(
                    div()
                        .text_xs()
                        .text_color(danger)
                        .debug_selector(|| "teams-member-form-error".to_owned())
                        .child(error),
                );
            }

            teams_dialog(dialog, window, 500.0, &scroll, form)
                .overlay_closable(true)
                .title(title)
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-add-member-cancel")
                                .debug_selector(|| "teams-add-member-cancel".to_owned())
                                .label(cancel_label)
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-add-member-confirm")
                                .debug_selector(|| "teams-add-member-confirm".to_owned())
                                .disabled(!can_confirm)
                                .label(confirm_label)
                                .on_click(move |_, window, cx| {
                                    let id = confirm_id.read(cx).value().trim().to_owned();
                                    let role = confirm_role.read(cx).value().trim().to_owned();
                                    let cli = confirm_cli.read(cx).value().trim().to_owned();
                                    let model = confirm_model.read(cx).value().trim().to_owned();
                                    let pane_value = confirm_pane.read(cx).value();
                                    let Ok(pane_id) = parse_member_pane(&pane_value) else {
                                        return;
                                    };
                                    if !can_confirm || (adopt && pane_id.is_none())
                                        || !valid_member_id(&id)
                                        || role.is_empty()
                                        || cli.is_empty()
                                        || confirm_existing.iter().any(|existing| existing == &id)
                                    {
                                        return;
                                    }
                                    let member = NewTeamMember {
                                        id,
                                        role,
                                        cli,
                                        model: if model.is_empty() {
                                            "default".to_owned()
                                        } else {
                                            model
                                        },
                                        pane_id,
                                        window_id: None,
                                    };
                                    if let Some(owner) = confirm_owner.upgrade() {
                                        owner.update(cx, |panel, cx| {
                                            panel.add_team_member(member, cx);
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
                .on_ok(|_, _, _| false)
        });
    }

    pub(super) fn add_team_member(&mut self, member: NewTeamMember, cx: &mut Context<Self>) {
        if self.adding_member {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        if self.feedback.is_some() {
            self.feedback = None;
        }
        self.adding_member = true;
        let add_member = self.add_member_fn.clone();
        let generation = self.generation;
        let adopted = member.pane_id.is_some();
        let task = cx
            .background_executor()
            .spawn(async move { (add_member)(&project_id, member) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.adding_member = false;
                if panel.generation != generation {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(
                            if adopted {
                                Message::WorkspaceTeamsMemberAdoptDone
                            } else {
                                Message::WorkspaceTeamsMemberAddDone
                            },
                            cx,
                        );
                        panel.start_fetch(cx);
                    }
                    Err(detail) => panel.feedback_error(FeedbackSource::Member, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
