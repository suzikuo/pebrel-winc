//! Member lifecycle actions and dialogs for the teams panel: restart,
//! resume, bind, dismiss and stop.

use super::*;

impl TeamsPanel {
    /// Explicit lifecycle actions for the drawer member detail. Protected
    /// seats never expose stop/leave/dismiss; approver pages use their own
    /// engine summary instead. Visibility mirrors the context menu and hides
    /// every hub-backed action while the daemon snapshot is offline.
    pub(super) fn render_member_actions(
        &self,
        member: &Member,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let project_id = self.data.project.as_ref()?.id.clone();
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let coordinator = format::is_coordinator(member);
        let approver = format::is_approver(member);
        if approver || !self.online || self.data.daemon_offline {
            return None;
        }
        let stoppable = !coordinator;
        let offline = member.state == "offline";
        let quota_paused = member.quota_paused();
        let on_leave = member.on_leave;
        let pane_id = member.pane_id;
        let restarting = self.restarting.contains(&member.id);
        let binding = self.binding.contains(&member.id);
        let stopping = self.stopping.contains(&member.id);
        let member_name = format::member_name(member);
        let mut actions: Vec<gpui::AnyElement> = Vec::new();

        if stoppable && (pane_id.is_some() || !offline) {
            let pid = project_id.clone();
            let mid = member.id.clone();
            let name = member_name.clone();
            let label = language.text(if stopping {
                Message::WorkspaceTeamsStopMemberStopping
            } else {
                Message::WorkspaceTeamsStopMember
            });
            actions.push(
                Button::new("teams-detail-member-stop")
                    .small()
                    .outline()
                    .label(label)
                    .disabled(stopping)
                    .debug_selector(|| "teams-detail-member-stop".to_owned())
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.open_stop_dialog(
                            pid.clone(),
                            mid.clone(),
                            name.clone(),
                            window,
                            cx,
                        );
                    }))
                    .into_any_element(),
            );
        }
        if stoppable && !on_leave {
            let pid = project_id.clone();
            let mid = member.id.clone();
            actions.push(
                Button::new("teams-detail-member-leave")
                    .small()
                    .outline()
                    .label(language.text(Message::WorkspaceTeamsFreezeMember))
                    .disabled(stopping)
                    .debug_selector(|| "teams-detail-member-leave".to_owned())
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.leave_or_dismiss_member(pid.clone(), mid.clone(), false, cx);
                    }))
                    .into_any_element(),
            );
        }
        if quota_paused || (offline && !coordinator) {
            let pid = project_id.clone();
            let mid = member.id.clone();
            let label = language.text(if quota_paused {
                if restarting {
                    Message::WorkspaceTeamsQuotaRetrying
                } else {
                    Message::WorkspaceTeamsQuotaRetry
                }
            } else if restarting {
                Message::WorkspaceTeamsRestarting
            } else {
                Message::WorkspaceTeamsRestartMember
            });
            actions.push(
                Button::new("teams-detail-member-restart")
                    .small()
                    .outline()
                    .label(label)
                    .disabled(restarting)
                    .debug_selector(|| "teams-detail-member-restart".to_owned())
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.resume_member(pid.clone(), mid.clone(), quota_paused, cx);
                    }))
                    .into_any_element(),
            );
        }
        {
            let pid = project_id.clone();
            let mid = member.id.clone();
            let label = language.text(if binding {
                Message::WorkspaceTeamsBinding
            } else {
                Message::WorkspaceTeamsBindCurrentPane
            });
            actions.push(
                Button::new("teams-detail-member-bind")
                    .small()
                    .outline()
                    .label(label)
                    .disabled(binding)
                    .debug_selector(|| "teams-detail-member-bind".to_owned())
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.bind_member(pid.clone(), mid.clone(), cx);
                    }))
                    .into_any_element(),
            );
        }
        {
            let pid = project_id.clone();
            let mid = member.id.clone();
            let name = member_name.clone();
            actions.push(
                Button::new("teams-detail-member-bind-pane")
                    .small()
                    .outline()
                    .label(language.text(Message::WorkspaceTeamsBindSpecifiedPane))
                    .disabled(binding)
                    .debug_selector(|| "teams-detail-member-bind-pane".to_owned())
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.open_bind_pane_dialog(
                            pid.clone(),
                            mid.clone(),
                            name.clone(),
                            window,
                            cx,
                        );
                    }))
                    .into_any_element(),
            );
        }
        if stoppable {
            let pid = project_id.clone();
            let mid = member.id.clone();
            let name = member_name.clone();
            actions.push(
                Button::new("teams-detail-member-remove")
                    .small()
                    .danger()
                    .label(language.text(Message::WorkspaceTeamsRemoveMember))
                    .disabled(stopping)
                    .debug_selector(|| "teams-detail-member-remove".to_owned())
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.open_dismiss_dialog(
                            pid.clone(),
                            mid.clone(),
                            name.clone(),
                            window,
                            cx,
                        );
                    }))
                    .into_any_element(),
            );
        }
        if actions.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .debug_selector(|| "teams-detail-member-actions".to_owned())
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("成员操作"),
                )
                .child(h_flex().w_full().min_w_0().flex_wrap().gap_1().children(actions))
                .into_any_element(),
        )
    }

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
        let scroll = gpui::ScrollHandle::new();
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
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
            teams_dialog(dialog, window, cx, 320.0, &scroll, v_flex()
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
                        }))
                .overlay_closable(true)
                .title(title.clone())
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
        let title = language.format(Message::WorkspaceTeamsRemoveTitle, &[("name", &member_name)]);
        let body = language.text(Message::WorkspaceTeamsRemoveBody).to_owned();
        let cancel_label = language.text(Message::CommonCancel).to_owned();
        let confirm_label = language.text(Message::WorkspaceTeamsRemoveMember).to_owned();
        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let confirm_owner = owner.clone();
            let confirm_project = project_id.clone();
            let confirm_member = member_id.clone();
            teams_dialog(dialog, window, cx, 200.0, &scroll, div().text_sm().child(body.clone()))
                .overlay_closable(true)
                .title(title.clone())
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-dismiss-cancel")
                                .debug_selector(|| "teams-dismiss-cancel".to_owned())
                                .label(cancel_label.clone())
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-dismiss-confirm")
                                .danger()
                                .debug_selector(|| "teams-dismiss-confirm".to_owned())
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
            Message::WorkspaceTeamsFreezeDone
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
