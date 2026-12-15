use super::*;

#[gpui::test]
fn more_menu_offers_task_board_without_web_console(cx: &mut TestAppContext) {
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

    assert!(window.debug_bounds("teams-menu-open-board").is_some());
    assert!(window.debug_bounds("teams-menu-open-console").is_none());
}
