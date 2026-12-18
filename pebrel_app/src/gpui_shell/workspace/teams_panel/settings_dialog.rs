//! Compact overview status bar and modal "团队设置" (Team Settings) dialog:
//! approval mode (including auto-all confirmation), timeout, unattended switch,
//! and per-member model switching.

use super::*;
use crate::teams::{
    ApprovalConfigUpdate, MemberModelUpdateOutcome,
};
use pebrel_settings::MultiMentionDefault;
use std::collections::HashMap;

impl TeamsPanel {
    /// One-line compact approval status bar with the `⚙ 设置` trigger.
    pub(super) fn render_overview_status_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let config = &self.data.approval_config;
        let engine = &config.approval_engine;
        let mode = self.effective_approval_mode().unwrap_or("");
        let mode_label = approval_mode_label(language, mode);
        let online = engine.state == "online";
        let dot = if online {
            theme.success
        } else if engine.state == "unavailable" || !self.online {
            theme.danger
        } else {
            theme.warning
        };
        let engine_label = if engine.state.is_empty() {
            if self.data.daemon_offline {
                language.text(Message::WorkspaceTeamsApprovalEngineNotStarted)
            } else {
                language.text(Message::WorkspaceTeamsApprovalEngine)
            }
        } else {
            super::views::approval_engine_state_label(language, &engine.state)
        };
        let status_summary = if mode.is_empty() {
            engine_label.to_owned()
        } else {
            format!("{mode_label} · {engine_label}")
        };
        let can_open = self.data.project.is_some();

        h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .min_w_0()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.6))
            .debug_selector(|| "teams-overview-status-bar".to_owned())
            .child(div().flex_shrink_0().w(px(7.0)).h(px(7.0)).rounded_full().bg(dot))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .debug_selector(|| "teams-approval-mode".to_owned())
                    .child(status_summary),
            )
            .child(
                Button::new("teams-settings-button")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Settings)
                    .label(language.text(Message::WorkspaceTeamsSettingsButton))
                    .debug_selector(|| "teams-settings-button".to_owned())
                    .disabled(!can_open)
                    .on_click(cx.listener(|panel, _, window, cx| {
                        panel.open_team_settings_dialog(window, cx);
                    })),
            )
            .into_any_element()
    }

    pub(super) fn open_team_settings_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.data.project.is_none() {
            return;
        }
        self.settings_feedback = None;
        self.ensure_cli_catalog(cx);

        let language = crate::gpui_shell::config::ui_language(cx);
        let title = language.text(Message::WorkspaceTeamsSettingsTitle).to_owned();
        let close_label = language.text(Message::WorkspaceTeamsDismiss).to_owned();
        let current_timeout = {
            let escalation = &self.data.approval_config.escalation;
            if escalation.timeout_sec > 0 {
                escalation.timeout_sec
            } else {
                escalation.effective_sec
            }
        };
        let timeout_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0–86400")
                .default_value(current_timeout.to_string())
        });

        let mut member_inputs = HashMap::new();
        for member in &self.data.members {
            if member.id.trim().is_empty() || member.is_approver || member.id == "approver" {
                continue;
            }
            let initial_model = if member.model.trim().is_empty() {
                "default".to_owned()
            } else {
                member.model.trim().to_owned()
            };
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("default")
                    .default_value(initial_model)
            });
            let cli = cx.new(|cx| {
                InputState::new(window, cx).default_value(member.cli.trim().to_owned())
            });
            member_inputs.insert(member.id.clone(), (cli, input));
        }

        let owner = cx.entity().downgrade();
        let expanded = Rc::new(std::cell::Cell::new(false));
        let scroll = gpui::ScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, cx| {
            let language = crate::gpui_shell::config::ui_language(cx);
            let theme = cx.theme();
            let muted = theme.muted_foreground;
            let danger = theme.danger;
            let success = theme.success;
            let border = theme.border;
            let secondary = theme.secondary;

            let estimated = if expanded.get() { 720.0 } else { 460.0 };
            let Some(panel_entity) = owner.upgrade() else {
                return center_modal_dialog(dialog, window, estimated).title(title.clone());
            };
            let (
                approval_config,
                effective_mode,
                saving,
                settings_feedback,
                members,
                cli_catalog,
                catalog_loading,
                switching_models,
                online,
                daemon_offline,
                multi_mention_default,
            ) = {
                let panel = panel_entity.read(cx);
                (
                    panel.data.approval_config.clone(),
                    panel.pending_mode.clone().or_else(|| panel.effective_approval_mode().map(str::to_owned)),
                    panel.approval_saving,
                    panel.settings_feedback.clone(),
                    panel.data.members.clone(),
                    panel.cli_catalog.clone(),
                    panel.cli_catalog_loading,
                    panel.switching_models.clone(),
                    panel.online,
                    panel.data.daemon_offline,
                    panel.multi_mention_default,
                )
            };

            let mut content = v_flex()
                .w_full()
                .gap_3()
                .debug_selector(|| "teams-settings-dialog".to_owned());

            // Saving or result feedback banner inside the dialog.
            if saving || !switching_models.is_empty() {
                content = content.child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(secondary)
                        .debug_selector(|| "teams-settings-feedback".to_owned())
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(language.text(Message::WorkspaceTeamsSettingsSaving)),
                        ),
                );
            } else if let Some((ok, detail)) = settings_feedback {
                let color = if ok { success } else { danger };
                content = content.child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(color.opacity(0.4))
                        .bg(color.opacity(0.08))
                        .debug_selector(|| "teams-settings-feedback".to_owned())
                        .child(div().text_xs().text_color(color).child(detail)),
                );
            }

            // 0. Group chat: default handling for messages that @ two or more members.
            let mut mention_default_row = h_flex().gap_1().flex_wrap();
            for mode in [MultiMentionDefault::Joint, MultiMentionDefault::Separate] {
                let selected = multi_mention_default == mode;
                let selector = match mode {
                    MultiMentionDefault::Joint => "teams-chat-default-joint",
                    MultiMentionDefault::Separate => "teams-chat-default-separate",
                };
                let click_owner = owner.clone();
                mention_default_row = mention_default_row.child(
                    selectors::selectable_chip(SharedString::from(selector), selected)
                        .debug_selector(move || selector.to_owned())
                        .label(mode.label())
                        .disabled(saving)
                        .on_click(move |_, _, cx| {
                            if let Some(panel) = click_owner.upgrade() {
                                panel.update(cx, |panel, cx| {
                                    panel.set_multi_mention_default(mode, cx);
                                });
                            }
                        }),
                );
            }
            content = content.child(
                v_flex()
                    .gap_1()
                    .debug_selector(|| "teams-chat-default-preference".to_owned())
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child("群聊 · 多人 @ 时默认"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("多人被 @ 时的默认发送方式；单条消息仍可临时切换，不会改写这里。"),
                    )
                    .child(mention_default_row),
            );

            // 1. Approval mode buttons
            let mut mode_buttons = h_flex().flex_1().min_w_0().items_center().gap_1().flex_wrap();
            for spec in ["manual", "smart", "auto-safe", "auto-all"] {
                let selected = effective_mode
                    .as_deref()
                    .is_some_and(|current| super::actions::normalize_approval_mode(current) == spec);
                let selector = format!("teams-approval-mode-{spec}");
                let click_owner = owner.clone();
                mode_buttons = mode_buttons.child(
                    selectors::selectable_chip(SharedString::from(selector.clone()), selected)
                        .debug_selector(move || selector.clone())
                        .label(approval_mode_label(language, spec))
                        .disabled(saving)
                        .on_click(move |_, window, cx| {
                            if let Some(panel) = click_owner.upgrade() {
                                panel.update(cx, |panel, cx| {
                                    panel.request_approval_mode(spec, window, cx);
                                    window.refresh();
                                });
                            }
                        }),
                );
            }
            content = content.child(
                v_flex()
                    .gap_1()
                    .debug_selector(|| "teams-params-approval-mode".to_owned())
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(language.text(Message::WorkspaceTeamsParamsApprovalMode)),
                    )
                    .child(mode_buttons),
            );

            // 2. Approval timeout input + save
            let timeout_val = timeout_input.read(cx).value();
            let parsed_timeout = super::actions::parse_timeout_sec(&timeout_val);
            let save_timeout_owner = owner.clone();
            let save_timeout_input = timeout_input.clone();
            content = content.child(
                v_flex()
                    .gap_1()
                    .debug_selector(|| "teams-params-approval-timeout".to_owned())
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(language.text(Message::WorkspaceTeamsParamsApprovalTimeout)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(muted)
                                    .truncate()
                                    .child(language.text(Message::WorkspaceTeamsParamsTimeoutHint)),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .debug_selector(|| "teams-timeout-input".to_owned())
                                    .child(
                                        Input::new(&timeout_input)
                                            .w_full()
                                            .accessibility_id("teams-timeout-value"),
                                    ),
                            )
                            .child(
                                Button::new("teams-timeout-save")
                                    .small()
                                    .debug_selector(|| "teams-timeout-save".to_owned())
                                    .label(language.text(Message::CommonSave))
                                    .disabled(saving || !online || parsed_timeout.is_none())
                                    .on_click(move |_, _, cx| {
                                        let raw = save_timeout_input.read(cx).value();
                                        let Some(seconds) = super::actions::parse_timeout_sec(&raw)
                                        else {
                                            return;
                                        };
                                        if let Some(panel) = save_timeout_owner.upgrade() {
                                            panel.update(cx, |panel, cx| {
                                                panel.save_approval_config(
                                                    ApprovalConfigUpdate {
                                                        timeout_sec: Some(seconds),
                                                        ..Default::default()
                                                    },
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            ),
                    )
                    .when(parsed_timeout.is_none(), |column| {
                        column.child(
                            div()
                                .text_xs()
                                .text_color(danger)
                                .debug_selector(|| "teams-timeout-invalid".to_owned())
                                .child(language.text(Message::WorkspaceTeamsParamsTimeoutInvalid)),
                        )
                    }),
            );

            // 3. Unattended mode toggle
            let unattended = approval_config.escalation.unattended_mode;
            let unattended_owner = owner.clone();
            content = content.child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .debug_selector(|| "teams-params-unattended".to_owned())
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(language.text(Message::WorkspaceTeamsParamsUnattended)),
                    )
                    .child(
                        div().flex_1().text_xs().text_color(muted).child(
                            language.text(if unattended {
                                Message::WorkspaceTeamsWatchersOn
                            } else {
                                Message::WorkspaceTeamsWatchersOff
                            }),
                        ),
                    )
                    .child(
                        selectors::selectable_chip("teams-params-unattended-toggle", unattended)
                            .debug_selector(|| "teams-params-unattended-toggle".to_owned())
                            .label(if unattended {
                                language.pick("关闭", "Turn off")
                            } else {
                                language.pick("开启", "Turn on")
                            })
                            .disabled(saving || !online)
                            .on_click(move |_, _, cx| {
                                if let Some(panel) = unattended_owner.upgrade() {
                                    panel.update(cx, |panel, cx| {
                                        let next = !panel
                                            .data
                                            .approval_config
                                            .escalation
                                            .unattended_mode;
                                        panel.toggle_unattended(next, cx);
                                    });
                                }
                            }),
                    ),
            );

            // 4. Member models section
            let toggle = expanded.clone();
            let mut models_section = v_flex()
                .gap_2()
                .pt_2()
                .border_t_1()
                .border_color(border)
                .debug_selector(|| "teams-settings-models".to_owned())
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("teams-model-toggle").small().flex_1()
                                .debug_selector(|| "teams-model-toggle".to_owned())
                                .label(format!("{} {}", if expanded.get() { "▾" } else { "▸" }, language.text(Message::WorkspaceTeamsSettingsModelsSection)))
                                .on_click(move |_, window, _| {
                                    toggle.set(!toggle.get());
                                    window.refresh();
                                }),
                        )
                        .when(catalog_loading, |row| {
                            row.child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(language.text(Message::WorkspaceTeamsSettingsModelsLoading)),
                            )
                        }),
                );

            let members = if expanded.get() { members.as_slice() } else { &[] };
            let primary_id = super::format::primary_member(members).map(|member| &member.id);
            for member in members
                .iter()
                .filter(|m| !m.id.trim().is_empty() && !m.is_approver && m.id != "approver")
            {
                let role_label = if member.role.trim().is_empty() {
                    member.id.clone()
                } else {
                    format!("{} ({})", member.role.trim(), member.id)
                };
                let role_label = if primary_id == Some(&member.id) {
                    format!("{} · {role_label}", language.text(Message::WorkspaceTeamsParamsPrimaryModel))
                } else {
                    role_label
                };
                let cli_name = if member.cli.trim().is_empty() {
                    "default"
                } else {
                    member.cli.trim()
                };
                let current_model = if member.model.trim().is_empty() {
                    "default"
                } else {
                    member.model.trim()
                };
                let locked_reason: Option<&'static str> = if !online {
                    Some(language.text(Message::WorkspaceTeamsSettingsModelLockedOffline))
                } else if member.state == "switching_agent" || switching_models.contains(&member.id) {
                    Some(language.text(Message::WorkspaceTeamsSettingsModelLockedSwitching))
                } else {
                    None
                };

                let live_switch = !daemon_offline && member.state != "offline";
                let mut row = v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .bg(secondary.opacity(0.45))
                    .debug_selector({
                        let id = member.id.clone();
                        move || format!("teams-settings-model-row-{id}")
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(role_label),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!("{cli_name} · {current_model}")),
                            ),
                    );

                let protected = member.is_coordinator || member.on_leave || member.id == "lead"
                    || member.role.eq_ignore_ascii_case("ceo") || member.role == "主控";
                let can_choose_cli = locked_reason.is_none() && !daemon_offline && !protected
                    && member.state != "running";
                let draft = member_inputs.get(&member.id);
                let selected_cli = draft.map(|(cli, _)| cli.read(cx).value().to_string())
                    .unwrap_or_else(|| member.cli.clone());
                let cli_changed = selected_cli != member.cli.trim();
                let mut channels = h_flex().gap_1().items_center();
                if can_choose_cli && let Some((cli, model)) = draft {
                    channels = channels.child(div().text_xs().text_color(muted).child("CLI"));
                    channels = channels.child(div().w(px(120.)).child(selectors::picker(
                        format!("teams-settings-cli-picker-{}", member.id),
                        cli,
                        selectors::clis(cli_catalog.as_deref().unwrap_or_default()),
                        Some(model),
                        false,
                        cx,
                    )));
                }
                for channel in ["acp", "rpc", "pty"] {
                    let supported = if member.supported_channels.is_empty() {
                        channel == "pty" || match member.cli.to_ascii_lowercase().as_str() {
                            "pi" => channel == "rpc",
                            "agy" | "claude" | "codex" | "gemini" => channel == "acp",
                            _ => false,
                        }
                    } else { member.supported_channels.iter().any(|c| c == channel) };
                    if !supported { continue; }
                    let active = format::member_channel(member) == if channel == "pty" { "terminal" } else { channel };
                    let id = member.id.clone();
                    let selector = format!("teams-channel-{id}-{channel}");
                    let owner = owner.clone();
                    channels = channels.child(selectors::selectable_chip(SharedString::from(selector.clone()), active)
                        .debug_selector(move || selector.clone()).label(channel.to_ascii_uppercase())
                        .disabled(active || locked_reason.is_some() || daemon_offline || cli_changed)
                        .tooltip(if live_switch { "切换并重启该成员" } else { "下次上线生效" })
                        .on_click(move |_, _, cx| {
                            if let Some(panel) = owner.upgrade() { panel.update(cx, |panel, cx| panel.switch_channel(id.clone(), channel, live_switch, cx)); }
                        }));
                }
                row = row.child(channels);
                if let Some(reason) = locked_reason {
                    row = row.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .opacity(0.75)
                            .debug_selector({
                                let id = member.id.clone();
                                move || format!("teams-settings-model-locked-{id}")
                            })
                            .child(reason),
                    );
                } else if let Some((_, input)) = draft {
                    let typed = input.read(cx).value().trim().to_owned();
                    let unchanged = !cli_changed && (typed.is_empty() || typed == current_model);
                    let apply_owner = owner.clone();
                    let apply_input = input.clone();
                    let apply_id = member.id.clone();
                    let apply_cli = selected_cli.clone();
                    let button_label = language.text(if live_switch {
                        Message::WorkspaceTeamsSettingsModelApply
                    } else {
                        Message::WorkspaceTeamsSettingsModelSaveOffline
                    });
                    let button_id = format!("teams-settings-model-apply-{}", member.id);
                    let input_selector = format!("teams-settings-model-input-{}", member.id);

                    row = row.child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .debug_selector(move || input_selector.clone())
                                    .child(Input::new(input).w_full()),
                            )
                            .child(selectors::picker(
                                format!("teams-settings-model-picker-{}", member.id),
                                input,
                                selectors::models(cli_catalog.as_deref().unwrap_or_default(), &selected_cli, language),
                                None,
                                true,
                                cx,
                            ))
                            .child(
                                Button::new(SharedString::from(button_id.clone()))
                                    .xsmall()
                                    .debug_selector(move || button_id.clone())
                                    .label(button_label)
                                    .disabled(unchanged || protected || daemon_offline || (cli_changed && !can_choose_cli))
                                    .on_click(move |_, _, cx| {
                                        let mut next_model = apply_input.read(cx).value().trim().to_owned();
                                        if next_model.is_empty() {
                                            if !cli_changed { return; }
                                            next_model = "default".to_owned();
                                        }
                                        if let Some(panel) = apply_owner.upgrade() {
                                            panel.update(cx, |panel, cx| {
                                                panel.switch_member_model(
                                                    apply_id.clone(),
                                                    apply_cli.clone(),
                                                    next_model,
                                                    live_switch,
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            ),
                    );

                }
                models_section = models_section.child(row);
            }
            content = content.child(models_section);

            teams_dialog(dialog, window, estimated, &scroll, content)
                .overlay_closable(true)
                .title(title.clone())
                .footer(
                    DialogFooter::new().child(div().flex_1()).child(
                        Button::new("teams-settings-close")
                            .debug_selector(|| "teams-settings-close".to_owned())
                            .label(close_label.clone())
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(CancelDialog), cx);
                            }),
                    ),
                )
                .on_ok(|_, _, _| false)
        });
    }

    pub(super) fn ensure_cli_catalog(&mut self, cx: &mut Context<Self>) {
        if self.cli_catalog.is_some() || self.cli_catalog_loading || !self.online {
            return;
        }
        self.cli_catalog_loading = true;
        let templates_fn = self.templates_fn.clone();
        let generation = self.generation;
        let task = cx.background_executor().spawn(async move { (templates_fn)() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.cli_catalog_loading = false;
                if panel.generation != generation {
                    return;
                }
                if let Ok(catalog) = result && !catalog.clis.is_empty() {
                    panel.cli_catalog = Some(catalog.clis);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn set_multi_mention_default(
        &mut self,
        mode: MultiMentionDefault,
        cx: &mut Context<Self>,
    ) {
        if self.multi_mention_default == mode {
            return;
        }
        match (self.save_multi_mention_default_fn)(mode) {
            Ok(()) => {
                self.multi_mention_default = mode;
                self.settings_feedback = Some((
                    true,
                    format!("多人 @ 时默认已保存为「{}」", mode.label()),
                ));
            }
            Err(error) => {
                self.settings_feedback = Some((false, format!("保存失败：{error}")));
            }
        }
        cx.notify();
    }

    fn switch_channel(&mut self, id: String, channel: &'static str, restart: bool, cx: &mut Context<Self>) {
        let (Some(endpoint), Some(project)) = (self.endpoint.clone(), self.data.project.as_ref()) else { return };
        if !self.switching_models.insert(id.clone()) { return; }
        let project = project.id.clone();
        let generation = self.generation;
        let member = id.clone();
        self.settings_feedback = None;
        let task = cx.background_executor().spawn(async move { HubClient::new(endpoint).set_member_channel(&project, &member, channel, restart) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if generation != panel.generation { return; }
                panel.switching_models.remove(&id);
                panel.settings_feedback = Some(match result {
                    Ok(()) => {
                        panel.start_fetch(cx);
                        (true, format!("{id} 已切换为 {}，{}", channel.to_ascii_uppercase(), if restart { "正在重启" } else { "下次上线生效" }))
                    },
                    Err(error) => (false, error.to_string()),
                });
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    pub(super) fn switch_member_model(
        &mut self,
        member_id: String,
        cli: String,
        model: String,
        live_switch: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.switching_models.insert(member_id.clone()) {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            self.switching_models.remove(&member_id);
            return;
        };
        self.settings_feedback = None;
        let switch_fn = self.switch_member_model_fn.clone();
        let generation = self.generation;
        let lookup = member_id.clone();
        let next_cli = cli.clone();
        let next_model = model.clone();
        let task = cx.background_executor().spawn(async move {
            (switch_fn)(&project_id, &member_id, &cli, &model, live_switch)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.switching_models.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                let language = crate::gpui_shell::config::ui_language(cx);
                let name = format::participant_label(language, &panel.data.members, &lookup);
                match result {
                    Ok(outcome) => {
                        let mut cli_changed = false;
                        if let Some(member) = panel.data.members.iter_mut().find(|m| m.id == lookup) {
                            cli_changed = member.cli != next_cli;
                            if cli_changed {
                                member.cli = next_cli.clone();
                                member.channel = None;
                                member.rpc = false;
                                member.supported_channels.clear();
                            }
                            member.model = next_model.clone();
                        }
                        let detail = match outcome {
                            _ if cli_changed && !live_switch => format!("{name} 已保存为 {next_cli}，下次上线生效"),
                            _ if cli_changed => format!("{name} 已切换为 {next_cli}，模型为 {next_model}"),
                            MemberModelUpdateOutcome::HotSwitched => language.format(
                                Message::WorkspaceTeamsSettingsModelSwitched,
                                &[("name", &name), ("model", &next_model)],
                            ),
                            MemberModelUpdateOutcome::SavedNextStart => language.format(
                                Message::WorkspaceTeamsSettingsModelSavedNextStart,
                                &[("name", &name)],
                            ),
                        };
                        panel.settings_feedback = Some((true, detail.clone()));
                        panel.feedback_success_detail(detail, cx);
                        panel.start_fetch(cx);
                    }
                    Err(raw) => {
                        let formatted = format::format_hub_action_error(language, &raw);
                        panel.settings_feedback = Some((false, formatted.clone()));
                        panel.feedback_error(FeedbackSource::Member, formatted);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
