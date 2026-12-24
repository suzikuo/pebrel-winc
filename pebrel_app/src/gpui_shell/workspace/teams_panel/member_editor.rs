//! One member Agent editor for roster rows, group participants and chat avatars.

use super::*;
use crate::teams::{MemberAgentSelection, MemberSettingsResult, MemberSettingsUpdate};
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

pub(super) fn context_limit_label(value: Option<u64>) -> String {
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

fn supports_channel_for_cli(cli: &str, member: &Member, catalog: &[crate::teams::TeamCli], channel: &str) -> bool {
    if cli.eq_ignore_ascii_case(&member.cli) && !member.supported_channels.is_empty() {
        return member.supported_channels.iter().any(|supported| supported == channel);
    }
    if let Some(entry) = catalog.iter().find(|entry| entry.id.eq_ignore_ascii_case(cli) && !entry.supported_channels.is_empty()) {
        return entry.supported_channels.iter().any(|supported| supported == channel);
    }
    channel == "pty" || match cli.to_ascii_lowercase().as_str() {
        "pi" => channel == "rpc",
        "agy" | "claude" | "codex" | "gemini" => channel == "acp",
        _ => false,
    }
}

const CHANNELS: [&str; 3] = ["rpc", "acp", "pty"];
const TTL_OPTIONS: [(Option<u64>, &str); 7] = [
    (None, "跟随模型默认"), (Some(300_000), "5m"), (Some(900_000), "15m"),
    (Some(1_800_000), "30m"), (Some(3_300_000), "55m"), (Some(3_600_000), "60m"),
    (Some(0), "关闭"),
];
const KEEPALIVE_OPTIONS: [(Option<bool>, &str); 3] = [
    (None, "跟随团队默认"), (Some(true), "开启"), (Some(false), "关闭"),
];

fn current_channel(member: &Member) -> &'static str {
    match format::member_channel(member) {
        "terminal" => "pty",
        channel => channel,
    }
}

fn compatible_channel(cli: &str, member: &Member, catalog: &[crate::teams::TeamCli], current: &str) -> &'static str {
    CHANNELS.into_iter().find(|channel| *channel == current && supports_channel_for_cli(cli, member, catalog, channel))
        .or_else(|| CHANNELS.into_iter().find(|channel| supports_channel_for_cli(cli, member, catalog, channel)))
        .unwrap_or("pty")
}

fn option_picker<T: Copy + PartialEq + 'static>(
    id: &'static str,
    picker: &selectors::DialogPickerState,
    state: Entity<Option<T>>,
    options: &'static [(Option<T>, &str)],
    label: String,
    disabled: bool,
    cx: &App,
) -> impl IntoElement + use<T> {
    let selected = options.iter().position(|(value, _)| value == state.read(cx));
    let choices = options.iter().enumerate().map(|(index, (_, label))| (index.to_string(), (*label).to_owned())).collect();
    selectors::field_picker(
        id.into(), picker, selected.map(|index| index.to_string()).unwrap_or_default(),
        label, choices, disabled,
        Rc::new(move |value, window, cx| {
            if let Some((next, _)) = value.parse::<usize>().ok().and_then(|index| options.get(index)) {
                state.update(cx, |value, cx| { *value = *next; cx.notify(); });
                window.refresh();
            }
        }),
        Rc::new(move |value| format!("{id}-option-{value}")), None, cx,
    )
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
        let initial_channel = current_channel(member);
        let initial_ttl = member.configured_cache_ttl_ms;
        let initial_keepalive = member.configured_keepalive_enabled;
        let context_limit = cx.new(|_| initial_limit);
        let channel = cx.new(|_| initial_channel);
        let ttl = cx.new(|_| initial_ttl);
        let keepalive = cx.new(|_| initial_keepalive);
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
            let channel_label =
                member.map(|member| format::member_channel_label(language, member)).unwrap_or("—");
            let timing_label = language.text(match timing {
                Ok(ApplyTiming::Live) => Message::WorkspaceTeamsWorkspaceAgentLive,
                Ok(ApplyTiming::NextStart) => Message::WorkspaceTeamsWorkspaceAgentNextStart,
                Err(reason) => reason,
            });
            let selected_cli = cli.read(cx).value().trim().to_owned();
            let typed_model = model.read(cx).value().trim().to_owned();
            let selected_limit = *context_limit.read(cx);
            let catalog = panel.cli_catalog.as_deref().unwrap_or_default();
            let selected_channel = member.map_or("pty", |member| {
                compatible_channel(&selected_cli, member, catalog, channel.read(cx))
            });
            let selected_ttl = *ttl.read(cx);
            let selected_keepalive = *keepalive.read(cx);
            let agent_changed = member.is_some_and(|member| {
                (selected_cli.as_str(), typed_model.as_str()) != editor_agent(member)
                    || (!is_coordinator(member) && selected_channel != current_channel(member))
            });
            let settings_changed = member.is_some_and(|member| {
                selected_limit != member.configured_context_limit_tokens
                    || selected_ttl != member.configured_cache_ttl_ms
                    || selected_keepalive != member.configured_keepalive_enabled
            });
            let can_edit_settings = panel.online && member.is_some_and(|member| !is_approver(member));
            let mut body = v_flex()
                .gap_2()
                .w_full()
                .debug_selector(|| "teams-member-agent-dialog".into())
                .child(views::detail_row(
                    language.text(Message::WorkspaceTeamsWorkspaceAgentChannel),
                    channel_label.to_owned(),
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
                let channel_reset = channel.clone();
                let member_for_cli = member.cloned();
                let channel_catalog = catalog.to_vec();
                let on_cli_select: selectors::SelectFn = Rc::new(move |value, window, cx| {
                    if &*cli_input.read(cx).value() != value.as_str() {
                        if let Some(member) = &member_for_cli {
                            let next = compatible_channel(&value, member, &channel_catalog, channel_reset.read(cx));
                            channel_reset.update(cx, |channel, cx| { *channel = next; cx.notify(); });
                        }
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
            if timing.is_ok() && let Some(member) = member.filter(|member| !is_coordinator(member)) {
                let mut channels = h_flex().gap_1();
                for choice in CHANNELS.into_iter().filter(|choice| supports_channel_for_cli(&selected_cli, member, catalog, choice)) {
                    let active = choice == selected_channel;
                    let channel = channel.clone();
                    channels = channels.child(
                        selectors::selectable_chip(format!("teams-member-agent-channel-{choice}"), active)
                            .debug_selector(move || format!("teams-member-agent-channel-{choice}"))
                            .label(choice.to_ascii_uppercase())
                            .disabled(active || busy)
                            .on_click(move |_, window, cx| {
                                channel.update(cx, |value, cx| { *value = choice; cx.notify(); });
                                window.refresh();
                            }),
                    );
                }
                body = body.child(channels);
            }
            if member.is_some_and(|member| !is_approver(member)) {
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
                        !can_edit_settings || busy,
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
            if let Some(member) = member {
                let selected_ttl_label = match selected_ttl {
                    None => TTL_OPTIONS[0].1.to_owned(),
                    Some(value) => ttl_label(value),
                };
                let effective_ttl = member.cache_ttl_ms.map(ttl_label).unwrap_or_else(|| "关闭".into());
                let source = match member.cache_ttl_source.as_deref() {
                    Some("member:team.json") => "成员配置",
                    Some("model:cli-catalog") => "模型默认",
                    Some("baseline") => "团队默认",
                    _ => "当前策略",
                };
                let keepalive_label = KEEPALIVE_OPTIONS.iter().find(|(value, _)| *value == selected_keepalive).unwrap().1;
                body = body
                    .child(div().child("缓存过期重置 TTL"))
                    .child(option_picker("teams-member-agent-cache-ttl", &picker, ttl.clone(), TTL_OPTIONS.as_slice(), selected_ttl_label, !can_edit_settings || busy, cx))
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).child(format!("当前生效 {effective_ttl} · {source}")))
                    .child(div().child("缓存保活"))
                    .child(option_picker("teams-member-agent-keepalive", &picker, keepalive.clone(), KEEPALIVE_OPTIONS.as_slice(), keepalive_label.into(), !can_edit_settings || busy, cx))
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).child(match member.keepalive_enabled {
                        Some(true) => "当前已开启",
                        Some(false) => "当前已关闭",
                        None => "当前状态未知",
                    }));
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
            let apply_enabled = !busy && (agent_changed || settings_changed)
                && (!agent_changed || (timing.is_ok() && !typed_model.is_empty() && !selected_cli.is_empty()));
            let apply_label = language.text(if agent_changed && timing == Ok(ApplyTiming::NextStart) {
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
                                if let Some(panel) = owner.upgrade() {
                                    panel.update(cx, |panel, cx| {
                                        panel.submit_member_editor(&project, &id, MemberAgentSelection {
                                            cli: selected_cli.clone(), model: typed_model.clone(), channel: Some(selected_channel.into()),
                                        }, (selected_limit, selected_ttl, selected_keepalive), cx);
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

    fn submit_member_editor(
        &mut self,
        project: &str,
        id: &str,
        agent: MemberAgentSelection,
        (limit, ttl, keepalive): (Option<u64>, Option<u64>, Option<bool>),
        cx: &mut Context<Self>,
    ) {
        let key = (project.to_owned(), id.to_owned());
        let language = crate::gpui_shell::config::ui_language(cx);
        let Some(member) = self.member_editor_target(project, id) else {
            self.member_editor_feedback = Some(MemberEditorFeedback {
                target: key, success: false, message: language.text(Message::WorkspaceTeamsWorkspaceAgentChanged).into(),
            });
            cx.notify();
            return;
        };
        let coordinator = is_coordinator(member);
        let changed_agent = (agent.cli.as_str(), agent.model.as_str()) != editor_agent(member)
            || (!coordinator && agent.channel.as_deref() != Some(current_channel(member)));
        let timing = self.member_editor_timing(project, id);
        if changed_agent && let Err(reason) = timing {
            self.member_editor_feedback = Some(MemberEditorFeedback {
                target: key, success: false, message: language.text(reason).into(),
            });
            cx.notify();
            return;
        }
        if !self.online || is_approver(member) || (changed_agent && (agent.cli.is_empty() || agent.model.is_empty())) {
            return;
        }
        let mut update = MemberSettingsUpdate {
            agent: None,
            context_limit_tokens: (limit != member.configured_context_limit_tokens).then_some(limit),
            cache_ttl_ms: (ttl != member.configured_cache_ttl_ms).then_some(ttl),
            keepalive_enabled: (keepalive != member.configured_keepalive_enabled).then_some(keepalive),
        };
        let settings_changed = update.context_limit_tokens.is_some() || update.cache_ttl_ms.is_some() || update.keepalive_enabled.is_some();
        if changed_agent {
            let mut agent = agent;
            if coordinator {
                agent.channel = None;
            } else if !agent.channel.as_deref().is_some_and(|channel| {
                supports_channel_for_cli(&agent.cli, member, self.cli_catalog.as_deref().unwrap_or_default(), channel)
            }) {
                return;
            }
            update.agent = Some(agent);
        }
        if !(changed_agent || settings_changed) || !self.switching_models.insert(key.clone()) {
            return;
        }
        self.member_editor_feedback = None;
        let request = self.update_member_fn.clone();
        let endpoint = self.endpoint.clone();
        let generation = self.generation;
        let page = self.member_editor_page;
        let group = self.active_thread_id();
        let lookup = key.clone();
        let task = cx.background_executor().spawn(async move {
            if coordinator && changed_agent {
                let client = endpoint.map(HubClient::new).unwrap_or_else(fetch::default_hub_client);
                let staged = client.stage_next_start_member_settings(&lookup.0, &lookup.1, &update)
                    .map_err(|error| error.to_string())?;
                Ok((None, Some(staged), update))
            } else {
                let updated = request(endpoint, &lookup.0, &lookup.1, &update)?;
                Ok::<_, String>((Some(updated), None, update))
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.switching_models.remove(&key);
                if panel.generation != generation || panel.member_editor_target(&key.0, &key.1).is_none() {
                    return;
                }
                let current_editor = panel.member_editor_page == page && panel.active_thread_id() == group;
                let (success, message) = match result {
                    Ok((updated, staged, update)) => {
                        let member = panel.data.members.iter_mut().find(|member| member.id == key.1).unwrap();
                        let restarted = updated.as_ref().is_some_and(|result| result.restarted);
                        if let Some(MemberSettingsResult { member: updated, .. }) = updated {
                            apply_updated_member(member, updated, changed_agent);
                        }
                        let cancelled = staged.as_ref().is_some_and(|result| result.pending_next_start.is_none());
                        if let Some(staged) = staged {
                            if let Some(limit) = update.context_limit_tokens {
                                member.configured_context_limit_tokens = limit;
                            }
                            if let Some(ttl) = update.cache_ttl_ms {
                                member.configured_cache_ttl_ms = ttl;
                            }
                            if let Some(keepalive) = update.keepalive_enabled {
                                member.configured_keepalive_enabled = keepalive;
                            }
                            member.pending_next_start = staged.pending_next_start;
                            member.cli = staged.current_live.cli;
                            member.model = staged.current_live.model.unwrap_or_default();
                            member.mode = staged.current_live.mode;
                            member.effort = staged.current_live.effort;
                        }
                        let name = format::member_name(member);
                        let (cli, model) = editor_agent(member);
                        let message = if cancelled {
                            "已取消主控待生效配置".to_owned()
                        } else if changed_agent {
                            let label = if restarted { Message::WorkspaceTeamsWorkspaceAgentApplied } else { Message::WorkspaceTeamsWorkspaceAgentSaved };
                            language.format(label, &[("name", &name), ("agent", &format!("{cli} · {model}"))])
                        } else if update.cache_ttl_ms.is_none() && update.keepalive_enabled.is_none()
                            && let Some(limit) = update.context_limit_tokens
                        {
                            match limit {
                                Some(_) => format!("已更新上下文上限为 {}（即时生效）", context_limit_label(limit)),
                                None => "已恢复跟随模型默认上限（即时生效）".to_owned(),
                            }
                        } else {
                            "已更新成员设置（即时生效）".to_owned()
                        };
                        panel.reconcile_agent_stream(cx);
                        panel.start_fetch(cx);
                        panel.feedback_success_detail(message.clone(), cx);
                        (true, message)
                    }
                    Err(error) => {
                        let message = format::format_hub_action_error(language, &error);
                        panel.feedback_error(FeedbackSource::Member, message.clone());
                        (false, message)
                    }
                };
                if current_editor {
                    panel.member_editor_feedback = Some(MemberEditorFeedback { target: key, success, message });
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }
}

fn ttl_label(value: u64) -> String {
    match value {
        0 => "关闭".into(),
        _ if value % 60_000 == 0 => format!("{}m", value / 60_000),
        _ => format!("{value}ms"),
    }
}

fn apply_updated_member(member: &mut Member, updated: Member, changed_agent: bool) {
    if changed_agent {
        member.cli = updated.cli;
        member.model = updated.model;
        member.channel = updated.channel;
        member.rpc = updated.rpc;
        member.supported_channels = updated.supported_channels;
        member.mode = updated.mode;
        member.effort = updated.effort;
    }
    member.configured_context_limit_tokens = updated.configured_context_limit_tokens;
    member.context_limit_tokens = updated.context_limit_tokens;
    member.configured_cache_ttl_ms = updated.configured_cache_ttl_ms;
    member.cache_ttl_ms = updated.cache_ttl_ms;
    member.cache_ttl_source = updated.cache_ttl_source;
    member.auto_ttl_reset = updated.auto_ttl_reset;
    member.keepalive_enabled = updated.keepalive_enabled;
    member.configured_keepalive_enabled = updated.configured_keepalive_enabled;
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
                panel.update_member_fn = Arc::new(move |_, _, _, _| {
                    sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    unreachable!("invalid edits must not be submitted")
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
                    panel.submit_member_editor(project, "worker", MemberAgentSelection {
                        cli: "pi".into(), model: "new".into(), channel: Some("rpc".into()),
                    }, (None, None, None), cx);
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
