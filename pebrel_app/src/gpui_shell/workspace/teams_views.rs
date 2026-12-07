//! Segmented rendering for the Teams panel: overview, jobs, messages, reports.
//!
//! Data and actions live in `teams_panel`; this module only decides what the
//! selected segment shows and emits document-open requests for briefs, reports
//! and `team.json`. The split keeps both files under the line budget.

use super::*;

impl TeamsPanel {
    pub(super) fn render_segmented(
        &self,
        project: &ProjectSummary,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        v_flex()
            .gap_1()
            .child(self.render_segment_bar(cx))
            .child(match self.segment {
                Segment::Overview => self.render_overview(project, cx),
                Segment::Jobs => self.render_jobs_view(cx),
                Segment::Messages => self.render_messages_view(cx),
                Segment::Reports => self.render_reports_view(cx),
            })
            .into_any_element()
    }

    fn render_segment_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let segments = [
            (Segment::Overview, "teams-segment-overview", Message::WorkspaceTeamsSegmentOverview),
            (Segment::Jobs, "teams-segment-jobs", Message::WorkspaceTeamsSegmentJobs),
            (
                Segment::Messages,
                "teams-segment-messages",
                Message::WorkspaceTeamsSegmentMessages,
            ),
            (Segment::Reports, "teams-segment-reports", Message::WorkspaceTeamsSegmentReports),
        ];
        let mut bar = h_flex()
            .id("teams-segments")
            .flex_wrap()
            .gap_1()
            .pt_1()
            .debug_selector(|| "teams-segments".to_owned());
        for (segment, id, label) in segments {
            let selected = self.segment == segment;
            bar = bar.child(
                Button::new(id)
                    .small()
                    .ghost()
                    .selected(selected)
                    .debug_selector(move || id.to_owned())
                    .label(language.text(label))
                    .on_click(cx.listener(move |panel, _, _, cx| panel.set_segment(segment, cx))),
            );
        }
        bar.into_any_element()
    }

    /// Capsule row shown only when one cwd matches several repos. The current
    /// project stays highlighted; clicking another capsule swaps the snapshot
    /// without re-running resolve.
    pub(super) fn render_project_capsules(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if self.matches.len() < 2 {
            return None;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let mut row = h_flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .pt_1()
            .debug_selector(|| "teams-project-capsules".to_owned());
        for matched in &self.matches {
            let label = if matched.name.is_empty() {
                matched.project_id.clone()
            } else {
                matched.name.clone()
            };
            let project_id = matched.project_id.clone();
            let selected = self.selected_project.as_deref() == Some(project_id.as_str());
            let debug = format!("teams-project-capsule-{}", project_id);
            row = row.child(
                Button::new(SharedString::from(debug.clone()))
                    .small()
                    .ghost()
                    .selected(selected)
                    .debug_selector(move || debug)
                    .label(label)
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.switch_project(project_id.clone(), cx)
                    })),
            );
        }
        Some(
            v_flex()
                .gap_1()
                .child(row)
                .child(
                    div()
                        .debug_selector(|| "teams-multi-repo-hint".to_owned())
                        .text_xs()
                        .text_color(muted)
                        .child(language.text(Message::WorkspaceTeamsMultiRepoHint)),
                )
                .into_any_element(),
        )
    }

    fn render_overview(
        &self,
        project: &ProjectSummary,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let mut column = v_flex()
            .gap_1()
            .debug_selector(|| "teams-view-overview".to_owned());

        let mut meta = h_flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(muted)
            .debug_selector(|| "teams-overview-meta".to_owned());
        if let Some(group) = project.group.clone().filter(|group| !group.is_empty()) {
            meta = meta.child(format!(
                "{}: {}",
                language.text(Message::WorkspaceTeamsGroup),
                group
            ));
        }
        if let Some(endpoint) = self.endpoint.clone() {
            meta = meta.child(
                Button::new("teams-open-hub")
                    .small()
                    .ghost()
                    .debug_selector(|| "teams-open-hub".to_owned())
                    .label(language.text(Message::WorkspaceTeamsOpenHub))
                    .on_click(move |_, _, cx| cx.open_url(&endpoint.url)),
            );
        }
        column = column.child(meta);
        column = column.child(self.render_team_json(cx));

        // Approvals are filtered to this project by the fetcher; filter again so
        // an injected fetcher cannot leak another team's queue into the panel.
        let approvals: Vec<Approval> = self
            .data
            .approvals
            .iter()
            .filter(|approval| approval.project_id == project.id)
            .cloned()
            .collect();
        if !approvals.is_empty() {
            column = column.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsPendingApprovals)),
            );
            for approval in approvals {
                column = column.child(self.render_approval(approval, cx));
            }
        }

        column = column.child(self.render_toolbar(project, cx));

        let busy = self.data.members.iter().filter(|member| is_active_state(&member.state)).count();
        column = column.child(
            div()
                .debug_selector(|| "teams-member-summary".to_owned())
                .text_xs()
                .text_color(muted)
                .child(language.format(
                    Message::WorkspaceTeamsMemberSummary,
                    &[
                        ("online", &project.members_online.to_string()),
                        ("total", &project.members_total.to_string()),
                        ("busy", &busy.to_string()),
                    ],
                )),
        );

        column = column.child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .debug_selector(|| "teams-overview-links".to_owned())
                .child(
                    Button::new("teams-overview-jobs")
                        .small()
                        .ghost()
                        .debug_selector(|| "teams-overview-jobs".to_owned())
                        .label(format!(
                            "{} ({})",
                            language.text(Message::WorkspaceTeamsSegmentJobs),
                            self.data.jobs.len()
                        ))
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.set_segment(Segment::Jobs, cx)
                        })),
                )
                .child(
                    Button::new("teams-overview-reports")
                        .small()
                        .ghost()
                        .debug_selector(|| "teams-overview-reports".to_owned())
                        .label(format!(
                            "{} ({})",
                            language.text(Message::WorkspaceTeamsSegmentReports),
                            self.reports.iter().map(|run| run.reports.len()).sum::<usize>()
                        ))
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.set_segment(Segment::Reports, cx)
                        })),
                ),
        );

        column = column.child(
            div()
                .pt_1()
                .text_xs()
                .text_color(muted)
                .child(language.text(Message::WorkspaceTeamsMembers)),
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
        for member in self.data.members.iter() {
            column = column.child(self.render_member(member.clone(), cx));
        }
        column.into_any_element()
    }

    fn render_team_json(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let danger = cx.theme().danger;
        let mut row = h_flex()
            .flex_wrap()
            .gap_1()
            .debug_selector(|| "teams-team-json".to_owned());
        match self.team_json_path() {
            Some(path) => {
                let open_path = path.clone();
                row = row
                    .child(
                        Button::new("teams-open-team-json")
                            .small()
                            .ghost()
                            .debug_selector(|| "teams-open-team-json".to_owned())
                            .label(language.text(Message::WorkspaceTeamsOpenTeamJson))
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.open_document(open_path.clone(), cx)
                            })),
                    )
                    .child(
                        Button::new("teams-edit-team-json")
                            .small()
                            .ghost()
                            .debug_selector(|| "teams-edit-team-json".to_owned())
                            .label(language.text(Message::WorkspaceTeamsEditTeamJson))
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.open_document(path.clone(), cx)
                            })),
                    );
            },
            None => {
                row = row
                    .child(
                        Button::new("teams-open-team-json")
                            .small()
                            .ghost()
                            .disabled(true)
                            .debug_selector(|| "teams-open-team-json".to_owned())
                            .label(language.text(Message::WorkspaceTeamsOpenTeamJson)),
                    )
                    .child(
                        div()
                            .debug_selector(|| "teams-team-json-hint".to_owned())
                            .text_xs()
                            .text_color(danger)
                            .child(language.text(Message::WorkspaceTeamsTeamJsonUnavailable)),
                    );
            },
        }
        row.into_any_element()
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
                    .child(language.text(Message::WorkspaceTeamsNoJobs)),
            );
        }
        column.into_any_element()
    }

    pub(super) fn render_job_detail(&self, job: &Job, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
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
            if !run.run_id.is_empty() {
                column = column.child(
                    div()
                        .pt_1()
                        .text_xs()
                        .text_color(muted)
                        .debug_selector({
                            let run_id = run.run_id.clone();
                            move || format!("teams-report-run-{run_id}")
                        })
                        .child(run.run_id.clone()),
                );
            }
            for (file_index, file) in run.reports.iter().enumerate() {
                let mut row = h_flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .debug_selector(move || format!("teams-report-{run_index}-{file_index}"))
                    .child(div().flex_1().min_w_0().truncate().child(file.name.clone()))
                    .child(div().text_xs().text_color(muted).child(human_size(file.size)));
                if let Some(stamp) = non_empty(file.mtime.as_deref()) {
                    row = row.child(div().text_xs().text_color(muted).child(short_stamp(stamp)));
                }
                let path = non_empty(Some(file.path.as_str())).map(PathBuf::from);
                let button = Button::new(SharedString::from(format!(
                    "teams-report-open-{run_index}-{file_index}"
                )))
                .small()
                .ghost()
                .debug_selector(move || format!("teams-report-open-{run_index}-{file_index}"))
                .label(language.text(Message::CommonOpen));
                let button = if let Some(path) = path {
                    button.on_click(cx.listener(move |panel, _, _, cx| {
                        panel.open_document(path.clone(), cx)
                    }))
                } else {
                    button.disabled(true)
                };
                column = column.child(row.child(button));
            }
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

fn detail_row(label: &'static str, value: String, muted: gpui::Hsla) -> gpui::AnyElement {
    h_flex()
        .gap_2()
        .text_xs()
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
