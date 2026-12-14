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
    input: &Entity<InputState>,
    muted: gpui::Hsla,
) -> gpui::AnyElement {
    v_flex()
        .w_full()
        .gap_1()
        .child(div().text_xs().text_color(muted).child(label))
        .child(
            div()
                .debug_selector(move || selector.to_owned())
                .w_full()
                .child(Input::new(input).w_full().accessibility_id(accessibility)),
        )
        .into_any_element()
}

impl TeamsPanel {
    pub(super) fn ensure_chat_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_input.is_some() {
            return;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let placeholder = language.text(Message::WorkspaceTeamsChatPlaceholder);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        cx.observe(&input, |_, _, cx| cx.notify()).detach();
        self.chat_input = Some(input);
    }

    pub(super) fn resolve_chat_recipient(&self) -> Option<String> {
        let members = || self.data.members.iter().filter(|member| !member.id.trim().is_empty());
        if let Some(selected) = self.chat_recipient.as_deref() {
            if members().any(|member| member.id == selected) {
                return Some(selected.to_owned());
            }
        }
        members()
            .find(|member| member.is_coordinator)
            .or_else(|| members().next())
            .map(|member| member.id.clone())
    }

    pub(super) fn set_chat_recipient(&mut self, id: String, cx: &mut Context<Self>) {
        if self.chat_recipient.as_deref() == Some(id.as_str()) {
            return;
        }
        self.chat_recipient = Some(id);
        cx.notify();
    }

    pub(super) fn send_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_sending {
            return;
        }
        let Some(input) = self.chat_input.clone() else {
            return;
        };
        let body = {
            let value = input.read(cx).value();
            value.trim().to_owned()
        };
        if body.is_empty() {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        let Some(to_id) = self.resolve_chat_recipient() else {
            return;
        };
        if self.feedback.is_some() {
            self.feedback = None;
        }
        self.chat_sending = true;
        let send = self.send_message_fn.clone();
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { (send)(&project_id, &to_id, &body) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.chat_sending = false;
                if panel.generation != generation {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(()) => {
                        if let Some(input) = panel.chat_input.clone() {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        panel.feedback_success(Message::WorkspaceTeamsChatSent, cx);
                        panel.start_fetch(cx);
                    }
                    Err(detail) => panel.feedback_error(FeedbackSource::Chat, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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
        self.approval_saving
            || self.data.daemon_offline
            || self.data.approval_config.daemon_offline
            || !self.online
            || self.data.project.is_none()
    }

    pub(super) fn request_approval_mode(
        &mut self,
        mode: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.approval_params_locked() {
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
        window.open_dialog(cx, move |dialog, window, _| {
            let confirm_owner = owner.clone();
            center_modal_dialog(dialog, window, 240.0)
                .close_button(false)
                .overlay_closable(true)
                .keyboard(true)
                .title(title)
                .child(
                    div()
                        .debug_selector(|| "teams-auto-all-dialog".to_owned())
                        .text_sm()
                        .child(body),
                )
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
        self.approval_saving = true;
        let update_fn = self.update_approval_fn.clone();
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { (update_fn)(&project_id, update) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.approval_saving = false;
                if panel.generation != generation {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(config) => {
                        panel.data.approval_config = config;
                        panel.feedback_success(Message::CommonSaved, cx);
                        panel.start_fetch(cx);
                    }
                    Err(detail) => panel.feedback_error(FeedbackSource::Approval, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn toggle_unattended(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.approval_params_locked() {
            return;
        }
        self.save_approval_config(
            ApprovalConfigUpdate { unattended_mode: Some(enabled), ..Default::default() },
            cx,
        );
    }

    pub(super) fn open_timeout_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.approval_params_locked() {
            return;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let title = language.text(Message::WorkspaceTeamsParamsTimeoutTitle);
        let hint = language.text(Message::WorkspaceTeamsParamsTimeoutHint);
        let invalid = language.text(Message::WorkspaceTeamsParamsTimeoutInvalid);
        let cancel_label = language.text(Message::CommonCancel);
        let confirm_label = language.text(Message::CommonSave);
        let current = self.data.approval_config.escalation.timeout_sec;
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0–86400")
                .default_value(current.to_string())
        });
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let dialog_input = input.clone();
            let value = dialog_input.read(cx).value();
            let parsed = parse_timeout_sec(&value);
            let invalid_hint = parsed.is_none().then(|| invalid.to_owned());
            let confirm_owner = owner.clone();
            let confirm_input = dialog_input.clone();
            center_modal_dialog(dialog, window, 260.0)
                .close_button(false)
                .overlay_closable(true)
                .keyboard(true)
                .title(title)
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .debug_selector(|| "teams-params-timeout-dialog".to_owned())
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(hint),
                        )
                        .child(
                            div()
                                .debug_selector(|| "teams-timeout-input".to_owned())
                                .w_full()
                                .child(
                                    Input::new(&dialog_input)
                                        .w_full()
                                        .accessibility_id("teams-timeout-value"),
                                ),
                        )
                        .when_some(invalid_hint, |column, invalid| {
                            column.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .debug_selector(|| "teams-timeout-invalid".to_owned())
                                    .child(invalid),
                            )
                        }),
                )
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-timeout-cancel")
                                .debug_selector(|| "teams-timeout-cancel".to_owned())
                                .label(cancel_label)
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-timeout-confirm")
                                .debug_selector(|| "teams-timeout-confirm".to_owned())
                                .disabled(parsed.is_none())
                                .label(confirm_label)
                                .on_click(move |_, window, cx| {
                                    let value = confirm_input.read(cx).value();
                                    let Some(seconds) = parse_timeout_sec(&value) else {
                                        return;
                                    };
                                    if let Some(owner) = confirm_owner.upgrade() {
                                        owner.update(cx, |panel, cx| {
                                            panel.save_approval_config(
                                                ApprovalConfigUpdate {
                                                    timeout_sec: Some(seconds),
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
        let pane_hint = language.text(Message::WorkspaceTeamsMemberPaneHint).to_owned();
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
        window.open_dialog(cx, move |dialog, window, cx| {
            let muted = cx.theme().muted_foreground;
            let danger = cx.theme().danger;
            let id = id_input.read(cx).value();
            let id = id.trim().to_owned();
            let role = role_input.read(cx).value();
            let role_empty = role.trim().is_empty();
            let cli = cli_input.read(cx).value();
            let cli_empty = cli.trim().is_empty();
            let pane = pane_input.read(cx).value();
            let pane_parsed = parse_member_pane(&pane);
            let duplicate = !id.is_empty()
                && existing_ids.iter().any(|existing| existing == &id);
            let form_error = if !id.is_empty() && !valid_member_id(&id) {
                Some(invalid_id.clone())
            } else if duplicate {
                Some(duplicate_id.clone())
            } else if !id.is_empty() && (role_empty || cli_empty) {
                Some(required_fields.clone())
            } else if pane_parsed.is_err() {
                Some(invalid_pane.clone())
            } else {
                None
            };
            let can_confirm = valid_member_id(&id)
                && !duplicate
                && !role_empty
                && !cli_empty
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
                    &id_input,
                    muted,
                ))
                .child(member_field(
                    role_label.clone(),
                    "teams-member-role-input",
                    "teams-member-role",
                    &role_input,
                    muted,
                ))
                .child(member_field(
                    cli_label.clone(),
                    "teams-member-cli-input",
                    "teams-member-cli",
                    &cli_input,
                    muted,
                ))
                .child(member_field(
                    model_label.clone(),
                    "teams-member-model-input",
                    "teams-member-model",
                    &model_input,
                    muted,
                ))
                .child(member_field(
                    pane_label.clone(),
                    "teams-member-pane-input",
                    "teams-member-pane",
                    &pane_input,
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

            center_modal_dialog(dialog, window, 500.0)
                .close_button(false)
                .overlay_closable(true)
                .keyboard(true)
                .title(title)
                .child(form)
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
                                    if !valid_member_id(&id)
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
