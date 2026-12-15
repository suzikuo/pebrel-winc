//! Fixed chrome of the Teams panel: status bar, repo capsules, hero card with
//! its overflow menu, the single feedback banner, the cross-tab pending
//! approval strip and the four-way segment row.
//!
//! The chrome never scrolls; only the body below the segment row does. Every
//! legacy `debug_selector` of the old layout is kept so existing UI tests keep
//! matching after the restructure.

use super::*;
use crate::gpui_shell::theme::{card_divider_color, settings_panel_bg};
use gpui_component::dialog::CancelDialog;
use gpui_component::menu::PopupMenuItem;
use std::cell::Cell;

impl TeamsPanel {
    /// One-line hub status: dot + online/offline, refresh, and the web console
    /// shortcut. Always visible, including on the offline/unbound states.
    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let mut row = h_flex()
            .items_center()
            .gap_1()
            .px_2()
            .pt_2()
            .debug_selector(|| "teams-status-bar".to_owned())
            .child(
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(if self.online { theme.success } else { theme.muted_foreground }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if self.online {
                        language.text(Message::CommonConnected).to_owned()
                    } else {
                        language.text(Message::MobileOffline).to_owned()
                    }),
            )
            .child(self.create_team_button("teams-create-header", cx))
            .child(
                Button::new("teams-refresh")
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(Icon::empty()).path(crate::gpui_shell::assets::nav::REFRESH))
                    .tooltip(language.text(Message::WorkspaceTeamsRefresh))
                    .debug_selector(|| "teams-refresh".to_owned())
                    .disabled(self.loading)
                    .on_click(cx.listener(|panel, _, _, cx| panel.refresh(cx))),
            );
        if let Some(endpoint) = self.endpoint.clone() {
            row = row.child(
                Button::new("teams-open-console")
                    .xsmall()
                    .ghost()
                    .icon(IconName::ExternalLink)
                    .tooltip(language.text(Message::SettingsSkillsHubOpenConsole))
                    .debug_selector(|| "teams-open-console".to_owned())
                    .on_click(move |_, _, cx| cx.open_url(&endpoint.url)),
            );
        }
        row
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
            .px_2()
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
                        .px_2()
                        .debug_selector(|| "teams-multi-repo-hint".to_owned())
                        .text_xs()
                        .text_color(muted)
                        .child(language.text(Message::WorkspaceTeamsMultiRepoHint)),
                )
                .into_any_element(),
        )
    }

    /// The band under the repo capsules: team name, group, state, a health line
    /// (members, run, daemon) and the start/stop + overflow actions.
    pub(super) fn render_hero_card(
        &self,
        project: &ProjectSummary,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let more = self.render_more_menu(cx);
        let theme = cx.theme();
        let project_id = project.id.clone();
        let running = project.state == "running";
        let controlling = self.controlling.as_deref() == Some(project_id.as_str());
        let disbanding = self.disbanding.as_deref() == Some(project_id.as_str());
        let control_label = if disbanding {
            Message::WorkspaceTeamsDisbanding
        } else if controlling {
            if self.control_starting {
                Message::WorkspaceTeamsStarting
            } else {
                Message::WorkspaceTeamsStopping
            }
        } else if running {
            Message::WorkspaceTeamsStopTeam
        } else {
            Message::WorkspaceTeamsStartTeam
        };
        let control_id = if running { "teams-stop-team" } else { "teams-start-team" };
        let project_label =
            if project.name.is_empty() { project.id.clone() } else { project.name.clone() };
        let project_color = state_color(theme, &project.state);

        let busy = self.data.members.iter().filter(|member| is_active_state(&member.state)).count();
        let mut health = language.format(
            Message::WorkspaceTeamsMemberSummary,
            &[
                ("online", &project.members_online.to_string()),
                ("total", &project.members_total.to_string()),
                ("busy", &busy.to_string()),
            ],
        );
        if let Some(run_id) = select_active_run(&self.data.jobs, &self.data.runs) {
            let run_name = self
                .data
                .runs
                .iter()
                .find(|run| run.id == run_id)
                .map(|run| if run.title.is_empty() { run.id.clone() } else { run.title.clone() })
                .unwrap_or(run_id);
            health = format!(
                "{} · {}",
                language.format(Message::WorkspaceTeamsRunLabel, &[("run", &run_name)]),
                health
            );
        }
        let daemon = match project.daemon.as_ref() {
            Some(info) if info.online => language.text(Message::WorkspaceTeamsDaemonOnline),
            Some(_) => language.text(Message::WorkspaceTeamsDaemonOffline),
            None => language.text(Message::WorkspaceTeamsDaemonUnknown),
        };
        health = format!("{health} · {daemon}");

        v_flex()
            .mx_2()
            .p_2()
            .gap_1()
            .rounded_lg()
            .border_1()
            .border_color(card_divider_color(cx))
            .bg(settings_panel_bg(cx))
            .debug_selector(|| "teams-hero".to_owned())
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(project_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .debug_selector(|| "teams-current-project".to_owned())
                            .child(project_label),
                    )
                    .when_some(
                        project.group.clone().filter(|group| !group.is_empty()),
                        |row, group| {
                            row.child(
                                div()
                                    .px_1()
                                    .rounded_full()
                                    .bg(theme.secondary)
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("[{group}]")),
                            )
                        },
                    )
                    .when(!project.state.is_empty(), |row| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(project_color)
                                .child(project.state.clone()),
                        )
                    })
                    // WSL 独立团队与 Windows 团队同一个侧栏，徽标才能一眼分清
                    // 当前操控的是哪个运行域（规格 §3.6.4）。旧版 Hub 没有
                    // `runtime`，于是这里什么都不渲染。
                    .when(project.runtime.as_deref() == Some("wsl"), |row| {
                        let label = match project.wsl_distro.as_deref().map(str::trim) {
                            Some(distro) if !distro.is_empty() => format!("WSL · {distro}"),
                            _ => "WSL".to_owned(),
                        };
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px_1()
                                .rounded_full()
                                .bg(theme.secondary)
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .debug_selector(|| "teams-runtime-badge".to_owned())
                                .child(label),
                        )
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .debug_selector(|| "teams-member-summary".to_owned())
                    .child(health),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .pt_1()
                    .debug_selector(|| "teams-toolbar".to_owned())
                    .child(
                        Button::new("teams-team-control")
                            .small()
                            .debug_selector(move || control_id.to_owned())
                            .label(language.text(control_label))
                            .disabled(
                                self.controlling.is_some() || self.hub_starting || disbanding,
                            )
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                if running {
                                    panel.stop_team(cx);
                                } else {
                                    panel.start_team(cx);
                                }
                            })),
                    )
                    .child(div().flex_1())
                    .child(more),
            )
    }

    /// `⋯`: task board, console (web), `team.json`, with the design's duplicate
    /// "edit" entry merged into a single open item.
    fn render_more_menu(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let endpoint = self.endpoint.clone();
        let team_json = self.team_json_path();
        let entity = cx.entity().downgrade();
        let board_label = language.text(Message::WorkspaceTeamsOpenTaskBoard);
        let board_project = self.data.project.clone();
        let board_disabled = board_project.is_none();
        let console_label = language.text(Message::WorkspaceTeamsOpenWebConsole);
        let open_label = language.text(Message::WorkspaceTeamsOpenTeamJson);
        let hint_label = language.text(Message::WorkspaceTeamsTeamJsonUnavailable);
        let disband_label = language.text(Message::WorkspaceTeamsDisbandMenu).to_owned();
        let disband_disabled =
            self.controlling.is_some() || self.hub_starting || self.disbanding.is_some();
        Button::new("teams-more-menu")
            .icon(IconName::Ellipsis)
            .small()
            .ghost()
            .tooltip(language.text(Message::WorkspaceTeamsMoreActions))
            .debug_selector(|| "teams-more-menu".to_owned())
            .disabled(disband_disabled)
            .dropdown_menu_with_anchor(gpui::Anchor::BottomRight, move |menu, _, _| {
                let mut menu = menu.external_link_icon(false);
                {
                    let board_project = board_project.clone();
                    let board_entity = entity.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .debug_selector(|| "teams-menu-open-board".to_owned())
                                .child(board_label)
                        })
                        .on_click(move |_, _, cx| {
                            if let Some(entity) = board_entity.upgrade() {
                                let _ = entity.update(cx, |panel, cx| {
                                    if let Some(project) = &board_project {
                                        panel.open_task_board(project, cx);
                                    }
                                });
                            }
                        })
                        .disabled(board_disabled),
                    );
                }
                if let Some(endpoint) = endpoint.clone() {
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .debug_selector(|| "teams-menu-open-console".to_owned())
                                .child(console_label)
                        })
                        .on_click(move |_, _, cx| cx.open_url(&endpoint.url)),
                    );
                }
                match team_json.clone() {
                    Some(path) => {
                        let entity = entity.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                div()
                                    .debug_selector(|| "teams-open-team-json".to_owned())
                                    .child(open_label)
                            })
                            .on_click(move |_, _, cx| {
                                if let Some(entity) = entity.upgrade() {
                                    let _ = entity.update(cx, |panel, cx| {
                                        panel.open_document(path.clone(), cx)
                                    });
                                }
                            }),
                        );
                    },
                    None => {
                        menu = menu
                            .item(
                                PopupMenuItem::element(move |_, _| {
                                    div()
                                        .debug_selector(|| "teams-open-team-json".to_owned())
                                        .child(open_label)
                                })
                                .disabled(true),
                            )
                            .item(
                                PopupMenuItem::element(move |_, cx| {
                                    div()
                                        .debug_selector(|| "teams-team-json-hint".to_owned())
                                        .text_xs()
                                        .text_color(cx.theme().danger)
                                        .child(hint_label)
                                })
                                .disabled(true),
                            );
                    },
                }
                let disband_label = disband_label.clone();
                let disband_entity = entity.clone();
                menu.separator().item(
                    PopupMenuItem::element(move |_, cx| {
                        div()
                            .debug_selector(|| "teams-disband-menu".to_owned())
                            .text_color(cx.theme().danger)
                            .child(disband_label.clone())
                    })
                    .on_click(move |_, window, cx| {
                        if let Some(entity) = disband_entity.upgrade() {
                            let _ = entity.update(cx, |panel, cx| {
                                panel.open_disband_dialog(window, cx)
                            });
                        }
                    })
                    .disabled(disband_disabled),
                )
            })
            .into_any_element()
    }

    /// The one inline banner for every action result. Success fades after a few
    /// seconds; errors stay until the next action replaces them.
    pub(super) fn render_feedback_banner(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let feedback = self.feedback.as_ref()?;
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let (icon, color) = match feedback.kind {
            FeedbackKind::Info => (IconName::Info, theme.muted_foreground),
            FeedbackKind::Warn => (IconName::TriangleAlert, theme.warning),
            FeedbackKind::Success => (IconName::CircleCheck, theme.success),
            FeedbackKind::Error => (IconName::TriangleAlert, theme.danger),
        };
        let legacy = match feedback.source {
            FeedbackSource::Decision => "teams-decision-error",
            FeedbackSource::Control => "teams-control-error",
            FeedbackSource::QuotaRetry => "teams-quota-retry-error",
            FeedbackSource::Restart => "teams-restart-error",
            FeedbackSource::Bind => "teams-bind-error",
            FeedbackSource::Stop => "teams-stop-member-error",
            FeedbackSource::Approval => "teams-approval-control-error",
            FeedbackSource::Chat => "teams-chat-error",
            FeedbackSource::Member => "teams-member-action-error",
            FeedbackSource::Notice => "teams-control-notice",
            FeedbackSource::Snapshot => "teams-error",
        };
        let text = feedback_text(language, feedback);
        Some(
            h_flex()
                .mx_2()
                .p_2()
                .items_start()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(color.opacity(0.35))
                .bg(theme.secondary)
                .debug_selector(move || legacy.to_owned())
                .child(Icon::new(icon).size(px(14.0)).flex_shrink_0().text_color(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(theme.foreground)
                        .debug_selector(|| "teams-feedback".to_owned())
                        .child(text),
                )
                .child(
                    Button::new("teams-feedback-close")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Close)
                        .tooltip(language.text(Message::WorkspaceTeamsDismiss))
                        .debug_selector(|| "teams-feedback-close".to_owned())
                        .on_click(cx.listener(|panel, _, _, cx| panel.clear_feedback(cx))),
                )
                .into_any_element(),
        )
    }

    /// Cross-tab pinned approvals: no space when the queue is empty, the first
    /// card plus an expander when there are several.
    pub(super) fn render_pending_approvals(
        &self,
        project: &ProjectSummary,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let approvals = self.pending_approvals(project);
        if approvals.is_empty() {
            return None;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let total = approvals.len();
        let expanded = self.approvals_expanded || total == 1;
        let mut strip = v_flex()
            .mx_2()
            .p_2()
            .gap_1()
            .rounded_lg()
            .border_1()
            .border_color(theme.warning.opacity(0.45))
            .bg(theme.secondary)
            .debug_selector(|| "teams-pending-approvals".to_owned())
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .size(px(14.0))
                            .flex_shrink_0()
                            .text_color(theme.warning),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(language.text(Message::WorkspaceTeamsPendingApprovals)),
                    )
                    .child(
                        div()
                            .px_1()
                            .rounded_full()
                            .bg(theme.warning.opacity(0.15))
                            .text_xs()
                            .text_color(theme.warning)
                            .child(total.to_string()),
                    )
                    .when(total > 1, |row| {
                        row.child(
                            Button::new("teams-approvals-toggle")
                                .xsmall()
                                .ghost()
                                .debug_selector(|| "teams-approvals-toggle".to_owned())
                                .label(if expanded {
                                    language.text(Message::WorkspaceTeamsCollapse)
                                } else {
                                    language.text(Message::WorkspaceTeamsExpand)
                                })
                                .on_click(cx.listener(|panel, _, _, cx| {
                                    panel.toggle_approvals_expanded(cx)
                                })),
                        )
                    }),
            );
        if expanded {
            for approval in approvals {
                strip = strip.child(self.render_approval(approval, cx));
            }
        } else {
            let first = approvals[0].clone();
            let hidden = total - 1;
            strip = strip
                .child(self.render_approval(first, cx))
                .child(
                    Button::new("teams-approvals-more")
                        .xsmall()
                        .ghost()
                        .debug_selector(|| "teams-approvals-more".to_owned())
                        .label(language.format(
                            Message::WorkspaceTeamsApprovalsMore,
                            &[("count", &hidden.to_string())],
                        ))
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.toggle_approvals_expanded(cx)
                        })),
                );
        }
        Some(strip.into_any_element())
    }

    pub(super) fn render_approval(&self, approval: Approval, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let busy = self.deciding.contains(&(approval.project_id.clone(), approval.id.clone()));
        let project_id = approval.project_id.clone();
        let approval_id = approval.id.clone();
        let allow_project = project_id.clone();
        let allow_approval = approval_id.clone();
        let locate = approval.pane_id.map(|pane_id| {
            let debug = format!("teams-approval-locate-{}", approval.id);
            Button::new(SharedString::from(debug.clone()))
                .xsmall()
                .ghost()
                .icon(IconName::ExternalLink)
                .tooltip(language.text(Message::WorkspaceTeamsLocate))
                .debug_selector(move || debug.clone())
                .on_click(cx.listener(move |panel, _, _, cx| {
                    panel.request_focus(pane_id, None, cx)
                }))
        });
        let command = approval
            .command
            .clone()
            .or_else(|| approval.summary_zh.clone())
            .unwrap_or_default();
        v_flex()
            .debug_selector({
                let id = approval.id.clone();
                move || format!("teams-approval-{}", id)
            })
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(approval.project_name.clone())
                    .when_some(approval.member_id.clone(), |row, member| row.child(member))
                    .child(
                        div()
                            .text_color(state_color(theme, risk_state(&approval.risk)))
                            .child(format!(
                                "{}: {}",
                                language.text(Message::WorkspaceTeamsRisk),
                                approval.risk
                            )),
                    ),
            )
            .when(!command.is_empty(), |row| {
                row.child(
                    div()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .truncate()
                        .child(command.clone()),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new(SharedString::from(format!("teams-approve-{}", approval_id)))
                            .small()
                            .debug_selector({
                                let approval_id = approval_id.clone();
                                move || format!("teams-approve-{}", approval_id)
                            })
                            .label(language.text(Message::WorkspaceTeamsApprove))
                            .disabled(busy)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.decide(
                                    allow_project.clone(),
                                    allow_approval.clone(),
                                    ApprovalDecision::Allow,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("teams-deny-{}", approval.id)))
                            .small()
                            .ghost()
                            .debug_selector({
                                let approval_id = approval.id.clone();
                                move || format!("teams-deny-{}", approval_id)
                            })
                            .label(language.text(Message::WorkspaceTeamsReject))
                            .disabled(busy)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.decide(
                                    project_id.clone(),
                                    approval_id.clone(),
                                    ApprovalDecision::Deny,
                                    cx,
                                );
                            })),
                    )
                    .children(locate),
            )
            .into_any_element()
    }

    /// Four-way segment row; short labels keep it on one line down to 240px.
    pub(super) fn render_segment_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let segments = [
            (
                Segment::Overview,
                "teams-segment-overview",
                Message::WorkspaceTeamsSegmentOverviewShort,
                Message::WorkspaceTeamsSegmentOverview,
            ),
            (
                Segment::Jobs,
                "teams-segment-jobs",
                Message::WorkspaceTeamsSegmentJobsShort,
                Message::WorkspaceTeamsSegmentJobs,
            ),
            (
                Segment::Messages,
                "teams-segment-messages",
                Message::WorkspaceTeamsSegmentMessagesShort,
                Message::WorkspaceTeamsSegmentMessages,
            ),
            (
                Segment::Reports,
                "teams-segment-reports",
                Message::WorkspaceTeamsSegmentReportsShort,
                Message::WorkspaceTeamsSegmentReports,
            ),
        ];
        let mut row = h_flex().w_full().gap_1();
        for (segment, id, label, full) in segments {
            row = row.child(
                selectors::selectable_chip(id, self.segment == segment).flex_1()
                    .debug_selector(move || id.to_owned())
                    .label(language.text(label))
                    .tooltip(language.text(full))
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.set_segment(segment, window, cx)
                    })),
            );
        }
        div()
            .px_2()
            .debug_selector(|| "teams-segments".to_owned())
            .child(
                crate::gpui_shell::widgets::segmented::SegmentedRow::new(
                    "teams-segments",
                    self.segment.index(),
                    row,
                    div().rounded(cx.theme().radius).bg(cx.theme().tokens.secondary_active),
                )
                .w_full(),
            )
    }

    /// Danger action behind the overflow menu: a modal that explains what will
    /// be reclaimed, requires typing the project id and defaults focus to
    /// cancel. Enter is a deliberate no-op; only the button can disband.
    pub(super) fn open_disband_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.data.project.clone() else {
            return;
        };
        if self.controlling.is_some() || self.hub_starting || self.disbanding.is_some() {
            return;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let project_id = project.id.clone();
        let name =
            if project.name.is_empty() { project.id.clone() } else { project.name.clone() };
        let title =
            language.format(Message::WorkspaceTeamsDisbandTitle, &[("name", &name)]);
        let body = language.format(
            Message::WorkspaceTeamsDisbandBody,
            &[("count", &project.members_total.to_string())],
        );
        let warning = self
            .data
            .members
            .iter()
            .any(|member| is_active_state(&member.state))
            .then(|| language.text(Message::WorkspaceTeamsDisbandRunningWarning).to_owned());
        let bus_hint = (!project.bus.is_empty()).then(|| {
            language.format(Message::WorkspaceTeamsDisbandBusHint, &[("path", &project.bus)])
        });
        let delete_bus_label = language.text(Message::WorkspaceTeamsDisbandDeleteBus).to_owned();
        let input_hint =
            language.format(Message::WorkspaceTeamsDisbandInputHint, &[("id", &project_id)]);
        let placeholder =
            language.text(Message::WorkspaceTeamsDisbandInputPlaceholder).to_owned();
        let cancel_label = language.text(Message::CommonCancel).to_owned();
        let confirm_label = language.text(Message::WorkspaceTeamsDisbandConfirm).to_owned();
        let confirm_delete_label =
            language.text(Message::WorkspaceTeamsDisbandConfirmDelete).to_owned();

        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        // `delete_bus` is opt-in: the checkbox starts unchecked and only the
        // captured cell decides what the request sends.
        let delete_bus = Rc::new(Cell::new(false));
        let cancel_focus = cx.focus_handle();
        self.disband_cancel_focus = Some(cancel_focus.clone());

        let owner = cx.entity().downgrade();
        let dialog_input = input.clone();
        let dialog_delete_bus = delete_bus.clone();
        let confirm_owner = owner.clone();
        let close_owner = owner;
        let focus_target = cancel_focus.clone();
        let scroll = gpui::ScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, cx| {
            let can_confirm = dialog_input.read(cx).value() == project_id;
            let remove_bus = dialog_delete_bus.get();
            let checkbox_state = dialog_delete_bus.clone();
            let confirm_input = dialog_input.clone();
            let confirm_bus = dialog_delete_bus.clone();
            let confirm_owner = confirm_owner.clone();
            let close_owner = close_owner.clone();
            let confirm_id = project_id.clone();
            let focus_target = focus_target.clone();

            let mut content = v_flex()
                .w_full()
                .gap_2()
                .child(div().text_sm().child(body.clone()))
                .when_some(warning.clone(), |column, warning| {
                    column.child(
                        div().text_sm().text_color(cx.theme().danger).child(warning),
                    )
                })
                .child(
                    Checkbox::new("teams-disband-delete-bus")
                        .debug_selector(|| "teams-disband-delete-bus".to_owned())
                        .checked(remove_bus)
                        .label(SharedString::from(delete_bus_label.clone()))
                        .on_click(move |checked, window, _| {
                            checkbox_state.set(*checked);
                            window.refresh();
                        }),
                );
            if let Some(bus_hint) = bus_hint.clone() {
                content = content.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(bus_hint),
                );
            }
            content = content.child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(input_hint.clone()),
                    )
                    .child(
                        div()
                            .debug_selector(|| "teams-disband-input".to_owned())
                            .w_full()
                            .child(
                                Input::new(&dialog_input)
                                    .w_full()
                                    .accessibility_id("teams-disband-id"),
                            ),
                    ),
            );

            teams_dialog(dialog, window, 360.0, &scroll, content)
                .overlay_closable(true)
                .title(title.clone())
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            div().track_focus(&focus_target).child(
                                Button::new("teams-disband-cancel")
                                    .debug_selector(|| "teams-disband-cancel".to_owned())
                                    .label(cancel_label.clone())
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(Box::new(CancelDialog), cx);
                                    }),
                            ),
                        )
                        .child(
                            Button::new("teams-disband-confirm")
                                .debug_selector(|| "teams-disband-confirm".to_owned())
                                .danger()
                                .disabled(!can_confirm)
                                .label(if remove_bus {
                                    confirm_delete_label.clone()
                                } else {
                                    confirm_label.clone()
                                })
                                .on_click(move |_, window, cx| {
                                    if confirm_input.read(cx).value() != confirm_id {
                                        return;
                                    }
                                    let remove_bus = confirm_bus.get();
                                    if let Some(owner) = confirm_owner.upgrade() {
                                        owner.update(cx, |panel, cx| {
                                            panel.disband_cancel_focus = None;
                                            panel.start_disband(
                                                confirm_id.clone(),
                                                remove_bus,
                                                cx,
                                            );
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
                // Enter must never disband: the dialog's ConfirmDialog action
                // always keeps the modal open; only the button above acts.
                .on_ok(|_, _, _| false)
                .on_close(move |_, _, cx| {
                    if let Some(owner) = close_owner.upgrade() {
                        owner.update(cx, |panel, cx| {
                            panel.disband_cancel_focus = None;
                            cx.notify();
                        });
                    }
                })
        });
        cancel_focus.focus(window, cx);
    }
}

impl Render for TeamsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        if self.wide_chat || self.segment == Segment::Messages {
            self.ensure_chat_input(_window, cx);
        }
        if self.wide_chat || (self.segment == Segment::Messages && self.in_conversation) {
            return v_flex().size_full().p_2().gap_2().text_sm()
                .children(self.render_feedback_banner(cx))
                .child(self.render_group_chat_view(cx))
                .children(self.render_member_menu()).into_any_element();
        }
        if self.agent_stream.is_some() {
            return v_flex().id("teams-panel").size_full().gap_2().text_sm()
                .child(self.render_status_bar(cx)).child(self.render_agent_stream(cx)).into_any_element();
        }
        // A hub-proxied report takes over the body until it is closed; the
        // chrome (status bar) stays so the user can still see the endpoint.
        if self.report_preview.is_some() {
            let status = self.render_status_bar(cx);
            return v_flex()
                .id("teams-panel")
                .debug_selector(|| "teams-panel-content".to_owned())
                .size_full()
                .gap_2()
                .text_sm()
                .child(status)
                .child(self.command_center_button(cx))
                .child(self.render_report_preview(cx))
                .into_any_element();
        }
        // Built before `cx.theme()` so the theme borrow does not overlap the
        // mutable context the click listeners need. The rendered chrome captures
        // `cx`, so copy the few colors this body needs first.
        let muted = cx.theme().muted_foreground;
        let secondary = cx.theme().secondary;
        let capsules = self.render_project_capsules(cx);
        let feedback = self.render_feedback_banner(cx);
        let status = self.render_status_bar(cx);
        let mut root = v_flex()
            .id("teams-panel")
            .debug_selector(|| "teams-panel-content".to_owned())
            .size_full()
            .gap_2()
            .text_sm();

        root = root.child(status).child(self.command_center_button(cx));
        if let Some(label) = self.report_loading.clone() {
            root = root.child(
                div()
                    .mx_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(secondary)
                    .text_xs()
                    .text_color(muted)
                    .debug_selector(|| "teams-report-loading".to_owned())
                    .child(format!(
                        "{} · {label}",
                        language.pick("正在通过 Hub 加载报告…", "Loading report via Hub…")
                    )),
            );
        }
        if let Some(feedback) = feedback {
            root = root.child(feedback);
        }

        if let Some(form) = self.render_create_team() {
            return root.child(form).into_any_element();
        }
        if self.command_center.is_some() {
            return root.child(self.render_command_center(cx)).into_any_element();
        }

        if !self.online {
            let hub_label = if self.hub_starting {
                Message::WorkspaceTeamsHubStarting
            } else {
                Message::WorkspaceTeamsStartHub
            };
            return root
                .child(
                    div()
                        .px_2()
                        .debug_selector(|| "teams-empty".to_owned())
                        .text_color(muted)
                        .child(language.text(Message::WorkspaceTeamsEmptyHint)),
                )
                .child(
                    h_flex()
                        .px_2()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            Button::new("teams-start-hub")
                                .small()
                                .debug_selector(|| "teams-start-hub".to_owned())
                                .label(language.text(hub_label))
                                .disabled(self.hub_starting)
                                .on_click(cx.listener(|panel, _, _, cx| panel.start_hub(cx))),
                        )
                        .child(
                            Button::new("teams-copy-start")
                                .small()
                                .ghost()
                                .debug_selector(|| "teams-copy-start".to_owned())
                                .label(if self.copied {
                                    language.text(Message::MobileCopied)
                                } else {
                                    language.text(Message::WorkspaceTeamsCopyCommand)
                                })
                                .on_click(
                                    cx.listener(|panel, _, _, cx| panel.copy_start_command(cx)),
                                ),
                        ),
                )
                .into_any_element();
        }

        // Several repos above one cwd: let the user pick which team to inspect.
        if let Some(capsules) = capsules {
            root = root.child(capsules);
        }

        // No registered project above this cwd: say so instead of guessing.
        let Some(project) = self.data.project.clone() else {
            let hint = if self.loading {
                div()
                    .px_2()
                    .debug_selector(|| "teams-loading".to_owned())
                    .text_color(muted)
                    .child(language.text(Message::CommonLoading))
            } else {
                div()
                    .px_2()
                    .debug_selector(|| "teams-empty".to_owned())
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsNotConfigured))
            };
            return root.child(hint)
                .child(div().px_2().child(self.create_team_button("teams-create-empty", cx)))
                .into_any_element();
        };

        root = root.child(self.render_hero_card(&project, cx));
        if let Some(strip) = self.render_pending_approvals(&project, cx) {
            root = root.child(strip);
        }
        root = root.child(self.render_segment_row(cx));
        root = root.child(if self.segment == Segment::Messages {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .pl_3()
                .pr_2()
                .pb_2()
                .debug_selector(|| "teams-panel-body".to_owned())
                .child(self.render_active_view(cx))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .debug_selector(|| "teams-panel-body".to_owned())
                .child(
                    v_flex()
                        .w_full()
                        .pl_3()
                        .pr_2()
                        .pb_2()
                        .gap_2()
                        .child(self.render_active_view(cx)),
                )
                .into_any_element()
        });
        if let Some(menu) = self.render_member_menu() {
            root = root.child(menu);
        }
        root.into_any_element()
    }
}
