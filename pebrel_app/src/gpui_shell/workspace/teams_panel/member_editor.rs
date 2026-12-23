//! One member Agent editor for roster rows, group participants and chat avatars.

use super::*;
use crate::teams::MemberModelUpdateOutcome;
use gpui_component::input::Input;

pub(super) struct MemberEditorFeedback {
    pub(super) target: (String, String),
    pub(super) success: bool,
    pub(super) message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApplyTiming {
    Live,
    NextStart,
}

fn apply_timing(
    online: bool,
    daemon_offline: bool,
    member: &Member,
) -> Result<ApplyTiming, Message> {
    if !online {
        return Err(Message::WorkspaceTeamsSettingsModelLockedOffline);
    }
    if is_coordinator(member) && !is_approver(member) {
        return Ok(ApplyTiming::NextStart);
    }
    if is_approver(member) || member.role.eq_ignore_ascii_case("ceo")
        || member.role == "主控"
    {
        return Err(Message::WorkspaceTeamsWorkspaceAgentProtected);
    }
    if member.on_leave {
        return Err(Message::WorkspaceTeamsWorkspaceAgentOnLeave);
    }
    if member.state == "switching_agent" {
        return Err(Message::WorkspaceTeamsSettingsModelLockedSwitching);
    }
    if is_active_state(&member.state)
        || member.current_job_id.is_some()
        || member.waiting_permission
    {
        return Err(Message::WorkspaceTeamsWorkspaceAgentBusy);
    }
    if daemon_offline || matches!(member.state.as_str(), "offline" | "stopped" | "exited") {
        return Ok(ApplyTiming::NextStart);
    }
    if matches!(member.state.as_str(), "idle" | "ready") {
        Ok(ApplyTiming::Live)
    } else {
        Err(Message::WorkspaceTeamsWorkspaceAgentBusy)
    }
}

fn is_coordinator(member: &Member) -> bool {
    member.is_coordinator || member.id == "lead"
}

fn is_approver(member: &Member) -> bool {
    member.is_approver || member.id == "approver"
}

fn editor_agent(member: &Member) -> (&str, &str) {
    member.pending_next_start.as_ref().map_or(
        (member.cli.trim(), model_value(member)),
        |pending| (pending.cli.as_str(), pending.model.as_deref().unwrap_or("default")),
    )
}

fn describe_agent(cli: &str, model: &str, mode: Option<&str>, effort: Option<&str>) -> String {
    [Some(cli), Some(model), mode, effort].into_iter().flatten()
        .filter(|value| !value.is_empty()).collect::<Vec<_>>().join(" · ")
}

fn model_value(member: &Member) -> &str {
    let model = member.model.trim();
    if model.is_empty() { "default" } else { model }
}

fn supports_channel(member: &Member, channel: &str) -> bool {
    if !member.supported_channels.is_empty() {
        return member.supported_channels.iter().any(|supported| supported == channel);
    }
    channel == "pty"
        || match member.cli.to_ascii_lowercase().as_str() {
            "pi" => channel == "rpc",
            "agy" | "claude" | "codex" | "gemini" => channel == "acp",
            _ => false,
        }
}

fn channel_is_current(member: &Member, channel: &str) -> bool {
    format::member_channel(member) == if channel == "pty" { "terminal" } else { channel }
}

impl TeamsPanel {
    pub(super) fn member_agent_button(
        member: &Member,
        approval_model: Option<&crate::teams::ApproverModel>,
        owner: gpui::WeakEntity<Self>,
        cx: &App,
    ) -> Button {
        let language = crate::gpui_shell::config::ui_language(cx);
        let id = member.id.clone();
        let selector = format!("teams-agent-capsule-{id}");
        let cli = if member.cli.trim().is_empty() { "default" } else { member.cli.trim() };
        let model = model_value(member);
        let approval = is_approver(member)
            .then(|| super::settings_dialog::approver_model_capsule_label(approval_model));
        let label = approval.clone().unwrap_or_else(|| format!("{cli} · {model}"));
        let max_width = if approval.is_some() { 190.0 } else { 115.0 };
        let edit = language.format(
            Message::WorkspaceTeamsWorkspaceEditAgentFor,
            &[("member", &format::member_name(member))],
        );
        Button::new(SharedString::from(selector.clone()))
            .small()
            .outline()
            .max_w(px(max_width))
            .min_w_0()
            .flex_shrink_0()
            .child(div().min_w_0().truncate().child(approval.unwrap_or_else(|| cli.to_owned())))
            .child(div().flex_shrink_0().child("✎"))
            .aria_label(format!("{edit} · {label}"))
            .tooltip(format!("{edit} · {label}"))
            .debug_selector(move || selector.clone())
            .on_click(move |_, window, cx| {
                if let Some(panel) = owner.upgrade() {
                    panel.update(cx, |panel, cx| panel.open_member_agent_editor(&id, window, cx));
                }
            })
    }

    pub(super) fn open_member_agent_editor(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        let Some(member) = self.data.members.iter().find(|member| member.id == id) else { return };
        if is_approver(member) {
            self.open_approver_model_editor(window, cx);
            return;
        }
        let name = format::member_name(member);
        let id = id.to_owned();
        let (edit_cli, edit_model) = editor_agent(member);
        let cli = cx.new(|cx| InputState::new(window, cx).default_value(edit_cli));
        let model = cx.new(|cx| InputState::new(window, cx).default_value(edit_model));
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        self.member_editor_feedback = None;
        self.member_editor_page = self.member_editor_page.wrapping_add(1);
        let page = self.member_editor_page;
        let group = self.active_thread_id();
        self.ensure_cli_catalog(cx);
        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let language = crate::gpui_shell::config::ui_language(cx);
            let title =
                language.format(Message::WorkspaceTeamsWorkspaceEditAgentFor, &[("member", &name)]);
            let Some(entity) = owner.upgrade() else {
                return center_modal_dialog(dialog, window, 340.).title(title);
            };
            let panel = entity.read(cx);
            let member = (panel.member_editor_page == page && panel.active_thread_id() == group)
                .then(|| panel.member_editor_target(&project, &id))
                .flatten();
            let busy = panel.switching_models.contains(&(project.clone(), id.clone()));
            let timing = if member.is_some() {
                panel.member_editor_timing(&project, &id)
            } else {
                Err(Message::WorkspaceTeamsWorkspaceAgentChanged)
            };
            let current_channel =
                member.map(|member| format::member_channel_label(language, member)).unwrap_or("—");
            let timing_label = language.text(match timing {
                Ok(ApplyTiming::Live) => Message::WorkspaceTeamsWorkspaceAgentLive,
                Ok(ApplyTiming::NextStart) => Message::WorkspaceTeamsWorkspaceAgentNextStart,
                Err(reason) => reason,
            });
            let selected_cli = cli.read(cx).value().trim().to_owned();
            let typed_model = model.read(cx).value().trim().to_owned();
            let changed = member.is_some_and(|member| {
                (selected_cli.as_str(), typed_model.as_str()) != editor_agent(member)
            });
            let catalog = panel.cli_catalog.as_deref().unwrap_or_default();
            let mut body = v_flex()
                .gap_2()
                .w_full()
                .debug_selector(|| "teams-member-agent-dialog".into())
                .child(views::detail_row(
                    language.text(Message::WorkspaceTeamsWorkspaceAgentChannel),
                    current_channel.to_owned(),
                    cx.theme().muted_foreground,
                ))
                .child(views::detail_row(
                    language.text(Message::WorkspaceTeamsWorkspaceAgentTiming),
                    timing_label.to_owned(),
                    cx.theme().muted_foreground,
                ));
            if let Some(member) = member.filter(|member| is_coordinator(member)) {
                let state = if panel.data.daemon_offline || matches!(member.state.as_str(), "offline" | "stopped" | "exited") {
                    "当前配置（离线）"
                } else {
                    "当前运行"
                };
                let muted = cx.theme().muted_foreground;
                body = body.child(views::detail_row(state, describe_agent(
                    &member.cli, model_value(member), member.mode.as_deref(), member.effort.as_deref(),
                ), muted));
                if let Some(pending) = &member.pending_next_start {
                    body = body.child(views::detail_row("待生效", describe_agent(
                        &pending.cli, pending.model.as_deref().unwrap_or("default"),
                        pending.mode.as_deref(), pending.effort.as_deref(),
                    ), muted));
                }
                body = body.child(div().text_xs().child("重启主控或团队后生效。"));
            }
            if timing.is_ok() || busy {
                body = body
                    .child(div().child(language.text(Message::WorkspaceTeamsWorkspaceAgentCli)))
                    .child(selectors::picker(
                        "teams-member-agent-cli".into(),
                        &cli,
                        selectors::clis(catalog),
                        Some(&model),
                        false,
                        cx,
                    ))
                    .child(div().child(language.text(Message::WorkspaceTeamsWorkspaceAgentModel)))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .debug_selector(|| "teams-member-agent-model-input".into())
                                    .child(Input::new(&model).w_full()),
                            )
                            .child(selectors::picker(
                                "teams-member-agent-model".into(),
                                &model,
                                selectors::models(catalog, &selected_cli, language),
                                None,
                                true,
                                cx,
                            )),
                    );
            } else if let Some(member) = member {
                body = body
                    .child(views::detail_row(
                        language.text(Message::WorkspaceTeamsWorkspaceAgentCli),
                        member.cli.clone(),
                        cx.theme().muted_foreground,
                    ))
                    .child(views::detail_row(
                        language.text(Message::WorkspaceTeamsWorkspaceAgentModel),
                        model_value(member).to_owned(),
                        cx.theme().muted_foreground,
                    ));
            }
            if timing.is_ok()
                && !panel.data.daemon_offline
                && let Some(member) = member.filter(|member| !is_coordinator(member))
            {
                let mut channels = h_flex().gap_1();
                for channel in ["pty", "acp", "rpc"]
                    .into_iter()
                    .filter(|channel| supports_channel(member, channel))
                {
                    let active = channel_is_current(member, channel);
                    let owner = owner.clone();
                    let project = project.clone();
                    let id = id.clone();
                    channels = channels.child(
                        selectors::selectable_chip(
                            format!("teams-member-agent-channel-{channel}"),
                            active,
                        )
                        .debug_selector(move || format!("teams-member-agent-channel-{channel}"))
                        .label(channel.to_ascii_uppercase())
                        .disabled(active || changed || busy)
                        .on_click(move |_, _, cx| {
                            if let Some(panel) = owner.upgrade() {
                                panel.update(cx, |panel, cx| {
                                    panel.submit_member_channel(&project, &id, channel, cx)
                                });
                            }
                        }),
                    );
                }
                body = body.child(channels);
            }
            if busy {
                body =
                    body.child(div().child(language.text(Message::WorkspaceTeamsSettingsSaving)));
            } else if let Some(feedback) = panel
                .member_editor_feedback
                .as_ref()
                .filter(|feedback| member.is_some() && feedback.target.0 == project && feedback.target.1 == id)
            {
                let color = if feedback.success { cx.theme().success } else { cx.theme().danger };
                body = body.child(
                    div()
                        .text_color(color)
                        .debug_selector(|| "teams-member-agent-feedback".into())
                        .child(feedback.message.clone()),
                );
            }
            let owner = owner.clone();
            let project = project.clone();
            let id = id.clone();
            let cli = cli.clone();
            let model = model.clone();
            teams_dialog(dialog, window, 360., &scroll, body)
                .title(title)
                .overlay_closable(true)
                .on_ok(|_, _, _| false)
                .footer(
                    DialogFooter::new().child(div().flex_1()).child(
                        Button::new("teams-member-agent-apply")
                            .primary()
                            .label(language.text(if timing == Ok(ApplyTiming::NextStart) {
                                Message::WorkspaceTeamsSettingsModelSaveOffline
                            } else {
                                Message::WorkspaceTeamsSettingsModelApply
                            }))
                            .debug_selector(|| "teams-member-agent-apply".into())
                            .disabled(busy || timing.is_err() || !changed || typed_model.is_empty())
                            .on_click(move |_, _, cx| {
                                let cli = cli.read(cx).value().trim().to_owned();
                                let model = model.read(cx).value().trim().to_owned();
                                if let Some(panel) = owner.upgrade() {
                                    panel.update(cx, |panel, cx| {
                                        panel.submit_member_agent(&project, &id, cli, model, cx)
                                    });
                                }
                            }),
                    ),
                )
        });
    }

    fn member_editor_target(&self, project: &str, id: &str) -> Option<&Member> {
        self.data.project.as_ref().filter(|bound| bound.id == project)?;
        self.data.members.iter().find(|member| member.id == id)
    }

    fn member_editor_timing(&self, project: &str, id: &str) -> Result<ApplyTiming, Message> {
        let member = self
            .member_editor_target(project, id)
            .ok_or(Message::WorkspaceTeamsWorkspaceAgentChanged)?;
        apply_timing(self.online, self.data.daemon_offline, member)
    }

    fn submit_member_agent(
        &mut self,
        project: &str,
        id: &str,
        cli: String,
        model: String,
        cx: &mut Context<Self>,
    ) {
        let language = crate::gpui_shell::config::ui_language(cx);
        let timing = match self.member_editor_timing(project, id) {
            Ok(timing) => timing,
            Err(reason) => {
                self.member_editor_feedback = Some(MemberEditorFeedback {
                    target: (project.to_owned(), id.to_owned()),
                    success: false,
                    message: language.text(reason).to_owned(),
                });
                cx.notify();
                return;
            },
        };
        if model.is_empty()
            || self
                .member_editor_target(project, id)
                .is_some_and(|member| (cli.as_str(), model.as_str()) == editor_agent(member))
        {
            return;
        }
        let key = (project.to_owned(), id.to_owned());
        if !self.switching_models.insert(key.clone()) {
            return;
        }
        self.member_editor_feedback = None;
        let request = self.switch_member_model_fn.clone();
        let coordinator = self.member_editor_target(project, id).is_some_and(is_coordinator);
        let endpoint = self.endpoint.clone();
        let generation = self.generation;
        let page = self.member_editor_page;
        let group = self.active_thread_id();
        let lookup = key.clone();
        let submitted_cli = cli.clone();
        let submitted_model = model.clone();
        let task = cx.background_executor().spawn(async move {
            if coordinator {
                let client = endpoint.map(crate::teams::HubClient::new)
                    .unwrap_or_else(fetch::default_hub_client);
                return client.stage_next_start_agent(&lookup.0, &lookup.1, &submitted_cli, &submitted_model)
                    .map(|agent| (MemberModelUpdateOutcome::SavedNextStart, Some(agent)))
                    .map_err(|error| error.to_string());
            }
            request(&lookup.0, &lookup.1, &submitted_cli, &submitted_model, timing == ApplyTiming::Live)
                .map(|outcome| (outcome, None))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.switching_models.remove(&key);
                if panel.generation != generation
                    || panel.member_editor_target(&key.0, &key.1).is_none()
                {
                    return;
                }
                let current_editor = panel.member_editor_page == page && panel.active_thread_id() == group;
                match result {
                    Ok((outcome, staged)) => {
                        let cancelled = staged.as_ref().is_some_and(|result| result.pending_next_start.is_none());
                        let effective_cli = panel
                            .member_editor_target(&key.0, &key.1)
                            .map(
                                |member| {
                                    if cli.is_empty() { member.cli.clone() } else { cli.clone() }
                                },
                            )
                            .unwrap_or_default();
                        let name = panel
                            .member_editor_target(&key.0, &key.1)
                            .map(format::member_name)
                            .unwrap_or_default();
                        if let Some(member) =
                            panel.data.members.iter_mut().find(|member| member.id == key.1)
                        {
                            if let Some(staged) = staged {
                                member.pending_next_start = staged.pending_next_start;
                                member.cli = staged.current_live.cli;
                                member.model = staged.current_live.model.unwrap_or_default();
                                member.mode = staged.current_live.mode;
                                member.effort = staged.current_live.effort;
                            } else {
                                if !cli.is_empty() && member.cli != cli {
                                    member.cli = cli;
                                    member.channel = None;
                                    member.rpc = false;
                                    member.supported_channels.clear();
                                }
                                member.model = model.clone();
                            }
                        }
                        panel.reconcile_agent_stream(cx);
                        let agent = if effective_cli.is_empty() {
                            model
                        } else {
                            format!("{effective_cli} · {model}")
                        };
                        let detail = match outcome {
                            MemberModelUpdateOutcome::HotSwitched => {
                                Message::WorkspaceTeamsWorkspaceAgentApplied
                            },
                            MemberModelUpdateOutcome::SavedNextStart => {
                                Message::WorkspaceTeamsWorkspaceAgentSaved
                            },
                        };
                        let detail = if cancelled {
                            "已取消主控待生效配置".to_owned()
                        } else {
                            language.format(detail, &[("name", &name), ("agent", &agent)])
                        };
                        if current_editor {
                            panel.member_editor_feedback = Some(MemberEditorFeedback {
                                target: key,
                                success: true,
                                message: detail.clone(),
                            });
                        }
                        panel.feedback_success_detail(detail, cx);
                        panel.start_fetch(cx);
                    },
                    Err(raw) => {
                        let error = format::format_hub_action_error(language, &raw);
                        if current_editor {
                            panel.member_editor_feedback = Some(MemberEditorFeedback {
                                target: key,
                                success: false,
                                message: error.clone(),
                            });
                        }
                        panel.feedback_error(FeedbackSource::Member, error);
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn submit_member_channel(
        &mut self,
        project: &str,
        id: &str,
        channel: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Ok(timing) = self.member_editor_timing(project, id) else { return };
        if self.data.daemon_offline
            || self.member_editor_target(project, id).is_none_or(|member| {
                is_coordinator(member) || !supports_channel(member, channel) || channel_is_current(member, channel)
            })
        {
            return;
        }
        let Some(endpoint) = self.endpoint.clone() else { return };
        let key = (project.to_owned(), id.to_owned());
        if !self.switching_models.insert(key.clone()) {
            return;
        }
        self.member_editor_feedback = None;
        let lookup = key.clone();
        let generation = self.generation;
        let page = self.member_editor_page;
        let group = self.active_thread_id();
        let task = cx.background_executor().spawn(async move {
            HubClient::new(endpoint).set_member_channel(
                &lookup.0,
                &lookup.1,
                channel,
                timing == ApplyTiming::Live,
            )
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.switching_models.remove(&key);
                if panel.generation != generation {
                    return;
                }
                let Some(member) = panel.member_editor_target(&key.0, &key.1) else { return };
                let language = crate::gpui_shell::config::ui_language(cx);
                let (success, message) = match result {
                    Ok(restarted) => {
                        let name = format::member_name(member);
                        let label = if restarted {
                            Message::WorkspaceTeamsWorkspaceAgentChannelFeedback
                        } else {
                            Message::WorkspaceTeamsWorkspaceAgentChannelSaved
                        };
                        panel.start_fetch(cx);
                        (
                            true,
                            language.format(
                                label,
                                &[("member", &name), ("channel", &channel.to_ascii_uppercase())],
                            ),
                        )
                    },
                    Err(error) => {
                        (false, format::format_hub_action_error(language, &error.to_string()))
                    },
                };
                if panel.member_editor_page == page && panel.active_thread_id() == group {
                    panel.member_editor_feedback =
                        Some(MemberEditorFeedback { target: key, success, message });
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(all(test, feature = "gpui-test-support"))]
mod tests {
    use super::*;

    #[gpui::test]
    fn member_submit_rechecks_live_constraints_and_project_identity(cx: &mut gpui::TestAppContext) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sent = calls.clone();
        cx.update(|cx| {
            let panel = cx.new(TeamsPanel::new);
            panel.update(cx, |panel, cx| {
                panel.online = true;
                panel.data.project =
                    Some(ProjectSummary { id: "one".into(), ..Default::default() });
                let worker =
                    Member { id: "worker".into(), state: "idle".into(), ..Default::default() };
                panel.data.members = vec![worker.clone()];
                panel.switch_member_model_fn = Arc::new(move |_, _, _, _, _| {
                    sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Ok(MemberModelUpdateOutcome::HotSwitched)
                });
                assert_eq!(panel.member_editor_timing("one", "worker"), Ok(ApplyTiming::Live));
                for (project, member, expected) in [
                    (
                        "one",
                        Member { state: "running".into(), ..worker.clone() },
                        Message::WorkspaceTeamsWorkspaceAgentBusy,
                    ),
                    (
                        "one",
                        Member { is_approver: true, ..worker.clone() },
                        Message::WorkspaceTeamsWorkspaceAgentProtected,
                    ),
                    (
                        "one",
                        Member { on_leave: true, ..worker.clone() },
                        Message::WorkspaceTeamsWorkspaceAgentOnLeave,
                    ),
                    ("other", worker, Message::WorkspaceTeamsWorkspaceAgentChanged),
                ] {
                    panel.data.members[0] = member;
                    panel.submit_member_agent(project, "worker", "pi".into(), "new".into(), cx);
                    let language = crate::gpui_shell::config::ui_language(cx);
                    let feedback = panel.member_editor_feedback.as_ref().unwrap();
                    assert!(!feedback.success);
                    assert_eq!(feedback.message, language.text(expected));
                    assert!(panel.switching_models.is_empty());
                }
            });
        });
        cx.run_until_parked();
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}
