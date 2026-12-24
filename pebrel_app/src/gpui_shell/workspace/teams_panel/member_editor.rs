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
    format::is_coordinator(member)
}

fn is_approver(member: &Member) -> bool {
    format::is_approver(member)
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

fn context_limit_value(key: &str) -> Option<u64> {
    match key {
        "default" => None,
        "128000" => Some(128_000),
        "256000" => Some(256_000),
        "512000" => Some(512_000),
        "1000000" => Some(1_000_000),
        other => other.parse::<u64>().ok(),
    }
}

fn context_limit_label(value: Option<u64>) -> String {
    match value {
        None => "默认（跟随模型）".to_owned(),
        Some(128_000) => "128K".to_owned(),
        Some(256_000) => "256K".to_owned(),
        Some(512_000) => "512K".to_owned(),
        Some(1_000_000) => "1M".to_owned(),
        Some(value) if value % 1000 == 0 => format!("{}K", value / 1000),
        Some(value) => value.to_string(),
    }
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
        Self::member_agent_button_sized(member, approval_model, 128.0, owner, cx)
    }

    pub(super) fn member_agent_button_sized(
        member: &Member,
        approval_model: Option<&crate::teams::ApproverModel>,
        width: f32,
        owner: gpui::WeakEntity<Self>,
        cx: &App,
    ) -> Button {
        let language = crate::gpui_shell::config::ui_language(cx);
        let id = member.id.clone();
        let selector = format!("teams-agent-capsule-{id}");
        let cli = if member.cli.trim().is_empty() { "default" } else { member.cli.trim() };
        let full_model = model_value(member);
        let short_model = format::short_model_name(full_model);
        let approver = is_approver(member);
        let (capsule_label, full_label) = if approver {
            (
                super::settings_dialog::approver_model_short_label(approval_model),
                super::settings_dialog::approver_model_capsule_label(approval_model),
            )
        } else {
            (format!("{cli} · {short_model}"), format!("{cli} · {full_model}"))
        };
        let edit = language.format(
            Message::WorkspaceTeamsWorkspaceEditAgentFor,
            &[("member", &format::member_name(member))],
        );
        Button::new(SharedString::from(selector.clone()))
            .small()
            .outline()
            .w(px(width))
            .h(px(28.0))
            .min_w_0()
            .flex_shrink_0()
            .child(div().flex_1().min_w_0().truncate().text_xs().child(capsule_label))
            .child(div().flex_shrink_0().text_xs().child("✎"))
            .aria_label(format!("{edit} · {full_label}"))
            .tooltip(format!("{edit} · {full_label}"))
            .debug_selector(move || selector.clone())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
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
        let initial_limit = member.configured_context_limit_tokens;
        let cli = cx.new(|cx| InputState::new(window, cx).default_value(edit_cli));
        let model = cx.new(|cx| InputState::new(window, cx).default_value(edit_model));
        let context_limit = cx.new(|_| initial_limit);
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        cx.observe(&context_limit, |_, _, cx| cx.notify()).detach();
        self.member_editor_feedback = None;
        self.member_editor_page = self.member_editor_page.wrapping_add(1);
        let page = self.member_editor_page;
        let group = self.active_thread_id();
        self.ensure_cli_catalog(cx);
        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        let picker = selectors::DialogPickerState::with_ime_inputs(cx, &[&model]);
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
            let selected_limit = *context_limit.read(cx);
            let agent_changed = member.is_some_and(|member| {
                (selected_cli.as_str(), typed_model.as_str()) != editor_agent(member)
            });
            let limit_changed = member
                .is_some_and(|member| selected_limit != member.configured_context_limit_tokens);
            let changed = agent_changed || limit_changed;
            let can_edit_context_limit =
                panel.online && member.is_some_and(|member| !is_approver(member));
            let limit_only = !agent_changed && limit_changed;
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
                let cli_choices = selectors::clis(catalog);
                let cli_label = cli_choices
                    .iter()
                    .find(|(value, _)| value == &selected_cli)
                    .map(|(_, label)| label.clone())
                    .unwrap_or_else(|| selected_cli.clone());
                let cli_input = cli.clone();
                let model_reset = model.clone();
                let on_cli_select: selectors::SelectFn = Rc::new(move |value, window, cx| {
                    if &*cli_input.read(cx).value() != value.as_str() {
                        cli_input.update(cx, |state, cx| {
                            state.set_value(value, window, cx);
                        });
                        model_reset.update(cx, |state, cx| {
                            state.set_value("default", window, cx);
                        });
                        window.refresh();
                    }
                });
                let cli_option_sel: selectors::OptionSelectorFn =
                    Rc::new(|value| format!("teams-member-agent-cli-option-{value}"));

                let model_choices = selectors::models(catalog, &selected_cli, language);
                let model_input_sel = model.clone();
                let on_model_select: selectors::SelectFn = Rc::new(move |value, window, cx| {
                    if &*model_input_sel.read(cx).value() != value.as_str() {
                        model_input_sel.update(cx, |state, cx| {
                            state.set_value(value, window, cx);
                        });
                        window.refresh();
                    }
                });
                let model_option_sel: selectors::OptionSelectorFn =
                    Rc::new(|value| format!("teams-member-agent-model-option-{value}"));
                let model_open = picker.is_open("teams-member-agent-model");
                let model_toggle_focus = picker.trigger_focus("teams-member-agent-model", cx);
                let model_picker = picker.clone();
                let model_ime = model.clone();
                let theme = cx.theme();
                let model_field_border = if model_open { theme.ring } else { theme.input };
                let model_field_bg = theme.popover;
                let model_ring = theme.ring;
                let model_hover = theme.secondary.opacity(0.6);
                let model_icon_color = theme.muted_foreground;
                let model_toggle_enabled = !model_choices.is_empty();
                let model_current = typed_model.clone();
                let close_picker_on_input = picker.clone();
                let model_key_picker = picker.clone();
                let model_key_choices = model_choices.clone();
                let model_key_current = model_current.clone();
                let model_key_select = on_model_select.clone();
                let model_key_option = model_option_sel.clone();
                let model_key_focus = model_toggle_focus.clone();
                let model_key_ime = model_ime.clone();
                let model_field = selectors::measure_field(
                    "teams-member-agent-model".into(),
                    &picker,
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .h(px(32.0))
                        .items_center()
                        .rounded_md()
                        .border_1()
                        .border_color(model_field_border)
                        .bg(model_field_bg)
                        .in_focus(move |style| style.border_color(model_ring))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "teams-member-agent-model-input".into())
                                .capture_any_mouse_down(move |_, window, cx| {
                                    // Entering the text input dismisses any open dropdown so Enter submits/edits instead of selecting a list item.
                                    if close_picker_on_input.is_open("teams-member-agent-model") {
                                        close_picker_on_input.close(false, window, cx);
                                    }
                                })
                                .child(Input::new(&model).appearance(false).w_full()),
                        )
                        .child(
                            h_flex()
                                .id("teams-member-agent-model")
                                .track_focus(&model_toggle_focus)
                                .tab_index(0)
                                .role(gpui::Role::Button)
                                .aria_label(language.text(Message::WorkspaceTeamsWorkspaceAgentModel))
                                .tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(
                                        language.text(Message::WorkspaceTeamsWorkspaceAgentModel),
                                    )
                                    .build(window, cx)
                                })
                                .debug_selector(|| "teams-member-agent-model".into())
                                .h_full()
                                .w(px(28.0))
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .rounded_r_md()
                                .border_l_1()
                                .border_color(theme.border)
                                .when(model_toggle_enabled, |btn| {
                                    btn.cursor_pointer()
                                        .hover(move |style| style.bg(model_hover))
                                        .on_key_down(move |event, window, cx| {
                                            if selectors::is_activate_key(event, true) {
                                                cx.stop_propagation();
                                                model_key_picker.toggle(
                                                    "teams-member-agent-model".into(),
                                                    model_key_choices.clone(),
                                                    model_key_current.clone(),
                                                    model_key_select.clone(),
                                                    model_key_option.clone(),
                                                    Some(model_key_focus.clone()),
                                                    Some(model_key_ime.clone()),
                                                    window,
                                                    cx,
                                                );
                                            }
                                        })
                                        .on_click(move |_, window, cx| {
                                            model_picker.toggle(
                                                "teams-member-agent-model".into(),
                                                model_choices.clone(),
                                                model_current.clone(),
                                                on_model_select.clone(),
                                                model_option_sel.clone(),
                                                Some(model_toggle_focus.clone()),
                                                Some(model_ime.clone()),
                                                window,
                                                cx,
                                            );
                                        })
                                })
                                .child(
                                    Icon::new(if model_open {
                                        IconName::ChevronUp
                                    } else {
                                        IconName::ChevronDown
                                    })
                                    .xsmall()
                                    .text_color(model_icon_color),
                                ),
                        ),
                );
                body = body
                    .child(div().child(language.text(Message::WorkspaceTeamsWorkspaceAgentCli)))
                    .child(selectors::field_picker(
                        "teams-member-agent-cli".into(),
                        &picker,
                        selected_cli.clone(),
                        cli_label,
                        cli_choices,
                        false,
                        on_cli_select,
                        cli_option_sel,
                        None,
                        cx,
                    ))
                    .child(div().child(language.text(Message::WorkspaceTeamsWorkspaceAgentModel)))
                    .child(model_field);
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
            if let Some(member) = member.filter(|member| !is_approver(member)) {
                let _ = member;
                let current_value = match selected_limit {
                    Some(value) => value.to_string(),
                    None => "default".to_owned(),
                };
                let display_label = context_limit_label(selected_limit);
                let choices: selectors::Choices = vec![
                    ("default".into(), "默认（跟随模型）".into()),
                    ("128000".into(), "128K".into()),
                    ("256000".into(), "256K".into()),
                    ("512000".into(), "512K".into()),
                    ("1000000".into(), "1M".into()),
                ];
                let limit_entity = context_limit.clone();
                let on_limit_select: selectors::SelectFn = Rc::new(move |value, window, cx| {
                    let next = context_limit_value(&value);
                    limit_entity.update(cx, |state, cx| {
                        *state = next;
                        cx.notify();
                    });
                    window.refresh();
                });
                let limit_option_sel: selectors::OptionSelectorFn =
                    Rc::new(|value| format!("teams-member-agent-context-limit-option-{value}"));
                body = body
                    .child(div().child("上下文上限"))
                    .child(selectors::field_picker(
                        "teams-member-agent-context-limit".into(),
                        &picker,
                        current_value,
                        display_label,
                        choices,
                        !can_edit_context_limit,
                        on_limit_select,
                        limit_option_sel,
                        None,
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("未设置沿用模型原生上限；超限且空闲时自动压缩（不超过模型真实上限）"),
                    );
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
            let context_limit = context_limit.clone();
            let apply_enabled = !busy
                && ((timing.is_ok() && agent_changed && !typed_model.is_empty())
                    || (can_edit_context_limit
                        && limit_changed
                        && (!agent_changed || !typed_model.is_empty())));
            let apply_label = language.text(if limit_only {
                Message::WorkspaceTeamsSettingsModelApply
            } else if timing == Ok(ApplyTiming::NextStart) {
                Message::WorkspaceTeamsSettingsModelSaveOffline
            } else {
                Message::WorkspaceTeamsSettingsModelApply
            });
            dialog::teams_dialog_with_picker(dialog, window, cx, 360., &scroll, Some(&picker), body)
                .title(title)
                .overlay_closable(true)
                .footer(
                    DialogFooter::new().child(div().flex_1()).child(
                        Button::new("teams-member-agent-apply")
                            .primary()
                            .label(apply_label)
                            .debug_selector(|| "teams-member-agent-apply".into())
                            .disabled(!apply_enabled)
                            .on_click(move |_, _, cx| {
                                let cli = cli.read(cx).value().trim().to_owned();
                                let model = model.read(cx).value().trim().to_owned();
                                let limit = *context_limit.read(cx);
                                if let Some(panel) = owner.upgrade() {
                                    panel.update(cx, |panel, cx| {
                                        let (agent_changed, limit_changed) = panel
                                            .member_editor_target(&project, &id)
                                            .map_or((false, false), |member| {
                                                (
                                                    (cli.as_str(), model.as_str()) != editor_agent(member),
                                                    limit != member.configured_context_limit_tokens,
                                                )
                                            });
                                        match (agent_changed, limit_changed) {
                                            (false, true) => panel.submit_member_context_limit(
                                                &project, &id, limit, None, cx,
                                            ),
                                            (true, false) => panel.submit_member_agent(
                                                &project, &id, cli, model, cx,
                                            ),
                                            (true, true) => panel.submit_member_context_limit(
                                                &project,
                                                &id,
                                                limit,
                                                Some((cli, model)),
                                                cx,
                                            ),
                                            (false, false) => {},
                                        }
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

    fn submit_member_context_limit(
        &mut self,
        project: &str,
        id: &str,
        limit: Option<u64>,
        then_agent: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        let Some(member) = self.member_editor_target(project, id) else { return };
        if is_approver(member) || !self.online {
            return;
        }
        if then_agent.is_none() && member.configured_context_limit_tokens == limit {
            return;
        }
        let key = (project.to_owned(), id.to_owned());
        if !self.switching_models.insert(key.clone()) {
            return;
        }
        self.member_editor_feedback = None;
        let endpoint = self.endpoint.clone();
        let lookup = key.clone();
        let generation = self.generation;
        let page = self.member_editor_page;
        let group = self.active_thread_id();
        let task = cx.background_executor().spawn(async move {
            let client = endpoint.map(HubClient::new).unwrap_or_else(fetch::default_hub_client);
            client
                .update_member_context_limit(&lookup.0, &lookup.1, limit)
                .map_err(|error| error.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let mut proceed_agent = false;
            let _ = this.update(cx, |panel, cx| {
                panel.switching_models.remove(&key);
                if panel.generation != generation {
                    return;
                }
                if panel.member_editor_target(&key.0, &key.1).is_none() {
                    return;
                }
                let language = crate::gpui_shell::config::ui_language(cx);
                let current_editor = panel.member_editor_page == page && panel.active_thread_id() == group;
                match result {
                    Ok(updated) => {
                        if let Some(member) = panel.data.members.iter_mut().find(|member| member.id == key.1) {
                            member.configured_context_limit_tokens = updated.configured_context_limit_tokens;
                            member.context_limit_tokens = updated.context_limit_tokens;
                        }
                        panel.reconcile_agent_stream(cx);
                        panel.start_fetch(cx);
                        let message = match limit {
                            None => "已恢复跟随模型默认上限（即时生效）".to_owned(),
                            Some(_) => format!(
                                "已更新上下文上限为 {}（即时生效）",
                                context_limit_label(limit)
                            ),
                        };
                        if current_editor {
                            panel.member_editor_feedback = Some(MemberEditorFeedback {
                                target: key.clone(),
                                success: true,
                                message,
                            });
                        }
                        proceed_agent = then_agent.is_some();
                    },
                    Err(raw) => {
                        let error = format::format_hub_action_error(language, &raw);
                        if current_editor {
                            panel.member_editor_feedback = Some(MemberEditorFeedback {
                                target: key.clone(),
                                success: false,
                                message: error.clone(),
                            });
                        }
                        panel.feedback_error(FeedbackSource::Member, error);
                    },
                }
                cx.notify();
            });
            if proceed_agent && let Some((cli, model)) = then_agent {
                let _ = this.update(cx, |panel, cx| {
                    panel.submit_member_agent(&key.0, &key.1, cli, model, cx);
                });
            }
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

    #[test]
    fn context_limit_labels_cover_presets_and_custom_values() {
        assert_eq!(context_limit_label(None), "默认（跟随模型）");
        assert_eq!(context_limit_label(Some(128_000)), "128K");
        assert_eq!(context_limit_label(Some(256_000)), "256K");
        assert_eq!(context_limit_label(Some(512_000)), "512K");
        assert_eq!(context_limit_label(Some(1_000_000)), "1M");
        assert_eq!(context_limit_label(Some(300_000)), "300K");
        assert_eq!(context_limit_label(Some(300_500)), "300500");
        assert_eq!(context_limit_value("default"), None);
        assert_eq!(context_limit_value("512000"), Some(512_000));
        assert_eq!(context_limit_value("300000"), Some(300_000));
    }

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
