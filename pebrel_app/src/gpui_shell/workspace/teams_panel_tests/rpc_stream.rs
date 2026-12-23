use super::{command_center::wait, *};

#[gpui::test]
fn member_snapshot_changes_cancel_the_stream_and_keep_detail(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys(
        crate::gpui_shell::workspace::keyboard_bindings::chat_detail_navigation_bindings()
    ));
    let (panel, window) = open(cx);
    let mut original = snapshot();
    original.members[0].channel = Some("acp".into());
    panel.update(window, |panel, cx| {
        let fetch_snapshot = original.clone();
        panel.fetch = Arc::new(move |_| TeamsFetchResult {
            endpoint: Some(endpoint()), online: true, snapshot: Ok(fetch_snapshot.clone()), matches: Vec::new(),
        });
        panel.set_active(true, None, cx);
    });
    draw(window);

    for (change, hint) in [
        ("removed", "teams-detail-member-missing"),
        ("pty", "teams-detail-member-terminal"),
        ("offline", "teams-detail-member-session-unavailable"),
        ("leave", "teams-detail-member-session-unavailable"),
        ("pane", "teams-detail-member-session-unavailable"),
        ("channel", "teams-detail-member-session-unavailable"),
    ] {
        panel.update_in(window, |panel, window, cx| {
            panel.apply(TeamsFetchResult {
                endpoint: Some(endpoint()), online: true, snapshot: Ok(original.clone()), matches: Vec::new(),
            }, cx);
            panel.open_sidebar_member_detail("m1".into(), window, cx);
            assert!(panel.current_agent_stream().is_some());
        });
        draw(window);
        let mut next = original.clone();
        match change {
            "removed" => next.members.clear(),
            "pty" => next.members[0].channel = Some("pty".into()),
            "offline" => next.members[0].state = "offline".into(),
            "leave" => next.members[0].on_leave = true,
            "pane" => next.members[0].pane_id = Some(8),
            "channel" => next.members[0].channel = Some("rpc".into()),
            _ => unreachable!(),
        }
        panel.update(window, |panel, cx| {
            assert!(panel.apply(TeamsFetchResult {
                endpoint: Some(endpoint()), online: true, snapshot: Ok(next), matches: Vec::new(),
            }, cx));
            assert!(panel.agent_stream.is_none(), "{change}");
            cx.notify();
        });
        draw(window);
        assert!(window.debug_bounds(hint).is_some(), "{change}");
        assert!(window.debug_bounds("teams-agent-injection").is_none(), "{change}");
        panel.update_in(window, |panel, window, _| {
            assert!(panel.sidebar_detail_focus.is_focused(window), "{change}");
        });
        window.simulate_keystrokes("escape");
        draw(window);
        assert!(window.debug_bounds("teams-sidebar-member-detail").is_none(), "{change}");
    }
}

#[gpui::test]
fn headless_member_uses_stream_and_direct_message_without_a_pane(cx: &mut TestAppContext) {
    use std::io::{BufRead, BufReader, Read, Write};
    cx.update(|cx| cx.bind_keys(
        crate::gpui_shell::workspace::keyboard_bindings::chat_detail_navigation_bindings()
    ));
    let (panel, window) = open(cx);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    window.update(|_, cx| {
        let theme = cx.theme();
        use agent_stream::context_badge;
        assert_eq!(context_badge(28_000, None, theme), ("CTX 28K".into(), theme.muted_foreground));
        assert_eq!(context_badge(409_600, Some(512_000), theme).1, theme.warning);
        assert_eq!(context_badge(512_000, Some(512_000), theme).1, theme.danger);
        assert_eq!(context_badge(520_000, None, theme), ("CTX 520K".into(), theme.muted_foreground));
        assert_eq!(context_badge(175_000, Some(512_000), theme).0, "CTX 175K/512K");
        assert_eq!(context_badge(25_599, Some(32_000), theme).1, theme.muted_foreground);
        assert_eq!(context_badge(25_600, Some(32_000), theme).1, theme.warning);
        assert_eq!(context_badge(32_001, Some(32_000), theme).1, theme.danger);
        assert_eq!(context_badge(28_000, Some(32_000), theme).1, theme.warning);
    });
    let resets = Arc::new(AtomicUsize::new(0));
    let count = resets.clone();
    let polls = Arc::new(AtomicUsize::new(0));
    let requests = polls.clone();
    let server = std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut len = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() { break; }
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    len = value.trim().parse().unwrap();
                }
            }
            let send = request.starts_with("POST /api/projects/proj/messages ");
            let response = if request.starts_with("POST /api/projects/proj/members/m1/reset-session ") {
                reader.read_exact(&mut vec![0; len]).unwrap();
                count.fetch_add(1, Ordering::SeqCst);
                r#"{"ok":true,"member_id":"m1","context_id":"new"}"#
            } else if send {
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                let message: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(message["to_id"], "m1");
                assert_eq!(message["body"], "hello");
                r#"{"ok":true}"#
            } else {
                assert!(request.starts_with("GET /api/projects/proj/members/m1/stream?since_seq="));
                requests.fetch_add(1, Ordering::SeqCst);
                r#"{"ok":true,"seq":1,"member_id":"m1","events":[{"seq":1,"type":"permission","data":{"approval_id":"ap1","status":"pending"}}]}"#
            };
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            if send { break; }
        }
    });
    let mut team = snapshot();
    team.members[0].channel = Some("acp".into());
    team.members[0].is_coordinator = true;
    team.members[0].pane_id = None;
    panel.update(window, |panel, cx| {
        panel.fetch = Arc::new(move |_| TeamsFetchResult { endpoint: Some(HubEndpoint { url: url.clone() }), online: true,
            snapshot: Ok(team.clone()), matches: Vec::new() });
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-agent-stream-m1");
    wait(window, |window| window.debug_bounds("teams-approval-banner").is_some());
    assert!(window.debug_bounds("teams-agent-pause").is_none());
    click_control(window, "teams-agent-reset");
    draw(window);
    assert_eq!(resets.load(Ordering::SeqCst), 0);
    panel.update(window, |panel, cx| {
        panel.data.members[0].state = "idle".into();
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-agent-reset");
    wait(window, |window| window.debug_bounds("teams-agent-reset-done").is_some());
    assert_eq!(resets.load(Ordering::SeqCst), 1);
    click_control(window, "teams-agent-injection");
    window.simulate_input("hello");
    draw(window);
    let (release_response, held_response) = futures::channel::oneshot::channel();
    panel.update(window, |panel, _| panel.agent_stream_response_gate = Some(held_response));
    window.executor().advance_clock(Duration::from_millis(500));
    wait(window, |window| {
        panel.read_with(window, |panel, _| panel.agent_stream_response_gate.is_none())
    });
    let pending_count = polls.load(Ordering::SeqCst);
    let acp = panel.read_with(window, |panel, _| panel.data.clone());
    panel.update(window, |panel, cx| {
        let mut pty = acp.clone();
        pty.members[0].channel = Some("pty".into());
        pty.members[0].pane_id = Some(8);
        let fetch_snapshot = pty.clone();
        panel.fetch = Arc::new(move |_| TeamsFetchResult {
            endpoint: None, online: true, snapshot: Ok(fetch_snapshot.clone()), matches: Vec::new(),
        });
        assert!(panel.apply(TeamsFetchResult {
            endpoint: None, online: true, snapshot: Ok(pty), matches: Vec::new(),
        }, cx));
        cx.notify();
    });
    draw(window);
    assert!(release_response.send(()).is_err(), "the old response callback was canceled");
    for _ in 0..3 {
        window.executor().advance_clock(Duration::from_millis(500));
        draw(window);
    }
    assert!(window.debug_bounds("teams-detail-member-terminal").is_some());
    assert!(window.debug_bounds("teams-agent-transcript").is_none());
    assert_eq!(polls.load(Ordering::SeqCst), pending_count);
    panel.update_in(window, |panel, window, _| {
        assert!(panel.sidebar_detail_focus.is_focused(window));
    });
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-agent-injection").is_none());
    assert!(window.debug_bounds("teams-sidebar-member-detail").is_none());
    panel.read_with(window, |panel, _| {
        assert!(panel.agent_stream.is_none());
        assert!(panel.agent_stream_drafts.values().any(|draft| draft == "hello"));
    });
    panel.update(window, |panel, cx| {
        let fetch_snapshot = acp.clone();
        panel.fetch = Arc::new(move |_| TeamsFetchResult {
            endpoint: None, online: true, snapshot: Ok(fetch_snapshot.clone()), matches: Vec::new(),
        });
        panel.apply(TeamsFetchResult {
            endpoint: None, online: true, snapshot: Ok(acp), matches: Vec::new(),
        }, cx);
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-agent-stream-m1");
    wait(window, |window| window.debug_bounds("teams-agent-transcript").is_some());
    click_control(window, "teams-agent-injection");
    window.simulate_keystrokes("enter");
    wait(window, |_| server.is_finished());
    server.join().unwrap();
}

#[gpui::test]
fn rpc_member_stream_controls_and_disconnect(cx: &mut TestAppContext) {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;

    let (panel, window) = open(cx);
    let modes = Arc::new(AtomicUsize::new(0));
    let exiting = Arc::new(AtomicBool::new(false));
    let listening = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listening.local_addr().unwrap());
    let server = {
        let modes = modes.clone();
        let exiting = exiting.clone();
        std::thread::spawn(move || {
            let mut paused = false;
            let mut queued = 0;
            for connection in listening.incoming() {
                let mut connection = connection.unwrap();
                if exiting.load(Ordering::SeqCst) { break; }
                let mut reader = BufReader::new(&mut connection);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.contains("/api/projects/proj/agent-sessions/m1"), "{line}");
                let mut length = 0;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() { break; }
                    if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                if length > 0 {
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let command: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(command["id"], "rpc-session");
                    match command["action"].as_str().unwrap() {
                        "pause" => paused = true,
                        "inject" => {
                            assert!(paused);
                            assert_eq!(command["text"], "intervention");
                            queued = 1;
                        }
                        "resume" => {
                            assert_eq!(queued, 1);
                            paused = false;
                            queued = 0;
                        }
                        action => panic!("unexpected action {action}"),
                    }
                }
                let mode = modes.load(Ordering::SeqCst);
                let (status, response) = if mode == 1 {
                    ("503 Service Unavailable", serde_json::json!({"error":"offline"}))
                } else {
                    ("200 OK", serde_json::json!({ "session": {
                        "id": if mode == 2 { "replacement" } else { "rpc-session" },
                        "paused": paused, "queued": queued, "pane": {"pane_id":7,"task_state":"running"},
                        "events": [{"kind":"text_delta","text":"streamed text"}]
                    }}))
                };
                let body = response.to_string();
                write!(connection, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        })
    };
    let mut team = snapshot();
    team.members[0].rpc = true;
    panel.update(window, |panel, cx| {
        panel.set_active(true, None, cx);
        let endpoint = HubEndpoint { url: url.clone() };
        let fetch = Arc::new(TeamsFetchResult { endpoint: Some(endpoint), online: true, snapshot: Ok(team), matches: Vec::new() });
        panel.fetch = Arc::new(move |_| TeamsFetchResult { endpoint: fetch.endpoint.clone(), online: true,
            snapshot: fetch.snapshot.clone(), matches: Vec::new() });
        panel.refresh(cx);
    });
    draw(window);
    let stream = window.debug_bounds("teams-agent-stream-m1").unwrap();
    window.simulate_click(stream.center(), Modifiers::default());
    wait(window, |window| window.debug_bounds("teams-agent-transcript").is_some());
    let pause = window.debug_bounds("teams-agent-pause").unwrap();
    window.simulate_click(pause.center(), Modifiers::default());
    wait(window, |window| window.debug_bounds("teams-agent-injection").is_some());
    let input = window.debug_bounds("teams-agent-injection").unwrap();
    window.simulate_click(input.center(), Modifiers::default());
    window.simulate_input("intervention");
    draw(window);
    let inject = window.debug_bounds("teams-agent-inject").unwrap();
    window.simulate_click(inject.center(), Modifiers::default());
    draw(window);
    let resume = window.debug_bounds("teams-agent-pause").unwrap();
    window.simulate_click(resume.center(), Modifiers::default());
    wait(window, |window| window.debug_bounds("teams-agent-inject").is_none());

    for (mode, error) in [(1, true), (0, false), (2, true)] {
        modes.store(mode, Ordering::SeqCst);
        window.executor().advance_clock(Duration::from_millis(500));
        wait(window, |window| window.debug_bounds("teams-agent-error").is_some() == error);
        assert!(window.debug_bounds("teams-agent-transcript").is_some());
    }
    exiting.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(url.trim_start_matches("http://"));
    server.join().unwrap();
}
