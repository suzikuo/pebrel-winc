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
    let label_debug = format!("{selector}-label-{label}");
    v_flex()
        .w_full()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .debug_selector(move || label_debug.clone())
                .child(label),
        )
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
                if panel.release_deferred_follow(cx) {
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
        self.chat_input = Some(input);
        self.chat_draft = self.draft_state(cx);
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
        let Some(key) = self.draft_key() else { return };
        self.update_revoked_reply();
        let submitted = self.draft_snapshot(cx);
        if submitted.text.trim_end().is_empty() && submitted.files.is_empty() {
            return;
        }
        if submitted.reply.as_ref().is_some_and(|(_, summary)| summary == chat_follow::REVOKED_REPLY) {
            self.feedback_error(FeedbackSource::Chat, "原消息已撤回，请取消引用后重试".into());
            cx.notify();
            return;
        }
        let draft = self.draft_state(cx);
        let joint = chat_joint::sends_joint(self.multi_mention_default, submitted.joint_override, &draft.mentioned);
        let recipients = self.cold_chat_recipients(&key.1, submitted.text.trim_end());
        if recipients.is_empty() {
            self.send_prepared_chat(key, submitted, joint, Vec::new(), window, cx);
        } else {
            self.confirm_cold_send(key, submitted, joint, recipients, window, cx);
        }
    }

    pub(super) fn send_prepared_chat(
        &mut self,
        key: chat_follow::DraftKey,
        submitted: chat_follow::SavedDraft,
        joint: bool,
        reset_members: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chat_sending || !self.online || self.data.daemon_offline || self.data.approval_config.daemon_offline {
            return;
        }
        let (project_id, thread_id) = key.clone();
        let body = submitted.text.trim_end().to_owned();
        let attachments = submitted.files.clone();
        let reply_id = submitted.reply.as_ref().map(|reply| reply.0.clone());
        let root = self.data.project.as_ref().map(|project| PathBuf::from(&project.root)).unwrap_or_default();
        let endpoint = self.endpoint.clone();
        let reset = self.reset_chat_session_fn.clone();
        if self.feedback.is_some() {
            self.feedback = None;
        }
        self.chat_sending = true;
        let send_thread = self.send_thread_message_fn.clone();
        let task = cx.background_executor().spawn(async move {
            if let Some(file) = attachments.iter().find(|file| !root.join(file).is_file()) {
                return Err(format!("附件无法访问，请移除或重新选择：{file}"));
            }
            for member in reset_members {
                reset(endpoint.clone(), &project_id, &member)
                    .map_err(|error| format!("{member} 重置失败，草稿已保留：{error}"))?;
            }
            let body = if body.is_empty() { "请查看附件" } else { &body };
            (send_thread)(&project_id, &thread_id, body, reply_id.as_deref(), &attachments, joint)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.chat_sending = false;
                let still_visible = panel.draft_key().as_ref() == Some(&key);
                match result {
                    Ok(created) => {
                        panel.acknowledge_draft_send(&key, &submitted, cx);
                        if !still_visible {
                            cx.notify();
                            return;
                        }
                        if panel.pending_draft_restore.is_some() && panel.chat_input.is_some() {
                            panel.ensure_chat_input(window, cx);
                        }
                        panel.release_deferred_follow(cx);
                        panel.chat_anchor_rowid = None;
                        panel.chat_anchor_scroll_pending = false;
                        panel.chat_anchor_live = None;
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
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let confirm_owner = owner.clone();
            teams_dialog(dialog, window, cx, 240.0, &scroll, div()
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
        let role_choices = selectors::roles(language);
        let picker = selectors::DialogPickerState::with_ime_inputs(
            cx,
            &[&id_input, &role_input, &model_input, &pane_input],
        );
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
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

            let role_input_sel = role_input.clone();
            let on_role_select: selectors::SelectFn = Rc::new(move |value, window, cx| {
                if &*role_input_sel.read(cx).value() != value.as_str() {
                    role_input_sel.update(cx, |state, cx| state.set_value(value, window, cx));
                    window.refresh();
                }
            });
            let role_option_sel: selectors::OptionSelectorFn =
                Rc::new(|value| format!("teams-member-role-picker-option-{value}"));

            let cli_value = cli_input.read(cx).value().to_string();
            let cli_label_current = cli_choices
                .iter()
                .find(|(value, _)| value == &cli_value)
                .map(|(_, label)| label.clone())
                .unwrap_or_else(|| cli_value.clone());
            let cli_input_sel = cli_input.clone();
            let model_reset = model_input.clone();
            let on_cli_select: selectors::SelectFn = Rc::new(move |value, window, cx| {
                if &*cli_input_sel.read(cx).value() != value.as_str() {
                    cli_input_sel.update(cx, |state, cx| state.set_value(value, window, cx));
                    model_reset.update(cx, |state, cx| state.set_value("default", window, cx));
                    window.refresh();
                }
            });
            let cli_option_sel: selectors::OptionSelectorFn =
                Rc::new(|value| format!("teams-member-cli-picker-option-{value}"));

            let model_choices = selectors::models(catalog, &cli, language);
            let model_input_sel = model_input.clone();
            let on_model_select: selectors::SelectFn = Rc::new(move |value, window, cx| {
                if &*model_input_sel.read(cx).value() != value.as_str() {
                    model_input_sel.update(cx, |state, cx| state.set_value(value, window, cx));
                    window.refresh();
                }
            });
            let model_option_sel: selectors::OptionSelectorFn =
                Rc::new(|value| format!("teams-member-model-picker-option-{value}"));

            let pane_value = pane_input.read(cx).value().to_string();
            let pane_choices = panes.clone();
            let pane_label_current = pane_choices
                .as_ref()
                .and_then(|choices| {
                    choices
                        .iter()
                        .find(|(value, _)| value == &pane_value)
                        .map(|(_, label)| label.clone())
                })
                .unwrap_or_else(|| pane_value.clone());
            let pane_input_sel = pane_input.clone();
            let on_pane_select: selectors::SelectFn = Rc::new(move |value, window, cx| {
                if &*pane_input_sel.read(cx).value() != value.as_str() {
                    pane_input_sel.update(cx, |state, cx| state.set_value(value, window, cx));
                    window.refresh();
                }
            });
            let pane_option_sel: selectors::OptionSelectorFn =
                Rc::new(|value| format!("teams-member-pane-picker-option-{value}"));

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
                    None,
                    Some(selectors::combo_field_picker(
                        "teams-member-role-picker".into(),
                        &picker,
                        &role_input,
                        "teams-member-role",
                        role_choices.clone(),
                        on_role_select,
                        role_option_sel,
                        role_label.clone(),
                        cx,
                    )),
                    muted,
                ))
                .child(member_field(
                    cli_label.clone(),
                    "teams-member-cli-input",
                    "teams-member-cli",
                    None,
                    Some(selectors::field_picker(
                        "teams-member-cli-picker".into(),
                        &picker,
                        cli_value,
                        cli_label_current,
                        cli_choices.clone(),
                        false,
                        on_cli_select,
                        cli_option_sel,
                        None,
                        cx,
                    )),
                    muted,
                ))
                .child(member_field(
                    model_label.clone(),
                    "teams-member-model-input",
                    "teams-member-model",
                    None,
                    Some(selectors::combo_field_picker(
                        "teams-member-model-picker".into(),
                        &picker,
                        &model_input,
                        "teams-member-model",
                        model_choices,
                        on_model_select,
                        model_option_sel,
                        model_label.clone(),
                        cx,
                    )),
                    muted,
                ))
                .child(member_field(
                    pane_label.clone(),
                    "teams-member-pane-input",
                    "teams-member-pane",
                    panes.is_none().then_some(&pane_input),
                    pane_choices.map(|choices| {
                        selectors::field_picker(
                            "teams-member-pane-picker".into(),
                            &picker,
                            pane_value,
                            pane_label_current,
                            choices,
                            false,
                            on_pane_select,
                            pane_option_sel,
                            None,
                            cx,
                        )
                    }),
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

            dialog::teams_dialog_with_picker(
                dialog,
                window,
                cx,
                500.0,
                &scroll,
                Some(&picker),
                form,
            )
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
