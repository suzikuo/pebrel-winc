//! Compact overview status bar and modal "团队设置" (Team Settings) dialog:
//! approval mode (including auto-all confirmation), timeout, unattended switch,
//! ConPTY fallback pane and per-member model switching.

use super::*;
use crate::teams::{
    ApprovalConfigUpdate, MemberModelUpdateOutcome, TeamCli,
};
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

        let mut model_inputs: HashMap<String, Entity<InputState>> = HashMap::new();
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
            model_inputs.insert(member.id.clone(), input);
        }

        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let language = crate::gpui_shell::config::ui_language(cx);
            let theme = cx.theme();
            let muted = theme.muted_foreground;
            let danger = theme.danger;
            let success = theme.success;
            let border = theme.border;
            let secondary = theme.secondary;

            let Some(panel_entity) = owner.upgrade() else {
                return center_modal_dialog(dialog, window, 460.0).title(title.clone());
            };
            let (
                approval_config,
                effective_mode,
                saving,
                conpty_busy,
                settings_feedback,
                members,
                cli_catalog,
                catalog_loading,
                switching_models,
                online,
                daemon_offline,
            ) = {
                let panel = panel_entity.read(cx);
                (
                    panel.data.approval_config.clone(),
                    panel.effective_approval_mode().map(str::to_owned),
                    panel.approval_saving,
                    panel.conpty_busy,
                    panel.settings_feedback.clone(),
                    panel.data.members.clone(),
                    panel.cli_catalog.clone(),
                    panel.cli_catalog_loading,
                    panel.switching_models.clone(),
                    panel.online,
                    panel.data.daemon_offline,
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

            // 1. Approval mode buttons
            let mut mode_buttons = h_flex().flex_1().min_w_0().items_center().gap_1().flex_wrap();
            for spec in ["manual", "smart", "auto-safe", "auto-all"] {
                let selected = effective_mode
                    .as_deref()
                    .is_some_and(|current| super::actions::normalize_approval_mode(current) == spec);
                let selector = format!("teams-approval-mode-{spec}");
                let click_owner = owner.clone();
                mode_buttons = mode_buttons.child(
                    Button::new(SharedString::from(selector.clone()))
                        .xsmall()
                        .ghost()
                        .toggled(selected)
                        .debug_selector(move || selector.clone())
                        .label(approval_mode_label(language, spec))
                        .disabled(saving)
                        .on_click(move |_, window, cx| {
                            if let Some(panel) = click_owner.upgrade() {
                                panel.update(cx, |panel, cx| {
                                    panel.request_approval_mode(spec, window, cx);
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

            // Optional ConPTY fallback pane control when smart mode uses it or pane exists.
            let conpty = &approval_config.conpty;
            if conpty.required
                || conpty.pane_id.is_some()
                || matches!(conpty.state.as_str(), "open" | "opening" | "closing" | "failed")
            {
                let busy =
                    conpty_busy || matches!(conpty.state.as_str(), "opening" | "closing");
                let mut conpty_row = h_flex().items_center().gap_2().text_xs();
                if let Some(pane) = conpty.pane_id {
                    conpty_row = conpty_row.child(
                        div()
                            .text_color(muted)
                            .debug_selector(|| "teams-conpty-pane".to_owned())
                            .child(language.format(
                                Message::WorkspaceTeamsConptyPane,
                                &[("id", &pane.to_string())],
                            )),
                    );
                }
                if busy {
                    let msg = if conpty.state == "opening" {
                        Message::WorkspaceTeamsConptyOpening
                    } else {
                        Message::WorkspaceTeamsConptyClosing
                    };
                    conpty_row = conpty_row.child(
                        div()
                            .text_color(muted)
                            .debug_selector(|| "teams-conpty-busy".to_owned())
                            .child(language.text(msg)),
                    );
                } else if conpty.pane_id.is_some() && conpty.can_close {
                    let click_owner = owner.clone();
                    conpty_row = conpty_row.child(
                        Button::new("teams-conpty-toggle")
                            .xsmall()
                            .ghost()
                            .debug_selector(|| "teams-conpty-toggle".to_owned())
                            .label(language.text(Message::WorkspaceTeamsConptyClose))
                            .on_click(move |_, _, cx| {
                                if let Some(panel) = click_owner.upgrade() {
                                    panel.update(cx, |panel, cx| {
                                        panel.toggle_approval_conpty(false, cx);
                                    });
                                }
                            }),
                    );
                } else if conpty.can_open {
                    let click_owner = owner.clone();
                    conpty_row = conpty_row.child(
                        Button::new("teams-conpty-toggle")
                            .xsmall()
                            .ghost()
                            .debug_selector(|| "teams-conpty-toggle".to_owned())
                            .label(language.text(Message::WorkspaceTeamsConptyOpen))
                            .on_click(move |_, _, cx| {
                                if let Some(panel) = click_owner.upgrade() {
                                    panel.update(cx, |panel, cx| {
                                        panel.toggle_approval_conpty(true, cx);
                                    });
                                }
                            }),
                    );
                }
                content = content.child(conpty_row);
            }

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
                        Button::new("teams-params-unattended-toggle")
                            .xsmall()
                            .ghost()
                            .toggled(unattended)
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
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child(language.text(Message::WorkspaceTeamsSettingsModelsSection)),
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

            for member in members
                .iter()
                .filter(|m| !m.id.trim().is_empty() && !m.is_approver && m.id != "approver")
            {
                let role_label = if member.role.trim().is_empty() {
                    member.id.clone()
                } else {
                    format!("{} ({})", member.role.trim(), member.id)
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
                } else if member.is_coordinator {
                    Some(language.text(Message::WorkspaceTeamsSettingsModelLockedCoordinator))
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
                } else if let Some(input) = model_inputs.get(&member.id) {
                    let typed = input.read(cx).value().trim().to_owned();
                    let unchanged = typed.is_empty() || typed == current_model;
                    let apply_owner = owner.clone();
                    let apply_input = input.clone();
                    let apply_id = member.id.clone();
                    let apply_cli = member.cli.clone();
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
                            .child(
                                Button::new(SharedString::from(button_id.clone()))
                                    .xsmall()
                                    .debug_selector(move || button_id.clone())
                                    .label(button_label)
                                    .disabled(unchanged)
                                    .on_click(move |_, _, cx| {
                                        let next_model = apply_input.read(cx).value().trim().to_owned();
                                        if next_model.is_empty() {
                                            return;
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

                    // Quick model chips from CLI catalog if available.
                    if let Some(cli_entry) = cli_catalog
                        .as_ref()
                        .and_then(|clis| clis.iter().find(|entry| entry.id.eq_ignore_ascii_case(cli_name)))
                    {
                        if !cli_entry.models.is_empty() {
                            let mut chips = h_flex().items_center().gap_1().flex_wrap();
                            for model_name in cli_entry.models.iter().take(4) {
                                let preset_name = model_name.clone();
                                let chip_input = input.clone();
                                let chip_id =
                                    format!("teams-settings-model-chip-{}-{}", member.id, preset_name);
                                chips = chips.child(
                                    Button::new(SharedString::from(chip_id))
                                        .xsmall()
                                        .ghost()
                                        .toggled(typed == preset_name)
                                        .label(preset_name.clone())
                                        .on_click(move |_, window, cx| {
                                            chip_input.update(cx, |state, cx| {
                                                state.set_value(preset_name.clone(), window, cx);
                                            });
                                            window.refresh();
                                        }),
                                );
                            }
                            row = row.child(chips);
                        }
                    }
                }
                models_section = models_section.child(row);
            }
            content = content.child(models_section);

            center_modal_dialog(dialog, window, 460.0)
                .close_button(false)
                .overlay_closable(true)
                .keyboard(true)
                .title(title.clone())
                .child(content)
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

    fn ensure_cli_catalog(&mut self, cx: &mut Context<Self>) {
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
                if let Ok(catalog) = result {
                    panel.cli_catalog = Some(catalog.clis);
                }
                cx.notify();
            });
        })
        .detach();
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
                        if let Some(member) = panel.data.members.iter_mut().find(|m| m.id == lookup) {
                            member.model = next_model.clone();
                        }
                        let detail = match outcome {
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
