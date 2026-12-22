//! Fixed chrome of the Teams panel: status bar, team picker, hero card with
//! its overflow menu, the single feedback banner, the cross-tab pending
//! approval strip and the four-way segment row.
//!
//! The team picker and each segment own their scrollable body.

use super::*;
use crate::gpui_shell::theme::{card_divider_color, settings_panel_bg};
use gpui_component::dialog::CancelDialog;
use gpui_component::menu::PopupMenuItem;
use std::cell::Cell;

impl TeamsPanel {
    /// Hub connection status and refresh.
    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let has_team = self.online && self.data.project.is_some();
        let can_switch = has_team
            && !self.data.all_projects.is_empty()
            && self.command_center.is_none()
            && self.create_team.is_none()
            && self.report_preview.is_none();
        let theme = cx.theme();
        h_flex()
            .items_center()
            .gap_1()
            .px_2()
            .pt_2()
            .debug_selector(|| "teams-status-bar".to_owned())
            .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(if self.online {
                theme.success
            } else {
                theme.muted_foreground
            }))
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
            .when(can_switch, |row| {
                row.child(
                    Button::new("teams-switch")
                        .small()
                        .ghost()
                        .selected(self.project_picker_open)
                        .disabled(self.disbanding.is_some() || self.controlling.is_some())
                        .label(if self.project_picker_open {
                            "返回团队"
                        } else {
                            "切换团队 ▾"
                        })
                        .debug_selector(|| "teams-switch".into())
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.project_picker_open = !panel.project_picker_open;
                            cx.notify();
                        })),
                )
            })
            .when(!self.wide_chat && has_team && self.project_pinned && !self.project_picker_open, |row| {
                row.child(
                    Button::new("teams-follow-restore")
                        .xsmall()
                        .ghost()
                        .label("跟随终端")
                        .tooltip("恢复跟随当前终端项目")
                        .debug_selector(|| "teams-follow-restore".into())
                        .on_click(cx.listener(|panel, _, _, cx| panel.resume_terminal_follow(cx))),
                )
            })
            .when(has_team && !self.project_picker_open, |row| {
                row.child(self.create_team_button("teams-create-header", cx))
            })
            .child(
                Button::new("teams-refresh")
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(Icon::empty()).path(crate::gpui_shell::assets::nav::REFRESH))
                    .tooltip(language.text(Message::WorkspaceTeamsRefresh))
                    .debug_selector(|| "teams-refresh".to_owned())
                    .disabled(self.loading)
                    .on_click(cx.listener(|panel, _, _, cx| panel.refresh(cx))),
            )
    }

    fn render_project_list(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let muted = cx.theme().muted_foreground;
        let success = cx.theme().success;
        let hover = cx.theme().secondary;
        let pressed = cx.theme().primary.opacity(0.15);
        let warning = cx.theme().warning;
        let language = crate::gpui_shell::config::ui_language(cx);
        let mut hints = v_flex().w_full().gap_1().px_2();
        if self.data.missing_project.is_some() {
            hints = hints.child(
                div()
                    .text_xs()
                    .text_color(warning)
                    .debug_selector(|| "teams-selection-missing".to_owned())
                    .child(language.text(Message::WorkspaceTeamsSelectionMissing)),
            );
        }
        if self.data.ambiguous_projects.len() > 1 {
            hints = hints.child(
                div()
                    .text_xs()
                    .text_color(warning)
                    .debug_selector(|| "teams-route-ambiguous".to_owned())
                    .child(language.text(Message::WorkspaceTeamsMultiRepoHint)),
            );
        }
        let mut list = v_flex().w_full().gap_2().px_2();
        for project in &self.data.all_projects {
            let id = project.id.clone();
            let running = project.ephemeral || project.state == "running";
            let name = if project.name.is_empty() { id.clone() } else { project.name.clone() };
            let debug = format!("teams-project-{}", id);
            let selected = self.selected_project.as_ref() == Some(&id);
            let action = Button::new(SharedString::from(debug.clone()))
                .small()
                .primary()
                .label(if running { "进入" } else { "▶ 启动" })
                .debug_selector(move || debug)
                .disabled(
                    self.controlling.is_some() || self.disbanding.is_some() || self.hub_starting,
                )
                .on_click(cx.listener({
                    let id = id.clone();
                    move |panel, _, _, cx| {
                        panel.switch_project(id.clone(), cx);
                        if !running
                            && panel
                                .data
                                .project
                                .as_ref()
                                .is_some_and(|p| p.id == id && p.state != "running")
                        {
                            panel.start_team(cx);
                        }
                    }
                }));
            list = list.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .child(
                        div().flex_shrink_0().w(px(7.)).h(px(7.)).rounded_full().bg(if running {
                            success
                        } else {
                            muted
                        }),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .id(SharedString::from(format!("team-name-{id}")))
                            .rounded_md()
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .active(move |style| style.bg(pressed))
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.switch_project(id.clone(), cx)
                            }))
                            .child(div().truncate().child(if selected {
                                format!("{name} · 当前")
                            } else {
                                name
                            }))
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(project.root.clone()),
                            ),
                    )
                    .when(project.ephemeral, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .rounded_md()
                                .px_1()
                                .text_xs()
                                .bg(pressed)
                                .text_color(cx.theme().primary)
                                .child("⚡ 临时"),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{}/{}", project.members_online, project.members_total)),
                    )
                    .child(action),
            );
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_2()
            .debug_selector(|| "teams-project-list".into())
            .child(hints)
            .child(div().px_2().child("全部团队"))
            .child(div().flex_1().min_h_0().overflow_y_scrollbar().child(list))
            .child(div().px_2().pb_2().child(self.create_team_button("teams-create-empty", cx)))
            .into_any_element()
    }

    /// Team name, group, state, health and start/stop actions.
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
                            .disabled(self.controlling.is_some() || self.hub_starting || disbanding)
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

    pub(super) fn render_more_menu(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let team_json = self.team_json_path();
        let entity = cx.entity().downgrade();
        let board_label = language.text(Message::WorkspaceTeamsOpenTaskBoard);
        let board_project = self.data.project.clone();
        let show_board = !self.wide_chat;
        let board_disabled = board_project.is_none();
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
                if show_board {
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
                            let _ = entity
                                .update(cx, |panel, cx| panel.open_disband_dialog(window, cx));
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
        if matches!(feedback.notice, Some(Message::WorkspaceTeamsChatSent)) {
            return None;
        }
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
            FeedbackSource::ApprovalRecovery => "teams-approval-recover-error",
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
            strip = strip.child(self.render_approval(first, cx)).child(
                Button::new("teams-approvals-more")
                    .xsmall()
                    .ghost()
                    .debug_selector(|| "teams-approvals-more".to_owned())
                    .label(language.format(
                        Message::WorkspaceTeamsApprovalsMore,
                        &[("count", &hidden.to_string())],
                    ))
                    .on_click(cx.listener(|panel, _, _, cx| panel.toggle_approvals_expanded(cx))),
            );
        }
        Some(strip.into_any_element())
    }

    pub(super) fn render_approval(
        &self,
        approval: Approval,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        self.render_approval_card(approval, None, cx)
    }

    pub(super) fn render_approval_card(
        &self,
        approval: Approval,
        drawer: Option<(usize, gpui::Pixels)>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme().clone();
        let key = (approval.project_id.clone(), approval.id.clone());
        let pending = approval.is_pending();
        let synthetic = approval.permission_issue.is_some() && approval.id.starts_with("issue:");
        let deciding = self.deciding.contains(&key);
        let recovering = self.recovering.contains(&key);
        let busy = deciding || recovering;
        let needs_retry = approval.needs_retry();
        let reason = approval.delivery_reason().filter(|reason| !reason.trim().is_empty());
        let decision_text = match approval.status.as_str() {
            "allowed" => language.text(Message::WorkspaceTeamsApprovalStatusAllowed).to_owned(),
            "denied" => language.text(Message::WorkspaceTeamsApprovalStatusDenied).to_owned(),
            "dismissed" => language.text(Message::WorkspaceTeamsApprovalStatusDismissed).to_owned(),
            status => status.to_owned(),
        };
        let project_id = approval.project_id.clone();
        let approval_id = approval.id.clone();
        let allow_project = project_id.clone();
        let allow_approval = approval_id.clone();
        let retry_project = project_id.clone();
        let retry_approval = approval.id.clone();
        let locate = approval.pane_id.map(|pane_id| {
            let debug = format!("teams-approval-locate-{}", approval.id);
            Button::new(SharedString::from(debug.clone()))
                .xsmall()
                .ghost()
                .flex_shrink_0()
                .icon(IconName::ExternalLink)
                .tooltip(language.text(Message::WorkspaceTeamsLocate))
                .debug_selector(move || debug.clone())
                .on_click(
                    cx.listener(move |panel, _, _, cx| panel.request_focus(pane_id, None, cx)),
                )
        });
        let summary = approval.command.as_deref().or(approval.summary_zh.as_deref())
            .unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
        let command = approval.command.clone().filter(|command| !command.is_empty());
        let expanded = self.expanded_approval_command.as_ref() == Some(&key);
        let command_id = approval.id.clone();
        let command_toggle_id = format!("teams-approval-command-toggle-{command_id}");
        let command_height = drawer.map_or(px(180.), |(_, height)| height);
        let command_scroll = self.approval_command_scroll.clone();
        let command_box = command.as_ref().filter(|_| expanded).map(|command| {
            let foreground = theme.foreground;
            div()
                .id("approval-command-scroll")
                .track_focus(&self.approval_command_focus)
                .tab_index(0)
                .aria_label("完整命令")
                .debug_selector(move || format!("teams-approval-command-body-{command_id}"))
                .max_h(command_height)
                .min_w_0()
                .overflow_y_scroll()
                .track_scroll(&command_scroll)
                .p_1()
                .rounded_md()
                .bg(theme.secondary)
                .border_1()
                .border_color(theme.border)
                .focus(|style| style.border_color(theme.primary))
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(foreground)
                .whitespace_normal()
                .on_key_down(move |event, window, cx| {
                    let mut offset = command_scroll.offset();
                    let page = command_scroll.bounds().size.height;
                    offset.y += match event.keystroke.key.as_str() {
                        "up" => px(20.),
                        "down" => px(-20.),
                        "pageup" => page,
                        "pagedown" => -page,
                        "home" => command_scroll.max_offset().y,
                        "end" => -command_scroll.max_offset().y,
                        "enter" => px(0.),
                        _ => return,
                    };
                    offset.y = offset.y.clamp(-command_scroll.max_offset().y, px(0.));
                    command_scroll.set_offset(offset);
                    window.refresh();
                    cx.stop_propagation();
                })
                .child(command.clone())
        });
        let retry_label = if recovering {
            language.text(Message::WorkspaceTeamsApprovalRetrying)
        } else if pending {
            language.text(Message::WorkspaceTeamsApprovalRetry)
        } else {
            language.text(Message::WorkspaceTeamsApprovalRetryDecision)
        };
        v_flex()
            .debug_selector({
                let id = approval.id.clone();
                move || format!("teams-approval-{}", id)
            })
            .gap_1()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .min_w_0()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(div().min_w_0().truncate().child(approval.project_name.clone()))
                    .when_some(approval.member_id.clone(), |row, member| {
                        row.child(participant_label(language, &self.data.members, &member))
                    })
                    .child(div().text_color(state_color(&theme, risk_state(&approval.risk))).child(
                        format!(
                            "{}: {}",
                            language.text(Message::WorkspaceTeamsRisk),
                            approval.risk
                        ),
                    )),
            )
            .when(!summary.is_empty(), |row| {
                row.child(
                    div()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .truncate()
                        .child(summary),
                )
            })
            .when(!pending && !synthetic && !approval.status.is_empty(), |row| {
                let state_id = approval.id.clone();
                row.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .debug_selector(move || format!("teams-approval-state-{state_id}"))
                        .child(language.format(
                            Message::WorkspaceTeamsApprovalDecisionRecorded,
                            &[("decision", &decision_text)],
                        )),
                )
            })
            .when_some(reason, |row, reason| {
                let reason_id = approval.id.clone();
                row.child(
                    div()
                        .text_xs()
                        .text_color(theme.warning)
                        .debug_selector(move || format!("teams-approval-reason-{reason_id}"))
                        .child(reason),
                )
            })
            .children(command_box)
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .when_some(command, |row, command| {
                        row.child(
                            Button::new(SharedString::from(command_toggle_id.clone()))
                                .xsmall()
                                .ghost()
                                .flex_shrink_0()
                                .label(if expanded { "收起完整命令" } else { "查看完整命令" })
                                .debug_selector(move || command_toggle_id.clone())
                                .on_click(cx.listener(move |panel, _, window, cx| {
                                    if panel.expanded_approval_command.as_ref() == Some(&key) {
                                        panel.expanded_approval_command = None;
                                    } else {
                                        panel.expanded_approval_command = Some(key.clone());
                                        panel.approval_command_scroll = Default::default();
                                        if let Some((index, _)) = drawer {
                                            panel.chat_detail.scroll.scroll_to_item(index);
                                        }
                                        panel.approval_command_focus.focus(window, cx);
                                    }
                                    cx.notify();
                                })),
                        )
                        .when(expanded, |row| {
                            row.child(
                                Button::new("teams-approval-copy-command")
                                    .xsmall()
                                    .ghost()
                                    .flex_shrink_0()
                                    .label("复制命令")
                                    .debug_selector(|| "teams-approval-copy-command".into())
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(command.clone()));
                                        panel.feedback_success(Message::CommandsCopied, cx);
                                    })),
                            )
                        })
                    })
                    .when(pending, |row| {
                        row.child(
                            Button::new(SharedString::from(format!(
                                "teams-approve-{}",
                                approval_id
                            )))
                            .small()
                            .flex_shrink_0()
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
                            Button::new(SharedString::from(format!(
                                "teams-deny-{}",
                                approval.id
                            )))
                            .small()
                            .ghost()
                            .flex_shrink_0()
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
                    })
                    .when(needs_retry, |row| {
                        row.child(
                            Button::new(SharedString::from(format!(
                                "teams-approval-retry-{}",
                                retry_approval
                            )))
                            .small()
                            .outline()
                            .loading(recovering)
                            .flex_shrink_0()
                            .debug_selector({
                                let approval_id = retry_approval.clone();
                                move || format!("teams-approval-retry-{}", approval_id)
                            })
                            .label(retry_label)
                            .disabled(busy)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.recover_approval(
                                    retry_project.clone(),
                                    retry_approval.clone(),
                                    cx,
                                );
                            })),
                        )
                    })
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
                selectors::selectable_chip(id, self.segment == segment)
                    .flex_1()
                    .debug_selector(move || id.to_owned())
                    .label(language.text(label))
                    .tooltip(language.text(full))
                    .on_click(cx.listener(move |panel, _, window, cx| {
                        panel.set_segment(segment, window, cx)
                    })),
            );
        }
        div().px_2().debug_selector(|| "teams-segments".to_owned()).child(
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
        let name = if project.name.is_empty() { project.id.clone() } else { project.name.clone() };
        let title = language.format(Message::WorkspaceTeamsDisbandTitle, &[("name", &name)]);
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
        let placeholder = language.text(Message::WorkspaceTeamsDisbandInputPlaceholder).to_owned();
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
                    column.child(div().text_sm().text_color(cx.theme().danger).child(warning))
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
                content = content
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).child(bus_hint));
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
                        div().debug_selector(|| "teams-disband-input".to_owned()).w_full().child(
                            Input::new(&dialog_input).w_full().accessibility_id("teams-disband-id"),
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.wide_chat {
            let width = self.workspace_bounds.map_or(window.viewport_size().width, |bounds| bounds.width);
            let list_covers_chat = self.workspace_team_list_open
                && width < px(chat_workspace::OVERLAY_WORKSPACE);
            let body = (!list_covers_chat).then(|| self.render_teams_content(width, window, cx));
            self.render_workspace_layout(body, width, window, cx)
        } else {
            self.render_teams_content(window.viewport_size().width, window, cx)
        }
    }
}

impl TeamsPanel {
    fn render_teams_content(&mut self, width: gpui::Pixels, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        #[cfg(all(test, feature = "gpui-test-support"))]
        {
            self.test_render_count += 1;
        }
        self.window_active = window.is_window_active();
        self.loading_painted = self.loading;
        let language = crate::gpui_shell::config::ui_language(cx);
        self.ephemeral.bounds.set(None);
        if self.local_preview.is_some() && self.report_preview.is_some() && self.wide_chat {
            return v_flex().size_full().child(self.render_report_preview(cx)).into_any_element();
        }
        if self.agent_stream.is_some() {
            return v_flex()
                .id("teams-panel")
                .size_full()
                .gap_2()
                .text_sm()
                .children(self.render_feedback_banner(cx))
                .child(self.render_agent_stream(cx))
                .into_any_element();
        }
        if self.wide_chat || (self.segment == Segment::Messages && self.data.project.is_some()) {
            self.ensure_chat_input(window, cx);
            self.ensure_card_inputs(window, cx);
        }
        if self.conversation_visible() {
            self.apply_workspace_focus(window, cx);
            let detail = self.chat_detail.is_open().then(|| self.render_chat_detail(window, cx));
            let side_by_side = self.wide_chat && width >= px(chat_workspace::WIDE_WORKSPACE);
            let sidebar = if self.wide_chat && width >= px(chat_workspace::OVERLAY_WORKSPACE) {
                chat_workspace::team_list_width(width)
            } else { px(0.) };
            let drawer = if side_by_side && detail.is_some() { px(360.) } else { px(0.) };
            let composer_width = if self.wide_chat {
                width - sidebar - drawer - px(34.)
            } else { px(0.) };
            let chat = self.render_group_chat_view(composer_width, cx);
            let overlay_width = if self.wide_chat && width >= px(chat_workspace::OVERLAY_WORKSPACE) { px(320.) } else { width.min(px(360.)) };
            let body: gpui::AnyElement = match (side_by_side, detail) {
                // Wide: side by side so the report stays readable while typing.
                (true, Some(detail)) => h_flex()
                    .size_full()
                    .gap_2()
                    .child(div().flex_1().min_w_0().h_full().child(chat))
                    .child(
                        div()
                            .w(px(352.))
                            .flex_shrink_0()
                            .h_full()
                            .child(detail),
                    )
                    .into_any_element(),
                // Narrow: the detail overlays the conversation while the
                // transcript and composer stay mounted underneath.
                (false, Some(detail)) => div()
                    .relative()
                    .size_full()
                    .child(chat)
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .bottom_0()
                            .w(if self.wide_chat { overlay_width } else { width })
                            .max_w_full()
                            .occlude()
                            .child(detail),
                    )
                    .into_any_element(),
                (_, None) => chat,
            };
            return v_flex()
                .size_full()
                .p_2()
                .gap_2()
                .text_sm()
                .children(self.render_terminal_route(cx))
                .when(!self.wide_chat, |view| view.child(self.ephemeral_bar(cx)))
                .children(self.render_feedback_banner(cx))
                .child(self.render_conversation_header(width, cx))
                .children(self.render_workspace_approval_strip(cx))
                .child(div().flex_1().min_h_0().w_full().child(body))
                .children(self.render_member_menu())
                .into_any_element();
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
                .when(!self.wide_chat, |root| root.child(self.command_center_button(cx)))
                .child(self.render_report_preview(cx))
                .into_any_element();
        }
        // Built before `cx.theme()` so the theme borrow does not overlap the
        // mutable context the click listeners need. The rendered chrome captures
        // `cx`, so copy the few colors this body needs first.
        let muted = cx.theme().muted_foreground;
        let secondary = cx.theme().secondary;
        let feedback = self.render_feedback_banner(cx);
        let status = self.render_status_bar(cx);
        let mut root = v_flex()
            .id("teams-panel")
            .debug_selector(|| "teams-panel-content".to_owned())
            .size_full()
            .gap_2()
            .text_sm();

        root = root.child(status).when(!self.wide_chat, |root| root.child(self.command_center_button(cx)))
            .children(self.render_terminal_route(cx));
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

        root = root.when(!self.wide_chat, |root| root.child(self.ephemeral_bar(cx)));
        if !self.online {
            let hub_label = if self.hub_starting {
                "正在启动团队服务…"
            } else {
                "▶ 启动团队服务"
            };
            return root
                .child(
                    div()
                        .px_2()
                        .debug_selector(|| "teams-empty".to_owned())
                        .text_color(muted)
                        .child("团队服务未连接"),
                )
                .child(
                    h_flex().px_2().flex_wrap().gap_1().child(
                        Button::new("teams-start-hub")
                            .small()
                            .debug_selector(|| "teams-start-hub".to_owned())
                            .label(hub_label)
                            .disabled(self.hub_starting)
                            .on_click(cx.listener(|panel, _, _, cx| panel.start_hub(cx))),
                    ),
                )
                .into_any_element();
        }

        if !self.wide_chat && !self.data.all_projects.is_empty()
            && (self.project_picker_open || self.data.project.is_none())
        {
            return root.child(self.render_project_list(cx)).into_any_element();
        }

        // No registered project above this cwd: say so instead of guessing.
        let Some(project) = self.data.project.clone() else {
            let hint = if self.loading {
                div()
                    .px_2()
                    .debug_selector(|| "teams-loading".to_owned())
                    .text_color(muted)
                    .child(language.text(Message::CommonLoading))
            } else if self.data.missing_project.is_some() {
                div()
                    .px_2()
                    .debug_selector(|| "teams-selection-missing".to_owned())
                    .text_color(cx.theme().warning)
                    .child(language.text(Message::WorkspaceTeamsSelectionMissing))
            } else {
                div()
                    .px_2()
                    .debug_selector(|| "teams-empty".to_owned())
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsNotConfigured))
            };
            return root
                .child(hint)
                .when(!self.wide_chat, |root| root.child(div().px_2().child(self.create_team_button("teams-create-empty", cx))))
                .into_any_element();
        };

        if project.ephemeral && self.segment == Segment::Messages {
            return root.child(self.render_group_chat_view(px(0.), cx)).into_any_element();
        }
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
