//! Teams side panel: the team bound to the active pane cwd, its pending
//! approvals and members.
//!
//! The panel owns its polling loop and only runs while the drawer is open on the
//! Teams tab. Network calls always execute on the background executor; GPUI
//! updates are guarded by a generation so a late answer cannot overwrite a newer
//! snapshot. Pane navigation is emitted as [`FocusPaneRequested`] and handled by
//! the workspace, which owns the private pane focus path.

use super::*;
use crate::i18n::Message;
use crate::teams::{
    discover_hub, Approval, ApprovalDecision, HubClient, HubEndpoint, Job, Member,
    Message as TeamMessage, ProjectMatch, ProjectSummary, ReportRun, StartOptions, TeamSnapshot,
};
use gpui::Task;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[cfg(all(test, feature = "gpui-test-support"))]
#[path = "teams_panel_tests.rs"]
mod tests;
#[path = "teams_views.rs"]
mod views;

const POLL_INTERVAL: Duration = Duration::from_millis(2500);
const FALLBACK_HUB_URL: &str = "http://127.0.0.1:4318";
const START_COMMAND: &str = "orch hub start";
const HUB_START_GRACE: Duration = Duration::from_millis(700);
const RECENT_MESSAGE_LIMIT: usize = 6;

/// Snapshot returned by one hub poll. `project` is the single team bound to the
/// active pane cwd; `None` means the cwd has no registered project.
#[derive(Clone, Default)]
pub(super) struct TeamsSnapshot {
    pub project: Option<ProjectSummary>,
    pub approvals: Vec<Approval>,
    pub members: Vec<Member>,
    pub jobs: Vec<Job>,
    pub recent_messages: Vec<TeamMessage>,
}

/// One background poll result. `snapshot` keeps the last good data on error.
pub(super) struct TeamsFetchResult {
    pub endpoint: Option<HubEndpoint>,
    pub online: bool,
    pub snapshot: Result<TeamsSnapshot, String>,
    /// Every repo matched by the last resolve (multi-repo capsules). Empty on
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
/// capsule the user picked without re-resolving.
#[derive(Clone, Debug, Default)]
pub(super) struct TeamsFetchQuery {
    pub cwd: Option<PathBuf>,
    pub resolve: bool,
    pub project_id: Option<String>,
}

pub(super) type TeamsFetch = Arc<dyn Fn(TeamsFetchQuery) -> TeamsFetchResult + Send + Sync>;
pub(super) type TeamsDecide =
    Arc<dyn Fn(&HubEndpoint, &str, &str, ApprovalDecision) -> Result<(), String> + Send + Sync>;
pub(super) type TeamsStart = Arc<
    dyn Fn(&HubEndpoint, &str, StartOptions) -> Result<(), String> + Send + Sync,
>;
pub(super) type TeamsStop =
    Arc<dyn Fn(&HubEndpoint, &str) -> Result<(), String> + Send + Sync>;
/// One offline-member restart; the hub endpoint is discovered by the default
/// implementation, so the seam only takes the project and member ids.
pub(super) type TeamsRestartMember = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;
/// Reports live under `GET /api/projects/:id/reports`; the endpoint is
/// discovered by the default implementation, so the seam takes the project id.
pub(super) type TeamsReports = Arc<dyn Fn(&str) -> Result<Vec<ReportRun>, String> + Send + Sync>;

/// Emitted when a member row is clicked; the workspace resolves the pane.
pub(super) struct FocusPaneRequested {
    pub pane_id: i64,
    pub window_id: Option<i64>,
}

/// Emitted by "start Hub": the workspace opens the background hub terminal tab.
/// The panel does not spawn a process itself, so the hub is owned by Pebrel.
pub(super) struct OpenHubTabRequested;

/// Emitted when the user opens a brief/report/team.json; the workspace routes
/// the path through its native document tabs.
pub(super) struct OpenDocumentRequested {
    pub path: PathBuf,
}

/// Top-level sections of the panel. The data source (one snapshot poll plus a
/// separate reports fetch) is shared; the segment only changes rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Segment {
    #[default]
    Overview,
    Jobs,
    Messages,
    Reports,
}

pub(super) struct TeamsPanel {
    pub(super) data: TeamsSnapshot,
    pub(super) endpoint: Option<HubEndpoint>,
    pub(super) online: bool,
    pub(super) error: Option<String>,
    pub(super) loading: bool,
    pub(super) active: bool,
    pub(super) generation: u64,
    pub(super) cwd: Option<PathBuf>,
    pub(super) poll_task: Option<Task<()>>,
    pub(super) fetch_task: Option<Task<()>>,
    pub(super) deciding: std::collections::HashSet<String>,
    /// Member ids whose restart request is in flight (re-entry guard).
    pub(super) restarting: std::collections::HashSet<String>,
    pub(super) decision_error: Option<(String, String)>,
    pub(super) copied: bool,
    copy_reset: Option<Task<()>>,
    /// Focused pane / tab group of the workspace, refreshed every frame so a
    /// start request can reuse the pane the user is looking at.
    pub(super) active_pane_id: Option<i64>,
    pub(super) active_group: Option<String>,
    /// Set while the cwd changed; the next fetch resolves it once.
    pub(super) resolve_pending: bool,
    /// Repos the active cwd resolves to; more than one renders the capsule row.
    pub(super) matches: Vec<ProjectMatch>,
    /// Project the panel currently shows or is fetching (capsule selection).
    pub(super) selected_project: Option<String>,
    /// Project id whose start/stop request is in flight (re-entry guard).
    pub(super) controlling: Option<String>,
    pub(super) control_starting: bool,
    pub(super) hub_starting: bool,
    pub(super) control_error: Option<String>,
    pub(super) restart_error: Option<String>,
    pub(super) control_notice: Option<Message>,
    pub(super) history_expanded: bool,
    pub(super) segment: Segment,
    /// Job id whose detail block is expanded in the Jobs segment.
    pub(super) expanded_job: Option<String>,
    pub(super) reports: Vec<ReportRun>,
    pub(super) reports_loading: bool,
    pub(super) reports_error: Option<String>,
    pub(super) reports_task: Option<Task<()>>,
    pub(super) fetch: TeamsFetch,
    pub(super) decide_fn: TeamsDecide,
    pub(super) start_fn: TeamsStart,
    pub(super) stop_fn: TeamsStop,
    pub(super) restart_member_fn: TeamsRestartMember,
    pub(super) reports_fn: TeamsReports,
}

impl gpui::EventEmitter<FocusPaneRequested> for TeamsPanel {}
impl gpui::EventEmitter<OpenHubTabRequested> for TeamsPanel {}
impl gpui::EventEmitter<OpenDocumentRequested> for TeamsPanel {}

impl TeamsPanel {
    pub(super) fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            data: TeamsSnapshot::default(),
            endpoint: None,
            online: false,
            error: None,
            loading: false,
            active: false,
            generation: 0,
            cwd: None,
            poll_task: None,
            fetch_task: None,
            deciding: std::collections::HashSet::new(),
            restarting: std::collections::HashSet::new(),
            decision_error: None,
            copied: false,
            copy_reset: None,
            active_pane_id: None,
            active_group: None,
            resolve_pending: false,
            matches: Vec::new(),
            selected_project: None,
            controlling: None,
            control_starting: false,
            hub_starting: false,
            control_error: None,
            restart_error: None,
            control_notice: None,
            history_expanded: false,
            segment: Segment::Overview,
            expanded_job: None,
            reports: Vec::new(),
            reports_loading: false,
            reports_error: None,
            reports_task: None,
            fetch: Arc::new(default_fetch),
            decide_fn: Arc::new(default_decide),
            start_fn: Arc::new(default_start),
            stop_fn: Arc::new(default_stop),
            restart_member_fn: Arc::new(default_restart_member),
            reports_fn: Arc::new(default_reports),
        }
    }

    /// Workspace context for start requests (focused pane and tab group).
    pub(super) fn set_context(&mut self, pane_id: Option<i64>, group: Option<String>) {
        self.active_pane_id = pane_id;
        self.active_group = group;
    }

    /// Called every frame by the details panel. Polling only runs while the
    /// Teams tab is the visible drawer content.
    pub(super) fn set_active(
        &mut self,
        active: bool,
        cwd: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if active {
            let cwd_changed = cwd != self.cwd;
            if cwd_changed {
                self.cwd = cwd;
                self.resolve_pending = true;
                // Capsules and an explicit pick belong to the previous cwd.
                self.matches.clear();
                self.selected_project = None;
            }
            if !self.active {
                self.active = true;
                self.start_polling(cx);
                self.start_fetch(cx);
            } else if cwd_changed {
                self.start_fetch(cx);
            }
        } else if self.active {
            self.active = false;
            self.generation = self.generation.wrapping_add(1);
            self.poll_task = None;
            self.fetch_task = None;
            self.reports_task = None;
            self.reports_loading = false;
            self.loading = false;
        }
    }

    fn start_polling(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.poll_task = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POLL_INTERVAL).await;
            let keep = this
                .update(cx, |panel, cx| {
                    if !panel.active || panel.generation != generation {
                        return false;
                    }
                    panel.start_fetch(cx);
                    true
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        }));
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.start_fetch(cx);
        if self.segment == Segment::Reports {
            self.load_reports(cx);
        }
    }

    fn start_fetch(&mut self, cx: &mut Context<Self>) {
        let fetch = self.fetch.clone();
        let query = TeamsFetchQuery {
            cwd: self.cwd.clone(),
            resolve: std::mem::take(&mut self.resolve_pending),
            project_id: self.selected_project.clone(),
        };
        let generation = self.generation;
        self.loading = true;
        let task = cx
            .background_executor()
            .spawn(async move { (fetch)(query) });
        self.fetch_task = Some(cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.loading = false;
                if panel.generation != generation {
                    return;
                }
                panel.apply(outcome);
                cx.notify();
            });
        }));
    }

    pub(super) fn apply(&mut self, outcome: TeamsFetchResult) {
        if outcome.endpoint.is_some() {
            self.endpoint = outcome.endpoint;
        }
        self.online = outcome.online;
        match outcome.snapshot {
            Ok(snapshot) => {
                let previous = self.data.project.as_ref().map(|project| project.id.clone());
                self.data = snapshot;
                self.error = None;
                // A resolve result is authoritative; polls between resolves keep
                // the cached list (the hub may match by group, which a local
                // prefix scan cannot reproduce).
                if !outcome.matches.is_empty() {
                    self.matches = outcome.matches;
                } else if self.matches.is_empty() {
                    if let Some(project) = &self.data.project {
                        self.matches.push(ProjectMatch {
                            project_id: project.id.clone(),
                            name: project.name.clone(),
                            root: project.root.clone(),
                            matched_root: None,
                        });
                    }
                }
                self.selected_project =
                    self.data.project.as_ref().map(|project| project.id.clone());
                // Reports and expanded details belong to one project; drop them
                // when the bound team changes so no stale report is shown.
                if self.data.project.as_ref().map(|project| project.id.clone()) != previous {
                    self.reports.clear();
                    self.reports_error = None;
                    self.reports_loading = false;
                    self.reports_task = None;
                    self.expanded_job = None;
                }
            },
            Err(message) => {
                // Keep the previous lists so a transient outage does not erase
                // approvals or members the user was looking at.
                if !self.online {
                    self.error = None;
                } else {
                    self.error = Some(message);
                }
            },
        }
    }

    fn request_focus(&mut self, pane_id: i64, window_id: Option<i64>, cx: &mut Context<Self>) {
        cx.emit(FocusPaneRequested { pane_id, window_id });
    }

    fn decide(
        &mut self,
        project_id: String,
        approval_id: String,
        decision: ApprovalDecision,
        cx: &mut Context<Self>,
    ) {
        if !self.deciding.insert(approval_id.clone()) {
            return;
        }
        let Some(endpoint) = self.endpoint.clone() else {
            self.deciding.remove(&approval_id);
            return;
        };
        self.decision_error = None;
        let decide_fn = self.decide_fn.clone();
        let generation = self.generation;
        let lookup = approval_id.clone();
        let task = cx.background_executor().spawn(async move {
            (decide_fn)(&endpoint, &project_id, &approval_id, decision)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.deciding.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => panel.start_fetch(cx),
                    Err(message) => panel.decision_error = Some((lookup, message)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn start_team(&mut self, cx: &mut Context<Self>) {
        if self.controlling.is_some() || self.hub_starting {
            return;
        }
        let project_id = match self.data.project.as_ref() {
            Some(project) => project.id.clone(),
            None => return,
        };
        let Some(endpoint) = self.endpoint.clone() else {
            self.control_error = Some("hub endpoint unknown".to_owned());
            cx.notify();
            return;
        };
        self.controlling = Some(project_id.clone());
        self.control_starting = true;
        self.control_error = None;
        self.control_notice = None;
        let start = self.start_fn.clone();
        let options = StartOptions {
            coordinator_pane_id: self.active_pane_id,
            group: self.active_group.clone(),
            spawn_coordinator: false,
        };
        let generation = self.generation;
        let lookup = project_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (start)(&endpoint, &project_id, options) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.controlling.as_deref() == Some(lookup.as_str()) {
                    panel.controlling = None;
                }
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.control_notice = Some(Message::WorkspaceTeamsStarted);
                        panel.start_fetch(cx);
                    },
                    Err(message) => panel.control_error = Some(message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn stop_team(&mut self, cx: &mut Context<Self>) {
        if self.controlling.is_some() {
            return;
        }
        let project_id = match self.data.project.as_ref() {
            Some(project) => project.id.clone(),
            None => return,
        };
        let Some(endpoint) = self.endpoint.clone() else {
            self.control_error = Some("hub endpoint unknown".to_owned());
            cx.notify();
            return;
        };
        self.controlling = Some(project_id.clone());
        self.control_starting = false;
        self.control_error = None;
        self.control_notice = None;
        let stop = self.stop_fn.clone();
        let generation = self.generation;
        let lookup = project_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (stop)(&endpoint, &project_id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.controlling.as_deref() == Some(lookup.as_str()) {
                    panel.controlling = None;
                }
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.control_notice = Some(Message::WorkspaceTeamsStopped);
                        panel.start_fetch(cx);
                    },
                    Err(message) => panel.control_error = Some(message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Restart one offline member. The id stays in `restarting` until the hub
    /// answers, so a second click while a restart is in flight is a no-op.
    fn restart_member(&mut self, project_id: String, member_id: String, cx: &mut Context<Self>) {
        if !self.restarting.insert(member_id.clone()) {
            return;
        }
        self.restart_error = None;
        self.control_error = None;
        self.control_notice = None;
        let restart = self.restart_member_fn.clone();
        let generation = self.generation;
        let lookup = member_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (restart)(&project_id, &member_id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.restarting.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.control_notice = Some(Message::WorkspaceTeamsRestartDone);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.restart_error = Some(detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Ask the workspace to open the background hub terminal tab. The tab — not
    /// a detached child of this process — owns the hub, so no external console
    /// window is ever created and the log stays visible inside Pebrel.
    pub(super) fn start_hub(&mut self, cx: &mut Context<Self>) {
        if self.hub_starting {
            return;
        }
        self.hub_starting = true;
        self.control_error = None;
        self.control_notice = None;
        cx.emit(OpenHubTabRequested);
        // Recover the button and refetch after the hub has had time to boot,
        // even if no workspace handled the event (e.g. a standalone panel).
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HUB_START_GRACE).await;
            let _ = this.update(cx, |panel, cx| {
                panel.hub_starting = false;
                if panel.generation == generation {
                    panel.start_fetch(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The workspace could not open the hub tab (e.g. orch.mjs is missing).
    pub(super) fn hub_tab_failed(&mut self, message: String, cx: &mut Context<Self>) {
        self.hub_starting = false;
        self.control_error = Some(message);
        cx.notify();
    }

    fn toggle_history(&mut self, cx: &mut Context<Self>) {
        self.history_expanded = !self.history_expanded;
        cx.notify();
    }

    pub(super) fn set_segment(&mut self, segment: Segment, cx: &mut Context<Self>) {
        if self.segment == segment {
            return;
        }
        self.segment = segment;
        if segment == Segment::Reports {
            self.load_reports(cx);
        }
        cx.notify();
    }

    fn toggle_job(&mut self, job_id: String, cx: &mut Context<Self>) {
        self.expanded_job = if self.expanded_job.as_deref() == Some(job_id.as_str()) {
            None
        } else {
            Some(job_id)
        };
        cx.notify();
    }

    /// Switch to another repo matched by the current cwd. Only that project's
    /// snapshot is fetched (no second resolve); the previous project's data is
    /// dropped first so it never leaks into the new view while loading.
    fn switch_project(&mut self, project_id: String, cx: &mut Context<Self>) {
        if self.selected_project.as_deref() == Some(project_id.as_str()) {
            return;
        }
        if !self.matches.iter().any(|matched| matched.project_id == project_id) {
            return;
        }
        self.selected_project = Some(project_id);
        self.data = TeamsSnapshot::default();
        self.reports.clear();
        self.reports_error = None;
        self.reports_loading = false;
        self.reports_task = None;
        self.expanded_job = None;
        self.decision_error = None;
        self.start_fetch(cx);
    }

    /// Reports live outside the snapshot poll: fetch them on demand when the
    /// Reports segment is opened or explicitly refreshed.
    pub(super) fn load_reports(&mut self, cx: &mut Context<Self>) {
        if self.reports_loading {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        self.reports_loading = true;
        self.reports_error = None;
        let reports = self.reports_fn.clone();
        let generation = self.generation;
        let task = cx.background_executor().spawn(async move { (reports)(&project_id) });
        self.reports_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.reports_loading = false;
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(runs) => {
                        panel.reports = runs;
                        panel.reports_error = None;
                    },
                    Err(message) => panel.reports_error = Some(message),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn open_document(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.emit(OpenDocumentRequested { path });
    }

    /// `project.bus/team.json`; `None` (buttons disabled) without a bus path.
    pub(super) fn team_json_path(&self) -> Option<PathBuf> {
        let project = self.data.project.as_ref()?;
        if project.bus.is_empty() {
            return None;
        }
        Some(Path::new(&project.bus).join("team.json"))
    }

    fn copy_start_command(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(START_COMMAND.to_owned()));
        self.copied = true;
        self.copy_reset = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1500)).await;
            let _ = this.update(cx, |panel, cx| {
                panel.copied = false;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn job_title(&self, member: &Member) -> Option<&str> {
        let id = member.current_job_id.as_deref()?;
        self.data.jobs.iter().find(|job| job.id == id).map(|job| job.title.as_str())
    }
}

fn default_fetch(query: TeamsFetchQuery) -> TeamsFetchResult {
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
            matches = client
                .resolve_project(root)
                .map(|resolved| resolved.matches)
                .unwrap_or_default();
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
            None => matches
                .first()
                .and_then(|matched| {
                    projects.iter().find(|project| project.id == matched.project_id).cloned()
                })
                .or_else(|| {
                    select_project(query.cwd.as_deref(), &projects)
                        .map(|index| projects[index].clone())
                }),
        };
        if matches.is_empty() {
            if let Some(project) = &project {
                matches.push(ProjectMatch {
                    project_id: project.id.clone(),
                    name: project.name.clone(),
                    root: project.root.clone(),
                    matched_root: None,
                });
            }
        }
        let mut approvals = client.list_pending_approvals().unwrap_or_default();
        approvals.retain(|approval| {
            let current = project.as_ref().map(|project| project.id.as_str());
            Some(approval.project_id.as_str()) == current
        });
        let (members, jobs, recent_messages) = match &project {
            Some(project) => match client.snapshot(&project.id) {
                Ok(TeamSnapshot { members, jobs, recent_messages, .. }) => {
                    (members, jobs, recent_messages)
                },
                Err(_) => (Vec::new(), Vec::new(), Vec::new()),
            },
            None => (Vec::new(), Vec::new(), Vec::new()),
        };
        Ok(TeamsSnapshot { project, approvals, members, jobs, recent_messages })
    })();
    TeamsFetchResult { endpoint: Some(endpoint), online: true, snapshot, matches }
}

/// Registry-side mirror of the hub's prefix matching (longest root first, then
/// name) so polls between resolves still know every repo above the cwd.
fn prefix_matches(cwd: Option<&Path>, projects: &[ProjectSummary]) -> Vec<ProjectMatch> {
    let Some(cwd) = cwd else {
        return Vec::new();
    };
    let mut matches: Vec<(usize, ProjectMatch)> = projects
        .iter()
        .filter(|project| !project.root.is_empty())
        .filter_map(|project| {
            let root = Path::new(&project.root);
            cwd.starts_with(root).then(|| {
                (
                    root.as_os_str().len(),
                    ProjectMatch {
                        project_id: project.id.clone(),
                        name: project.name.clone(),
                        root: project.root.clone(),
                        matched_root: Some(project.root.clone()),
                    },
                )
            })
        })
        .collect();
    matches.sort_by(|left, right| {
        right.0.cmp(&left.0).then_with(|| left.1.name.cmp(&right.1.name))
    });
    matches.into_iter().map(|(_, matched)| matched).collect()
}

fn default_decide(
    endpoint: &HubEndpoint,
    project_id: &str,
    approval_id: &str,
    decision: ApprovalDecision,
) -> Result<(), String> {
    HubClient::new(endpoint.clone())
        .decide(project_id, approval_id, decision, "")
        .map_err(|error| error.to_string())
}

fn default_start(
    endpoint: &HubEndpoint,
    project_id: &str,
    options: StartOptions,
) -> Result<(), String> {
    HubClient::new(endpoint.clone())
        .start_project(project_id, options)
        .map_err(|error| error.to_string())
}

fn default_stop(endpoint: &HubEndpoint, project_id: &str) -> Result<(), String> {
    HubClient::new(endpoint.clone())
        .stop_project(project_id)
        .map_err(|error| error.to_string())
}

fn default_restart_member(project_id: &str, member_id: &str) -> Result<(), String> {
    let endpoint = discover_hub(crate::teams::default_home().as_deref())
        .unwrap_or_else(|| HubEndpoint { url: FALLBACK_HUB_URL.to_owned() });
    HubClient::new(endpoint)
        .restart_member(project_id, member_id)
        .map_err(|error| error.to_string())
}

fn default_reports(project_id: &str) -> Result<Vec<ReportRun>, String> {
    let endpoint = discover_hub(crate::teams::default_home().as_deref())
        .unwrap_or_else(|| HubEndpoint { url: FALLBACK_HUB_URL.to_owned() });
    HubClient::new(endpoint).list_reports(project_id).map_err(|error| error.to_string())
}

/// Longest root prefix wins. No project means the cwd is unbound: the panel then
/// shows an empty state instead of picking an arbitrary registry entry.
pub(super) fn select_project(
    cwd: Option<&Path>,
    projects: &[ProjectSummary],
) -> Option<usize> {
    let cwd = cwd?;
    let mut best: Option<(usize, usize)> = None;
    for (index, project) in projects.iter().enumerate() {
        if project.root.is_empty() {
            continue;
        }
        let root = Path::new(&project.root);
        if cwd.starts_with(root) {
            let length = root.as_os_str().len();
            if best.is_none_or(|(_, longest)| length > longest) {
                best = Some((index, length));
            }
        }
    }
    best.map(|(index, _)| index)
}

fn state_color(theme: &gpui_component::Theme, state: &str) -> gpui::Hsla {
    match state {
        "running" | "active" | "online" | "done" | "completed" => theme.success,
        "idle" | "queued" | "assigned" => theme.warning,
        "offline" | "error" | "failed" => theme.danger,
        _ => theme.muted_foreground,
    }
}

fn is_active_state(state: &str) -> bool {
    matches!(state, "assigned" | "running")
}

fn is_terminal_state(state: &str) -> bool {
    !is_active_state(state) && state != "queued"
}

/// `2026-12-07T14:34:12.248Z` → `14:34`; anything unexpected is shown as-is.
fn short_time(stamp: &str) -> &str {
    let time = stamp.split_once('T').map(|(_, time)| time).unwrap_or(stamp);
    time.get(..5).unwrap_or(time)
}

impl Render for TeamsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        // Built before `cx.theme()` so the theme borrow does not overlap the
        // mutable context the click listeners need.
        let capsules = self.render_project_capsules(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let mut root = v_flex()
            .id("teams-panel")
            .debug_selector(|| "teams-panel-content".to_owned())
            .size_full()
            .gap_2()
            .p_2()
            .text_sm();

        let status = h_flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(if self.online { theme.success } else { muted }),
            )
            .child(div().flex_1().min_w_0().truncate().child(if self.online {
                language.text(Message::CommonConnected).to_owned()
            } else {
                language.text(Message::MobileOffline).to_owned()
            }))
            .when_some(self.endpoint.clone(), |row, endpoint| {
                row.child(
                    Button::new("teams-open-console")
                        .ghost()
                        .small()
                        .label(language.text(Message::SettingsSkillsHubOpenConsole))
                        .on_click(move |_, _, cx| cx.open_url(&endpoint.url)),
                )
            });
        root = root.child(status);

        if let Some((_, message)) = &self.decision_error {
            root = root.child(
                div()
                    .debug_selector(|| "teams-decision-error".to_owned())
                    .text_xs()
                    .text_color(theme.danger)
                    .child(language.format(
                        Message::WorkspaceTeamsApprovalFailed,
                        &[("error", message)],
                    )),
            );
        }
        if let Some(error) = &self.control_error {
            root = root.child(
                div()
                    .debug_selector(|| "teams-control-error".to_owned())
                    .text_xs()
                    .text_color(theme.danger)
                    .child(
                        language.format(Message::WorkspaceTeamsControlFailed, &[("error", error)]),
                    ),
            );
        }
        if let Some(detail) = &self.restart_error {
            root = root.child(
                div()
                    .debug_selector(|| "teams-restart-error".to_owned())
                    .text_xs()
                    .text_color(theme.danger)
                    .child(language.format(
                        Message::WorkspaceTeamsRestartFailed,
                        &[("detail", detail)],
                    )),
            );
        }
        if let Some(notice) = self.control_notice {
            root = root.child(
                div()
                    .debug_selector(|| "teams-control-notice".to_owned())
                    .text_xs()
                    .text_color(theme.success)
                    .child(language.text(notice)),
            );
        }
        if let Some(error) = &self.error {
            root = root.child(
                div()
                    .debug_selector(|| "teams-error".to_owned())
                    .text_xs()
                    .text_color(theme.danger)
                    .child(error.clone()),
            );
        }

        if !self.online {
            let hub_label = if self.hub_starting {
                Message::WorkspaceTeamsHubStarting
            } else {
                Message::WorkspaceTeamsStartHub
            };
            return root
                .child(
                    div()
                        .debug_selector(|| "teams-empty".to_owned())
                        .text_color(muted)
                        .child(language.text(Message::WorkspaceTeamsEmptyHint)),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            Button::new("teams-start-hub")
                                .small()
                                .debug_selector(|| "teams-start-hub".to_owned())
                                .label(language.text(hub_label))
                                .disabled(self.hub_starting)
                                .on_click(cx.listener(|panel, _, _, cx| panel.start_hub(cx))),
                        )
                        .child(
                            Button::new("teams-copy-start")
                                .small()
                                .ghost()
                                .debug_selector(|| "teams-copy-start".to_owned())
                                .label(if self.copied {
                                    language.text(Message::MobileCopied)
                                } else {
                                    language.text(Message::WorkspaceTeamsCopyCommand)
                                })
                                .on_click(
                                    cx.listener(|panel, _, _, cx| panel.copy_start_command(cx)),
                                ),
                        ),
                )
                .into_any_element();
        }

        // Several repos above one cwd: let the user pick which team to inspect.
        if let Some(capsules) = capsules {
            root = root.child(capsules);
        }

        // No registered project above this cwd: say so instead of guessing.
        let Some(project) = self.data.project.clone() else {
            let hint = if self.loading {
                div()
                    .debug_selector(|| "teams-loading".to_owned())
                    .text_color(muted)
                    .child(language.text(Message::CommonLoading))
            } else {
                div()
                    .debug_selector(|| "teams-empty".to_owned())
                    .text_color(muted)
                    .child(language.text(Message::WorkspaceTeamsNotConfigured))
            };
            return root.child(hint).into_any_element();
        };

        // The panel is bound to one team: show which one, like Files/Git show
        // the current directory instead of a picker.
        let project_label =
            if project.name.is_empty() { project.id.clone() } else { project.name.clone() };
        let project_color = state_color(theme, &project.state);
        root = root.child(
            h_flex()
                .items_center()
                .gap_2()
                .pt_1()
                .debug_selector(|| "teams-current-project".to_owned())
                .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(project_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(project_label),
                )
                .when(!project.state.is_empty(), |row| {
                    row.child(
                        div()
                            .text_xs()
                            .text_color(project_color)
                            .child(project.state.clone()),
                    )
                }),
        );

        root = root.child(self.render_segmented(&project, cx));
        root.into_any_element()
    }
}

impl TeamsPanel {
    fn render_toolbar(
        &self,
        project: &ProjectSummary,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let project_id = project.id.clone();
        let running = project.state == "running";
        let controlling = self.controlling.as_deref() == Some(project_id.as_str());
        let label = if controlling {
            if self.control_starting {
                Message::WorkspaceTeamsStarting
            } else {
                Message::WorkspaceTeamsStopping
            }
        } else if running {
            Message::WorkspaceTeamsStopTeam
        } else {
            Message::WorkspaceTeamsStartTeam
        };
        let button_id = if running { "teams-stop-team" } else { "teams-start-team" };
        h_flex()
            .flex_wrap()
            .gap_1()
            .pt_1()
            .debug_selector(|| "teams-toolbar".to_owned())
            .child(
                Button::new("teams-team-control")
                    .small()
                    .debug_selector(move || button_id.to_owned())
                    .label(language.text(label))
                    .disabled(self.controlling.is_some() || self.hub_starting)
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        if running {
                            panel.stop_team(cx);
                        } else {
                            panel.start_team(cx);
                        }
                    })),
            )
            .child(
                Button::new("teams-refresh")
                    .small()
                    .ghost()
                    .debug_selector(|| "teams-refresh".to_owned())
                    .label(language.text(Message::WorkspaceTeamsRefresh))
                    .disabled(self.loading)
                    .on_click(cx.listener(|panel, _, _, cx| panel.refresh(cx))),
            )
            .into_any_element()
    }

    fn render_approval(&self, approval: Approval, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let busy = self.deciding.contains(&approval.id);
        let project_id = approval.project_id.clone();
        let approval_id = approval.id.clone();
        let allow_project = project_id.clone();
        let allow_approval = approval_id.clone();
        let command = approval
            .command
            .clone()
            .or_else(|| approval.summary_zh.clone())
            .unwrap_or_default();
        v_flex()
            .debug_selector({
                let id = approval.id.clone();
                move || format!("teams-approval-{}", id)
            })
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(approval.project_name.clone())
                    .when_some(approval.member_id.clone(), |row, member| row.child(member))
                    .child(
                        div()
                            .text_color(state_color(theme, risk_state(&approval.risk)))
                            .child(format!(
                                "{}: {}",
                                language.text(Message::WorkspaceTeamsRisk),
                                approval.risk
                            )),
                    ),
            )
            .when(!command.is_empty(), |row| {
                row.child(
                    div()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .truncate()
                        .child(command.clone()),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new(SharedString::from(format!("teams-approve-{}", approval_id)))
                            .small()
                            .debug_selector({
                                let approval_id = approval_id.clone();
                                move || format!("teams-approve-{}", approval_id)
                            })
                            .label(language.text(Message::WorkspaceTeamsApprove))
                            .disabled(busy)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.decide(
                                    allow_project.clone(),
                                    allow_approval.clone(),
                                    ApprovalDecision::Allow,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("teams-deny-{}", approval.id)))
                            .small()
                            .ghost()
                            .debug_selector({
                                let approval_id = approval.id.clone();
                                move || format!("teams-deny-{}", approval_id)
                            })
                            .label(language.text(Message::WorkspaceTeamsReject))
                            .disabled(busy)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.decide(
                                    project_id.clone(),
                                    approval_id.clone(),
                                    ApprovalDecision::Deny,
                                    cx,
                                );
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_member(&self, member: Member, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let job = self.job_title(&member).map(str::to_owned);
        let pane_id = member.pane_id;
        let window_id = member.window_id;
        let offline = member.state == "offline";
        let restarting = self.restarting.contains(&member.id);
        let project_id = self.data.project.as_ref().map(|project| project.id.clone());
        let row = h_flex()
            .id(SharedString::from(format!("teams-member-row-{}", member.id)))
            .debug_selector({
                let id = member.id.clone();
                move || format!("teams-member-{}", id)
            })
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .when(pane_id.is_some(), |row| row.cursor_pointer().hover(|row| row.bg(theme.secondary)))
            .child(
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(state_color(theme, &member.state)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().font_weight(gpui::FontWeight::MEDIUM).child(member.id.clone()))
                            .when(!member.role.is_empty(), |row| {
                                row.child(
                                    div().text_xs().text_color(theme.muted_foreground).child(member.role.clone()),
                                )
                            }),
                    )
                    .when_some(job, |column, job| {
                        column.child(div().text_xs().text_color(theme.muted_foreground).truncate().child(
                            format!("{}: {}", language.text(Message::WorkspaceTeamsCurrentJob), job),
                        ))
                    }),
            )
            .when(offline, |row| {
                let id = member.id.clone();
                row.child(
                    div()
                        .debug_selector(move || format!("teams-member-offline-{}", id))
                        .text_xs()
                        .text_color(theme.danger)
                        .child(language.text(Message::MobileOffline)),
                )
                .when_some(project_id.clone(), |row, project_id| {
                    let member_id = member.id.clone();
                    let label = if restarting {
                        Message::WorkspaceTeamsRestarting
                    } else {
                        Message::WorkspaceTeamsRestartMember
                    };
                    row.child(
                        Button::new(SharedString::from(format!(
                            "teams-restart-button-{}",
                            member.id
                        )))
                        .small()
                        .ghost()
                        .debug_selector({
                            let id = member.id.clone();
                            move || format!("teams-restart-member-{}", id)
                        })
                        .label(language.text(label))
                        .disabled(restarting)
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.restart_member(project_id.clone(), member_id.clone(), cx);
                        })),
                    )
                })
            });
        row.when_some(pane_id, |row, pane_id| {
            row.on_click(cx.listener(move |panel, _, _, cx| {
                panel.request_focus(pane_id, window_id, cx)
            }))
        })
        .into_any_element()
    }

    fn render_job_zones(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let muted = cx.theme().muted_foreground;
        let warning = cx.theme().warning;
        let mut column = v_flex().gap_1().pt_2();

        let mut active: Vec<&Job> = self
            .data
            .jobs
            .iter()
            .filter(|job| is_active_state(&job.state))
            .collect();
        active.sort_by_key(|job| u8::from(job.state != "assigned"));
        let awaiting = active.iter().filter(|job| job.state == "assigned").count();
        let badge = (awaiting > 0).then(|| {
            language.format(
                Message::WorkspaceTeamsPendingAck,
                &[("count", &awaiting.to_string())],
            )
        });
        column = column.child(self.zone_header(
            "teams-zone-active",
            language.text(Message::WorkspaceTeamsZoneActive).to_owned(),
            active.len(),
            badge,
            muted,
            warning,
        ));
        for job in active {
            column = column.child(self.render_job_row(job, cx));
        }

        let backlog: Vec<&Job> =
            self.data.jobs.iter().filter(|job| job.state == "queued").collect();
        if !backlog.is_empty() {
            column = column.child(self.zone_header(
                "teams-zone-backlog",
                language.text(Message::WorkspaceTeamsZoneBacklog).to_owned(),
                backlog.len(),
                None,
                muted,
                warning,
            ));
            for job in backlog {
                column = column.child(self.render_job_row(job, cx));
            }
        }

        let history: Vec<&Job> =
            self.data.jobs.iter().filter(|job| is_terminal_state(&job.state)).collect();
        if !history.is_empty() {
            column = column.child(self.history_header(history.len(), cx));
            if self.history_expanded {
                let mut runs: Vec<(String, Vec<&Job>)> = Vec::new();
                for job in history {
                    match runs.iter_mut().find(|(run_id, _)| *run_id == job.run_id) {
                        Some((_, jobs)) => jobs.push(job),
                        None => runs.push((job.run_id.clone(), vec![job])),
                    }
                }
                for (run_id, jobs) in runs {
                    if !run_id.is_empty() {
                        column = column.child(
                            div().text_xs().text_color(muted).child(run_id),
                        );
                    }
                    for job in jobs {
                        column = column.child(self.render_job_row(job, cx));
                    }
                }
            }
        }
        column.into_any_element()
    }

    fn zone_header(
        &self,
        id: &'static str,
        title: String,
        count: usize,
        badge: Option<String>,
        muted: gpui::Hsla,
        warning: gpui::Hsla,
    ) -> gpui::AnyElement {
        h_flex()
            .items_center()
            .gap_2()
            .pt_1()
            .debug_selector(move || format!("{id}-header"))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("{title} ({count})")),
            )
            .when_some(badge, |row, badge| {
                row.child(
                    div()
                        .text_xs()
                        .px_1()
                        .rounded_full()
                        .bg(warning.opacity(0.15))
                        .text_color(warning)
                        .child(badge),
                )
            })
            .into_any_element()
    }

    fn history_header(&self, count: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let label = if self.history_expanded {
            Message::WorkspaceTeamsCollapse
        } else {
            Message::WorkspaceTeamsExpand
        };
        h_flex()
            .items_center()
            .gap_2()
            .pt_1()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .debug_selector(|| "teams-zone-history-header".to_owned())
                    .child(format!("{} ({count})", language.text(Message::WorkspaceTeamsZoneHistory))),
            )
            .child(
                Button::new("teams-history-toggle")
                    .small()
                    .ghost()
                    .debug_selector(|| "teams-history-toggle".to_owned())
                    .label(language.text(label))
                    .on_click(cx.listener(|panel, _, _, cx| panel.toggle_history(cx))),
            )
            .into_any_element()
    }

    fn render_job_row(&self, job: &Job, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let expanded = self.expanded_job.as_deref() == Some(job.id.as_str());
        let row = h_flex()
            .id(SharedString::from(format!("teams-job-row-{}", job.id)))
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .hover(|row| row.bg(theme.secondary))
            .when(expanded, |row| row.bg(theme.secondary))
            .debug_selector({
                let id = job.id.clone();
                move || format!("teams-job-{}", id)
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(job.title.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(state_color(theme, &job.state))
                    .child(job.state.clone()),
            )
            .when(!job.role.is_empty(), |row| {
                row.child(
                    div().text_xs().text_color(theme.muted_foreground).child(job.role.clone()),
                )
            })
            .when_some(job.assigned_to.clone(), |row, who| {
                row.child(div().text_xs().text_color(theme.muted_foreground).child(who))
            })
            .on_click(cx.listener({
                let id = job.id.clone();
                move |panel, _, _, cx| panel.toggle_job(id.clone(), cx)
            }));
        v_flex()
            .gap_1()
            .child(row)
            .when(expanded, |column| column.child(self.render_job_detail(job, cx)))
            .into_any_element()
    }

    fn render_recent_messages(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let mut column = v_flex().gap_1().pt_2();
        column = column.child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .debug_selector(|| "teams-recent-messages".to_owned())
                .child(language.text(Message::WorkspaceTeamsRecentMessages)),
        );
        let total = self.data.recent_messages.len();
        for message in self
            .data
            .recent_messages
            .iter()
            .skip(total.saturating_sub(RECENT_MESSAGE_LIMIT))
        {
            let time = message.created_at.as_deref().map(short_time).unwrap_or("");
            let body = message.body.lines().next().unwrap_or("");
            let line = format!(
                "{}→{} · {} · {} · {}",
                message.from_id, message.to_id, message.kind, time, body
            );
            column = column.child(
                div()
                    .debug_selector({
                        let id = message.id.clone();
                        move || format!("teams-message-{}", id)
                    })
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .min_w_0()
                    .truncate()
                    .child(line),
            );
        }
        column.into_any_element()
    }
}

fn risk_state(risk: &str) -> &str {
    match risk.to_ascii_lowercase().as_str() {
        "high" | "critical" => "error",
        "medium" | "moderate" => "idle",
        _ => "running",
    }
}
