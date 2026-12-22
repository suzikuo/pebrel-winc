use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const CATALOG: &str = r#"{
    "default_template":"fixture", "templates":[{"id":"fixture","name":"Fixture roster",
    "members":[{"id":"lead","role":"Coordinator","cli":"pi","model":"default"}]}],
    "clis":[{"id":"pi","models":["default"]}]
}"#;
const CREATED: &str =
    r#"{"ok":true,"project":{"id":"new-team","root":"F:/work/orch"},"team_initialized":true}"#;

fn serve_wizard() -> (HubEndpoint, mpsc::Receiver<serde_json::Value>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = HubEndpoint { url: format!("http://{}", listener.local_addr().unwrap()) };
    let (tx, rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        for expected in [
            "GET /api/templates",
            "POST /api/projects/init",
            "GET /api/templates",
            "POST /api/projects/init",
        ] {
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    },
                    Err(error) => panic!("waiting for {expected}: {error}"),
                }
            };
            // Winsock inherits the nonblocking listener mode on accepted sockets.
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            assert!(first.starts_with(expected), "{first}");
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let response = if expected.starts_with("GET") {
                CATALOG
            } else {
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                let request: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let start = request["start_now"] == true;
                tx.send(request).unwrap();
                if start {
                    r#"{"ok":true,"project":{"id":"new-team","root":"F:/work/orch"},"team_initialized":true,"start":{"ok":true}}"#
                } else {
                    CREATED
                }
            };
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        }
    });
    (endpoint, rx, service)
}

fn wait_for(window: &mut VisualTestContext, predicate: impl Fn(&mut VisualTestContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        draw(window);
        if predicate(window) {
            return;
        }
        assert!(Instant::now() < deadline, "team wizard did not update");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
fn create_team_actions_use_the_catalog_and_select_the_created_project(cx: &mut TestAppContext) {
    let (endpoint, requests, service) = serve_wizard();
    let (panel, window) = open(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = Arc::new(move |query| TeamsFetchResult {
            endpoint: Some(endpoint.clone()),
            online: true,
            snapshot: Ok(query
                .project_id
                .map(|id| project_snapshot(&id, "F:/work/orch"))
                .unwrap_or_default()),
            matches: Vec::new(),
        });
        panel.set_context(Some(42), None, Some("Current group".to_owned()));
        panel.set_active(true, Some(PathBuf::from("F:/work/orch")), cx);
    });
    for (start, entry, action) in [
        (false, "teams-create-empty", "team-create-submit"),
        (true, "teams-create-header", "team-create-submit-start"),
    ] {
        draw(window);
        let button = window.debug_bounds(entry).unwrap();
        window.simulate_click(button.center(), Modifiers::default());
        wait_for(window, |window| window.debug_bounds("team-create-edit-roles").is_some());
        let button = window.debug_bounds(action).unwrap();
        window.simulate_click(button.center(), Modifiers::default());
        wait_for(window, |window| window.debug_bounds("teams-create-form").is_none());
        let request = requests.try_recv().unwrap();
        assert_eq!(request["root"], "F:/work/orch");
        assert_eq!(request["group"], "Current group");
        assert_eq!(request["template"], "fixture");
        assert_eq!(request["start_now"], start);
        assert_eq!(request["coordinator_pane_id"].as_i64(), start.then_some(42));
        assert_eq!(request["members"], serde_json::json!([]));
        panel.update(window, |panel, _| {
            assert_eq!(panel.selected_project.as_deref(), Some("new-team"));
            assert_eq!(panel.segment == Segment::Messages, start);
            assert_eq!(panel.in_conversation, start);
        });
    }
    service.join().unwrap();
}

#[gpui::test]
fn offline_panel_offers_service_start_without_copying_commands(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| panel.fetch = offline_fetch(calls.clone()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-panel-content").is_some());
    assert!(window.debug_bounds("teams-empty").is_some());
    assert!(window.debug_bounds("teams-start-hub").is_some());
    assert!(window.debug_bounds("teams-copy-start").is_none());
    assert!(window.debug_bounds("teams-members-empty").is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
