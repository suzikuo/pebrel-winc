//! Compact overview status bar and modal "团队设置" (Team Settings) dialog:
//! Approval mode, approval timeout, unattended mode and collaboration defaults.

use super::*;
use crate::teams::ApprovalConfigUpdate;
use pebrel_settings::MultiMentionDefault;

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

}
