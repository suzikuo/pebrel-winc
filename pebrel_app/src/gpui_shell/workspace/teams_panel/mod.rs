//! Teams side panel: the team bound to the active pane cwd, its pending
//! approvals and members.
//!
//! The panel owns its polling loop and only runs while the drawer is open on the
//! Teams tab. Network calls always execute on the background executor; GPUI
//! updates are guarded by a generation so a late answer cannot overwrite a newer
//! snapshot. Pane navigation is emitted as [`FocusPaneRequested`] and handled by
//! the workspace, which owns the private pane focus path.
//!
//! Layout skeleton: fixed chrome (status bar, repo capsules, hero card, pinned
//! approvals, segment row) followed by a scrollable body. The chrome lives in
//! [`header`]; the four body views live in `teams_views`.

use super::*;
use crate::gpui_shell::theme::{card_divider_color, settings_panel_bg};
use crate::i18n::Message;
use crate::teams::{
    Approval, ApprovalConfig, ApprovalDecision, DisbandOptions, DisbandResult, HubClient,
    HubEndpoint, Job, Member, Message as TeamMessage, ProjectMatch, ProjectSummary, ReportFile,
    ReportRun, RecoverySummary, Run, ScriptItem, ScriptsSummary, StartOptions,
};
use gpui::{Anchor, DismissEvent, Point, Task, anchored, deferred};
use gpui_component::dialog::CancelDialog;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[cfg(all(test, feature = "gpui-test-support"))]
#[path = "../teams_panel_tests/mod.rs"]
mod tests;
#[path = "../teams_views.rs"]
mod views;
mod agent_stream;
mod command_center;
mod create;
mod feedback;
mod fetch;
mod format;
mod header;

use feedback::{Feedback, FeedbackKind, FeedbackSource, feedback_text};
pub(super) use fetch::{
    ScriptAction, TeamsBindCurrentMember, TeamsBindMember, TeamsDecide, TeamsFetch,
    TeamsFetchQuery, TeamsFetchResult, TeamsReportContent, TeamsReports, TeamsResetRecovery,
    TeamsRestartMember, TeamsSnapshot, TeamsStart, TeamsStop, TeamsStopMember, TeamsToggleConpty,
    TeamsToggleRecovery, TeamsToggleScript,
};
use fetch::{
    default_bind_member, default_bind_member_current, default_decide, default_fetch,
    default_report_content, default_reports, default_reset_recovery, default_restart_member,
    default_start, default_stop, default_stop_member, default_toggle_conpty,
    default_toggle_recovery, default_toggle_script, is_wsl_unc,
};
use format::{
    approval_mode_label, disband_partial_detail, disband_success_detail, is_active_state,
    is_terminal_state, member_channel_label, message_kind_label, participant_label,
    primary_model_label, progress_summary, risk_state, sanitize_message_body, script_state_key,
    script_toggle_action, select_active_run, short_time, state_color, station_state,
    station_state_label, watchers_expanded, StationState,
};

/// Disband one project; `Err` is a transport/HTTP failure, while a `502 partial`
/// is an `Ok` result with `partial = true` so the panel can show closeErrors.
pub(in crate::gpui_shell::workspace) type TeamsDisband =
    Arc<dyn Fn(&HubEndpoint, &str, DisbandOptions) -> Result<DisbandResult, String> + Send + Sync>;

const POLL_INTERVAL: Duration = Duration::from_millis(2500);
const START_COMMAND: &str = "orch hub start";
const HUB_START_GRACE: Duration = Duration::from_millis(700);
const RECENT_MESSAGE_LIMIT: usize = 20;

/// Emitted when a member row is clicked; the workspace resolves the pane.
pub(super) struct FocusPaneRequested {
    pub pane_id: i64,
    pub window_id: Option<i64>,
}

/// Emitted by "start Hub": the workspace opens the background hub terminal tab.
/// The panel does not spawn a process itself, so the hub is owned by Pebrel.
pub(super) struct OpenHubTabRequested;

/// Emitted by "open task board": the workspace opens a foreground terminal tab
/// running the project's TUI board. The panel resolves the launch identity; the
/// workspace owns tab insertion and focus.
pub(super) struct OpenBoardTabRequested {
    pub launch: crate::session::LaunchSession,
    pub name: String,
}

/// Emitted when the user opens a brief/report/team.json; the workspace routes
/// the path through its native document tabs.
pub(super) struct OpenDocumentRequested {
    pub path: PathBuf,
}

/// Read-only Markdown shown when a report could not be opened from disk (WSL
/// 9P down): the hub proxies the read, the panel renders the text.
pub(super) struct ReportPreview {
    pub title: String,
    pub body: String,
    pub error: Option<String>,
}

use views::Segment;

/// Context menu of one member row, anchored where the hover `⋯`/right click
/// happened. Dropping the state (or dismissing the popup) closes it.
pub(super) struct MemberContextMenu {
    menu: Entity<PopupMenu>,
    position: Point<Pixels>,
    _subscription: Subscription,
}

pub(super) struct TeamsPanel {
    pub(super) data: TeamsSnapshot,
    pub(super) endpoint: Option<HubEndpoint>,
    pub(super) online: bool,
    create_team: Option<create::CreateTeamPanel>,
    agent_stream: Option<agent_stream::AgentStream>,
    command_center: Option<command_center::CommandCenter>,
    pub(super) loading: bool,
    pub(super) active: bool,
    pub(super) generation: u64,
    pub(super) cwd: Option<PathBuf>,
    pub(super) poll_task: Option<Task<()>>,
    pub(super) fetch_task: Option<Task<()>>,
    pub(super) deciding: std::collections::HashSet<(String, String)>,
    /// Member ids whose restart request is in flight (re-entry guard).
    pub(super) restarting: std::collections::HashSet<String>,
    /// Member ids whose bind request is in flight (re-entry guard).
    pub(super) binding: std::collections::HashSet<String>,
    /// Member ids whose stop request is in flight (re-entry guard).
    pub(super) stopping: std::collections::HashSet<String>,
    pub(super) member_menu: Option<MemberContextMenu>,
    pub(super) feedback: Option<Feedback>,
    feedback_seq: u64,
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
    /// Project id whose disband request is in flight; disables the hero actions.
    pub(super) disbanding: Option<String>,
    /// Focus target of the open disband dialog's cancel area (default focus).
    pub(super) disband_cancel_focus: Option<gpui::FocusHandle>,
    pub(super) hub_starting: bool,
    pub(super) history_expanded: bool,
    pub(super) segment: Segment,
    /// Pending-approval strip shows every card instead of the first one.
    pub(super) approvals_expanded: bool,
    /// Job id whose detail block is expanded in the Jobs segment.
    pub(super) expanded_job: Option<String>,
    /// Message ids whose full body is expanded in the Messages segment.
    pub(super) expanded_messages: std::collections::HashSet<String>,
    /// Report runs the user flipped away from the default (first run open).
    pub(super) report_run_toggled: std::collections::HashSet<String>,
    /// Overview watcher strip flipped away from its default expansion.
    pub(super) watchers_toggled: bool,
    /// Script ids whose lifecycle request is in flight (re-entry guard).
    pub(super) toggling_scripts: std::collections::HashSet<String>,
    /// Self-healing toggle/reset request in flight.
    pub(super) recovery_busy: bool,
    pub(super) reports: Vec<ReportRun>,
    pub(super) reports_loading: bool,
    pub(super) reports_error: Option<String>,
    pub(super) reports_task: Option<Task<()>>,
    /// Read-only fallback preview of a report the host could not open.
    pub(super) report_preview: Option<ReportPreview>,
    pub(super) report_loading: Option<String>,
    report_task: Option<Task<()>>,
    pub(super) fetch: TeamsFetch,
    pub(super) decide_fn: TeamsDecide,
    pub(super) start_fn: TeamsStart,
    pub(super) stop_fn: TeamsStop,
    pub(super) restart_member_fn: TeamsRestartMember,
    pub(super) bind_member_fn: TeamsBindMember,
    pub(super) bind_current_member_fn: TeamsBindCurrentMember,
    pub(super) stop_member_fn: TeamsStopMember,
    pub(super) toggle_conpty_fn: TeamsToggleConpty,
    /// ConPTY open/close request in flight.
    pub(super) conpty_busy: bool,
    pub(super) reports_fn: TeamsReports,
    pub(super) report_content_fn: TeamsReportContent,
    pub(super) toggle_script_fn: TeamsToggleScript,
    pub(super) toggle_recovery_fn: TeamsToggleRecovery,
    pub(super) reset_recovery_fn: TeamsResetRecovery,
    pub(super) disband_fn: TeamsDisband,
}

impl gpui::EventEmitter<FocusPaneRequested> for TeamsPanel {}
impl gpui::EventEmitter<OpenHubTabRequested> for TeamsPanel {}
impl gpui::EventEmitter<OpenBoardTabRequested> for TeamsPanel {}
impl gpui::EventEmitter<OpenDocumentRequested> for TeamsPanel {}

impl TeamsPanel {
    pub(super) fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            data: TeamsSnapshot::default(),
            endpoint: None,
            online: false,
            create_team: None,
            agent_stream: None,
            command_center: None,
            loading: false,
            active: false,
            generation: 0,
            cwd: None,
            poll_task: None,
            fetch_task: None,
            deciding: std::collections::HashSet::new(),
            restarting: std::collections::HashSet::new(),
            binding: std::collections::HashSet::new(),
            stopping: std::collections::HashSet::new(),
            member_menu: None,
            feedback: None,
            feedback_seq: 0,
            copied: false,
            copy_reset: None,
            active_pane_id: None,
            active_group: None,
            resolve_pending: false,
            matches: Vec::new(),
            selected_project: None,
            controlling: None,
            control_starting: false,
            disbanding: None,
            disband_cancel_focus: None,
            hub_starting: false,
            history_expanded: false,
            segment: Segment::Overview,
            approvals_expanded: false,
            expanded_job: None,
            expanded_messages: std::collections::HashSet::new(),
            report_run_toggled: std::collections::HashSet::new(),
            watchers_toggled: false,
            toggling_scripts: std::collections::HashSet::new(),
            recovery_busy: false,
            reports: Vec::new(),
            reports_loading: false,
            reports_error: None,
            reports_task: None,
            report_preview: None,
            report_loading: None,
            report_task: None,
            fetch: Arc::new(default_fetch),
            decide_fn: Arc::new(default_decide),
            start_fn: Arc::new(default_start),
            stop_fn: Arc::new(default_stop),
            restart_member_fn: Arc::new(default_restart_member),
            bind_member_fn: Arc::new(default_bind_member),
            bind_current_member_fn: Arc::new(default_bind_member_current),
            stop_member_fn: Arc::new(default_stop_member),
            toggle_conpty_fn: Arc::new(default_toggle_conpty),
            conpty_busy: false,
            reports_fn: Arc::new(default_reports),
            report_content_fn: Arc::new(default_report_content),
            toggle_script_fn: Arc::new(default_toggle_script),
            toggle_recovery_fn: Arc::new(default_toggle_recovery),
            reset_recovery_fn: Arc::new(default_reset_recovery),
            disband_fn: Arc::new(default_disband),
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
            self.member_menu = None;
            self.create_team = None;
            if let Some(center) = &mut self.command_center { center.fetching = false; }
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
        if self.command_center.is_some() { self.fetch_command_center(cx); return; }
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
                if self
                    .feedback
                    .as_ref()
                    .is_some_and(|feedback| feedback.source == FeedbackSource::Snapshot)
                {
                    self.feedback = None;
                }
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
                    self.expanded_messages.clear();
                    self.report_run_toggled.clear();
                    self.approvals_expanded = false;
                    self.watchers_toggled = false;
                }
            },
            Err(message) => {
                // Keep the previous lists so a transient outage does not erase
                // approvals or members the user was looking at.
                if !self.online {
                    if self
                        .feedback
                        .as_ref()
                        .is_some_and(|feedback| feedback.source == FeedbackSource::Snapshot)
                    {
                        self.feedback = None;
                    }
                } else {
                    self.feedback = Some(self.new_feedback(
                        FeedbackKind::Error,
                        FeedbackSource::Snapshot,
                        message,
                        None,
                    ));
                }
            },
        }
    }

    fn request_focus(&mut self, pane_id: i64, window_id: Option<i64>, cx: &mut Context<Self>) {
        cx.emit(FocusPaneRequested { pane_id, window_id });
    }

    /// Open the member row's context menu at `position` (hover `⋯` or right
    /// click). Online rows only focus; offline workers restart, and the offline
    /// coordinator binds the current pane instead of ever spawning a new Tab.
    fn open_member_menu(
        &mut self,
        member: Member,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project_id = self.data.project.as_ref().map(|project| project.id.clone());
        let restarting = self.restarting.contains(&member.id);
        let binding = self.binding.contains(&member.id);
        let stopping = self.stopping.contains(&member.id);
        let offline = member.state == "offline";
        let daemon_offline = self.data.daemon_offline;
        let coordinator = member.is_coordinator;
        let pane_id = member.pane_id;
        let window_id = member.window_id;
        // The approver is a daemon-owned built-in engine, not a shift seat: it
        // is never stoppable, restartable or dismissible, and its row is managed
        // from the approval engine strip instead.
        let approver = member.is_approver || member.id == "approver";
        let stoppable = !coordinator && !approver;
        let role = member.role.trim();
        let member_name = if role.is_empty() { member.id.clone() } else { role.to_owned() };
        let language = crate::gpui_shell::config::ui_language(cx);
        let focus_label = language.text(Message::WorkspaceTeamsFocusPane);
        let stop_label = language.text(if stopping {
            Message::WorkspaceTeamsStopMemberStopping
        } else {
            Message::WorkspaceTeamsStopMember
        });
        let quota_paused = member.quota_paused();
        let restart_label = language.text(if quota_paused {
            if restarting { Message::WorkspaceTeamsQuotaRetrying } else { Message::WorkspaceTeamsQuotaRetry }
        } else if restarting {
            Message::WorkspaceTeamsRestarting
        } else {
            Message::WorkspaceTeamsRestartMember
        });
        let bind_label = language.text(if binding {
            Message::WorkspaceTeamsBinding
        } else {
            Message::WorkspaceTeamsBindCurrentPane
        });
        let bind_specified_label =
            language.text(Message::WorkspaceTeamsBindSpecifiedPane);
        let on_leave = member.on_leave;
        let engine_note = language.text(Message::WorkspaceTeamsApprovalEngineNote);
        let is_zh = language.code().starts_with("zh");
        let leave_label: &'static str =
            if is_zh { "放假（启动团队不拉起）" } else { "Put on leave" };
        let dismiss_label: &'static str =
            if is_zh { "开除（移出团队）" } else { "Dismiss from team" };
        let weak = cx.entity().downgrade();
        let menu = PopupMenu::build(window, cx, {
            let weak = weak.clone();
            let member_id = member.id.clone();
            move |menu, _, _| {
                let focus_entity = weak.clone();
                let focus_id = member_id.clone();
                let mut menu = menu.external_link_icon(false).item(
                    PopupMenuItem::element(move |_, _| {
                        let id = focus_id.clone();
                        div()
                            .debug_selector(move || format!("teams-member-menu-focus-{id}"))
                            .child(focus_label)
                    })
                    .disabled(pane_id.is_none())
                    .on_click(move |_, _, cx| {
                        if let Some(panel) = focus_entity.upgrade() {
                            let _ = panel.update(cx, |panel, cx| {
                                panel.member_menu = None;
                                if let Some(pane_id) = pane_id {
                                    panel.request_focus(pane_id, window_id, cx);
                                }
                                cx.notify();
                            });
                        }
                    }),
                );
                if approver {
                    menu = menu.item(
                        PopupMenuItem::element(move |_, cx| {
                            div()
                                .max_w(px(240.0))
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .debug_selector(|| "teams-member-menu-engine".to_owned())
                                .child(engine_note)
                        })
                        .disabled(true),
                    );
                }
                // Already-offline seats without a pane have nothing left to
                // stop, so the item is hidden rather than shown disabled.
                if stoppable && (pane_id.is_some() || !offline) {
                    if let Some(project_id) = project_id.clone() {
                        let stop_entity = weak.clone();
                        let stop_id = member_id.clone();
                        let dialog_member = member_id.clone();
                        let dialog_name = member_name.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                let id = stop_id.clone();
                                div()
                                    .debug_selector(move || format!("teams-member-menu-stop-{id}"))
                                    .child(stop_label)
                            })
                            .disabled(stopping)
                            .on_click(move |_, window, cx| {
                                if let Some(panel) = stop_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        panel.open_stop_dialog(
                                            project_id.clone(),
                                            dialog_member.clone(),
                                            dialog_name.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                }
                // Leave closes the pane and persists on_leave through the online
                // daemon, so the read-only offline overview must not offer it.
                if stoppable && !on_leave && !daemon_offline {
                    if let Some(project_id) = project_id.clone() {
                        let leave_entity = weak.clone();
                        let leave_id = member_id.clone();
                        let action_member = member_id.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                let id = leave_id.clone();
                                div()
                                    .debug_selector(move || format!("teams-member-menu-leave-{id}"))
                                    .child(leave_label)
                            })
                            .disabled(stopping)
                            .on_click(move |_, _, cx| {
                                if let Some(panel) = leave_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        panel.leave_or_dismiss_member(
                                            project_id.clone(),
                                            action_member.clone(),
                                            false,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                }
                if stoppable {
                    if let Some(project_id) = project_id.clone() {
                        let dismiss_entity = weak.clone();
                        let dismiss_id = member_id.clone();
                        let dialog_member = member_id.clone();
                        let dialog_name = member_name.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, cx| {
                                let id = dismiss_id.clone();
                                div()
                                    .text_color(cx.theme().danger)
                                    .debug_selector(move || format!("teams-member-menu-dismiss-{id}"))
                                    .child(dismiss_label)
                            })
                            .disabled(stopping)
                            .on_click(move |_, window, cx| {
                                if let Some(panel) = dismiss_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        panel.open_dismiss_dialog(
                                            project_id.clone(),
                                            dialog_member.clone(),
                                            dialog_name.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                }
                if (quota_paused || (offline && !coordinator && !approver)) && !daemon_offline {
                    if let Some(project_id) = project_id.clone() {
                        let restart_entity = weak.clone();
                        let restart_id = member_id.clone();
                        let action_member = member_id.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                let id = restart_id.clone();
                                div()
                                    .debug_selector(move || format!("teams-restart-member-{id}"))
                                    .child(restart_label)
                            })
                            .disabled(restarting)
                            .on_click(move |_, _, cx| {
                                if let Some(panel) = restart_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        if quota_paused {
                                            panel.resume_member(project_id.clone(), action_member.clone(), true, cx);
                                        } else {
                                            panel.restart_member(project_id.clone(), action_member.clone(), cx);
                                        }
                                    });
                                }
                            }),
                        );
                    }
                }
                if !approver && !daemon_offline {
                    if let Some(project_id) = project_id.clone() {
                        let bind_entity = weak.clone();
                        let bind_id = member_id.clone();
                        let legacy_id = member_id.clone();
                        let action_member = member_id.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                let id = bind_id.clone();
                                let legacy = legacy_id.clone();
                                // The pre-menu `teams-bind-member-*` selector
                                // stays nested so older UI checks still find it.
                                div()
                                    .debug_selector(move || format!("teams-member-menu-bind-{id}"))
                                    .child(
                                        div()
                                            .debug_selector(move || {
                                                format!("teams-bind-member-{legacy}")
                                            })
                                            .child(bind_label),
                                    )
                            })
                            .disabled(binding)
                            .on_click(move |_, _, cx| {
                                if let Some(panel) = bind_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        panel.bind_member(
                                            project_id.clone(),
                                            action_member.clone(),
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                }
                if !approver && !daemon_offline {
                    if let Some(project_id) = project_id.clone() {
                        let bind_entity = weak.clone();
                        let bind_id = member_id.clone();
                        let action_member = member_id.clone();
                        let dialog_name = member_name.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                let id = bind_id.clone();
                                div()
                                    .debug_selector(move || {
                                        format!("teams-member-menu-bind-specified-{id}")
                                    })
                                    .child(bind_specified_label)
                            })
                            .disabled(binding)
                            .on_click(move |_, window, cx| {
                                if let Some(panel) = bind_entity.upgrade() {
                                    let _ = panel.update(cx, |panel, cx| {
                                        panel.member_menu = None;
                                        panel.open_bind_pane_dialog(
                                            project_id.clone(),
                                            action_member.clone(),
                                            dialog_name.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        );
                    }
                }
                menu
            }
        });
        menu.focus_handle(cx).focus(window, cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, _window, cx| {
                this.member_menu = None;
                cx.notify();
            });
        self.member_menu =
            Some(MemberContextMenu { menu, position, _subscription: subscription });
        cx.notify();
    }

    /// Confirmation before stopping a member: stopping kills the agent in that
    /// pane, so it is never one click away. `Enter` is a deliberate no-op; only
    /// the danger button acts, and Esc/outside just closes the dialog.
    fn open_stop_dialog(
        &mut self,
        project_id: String,
        member_id: String,
        member_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = crate::gpui_shell::config::ui_language(cx);
        let title = language.format(
            Message::WorkspaceTeamsStopConfirmTitle,
            &[("name", &member_name)],
        );
        let body = language.text(Message::WorkspaceTeamsStopConfirmBody).to_owned();
        let cancel_label = language.text(Message::CommonCancel).to_owned();
        let confirm_label = language.text(Message::WorkspaceTeamsStopConfirmAction).to_owned();
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, _| {
            let confirm_owner = owner.clone();
            let confirm_project = project_id.clone();
            let confirm_member = member_id.clone();
            center_modal_dialog(dialog, window, 200.0)
                .close_button(false)
                .overlay_closable(true)
                .keyboard(true)
                .title(title.clone())
                .child(
                    div()
                        .debug_selector(|| "teams-member-stop-dialog".to_owned())
                        .text_sm()
                        .child(body.clone()),
                )
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-member-stop-cancel")
                                .debug_selector(|| "teams-member-stop-cancel".to_owned())
                                .label(cancel_label.clone())
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-member-stop-confirm")
                                .debug_selector(|| "teams-member-stop-confirm".to_owned())
                                .danger()
                                .label(confirm_label.clone())
                                .on_click(move |_, window, cx| {
                                    if let Some(owner) = confirm_owner.upgrade() {
                                        owner.update(cx, |panel, cx| {
                                            panel.stop_member(
                                                confirm_project.clone(),
                                                confirm_member.clone(),
                                                cx,
                                            );
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
                // Enter must never stop a member.
                .on_ok(|_, _, _| false)
        });
    }

    /// Floating layer for the row menu; the panel root appends it last so the
    /// popup paints above the scrolling body.
    fn render_member_menu(&self) -> Option<gpui::AnyElement> {
        let state = self.member_menu.as_ref()?;
        Some(
            deferred(
                anchored()
                    .position(state.position)
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(8.0))
                    .child(
                        div()
                            .id("teams-member-menu")
                            .debug_selector(|| "teams-member-menu".to_owned())
                            .max_w(px(220.0))
                            .child(state.menu.clone()),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn decide(
        &mut self,
        project_id: String,
        approval_id: String,
        decision: ApprovalDecision,
        cx: &mut Context<Self>,
    ) {
        let lookup = (project_id.clone(), approval_id.clone());
        if !self.deciding.insert(lookup.clone()) {
            return;
        }
        let Some(endpoint) = self.endpoint.clone() else {
            self.deciding.remove(&lookup);
            return;
        };
        if self
            .feedback
            .as_ref()
            .is_some_and(|feedback| feedback.source == FeedbackSource::Decision)
        {
            self.feedback = None;
        }
        let decide_fn = self.decide_fn.clone();
        let generation = self.generation;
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
                    Err(message) => {
                        panel.feedback_error(FeedbackSource::Decision, message)
                    },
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
            self.feedback_error(FeedbackSource::Control, "hub endpoint unknown".to_owned());
            cx.notify();
            return;
        };
        // The coordinator is bound to the terminal the user is looking at. Without
        // one the hub would guess (or spawn a fresh Tab): stop here and say so
        // instead of reporting a start that did not bind the lead.
        let Some(coordinator_pane_id) = self.active_pane_id else {
            let detail = crate::gpui_shell::config::ui_language(cx)
                .text(Message::WorkspaceTeamsBindNoPane)
                .to_owned();
            self.feedback_error(FeedbackSource::Control, detail);
            cx.notify();
            return;
        };
        self.controlling = Some(project_id.clone());
        self.control_starting = true;
        if self.feedback.as_ref().is_some_and(|feedback| {
            matches!(feedback.source, FeedbackSource::Control | FeedbackSource::Notice)
        }) {
            self.feedback = None;
        }
        let start = self.start_fn.clone();
        let options = StartOptions {
            coordinator_pane_id: Some(coordinator_pane_id),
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
                        panel.feedback_success(Message::WorkspaceTeamsStarted, cx);
                        panel.start_fetch(cx);
                    },
                    Err(message) => {
                        panel.feedback_error(FeedbackSource::Control, message)
                    },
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
            self.feedback_error(FeedbackSource::Control, "hub endpoint unknown".to_owned());
            cx.notify();
            return;
        };
        self.controlling = Some(project_id.clone());
        self.control_starting = false;
        if self.feedback.as_ref().is_some_and(|feedback| {
            matches!(feedback.source, FeedbackSource::Control | FeedbackSource::Notice)
        }) {
            self.feedback = None;
        }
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
                        panel.feedback_success(Message::WorkspaceTeamsStopped, cx);
                        panel.start_fetch(cx);
                    },
                    Err(message) => {
                        panel.feedback_error(FeedbackSource::Control, message)
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Disband the project after the modal was confirmed. The hub closes member
    /// panes and removes the registry entry; a 502 partial keeps the registry so
    /// the user can retry, which is why the panel never sends `force`.
    pub(super) fn start_disband(
        &mut self,
        project_id: String,
        delete_bus: bool,
        cx: &mut Context<Self>,
    ) {
        if self.disbanding.is_some() || self.controlling.is_some() || self.hub_starting {
            return;
        }
        let Some(endpoint) = self.endpoint.clone() else {
            self.feedback_error(FeedbackSource::Notice, "hub endpoint unknown".to_owned());
            cx.notify();
            return;
        };
        self.disbanding = Some(project_id.clone());
        self.feedback = None;
        let disband = self.disband_fn.clone();
        let options =
            DisbandOptions { delete_bus, origin_pane_id: self.active_pane_id };
        let generation = self.generation;
        let lookup = project_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (disband)(&endpoint, &project_id, options) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.disbanding.as_deref() == Some(lookup.as_str()) {
                    panel.disbanding = None;
                }
                if panel.generation != generation {
                    return;
                }
                let language = crate::gpui_shell::config::ui_language(cx);
                let name = panel
                    .disbanded_project_name(&lookup)
                    .unwrap_or_else(|| lookup.clone());
                match result {
                    Ok(report) if report.disbanded => {
                        let detail = disband_success_detail(language, &name, &report);
                        panel.after_disband(&lookup);
                        panel.feedback_success_detail(detail, cx);
                        panel.start_fetch(cx);
                    },
                    Ok(report) if report.already => {
                        panel.after_disband(&lookup);
                        panel.feedback_success_detail(
                            language.text(Message::WorkspaceTeamsDisbandAlready).to_owned(),
                            cx,
                        );
                        panel.start_fetch(cx);
                    },
                    Ok(report) => {
                        let detail = disband_partial_detail(language, &report);
                        panel.feedback_error(FeedbackSource::Notice, detail);
                        panel.start_fetch(cx);
                    },
                    Err(message) => {
                        let detail =
                            language.format(Message::WorkspaceTeamsDisbandFailed, &[("error", &message)]);
                        panel.feedback_error(FeedbackSource::Notice, detail);
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn disbanded_project_name(&self, project_id: &str) -> Option<String> {
        let project = self.data.project.as_ref().filter(|project| project.id == project_id)?;
        Some(if project.name.is_empty() { project.id.clone() } else { project.name.clone() })
    }

    /// Drop everything bound to a disbanded project so the panel falls back to
    /// the next matched repo (or the empty state) after the refresh.
    fn after_disband(&mut self, project_id: &str) {
        self.matches.retain(|matched| matched.project_id != project_id);
        self.selected_project = None;
        self.data = TeamsSnapshot::default();
        self.reports.clear();
        self.reports_error = None;
        self.reports_loading = false;
        self.reports_task = None;
        self.expanded_job = None;
        self.approvals_expanded = false;
        self.disband_cancel_focus = None;
    }

    /// Success banner with an already-formatted step summary (disband). It
    /// fades out exactly like the static success notices.
    fn feedback_success_detail(&mut self, detail: String, cx: &mut Context<Self>) {
        let key = detail.clone();
        let feedback =
            self.new_feedback(FeedbackKind::Success, FeedbackSource::Notice, detail, None);
        self.feedback = Some(feedback);
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(3000)).await;
            let _ = this.update(cx, |panel, cx| {
                if panel.generation != generation {
                    return;
                }
                // Same text still on screen: replace only this banner, never a
                // newer action's feedback.
                if panel.feedback.as_ref().is_some_and(|feedback| {
                    feedback.kind == FeedbackKind::Success && feedback.detail == key
                }) {
                    panel.feedback = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Restart one offline member. The id stays in `restarting` until the hub
    /// answers, so a second click while a restart is in flight is a no-op.
    fn restart_member(&mut self, project_id: String, member_id: String, cx: &mut Context<Self>) {
        self.resume_member(project_id, member_id, false, cx);
    }

    fn resume_member(&mut self, project_id: String, member_id: String, quota_retry: bool, cx: &mut Context<Self>) {
        if !self.restarting.insert(member_id.clone()) {
            return;
        }
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let restart = self.restart_member_fn.clone();
        let generation = self.generation;
        let lookup = member_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move {
                if quota_retry {
                    fetch::retry_member_quota(&project_id, &member_id)
                } else {
                    (restart)(&project_id, &member_id)
                }
            });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.restarting.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(if quota_retry {
                            Message::WorkspaceTeamsQuotaRetryDone
                        } else {
                            Message::WorkspaceTeamsRestartDone
                        }, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => {
                        if quota_retry {
                            panel.feedback_error(FeedbackSource::QuotaRetry, detail);
                            panel.start_fetch(cx);
                        } else {
                            panel.feedback_error(FeedbackSource::Restart, detail);
                        }
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Bind a member onto the pane the user is looking at. Unlike restart this
    /// never spawns a Tab; the hub rewrites the member→pane binding after the
    /// Runtime verifies the target. Without a focused pane the hub resolves the
    /// current pane server-side. The id stays in `binding` until the hub answers.
    fn bind_member(&mut self, project_id: String, member_id: String, cx: &mut Context<Self>) {
        if !self.binding.insert(member_id.clone()) {
            return;
        }
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let bind = self.bind_member_fn.clone();
        let bind_current = self.bind_current_member_fn.clone();
        let pane_id = self.active_pane_id;
        let generation = self.generation;
        let lookup = member_id.clone();
        let task = cx.background_executor().spawn(async move {
            match pane_id {
                Some(pane_id) => (bind)(&project_id, &member_id, pane_id, None),
                None => (bind_current)(&project_id, &member_id),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.binding.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(Message::WorkspaceTeamsBindDone, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Bind, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Bind a member to an explicit pane the user types. The hub still checks
    /// the target with the Runtime, so a stale id surfaces as the usual bind
    /// error instead of a silent rebind.
    fn open_bind_pane_dialog(
        &mut self,
        project_id: String,
        member_id: String,
        member_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = crate::gpui_shell::config::ui_language(cx);
        let title = language.format(
            Message::WorkspaceTeamsBindPaneTitle,
            &[("name", &member_name)],
        );
        let hint = language.text(Message::WorkspaceTeamsBindPaneHint).to_owned();
        let placeholder = language.text(Message::WorkspaceTeamsBindPanePlaceholder).to_owned();
        let invalid = language.text(Message::WorkspaceTeamsBindPaneInvalid).to_owned();
        let cancel_label = language.text(Message::CommonCancel).to_owned();
        let confirm_label = language.text(Message::WorkspaceTeamsBindPaneAction).to_owned();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let dialog_input = input.clone();
            let value = dialog_input.read(cx).value();
            let trimmed = value.trim().to_owned();
            let parsed = parse_pane_id(&trimmed);
            let invalid_hint =
                (!trimmed.is_empty() && parsed.is_none()).then(|| invalid.clone());
            let confirm_owner = owner.clone();
            let confirm_project = project_id.clone();
            let confirm_member = member_id.clone();
            let confirm_input = dialog_input.clone();
            center_modal_dialog(dialog, window, 320.0)
                .close_button(false)
                .overlay_closable(true)
                .keyboard(true)
                .title(title.clone())
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(hint.clone()),
                        )
                        .child(
                            div()
                                .debug_selector(|| "teams-bind-pane-input".to_owned())
                                .w_full()
                                .child(
                                    Input::new(&dialog_input)
                                        .w_full()
                                        .accessibility_id("teams-bind-pane-id"),
                                ),
                        )
                        .when_some(invalid_hint, |column, invalid| {
                            column.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .debug_selector(|| "teams-bind-pane-invalid".to_owned())
                                    .child(invalid),
                            )
                        }),
                )
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-bind-pane-cancel")
                                .debug_selector(|| "teams-bind-pane-cancel".to_owned())
                                .label(cancel_label.clone())
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-bind-pane-confirm")
                                .debug_selector(|| "teams-bind-pane-confirm".to_owned())
                                .disabled(parsed.is_none())
                                .label(confirm_label.clone())
                                .on_click(move |_, window, cx| {
                                    let Some(pane_id) =
                                        parse_pane_id(confirm_input.read(cx).value().trim())
                                    else {
                                        return;
                                    };
                                    if let Some(panel) = confirm_owner.upgrade() {
                                        panel.update(cx, |panel, cx| {
                                            panel.bind_member_to_pane(
                                                confirm_project.clone(),
                                                confirm_member.clone(),
                                                pane_id,
                                                cx,
                                            );
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
                // Enter never binds: only the validated button acts.
                .on_ok(|_, _, _| false)
        });
    }

    /// Bind one member to an already-validated pane id. Unlike restart this
    /// never spawns a Tab; the hub rewrites the binding after the Runtime
    /// verifies the target. The id stays in `binding` until the hub answers.
    fn bind_member_to_pane(
        &mut self,
        project_id: String,
        member_id: String,
        pane_id: i64,
        cx: &mut Context<Self>,
    ) {
        if !self.binding.insert(member_id.clone()) {
            return;
        }
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let bind = self.bind_member_fn.clone();
        let generation = self.generation;
        let lookup = member_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (bind)(&project_id, &member_id, pane_id, None) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.binding.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(Message::WorkspaceTeamsBindDone, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Bind, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Open or close the approver ConPTY fallback pane through the dedicated
    /// lifecycle endpoint. The hub validates the target and returns the refreshed
    /// approval config; the panel adopts it and re-polls to catch the pane event.
    fn toggle_approval_conpty(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.conpty_busy {
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        self.conpty_busy = true;
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let toggle = self.toggle_conpty_fn.clone();
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { (toggle)(&project_id, enabled) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                if panel.generation != generation {
                    return;
                }
                panel.conpty_busy = false;
                match result {
                    Ok(config) => {
                        panel.data.approval_config = config;
                        panel.feedback_success(Message::WorkspaceTeamsConptyUpdated, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => {
                        panel.feedback_error(FeedbackSource::Approval, detail);
                    },
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Stop one member: the hub closes its pane, requeues its running jobs and
    /// marks it offline while team.json keeps the roster. The id stays in
    /// `stopping` until the hub answers, so a repeat confirm is a no-op.
    fn open_dismiss_dialog(
        &mut self,
        project_id: String,
        member_id: String,
        member_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = crate::gpui_shell::config::ui_language(cx);
        let is_zh = language.code().starts_with("zh");
        let title = if is_zh {
            format!("开除成员「{member_name}」？")
        } else {
            format!("Dismiss {member_name}?")
        };
        let body = if is_zh {
            "将关闭其窗格、退回进行中的任务，并永久从 team.json 移出团队。".to_owned()
        } else {
            "Closes the pane, requeues active jobs, and removes this seat from team.json.".to_owned()
        };
        let cancel_label = language.text(Message::CommonCancel).to_owned();
        let confirm_label = if is_zh { "确认开除" } else { "Dismiss" }.to_owned();
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, _| {
            let confirm_owner = owner.clone();
            let confirm_project = project_id.clone();
            let confirm_member = member_id.clone();
            center_modal_dialog(dialog, window, 200.0)
                .close_button(false)
                .overlay_closable(true)
                .keyboard(true)
                .title(title.clone())
                .child(div().text_sm().child(body.clone()))
                .footer(
                    DialogFooter::new()
                        .child(div().flex_1())
                        .child(
                            Button::new("teams-dismiss-cancel")
                                .label(cancel_label.clone())
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(CancelDialog), cx);
                                }),
                        )
                        .child(
                            Button::new("teams-dismiss-confirm")
                                .danger()
                                .label(confirm_label.clone())
                                .on_click(move |_, window, cx| {
                                    if let Some(panel) = confirm_owner.upgrade() {
                                        panel.update(cx, |panel, cx| {
                                            panel.leave_or_dismiss_member(
                                                confirm_project.clone(),
                                                confirm_member.clone(),
                                                true,
                                                cx,
                                            );
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
                .on_ok(|_, _, _| false)
        });
    }

    fn leave_or_dismiss_member(
        &mut self,
        project_id: String,
        member_id: String,
        dismiss: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.stopping.insert(member_id.clone()) {
            return;
        }
        self.feedback = None;
        let generation = self.generation;
        let lookup = member_id.clone();
        let success_message = if dismiss {
            Message::WorkspaceTeamsDismissDone
        } else {
            Message::WorkspaceTeamsStopDone
        };
        let endpoint_opt = self.endpoint.clone();
        let task = cx.background_executor().spawn(async move {
            let endpoint = endpoint_opt
                .or_else(|| crate::teams::discover_hub(crate::teams::default_home().as_deref()))
                .unwrap_or_else(|| HubEndpoint { url: "http://127.0.0.1:4318".to_owned() });
            let client = HubClient::new(endpoint);
            if dismiss {
                client.dismiss_member(&project_id, &member_id).map_err(|e| e.to_string())
            } else {
                client.leave_member(&project_id, &member_id).map_err(|e| e.to_string())
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.stopping.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(success_message, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Stop, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn stop_member(&mut self, project_id: String, member_id: String, cx: &mut Context<Self>) {
        if !self.stopping.insert(member_id.clone()) {
            return;
        }
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let stop = self.stop_member_fn.clone();
        let generation = self.generation;
        let lookup = member_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (stop)(&project_id, &member_id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.stopping.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(Message::WorkspaceTeamsStopDone, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Stop, detail),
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
        self.feedback = None;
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
        self.feedback_warn(message, cx);
    }

    /// Open the project's TUI task board in a foreground tab. The launch is
    /// resolved here so a missing script surfaces as a banner instead of a dead
    /// tab; the workspace owns insertion and focus.
    pub(super) fn open_task_board(&mut self, project: &ProjectSummary, cx: &mut Context<Self>) {
        match crate::teams::board_tab_launch(project, crate::teams::default_home().as_deref()) {
            Ok(launch) => {
                let label = if project.name.is_empty() {
                    project.id.clone()
                } else {
                    project.name.clone()
                };
                cx.emit(OpenBoardTabRequested { launch, name: format!("board/{label}") });
            },
            Err(message) => {
                self.feedback_warn(message, cx);
            },
        }
    }

    fn toggle_history(&mut self, cx: &mut Context<Self>) {
        self.history_expanded = !self.history_expanded;
        cx.notify();
    }

    pub(super) fn toggle_approvals_expanded(&mut self, cx: &mut Context<Self>) {
        self.approvals_expanded = !self.approvals_expanded;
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

    fn toggle_message(&mut self, message_id: String, cx: &mut Context<Self>) {
        if !self.expanded_messages.remove(&message_id) {
            self.expanded_messages.insert(message_id);
        }
        cx.notify();
    }

    fn toggle_report_run(&mut self, run_key: String, cx: &mut Context<Self>) {
        if !self.report_run_toggled.remove(&run_key) {
            self.report_run_toggled.insert(run_key);
        }
        cx.notify();
    }

    fn toggle_watchers_section(&mut self, cx: &mut Context<Self>) {
        self.watchers_toggled = !self.watchers_toggled;
        cx.notify();
    }

    /// Start/stop one managed script. A circuit-open script is reset first so
    /// the single click can bring it back up; the guard keeps repeat clicks out
    /// until the hub answers.
    fn toggle_script(&mut self, project_id: String, script: ScriptItem, cx: &mut Context<Self>) {
        if !self.toggling_scripts.insert(script.id.clone()) {
            return;
        }
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let action = script_toggle_action(&script);
        let toggle = self.toggle_script_fn.clone();
        let script_id = script.id.clone();
        let generation = self.generation;
        let lookup = script_id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (toggle)(&project_id, &script_id, action) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.toggling_scripts.remove(&lookup);
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        let message = match action {
                            ScriptAction::Start => Message::WorkspaceTeamsWatchersStarted,
                            ScriptAction::Stop => Message::WorkspaceTeamsWatchersStopped,
                            ScriptAction::ResetThenStart => {
                                Message::WorkspaceTeamsWatchersScriptReset
                            },
                        };
                        panel.feedback_success(message, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Control, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle_recovery(&mut self, project_id: String, enabled: bool, cx: &mut Context<Self>) {
        if self.recovery_busy {
            return;
        }
        self.recovery_busy = true;
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let toggle = self.toggle_recovery_fn.clone();
        let generation = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { (toggle)(&project_id, enabled) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.recovery_busy = false;
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        let message = if enabled {
                            Message::WorkspaceTeamsWatchersRecoveryEnabled
                        } else {
                            Message::WorkspaceTeamsWatchersRecoveryDisabled
                        };
                        panel.feedback_success(message, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Control, detail),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn reset_recovery(&mut self, project_id: String, cx: &mut Context<Self>) {
        if self.recovery_busy {
            return;
        }
        self.recovery_busy = true;
        if self.feedback.is_some() {
            self.feedback = None;
        }
        let reset = self.reset_recovery_fn.clone();
        let generation = self.generation;
        let task = cx.background_executor().spawn(async move { (reset)(&project_id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.recovery_busy = false;
                if panel.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.feedback_success(Message::WorkspaceTeamsWatchersRecoveryReset, cx);
                        panel.start_fetch(cx);
                    },
                    Err(detail) => panel.feedback_error(FeedbackSource::Control, detail),
                }
                cx.notify();
            });
        })
        .detach();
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
        self.show_project(project_id, cx);
    }

    fn show_project(&mut self, project_id: String, cx: &mut Context<Self>) {
        self.selected_project = Some(project_id);
        self.data = TeamsSnapshot::default();
        self.reports.clear();
        self.reports_error = None;
        self.reports_loading = false;
        self.reports_task = None;
        self.expanded_job = None;
        self.expanded_messages.clear();
        self.report_run_toggled.clear();
        self.approvals_expanded = false;
        self.watchers_toggled = false;
        self.feedback = None;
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

    /// Open one report row. A plain Windows path keeps the existing native tab;
    /// a `\\wsl.localhost\` path is probed off the UI thread and falls back to a
    /// hub-proxied read-only preview when 9P is unreachable (spec §3.6.4).
    pub(super) fn open_report(
        &mut self,
        run_id: &str,
        file: &ReportFile,
        cx: &mut Context<Self>,
    ) {
        self.report_preview = None;
        self.report_loading = None;
        let Some(path) = report_host_path(file) else {
            self.report_preview = Some(ReportPreview {
                title: report_label(run_id, &file.name),
                body: String::new(),
                error: Some("report carries no openable path".to_owned()),
            });
            cx.notify();
            return;
        };
        if !is_wsl_unc(&path.to_string_lossy()) {
            // Windows-local (or hub-local) path: unchanged behaviour, no stat.
            cx.emit(OpenDocumentRequested { path });
            return;
        }
        let Some(project_id) = self.data.project.as_ref().map(|project| project.id.clone()) else {
            return;
        };
        let name = file.name.clone();
        let run_id = run_id.to_owned();
        let label = report_label(&run_id, &name);
        let content = self.report_content_fn.clone();
        self.start_report_read(label, project_id, run_id, name, path, content, cx);
    }

    /// Background probe + hub proxy for one report. `host_path` is the WSL UNC
    /// path tried first; when 9P answers, the native document tab still opens.
    fn start_report_read(
        &mut self,
        label: String,
        project_id: String,
        run_id: String,
        name: String,
        host_path: PathBuf,
        content: TeamsReportContent,
        cx: &mut Context<Self>,
    ) {
        self.report_loading = Some(label.clone());
        let probe_label = label.clone();
        let task = cx.background_executor().spawn(async move {
            if host_path.is_file() {
                return ReportRead { label: probe_label, path: Some(host_path), body: None, error: None };
            }
            match (content)(&project_id, &run_id, &name) {
                Ok(body) => {
                    ReportRead { label: probe_label, path: None, body: Some(body), error: None }
                },
                Err(error) => {
                    ReportRead { label: probe_label, path: None, body: None, error: Some(error) }
                },
            }
        });
        self.report_task = Some(cx.spawn(async move |this, cx| {
            let read = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.report_loading = None;
                match read {
                    ReportRead { path: Some(path), .. } => {
                        cx.emit(OpenDocumentRequested { path });
                    },
                    ReportRead { label, body, error, .. } => {
                        panel.report_preview = Some(ReportPreview {
                            title: label,
                            body: body.unwrap_or_default(),
                            error,
                        });
                    },
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn close_report_preview(&mut self, cx: &mut Context<Self>) {
        self.report_preview = None;
        self.report_loading = None;
        cx.notify();
    }

    /// Read-only view of a report the hub proxied. The header names the file and
    /// badges the source («Hub 只读加载») so the text is never mistaken for a
    /// local document tab; the body is plain monospaced text, nothing editable.
    fn render_report_preview(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let Some(preview) = self.report_preview.as_ref() else {
            return div().into_any_element();
        };
        let title = preview.title.clone();
        let body = preview.body.clone();
        let error = preview.error.clone();
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let secondary = theme.secondary;
        let danger = theme.danger;
        let mono = theme.mono_font_family.clone();

        let mut lines = v_flex()
            .w_full()
            .gap_1()
            .debug_selector(|| "teams-report-preview-body".to_owned());
        if body.is_empty() && error.is_none() {
            lines = lines.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(language.pick("报告内容为空", "The report is empty")),
            );
        }
        for line in body.lines() {
            lines = lines.child(
                div().text_xs().font_family(mono.clone()).child(line.to_owned()),
            );
        }

        v_flex()
            .mx_2()
            .mb_2()
            .flex_1()
            .min_h_0()
            .gap_2()
            .p_2()
            .rounded_lg()
            .border_1()
            .border_color(card_divider_color(cx))
            .bg(settings_panel_bg(cx))
            .debug_selector(|| "teams-report-preview".to_owned())
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .debug_selector(|| "teams-report-preview-title".to_owned())
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1()
                            .rounded_full()
                            .bg(secondary)
                            .text_xs()
                            .text_color(muted)
                            .debug_selector(|| "teams-report-preview-proxy".to_owned())
                            .child(language.pick("Hub 代理只读加载", "Read-only via Hub")),
                    )
                    .child(
                        Button::new("teams-report-preview-close")
                            .small()
                            .ghost()
                            .debug_selector(|| "teams-report-preview-close".to_owned())
                            .label(language.pick("关闭", "Close"))
                            .on_click(
                                cx.listener(|panel, _, _, cx| panel.close_report_preview(cx)),
                            ),
                    ),
            )
            .when_some(error, |column, error| {
                column.child(
                    div()
                        .text_xs()
                        .text_color(danger)
                        .debug_selector(|| "teams-report-preview-error".to_owned())
                        .child(error),
                )
            })
            .child(
                div()
                    .id("teams-report-preview-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(lines),
            )
            .into_any_element()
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

    /// Pending approvals for the bound team. The fetcher already filters; the
    /// second pass keeps an injected fetcher from leaking another queue.
    fn pending_approvals(&self, project: &ProjectSummary) -> Vec<Approval> {
        self.data
            .approvals
            .iter()
            .filter(|approval| approval.project_id == project.id)
            .cloned()
            .collect()
    }
}

/// One report open attempt, resolved off the UI thread: `path` means the host
/// file answered (native document tab), `body` means the hub proxied the text.
struct ReportRead {
    label: String,
    path: Option<PathBuf>,
    body: Option<String>,
    error: Option<String>,
}

/// `host_path` first: WSL reports carry the `\\wsl.localhost\…` form there and
/// keep the raw guest path in `path`. Both empty means the row is unopenable.
fn report_host_path(file: &ReportFile) -> Option<PathBuf> {
    let candidate = [file.host_path.as_deref(), Some(file.path.as_str())]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|path| !path.is_empty())?;
    Some(PathBuf::from(candidate))
}

fn report_label(run_id: &str, name: &str) -> String {
    match name.trim() {
        "" => run_id.to_owned(),
        name => name.to_owned(),
    }
}

/// Pane ids are non-negative integers; whether the pane exists is the hub's
/// call (the Runtime verifies the target before rewriting the binding).
pub(super) fn parse_pane_id(value: &str) -> Option<i64> {
    value.trim().parse::<i64>().ok().filter(|pane| *pane >= 0)
}

fn default_disband(
    endpoint: &HubEndpoint,
    project_id: &str,
    options: DisbandOptions,
) -> Result<DisbandResult, String> {
    HubClient::new(endpoint.clone())
        .disband_project(project_id, options)
        .map_err(|error| error.to_string())
}

// `state_color`/`is_active_state`/`is_terminal_state`/`risk_state`/`short_time`
// live in `format.rs`; `Feedback` and its banner text live in `feedback.rs`.
