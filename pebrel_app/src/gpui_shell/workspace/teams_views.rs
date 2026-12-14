//! Scrollable body of the Teams panel: overview, jobs, messages, reports.
//!
//! The fixed chrome (status bar, hero card, approvals strip, segment row) lives
//! in `teams_panel::header`; this module only decides what the selected segment
//! shows and emits document-open requests for briefs, reports and `team.json`.

use super::*;

/// Top-level sections of the panel. The data source (one snapshot poll plus a
/// separate reports fetch) is shared; the segment only changes rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::gpui_shell::workspace) enum Segment {
    #[default]
    Overview,
    Jobs,
    Messages,
    Reports,
}

impl Segment {
    pub(super) fn index(self) -> usize {
        match self {
            Segment::Overview => 0,
            Segment::Jobs => 1,
            Segment::Messages => 2,
            Segment::Reports => 3,
        }
    }
}

impl TeamsPanel {
    pub(super) fn render_active_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        match self.segment {
            Segment::Overview => self.render_overview(cx),
            Segment::Jobs => self.render_jobs_view(cx),
            Segment::Messages => self.render_messages_view(cx),
            Segment::Reports => self.render_reports_view(cx),
        }
    }

    /// View A: current-run progress, then the member roster. Team identity,
    /// health and approvals moved to the pinned chrome, so the body starts with
    /// the run the team is working through.
    fn render_overview(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let border = theme.border;
        let secondary = theme.secondary;
        let approvals = self
            .data
            .project
            .as_ref()
            .map(|project| self.pending_approvals(project).len())
            .unwrap_or(self.data.approvals.len());
        let summary = progress_summary(
            language,
            &self.data.jobs,
            &self.data.runs,
            &self.data.members,
            &self.data.approval_config,
            approvals,
            self.data.daemon_offline,
        );
        let mut column = v_flex()
            .gap_1()
            .pt_1()
            .debug_selector(|| "teams-view-overview".to_owned());
        if let Some(banner) = self.render_offline_banner(cx) {
            column = column.child(banner);
        }
        if let Some(alert) = self.render_watcher_alert_banner(cx) {
            column = column.child(alert);
        }
        if let Some(engine) = self.render_approval_strip(cx) {
            column = column.child(engine);
        }
        column = column.child(
            div()
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(secondary)
                .text_xs()
                .debug_selector(|| "teams-progress-summary".to_owned())
                .child(summary),
        );
        if let Some(progress) = self.render_run_progress(cx) {
            column = column.child(progress);
        }
        if let Some(params) = self.render_common_params(cx) {
            column = column.child(params);
        }
        let mut working = 0usize;
        let mut pending = 0usize;
        let mut idle = 0usize;
        for member in &self.data.members {
            match station_state(member, &self.data.approval_config) {
                StationState::Working => working += 1,
                StationState::Pending => pending += 1,
                StationState::Idle => idle += 1,
            }
        }
        column = column.child(
            h_flex()
                .items_center()
                .gap_2()
                .pt_1()
                .min_w_0()
                .debug_selector(|| "teams-station-overview".to_owned())
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(muted)
                        .child(language.text(Message::WorkspaceTeamsStationOverview)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .debug_selector(|| "teams-station-counts".to_owned())
                        .child(language.format(
                            Message::WorkspaceTeamsStationCounts,
                            &[
                                ("working", &working.to_string()),
                                ("pending", &pending.to_string()),
                                ("idle", &idle.to_string()),
                            ],
                        )),
                ),
        );
        if self.data.members.is_empty() {
            column = column.child(
                div()
                    .debug_selector(|| "teams-members-empty".to_owned())
                    .text_xs()
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsNoMembers)),
            );
        }
        // Coordinator first, then busy, online, offline; the sort is stable so
        // the hub order is kept inside each bucket.
        let mut members: Vec<&Member> = self.data.members.iter().collect();
        members.sort_by_key(|member| member_rank(member));
        for member in members {
            column = column.child(self.render_member(member, cx));
        }
        column = column.child(self.render_watchers_section(cx));
        column.into_any_element()
    }

    /// Read-only snapshot of the settings people otherwise open the web console
    /// for: approval mode, team primary model and escalation parameters.
    fn render_common_params(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let config = &self.data.approval_config;
        let mode = [config.mode.as_str(), config.approval_mode.as_str(), config.approval_engine.mode.as_str()]
            .into_iter()
            .find(|value| !value.trim().is_empty());
        let model = primary_model_label(language, &self.data.members);
        let escalation = &config.escalation;
        let timeout = if escalation.timeout_sec > 0 {
            escalation.timeout_sec
        } else {
            escalation.effective_sec
        };
        let timeout_action = escalation.timeout_action.trim();
        let has_escalation = timeout > 0 || !timeout_action.is_empty() || escalation.unattended_mode;
        let mut rows = v_flex().gap_1();
        let mut has_rows = false;
        if let Some(mode) = mode {
            has_rows = true;
            rows = rows.child(parameter_row(
                "teams-params-approval-mode",
                language.text(Message::WorkspaceTeamsParamsApprovalMode),
                approval_mode_label(language, mode),
                muted,
            ));
        }
        if let Some(model) = model {
            has_rows = true;
            rows = rows.child(parameter_row(
                "teams-params-primary-model",
                language.text(Message::WorkspaceTeamsParamsPrimaryModel),
                model,
                muted,
            ));
        }
        if has_escalation {
            has_rows = true;
            let timeout_label = if timeout > 0 {
                let seconds = timeout.to_string();
                if timeout_action.is_empty() || timeout_action.eq_ignore_ascii_case("deny") {
                    language.format(
                        Message::WorkspaceTeamsParamsTimeoutAutoDeny,
                        &[("sec", &seconds)],
                    )
                } else {
                    language.format(
                        Message::WorkspaceTeamsParamsTimeoutAuto,
                        &[("sec", &seconds)],
                    )
                }
            } else {
                language.text(Message::WorkspaceTeamsParamsTimeoutWait).to_owned()
            };
            rows = rows.child(parameter_row(
                "teams-params-approval-timeout",
                language.text(Message::WorkspaceTeamsParamsApprovalTimeout),
                timeout_label,
                muted,
            ));
            rows = rows.child(parameter_row(
                "teams-params-unattended",
                language.text(Message::WorkspaceTeamsParamsUnattended),
                language
                    .text(if escalation.unattended_mode {
                        Message::WorkspaceTeamsWatchersOn
                    } else {
                        Message::WorkspaceTeamsWatchersOff
                    })
                    .to_owned(),
                muted,
            ));
        }
        if !has_rows {
            return None;
        }
        Some(
            v_flex()
                .gap_1()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .debug_selector(|| "teams-common-params".to_owned())
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(language.text(Message::WorkspaceTeamsCommonParams)),
                )
                .child(rows)
                .into_any_element(),
        )
    }

    fn has_watcher_alert(&self) -> bool {
        self.data.recovery_summary.circuit_open_count > 0
            || self.data.scripts_summary.circuit_open > 0
    }

    /// Offline snapshot strip: the hub served `team.json` plus the read-only
    /// history DB because the project daemon is down. Degradation codes tell an
    /// intentionally empty roster/history apart from an unreadable one.
    fn render_offline_banner(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.data.daemon_offline {
            return None;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let items: Vec<String> = self
            .data
            .degradation
            .iter()
            .map(|code| degradation_label(language, code))
            .collect();
        let mut column = v_flex()
            .gap_1()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(theme.warning)
            .bg(theme.warning.opacity(0.10))
            .debug_selector(|| "teams-offline-banner".to_owned())
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.warning)
                    .child(language.text(Message::WorkspaceTeamsOfflineSnapshot)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(language.text(Message::WorkspaceTeamsOfflineSnapshotHint)),
            );
        if !items.is_empty() {
            column = column.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .debug_selector(|| "teams-degraded-reads".to_owned())
                    .child(language.format(
                        Message::WorkspaceTeamsDegradedReads,
                        &[("items", &items.join("; "))],
                    )),
            );
        }
        Some(column.into_any_element())
    }

    /// Built-in approval engine row: current mode plus daemon availability.
    /// The engine replaces the approver's shift state, so this row never paints
    /// 放假/下班 markers; the fallback ConPTY control only appears while smart
    /// mode needs one or a pane already exists.
    fn render_approval_strip(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let config = &self.data.approval_config;
        let engine = &config.approval_engine;
        if config.mode.is_empty() && config.approval_mode.is_empty() && engine.state.is_empty() {
            return None;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let mode = [config.mode.as_str(), config.approval_mode.as_str(), engine.mode.as_str()]
            .into_iter()
            .find(|mode| !mode.is_empty())
            .unwrap_or("");
        let mode_label = approval_mode_label(language, mode);
        let online = engine.state == "online";
        let dot = if online {
            theme.success
        } else if engine.state == "unavailable" {
            theme.danger
        } else {
            theme.warning
        };
        let mut row = h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .min_w_0()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .debug_selector(|| "teams-approval-engine".to_owned())
            .child(div().flex_shrink_0().w(px(7.0)).h(px(7.0)).rounded_full().bg(dot))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(language.text(Message::WorkspaceTeamsApprovalEngine)),
            )
            .when(!mode.is_empty(), |row| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .debug_selector(|| "teams-approval-mode".to_owned())
                        .child(language.format(
                            Message::WorkspaceTeamsApprovalEngineMode,
                            &[("mode", &mode_label)],
                        )),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(if online { theme.success } else { theme.warning })
                    .child(approval_engine_state_label(language, &engine.state)),
            );
        if online {
            row = row.child(div().flex_1());
        } else {
            row = row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .debug_selector(|| "teams-approval-engine-offline".to_owned())
                    .child(language.text(Message::WorkspaceTeamsApprovalEngineOfflineHint)),
            );
        }
        if let Some(control) = self.render_conpty_control(cx) {
            row = row.child(control);
        }
        Some(row.into_any_element())
    }

    /// ConPTY open/close control, only painted while a fallback pane is needed
    /// or exists. The button delegates to the dedicated lifecycle endpoint; no
    /// pane choreography happens in the renderer.
    fn render_conpty_control(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let conpty = &self.data.approval_config.conpty;
        let visible = conpty.required
            || conpty.pane_id.is_some()
            || matches!(conpty.state.as_str(), "open" | "opening" | "closing" | "failed");
        if !visible {
            return None;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let busy = self.conpty_busy || matches!(conpty.state.as_str(), "opening" | "closing");
        let mut control = h_flex().flex_shrink_0().items_center().gap_1();
        if let Some(pane) = conpty.pane_id {
            control = control.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .debug_selector(|| "teams-conpty-pane".to_owned())
                    .child(language.format(
                        Message::WorkspaceTeamsConptyPane,
                        &[("id", &pane.to_string())],
                    )),
            );
        }
        if busy {
            let opening = conpty.state == "opening";
            return Some(
                control
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .debug_selector(|| "teams-conpty-busy".to_owned())
                            .child(language.text(if opening {
                                Message::WorkspaceTeamsConptyOpening
                            } else {
                                Message::WorkspaceTeamsConptyClosing
                            })),
                    )
                    .into_any_element(),
            );
        }
        if conpty.pane_id.is_some() && conpty.can_close {
            let selector = "teams-conpty-toggle".to_owned();
            return Some(
                control
                    .child(
                        Button::new(SharedString::from(selector.clone()))
                            .small()
                            .ghost()
                            .debug_selector(move || selector.clone())
                            .label(language.text(Message::WorkspaceTeamsConptyClose))
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.toggle_approval_conpty(false, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        if conpty.can_open {
            let selector = "teams-conpty-toggle".to_owned();
            return Some(
                control
                    .child(
                        Button::new(SharedString::from(selector.clone()))
                            .small()
                            .ghost()
                            .debug_selector(move || selector.clone())
                            .label(language.text(Message::WorkspaceTeamsConptyOpen))
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.toggle_approval_conpty(true, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        let hint = if !conpty.runtime_available {
            language.text(Message::WorkspaceTeamsConptyUnavailable)
        } else if conpty.required {
            language.text(Message::WorkspaceTeamsConptyRequired)
        } else {
            language.text(Message::WorkspaceTeamsConptyUnavailable)
        };
        Some(
            control
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .debug_selector(|| "teams-conpty-hint".to_owned())
                        .child(hint),
                )
                .into_any_element(),
        )
    }

    /// One-row danger strip, only painted while a recovery or script circuit is
    /// open. It sits above the run progress so a tripped team reads first.
    fn render_watcher_alert_banner(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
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
    fn render_watchers_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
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

    fn render_recovery_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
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

    fn render_script_row(&self, script: &ScriptItem, cx: &mut Context<Self>) -> gpui::AnyElement {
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

    /// Delivery progress and the independent backlog count for this project.
    fn render_run_progress(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let progress = format::run_progress(&self.data.jobs, &self.data.runs);
        if progress.total == 0 && progress.backlog == 0 {
            return None;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let mut bar = h_flex()
            .h(px(6.0))
            .w_full()
            .rounded_full()
            .overflow_hidden()
            .bg(theme.border)
            .debug_selector(|| "teams-run-progress-bar".to_owned());
        for (count, color) in [
            (progress.done, theme.success),
            (progress.running, theme.primary),
            (progress.review, theme.muted_foreground),
            (progress.failed, theme.danger),
            (progress.queued, theme.warning),
            (progress.assigned, theme.primary),
            (progress.other, theme.border),
        ] {
            if count > 0 {
                bar = bar.child(div().h_full().flex_grow(count as f32).bg(color));
            }
        }

        let mut metrics = h_flex()
            .items_center()
            .gap_2()
            .flex_wrap()
            .debug_selector(|| "teams-run-progress-metrics".to_owned());
        for (count, color, message) in [
            (progress.queued, theme.warning, Message::WorkspaceTeamsProgressQueued),
            (progress.assigned, theme.primary, Message::WorkspaceTeamsProgressAssigned),
            (progress.running, theme.primary, Message::WorkspaceTeamsProgressRunning),
            (progress.done, theme.success, Message::WorkspaceTeamsProgressDone),
            (progress.failed, theme.danger, Message::WorkspaceTeamsProgressFailed),
            (progress.review, theme.muted_foreground, Message::WorkspaceTeamsProgressReview),
        ] {
            if count > 0 || message == Message::WorkspaceTeamsProgressQueued {
                metrics = metrics.child(
                    div()
                        .text_xs()
                        .text_color(color)
                        .child(language.format(message, &[("count", &count.to_string())])),
                );
            }
        }

        Some(
            v_flex()
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(theme.secondary)
                .debug_selector(|| "teams-run-progress".to_owned())
                .when(progress.total > 0, |card| {
                    card.child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(language.text(Message::WorkspaceTeamsRunProgress)),
                            )
                            .child(div().flex_1())
                            .child(div().text_xs().font_weight(gpui::FontWeight::MEDIUM).child(
                                format!(
                                    "{}/{} · {}%",
                                    progress.done,
                                    progress.total,
                                    progress.percent()
                                ),
                            )),
                    )
                    .child(bar)
                })
                .child(metrics)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .debug_selector(|| "teams-backlog-count".to_owned())
                        .child(language.format(
                            Message::WorkspaceTeamsProgressBacklog,
                            &[("count", &progress.backlog.to_string())],
                        )),
                )
                .into_any_element(),
        )
    }

    fn render_jobs_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let mut column = v_flex()
            .gap_1()
            .debug_selector(|| "teams-view-jobs".to_owned())
            .child(self.render_job_zones(cx));
        if self.data.jobs.is_empty() {
            column = column.child(
                div()
                    .debug_selector(|| "teams-jobs-empty".to_owned())
                    .text_xs()
                    .text_color(muted)
                    .child(language.text(if self.data.daemon_offline {
                        Message::WorkspaceTeamsNoHistoricalJobs
                    } else {
                        Message::WorkspaceTeamsNoJobs
                    })),
            );
        }
        column.into_any_element()
    }

    fn render_messages_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let mut column = v_flex()
            .gap_1()
            .debug_selector(|| "teams-view-messages".to_owned())
            .child(self.render_recent_messages(cx));
        if self.data.recent_messages.is_empty() {
            column = column.child(
                div()
                    .debug_selector(|| "teams-messages-empty".to_owned())
                    .text_xs()
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsNoMessages)),
            );
        }
        column.into_any_element()
    }

    fn render_reports_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let secondary = cx.theme().secondary;
        let link = cx.theme().link;
        let mut column = v_flex()
            .gap_1()
            .pt_1()
            .debug_selector(|| "teams-view-reports".to_owned());
        column = column.child(
            h_flex()
                .items_center()
                .gap_2()
                .debug_selector(|| "teams-reports-header".to_owned())
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(muted)
                        .child(language.text(Message::WorkspaceTeamsSegmentReports)),
                )
                .child(
                    Button::new("teams-reports-refresh")
                        .small()
                        .ghost()
                        .debug_selector(|| "teams-reports-refresh".to_owned())
                        .label(language.text(Message::WorkspaceTeamsRefresh))
                        .disabled(self.reports_loading)
                        .on_click(cx.listener(|panel, _, _, cx| panel.load_reports(cx))),
                ),
        );
        if self.reports_loading {
            column = column.child(
                div()
                    .debug_selector(|| "teams-reports-loading".to_owned())
                    .text_xs()
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsReportsLoading)),
            );
        }
        if let Some(error) = &self.reports_error {
            column = column.child(
                div()
                    .debug_selector(|| "teams-reports-error".to_owned())
                    .text_xs()
                    .text_color(danger)
                    .child(
                        language.format(Message::WorkspaceTeamsReportsFailed, &[("error", error)]),
                    ),
            );
        }
        if !self.reports_loading && self.reports_error.is_none() && self.reports.is_empty() {
            column = column.child(
                div()
                    .debug_selector(|| "teams-reports-empty".to_owned())
                    .text_xs()
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsNoReports)),
            );
        }
        for (run_index, run) in self.reports.iter().enumerate() {
            // The newest run starts open, history starts folded; a click flips
            // exactly one run away from that default.
            let run_key = if run.run_id.is_empty() {
                format!("#{run_index}")
            } else {
                run.run_id.clone()
            };
            let expanded =
                (run_index == 0) != self.report_run_toggled.contains(&run_key);
            let label = if run.run_id.is_empty() {
                language.text(Message::WorkspaceTeamsSegmentReports).to_owned()
            } else {
                language.format(Message::WorkspaceTeamsRunLabel, &[("run", run.run_id.as_str())])
            };
            let mut header = h_flex()
                .id(SharedString::from(format!("teams-report-run-row-{run_index}")))
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .min_w_0()
                .rounded_md()
                .cursor_pointer()
                .hover(move |row| row.bg(secondary))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(muted)
                        .child(if expanded { "▾" } else { "▸" }),
                )
                .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(label))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("({})", run.reports.len())),
                )
                .on_click(cx.listener({
                    let run_key = run_key.clone();
                    move |panel, _, _, cx| panel.toggle_report_run(run_key.clone(), cx)
                }));
            if !run.run_id.is_empty() {
                header = header.debug_selector({
                    let run_id = run.run_id.clone();
                    move || format!("teams-report-run-{run_id}")
                });
            }
            column = column.child(header);
            if !expanded {
                continue;
            }
            for (file_index, file) in run.reports.iter().enumerate() {
                let path = report_host_path(file);
                let mut meta = vec![human_size(file.size)];
                if let Some(stamp) = non_empty(file.mtime.as_deref()) {
                    meta.push(short_stamp(stamp));
                }
                let mut row = h_flex()
                    .id(SharedString::from(format!("teams-report-row-{run_index}-{file_index}")))
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .debug_selector(move || format!("teams-report-{run_index}-{file_index}"))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(file.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .truncate()
                                    .child(meta.join(" · ")),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(if path.is_some() { link } else { muted })
                            .debug_selector({
                                move || format!("teams-report-open-{run_index}-{file_index}")
                            })
                            .child(language.text(Message::CommonOpen)),
                    );
                if path.is_some() {
                    // `host_path` may be a WSL UNC behind an unreachable 9P
                    // redirect; `open_report` probes off-thread and falls back
                    // to the hub-proxied read-only preview.
                    let file = file.clone();
                    let run_id = run.run_id.clone();
                    row = row.cursor_pointer().hover(move |row| row.bg(secondary)).on_click(
                        cx.listener(move |panel, _, _, cx| {
                            panel.open_report(&run_id, &file, cx)
                        }),
                    );
                } else {
                    row = row.opacity(0.6);
                }
                column = column.child(row);
            }
        }
        column.into_any_element()
    }

    fn render_member(&self, member: &Member, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let approver = member.is_approver || member.id == "approver";
        let engine = &self.data.approval_config;
        let engine_state = approval_engine_state_label(language, &engine.approval_engine.state);
        let engine_mode = approval_mode_label(
            language,
            if engine.mode.is_empty() { engine.approval_engine.mode.as_str() } else { engine.mode.as_str() },
        );
        let station = station_state(member, engine);
        let station_label = station_state_label(language, station);
        let station_color = match station {
            StationState::Working => theme.success,
            StationState::Pending => theme.warning,
            StationState::Idle => theme.muted_foreground,
        };
        let channel_label = member_channel_label(language, member);
        let job = self.job_title(member).map(str::to_owned);
        let pane_id = member.pane_id;
        let window_id = member.window_id;
        let offline = member.state == "offline" && !approver;
        let quota_status = if member.quota_paused() {
            let resume = member.resume_at.as_deref()
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                .map(|time| time.with_timezone(&chrono::Local).format("%m-%d %H:%M:%S").to_string());
            Some(match resume {
                Some(resume) => language.format(Message::WorkspaceTeamsQuotaResumeAt, &[("time", &resume)]),
                None => language.text(Message::WorkspaceTeamsQuotaPaused).to_owned(),
            })
        } else if member.state == "switching_agent" {
            Some(language.text(Message::WorkspaceTeamsSwitchingAgent).to_owned())
        } else {
            None
        };
        let pane_label = pane_id.map(|id| {
            language.format(Message::WorkspaceTeamsPaneLabel, &[("id", &id.to_string())])
        });
        let detail = if approver {
            let mut parts = vec![
                language.text(Message::WorkspaceTeamsApprovalEngine).to_owned(),
            ];
            if !engine_mode.is_empty() {
                parts.push(engine_mode);
            }
            if !engine.approval_engine.state.is_empty() {
                parts.push(engine_state.to_owned());
            }
            Some(parts.join(" · "))
        } else if let Some(job) = &job {
            Some(format!("{}: {}", language.text(Message::WorkspaceTeamsCurrentJob), job))
        } else {
            None
        };
        // The row is named by its role (中文角色名), falling back to the id; the
        // raw id always stays visible on the secondary line.
        let role = member.role.trim();
        let primary = if role.is_empty() { member.id.clone() } else { role.to_owned() };
        let hover_group = SharedString::from(format!("teams-member-hover-{}", member.id));
        let member_for_menu = member.clone();
        let member_for_button = member.clone();
        let stream_member = member.id.clone();
        let row = h_flex()
            .id(SharedString::from(format!("teams-member-row-{}", member.id)))
            .debug_selector({
                let id = member.id.clone();
                move || format!("teams-member-{}", id)
            })
            .group(hover_group.clone())
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .when(pane_id.is_some(), |row| row.cursor_pointer().hover(|row| row.bg(theme.secondary)))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(if quota_status.is_some() {
                        theme.warning
                    } else if approver {
                        if engine.approval_engine.state.is_empty() {
                            theme.muted_foreground
                        } else if engine.approval_engine.state == "online" {
                            theme.success
                        } else {
                            theme.warning
                        }
                    } else {
                        station_color
                    }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .debug_selector({
                                        let id = member.id.clone();
                                        move || format!("teams-member-role-{id}")
                                    })
                                    .child(primary),
                            )
                            .when(member.is_coordinator, |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .px_1()
                                        .rounded_full()
                                        .bg(theme.primary.opacity(0.15))
                                        .text_color(theme.primary)
                                        .debug_selector({
                                            let id = member.id.clone();
                                            move || format!("teams-member-coordinator-{id}")
                                        })
                                        .child(language.text(Message::WorkspaceTeamsCoordinator)),
                                )
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .px_1()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_color(theme.muted_foreground)
                                    .debug_selector({
                                        let id = member.id.clone();
                                        move || format!("teams-member-channel-{id}")
                                    })
                                    .child(channel_label),
                            )
                            .when_some(pane_label, |row, label| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .debug_selector({
                                            let id = member.id.clone();
                                            move || format!("teams-member-pane-{id}")
                                        })
                                        .child(label),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(station_color)
                                    .debug_selector({
                                        let id = member.id.clone();
                                        move || format!("teams-member-state-{id}")
                                    })
                                    .child(station_label),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .debug_selector({
                                        let id = member.id.clone();
                                        move || format!("teams-member-id-{id}")
                                    })
                                    .child(member.id.clone()),
                            )
                            .when_some(detail, |line, detail| {
                                let id = member.id.clone();
                                let prefix = if approver {
                                    "teams-member-engine"
                                } else if job.is_some() {
                                    "teams-member-job"
                                } else {
                                    "teams-member-state"
                                };
                                line.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .debug_selector(move || format!("{prefix}-{id}"))
                                        .child(format!("· {detail}")),
                                )
                            }),
                    )
                    .when_some(quota_status, |column, status| {
                        let id = member.id.clone();
                        column.child(div().text_xs().text_color(theme.warning)
                            .debug_selector(move || format!("teams-member-quota-{id}"))
                            .child(status))
                    })
                    .when_some(member.agent_action_error.as_ref(), |column, error| {
                        column.child(div().text_xs().text_color(theme.danger).truncate()
                            .child(language.format(Message::WorkspaceTeamsAgentActionError, &[("detail", error)])))
                    }),
            )
            .when(offline, |row| {
                let id = member.id.clone();
                let on_leave = member.on_leave;
                let badge_text: &str = if on_leave {
                    if language.code().starts_with("zh") { "放假" } else { "Leave" }
                } else {
                    language.text(Message::MobileOffline)
                };
                row.child(
                    div()
                        .flex_shrink_0()
                        .debug_selector(move || format!("teams-member-offline-{}", id))
                        .text_xs()
                        .text_color(if on_leave { theme.warning } else { theme.danger })
                        .child(badge_text),
                )
            })
            .when_some(pane_id.filter(|_| member.rpc && !offline), |row, pane| {
                let selector = format!("teams-agent-stream-{stream_member}");
                row.child(Button::new(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone()).small().label(language.text(Message::WorkspaceTeamsAgentStream))
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        cx.stop_propagation();
                        panel.open_agent_stream(stream_member.clone(), pane, window, cx);
                    })))
            })
            .child(
                // Hover-only ghost `⋯`; it keeps its 20px slot so rows never
                // shift, and opens the same menu as right-click.
                div()
                    .id(SharedString::from(format!(
                        "teams-member-menu-button-{}",
                        member.id
                    )))
                    .flex_shrink_0()
                    .w(px(20.0))
                    .h(px(20.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(theme.muted_foreground)
                    .opacity(0.0)
                    .group_hover(hover_group, |button| button.opacity(1.0))
                    .hover(|button| button.bg(theme.secondary))
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(
                            language.text(Message::WorkspaceTeamsMemberActions),
                        )
                        .build(window, cx)
                    })
                    .debug_selector({
                        let id = member.id.clone();
                        move || format!("teams-member-menu-button-{id}")
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |panel, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            panel.open_member_menu(
                                member_for_button.clone(),
                                event.position,
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
                    .child(Icon::new(IconName::Ellipsis).with_size(px(14.0))),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |panel, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    panel.open_member_menu(member_for_menu.clone(), event.position, window, cx);
                }),
            );
        row.when_some(pane_id, |row, pane_id| {
            row.on_click(cx.listener(move |panel, _, _, cx| {
                panel.request_focus(pane_id, window_id, cx)
            }))
        })
        .into_any_element()
    }

    fn render_job_zones(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let warning = cx.theme().warning;
        let mut column = v_flex().gap_1().pt_2();

        let mut active: Vec<&Job> = self
            .data
            .jobs
            .iter()
            .filter(|job| is_active_state(&job.state))
            .collect();
        active.sort_by_key(|job| u8::from(job.state != "assigned"));
        let awaiting = active.iter().filter(|job| job.state == "assigned").count();
        let badge = (awaiting > 0).then(|| {
            language.format(
                Message::WorkspaceTeamsPendingAck,
                &[("count", &awaiting.to_string())],
            )
        });
        column = column.child(self.zone_header(
            "teams-zone-active",
            language.text(Message::WorkspaceTeamsZoneActive).to_owned(),
            active.len(),
            badge,
            muted,
            warning,
        ));
        for job in active {
            column = column.child(self.render_job_row(job, cx));
        }

        let backlog: Vec<&Job> =
            self.data.jobs.iter().filter(|job| job.state == "queued").collect();
        if !backlog.is_empty() {
            column = column.child(self.zone_header(
                "teams-zone-backlog",
                language.text(Message::WorkspaceTeamsZoneBacklog).to_owned(),
                backlog.len(),
                None,
                muted,
                warning,
            ));
            for job in backlog {
                column = column.child(self.render_job_row(job, cx));
            }
        }

        let history: Vec<&Job> =
            self.data.jobs.iter().filter(|job| is_terminal_state(&job.state)).collect();
        if !history.is_empty() {
            column = column.child(self.history_header(history.len(), cx));
            if self.history_expanded {
                let mut runs: Vec<(String, Vec<&Job>)> = Vec::new();
                for job in history {
                    match runs.iter_mut().find(|(run_id, _)| *run_id == job.run_id) {
                        Some((_, jobs)) => jobs.push(job),
                        None => runs.push((job.run_id.clone(), vec![job])),
                    }
                }
                for (run_id, jobs) in runs {
                    if !run_id.is_empty() {
                        column = column.child(
                            div().text_xs().text_color(muted).child(run_id),
                        );
                    }
                    for job in jobs {
                        column = column.child(self.render_job_row(job, cx));
                    }
                }
            }
        }
        column.into_any_element()
    }

    fn zone_header(
        &self,
        id: &'static str,
        title: String,
        count: usize,
        badge: Option<String>,
        muted: gpui::Hsla,
        warning: gpui::Hsla,
    ) -> gpui::AnyElement {
        h_flex()
            .items_center()
            .gap_2()
            .pt_1()
            .debug_selector(move || format!("{id}-header"))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("{title} ({count})")),
            )
            .when_some(badge, |row, badge| {
                row.child(
                    div()
                        .text_xs()
                        .px_1()
                        .rounded_full()
                        .bg(warning.opacity(0.15))
                        .text_color(warning)
                        .child(badge),
                )
            })
            .into_any_element()
    }

    fn history_header(&self, count: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let label = if self.history_expanded {
            Message::WorkspaceTeamsCollapse
        } else {
            Message::WorkspaceTeamsExpand
        };
        h_flex()
            .items_center()
            .gap_2()
            .pt_1()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .debug_selector(|| "teams-zone-history-header".to_owned())
                    .child(format!("{} ({count})", language.text(Message::WorkspaceTeamsZoneHistory))),
            )
            .child(
                Button::new("teams-history-toggle")
                    .small()
                    .ghost()
                    .debug_selector(|| "teams-history-toggle".to_owned())
                    .label(language.text(label))
                    .on_click(cx.listener(|panel, _, _, cx| panel.toggle_history(cx))),
            )
            .into_any_element()
    }

    fn render_job_row(&self, job: &Job, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let language = crate::gpui_shell::config::ui_language(cx);
        let expanded = self.expanded_job.as_deref() == Some(job.id.as_str());
        let mut meta = Vec::new();
        if let Some(who) = non_empty(job.assigned_to.as_deref()) {
            meta.push(who.to_owned());
        }
        if !job.role.is_empty() {
            meta.push(job.role.clone());
        }
        if job.priority != 0 {
            meta.push(format!("P{}", job.priority));
        }
        meta.push(format!("#{}", job.id));
        let card = v_flex()
            .id(SharedString::from(format!("teams-job-row-{}", job.id)))
            .gap_1()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .hover(|card| card.bg(theme.secondary))
            .when(expanded, |card| card.bg(theme.secondary))
            .debug_selector({
                let id = job.id.clone();
                move || format!("teams-job-{}", id)
            })
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(6.0))
                            .h(px(6.0))
                            .rounded_full()
                            .bg(state_color(theme, &job.state)),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(job.title.clone()))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(state_color(theme, &job.state))
                            .child(job.state.clone()),
                    )
                    .when(job.historical, |row| {
                        let id = job.id.clone();
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .px_1()
                                .rounded_full()
                                .bg(theme.secondary)
                                .text_color(theme.muted_foreground)
                                .debug_selector(move || format!("teams-job-historical-{id}"))
                                .child(language.text(Message::WorkspaceTeamsHistorical)),
                        )
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .debug_selector({
                        let id = job.id.clone();
                        move || format!("teams-job-meta-{}", id)
                    })
                    .child(meta.join(" · ")),
            )
            .on_click(cx.listener({
                let id = job.id.clone();
                move |panel, _, _, cx| panel.toggle_job(id.clone(), cx)
            }));
        v_flex()
            .gap_1()
            .child(card)
            .when(expanded, |column| column.child(self.render_job_detail(job, cx)))
            .into_any_element()
    }

    fn render_job_detail(&self, job: &Job, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let mut column = v_flex()
            .gap_1()
            .pl_3()
            .pr_2()
            .pb_1()
            .debug_selector({
                let id = job.id.clone();
                move || format!("teams-job-detail-{}", id)
            })
            .child(detail_row(
                language.text(Message::WorkspaceTeamsJobId),
                job.id.clone(),
                muted,
            ));
        if !job.role.is_empty() {
            column = column.child(detail_row(
                language.text(Message::WorkspaceTeamsJobRole),
                job.role.clone(),
                muted,
            ));
        }
        column = column.child(detail_row(
            language.text(Message::WorkspaceTeamsJobPriority),
            job.priority.to_string(),
            muted,
        ));
        if !job.summary.is_empty() {
            column = column.child(
                div().text_xs().text_color(muted).child(job.summary.clone()),
            );
        }
        if !job.depends_on.is_empty() {
            let mut deps = h_flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .debug_selector({
                    let id = job.id.clone();
                    move || format!("teams-job-deps-{}", id)
                })
                .child(
                    div()
                        .w(px(64.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(muted)
                        .child(language.text(Message::WorkspaceTeamsDependsOn)),
                );
            for dependency in &job.depends_on {
                let satisfied = self.data.jobs.iter().any(|candidate| {
                    candidate.id == *dependency
                        && matches!(candidate.state.as_str(), "done" | "completed")
                });
                let color = if satisfied { theme.success } else { theme.danger };
                let mut chip = h_flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .min_w_0()
                    .max_w_full()
                    .rounded_full()
                    .bg(color.opacity(0.12))
                    .debug_selector({
                        let job_id = job.id.clone();
                        let dependency = dependency.clone();
                        let prefix = if satisfied {
                            "teams-job-dep"
                        } else {
                            "teams-job-dep-unmet"
                        };
                        move || format!("{prefix}-{job_id}-{dependency}")
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(color)
                            .child(dependency.clone()),
                    );
                if !satisfied {
                    chip = chip.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(color)
                            .child(language.text(Message::WorkspaceTeamsDependencyPending)),
                    );
                }
                deps = deps.child(chip);
            }
            column = column.child(deps);
        }
        if let Some(path) = non_empty(job.brief_path.as_deref()) {
            column = column.child(self.render_open_path(
                cx,
                format!("teams-open-brief-{}", job.id),
                language.text(Message::WorkspaceTeamsOpenBrief),
                PathBuf::from(path),
            ));
        }
        if let Some(path) = non_empty(job.report_path.as_deref()) {
            column = column.child(self.render_open_path(
                cx,
                format!("teams-open-report-{}", job.id),
                language.text(Message::WorkspaceTeamsOpenReport),
                PathBuf::from(path),
            ));
        }
        for (label, stamp) in [
            (Message::WorkspaceTeamsJobCreated, job.created_at.as_deref()),
            (Message::WorkspaceTeamsJobUpdated, job.updated_at.as_deref()),
            (Message::WorkspaceTeamsJobAssigned, job.assigned_at.as_deref()),
        ] {
            if let Some(stamp) = non_empty(stamp) {
                column = column.child(detail_row(language.text(label), stamp.to_owned(), muted));
            }
        }
        column.into_any_element()
    }

    fn render_recent_messages(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let mut column = v_flex().gap_1().pt_2();
        column = column.child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .debug_selector(|| "teams-recent-messages".to_owned())
                .child(language.format(
                    Message::WorkspaceTeamsRecentMessagesLatest,
                    &[("count", &RECENT_MESSAGE_LIMIT.to_string())],
                )),
        );
        // Newest first: the feed answers "what happened last" without scrolling.
        for message in self.data.recent_messages.iter().rev().take(RECENT_MESSAGE_LIMIT) {
            let expanded = self.expanded_messages.contains(&message.id);
            let color = message_kind_color(theme, &message.kind);
            let kind_label = message_kind_label(language, &message.kind);
            let from = participant_label(language, &self.data.members, &message.from_id);
            let to = participant_label(language, &self.data.members, &message.to_id);
            let route = match (from.is_empty(), to.is_empty()) {
                (false, false) => format!("{from}→{to}"),
                (false, true) => from,
                (true, false) => to,
                (true, true) => String::new(),
            };
            let body = sanitize_message_body(&message.body, language);
            let time =
                message.created_at.as_deref().map(short_time).unwrap_or_default().to_owned();
            let mut card = v_flex()
                .id(SharedString::from(format!("teams-message-row-{}", message.id)))
                .gap_1()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .hover(|card| card.bg(theme.secondary))
                .debug_selector({
                    let id = message.id.clone();
                    move || format!("teams-message-{}", id)
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .when(!message.kind.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .px_1()
                                    .rounded_full()
                                    .bg(color.opacity(0.15))
                                    .text_color(color)
                                    .debug_selector({
                                        let id = message.id.clone();
                                        move || format!("teams-message-kind-{}", id)
                                    })
                                    .child(kind_label),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(route),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(time),
                        ),
                );
            if expanded {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(theme.foreground)
                        .debug_selector({
                            let id = message.id.clone();
                            move || format!("teams-message-full-{}", id)
                        })
                        .child(body),
                );
            } else {
                let mut summary = v_flex().min_w_0().debug_selector({
                    let id = message.id.clone();
                    move || format!("teams-message-summary-{}", id)
                });
                for line in body.lines().take(2) {
                    summary = summary.child(
                        div()
                            .text_xs()
                            .text_color(theme.foreground)
                            .truncate()
                            .child(line.to_owned()),
                    );
                }
                card = card.child(summary);
            }
            column = column.child(card.on_click(cx.listener({
                let id = message.id.clone();
                move |panel, _, _, cx| panel.toggle_message(id.clone(), cx)
            })));
        }
        column.into_any_element()
    }

    fn render_open_path(
        &self,
        cx: &mut Context<Self>,
        id: String,
        label: &'static str,
        path: PathBuf,
    ) -> gpui::AnyElement {
        let debug = id.clone();
        Button::new(SharedString::from(id))
            .small()
            .ghost()
            .debug_selector(move || debug.clone())
            .label(label)
            .on_click(cx.listener(move |panel, _, _, cx| panel.open_document(path.clone(), cx)))
            .into_any_element()
    }
}

/// Web console deep link that opens the watchers tab for one project.
pub(super) fn watchers_deep_link(base: &str, project_id: &str) -> String {
    format!(
        "{}/#/p/{}?tab=watchers",
        base.trim_end_matches('/'),
        crate::teams::encode_path_segment(project_id)
    )
}

/// Same deep link pinned to one script's log drawer.
pub(super) fn script_logs_deep_link(base: &str, project_id: &str, script_id: &str) -> String {
    format!(
        "{}&script={}",
        watchers_deep_link(base, project_id),
        crate::teams::encode_path_segment(script_id)
    )
}

/// Coordinator first, then members mid-job, then idle/online, offline last.
fn member_rank(member: &Member) -> u8 {    if member.is_coordinator {
        0
    } else if matches!(member.state.as_str(), "running" | "assigned") {
        1
    } else if member.state == "offline" {
        3
    } else {
        2
    }
}

fn approval_engine_state_label(
    language: crate::display::UiLanguage,
    state: &str,
) -> &'static str {
    match state {
        "online" => language.text(Message::WorkspaceTeamsApprovalEngineOnline),
        "not_started" => language.text(Message::WorkspaceTeamsApprovalEngineNotStarted),
        "unavailable" => language.text(Message::WorkspaceTeamsApprovalEngineUnavailable),
        _ => language.text(Message::WorkspaceTeamsApprovalEngine),
    }
}

fn degradation_label(language: crate::display::UiLanguage, code: &str) -> String {
    let text = match code {
        "roster_unavailable" => Message::WorkspaceTeamsDegradationRosterUnavailable,
        "roster_invalid" => Message::WorkspaceTeamsDegradationRosterInvalid,
        "history_missing" => Message::WorkspaceTeamsDegradationHistoryMissing,
        "history_locked" => Message::WorkspaceTeamsDegradationHistoryLocked,
        "history_unavailable" => Message::WorkspaceTeamsDegradationHistoryUnavailable,
        "history_invalid" => Message::WorkspaceTeamsDegradationHistoryInvalid,
        "history_schema" => Message::WorkspaceTeamsDegradationHistorySchema,
        "daemon_unreachable" => Message::WorkspaceTeamsDegradationDaemonUnreachable,
        _ => return code.to_owned(),
    };
    language.text(text).to_owned()
}

fn message_kind_color(theme: &gpui_component::Theme, kind: &str) -> gpui::Hsla {
    let kind = kind.to_ascii_lowercase();
    match kind.as_str() {
        "assign" | "assigned" | "handoff" | "dispatch" | "wake" => theme.primary,
        "report" | "done" | "completed" => theme.success,
        "alert" | "error" | "blocked" | "failed" => theme.danger,
        "review" => theme.warning,
        other if other.starts_with("merge") => {
            if other.contains("failed") || other.contains("rework") {
                theme.danger
            } else {
                theme.primary
            }
        }
        _ => theme.muted_foreground,
    }
}

fn detail_row(label: &'static str, value: String, muted: gpui::Hsla) -> gpui::AnyElement {
    h_flex()
        .gap_2()
        .text_xs()
        .child(div().w(px(64.0)).flex_shrink_0().text_color(muted).child(label))
        .child(div().flex_1().min_w_0().truncate().child(value))
        .into_any_element()
}

fn parameter_row(
    selector: &'static str,
    label: &'static str,
    value: String,
    muted: gpui::Hsla,
) -> gpui::AnyElement {
    h_flex()
        .gap_2()
        .text_xs()
        .debug_selector(move || selector.to_owned())
        .child(div().w(px(64.0)).flex_shrink_0().text_color(muted).child(label))
        .child(div().flex_1().min_w_0().truncate().child(value))
        .into_any_element()
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// `2026-12-07T14:34:12.248Z` → `12-07 14:34`; other shapes stay readable.
fn short_stamp(stamp: &str) -> String {
    let Some((date, rest)) = stamp.split_once('T') else {
        return stamp.chars().take(16).collect();
    };
    let day = date.get(5..).unwrap_or(date);
    let time = rest.get(..5).unwrap_or(rest);
    format!("{day} {time}")
}
