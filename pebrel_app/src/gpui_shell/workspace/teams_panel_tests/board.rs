//! Beyond the console shortcut, the overflow menu offers the TUI task board,
//! sitting directly above the "Open Web console" entry.

use super::*;

#[gpui::test]
fn more_menu_offers_open_task_board_above_the_web_console(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    assert!(
        window.debug_bounds("teams-menu-open-board").is_none(),
        "the menu is closed until the overflow button is clicked"
    );
    let more = window.debug_bounds("teams-more-menu").unwrap();
    window.simulate_click(more.center(), Modifiers::default());
    draw(window);

    let board = window.debug_bounds("teams-menu-open-board").expect("open task board item");
    let console = window.debug_bounds("teams-menu-open-console").expect("web console item");
    assert!(
        board.origin.y < console.origin.y,
        "the task board sits directly above the web console"
    );
}
