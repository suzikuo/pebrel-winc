//! Local orch-hub client: discovery, read-only project/approval views and decisions.
//!
//! The hub trusts loopback callers, so no token is sent. Every request is bounded
//! by a 2 s connect/read timeout and maps failures to [`HubError`] instead of
//! panicking; UI code keeps its last good snapshot on error.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const HUB_FILE_DIR: &str = ".pebrel-orch";
const HUB_FILE_NAME: &str = "hub.json";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;
const DECIDED_BY: &str = "pebrel-app";

/// Where the local orch-hub answers; the UI supplies the fallback URL.
#[derive(Clone, Debug)]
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
            }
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
    fn execute(&self, method: &str, url: &str, body: Option<&[u8]>) -> Result<HttpResponse, String>;
}

struct UreqTransport {
    agent: ureq::Agent,
}

impl UreqTransport {
    fn new() -> Self {
        let config = ureq::config::Config::builder()
            .timeout_connect(Some(REQUEST_TIMEOUT))
            .timeout_recv_response(Some(REQUEST_TIMEOUT))
            .timeout_recv_body(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false);
        Self { agent: config.build().new_agent() }
    }
}

impl Transport for UreqTransport {
    fn execute(&self, method: &str, url: &str, body: Option<&[u8]>) -> Result<HttpResponse, String> {
        let response = match (method, body) {
            ("GET", _) => self.agent.get(url).call(),
            ("POST", Some(payload)) => self
                .agent
                .post(url)
                .header("content-type", "application/json")
                .send(payload),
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
        let response =
            self.transport.execute(method, url, body).map_err(HubError::Unavailable)?;
        if !(200..300).contains(&response.status) {
            return Err(HubError::Http(response.status));
        }
        Ok(response)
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

    pub fn snapshot(&self, project_id: &str) -> Result<TeamSnapshot, HubError> {
        self.get_json(&format!("/api/projects/{}/snapshot", encode_path_segment(project_id)))
    }

    /// Markdown reports under `<bus>/v2/runs/<run>/`, grouped by run.
    pub fn list_reports(&self, project_id: &str) -> Result<Vec<ReportRun>, HubError> {
        let response: ReportsResponse = self
            .get_json(&format!("/api/projects/{}/reports", encode_path_segment(project_id)))?;
        Ok(response.runs)
    }

    pub fn decide(
        &self,
        project_id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
        reason: &str,
    ) -> Result<(), HubError> {
        let status = match decision {
            ApprovalDecision::Allow => "allowed",
            ApprovalDecision::Deny => "denied",
        };
        let payload = serde_json::json!({
            "status": status,
            "reason": reason,
            "decided_by": DECIDED_BY,
        });
        let body = serde_json::to_vec(&payload)
            .map_err(|error| HubError::Decode(error.to_string()))?;
        let url = self.url(&format!(
            "/api/approvals/{}/{}/decide",
            encode_path_segment(project_id),
            encode_path_segment(approval_id)
        ));
        self.execute("POST", &url, Some(&body))?;
        Ok(())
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
        let url =
            self.url(&format!("/api/projects/{}/start", encode_path_segment(project_id)));
        self.execute("POST", &url, Some(&body))?;
        Ok(())
    }

    /// Stop a project's daemon (`POST /api/projects/:id/stop`).
    pub fn stop_project(&self, project_id: &str) -> Result<(), HubError> {
        let url =
            self.url(&format!("/api/projects/{}/stop", encode_path_segment(project_id)));
        self.execute("POST", &url, Some(b"{}"))?;
        Ok(())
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

    /// Ask the hub to map one active-pane cwd to registered projects
    /// (`POST /api/projects/resolve`). The hub answers with every repo whose
    /// root contains the cwd, longest prefix first; hubs that predate the
    /// multi-repo contract only send `project_id`, which degrades to a single
    /// match so callers keep working.
    pub fn resolve_project(&self, root: &Path) -> Result<ResolvedProject, HubError> {
        let payload = serde_json::json!({ "root": root.to_string_lossy() });
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let response =
            self.execute("POST", &self.url("/api/projects/resolve"), Some(&body))?;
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
    let script = home
        .join(".agents")
        .join("skills")
        .join("pebrel-multi-agent")
        .join("v2")
        .join("orch.mjs");
    script.is_file().then_some(script)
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

#[cfg(test)]
impl HubClient {
    fn with_transport(endpoint: HubEndpoint, transport: Arc<dyn Transport>) -> Self {
        Self { endpoint, transport }
    }
}

/// Percent-encode one path segment; unreserved bytes stay readable for tests.
fn encode_path_segment(segment: &str) -> String {
    use std::fmt::Write as _;

    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => {
                let _ = write!(encoded, "%{byte:02X}");
            }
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

#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct ProjectSummary {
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
    pub members_total: u32,
    #[serde(default)]
    pub members_active: u32,
    #[serde(default)]
    pub members_online: u32,
    #[serde(default)]
    pub pending_approvals: u32,
    #[serde(default)]
    pub last_activity_at: Option<String>,
    #[serde(default)]
    pub daemon: Option<DaemonInfo>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct DaemonInfo {
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Clone, Debug, serde::Deserialize)]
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
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct TeamSnapshot {
    #[serde(default)]
    pub members: Vec<Member>,
    #[serde(default)]
    pub jobs: Vec<Job>,
    #[serde(default)]
    pub runs: Vec<Run>,
    #[serde(default)]
    pub recent_messages: Vec<Message>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct Member {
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
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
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
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct Run {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub state: String,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct Message {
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
    pub created_at: Option<String>,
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
    Decode(String),
}

impl std::fmt::Display for HubError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(message) => write!(formatter, "hub unavailable: {message}"),
            Self::Http(status) => write!(formatter, "hub returned HTTP {status}"),
            Self::Decode(message) => write!(formatter, "hub response decode failed: {message}"),
        }
    }
}

impl std::error::Error for HubError {}

#[cfg(test)]
mod tests;
