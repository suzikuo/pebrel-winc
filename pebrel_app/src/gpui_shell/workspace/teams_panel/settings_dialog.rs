//! Compact overview status bar and modal "团队设置" (Team Settings) dialog:
//! Approval mode, approval timeout, unattended mode and collaboration defaults.

use super::*;
use crate::teams::ApprovalConfigUpdate;
use pebrel_settings::MultiMentionDefault;

pub(super) fn approver_model_source(model: &crate::teams::ApproverModel) -> &'static str {
    match model.source.as_str() {
        "env" => "环境变量 ORCH_APPROVER_MODEL",
        "config" => "团队审批配置",
        "default" => "默认值",
        "none" => "未配置",
        _ => "未知来源",
    }
}

fn approver_model_http_label(model: &crate::teams::ApproverModel) -> &'static str {
    match model.http_enabled {
        Some(true) => "已启用",
        Some(false) => "未启用（走内置规则审批）",
        None => "旧投影未提供",
    }
}

fn approver_model_timing_label(model: &crate::teams::ApproverModel) -> String {
    match model.apply_timing.as_str() {
        "hot" => "保存后立即生效".into(),
        "next_start" => "下次启动审批服务时生效".into(),
        "restart" => "环境变量覆盖，重启服务后生效".into(),
        "" => "未知".into(),
        other => other.to_owned(),
    }
}

/// Label shared by member capsules and settings so every surface reads the
/// same projection: rules approval never presents a model as effective.
pub(super) fn approver_model_capsule_label(
    model: Option<&crate::teams::ApproverModel>,
) -> String {
    let Some(model) = model else {
        return "审批模型".into();
    };
    match model.effective_runtime_model() {
        Some(effective) if !model.rules_only() => effective.to_owned(),
        _ if model.has_configured_model() => "规则审批（未启用 HTTP）".into(),
        _ => "规则审批（未配置模型）".into(),
    }
}

/// Concise capsule label for member rows: effective HTTP short model name or
/// plain "规则审批". Reasons stay in tooltip/aria-label/editor.
pub(super) fn approver_model_short_label(model: Option<&crate::teams::ApproverModel>) -> String {
    let Some(model) = model else {
        return "审批模型".into();
    };
    match model.effective_runtime_model() {
        Some(effective) if !model.rules_only() => format::short_model_name(effective).to_owned(),
        _ => "规则审批".into(),
    }
}

fn approver_model_status_label(model: &crate::teams::ApproverModel) -> String {
    match model.effective_runtime_model() {
        Some(effective) if !model.rules_only() => {
            format!("{effective} · {}", approver_model_source(model))
        }
        _ => approver_model_capsule_label(Some(model)),
    }
}

fn approver_model_button(
    config: &crate::teams::ApprovalConfig,
    owner: gpui::WeakEntity<TeamsPanel>,
) -> Button {
    let model = config.approver_model.as_ref();
    Button::new("teams-settings-approver-model")
        .small()
        .outline()
        .label(model.map_or_else(
            || "审批模型不可用".into(),
            |model| format!("审批模型 · {}", approver_model_status_label(model)),
        ))
        .disabled(model.is_none())
        .on_click(move |_, window, cx| {
            if let Some(panel) = owner.upgrade() {
                panel.update(cx, |panel, cx| panel.open_approver_model_editor(window, cx));
            }
        })
}

impl TeamsPanel {
    pub(super) fn open_approver_model_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.data.project.as_ref().map(|project| project.id.clone()) else { return };
        let value = self.data.approval_config.approver_model.as_ref()
            .map(|model| model.configured_value()).unwrap_or("");
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
        cx.observe(&input, |_, _, cx| cx.notify()).detach();
        self.settings_feedback = None;
        let generation = self.generation;
        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let Some(entity) = owner.upgrade() else {
                return center_modal_dialog(dialog, window, 280.).title("审批模型");
            };
            let panel = entity.read(cx);
            let config = (panel.generation == generation
                && panel.data.project.as_ref().is_some_and(|current| current.id == project))
                .then_some(&panel.data.approval_config);
            let mut content = v_flex().gap_2().w_full().debug_selector(|| "teams-approver-model-dialog".into());
            let Some(model) = config.and_then(|config| config.approver_model.as_ref()) else {
                return teams_dialog(dialog, window, cx, 240., &scroll, content.child("审批模型不可用"))
                    .title("审批模型")
                    .close_button(true);
            };
            let muted = cx.theme().muted_foreground;
            let configured = model.configured_model.as_deref()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or("未配置")
                .to_owned();
            let effective = model.effective_runtime_model()
                .unwrap_or("无（走内置规则审批）")
                .to_owned();
            content = content
                .child(views::detail_row("显式配置模型", configured, muted))
                .child(views::detail_row("来源", approver_model_source(model).into(), muted))
                .child(views::detail_row("HTTP 审批", approver_model_http_label(model).into(), muted))
                .child(views::detail_row("当前有效模型", effective, muted))
                .child(views::detail_row("生效时间", approver_model_timing_label(model), muted));
            if model.editable {
                content = content.child(Input::new(&input).w_full().accessibility_id("teams-approver-model"));
                if model.rules_only() {
                    content = content.child(div().text_xs().child("未启用 HTTP 审批，保存模型后仍走内置规则审批。"));
                }
            } else {
                content = content.child(div().text_xs().child("由环境变量覆盖，当前为只读。"));
            }
            if panel.approval_saving {
                content = content.child(div().text_xs().child("正在保存…"));
            } else if let Some((success, feedback)) = &panel.settings_feedback {
                let color = if *success { cx.theme().success } else { cx.theme().danger };
                content = content.child(div().text_xs().text_color(color).child(feedback.clone()));
            }
            let value = input.read(cx).value().trim().to_owned();
            let can_save = model.editable && !panel.approval_saving && panel.online
                && !value.is_empty() && value.chars().count() <= 200 && value != model.configured_value();
            let owner = owner.clone();
            let project = project.clone();
            let mut footer = DialogFooter::new().child(
                Button::new("teams-approver-model-close").label("关闭")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            );
            if model.editable {
                footer = footer.child(
                    Button::new("teams-approver-model-save").primary().label("保存")
                        .disabled(!can_save)
                        .on_click(move |_, _, cx| {
                            if let Some(panel) = owner.upgrade() {
                                panel.update(cx, |panel, cx| {
                                    if panel.generation == generation
                                        && panel.data.project.as_ref().is_some_and(|current| current.id == project)
                                        && panel.data.approval_config.approver_model.as_ref().is_some_and(|model| model.editable)
                                    {
                                        panel.save_approval_config(ApprovalConfigUpdate {
                                            approver_model: Some(value.clone()),
                                            ..Default::default()
                                        }, cx);
                                    }
                                });
                            }
                        }),
                );
            }
            teams_dialog(dialog, window, cx, 320., &scroll, content)
                .title("审批模型")
                .footer(footer)
        });
    }
    /// One-line compact approval status bar with the settings trigger.
    pub(super) fn render_overview_status_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.render_team_status_controls(None, cx)
    }

    /// Approval mode + engine summary paired with settings (and an optional
    /// team-management button in the detail drawer). Long summaries wrap at `·`
    /// and actions move cleanly together to the next line when width is tight.
    pub(super) fn render_team_status_controls(
        &self,
        extra_action: Option<gpui::AnyElement>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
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
        let can_open = self.data.project.is_some();
        let in_drawer = extra_action.is_some();

        let summary = h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .child(div().flex_shrink_0().w(px(7.0)).h(px(7.0)).rounded_full().bg(dot))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap_x_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .debug_selector(|| "teams-approval-mode".to_owned())
                    .when(!mode.is_empty(), |row| {
                        row.child(div().child(mode_label))
                            .child(div().text_color(theme.muted_foreground).child("·"))
                    })
                    .child(div().child(engine_label)),
            );

        let settings_btn = Button::new("teams-settings-button")
            .small()
            .outline()
            .label(language.text(Message::WorkspaceTeamsSettingsButton))
            .debug_selector(|| "teams-settings-button".to_owned())
            .disabled(!can_open)
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.open_team_settings_dialog(window, cx);
            }));

        let actions = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .child(settings_btn)
            .children(extra_action);

        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap_2()
            .min_w_0()
            .when(!in_drawer, |bar| {
                bar.px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary.opacity(0.6))
            })
            .debug_selector(|| "teams-overview-status-bar".to_owned())
            .child(summary)
            .child(actions)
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

        let cold_start = cold_start::ColdStartSettings::new(self.cold_start_preference, window, cx);
        let owner = cx.entity().downgrade();
        let scroll = gpui::ScrollHandle::new();
        crate::gpui_shell::prelude::open_dialog(window, cx, move |dialog, window, cx| {
            let language = crate::gpui_shell::config::ui_language(cx);
            let theme = cx.theme();
            let muted = theme.muted_foreground;
            let danger = theme.danger;
            let success = theme.success;
            let border = theme.border;
            let secondary = theme.secondary;

            let estimated = 460.0;
            let Some(panel_entity) = owner.upgrade() else {
                return center_modal_dialog(dialog, window, estimated).title(title.clone());
            };
            let (
                approval_config,
                effective_mode,
                saving,
                settings_feedback,
                online,
                multi_mention_default,
            ) = {
                let panel = panel_entity.read(cx);
                (
                    panel.data.approval_config.clone(),
                    panel.pending_mode.clone().or_else(|| panel.effective_approval_mode().map(str::to_owned)),
                    panel.approval_saving,
                    panel.settings_feedback.clone(),
                    panel.online,
                    panel.multi_mention_default,
                )
            };

            let mut content = v_flex()
                .w_full()
                .gap_3()
                .debug_selector(|| "teams-settings-dialog".to_owned());

            // Saving or result feedback banner inside the dialog.
            if saving {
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

            content = content.child(cold_start.render(owner.clone(), cx));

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

            let model_owner = owner.clone();
            content = content.child(approver_model_button(&approval_config, model_owner));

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

            teams_dialog(dialog, window, cx, estimated, &scroll, content)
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

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::teams::ApproverModel;

    fn projection(source: &str, http: Option<bool>, model: Option<&str>, effective: Option<&str>) -> ApproverModel {
        ApproverModel {
            configured_model: model.map(str::to_owned),
            source: source.to_owned(),
            http_enabled: http,
            effective_model: effective.map(str::to_owned),
            editable: source != "env",
            apply_timing: if source == "env" { "restart".into() } else { "hot".into() },
            env_override: source == "env",
        }
    }

    #[test]
    fn approver_labels_follow_the_shared_http_projection() {
        let rules = projection("none", Some(false), None, None);
        assert_eq!(approver_model_capsule_label(Some(&rules)), "规则审批（未配置模型）");
        assert_eq!(approver_model_status_label(&rules), "规则审批（未配置模型）");

        let configured_only = projection("config", Some(false), Some("qwen-max"), None);
        assert_eq!(approver_model_capsule_label(Some(&configured_only)), "规则审批（未启用 HTTP）");
        assert_eq!(approver_model_source(&configured_only), "团队审批配置");

        let http_default = projection("default", Some(true), None, Some("deepseek-chat"));
        assert_eq!(approver_model_capsule_label(Some(&http_default)), "deepseek-chat");
        assert_eq!(approver_model_status_label(&http_default), "deepseek-chat · 默认值");

        let env_rules = projection("env", Some(false), Some("env-model"), None);
        assert_eq!(approver_model_capsule_label(Some(&env_rules)), "规则审批（未启用 HTTP）");
        assert!(!env_rules.editable);

        // Legacy projections without the HTTP flag keep their effective display.
        let legacy = projection("config", None, None, Some("review"));
        assert_eq!(approver_model_capsule_label(Some(&legacy)), "review");
        assert_eq!(approver_model_status_label(&legacy), "review · 团队审批配置");
        assert_eq!(approver_model_capsule_label(None), "审批模型");
    }
}
