//! Local orch-hub client: discovery, read-only project/approval views and decisions.
//!
//! The hub trusts loopback callers, so no token is sent. Read polls keep a short
//! deadline while writes wait for the hub's own spawn budget, and failures map to
//! [`HubError`] instead of panicking; UI code keeps its last good snapshot on
//! error.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

mod approval_recovery;
mod member_settings;
pub use member_settings::{MemberAgentSelection, MemberSettingsUpdate, MemberSettingsResult};
mod command_center;
mod create;
mod ephemeral;
pub use ephemeral::EphemeralPaneInput;
mod cards;
mod threads;
mod polish;
pub use polish::{ApproverModel, ClearThread, HeldMember, HeldSummary, NextStartAgent, PendingAction, PendingTarget, PendingPage};
pub use cards::{
    CardAnswer, CardDraft, CardOption, CardQuestion, CardResponse, CardResult, CardResultAnswer,
    CardState, CardSubmitError, CardSubmitOutcome, CardValidationIssue, CardValidationKind,
    MessageCard, response_summary_pairs,
};
pub use command_center::{InboxMessage, InboxPage};
pub use approval_recovery::{
    ApprovalDecisionOutcome, ApprovalDelivery, ApprovalRecoveryAction, ApprovalRecoveryOutcome,
    ApprovalRecoveryResolution, PermissionIssue,
};
pub use create::{
    InitProjectOptions, InitProjectResult, TeamCli, TeamMemberOverride, TeamTemplateCatalog,
    TeamTemplateMember,
};
pub use threads::{
    CreateThreadOutcome, CreateThreadRequest, JointReview, MemberModelUpdateOutcome,
    ProtocolCurrentState, ThreadChange, ThreadInfo, ThreadPatch, ThreadPreset, ThreadProtocol,
    ThreadReadCursor,
    build_protocol_participants,
};

const HUB_FILE_DIR: &str = ".pebrel-orch";
const HUB_FILE_NAME: &str = "hub.json";
/// Writes (start / stop / restart / disband / bind / decide) answer only after
/// the hub's `team.mjs spawn`, which itself allows 90 s per member; a short
/// read-style deadline reported finished operations as
/// `hub unavailable: timeout: receive response`.
const WRITE_TIMEOUT: Duration = Duration::from_secs(90);
/// Read polls keep a tight deadline: the panel refetches on its own schedule, so
/// retrying a slow GET on the next tick beats stalling the drawer.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Loopback connects are local; waiting longer than this never helps.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;
const DECIDED_BY: &str = "pebrel-app";
const RECOVERY_DECIDED_BY: &str = "pebrel-app:recovery";

/// Where the local orch-hub answers; the UI supplies the fallback URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubEndpoint {
    pub url: String,
}

/// Options for `POST /api/projects/:id/start` (contract §4.2).
#[derive(Clone, Debug, Default)]
pub struct StartOptions {
    pub coordinator_pane_id: Option<i64>,
    pub group: Option<String>,
    pub spawn_coordinator: bool,
}

/// Options for `POST /api/projects/:id/disband` (spike §4.3). `close_panes`,
/// `archive_team` and `force` are fixed by the client contract: the panel never
/// asks for a force retry, so a partial failure always keeps the registry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisbandOptions {
    pub delete_bus: bool,
    /// Pane that triggered the request; the hub skips it when reclaiming panes.
    pub origin_pane_id: Option<i64>,
}

/// Read `~/.pebrel-orch/hub.json` and return its loopback endpoint.
///
/// A missing file, malformed JSON, an empty URL or a non-loopback target all
/// yield `None`, which lets the UI fall back to its default endpoint.
pub fn discover_hub(home: Option<&Path>) -> Option<HubEndpoint> {
    let home = home.map(Path::to_path_buf).or_else(default_home)?;
    let raw = std::fs::read_to_string(home.join(HUB_FILE_DIR).join(HUB_FILE_NAME)).ok()?;
    let parsed: HubFile = serde_json::from_str(&raw).ok()?;
    let url = parsed.url?.trim().to_owned();
    if url.is_empty() || !is_loopback_url(&url) {
        return None;
    }
    Some(HubEndpoint { url })
}

pub fn default_home() -> Option<PathBuf> {
    crate::platform::dirs::home_dir()
}

fn is_loopback_url(url: &str) -> bool {
    let rest = match url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) {
        Some(rest) => rest,
        None => return false,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next().unwrap_or_default()
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                host
            },
            _ => authority,
        }
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

#[derive(serde::Deserialize)]
struct HubFile {
    #[serde(default)]
    url: Option<String>,
}

/// The raw response shape every [`Transport`] must return.
#[derive(Clone, Debug)]
pub(crate) struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// HTTP seam so URL/method/body assertions never touch the network in tests.
pub(crate) trait Transport: Send + Sync {
    fn execute(&self, method: &str, url: &str, body: Option<&[u8]>)
    -> Result<HttpResponse, String>;
}

/// `(connect, io)` deadlines for one request: writes carry the spawn budget,
/// reads stay on the poll deadline.
pub(crate) fn timeouts_for(method: &str) -> (Duration, Duration) {
    if method == "GET" { (CONNECT_TIMEOUT, READ_TIMEOUT) } else { (CONNECT_TIMEOUT, WRITE_TIMEOUT) }
}

struct UreqTransport {
    read: ureq::Agent,
    write: ureq::Agent,
}

impl UreqTransport {
    fn new() -> Self {
        Self { read: agent_with(timeouts_for("GET").1), write: agent_with(timeouts_for("POST").1) }
    }

    fn agent(&self, method: &str) -> &ureq::Agent {
        if method == "GET" { &self.read } else { &self.write }
    }
}

fn agent_with(io_timeout: Duration) -> ureq::Agent {
    ureq::config::Config::builder()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(io_timeout))
        .timeout_recv_body(Some(io_timeout))
        .http_status_as_error(false)
        .build()
        .new_agent()
}

impl Transport for UreqTransport {
    fn execute(
        &self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, String> {
        let agent = self.agent(method);
        let response = match (method, body) {
            ("GET", _) => agent.get(url).call(),
            ("POST", Some(payload)) => {
                let req = agent.post(url).header("content-type", "application/json");
                if url.ends_with("/api/projects/init")
                    || url.ends_with("/threads")
                    || (url.contains("/threads/") && url.ends_with("/members"))
                    || url.ends_with("/channel")
                {
                    // Creation, invitations and channel switches can wait on seat startup.
                    req.config()
                        .timeout_recv_response(Some(Duration::from_secs(600)))
                        .build()
                        .send(payload)
                } else {
                    req.send(payload)
                }
            },
            ("PATCH", Some(payload)) => {
                agent.patch(url).header("content-type", "application/json").send(payload)
            },
            ("PUT", Some(payload)) => {
                agent.put(url).header("content-type", "application/json").send(payload)
            },
            ("DELETE", None) => agent.delete(url).call(),
            ("PUT", None) => agent.put(url).send_empty(),
            _ => return Err(format!("unsupported request {method}")),
        };
        let mut response = response.map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_vec()
            .map_err(|error| error.to_string())?;
        Ok(HttpResponse { status, body })
    }
}

#[derive(Clone)]
pub struct HubClient {
    endpoint: HubEndpoint,
    transport: Arc<dyn Transport>,
}

impl HubClient {
    pub fn new(endpoint: HubEndpoint) -> Self {
        Self { endpoint, transport: Arc::new(UreqTransport::new()) }
    }

    pub fn endpoint(&self) -> &HubEndpoint {
        &self.endpoint
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.endpoint.url.trim_end_matches('/'))
    }

    fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, HubError> {
        let response = self.execute("GET", &self.url(path), None)?;
        serde_json::from_slice(&response.body).map_err(|error| HubError::Decode(error.to_string()))
    }

    fn execute(
        &self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, HubError> {
        let response = self.transport.execute(method, url, body).map_err(HubError::Unavailable)?;
        if !(200..300).contains(&response.status) {
            return Err(HubError::Http(response.status));
        }
        Ok(response)
    }

    pub(crate) fn execute_with_rejection(
        &self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, HubError> {
        let response = self.transport.execute(method, url, body).map_err(HubError::Unavailable)?;
        if !(200..300).contains(&response.status) {
            #[derive(serde::Deserialize)]
            struct Rejection {
                message: Option<String>,
                error: Option<String>,
                detail: Option<String>,
            }
            let detail = serde_json::from_slice::<Rejection>(&response.body)
                .ok()
                .and_then(|failure| failure.message.or(failure.detail).or(failure.error))
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty());
            return Err(match detail {
                Some(message) => HubError::Rejected { status: response.status, message },
                None => HubError::Http(response.status),
            });
        }
        Ok(response)
    }

    pub fn rpc_session(
        &self,
        project: &str,
        member: &str,
        command: Option<serde_json::Value>,
    ) -> Result<RpcSession, HubError> {
        let path = format!(
            "/api/projects/{}/agent-sessions/{}",
            encode_path_segment(project),
            encode_path_segment(member)
        );
        #[derive(serde::Deserialize)]
        struct Response {
            session: RpcSession,
        }
        let response: Response = match command {
            None => self.get_json(&path)?,
            Some(body) => {
                let body = body.to_string();
                let response = self.execute("POST", &self.url(&path), Some(body.as_bytes()))?;
                serde_json::from_slice(&response.body)
                    .map_err(|error| HubError::Decode(error.to_string()))?
            },
        };
        Ok(response.session)
    }

    pub fn member_stream(
        &self,
        project: &str,
        member: &str,
        since: u64,
    ) -> Result<StreamPage, HubError> {
        let window = if since == 0 { "limit=200&tail=1" } else { "limit=50" };
        let path = format!(
            "/api/projects/{}/members/{}/stream?since_seq={since}&{window}",
            encode_path_segment(project),
            encode_path_segment(member)
        );
        let page: StreamPage = self.get_json(&path)?;
        if (!page.member_id.is_empty() && page.member_id != member)
            || page.events.iter().any(|e| !e.member_id.is_empty() && e.member_id != member)
        {
            return Err(HubError::Decode("成员不匹配".into()));
        }
        Ok(page)
    }

    fn session_maintenance_request(
        &self,
        project: &str,
        member: &str,
        mode: Option<&str>,
    ) -> Result<serde_json::Value, HubError> {
        let path = format!(
            "/api/projects/{}/members/{}/reset-session",
            encode_path_segment(project),
            encode_path_segment(member)
        );
        let body = match mode {
            Some(mode) => serde_json::json!({ "mode": mode }).to_string(),
            None => "{}".to_owned(),
        };
        let response = self.execute_with_rejection("POST", &self.url(&path), Some(body.as_bytes()))?;
        serde_json::from_slice(&response.body)
            .map_err(|error| HubError::Decode(error.to_string()))
    }

    pub fn reset_session(&self, project: &str, member: &str) -> Result<(), HubError> {
        let value = self.session_maintenance_request(project, member, None)?;
        let ok = value.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let member_id = value.get("member_id").and_then(serde_json::Value::as_str).unwrap_or_default();
        if !ok || member_id != member {
            return Err(HubError::Decode("未确认该成员的会话已重置".into()));
        }
        Ok(())
    }

    /// Explicitly compact one member's context (`{"mode":"compact"}`).
    pub fn compact_session(&self, project: &str, member: &str) -> Result<(), HubError> {
        let value = self.session_maintenance_request(project, member, Some("compact"))?;
        let ok = value.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let member_id = value.get("member_id").and_then(serde_json::Value::as_str).unwrap_or_default();
        let action = value.get("action").and_then(serde_json::Value::as_str);
        if !ok || member_id != member || action != Some("compact") {
            return Err(HubError::Decode("未确认该成员的上下文已压缩".into()));
        }
        Ok(())
    }

    pub fn probe(&self) -> bool {
        match self.transport.execute("GET", &self.url("/api/health"), None) {
            Ok(response) => response.status == 200,
            Err(_) => false,
        }
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectSummary>, HubError> {
        let response: ProjectsResponse = self.get_json("/api/projects")?;
        Ok(response.projects)
    }

    pub fn list_pending_approvals(&self) -> Result<Vec<Approval>, HubError> {
        let response: ApprovalsResponse = self.get_json("/api/approvals?status=pending")?;
        Ok(response.approvals)
    }

    /// Decided approvals whose ACP delivery is still blocked or whose permission
    /// request has no live approval card yet.
    pub fn list_recoverable_approvals(&self) -> Result<Vec<Approval>, HubError> {
        let response: ApprovalsResponse = self.get_json("/api/approvals?status=all")?;
        Ok(response.approvals.into_iter().filter(Approval::is_recoverable).collect())
    }

    /// Pending cards plus recoverable decided/blocked rows for the global
    /// approval surface, de-duplicated by project and approval id.
    pub fn list_actionable_approvals(&self) -> Result<Vec<Approval>, HubError> {
        let mut approvals = self.list_pending_approvals()?;
        let recoverable = self.list_recoverable_approvals().unwrap_or_default();
        for approval in recoverable {
            let duplicate = approvals.iter().any(|existing| {
                existing.project_id == approval.project_id && existing.id == approval.id
            });
            if !duplicate {
                approvals.push(approval);
            }
        }
        Ok(approvals)
    }

    /// Team journal events for the bound team, newest first (`/snapshot`).
    pub fn snapshot(&self, project_id: &str) -> Result<TeamSnapshot, HubError> {
        self.get_json(&format!("/api/projects/{}/snapshot", encode_path_segment(project_id)))
    }

    /// Aggregate activity across every team (`GET /api/activity`), newest
    /// first; feeds the all-teams timeline scope.
    pub fn all_activity(&self, limit: u32) -> Result<ActivityPage, HubError> {
        self.get_json(&format!("/api/activity?limit={limit}"))
    }

    /// Effective approval settings are available offline too (`daemon_offline`).
    pub fn approval_config(&self, project_id: &str) -> Result<ApprovalConfig, HubError> {
        self.get_json(&format!("/api/projects/{}/approval/config", encode_path_segment(project_id)))
    }

    /// Update approval mode/escalation settings (`PUT /approval/config`). The
    /// hub validates the payload and returns the effective config.
    pub fn set_approval_config(
        &self,
        project_id: &str,
        update: &ApprovalConfigUpdate,
    ) -> Result<ApprovalConfig, HubError> {
        let mut payload = serde_json::Map::new();
        if let Some(mode) = update.mode.as_deref() {
            payload.insert("mode".to_owned(), serde_json::json!(mode));
        }
        if let Some(model) = update.approver_model.as_deref() {
            payload.insert("approver_model".to_owned(), serde_json::json!(model));
        }
        let mut policy = serde_json::Map::new();
        if let Some(timeout_sec) = update.timeout_sec {
            policy.insert("escalation_timeout_sec".to_owned(), serde_json::json!(timeout_sec));
        }
        if let Some(unattended_mode) = update.unattended_mode {
            policy.insert("unattended_mode".to_owned(), serde_json::json!(unattended_mode));
        }
        if !policy.is_empty() {
            payload.insert("policy".to_owned(), serde_json::Value::Object(policy));
        }
        if payload.is_empty() {
            return Err(HubError::Rejected {
                status: 400,
                message: "approval update is empty".to_owned(),
            });
        }
        let body = serde_json::to_vec(&serde_json::Value::Object(payload))
            .map_err(|error| HubError::Decode(error.to_string()))?;
        let url =
            self.url(&format!("/api/projects/{}/approval/config", encode_path_segment(project_id)));
        let response = self.execute_with_rejection("PUT", &url, Some(&body))?;
        serde_json::from_slice(&response.body).map_err(|error| HubError::Decode(error.to_string()))
    }

    /// Send one direct chat/interjection into the team's general thread
    /// (`POST /api/projects/:id/messages`).
    pub fn send_chat_message(
        &self,
        project_id: &str,
        to_id: &str,
        body: &str,
    ) -> Result<(), HubError> {
        self.send_thread_message(project_id, "general", to_id, body, "chat", None, &[])
            .map(|_| ())
    }

    /// Append a member to the project roster and optionally bind it to a pane.
    /// The roster rewrite goes through `GET/PUT /team` so existing fields are
    /// preserved and the hub stays the single source of truth.
    pub fn add_team_member(
        &self,
        project_id: &str,
        member: &NewTeamMember,
    ) -> Result<(), HubError> {
        let id = member.id.trim();
        if !valid_member_id(id) {
            return Err(HubError::Rejected {
                status: 400,
                message: "invalid member id".to_owned(),
            });
        }
        let role = member.role.trim();
        let cli = member.cli.trim();
        let model = member.model.trim();
        let model = if model.is_empty() { "default" } else { model };
        if role.is_empty() || cli.is_empty() {
            return Err(HubError::Rejected {
                status: 400,
                message: "role and cli are required".to_owned(),
            });
        }
        if member.pane_id.is_some_and(|pane_id| pane_id <= 0) {
            return Err(HubError::Rejected { status: 400, message: "invalid pane id".to_owned() });
        }
        #[derive(serde::Deserialize)]
        struct TeamResponse {
            #[serde(default)]
            team: Option<serde_json::Value>,
        }
        let team_path = format!("/api/projects/{}/team", encode_path_segment(project_id));
        let response: TeamResponse = self.get_json(&team_path)?;
        let mut team = response.team.filter(serde_json::Value::is_object).ok_or_else(|| {
            HubError::Rejected { status: 404, message: "team not found".to_owned() }
        })?;
        let members = team
            .get_mut("members")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or_else(|| HubError::Rejected {
                status: 400,
                message: "team roster is not editable".to_owned(),
            })?;
        if members
            .iter()
            .any(|entry| entry.get("id").and_then(serde_json::Value::as_str) == Some(id))
        {
            return Err(HubError::Rejected {
                status: 409,
                message: "member id already exists".to_owned(),
            });
        }
        members.push(serde_json::json!({
            "id": id,
            "role": role,
            "cli": cli,
            "model": model,
            "mode": "default",
            "effort": "medium",
            "pane_id": null,
            "window_id": null,
            "worktree": null,
            "branch": null,
            "persona": "",
            "is_coordinator": false,
            "is_approver": false,
            "isolation": "none",
            "approve": "mailbox",
        }));
        let body = serde_json::to_vec(&serde_json::json!({ "team": team }))
            .map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&team_path);
        self.execute("PUT", &url, Some(&body))?;
        if let Some(pane_id) = member.pane_id {
            self.bind_member(project_id, id, pane_id, member.window_id)?;
        }
        Ok(())
    }

    /// Bind one member to the pane the user is looking at. The hub resolves the
    /// focused pane server-side; the Runtime verifies it before the binding lands.
    pub fn bind_member_current(&self, project_id: &str, member_id: &str) -> Result<(), HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/members/{}/bind",
            encode_path_segment(project_id),
            encode_path_segment(member_id)
        ));
        self.execute("POST", &url, Some(b"{}"))?;
        Ok(())
    }

    /// Markdown reports under `<bus>/v2/runs/<run>/`, grouped by run.
    pub fn list_reports(&self, project_id: &str) -> Result<Vec<ReportRun>, HubError> {
        let response: ReportsResponse =
            self.get_json(&format!("/api/projects/{}/reports", encode_path_segment(project_id)))?;
        Ok(response.runs)
    }

    /// Raw Markdown of one report
    /// (`GET /api/projects/:id/reports/:run_id/:name`). The fallback reader for
    /// reports whose host path is unreachable (WSL 9P down): the hub proxies the
    /// read through the WSL daemon instead of the app touching `\\wsl.localhost\`.
    pub fn read_report(
        &self,
        project_id: &str,
        run_id: &str,
        name: &str,
    ) -> Result<String, HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/reports/{}/{}",
            encode_path_segment(project_id),
            encode_path_segment(run_id),
            encode_path_segment(name)
        ));
        let response = self.execute("GET", &url, None)?;
        String::from_utf8(response.body).map_err(|error| HubError::Decode(error.to_string()))
    }

    /// Start (or resume) a project's team; reuses the current pane as CEO unless
    /// `spawn_coordinator` is set (contract §3/§4.2).
    pub fn start_project(&self, project_id: &str, opts: StartOptions) -> Result<(), HubError> {
        let mut payload = serde_json::json!({ "spawn_coordinator": opts.spawn_coordinator });
        if let Some(map) = payload.as_object_mut() {
            if let Some(pane_id) = opts.coordinator_pane_id {
                map.insert("coordinator_pane_id".to_owned(), serde_json::json!(pane_id));
            }
            if let Some(group) = opts.group {
                map.insert("group".to_owned(), serde_json::json!(group));
            }
        }
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&format!("/api/projects/{}/start", encode_path_segment(project_id)));
        self.execute("POST", &url, Some(&body))?;
        Ok(())
    }

    /// Stop a project's daemon (`POST /api/projects/:id/stop`).
    pub fn stop_project(&self, project_id: &str) -> Result<(), HubError> {
        let url = self.url(&format!("/api/projects/{}/stop", encode_path_segment(project_id)));
        self.execute("POST", &url, Some(b"{}"))?;
        Ok(())
    }

    /// Save a member channel and report whether the Hub restarted the member.
    pub fn set_member_channel(
        &self,
        project: &str,
        member: &str,
        channel: &str,
        restart: bool,
    ) -> Result<bool, HubError> {
        #[derive(serde::Deserialize)]
        struct ChannelResponse {
            ok: bool,
            #[serde(default)]
            restarted: bool,
            error: Option<String>,
        }

        let url = self.url(&format!(
            "/api/projects/{}/members/{}/channel",
            encode_path_segment(project),
            encode_path_segment(member)
        ));
        let body = serde_json::json!({"channel": channel, "restart": restart}).to_string();
        let response = self.execute_with_rejection("POST", &url, Some(body.as_bytes()))?;
        let result: ChannelResponse = serde_json::from_slice(&response.body)
            .map_err(|error| HubError::Decode(error.to_string()))?;
        if !result.ok {
            return Err(HubError::Rejected {
                status: response.status,
                message: result.error.unwrap_or_else(|| "member channel update rejected".into()),
            });
        }
        Ok(result.restarted)
    }

    /// Restart one offline member (`POST /api/projects/:id/members/:member/restart`).
    pub fn restart_member(&self, project_id: &str, member_id: &str) -> Result<(), HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/members/{}/restart",
            encode_path_segment(project_id),
            encode_path_segment(member_id)
        ));
        self.execute("POST", &url, Some(b"{}"))?;
        Ok(())
    }

    pub fn retry_member_quota(&self, project_id: &str, member_id: &str) -> Result<(), HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/members/{}/retry-quota",
            encode_path_segment(project_id),
            encode_path_segment(member_id)
        ));
        self.execute("POST", &url, Some(b"{}"))?;
        Ok(())
    }

    /// Stop one member: close its pane, requeue its running jobs and mark it
    /// offline (`POST /api/projects/:id/members/:member/stop`). The roster
    /// stays in team.json, so the member can be restarted later.
    pub fn stop_member(&self, project_id: &str, member_id: &str) -> Result<(), HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/members/{}/stop",
            encode_path_segment(project_id),
            encode_path_segment(member_id)
        ));
        self.execute("POST", &url, Some(b"{}"))?;
        Ok(())
    }

    /// Put one member on leave (`POST /api/projects/:id/members/:member/leave`):
    /// stops the member and writes `on_leave: true` to team.json so team startup
    /// skips this seat until manually brought back to work.
    pub fn leave_member(&self, project_id: &str, member_id: &str) -> Result<(), HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/members/{}/leave",
            encode_path_segment(project_id),
            encode_path_segment(member_id)
        ));
        self.execute("POST", &url, Some(b"{}"))?;
        Ok(())
    }

    /// Permanently dismiss one member (`POST /api/projects/:id/members/:member/dismiss`):
    /// stops the member, closes its pane, requeues jobs, and removes it from team.json.
    pub fn dismiss_member(&self, project_id: &str, member_id: &str) -> Result<(), HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/members/{}/dismiss",
            encode_path_segment(project_id),
            encode_path_segment(member_id)
        ));
        self.execute("POST", &url, Some(b"{}"))?;
        Ok(())
    }

    /// Bind one member to an existing pane without spawning a Tab
    /// (`POST /api/projects/:id/members/:member/bind`). Used to bring an
    /// offline coordinator back onto the user's current terminal.
    pub fn bind_member(
        &self,
        project_id: &str,
        member_id: &str,
        pane_id: i64,
        window_id: Option<i64>,
    ) -> Result<(), HubError> {
        let mut payload = serde_json::json!({ "pane_id": pane_id });
        if let Some(window_id) = window_id {
            payload["window_id"] = serde_json::json!(window_id);
        }
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&format!(
            "/api/projects/{}/members/{}/bind",
            encode_path_segment(project_id),
            encode_path_segment(member_id)
        ));
        self.execute("POST", &url, Some(&body))?;
        Ok(())
    }

    /// Toggle the project-wide native self-healing switch
    /// (`POST /api/projects/:id/recovery/toggle`). The daemon also accepts
    /// `PUT /recovery/config`; the dedicated POST keeps this call one-shot.
    pub fn toggle_recovery(&self, project_id: &str, enabled: bool) -> Result<(), HubError> {
        let body = serde_json::to_vec(&serde_json::json!({ "enabled": enabled }))
            .map_err(|error| HubError::Decode(error.to_string()))?;
        let url =
            self.url(&format!("/api/projects/{}/recovery/toggle", encode_path_segment(project_id)));
        self.execute("POST", &url, Some(&body))?;
        Ok(())
    }

    /// Clear every open recovery circuit (`POST /api/projects/:id/recovery/reset`).
    pub fn reset_recovery(&self, project_id: &str) -> Result<(), HubError> {
        let url =
            self.url(&format!("/api/projects/{}/recovery/reset", encode_path_segment(project_id)));
        self.execute("POST", &url, Some(b"{\"all\":true}"))?;
        Ok(())
    }

    /// Start one managed script (`POST /api/projects/:id/scripts/:script/start`).
    pub fn start_script(&self, project_id: &str, script_id: &str) -> Result<(), HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/scripts/{}/start",
            encode_path_segment(project_id),
            encode_path_segment(script_id)
        ));
        self.execute("POST", &url, Some(b"{}"))?;
        Ok(())
    }

    /// Stop one managed script (`POST /api/projects/:id/scripts/:script/stop`).
    pub fn stop_script(&self, project_id: &str, script_id: &str) -> Result<(), HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/scripts/{}/stop",
            encode_path_segment(project_id),
            encode_path_segment(script_id)
        ));
        self.execute("POST", &url, Some(b"{}"))?;
        Ok(())
    }

    /// Clear one script's circuit so it can be started again
    /// (`POST /api/projects/:id/scripts/:script/reset`).
    pub fn reset_script(&self, project_id: &str, script_id: &str) -> Result<(), HubError> {
        let url = self.url(&format!(
            "/api/projects/{}/scripts/{}/reset",
            encode_path_segment(project_id),
            encode_path_segment(script_id)
        ));
        self.execute("POST", &url, Some(b"{}"))?;
        Ok(())
    }

    /// Disband a project (`POST /api/projects/:id/disband`, hub-disband-api
    /// report). A `502 partial` still carries the step report, so it is decoded
    /// like a success and the caller decides from `partial`/`close_errors`.
    pub fn disband_project(
        &self,
        project_id: &str,
        opts: DisbandOptions,
    ) -> Result<DisbandResult, HubError> {
        let mut payload = serde_json::json!({
            "confirm": project_id,
            "close_panes": true,
            "archive_team": true,
            "force": false,
            "delete_bus": opts.delete_bus,
        });
        if let Some(pane_id) = opts.origin_pane_id {
            payload["origin_pane_id"] = serde_json::json!(pane_id);
        }
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&format!("/api/projects/{}/disband", encode_path_segment(project_id)));
        let response =
            self.transport.execute("POST", &url, Some(&body)).map_err(HubError::Unavailable)?;
        if !(200..300).contains(&response.status) && response.status != 502 {
            return Err(HubError::Http(response.status));
        }
        let report: DisbandResult = serde_json::from_slice(&response.body)
            .map_err(|error| HubError::Decode(error.to_string()))?;
        if response.status == 502
            && !report.ok
            && report.close_errors.is_empty()
            && report.steps.panes.as_ref().is_none_or(|panes| panes.errors.is_empty())
        {
            #[derive(serde::Deserialize)]
            struct FailureCode {
                #[serde(default)]
                error: Option<String>,
            }
            let message = serde_json::from_slice::<FailureCode>(&response.body)
                .ok()
                .and_then(|body| body.error)
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
                .or_else(|| {
                    report
                        .steps
                        .daemon
                        .as_ref()
                        .filter(|daemon| daemon.status == "degraded")
                        .and_then(|daemon| daemon.reason.as_deref())
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        .map(str::to_owned)
                });
            if let Some(message) = message {
                return Err(HubError::Rejected { status: response.status, message });
            }
        }
        Ok(report)
    }

    /// Ask the hub to map one active-pane cwd to registered projects
    /// (`POST /api/projects/resolve`). The hub answers with every repo whose
    /// root contains the cwd, longest prefix first; hubs that predate the
    /// multi-repo contract only send `project_id`, which degrades to a single
    /// match so callers keep working.
    pub fn resolve_project(&self, root: &Path) -> Result<ResolvedProject, HubError> {
        let payload = serde_json::json!({ "root": root.to_string_lossy() });
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let response = self.execute("POST", &self.url("/api/projects/resolve"), Some(&body))?;
        let parsed: ResolveResponse = serde_json::from_slice(&response.body)
            .map_err(|error| HubError::Decode(error.to_string()))?;
        let mut matches = parsed.matches;
        if matches.is_empty() {
            if let Some(project_id) = parsed.project_id.clone() {
                matches.push(ProjectMatch { project_id, ..ProjectMatch::default() });
            }
        }
        let project_id =
            parsed.project_id.or_else(|| matches.first().map(|matched| matched.project_id.clone()));
        Ok(ResolvedProject { project_id, matches })
    }
}

/// Launch identity for the in-app "orch-hub" terminal tab.
///
/// The pane runs `node --disable-warning=ExperimentalWarning <orch.mjs> hub start
/// --foreground` directly through the PTY, so there is no external console and
/// the gateway log stays visible inside Pebrel. A missing script is an error the
/// panel surfaces instead of opening a dead tab.
pub fn hub_tab_launch(home: Option<&Path>) -> Result<crate::session::LaunchSession, String> {
    #[cfg(windows)]
    {
        let script = orch_script(home).ok_or_else(|| {
            "orch.mjs not found; install the skill or set PEBREL_ORCH_SCRIPT".to_owned()
        })?;
        let (name, program, args) = hub_tab_command_for(&script, &node_program());
        Ok(crate::session::LaunchSession::Command { name, program, args })
    }
    #[cfg(not(windows))]
    {
        let _ = home;
        Ok(crate::session::LaunchSession::Command {
            name: "orch".to_owned(),
            program: "orch".to_owned(),
            args: ["hub", "start", "--foreground"].map(str::to_owned).to_vec(),
        })
    }
}

/// Visible argv for the hub tab, split out so tests can assert the exact command
/// without spawning a process.
pub(crate) fn hub_tab_command_for(script: &Path, node: &Path) -> (String, String, Vec<String>) {
    (
        "orch".to_owned(),
        node.to_string_lossy().into_owned(),
        vec![
            "--disable-warning=ExperimentalWarning".to_owned(),
            script.to_string_lossy().into_owned(),
            "hub".to_owned(),
            "start".to_owned(),
            "--foreground".to_owned(),
        ],
    )
}

/// `~/.agents/skills/pebrel-multi-agent/v2/orch.mjs`; `PEBREL_ORCH_SCRIPT`
/// injects a replacement for tests and packaged layouts.
#[cfg(windows)]
fn orch_script(home: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PEBREL_ORCH_SCRIPT") {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    let home = home.map(Path::to_path_buf).or_else(default_home)?;
    let script =
        home.join(".agents").join("skills").join("pebrel-multi-agent").join("v2").join("orch.mjs");
    script.is_file().then_some(script)
}

/// Launch identity for the in-app "task board" terminal tab.
///
/// The pane runs `node --disable-warning=ExperimentalWarning <board.mjs> --bus
/// <bus>` directly so the TUI board lives in a normal Pebrel tab. WSL projects
/// are wrapped in `wsl.exe`, mirroring the board's own tab launcher: the login
/// shell resolves `$HOME` and Node, and the guest bus path is passed as a
/// positional argument (never re-quoted into shell text).
pub fn board_tab_launch(
    project: &ProjectSummary,
    home: Option<&Path>,
) -> Result<crate::session::LaunchSession, String> {
    let bus = project.bus.trim();
    if bus.is_empty() {
        return Err("project bus path is unknown".to_owned());
    }
    #[cfg(windows)]
    if project.runtime.as_deref() == Some("wsl") {
        return wsl_board_tab_launch(project, bus);
    }
    let script = board_script(home).ok_or_else(|| {
        "board.mjs not found; install the skill or set PEBREL_BOARD_SCRIPT".to_owned()
    })?;
    let (name, program, args) = board_tab_command_for(&script, &node_program(), bus);
    Ok(crate::session::LaunchSession::Command { name, program, args })
}

/// Visible argv for the board tab, split out so tests can assert the exact
/// command without spawning a process.
pub(crate) fn board_tab_command_for(
    script: &Path,
    node: &Path,
    bus: &str,
) -> (String, String, Vec<String>) {
    (
        "board".to_owned(),
        node.to_string_lossy().into_owned(),
        vec![
            "--disable-warning=ExperimentalWarning".to_owned(),
            script.to_string_lossy().into_owned(),
            "--bus".to_owned(),
            bus.to_owned(),
        ],
    )
}

/// `~/.agents/skills/pebrel-multi-agent/v2/board.mjs`, the sibling of the hub
/// script; `PEBREL_BOARD_SCRIPT` (or the `PEBREL_ORCH_SCRIPT` directory) injects
/// a replacement for tests and packaged layouts.
#[cfg(windows)]
fn board_script(home: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PEBREL_BOARD_SCRIPT") {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    if let Some(orch) = std::env::var_os("PEBREL_ORCH_SCRIPT") {
        let candidate = PathBuf::from(orch).with_file_name("board.mjs");
        return candidate.is_file().then_some(candidate);
    }
    let home = home.map(Path::to_path_buf).or_else(default_home)?;
    let script =
        home.join(".agents").join("skills").join("pebrel-multi-agent").join("v2").join("board.mjs");
    script.is_file().then_some(script)
}

/// Login-shell wrapper for a WSL board tab. Kept in sync with the skill's
/// `LOGIN_WRAP_SCRIPT`: restore hand-installed Node bins from `~/.bashrc`,
/// then exec the board with `$HOME` expanded and the guest bus as `$1`.
#[cfg(windows)]
const WSL_BOARD_SCRIPT: &str = r#"for _d in "$HOME/.local/bin" "$HOME/.npm-global/bin" "$HOME/.cargo/bin" "$HOME/.nvm/current/bin"; do
  [ -d "$_d" ] && case ":$PATH:" in *":$_d:"*) ;; *) PATH="$_d:$PATH" ;; esac
done
export PATH
exec node --disable-warning=ExperimentalWarning "$HOME/.agents/skills/pebrel-multi-agent/v2/board.mjs" --bus "$1""#;

/// `wsl.exe -d <distro> -- bash -lc <script> _ <guest_bus>`; the bus travels as
/// a positional argument so path characters never enter the shell text.
#[cfg(windows)]
pub(crate) fn wsl_board_command_for(distro: &str, guest_bus: &str) -> (String, Vec<String>) {
    let program = crate::platform::shell::wsl_executable().unwrap_or_else(|| "wsl.exe".to_owned());
    (
        program,
        vec![
            "-d".to_owned(),
            distro.to_owned(),
            "--".to_owned(),
            "bash".to_owned(),
            "-lc".to_owned(),
            WSL_BOARD_SCRIPT.to_owned(),
            "_".to_owned(),
            guest_bus.to_owned(),
        ],
    )
}

#[cfg(windows)]
fn wsl_board_tab_launch(
    project: &ProjectSummary,
    bus: &str,
) -> Result<crate::session::LaunchSession, String> {
    let (distro, guest_bus) = wsl_board_bus(project, bus)?;
    let (program, args) = wsl_board_command_for(&distro, &guest_bus);
    Ok(crate::session::LaunchSession::Command { name: "board".to_owned(), program, args })
}

/// Resolve the distro and guest-side bus path for a WSL project: either the bus
/// is already a Linux path (distro from the hub) or it is a `\\wsl.localhost\…`
/// UNC path we convert back.
#[cfg(windows)]
fn wsl_board_bus(project: &ProjectSummary, bus: &str) -> Result<(String, String), String> {
    if bus.starts_with('/') {
        let distro = project
            .wsl_distro
            .as_deref()
            .map(str::trim)
            .filter(|distro| !distro.is_empty())
            .ok_or_else(|| "WSL project is missing its distro".to_owned())?;
        return Ok((distro.to_owned(), bus.to_owned()));
    }
    wsl_unc_to_guest(bus).ok_or_else(|| format!("cannot resolve WSL bus path: {bus}"))
}

/// `\\wsl.localhost\<distro>\home\…` → `(<distro>, /home/…)`. Pure string work;
/// shares the path-key contract used for project matching.
#[cfg(windows)]
pub(crate) fn wsl_unc_to_guest(raw: &str) -> Option<(String, String)> {
    let slashed = raw.trim().replace('\\', "/");
    let rest = slashed.strip_prefix("//")?;
    let mut parts = rest.splitn(2, '/');
    let host = parts.next()?.to_ascii_lowercase();
    if host != "wsl.localhost" && host != "wsl$" {
        return None;
    }
    let mut tail = parts.next()?.splitn(2, '/');
    let distro = tail.next()?.trim();
    if distro.is_empty() {
        return None;
    }
    let guest = tail.next().unwrap_or_default();
    Some((distro.to_owned(), format!("/{guest}")))
}

/// PATH lookup first: Explorer-started GUI processes only inherit the user
/// PATH, which is where the Node installer registers `node.exe`.
#[cfg(windows)]
fn node_program() -> PathBuf {
    if let Some(path) = std::env::var_os("PEBREL_NODE").map(PathBuf::from) {
        if path.is_file() {
            return path;
        }
    }
    if let Some(search) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&search) {
            let candidate = directory.join("node.exe");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    for root in ["LOCALAPPDATA", "ProgramFiles"] {
        let Some(base) = std::env::var_os(root).map(PathBuf::from) else { continue };
        let candidate = base.join("Programs").join("nodejs").join("node.exe");
        if candidate.is_file() {
            return candidate;
        }
        let candidate = base.join("nodejs").join("node.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("node.exe")
}

/// Unix hosts run `node` from `PATH`.
#[cfg(not(windows))]
fn node_program() -> PathBuf {
    PathBuf::from("node")
}

/// `~/.agents/skills/pebrel-multi-agent/v2/board.mjs` on a Unix host;
/// `PEBREL_BOARD_SCRIPT` injects a replacement for tests and packaged layouts.
#[cfg(not(windows))]
fn board_script(home: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PEBREL_BOARD_SCRIPT") {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    let home = home.map(Path::to_path_buf).or_else(default_home)?;
    let script =
        home.join(".agents").join("skills").join("pebrel-multi-agent").join("v2").join("board.mjs");
    script.is_file().then_some(script)
}

#[cfg(test)]
impl HubClient {
    fn with_transport(endpoint: HubEndpoint, transport: Arc<dyn Transport>) -> Self {
        Self { endpoint, transport }
    }
}

/// Percent-encode one path segment; unreserved bytes stay readable for tests.
pub(crate) fn encode_path_segment(segment: &str) -> String {
    use std::fmt::Write as _;

    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte));
            },
            _ => {
                let _ = write!(encoded, "%{byte:02X}");
            },
        }
    }
    encoded
}

#[derive(serde::Deserialize)]
struct ProjectsResponse {
    #[serde(default)]
    projects: Vec<ProjectSummary>,
}

#[derive(serde::Deserialize)]
struct ApprovalsResponse {
    #[serde(default)]
    approvals: Vec<Approval>,
}

#[derive(serde::Deserialize)]
struct ReportsResponse {
    #[serde(default)]
    runs: Vec<ReportRun>,
}

/// One run folder under `<bus>/v2/runs`; reports are the markdown files inside.
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct ReportRun {
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub reports: Vec<ReportFile>,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct ReportFile {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub mtime: Option<String>,
    /// Absolute local path; opening it locally avoids re-downloading a report.
    #[serde(default)]
    pub path: String,
    /// Host-side path of the same file. WSL projects report
    /// `\\wsl.localhost\<distro>\…` here so the app can open a native tab
    /// without guessing; older hubs omit the field.
    #[serde(default)]
    pub host_path: Option<String>,
}

#[derive(serde::Deserialize)]
struct ResolveResponse {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    matches: Vec<ProjectMatch>,
}

/// One repo matched by `POST /api/projects/resolve`. `matched_root` is the
/// registry root that contained the queried cwd and is `None` when the match
/// came from a group fallback.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ProjectMatch {
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub root: String,
    #[serde(default)]
    pub matched_root: Option<String>,
}

/// Result of resolving one cwd. `project_id` mirrors `matches[0].project_id`
/// for the legacy single-repo contract.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedProject {
    pub project_id: Option<String>,
    pub matches: Vec<ProjectMatch>,
}

/// `POST /api/projects/:id/disband` response (spike §4.7). Unknown fields are
/// ignored; a `502 partial` body fills `partial` and `close_errors`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct DisbandResult {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub disbanded: bool,
    #[serde(default)]
    pub already: bool,
    #[serde(default)]
    pub partial: bool,
    #[serde(default)]
    pub steps: DisbandSteps,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default, rename = "closeErrors")]
    pub close_errors: Vec<DisbandPaneError>,
    #[serde(default)]
    pub orphan_risk: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct DisbandSteps {
    #[serde(default)]
    pub archive: Option<DisbandStep>,
    #[serde(default)]
    pub daemon: Option<DisbandDaemonStep>,
    #[serde(default)]
    pub panes: Option<DisbandPanesStep>,
    #[serde(default)]
    pub registry: Option<DisbandStep>,
    #[serde(default)]
    pub delete_bus: Option<DisbandStep>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct DisbandStep {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct DisbandDaemonStep {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub stopped: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct DisbandPanesStep {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub closed: Vec<i64>,
    #[serde(default)]
    pub already_closed: Vec<i64>,
    #[serde(default)]
    pub errors: Vec<DisbandPaneError>,
    #[serde(default)]
    pub skipped: Vec<DisbandSkippedPane>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct DisbandPaneError {
    #[serde(default)]
    pub pane_id: i64,
    #[serde(default)]
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct DisbandSkippedPane {
    #[serde(default)]
    pub pane_id: i64,
    #[serde(default)]
    pub member_id: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ProjectSummary {
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub root: String,
    /// Absolute `.agent-bus` directory; `team.json` lives here.
    #[serde(default)]
    pub bus: String,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub member_bindings: Option<Vec<MemberBinding>>,
    #[serde(default)]
    pub members_total: u32,
    #[serde(default)]
    pub members_active: u32,
    #[serde(default)]
    pub members_online: u32,
    #[serde(default)]
    pub pending_approvals: u32,
    #[serde(default)]
    pub unread_count: u32,
    #[serde(default)]
    pub jobs: command_center::JobCounts,
    #[serde(default)]
    pub alert_count: u32,
    #[serde(default)]
    pub running_jobs: Vec<command_center::RunningJob>,
    #[serde(default)]
    pub last_activity_at: Option<String>,
    #[serde(default)]
    pub daemon: Option<DaemonInfo>,
    /// Every registry root of the project (multi-root workspaces and WSL
    /// projects list more than one); empty on hubs that predate the field.
    #[serde(default)]
    pub roots: Vec<String>,
    /// `"local"` or `"wsl"`. `None` means a hub without runtime routing, i.e.
    /// a Windows-local project.
    #[serde(default)]
    pub runtime: Option<String>,
    /// WSL distro of a `runtime == "wsl"` project; `None` for local ones.
    #[serde(default)]
    pub wsl_distro: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct MemberBinding {
    pub pane_id: Option<i64>,
    pub worktree: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct DaemonInfo {
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub url: Option<String>,
    /// Hub-provided mount/start/config failure reason (`offline_reason`).
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct Approval {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub project_name: String,
    #[serde(default)]
    pub member_id: Option<String>,
    #[serde(default)]
    pub pane_id: Option<i64>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub target_path: Option<String>,
    #[serde(default)]
    pub summary_zh: Option<String>,
    #[serde(default)]
    pub risk: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub decided_by: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub delivered: bool,
    #[serde(default)]
    pub delivery_error: Option<String>,
    #[serde(default)]
    pub delivery: Option<ApprovalDelivery>,
    #[serde(default)]
    pub recovery_actions: Vec<ApprovalRecoveryAction>,
    #[serde(default)]
    pub permission_issue: Option<PermissionIssue>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct TeamSnapshot {
    #[serde(default)]
    pub pending_held: HeldSummary,
    #[serde(default)]
    pub members: Vec<Member>,
    #[serde(default)]
    pub jobs: Vec<Job>,
    #[serde(default)]
    pub runs: Vec<Run>,
    #[serde(default)]
    pub recent_messages: Vec<Message>,
    #[serde(default)]
    pub threads: Vec<ThreadInfo>,
    #[serde(default)]
    pub protocols: Vec<ThreadProtocol>,
    #[serde(default)]
    pub joint_reviews: Vec<JointReview>,
    /// Lightweight self-healing counters from `/snapshot`; hubs that predate
    /// P26 omit the field and decode to the zero value.
    #[serde(default)]
    pub recovery_summary: RecoverySummary,
    /// Managed-script counters and rows from `/snapshot`; optional like above.
    #[serde(default)]
    pub scripts_summary: ScriptsSummary,
    #[serde(default)]
    pub permission_issues: Vec<PermissionIssue>,
    #[serde(default)]
    pub waiting_permissions: Vec<PermissionIssue>,
    /// `daemon` for a live snapshot, `local` when the hub answered from
    /// `team.json` plus the read-only history database.
    #[serde(default)]
    pub source: String,
    /// True when the project daemon is not running and the hub degraded.
    #[serde(default)]
    pub daemon_offline: bool,
    #[serde(default)]
    pub daemon_status: String,
    #[serde(default)]
    pub degraded: bool,
    /// Degradation codes (`history_missing`, `roster_invalid`, …).
    #[serde(default)]
    pub degradation: Vec<String>,
    /// Team journal events, newest first. Hubs that predate the B12 activity
    /// journal omit the field and decode to the empty page.
    #[serde(default)]
    pub activity_events: Vec<ActivityEvent>,
    /// Backend count of unresolved blocking alerts for the bound team.
    #[serde(default)]
    pub active_alerts: u32,
}

impl Default for TeamSnapshot {
    fn default() -> Self {
        Self {
            members: Vec::new(),
            jobs: Vec::new(),
            runs: Vec::new(),
            recent_messages: Vec::new(),
            threads: Vec::new(),
            protocols: Vec::new(),
            joint_reviews: Vec::new(),
            recovery_summary: RecoverySummary::default(),
            scripts_summary: ScriptsSummary::default(),
            permission_issues: Vec::new(),
            waiting_permissions: Vec::new(),
            pending_held: HeldSummary::default(),
            source: String::new(),
            daemon_offline: false,
            daemon_status: String::new(),
            degraded: false,
            degradation: Vec::new(),
            activity_events: Vec::new(),
            active_alerts: 0,
        }
    }
}

/// The five activity categories in the daemon's team journal (B12).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActivityCategory {
    /// Blocking/throttling alerts: quota pauses, approvals, recovery circuits.
    Alert,
    /// Cache invalidation and cold starts.
    Cache,
    /// Context resets and compaction.
    ResetCompact,
    /// Automatic keepalive refreshes.
    Keepalive,
    /// Agent configuration changes.
    Agent,
}

impl ActivityCategory {
    pub const ALL: [ActivityCategory; 5] = [
        ActivityCategory::Alert,
        ActivityCategory::Cache,
        ActivityCategory::ResetCompact,
        ActivityCategory::Keepalive,
        ActivityCategory::Agent,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ActivityCategory::Alert => "alert",
            ActivityCategory::Cache => "cache",
            ActivityCategory::ResetCompact => "reset_compact",
            ActivityCategory::Keepalive => "keepalive",
            ActivityCategory::Agent => "agent",
        }
    }

    /// Unknown future categories decode as raw strings and never match.
    pub fn parse(raw: &str) -> Option<ActivityCategory> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "alert" => Some(ActivityCategory::Alert),
            "cache" => Some(ActivityCategory::Cache),
            "reset_compact" => Some(ActivityCategory::ResetCompact),
            "keepalive" => Some(ActivityCategory::Keepalive),
            "agent" => Some(ActivityCategory::Agent),
            _ => None,
        }
    }
}

/// One team journal event (B12). `category` stays a raw string so a future
/// server-side category cannot fail the snapshot decode; unknown values render
/// in the timeline but never drive the reminder capsule.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ActivityEvent {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub ts: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub member_id: Option<String>,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub summary: String,
    /// Structured payload (`idle_ms`, `prev_ctx`, `curr_ctx`, …) shown when a
    /// timeline row is expanded.
    #[serde(default)]
    pub detail: serde_json::Map<String, serde_json::Value>,
}

impl ActivityEvent {
    pub fn category(&self) -> Option<ActivityCategory> {
        ActivityCategory::parse(&self.category)
    }

    /// Stable timeline key when the journal has no explicit id.
    pub fn row_key(&self) -> String {
        if self.id.is_empty() { format!("seq:{}", self.seq) } else { self.id.clone() }
    }
}

/// One activity page (`GET /api/activity` or the `/snapshot` projection).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ActivityPage {
    #[serde(default)]
    pub activity_events: Vec<ActivityEvent>,
    #[serde(default)]
    pub active_alerts: u32,
}

/// Self-healing counters shown in the overview watcher strip (spec §5.2).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct RecoverySummary {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub circuit_open_count: u32,
    #[serde(default)]
    pub active_cooldown_count: u32,
    #[serde(default)]
    pub recent_24h_count: u32,
    #[serde(default)]
    pub tripped: Vec<RecoveryTrippedItem>,
}

/// One job whose self-healing circuit is open.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct RecoveryTrippedItem {
    #[serde(default)]
    pub job_id: String,
    #[serde(default)]
    pub member_id: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub rule_id: String,
    #[serde(default)]
    pub tripped_reason: String,
    #[serde(default)]
    pub tripped_at: Option<String>,
}

/// Managed-script counters shown in the overview watcher strip (spec §5.2).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ScriptsSummary {
    #[serde(default)]
    pub total: u32,
    #[serde(default)]
    pub running: u32,
    #[serde(default)]
    pub circuit_open: u32,
    #[serde(default)]
    pub stopped: u32,
    #[serde(default)]
    pub items: Vec<ScriptItem>,
}

/// One supervised script row (`scripts_summary.items[]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ScriptItem {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub entry: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub circuit_open: bool,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub trigger_count: u32,
    #[serde(default)]
    pub pid: Option<u64>,
    #[serde(default)]
    pub last_error: String,
}

/// Partial update for `PUT /approval/config`; `None` fields stay untouched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApprovalConfigUpdate {
    pub approver_model: Option<String>,
    pub mode: Option<String>,
    pub timeout_sec: Option<u64>,
    pub unattended_mode: Option<bool>,
}

/// One roster addition; a positive `pane_id` also adopts that pane after the
/// roster write succeeds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewTeamMember {
    pub id: String,
    pub role: String,
    pub cli: String,
    pub model: String,
    pub pane_id: Option<i64>,
    pub window_id: Option<i64>,
}

/// Hub member id rule: 1–32 ASCII letters, digits, `_` or `-`.
pub fn valid_member_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-')
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct Member {
    #[serde(default)]
    pub pending_next_start: Option<NextStartAgent>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub last_input_tokens: Option<u64>,
    #[serde(default)]
    pub last_session_active_at: Option<String>,
    #[serde(default)]
    pub cache_ttl_ms: Option<u64>,
    #[serde(default)]
    pub configured_cache_ttl_ms: Option<u64>,
    #[serde(default)]
    pub cache_ttl_source: Option<String>,
    #[serde(default)]
    pub auto_ttl_reset: bool,
    #[serde(default)]
    pub keepalive_enabled: Option<bool>,
    #[serde(default)]
    pub configured_keepalive_enabled: Option<bool>,
    #[serde(default)]
    pub context_limit_tokens: Option<u64>,
    #[serde(default)]
    pub configured_context_limit_tokens: Option<u64>,
    #[serde(default)]
    pub can_compact: bool,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub pane_id: Option<i64>,
    #[serde(default)]
    pub window_id: Option<i64>,
    #[serde(default)]
    pub current_job_id: Option<String>,
    #[serde(default)]
    pub is_coordinator: bool,
    #[serde(default)]
    pub is_approver: bool,
    #[serde(default)]
    pub on_leave: bool,
    #[serde(default)]
    pub rpc: bool,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub supported_channels: Vec<String>,
    #[serde(default)]
    pub cli: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub resume_at: Option<String>,
    #[serde(default)]
    pub agent_action_error: Option<String>,
    #[serde(default)]
    pub waiting_permission: bool,
    #[serde(default)]
    pub permission_issues: Vec<PermissionIssue>,
    #[serde(default)]
    pub recovery_actions: Vec<ApprovalRecoveryAction>,
}

impl Member {
    pub fn quota_paused(&self) -> bool {
        self.state == "quota_paused"
    }
}

/// Effective approval settings returned by the hub (`GET /approval/config`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ApprovalConfig {
    #[serde(default)]
    pub approver_model: Option<ApproverModel>,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub approval_mode: String,
    #[serde(default)]
    pub mode_source: String,
    #[serde(default)]
    pub approval_engine: ApprovalEngine,
    #[serde(default)]
    pub escalation: ApprovalEscalation,
    #[serde(default)]
    pub daemon_offline: bool,
    #[serde(default)]
    pub applied: Option<String>,
}

/// Effective escalation settings of the approval engine.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ApprovalEscalation {
    #[serde(default)]
    pub timeout_sec: u64,
    #[serde(default)]
    pub unattended_mode: bool,
    #[serde(default)]
    pub effective_sec: u64,
    #[serde(default)]
    pub timeout_action: String,
}

/// State of the daemon's built-in approval engine.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ApprovalEngine {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub mode: String,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct StreamPage {
    pub last_input_tokens: Option<u64>,
    pub context_limit_tokens: Option<u64>,
    pub can_compact: Option<bool>,
    pub member_id: String,
    pub seq: u64,
    pub events: Vec<RpcEvent>,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct RpcSession {
    pub id: String,
    pub paused: bool,
    pub queued: u32,
    pub pane: RpcPane,
    pub events: Vec<RpcEvent>,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct RpcPane {
    pub pane_id: Option<i64>,
    pub task_state: String,
    pub exit_code: Option<i64>,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct RpcEvent {
    pub seq: u64,
    pub member_id: String,
    pub turn_id: Option<String>,
    #[serde(rename = "type", alias = "kind")]
    pub kind: String,
    pub data: serde_json::Value,
    pub text: Option<String>,
    pub tool_name: Option<String>,
    pub truncated: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct Job {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub assigned_to: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub brief_path: Option<String>,
    #[serde(default)]
    pub report_path: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub assigned_at: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Row came from the read-only history database of an offline snapshot.
    #[serde(default)]
    pub historical: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct Run {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub state: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct Message {
    /// Server insertion position (`messages.rowid`); 0 when a fixture omits it.
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub sender_ctx_tokens: Option<u64>,
    #[serde(default)]
    pub sender_ctx_limit: Option<u64>,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub thread_id: String,
    #[serde(default)]
    pub from_id: String,
    #[serde(default)]
    pub to_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub receipts_json: Option<String>,
    #[serde(default)]
    pub attachments: Vec<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    /// Versioned interactive card definition attached to a card message.
    #[serde(default)]
    pub card: Option<MessageCard>,
    /// Server-derived state for the current viewer (open/answered/expired/closed).
    #[serde(default)]
    pub card_state: Option<CardState>,
    /// Structured result carried by the reply message delivered to the initiator.
    #[serde(default)]
    pub card_result: Option<CardResult>,
    /// Set once the human recalled this own message; the message row stays
    /// visible with its revoked state and restore payload.
    #[serde(default)]
    pub revoked_at: Option<String>,
    /// JSON `{ actor, outcomes: [{ member_id, outcome, detail?, via? }] }`.
    #[serde(default)]
    pub revoke_json: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    Allow,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubError {
    Unavailable(String),
    Http(u16),
    Rejected { status: u16, message: String },
    Decode(String),
}

impl std::fmt::Display for HubError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(message) => write!(formatter, "hub unavailable: {message}"),
            Self::Http(status) => write!(formatter, "hub returned HTTP {status}"),
            Self::Rejected { status, message } => write!(formatter, "{message} (HTTP {status})"),
            Self::Decode(message) => write!(formatter, "hub response decode failed: {message}"),
        }
    }
}

impl std::error::Error for HubError {}

#[cfg(test)]
mod tests;
