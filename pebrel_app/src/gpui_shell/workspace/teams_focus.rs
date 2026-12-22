//! Routes Teams pane IDs to the existing workspace focus path.

use super::*;
use crate::display::side_panel::PanelView;

impl NebulaWorkspace {
    /// The Teams panel only knows hub pane ids. Resolve the view entity through
    /// `locate_pane`, then reuse the private focus path after activating its tab.
    pub(super) fn focus_team_member(
        &mut self,
        pane_id: i64,
        window_id: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(pane_id) = u64::try_from(pane_id) else { return };
        if let Some(window_id) = window_id {
            if u64::try_from(window_id).ok() != Some(self.runtime_window_id) {
                return;
            }
        }
        let entity_id = self.tabs.iter().find_map(|tab| match tab {
            WorkspaceTab::Terminal { panes, .. } => panes
                .iter()
                .find(|pane| pane.id == pane_id)
                .map(|pane| pane.view.entity_id()),
            _ => None,
        });
        let Some((tab_ix, pane_id)) = entity_id.and_then(|id| self.locate_pane(id)) else {
            return;
        };
        self.activate_tab(tab_ix, window, cx);
        self.focus_pane(tab_ix, pane_id, window, cx);
    }

    pub(super) fn toggle_tree(&mut self, view: PanelView, cx: &mut Context<Self>) {
        self.toggle_side_panel(view, cx);
    }
}
