//! One workspace-owned sidebar for files, VCS and Teams.
//! Content views own their data; this module owns selection, geometry and gestures.

use super::*;
use crate::display::side_panel::PanelView;
use crate::gpui_shell::widgets::toolbar_button;
use crate::i18n::Message;

#[cfg(all(test, feature = "gpui-test-support"))]
#[path = "details_panel_tests.rs"]
mod tests;

const DEFAULT_WIDTH: f32 = 320.0;
const MIN_WIDTH: f32 = 240.0;
const MAX_WIDTH: f32 = 560.0;
const RESIZE_HIT_WIDTH: f32 = 8.0;
const HEADER_CONTROL_SIZE: f32 = 32.0;

/// Header tab indexes for the drawer surfaces.
const TAB_FILES: u8 = 0;
const TAB_GIT: u8 = 1;
const TAB_TEAMS: u8 = 2;

pub(super) struct DetailsPanelState {
    width: f32,
    closing_width: Option<f32>,
    resize: Option<super::sidebar_resize::ResizeDrag>,
    tab: Option<u8>,
    previous_tab: Option<u8>,
    transition: u64,
    pub(super) teams_open: bool,
    pub(super) teams: Option<Entity<super::teams_panel::TeamsPanel>>,
    teams_subscription: Option<Subscription>,
    teams_chat_subscription: Option<Subscription>,
    teams_tab_subscription: Option<Subscription>,
    teams_board_subscription: Option<Subscription>,
    teams_document_subscription: Option<Subscription>,
    /// Last terminal pane the user had focused. The Teams drawer keeps polling
    /// while Settings is open, and starting a team must still bind the
    /// coordinator to that terminal instead of guessing or spawning a Tab.
    last_terminal_cwd: Option<std::path::PathBuf>,
    last_terminal_group: Option<String>,
    pub(super) last_terminal_pane: Option<i64>,
    last_terminal_instance: Option<gpui::EntityId>,
}

impl Default for DetailsPanelState {
    fn default() -> Self {
        Self {
            width: DEFAULT_WIDTH,
            closing_width: None,
            resize: None,
            tab: None,
            previous_tab: None,
            transition: 0,
            teams_open: false,
            teams: None,
            teams_subscription: None,
            teams_chat_subscription: None,
            teams_tab_subscription: None,
            teams_board_subscription: None,
            teams_document_subscription: None,
            last_terminal_cwd: None,
            last_terminal_group: None,
            last_terminal_pane: None,
            last_terminal_instance: None,
        }
    }
}

fn panel_width(preferred: f32, available: f32) -> f32 {
    // Preserve a useful sidebar/terminal area in narrow windows. Do not change
    // the preferred width when the window temporarily gets smaller.
    let maximum = (available * 0.46).clamp(160.0, MAX_WIDTH);
    preferred.clamp(MIN_WIDTH.min(maximum), maximum)
}

impl NebulaWorkspace {
    pub(super) fn toggle_side_panel(
        &mut self,
        view: crate::display::side_panel::PanelView,
        cx: &mut Context<Self>,
    ) {
        self.side_panel_anim_armed = !tab_reveal_instant(cx);
        self.side_panel.toggle(view);
        self.file_tree_menu = None;
        if !self.side_panel.open {
            self.deactivate_teams_panel(cx);
            cx.notify();
            return;
        }

        self.sync_side_panel_to_active(true, cx);

        // The shared model builds snapshots on a worker and exposes a cheap,
        // throttled `sync`. GPUI polls only while the drawer is open; it does
        // not move filesystem business logic into the render function.
        if !self.side_panel_polling {
            self.side_panel_polling = true;
            let executor = cx.background_executor().clone();
            cx.spawn(async move |this, cx| {
                loop {
                    executor.timer(Duration::from_millis(100)).await;
                    let keep_polling = this
                        .update(cx, |workspace, cx| {
                            if !workspace.side_panel.open {
                                workspace.side_panel_polling = false;
                                return false;
                            }
                            if workspace.sync_side_panel_to_active(false, cx) {
                                cx.notify();
                            }
                            true
                        })
                        .unwrap_or(false);
                    if !keep_polling {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn render_right_sidebar_button(
        &self,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let visible = self.side_panel.open;
        toolbar_button("toggle-right-sidebar", IconName::PanelRight, disabled)
            .debug_selector(|| "toggle-right-sidebar".to_owned())
            .selected(visible)
            .when(visible, |button| button.bg(cx.theme().secondary))
            .tooltip(crate::gpui_shell::config::ui_language(cx).text(Message::EditorRightSidebar))
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_side_panel(this.side_panel.view, cx);
            }))
    }

    fn select_teams_section(&mut self, cx: &mut Context<Self>) {
        if !self.side_panel.open {
            self.toggle_side_panel(self.side_panel.view, cx);
        }
        self.details_panel.teams_open = true;
        self.file_tree_menu = None;
        cx.notify();
    }

    fn deactivate_teams_panel(&mut self, cx: &mut Context<Self>) {
        if self.chat_in_main() {
            return;
        }
        if let Some(panel) = &self.details_panel.teams {
            panel.update(cx, |panel, cx| {
                panel.wide_chat = false;
                panel.set_active(false, None, cx);
            });
        }
    }

    fn team_pane_choices(&self, cx: &App) -> Vec<(String, String)> {
        let language = crate::gpui_shell::config::ui_language(cx);
        let mut choices = Vec::new();
        for (ix, tab) in self.tabs.iter().enumerate() {
            let WorkspaceTab::Terminal { panes, .. } = tab else { continue };
            let title = self.tab_title(ix, cx);
            for pane in panes {
                if pane.view.read(cx).has_live_session() {
                    let id = pane.id.to_string();
                    let label = language.format(
                        Message::WorkspaceTeamsPaneChoice,
                        &[("id", &id), ("title", title.as_ref())],
                    );
                    choices.push((id, label));
                }
            }
        }
        choices
    }

    fn ensure_teams_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<super::teams_panel::TeamsPanel> {
        if let Some(panel) = &self.details_panel.teams {
            return panel.clone();
        }
        let workspace = cx.entity().downgrade();
        let panel = cx.new(|cx| {
            let mut panel = super::teams_panel::TeamsPanel::new(cx);
            panel.set_ephemeral_window(self.runtime_window_id);
            panel.pane_choices = Some(Box::new(move |cx| {
                workspace
                    .upgrade()
                    .map(|entity| entity.read(cx).team_pane_choices(cx))
                    .unwrap_or_default()
            }));
            panel
        });
        self.details_panel.teams_subscription = Some(cx.subscribe_in(
            &panel,
            window,
            |this,
             _: &Entity<super::teams_panel::TeamsPanel>,
             event: &super::teams_panel::FocusPaneRequested,
             window,
             cx| {
                this.focus_team_member(event.pane_id, event.window_id, window, cx);
            },
        ));
        self.details_panel.teams_chat_subscription = Some(cx.subscribe_in(
            &panel,
            window,
            |workspace, _, _: &super::teams_panel::OpenChatTabRequested, window, cx| {
                workspace.open_chat_tab(window, cx);
            },
        ));
        // "Start Hub" no longer spawns a process: the workspace opens a
        // background terminal tab that owns the hub and shows its log.
        self.details_panel.teams_tab_subscription = Some(cx.subscribe_in(
            &panel,
            window,
            |this,
             panel: &Entity<super::teams_panel::TeamsPanel>,
             _: &super::teams_panel::OpenHubTabRequested,
             window,
             cx| {
                if let Err(message) = this.open_hub_terminal_tab(window, cx) {
                    // Deferred: the panel is mid-update while it emits, so a
                    // direct update here would re-borrow it.
                    let panel = panel.clone();
                    cx.defer(move |cx| {
                        panel.update(cx, |panel, cx| panel.hub_tab_failed(message, cx));
                    });
                }
            },
        ));
        // "Open task board" opens a foreground terminal tab running the board.
        self.details_panel.teams_board_subscription = Some(cx.subscribe_in(
            &panel,
            window,
            |this,
             _: &Entity<super::teams_panel::TeamsPanel>,
             event: &super::teams_panel::OpenBoardTabRequested,
             window,
             cx| {
                let _ = this.open_board_terminal_tab(
                    event.launch.clone(),
                    event.name.clone(),
                    window,
                    cx,
                );
            },
        ));
        // Briefs, reports and team.json open with the system default app;
        // the workspace owns the routing and the panel only names the path.
        self.details_panel.teams_document_subscription = Some(cx.subscribe_in(
            &panel,
            window,
            |_this,
             _: &Entity<super::teams_panel::TeamsPanel>,
             event: &super::teams_panel::OpenDocumentRequested,
             _window,
             _cx| {
                open_in_file_manager(&event.path);
            },
        ));
        self.details_panel.teams = Some(panel.clone());
        panel
    }

    pub(super) fn open_chat_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tabs.iter().position(|tab| matches!(tab, WorkspaceTab::Chat)) {
            self.activate_tab(index, window, cx);
        } else {
            self.leave_settings(window, cx);
            self.insert_new_tab(WorkspaceTab::Chat);
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    pub(super) fn chat_in_main(&self) -> bool {
        !self.settings_open && matches!(self.tabs.get(self.active), Some(WorkspaceTab::Chat))
    }

    // One panel, one polling lifetime. Keep the last terminal context while chatting.
    pub(super) fn sync_teams_activity(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember_teams_terminal(cx);
        self.sync_teams_context(open, window, cx);
    }

    pub(super) fn remember_teams_terminal(&mut self, cx: &App) {
        let Some(pane) = self.active_pane_id() else { return };
        let Some(view) = self.tabs.get(self.active).and_then(WorkspaceTab::focused_view) else {
            return;
        };
        self.details_panel.last_terminal_instance = Some(view.entity_id());
        self.details_panel.last_terminal_cwd = self.active_teams_cwd(cx);
        self.details_panel.last_terminal_group = self.active_tab_group_name();
        self.details_panel.last_terminal_pane = Some(pane);
    }

    fn sync_teams_context(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let wide = self.chat_in_main();
        if !wide && (!open || !self.details_panel.teams_open) {
            self.deactivate_teams_panel(cx);
            return;
        }
        let panel = self.ensure_teams_panel(window, cx);
        panel.update(cx, |panel, cx| {
            if panel.wide_chat != wide {
                panel.wide_chat = wide;
                panel.pending_chat_bottom = true;
                cx.notify();
            }
            let details = &self.details_panel;
            panel.set_context(
                details.last_terminal_pane,
                details.last_terminal_instance,
                details.last_terminal_group.clone(),
            );
            panel.set_active(true, details.last_terminal_cwd.clone(), cx);
        });
    }

    fn details_tab(&self, _cx: &App) -> u8 {
        if self.details_panel.teams_open {
            return TAB_TEAMS;
        }
        if self.side_panel.view == PanelView::Files { TAB_FILES } else { TAB_GIT }
    }

    fn render_details_header(
        &self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let vcs_name = match self.side_panel.vcs() {
            Some(crate::display::side_panel::VcsKind::Svn)
            | Some(crate::display::side_panel::VcsKind::SvnRepository) => "SVN",
            _ => "Git",
        };
        let mut tabs = Vec::new();
        tabs.push((
            TAB_FILES,
            "side-panel-files",
            language.text(Message::CommonFiles),
            IconName::FolderClosed,
        ));
        tabs.push((TAB_GIT, "side-panel-git", vcs_name, IconName::Github));
        tabs.push((
            TAB_TEAMS,
            "side-panel-teams",
            language.text(Message::WorkspaceTeamsTab),
            IconName::Bot,
        ));
        let label_limit =
            (width - 16.0 - tabs.len() as f32 * HEADER_CONTROL_SIZE - tabs.len() as f32 * 2.0)
                .max(0.0);
        let selected = self.details_tab(cx);
        let previous = self.details_panel.previous_tab;
        let serial = self.details_panel.transition;
        let background = cx.theme().secondary;
        let mut header = h_flex()
            .id("workspace-details-header")
            .debug_selector(|| "workspace-details-header".to_owned())
            .h(px(48.0))
            .w_full()
            .flex_shrink_0()
            .px(px(8.0))
            .gap(px(2.0));
        for (index, id, label, icon) in tabs {
            let measured = window.text_system().shape_line(
                label.into(),
                px(13.0),
                &[window.text_style().to_run(label.len())],
                None,
            );
            let extra = (f32::from(measured.width) + 10.0).min(label_limit);
            let from = if previous == Some(index) { 1.0 } else { 0.0 };
            let to = if selected == index { 1.0 } else { 0.0 };
            let tooltip = label;
            let label = div()
                .flex_shrink_0()
                .overflow_hidden()
                .text_size(px(13.0))
                .child(div().w(px(extra)).pr(px(8.0)).truncate().child(label))
                .with_animation(
                    (id, serial),
                    Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                    move |label, t| {
                        label
                            .w(px(extra * (from + (to - from) * t)))
                            .opacity(from + (to - from) * t)
                    },
                );
            let button = Button::new(id)
                .ghost()
                .h(px(HEADER_CONTROL_SIZE))
                .min_w(px(HEADER_CONTROL_SIZE))
                .px_0()
                .flex_shrink_0()
                .overflow_hidden()
                .tooltip(tooltip)
                .selected(selected == index)
                .debug_selector(move || id.to_owned())
                .child(
                    h_flex()
                        .gap_0()
                        .child(
                            div()
                                .w(px(HEADER_CONTROL_SIZE))
                                .h(px(HEADER_CONTROL_SIZE))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(Icon::new(icon).size(px(16.0))),
                        )
                        .child(label),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    if view.side_panel.open && view.details_tab(cx) == index {
                        view.toggle_side_panel(view.side_panel.view, cx);
                        return;
                    }
                    match index {
                        TAB_TEAMS => view.select_teams_section(cx),
                        _ => {
                            view.details_panel.teams_open = false;
                            view.select_side_panel_view(
                                if index == TAB_FILES { PanelView::Files } else { PanelView::Git },
                                cx,
                            );
                        },
                    }
                }))
                .with_animation(
                    (id, serial),
                    Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                    move |button, t| {
                        let progress = from + (to - from) * t;
                        button
                            .w(px(HEADER_CONTROL_SIZE + extra * progress))
                            .bg(background.opacity(progress))
                    },
                );
            header = header.child(button);
        }
        header.child(div().flex_1()).into_any_element()
    }

    pub(super) fn render_side_panel_slot(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let instant = tab_reveal_instant(cx);
        if instant {
            // 切换偏好时面板可能已经关闭，旧动画标志不得保留布局占位。
            self.side_panel_anim_armed = false;
        }
        if (self.chat_in_main() && self.details_panel.teams_open)
            || (!self.side_panel_anim_armed && !self.side_panel.open)
        {
            return div().into_any_element();
        }
        let active = self.details_tab(cx);
        if self.details_panel.tab != Some(active) {
            self.details_panel.previous_tab = self.details_panel.tab;
            self.details_panel.tab = Some(active);
            self.details_panel.transition = self.details_panel.transition.wrapping_add(1);
        }
        let open = self.side_panel.open;

        if open {
            self.details_panel.closing_width = None;
        }
        let width = if !open && self.details_panel.closing_width.is_some() {
            self.details_panel.closing_width.unwrap()
        } else if self.details_panel.resize.is_some() {
            self.details_panel.width
        } else {
            panel_width(self.details_panel.width, f32::from(window.viewport_size().width))
        };
        let remote = open && self.route_remote_browser(window, cx);
        let teams_open = self.details_panel.teams_open;
        let panel = if teams_open {
            self.details_panel
                .teams
                .as_ref()
                .map(|panel| panel.clone().into_any_element())
                .unwrap_or_else(|| div().into_any_element())
        } else {
            match self.side_panel.view {
                PanelView::Files if remote => self.render_remote_files(cx),
                PanelView::Files => self.render_file_tree(cx),
                PanelView::Git => self.render_git_tree(window, cx),
            }
        };
        let band = v_flex()
            .relative()
            .w(px(width))
            .h_full()
            .pb(px(if remote && matches!(self.side_panel.view, PanelView::Files) {
                0.0
            } else {
                crate::gpui_shell::theme::PaneCardStyle::current(cx).margin.bottom
            }))
            .child(self.render_details_header(width, window, cx))
            .child(div().flex_1().min_h_0().w_full().child(panel).with_animation(
                ("details-content", self.details_panel.transition),
                Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                |content, t| content.opacity(t),
            ));
        // Instant: both 240 ms translations are dropped and the band rests at
        // its final width, so the panel appears in place instead of sliding.
        let band: gpui::AnyElement = if instant {
            band.into_any_element()
        } else {
            band.with_animation(
                ("side-panel-push", open as usize),
                Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint()),
                move |band, t| band.left(px(width * if open { 1.0 - t } else { t })),
            )
            .into_any_element()
        };
        // L0: with a translucent shell surface, keep the drawer readable with a
        // 0.82 background scrim painted under the content.
        let surface_scrim = (crate::gpui_shell::wallpaper::card_surface_opacity(cx) < 0.999)
            .then(|| cx.theme().background.opacity(0.82));
        let slot = div()
            .id("workspace-details-slot")
            .debug_selector(|| "workspace-details-slot".to_owned())
            .relative()
            .h_full()
            .flex_shrink_0()
            .child(
                div()
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .bg(cx.theme().background)
                    .when_some(surface_scrim, |slot, scrim| {
                        slot.child(div().absolute().top_0().left_0().size_full().bg(scrim))
                    })
                    .child(band),
            );
        if instant {
            slot.w(px(width)).into_any_element()
        } else {
            slot.with_animation(
                ("side-panel-slide", open as usize),
                Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint()),
                move |slot, t| slot.w(px(width * if open { t } else { 1.0 - t })),
            )
            .into_any_element()
        }
    }

    pub(super) fn render_details_panel_resize_handle(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if !self.side_panel.open
            || self.settings_open
            || (self.chat_in_main() && self.details_panel.teams_open)
        {
            return None;
        }
        let width = if self.details_panel.resize.is_some() {
            self.details_panel.width
        } else {
            panel_width(self.details_panel.width, f32::from(window.viewport_size().width))
        };
        Some(
            div()
                .id("workspace-details-resize")
                .debug_selector(|| "workspace-details-resize".to_owned())
                .absolute()
                .top_0()
                .bottom_0()
                .right(px(width - RESIZE_HIT_WIDTH * 0.5))
                .w(px(RESIZE_HIT_WIDTH))
                .occlude()
                .cursor_col_resize()
                .group("details-divider")
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(RESIZE_HIT_WIDTH * 0.5 - 1.0))
                        .w(px(1.0))
                        .bg(cx.theme().border)
                        .group_hover("details-divider", |line| line.bg(cx.theme().ring))
                        .when(self.details_panel.resize.is_some(), |line| line.bg(cx.theme().ring)),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                        gpui_component::GlobalState::suppress_text_selection(cx);
                        this.details_panel.resize = Some(super::sidebar_resize::ResizeDrag::new(
                            f32::from(event.position.x),
                            width,
                        ));
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .into_any_element(),
        )
    }

    pub(super) fn details_panel_resizing(&self) -> bool {
        self.details_panel.resize.is_some()
    }

    pub(super) fn update_details_panel_resize(
        &mut self,
        event: &gpui::MouseMoveEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = &mut self.details_panel.resize else { return };
        if !window.is_window_active() {
            self.cancel_details_panel_resize(cx);
            return;
        }
        // Non-client moves can omit button state while capture is still active.
        // Only MouseUp commits the drag; Escape or window deactivation cancels it.
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let maximum = panel_width(MAX_WIDTH, f32::from(window.viewport_size().width));
        let minimum = MIN_WIDTH.min(maximum);
        let raw = drag.start_width + drag.start_x - f32::from(event.position.x);
        self.details_panel.width = drag.width(raw, minimum, maximum);
        cx.notify();
    }

    pub(super) fn finish_details_panel_resize(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.details_panel.resize.take() else { return false };
        if drag.close {
            self.details_panel.closing_width = Some(self.details_panel.width);
        }
        self.details_panel.width = if drag.close { drag.start_width } else { drag.open_width };
        if drag.close {
            self.toggle_side_panel(self.side_panel.view, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn cancel_details_panel_resize(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.details_panel.resize.take() else { return false };
        self.details_panel.width = drag.start_width;
        cx.notify();
        true
    }

    pub(super) fn render_details_panel_resize_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        self.details_panel.resize.map(|drag| {
            div()
                .id("workspace-details-resize-overlay")
                .absolute()
                .inset_0()
                .occlude()
                .cursor_col_resize()
                .on_mouse_move(cx.listener(|this, event, window, cx| {
                    this.update_details_panel_resize(event, window, cx);
                    cx.stop_propagation();
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.finish_details_panel_resize(cx);
                        cx.stop_propagation();
                    }),
                )
                .when(drag.close, |overlay| {
                    overlay.child(super::sidebar_resize::collapse_hint(
                        false,
                        self.details_panel.width,
                        cx,
                    ))
                })
                .into_any_element()
        })
    }
}
