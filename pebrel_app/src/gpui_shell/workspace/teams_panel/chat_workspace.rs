//! Teams workspace layout and project navigation.

use super::*;
use gpui_component::input::Input;
use gpui_component::menu::PopupMenuItem;

pub(super) const WIDE_WORKSPACE: f32 = 1100.;
pub(super) const OVERLAY_WORKSPACE: f32 = 760.;
pub(super) const STACKED_HEADER: f32 = 440.;

pub(super) const COLLAPSED_SIDEBAR_WIDTH: f32 = 56.;

pub(super) fn team_list_width(width: gpui::Pixels, collapsed: bool) -> gpui::Pixels {
    if width < px(OVERLAY_WORKSPACE) {
        width.min(px(280.))
    } else if collapsed {
        px(COLLAPSED_SIDEBAR_WIDTH)
    } else if width < px(WIDE_WORKSPACE) {
        px(216.)
    } else {
        px(248.)
    }
}

fn project_name(project: &ProjectSummary) -> &str {
    if project.name.is_empty() { &project.id } else { &project.name }
}

pub(super) fn consume_composition_escape(
    input: Option<&Entity<InputState>>,
    window: &mut Window,
    cx: &mut Context<TeamsPanel>,
) {
    use gpui::{EntityInputHandler as _, Focusable as _};

    if let Some(input) = input.filter(|input| input.read(cx).focus_handle(cx).is_focused(window)) {
        let handled = input.update(cx, |input, cx| {
            if input.marked_text_range(window, cx).is_none() {
                return false;
            }
            input.unmark_text(window, cx);
            true
        });
        if handled {
            cx.stop_propagation();
        }
    }
}

fn project_status_label(language: crate::display::UiLanguage, project: &ProjectSummary) -> String {
    match project.state.as_str() {
        "running" => language.text(Message::WorkspaceTeamsWorkspaceRunning),
        "idle" | "stopped" => language.text(Message::WorkspaceTeamsWorkspaceStopped),
        "offline" => language.text(Message::WorkspaceTeamsWorkspaceOffline),
        "degraded" => language.pick("异常", "Degraded"),
        _ => language.text(Message::WorkspaceTeamsWorkspaceUnknown),
    }
    .to_owned()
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
        width: gpui::Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let overlay = width < px(OVERLAY_WORKSPACE);
        if !overlay && self.workspace_team_list_open {
            self.workspace_team_list_open = false;
            self.workspace_team_search_pending = false;
        }
        let sidebar_width = team_list_width(width, self.discussion_sidebar.collapsed);
        let content = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .when(overlay && !self.conversation_visible(), |content| {
                content.child(div().px_2().child(self.workspace_team_switcher(false, cx)))
            })
            .child(div().flex_1().min_h_0().w_full().child(body));
        let owner = cx.entity().downgrade();
        let previous = self.workspace_bounds;
        let layout = h_flex().relative().size_full().debug_selector(|| "teams-chat-wide".into())
            .child(gpui::canvas(move |bounds, window, _| {
                if Some(bounds.size) != previous {
                    let owner = owner.clone();
                    window.on_next_frame(move |_, cx| {
                        if let Some(panel) = owner.upgrade() {
                            panel.update(cx, |panel, cx| {
                                if panel.workspace_bounds != Some(bounds.size) {
                                    panel.workspace_bounds = Some(bounds.size);
                                    cx.notify();
                                }
                            });
                        }
                    });
                }
            }, |_, _, _, _| {}).absolute().inset_0());
        if !overlay {
            return layout
                .child(div().w(sidebar_width).h_full().flex_shrink_0()
                    .child(self.render_workspace_team_list(false, window, cx)))
                .child(content)
                .into_any_element();
        }
        layout.child(content).when(self.workspace_team_list_open, |layout| {
            layout
                .child(div().absolute().inset_0().occlude().bg(gpui::black().opacity(0.22))
                    .on_mouse_down(MouseButton::Left, cx.listener(|panel, _, window, cx| {
                        panel.dismiss_workspace_team_list(window, cx);
                    })))
                .child(div().absolute().left_0().top_0().bottom_0().w(sidebar_width).occlude()
                    .shadow_sm()
                    .capture_action(cx.listener(|panel, _: &gpui_component::input::Escape, window, cx| {
                        consume_composition_escape(panel.workspace_team_search.as_ref(), window, cx);
                    }))
                    .on_action(cx.listener(|panel, _: &gpui_component::input::Escape, window, cx| {
                        cx.stop_propagation();
                        panel.dismiss_workspace_team_list(window, cx);
                    }))
                    .on_key_down(cx.listener(|panel, event: &gpui::KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" && panel.workspace_team_list_open {
                            cx.stop_propagation();
                            panel.dismiss_workspace_team_list(window, cx);
                        }
                    }))
                    .child(self.render_workspace_team_list(true, window, cx)))
        }).into_any_element()
    }

    fn dismiss_workspace_team_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace_team_list_open = false;
        self.workspace_team_search_pending = false;
        self.workspace_team_toggle_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn workspace_team_switcher(
        &self,
        show_project: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let project = self.data.project.as_ref().filter(|_| show_project);
        let name = project.map(project_name).unwrap_or_else(|| language.text(Message::WorkspaceTeamsWorkspaceList)).to_owned();
        let border = cx.theme().primary;
        let hover = cx.theme().secondary;
        h_flex()
            .id("teams-workspace-list-toggle")
            .debug_selector(|| "teams-workspace-list-toggle".into())
            .track_focus(&self.workspace_team_toggle_focus)
            .tab_index(0)
            .role(gpui::Role::Button)
            .aria_label(name.clone())
            .tooltip({
                let name = name.clone();
                move |window, cx| gpui_component::tooltip::Tooltip::new(name.clone()).build(window, cx)
            })
            .cursor_pointer()
            .h(px(28.))
            .min_w_0()
            .gap_1()
            .px_2()
            .rounded_md()
            .border_1()
            .border_color(gpui::transparent_black())
            .hover(move |style| style.bg(hover))
            .focus(move |style| style.border_color(border))
            .when_some(project, |row, project| row.child(
                div().size(px(7.)).flex_shrink_0().rounded_full().bg(format::state_color(cx.theme(), &project.state))
            ))
            .child(div().min_w_0().truncate().child(name))
            .child(div().flex_shrink_0().child("⌄"))
            .on_click(cx.listener(|panel, _, _, cx| {
                panel.workspace_team_list_open = true;
                panel.workspace_team_search_pending = true;
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_workspace_team_list(
        &mut self,
        overlay: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if !overlay && self.discussion_sidebar.collapsed {
            return self.render_collapsed_team_rail(window, cx);
        }
        let search = (overlay || self.data.all_projects.len() > 6).then(|| {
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
        if std::mem::take(&mut self.workspace_team_search_pending) && let Some(search) = &search {
            search.update(cx, |input, cx| input.focus(window, cx));
        }
        let filter = search
            .as_ref()
            .map(|search| search.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        let mut rows = v_flex().gap_2();
        let border = cx.theme().border;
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
            let root_label = self.data.all_projects.iter().any(|other| {
                other.id != project.id && project_name(other) == project_name(project)
            }).then(|| {
                let mut parts = project.root.rsplit(['/', '\\']).filter(|part| !part.is_empty());
                match (parts.next(), parts.next()) {
                    (Some(dir), Some(parent)) => format!("{parent}/{dir}"),
                    (Some(dir), None) => dir.to_owned(),
                    _ => project.id.clone(),
                }
            });
            let expanded = self.discussion_sidebar.is_expanded(&project.id);
            let row = self.workspace_team_row(project, selected, expanded, root_label, cx);
            let group_selector = format!("teams-workspace-team-group-{}", project.id);
            rows = rows.child(
                v_flex().w_full().min_w_0()
                    .debug_selector(move || group_selector.clone())
                    .child(
                        v_flex().w_full().min_w_0().gap_1()
                            .when(selected, |group| group.debug_selector(|| "teams-workspace-active-group".into()))
                            .child(row)
                            .when(expanded, |group| group.child(
                                div()
                                    .debug_selector({
                                        let id = project.id.clone();
                                        move || format!("teams-workspace-thread-guide-{id}")
                                    })
                                    .ml(px(8.0)).pl_2().border_l_1().border_color(border).min_w_0()
                                    .child(self.render_discussions(project, cx)),
                            )),
                    ),
            );
        }
        let theme = cx.theme();
        v_flex()
            .size_full()
            .p_2()
            .gap_2()
            .when_else(overlay, |surface| {
                surface.bg(theme.popover).text_color(theme.popover_foreground)
            }, |surface| {
                surface
                    .bg(crate::gpui_shell::theme::teams_persistent_surface(
                        theme.muted,
                        crate::gpui_shell::theme::TEAMS_SIDEBAR_MIN_ALPHA,
                        cx,
                    ))
                    .text_color(theme.foreground)
                    .border_r_1().border_color(theme.border)
            })
            .debug_selector(|| "teams-workspace-list".into())
            .child(
                h_flex().w_full().min_w_0().items_center().gap_1()
                    .child(div().flex_1().min_w_0().child(self.command_center_button(cx)))
                    .when(!overlay, |row| row.child(
                        Button::new("teams-sidebar-collapse-toggle")
                            .small()
                            .ghost()
                            .icon(IconName::PanelLeft)
                            .tooltip("收起团队列表")
                            .aria_label("收起团队列表")
                            .debug_selector(|| "teams-sidebar-collapse-toggle".into())
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.discussion_sidebar.collapsed = true;
                                cx.notify();
                            })),
                    )),
            )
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
            .child(h_flex().w_full().min_w_0().gap_1()
                .child(div().flex_1().min_w_0().child(self.create_team_button("teams-create-header", cx).w_full().min_w_0()))
                .child(div().flex_1().min_w_0().child(self.ephemeral_bar(cx))))
            .into_any_element()
    }

    fn render_collapsed_team_rail(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let language = crate::gpui_shell::config::ui_language(cx);
        let surface = crate::gpui_shell::theme::teams_persistent_surface(
            theme.muted,
            crate::gpui_shell::theme::TEAMS_SIDEBAR_MIN_ALPHA,
            cx,
        );
        let mut rows = v_flex().w_full().items_center().gap_2();
        let panel = cx.entity().downgrade();
        let bound_missing = self.data.project.as_ref().filter(|bound| {
            !self.data.all_projects.iter().any(|project| project.id == bound.id)
        });
        for project in self.data.all_projects.iter().chain(bound_missing) {
            let selected = self.selected_project.as_deref() == Some(project.id.as_str())
                || (self.selected_project.is_none()
                    && self.data.project.as_ref().is_some_and(|bound| bound.id == project.id));
            let name = project_name(project).to_owned();
            let status = project_status_label(language, project);
            let count = self.workspace_approval_count(project);
            let daemon_error = format::project_daemon_error(project);
            let busy = rail_spinner::project_busy(project, selected, &self.data);
            let tip = format::workspace_team_attention_tip(project, &name, &status, None, count);
            let id = project.id.clone();
            let selector = format!("teams-workspace-project-{id}");
            let badge_selector = format!("teams-workspace-collapsed-badge-{id}");
            let unread_selector = format!("teams-workspace-collapsed-unread-{id}");
            let error_selector = format!("teams-workspace-collapsed-error-{id}");
            let status_selector = format!("teams-workspace-collapsed-status-{id}");
            let spinner_selector = format!("teams-workspace-collapsed-spinner-{id}");
            let ring_selector = format!("teams-workspace-collapsed-ring-{id}");
            let state_color = format::state_color(&theme, &project.state);
            let avatar = member_identity::avatar(&project.id, 34.0);
            let has_error = daemon_error.is_some();
            let phase = self.rail_spinner.phase;
            let button = Button::new(SharedString::from(selector.clone()))
                .small()
                .ghost()
                .w(px(44.0))
                .h(px(44.0))
                .p_0()
                .flex_shrink_0()
                .debug_selector(move || selector.clone())
                .aria_label(tip.clone())
                .tooltip(tip)
                .on_click(cx.listener(move |panel, _, _, cx| {
                    panel.close_workspace_overlays(cx);
                    panel.workspace_team_list_open = false;
                    panel.workspace_team_search_pending = false;
                    panel.workspace_conversation_focus_pending = true;
                    panel.discussion_sidebar.expand(&id);
                    panel.switch_project(id.clone(), cx);
                }))
                .child(
                    div()
                        .relative()
                        .size(px(40.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .when(selected, |circle| circle.bg(theme.list_active))
                        .when(busy, |circle| {
                            let (track, head) =
                                crate::gpui_shell::theme::sidebar_spinner_colors(cx, selected);
                            circle.child(rail_spinner::halo(
                                phase,
                                track,
                                head,
                                panel.clone(),
                                spinner_selector.clone(),
                            ))
                        })
                        .child(avatar)
                        .when(selected && !busy, |circle| {
                            circle.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded_full()
                                    .border_2()
                                    .border_color(theme.primary)
                                    .debug_selector(move || ring_selector.clone()),
                            )
                        })
                        .child(
                            div()
                                .absolute()
                                .bottom(px(1.0))
                                .right(px(1.0))
                                .size(px(9.0))
                                .rounded_full()
                                .bg(state_color)
                                .border_1()
                                .border_color(surface)
                                .debug_selector(move || status_selector.clone()),
                        )
                        .when(count > 0, |circle| {
                            circle.child(
                                div()
                                    .absolute()
                                    .top(px(0.0))
                                    .right(px(0.0))
                                    .min_w(px(16.0))
                                    .h(px(16.0))
                                    .px_0p5()
                                    .rounded_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(theme.danger)
                                    .text_color(theme.danger_foreground)
                                    .text_size(px(10.0))
                                    .debug_selector(move || badge_selector.clone())
                                    .child(count.min(99).to_string()),
                            )
                        })
                        .when(project.unread_count > 0, |circle| {
                            circle.child(
                                div().absolute().bottom(px(1.)).left(px(1.))
                                    .size(px(8.)).rounded_full().bg(theme.primary)
                                    .border_1().border_color(surface)
                                    .debug_selector(move || unread_selector.clone()),
                            )
                        })
                        .when(has_error, |circle| {
                            circle.child(
                                div()
                                    .absolute()
                                    .top(px(1.0))
                                    .left(px(1.0))
                                    .size(px(8.0))
                                    .rounded_full()
                                    .bg(theme.danger)
                                    .debug_selector(move || error_selector.clone()),
                            )
                        }),
                );
            rows = rows.child(button);
        }
        let expand = Button::new("teams-sidebar-collapse-toggle")
            .small()
            .ghost()
            .icon(IconName::PanelLeft)
            .tooltip("展开团队列表")
            .aria_label("展开团队列表")
            .debug_selector(|| "teams-sidebar-collapse-toggle".into())
            .on_click(cx.listener(|panel, _, _, cx| {
                panel.discussion_sidebar.collapsed = false;
                cx.notify();
            }));
        let command = self.compact_command_center_button(cx);
        let create = self.compact_create_team_button(cx);
        let ephemeral = self.ephemeral_compact_button(cx);
        v_flex()
            .size_full()
            .p_1()
            .gap_2()
            .items_center()
            .bg(surface)
            .text_color(theme.foreground)
            .border_r_1()
            .border_color(theme.border)
            .debug_selector(|| "teams-workspace-list".into())
            .child(expand)
            .child(command)
            .child(
                div()
                    .id("workspace-team-list-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(rows),
            )
            .child(v_flex().w_full().items_center().gap_1().child(create).child(ephemeral))
            .into_any_element()
    }

    fn workspace_approval_count(&self, project: &ProjectSummary) -> usize {
        self.workspace_approvals().iter()
            .filter(|approval| approval.project_id == project.id && approval.is_actionable())
            .count()
            .max(project.pending_approvals as usize)
    }

    fn workspace_team_row(
        &self,
        project: &ProjectSummary,
        selected: bool,
        expanded: bool,
        root_label: Option<String>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let status = project_status_label(language, project);
        let count = self.workspace_approval_count(project);
        let name = project_name(project).to_owned();
        let id = project.id.clone();
        let selector = format!("teams-workspace-project-{id}");
        let disclosure_selector = format!("teams-workspace-disclosure-{id}");
        let disclosure_id = id.clone();
        let verb = language.text(if expanded {
            Message::WorkspaceTeamsCollapse
        } else {
            Message::WorkspaceTeamsExpand
        });
        let disclosure_label = format!("{verb} · {name}");
        let state_color = format::state_color(cx.theme(), &project.state);
        let daemon_error = format::project_daemon_error(project).map(str::to_owned);
        let error_short = daemon_error.as_deref().map(|error| format::daemon_error_summary(error, 46));
        let error_selector = format!("teams-workspace-daemon-error-{id}");
        let team_tip = format::workspace_team_attention_tip(project, &name, &status, root_label.as_deref(), count);
        h_flex()
            .gap_1()
            .w_full()
            .min_w_0()
            .items_center()
            .px_1()
            .py_0p5()
            .rounded(cx.theme().radius)
            .when(selected, |row| row.border_1().border_color(cx.theme().border))
            .child(
                Button::new(SharedString::from(disclosure_selector.clone()))
                    .small()
                    .ghost()
                    .flex_shrink_0()
                    .icon(if expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                    .aria_label(disclosure_label.clone())
                    .tooltip(disclosure_label)
                    .debug_selector(move || disclosure_selector.clone())
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.toggle_project_discussions(&disclosure_id, cx);
                    })),
            )
            .child(
                discussion_sidebar::sidebar_row(&selector, selected, cx)
                    .h_auto()
                    .py_1()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(move || selector.clone())
                    .aria_label(team_tip.clone())
                    .tooltip(team_tip)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(state_color))
                    .child(v_flex().flex_1().min_w_0()
                        .child(div().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(name))
                        .child(div().truncate()
                            .text_size(cx.theme().font_size * (12. / 14.))
                            .line_height(cx.theme().font_size * (16. / 14.))
                            .font_weight(gpui::FontWeight::NORMAL)
                            .text_color(cx.theme().muted_foreground)
                            .child(root_label.map_or_else(|| status.to_owned(), |path| format!("{status} · {path}"))))
                        .when_some(error_short, |column, error| {
                            column.child(
                                div()
                                    .truncate()
                                    .text_size(cx.theme().font_size * (12. / 14.))
                                    .line_height(cx.theme().font_size * (16. / 14.))
                                    .font_weight(gpui::FontWeight::NORMAL)
                                    .text_color(cx.theme().danger)
                                    .debug_selector(move || error_selector.clone())
                                    .child(error),
                            )
                        }))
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
                        panel.close_workspace_overlays(cx);
                        panel.workspace_team_list_open = false;
                        panel.workspace_team_search_pending = false;
                        panel.workspace_conversation_focus_pending = true;
                        panel.discussion_sidebar.expand(&id);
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
            || self.data.project.as_ref().is_none_or(|bound| bound.id != project.id)
        {
            return None;
        }
        let busy = self.ephemeral_busy();
        if is_stopped(project) {
            return Some(
                Button::new("teams-workspace-start")
                    .small()
                    .outline()
                    .flex_shrink_0()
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
        if project.state != "running" && !project.ephemeral {
            return None;
        }
        let id = project.id.clone();
        let name = project_name(project);
        let ephemeral = project.ephemeral;
        let action = if ephemeral { "teams-ephemeral-disband" } else { "teams-workspace-stop" };
        let label = if ephemeral {
            format!("解散 {name}")
        } else {
            language.format(Message::WorkspaceTeamsWorkspaceStop, &[("team", name)])
        };
        let owner = cx.entity().downgrade();
        Some(
            Button::new("teams-workspace-status")
                .small()
                .ghost()
                .flex_shrink_0()
                .icon(IconName::Ellipsis)
                .aria_label(language.format(Message::WorkspaceTeamsWorkspaceStatus, &[("team", name)]))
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
                                .debug_selector(move || action.into())
                        })
                        .on_click(move |_, _, cx| {
                            let Some(panel) = owner.upgrade() else { return };
                            panel.update(cx, |panel, cx| {
                                if panel.online
                                    && panel
                                        .data
                                        .project
                                        .as_ref()
                                        .is_some_and(|p| p.id == id && (p.ephemeral || p.state == "running"))
                                {
                                    if ephemeral {
                                        panel.run_ephemeral(ephemeral::Request::Disband(id.clone()), cx);
                                    } else {
                                        panel.stop_team(cx);
                                    }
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
                .min_w_0()
                .label(label)
                .debug_selector(|| "teams-workspace-approval-strip".into())
                .on_click(cx.listener(|panel, _, window, cx| {
                    if panel.wide_chat {
                        if let Some(project) = &panel.data.project {
                            panel.open_workspace_approvals(project.id.clone(), cx);
                            panel.apply_workspace_focus(window, cx);
                        }
                    } else {
                        panel.open_chat_detail(chat_details::ChatDetailView::Approvals, window, cx);
                    }
                }))
                .into_any_element(),
        )
    }
}
