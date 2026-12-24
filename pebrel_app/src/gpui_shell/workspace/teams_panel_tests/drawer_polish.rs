//! Regression tests for the five-image drawer/modal/selector polish:
//! equal-width member capsules, two-click non-participant editing, single team
//! management menu, approver zero pending requests, anchored dialog pickers
//! (alignment, upward flip, Escape single-layer close), and short-window live
//! stream layout with left-aligned usage fields.

use super::*;
use gpui::{Modifiers, size};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn drawer_snapshot() -> TeamsSnapshot {
    let mut data = chat_with_details();
    data.members = vec![
        Member {
            id: "approver".into(),
            role: "审批员".into(),
            state: "idle".into(),
            is_approver: true,
            cli: "rules".into(),
            ..Member::default()
        },
        Member {
            id: "dev".into(),
            role: "开发".into(),
            state: "running".into(),
            pane_id: Some(7),
            current_job_id: Some("job1".into()),
            cli: "pi".into(),
            model: "magpie/codex/gpt-6.2-sol".into(),
            ..Member::default()
        },
        Member {
            id: "pm".into(),
            role: "产品".into(),
            state: "idle".into(),
            cli: "claude".into(),
            model: "default".into(),
            ..Member::default()
        },
    ];
    data.approval_config.approval_engine.state = "online".into();
    data.approval_config.approver_model = Some(crate::teams::ApproverModel {
        configured_model: Some("deepseek-chat".into()),
        source: "config".into(),
        http_enabled: Some(false),
        effective_model: None,
        editable: true,
        apply_timing: "hot".into(),
        env_override: false,
    });
    data
}

#[gpui::test]
fn member_rows_align_capsules_and_separate_detail_from_editor(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    window.simulate_resize(size(px(1200.), px(900.)));
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = snapshot_fetch(drawer_snapshot());
        panel.refresh(cx);
    });
    draw(window);
    click_control(window, "teams-chat-details");
    draw(window);

    let approver_cap = window.debug_bounds("teams-agent-capsule-approver").expect("approver capsule");
    let dev_cap = window.debug_bounds("teams-agent-capsule-dev").expect("dev capsule");
    let pm_cap = window.debug_bounds("teams-agent-capsule-pm").expect("pm capsule");
    assert_eq!(approver_cap.size.width, dev_cap.size.width);
    assert_eq!(dev_cap.size.width, pm_cap.size.width);
    assert_eq!(approver_cap.left(), dev_cap.left());
    assert_eq!(dev_cap.left(), pm_cap.left());
    assert_eq!(dev_cap.size.width, px(128.0));

    // Clicking capsule opens ONLY the Agent editor, NOT member detail.
    click_control(window, "teams-agent-capsule-pm");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());
    assert!(window.debug_bounds("teams-detail-member").is_none());
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-dialog").is_none());

    // Narrow drawer (< 360 px) switches all capsules uniformly to 104 px.
    window.simulate_resize(size(px(340.), px(800.)));
    panel.update(window, |panel, cx| {
        panel.wide_chat = false;
        cx.notify();
    });
    draw(window);
    let narrow_dev = window.debug_bounds("teams-agent-capsule-dev").expect("narrow dev capsule");
    let narrow_approver =
        window.debug_bounds("teams-agent-capsule-approver").expect("narrow approver capsule");
    assert_eq!(narrow_dev.size.width, px(104.0));
    assert_eq!(narrow_approver.size.width, px(104.0));
}

#[gpui::test]
fn normal_group_edits_non_participant_member_in_two_clicks(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    let mut data = drawer_snapshot();
    data.threads.push(crate::teams::ThreadInfo {
        id: "design".into(),
        title: "设计讨论".into(),
        kind: "discussion".into(),
        members: vec!["pm".into()],
        ..Default::default()
    });
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data.clone());
        panel.apply(
            TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Ok(data),
                matches: Vec::new(),
            },
            cx,
        );
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-chat-back");
    draw(window);
    assert!(window.debug_bounds("teams-chat-thread-design").is_some());
    click_control(window, "teams-chat-thread-design");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_none());

    // Two clicks from closed state: Details -> non-participant capsule.
    click_control(window, "teams-chat-details");
    draw(window);
    click_control(window, "teams-agent-capsule-dev");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());
}

#[gpui::test]
fn drawer_home_has_single_team_management_menu_and_no_back_arrow(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(drawer_snapshot());
        panel.refresh(cx);
    });
    draw(window);
    click_control(window, "teams-chat-details");
    draw(window);

    assert!(window.debug_bounds("teams-detail-back").is_none());
    assert!(window.debug_bounds("teams-detail-close").is_some());
    assert!(window.debug_bounds("teams-detail-team-menu").is_some());
    assert!(window.debug_bounds("teams-group-settings").is_some());
    // Neither of the old unnamed `···` buttons should mount inside the drawer.
    assert!(window.debug_bounds("teams-more-menu").is_none());
    assert!(window.debug_bounds("teams-workspace-status").is_none());

    click_control(window, "teams-detail-team-menu");
    draw(window);
    assert!(window.debug_bounds("teams-open-team-json").is_some());
    assert!(window.debug_bounds("teams-detail-team-stop").is_some());
    assert!(window.debug_bounds("teams-disband-menu").is_some());
}

#[gpui::test]
fn approver_has_zero_pending_section_and_zero_requests_from_all_entries(cx: &mut TestAppContext) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock server");
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            counter.fetch_add(1, Ordering::SeqCst);
            let _ = stream.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n");
        }
    });

    let (panel, window) = open_conversation(cx);
    let mut data = drawer_snapshot();
    data.members.push(Member {
        id: "gatekeeper".into(),
        role: "审查".into(),
        state: "idle".into(),
        is_approver: true,
        ..Member::default()
    });
    // Stale held summary referencing both `approver` and non-standard `is_approver` member.
    data.pending_held = crate::teams::HeldSummary {
        total: 5,
        members: vec![
            crate::teams::HeldMember { member_id: "approver".into(), held_total: 2, batch_version: 1 },
            crate::teams::HeldMember { member_id: "gatekeeper".into(), held_total: 3, batch_version: 2 },
        ],
    };
    let mock_endpoint = crate::teams::HubEndpoint { url: format!("http://{addr}") };
    panel.update(window, |panel, cx| {
        let fetch_data = data.clone();
        let ep = mock_endpoint.clone();
        panel.fetch = Arc::new(move |_| TeamsFetchResult {
            endpoint: Some(ep.clone()),
            online: true,
            snapshot: Ok(fetch_data.clone()),
            matches: Vec::new(),
        });
        panel.refresh(cx);
    });
    draw(window);

    // Filtered held entry must vanish when only approvers appear in stale summary.
    assert!(window.debug_bounds("teams-held-entry").is_none());

    click_control(window, "teams-chat-details");
    draw(window);
    for selector in ["teams-detail-member-approver", "teams-detail-member-gatekeeper"] {
        click_control(window, selector);
        draw(window);
        assert!(window.debug_bounds("teams-detail-member").is_some());
        assert!(
            window.debug_bounds("teams-member-pending").is_none(),
            "approver {selector} must never show pending section"
        );
        assert!(window.debug_bounds("teams-pending-section").is_none());
        click_control(window, "teams-detail-back");
        draw(window);
    }
    window.run_until_parked();
    assert_eq!(hits.load(Ordering::SeqCst), 0, "approver must trigger zero pending HTTP requests");
}

#[gpui::test]
fn dialog_model_picker_aligns_with_field_and_escape_closes_only_picker(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    window.simulate_resize(size(px(900.), px(640.)));
    let mut data = drawer_snapshot();
    data.members[2].state = "idle".into();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.cli_catalog = Some(vec![crate::teams::TeamCli {
            id: "claude".into(),
            supported_channels: vec![],
            models: vec![
                "anthropic/claude-sonnet-4".into(),
                "anthropic/claude-opus-4".into(),
                "anthropic/claude-haiku-3.5".into(),
            ],
        }]);
        panel.refresh(cx);
    });
    draw(window);
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("pm", window, cx));
    draw(window);

    let input_bounds = window.debug_bounds("teams-member-agent-model-input").expect("model input");
    let toggle_bounds = window.debug_bounds("teams-member-agent-model").expect("model toggle");
    click_control(window, "teams-member-agent-model");
    draw(window);

    let popup = window.debug_bounds("teams-member-agent-model-popup").expect("model popup");
    assert!(
        (f32::from(popup.left()) - f32::from(input_bounds.left())).abs() <= 1.5,
        "popup left edge must align with the combined model field (outer 1px border): popup={:?} input={:?}",
        popup.left(),
        input_bounds.left()
    );
    assert!(
        (f32::from(popup.size.width) - f32::from(toggle_bounds.right() - input_bounds.left())).abs() <= 2.5,
        "popup width must match the full model field width"
    );

    // Escape closes ONLY the popup list and leaves the modal open.
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-model-popup").is_none());
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());

    // Re-open and click an option directly: hits the option, updates draft, keeps modal open.
    click_control(window, "teams-member-agent-model");
    draw(window);
    let option = window
        .debug_bounds("teams-member-agent-model-option-anthropic/claude-sonnet-4")
        .expect("model option");
    window.simulate_click(option.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-model-popup").is_none());
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());

    // Keyboard navigation: reopen, Down + Enter selects next option and closes popup only.
    click_control(window, "teams-member-agent-model");
    draw(window);
    window.simulate_keystrokes("down");
    draw(window);
    window.simulate_keystrokes("enter");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-model-popup").is_none());
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());

    // Clicking modal body closes popup without closing the modal.
    click_control(window, "teams-member-agent-model");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-model-popup").is_some());
    let dialog_bounds = window.debug_bounds("teams-member-agent-dialog").expect("dialog body");
    window.simulate_click(
        gpui::point(dialog_bounds.left() + px(16.0), dialog_bounds.top() + px(12.0)),
        Modifiers::default(),
    );
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-model-popup").is_none());
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());
}

#[gpui::test]
fn dialog_model_picker_flips_upward_when_near_viewport_bottom(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    window.simulate_resize(size(px(900.), px(360.)));
    let mut data = drawer_snapshot();
    data.members[2].state = "idle".into();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.cli_catalog = Some(vec![crate::teams::TeamCli {
            id: "claude".into(),
            supported_channels: vec![],
            models: (0..12).map(|i| format!("anthropic/claude-model-{i}")).collect(),
        }]);
        panel.refresh(cx);
    });
    draw(window);
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("pm", window, cx));
    draw(window);

    let input_bounds = window.debug_bounds("teams-member-agent-model-input").expect("model input");
    click_control(window, "teams-member-agent-model");
    draw(window);
    let popup = window.debug_bounds("teams-member-agent-model-popup").expect("model popup");
    assert!(
        popup.bottom() <= input_bounds.top() + px(2.0),
        "expected popup to flip upward in short viewport: popup={popup:?} input={input_bounds:?}"
    );
}

#[gpui::test]
fn member_detail_long_job_and_short_window_keep_stream_and_composer_visible(
    cx: &mut TestAppContext,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock server");
    let addr = listener.local_addr().unwrap();
    let stream_body = serde_json::json!({
        "seq": 2,
        "member_id": "dev",
        "context_limit_tokens": 200000,
        "last_input_tokens": 12000,
        "events": [
            {"seq": 1, "type": "text_delta", "data": {"text": "Working on drawer polish"}},
            {"seq": 2, "type": "turn_end", "data": {"status": "completed", "usage": {
                "input_tokens": 12000, "output_tokens": 850,
                "cache_read_tokens": 9000, "cache_write_tokens": 120, "cost_usd": 0.04
            }}}
        ]
    })
    .to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{stream_body}",
                stream_body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let (panel, window) = open_conversation(cx);
    window.simulate_resize(size(px(360.), px(420.)));
    let mut data = drawer_snapshot();
    data.members[1].pane_id = None;
    data.members[1].channel = Some("rpc".into());
    data.members[1].rpc = true;
    data.members[1].current_job_id =
        Some("teams-im-polish-5-very-long-continuous-job-identifier-without-spaces-0123456789".into());
    data.jobs = vec![job(
        "teams-im-polish-5-very-long-continuous-job-identifier-without-spaces-0123456789",
        "Very long task title describing drawer polish and short window streaming constraints",
        "running",
    )];
    let mock_endpoint = crate::teams::HubEndpoint { url: format!("http://{addr}") };
    panel.update(window, |panel, cx| {
        let fetch_data = data.clone();
        let ep = mock_endpoint.clone();
        panel.fetch = Arc::new(move |_| TeamsFetchResult {
            endpoint: Some(ep.clone()),
            online: true,
            snapshot: Ok(fetch_data.clone()),
            matches: Vec::new(),
        });
        panel.refresh(cx);
    });
    draw(window);
    click_control(window, "teams-chat-details");
    draw(window);
    click_control(window, "teams-detail-member-dev");
    wait_draws(window, |window| window.debug_bounds("teams-agent-transcript").is_some());

    let drawer = window.debug_bounds("teams-chat-detail").expect("drawer");
    let job_btn = window.debug_bounds("teams-detail-open-job").expect("current job block");
    let transcript = window.debug_bounds("teams-agent-transcript").expect("transcript");
    let injection = window.debug_bounds("teams-agent-injection").expect("composer");
    let usage = window.debug_bounds("agent-turn-usage-2").expect("usage stats");
    assert!(job_btn.right() <= drawer.right());
    assert!(usage.left() >= transcript.left(), "usage stats must not clip off the left edge");
    assert!(transcript.size.height > px(0.0), "transcript viewport must remain visible");
    assert!(injection.bottom() <= drawer.bottom(), "bottom input must stay inside drawer");
}

#[gpui::test]
fn custom_model_enter_keeps_typed_value_and_does_not_select_dropdown_item(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    window.simulate_resize(size(px(900.), px(640.)));
    let mut data = drawer_snapshot();
    data.members[2].state = "idle".into();
    let submitted = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = submitted.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.cli_catalog = Some(vec![crate::teams::TeamCli {
            id: "claude".into(),
            supported_channels: vec![],
            models: vec!["anthropic/claude-sonnet-4".into()],
        }]);
        panel.update_member_fn = Arc::new(move |_, _, _, update| {
            let agent = update.agent.as_ref().unwrap();
            let (cli, model) = (&agent.cli, &agent.model);
            sink.lock().unwrap().push(format!("{cli}/{model}"));
            Ok(crate::teams::MemberSettingsResult {
                member: Member { cli: cli.clone(), model: model.clone(), channel: agent.channel.clone(), ..Default::default() },
                restarted: true,
            })
        });
        panel.refresh(cx);
    });
    draw(window);
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("pm", window, cx));
    draw(window);

    // Open dropdown, then click directly into the model text input.
    click_control(window, "teams-member-agent-model");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-model-popup").is_some());
    click_control(window, "teams-member-agent-model-input");
    draw(window);
    assert!(
        window.debug_bounds("teams-member-agent-model-popup").is_none(),
        "entering model text input must dismiss dropdown so Enter never overwrites typed model"
    );
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("my-custom-model-v9");
    window.simulate_keystrokes("enter");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());
    click_control(window, "teams-member-agent-apply");
    window.run_until_parked();
    draw(window);
    assert_eq!(*submitted.lock().unwrap(), vec!["claude/my-custom-model-v9".to_owned()]);
}

#[gpui::test]
fn ime_escape_in_modal_cancels_composition_before_closing_picker_or_dialog(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    let (panel, window) = open_conversation(cx);
    let mut data = drawer_snapshot();
    data.members[2].state = "idle".into();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.refresh(cx);
    });
    draw(window);

    window.update(|window, cx| {
        let model = cx.new(|cx| InputState::new(window, cx).default_value("abc"));
        let picker = super::super::selectors::DialogPickerState::with_ime_inputs(cx, &[&model]);
        // Closed picker + active IME composition: consumes composition, returns true.
        model.update(cx, |state, cx| {
            state.replace_and_mark_text_in_range(None, "pin", None, window, cx);
            assert!(state.marked_text_range(window, cx).is_some());
        });
        assert!(picker.close_if_ime_inactive(window, cx));
        model.update(cx, |state, cx| {
            assert!(state.marked_text_range(window, cx).is_none());
        });
        // Second Escape with no IME composition and closed picker returns false (closes modal).
        assert!(!picker.close_if_ime_inactive(window, cx));

        // Open picker + active IME composition: consumes composition first, keeps picker open!
        picker.toggle(
            "test-picker".into(),
            vec![("a".into(), "A".into())],
            "a".into(),
            std::rc::Rc::new(|_, _, _| {}),
            std::rc::Rc::new(|v| format!("opt-{v}")),
            None,
            Some(model.clone()),
            window,
            cx,
        );
        model.update(cx, |state, cx| {
            state.replace_and_mark_text_in_range(None, "zhong", None, window, cx);
            assert!(state.marked_text_range(window, cx).is_some());
        });
        assert!(picker.close_if_ime_inactive(window, cx));
        assert!(picker.any_open(), "IME Escape must not close open picker");
        model.update(cx, |state, cx| {
            assert!(state.marked_text_range(window, cx).is_none());
        });
        // Next Escape closes the picker only.
        assert!(picker.close_if_ime_inactive(window, cx));
        assert!(!picker.any_open());
    });
}

#[gpui::test]
fn watcher_alert_from_subpage_returns_home_expands_and_focuses_header(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    let mut data = drawer_snapshot();
    data.recovery_summary = RecoverySummary {
        enabled: true,
        circuit_open_count: 1,
        ..RecoverySummary::default()
    };
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.refresh(cx);
    });
    draw(window);
    click_control(window, "teams-chat-details");
    draw(window);
    // Navigate into Tasks sub-page, then collapse watchers beforehand to confirm reveal opens it.
    panel.update_in(window, |panel, window, cx| {
        panel.watchers_fold.toggle(false, true);
        panel.push_chat_detail(ChatDetailView::Tasks, window, cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Tasks));
    });
    assert!(window.debug_bounds("teams-watcher-alert").is_some());
    click_control(window, "teams-watcher-alert");
    draw(window);
    // Extra frame flushes the deferred focus request onto the newly mounted home header.
    draw(window);
    window.update(|window, cx| {
        let panel = panel.read(cx);
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Members));
        let focus = panel.chat_detail.watchers_header_focus.as_ref().expect("watchers header focus");
        assert!(focus.is_focused(window), "watchers header must hold focus after alert jump");
    });
    assert!(window.debug_bounds("teams-watcher-recovery-row").is_some());
}

#[gpui::test]
fn team_management_stop_and_ephemeral_disband_require_confirmation_and_cancel_sends_nothing(
    cx: &mut TestAppContext,
) {
    // 1) Regular running team stop requires confirmation.
    let (panel, window) = open_conversation(cx);
    let stops = Arc::new(AtomicUsize::new(0));
    let stop_count = stops.clone();
    panel.update(window, |panel, cx| {
        panel.stop_fn = Arc::new(move |_, _| {
            stop_count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        panel.fetch = snapshot_fetch(drawer_snapshot());
        panel.refresh(cx);
    });
    draw(window);
    click_control(window, "teams-chat-details");
    draw(window);
    click_control(window, "teams-detail-team-menu");
    draw(window);
    click_control(window, "teams-detail-team-stop");
    draw(window);
    assert!(window.debug_bounds("teams-detail-team-stop-dialog").is_some());
    click_control(window, "teams-detail-team-stop-cancel");
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-detail-team-stop-dialog").is_none());
    assert_eq!(stops.load(Ordering::SeqCst), 0);

    // 2) Ephemeral team disband requires confirmation and cancel fires zero requests.
    let mut ephemeral_data = drawer_snapshot();
    if let Some(proj) = ephemeral_data.project.as_mut() {
        proj.ephemeral = true;
    }
    let disbands = Arc::new(AtomicUsize::new(0));
    let disband_count = disbands.clone();
    panel.update(window, |panel, cx| {
        panel.ephemeral.send = Arc::new(move |_, req| {
            disband_count.fetch_add(1, Ordering::SeqCst);
            match req {
                crate::gpui_shell::workspace::teams_panel::ephemeral::Request::Disband(id) => {
                    Ok(crate::gpui_shell::workspace::teams_panel::ephemeral::Response::Disbanded(
                        id,
                    ))
                },
                _ => unreachable!(),
            }
        });
        panel.fetch = snapshot_fetch(ephemeral_data);
        panel.refresh(cx);
    });
    draw(window);
    click_control(window, "teams-detail-team-menu");
    draw(window);
    click_control(window, "teams-disband-menu");
    draw(window);
    assert!(window.debug_bounds("teams-ephemeral-disband-dialog").is_some());
    click_control(window, "teams-ephemeral-disband-cancel");
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-ephemeral-disband-dialog").is_none());
    assert_eq!(disbands.load(Ordering::SeqCst), 0);
}

#[gpui::test]
fn custom_button_divs_activate_via_keyboard_enter_and_space(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(drawer_snapshot());
        panel.refresh(cx);
    });
    draw(window);
    click_control(window, "teams-chat-details");
    draw(window);

    // Watchers header toggles on Enter.
    panel.update_in(window, |panel, window, cx| {
        let focus = panel
            .chat_detail
            .watchers_header_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        focus.focus(window, cx);
    });
    draw(window);
    assert!(window.debug_bounds("teams-watcher-recovery-row").is_none());
    window.simulate_keystrokes("enter");
    draw(window);
    assert!(window.debug_bounds("teams-watcher-recovery-row").is_some());

    // Keep the lifecycle action strip out of the Tab order for this keyboard
    // activation fixture; actions themselves are covered by polish6_drawer.rs.
    panel.update(window, |panel, cx| {
        panel.data.daemon_offline = true;
        cx.notify();
    });
    draw(window);
    // Open dev detail; focus `teams-detail-open-job` via Tab and activate with Space.
    click_control(window, "teams-detail-member-dev");
    draw(window);
    let mut tabs_to_job = 0usize;
    for step in 1..=8 {
        window.simulate_keystrokes("tab");
        draw(window);
        window.simulate_keystrokes("space");
        draw(window);
        if window.debug_bounds("teams-member-agent-dialog").is_some() {
            window.simulate_keystrokes("escape");
            draw(window);
            continue;
        }
        let opened = panel.read_with(window, |panel, _| {
            panel.chat_detail.top() == Some(&ChatDetailView::Task("job1".into()))
        });
        if opened {
            tabs_to_job = step;
            break;
        }
        panel.update(window, |panel, _| {
            panel.chat_detail.pending = None;
        });
        draw(window);
    }
    assert!(tabs_to_job > 0, "expected Tab + Space to open teams-detail-open-job");
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Task("job1".into())));
    });
    click_control(window, "teams-detail-back");
    draw(window);

    // Tab directly past `open-job` and `focus-pane` onto `teams-member-pending`,
    // then activate with Enter.
    for _ in 0..(tabs_to_job + 2) {
        window.simulate_keystrokes("tab");
        draw(window);
    }
    window.simulate_keystrokes("enter");
    draw(window);
    assert!(
        window.debug_bounds("teams-pending-section").is_some(),
        "expected Tab + Enter to expand teams-member-pending"
    );
    panel.update(window, |panel, _| panel.chat_detail.pending = None);
    draw(window);

    // Verify `field_picker` opens on Down arrow in member editor.
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("pm", window, cx));
    draw(window);
    let cli = window.debug_bounds("teams-member-agent-cli").expect("cli picker");
    // Focus trigger by tab/direct focus, then press ArrowDown.
    window.simulate_click(cli.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-cli-popup").is_some());
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-cli-popup").is_none());
    window.simulate_keystrokes("down");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-cli-popup").is_some());
}

#[gpui::test]
fn scrolled_out_picker_auto_closes_and_group_pin_picker_aligns_and_falls_back(
    cx: &mut TestAppContext,
) {
    // 1) Auto-close when anchor scrolls out of `teams-dialog-scroll`.
    window_test_scroll_auto_close(cx);

    // 2) Group default point-of-contact picker aligns, flips on short viewport,
    //    closes on Escape without closing modal, and falls back when pinned member removed.
    let (panel, window) = open_conversation(cx);
    window.simulate_resize(size(px(900.), px(640.)));
    let mut data = drawer_snapshot();
    data.threads.push(crate::teams::ThreadInfo {
        id: "topic".into(),
        title: "方案讨论".into(),
        kind: "discussion".into(),
        members: vec!["dev".into(), "pm".into()],
        pinned_target_id: Some("pm".into()),
        ..Default::default()
    });
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.refresh(cx);
    });
    draw(window);
    panel.update_in(window, |panel, window, cx| {
        panel.open_group_dialog("topic".into(), false, window, cx);
    });
    draw(window);
    let pin = window.debug_bounds("teams-group-pin-select").expect("pin trigger");
    click_control(window, "teams-group-pin-select");
    draw(window);
    let popup = window.debug_bounds("teams-group-pin-select-popup").expect("pin popup");
    assert!((f32::from(popup.left()) - f32::from(pin.left())).abs() <= 1.5);
    assert!((f32::from(popup.size.width) - f32::from(pin.size.width)).abs() <= 2.5);

    // Escape closes ONLY the pin popup, keeping group dialog open.
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-group-pin-select-popup").is_none());
    assert!(window.debug_bounds("teams-group-dialog").is_some());

    // Removing the pinned member resets selection back to auto.
    click_control(window, "teams-group-member-pm");
    draw(window);
    click_control(window, "teams-group-pin-select");
    draw(window);
    assert!(window.debug_bounds("teams-group-pin-auto").is_some());
    assert!(window.debug_bounds("teams-group-pin-member-pm").is_none());
}

fn window_test_scroll_auto_close(cx: &mut TestAppContext) {
    let (_, window) = open_conversation(cx);
    window.simulate_resize(size(px(640.), px(480.)));
    window.update(|window, cx| {
        let picker = super::super::selectors::DialogPickerState::new(cx);
        let scroll_bounds = gpui::Bounds::new(gpui::point(px(100.), px(100.)), size(px(300.), px(200.)));
        let offscreen_anchor =
            gpui::Bounds::new(gpui::point(px(120.), px(340.)), size(px(200.), px(32.)));
        picker.set_scroll_bounds(scroll_bounds, window);
        picker.set_field_bounds("field", offscreen_anchor, window);
        picker.toggle(
            "field".into(),
            vec![("a".into(), "A".into())],
            "a".into(),
            std::rc::Rc::new(|_, _, _| {}),
            std::rc::Rc::new(|v| format!("opt-{v}")),
            None,
            None,
            window,
            cx,
        );
        assert!(picker.any_open());
        // `render_layer` immediately clears and hides the picker when anchor is scrolled out.
        assert!(picker.render_layer(window, cx).is_none());
        assert!(!picker.any_open(), "scrolled-out anchor must auto-close picker immediately");
    });
}
