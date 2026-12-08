//! Team-owned terminal tabs: the background "orch-hub" gateway tab and the
//! foreground task-board tab.
//!
//! Both are owned by Pebrel's PTYs instead of detached child processes: no
//! external console appears and the output stays readable inside a tab. The hub
//! is inserted without stealing focus; the board opens active because the user
//! asked to look at it.

use super::*;

const HUB_TAB_NAME: &str = "orch-hub";

impl NebulaWorkspace {
    /// Open the hub tab from the Teams panel. Returns the new pane id, or the
    /// reason the launch identity could not be resolved.
    pub(super) fn open_hub_terminal_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<u64, String> {
        let launch = crate::teams::hub_tab_launch(crate::teams::default_home().as_deref())?;
        Ok(self.insert_hub_tab(launch, window, cx))
    }

    /// Insert `launch` as a background terminal tab named `orch-hub`.
    /// Intentionally no `activate_tab`/`reveal_active_tab`/`focus_active`: the
    /// new tab must not steal focus from the user's current one.
    pub(super) fn insert_hub_tab(
        &mut self,
        launch_session: crate::session::LaunchSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.insert_command_tab(launch_session, HUB_TAB_NAME.to_owned(), false, window, cx)
    }

    /// Open the project's TUI task board in a foreground tab.
    pub(super) fn open_board_terminal_tab(
        &mut self,
        launch: crate::session::LaunchSession,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.insert_command_tab(launch, name, true, window, cx)
    }

    /// Insert `launch_session` as one terminal tab with `custom_name`. When
    /// `activate` is set the new tab is selected and revealed; otherwise it
    /// stays in the background so the user keeps their current tab.
    fn insert_command_tab(
        &mut self,
        launch_session: crate::session::LaunchSession,
        custom_name: String,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let shell_tag = Self::launch_shell_tag(&launch_session);
        let grid = self.inherited_grid(cx);
        let launch = Self::terminal_launch_from_session(&launch_session, None);
        let pane = self.new_pane(grid, launch, None, window, cx);
        let focused = pane.id;
        let tab = WorkspaceTab::Terminal {
            tree: SplitTree::leaf(pane.id),
            panes: vec![pane],
            focused,
            zoomed: false,
            broadcast: false,
        };
        let position = pebrel_settings::RuntimeSettings::load().new_tab_position;
        let at = new_tab_insert_index(position, self.active, self.tabs.len());
        self.insert_tab_at(
            at,
            tab,
            TabMeta {
                custom_name: Some(custom_name),
                shell_tag,
                launch: Some(launch_session),
                ..TabMeta::default()
            },
        );
        if activate {
            self.active = at;
            self.reveal_active_tab();
        }
        cx.notify();
        focused
    }
}
