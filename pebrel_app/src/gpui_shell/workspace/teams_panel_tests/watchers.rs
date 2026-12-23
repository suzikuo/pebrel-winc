//! Watcher strip tests: explicit per-team fold state (rising-edge alert,
//! manual collapse surviving polling, team-switch reset), single mount in the
//! main-chat detail drawer (removed from Overview sidebar), script state
//! mapping, seam calls, alert banner click-to-focus and the four-tab guard.

use super::*;
use gpui::{Modifiers, TestAppContext};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

fn managed_script(id: &str, name: &str, status: &str, circuit_open: bool) -> ScriptItem {
    ScriptItem {
        id: id.to_owned(),
        name: name.to_owned(),
        entry: format!("{id}.mjs"),
        mode: "daemon".to_owned(),
        status: status.to_owned(),
        circuit_open,
        enabled: true,
        trigger_count: 2,
        pid: None,
        last_error: String::new(),
    }
}

fn watcher_snapshot(items: Vec<ScriptItem>, recovery: RecoverySummary) -> TeamsSnapshot {
    let mut data = snapshot();
    data.threads = vec![crate::teams::ThreadInfo {
        id: "general".into(),
        title: "general".into(),
        kind: "team".into(),
        ..Default::default()
    }];
    data.scripts_summary = ScriptsSummary {
        total: items.len() as u32,
        running: items.iter().filter(|item| item.status == "running").count() as u32,
        circuit_open: items.iter().filter(|item| item.circuit_open).count() as u32,
        stopped: items.iter().filter(|item| item.status == "stopped").count() as u32,
        items,
    };
    data.recovery_summary = recovery;
    data
}

fn open_drawer(window: &mut VisualTestContext) {
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    click_control(window, "teams-chat-details");
    draw(window);
}

#[test]
fn watchers_fold_state_handles_default_edge_manual_collapse_and_team_switch() {
    let mut fold = format::WatchersFoldState::default();
    // Empty and healthy team: collapsed by default; toggle opens it.
    fold.sync(Some("proj"), false);
    assert!(!fold.is_expanded(false, false));
    fold.toggle(false, false);
    assert!(fold.is_expanded(false, false));

    // Team with scripts: expanded by default; manual collapse survives polling.
    fold.sync(Some("proj-scripts"), false);
    assert!(fold.is_expanded(true, false));
    fold.toggle(true, false);
    assert!(!fold.is_expanded(true, false));
    fold.sync(Some("proj-scripts"), false);
    assert!(!fold.is_expanded(true, false));

    // Alert rising edge auto-expands once; manual collapse then survives polls!
    fold.sync(Some("proj-scripts"), true);
    assert!(fold.is_expanded(true, true));
    fold.toggle(true, true);
    assert!(!fold.is_expanded(true, true));
    fold.sync(Some("proj-scripts"), true);
    assert!(!fold.is_expanded(true, true), "polling while alert stays active must not reopen");

    // Recovery clears edge; a brand-new alert edge opens once again.
    fold.sync(Some("proj-scripts"), false);
    fold.sync(Some("proj-scripts"), true);
    assert!(fold.is_expanded(true, true));

    // Switching teams resets to the new team's default.
    fold.sync(Some("other"), false);
    assert!(!fold.is_expanded(false, false));
}

#[test]
fn script_status_and_toggle_mapping_covers_every_state() {
    let running = managed_script("a", "A", "running", false);
    assert_eq!(script_state_key(&running), "running");
    assert_eq!(script_toggle_action(&running), ScriptAction::Stop);

    let backoff = managed_script("b", "B", "backoff", false);
    assert_eq!(script_state_key(&backoff), "idle");
    assert_eq!(script_toggle_action(&backoff), ScriptAction::Stop);

    let starting = managed_script("c", "C", "starting", false);
    assert_eq!(script_state_key(&starting), "idle");
    assert_eq!(script_toggle_action(&starting), ScriptAction::Start);

    let stopped = managed_script("d", "D", "stopped", false);
    assert_eq!(script_state_key(&stopped), "stopped");
    assert_eq!(script_toggle_action(&stopped), ScriptAction::Start);

    let error = managed_script("e", "E", "error", false);
    assert_eq!(script_state_key(&error), "error");
    assert_eq!(script_toggle_action(&error), ScriptAction::Start);

    let tripped = managed_script("f", "F", "stopped", true);
    assert_eq!(script_state_key(&tripped), "error");
    assert_eq!(script_toggle_action(&tripped), ScriptAction::ResetThenStart);
}

#[gpui::test]
fn watchers_are_removed_from_overview_sidebar_and_mounted_only_in_detail_drawer(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    let data = watcher_snapshot(
        vec![managed_script("rate-limit-watch", "429 watch", "running", true)],
        RecoverySummary { enabled: true, circuit_open_count: 1, ..RecoverySummary::default() },
    );
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-view-overview").is_some());
    assert!(
        window.debug_bounds("teams-watchers-section").is_none(),
        "overview sidebar must no longer mount scripts & recovery"
    );
    assert!(
        window.debug_bounds("teams-watcher-alert").is_none(),
        "overview sidebar must no longer mount watcher alert banner"
    );
    open_drawer(window);
    assert!(window.debug_bounds("teams-watchers-section").is_some());
    assert!(window.debug_bounds("teams-watcher-alert").is_some());
}

#[gpui::test]
fn watchers_section_folds_when_empty_and_opens_on_click(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let data = watcher_snapshot(Vec::new(), RecoverySummary::default());
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    open_drawer(window);
    assert!(window.debug_bounds("teams-watchers-section").is_some());
    assert!(
        window.debug_bounds("teams-watcher-recovery-row").is_none(),
        "no scripts and no alert fold the strip to its header"
    );
    assert!(window.debug_bounds("teams-watcher-alert").is_none());

    let header = window.debug_bounds("teams-watchers-header").unwrap();
    window.simulate_click(header.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-watcher-recovery-row").is_some());
    assert!(window.debug_bounds("teams-watchers-empty").is_some());
}

#[gpui::test]
fn watchers_section_opens_by_default_when_scripts_exist(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let data = watcher_snapshot(
        vec![managed_script("rate-limit-watch", "429 watch", "running", false)],
        RecoverySummary { enabled: true, ..RecoverySummary::default() },
    );
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    open_drawer(window);
    assert!(window.debug_bounds("teams-watcher-recovery-row").is_some());
    assert!(window.debug_bounds("teams-watcher-script-rate-limit-watch").is_some());
    assert!(
        window
            .debug_bounds("teams-watcher-script-toggle-rate-limit-watch")
            .is_some()
    );
    assert!(
        window
            .debug_bounds("teams-watcher-script-logs-rate-limit-watch")
            .is_none()
    );
}

#[gpui::test]
fn script_toggle_sends_stop_start_and_reset_then_start(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let data = watcher_snapshot(
        vec![
            managed_script("live", "Live", "running", false),
            managed_script("idle", "Idle", "stopped", false),
            managed_script("tripped", "Tripped", "stopped", true),
        ],
        RecoverySummary::default(),
    );
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = recorded.clone();
    panel.update(window, |panel, _| {
        panel.toggle_script_fn = Arc::new(move |project_id, script_id, action| {
            sink.lock().unwrap().push((project_id.to_owned(), script_id.to_owned(), action));
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    open_drawer(window);
    for selector in [
        "teams-watcher-script-toggle-live",
        "teams-watcher-script-toggle-idle",
        "teams-watcher-script-toggle-tripped",
    ] {
        let button = window.debug_bounds(selector).unwrap();
        window.simulate_click(button.center(), Modifiers::default());
        window.run_until_parked();
        draw(window);
    }
    assert_eq!(
        *recorded.lock().unwrap(),
        vec![
            ("proj".to_owned(), "live".to_owned(), ScriptAction::Stop),
            ("proj".to_owned(), "idle".to_owned(), ScriptAction::Start),
            ("proj".to_owned(), "tripped".to_owned(), ScriptAction::ResetThenStart),
        ]
    );
    assert!(window.debug_bounds("teams-control-notice").is_some());
}

#[gpui::test]
fn a_second_script_toggle_while_the_first_is_in_flight_is_ignored(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let data = watcher_snapshot(
        vec![managed_script("idle", "Idle", "stopped", false)],
        RecoverySummary::default(),
    );
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    panel.update(window, |panel, _| {
        panel.toggle_script_fn = Arc::new(move |_, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    panel.update(window, |panel, cx| {
        let script = managed_script("idle", "Idle", "stopped", false);
        panel.toggle_script("proj".to_owned(), script.clone(), cx);
        panel.toggle_script("proj".to_owned(), script, cx);
    });
    window.run_until_parked();
    draw(window);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        panel.read_with(window, |panel, _| panel.toggling_scripts.is_empty()),
        "the guard clears when the request settles"
    );
}

#[gpui::test]
fn watcher_alert_banner_tracks_circuits_and_survives_manual_collapse(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let alerting = watcher_snapshot(
        Vec::new(),
        RecoverySummary { enabled: true, circuit_open_count: 1, ..RecoverySummary::default() },
    );
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(alerting.clone()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    open_drawer(window);
    assert!(window.debug_bounds("teams-watcher-alert").is_some());
    assert!(window.debug_bounds("teams-watcher-recovery-row").is_some());

    // Manual collapse keeps the section closed across polls while alert stays visible.
    click_control(window, "teams-watchers-header");
    draw(window);
    assert!(window.debug_bounds("teams-watcher-recovery-row").is_none());
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(alerting));
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert!(window.debug_bounds("teams-watcher-alert").is_some());
    assert!(
        window.debug_bounds("teams-watcher-recovery-row").is_none(),
        "polling must keep manually collapsed section closed"
    );

    // Clicking the alert banner reopens the section.
    click_control(window, "teams-watcher-alert");
    draw(window);
    assert!(window.debug_bounds("teams-watcher-recovery-row").is_some());

    let script_alert = watcher_snapshot(
        vec![managed_script("tripped", "Tripped", "stopped", true)],
        RecoverySummary { enabled: true, ..RecoverySummary::default() },
    );
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(script_alert));
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert!(
        window.debug_bounds("teams-watcher-alert").is_some(),
        "a script circuit alone must raise the banner"
    );

    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(watcher_snapshot(Vec::new(), RecoverySummary::default()));
    });
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert!(window.debug_bounds("teams-watcher-alert").is_none());
}

#[gpui::test]
fn recovery_reset_and_toggle_call_their_seams(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let tripped = watcher_snapshot(
        Vec::new(),
        RecoverySummary { enabled: true, circuit_open_count: 2, ..RecoverySummary::default() },
    );
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(tripped));
    let resets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = resets.clone();
    panel.update(window, |panel, _| {
        panel.reset_recovery_fn = Arc::new(move |project_id| {
            sink.lock().unwrap().push(project_id.to_owned());
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    open_drawer(window);
    let reset = window.debug_bounds("teams-watcher-recovery-reset").expect("reset button");
    window.simulate_click(reset.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(*resets.lock().unwrap(), vec!["proj".to_owned()]);

    let healthy = watcher_snapshot(
        vec![managed_script("idle", "Idle", "stopped", false)],
        RecoverySummary { enabled: true, ..RecoverySummary::default() },
    );
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(healthy));
    let toggles = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = toggles.clone();
    panel.update(window, |panel, _| {
        panel.toggle_recovery_fn = Arc::new(move |project_id, enabled| {
            sink.lock().unwrap().push((project_id.to_owned(), enabled));
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    let toggle = window.debug_bounds("teams-watcher-recovery-toggle").expect("toggle button");
    window.simulate_click(toggle.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(*toggles.lock().unwrap(), vec![("proj".to_owned(), false)]);
}

#[gpui::test]
fn the_segment_row_stays_four_tabs(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    let segments = [
        "teams-segment-overview",
        "teams-segment-jobs",
        "teams-segment-messages",
        "teams-segment-reports",
    ];
    for id in segments {
        assert!(window.debug_bounds(id).is_some(), "{id} must stay in the segment row");
    }
    assert!(
        window.debug_bounds("teams-segment-watchers").is_none(),
        "the watchers strip must never become a fifth tab"
    );
}
