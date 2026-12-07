//! Teams 面板到工作区焦点与侧栏切换的接线。面板只认 hub 的 pane id，
//! 这里反查到视图实体后复用私有焦点路径；文件/Git 标签的 teams 短路也
//! 收敛到同一 `toggle_tree`。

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

    /// Files/Git 标签的公共切换逻辑：Teams 打开时先关闭并选中目标面板；
    /// 文档区打开时清 section 并选中目标面板；否则走普通侧栏切换。
    pub(super) fn toggle_tree(&mut self, view: PanelView, cx: &mut Context<Self>) {
        if self.details_panel.teams_open {
            self.details_panel.teams_open = false;
            self.details_panel.section = None;
            self.select_side_panel_view(view, cx);
            return;
        }
        if self.active_document_section(cx).is_some() {
            self.details_panel.section = None;
            self.select_side_panel_view(view, cx);
            return;
        }
        self.details_panel.section = None;
        self.toggle_side_panel(view, cx);
    }
}
