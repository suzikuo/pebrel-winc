//! Watcher alert strip and recovery/script rows for the teams panel body.

use super::*;

impl TeamsPanel {
    pub(super) fn has_watcher_alert(&self) -> bool {
        self.data.recovery_summary.circuit_open_count > 0
            || self.data.scripts_summary.circuit_open > 0
    }

    pub(in crate::gpui_shell::workspace::teams_panel) fn sync_watchers_fold(&mut self) {
        let project_id = self.data.project.as_ref().map(|project| project.id.as_str());
        let has_alert = self.has_watcher_alert();
        self.watchers_fold.sync(project_id, has_alert);
    }

    pub(in crate::gpui_shell::workspace::teams_panel) fn toggle_watchers_section(&mut self, cx: &mut Context<Self>) {
        let has_scripts = !self.data.scripts_summary.items.is_empty();
        self.sync_watchers_fold();
        self.watchers_fold.toggle(has_scripts, self.has_watcher_alert());
        cx.notify();
    }

    pub(in crate::gpui_shell::workspace::teams_panel) fn reveal_watchers_section(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let switched_home = self.chat_detail.top() != Some(&chat_details::ChatDetailView::Members);
        if switched_home {
            self.show_chat_detail(chat_details::ChatDetailView::Members, cx);
        }
        self.sync_watchers_fold();
        self.watchers_fold.force_open();
        // Index 2 in the home scroll column is `render_detail_team`, which holds
        // the scripts & self-healing section without overshooting its header.
        self.chat_detail.scroll.scroll_to_item(2);
        let focus = self
            .chat_detail
            .watchers_header_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        focus.focus(window, cx);
        if switched_home {
            let next_focus = focus.clone();
            window.on_next_frame(move |window, cx| {
                next_focus.focus(window, cx);
                window.refresh();
            });
        }
        cx.notify();
    }

    /// One-row danger strip, only painted while a recovery or script circuit is
    /// open. Sits below the drawer header and above the scroll area; clicking
    /// expands and focuses the scripts & self-healing section.
    pub(in crate::gpui_shell::workspace::teams_panel) fn render_watcher_alert_banner(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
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
        let action_label = language.pick("查看脚本与自愈", "View scripts & recovery");
        let row = h_flex()
            .id("teams-watcher-alert")
            .w_full()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .min_w_0()
            .flex_wrap()
            .flex_shrink_0()
            .rounded_md()
            .border_1()
            .border_color(danger)
            .bg(danger.opacity(0.12))
            .cursor_pointer()
            .role(gpui::Role::Button)
            .tab_index(0)
            .aria_label(format!("{label} · {action_label}"))
            .hover(|style| style.bg(danger.opacity(0.18)))
            .focus(|style| style.border_color(theme.ring))
            .on_key_down(cx.listener(|panel, event, window, cx| {
                if selectors::is_activate_key(event, false) {
                    cx.stop_propagation();
                    panel.reveal_watchers_section(window, cx);
                }
            }))
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.reveal_watchers_section(window, cx);
            }))
            .debug_selector(|| "teams-watcher-alert".to_owned())
            .child(
                div().flex_shrink_0().w(px(7.0)).h(px(7.0)).rounded_full().bg(danger),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(danger)
                    .child(label),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(danger)
                    .debug_selector(|| "teams-watcher-alert-action".to_owned())
                    .child(action_label),
            );
        Some(row.into_any_element())
    }

    /// Compact "scripts & self-healing" strip inside the detail drawer's team
    /// section. Explicit per-team collapse state keeps manual collapse intact
    /// across polling; a new circuit-open rising edge expands it once.
    pub(in crate::gpui_shell::workspace::teams_panel) fn render_watchers_section(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let has_script_items = !self.data.scripts_summary.items.is_empty();
        let has_alert = self.has_watcher_alert();
        self.sync_watchers_fold();
        let expanded = self.watchers_fold.is_expanded(has_script_items, has_alert);
        let focus = self
            .chat_detail
            .watchers_header_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let hover = theme.secondary;
        let ring = theme.ring;
        let recovery = &self.data.recovery_summary;
        let scripts = &self.data.scripts_summary;
        let state_label =
            if recovery.enabled { Message::WorkspaceTeamsWatchersOn } else { Message::WorkspaceTeamsWatchersOff };
        let counts = language.format(
            Message::WorkspaceTeamsWatchersScriptsRunning,
            &[("running", &scripts.running.to_string()), ("total", &scripts.total.to_string())],
        );
        let meta = format!("{} · {}", language.text(state_label), counts);
        let section_label = language.text(Message::WorkspaceTeamsWatchersSection);
        let section_id = "teams-watchers-header";
        let header = h_flex()
            .id("teams-watchers-header")
            .track_focus(&focus)
            .tab_index(0)
            .role(gpui::Role::Button)
            .aria_label(format!("{section_label} · {meta}"))
            .w_full()
            .items_center()
            .gap_2()
            .px_1()
            .py_1()
            .rounded_md()
            .min_w_0()
            .cursor_pointer()
            .border_1()
            .border_color(gpui::transparent_black())
            .hover(move |style| style.bg(hover))
            .focus(move |style| style.border_color(ring))
            .on_key_down(cx.listener(|panel, event, _, cx| {
                if selectors::is_activate_key(event, false) {
                    cx.stop_propagation();
                    panel.toggle_watchers_section(cx);
                }
            }))
            .on_click(cx.listener(|panel, _, _, cx| panel.toggle_watchers_section(cx)))
            .debug_selector(move || section_id.to_owned())
            .child(div().flex_shrink_0().text_xs().text_color(muted).child(if expanded { "▾" } else { "▸" }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(section_label),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child(meta),
            );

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
        let script_for_toggle = script.clone();
        let project_for_toggle = self.data.project.as_ref().map(|project| project.id.clone());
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
        row.into_any_element()
    }
}
