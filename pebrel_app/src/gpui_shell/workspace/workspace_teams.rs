//! Teams chat tab ownership, window actions and shared polling lifecycle.

use super::*;
use crate::i18n::Message;

#[derive(Default)]
pub(super) struct WorkspaceTeams {
    pub(super) parked: Option<Entity<teams_panel::TeamsPanel>>,
    focus: Option<Subscription>,
    hub: Option<Subscription>,
    board: Option<Subscription>,
    document: Option<Subscription>,
    last_terminal: Option<gpui::WeakEntity<TerminalView>>,
    resolve_task: Option<gpui::Task<()>>,
}

impl NebulaWorkspace {
    pub(super) fn teams_panel(&self) -> Option<&Entity<teams_panel::TeamsPanel>> {
        self.tabs
            .iter()
            .find_map(|tab| match tab {
                WorkspaceTab::Chat { panel } => Some(panel),
                _ => None,
            })
            .or(self.workspace_teams.parked.as_ref())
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

    pub(super) fn ensure_teams_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<super::teams_panel::TeamsPanel> {
        if let Some(panel) = self.teams_panel() {
            return panel.clone();
        }
        let workspace = cx.entity().downgrade();
        let panel = cx.new(|cx| {
            let mut panel = super::teams_panel::TeamsPanel::new(cx);
            panel.wide_chat = true;
            #[cfg(test)]
            {
                panel.fetch = Arc::new(|_| Default::default());
            }
            panel.set_ephemeral_window(self.runtime_window_id);
            panel.pane_choices = Some(Box::new(move |cx| {
                workspace
                    .upgrade()
                    .map(|entity| entity.read(cx).team_pane_choices(cx))
                    .unwrap_or_default()
            }));
            panel
        });
        self.workspace_teams.focus = Some(cx.subscribe_in(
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
        // "Start Hub" no longer spawns a process: the workspace opens a
        // background terminal tab that owns the hub and shows its log.
        self.workspace_teams.hub = Some(cx.subscribe_in(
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
        self.workspace_teams.board = Some(cx.subscribe_in(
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
        self.workspace_teams.document = Some(cx.subscribe_in(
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
        let mut approvals = Vec::new();
        cx.observe(&panel, move |_, panel, cx| {
            let next = panel.read(cx).workspace_approvals();
            if next != approvals.as_slice() {
                approvals = next.to_vec();
                cx.notify();
            }
        })
        .detach();
        self.workspace_teams.parked = Some(panel.clone());
        panel
    }

    pub(super) fn open_chat_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.side_panel_anim_armed = false;
        if let Some(index) =
            self.tabs.iter().position(|tab| matches!(tab, WorkspaceTab::Chat { .. }))
        {
            self.activate_tab(index, window, cx);
        } else {
            self.leave_settings(window, cx);
            let panel = self.ensure_teams_panel(window, cx);
            self.workspace_teams.parked = None;
            self.insert_new_tab(WorkspaceTab::Chat { panel });
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    pub(super) fn chat_in_main(&self) -> bool {
        !self.settings_open && matches!(self.tabs.get(self.active), Some(WorkspaceTab::Chat { .. }))
    }

    pub(super) fn sync_teams_activity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_teams_terminal();
        let terminal = self.workspace_teams.last_terminal.as_ref().and_then(|view| view.upgrade());
        let context = terminal
            .as_ref()
            .and_then(|view| {
                let (tab, pane) = self.locate_pane(view.entity_id())?;
                Some((
                    i64::try_from(pane).ok(),
                    terminal_teams_cwd(view.read(cx)),
                    self.tab_group_name(tab),
                ))
            })
            .unwrap_or_default();
        let panel = self.ensure_teams_panel(window, cx);
        if panel.read(cx).workspace_context_is_current(&context) {
            return;
        }
        panel.update(cx, |panel, cx| panel.activate_workspace_chat(context, cx));
    }

    pub(super) fn remember_teams_terminal(&mut self) {
        if let Some(view) = self.tabs.get(self.active).and_then(WorkspaceTab::focused_view) {
            self.workspace_teams.last_terminal = Some(view.downgrade());
        }
    }

    pub(super) fn open_terminal_team(
        &mut self,
        origin: gpui::EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((tab, pane)) = self.locate_pane(origin) else { return };
        let WorkspaceTab::Terminal { panes, .. } = &self.tabs[tab] else { return };
        let Some(terminal) = panes.iter().find(|candidate| candidate.id == pane) else { return };
        let terminal = terminal.view.clone();
        let cwd = terminal_teams_cwd(terminal.read(cx));
        let query = teams_panel::TeamsFetchQuery {
            cwd: cwd.clone(),
            pane_id: i64::try_from(pane).ok(),
            pane_instance: Some(origin),
            group: self.tab_group_name(tab),
            resolve: true,
            ..Default::default()
        };
        let panel = self.ensure_teams_panel(window, cx);
        let fetch = panel.read(cx).fetch.clone();
        let active = self
            .tabs
            .get(self.active)
            .and_then(WorkspaceTab::focused_view)
            .map(|view| view.entity_id());
        let request = cx.background_executor().spawn(async move { fetch(query) });
        self.workspace_teams.resolve_task = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = request.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.workspace_teams.resolve_task = None;
                let focused = this
                    .tabs
                    .get(this.active)
                    .and_then(WorkspaceTab::focused_view)
                    .map(|view| view.entity_id());
                if focused != active
                    || this.locate_pane(origin).is_none()
                    || terminal_teams_cwd(terminal.read(cx)) != cwd
                {
                    return;
                }
                this.open_chat_tab(window, cx);
                panel.update(cx, |panel, cx| panel.show_terminal_route(outcome, cx));
            });
        }));
    }

    pub(super) fn render_teams_toolbar(&self, cx: &mut Context<Self>) -> gpui::Div {
        let language = crate::gpui_shell::config::ui_language(cx);
        let panel = self.teams_panel().map(|panel| panel.read(cx));
        let mut control = h_flex().flex_shrink_0().child(
            Button::new("workspace-teams")
                .small()
                .ghost()
                .label("Teams")
                .selected(self.chat_in_main())
                .tooltip(language.text(Message::WorkspaceTeamsWorkspaceTooltip))
                .debug_selector(|| "workspace-teams".to_owned())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.workspace_teams.resolve_task = None;
                    this.open_chat_tab(window, cx);
                })),
        );
        if let Some((panel, approval)) =
            panel.and_then(|panel| Some((panel, panel.next_workspace_approval()?)))
        {
            let id = approval.project_id.clone();
            let team = if approval.project_name.is_empty() { &id } else { &approval.project_name };
            let count = panel.workspace_approvals().len().to_string();
            let label = language.format(
                Message::WorkspaceTeamsWorkspaceApprovals,
                &[("count", &count), ("team", team)],
            );
            control = control.child(
                Button::new("workspace-teams-approvals")
                    .small()
                    .ghost()
                    .label(format!("· {count}"))
                    .aria_label(label.clone())
                    .tooltip(label)
                    .debug_selector(|| "workspace-teams-approvals".to_owned())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.workspace_teams.resolve_task = None;
                        this.open_chat_tab(window, cx);
                        if let Some(panel) = this.teams_panel() {
                            panel.update(cx, |panel, cx| {
                                panel.open_workspace_approvals(id.clone(), cx)
                            });
                        }
                    })),
            );
        }
        control
    }
}

fn terminal_teams_cwd(view: &TerminalView) -> Option<std::path::PathBuf> {
    if view.ssh_destination.is_some() {
        return None;
    }
    if let (Some(distro), Some(guest)) =
        (view.wsl_distro(), crate::shell_detect::wsl_guest_cwd(&view.cwd))
    {
        return Some(teams_panel::terminal_wsl_path(distro, guest));
    }
    let cwd = std::path::Path::new(view.cwd.trim());
    cwd.is_absolute().then(|| cwd.to_path_buf())
}
