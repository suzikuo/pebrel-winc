//! Small presentation helpers shared by the chrome and the four body views:
//! state → color, job-state buckets, plain-language labels and timestamps.

use super::ScriptAction;
use crate::i18n::{Message, UiLanguage};
use crate::teams::{
    ApprovalConfig, DisbandResult, Job, Member, Message as TeamMessage, ProjectSummary, Run,
    ScriptItem, ThreadProtocol,
};
use std::ops::Range;

pub(super) fn state_color(theme: &gpui_component::Theme, state: &str) -> gpui::Hsla {
    match state {
        "running" | "active" | "online" | "done" | "completed" => theme.success,
        "idle" | "queued" | "assigned" => theme.warning,
        "offline" | "error" | "failed" => theme.danger,
        _ => theme.muted_foreground,
    }
}

/// Semantic color key for one script's status dot: an open circuit or a failed
/// run is danger, a live run success, a backoff/starting script warning, and
/// everything else (stopped) muted. Kept as a key so it is testable without a
/// live theme.
pub(super) fn script_state_key(script: &ScriptItem) -> &'static str {
    if script.circuit_open || matches!(script.status.as_str(), "error" | "failed" | "crashed") {
        "error"
    } else if script.status == "running" {
        "running"
    } else if matches!(script.status.as_str(), "backoff" | "starting") {
        "idle"
    } else {
        "stopped"
    }
}

/// What the single toggle click asks the hub to do. Running/backoff scripts
/// stop; everything else starts, and an open circuit is reset on the way.
pub(super) fn script_toggle_action(script: &ScriptItem) -> ScriptAction {
    if script.circuit_open {
        ScriptAction::ResetThenStart
    } else if matches!(script.status.as_str(), "running" | "backoff") {
        ScriptAction::Stop
    } else {
        ScriptAction::Start
    }
}

/// Explicit per-team fold state for the scripts & self-healing section.
/// Default is collapsed when empty & healthy, expanded when scripts exist, and
/// auto-expanded once on a circuit-open alert rising edge. Manual collapse
/// survives subsequent polls until a new alert edge or team switch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct WatchersFoldState {
    project_id: Option<String>,
    manual: Option<bool>,
    last_alert: bool,
    alert_opened: bool,
}

impl WatchersFoldState {
    pub(super) fn sync(&mut self, project_id: Option<&str>, has_alert: bool) {
        if self.project_id.as_deref() != project_id {
            self.project_id = project_id.map(str::to_owned);
            self.manual = None;
            self.last_alert = has_alert;
            self.alert_opened = has_alert;
            return;
        }
        if has_alert && !self.last_alert {
            self.alert_opened = true;
            self.manual = None;
        } else if !has_alert && self.last_alert {
            self.alert_opened = false;
        }
        self.last_alert = has_alert;
    }

    pub(super) fn is_expanded(&self, has_scripts: bool, has_alert: bool) -> bool {
        if let Some(manual) = self.manual {
            return manual;
        }
        has_scripts || has_alert || self.alert_opened
    }

    pub(super) fn toggle(&mut self, has_scripts: bool, has_alert: bool) {
        let current = self.is_expanded(has_scripts, has_alert);
        self.manual = Some(!current);
    }

    pub(super) fn force_open(&mut self) {
        self.manual = Some(true);
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

pub(super) fn is_active_state(state: &str) -> bool {
    matches!(state, "assigned" | "running")
}

pub(super) fn is_terminal_state(state: &str) -> bool {
    !is_active_state(state) && state != "queued"
}

/// Runs that must never claim the overview progress / hero Run slot even when
/// they carry the newest queued jobs.
const BACKLOG_RUN: &str = "backlog-roadmap";

fn is_backlog(job: &Job) -> bool {
    job.run_id == BACKLOG_RUN || job.role == "backlog"
}

fn delivery_jobs<'a>(jobs: &'a [Job], runs: &'a [Run]) -> impl Iterator<Item = &'a Job> {
    let excluded_runs: std::collections::HashSet<&str> = runs
        .iter()
        .filter(|run| matches!(run.state.as_str(), "archived" | "cancelled"))
        .map(|run| run.id.as_str())
        .collect();
    jobs.iter().filter(move |job| {
        job.state != "cancelled" && !is_backlog(job) && !excluded_runs.contains(job.run_id.as_str())
    })
}

#[derive(Default)]
pub(super) struct RunProgress {
    pub(super) total: usize,
    pub(super) done: usize,
    pub(super) running: usize,
    pub(super) assigned: usize,
    pub(super) queued: usize,
    pub(super) review: usize,
    pub(super) failed: usize,
    pub(super) other: usize,
    pub(super) backlog: usize,
}

impl RunProgress {
    pub(super) fn percent(&self) -> usize {
        if self.total == 0 {
            return 0;
        }
        (self.done * 100 + self.total / 2) / self.total
    }
}

pub(super) fn run_progress(jobs: &[Job], runs: &[Run]) -> RunProgress {
    let mut progress = RunProgress {
        backlog: jobs.iter().filter(|job| is_backlog(job) && job.state == "queued").count(),
        ..RunProgress::default()
    };
    for job in delivery_jobs(jobs, runs) {
        progress.total += 1;
        match job.state.as_str() {
            "done" | "completed" => progress.done += 1,
            "running" => progress.running += 1,
            "assigned" => progress.assigned += 1,
            "queued" => progress.queued += 1,
            "review" => progress.review += 1,
            "failed" | "error" => progress.failed += 1,
            _ => progress.other += 1,
        }
    }
    progress
}

/// Select the business run for the hero label. Unfinished work takes priority,
/// then the most recent activity, regardless of the hub's job priority order.
pub(super) fn select_active_run(jobs: &[Job], runs: &[Run]) -> Option<String> {
    let mut per_run: std::collections::BTreeMap<&str, (bool, &str)> =
        std::collections::BTreeMap::new();
    for job in delivery_jobs(jobs, runs) {
        if job.run_id.is_empty() {
            continue;
        }
        let entry = per_run.entry(job.run_id.as_str()).or_insert((false, ""));
        if !matches!(job.state.as_str(), "done" | "completed" | "failed" | "error") {
            entry.0 = true;
        }
        let activity = job
            .updated_at
            .as_deref()
            .or(job.assigned_at.as_deref())
            .or(job.created_at.as_deref())
            .unwrap_or("");
        if activity > entry.1 {
            entry.1 = activity;
        }
    }
    let freshest = |pending: bool| {
        per_run
            .iter()
            .filter(|(_, (has_pending, _))| *has_pending == pending)
            .max_by(|(a, (_, act_a)), (b, (_, act_b))| act_a.cmp(act_b).then(a.cmp(b)))
            .map(|(run_id, _)| (*run_id).to_owned())
    };
    freshest(true).or_else(|| freshest(false))
}

pub(super) fn risk_state(risk: &str) -> &str {
    match risk.to_ascii_lowercase().as_str() {
        "high" | "critical" => "error",
        "medium" | "moderate" => "idle",
        _ => "running",
    }
}

/// Parse an RFC 3339 timestamp (`Z` or explicit offset like `+09:00`/`-05:00`)
/// and format `(HH:MM, YYYY-MM-DD HH:MM:SS ±HH:MM)` in `tz`.
pub(super) fn format_time_in<Tz: chrono::TimeZone>(stamp: &str, tz: &Tz) -> Option<(String, String)>
where
    Tz::Offset: std::fmt::Display,
{
    let trimmed = stamp.trim();
    if trimmed.is_empty() {
        return None;
    }
    let local = chrono::DateTime::parse_from_rfc3339(trimmed).ok()?.with_timezone(tz);
    Some((
        local.format("%H:%M").to_string(),
        local.format("%Y-%m-%d %H:%M:%S %:z").to_string(),
    ))
}

/// System-local `(short_hh_mm, full_date_seconds_offset)` for a message timestamp.
/// Unparseable legacy stamps are returned intact so UTF-8 text is never corrupted.
pub(super) fn message_time_display(stamp: &str) -> (String, String) {
    format_time_in(stamp, &chrono::Local).unwrap_or_else(|| {
        let raw = stamp.trim().to_owned();
        (raw.clone(), raw)
    })
}

/// `2026-12-07T14:34:12.248Z` → local `HH:MM`; unparseable stamps stay as-is.
pub(super) fn short_time(stamp: &str) -> String {
    message_time_display(stamp).0
}

pub(super) fn disband_success_detail(
    language: crate::display::UiLanguage,
    name: &str,
    report: &DisbandResult,
) -> String {
    let mut detail = language.format(Message::WorkspaceTeamsDisbandDone, &[("name", name)]);
    let closed = report.steps.panes.as_ref().map(|panes| panes.closed.len()).unwrap_or(0);
    detail.push_str(" · ");
    detail.push_str(&language.format(
        Message::WorkspaceTeamsDisbandSteps,
        &[("closed", &closed.to_string())],
    ));
    if report.orphan_risk {
        detail.push_str(" · ");
        detail.push_str(language.text(Message::WorkspaceTeamsDisbandOrphan));
    }
    for warning in &report.warnings {
        detail.push_str(&format!(" · {warning}"));
    }
    detail
}

pub(super) fn disband_partial_detail(
    language: UiLanguage,
    report: &DisbandResult,
) -> String {
    let errors = if report.close_errors.is_empty() {
        report.steps.panes.as_ref().map(|panes| panes.errors.clone()).unwrap_or_default()
    } else {
        report.close_errors.clone()
    };
    let detail = errors
        .iter()
        .map(|error| format!("#{}: {}", error.pane_id, error.error))
        .collect::<Vec<_>>()
        .join("; ");
    language.format(
        Message::WorkspaceTeamsDisbandPartial,
        &[("count", &errors.len().to_string()), ("detail", &detail)],
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StationState {
    Working,
    Pending,
    Idle,
    OfflineOrLeave,
}

impl StationState {
    pub(super) fn message(self) -> Message {
        match self {
            Self::Working => Message::WorkspaceTeamsStationWorking,
            Self::Pending => Message::WorkspaceTeamsStationPending,
            Self::Idle => Message::WorkspaceTeamsStationIdle,
            Self::OfflineOrLeave => Message::WorkspaceTeamsStationOfflineLeave,
        }
    }
}

pub(super) fn is_approver(member: &Member) -> bool {
    member.is_approver || member.id == "approver"
}

/// Coordinator/lead seats are protected from stop, leave and dismiss; a
/// headless one may still restart when quota-paused or bind a pane.
pub(super) fn is_coordinator(member: &Member) -> bool {
    member.is_coordinator || member.id == "lead"
}

/// Hub mount/start/config failure reason shown when a team is offline or degraded.
pub(super) fn project_daemon_error(project: &ProjectSummary) -> Option<&str> {
    if !matches!(project.state.as_str(), "degraded" | "offline" | "stopped" | "idle") {
        return None;
    }
    project.daemon.as_ref()?.error.as_deref().map(str::trim).filter(|error| !error.is_empty())
}

pub(super) fn workspace_team_attention_tip(
    project: &ProjectSummary,
    name: &str,
    status: &str,
    root_label: Option<&str>,
    pending_approvals: usize,
) -> String {
    let mut tip = format!("{name} · {status}");
    if pending_approvals > 0 {
        tip.push_str(&format!("\n待审批 {pending_approvals}"));
    }
    if project.unread_count > 0 {
        tip.push_str(&format!("\n未读消息 {}", project.unread_count));
    }
    if root_label.is_some() {
        tip.push_str(&format!("\n{}", project.root));
    }
    if let Some(error) = project_daemon_error(project) {
        tip.push_str(&format!("\n原因：{error}"));
    }
    tip
}

/// Single-line truncated display copy; full reason remains in tooltips/details.
pub(super) fn daemon_error_summary(error: &str, max_chars: usize) -> String {
    let single = error.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() { format!("{head}…") } else { head }
}

pub(super) fn short_model_name(model: &str) -> &str {
    let trimmed = model.trim();
    if trimmed.is_empty() || trimmed == "default" {
        return "默认";
    }
    trimmed.rsplit('/').next().filter(|tail| !tail.is_empty()).unwrap_or(trimmed)
}

pub(super) fn station_state(member: &Member, config: &ApprovalConfig) -> StationState {
    if is_approver(member) {
        if matches!(
            member.state.to_ascii_lowercase().as_str(),
            "running" | "working" | "busy" | "in_progress"
        ) || member.current_job_id.is_some()
        {
            return StationState::Working;
        }
        return match config.approval_engine.state.as_str() {
            "online" => StationState::Idle,
            "unavailable" => StationState::Pending,
            _ => StationState::OfflineOrLeave,
        };
    }
    if member.on_leave {
        return StationState::OfflineOrLeave;
    }
    if member.waiting_permission {
        return StationState::Pending;
    }
    match member.state.to_ascii_lowercase().as_str() {
        "offline" | "stopped" | "exited" => StationState::OfflineOrLeave,
        "running" | "working" | "busy" | "in_progress" => StationState::Working,
        "assigned" | "quota_paused" | "switching_agent" | "error" | "failed" | "blocked"
        | "attention" => StationState::Pending,
        _ if member.agent_action_error.is_some() => StationState::Pending,
        _ => StationState::Idle,
    }
}

pub(super) fn station_state_label(language: UiLanguage, state: StationState) -> &'static str {
    language.text(state.message())
}

/// Shared human-readable and accessibility status label for member rows,
/// member details, tooltips and group management.
pub(super) fn member_status_label(
    language: UiLanguage,
    member: &Member,
    config: &ApprovalConfig,
) -> String {
    let station = station_state(member, config);
    if is_approver(member) {
        return match station {
            StationState::Working => station_state_label(language, station).to_owned(),
            StationState::Idle => language.pick("引擎在线", "Engine online").to_owned(),
            StationState::Pending => language.pick("引擎不可用", "Engine unavailable").to_owned(),
            StationState::OfflineOrLeave => {
                language.pick("引擎离线", "Engine offline").to_owned()
            },
        };
    }
    if member.on_leave {
        return language.pick("休假中", "On leave").to_owned();
    }
    match station {
        StationState::Working => {
            if member.pane_id.is_none() && matches!(member_channel(member), "rpc" | "acp") {
                let channel = member_channel_label(language, member);
                format!("{} · {channel}", station_state_label(language, station))
            } else {
                station_state_label(language, station).to_owned()
            }
        },
        StationState::Pending => station_state_label(language, station).to_owned(),
        StationState::Idle => language.pick("在线空闲", "Online · idle").to_owned(),
        StationState::OfflineOrLeave => language.pick("离线", "Offline").to_owned(),
    }
}

/// Which transport the seat uses: pi speaks RPC, ACP-capable CLIs speak ACP,
/// everything else is a plain terminal seat.
pub(super) fn member_channel(member: &Member) -> &'static str {
    match member.channel.as_deref() {
        Some("acp") => return "acp",
        Some("rpc") => return "rpc",
        Some("pty") => return "terminal",
        _ => {}
    }
    if !member.rpc {
        return "terminal";
    }
    if member.cli.trim().is_empty() || member.cli.trim().eq_ignore_ascii_case("pi") {
        "rpc"
    } else {
        "acp"
    }
}

pub(super) fn member_channel_label(language: UiLanguage, member: &Member) -> &'static str {
    match member_channel(member) {
        "acp" => language.text(Message::WorkspaceTeamsChannelAcp),
        "rpc" => language.text(Message::WorkspaceTeamsChannelRpc),
        _ => language.text(Message::WorkspaceTeamsChannelTerminal),
    }
}

pub(super) fn approval_mode_label(language: UiLanguage, mode: &str) -> String {
    match mode.trim() {
        "auto-all" | "auto_all" => language.text(Message::WorkspaceTeamsApprovalModeAutoAll).to_owned(),
        "auto-safe" | "auto_safe" => language.text(Message::WorkspaceTeamsApprovalModeAutoSafe).to_owned(),
        "smart" => language.text(Message::WorkspaceTeamsApprovalModeSmart).to_owned(),
        "manual" => language.text(Message::WorkspaceTeamsApprovalModeManual).to_owned(),
        "" => language.text(Message::WorkspaceTeamsApprovalEngine).to_owned(),
        other => other.to_owned(),
    }
}

/// Team primary model: coordinator's CLI/model first, then the first member
/// that reports one. `default` is shown as a plain "default model" label.
pub(super) fn primary_member(members: &[Member]) -> Option<&Member> {
    let has_model =
        |member: &Member| !member.model.trim().is_empty() || !member.cli.trim().is_empty();
    members
        .iter()
        .find(|member| member.is_coordinator && has_model(member))
        .or_else(|| members.iter().find(|member| has_model(member)))
}

pub(super) fn primary_model_label(language: UiLanguage, members: &[Member]) -> Option<String> {
    let member = primary_member(members)?;
    let cli = member.cli.trim();
    let model = member.model.trim();
    let model_label = if model.is_empty() || model.eq_ignore_ascii_case("default") {
        language.text(Message::WorkspaceTeamsParamsDefaultModel).to_owned()
    } else {
        model.to_owned()
    };
    Some(if cli.is_empty() { model_label } else { format!("{cli} · {model_label}") })
}

/// Compact `(short_label, full_tooltip)` for a chat message header derived from
/// the sender's reliable `cli`/`model` metadata. Slash-delimited provider
/// prefixes are stripped from the short label (e.g. `pi` + `openai/gpt-6.2-sol`
/// → `pi·gpt-6.2-sol`) while the tooltip keeps the complete value.
pub(super) fn short_model_badge(member: &Member) -> Option<(String, String)> {
    let cli = member.cli.trim();
    let model = member.model.trim();
    let has_model = !model.is_empty() && !model.eq_ignore_ascii_case("default");
    if !has_model {
        if cli.is_empty() {
            return None;
        }
        let full = if model.is_empty() { cli.to_owned() } else { format!("{cli} · {model}") };
        return Some((cli.to_owned(), full));
    }
    let short_model = model
        .rsplit('/')
        .next()
        .filter(|part| !part.is_empty())
        .unwrap_or(model);
    let short = if cli.is_empty() {
        short_model.to_owned()
    } else {
        format!("{cli}·{short_model}")
    };
    let full = if cli.is_empty() { model.to_owned() } else { format!("{cli} · {model}") };
    Some((short, full))
}

fn active_job_title(jobs: &[Job], runs: &[Run]) -> Option<String> {
    let mut best: Option<&Job> = None;
    for job in delivery_jobs(jobs, runs).filter(|job| job.state == "running") {
        let current = (job.priority, job.updated_at.as_deref());
        let better = best.map_or(true, |best| {
            current > (best.priority, best.updated_at.as_deref())
        });
        if better {
            best = Some(job);
        }
    }
    best.map(|job| {
        if job.title.trim().is_empty() {
            job.id.clone()
        } else {
            job.title.trim().to_owned()
        }
    })
    .filter(|title| !title.is_empty())
}

/// One plain-language sentence describing what the team is doing right now.
pub(super) fn progress_summary(
    language: UiLanguage,
    jobs: &[Job],
    runs: &[Run],
    members: &[Member],
    config: &ApprovalConfig,
    approvals: usize,
    daemon_offline: bool,
) -> String {
    if daemon_offline {
        return language.text(Message::WorkspaceTeamsProgressSummaryOffline).to_owned();
    }
    let progress = run_progress(jobs, runs);
    let count = |value: usize| value.to_string();
    if approvals > 0 {
        return language.format(
            Message::WorkspaceTeamsProgressSummaryApprovals,
            &[("count", &count(approvals))],
        );
    }
    if progress.failed > 0 {
        return language.format(
            Message::WorkspaceTeamsProgressSummaryFailed,
            &[("count", &count(progress.failed))],
        );
    }
    if progress.running > 0 {
        let done = count(progress.done);
        let total = count(progress.total);
        if let Some(title) = active_job_title(jobs, runs) {
            return language.format(
                Message::WorkspaceTeamsProgressSummaryRunning,
                &[("title", &title), ("done", &done), ("total", &total)],
            );
        }
        return language.format(
            Message::WorkspaceTeamsProgressSummaryRunningGeneric,
            &[("done", &done), ("total", &total)],
        );
    }
    for (value, message) in [
        (progress.assigned, Message::WorkspaceTeamsProgressSummaryAssigned),
        (progress.queued, Message::WorkspaceTeamsProgressSummaryQueued),
        (progress.review, Message::WorkspaceTeamsProgressSummaryReview),
    ] {
        if value > 0 {
            return language.format(message, &[("count", &count(value))]);
        }
    }
    if progress.total > 0 && progress.done == progress.total {
        return language.text(Message::WorkspaceTeamsProgressSummaryDone).to_owned();
    }
    let working = members
        .iter()
        .filter(|member| station_state(member, config) == StationState::Working)
        .count();
    if working > 0 {
        return language.text(Message::WorkspaceTeamsProgressSummaryWorking).to_owned();
    }
    language.text(Message::WorkspaceTeamsProgressSummaryIdle).to_owned()
}

pub(super) fn message_kind_label(language: UiLanguage, kind: &str) -> String {
    let message = match kind.trim().to_ascii_lowercase().as_str() {
        "dispatch" | "assign" | "assigned" | "task" => Message::WorkspaceTeamsMessageKindDispatch,
        "wake" | "nudge" => Message::WorkspaceTeamsMessageKindWake,
        "alert" | "warning" => Message::WorkspaceTeamsMessageKindAlert,
        "system" => Message::WorkspaceTeamsMessageKindSystem,
        "chat" | "message" => Message::WorkspaceTeamsMessageKindChat,
        "ask" | "question" => Message::WorkspaceTeamsMessageKindAsk,
        "reply" | "answer" => Message::WorkspaceTeamsMessageKindReply,
        "report" => Message::WorkspaceTeamsMessageKindReport,
        "review" => Message::WorkspaceTeamsMessageKindReview,
        "decision" | "override" => Message::WorkspaceTeamsMessageKindDecision,
        "card" => Message::WorkspaceTeamsMessageKindCard,
        "done" | "complete" | "completed" => Message::WorkspaceTeamsMessageKindDone,
        "failed" | "error" | "blocked" => Message::WorkspaceTeamsMessageKindFailed,
        "handoff" => Message::WorkspaceTeamsMessageKindHandoff,
        "command" => Message::WorkspaceTeamsMessageKindCommand,
        other if other.starts_with("merge") => Message::WorkspaceTeamsMessageKindMerge,
        _ => Message::WorkspaceTeamsMessageKindOther,
    };
    language.text(message).to_owned()
}

pub(super) fn member_name(member: &Member) -> String {
    let role = member.role.trim();
    if role.is_empty() || role.eq_ignore_ascii_case(&member.id) { member.id.clone() }
    else { format!("{role} · {}", member.id) }
}

pub(super) fn invite_label(member: &Member) -> String {
    let mut label = member_name(member);
    if member.on_leave { label.push_str(" · 休假，拉入自动上线"); }
    else if member.state == "offline" { label.push_str(" · 离线，拉入自动上线"); }
    label
}

pub(super) fn participant_label(
    language: UiLanguage,
    members: &[Member],
    id: &str,
) -> String {
    let id = id.trim();
    if id.is_empty() {
        return String::new();
    }
    if id == "human" {
        return language.text(Message::WorkspaceTeamsParticipantHuman).to_owned();
    }
    if id == "all" {
        return language.text(Message::WorkspaceTeamsParticipantAll).to_owned();
    }
    if matches!(id, "system" | "daemon" | "scheduler") || id.starts_with("daemon:") {
        return language.text(Message::WorkspaceTeamsParticipantSystem).to_owned();
    }
    if id == "merge-worker" {
        return language.text(Message::WorkspaceTeamsParticipantMergeWorker).to_owned();
    }
    if let Some(name) = id.strip_prefix("script:") {
        return language.format(Message::WorkspaceTeamsParticipantScript, &[("name", name)]);
    }
    if let Some(member) = members.iter().find(|member| member.id == id) {
        return member_name(member);
    }
    id.to_owned()
}

const INTERNAL_TERMS: &[&str] = &[
    "obligation",
    "obligations",
    "turn_epoch",
    "rework_count",
    "lease",
    "lease_expires_at",
    "revision",
    "quorum",
    "schemaversion",
    "schema_version",
    "dedupe_key",
    "pebrel_generation",
];

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn find_internal_term(lower: &str) -> Option<(usize, usize)> {
    let bytes = lower.as_bytes();
    let mut best: Option<(usize, usize)> = None;
    for term in INTERNAL_TERMS {
        let mut offset = 0;
        while let Some(relative) = lower[offset..].find(term) {
            let start = offset + relative;
            let end = start + term.len();
            let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
            let after_ok = end >= bytes.len() || !is_ident_byte(bytes[end]);
            if before_ok && after_ok {
                if best.map_or(true, |(best_start, _)| start < best_start) {
                    best = Some((start, term.len()));
                }
                break;
            }
            offset = end;
        }
    }
    best
}

fn strip_internal_terms(line: &str, mut edit: impl FnMut(Range<usize>, usize)) -> String {
    let mut current = line.to_owned();
    loop {
        let lower = current.to_ascii_lowercase();
        let Some((start, len)) = find_internal_term(&lower) else {
            break;
        };
        let mut end = start + len;
        let bytes = current.as_bytes();
        while end < bytes.len() && is_ident_byte(bytes[end]) {
            end += 1;
        }
        let mut cursor = end;
        let rest = &current[cursor..];
        let trimmed = rest.trim_start();
        let spaces = rest.len() - trimmed.len();
        let separator = trimmed.chars().next();
        if matches!(separator, Some('=') | Some(':') | Some('：')) {
            cursor += spaces + separator.map(char::len_utf8).unwrap_or(0);
            let after_separator = &current[cursor..];
            cursor += after_separator.len() - after_separator.trim_start().len();
            while cursor < current.len() {
                let ch = current[cursor..].chars().next().unwrap();
                if ch.is_whitespace()
                    || matches!(
                        ch,
                        ',' | ';' | '，' | '；' | '。' | ')' | '）' | ']' | '】'
                    )
                {
                    break;
                }
                cursor += ch.len_utf8();
            }
        }
        edit(start..cursor, 0);
        current.replace_range(start..cursor, "");
    }
    if current == line {
        return current;
    }

    let mut cleaned = String::with_capacity(current.len());
    let mut previous_end = 0;
    for word in current.split_whitespace() {
        let start = word.as_ptr() as usize - current.as_ptr() as usize;
        let separator = if cleaned.is_empty() { "" } else { " " };
        let gap_end = cleaned.len() + start - previous_end;
        if &current[previous_end..start] != separator {
            edit(cleaned.len()..gap_end, separator.len());
        }
        cleaned.push_str(separator);
        cleaned.push_str(word);
        previous_end = start + word.len();
    }
    edit(cleaned.len()..cleaned.len() + current.len() - previous_end, 0);

    for pair in ["()", "（）", "[]", "【】"] {
        let starts: Vec<_> = cleaned.rmatch_indices(pair).map(|(start, _)| start).collect();
        for start in starts {
            let range = start..start + pair.len();
            edit(range.clone(), 0);
            cleaned.replace_range(range, "");
        }
    }
    let end = cleaned.trim_end().len();
    edit(end..cleaned.len(), 0);
    cleaned.truncate(end);
    let start = cleaned.len() - cleaned.trim_start().len();
    edit(0..start, 0);
    cleaned.drain(..start);
    cleaned
}

/// Hide internal protocol field names from message bodies without touching the
/// snapshot data itself.
pub(super) fn sanitize_message_body(body: &str, language: UiLanguage) -> String {
    sanitize_message_body_with_ranges(body, language, &mut [])
}

/// Update source ranges through the exact edits used for display. A range
/// touched by a deletion or replacement becomes empty.
pub(super) fn sanitize_message_body_with_ranges(
    body: &str,
    language: UiLanguage,
    ranges: &mut [Range<usize>],
) -> String {
    let mut cleaned = String::with_capacity(body.len());
    let mut source_end = 0;
    let mut remap = |edit: Range<usize>, replacement_len: usize| {
        if edit.is_empty() {
            return;
        }
        for range in ranges.iter_mut() {
            if range.start == range.end || range.end <= edit.start {
                continue;
            }
            if range.start >= edit.end {
                range.start = range.start - edit.len() + replacement_len;
                range.end = range.end - edit.len() + replacement_len;
            } else {
                *range = 0..0;
            }
        }
    };
    for (index, line) in body.lines().enumerate() {
        let source_start = line.as_ptr() as usize - body.as_ptr() as usize;
        let gap_len = source_start - source_end;
        if index != 0 {
            if gap_len != 1 {
                remap(cleaned.len()..cleaned.len() + gap_len, 1);
            }
            cleaned.push('\n');
        }
        let start = cleaned.len();
        let line_display = strip_internal_terms(line, |edit, replacement_len| {
            remap(start + edit.start..start + edit.end, replacement_len);
        });
        cleaned.push_str(&line_display);
        source_end = source_start + line.len();
    }
    remap(cleaned.len()..cleaned.len() + body.len() - source_end, 0);

    if cleaned.trim().is_empty() && !body.trim().is_empty() {
        remap(0..cleaned.len(), 0);
        language.text(Message::WorkspaceTeamsMessageHidden).to_owned()
    } else {
        cleaned
    }
}

/// Filter out scheduler/orchestrator dispatch boilerplate, pure ack/heartbeat
/// noise, raw JSON payloads and pure internal protocol messages so the group
/// chat stays human-readable.
pub(super) fn is_noise_message(message: &TeamMessage, language: UiLanguage) -> bool {
    let trimmed = message.body.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower_body = trimmed.to_ascii_lowercase();
    if lower_body.starts_with("[orch ")
        || lower_body.starts_with("[orch·")
        || lower_body.starts_with("[orch]")
    {
        return true;
    }
    if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']')))
        && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
    {
        return true;
    }
    let kind = message.kind.trim().to_ascii_lowercase();
    if matches!(kind.as_str(), "wake" | "ack" | "heartbeat" | "ping") {
        return true;
    }
    if kind == "system"
        && matches!(lower_body.as_str(), "ack" | "seen" | "ok" | "heartbeat" | "ping")
    {
        return true;
    }
    let sanitized = sanitize_message_body(trimmed, language);
    sanitized.trim().is_empty() || sanitized == language.text(Message::WorkspaceTeamsMessageHidden)
}

/// One concise human-readable progress line driven by the backend protocol.
pub(super) fn protocol_progress_line(
    language: UiLanguage,
    protocol: Option<&ThreadProtocol>,
    members: &[Member],
) -> String {
    let Some(protocol) = protocol else {
        return language.text(Message::WorkspaceTeamsChatStatusFree).to_owned();
    };
    let state = protocol.state.trim().to_ascii_lowercase();
    if state == "approved" {
        return language.text(Message::WorkspaceTeamsChatStatusApproved).to_owned();
    }
    if state == "aborted" {
        return language.text(Message::WorkspaceTeamsChatStatusAborted).to_owned();
    }
    if state == "done" || protocol.is_terminal() {
        return language.text(Message::WorkspaceTeamsChatStatusDone).to_owned();
    }
    if protocol.paused {
        return language.text(Message::WorkspaceTeamsChatStatusPaused).to_owned();
    }
    let separator = "、";
    let owners: Vec<String> = protocol
        .current
        .owners
        .iter()
        .map(|id| participant_label(language, members, id))
        .filter(|name| !name.is_empty())
        .collect();
    let who = if owners.is_empty() {
        language.text(Message::WorkspaceTeamsMembers).to_owned()
    } else {
        owners.join(separator)
    };
    match state.as_str() {
        "reviewing" | "accept" => {
            language.format(Message::WorkspaceTeamsChatStatusWaitingReview, &[("who", &who)])
        }
        "implementing" | "plan" => {
            language.format(Message::WorkspaceTeamsChatStatusWaitingImpl, &[("who", &who)])
        }
        "propose" => {
            language.format(Message::WorkspaceTeamsChatStatusWaitingPropose, &[("who", &who)])
        }
        "critique" => {
            language.format(Message::WorkspaceTeamsChatStatusWaitingCritique, &[("who", &who)])
        }
        "synthesize" => {
            language.format(Message::WorkspaceTeamsChatStatusWaitingSynth, &[("who", &who)])
        }
        "execute" => language.text(Message::WorkspaceTeamsChatStatusExecuting).to_owned(),
        _ => language.format(Message::WorkspaceTeamsChatStatusWaitingTurn, &[("who", &who)]),
    }
}

/// Short badge label and semantic state key for a protocol thread pill.
pub(super) fn protocol_short_badge(
    language: UiLanguage,
    protocol: &ThreadProtocol,
) -> (&'static str, &'static str) {
    let state = protocol.state.trim().to_ascii_lowercase();
    if state == "aborted" {
        (language.text(Message::WorkspaceTeamsChatBadgeAborted), "aborted")
    } else if state == "approved" || state == "done" || protocol.is_terminal() {
        (language.text(Message::WorkspaceTeamsChatBadgeDone), "done")
    } else if protocol.paused {
        (language.text(Message::WorkspaceTeamsChatBadgePaused), "paused")
    } else if matches!(state.as_str(), "reviewing" | "accept" | "synthesize") {
        (language.text(Message::WorkspaceTeamsChatBadgeReview), "review")
    } else {
        (language.text(Message::WorkspaceTeamsChatBadgeActive), "active")
    }
}

/// Human-friendly label for a protocol terminal outcome in the decision dialog.
pub(super) fn terminal_action_label(terminal: &str) -> String {
    match terminal.trim().to_ascii_lowercase().as_str() {
        "approved" => "定稿通过".to_owned(),
        "done" => "定稿并结束讨论".to_owned(),
        "aborted" => "终止讨论".to_owned(),
        other => format!("定稿（{other}）"),
    }
}

/// Translate raw hub/daemon codes into actionable user-facing messages without
/// exposing internal state-machine terminology.
pub(super) fn format_hub_action_error(language: UiLanguage, raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("stale_protocol_revision") {
        return language.text(Message::WorkspaceTeamsChatDecideStale).to_owned();
    }
    if lower.contains("protocol_forbidden") {
        return "当前无权执行该讨论操作（仅协调者/管理员可操作）".to_owned();
    }
    if lower.contains("protocol_thread_not_found") {
        return "未找到对应的协议讨论群".to_owned();
    }
    if lower.contains("http 404") || lower.contains("http 405") || lower.contains("(http 404)") || lower.contains("(http 405)") {
        return language.text(Message::WorkspaceTeamsSettingsHubOutdated).to_owned();
    }
    if lower.contains("daemon_offline") || lower.contains("daemon_unreachable") || lower.contains("http 502") || lower.contains("http 503") {
        return "团队进程未启动或无响应，请先启动团队后再试".to_owned();
    }
    if lower.contains("approval_update_unconfirmed") || lower.contains("http 504") {
        return "操作超时未确认，请检查团队状态后重试".to_owned();
    }
    if lower.contains("protected_member") {
        return language.text(Message::WorkspaceTeamsSettingsModelLockedCoordinator).to_owned();
    }
    if lower.contains("member_action_in_progress") {
        return language.text(Message::WorkspaceTeamsSettingsModelLockedSwitching).to_owned();
    }
    if lower.contains("invalid_approval_mode") || lower.contains("invalid_approval_policy") {
        return "参数无效，请检查审批模式或超时秒数".to_owned();
    }
    raw.to_owned()
}
