use super::*;
use gpui::TestAppContext;

#[gpui::test]
fn tray_focus_selects_source_pane_across_tabs_and_clears_zoom(cx: &mut TestAppContext) {
    transfer_tests::initialize_test(cx);
    cx.update(|cx| {
        let (_, workspace) = transfer_tests::open_test_window(cx, 2);
        let panes = workspace
            .read(cx)
            .tabs
            .iter()
            .map(|tab| match tab {
                WorkspaceTab::Terminal { focused, .. } => *focused,
                _ => unreachable!(),
            })
            .collect::<Vec<_>>();
        workspace.update(cx, |workspace, _| {
            workspace.active = 0;
            let WorkspaceTab::Terminal { focused, zoomed, .. } = &mut workspace.tabs[0] else {
                unreachable!();
            };
            *focused = panes[0];
            *zoomed = true;
            let WorkspaceTab::Terminal { focused, zoomed, .. } = &mut workspace.tabs[1] else {
                unreachable!();
            };
            *focused = panes[0];
            *zoomed = true;
        });

        dispatch_shell_events(vec![GpuiShellEvent::TrayFocus(Some(panes[1]))], cx);
        {
            let workspace = workspace.read(cx);
            assert_eq!(workspace.active, 1);
            let WorkspaceTab::Terminal { focused, zoomed, .. } = &workspace.tabs[1] else {
                unreachable!();
            };
            assert_eq!(*focused, panes[1]);
            assert!(!*zoomed);
        }

        // 未知 pane 或裸「显示」不应破坏当前选中。
        dispatch_shell_events(vec![GpuiShellEvent::TrayFocus(Some(u64::MAX))], cx);
        assert_eq!(workspace.read(cx).active, 1);
        dispatch_shell_events(vec![GpuiShellEvent::TrayFocus(None)], cx);
        assert_eq!(workspace.read(cx).active, 1);
    });
}
