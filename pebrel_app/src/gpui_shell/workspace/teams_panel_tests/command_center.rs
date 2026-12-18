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
                serde_json::json!({"messages":[{"id":"r1","project_id":"alpha","project_name":"Alpha",
                    "from_id":"pm","body":"QA complete","created_at":"2026-12-09T15:00:00.000Z","unread":!read}]})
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
