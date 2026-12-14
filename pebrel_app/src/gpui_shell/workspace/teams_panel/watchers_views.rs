//! Watcher alert strip and recovery/script rows for the teams panel body.

use super::*;

impl TeamsPanel {
    pub(super) fn has_watcher_alert(&self) -> bool {
        self.data.recovery_summary.circuit_open_count > 0
            || self.data.scripts_summary.circuit_open > 0
    }

    /// One-row danger strip, only painted while a recovery or script circuit is
    /// open. It sits above the run progress so a tripped team reads first.
    pub(super) fn render_watcher_alert_banner(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.has_watcher_alert() {
            return None;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let danger = theme.danger;
        let recovery = self.data.recovery_summary.circuit_open_count;
        let scripts = self.data.scripts_summary.circuit_open;
        let label = language.format(
            Message::WorkspaceTeamsWatchersAlert,
            &[("recovery", &recovery.to_string()), ("scripts", &scripts.to_string())],
        );
        let url = self.endpoint.as_ref().zip(self.data.project.as_ref()).map(|(endpoint, project)| {
            watchers_deep_link(&endpoint.url, &project.id)
        });
        let mut row = h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .min_w_0()
            .rounded_md()
            .border_1()
            .border_color(danger)
            .bg(danger.opacity(0.12))
            .debug_selector(|| "teams-watcher-alert".to_owned())
            .child(
                div().flex_shrink_0().w(px(7.0)).h(px(7.0)).rounded_full().bg(danger),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(danger)
                    .child(label),
            );
        if let Some(url) = url {
            row = row.child(
                Button::new("teams-watcher-alert-open")
                    .xsmall()
                    .ghost()
                    .icon(IconName::ExternalLink)
                    .tooltip(language.text(Message::WorkspaceTeamsWatchersOpen))
                    .debug_selector(|| "teams-watcher-alert-open".to_owned())
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        Some(row.into_any_element())
    }

    /// Compact "scripts & self-healing" strip under the roster. Collapsed to a
    /// single line when there is nothing to manage; one click flips the default
    /// expansion, exactly like the report run headers.
    pub(super) fn render_watchers_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let recovery = &self.data.recovery_summary;
        let scripts = &self.data.scripts_summary;
        let has_script_items = !scripts.items.is_empty();
        let expanded = watchers_expanded(has_script_items, self.has_watcher_alert(), self.watchers_toggled);
        let url = self.endpoint.as_ref().zip(self.data.project.as_ref()).map(|(endpoint, project)| {
            watchers_deep_link(&endpoint.url, &project.id)
        });
        let state_label =
            if recovery.enabled { Message::WorkspaceTeamsWatchersOn } else { Message::WorkspaceTeamsWatchersOff };
        let counts = language.format(
            Message::WorkspaceTeamsWatchersScriptsRunning,
            &[("running", &scripts.running.to_string()), ("total", &scripts.total.to_string())],
        );
        let title = format!(
            "{} {} · {} · {}",
            if expanded { "▾" } else { "▸" },
            language.text(Message::WorkspaceTeamsWatchersSection),
            language.text(state_label),
            counts,
        );
        let section_id = "teams-watchers-header";
        let mut header = h_flex()
            .id("teams-watchers-header")
            .items_center()
            .gap_2()
            .min_w_0()
            .cursor_pointer()
            .on_click(cx.listener(|panel, _, _, cx| panel.toggle_watchers_section(cx)))
            .debug_selector(move || section_id.to_owned())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(muted)
                    .child(title),
            );
        if let Some(url) = url {
            header = header.child(
                Button::new("teams-watchers-open")
                    .xsmall()
                    .ghost()
                    .icon(IconName::ExternalLink)
                    .tooltip(language.text(Message::WorkspaceTeamsWatchersOpen))
                    .debug_selector(|| "teams-watchers-open".to_owned())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        cx.open_url(&url);
                    })),
            );
        }

        let mut section = v_flex()
            .mt_2()
            .pt_2()
            .border_t_1()
            .border_color(card_divider_color(cx))
            .gap_1()
            .debug_selector(|| "teams-watchers-section".to_owned())
            .child(header);
        if !expanded {
            return section.into_any_element();
        }
        section = section.child(self.render_recovery_row(cx));
        if scripts.items.is_empty() {
            section = section.child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(muted)
                    .debug_selector(|| "teams-watchers-empty".to_owned())
                    .child(language.text(Message::WorkspaceTeamsWatchersNoScripts)),
            );
        } else {
            for script in &scripts.items {
                section = section.child(self.render_script_row(script, cx));
            }
        }
        section.into_any_element()
    }

    pub(super) fn render_recovery_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let recovery = &self.data.recovery_summary;
        let project_id = self.data.project.as_ref().map(|project| project.id.clone());
        let tripped = recovery.circuit_open_count;
        let dot = if tripped > 0 {
            theme.danger
        } else if recovery.enabled {
            theme.success
        } else {
            muted
        };
        let (count_text, count_color) = if tripped > 0 {
            (
                language.format(Message::WorkspaceTeamsWatchersTripped, &[("count", &tripped.to_string())]),
                theme.danger,
            )
        } else {
            (
                language.format(
                    Message::WorkspaceTeamsWatchersDayCount,
                    &[("count", &recovery.recent_24h_count.to_string())],
                ),
                muted,
            )
        };
        let mut row = h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .min_w_0()
            .debug_selector(|| "teams-watcher-recovery-row".to_owned())
            .child(div().flex_shrink_0().w(px(7.0)).h(px(7.0)).rounded_full().bg(dot))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .child(language.text(Message::WorkspaceTeamsWatchersRecovery)),
            )
            .child(div().flex_1().min_w_0())
            .child(div().flex_shrink_0().text_xs().text_color(count_color).child(count_text));
        if let Some(project_id) = project_id {
            if tripped > 0 {
                row = row.child(
                    Button::new("teams-watcher-recovery-reset")
                        .xsmall()
                        .ghost()
                        .debug_selector(|| "teams-watcher-recovery-reset".to_owned())
                        .label(language.text(Message::WorkspaceTeamsWatchersReset))
                        .disabled(self.recovery_busy)
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.reset_recovery(project_id.clone(), cx)
                        })),
                );
            } else {
                let enabled = recovery.enabled;
                let icon = if enabled { IconName::Pause } else { IconName::Play };
                let tooltip = if enabled {
                    Message::WorkspaceTeamsWatchersDisable
                } else {
                    Message::WorkspaceTeamsWatchersEnable
                };
                row = row.child(
                    Button::new("teams-watcher-recovery-toggle")
                        .xsmall()
                        .ghost()
                        .icon(icon)
                        .tooltip(language.text(tooltip))
                        .debug_selector(|| "teams-watcher-recovery-toggle".to_owned())
                        .disabled(self.recovery_busy)
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.toggle_recovery(project_id.clone(), !enabled, cx)
                        })),
                );
            }
        }
        row.into_any_element()
    }

    pub(super) fn render_script_row(&self, script: &ScriptItem, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let color = state_color(theme, script_state_key(script));
        let action = script_toggle_action(script);
        let icon = if action == ScriptAction::Stop { IconName::Pause } else { IconName::Play };
        let tooltip = if action == ScriptAction::Stop {
            Message::WorkspaceTeamsWatchersStop
        } else {
            Message::WorkspaceTeamsWatchersStart
        };
        let busy = self.toggling_scripts.contains(&script.id);
        let name = if !script.name.is_empty() {
            script.name.clone()
        } else if !script.entry.is_empty() {
            script.entry.clone()
        } else {
            script.id.clone()
        };
        let toggle_id = format!("teams-watcher-script-toggle-{}", script.id);
        let logs_id = format!("teams-watcher-script-logs-{}", script.id);
        let script_for_toggle = script.clone();
        let project_for_toggle = self.data.project.as_ref().map(|project| project.id.clone());
        let logs_url = self.endpoint.as_ref().zip(self.data.project.as_ref()).map(
            |(endpoint, project)| script_logs_deep_link(&endpoint.url, &project.id, &script.id),
        );
        let mut row = h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .min_w_0()
            .debug_selector({
                let id = script.id.clone();
                move || format!("teams-watcher-script-{}", id)
            })
            .child(div().flex_shrink_0().w(px(7.0)).h(px(7.0)).rounded_full().bg(color))
            .child(div().flex_1().min_w_0().truncate().text_xs().child(name));
        if script.trigger_count > 0 {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .px_1()
                    .rounded_full()
                    .bg(theme.secondary)
                    .text_xs()
                    .text_color(muted)
                    .child(format!("×{}", script.trigger_count)),
            );
        }
        if let Some(project_id) = project_for_toggle {
            row = row.child(
                Button::new(SharedString::from(toggle_id.clone()))
                    .xsmall()
                    .ghost()
                    .icon(icon)
                    .tooltip(language.text(tooltip))
                    .debug_selector(move || toggle_id.clone())
                    .disabled(busy)
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.toggle_script(
                            project_id.clone(),
                            script_for_toggle.clone(),
                            cx,
                        )
                    })),
            );
        }
        if let Some(url) = logs_url {
            row = row.child(
                Button::new(SharedString::from(logs_id.clone()))
                    .xsmall()
                    .ghost()
                    .icon(IconName::ExternalLink)
                    .tooltip(language.text(Message::WorkspaceTeamsWatchersOpenLogs))
                    .debug_selector(move || logs_id.clone())
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        row.into_any_element()
    }
}
