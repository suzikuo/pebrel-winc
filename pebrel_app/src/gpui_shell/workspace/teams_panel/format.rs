//! Small presentation helpers shared by the chrome and the four body views:
//! state → color, job-state buckets, plain-language labels and timestamps.

use super::ScriptAction;
use crate::i18n::{Message, UiLanguage};
use crate::teams::{ApprovalConfig, DisbandResult, Job, Member, Run, ScriptItem};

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

/// Watcher strip expansion: scripts or an alert open it by default, and one
/// click flips exactly that default (same XOR shape as report runs).
pub(super) fn watchers_expanded(has_scripts: bool, has_alert: bool, toggled: bool) -> bool {
    (has_scripts || has_alert) ^ toggled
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

/// `2026-12-07T14:34:12.248Z` → `14:34`; anything unexpected is shown as-is.
pub(super) fn short_time(stamp: &str) -> &str {
    let time = stamp.split_once('T').map(|(_, time)| time).unwrap_or(stamp);
    time.get(..5).unwrap_or(time)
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
}

impl StationState {
    pub(super) fn message(self) -> Message {
        match self {
            Self::Working => Message::WorkspaceTeamsStationWorking,
            Self::Pending => Message::WorkspaceTeamsStationPending,
            Self::Idle => Message::WorkspaceTeamsStationIdle,
        }
    }
}

pub(super) fn station_state(member: &Member, config: &ApprovalConfig) -> StationState {
    if (member.is_approver || member.id == "approver")
        && config.approval_engine.state == "online"
    {
        return StationState::Working;
    }
    match member.state.to_ascii_lowercase().as_str() {
        "running" | "working" | "busy" | "in_progress" => StationState::Working,
        "assigned" | "offline" | "quota_paused" | "switching_agent" | "error" | "failed"
        | "blocked" | "attention" => StationState::Pending,
        _ if member.on_leave => StationState::Pending,
        _ => StationState::Idle,
    }
}

pub(super) fn station_state_label(language: UiLanguage, state: StationState) -> &'static str {
    language.text(state.message())
}

/// Which transport the seat uses: pi speaks RPC, ACP-capable CLIs speak ACP,
/// everything else is a plain terminal seat.
pub(super) fn member_channel(member: &Member) -> &'static str {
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
pub(super) fn primary_model_label(language: UiLanguage, members: &[Member]) -> Option<String> {
    let has_model =
        |member: &Member| !member.model.trim().is_empty() || !member.cli.trim().is_empty();
    let member = members
        .iter()
        .find(|member| member.is_coordinator && has_model(member))
        .or_else(|| members.iter().find(|member| has_model(member)))?;
    let cli = member.cli.trim();
    let model = member.model.trim();
    let model_label = if model.is_empty() || model.eq_ignore_ascii_case("default") {
        language.text(Message::WorkspaceTeamsParamsDefaultModel).to_owned()
    } else {
        model.to_owned()
    };
    Some(if cli.is_empty() { model_label } else { format!("{cli} · {model_label}") })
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
        "done" | "complete" | "completed" => Message::WorkspaceTeamsMessageKindDone,
        "failed" | "error" | "blocked" => Message::WorkspaceTeamsMessageKindFailed,
        "handoff" => Message::WorkspaceTeamsMessageKindHandoff,
        "command" => Message::WorkspaceTeamsMessageKindCommand,
        other if other.starts_with("merge") => Message::WorkspaceTeamsMessageKindMerge,
        _ => Message::WorkspaceTeamsMessageKindOther,
    };
    language.text(message).to_owned()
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
        let role = member.role.trim();
        if !role.is_empty() {
            return role.to_owned();
        }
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

fn strip_internal_terms(line: &str) -> String {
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
        current.replace_range(start..cursor, "");
    }
    let mut cleaned = current.split_whitespace().collect::<Vec<_>>().join(" ");
    for pair in ["()", "（）", "[]", "【】"] {
        cleaned = cleaned.replace(pair, "");
    }
    cleaned.trim().to_owned()
}

/// Hide internal protocol field names from message bodies without touching the
/// snapshot data itself.
pub(super) fn sanitize_message_body(body: &str, language: UiLanguage) -> String {
    let lines: Vec<String> = body.lines().map(strip_internal_terms).filter(|line| !line.is_empty()).collect();
    let cleaned = lines.join("\n");
    if cleaned.trim().is_empty() && !body.trim().is_empty() {
        language.text(Message::WorkspaceTeamsMessageHidden).to_owned()
    } else {
        cleaned
    }
}
