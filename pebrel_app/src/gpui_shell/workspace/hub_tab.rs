//! "Start Hub" opens a background terminal tab that runs the orch gateway.
//!
//! The hub is owned by Pebrel's PTY instead of a detached child process: no
//! external console appears, the log is readable in the tab, and closing the
//! tab (or Pebrel) ends the hub. The tab is inserted without touching
//! `active`/focus so the user keeps working in the current tab.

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
                custom_name: Some(HUB_TAB_NAME.to_owned()),
                shell_tag,
                launch: Some(launch_session),
                ..TabMeta::default()
            },
        );
        cx.notify();
        focused
    }
}
