//! Watcher strip tests: collapse XOR quadrants, script state mapping, seam
//! calls, alert banner and the four-tab guard. Split out of `../mod.rs` by
//! responsibility so each file stays inside the line budget.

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

#[test]
fn watchers_expansion_follows_the_four_quadrant_xor() {
    // No scripts, no alert: single-line fold, one click opens it.
    assert!(!watchers_expanded(false, false, false));
    assert!(watchers_expanded(false, false, true));
    // Any script keeps it open by default; one click folds it.
    assert!(watchers_expanded(true, false, false));
    assert!(!watchers_expanded(true, false, true));
    // An alert alone also opens it by default.
    assert!(watchers_expanded(false, true, false));
    assert!(!watchers_expanded(false, true, true));
    assert!(watchers_expanded(true, true, false));
    assert!(!watchers_expanded(true, true, true));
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

#[test]
fn watchers_deep_links_encode_the_project_and_script() {
    assert_eq!(
        super::super::views::watchers_deep_link("http://127.0.0.1:4318/", "proj 1"),
        "http://127.0.0.1:4318/#/p/proj%201?tab=watchers"
    );
    assert_eq!(
        super::super::views::script_logs_deep_link("http://127.0.0.1:4318", "proj", "rate/limit"),
        "http://127.0.0.1:4318/#/p/proj?tab=watchers&script=rate%2Flimit"
    );
}

#[gpui::test]
fn watchers_section_folds_when_empty_and_opens_on_click(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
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
            .is_some()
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
fn watcher_alert_banner_tracks_both_circuit_counts(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let alerting = watcher_snapshot(
        Vec::new(),
        RecoverySummary { enabled: true, circuit_open_count: 1, ..RecoverySummary::default() },
    );
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(alerting));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-watcher-alert").is_some());
    // An alert alone opens the strip so the reset action is one click away.
    assert!(window.debug_bounds("teams-watcher-recovery-row").is_some());

    let alerting = watcher_snapshot(
        vec![managed_script("tripped", "Tripped", "stopped", true)],
        RecoverySummary { enabled: true, ..RecoverySummary::default() },
    );
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(alerting));
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert!(
        window.debug_bounds("teams-watcher-alert").is_some(),
        "a script circuit alone must raise the banner"
    );

    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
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
