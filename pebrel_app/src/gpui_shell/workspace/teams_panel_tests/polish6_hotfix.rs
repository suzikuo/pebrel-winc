//! Hotfix regressions for the member add/adopt dialog picker migration.

use super::*;
use crate::i18n::{Message, UiLanguage};
use crate::teams::NewTeamMember;
use gpui::{Modifiers, TestAppContext, VisualTestContext, px, size};

fn open_member_dialog<'a>(
    cx: &'a mut TestAppContext,
    adopt: bool,
) -> (
    Entity<TeamsPanel>,
    &'a mut VisualTestContext,
    Arc<std::sync::Mutex<Vec<NewTeamMember>>>,
) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = recorded.clone();
    panel.update(window, |panel, _| {
        panel.add_member_fn = Arc::new(move |_, member| {
            sink.lock().unwrap().push(member);
            Ok(())
        });
    });
    panel.update(window, |panel, cx| {
        panel.pane_choices = Some(Box::new(|_| {
            vec![
                ("4".into(), "Pane #4 · first".into()),
                ("9".into(), "Pane #9 · active".into()),
            ]
        }));
        panel.set_context(Some(9), None, None);
        panel.set_active(true, None, cx);
    });
    draw(window);
    let trigger = if adopt { "teams-adopt-pane" } else { "teams-add-member" };
    let button = window.debug_bounds(trigger).expect("member dialog trigger");
    window.simulate_click(button.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-member-dialog").is_some());
    (panel, window, recorded)
}

fn assert_picker_geometry(
    window: &mut VisualTestContext,
    trigger: &'static str,
    field: &'static str,
    popup: &'static str,
) {
    let field_bounds = window.debug_bounds(field).expect(field);
    click_control(window, trigger);
    draw(window);
    let popup_bounds = window.debug_bounds(popup).expect(popup);
    assert!(
        (f32::from(popup_bounds.left()) - f32::from(field_bounds.left())).abs() <= 2.5,
        "{popup} must align with {field}: {popup_bounds:?} vs {field_bounds:?}"
    );
    assert!(
        (f32::from(popup_bounds.size.width) - f32::from(field_bounds.size.width)).abs() <= 3.5,
        "{popup} must match {field} width: {popup_bounds:?} vs {field_bounds:?}"
    );
    window.update(|_, cx| assert_eq!(cx.theme().popover.a, 1.0, "{popup} must stay opaque"));
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds(popup).is_none(), "Escape closes only {popup}");
    assert!(window.debug_bounds("teams-member-dialog").is_some());
}

fn assert_collapsed_triggers_have_no_checks(window: &mut VisualTestContext) {
    for checked in [
        "teams-member-role-picker-checked",
        "teams-member-cli-picker-checked",
        "teams-member-model-picker-checked",
        "teams-member-pane-picker-checked",
    ] {
        assert!(window.debug_bounds(checked).is_none(), "{checked} must not render");
    }
}

const MEMBER_PICKERS: [(&str, &str, &str); 4] = [
    (
        "teams-member-role-picker",
        "teams-member-role-input",
        "teams-member-role-picker-popup",
    ),
    (
        "teams-member-cli-picker",
        "teams-member-cli-input",
        "teams-member-cli-picker-popup",
    ),
    (
        "teams-member-model-picker",
        "teams-member-model-input",
        "teams-member-model-picker-popup",
    ),
    (
        "teams-member-pane-picker",
        "teams-member-pane-input",
        "teams-member-pane-picker-popup",
    ),
];

#[gpui::test]
fn add_member_dialog_pickers_align_stay_opaque_and_backfill_selection(cx: &mut TestAppContext) {
    let (_panel, window, recorded) = open_member_dialog(cx, false);
    assert_collapsed_triggers_have_no_checks(window);
    for (trigger, field, popup) in MEMBER_PICKERS {
        assert_picker_geometry(window, trigger, field, popup);
    }

    // The CLI field title stays the localized field label instead of the selected CLI name.
    let cli_title = UiLanguage::ZhCn.text(Message::WorkspaceTeamsCreateCli);
    assert!(
        window
            .debug_bounds(Box::leak(
                format!("teams-member-cli-input-label-{cli_title}").into_boxed_str()
            ))
            .is_some()
    );
    assert!(window.debug_bounds("teams-member-cli-input-label-qodercli").is_none());

    // Selected checks live in the expanded list only.
    click_control(window, "teams-member-cli-picker");
    draw(window);
    assert!(window.debug_bounds("teams-member-cli-picker-option-qodercli-check").is_some());
    assert!(window.debug_bounds("teams-member-cli-picker-option-pi-check").is_none());
    window.simulate_keystrokes("escape");
    draw(window);
    click_control(window, "teams-member-model-picker");
    draw(window);
    assert!(window.debug_bounds("teams-member-model-picker-option-default-check").is_some());
    window.simulate_keystrokes("escape");
    draw(window);

    // Role picker selection backfills the editable role field.
    let role_value = selectors::roles(UiLanguage::ZhCn)[1].0.clone();
    click_control(window, "teams-member-role-picker");
    draw(window);
    click_control(
        window,
        Box::leak(format!("teams-member-role-picker-option-{role_value}").into_boxed_str()),
    );
    draw(window);
    assert_collapsed_triggers_have_no_checks(window);
    click_control(window, "teams-member-role-picker");
    draw(window);
    assert!(
        window
            .debug_bounds(Box::leak(
                format!("teams-member-role-picker-option-{role_value}-check").into_boxed_str()
            ))
            .is_some()
    );
    window.simulate_keystrokes("escape");
    draw(window);

    // Editing the model and switching CLI resets the model back to default.
    let model_input = window.debug_bounds("teams-member-model-input").expect("model input");
    window.simulate_click(model_input.center(), Modifiers::default());
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("custom-model");
    draw(window);
    click_control(window, "teams-member-cli-picker");
    draw(window);
    click_control(window, "teams-member-cli-picker-option-pi");
    draw(window);
    assert!(
        window
            .debug_bounds(Box::leak(
                format!("teams-member-cli-input-label-{cli_title}").into_boxed_str()
            ))
            .is_some()
    );
    assert!(window.debug_bounds("teams-member-cli-input-label-pi").is_none());
    click_control(window, "teams-member-model-picker");
    draw(window);
    assert!(window.debug_bounds("teams-member-model-picker-option-default-check").is_some());
    window.simulate_keystrokes("escape");
    draw(window);

    // Keyboard Down + Enter selects the next pane option and backfills it.
    click_control(window, "teams-member-pane-picker");
    draw(window);
    assert!(window.debug_bounds("teams-member-pane-picker-option--check").is_some());
    window.simulate_keystrokes("down");
    draw(window);
    window.simulate_keystrokes("enter");
    draw(window);
    assert!(window.debug_bounds("teams-member-pane-picker-popup").is_none());
    assert_collapsed_triggers_have_no_checks(window);
    click_control(window, "teams-member-pane-picker");
    draw(window);
    assert!(window.debug_bounds("teams-member-pane-picker-option-4-check").is_some());
    assert!(window.debug_bounds("teams-member-pane-picker-option-9-check").is_none());
    window.simulate_keystrokes("escape");
    draw(window);

    // Selecting role/pane and switching CLI/model backfills the form values used by confirmation.
    let id_input = window.debug_bounds("teams-member-id-input").expect("member id input");
    window.simulate_click(id_input.center(), Modifiers::default());
    window.simulate_input("dev2");
    draw(window);
    let confirm = window.debug_bounds("teams-add-member-confirm").expect("confirm button");
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-member-dialog").is_none());
    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].role, role_value);
    assert_eq!(recorded[0].pane_id, Some(4));
    assert_eq!(recorded[0].cli, "pi");
    assert_eq!(recorded[0].model, "default");
}

#[gpui::test]
fn adopt_dialog_pickers_align_and_keep_selected_check_inside_the_list(cx: &mut TestAppContext) {
    let (_panel, window, _recorded) = open_member_dialog(cx, true);
    assert_collapsed_triggers_have_no_checks(window);
    for (trigger, field, popup) in MEMBER_PICKERS {
        assert_picker_geometry(window, trigger, field, popup);
    }
    click_control(window, "teams-member-pane-picker");
    draw(window);
    assert!(window.debug_bounds("teams-member-pane-picker-option-9-check").is_some());
    assert!(window.debug_bounds("teams-member-pane-picker-option-4-check").is_none());
    click_control(window, "teams-member-pane-picker-option-4");
    draw(window);
    assert_collapsed_triggers_have_no_checks(window);
    click_control(window, "teams-member-pane-picker");
    draw(window);
    assert!(window.debug_bounds("teams-member-pane-picker-option-4-check").is_some());
    assert!(window.debug_bounds("teams-member-pane-picker-option-9-check").is_none());
    window.simulate_keystrokes("escape");
    draw(window);
    click_control(window, "teams-add-member-cancel");
    draw(window);
    assert!(window.debug_bounds("teams-member-dialog").is_none());
}

#[gpui::test]
fn member_dialog_picker_closes_when_anchor_scrolls_out(cx: &mut TestAppContext) {
    let (_, window) = open(cx);
    window.update(|window, cx| {
        let picker = super::super::selectors::DialogPickerState::new(cx);
        let scroll_bounds = gpui::Bounds::new(gpui::point(px(100.), px(100.)), size(px(300.), px(200.)));
        let offscreen_anchor =
            gpui::Bounds::new(gpui::point(px(120.), px(340.)), size(px(200.), px(32.)));
        picker.set_scroll_bounds(scroll_bounds, window);
        picker.set_field_bounds("teams-member-pane-picker", offscreen_anchor, window);
        picker.toggle(
            "teams-member-pane-picker".into(),
            vec![("4".into(), "Pane #4".into())],
            "4".into(),
            std::rc::Rc::new(|_, _, _| {}),
            std::rc::Rc::new(|value| format!("teams-member-pane-picker-option-{value}")),
            None,
            None,
            window,
            cx,
        );
        assert!(picker.any_open());
        assert!(picker.render_layer(window, cx).is_none());
        assert!(!picker.any_open(), "scrolled-out member dialog picker must auto-close");
    });
}
