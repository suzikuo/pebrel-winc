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

/// A detached launch command captured before spawning, so tests can assert it
/// without starting a real process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SpawnCommand {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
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

    /// Ask the hub to map one active-pane cwd to a registered project
    /// (`POST /api/projects/resolve`). `Ok(None)` means the cwd has no
    /// `.agent-bus` project above it.
    pub fn resolve_project(&self, root: &Path) -> Result<Option<String>, HubError> {
        let payload = serde_json::json!({ "root": root.to_string_lossy() });
        let body =
            serde_json::to_vec(&payload).map_err(|error| HubError::Decode(error.to_string()))?;
        let response =
            self.execute("POST", &self.url("/api/projects/resolve"), Some(&body))?;
        let parsed: ResolveResponse = serde_json::from_slice(&response.body)
            .map_err(|error| HubError::Decode(error.to_string()))?;
        Ok(parsed.project_id)
    }
}

/// Launch `orch hub start` detached so the app does not block on the hub
/// process. Returns the spawn error as a string so the UI can surface it.
pub fn spawn_hub(home: Option<&Path>) -> Result<(), String> {
    spawn_hub_with(home, launch_detached)
}

pub(crate) fn spawn_hub_with<F>(home: Option<&Path>, launcher: F) -> Result<(), String>
where
    F: FnOnce(&SpawnCommand) -> Result<(), String>,
{
    let cwd = home.map(Path::to_path_buf);
    #[cfg(windows)]
    let (program, args) = hub_spawn_command_for(orch_script(home).as_deref(), &node_program());
    #[cfg(not(windows))]
    let (program, args) = hub_spawn_command_for(None, Path::new(""));
    launcher(&SpawnCommand { program, args, cwd })
}

/// Running node.exe directly keeps `cmd /C start` out of the chain: that
/// combination flashes a fresh console for every launch even under a GUI parent.
#[cfg_attr(not(windows), allow(unused_variables))]
fn hub_spawn_command_for(script: Option<&Path>, node: &Path) -> (String, Vec<String>) {
    #[cfg(windows)]
    if let Some(script) = script {
        return (
            node.to_string_lossy().into_owned(),
            vec![script.to_string_lossy().into_owned(), "hub".to_owned(), "start".to_owned()],
        );
    }
    if cfg!(windows) {
        ("cmd".to_owned(), ["/C", "orch", "hub", "start"].map(str::to_owned).to_vec())
    } else {
        ("orch".to_owned(), ["hub", "start"].map(str::to_owned).to_vec())
    }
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

fn launch_detached(command: &SpawnCommand) -> Result<(), String> {
    let mut process = std::process::Command::new(&command.program);
    process.args(&command.args);
    if let Some(dir) = &command.cwd {
        process.current_dir(dir);
    }
    process
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        // Single definition of CREATE_NO_WINDOW plus the detached flags: the GUI
        // parent has no console to lend, and `cmd /C start` used to allocate one.
        crate::platform::process::hidden_command_with(
            &mut process,
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP,
        );
    }
    process.spawn().map(|_child| ()).map_err(|error| error.to_string())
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
struct ResolveResponse {
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct ProjectSummary {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub root: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub members_total: u32,
    #[serde(default)]
    pub members_active: u32,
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

#[derive(Clone, Debug, serde::Deserialize)]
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
