//! Teams workspace layout and project navigation.

use super::*;
use gpui_component::input::Input;
use gpui_component::menu::PopupMenuItem;

pub(super) const WIDE_WORKSPACE: f32 = 1100.;
pub(super) const OVERLAY_WORKSPACE: f32 = 760.;

fn project_name(project: &ProjectSummary) -> &str {
    if project.name.is_empty() { &project.id } else { &project.name }
}

fn is_stopped(project: &ProjectSummary) -> bool {
    !project.ephemeral
        && matches!(project.state.as_str(), "idle" | "stopped")
        && project.daemon.as_ref().is_none_or(|daemon| !daemon.online)
}

impl TeamsPanel {
    pub(super) fn render_workspace_layout(
        &mut self,
        body: gpui::AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let width = window.viewport_size().width;
        let language = crate::gpui_shell::config::ui_language(cx);
        let overlay = width < px(OVERLAY_WORKSPACE);
        let sidebar_width = if overlay {
            width.min(px(280.))
        } else if width < px(WIDE_WORKSPACE) {
            px(216.)
        } else {
            px(248.)
        };
        let sidebar = (!overlay || self.workspace_team_list_open)
            .then(|| self.render_workspace_team_list(window, cx));
        let toggle = Button::new("teams-workspace-list-toggle")
            .small()
            .ghost()
            .icon(IconName::PanelLeft)
            .label(language.text(Message::WorkspaceTeamsWorkspaceList))
            .debug_selector(|| "teams-workspace-list-toggle".into())
            .on_click(cx.listener(|panel, _, _, cx| {
                panel.workspace_team_list_open = !panel.workspace_team_list_open;
                cx.notify();
            }));
        let content = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .when(overlay, |content| content.child(div().px_2().child(toggle)))
            .child(div().flex_1().min_h_0().w_full().child(body));
        let mut layout =
            h_flex().relative().size_full().debug_selector(|| "teams-chat-wide".into());
        if overlay {
            layout = layout.child(content);
            if let Some(sidebar) = sidebar {
                layout = layout
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .occlude()
                            .bg(gpui::black().opacity(0.22))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|panel, _, _, cx| {
                                    panel.workspace_team_list_open = false;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(sidebar_width)
                            .occlude()
                            .child(sidebar),
                    );
            }
        } else {
            layout = layout
                .child(div().w(sidebar_width).h_full().flex_shrink_0().children(sidebar))
                .child(content);
        }
        layout.into_any_element()
    }

    fn render_workspace_team_list(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let search = (self.data.all_projects.len() > 6).then(|| {
            self.workspace_team_search
                .get_or_insert_with(|| {
                    let language = crate::gpui_shell::config::ui_language(cx);
                    let search = cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(language.text(Message::WorkspaceTeamsWorkspaceSearch))
                    });
                    cx.observe(&search, |_, _, cx| cx.notify()).detach();
                    search
                })
                .clone()
        });
        let filter = search
            .as_ref()
            .map(|search| search.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        let mut rows = v_flex().gap_1();
        let bound_missing =
            self.data.project.as_ref().filter(|bound| {
                !self.data.all_projects.iter().any(|project| project.id == bound.id)
            });
        for project in self.data.all_projects.iter().chain(bound_missing) {
            let selected = self.selected_project.as_deref() == Some(project.id.as_str())
                || (self.selected_project.is_none()
                    && self.data.project.as_ref().is_some_and(|bound| bound.id == project.id));
            if !selected
                && !project_name(project).to_lowercase().contains(&filter)
                && !project.id.to_lowercase().contains(&filter)
            {
                continue;
            }
            rows = rows.child(self.workspace_team_row(project, selected, cx));
            if selected && self.data.project.as_ref().is_some_and(|bound| bound.id == project.id) {
                rows = rows.child(self.render_discussions(cx));
            }
        }
        v_flex()
            .size_full()
            .p_2()
            .gap_2()
            .bg(cx.theme().background)
            .border_r_1()
            .border_color(cx.theme().border)
            .debug_selector(|| "teams-workspace-list".into())
            .when_some(search, |list, search| {
                list.child(
                    div()
                        .debug_selector(|| "teams-workspace-search".into())
                        .child(Input::new(&search).small()),
                )
            })
            .child(
                div()
                    .id("workspace-team-list-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(rows),
            )
            .child(self.command_center_button(cx))
            .child(self.create_team_button("teams-create-header", cx))
            .child(self.ephemeral_bar(cx))
            .into_any_element()
    }

    fn workspace_team_row(
        &self,
        project: &ProjectSummary,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let status = language.text(match project.state.as_str() {
            "running" => Message::WorkspaceTeamsWorkspaceRunning,
            "idle" | "stopped" => Message::WorkspaceTeamsWorkspaceStopped,
            "offline" => Message::WorkspaceTeamsWorkspaceOffline,
            _ => Message::WorkspaceTeamsWorkspaceUnknown,
        });
        let count = self
            .workspace_approvals()
            .iter()
            .filter(|approval| approval.project_id == project.id)
            .count();
        let name = project_name(project).to_owned();
        let id = project.id.clone();
        let selector = format!("teams-workspace-project-{id}");
        let state_color = format::state_color(cx.theme(), &project.state);
        h_flex()
            .gap_1()
            .w_full()
            .min_w_0()
            .child(
                selectors::selectable_chip(selector.clone(), selected)
                    .flex_1()
                    .min_w_0()
                    .debug_selector(move || selector.clone())
                    .tooltip(format!("{name} · {status}"))
                    .child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(state_color))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .when(count > 0, |button| {
                        button.child(
                            div()
                                .px_1()
                                .rounded_full()
                                .bg(cx.theme().warning.opacity(0.2))
                                .text_xs()
                                .child(count.to_string()),
                        )
                    })
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.close_workspace_overlays();
                        panel.switch_project(id.clone(), cx);
                    })),
            )
            .when(selected, |row| row.children(self.workspace_team_control(project, cx)))
            .into_any_element()
    }

    pub(super) fn workspace_team_control(
        &self,
        project: &ProjectSummary,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let language = crate::gpui_shell::config::ui_language(cx);
        if !self.online
            || self.endpoint.is_none()
            || project.ephemeral
            || self.data.project.as_ref().is_none_or(|bound| bound.id != project.id)
        {
            return None;
        }
        let busy = self.controlling.is_some() || self.hub_starting || self.disbanding.is_some();
        if is_stopped(project) {
            return Some(
                Button::new("teams-workspace-start")
                    .small()
                    .outline()
                    .label(language.text(Message::WorkspaceTeamsWorkspaceStart))
                    .debug_selector(|| "teams-workspace-start".into())
                    .disabled(busy)
                    .on_click(cx.listener(|panel, _, _, cx| {
                        if panel.online && panel.data.project.as_ref().is_some_and(is_stopped) {
                            panel.start_team(cx);
                        }
                    }))
                    .into_any_element(),
            );
        }
        if project.state != "running" {
            return None;
        }
        let id = project.id.clone();
        let name = project_name(project);
        let label = language.format(Message::WorkspaceTeamsWorkspaceStop, &[("team", name)]);
        let owner = cx.entity().downgrade();
        Some(
            Button::new("teams-workspace-status")
                .small()
                .ghost()
                .icon(IconName::Ellipsis)
                .tooltip(language.format(Message::WorkspaceTeamsWorkspaceStatus, &[("team", name)]))
                .debug_selector(|| "teams-workspace-status".into())
                .disabled(busy)
                .dropdown_menu_with_anchor(gpui::Anchor::BottomRight, move |menu, _, _| {
                    let owner = owner.clone();
                    let id = id.clone();
                    let label = label.clone();
                    menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .child(label.clone())
                                .debug_selector(|| "teams-workspace-stop".into())
                        })
                        .on_click(move |_, _, cx| {
                            let Some(panel) = owner.upgrade() else { return };
                            panel.update(cx, |panel, cx| {
                                if panel.online
                                    && panel
                                        .data
                                        .project
                                        .as_ref()
                                        .is_some_and(|p| p.id == id && p.state == "running")
                                {
                                    panel.stop_team(cx);
                                }
                            });
                        }),
                    )
                })
                .into_any_element(),
        )
    }

    pub(super) fn render_workspace_approval_strip(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let project = self.data.project.as_ref()?;
        let approvals = self.pending_approvals(project);
        if approvals.is_empty() {
            return None;
        }
        let language = crate::gpui_shell::config::ui_language(cx);
        let pending = approvals.iter().filter(|approval| approval.is_pending()).count();
        let label = if pending == 0 {
            language.text(Message::WorkspaceTeamsWorkspaceApprovalRetry).to_owned()
        } else {
            language.format(
                Message::WorkspaceTeamsWorkspaceApprovalCount,
                &[("count", &pending.to_string())],
            )
        };
        Some(
            Button::new("teams-workspace-approval-strip")
                .small()
                .outline()
                .w_full()
                .label(label)
                .debug_selector(|| "teams-workspace-approval-strip".into())
                .on_click(cx.listener(|panel, _, window, cx| {
                    panel.open_chat_detail(chat_details::ChatDetailView::Approvals, window, cx);
                }))
                .into_any_element(),
        )
    }
}
