use super::*;
use crate::teams::ApprovalDecisionOutcome;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn serve_command_center()
-> (HubEndpoint, mpsc::Receiver<(String, serde_json::Value)>, mpsc::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = HubEndpoint { url: format!("http://{}", listener.local_addr().unwrap()) };
    let (event_tx, event_rx) = mpsc::channel();
    let (stop, shutdown) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut read = false;
        while matches!(shutdown.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            let (mut stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                },
                Err(error) => panic!("test Hub accept failed: {error}"),
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let route = line.split_whitespace().nth(1).unwrap().to_owned();
            let mut len = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = value.trim().parse().unwrap();
                }
            }
            let reply = if route == "/api/projects" {
                serde_json::json!({"projects":[
                    {"id":"alpha","name":"Alpha","group":"Enabled","daemon":{"online":true},"members_online":3,
                     "jobs":{"running":1,"queued":2},"alert_count":1,"running_jobs":[{"id":"j1","title":"Build release"}]},
                    {"id":"beta","name":"Beta","group":"Offline","daemon":{"online":false}},
                ]})
            } else if route.starts_with("/api/approvals?") {
                serde_json::json!({"approvals":[{"id":"pending","project_id":"alpha","project_name":"Alpha","status":"pending","command":"echo ready"}]})
            } else if route.starts_with("/api/inbox?") {
                serde_json::json!({"messages":[
                    {"id":"r1","project_id":"alpha","project_name":"Alpha","thread_id":"release",
                     "from_id":"pm","body":"QA complete","created_at":"2026-12-09T15:00:00.000Z","unread":!read},
                    {"id":"r2","project_id":"beta","project_name":"Beta","thread_id":"ops",
                     "from_id":"lead","body":"ops ping","created_at":"2026-12-09T14:00:00.000Z","unread":!read}
                ]})
            } else {
                let mut bytes = vec![0; len];
                reader.read_exact(&mut bytes).unwrap();
                event_tx.send((route, serde_json::from_slice(&bytes).unwrap())).unwrap();
                read = true;
                serde_json::json!({"ok":true})
            }.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    (endpoint, event_rx, stop)
}

pub(super) fn wait(window: &mut VisualTestContext, predicate: impl Fn(&mut VisualTestContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        draw(window);
        if predicate(window) {
            return;
        }
        assert!(Instant::now() < deadline, "command center did not update");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn click(window: &mut VisualTestContext, id: &'static str) {
    wait(window, |window| window.debug_bounds(id).is_some());
    let target = window.debug_bounds(id).unwrap().center();
    window.simulate_click(target, Modifiers::default());
    draw(window);
}

fn wait_labeled(
    window: &mut VisualTestContext,
    label: &str,
    mut predicate: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        draw(window);
        if predicate(window) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn click_labeled(window: &mut VisualTestContext, label: &str, id: &'static str) {
    wait_labeled(window, label, |window| window.debug_bounds(id).is_some());
    let target = window.debug_bounds(id).unwrap().center();
    window.simulate_click(target, Modifiers::default());
    draw(window);
}

#[gpui::test]
fn command_center_routes_global_actions_and_opens_an_unrelated_project(cx: &mut TestAppContext) {
    let (endpoint, requests, _stop) = serve_command_center();
    let (panel, window) = open(cx);
    let (decisions, results) = mpsc::channel();
    panel.update(window, |panel, cx| {
        panel.fetch = Arc::new(move |query| TeamsFetchResult {
            endpoint: Some(endpoint.clone()),
            online: true,
            snapshot: Ok(query
                .project_id
                .map(|id| project_snapshot(&id, "/work/unrelated"))
                .unwrap_or_default()),
            matches: Vec::new(),
        });
        panel.decide_fn = Arc::new(move |_, project, approval, decision| {
            decisions.send((project.to_owned(), approval.to_owned(), decision)).unwrap();
            Ok(ApprovalDecisionOutcome::default())
        });
        panel.set_active(true, Some(PathBuf::from("/current/unregistered")), cx);
    });
    wait(window, |window| window.debug_bounds("teams-create-empty").is_some());
    click(window, "teams-command-center");
    wait(window, |window| window.debug_bounds("command-project-beta").is_some());
    let approval_y = window.debug_bounds("teams-approval-pending").unwrap().top();
    let team_y = window.debug_bounds("command-project-alpha").unwrap().top();
    assert!(approval_y < team_y);
    click(window, "teams-deny-pending");
    let (project, approval, decision) = results.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!((project.as_str(), approval.as_str()), ("alpha", "pending"));
    assert!(matches!(decision, ApprovalDecision::Deny));
    click(window, "command-online-teams");
    wait(window, |window| window.debug_bounds("command-project-beta").is_none());
    click(window, "command-group-Offline");
    wait(window, |window| window.debug_bounds("command-project-alpha").is_none());
    click(window, "command-group-");
    click(window, "command-expand-alpha");
    wait(window, |window| window.debug_bounds("command-running-job-j1").is_some());
    click(window, "command-ack-alpha-r1");
    let (route, body) = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(route, "/api/projects/alpha/messages/r1/ack");
    assert_eq!(body["actor_id"], "lead");
    wait(window, |window| window.debug_bounds("command-ack-alpha-r1").is_none());
    click(window, "command-reply-alpha-r1");
    wait(window, |window| window.debug_bounds("command-send-reply").is_some());
    window.simulate_keystrokes("o k");
    click(window, "command-send-reply");
    let (route, body) = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(route, "/api/inbox/reply");
    assert_eq!(body, serde_json::json!({"project_id":"alpha","message_id":"r1","body":"ok"}));
    click(window, "command-project-alpha");
    wait(window, |window| window.debug_bounds("teams-command-view").is_none());
    panel.update(window, |panel, _| assert_eq!(panel.selected_project.as_deref(), Some("alpha")));
}


fn reminder_snapshot(
    project_id: &str,
    root: &str,
    threads: Vec<crate::teams::ThreadInfo>,
    active: &str,
    messages: Vec<TeamMessage>,
    anchor: Option<u64>,
) -> TeamsSnapshot {
    let mut data = project_snapshot(project_id, root);
    data.all_projects = vec![project("alpha", "/work/alpha"), project("beta", "/work/beta")];
    data.threads = threads;
    data.active_thread_id = Some(active.to_owned());
    data.thread_messages = messages;
    data.thread_anchor_rowid = anchor;
    data
}

fn thread(id: &str, unread: u64, first_id: Option<&str>, first_rowid: Option<u64>) -> crate::teams::ThreadInfo {
    crate::teams::ThreadInfo {
        id: id.to_owned(),
        title: id.to_owned(),
        kind: "team".to_owned(),
        unread_count: unread,
        first_unread_id: first_id.map(str::to_owned),
        first_unread_rowid: first_rowid,
        ..Default::default()
    }
}

fn chat_message(seq: u64, id: &str, thread_id: &str, body: &str) -> TeamMessage {
    TeamMessage {
        seq,
        id: id.to_owned(),
        thread_id: thread_id.to_owned(),
        from_id: "pm".to_owned(),
        to_id: "all".to_owned(),
        kind: "chat".to_owned(),
        body: body.to_owned(),
        ..Default::default()
    }
}

#[gpui::test]
fn reminder_jump_opens_its_original_project_and_channel_at_first_unread(
    cx: &mut TestAppContext,
) {
    let (endpoint, _requests, _stop) = serve_command_center();
    let (panel, window) = open(cx);
    let queries: Arc<std::sync::Mutex<Vec<(Option<String>, Option<String>, Option<u64>)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let reads: Arc<std::sync::Mutex<Vec<(String, String, u64)>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded_queries = queries.clone();
    let recorded_reads = reads.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = Arc::new(move |query: TeamsFetchQuery| {
            recorded_queries.lock().unwrap().push((
                query.project_id.clone(),
                query.thread_id.clone(),
                query.thread_anchor_rowid,
            ));
            let some_project = query.project_id.clone().unwrap_or_else(|| "beta".to_owned());
            let snapshot = match (
                some_project.as_str(),
                query.thread_id.as_deref(),
                query.thread_anchor_rowid,
            ) {
                ("alpha", Some("release"), Some(42)) => reminder_snapshot(
                    "alpha",
                    "/work/alpha",
                    vec![thread("general", 0, None, None), thread("release", 3, Some("u1"), Some(42))],
                    "release",
                    vec![
                        chat_message(42, "u1", "release", "first unread"),
                        chat_message(43, "u2", "release", "later"),
                    ],
                    Some(42),
                ),
                ("alpha", Some("release"), None) => reminder_snapshot(
                    "alpha",
                    "/work/alpha",
                    vec![thread("general", 0, None, None), thread("release", 3, Some("u1"), Some(42))],
                    "release",
                    vec![chat_message(60, "newest", "release", "newest page")],
                    None,
                ),
                ("beta", Some("ops"), Some(7)) => reminder_snapshot(
                    "beta",
                    "/work/beta",
                    vec![thread("general", 0, None, None), thread("ops", 1, Some("b1"), Some(7))],
                    "ops",
                    vec![chat_message(7, "b1", "ops", "ops first unread")],
                    Some(7),
                ),
                ("beta", Some("ops"), None) => reminder_snapshot(
                    "beta",
                    "/work/beta",
                    vec![thread("general", 0, None, None), thread("ops", 1, Some("b1"), Some(7))],
                    "ops",
                    vec![chat_message(19, "bnewest", "ops", "ops newest page")],
                    None,
                ),
                _ => reminder_snapshot(
                    "beta",
                    "/work/beta",
                    vec![
                        thread("general", 0, None, None),
                        thread("ops", 1, Some("b1"), Some(7)),
                        thread("release", 3, Some("u1"), Some(42)),
                    ],
                    "general",
                    vec![chat_message(1, "bgeneral", "general", "beta general")],
                    None,
                ),
            };
            TeamsFetchResult {
                endpoint: Some(endpoint.clone()),
                online: true,
                snapshot: Ok(snapshot),
                matches: Vec::new(),
            }
        });
        panel.mark_thread_read_fn = Arc::new(move |project, thread, _member, tail| {
            recorded_reads.lock().unwrap().push((project.to_owned(), thread.to_owned(), tail));
            Ok(crate::teams::ThreadReadCursor {
                thread_id: thread.to_owned(),
                member_id: "human".to_owned(),
                last_rowid: tail,
                updated_at: None,
                unread_count: 0,
            })
        });
        panel.set_active(true, Some(PathBuf::from("/work/beta")), cx);
    });
    wait_labeled(window, "initial overview", |window| {
        window.debug_bounds("teams-create-empty").is_some() || window.debug_bounds("teams-hero").is_some()
    });
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.project.as_ref().map(|p| p.id.as_str()), Some("beta"));
        assert_eq!(panel.selected_thread_id, "general");
    });

    // Cross-project + cross-channel reminder: alpha's release channel.
    click_labeled(window, "open command center", "teams-command-center");
    click_labeled(window, "first reminder jump", "command-open-alpha-r1");
    wait_labeled(window, "anchored first unread", |window| window.debug_bounds("teams-message-u1").is_some());
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.project.as_ref().map(|p| p.id.as_str()), Some("alpha"));
        assert_eq!(panel.selected_thread_id, "release");
        assert_eq!(panel.segment, Segment::Messages);
        assert!(panel.in_conversation);
        assert_eq!(panel.chat_anchor_rowid, Some(42));
        assert_eq!(panel.data.thread_anchor_rowid, Some(42));
        assert_eq!(panel.data.active_thread_id.as_deref(), Some("release"));
        assert!(!panel.chat_at_tail, "an anchored page is not the live tail");
        let thread = panel.data.threads.iter().find(|t| t.id == "release").unwrap();
        assert_eq!(thread.unread_count, 3, "the anchored first-unread page keeps unread");
        // The jump fetched project alpha (not the current beta) and then its
        // anchored page starting at rowid 42, beyond the newest page.
        let queries = queries.lock().unwrap();
        assert!(queries.iter().any(|(project, thread, anchor)| {
            project.as_deref() == Some("alpha")
                && thread.as_deref() == Some("release")
                && *anchor == Some(42)
        }));
    });
    assert!(
        window.debug_bounds("teams-message-newest").is_none(),
        "the newest page is replaced by the anchored page"
    );
    assert!(reads.lock().unwrap().is_empty(), "revealing unread must not clear it");

    // Leave the conversation for the list (the right-sidebar header returns)
    // and jump again to beta's ops channel from the same reminder entry.
    click_labeled(window, "back to discussion list", "teams-chat-back");
    click_labeled(window, "open command center again", "teams-command-center");
    click_labeled(window, "second reminder jump", "command-open-beta-r2");
    wait_labeled(window, "same-project anchored first unread", |window| window.debug_bounds("teams-message-b1").is_some());
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.project.as_ref().map(|p| p.id.as_str()), Some("beta"));
        assert_eq!(panel.selected_thread_id, "ops");
        assert_eq!(panel.chat_anchor_rowid, Some(7));
        assert_eq!(panel.data.active_thread_id.as_deref(), Some("ops"));
        assert!(!panel.chat_at_tail);
    });
    assert!(reads.lock().unwrap().is_empty(), "reminder jumps keep unread until the live tail is read");
}
