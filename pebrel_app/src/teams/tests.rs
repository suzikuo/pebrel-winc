use std::sync::{Arc, Mutex};

use super::{
    ApprovalDecision, HubClient, HubEndpoint, HubError, HttpResponse, ProjectSummary, SpawnCommand,
    StartOptions, Transport, discover_hub, spawn_app_window_with, spawn_hub_with,
};

#[derive(Clone, Default)]
struct Recorded(Arc<Mutex<Vec<(String, String, Option<Vec<u8>>)>>>);

impl Recorded {
    fn requests(&self) -> Vec<(String, String, Option<Vec<u8>>)> {
        self.0.lock().expect("recorded requests").clone()
    }
}

struct MockTransport {
    response: Result<HttpResponse, String>,
    recorded: Recorded,
}

impl Transport for MockTransport {
    fn execute(
        &self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, String> {
        self.recorded.0.lock().expect("recorded requests").push((
            method.to_owned(),
            url.to_owned(),
            body.map(<[u8]>::to_vec),
        ));
        match &self.response {
            Ok(response) => {
                Ok(HttpResponse { status: response.status, body: response.body.clone() })
            }
            Err(error) => Err(error.clone()),
        }
    }
}

fn ok_json(body: &str) -> Result<HttpResponse, String> {
    Ok(HttpResponse { status: 200, body: body.as_bytes().to_vec() })
}

fn client_with(response: Result<HttpResponse, String>) -> (HubClient, Recorded) {
    let recorded = Recorded::default();
    let transport = Arc::new(MockTransport { response, recorded: recorded.clone() });
    let endpoint = HubEndpoint { url: "http://127.0.0.1:4318/".to_owned() };
    (HubClient::with_transport(endpoint, transport), recorded)
}

fn write_hub(home: &std::path::Path, contents: &str) {
    let dir = home.join(".pebrel-orch");
    std::fs::create_dir_all(&dir).expect("hub dir");
    std::fs::write(dir.join("hub.json"), contents).expect("hub file");
}

#[test]
fn discovery_reads_loopback_url_from_hub_json() {
    let home = tempfile::tempdir().expect("home");
    write_hub(
        home.path(),
        r#"{"url":"http://127.0.0.1:4318","host":"127.0.0.1","port":4318,"registry":"x","started_at":"now","pid":7}"#,
    );
    let endpoint = discover_hub(Some(home.path())).expect("endpoint");
    assert_eq!(endpoint.url, "http://127.0.0.1:4318");

    write_hub(home.path(), r#"{"url":"http://localhost:4318/"}"#);
    assert_eq!(discover_hub(Some(home.path())).expect("localhost").url, "http://localhost:4318/");
}

#[test]
fn discovery_rejects_missing_corrupt_or_non_loopback() {
    let home = tempfile::tempdir().expect("home");
    assert!(discover_hub(Some(home.path())).is_none());

    write_hub(home.path(), "not json at all");
    assert!(discover_hub(Some(home.path())).is_none());

    write_hub(home.path(), r#"{"host":"127.0.0.1"}"#);
    assert!(discover_hub(Some(home.path())).is_none());

    write_hub(home.path(), r#"{"url":"http://example.com:4318"}"#);
    assert!(discover_hub(Some(home.path())).is_none());

    write_hub(home.path(), r#"{"url":"ftp://127.0.0.1:4318"}"#);
    assert!(discover_hub(Some(home.path())).is_none());
}

#[test]
fn projects_decode_with_missing_optional_fields() {
    let (client, recorded) = client_with(ok_json(
        r#"{"ok":true,"projects":[
            {"id":"p1","name":"Alpha","root":"F:/alpha","state":"running","members_total":3},
            {"id":"p2","name":"Beta","root":"F:/beta","state":"idle","daemon":null}
        ]}"#,
    ));
    let projects: Vec<ProjectSummary> = client.list_projects().expect("projects");
    assert_eq!(projects.len(), 2);
    assert_eq!(projects[0].members_total, 3);
    assert_eq!(projects[0].members_active, 0);
    assert!(projects[0].daemon.is_none());
    assert_eq!(projects[1].state, "idle");
    let request = &recorded.requests()[0];
    assert_eq!(request.0, "GET");
    assert_eq!(request.1, "http://127.0.0.1:4318/api/projects");
}

#[test]
fn pending_approvals_use_pending_filter() {
    let (client, recorded) =
        client_with(ok_json(r#"{"ok":true,"approvals":[{"id":"a1","risk":"high"}]}"#));
    let approvals = client.list_pending_approvals().expect("approvals");
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].risk, "high");
    assert_eq!(approvals[0].project_id, "");
    assert_eq!(recorded.requests()[0].1, "http://127.0.0.1:4318/api/approvals?status=pending");
}

#[test]
fn snapshot_decodes_members_and_jobs() {
    let (client, recorded) = client_with(ok_json(
        r#"{"seq":4,"members":[{"id":"be","role":"backend","is_coordinator":true}],
            "jobs":[{"id":"j1","state":"running"}],"pending_approvals":[]}"#,
    ));
    let snapshot = client.snapshot("proj").expect("snapshot");
    assert_eq!(snapshot.members.len(), 1);
    assert_eq!(snapshot.members[0].id, "be");
    assert_eq!(snapshot.members[0].state, "");
    assert!(snapshot.members[0].is_coordinator);
    assert_eq!(snapshot.jobs[0].title, "");
    assert_eq!(recorded.requests()[0].1, "http://127.0.0.1:4318/api/projects/proj/snapshot");
}

#[test]
fn snapshot_decodes_runs_recent_messages_and_rich_jobs() {
    let (client, _) = client_with(ok_json(
        r#"{"seq":7,
            "members":[],
            "runs":[
              {"id":"r1","title":"Run A","state":"running"},
              {"id":"r2","title":"Run B","state":"done"}
            ],
            "recent_messages":[
              {"id":"m1","thread_id":"t1","from_id":"pm","to_id":"be","kind":"chat",
               "body":"hi","status":"delivered","created_at":"2026-12-07T00:00:00Z"},
              {"id":"m2"}
            ],
            "jobs":[
              {"id":"j9","title":"Parity","state":"queued","run_id":"r1","role":"be","priority":73,
               "assigned_to":"be","created_at":"c","updated_at":"u","assigned_at":null,
               "depends_on":["j7","j8"]}
            ]}"#,
    ));
    let snapshot = client.snapshot("p").expect("snapshot");
    assert_eq!(snapshot.runs.len(), 2);
    assert_eq!(snapshot.runs[0].id, "r1");
    assert_eq!(snapshot.runs[1].title, "Run B");
    assert_eq!(snapshot.runs[1].state, "done");
    assert_eq!(snapshot.recent_messages.len(), 2);
    assert_eq!(snapshot.recent_messages[0].from_id, "pm");
    assert_eq!(snapshot.recent_messages[0].body, "hi");
    assert_eq!(snapshot.recent_messages[0].kind, "chat");
    assert_eq!(
        snapshot.recent_messages[0].created_at.as_deref(),
        Some("2026-12-07T00:00:00Z")
    );
    assert_eq!(snapshot.recent_messages[1].id, "m2");
    assert_eq!(snapshot.recent_messages[1].body, "");
    assert_eq!(snapshot.recent_messages[1].created_at, None);
    let job = &snapshot.jobs[0];
    assert_eq!(job.run_id, "r1");
    assert_eq!(job.role, "be");
    assert_eq!(job.priority, 73);
    assert_eq!(job.assigned_to.as_deref(), Some("be"));
    assert_eq!(job.created_at.as_deref(), Some("c"));
    assert_eq!(job.updated_at.as_deref(), Some("u"));
    assert_eq!(job.assigned_at, None);
    assert_eq!(job.depends_on, ["j7", "j8"]);
}

#[test]
fn snapshot_defaults_when_parity_fields_are_absent() {
    let (client, _) = client_with(ok_json(
        r#"{"members":[],"jobs":[{"id":"j1","title":"Old","state":"done"}]}"#,
    ));
    let snapshot = client.snapshot("p").expect("snapshot");
    assert!(snapshot.runs.is_empty());
    assert!(snapshot.recent_messages.is_empty());
    let job = &snapshot.jobs[0];
    assert_eq!(job.title, "Old");
    assert_eq!(job.priority, 0);
    assert_eq!(job.assigned_to, None);
    assert_eq!(job.assigned_at, None);
    assert!(job.depends_on.is_empty());
}

#[test]
fn decide_posts_wire_status_and_encodes_path_segments() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true,"approval":{}}"#));
    client
        .decide("proj 1", "app/2", ApprovalDecision::Allow, "looks safe")
        .expect("allow");
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "POST");
    assert_eq!(
        url,
        "http://127.0.0.1:4318/api/approvals/proj%201/app%2F2/decide"
    );
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body["status"], "allowed");
    assert_eq!(body["reason"], "looks safe");
    assert_eq!(body["decided_by"], "pebrel-app");

    let (client, recorded) = client_with(ok_json(r#"{"ok":true,"approval":{}}"#));
    client
        .decide("p", "a", ApprovalDecision::Deny, "")
        .expect("deny");
    let (_, _, body) = recorded.requests().remove(0);
    let body: serde_json::Value = serde_json::from_slice(&body.expect("body")).expect("json");
    assert_eq!(body["status"], "denied");
}

#[test]
fn non_2xx_maps_to_http_status_and_body_is_ignored() {
    let (client, _) =
        client_with(Ok(HttpResponse { status: 500, body: b"boom".to_vec() }));
    assert!(matches!(
        client.list_projects(),
        Err(HubError::Http(500))
    ));
    assert!(matches!(
        client.decide("p", "a", ApprovalDecision::Allow, ""),
        Err(HubError::Http(500))
    ));
}

#[test]
fn transport_failure_maps_to_unavailable() {
    let (client, _) = client_with(Err("connection refused".to_owned()));
    match client.list_pending_approvals() {
        Err(HubError::Unavailable(message)) => assert!(message.contains("connection refused")),
        other => panic!("unexpected result: {other:?}"),
    }
    assert!(!client.probe());
}

#[test]
fn malformed_json_maps_to_decode_error() {
    let (client, _) = client_with(ok_json("{not json"));
    assert!(matches!(client.list_projects(), Err(HubError::Decode(_))));
}

#[test]
fn probe_only_accepts_http_200() {
    let (client, recorded) = client_with(Ok(HttpResponse { status: 200, body: Vec::new() }));
    assert!(client.probe());
    assert_eq!(recorded.requests()[0].1, "http://127.0.0.1:4318/api/health");

    let (client, _) = client_with(Ok(HttpResponse { status: 503, body: Vec::new() }));
    assert!(!client.probe());
}

#[test]
fn start_project_posts_spawn_coordinator_only_by_default() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true}"#));
    client.start_project("proj", StartOptions::default()).expect("start");
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "POST");
    assert_eq!(url, "http://127.0.0.1:4318/api/projects/proj/start");
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body["spawn_coordinator"], serde_json::json!(false));
    assert!(body.get("coordinator_pane_id").is_none(), "unset pane must be omitted");
    assert!(body.get("group").is_none(), "unset group must be omitted");
}

#[test]
fn start_project_forwards_optional_fields_and_encodes_id() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true}"#));
    let opts = StartOptions {
        coordinator_pane_id: Some(12),
        group: Some("grp".to_owned()),
        spawn_coordinator: false,
    };
    client.start_project("proj 1", opts).expect("start");
    let (_, url, body) = recorded.requests().remove(0);
    assert_eq!(url, "http://127.0.0.1:4318/api/projects/proj%201/start");
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body["coordinator_pane_id"], 12);
    assert_eq!(body["group"], "grp");
    assert_eq!(body["spawn_coordinator"], serde_json::json!(false));

    let (client, recorded) = client_with(ok_json(r#"{"ok":true}"#));
    let opts = StartOptions { spawn_coordinator: true, ..StartOptions::default() };
    client.start_project("p", opts).expect("spawn");
    let (_, _, body) = recorded.requests().remove(0);
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body["spawn_coordinator"], serde_json::json!(true));
}

#[test]
fn stop_project_posts_empty_stop_body() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true,"stopped":true}"#));
    client.stop_project("proj 2").expect("stop");
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "POST");
    assert_eq!(url, "http://127.0.0.1:4318/api/projects/proj%202/stop");
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body, serde_json::json!({}));
}

#[test]
fn resolve_project_posts_absolute_root_and_returns_id() {
    let (client, recorded) = client_with(ok_json(
        r#"{"ok":true,"project_id":"pebrel-winc","root":"F:/MyProjects/Pebrel-winc","registered":true}"#,
    ));
    let id = client
        .resolve_project(std::path::Path::new(r"F:\MyProjects\Pebrel-winc"))
        .expect("resolve");
    assert_eq!(id.as_deref(), Some("pebrel-winc"));
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "POST");
    assert_eq!(url, "http://127.0.0.1:4318/api/projects/resolve");
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body["root"], r"F:\MyProjects\Pebrel-winc");
}

#[test]
fn resolve_project_returns_none_for_null_or_missing_id() {
    let (client, _) =
        client_with(ok_json(r#"{"ok":true,"project_id":null,"root":null,"registered":false}"#));
    assert_eq!(
        client.resolve_project(std::path::Path::new("C:/tmp")).expect("null id"),
        None
    );

    let (client, _) = client_with(ok_json(r#"{"ok":true,"registered":false}"#));
    assert_eq!(
        client.resolve_project(std::path::Path::new("C:/tmp")).expect("missing id"),
        None
    );
}

#[test]
fn resolve_project_maps_http_errors() {
    let (client, _) =
        client_with(Ok(HttpResponse { status: 500, body: b"boom".to_vec() }));
    assert!(matches!(
        client.resolve_project(std::path::Path::new("C:/tmp")),
        Err(HubError::Http(500))
    ));
}

#[test]
fn spawn_hub_builds_detached_command_and_propagates_errors() {
    let mut captured: Option<SpawnCommand> = None;
    spawn_hub_with(None, |command| {
        captured = Some(command.clone());
        Ok(())
    })
    .expect("spawn seam");
    let command = captured.expect("captured command");
    if cfg!(windows) {
        assert_eq!(command.program, "cmd");
        assert_eq!(command.args, ["/C", "start", "", "orch", "hub", "start"]);
    } else {
        assert_eq!(command.program, "orch");
        assert_eq!(command.args, ["hub", "start"]);
    }
    assert!(command.cwd.is_none());

    let home = tempfile::tempdir().expect("home");
    let mut with_home: Option<SpawnCommand> = None;
    spawn_hub_with(Some(home.path()), |command| {
        with_home = Some(command.clone());
        Ok(())
    })
    .expect("spawn seam");
    assert_eq!(with_home.expect("captured").cwd.as_deref(), Some(home.path()));

    let error = spawn_hub_with(None, |_| Err("orch not found".to_owned())).expect_err("error");
    assert!(error.contains("not found"));
}

#[test]
fn app_window_rejects_non_loopback_or_malformed_urls() {
    for url in [
        "https://example.com",
        "http://192.168.1.2:1",
        "https://127.0.0.1:4318",
        "http://example.com:4318",
        "http://127.0.0.1",
        "http://127.0.0.1:",
        "http://127.0.0.1:abc",
        "http://127.0.0.1:0",
        "ftp://127.0.0.1:4318",
        "http://[::1]:4318",
    ] {
        let mut called = false;
        let error = spawn_app_window_with(url, || None, |_| {
            called = true;
            Ok(())
        })
        .expect_err(url);
        assert_eq!(error, "invalid_url", "url: {url}");
        assert!(!called, "invalid url must never spawn: {url}");
    }
}

#[test]
fn app_window_builds_browser_command_without_spawning() {
    let url = "http://127.0.0.1:4318";
    let mut captured: Option<SpawnCommand> = None;
    let result = spawn_app_window_with(
        url,
        || Some(std::path::PathBuf::from("C:/fake/msedge.exe")),
        |command| {
            captured = Some(command.clone());
            Ok(())
        },
    );
    if cfg!(windows) {
        result.expect("windows command");
        let command = captured.expect("captured command");
        assert_eq!(command.program, "C:/fake/msedge.exe");
        assert_eq!(command.args, ["--app=http://127.0.0.1:4318", "--new-window"]);
        assert!(command.cwd.is_none());

        let error = spawn_app_window_with(url, || None, |_| panic!("must not launch"))
            .expect_err("missing browser");
        assert_eq!(error, "no_browser");
    } else {
        result.expect("xdg-open command");
        let command = captured.expect("captured command");
        assert_eq!(command.program, "xdg-open");
        assert_eq!(command.args, [url]);
        assert!(command.cwd.is_none());
    }

    let mut localhost: Option<SpawnCommand> = None;
    spawn_app_window_with(
        "http://localhost:4318/",
        || Some(std::path::PathBuf::from("C:/fake/msedge.exe")),
        |command| {
            localhost = Some(command.clone());
            Ok(())
        },
    )
    .expect("localhost command");
    if cfg!(windows) {
        assert_eq!(
            localhost.expect("captured").args,
            ["--app=http://localhost:4318/", "--new-window"]
        );
    } else {
        assert_eq!(localhost.expect("captured").args, ["http://localhost:4318/"]);
    }

    // A loopback URL may carry a path/query; only the authority is validated.
    let mut with_path: Option<SpawnCommand> = None;
    spawn_app_window_with(
        "http://127.0.0.1:4318/#/board?p=1",
        || Some(std::path::PathBuf::from("C:/fake/msedge.exe")),
        |command| {
            with_path = Some(command.clone());
            Ok(())
        },
    )
    .expect("path command");
    if cfg!(windows) {
        assert_eq!(
            with_path.expect("captured").args[0],
            "--app=http://127.0.0.1:4318/#/board?p=1"
        );
    } else {
        assert_eq!(
            with_path.expect("captured").args,
            ["http://127.0.0.1:4318/#/board?p=1"]
        );
    }

    let error = spawn_app_window_with(
        url,
        || Some(std::path::PathBuf::from("C:/fake/msedge.exe")),
        |_| Err("launch denied".to_owned()),
    )
    .expect_err("launcher error");
    assert_eq!(error, "launch denied");
}
