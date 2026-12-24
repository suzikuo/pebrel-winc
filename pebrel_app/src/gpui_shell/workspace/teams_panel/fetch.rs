//! Hub plumbing for the Teams panel: the default poll implementation plus the
//! action seams (decide/start/stop/restart/reports) that tests replace.
//!
//! Kept out of `mod.rs` so the state machine and the skeleton layout stay
//! readable; the panel only ever calls through the `Arc<dyn Fn>` seam types.

use super::route::{
    CachedHubMatch, PaneOwnerSnapshot, RootHealthMap, RouteOutcome, RoutedEvidence,
    current_hub_matches, probe_root_health, route_query,
};
use super::*;
use crate::teams::{
    Approval, ApprovalConfig, ApprovalConfigUpdate, ApprovalDecisionOutcome, ApprovalDelivery,
    ApprovalRecoveryOutcome, CreateThreadOutcome, CreateThreadRequest, HubClient,
    MemberSettingsResult, MemberSettingsUpdate, NewTeamMember, PermissionIssue, RecoverySummary, ScriptsSummary,
    TeamSnapshot, TeamTemplateCatalog, ThreadInfo, ThreadProtocol, discover_hub,
};
use std::time::Instant;

pub(super) use super::route::{is_wsl_unc, match_project_roots};

pub(super) const FALLBACK_HUB_URL: &str = "http://127.0.0.1:4318";

/// One registry poll plus details for the explicit selection or pane match.
#[derive(Clone, Default, PartialEq, Eq)]
pub(in crate::gpui_shell::workspace) struct TeamsSnapshot {
    pub all_projects: Vec<ProjectSummary>,
    pub pending_held: crate::teams::HeldSummary,
    pub project: Option<ProjectSummary>,
    pub approvals: Vec<Approval>,
    pub workspace_approvals: Vec<Approval>,
    pub members: Vec<Member>,
    pub jobs: Vec<Job>,
    pub runs: Vec<Run>,
    pub recent_messages: Vec<TeamMessage>,
    pub threads: Vec<ThreadInfo>,
    /// The bound project's full snapshot has not arrived or its request failed.
    pub project_snapshot_unavailable: bool,
    /// Neither the project snapshot nor the lightweight endpoint returned a list.
    pub discussion_list_failed: bool,
    /// Team journal events for the bound team, newest first (`/snapshot`).
    pub activity_events: Vec<crate::teams::ActivityEvent>,
    /// Unresolved blocking alerts counted by the backend for the bound team.
    pub active_alerts: u32,
    /// Aggregate cross-team events (`GET /api/activity`) fetched while the
    /// timeline is scoped to all teams; empty otherwise.
    pub all_activity_events: Vec<crate::teams::ActivityEvent>,
    pub protocols: Vec<ThreadProtocol>,
    pub joint_reviews: Vec<crate::teams::JointReview>,
    pub thread_messages: Vec<TeamMessage>,
    /// Newest per-channel messages fetched alongside an anchored history page,
    /// so live arrival counting is independent of the anchor page and the
    /// team-wide `recent_messages` projection. `None` without an anchor or when
    /// the per-channel request fails.
    pub thread_live_messages: Option<Vec<TeamMessage>>,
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
    /// Explicitly selected project id that vanished from the registry: the UI
    /// keeps the selection intent and asks the user to choose again.
    pub missing_project: Option<String>,
    /// Project ids left tied by the strongest routing evidence layer.
    pub ambiguous_projects: Vec<String>,
    /// Only Hub-supplied aliases are carried between resolves. Registry matches
    /// are recomputed on each poll from the current project roots.
    pub hub_matches: Vec<CachedHubMatch>,
}

impl TeamsSnapshot {
    pub(super) fn sort_projects(&mut self) {
        self.all_projects.sort_by(|a, b| {
            (a.state != "running", &a.name, &a.id).cmp(&(b.state != "running", &b.name, &b.id))
        });
    }
}

/// One background poll result. `snapshot` keeps the last good data on error.
#[derive(Clone)]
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
    pub pane_instance: Option<gpui::EntityId>,
    pub group: Option<String>,
    /// Legacy same-pane owner snapshot used only when `member_bindings` is absent.
    pub pane_snapshot: Option<PaneOwnerSnapshot>,
    pub resolve: bool,
    pub project_id: Option<String>,
    /// Path evidence cached from the last active resolve, so polls between
    /// resolves feed the same selection function without re-resolving.
    pub cached_matches: Vec<CachedHubMatch>,
    pub thread_id: Option<String>,
    pub thread_anchor_rowid: Option<u64>,
    /// Also read the aggregate cross-team activity page this poll (all-teams
    /// timeline scope). Ordinary polls skip the extra request.
    pub activity_all: bool,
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
/// Apply the selected agent and member settings in one Hub request.
pub(in crate::gpui_shell::workspace) type TeamsUpdateMember = Arc<
    dyn Fn(Option<HubEndpoint>, &str, &str, &MemberSettingsUpdate)
        -> Result<MemberSettingsResult, String> + Send + Sync,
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

impl TeamsPanel {
    pub(super) fn start_polling(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.sync_draft_refs(cx);
        self.poll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let keep = this
                    .update(cx, |panel, cx| {
                        if !panel.active || panel.generation != generation {
                            return false;
                        }
                        panel.sync_draft_refs(cx);
                        panel.refresh_expanded_discussions(cx);
                        if !panel.loading {
                            panel.start_fetch(cx);
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    pub(super) fn start_fetch(&mut self, cx: &mut Context<Self>) {
        if self.command_center.is_some() {
            self.fetch_command_center(cx);
            return;
        }
        let fetch = self.fetch.clone();
        let mut query = TeamsFetchQuery {
            resolve: std::mem::take(&mut self.resolve_pending),
            // Only an explicit user pick (or a draft-deferred team) pins the
            // snapshot. Auto-follow re-evaluates evidence every poll.
            project_id: self.explicit_project_id(),
            cached_matches: self.data.hub_matches.clone(),
            thread_id: Some(
                self.pending_reminder_jump
                    .as_ref()
                    .map(|jump| jump.thread_id.clone())
                    .unwrap_or_else(|| self.active_thread_id()),
            ),
            thread_anchor_rowid: if self.pending_reminder_jump.is_some() {
                None
            } else {
                self.chat_anchor_rowid
            },
            // The all-teams activity timeline only pays for its aggregate read
            // while it is actually visible.
            activity_all: self.activity_drawer_all_open(),
            ..Default::default()
        };
        if self.wide_chat {
            query.resolve = false;
        } else {
            query.cwd = self.cwd.clone();
            query.pane_id = self.active_pane_id;
            query.pane_instance = self.active_pane_instance;
            query.group = self.active_group.clone();
            query.pane_snapshot = self.pane_owner_for_fetch();
        }
        let selected_project = query.project_id.clone();
        let generation = self.generation;
        let pane_context = (query.pane_id, query.pane_instance);
        self.loading = true;
        let task = cx.background_executor().spawn(async move { (fetch)(query) });
        self.fetch_task = Some(cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _ = this.update(cx, |panel, cx| {
                let loading_painted = panel.loading_painted;
                panel.loading = false;
                panel.loading_painted = false;
                if panel.generation != generation
                    || (panel.wide_chat && panel.selected_project != selected_project)
                    || (!panel.wide_chat
                        && (panel.active_pane_id, panel.active_pane_instance) != pane_context)
                {
                    return;
                }
                let changed = panel.apply(outcome, cx);
                panel.sync_chat_feed(cx);
                panel.resume_ephemeral(cx);
                let refetch = std::mem::take(&mut panel.pending_anchor_refetch);
                if changed || loading_painted {
                    cx.notify();
                }
                if refetch {
                    panel.start_fetch(cx);
                }
            });
        }));
    }
}

pub(super) fn route_poll(
    query: &TeamsFetchQuery,
    resolved: Option<Vec<ProjectMatch>>,
    projects: &[ProjectSummary],
    probe: impl FnOnce(&[ProjectSummary], &[ProjectMatch]) -> RootHealthMap,
) -> (RoutedEvidence, Vec<CachedHubMatch>) {
    let hub_matches = current_hub_matches(resolved, &query.cached_matches, projects);
    let paths: Vec<_> = hub_matches.iter().map(|entry| entry.path.clone()).collect();
    let health = probe(projects, &paths);
    (route_query(query, &paths, projects, &health, Instant::now()), hub_matches)
}

pub(in crate::gpui_shell::workspace) fn default_fetch(query: TeamsFetchQuery) -> TeamsFetchResult {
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
    // Resolve can discover a project, so list the registry afterward. The poll
    // checks the resolved roots against that list before routing or caching them.
    let resolve_matches = if query.resolve {
        query
            .cwd
            .as_deref()
            .and_then(|root| client.resolve_project(root).ok())
            .map(|resolved| resolved.matches)
    } else {
        None
    };
    let mut matches = Vec::new();
    let snapshot = (|| {
        let projects = client.list_projects().map_err(|error| error.to_string())?;
        let (routed, hub_matches) = route_poll(&query, resolve_matches, &projects, probe_root_health);
        let outcome = routed.outcome;
        matches = routed.matches;
        let (project, missing_project, ambiguous_projects) = match &outcome {
            RouteOutcome::Selected { project_id, .. } => {
                let project = projects.iter().find(|project| project.id == *project_id).cloned();
                (project, None, Vec::new())
            },
            RouteOutcome::ExplicitMissing { project_id } => {
                (None, Some(project_id.clone()), Vec::new())
            },
            RouteOutcome::Ambiguous { candidates, .. } => (
                None,
                None,
                candidates.iter().map(|candidate| candidate.project_id.clone()).collect(),
            ),
            RouteOutcome::Unresolved => (None, None, Vec::new()),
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
        let mut workspace_approvals = client.list_actionable_approvals().unwrap_or_default();
        workspace_approvals.retain(|approval| {
            approval.is_actionable()
                && projects.iter().any(|project| project.id == approval.project_id)
        });
        let mut approvals: Vec<_> = workspace_approvals
            .iter()
            .filter(|approval| project.as_ref().is_some_and(|p| p.id == approval.project_id))
            .cloned()
            .collect();
        let mut project_snapshot_unavailable = false;
        let mut discussion_list_failed = false;
        let (
            pending_held,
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
            activity_events,
            active_alerts,
        ) = match &project {
            Some(project) => match client.snapshot(&project.id) {
                Ok(TeamSnapshot {
                    pending_held,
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
                    activity_events,
                    active_alerts,
                }) => (
                    pending_held,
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
                    activity_events,
                    active_alerts,
                ),
                Err(_) => {
                    project_snapshot_unavailable = true;
                    discussion_list_failed = true;
                    (
                        crate::teams::HeldSummary::default(),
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
                        Vec::new(),
                        0,
                    )
                },
            },
            None => (
                crate::teams::HeldSummary::default(),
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
                Vec::new(),
                0,
            ),
        };
        if let Some(project) = &project {
            merge_permission_issues(&mut approvals, &permission_issues, project, &members);
        }
        if let Some(project) = &project {
            if !daemon_offline {
                if let Ok(extra_threads) = client.list_threads(&project.id) {
                    discussion_list_failed = false;
                    for thread in extra_threads {
                        if !threads.iter().any(|existing| existing.id == thread.id) {
                            threads.push(thread);
                        }
                    }
                }
            }
        }
        if !discussion_list_failed {
            normalize_discussions(&mut threads, &mut protocols);
        }
        let active_thread_id =
            query.thread_id.clone().filter(|id| threads.iter().any(|t| t.id == *id));
        let (thread_messages, live_messages) = match (&project, active_thread_id.as_deref()) {
            (Some(project), Some(tid)) => {
                if daemon_offline {
                    (fallback_thread_messages(&recent_messages, tid), None)
                } else if let Some(anchor) = query.thread_anchor_rowid {
                    let anchored = client
                        .list_thread_messages_around(&project.id, tid, anchor)
                        .unwrap_or_else(|_| fallback_thread_messages(&recent_messages, tid));
                    let live = client.list_thread_messages(&project.id, tid).ok();
                    (anchored, live)
                } else {
                    (
                        client
                            .list_thread_messages(&project.id, tid)
                            .unwrap_or_else(|_| fallback_thread_messages(&recent_messages, tid)),
                        None,
                    )
                }
            },
            _ => (Vec::new(), None),
        };
        let approval_config = project
            .as_ref()
            .and_then(|project| client.approval_config(&project.id).ok())
            .unwrap_or_default();
        // The all-teams timeline reuses the hub aggregate page; ordinary polls
        // never pay for this extra read.
        let all_activity_events = if query.activity_all {
            client.all_activity(ACTIVITY_PAGE_LIMIT)
                .map(|page| page.activity_events)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Ok(TeamsSnapshot {
            all_projects: projects,
            pending_held,
            project,
            approvals,
            workspace_approvals,
            members,
            jobs,
            runs,
            recent_messages,
            threads,
            project_snapshot_unavailable,
            discussion_list_failed,
            protocols,
            joint_reviews,
            thread_messages,
            thread_live_messages: live_messages,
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
            missing_project,
            ambiguous_projects,
            hub_matches,
            activity_events,
            active_alerts,
            all_activity_events,
        })
    })();
    TeamsFetchResult { endpoint: Some(endpoint), online: true, snapshot, matches }
}

/// One activity page size shared by the snapshot projection and the aggregate
/// all-teams read.
pub(super) const ACTIVITY_PAGE_LIMIT: u32 = 50;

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

pub(super) fn default_update_member(
    endpoint: Option<HubEndpoint>,
    project: &str,
    member: &str,
    update: &MemberSettingsUpdate,
) -> Result<MemberSettingsResult, String> {
    endpoint.map(HubClient::new).unwrap_or_else(default_hub_client)
        .update_member(project, member, update)
        .map_err(|error| error.to_string())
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
    protocols.retain(|protocol| {
        visible_discussion_id(&protocol.thread_id)
            && !threads.iter().any(|t| t.id == protocol.thread_id && !is_discussion(t))
    });
    threads.retain(|thread| {
        is_discussion(thread)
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

fn visible_discussion_id(id: &str) -> bool {
    !id.trim().is_empty() && !id.trim().starts_with("run:")
}

pub(super) fn is_discussion(thread: &ThreadInfo) -> bool {
    visible_discussion_id(&thread.id)
        && matches!(thread.kind.as_str(), "team" | "protocol" | "discussion" | "chat" | "")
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

/// The GPUI test scheduler runs background tasks inline. Keep fixture HTTP
/// off that scheduler so tests can drive navigation with a response held open.
pub(super) fn spawn_polish_request<T: Send + 'static>(
    cx: &Context<TeamsPanel>,
    request: impl FnOnce() -> Result<T, crate::teams::HubError> + Send + 'static,
) -> Task<Result<T, crate::teams::HubError>> {
    #[cfg(all(test, feature = "gpui-test-support"))]
    {
        use std::sync::mpsc::{TryRecvError, channel};
        let (send, receive) = channel();
        std::thread::spawn(move || {
            let _ = send.send(request());
        });
        let executor = cx.background_executor().clone();
        cx.background_executor().spawn(async move {
            // Only the test thread may wake tasks on GPUI's simulated scheduler.
            loop {
                match receive.try_recv() {
                    Ok(result) => return result,
                    Err(TryRecvError::Empty) => executor.timer(Duration::from_millis(1)).await,
                    Err(TryRecvError::Disconnected) => {
                        return Err(crate::teams::HubError::Unavailable("fixture request cancelled".into()));
                    },
                }
            }
        })
    }
    #[cfg(not(all(test, feature = "gpui-test-support")))]
    cx.background_executor().spawn(async move { request() })
}

pub(super) fn default_hub_client() -> HubClient {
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
