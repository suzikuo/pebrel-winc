//! Hub plumbing for the Teams panel: the default poll implementation plus the
//! action seams (decide/start/stop/restart/reports) that tests replace.
//!
//! Kept out of `mod.rs` so the state machine and the skeleton layout stay
//! readable; the panel only ever calls through the `Arc<dyn Fn>` seam types.

use super::*;
use crate::teams::{
    Approval, ApprovalConfig, ApprovalConfigUpdate, ApprovalDecisionOutcome, ApprovalDelivery,
    ApprovalRecoveryOutcome, CreateThreadOutcome, CreateThreadRequest, HubClient,
    MemberModelUpdateOutcome, NewTeamMember, PermissionIssue, RecoverySummary, ScriptsSummary,
    TeamSnapshot, TeamTemplateCatalog, ThreadInfo, ThreadProtocol, discover_hub,
};

pub(super) const FALLBACK_HUB_URL: &str = "http://127.0.0.1:4318";

/// One registry poll plus details for the explicit selection or pane match.
#[derive(Clone, Default, PartialEq, Eq)]
pub(in crate::gpui_shell::workspace) struct TeamsSnapshot {
    pub all_projects: Vec<ProjectSummary>,
    pub project: Option<ProjectSummary>,
    pub approvals: Vec<Approval>,
    pub members: Vec<Member>,
    pub jobs: Vec<Job>,
    pub runs: Vec<Run>,
    pub recent_messages: Vec<TeamMessage>,
    pub threads: Vec<ThreadInfo>,
    pub protocols: Vec<ThreadProtocol>,
    pub joint_reviews: Vec<crate::teams::JointReview>,
    pub thread_messages: Vec<TeamMessage>,
    pub active_thread_id: Option<String>,
    /// Set when `thread_messages` starts at this first-unread rowid instead of
    /// the newest page (reminder jump).
    pub thread_anchor_rowid: Option<u64>,
    /// Self-healing counters carried by the same `/snapshot` poll.
    pub recovery_summary: RecoverySummary,
    /// Managed-script counters carried by the same `/snapshot` poll.
    pub scripts_summary: ScriptsSummary,
    /// Approval engine and mode from `/approval/config`.
    pub approval_config: ApprovalConfig,
    /// `daemon` for a live snapshot, `local` when the hub served `team.json`
    /// and the read-only history database.
    pub source: String,
    pub daemon_offline: bool,
    pub daemon_status: String,
    pub degraded: bool,
    pub degradation: Vec<String>,
}

impl TeamsSnapshot {
    pub(super) fn sort_projects(&mut self) {
        self.all_projects.sort_by(|a, b| {
            (a.state != "running", &a.name, &a.id).cmp(&(b.state != "running", &b.name, &b.id))
        });
    }
}

/// One background poll result. `snapshot` keeps the last good data on error.
pub(in crate::gpui_shell::workspace) struct TeamsFetchResult {
    pub endpoint: Option<HubEndpoint>,
    pub online: bool,
    pub snapshot: Result<TeamsSnapshot, String>,
    /// Every repo matched by the last resolve. Empty on
    /// the offline/unresolved path.
    pub matches: Vec<ProjectMatch>,
}

impl Default for TeamsFetchResult {
    fn default() -> Self {
        Self {
            endpoint: None,
            online: false,
            snapshot: Ok(TeamsSnapshot::default()),
            matches: Vec::new(),
        }
    }
}

/// One poll request. `resolve` asks the default fetch to map the cwd to a
/// project once (after a cwd change); `project_id` pins the snapshot to a
/// team the user picked without re-resolving.
#[derive(Clone, Debug, Default)]
pub(in crate::gpui_shell::workspace) struct TeamsFetchQuery {
    pub cwd: Option<PathBuf>,
    pub pane_id: Option<i64>,
    pub group: Option<String>,
    pub previous_owner: Option<String>,
    pub resolve: bool,
    pub project_id: Option<String>,
    pub thread_id: Option<String>,
    pub thread_anchor_rowid: Option<u64>,
}

pub(in crate::gpui_shell::workspace) type TeamsFetch =
    Arc<dyn Fn(TeamsFetchQuery) -> TeamsFetchResult + Send + Sync>;
pub(in crate::gpui_shell::workspace) type TeamsDecide = Arc<
    dyn Fn(&HubEndpoint, &str, &str, ApprovalDecision) -> Result<ApprovalDecisionOutcome, String>
        + Send
        + Sync,
>;
/// Retry delivering one recorded decision (or recover a member permission
/// request) without restarting the workspace or reassigning the task.
pub(in crate::gpui_shell::workspace) type TeamsRecover = Arc<
    dyn Fn(&HubEndpoint, &str, &Approval) -> Result<ApprovalRecoveryOutcome, String>
        + Send
        + Sync,
>;
pub(in crate::gpui_shell::workspace) type TeamsStart =
    Arc<dyn Fn(&HubEndpoint, &str, StartOptions) -> Result<(), String> + Send + Sync>;
pub(in crate::gpui_shell::workspace) type TeamsStop =
    Arc<dyn Fn(&HubEndpoint, &str) -> Result<(), String> + Send + Sync>;
/// One offline-member restart; the hub endpoint is discovered by the default
/// implementation, so the seam only takes the project and member ids.
pub(in crate::gpui_shell::workspace) type TeamsRestartMember =
    Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;
/// One member stop (close its pane and requeue its jobs); the hub endpoint is
/// discovered by the default implementation, so the seam only takes ids.
pub(in crate::gpui_shell::workspace) type TeamsStopMember =
    Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;
/// Bind one member (typically the offline coordinator) to an existing pane; the
/// hub endpoint is discovered by the default implementation, so the seam only
/// takes the ids plus the target pane.
pub(in crate::gpui_shell::workspace) type TeamsBindMember =
    Arc<dyn Fn(&str, &str, i64, Option<i64>) -> Result<(), String> + Send + Sync>;
/// Bind one member to the pane the user is focusing; the hub resolves and
/// verifies it server-side.
pub(in crate::gpui_shell::workspace) type TeamsBindCurrentMember =
    Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;
/// Create a new discussion group (`POST /api/projects/:id/threads`).
pub(in crate::gpui_shell::workspace) type TeamsCreateThread = Arc<
    dyn Fn(&str, CreateThreadRequest, Vec<Member>) -> Result<CreateThreadOutcome, String>
        + Send
        + Sync,
>;
/// Send one message into a specific discussion thread (`POST /api/projects/:id/messages`).
/// The created message is echoed when the daemon supports it so the composer can
/// offer Undo immediately; `None` keeps the previous poll-only behaviour.
pub(in crate::gpui_shell::workspace) type TeamsSendThreadMessage = Arc<
    dyn Fn(&str, &str, &str, Option<&str>, &[String], bool) -> Result<Option<TeamMessage>, String>
        + Send
        + Sync,
>;
/// Submit one interactive card response through the Hub (`POST .../messages/:mid/card/submit`).
pub(in crate::gpui_shell::workspace) type TeamsSubmitCard = Arc<
    dyn Fn(&str, &str, &crate::teams::CardResponse)
            -> Result<crate::teams::CardSubmitOutcome, crate::teams::CardSubmitError>
        + Send
        + Sync,
>;
/// Recall one own message (`POST /api/projects/:id/messages/:mid/revoke`).
pub(in crate::gpui_shell::workspace) type TeamsRevokeMessage =
    Arc<dyn Fn(&str, &str) -> Result<TeamMessage, String> + Send + Sync>;
/// Finalize/override a protocol discussion (`POST /api/projects/:id/threads/:tid/human_override`).
pub(in crate::gpui_shell::workspace) type TeamsOverrideThread =
    Arc<dyn Fn(&str, &str, u64, &ThreadChange) -> Result<ThreadProtocol, String> + Send + Sync>;
/// Switch or save a member's model (`switch-agent` when live, `PUT /team` when offline).
pub(in crate::gpui_shell::workspace) type TeamsSwitchMemberModel = Arc<
    dyn Fn(&str, &str, &str, &str, bool) -> Result<MemberModelUpdateOutcome, String> + Send + Sync,
>;
/// Fetch available CLI/model catalog (`GET /api/templates`).
pub(in crate::gpui_shell::workspace) type TeamsTemplates =
    Arc<dyn Fn() -> Result<TeamTemplateCatalog, String> + Send + Sync>;
/// Update approval mode/escalation settings and adopt the returned config.
pub(in crate::gpui_shell::workspace) type TeamsUpdateApproval =
    Arc<dyn Fn(&str, ApprovalConfigUpdate) -> Result<ApprovalConfig, String> + Send + Sync>;
/// Add one roster member (and optionally bind its pane) through the hub.
pub(in crate::gpui_shell::workspace) type TeamsAddMember =
    Arc<dyn Fn(&str, NewTeamMember) -> Result<(), String> + Send + Sync>;
/// Reports live under `GET /api/projects/:id/reports`; the endpoint is
/// discovered by the default implementation, so the seam takes the project id.
pub(in crate::gpui_shell::workspace) type TeamsReports =
    Arc<dyn Fn(&str) -> Result<Vec<ReportRun>, String> + Send + Sync>;
/// One report body read through the hub
/// (`GET /api/projects/:id/reports/:run_id/:name`). Used when the report's host
/// path is a WSL UNC that 9P cannot reach; tests replace it to stay offline.
pub(in crate::gpui_shell::workspace) type TeamsReportContent =
    Arc<dyn Fn(&str, &str, &str) -> Result<String, String> + Send + Sync>;

/// What one script toggle click asks for. A circuit-open script must be reset
/// before it can be started again, so that path is one atomic action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::gpui_shell::workspace) enum ScriptAction {
    Start,
    Stop,
    ResetThenStart,
}

/// One managed-script lifecycle call; the hub endpoint is discovered by the
/// default implementation, so the seam takes the ids plus the action.
pub(in crate::gpui_shell::workspace) type TeamsToggleScript =
    Arc<dyn Fn(&str, &str, ScriptAction) -> Result<(), String> + Send + Sync>;
/// Toggle the project-wide self-healing switch.
pub(in crate::gpui_shell::workspace) type TeamsToggleRecovery =
    Arc<dyn Fn(&str, bool) -> Result<(), String> + Send + Sync>;
/// Clear every open recovery circuit.
pub(in crate::gpui_shell::workspace) type TeamsResetRecovery =
    Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

pub(super) fn default_fetch(query: TeamsFetchQuery) -> TeamsFetchResult {
    let endpoint = discover_hub(crate::teams::default_home().as_deref())
        .unwrap_or_else(|| HubEndpoint { url: FALLBACK_HUB_URL.to_owned() });
    let client = HubClient::new(endpoint.clone());
    if !client.probe() {
        return TeamsFetchResult {
            endpoint: Some(endpoint),
            online: false,
            snapshot: Ok(TeamsSnapshot::default()),
            matches: Vec::new(),
        };
    }
    // Resolve the active cwd once per change; the hub answer also lists every
    // matching repo. Polls reuse the list computed from the registry instead.
    let mut matches = Vec::new();
    if query.resolve {
        if let Some(root) = query.cwd.as_deref() {
            matches =
                client.resolve_project(root).map(|resolved| resolved.matches).unwrap_or_default();
        }
    }
    let snapshot = (|| {
        let projects = client.list_projects().map_err(|error| error.to_string())?;
        if matches.is_empty() {
            matches = prefix_matches(query.cwd.as_deref(), &projects);
        }
        // Without an explicit pick, follow the hub's first match: it sorts by
        // the specific matched root, which can differ from `project.root` in a
        // multi-root workspace.
        let project = match query.project_id.as_deref() {
            Some(id) => projects.iter().find(|project| project.id == id).cloned(),
            None => follow_project(&query, &projects)
                .or_else(|| matches.first().map(|matched| matched.project_id.as_str()))
                .and_then(|id| projects.iter().find(|project| project.id == id).cloned())
                .or_else(|| {
                    select_project(query.cwd.as_deref(), &projects)
                        .map(|index| projects[index].clone())
                }),
        };
        if let Some(project) = &project {
            if !matches.iter().any(|matched| matched.project_id == project.id) {
                matches.push(ProjectMatch {
                    project_id: project.id.clone(),
                    name: project.name.clone(),
                    root: project.root.clone(),
                    matched_root: None,
                });
            }
        }
        let mut approvals = client.list_actionable_approvals().unwrap_or_default();
        approvals.retain(|approval| {
            let current = project.as_ref().map(|project| project.id.as_str());
            Some(approval.project_id.as_str()) == current && approval.is_actionable()
        });
        let (
            members,
            jobs,
            runs,
            recent_messages,
            mut threads,
            mut protocols,
            joint_reviews,
            recovery_summary,
            scripts_summary,
            permission_issues,
            source,
            daemon_offline,
            daemon_status,
            degraded,
            degradation,
        ) = match &project {
            Some(project) => match client.snapshot(&project.id) {
                Ok(TeamSnapshot {
                    members,
                    jobs,
                    runs,
                    recent_messages,
                    threads,
                    protocols,
                    joint_reviews,
                    recovery_summary,
                    scripts_summary,
                    permission_issues,
                    waiting_permissions: _,
                    source,
                    daemon_offline,
                    daemon_status,
                    degraded,
                    degradation,
                }) => (
                    members,
                    jobs,
                    runs,
                    recent_messages,
                    threads,
                    protocols,
                    joint_reviews,
                    recovery_summary,
                    scripts_summary,
                    permission_issues,
                    source,
                    daemon_offline,
                    daemon_status,
                    degraded,
                    degradation,
                ),
                Err(_) => (
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    RecoverySummary::default(),
                    ScriptsSummary::default(),
                    Vec::new(),
                    String::new(),
                    false,
                    String::new(),
                    false,
                    Vec::new(),
                ),
            },
            None => (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                RecoverySummary::default(),
                ScriptsSummary::default(),
                Vec::new(),
                String::new(),
                false,
                String::new(),
                false,
                Vec::new(),
            ),
        };
        if let Some(project) = &project {
            merge_permission_issues(&mut approvals, &permission_issues, project, &members);
        }
        if let Some(project) = &project {
            if !daemon_offline {
                if let Ok(extra_threads) = client.list_threads(&project.id) {
                    for thread in extra_threads {
                        if !threads.iter().any(|existing| existing.id == thread.id) {
                            threads.push(thread);
                        }
                    }
                }
            }
        }
        normalize_discussions(&mut threads, &mut protocols);
        let active_thread_id =
            query.thread_id.clone().filter(|id| threads.iter().any(|t| t.id == *id));
        let thread_messages = match (&project, active_thread_id.as_deref()) {
            (Some(project), Some(tid)) => {
                if daemon_offline {
                    fallback_thread_messages(&recent_messages, tid)
                } else if let Some(anchor) = query.thread_anchor_rowid {
                    client
                        .list_thread_messages_around(&project.id, tid, anchor)
                        .unwrap_or_else(|_| fallback_thread_messages(&recent_messages, tid))
                } else {
                    client
                        .list_thread_messages(&project.id, tid)
                        .unwrap_or_else(|_| fallback_thread_messages(&recent_messages, tid))
                }
            },
            _ => Vec::new(),
        };
        let approval_config = project
            .as_ref()
            .and_then(|project| client.approval_config(&project.id).ok())
            .unwrap_or_default();
        Ok(TeamsSnapshot {
            all_projects: projects,
            project,
            approvals,
            members,
            jobs,
            runs,
            recent_messages,
            threads,
            protocols,
            joint_reviews,
            thread_messages,
            active_thread_id,
            thread_anchor_rowid: query.thread_anchor_rowid,
            recovery_summary,
            scripts_summary,
            approval_config,
            source,
            daemon_offline,
            daemon_status,
            degraded,
            degradation,
        })
    })();
    TeamsFetchResult { endpoint: Some(endpoint), online: true, snapshot, matches }
}

pub(super) fn merge_permission_issues(
    approvals: &mut Vec<Approval>,
    issues: &[PermissionIssue],
    project: &ProjectSummary,
    members: &[Member],
) {
    for issue in issues {
        let blocked = issue.blocked
            || matches!(issue.state.as_str(), "evaluation_failed" | "bind_failed" | "delivery_failed" | "awaiting_binding" | "unmanaged" | "no_delivery_target")
            || matches!(issue.delivery.as_ref().map(|delivery| delivery.state.as_str()), Some("evaluation_failed" | "bind_failed" | "delivery_failed" | "awaiting_binding" | "unmanaged" | "no_delivery_target"));
        if let Some(approval_id) = issue
            .approval_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            if let Some(existing) = approvals.iter_mut().find(|approval| approval.id == approval_id) {
                existing.permission_issue = Some(issue.clone());
                if existing.delivery.is_none() {
                    existing.delivery = issue.delivery.clone();
                }
                if existing.delivery_error.is_none() {
                    existing.delivery_error = issue.failure_reason();
                }
                if existing.recovery_actions.is_empty() {
                    existing.recovery_actions = issue.recovery_actions.clone();
                }
                if existing.command.is_none() && !issue.command.trim().is_empty() {
                    existing.command = Some(issue.command.clone());
                }
                if existing.member_id.is_none() {
                    existing.member_id = issue.member_id.clone();
                }
                continue;
            }
        }
        if !blocked {
            continue;
        }
        let id = issue.identifier();
        if approvals.iter().any(|approval| approval.id == id) {
            continue;
        }
        let member_id = issue
            .member_id
            .clone()
            .map(|member| member.trim().to_owned())
            .filter(|member| !member.is_empty());
        let pane_id = member_id.as_deref().and_then(|member_id| {
            members.iter().find(|member| member.id == member_id).and_then(|member| member.pane_id)
        });
        let reason = issue
            .failure_reason()
            .unwrap_or_else(|| "等待中的权限请求尚未建立审批卡片".to_owned());
        let command = if !issue.command.trim().is_empty() {
            Some(issue.command.clone())
        } else if !issue.title.trim().is_empty() {
            Some(issue.title.clone())
        } else {
            None
        };
        let recovery_actions = if !issue.recovery_actions.is_empty() {
            issue.recovery_actions.clone()
        } else {
            issue
                .delivery
                .as_ref()
                .map(|delivery| delivery.recovery_actions.clone())
                .unwrap_or_default()
        };
        let mut delivery = issue.delivery.clone().unwrap_or_default();
        if delivery.state.is_empty() {
            delivery.state =
                if issue.state.is_empty() { "unmanaged".to_owned() } else { issue.state.clone() };
        }
        if delivery.reason_zh.is_none() {
            delivery.reason_zh = issue.reason_zh.clone().or_else(|| Some(reason.clone()));
        }
        if delivery.error.is_none() {
            delivery.error = issue.error.clone();
        }
        if delivery.recovery_actions.is_empty() {
            delivery.recovery_actions = recovery_actions.clone();
        }
        approvals.push(Approval {
            id,
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            member_id,
            pane_id,
            command,
            target_path: None,
            summary_zh: Some(reason),
            risk: "high".to_owned(),
            status: "blocked".to_owned(),
            created_at: delivery.updated_at.clone(),
            source: Some("acp".to_owned()),
            decided_by: None,
            reason: None,
            delivered: delivery.delivered,
            delivery_error: issue.failure_reason(),
            delivery: Some(delivery),
            recovery_actions,
            permission_issue: Some(issue.clone()),
        });
    }
}

/// Registry-side mirror of the hub's prefix matching (longest root first, then
/// name) so polls between resolves still know every repo above the cwd.
fn prefix_matches(cwd: Option<&Path>, projects: &[ProjectSummary]) -> Vec<ProjectMatch> {
    let Some(cwd) = cwd else {
        return Vec::new();
    };
    let mut matches: Vec<(usize, ProjectMatch)> = projects
        .iter()
        .filter_map(|project| {
            match_project_roots(cwd, project).map(|(root, length)| {
                (
                    length,
                    ProjectMatch {
                        project_id: project.id.clone(),
                        name: project.name.clone(),
                        root: project.root.clone(),
                        matched_root: Some(root),
                    },
                )
            })
        })
        .collect();
    matches
        .sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.name.cmp(&right.1.name)));
    matches.into_iter().map(|(_, matched)| matched).collect()
}

/// One cwd/root decomposed the same way `orch-hub`'s `wslPathKey` does, so the
/// panel and the hub agree on what "same repo" means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PathKind {
    Windows,
    Wsl,
    Posix,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PathSignature {
    pub(super) kind: PathKind,
    /// Lower-cased WSL distro; `None` for Windows and distro-less POSIX paths.
    pub(super) distro: Option<String>,
    /// Windows paths are lower-cased (NTFS is case-insensitive); WSL/POSIX keep
    /// their case because the Linux filesystem does not fold it.
    pub(super) canonical: String,
}

impl PathSignature {
    fn with_canonical(&self, canonical: String) -> Self {
        Self { kind: self.kind.clone(), distro: self.distro.clone(), canonical }
    }
}

/// `true` for `\\wsl.localhost\<distro>\…` and `\\wsl$\<distro>\…`.
pub(super) fn is_wsl_unc(raw: &str) -> bool {
    let slashed = raw.trim().replace('\\', "/");
    let Some(rest) = slashed.strip_prefix("//") else { return false };
    let host = rest.split('/').next().unwrap_or_default().to_ascii_lowercase();
    host == "wsl.localhost" || host == "wsl$"
}

/// Decompose one raw path into its signature (spec §3.5 forms 1–5). Pure string
/// work: the whole point is that matching never touches the 9P redirect, which
/// is unreachable on some Win11 machines.
pub(super) fn path_signature(raw: &str) -> Option<PathSignature> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let slashed = text.replace('\\', "/");
    if let Some(rest) = slashed.strip_prefix("//") {
        let mut parts = rest.splitn(2, '/');
        let host = parts.next().unwrap_or_default().to_ascii_lowercase();
        if host != "wsl.localhost" && host != "wsl$" {
            // `\\server\share\…` is not a registry root we can match.
            return None;
        }
        let mut tail = parts.next().unwrap_or_default().splitn(2, '/');
        let distro = tail.next().unwrap_or_default();
        if distro.is_empty() {
            return None;
        }
        let guest = tail.next().unwrap_or_default();
        return Some(PathSignature {
            kind: PathKind::Wsl,
            distro: Some(distro.to_ascii_lowercase()),
            canonical: canonical_posix(&format!("/{guest}")),
        });
    }
    let bytes = slashed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = &slashed[2..];
        // `F:relative` is drive-relative, not a root we can compare.
        if rest.is_empty() || rest.starts_with('/') {
            let drive = (bytes[0] as char).to_ascii_lowercase();
            return Some(PathSignature {
                kind: PathKind::Windows,
                distro: None,
                canonical: canonical_windows(drive, rest),
            });
        }
        return None;
    }
    if !slashed.starts_with('/') {
        return None;
    }
    // `/mnt/<盘>/…` is the Windows drive it automounts (spec §3.5 form 3).
    if let Some((drive, rest)) = wsl_mount_split(&slashed) {
        return Some(PathSignature {
            kind: PathKind::Windows,
            distro: None,
            canonical: canonical_windows(drive, rest),
        });
    }
    Some(PathSignature {
        kind: PathKind::Posix,
        distro: None,
        canonical: canonical_posix(&slashed),
    })
}

fn wsl_mount_split(slashed: &str) -> Option<(char, &str)> {
    let suffix = slashed.strip_prefix("/mnt/")?;
    let bytes = suffix.as_bytes();
    let drive = *bytes.first()?;
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    let rest = &suffix[1..];
    if rest.is_empty() || rest.starts_with('/') {
        Some(((drive as char).to_ascii_lowercase(), rest))
    } else {
        None
    }
}

fn canonical_windows(drive: char, rest: &str) -> String {
    format!("{drive}:{}", canonical_posix(rest).to_ascii_lowercase())
}

/// Collapse repeated separators and trailing slashes; the root stays `/`.
fn canonical_posix(path: &str) -> String {
    let mut canonical = String::with_capacity(path.len());
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        canonical.push('/');
        canonical.push_str(segment);
    }
    if canonical.is_empty() {
        canonical.push('/');
    }
    canonical
}

/// `parent` contains `child`. Windows never matches WSL or POSIX (spec §3.5.2):
/// the two runtimes must never share a team.
pub(super) fn signature_contains(parent: &PathSignature, child: &PathSignature) -> bool {
    match (&parent.kind, &child.kind) {
        (PathKind::Windows, PathKind::Windows) => {
            canonical_contains(&parent.canonical, &child.canonical)
        },
        (PathKind::Wsl, PathKind::Wsl) => {
            parent.distro == child.distro && canonical_contains(&parent.canonical, &child.canonical)
        },
        // A distro-less POSIX path is the only ambiguous pairing; the hub keeps
        // `distro` on both sides in the normal chain, so this stays a fallback.
        (PathKind::Posix, PathKind::Posix) => {
            canonical_contains(&parent.canonical, &child.canonical)
        },
        (PathKind::Wsl, PathKind::Posix) | (PathKind::Posix, PathKind::Wsl) => {
            canonical_contains(&parent.canonical, &child.canonical)
        },
        _ => false,
    }
}

fn canonical_contains(parent: &str, child: &str) -> bool {
    if parent == "/" {
        return child.starts_with('/');
    }
    if parent.ends_with('/') {
        return child.starts_with(parent);
    }
    child == parent
        || child.starts_with(parent) && child.as_bytes().get(parent.len()) == Some(&b'/')
}

/// `…/app-worktrees/dev` (or `…/app-wt/dev`) → the main repo's canonical path.
/// Worker tabs live in sibling worktrees, so without this the panel would lose
/// the team the moment a worker tab is focused (spec §3.5.3, R9).
fn worktree_main_canonical(canonical: &str) -> Option<String> {
    let parts: Vec<&str> = canonical.split('/').collect();
    for index in 1..parts.len() {
        let part = parts[index];
        let marker = part.strip_suffix("-worktrees").or_else(|| part.strip_suffix("-wt"));
        let Some(base) = marker.filter(|base| !base.is_empty()) else { continue };
        let mut rebuilt: Vec<&str> = parts[..index].to_vec();
        rebuilt.push(base);
        // Drop the worktree name that follows the marker component.
        if index + 1 < parts.len() {
            rebuilt.extend(parts.iter().skip(index + 2));
        }
        return Some(rebuilt.join("/"));
    }
    None
}

/// `[project.root]` when the hub sends no `roots` (older hubs, single-root
/// workspace).
fn project_root_signatures(project: &ProjectSummary) -> Vec<(String, PathSignature)> {
    let roots: Vec<&String> =
        if project.roots.is_empty() { vec![&project.root] } else { project.roots.iter().collect() };
    roots
        .into_iter()
        .filter(|root| !root.trim().is_empty())
        .filter_map(|root| path_signature(root).map(|signature| (root.clone(), signature)))
        .collect()
}

/// Longest registry root of `project` containing `cwd`, plus that root's
/// canonical length for the longest-prefix ordering.
pub(super) fn match_project_roots(cwd: &Path, project: &ProjectSummary) -> Option<(String, usize)> {
    let child = path_signature(&cwd.to_string_lossy())?;
    let roots = project_root_signatures(project);
    if roots.is_empty() {
        return None;
    }
    let mut candidates = vec![child.clone()];
    if let Some(main) = worktree_main_canonical(&child.canonical) {
        candidates.push(child.with_canonical(main));
    }
    let mut best: Option<(String, usize)> = None;
    for candidate in &candidates {
        for (root, signature) in &roots {
            if signature_contains(signature, candidate) {
                let length = signature.canonical.len();
                if best.as_ref().is_none_or(|(_, longest)| length > *longest) {
                    best = Some((root.clone(), length));
                }
            }
        }
    }
    best
}

pub(super) fn default_decide(
    endpoint: &HubEndpoint,
    project_id: &str,
    approval_id: &str,
    decision: ApprovalDecision,
) -> Result<ApprovalDecisionOutcome, String> {
    HubClient::new(endpoint.clone())
        .decide(project_id, approval_id, decision, "")
        .map_err(|error| error.to_string())
}

pub(super) fn default_recover(
    endpoint: &HubEndpoint,
    project_id: &str,
    approval: &Approval,
) -> Result<ApprovalRecoveryOutcome, String> {
    let client = HubClient::new(endpoint.clone());
    if approval.id.starts_with("issue:") {
        let issue = approval.permission_issue.as_ref();
        let member_id = issue
            .and_then(|issue| issue.member_id.clone())
            .or_else(|| approval.member_id.clone())
            .unwrap_or_default();
        let member_id = member_id.trim();
        if member_id.is_empty() {
            return Err("审批缺少工位成员，无法重试权限恢复".to_owned());
        }
        return client
            .recover_member_permission(
                project_id,
                member_id,
                issue.and_then(|issue| issue.permission_id.as_deref()),
                issue.and_then(|issue| issue.approval_id.as_deref()),
            )
            .map_err(|error| error.to_string());
    }
    client.recover_approval(project_id, &approval.id).map_err(|error| error.to_string())
}

pub(super) fn default_start(
    endpoint: &HubEndpoint,
    project_id: &str,
    options: StartOptions,
) -> Result<(), String> {
    HubClient::new(endpoint.clone())
        .start_project(project_id, options)
        .map_err(|error| error.to_string())
}

pub(super) fn default_stop(endpoint: &HubEndpoint, project_id: &str) -> Result<(), String> {
    HubClient::new(endpoint.clone()).stop_project(project_id).map_err(|error| error.to_string())
}

pub(super) fn default_restart_member(project_id: &str, member_id: &str) -> Result<(), String> {
    let endpoint = discover_hub(crate::teams::default_home().as_deref())
        .unwrap_or_else(|| HubEndpoint { url: FALLBACK_HUB_URL.to_owned() });
    HubClient::new(endpoint)
        .restart_member(project_id, member_id)
        .map_err(|error| error.to_string())
}

pub(super) fn retry_member_quota(project_id: &str, member_id: &str) -> Result<(), String> {
    let endpoint = discover_hub(crate::teams::default_home().as_deref())
        .unwrap_or_else(|| HubEndpoint { url: FALLBACK_HUB_URL.to_owned() });
    HubClient::new(endpoint)
        .retry_member_quota(project_id, member_id)
        .map_err(|error| error.to_string())
}

pub(super) fn default_stop_member(project_id: &str, member_id: &str) -> Result<(), String> {
    let endpoint = discover_hub(crate::teams::default_home().as_deref())
        .unwrap_or_else(|| HubEndpoint { url: FALLBACK_HUB_URL.to_owned() });
    HubClient::new(endpoint).stop_member(project_id, member_id).map_err(|error| error.to_string())
}

pub(super) fn default_bind_member(
    project_id: &str,
    member_id: &str,
    pane_id: i64,
    window_id: Option<i64>,
) -> Result<(), String> {
    let endpoint = discover_hub(crate::teams::default_home().as_deref())
        .unwrap_or_else(|| HubEndpoint { url: FALLBACK_HUB_URL.to_owned() });
    HubClient::new(endpoint)
        .bind_member(project_id, member_id, pane_id, window_id)
        .map_err(|error| error.to_string())
}

pub(super) fn default_bind_member_current(project_id: &str, member_id: &str) -> Result<(), String> {
    default_hub_client()
        .bind_member_current(project_id, member_id)
        .map_err(|error| error.to_string())
}

pub(super) fn default_create_thread(
    project_id: &str,
    request: CreateThreadRequest,
    roster: Vec<Member>,
) -> Result<CreateThreadOutcome, String> {
    default_hub_client()
        .create_thread(project_id, &request, &roster)
        .map_err(|error| error.to_string())
}

pub(super) fn default_send_thread_message(
    project_id: &str,
    thread_id: &str,
    body: &str,
    reply_to: Option<&str>,
    attachments: &[String],
    joint: bool,
) -> Result<Option<TeamMessage>, String> {
    default_hub_client()
        .send_thread_message_with_options(
            project_id,
            thread_id,
            "all",
            body,
            "chat",
            reply_to,
            attachments,
            joint,
        )
        .map_err(|error| error.to_string())
}

pub(super) fn default_submit_card(
    project_id: &str,
    message_id: &str,
    response: &crate::teams::CardResponse,
) -> Result<crate::teams::CardSubmitOutcome, crate::teams::CardSubmitError> {
    default_hub_client().submit_card(project_id, message_id, response)
}

pub(super) type TeamsMarkThreadRead = Arc<
    dyn Fn(&str, &str, &str, u64) -> Result<crate::teams::ThreadReadCursor, String>
        + Send
        + Sync,
>;

pub(super) fn default_mark_thread_read(
    project_id: &str,
    thread_id: &str,
    member_id: &str,
    upto_rowid: u64,
) -> Result<crate::teams::ThreadReadCursor, String> {
    default_hub_client()
        .mark_thread_read(project_id, thread_id, member_id, upto_rowid)
        .map_err(|error| error.to_string())
}

pub(super) fn default_revoke_message(
    project_id: &str,
    message_id: &str,
) -> Result<TeamMessage, String> {
    default_hub_client().revoke_message(project_id, message_id).map_err(|error| error.to_string())
}

pub(super) type TeamsPatchThread =
    Arc<dyn Fn(&str, &str, &crate::teams::ThreadPatch) -> Result<ThreadInfo, String> + Send + Sync>;

pub(super) fn default_patch_thread(
    project: &str,
    thread: &str,
    patch: &crate::teams::ThreadPatch,
) -> Result<ThreadInfo, String> {
    default_hub_client().patch_thread(project, thread, patch).map_err(|e| e.to_string())
}

pub(super) fn default_override_thread(
    project_id: &str,
    thread_id: &str,
    revision: u64,
    change: &ThreadChange,
) -> Result<ThreadProtocol, String> {
    default_hub_client()
        .human_override_thread(project_id, thread_id, revision, change)
        .map_err(|error| error.to_string())
}

pub(super) fn default_switch_member_model(
    project_id: &str,
    member_id: &str,
    cli: &str,
    model: &str,
    live_switch: bool,
) -> Result<MemberModelUpdateOutcome, String> {
    let client = default_hub_client();
    if live_switch {
        client
            .switch_member_model(project_id, member_id, cli, model)
            .map(|()| MemberModelUpdateOutcome::HotSwitched)
            .map_err(|error| error.to_string())
    } else {
        client
            .update_member_model_roster(project_id, member_id, cli, model)
            .map_err(|error| error.to_string())
    }
}

pub(super) fn default_templates() -> Result<TeamTemplateCatalog, String> {
    default_hub_client().team_templates().map_err(|error| error.to_string())
}

/// Only explicit discussions and protocol projections belong to the chat directory.
/// Recent job messages remain available to the activity views.
pub(super) fn normalize_discussions(
    threads: &mut Vec<ThreadInfo>,
    protocols: &mut Vec<ThreadProtocol>,
) {
    let visible = |id: &str| !id.trim().is_empty() && !id.trim().starts_with("run:");
    let discussion = |thread: &ThreadInfo| {
        visible(&thread.id)
            && matches!(thread.kind.as_str(), "team" | "protocol" | "discussion" | "chat" | "")
    };
    protocols.retain(|protocol| {
        visible(&protocol.thread_id)
            && !threads.iter().any(|t| t.id == protocol.thread_id && !discussion(t))
    });
    threads.retain(|thread| {
        discussion(thread)
            && !protocols.iter().any(|p| {
                p.thread_id == thread.id && matches!(p.state.as_str(), "aborted" | "archived")
            })
    });
    protocols.retain(|p| !matches!(p.state.as_str(), "aborted" | "archived"));
    ensure_general_thread(threads);
    for proto in protocols {
        if !threads.iter().any(|t| t.id == proto.thread_id) {
            threads.push(ThreadInfo {
                id: proto.thread_id.clone(),
                title: proto.title.clone().unwrap_or_default(),
                kind: "protocol".into(),
                ..Default::default()
            });
        }
    }
}

fn ensure_general_thread(threads: &mut Vec<ThreadInfo>) {
    if !threads.iter().any(|thread| thread.id == "general") {
        threads.insert(
            0,
            ThreadInfo {
                id: "general".to_owned(),
                title: "general".to_owned(),
                kind: "team".to_owned(),
                ..ThreadInfo::default()
            },
        );
    }
}

fn fallback_thread_messages(recent: &[TeamMessage], thread_id: &str) -> Vec<TeamMessage> {
    recent
        .iter()
        .filter(|message| {
            message.thread_id == thread_id
                || (thread_id == "general" && message.thread_id.trim().is_empty())
        })
        .cloned()
        .collect()
}

pub(super) fn default_update_approval(
    project_id: &str,
    update: ApprovalConfigUpdate,
) -> Result<ApprovalConfig, String> {
    default_hub_client().set_approval_config(project_id, &update).map_err(|error| error.to_string())
}

pub(super) fn default_add_member(project_id: &str, member: NewTeamMember) -> Result<(), String> {
    default_hub_client().add_team_member(project_id, &member).map_err(|error| error.to_string())
}

fn default_hub_client() -> HubClient {
    let endpoint = discover_hub(crate::teams::default_home().as_deref())
        .unwrap_or_else(|| HubEndpoint { url: FALLBACK_HUB_URL.to_owned() });
    HubClient::new(endpoint)
}

pub(super) fn default_toggle_script(
    project_id: &str,
    script_id: &str,
    action: ScriptAction,
) -> Result<(), String> {
    let client = default_hub_client();
    match action {
        ScriptAction::Start => client.start_script(project_id, script_id),
        ScriptAction::Stop => client.stop_script(project_id, script_id),
        ScriptAction::ResetThenStart => client
            .reset_script(project_id, script_id)
            .and_then(|()| client.start_script(project_id, script_id)),
    }
    .map_err(|error| error.to_string())
}

pub(super) fn default_toggle_recovery(project_id: &str, enabled: bool) -> Result<(), String> {
    default_hub_client().toggle_recovery(project_id, enabled).map_err(|error| error.to_string())
}

pub(super) fn default_reset_recovery(project_id: &str) -> Result<(), String> {
    default_hub_client().reset_recovery(project_id).map_err(|error| error.to_string())
}

pub(super) fn default_reports(project_id: &str) -> Result<Vec<ReportRun>, String> {
    let endpoint = discover_hub(crate::teams::default_home().as_deref())
        .unwrap_or_else(|| HubEndpoint { url: FALLBACK_HUB_URL.to_owned() });
    HubClient::new(endpoint).list_reports(project_id).map_err(|error| error.to_string())
}

pub(super) fn default_report_content(
    project_id: &str,
    run_id: &str,
    name: &str,
) -> Result<String, String> {
    let endpoint = discover_hub(crate::teams::default_home().as_deref())
        .unwrap_or_else(|| HubEndpoint { url: FALLBACK_HUB_URL.to_owned() });
    HubClient::new(endpoint)
        .read_report(project_id, run_id, name)
        .map_err(|error| error.to_string())
}

/// Prefer explicit member ownership over unrelated registry roots. Older hubs
/// can still identify the current project's panes through its last snapshot.
pub(super) fn follow_project<'a>(
    query: &TeamsFetchQuery,
    projects: &'a [ProjectSummary],
) -> Option<&'a str> {
    if let Some(pane) = query.pane_id.filter(|id| *id > 0) {
        if let Some(owner) = projects
            .iter()
            .find(|project| {
                project.member_bindings.iter().flatten().any(|member| member.pane_id == Some(pane))
            })
            .or_else(|| {
                projects.iter().find(|project| {
                    project.member_bindings.is_none()
                        && query.previous_owner.as_ref() == Some(&project.id)
                })
            })
        {
            return Some(&owner.id);
        }
    }
    if let Some(cwd) = query.cwd.as_ref().and_then(|path| path_signature(&path.to_string_lossy())) {
        let mut best = None;
        for project in projects {
            for member in project.member_bindings.iter().flatten() {
                let Some(root) = member.worktree.as_deref().and_then(path_signature) else {
                    continue;
                };
                let length = root.canonical.len();
                if signature_contains(&root, &cwd) && best.is_none_or(|(_, size)| length > size) {
                    best = Some((project.id.as_str(), length));
                }
            }
        }
        if let Some((id, _)) = best {
            return Some(id);
        }
    }
    let group = query.group.as_deref()?.trim();
    projects
        .iter()
        .find(|project| !group.is_empty() && project.group.as_deref() == Some(group))
        .map(|project| project.id.as_str())
}

/// Longest root prefix wins. No project means the cwd is unbound: the panel then
/// shows an empty state instead of picking an arbitrary registry entry.
pub(super) fn select_project(cwd: Option<&Path>, projects: &[ProjectSummary]) -> Option<usize> {
    let cwd = cwd?;
    let mut best: Option<(usize, usize)> = None;
    for (index, project) in projects.iter().enumerate() {
        let Some((_, length)) = match_project_roots(cwd, project) else { continue };
        if best.is_none_or(|(_, longest)| length > longest) {
            best = Some((index, length));
        }
    }
    best.map(|(index, _)| index)
}
