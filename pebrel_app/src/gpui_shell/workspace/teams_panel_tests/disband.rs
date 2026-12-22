use super::*;

#[gpui::test]
fn disband_menu_opens_a_modal_with_cancel_focused_and_enter_sends_nothing(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(snapshot());
        panel.disband_fn = disband_seam(disbanded_ok("proj"), calls.clone());
    });
    panel.update(window, |panel, cx| {
        panel.set_context(Some(42), None, None);
        panel.set_active(true, None, cx);
    });
    draw(window);
    open_disband_dialog(window);

    assert!(window.debug_bounds("teams-disband-confirm").is_some());
    assert!(window.debug_bounds("teams-disband-cancel").is_some());
    assert!(window.debug_bounds("teams-disband-input").is_some());
    assert!(window.debug_bounds("teams-disband-delete-bus").is_some());
    let cancel_focus = panel
        .read_with(window, |panel, _| panel.disband_cancel_focus.clone())
        .expect("the dialog stores the cancel focus handle");
    window.update(|window, _| {
        assert!(cancel_focus.is_focused(window), "取消 must own the initial focus")
    });

    window.simulate_keystrokes("enter");
    window.run_until_parked();
    draw(window);
    assert!(calls.lock().unwrap().is_empty(), "Enter must never disband");
    assert!(
        window.debug_bounds("teams-disband-confirm").is_some(),
        "the dialog stays open after Enter"
    );

    window.simulate_keystrokes("escape");
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-disband-confirm").is_none());
    assert!(calls.lock().unwrap().is_empty());
    assert!(window.debug_bounds("teams-control-notice").is_none());
}

#[gpui::test]
fn disband_confirm_requires_the_exact_id_and_sends_the_origin_pane(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(snapshot());
        panel.disband_fn = disband_seam(disbanded_ok("proj"), calls.clone());
    });
    panel.update(window, |panel, cx| {
        panel.set_context(Some(42), None, None);
        panel.set_active(true, None, cx);
    });
    draw(window);

    // A wrong id cannot confirm: the button stays disabled and nothing is sent.
    open_disband_dialog(window);
    type_disband_id(window, "nope");
    let confirm = window.debug_bounds("teams-disband-confirm").unwrap();
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(calls.lock().unwrap().is_empty(), "a mismatching id must not disband");
    assert!(window.debug_bounds("teams-disband-confirm").is_some());

    // The exact id confirms with delete_bus off by default.
    let input = window.debug_bounds("teams-disband-input").unwrap();
    window.simulate_click(input.center(), Modifiers::default());
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("proj");
    draw(window);
    let confirm = window.debug_bounds("teams-disband-confirm").unwrap();
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(*calls.lock().unwrap(), vec![("proj".to_owned(), false, Some(42))]);
    assert!(
        window.debug_bounds("teams-disband-confirm").is_none(),
        "a valid confirm closes the modal"
    );
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert_eq!(
        panel.read_with(window, |panel, _| panel.feedback.as_ref().map(|f| f.kind)),
        Some(FeedbackKind::Success)
    );
}

#[gpui::test]
fn disband_checkbox_opts_into_deleting_the_bus(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(snapshot());
        panel.disband_fn = disband_seam(disbanded_ok("proj"), calls.clone());
    });
    panel.update(window, |panel, cx| {
        panel.set_context(Some(42), None, None);
        panel.set_active(true, None, cx);
    });
    draw(window);
    open_disband_dialog(window);
    assert!(
        panel.read_with(window, |panel, _| panel.disband_cancel_focus.is_some()),
        "the dialog is open"
    );
    let checkbox = window.debug_bounds("teams-disband-delete-bus").expect("delete bus checkbox");
    window.simulate_click(checkbox.center(), Modifiers::default());
    draw(window);
    type_disband_id(window, "proj");
    let confirm = window.debug_bounds("teams-disband-confirm").unwrap();
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(*calls.lock().unwrap(), vec![("proj".to_owned(), true, Some(42))]);
}

#[gpui::test]
fn partial_disband_keeps_the_team_and_reports_close_errors(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let partial = DisbandResult {
        ok: false,
        partial: true,
        close_errors: vec![DisbandPaneError {
            pane_id: 42,
            error: "window gone".to_owned(),
        }],
        ..DisbandResult::default()
    };
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(snapshot());
        panel.disband_fn = disband_seam(partial, calls.clone());
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    open_disband_dialog(window);
    type_disband_id(window, "proj");
    let confirm = window.debug_bounds("teams-disband-confirm").unwrap();
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);

    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert_eq!(
        panel.read_with(window, |panel, _| panel.feedback.as_ref().map(|f| f.kind)),
        Some(FeedbackKind::Error)
    );
    assert!(
        window.debug_bounds("teams-current-project").is_some(),
        "a partial disband keeps the team registered"
    );
}
