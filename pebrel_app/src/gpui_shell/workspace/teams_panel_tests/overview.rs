//! Delivery progress and the independent backlog count in the Teams overview.

use super::*;
use crate::teams::Run;

#[test]
fn counts_delivery_and_backlog_independently() {
    let runs = [
        Run { id: "backlog-roadmap".into(), title: String::new(), state: "archived".into() },
        Run { id: "archived-delivery".into(), title: String::new(), state: "archived".into() },
        Run { id: "cancelled-delivery".into(), title: String::new(), state: "cancelled".into() },
    ];
    let backlog_jobs = [
        run_job("backlog-roadmap", "queued", 10, None),
        Job { role: "backlog".into(), ..run_job("delivery", "queued", 20, None) },
        run_job("backlog-roadmap", "done", 10, None),
    ];
    let backlog_only = format::run_progress(&backlog_jobs, &runs);
    assert_eq!(backlog_only.backlog, 2);
    assert_eq!(backlog_only.total, 0);
    assert_eq!(backlog_only.queued, 0);
    assert_eq!(backlog_only.percent(), 0);
    assert_eq!(select_active_run(&backlog_jobs, &runs), None);

    let mut jobs = backlog_jobs.to_vec();
    jobs.extend(
        ["running", "assigned", "queued", "done", "review", "failed", "cancelled"]
            .map(|state| run_job("delivery", state, 10, None)),
    );
    jobs.extend([
        run_job("older-delivery", "completed", 10, None),
        run_job("archived-delivery", "queued", 10, Some("2026-12-09T06:00:00.000Z")),
        run_job("cancelled-delivery", "queued", 10, Some("2026-12-09T07:00:00.000Z")),
    ]);
    let progress = format::run_progress(&jobs, &runs);
    assert_eq!(progress.total, 7);
    assert_eq!(progress.done, 2);
    assert_eq!(progress.running, 1);
    assert_eq!(progress.assigned, 1);
    assert_eq!(progress.queued, 1);
    assert_eq!(progress.review, 1);
    assert_eq!(progress.failed, 1);
    assert_eq!(progress.backlog, 2);
    assert_eq!(progress.percent(), 29);
    assert_eq!(select_active_run(&jobs, &runs).as_deref(), Some("delivery"));
}

#[gpui::test]
fn shows_backlog_without_delivery_progress(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    data.approvals.clear();
    data.runs = vec![Run {
        id: "backlog-roadmap".into(),
        title: "Backlog".into(),
        state: "archived".into(),
    }];
    data.jobs = vec![run_job("backlog-roadmap", "queued", 50, None)];
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    assert!(window.debug_bounds("teams-backlog-count").is_some());
    assert!(window.debug_bounds("teams-run-progress-bar").is_none());
}
