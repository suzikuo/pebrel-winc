use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{
    ThreadChange,
    ApprovalConfigUpdate, ApprovalDecision, ApproverModel, CONNECT_TIMEOUT, DisbandOptions, HubClient,
    HubEndpoint, HubError, HttpResponse, NewTeamMember, READ_TIMEOUT, ProjectSummary, StartOptions,
    Transport, WRITE_TIMEOUT, board_tab_command_for, discover_hub, hub_tab_command_for,
    timeouts_for, valid_member_id,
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

#[test]
fn pending_projection_reads_only_and_resolves_explicit_members_and_batches() {
    use super::{PendingAction, PendingTarget};
    let (client, calls) = scripted_client(vec![
        ok_json(r#"{"member_id":"member","batch_version":7,"held_total":2,
            "messages":[{"id":"m","from_id":"human","thread_id":"old","thread_title":null,
                "summary":"note","body":"note","status":"held","held":true}],
            "page":{"next_cursor":"next"},"obligations":[],"current_turn":{"turn_epoch":2,"thread_id":"general"}}"#),
        ok_json(r#"{"member_id":"member","batch_version":7,"held_total":1,"processed":1,
            "changed":[{"message_id":"m","status":"queued"}]}"#),
        Ok(HttpResponse { status: 409, body: br#"{"error":"stale_batch_version","current_batch_version":8}"#.to_vec() }),
    ]);
    let page = client.pending_messages("p/q", "member", Some("old+cursor")).unwrap();
    assert_eq!(page.messages[0].thread_title, None);
    assert_eq!(page.current_turn.unwrap().turn_epoch, 2);
    let resolved = client.resolve_pending("p/q", "member", PendingAction::Resume,
        PendingTarget::Item { batch_version: 7, item_ids: ["m".into()] }).unwrap();
    assert_eq!(resolved.held_total, 1);
    assert_eq!(resolved.changed[0].status, "queued");
    assert_eq!(client.resolve_pending("p/q", "member", PendingAction::Skip,
        PendingTarget::Batch { batch_version: 7 }).unwrap_err(),
        HubError::Rejected { status: 409, message: "stale_batch_version".into() });
    let requests = calls.requests();
    assert_eq!(requests[0].0, "GET");
    assert!(requests[0].1.ends_with("/api/projects/p%2Fq/messages/pending?member_id=member&cursor=old%2Bcursor"));
    assert!(requests[0].2.is_none());
    let payload = |i: usize| serde_json::from_slice::<serde_json::Value>(requests[i].2.as_ref().unwrap()).unwrap();
    assert_eq!(requests[1].0, "POST");
    assert!(requests[1].1.ends_with("/messages/pending/resolve"));
    assert_eq!(payload(1), serde_json::json!({"member_id":"member","action":"resume","batch_version":7,"item_ids":["m"]}));
    assert_eq!(payload(2), serde_json::json!({"member_id":"member","action":"skip","batch_version":7}));
}

#[test]
fn agent_settings_and_clear_use_the_server_projections() {
    let (client, calls) = scripted_client(vec![
        ok_json(r#"{"current_live":{"cli":"pi","model":"live","mode":"auto","effort":"high"},
            "pending_next_start":{"cli":"qodercli","model":"next","mode":null,"effort":null}}"#),
        ok_json(r#"{"applied":"next_start","approver_model":{"effective_model":"review",
            "source":"config","editable":true,"apply_timing":"next_start"}}"#),
        ok_json(r#"{"thread_id":"general","cleared_rowid":42,"read_cursor_rowid":43,"unread_count":1}"#),
    ]);
    let agent = client.stage_next_start_agent("p", "lead", "qodercli", "next").unwrap();
    assert_eq!(agent.current_live.model.as_deref(), Some("live"));
    assert_eq!(agent.pending_next_start.unwrap().model.as_deref(), Some("next"));
    let config = client.set_approval_config("p", &ApprovalConfigUpdate {
        approver_model: Some("review".into()), ..Default::default()
    }).unwrap();
    let model = config.approver_model.unwrap();
    assert_eq!(model.apply_timing, "next_start");
    // Old projections without the new fields still deserialize and display.
    assert_eq!(model.configured_model, None);
    assert_eq!(model.http_enabled, None);
    assert_eq!(model.effective_model.as_deref(), Some("review"));
    assert_eq!(model.effective_runtime_model(), Some("review"));
    assert_eq!(model.configured_value(), "review");
    let cleared = client.clear_thread("p", "general", 40).unwrap();
    assert_eq!((cleared.cleared_rowid, cleared.read_cursor_rowid, cleared.unread_count), (42, 43, 1));
    let requests = calls.requests();
    assert!(requests[0].1.ends_with("/api/projects/p/members/lead/next-start-agent"));
    assert!(requests[1].1.ends_with("/api/projects/p/approval/config"));
    assert!(requests[2].1.ends_with("/api/projects/p/threads/general/clear"));
    assert_eq!((&*requests[0].0, &*requests[1].0, &*requests[2].0), ("POST", "PUT", "POST"));
    let payload = |i: usize| serde_json::from_slice::<serde_json::Value>(requests[i].2.as_ref().unwrap()).unwrap();
    assert_eq!(payload(0), serde_json::json!({"cli":"qodercli","model":"next"}));
    assert_eq!(payload(1), serde_json::json!({"approver_model":"review"}));
    assert_eq!(payload(2), serde_json::json!({"tail_rowid":40}));
}

#[test]
fn approver_projection_distinguishes_rules_approval_and_http_effective_model() {
    let parse = |raw: &str| serde_json::from_str::<ApproverModel>(raw).expect("projection");
    let rules = parse(r#"{"configured_model":null,"source":"none","http_enabled":false,
        "effective_model":null,"editable":true,"apply_timing":"hot","env_override":false}"#);
    assert!(rules.rules_only());
    assert_eq!(rules.effective_runtime_model(), None);
    assert_eq!(rules.configured_value(), "");
    assert!(!rules.has_configured_model());

    let model_only = parse(r#"{"configured_model":"qwen-max","source":"config","http_enabled":false,
        "effective_model":null,"editable":true,"apply_timing":"next_start","env_override":false}"#);
    assert!(model_only.rules_only());
    assert_eq!(model_only.effective_runtime_model(), None);
    assert_eq!(model_only.configured_value(), "qwen-max");
    assert!(model_only.has_configured_model());
    assert_eq!(model_only.apply_timing, "next_start");

    let http_default = parse(r#"{"configured_model":null,"source":"default","http_enabled":true,
        "effective_model":"deepseek-chat","editable":true,"apply_timing":"hot","env_override":false}"#);
    assert!(!http_default.rules_only());
    assert_eq!(http_default.effective_runtime_model(), Some("deepseek-chat"));
    assert_eq!(http_default.source, "default");

    let env_readonly = parse(r#"{"configured_model":"env-model","source":"env","http_enabled":true,
        "effective_model":"env-model","editable":false,"apply_timing":"restart","env_override":true}"#);
    assert!(!env_readonly.rules_only());
    assert!(!env_readonly.editable);
    assert!(env_readonly.env_override);
    assert_eq!(env_readonly.effective_runtime_model(), Some("env-model"));
    assert_eq!(env_readonly.configured_value(), "env-model");
}

#[test]
fn mark_thread_read_posts_rendered_tail_and_parses_cursor() {
    let (client, calls) = scripted_client(vec![
        ok_json(r#"{"ok":true,"cursor":{"thread_id":"a/b","member_id":"human","last_rowid":42,"updated_at":"2026-12-18T10:00:00.000Z","unread_count":0}}"#),
        ok_json(r#"{"ok":true,"cursor":{"thread_id":"other","member_id":"human","last_rowid":1,"unread_count":0}}"#),
        ok_json(r#"{"ok":true,"messages":[{"id":"m2","seq":42,"thread_id":"a/b"},{"id":"m3","seq":43,"thread_id":"a/b"}]}"#),
    ]);
    let cursor = client.mark_thread_read("p", "a/b", "human", 42).unwrap();
    assert_eq!(cursor.thread_id, "a/b");
    assert_eq!(cursor.member_id, "human");
    assert_eq!(cursor.last_rowid, 42);
    assert_eq!(cursor.unread_count, 0);
    let requests = calls.requests();
    assert_eq!(requests[0].0, "POST");
    assert!(requests[0].1.ends_with("/api/projects/p/threads/a%2Fb/read"));
    let payload: serde_json::Value = serde_json::from_slice(requests[0].2.as_ref().unwrap()).unwrap();
    assert_eq!(payload, serde_json::json!({"member_id":"human","upto_rowid":42}));
    // A cursor for another channel is rejected instead of being applied blindly.
    assert!(client.mark_thread_read("p", "a/b", "human", 42).is_err());
    // Missing tail or empty identifiers never reach the transport.
    assert!(client.mark_thread_read("p", "a/b", "  ", 42).is_err());
    assert!(client.mark_thread_read("p", "a/b", "human", 0).is_err());
    assert_eq!(calls.requests().len(), 2);
    let around = client.list_thread_messages_around("p", "a/b", 42).unwrap();
    assert_eq!(around.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![42, 43]);
    assert!(calls.requests()[2].1.ends_with("/api/projects/p/threads/a%2Fb/messages?around_rowid=42"));
}

#[test]
fn patch_group_settings_distinguishes_automatic_and_unchanged() {
    use super::ThreadPatch;
    let (client, calls) = scripted_client(vec![
        ok_json(r#"{"ok":true,"thread":{"id":"a/b","title":"设计","pinned_target_id":"pm"}}"#),
        ok_json(r#"{"ok":true,"thread":{"id":"a/b"}}"#),
        ok_json(r#"{"ok":true,"thread":{"id":"a/b"}}"#),
    ]);
    let result = client.patch_thread("p", "a/b", &ThreadPatch {
        title: Some("设计".into()), pinned_target_id: Some(Some("pm".into())),
    }).unwrap();
    assert_eq!(result.pinned_target_id.as_deref(), Some("pm"));
    assert_eq!(result.title, "设计");
    client.patch_thread("p", "a/b", &ThreadPatch {
        pinned_target_id: Some(None), ..Default::default()
    }).unwrap();
    client.patch_thread("p", "a/b", &ThreadPatch {
        title: Some("新名称".into()), ..Default::default()
    }).unwrap();
    let requests = calls.requests();
    let payload = |i: usize| serde_json::from_slice::<serde_json::Value>(requests[i].2.as_ref().unwrap()).unwrap();
    assert_eq!(requests[0].0, "PATCH");
    assert!(requests[0].1.ends_with("/api/projects/p/threads/a%2Fb"));
    assert_eq!(payload(0), serde_json::json!({"title":"设计","pinned_target_id":"pm"}));
    assert_eq!(payload(1), serde_json::json!({"pinned_target_id":null}));
    assert_eq!(payload(2), serde_json::json!({"title":"新名称"}));
}

#[test]
fn messages_accept_historical_context_or_missing_usage() {
    let old: super::Message = serde_json::from_str("{}").unwrap();
    assert_eq!((old.sender_ctx_tokens, old.sender_ctx_limit), (None, None));
    let msg: super::Message = serde_json::from_str(r#"{"sender_ctx_tokens":175000,"sender_ctx_limit":512000}"#).unwrap();
    assert_eq!((msg.sender_ctx_tokens, msg.sender_ctx_limit), (Some(175000), Some(512000)));
}

#[test]
fn member_stream_requests_tail_only_for_initial_cursor() {
    let (client, calls) = scripted_client(vec![
        ok_json(r#"{"member_id":"dev","seq":240,"events":[{"seq":240,"type":"text_delta"}]}"#),
        ok_json(r#"{"member_id":"dev","seq":310,"events":[{"seq":241,"type":"text_delta"}]}"#),
    ]);
    let first = client.member_stream("p", "dev", 0).unwrap();
    assert_eq!((first.seq, first.events[0].seq), (240, 240));
    let next = client.member_stream("p", "dev", first.seq).unwrap();
    assert_eq!((next.seq, next.events[0].seq), (310, 241));
    let requests = calls.requests();
    assert!(requests[0].1.ends_with("/members/dev/stream?since_seq=0&limit=200&tail=1"));
    assert!(requests[1].1.ends_with("/members/dev/stream?since_seq=240&limit=50"));
}

#[test]
fn routing_and_context_fields_are_optional_and_reset_checks_identity() {
    let old: super::ThreadInfo = serde_json::from_str("{}").unwrap();
    assert_eq!(old.default_target_id, None);
    let thread: super::ThreadInfo = serde_json::from_str(r#"{"default_target_id":"dev"}"#).unwrap();
    assert_eq!(thread.default_target_id.as_deref(), Some("dev"));
    let json = r#"{"last_input_tokens":28000,"context_limit_tokens":64000}"#;
    let member: super::Member = serde_json::from_str(json).unwrap();
    let page: super::StreamPage = serde_json::from_str(json).unwrap();
    assert_eq!((page.last_input_tokens, page.context_limit_tokens), (Some(28000), Some(64000)));
    assert_eq!((member.last_input_tokens, member.context_limit_tokens), (Some(28000), Some(64000)));
    let (client, calls) = scripted_client(vec![
        ok_json(r#"{"ok":true,"member_id":"dev"}"#),
        ok_json(r#"{"ok":true,"member_id":"pm"}"#),
        Ok(HttpResponse { status: 409, body: br#"{"error":"member_busy"}"#.to_vec() }),
    ]);
    client.reset_session("p", "dev").unwrap();
    assert_eq!(calls.requests()[0], ("POST".into(),
        "http://127.0.0.1:4318/api/projects/p/members/dev/reset-session".into(), Some(b"{}".to_vec())));
    assert!(matches!(client.reset_session("p", "dev"), Err(HubError::Decode(_))));
    assert!(matches!(client.reset_session("p", "dev"), Err(HubError::Rejected { status: 409, .. })));
}

fn ok_json(body: &str) -> Result<HttpResponse, String> {
    Ok(HttpResponse { status: 200, body: body.as_bytes().to_vec() })
}

#[test]
fn compact_and_context_limit_contracts_match_the_daemon_protocol() {
    let old: super::Member = serde_json::from_str("{}").unwrap();
    assert_eq!(old.configured_context_limit_tokens, None);
    assert!(!old.can_compact);
    let page: super::StreamPage = serde_json::from_str("{}").unwrap();
    assert_eq!(page.can_compact, None);
    let configured: super::Member = serde_json::from_str(
        r#"{"configured_context_limit_tokens":256000,"context_limit_tokens":256000,"can_compact":true}"#,
    ).unwrap();
    assert_eq!(configured.configured_context_limit_tokens, Some(256000));
    assert_eq!(configured.context_limit_tokens, Some(256000));
    assert!(configured.can_compact);
    let stream: super::StreamPage = serde_json::from_str(r#"{"can_compact":false}"#).unwrap();
    assert_eq!(stream.can_compact, Some(false));

    let (client, calls) = scripted_client(vec![
        ok_json(r#"{"ok":true,"member_id":"dev","action":"compact","context_id":"c"}"#),
        ok_json(r#"{"ok":true,"member_id":"dev","action":"new_session","context_id":"c"}"#),
        ok_json(r#"{"ok":true,"member_id":"dev"}"#),
        ok_json(r#"{"ok":true,"member":{"id":"lead","configured_context_limit_tokens":512000,"context_limit_tokens":512000},"restarted":false}"#),
        ok_json(r#"{"ok":true,"member":{"id":"lead","configured_context_limit_tokens":null,"context_limit_tokens":1000000},"restarted":false}"#),
    ]);
    client.compact_session("p", "dev").unwrap();
    assert!(matches!(client.compact_session("p", "dev"), Err(HubError::Decode(_))));
    assert!(matches!(client.compact_session("p", "dev"), Err(HubError::Decode(_))));
    let updated = client.update_member_context_limit("p", "lead", Some(512_000)).unwrap();
    assert_eq!(updated.configured_context_limit_tokens, Some(512_000));
    assert_eq!(updated.context_limit_tokens, Some(512_000));
    let cleared = client.update_member_context_limit("p", "lead", None).unwrap();
    assert_eq!(cleared.configured_context_limit_tokens, None);
    assert_eq!(cleared.context_limit_tokens, Some(1_000_000));
    let requests = calls.requests();
    let payload = |i: usize| {
        serde_json::from_slice::<serde_json::Value>(requests[i].2.as_ref().unwrap()).unwrap()
    };
    assert_eq!(requests[0].0, "POST");
    assert!(requests[0].1.ends_with("/api/projects/p/members/dev/reset-session"));
    assert_eq!(payload(0), serde_json::json!({"mode":"compact"}));
    assert_eq!(requests[3].0, "PATCH");
    assert!(requests[3].1.ends_with("/api/projects/p/members/lead"));
    assert_eq!(payload(3), serde_json::json!({"context_limit_tokens":512000}));
    assert_eq!(payload(4), serde_json::json!({"context_limit_tokens":null}));
    let (reject, _) = client_with(Ok(HttpResponse {
        status: 409,
        body: br#"{"error":"approver_protected"}"#.to_vec(),
    }));
    assert_eq!(
        reject.update_member_context_limit("p", "approver", Some(1)).unwrap_err(),
        HubError::Rejected { status: 409, message: "approver_protected".into() }
    );
}

fn client_with(response: Result<HttpResponse, String>) -> (HubClient, Recorded) {
    let recorded = Recorded::default();
    let transport = Arc::new(MockTransport { response, recorded: recorded.clone() });
    let endpoint = HubEndpoint { url: "http://127.0.0.1:4318/".to_owned() };
    (HubClient::with_transport(endpoint, transport), recorded)
}

struct ScriptedTransport {
    responses: Mutex<std::collections::VecDeque<Result<HttpResponse, String>>>,
    recorded: Recorded,
}

impl Transport for ScriptedTransport {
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
        self.responses
            .lock()
            .expect("scripted responses")
            .pop_front()
            .unwrap_or_else(|| Err("unexpected request".to_owned()))
    }
}

fn scripted_client(responses: Vec<Result<HttpResponse, String>>) -> (HubClient, Recorded) {
    let recorded = Recorded::default();
    let transport = Arc::new(ScriptedTransport {
        responses: Mutex::new(responses.into_iter().collect()),
        recorded: recorded.clone(),
    });
    let endpoint = HubEndpoint { url: "http://127.0.0.1:4318/".to_owned() };
    (HubClient::with_transport(endpoint, transport), recorded)
}

fn write_hub(home: &std::path::Path, contents: &str) {
    let dir = home.join(".pebrel-orch");
    std::fs::create_dir_all(&dir).expect("hub dir");
    std::fs::write(dir.join("hub.json"), contents).expect("hub file");
}

#[test]
fn reads_use_the_poll_deadline_and_writes_the_spawn_budget() {
    assert_eq!(timeouts_for("GET"), (CONNECT_TIMEOUT, READ_TIMEOUT));
    assert_eq!(timeouts_for("POST"), (CONNECT_TIMEOUT, WRITE_TIMEOUT));
    assert!(READ_TIMEOUT < WRITE_TIMEOUT, "polling must not reuse the spawn budget");
    assert!(
        WRITE_TIMEOUT >= Duration::from_secs(60),
        "a 20-30 s team start must not surface as a timeout"
    );
    assert!(
        CONNECT_TIMEOUT <= Duration::from_secs(5),
        "loopback connects fail fast"
    );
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
fn ephemeral_teams_decode_old_projects_and_only_use_temporary_routes() {
    let old: ProjectSummary = serde_json::from_str(r#"{"id":"legacy"}"#).unwrap();
    assert!(!old.ephemeral);
    let pane = super::EphemeralPaneInput {
        pane_id: 7,
        window_id: Some(2),
        ..Default::default()
    };
    let (client, calls) = scripted_client(vec![
        ok_json(r#"{"ok":true,"project_id":"a/b","project":{"id":"a/b","ephemeral":true}}"#),
        ok_json(r#"{"ok":true,"project_id":"a/b"}"#),
        ok_json(r#"{"ok":true,"project_id":"a/b","disbanded":true}"#),
        ok_json(r#"{"ok":true,"project_id":"other","disbanded":true}"#),
    ]);
    let team = client.create_ephemeral_team(None, &[pane], None).unwrap();
    assert!(team.ephemeral);
    let extra = super::EphemeralPaneInput { pane_id: 9, ..Default::default() };
    client.add_ephemeral_pane(&team.id, &extra).unwrap();
    client.disband_ephemeral_team(&team.id).unwrap();
    assert!(client.disband_ephemeral_team(&team.id).is_err());
    let requests = calls.requests();
    let body = |i: usize| {
        serde_json::from_slice::<serde_json::Value>(requests[i].2.as_ref().unwrap()).unwrap()
    };
    assert_eq!(requests[0].0, "POST");
    assert!(requests[0].1.ends_with("/api/ephemeral-teams"));
    assert_eq!(body(0), serde_json::json!({"panes":[{"pane_id":7,"window_id":2}]}));
    assert_eq!(requests[1].0, "POST");
    assert!(requests[1].1.ends_with("/api/ephemeral-teams/a%2Fb/panes"));
    assert_eq!(body(1), serde_json::json!({"panes":[{"pane_id":9}]}));
    assert_eq!(requests[2].0, "DELETE");
    assert!(requests[2].1.ends_with("/api/ephemeral-teams/a%2Fb"));
    assert!(requests[2].2.is_none());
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
    // Hub responses that predate the WSL runtime fields keep decoding: the
    // project stays a Windows-local one with a single implicit root.
    assert!(projects[0].roots.is_empty());
    assert_eq!(projects[0].runtime, None);
    assert_eq!(projects[0].wsl_distro, None);
    let request = &recorded.requests()[0];
    assert_eq!(request.0, "GET");
    assert_eq!(request.1, "http://127.0.0.1:4318/api/projects");
}

#[test]
fn projects_decode_wsl_runtime_roots_and_distro() {
    let (client, _) = client_with(ok_json(
        r#"{"ok":true,"projects":[
            {"id":"wsl-ubuntu-app","name":"app","runtime":"wsl",
             "wsl_distro":"Ubuntu-24.04",
             "root":"\\\\wsl.localhost\\Ubuntu-24.04\\home\\alice\\app",
             "roots":["\\\\wsl.localhost\\Ubuntu-24.04\\home\\alice\\app",
                      "\\\\wsl.localhost\\Ubuntu-24.04\\home\\alice\\lib"]}
        ]}"#,
    ));
    let projects: Vec<ProjectSummary> = client.list_projects().expect("projects");
    assert_eq!(projects.len(), 1);
    let project = &projects[0];
    assert_eq!(project.runtime.as_deref(), Some("wsl"));
    assert_eq!(project.wsl_distro.as_deref(), Some("Ubuntu-24.04"));
    assert_eq!(project.roots.len(), 2);
    assert!(project.roots[0].ends_with("home\\alice\\app"));
}

#[test]
fn reports_decode_host_path_and_keep_old_payloads_readable() {
    let (client, recorded) = client_with(ok_json(
        r#"{"ok":true,"runs":[
            {"run_id":"run1","reports":[
              {"name":"dev.md","size":12,"mtime":"m","path":"/home/a/app/report.md"},
              {"name":"qa.md","size":9,"path":"/home/a/app/qa.md",
               "host_path":"\\\\wsl.localhost\\Ubuntu\\home\\a\\app\\qa.md"}
            ]}
        ]}"#,
    ));
    let runs = client.list_reports("proj 1").expect("reports");
    assert_eq!(recorded.requests()[0].1, "http://127.0.0.1:4318/api/projects/proj%201/reports");
    let reports = &runs[0].reports;
    // An older hub only sends `path`; `host_path` defaults to `None`.
    assert_eq!(reports[0].path, "/home/a/app/report.md");
    assert_eq!(reports[0].host_path, None);
    assert_eq!(
        reports[1].host_path.as_deref(),
        Some("\\\\wsl.localhost\\Ubuntu\\home\\a\\app\\qa.md")
    );
}

#[test]
fn read_report_encodes_every_segment_and_returns_markdown() {
    let (client, recorded) = client_with(Ok(HttpResponse {
        status: 200,
        body: b"# Dev report\n".to_vec(),
    }));
    let text = client.read_report("proj 1", "20261208 run", "dev report.md").expect("report");
    assert_eq!(text, "# Dev report\n");
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "GET");
    assert_eq!(
        url,
        "http://127.0.0.1:4318/api/projects/proj%201/reports/20261208%20run/dev%20report.md"
    );
    assert!(body.is_none(), "reads carry no body");
}

#[test]
fn read_report_maps_http_transport_and_invalid_utf8_errors() {
    let (client, _) = client_with(Ok(HttpResponse { status: 404, body: Vec::new() }));
    assert_eq!(client.read_report("p", "r", "n.md"), Err(HubError::Http(404)));

    let (client, _) = client_with(Err("connect refused".to_owned()));
    assert_eq!(
        client.read_report("p", "r", "n.md"),
        Err(HubError::Unavailable("connect refused".to_owned()))
    );

    let (client, _) = client_with(Ok(HttpResponse { status: 200, body: vec![0xff, 0xfe] }));
    assert!(matches!(client.read_report("p", "r", "n.md"), Err(HubError::Decode(_))));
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
fn snapshot_decodes_member_transport_fields_and_approval_escalation() {
    let (client, _) = client_with(ok_json(
        r#"{"members":[{"id":"be","role":"研发","state":"running","rpc":true,
            "cli":"claude","model":"claude-sonnet-4"}],"jobs":[]}"#,
    ));
    let snapshot = client.snapshot("p").expect("snapshot");
    assert_eq!(snapshot.members[0].cli, "claude");
    assert_eq!(snapshot.members[0].model, "claude-sonnet-4");
    let (client, _) = client_with(ok_json(
        r#"{"ok":true,"mode":"auto-all","approval_mode":"auto-all",
            "escalation":{"timeout_sec":120,"unattended_mode":true,
            "effective_sec":120,"timeout_action":"deny"}}"#,
    ));
    let config = client.approval_config("p").expect("config");
    assert_eq!(config.mode, "auto-all");
    assert_eq!(config.escalation.timeout_sec, 120);
    assert!(config.escalation.unattended_mode);
    assert_eq!(config.escalation.timeout_action, "deny");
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
fn snapshot_decodes_recovery_and_scripts_summaries() {
    let (client, _) = client_with(ok_json(
        r#"{"members":[],
            "recovery_summary":{"enabled":true,"circuit_open_count":2,"active_cooldown_count":1,
              "recent_24h_count":3,
              "tripped":[{"job_id":"j1","member_id":"be","category":"script","rule_id":"r1",
                          "tripped_reason":"exit 1","tripped_at":"2026-12-08T01:00:00Z"}]},
            "scripts_summary":{"total":2,"running":1,"circuit_open":1,"stopped":0,
              "items":[
                {"id":"s1","name":"watch","entry":"node watch.js","mode":"daemon",
                 "status":"running","circuit_open":false,"enabled":true,
                 "trigger_count":4,"pid":1234,"last_error":""},
                {"id":"s2","entry":"cmd","status":"backoff","circuit_open":true,
                 "last_error":"boom"}
              ]}}"#,
    ));
    let snapshot = client.snapshot("p").expect("snapshot");
    let recovery = &snapshot.recovery_summary;
    assert!(recovery.enabled);
    assert_eq!(recovery.circuit_open_count, 2);
    assert_eq!(recovery.active_cooldown_count, 1);
    assert_eq!(recovery.recent_24h_count, 3);
    assert_eq!(recovery.tripped.len(), 1);
    assert_eq!(recovery.tripped[0].rule_id, "r1");
    assert_eq!(recovery.tripped[0].tripped_reason, "exit 1");
    let scripts = &snapshot.scripts_summary;
    assert_eq!((scripts.total, scripts.running, scripts.circuit_open), (2, 1, 1));
    assert_eq!(scripts.items.len(), 2);
    let first = &scripts.items[0];
    assert_eq!(first.name, "watch");
    assert_eq!(first.status, "running");
    assert_eq!(first.trigger_count, 4);
    assert_eq!(first.pid, Some(1234));
    let second = &scripts.items[1];
    assert_eq!(second.name, "");
    assert_eq!(second.entry, "cmd");
    assert!(second.circuit_open);
    assert_eq!(second.pid, None);
    assert_eq!(second.last_error, "boom");
}

#[test]
fn snapshot_defaults_watcher_summaries_on_an_old_hub() {
    let (client, _) = client_with(ok_json(r#"{"members":[],"jobs":[]}"#));
    let snapshot = client.snapshot("p").expect("old hub still decodes");
    assert!(!snapshot.recovery_summary.enabled);
    assert_eq!(snapshot.recovery_summary.circuit_open_count, 0);
    assert!(snapshot.recovery_summary.tripped.is_empty());
    assert_eq!(snapshot.scripts_summary.total, 0);
    assert!(snapshot.scripts_summary.items.is_empty());
    // Empty objects partially filled also fall back per field.
    let (client, _) = client_with(ok_json(
        r#"{"members":[],"recovery_summary":{},"scripts_summary":{"items":[{"id":"s"}]}}"#,
    ));
    let snapshot = client.snapshot("p").expect("partial decode");
    assert_eq!(snapshot.recovery_summary.recent_24h_count, 0);
    assert_eq!(snapshot.scripts_summary.items[0].status, "");
    assert!(!snapshot.scripts_summary.items[0].enabled);
}

#[test]
fn recovery_endpoints_post_the_contract_and_encode_the_project() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true}"#));
    client.toggle_recovery("proj 1", true).expect("toggle on");
    client.toggle_recovery("proj 1", false).expect("toggle off");
    client.reset_recovery("proj/2").expect("reset");
    let requests = recorded.requests();
    assert_eq!(requests.len(), 3);
    let (method, url, body) = &requests[0];
    assert_eq!(method, "POST");
    assert_eq!(url, "http://127.0.0.1:4318/api/projects/proj%201/recovery/toggle");
    let body: serde_json::Value = serde_json::from_slice(body.as_deref().expect("body")).expect("json");
    assert_eq!(body["enabled"], true);
    let (_, _, body) = &requests[1];
    let body: serde_json::Value = serde_json::from_slice(body.as_deref().expect("body")).expect("json");
    assert_eq!(body["enabled"], false);
    let (method, url, body) = &requests[2];
    assert_eq!(method, "POST");
    assert_eq!(url, "http://127.0.0.1:4318/api/projects/proj%2F2/recovery/reset");
    let body: serde_json::Value = serde_json::from_slice(body.as_deref().expect("body")).expect("json");
    assert_eq!(body["all"], true);
}

#[test]
fn script_endpoints_post_the_contract_and_encode_both_segments() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true}"#));
    client.start_script("proj", "rate/limit").expect("start");
    client.stop_script("proj", "s 1").expect("stop");
    client.reset_script("proj", "s2").expect("reset");
    let requests = recorded.requests();
    let urls: Vec<&str> = requests.iter().map(|(_, url, _)| url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "http://127.0.0.1:4318/api/projects/proj/scripts/rate%2Flimit/start",
            "http://127.0.0.1:4318/api/projects/proj/scripts/s%201/stop",
            "http://127.0.0.1:4318/api/projects/proj/scripts/s2/reset",
        ]
    );
    assert!(requests.iter().all(|(method, _, _)| method == "POST"));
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
fn restart_member_posts_empty_body_and_encodes_both_segments() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true,"restarted":true}"#));
    client.restart_member("proj 3", "m/1").expect("restart");
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "POST");
    assert_eq!(
        url,
        "http://127.0.0.1:4318/api/projects/proj%203/members/m%2F1/restart"
    );
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body, serde_json::json!({}));
}

#[test]
fn restart_member_maps_http_and_transport_errors() {
    let (client, _) =
        client_with(Ok(HttpResponse { status: 409, body: b"member is online".to_vec() }));
    assert!(matches!(
        client.restart_member("p", "m"),
        Err(HubError::Http(409))
    ));

    let (client, _) = client_with(Err("connection refused".to_owned()));
    match client.restart_member("p", "m") {
        Err(HubError::Unavailable(message)) => assert!(message.contains("connection refused")),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn stop_member_posts_empty_body_and_encodes_both_segments() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true,"stopped":true}"#));
    client.stop_member("proj 3", "m/1").expect("stop");
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "POST");
    assert_eq!(
        url,
        "http://127.0.0.1:4318/api/projects/proj%203/members/m%2F1/stop"
    );
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body, serde_json::json!({}));
}

#[test]
fn stop_member_maps_http_and_transport_errors() {
    let (client, _) = client_with(Ok(HttpResponse {
        status: 409,
        body: br#"{"ok":false,"error":"coordinator_protected"}"#.to_vec(),
    }));
    assert!(matches!(
        client.stop_member("p", "lead"),
        Err(HubError::Http(409))
    ));

    let (client, _) = client_with(Err("connection refused".to_owned()));
    match client.stop_member("p", "m") {
        Err(HubError::Unavailable(message)) => assert!(message.contains("connection refused")),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn bind_member_posts_the_pane_and_encodes_both_segments() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true,"pane_id":7}"#));
    client.bind_member("proj 3", "m/1", 7, Some(2)).expect("bind");
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "POST");
    assert_eq!(
        url,
        "http://127.0.0.1:4318/api/projects/proj%203/members/m%2F1/bind"
    );
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body, serde_json::json!({ "pane_id": 7, "window_id": 2 }));
}

#[test]
fn bind_member_omits_an_unknown_window_and_maps_errors() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true,"pane_id":7}"#));
    client.bind_member("p", "m", 7, None).expect("bind");
    let (_, _, body) = recorded.requests().remove(0);
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert!(body.get("window_id").is_none(), "unset window must be omitted");

    let (client, _) =
        client_with(Ok(HttpResponse { status: 404, body: b"pane_not_found".to_vec() }));
    assert!(matches!(client.bind_member("p", "m", 7, None), Err(HubError::Http(404))));
}

#[test]
fn resolve_project_posts_absolute_root_and_returns_id() {
    let (client, recorded) = client_with(ok_json(
        r#"{"ok":true,"project_id":"pebrel-winc","root":"F:/MyProjects/Pebrel-winc","registered":true}"#,
    ));
    let resolved = client
        .resolve_project(std::path::Path::new(r"F:\MyProjects\Pebrel-winc"))
        .expect("resolve");
    assert_eq!(resolved.project_id.as_deref(), Some("pebrel-winc"));
    assert_eq!(resolved.matches.len(), 1, "an old-style hub degrades to one match");
    assert_eq!(resolved.matches[0].project_id, "pebrel-winc");
    assert!(resolved.matches[0].name.is_empty());
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "POST");
    assert_eq!(url, "http://127.0.0.1:4318/api/projects/resolve");
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body["root"], r"F:\MyProjects\Pebrel-winc");
}

#[test]
fn resolve_project_parses_the_matches_array_in_hub_order() {
    let (client, _) = client_with(ok_json(
        r#"{"ok":true,"project_id":"repo-b","root":"F:/x/sub","registered":true,
            "matches":[
              {"project_id":"repo-b","name":"Repo B","root":"F:/x/sub","matched_root":"F:/x/sub"},
              {"project_id":"repo-a","name":"Repo A","root":"F:/x","matched_root":"F:/x"},
              {"project_id":"repo-c","name":"Repo C","root":"C:/y","matched_root":null}
            ]}"#,
    ));
    let resolved =
        client.resolve_project(std::path::Path::new("F:/x/sub")).expect("matches");
    assert_eq!(resolved.project_id.as_deref(), Some("repo-b"));
    let ids: Vec<&str> =
        resolved.matches.iter().map(|matched| matched.project_id.as_str()).collect();
    assert_eq!(ids, vec!["repo-b", "repo-a", "repo-c"]);
    assert_eq!(resolved.matches[0].matched_root.as_deref(), Some("F:/x/sub"));
    assert_eq!(resolved.matches[2].matched_root, None);
}

#[test]
fn resolve_project_returns_none_for_null_or_missing_id() {
    let (client, _) =
        client_with(ok_json(r#"{"ok":true,"project_id":null,"root":null,"registered":false}"#));
    let resolved = client.resolve_project(std::path::Path::new("C:/tmp")).expect("null id");
    assert_eq!(resolved.project_id, None);
    assert!(resolved.matches.is_empty());

    let (client, _) = client_with(ok_json(r#"{"ok":true,"registered":false}"#));
    let resolved = client.resolve_project(std::path::Path::new("C:/tmp")).expect("missing id");
    assert_eq!(resolved.project_id, None);
    assert!(resolved.matches.is_empty());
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
fn disband_project_posts_the_fixed_contract_and_parses_steps() {
    let (client, recorded) = client_with(ok_json(
        r#"{"ok":true,"project_id":"proj 1","disbanded":true,
            "steps":{
              "archive":{"status":"archived","path":"F:/bus/archive"},
              "daemon":{"status":"stopped","stopped":true},
              "panes":{"status":"closed","closed":[5,6],"already_closed":[3],"errors":[],"skipped":[]},
              "registry":{"status":"removed"}
            },
            "orphan_risk":false,
            "warnings":["pane 7 kept open"]}"#,
    ));
    let report = client
        .disband_project("proj 1", DisbandOptions::default())
        .expect("disband");
    let (method, url, body) = recorded.requests().remove(0);
    assert_eq!(method, "POST");
    assert_eq!(url, "http://127.0.0.1:4318/api/projects/proj%201/disband");
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body["confirm"], "proj 1");
    assert_eq!(body["close_panes"], serde_json::json!(true));
    assert_eq!(body["archive_team"], serde_json::json!(true));
    assert_eq!(body["force"], serde_json::json!(false));
    assert_eq!(body["delete_bus"], serde_json::json!(false));
    assert!(body.get("origin_pane_id").is_none(), "no pane id must be omitted");

    assert!(report.disbanded);
    assert_eq!(report.project_id, "proj 1");
    let panes = report.steps.panes.as_ref().expect("panes step");
    assert_eq!(panes.closed, [5, 6]);
    assert_eq!(panes.already_closed, [3]);
    assert_eq!(report.steps.archive.as_ref().and_then(|step| step.path.as_deref()), Some("F:/bus/archive"));
    assert!(report.steps.daemon.as_ref().is_some_and(|daemon| daemon.stopped));
    assert_eq!(report.warnings, ["pane 7 kept open"]);
    assert!(!report.orphan_risk);
}

#[test]
fn disband_project_forwards_delete_bus_and_origin_pane() {
    let (client, recorded) = client_with(ok_json(
        r#"{"ok":true,"project_id":"p","disbanded":true,"already":false,"steps":{}}"#,
    ));
    let opts = DisbandOptions { delete_bus: true, origin_pane_id: Some(9) };
    let report = client.disband_project("p", opts).expect("disband");
    assert!(report.disbanded);
    assert!(report.steps.panes.is_none(), "missing steps stay None");
    let (_, _, body) = recorded.requests().remove(0);
    let body: serde_json::Value =
        serde_json::from_slice(&body.expect("body")).expect("json body");
    assert_eq!(body["delete_bus"], serde_json::json!(true));
    assert_eq!(body["origin_pane_id"], 9);
}

#[test]
fn disband_project_parses_already_and_partial_502_body() {
    let (client, recorded) = client_with(ok_json(
        r#"{"ok":true,"project_id":"p","disbanded":false,"already":true,"steps":{}}"#,
    ));
    let report = client.disband_project("p", DisbandOptions::default()).expect("already");
    assert!(!report.disbanded);
    assert!(report.already);
    let (_, url, _) = recorded.requests().remove(0);
    assert_eq!(url, "http://127.0.0.1:4318/api/projects/p/disband");

    let (client, _) = client_with(Ok(HttpResponse {
        status: 502,
        body: br#"{"ok":false,"partial":true,"project_id":"p","error":"pane_close_failed",
                   "closeErrors":[{"pane_id":42,"error":"window gone"}],"steps":{}}"#
            .to_vec(),
    }));
    let report = client.disband_project("p", DisbandOptions::default()).expect("partial body");
    assert!(report.partial);
    assert!(!report.disbanded);
    assert_eq!(report.close_errors.len(), 1);
    assert_eq!(report.close_errors[0].pane_id, 42);
    assert_eq!(report.close_errors[0].error, "window gone");

    // A 502 without pane errors (e.g. unconfirmed WSL unmount) surfaces the real error via Err
    // so the existing UI error branch keeps the project visible and retryable.
    for (body, expected) in [
        (
            br#"{"ok":false,"partial":true,"retryable":true,"project_id":"p",
                "error":"wsl_host_unreachable",
                "steps":{"daemon":{"status":"degraded","stopped":false,"reason":"wsl_host_unreachable"},
                         "panes":{"status":"skipped","errors":[]}}}"#
                .as_slice(),
            "wsl_host_unreachable",
        ),
        (
            br#"{"ok":false,"partial":true,"retryable":true,"project_id":"p",
                "error":"wsl_host_start_timeout",
                "steps":{"daemon":{"status":"degraded","stopped":false,"reason":"wsl_host_start_timeout"}}}"#
                .as_slice(),
            "wsl_host_start_timeout",
        ),
        (
            br#"{"ok":false,"partial":true,"project_id":"p",
                "steps":{"daemon":{"status":"degraded","stopped":false,"reason":"wsl_host_unreachable"}}}"#
                .as_slice(),
            "wsl_host_unreachable",
        ),
    ] {
        let (client, _) = client_with(Ok(HttpResponse { status: 502, body: body.to_vec() }));
        assert_eq!(
            client.disband_project("p", DisbandOptions::default()),
            Err(HubError::Rejected { status: 502, message: expected.to_owned() })
        );
    }
}

#[test]
fn disband_project_rejects_missing_confirm_and_maps_other_errors() {
    let (client, _) = client_with(Ok(HttpResponse {
        status: 400,
        body: br#"{"ok":false,"error":"confirm_required"}"#.to_vec(),
    }));
    assert!(matches!(
        client.disband_project("p", DisbandOptions::default()),
        Err(HubError::Http(400))
    ));

    let (client, _) = client_with(Err("connection refused".to_owned()));
    assert!(matches!(
        client.disband_project("p", DisbandOptions::default()),
        Err(HubError::Unavailable(_))
    ));

    let (client, _) = client_with(ok_json(r#"{"ok":true,"unexpected":{"nested":true}}"#));
    let report = client.disband_project("p", DisbandOptions::default()).expect("unknown fields");
    assert!(report.ok);
    assert!(!report.disbanded && !report.already && !report.partial);
    assert!(report.steps.panes.is_none());
}

#[test]
fn board_tab_runs_the_skill_script_against_the_project_bus() {
    let node = Path::new("C:/fake/node.exe");
    let script = Path::new("C:/fake/board.mjs");
    let (name, program, args) = board_tab_command_for(script, node, "/work/orch/.agent-bus");
    assert_eq!(name, "board");
    assert_eq!(program, "C:/fake/node.exe");
    assert!(
        args.iter().any(|arg| arg.ends_with("board.mjs")),
        "the tab must run the actual board script, got {args:?}"
    );
    assert!(args.contains(&"--disable-warning=ExperimentalWarning".to_owned()));
    assert!(
        args.windows(2).any(|pair| pair == ["--bus", "/work/orch/.agent-bus"]),
        "the bus path must be passed explicitly, got {args:?}"
    );
}

#[cfg(windows)]
#[test]
fn wsl_unc_bus_paths_convert_back_to_guest_paths() {
    assert_eq!(
        super::wsl_unc_to_guest("\\\\wsl.localhost\\Ubuntu\\home\\a\\app\\.agent-bus"),
        Some(("Ubuntu".to_owned(), "/home/a/app/.agent-bus".to_owned()))
    );
    // The legacy `wsl$` spelling reaches the same guest path.
    assert_eq!(
        super::wsl_unc_to_guest("\\\\wsl$\\Ubuntu\\home\\a\\.agent-bus"),
        Some(("Ubuntu".to_owned(), "/home/a/.agent-bus".to_owned()))
    );
    assert_eq!(super::wsl_unc_to_guest(r"F:\work\.agent-bus"), None);
    assert_eq!(super::wsl_unc_to_guest(r"\\server\share\.agent-bus"), None);
}

#[test]
fn mentions_and_reply_share_one_thread_message() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true}"#));
    let message = "    @pm\n\n@dev 同步";
    client.send_thread_message_with_options(
        "p", "review", "all", message, "chat", Some("m1"), &["图.png".into()], false,
    ).unwrap();
    let requests = recorded.requests();
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(requests[0].2.as_ref().unwrap()).unwrap();
    assert_eq!(body["attachments"], serde_json::json!(["图.png"]));
    assert_eq!(body["reply_to"], "m1");
    assert_eq!(body["to_id"], "all");
    assert_eq!(body["body"], message);
}

#[test]
fn chat_message_posts_human_interjection_to_general_thread() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true,"message":{"id":"m1"}}"#));
    client.send_chat_message("proj 1", "be", "  hello team  ").expect("send");
    let requests = recorded.requests();
    assert_eq!(requests.len(), 1);
    let (method, url, body) = &requests[0];
    assert_eq!(method, "POST");
    assert!(url.ends_with("/api/projects/proj%201/messages"), "{url}");
    let payload: serde_json::Value =
        serde_json::from_slice(body.as_ref().expect("body")).expect("json");
    assert_eq!(
        payload,
        serde_json::json!({
            "thread_id": "general",
            "from_id": "human",
            "to_id": "be",
            "kind": "chat",
            "body": "hello team",
        })
    );
    assert!(matches!(
        client.send_chat_message("p", "be", "   "),
        Err(HubError::Rejected { status: 400, .. })
    ));
    assert!(matches!(
        client.send_chat_message("p", " ", "hi"),
        Err(HubError::Rejected { status: 400, .. })
    ));
    assert_eq!(recorded.requests().len(), 1, "empty messages never reach the hub");
}

#[test]
fn approval_config_update_puts_mode_and_policy() {
    let config = r#"{"ok":true,"mode":"auto-all","approval_mode":"auto-all",
        "escalation":{"timeout_sec":90,"unattended_mode":true,"effective_sec":90,
        "timeout_action":"deny"}}"#;
    let (client, recorded) = client_with(ok_json(config));
    let updated = client
        .set_approval_config(
            "proj",
            &ApprovalConfigUpdate {
                mode: Some("auto-all".to_owned()),
                timeout_sec: Some(90),
                unattended_mode: Some(true),
                ..Default::default()
            },
        )
        .expect("update");
    assert_eq!(updated.mode, "auto-all");
    assert_eq!(updated.escalation.timeout_sec, 90);
    assert!(updated.escalation.unattended_mode);
    let requests = recorded.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "PUT");
    assert!(requests[0].1.ends_with("/api/projects/proj/approval/config"));
    let payload: serde_json::Value =
        serde_json::from_slice(requests[0].2.as_ref().expect("body")).expect("json");
    assert_eq!(
        payload,
        serde_json::json!({
            "mode": "auto-all",
            "policy": {"escalation_timeout_sec": 90, "unattended_mode": true},
        })
    );

    let (client, recorded) = client_with(ok_json(config));
    client
        .set_approval_config(
            "proj",
            &ApprovalConfigUpdate { mode: Some("manual".to_owned()), ..Default::default() },
        )
        .expect("mode only");
    let requests = recorded.requests();
    let payload: serde_json::Value =
        serde_json::from_slice(requests[0].2.as_ref().expect("body")).expect("json");
    assert_eq!(payload, serde_json::json!({"mode": "manual"}));

    let (client, recorded) = client_with(ok_json(config));
    client
        .set_approval_config(
            "proj",
            &ApprovalConfigUpdate { timeout_sec: Some(0), ..Default::default() },
        )
        .expect("timeout only");
    let payload: serde_json::Value = serde_json::from_slice(
        recorded.requests()[0].2.as_ref().expect("body"),
    )
    .expect("json");
    assert_eq!(payload, serde_json::json!({"policy": {"escalation_timeout_sec": 0}}));

    let (client, recorded) = client_with(ok_json(config));
    assert!(matches!(
        client.set_approval_config("proj", &ApprovalConfigUpdate::default()),
        Err(HubError::Rejected { status: 400, .. })
    ));
    assert!(recorded.requests().is_empty());
}

#[test]
fn add_team_member_preserves_roster_and_binds_requested_pane() {
    let roster = r#"{"ok":true,"team":{"team_name":"Alpha","custom_flag":true,
        "members":[{"id":"lead","role":"CEO","cli":"claude","mode":"auto","effort":"high"}]}}"#;
    let (client, recorded) = scripted_client(vec![
        ok_json(roster),
        ok_json(r#"{"ok":true,"team":{"members":[]}}"#),
        ok_json(r#"{"ok":true,"member":{"id":"be"}}"#),
    ]);
    client
        .add_team_member(
            "proj",
            &NewTeamMember {
                id: " be ".to_owned(),
                role: "研发".to_owned(),
                cli: "qodercli".to_owned(),
                model: " default ".to_owned(),
                pane_id: Some(12),
                window_id: None,
            },
        )
        .expect("add member");
    let requests = recorded.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].0, "GET");
    assert!(requests[0].1.ends_with("/api/projects/proj/team"));
    assert_eq!(requests[1].0, "PUT");
    assert!(requests[1].1.ends_with("/api/projects/proj/team"));
    let payload: serde_json::Value =
        serde_json::from_slice(requests[1].2.as_ref().expect("team body")).expect("json");
    let team = &payload["team"];
    assert_eq!(team["team_name"], "Alpha");
    assert_eq!(team["custom_flag"], true);
    let members = team["members"].as_array().expect("members");
    assert_eq!(members.len(), 2);
    assert_eq!(members[0]["id"], "lead");
    let added = &members[1];
    assert_eq!(added["id"], "be");
    assert_eq!(added["role"], "研发");
    assert_eq!(added["cli"], "qodercli");
    assert_eq!(added["model"], "default");
    assert_eq!(added["mode"], "default");
    assert_eq!(added["effort"], "medium");
    assert_eq!(added["is_coordinator"], false);
    assert_eq!(added["is_approver"], false);
    assert_eq!(added["pane_id"], serde_json::Value::Null);
    assert_eq!(requests[2].0, "POST");
    assert!(requests[2].1.ends_with("/api/projects/proj/members/be/bind"));
    let bind_payload: serde_json::Value =
        serde_json::from_slice(requests[2].2.as_ref().expect("bind body")).expect("json");
    assert_eq!(bind_payload, serde_json::json!({"pane_id": 12}));
}

#[test]
fn add_team_member_roster_only_skips_bind_and_rejects_bad_input() {
    let roster = r#"{"ok":true,"team":{"team_name":"Alpha",
        "members":[{"id":"lead","role":"CEO","cli":"claude"}]}}"#;
    let member = NewTeamMember {
        id: "fe".to_owned(),
        role: "前端".to_owned(),
        cli: "qodercli".to_owned(),
        model: "default".to_owned(),
        pane_id: None,
        window_id: None,
    };
    let (client, recorded) = scripted_client(vec![ok_json(roster), ok_json(r#"{"ok":true}"#)]);
    client.add_team_member("proj", &member).expect("roster add");
    let requests = recorded.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].0, "PUT");
    assert!(requests[1].1.ends_with("/api/projects/proj/team"));

    let (client, recorded) = scripted_client(vec![ok_json(roster)]);
    let duplicate = NewTeamMember { id: "lead".to_owned(), ..member.clone() };
    assert!(matches!(
        client.add_team_member("proj", &duplicate),
        Err(HubError::Rejected { status: 409, .. })
    ));
    assert_eq!(recorded.requests().len(), 1, "duplicate ids never rewrite the roster");

    assert!(valid_member_id("dev-1_x"));
    assert!(!valid_member_id(""));
    assert!(!valid_member_id("bad id"));
    assert!(!valid_member_id("成员"));
    assert!(!valid_member_id(&"a".repeat(33)));

    let (client, recorded) = scripted_client(vec![]);
    let invalid = NewTeamMember { id: "bad id".to_owned(), ..member.clone() };
    assert!(matches!(
        client.add_team_member("proj", &invalid),
        Err(HubError::Rejected { status: 400, .. })
    ));
    let zero_pane = NewTeamMember { id: "new".to_owned(), pane_id: Some(0), ..member };
    assert!(matches!(
        client.add_team_member("proj", &zero_pane),
        Err(HubError::Rejected { status: 400, .. })
    ));
    assert!(recorded.requests().is_empty());
}

#[test]
fn hub_tab_runs_the_skill_script_in_the_foreground_without_a_console_launcher() {
    let node = Path::new("C:/fake/node.exe");
    let script = Path::new("C:/fake/orch.mjs");
    let (_, program, args) = hub_tab_command_for(script, node);
    assert_eq!(program, "C:/fake/node.exe");
    assert!(
        args.iter().any(|arg| arg.ends_with("orch.mjs")),
        "the tab must run the actual orch script, got {args:?}"
    );
    assert!(
        args.windows(2).any(|pair| pair == ["hub", "start"]),
        "the tab must start the hub, got {args:?}"
    );
    assert!(args.contains(&"--foreground".to_owned()), "foreground keeps the tab alive");
    assert_ne!(program, "cmd", "the console launcher must not wrap the hub");
    assert!(
        !args.iter().any(|arg| arg.eq_ignore_ascii_case("cmd")),
        "no cmd.exe in the launch argv, got {args:?}"
    );
}

#[test]
fn channel_and_im_fields_support_old_and_new_snapshots() {
    let member: super::Member = serde_json::from_str(r#"{"id":"lead","is_coordinator":true,"channel":"acp","supported_channels":["acp","pty"]}"#).unwrap();
    assert_eq!(member.channel.as_deref(), Some("acp"));
    assert_eq!(member.supported_channels, ["acp", "pty"]);
    let thread: super::ThreadInfo = serde_json::from_str(r#"{"unread_count":2,"last_message_preview":"你好","last_activity_at":"today"}"#).unwrap();
    assert_eq!(thread.unread_count, 2);
    assert_eq!(thread.last_message_preview.as_deref(), Some("你好"));
    assert_eq!(serde_json::from_str::<super::ThreadInfo>("{}").unwrap().unread_count, 0);
    let (client, recorded) = client_with(ok_json(r#"{"ok":true,"restarted":true}"#));
    assert!(client.set_member_channel("proj 1", "lead", "acp", true).unwrap());
    let calls = recorded.requests();
    assert_eq!(calls[0].0, "POST");
    assert!(calls[0].1.ends_with("/projects/proj%201/members/lead/channel"));
    let body: serde_json::Value = serde_json::from_slice(calls[0].2.as_ref().unwrap()).unwrap();
    assert_eq!(body, serde_json::json!({"channel":"acp", "restart":true}));
}

#[test]
fn thread_create_builds_protocol_participants_and_validates_inputs() {
    let roster = vec![
        super::Member {
            id: "lead".to_owned(),
            role: "CEO".to_owned(),
            is_coordinator: true,
            ..Default::default()
        },
        super::Member {
            id: "dev".to_owned(),
            role: "研发".to_owned(),
            ..Default::default()
        },
        super::Member {
            id: "qa".to_owned(),
            role: "测试".to_owned(),
            ..Default::default()
        },
    ];
    let (pair_roles, pair_mod) = super::build_protocol_participants(
        super::ThreadPreset::PairChat,
        &["lead".to_owned(), "dev".to_owned()],
        &roster,
    )
    .expect("pair-chat roles");
    assert_eq!(pair_roles.get("lead").map(String::as_str), Some("first"));
    assert_eq!(pair_roles.get("dev").map(String::as_str), Some("second"));
    assert_eq!(pair_mod, None);

    let (rev_roles, _) = super::build_protocol_participants(
        super::ThreadPreset::ReviewPair,
        &["dev".to_owned(), "qa".to_owned()],
        &roster,
    )
    .expect("review-pair roles");
    assert_eq!(rev_roles.get("dev").map(String::as_str), Some("impl"));
    assert_eq!(rev_roles.get("qa").map(String::as_str), Some("review"));

    let (brain_roles, brain_mod) = super::build_protocol_participants(
        super::ThreadPreset::Brainstorm,
        &["dev".to_owned(), "lead".to_owned()],
        &roster,
    )
    .expect("brainstorm roles");
    assert_eq!(brain_roles.get("dev").map(String::as_str), Some("participant"));
    assert_eq!(brain_mod.as_deref(), Some("lead"));

    let (client, recorded) = client_with(ok_json(
        r#"{"ok":true,"thread":{"id":"arch-1","title":"架构评审","kind":"protocol"},"protocol":{"thread_id":"arch-1","state":"implementing","revision":1,"protocol":"review-pair","terminals":["approved","aborted"],"current":{"owners":["dev"]}}}"#,
    ));
    let outcome = client
        .create_thread(
            "proj",
            &super::CreateThreadRequest {
                title: "架构评审".to_owned(),
                participant_ids: vec!["dev".to_owned(), "qa".to_owned()],
            },
            &roster,
        )
        .expect("create thread");
    assert_eq!(outcome.thread.id, "arch-1");
    assert_eq!(outcome.protocol.expect("protocol").state, "implementing");
    let requests = recorded.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "POST");
    assert!(requests[0].1.ends_with("/api/projects/proj/threads"));
    let payload: serde_json::Value =
        serde_json::from_slice(requests[0].2.as_ref().expect("body")).expect("json");
    assert!(payload.get("protocol").is_none());
    assert_eq!(payload["auto_start"], true);
    assert_eq!(payload["members"], serde_json::json!(["dev", "qa"]));

    assert!(matches!(
        client.create_thread(
            "proj",
            &super::CreateThreadRequest {
                title: "   ".to_owned(),
                participant_ids: vec!["dev".to_owned()],
            },
            &roster,
        ),
        Err(HubError::Rejected { status: 400, .. })
    ));
}

#[test]
fn human_override_edits_roster_and_guards_general() {
    let (client, recorded) = scripted_client(vec![ok_json(
        r#"{"ok":true,"protocol":{"thread_id":"chat","revision":5,"participants":{"qa":"participant"}}}"#,
    )]);
    let change = ThreadChange::Members {
        participants: [("qa".into(), "participant".into())].into(),
        moderator: Some("qa".into()),
    };
    let updated = client.human_override_thread("proj", "chat", 4, &change).unwrap();
    assert_eq!(updated.participants["qa"], "participant");
    let abort = ThreadChange::Decision { state: "aborted".into(), note: None };
    assert!(client.human_override_thread("proj", "general", 0, &abort).is_err());
    let requests = recorded.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].1.ends_with("/threads/chat/human_override"));
    let payload: serde_json::Value = serde_json::from_slice(requests[0].2.as_ref().unwrap()).unwrap();
    assert_eq!(payload, serde_json::json!({"revision":4,"participants":{"qa":"participant"},"moderator":"qa"}));
    let (client, recorded) = client_with(ok_json(r#"{"protocol":{"thread_id":"chat","revision":6}}"#));
    let invite = ThreadChange::Invite { members: vec!["dev".into()], remove: vec![] };
    client.human_override_thread("proj", "chat", 5, &invite).unwrap();
    let calls = recorded.requests();
    assert!(calls[0].1.ends_with("/threads/chat/members"));
    let body: serde_json::Value = serde_json::from_slice(calls[0].2.as_ref().unwrap()).unwrap();
    assert_eq!(body, serde_json::json!({"revision":5,"members":["dev"],"auto_start":true}));
}

#[test]
fn human_override_submits_revision_and_surfaces_conflict_errors() {
    let (client, recorded) = scripted_client(vec![
        ok_json(
            r#"{"ok":true,"protocol":{"thread_id":"t1","state":"approved","revision":5,"protocol":"review-pair","terminals":["approved","aborted"],"current":{"terminal":true,"owners":[]}}}"#,
        ),
        ok_json(r#"{"ok":true,"message":{"id":"m9"}}"#),
    ]);
    let updated = client
        .human_override_thread("proj", "t1", 4, &ThreadChange::Decision { state: "approved".into(), note: Some("确认采用方案 B".into()) })
        .expect("override");
    assert_eq!(updated.state, "approved");
    assert!(updated.is_terminal());
    let requests = recorded.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].1.ends_with("/api/projects/proj/threads/t1/human_override"));
    let payload: serde_json::Value =
        serde_json::from_slice(requests[0].2.as_ref().expect("body")).expect("json");
    assert_eq!(payload, serde_json::json!({"revision": 4, "state": "approved"}));
    assert!(requests[1].1.ends_with("/api/projects/proj/messages"));
    let msg_payload: serde_json::Value =
        serde_json::from_slice(requests[1].2.as_ref().expect("body")).expect("json");
    assert_eq!(msg_payload["thread_id"], "t1");
    assert_eq!(msg_payload["kind"], "decision");
    assert_eq!(msg_payload["to_id"], "all");
    assert_eq!(msg_payload["body"], "确认采用方案 B");

    let (client, recorded) = client_with(Ok(HttpResponse {
        status: 409,
        body: br#"{"ok":false,"error":"stale_protocol_revision"}"#.to_vec(),
    }));
    let err = client
        .human_override_thread("proj", "t1", 3, &ThreadChange::Decision { state: "approved".into(), note: Some("not sent".into()) })
        .expect_err("stale revision must fail");
    assert_eq!(
        err,
        HubError::Rejected { status: 409, message: "stale_protocol_revision".to_owned() }
    );
    assert_eq!(recorded.requests().len(), 1, "conflict must not post decision message");
}

#[test]
fn approval_config_and_member_model_updates_handle_applied_and_rejections() {
    let config = r#"{"ok":true,"mode":"auto-safe","approval_mode":"auto-safe","applied":"next_start","daemon_offline":true}"#;
    let (client, _) = client_with(ok_json(config));
    let updated = client
        .set_approval_config(
            "proj",
            &ApprovalConfigUpdate { mode: Some("auto-safe".to_owned()), ..Default::default() },
        )
        .expect("offline update");
    assert_eq!(updated.applied.as_deref(), Some("next_start"));

    let (client, _) = client_with(Ok(HttpResponse {
        status: 404,
        body: br#"{"ok":false,"error":"unknown_route"}"#.to_vec(),
    }));
    let err = client
        .set_approval_config(
            "proj",
            &ApprovalConfigUpdate { mode: Some("manual".to_owned()), ..Default::default() },
        )
        .expect_err("404 must fail");
    assert_eq!(
        err,
        HubError::Rejected { status: 404, message: "unknown_route".to_owned() }
    );

    let (client, recorded) = client_with(ok_json(r#"{"ok":true}"#));
    client.switch_member_model("proj", "dev", "codex", "gpt-5.2").expect("switch");
    let requests = recorded.requests();
    assert!(requests[0].1.ends_with("/api/projects/proj/members/dev/switch-agent"));
    let payload: serde_json::Value =
        serde_json::from_slice(requests[0].2.as_ref().expect("body")).expect("json");
    assert_eq!(payload, serde_json::json!({"cli": "codex", "model": "gpt-5.2"}));
}

#[test]
fn switch_cli_with_default_model_and_save_offline_roster() {
    let (client, recorded) = client_with(ok_json(r#"{"ok":true}"#));
    client.switch_member_model("proj", "dev", "pi", "default").unwrap();
    let payload: serde_json::Value =
        serde_json::from_slice(recorded.requests()[0].2.as_ref().unwrap()).unwrap();
    assert_eq!(payload, serde_json::json!({"cli":"pi", "model":"default"}));

    for cli in ["pi", "codex"] {
        let (client, recorded) = scripted_client(vec![
            ok_json(r#"{"team":{"members":[{"id":"dev","cli":"codex","model":"old","channel":"acp","rpc":false,"effort":"high","role":"dev"},{"id":"qa"}]}}"#),
            ok_json(r#"{"applied_to_daemon":false}"#),
        ]);
        let result = client.update_member_model_roster("proj", "dev", cli, "new").unwrap();
        assert!(matches!(result, super::MemberModelUpdateOutcome::SavedNextStart));
        let requests = recorded.requests();
        assert_eq!(requests[1].0, "PUT");
        let payload: serde_json::Value =
            serde_json::from_slice(requests[1].2.as_ref().unwrap()).unwrap();
        let members = &payload["team"]["members"];
        assert_eq!(members[0]["cli"], cli);
        assert_eq!(members[0]["model"], "new");
        assert_eq!(members[0]["role"], "dev");
        for key in ["channel", "rpc", "effort"] {
            assert_eq!(members[0].get(key).is_some(), cli == "codex");
        }
        assert_eq!(members[1], serde_json::json!({"id":"qa"}));
    }
}

#[test]
fn snapshot_decodes_activity_events_and_alerts_or_defaults() {
    let (client, _) = client_with(ok_json(
        r#"{"members":[],
            "activity_events":[
              {"id":"a1","seq":12,"ts":"2026-12-24T10:00:00Z","project_id":"proj",
               "member_id":"dev","category":"cache","kind":"cache_miss",
               "severity":"warning","active":false,"summary":"dev 可能发生缓存失效",
               "detail":{"idle_ms":4200,"prev_ctx":51000,"curr_ctx":98000}},
              {"id":"a2","seq":11,"ts":"2026-12-24T09:00:00Z","member_id":null,
               "category":"alert","kind":"approval_blocked","severity":"warning",
               "active":true,"summary":"团队 等待权限审批","detail":{"approval_id":"ap1"}},
              {"id":"a3","seq":10,"ts":"2026-12-24T08:00:00Z","category":"quantum"}
            ],
            "active_alerts":1}"#,
    ));
    let snapshot = client.snapshot("proj").expect("snapshot");
    assert_eq!(snapshot.active_alerts, 1);
    assert_eq!(snapshot.activity_events.len(), 3);
    let cache = &snapshot.activity_events[0];
    assert_eq!(cache.id, "a1");
    assert_eq!(cache.seq, 12);
    assert_eq!(cache.project_id, "proj");
    assert_eq!(cache.member_id.as_deref(), Some("dev"));
    assert_eq!(cache.category(), Some(crate::teams::ActivityCategory::Cache));
    assert!(!cache.active);
    assert_eq!(cache.detail.get("idle_ms"), Some(&serde_json::json!(4200)));
    let alert = &snapshot.activity_events[1];
    assert_eq!(alert.category(), Some(crate::teams::ActivityCategory::Alert));
    assert!(alert.active);
    assert_eq!(alert.member_id, None);
    // Unknown future categories stay readable and never match a toggle.
    assert_eq!(snapshot.activity_events[2].category(), None);
    // Hubs that predate the journal decode to the empty page.
    let (client, _) = client_with(ok_json(r#"{"members":[]}"#));
    let snapshot = client.snapshot("p").expect("snapshot");
    assert!(snapshot.activity_events.is_empty());
    assert_eq!(snapshot.active_alerts, 0);
    let empty: crate::teams::ActivityEvent = serde_json::from_str("{}").unwrap();
    assert_eq!(empty.seq, 0);
    assert!(!empty.active);
}

#[test]
fn all_activity_reads_the_aggregate_page() {
    let (client, recorded) = client_with(ok_json(
        r#"{"ok":true,
            "activity_events":[
              {"id":"x","seq":9,"ts":"2026-12-24T10:00:00Z","project_id":"beta",
               "member_id":"qa","category":"keepalive","kind":"refresh",
               "severity":"info","active":false,"summary":"qa 已保活"},
              {"id":"y","seq":8,"ts":"2026-12-24T09:30:00Z","project_id":"alpha",
               "category":"reset_compact","kind":"compact","severity":"info",
               "active":false,"summary":"dev 已压缩会话上下文"}
            ],
            "active_alerts":0}"#,
    ));
    let page = client.all_activity(50).expect("activity page");
    assert_eq!(page.activity_events.len(), 2);
    assert_eq!(page.activity_events[0].project_id, "beta");
    assert_eq!(
        page.activity_events[0].category(),
        Some(crate::teams::ActivityCategory::Keepalive)
    );
    assert_eq!(page.active_alerts, 0);
    let requests = recorded.requests();
    assert_eq!(requests[0].0, "GET");
    assert_eq!(requests[0].1, "http://127.0.0.1:4318/api/activity?limit=50");
}

mod approval_recovery;
