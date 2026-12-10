use super::{command_center::wait, *};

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
