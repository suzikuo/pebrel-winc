//! Small presentation helpers shared by the chrome and the four body views:
//! state → color, job-state buckets and timestamp shortening.

use super::ScriptAction;
use crate::i18n::Message;
use crate::teams::{DisbandResult, Job, Run, ScriptItem};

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
    language: crate::display::UiLanguage,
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
