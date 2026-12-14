//! Member lifecycle actions and dialogs for the teams panel: restart,
//! resume, bind, approval conpty toggle, dismiss and stop.

use super::*;

impl TeamsPanel {
    /// Restart one offline member. The id stays in `restarting` until the hub
    /// answers, so a second click while a restart is in flight is a no-op.
    pub(super) fn restart_member(&mut self, project_id: String, member_id: String, cx: &mut Context<Self>) {
        self.resume_member(project_id, member_id, false, cx);
    }

    pub(super) fn resume_member(&mut self, project_id: String, member_id: String, quota_retry: bool, cx: &mut Context<Self>) {
        if !self.restarting.insert(member_id.clone()) {
            return;
        }
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let restart = self.restart_member_fn.clone();
        let generation = self.generation;
        let lookup = member_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move {
                if quota_retry {
                    fetch::retry_member_quota(&project_id, &member_id)
                } else {
                    (restart)(&project_id, &member_id)
                }
            });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.restarting.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(if quota_retry {
                            Message::WorkspaceTeamsQuotaRetryDone
                        } else {
                            Message::WorkspaceTeamsRestartDone
                        }, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => {
                        if quota_retry {
                            panel.feedback_error(FeedbackSource::QuotaRetry, detail);
                            panel.start_fetch(cx);
                        } else {
                            panel.feedback_error(FeedbackSource::Restart, detail);
                        }
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Bind a member onto the pane the user is looking at. Unlike restart this
    /// never spawns a Tab; the hub rewrites the member→pane binding after the
    /// Runtime verifies the target. Without a focused pane the hub resolves the
    /// current pane server-side. The id stays in `binding` until the hub answers.
    pub(super) fn bind_member(&mut self, project_id: String, member_id: String, cx: &mut Context<Self>) {
        if !self.binding.insert(member_id.clone()) {
            return;
        }
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let bind = self.bind_member_fn.clone();
        let bind_current = self.bind_current_member_fn.clone();
        let pane_id = self.active_pane_id;
        let generation = self.generation;
        let lookup = member_id.clone();
        let task = cx.background_executor().spawn(async move {
            match pane_id {
                Some(pane_id) => (bind)(&project_id, &member_id, pane_id, None),
                None => (bind_current)(&project_id, &member_id),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.binding.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(Message::WorkspaceTeamsBindDone, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Bind, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Bind a member to an explicit pane the user types. The hub still checks
    /// the target with the Runtime, so a stale id surfaces as the usual bind
    /// error instead of a silent rebind.
    pub(super) fn open_bind_pane_dialog(        &mut self,
        project_id: String,
        member_id: String,
        member_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = crate::gpui_shell::config::ui_language(cx);
        let title = language.format(
            Message::WorkspaceTeamsBindPaneTitle,
            &[("name", &member_name)],
        );
        let hint = language.text(Message::WorkspaceTeamsBindPaneHint).to_owned();
        let placeholder = language.text(Message::WorkspaceTeamsBindPanePlaceholder).to_owned();
        let invalid = language.text(Message::WorkspaceTeamsBindPaneInvalid).to_owned();
        let cancel_label = language.text(Message::CommonCancel).to_owned();
        let confirm_label = language.text(Message::WorkspaceTeamsBindPaneAction).to_owned();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let dialog_input = input.clone();
            let value = dialog_input.read(cx).value();
            let trimmed = value.trim().to_owned();
            let parsed = parse_pane_id(&trimmed);
            let invalid_hint =
                (!trimmed.is_empty() && parsed.is_none()).then(|| invalid.clone());
            let confirm_owner = owner.clone();
            let confirm_project = project_id.clone();
            let confirm_member = member_id.clone();
            let confirm_input = dialog_input.clone();
            center_modal_dialog(dialog, window, 320.0)
                .close_button(false)
                .overlay_closable(true)
                .keyboard(true)
                .title(title.clone())
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(hint.clone()),
                        )
                        .child(
                            div()
                                .debug_selector(|| "teams-bind-pane-input".to_owned())
                                .w_full()
                                .child(
                                    Input::new(&dialog_input)
                                        .w_full()
                                        .accessibility_id("teams-bind-pane-id"),
                                ),
                        )
                        .when_some(invalid_hint, |column, invalid| {
                            column.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .debug_selector(|| "teams-bind-pane-invalid".to_owned())
                                    .child(invalid),
                            )
                        }),
                )
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-bind-pane-cancel")
                                .debug_selector(|| "teams-bind-pane-cancel".to_owned())
                                .label(cancel_label.clone())
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-bind-pane-confirm")
                                .debug_selector(|| "teams-bind-pane-confirm".to_owned())
                                .disabled(parsed.is_none())
                                .label(confirm_label.clone())
                                .on_click(move |_, window, cx| {
                                    let Some(pane_id) =
                                        parse_pane_id(confirm_input.read(cx).value().trim())
                                    else {
                                        return;
                                    };
                                    if let Some(panel) = confirm_owner.upgrade() {
                                        panel.update(cx, |panel, cx| {
                                            panel.bind_member_to_pane(
                                                confirm_project.clone(),
                                                confirm_member.clone(),
                                                pane_id,
                                                cx,
                                            );
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
                // Enter never binds: only the validated button acts.
                .on_ok(|_, _, _| false)
        });
    }

    /// Bind one member to an already-validated pane id. Unlike restart this
    /// never spawns a Tab; the hub rewrites the binding after the Runtime
    /// verifies the target. The id stays in `binding` until the hub answers.
    pub(super) fn bind_member_to_pane(        &mut self,
        project_id: String,
        member_id: String,
        pane_id: i64,
        cx: &mut Context<Self>,
    ) {
        if !self.binding.insert(member_id.clone()) {
            return;
        }
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let bind = self.bind_member_fn.clone();
        let generation = self.generation;
        let lookup = member_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (bind)(&project_id, &member_id, pane_id, None) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.binding.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(Message::WorkspaceTeamsBindDone, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Bind, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Open or close the approver ConPTY fallback pane through the dedicated
    /// lifecycle endpoint. The hub validates the target and returns the refreshed
    /// approval config; the panel adopts it and re-polls to catch the pane event.
    pub(super) fn toggle_approval_conpty(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.conpty_busy {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        self.conpty_busy = true;
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let toggle = self.toggle_conpty_fn.clone();
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { (toggle)(&project_id, enabled) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.generation != generation {
                    return;
                }
                panel.conpty_busy = false;
                match result {
                    Ok(config) => {
                        panel.data.approval_config = config;
                        panel.feedback_success(Message::WorkspaceTeamsConptyUpdated, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => {
                        panel.feedback_error(FeedbackSource::Approval, detail);
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Stop one member: the hub closes its pane, requeues its running jobs and
    /// marks it offline while team.json keeps the roster. The id stays in
    /// `stopping` until the hub answers, so a repeat confirm is a no-op.
    pub(super) fn open_dismiss_dialog(        &mut self,
        project_id: String,
        member_id: String,
        member_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = crate::gpui_shell::config::ui_language(cx);
        let is_zh = language.code().starts_with("zh");
        let title = if is_zh {
            format!("开除成员「{member_name}」？")
        } else {
            format!("Dismiss {member_name}?")
        };
        let body = if is_zh {
            "将关闭其窗格、退回进行中的任务，并永久从 team.json 移出团队。".to_owned()
        } else {
            "Closes the pane, requeues active jobs, and removes this seat from team.json.".to_owned()
        };
        let cancel_label = language.text(Message::CommonCancel).to_owned();
        let confirm_label = if is_zh { "确认开除" } else { "Dismiss" }.to_owned();
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, _| {
            let confirm_owner = owner.clone();
            let confirm_project = project_id.clone();
            let confirm_member = member_id.clone();
            center_modal_dialog(dialog, window, 200.0)
                .close_button(false)
                .overlay_closable(true)
                .keyboard(true)
                .title(title.clone())
                .child(div().text_sm().child(body.clone()))
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-dismiss-cancel")
                                .label(cancel_label.clone())
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-dismiss-confirm")
                                .danger()
                                .label(confirm_label.clone())
                                .on_click(move |_, window, cx| {
                                    if let Some(panel) = confirm_owner.upgrade() {
                                        panel.update(cx, |panel, cx| {
                                            panel.leave_or_dismiss_member(
                                                confirm_project.clone(),
                                                confirm_member.clone(),
                                                true,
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

    pub(super) fn leave_or_dismiss_member(        &mut self,
        project_id: String,
        member_id: String,
        dismiss: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.stopping.insert(member_id.clone()) {
            return;
        }
        self.feedback = None;
        let generation = self.generation;
        let lookup = member_id.clone();
        let success_message = if dismiss {
            Message::WorkspaceTeamsDismissDone
        } else {
            Message::WorkspaceTeamsStopDone
        };
        let endpoint_opt = self.endpoint.clone();
        let task = cx.background_executor().spawn(async move {
            let endpoint = endpoint_opt
                .or_else(|| crate::teams::discover_hub(crate::teams::default_home().as_deref()))
                .unwrap_or_else(|| HubEndpoint { url: "http://127.0.0.1:4318".to_owned() });
            let client = HubClient::new(endpoint);
            if dismiss {
                client.dismiss_member(&project_id, &member_id).map_err(|e| e.to_string())
            } else {
                client.leave_member(&project_id, &member_id).map_err(|e| e.to_string())
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.stopping.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(success_message, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Stop, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn stop_member(&mut self, project_id: String, member_id: String, cx: &mut Context<Self>) {
        if !self.stopping.insert(member_id.clone()) {
            return;
        }
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let stop = self.stop_member_fn.clone();
        let generation = self.generation;
        let lookup = member_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (stop)(&project_id, &member_id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.stopping.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(Message::WorkspaceTeamsStopDone, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Stop, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
