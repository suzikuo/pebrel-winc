//! Small presentation helpers shared by the chrome and the four body views:
//! state → color, job-state buckets and timestamp shortening.

use super::ScriptAction;
use crate::teams::{Job, Run, ScriptItem};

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

/// The run the progress bar and the hero label should describe.
///
/// The hub orders jobs by priority, so a high-priority finished job can lead the
/// array forever; array order is never trusted. Runs with unfinished work win,
/// the most recently active one first, and `backlog-roadmap` never competes.
/// When every business run is finished the freshest one still describes the
/// panel; only an empty (or backlog-only) job list yields `None`.
pub(super) fn select_active_run(jobs: &[Job], _runs: &[Run]) -> Option<String> {
    let mut per_run: std::collections::BTreeMap<&str, (bool, &str)> =
        std::collections::BTreeMap::new();
    for job in jobs {
        if job.run_id.is_empty() || job.run_id == BACKLOG_RUN {
            continue;
        }
        let entry = per_run.entry(job.run_id.as_str()).or_insert((false, ""));
        if !matches!(
            job.state.as_str(),
            "done" | "completed" | "failed" | "error" | "cancelled"
        ) {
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
