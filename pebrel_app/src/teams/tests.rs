use std::sync::{Arc, Mutex};

use super::{
    ApprovalDecision, HubClient, HubEndpoint, HubError, HttpResponse, ProjectSummary, Transport,
    discover_hub,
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
