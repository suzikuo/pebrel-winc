//! Polish-6 regression tests: drawer member context menu and lifecycle
//! actions, top-bar strict toggle with trigger focus return, instant row
//! hover repaint, approver zero-409 requests, and the polish-5 micro fixes.

use super::*;
use crate::gpui_shell::workspace::teams_panel::chat_details::ChatDetailView;
use crate::gpui_shell::workspace::teams_panel::selectors;
use crate::teams::{ApproverModel, HubEndpoint, Member, ThreadInfo};
use gpui::{Bounds, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px, size};
use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn drawer_data() -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.members = vec![
        Member {
            id: "dev".into(),
            role: "研发".into(),
            state: "running".into(),
            pane_id: Some(7),
            window_id: Some(1),
            current_job_id: Some("job1".into()),
            cli: "pi".into(),
            model: "magpie/codex/gpt-6.2-sol".into(),
            ..Member::default()
        },
        Member {
            id: "lead".into(),
            role: "CEO".into(),
            state: "idle".into(),
            is_coordinator: true,
            pane_id: Some(1),
            window_id: Some(1),
            cli: "claude".into(),
            ..Member::default()
        },
        Member {
            id: "approver".into(),
            role: "审批员".into(),
            state: "idle".into(),
            is_approver: true,
            cli: "rules".into(),
            channel: Some("acp".into()),
            ..Member::default()
        },
        Member {
            id: "off".into(),
            role: "研发".into(),
            state: "offline".into(),
            pane_id: None,
            cli: "pi".into(),
            ..Member::default()
        },
    ];
    data.threads = vec![ThreadInfo {
        id: "general".into(),
        title: "general".into(),
        kind: "team".into(),
        ..ThreadInfo::default()
    }];
    data.jobs = vec![job("job1", "Ship it", "running")];
    data.recent_messages = vec![TeamMessage {
        id: "msg-general-1".into(),
        thread_id: "general".into(),
        from_id: "pm".into(),
        to_id: "human".into(),
        kind: "chat".into(),
        body: "hello".into(),
        ..TeamMessage::default()
    }];
    data.approval_config.approval_engine.state = "online".into();
    data.approval_config.mode = "smart".into();
    data.approval_config.approver_model = Some(ApproverModel {
        configured_model: Some("deepseek-chat".into()),
        source: "config".into(),
        http_enabled: Some(true),
        effective_model: Some("deepseek-chat".into()),
        editable: true,
        apply_timing: "hot".into(),
        env_override: false,
    });
    data
}

fn open_chat(cx: &mut TestAppContext) -> (Entity<TeamsPanel>, &mut VisualTestContext) {
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(drawer_data());
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    (panel, window)
}

fn open_drawer_home(panel: &Entity<TeamsPanel>, window: &mut VisualTestContext) {
    if window.debug_bounds("teams-chat-detail").is_none() {
        click_control(window, "teams-chat-details");
        draw(window);
    }
    assert!(panel.read_with(window, |panel, _| panel.chat_detail.top() == Some(&ChatDetailView::Members)));
    draw(window);
}

fn right_click(window: &mut VisualTestContext, selector: &'static str) {
    let bounds = window.debug_bounds(selector).expect(selector);
    window.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::default());
    window.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::default());
    window.run_until_parked();
    draw(window);
}

fn close_member_menu(panel: &Entity<TeamsPanel>, window: &mut VisualTestContext) {
    panel.update(window, |panel, cx| {
        panel.member_menu = None;
        cx.notify();
    });
    draw(window);
}

fn wait_until(
    window: &mut VisualTestContext,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        window.executor().advance_clock(Duration::from_millis(20));
        draw(window);
        if done(window) {
            return;
        }
        assert!(Instant::now() < deadline, "condition was not reached");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
fn drawer_member_right_click_menu_restores_lifecycle_entries_and_permissions(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_chat(cx);
    open_drawer_home(&panel, window);

    // Right-click anywhere on the ordinary member row opens the full menu.
    right_click(window, "teams-detail-member-row-dev");
    for selector in [
        "teams-member-menu-stop-dev",
        "teams-member-menu-leave-dev",
        "teams-member-menu-dismiss-dev",
        "teams-member-menu-bind-dev",
        "teams-member-menu-bind-specified-dev",
    ] {
        assert!(window.debug_bounds(selector).is_some(), "{selector}");
    }
    // Remove opens an explicit confirmation dialog; cancelling sends nothing.
    click_control(window, "teams-member-menu-dismiss-dev");
    draw(window);
    assert!(window.debug_bounds("teams-dismiss-confirm").is_some());
    assert!(window.debug_bounds("teams-dismiss-cancel").is_some());
    click_control(window, "teams-dismiss-cancel");
    draw(window);
    assert!(window.debug_bounds("teams-dismiss-confirm").is_none());

    // Lead/coordinator never exposes stop/leave/remove (bind remains allowed).
    right_click(window, "teams-detail-member-row-lead");
    for selector in [
        "teams-member-menu-stop-lead",
        "teams-member-menu-leave-lead",
        "teams-member-menu-dismiss-lead",
    ] {
        assert!(window.debug_bounds(selector).is_none(), "{selector}");
    }
    assert!(window.debug_bounds("teams-member-menu-bind-lead").is_some());
    close_member_menu(&panel, window);

    // Approver only shows the engine note: no stop/leave/remove/restart/bind.
    right_click(window, "teams-detail-member-row-approver");
    assert!(window.debug_bounds("teams-member-menu-engine").is_some());
    for selector in [
        "teams-member-menu-stop-approver",
        "teams-member-menu-leave-approver",
        "teams-member-menu-dismiss-approver",
        "teams-member-menu-bind-approver",
        "teams-member-menu-bind-specified-approver",
        "teams-restart-member-approver",
    ] {
        assert!(window.debug_bounds(selector).is_none(), "{selector}");
    }
    close_member_menu(&panel, window);
}

#[gpui::test]
fn member_detail_lifecycle_actions_follow_seat_state_and_daemon_offline(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_chat(cx);
    open_drawer_home(&panel, window);

    click_control(window, "teams-detail-member-dev");
    draw(window);
    assert!(window.debug_bounds("teams-detail-member-actions").is_some());
    for selector in [
        "teams-detail-member-stop",
        "teams-detail-member-leave",
        "teams-detail-member-bind",
        "teams-detail-member-bind-pane",
        "teams-detail-member-remove",
    ] {
        assert!(window.debug_bounds(selector).is_some(), "{selector}");
    }
    assert!(window.debug_bounds("teams-detail-member-restart").is_none());
    // Stop and remove route through the existing confirmation dialogs.
    click_control(window, "teams-detail-member-stop");
    draw(window);
    assert!(window.debug_bounds("teams-member-stop-confirm").is_some());
    click_control(window, "teams-member-stop-cancel");
    draw(window);
    assert!(window.debug_bounds("teams-member-stop-confirm").is_none());
    click_control(window, "teams-detail-member-remove");
    draw(window);
    assert!(window.debug_bounds("teams-dismiss-confirm").is_some());
    click_control(window, "teams-dismiss-cancel");
    draw(window);

    // Offline no-pane member can restart/bind/leave/remove but has no stop.
    click_control(window, "teams-detail-back");
    draw(window);
    click_control(window, "teams-detail-member-off");
    draw(window);
    assert!(window.debug_bounds("teams-detail-member-restart").is_some());
    assert!(window.debug_bounds("teams-detail-member-stop").is_none());
    assert!(window.debug_bounds("teams-detail-member-leave").is_some());
    assert!(window.debug_bounds("teams-detail-member-remove").is_some());

    // Daemon offline hides every hub-backed lifecycle action.
    panel.update(window, |panel, cx| {
        panel.data.daemon_offline = true;
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-detail-member-actions").is_none());
    for selector in [
        "teams-detail-member-stop",
        "teams-detail-member-leave",
        "teams-detail-member-restart",
        "teams-detail-member-bind",
        "teams-detail-member-bind-pane",
        "teams-detail-member-remove",
    ] {
        assert!(window.debug_bounds(selector).is_none(), "{selector}");
    }
    panel.update(window, |panel, cx| {
        panel.data.daemon_offline = false;
        cx.notify();
    });
    draw(window);

    // Lead/coordinator is protected from stop/leave/remove even with a pane.
    click_control(window, "teams-detail-back");
    draw(window);
    click_control(window, "teams-detail-member-lead");
    draw(window);
    for selector in [
        "teams-detail-member-stop",
        "teams-detail-member-leave",
        "teams-detail-member-remove",
    ] {
        assert!(window.debug_bounds(selector).is_none(), "{selector}");
    }
}

#[gpui::test]
fn top_bar_details_is_a_strict_toggle_and_every_close_returns_trigger_focus(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_chat(cx);
    window.update(|_, cx| crate::gpui_shell::workspace::keyboard_bindings::init(cx));

    // 1st click opens, 2nd closes (focus back on trigger), 3rd opens again.
    click_control(window, "teams-chat-details");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_some());
    assert!(window.debug_bounds("teams-group-settings").is_some());

    click_control(window, "teams-chat-details");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_none());
    window.update(|window, cx| {
        let panel = panel.read(cx);
        assert!(panel.chat_detail.trigger_focus(cx).is_focused(window));
    });

    click_control(window, "teams-chat-details");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_some());

    // Top-right × returns focus to the top-bar trigger.
    click_control(window, "teams-detail-close");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_none());
    window.update(|window, cx| {
        let panel = panel.read(cx);
        assert!(panel.chat_detail.trigger_focus(cx).is_focused(window));
    });

    // Esc on the outermost drawer layer also returns focus to the trigger.
    click_control(window, "teams-chat-details");
    draw(window);
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_none());
    window.update(|window, cx| {
        let panel = panel.read(cx);
        assert!(panel.chat_detail.trigger_focus(cx).is_focused(window));
    });
}

#[gpui::test]
fn member_row_hover_repaints_immediately_on_enter_and_leave(cx: &mut TestAppContext) {
    let (panel, window) = open_chat(cx);
    open_drawer_home(&panel, window);
    let row = window.debug_bounds("teams-detail-member-row-dev").expect("row bounds");
    let name = window.debug_bounds("teams-detail-member-dev").expect("name area");
    let capsule = window.debug_bounds("teams-agent-capsule-dev").expect("capsule");
    let outside = point(window.debug_bounds("teams-chat-detail").unwrap().left() + px(2.), px(2.));

    // Enter over the row padding (no child tooltip/button), then leave: GPUI's
    // useful stateful hover listener must call notify on both transitions.
    let before = panel.read_with(window, |panel, _| panel.test_render_count);
    window.simulate_mouse_move(point(row.left() + px(2.), row.center().y), None::<MouseButton>, Modifiers::default());
    draw(window);
    let after_enter = panel.read_with(window, |panel, _| panel.test_render_count);
    assert!(after_enter > before, "row hover enter must request a repaint");

    window.simulate_mouse_move(outside, None::<MouseButton>, Modifiers::default());
    draw(window);
    let after_leave = panel.read_with(window, |panel, _| panel.test_render_count);
    assert!(after_leave > after_enter, "row hover leave must request a repaint");

    // Entering directly over the name area and over the capsule column still
    // highlights the whole row (children do not swallow the parent hover).
    for (label, target) in [("name", name.center()), ("capsule", capsule.center())] {
        window.simulate_mouse_move(outside, None::<MouseButton>, Modifiers::default());
        draw(window);
        let before = panel.read_with(window, |panel, _| panel.test_render_count);
        window.simulate_mouse_move(target, None::<MouseButton>, Modifiers::default());
        draw(window);
        let after = panel.read_with(window, |panel, _| panel.test_render_count);
        assert!(after > before, "hover enter over {label} must repaint the row");
        window.simulate_mouse_move(outside, None::<MouseButton>, Modifiers::default());
        draw(window);
    }
}

fn start_hub_probe() -> (HubEndpoint, Arc<Mutex<Vec<String>>>, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("probe listener");
    listener.set_nonblocking(true).unwrap();
    let endpoint = HubEndpoint { url: format!("http://{}", listener.local_addr().unwrap()) };
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let running = stop.clone();
    std::thread::spawn(move || {
        while !running.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        continue;
                    }
                    recorded.lock().unwrap().push(line.trim().to_owned());
                    let mut len = 0usize;
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).unwrap_or(0) == 0 {
                            break;
                        }
                        if header.trim().is_empty() {
                            break;
                        }
                        if let Some(value) =
                            header.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            len = value.trim().parse().unwrap_or(0);
                        }
                    }
                    if len > 0 {
                        let mut body = vec![0u8; len];
                        let _ = reader.read_exact(&mut body);
                    }
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    let method = parts.first().copied().unwrap_or("");
                    let path = parts.get(1).copied().unwrap_or("");
                    let response = if path.contains("/stream") {
                        let member = path
                            .split("/members/")
                            .nth(1)
                            .and_then(|rest| rest.split('/').next())
                            .unwrap_or("member");
                        serde_json::json!({
                            "seq": 0,
                            "member_id": member,
                            "events": [],
                        })
                        .to_string()
                    } else if method == "POST" && path.contains("/reset-session") {
                        serde_json::json!({"ok": true, "member_id": "lead", "context_id": "new"})
                            .to_string()
                    } else {
                        "{}".to_owned()
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        response.len(),
                        response
                    );
                },
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                },
                Err(_) => break,
            }
        }
    });
    (endpoint, requests, stop)
}

#[gpui::test]
fn approver_detail_is_zero_request_and_non_approver_streams_still_work(cx: &mut TestAppContext) {
    let (endpoint, requests, stop) = start_hub_probe();
    let (panel, window) = open_chat(cx);
    let mut data = drawer_data();
    // Non-standard approver ids are also identified by `is_approver`.
    data.members.push(Member {
        id: "gatekeeper".into(),
        role: "审查".into(),
        state: "idle".into(),
        is_approver: true,
        channel: Some("acp".into()),
        ..Member::default()
    });
    for member in &mut data.members {
        if member.id == "lead" || member.id == "dev" {
            member.channel = Some("acp".into());
            member.pane_id = None;
            member.state = "idle".into();
        }
    }
    let fetch_data = data.clone();
    let fetch_endpoint = endpoint.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = Arc::new(move |_| TeamsFetchResult {
            endpoint: Some(fetch_endpoint.clone()),
            online: true,
            snapshot: Ok(fetch_data.clone()),
            matches: Vec::new(),
        });
        panel.endpoint = Some(endpoint.clone());
        panel.online = true;
        panel.data = data.clone();
        cx.notify();
    });
    draw(window);
    open_drawer_home(&panel, window);

    for id in ["approver", "gatekeeper"] {
        let selector = if id == "approver" {
            "teams-detail-member-approver"
        } else {
            "teams-detail-member-gatekeeper"
        };
        click_control(window, selector);
        draw(window);
        assert!(window.debug_bounds("teams-detail-approver-engine").is_some(), "{id}");
        assert!(window.debug_bounds("teams-detail-approver-settings").is_some(), "{id}");
        assert!(window.debug_bounds("teams-detail-member-session-unavailable").is_none(), "{id}");
        assert!(window.debug_bounds("teams-agent-error").is_none(), "{id}");
        assert!(window.debug_bounds("teams-detail-member-actions").is_none(), "{id}");
        assert!(window.debug_bounds("teams-agent-stream").is_none(), "{id}");
        for _ in 0..5 {
            window.executor().advance_clock(Duration::from_millis(100));
            draw(window);
        }
        assert!(
            requests.lock().unwrap().is_empty(),
            "approver {id} must not issue /stream, /pending or /reset-session: {:?}",
            *requests.lock().unwrap()
        );
        click_control(window, "teams-detail-back");
        draw(window);
    }

    // Approver settings entry reuses the existing team settings dialog.
    click_control(window, "teams-detail-member-approver");
    draw(window);
    click_control(window, "teams-detail-approver-settings");
    draw(window);
    assert!(window.debug_bounds("teams-settings-dialog").is_some());
    window.update(|window, cx| window.close_dialog(cx));
    draw(window);
    click_control(window, "teams-detail-back");
    draw(window);

    // The headless coordinator/lead gets a working manual reset control.
    click_control(window, "teams-detail-member-lead");
    draw(window);
    wait_until(window, |window| window.debug_bounds("teams-agent-transcript").is_some());
    assert!(window.debug_bounds("teams-agent-reset").is_some());
    click_control(window, "teams-agent-reset");
    wait_until(window, |window| window.debug_bounds("teams-agent-reset-done").is_some());
    assert!(window.debug_bounds("teams-agent-error").is_none());
    let lead_requests = requests.lock().unwrap().clone();
    assert!(lead_requests.iter().any(|line| line.starts_with("GET /api/projects/proj/members/lead/stream")));
    assert!(lead_requests.iter().any(|line| line.starts_with("POST /api/projects/proj/members/lead/reset-session")));

    // Ordinary ACP members still start their stream normally.
    click_control(window, "teams-detail-back");
    draw(window);
    click_control(window, "teams-detail-member-dev");
    draw(window);
    wait_until(window, |window| {
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with("GET /api/projects/proj/members/dev/stream"))
    });
    assert!(window.debug_bounds("teams-agent-transcript").is_some());
    stop.store(true, Ordering::SeqCst);
}

#[gpui::test]
fn polish5_micro_fixes_regress_key_modifiers_tokens_and_copy(cx: &mut TestAppContext) {
    // #7: modified Enter/Space/Down never activate custom Role::Button rows.
    let key = |source: &str| gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse(source).unwrap(),
        is_held: false,
        prefer_character_input: false,
    };
    assert!(selectors::is_activate_key(&key("enter"), false));
    assert!(selectors::is_activate_key(&key("space"), false));
    assert!(selectors::is_activate_key(&key("down"), true));
    for combo in [
        "ctrl-enter",
        "alt-enter",
        "cmd-enter",
        "fn-enter",
        "ctrl-space",
        "alt-down",
        "cmd-space",
    ] {
        assert!(!selectors::is_activate_key(&key(combo), true), "{combo}");
    }

    // #3/#6: theme tokens and the disband copy align with the UI baseline.
    window_test_theme_and_radius(cx);
    let source = include_str!("../teams_panel/chat_details.rs");
    assert!(source.contains("确定要解散临时团队「{team_name}」吗？若解散失败，可依据提示重试。"));
    let stream_source = include_str!("../teams_panel/agent_stream.rs");
    assert!(!stream_source.contains("muted_foreground.opacity(0.85)"));
    assert!(stream_source.contains(".text_color(theme.muted_foreground)"));
    assert!(source.contains(".rounded(radius_lg)"));
    assert!(source.contains(".rounded(theme.radius_lg)"));
}

fn window_test_theme_and_radius(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(crate::gpui_shell::config::Settings::load(pebrel_settings::ThemeName::Nord));
        crate::gpui_shell::theme::apply_chrome_theme(cx);
    });
    cx.update(|cx| {
        let theme = cx.theme();
        assert_eq!(theme.radius, px(6.0));
        assert_eq!(theme.radius_lg, px(12.0));
        assert_eq!(theme.popover.a, 1.0, "drawer/modal popover must stay opaque");
        assert_eq!(theme.popover_foreground.a, 1.0);
    });
}

#[gpui::test]
fn scrolled_out_picker_refreshes_trigger_chevron_once_and_sets_closed_state(
    cx: &mut TestAppContext,
) {
    struct PickerProbe {
        picker: selectors::DialogPickerState,
        renders: Rc<Cell<u64>>,
        open_flags: Rc<RefCell<Vec<bool>>>,
    }
    impl gpui::Render for PickerProbe {
        fn render(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            self.renders.set(self.renders.get() + 1);
            let open = self.picker.is_open("field");
            self.open_flags.borrow_mut().push(open);
            let layer = self.picker.render_layer(window, cx);
            let selector = if open { "probe-open" } else { "probe-closed" };
            div()
                .size_full()
                .debug_selector(move || selector.to_owned())
                .children(layer)
        }
    }

    let scroll_bounds =
        Bounds::new(point(px(100.), px(100.)), size(px(300.), px(200.)));
    let offscreen_anchor =
        Bounds::new(point(px(120.), px(340.)), size(px(200.), px(32.)));
    let renders = Rc::new(Cell::new(0));
    let probe_renders = renders.clone();
    let open_flags = Rc::new(RefCell::new(Vec::new()));
    let probe_flags = open_flags.clone();
    let shared: Rc<RefCell<Option<selectors::DialogPickerState>>> = Rc::new(RefCell::new(None));
    let shared_picker = shared.clone();

    let (_handle, window) = cx.add_window_view(move |window, cx| {
        let picker = selectors::DialogPickerState::new(cx);
        picker.set_scroll_bounds(scroll_bounds, window);
        picker.set_field_bounds("field", offscreen_anchor, window);
        picker.toggle(
            "field".into(),
            vec![("a".into(), "A".into())],
            "a".into(),
            Rc::new(|_, _, _| {}),
            Rc::new(|value| format!("opt-{value}")),
            None,
            None,
            window,
            cx,
        );
        *shared_picker.borrow_mut() = Some(picker.clone());
        PickerProbe { picker, renders: probe_renders, open_flags: probe_flags }
    });
    // Drain the focus callback scheduled by toggle itself, then paint frames
    // directly without the platform loop consuming callbacks in between.
    let _ = window.update(|window, cx| window.simulate_next_frame(cx));
    let paint = |window: &mut VisualTestContext| {
        window.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    };
    paint(window);
    assert!(!shared.borrow().as_ref().unwrap().any_open());
    // The trigger was open on its first frame and closed on subsequent frames;
    // the refresh callback has drained without scheduling another refresh.
    assert_eq!(open_flags.borrow().first(), Some(&true));
    assert_eq!(open_flags.borrow().iter().filter(|open| **open).count(), 1);
    assert_eq!(window.update(|window, cx| window.simulate_next_frame(cx)), 0);
    paint(window);
    assert_eq!(open_flags.borrow().last().copied(), Some(false));
    assert!(window.debug_bounds("probe-closed").is_some());
    assert!(!shared.borrow().as_ref().unwrap().any_open());
    assert_eq!(window.update(|window, cx| window.simulate_next_frame(cx)), 0);
}
