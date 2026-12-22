//! Scrollable body of the Teams panel: overview, jobs, messages, reports.
//!
//! The fixed chrome (status bar, hero card, approvals strip, segment row) lives
//! in `teams_panel::header`; this module only decides what the selected segment
//! shows and emits document-open requests for briefs, reports and `team.json`.

use super::*;

#[path = "teams_panel/watchers_views.rs"]
mod watchers_views;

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
    pub(super) fn render_active_view(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if !self.wide_chat && self.sidebar_member_detail.is_some() {
            return self.render_sidebar_member_detail(cx);
        }
        match self.segment {
            Segment::Overview => self.render_overview(cx),
            Segment::Jobs => self.render_jobs_view(cx),
            Segment::Messages => self.render_group_chat_view(px(0.), cx),
            Segment::Reports => self.render_reports_view(cx),
        }
    }

    /// View A: compact approval status bar, merged run progress + summary card,
    /// and the four-state station roster (active members first, offline/leave
    /// sunken and collapsible).
    fn render_overview(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let secondary = theme.secondary;
        let warning = theme.warning;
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
        column = column.child(self.render_overview_status_bar(cx));
        column = column.child(self.render_run_progress(cx));

        let mut working = 0usize;
        let mut pending = 0usize;
        let mut idle = 0usize;
        let mut offline_leave = 0usize;
        let mut active_members: Vec<&Member> = Vec::new();
        let mut offline_members: Vec<&Member> = Vec::new();
        for member in &self.data.members {
            match station_state(member, &self.data.approval_config) {
                StationState::Working => {
                    working += 1;
                    active_members.push(member);
                }
                StationState::Pending => {
                    pending += 1;
                    active_members.push(member);
                }
                StationState::Idle => {
                    idle += 1;
                    active_members.push(member);
                }
                StationState::OfflineOrLeave => {
                    offline_leave += 1;
                    offline_members.push(member);
                }
            }
        }
        let member_action_locked = self.adding_member
            || self.data.daemon_offline
            || self.data.approval_config.daemon_offline
            || !self.online
            || self.data.project.is_none();
        let counts_node = {
            let mut row = h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_1()
                .flex_wrap()
                .text_xs()
                .debug_selector(|| "teams-station-counts".to_owned());
            let parts = [
                (
                    language.format(
                        Message::WorkspaceTeamsStationCountsFull,
                        &[
                            ("working", &working.to_string()),
                            ("pending", &pending.to_string()),
                            ("idle", &idle.to_string()),
                            ("offline", &offline_leave.to_string()),
                        ],
                    ),
                    if pending > 0 { warning } else { muted },
                ),
            ];
            for (text, color) in parts {
                row = row.child(div().min_w_0().truncate().text_color(color).child(text));
            }
            row
        };
        column = column.child(
            h_flex()
                .items_center()
                .gap_2()
                .pt_1()
                .px_1()
                .min_w_0()
                .flex_wrap()
                .debug_selector(|| "teams-station-overview".to_owned())
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(muted)
                        .debug_selector(|| "teams-station-overview-title".to_owned())
                        .child(language.text(Message::WorkspaceTeamsStationOverview)),
                )
                .child(counts_node)
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .debug_selector(|| "teams-member-actions-row".to_owned())
                        .child(
                            Button::new("teams-add-member")
                                .xsmall()
                                .ghost()
                                .debug_selector(|| "teams-add-member".to_owned())
                                .label(language.text(Message::WorkspaceTeamsAddMember))
                                .disabled(member_action_locked)
                                .on_click(cx.listener(|panel, _, window, cx| {
                                    panel.open_add_member_dialog(None, false, window, cx)
                                })),
                        )
                        .child(
                            Button::new("teams-adopt-pane")
                                .xsmall()
                                .ghost()
                                .debug_selector(|| "teams-adopt-pane".to_owned())
                                .label(language.text(Message::WorkspaceTeamsAdoptPane))
                                .disabled(member_action_locked || self.active_pane_id.is_none())
                                .on_click(cx.listener(|panel, _, window, cx| {
                                    let pane_id = panel.active_pane_id;
                                    panel.open_add_member_dialog(pane_id, true, window, cx)
                                })),
                        ),
                ),
        );
        if self.data.members.is_empty() {
            column = column.child(
                div()
                    .px_1()
                    .debug_selector(|| "teams-members-empty".to_owned())
                    .text_xs()
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsNoMembers)),
            );
        }
        // Active seats first (coordinator, working, pending, idle); offline/on-leave
        // members sink into a collapsible bottom group so active seats stay clear.
        active_members.sort_by_key(|member| member_rank(member, &self.data.approval_config));
        for member in &active_members {
            column = column.child(self.render_member(member, cx));
        }
        if !offline_members.is_empty() {
            let show_offline = active_members.is_empty() || self.offline_members_expanded;
            let header_label = language.format(
                Message::WorkspaceTeamsOfflineGroupHeader,
                &[("count", &offline_members.len().to_string())],
            );
            column = column.child(
                h_flex()
                    .id("teams-offline-members-toggle")
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .mt_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(move |row| row.bg(secondary))
                    .debug_selector(|| "teams-offline-members-toggle".to_owned())
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .child(if show_offline { "▾" } else { "▸" }),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(header_label))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .child(language.text(if show_offline {
                                Message::WorkspaceTeamsCollapse
                            } else {
                                Message::WorkspaceTeamsExpand
                            })),
                    )
                    .on_click(cx.listener(|panel, _, _, cx| panel.toggle_offline_members(cx))),
            );
            if show_offline {
                for member in offline_members {
                    column = column.child(self.render_member(member, cx));
                }
            }
        }
        column = column.child(self.render_watchers_section(cx));
        column.into_any_element()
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

    /// Delivery progress, one-sentence summary and independent backlog count
    /// unified into one compact card.
    fn render_run_progress(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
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
        let progress = format::run_progress(&self.data.jobs, &self.data.runs);

        let mut card = v_flex()
            .gap_1()
            .p_2()
            .rounded_md()
            .bg(theme.secondary)
            .debug_selector(|| "teams-run-progress".to_owned())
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
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .debug_selector(|| "teams-progress-summary".to_owned())
                            .child(summary),
                    )
                    .when(progress.total > 0, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .child(format!(
                                    "{}/{} · {}%",
                                    progress.done,
                                    progress.total,
                                    progress.percent()
                                )),
                        )
                    }),
            );

        if progress.total > 0 {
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

            card = card.child(bar).child(metrics);
        }

        if progress.total > 0 || progress.backlog > 0 {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .debug_selector(|| "teams-backlog-count".to_owned())
                    .child(language.format(
                        Message::WorkspaceTeamsProgressBacklog,
                        &[("count", &progress.backlog.to_string())],
                    )),
            );
        }

        card.into_any_element()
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

    pub(super) fn render_reports_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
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
            let internal_key = format!("internal:{run_key}");
            let internal = run.reports.iter().filter(|file| internal_report(&file.name)).count();
            let show_internal = self.report_run_toggled.contains(&internal_key);
            if internal > 0 {
                column = column.child(Button::new(SharedString::from(format!("teams-internal-{run_index}"))).small().ghost()
                    .debug_selector(move || format!("teams-internal-{run_index}"))
                    .label(format!("{} 内部过程文档（{internal}）", if show_internal { "▾" } else { "▸" }))
                    .on_click(cx.listener(move |panel, _, _, cx| panel.toggle_report_run(internal_key.clone(), cx))));
            }
            for (file_index, file) in run.reports.iter().enumerate() {
                if !show_internal && internal_report(&file.name) { continue; }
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
            StationState::OfflineOrLeave => theme.muted_foreground.opacity(0.65),
        };
        let channel_label = member_channel_label(language, member);
        let job = self.job_title(member).map(str::to_owned);
        let pane_id = member.pane_id;
        let window_id = member.window_id;
        let offline = (member.state == "offline" || member.on_leave) && !approver;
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
            self.data.recent_messages.iter().rev().find(|m| m.from_id == member.id && !format::is_noise_message(m, language))
                .map(|m| sanitize_message_body(&m.body, language).chars().take(80).collect::<String>())
        };
        // Every surface uses the same canonical name (`role · id`, or the id
        // when the role is empty/identical), so same-role members stay distinct.
        let primary = format::member_name(member);
        let hover_group = SharedString::from(format!("teams-member-hover-{}", member.id));
        let member_for_menu = member.clone();
        let member_for_button = member.clone();
        let stream_member = member.id.clone();
        let row_focus = self.member_row_focus(&member.id, cx);
        let row = h_flex()
            .id(SharedString::from(format!("teams-member-row-{}", member.id)))
            .debug_selector({
                let id = member.id.clone();
                move || format!("teams-member-{}", id)
            })
            .group(hover_group.clone())
            .track_focus(&row_focus)
            .tab_stop(true)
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
                member_identity::avatar(&member.id, 26.0).debug_selector({
                    let id = member.id.clone();
                    move || format!("teams-member-avatar-{id}")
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
                    })
                    .when(member.waiting_permission, |column| {
                        let id = member.id.clone();
                        let reason = member
                            .permission_issues
                            .first()
                            .and_then(|issue| issue.failure_reason())
                            .or_else(|| {
                                member
                                    .permission_issues
                                    .first()
                                    .map(|issue| issue.title.clone())
                                    .filter(|title| !title.trim().is_empty())
                            });
                        let text = match reason {
                            Some(reason) => language.format(
                                Message::WorkspaceTeamsPermissionWaitingDetail,
                                &[("detail", &reason)],
                            ),
                            None => language
                                .text(Message::WorkspaceTeamsPermissionWaiting)
                                .to_owned(),
                        };
                        column.child(
                            div()
                                .text_xs()
                                .text_color(theme.warning)
                                .truncate()
                                .debug_selector(move || {
                                    format!("teams-member-waiting-permission-{id}")
                                })
                                .child(text),
                        )
                    }),
            )
            .when(offline, |row| {
                let id = member.id.clone();
                let on_leave = member.on_leave;
                let badge_text: &str = if on_leave {
                    language.text(Message::WorkspaceTeamsFrozen)
                } else {
                    language.text(Message::MobileOffline)
                };
                row.child(
                    div()
                        .flex_shrink_0()
                        .debug_selector(move || format!("teams-member-offline-{}", id))
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(badge_text),
                )
            })
            .when(format::member_channel(member) != "terminal" && !offline, |row| {
                let selector = format!("teams-agent-stream-{stream_member}");
                row.child(Button::new(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone()).small().label(language.text(Message::WorkspaceTeamsAgentStream))
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        cx.stop_propagation();
                        panel.open_agent_stream(stream_member.clone(), pane_id, window, cx);
                    })))
            })
            .child({
                let detail_id = member.id.clone();
                let selector = format!("teams-member-detail-{detail_id}");
                Button::new(SharedString::from(selector.clone()))
                    .xsmall()
                    .ghost()
                    .icon(IconName::Info)
                    .tooltip("成员详情")
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        cx.stop_propagation();
                        panel.open_sidebar_member_detail(detail_id.clone(), window, cx);
                    }))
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
        if format::member_channel(member) != "terminal" && !offline && !approver {
            let id = member.id.clone();
            return row.cursor_pointer().on_click(cx.listener(move |panel, _, window, cx| {
                panel.open_agent_stream(id.clone(), pane_id, window, cx);
            })).into_any_element();
        }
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

    pub(super) fn render_job_detail(&self, job: &Job, cx: &mut Context<Self>) -> gpui::AnyElement {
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

    pub(super) fn render_open_path(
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

/// Coordinator first, then active/pending, then idle, then offline/leave.
fn internal_report(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let stem = name.strip_suffix(".md").unwrap_or(&name);
    !matches!(stem, "report" | "final" | "summary" | "delivery" | "最终报告" | "交付汇总")
        && !["report-final", "report-summary", "report-delivery", "report-customer", "final-report", "customer-summary", "最终交付"].iter().any(|prefix| stem.starts_with(*prefix) && !name.ends_with(".log"))
}

#[test]
fn reports_show_only_delivery_summaries_by_default() {
    for name in ["brief-ui.md", "report-dev-ui.md", "report-qa.md", "report-final.log", "notes.md"] { assert!(internal_report(name)); }
    for name in ["report.md", "report-final.md", "交付汇总.md"] { assert!(!internal_report(name)); }
}

fn member_rank(member: &Member, config: &crate::teams::ApprovalConfig) -> u8 {
    if member.is_coordinator {
        0
    } else {
        match station_state(member, config) {
            StationState::Working => 1,
            StationState::Pending => 2,
            StationState::Idle => 3,
            StationState::OfflineOrLeave => 4,
        }
    }
}

pub(super) fn approval_engine_state_label(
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

pub(super) fn message_kind_color(theme: &gpui_component::Theme, kind: &str) -> gpui::Hsla {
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

pub(super) fn detail_row(label: &'static str, value: String, muted: gpui::Hsla) -> gpui::AnyElement {
    h_flex()
        .gap_2()
        .text_xs()
        .child(div().w(px(64.0)).flex_shrink_0().text_color(muted).child(label))
        .child(div().flex_1().min_w_0().truncate().child(value))
        .into_any_element()
}

pub(super) fn non_empty(value: Option<&str>) -> Option<&str> {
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
