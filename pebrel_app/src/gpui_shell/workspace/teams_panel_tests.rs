//! Teams panel: injected hub snapshots, member focus events and poll lifetime.

use super::*;
use crate::teams::{
    Approval, ApprovalDecision, HubEndpoint, Job, Member, Message as TeamMessage, ProjectSummary,
};
use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn endpoint() -> HubEndpoint {
    HubEndpoint { url: "http://127.0.0.1:4318".to_owned() }
}

fn project(id: &str, root: &str) -> ProjectSummary {
    ProjectSummary {
        id: id.to_owned(),
        name: id.to_owned(),
        root: root.to_owned(),
        state: "running".to_owned(),
        members_total: 1,
        members_active: 1,
        pending_approvals: 0,
        last_activity_at: None,
        daemon: None,
    }
}

fn job(id: &str, title: &str, state: &str) -> Job {
    Job {
        id: id.to_owned(),
        title: title.to_owned(),
        state: state.to_owned(),
        run_id: "run1".to_owned(),
        role: "be".to_owned(),
        priority: 50,
        assigned_to: None,
        created_at: None,
        updated_at: None,
        assigned_at: None,
        depends_on: Vec::new(),
    }
}

fn message() -> TeamMessage {
    TeamMessage {
        id: "msg1".to_owned(),
        thread_id: "run:run1".to_owned(),
        from_id: "pm".to_owned(),
        to_id: "fe".to_owned(),
        kind: "dispatch".to_owned(),
        body: "Assigned job job1".to_owned(),
        status: "delivered".to_owned(),
        created_at: Some("2026-12-07T14:34:12.248Z".to_owned()),
    }
}

fn snapshot() -> TeamsSnapshot {
    TeamsSnapshot {
        project: Some(project("proj", "/work/orch")),
        approvals: vec![Approval {
            id: "ap1".to_owned(),
            project_id: "proj".to_owned(),
            project_name: "Orch".to_owned(),
            member_id: Some("m1".to_owned()),
            pane_id: Some(7),
            command: Some("git push".to_owned()),
            target_path: None,
            summary_zh: None,
            risk: "high".to_owned(),
            status: "pending".to_owned(),
            created_at: None,
        }],
        members: vec![Member {
            id: "m1".to_owned(),
            role: "builder".to_owned(),
            state: "running".to_owned(),
            pane_id: Some(7),
            window_id: Some(1),
            current_job_id: Some("job1".to_owned()),
            is_coordinator: false,
        }],
        jobs: vec![job("job1", "Ship it", "running")],
        recent_messages: vec![message()],
    }
}

fn offline_fetch(calls: Arc<AtomicUsize>) -> TeamsFetch {
    Arc::new(move |_, _| {
        calls.fetch_add(1, Ordering::SeqCst);
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: false,
            snapshot: Ok(TeamsSnapshot::default()),
        }
    })
}

fn online_fetch(calls: Arc<AtomicUsize>) -> TeamsFetch {
    Arc::new(move |_, _| {
        calls.fetch_add(1, Ordering::SeqCst);
        TeamsFetchResult { endpoint: Some(endpoint()), online: true, snapshot: Ok(snapshot()) }
    })
}

fn snapshot_fetch(snapshot: TeamsSnapshot) -> TeamsFetch {
    let snapshot = Arc::new(snapshot);
    Arc::new(move |_, _| TeamsFetchResult {
        endpoint: Some(endpoint()),
        online: true,
        snapshot: Ok((*snapshot).clone()),
    })
}

fn counting_fetch(snapshot: TeamsSnapshot, calls: Arc<AtomicUsize>) -> TeamsFetch {
    let snapshot = Arc::new(snapshot);
    Arc::new(move |_, _| {
        calls.fetch_add(1, Ordering::SeqCst);
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: true,
            snapshot: Ok((*snapshot).clone()),
        }
    })
}

fn offline_snapshot() -> TeamsSnapshot {
    let mut snapshot = snapshot();
    snapshot.members[0].state = "offline".to_owned();
    snapshot
}

fn open<'a>(cx: &'a mut TestAppContext) -> (Entity<TeamsPanel>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(crate::gpui_shell::config::Settings::load(pebrel_settings::ThemeName::Nord));
    });
    let mut panel = None;
    let (_, window) = cx.add_window_view(|window, cx| {
        let view = cx.new(TeamsPanel::new);
        panel = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    window.simulate_resize(size(px(1000.0), px(900.0)));
    window.run_until_parked();
    (panel.unwrap(), window)
}

fn draw(window: &mut VisualTestContext) {
    window.run_until_parked();
    window.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

#[test]
fn project_selection_uses_the_longest_root_prefix_and_never_falls_back() {
    let projects = vec![project("wide", "/work"), project("narrow", "/work/orch")];
    assert_eq!(select_project(Some(Path::new("/work/orch/src")), &projects), Some(1));
    assert_eq!(select_project(Some(Path::new("/work")), &projects), Some(0));
    assert_eq!(
        select_project(Some(Path::new("/work/other")), &projects),
        Some(0),
        "a cwd under the wide root still belongs to it"
    );
    assert_eq!(
        select_project(Some(Path::new("/srv/other")), &projects),
        None,
        "an unrelated cwd must not borrow another team"
    );
    assert_eq!(select_project(None, &projects), None);
    assert_eq!(select_project(Some(Path::new("/work/orch")), &[]), None);
}

#[test]
fn risk_colors_only_treat_high_severity_as_danger() {
    assert_eq!(risk_state("high"), "error");
    assert_eq!(risk_state("CRITICAL"), "error");
    assert_eq!(risk_state("medium"), "idle");
    assert_eq!(risk_state("low"), "running");
}

#[test]
fn job_zones_classify_every_state() {
    assert!(is_active_state("assigned"));
    assert!(is_active_state("running"));
    assert!(!is_active_state("queued"));
    assert!(!is_active_state("done"));
    assert!(is_terminal_state("done"));
    assert!(is_terminal_state("failed"));
    assert!(!is_terminal_state("queued"));
    assert!(!is_terminal_state("running"));
    assert_eq!(short_time("2026-12-07T14:34:12.248Z"), "14:34");
    assert_eq!(short_time("no-timestamp"), "no-ti");
}

#[gpui::test]
fn offline_hub_offers_spawn_hub_and_the_copy_hint(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| panel.fetch = offline_fetch(calls.clone()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-panel-content").is_some());
    assert!(window.debug_bounds("teams-empty").is_some());
    assert!(window.debug_bounds("teams-start-hub").is_some());
    assert!(window.debug_bounds("teams-copy-start").is_some());
    assert!(window.debug_bounds("teams-members-empty").is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[gpui::test]
fn member_click_emits_focus_request_and_approvals_decide_with_wire_decision(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| panel.fetch = online_fetch(calls.clone()));
    let decisions = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = decisions.clone();
    panel.update(window, |panel, _| {
        panel.decide_fn = Arc::new(move |_, project, approval, decision| {
            recorded.lock().unwrap().push((project.to_owned(), approval.to_owned(), decision));
            Ok(())
        });
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    let _subscription = window.update(|_, cx| {
        let events = events.clone();
        cx.subscribe(&panel, move |_, event: &FocusPaneRequested, _| {
            events.borrow_mut().push((event.pane_id, event.window_id));
        })
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-current-project").is_some());
    assert!(window.debug_bounds("teams-approval-ap1").is_some());
    assert!(window.debug_bounds("teams-approve-ap1").is_some());
    assert!(window.debug_bounds("teams-deny-ap1").is_some());
    assert!(window.debug_bounds("teams-member-m1").is_some());
    assert!(window.debug_bounds("teams-members-empty").is_none());
    assert!(window.debug_bounds("teams-job-job1").is_some());
    assert!(window.debug_bounds("teams-message-msg1").is_some());

    let member = window.debug_bounds("teams-member-m1").unwrap();
    window.simulate_click(member.center(), Modifiers::default());
    window.run_until_parked();
    assert_eq!(*events.borrow(), vec![(7, Some(1))]);

    let approve = window.debug_bounds("teams-approve-ap1").unwrap();
    window.simulate_click(approve.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(
        *decisions.lock().unwrap(),
        vec![("proj".to_owned(), "ap1".to_owned(), ApprovalDecision::Allow)]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2, "a successful decision refetches the snapshot");
}

#[gpui::test]
fn closing_the_tab_stops_polling_until_the_panel_is_reactivated(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| panel.fetch = online_fetch(calls.clone()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    window.executor().advance_clock(POLL_INTERVAL);
    window.run_until_parked();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "the poll timer refetches while active");

    panel.update(window, |panel, cx| panel.set_active(false, None, cx));
    window.executor().advance_clock(POLL_INTERVAL * 3);
    window.run_until_parked();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "a closed panel must not keep polling");

    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[gpui::test]
fn running_project_offers_stop_and_idle_project_offers_start(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-stop-team").is_some());
    assert!(window.debug_bounds("teams-start-team").is_none());
    assert!(window.debug_bounds("teams-refresh").is_some());
    assert!(
        window.debug_bounds("teams-open-big-screen").is_none(),
        "the big-screen entry point is gone"
    );

    let mut idle = snapshot();
    idle.project.as_mut().unwrap().state = "idle".to_owned();
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(idle));
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert!(window.debug_bounds("teams-start-team").is_some());
    assert!(window.debug_bounds("teams-stop-team").is_none());
}

#[gpui::test]
fn start_team_passes_the_active_pane_and_group_to_the_control_seam(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut idle = snapshot();
    idle.project.as_mut().unwrap().state = "idle".to_owned();
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(idle));
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = recorded.clone();
    panel.update(window, |panel, _| {
        panel.start_fn = Arc::new(move |_, project_id, options| {
            sink.lock().unwrap().push((
                project_id.to_owned(),
                options.coordinator_pane_id,
                options.group.clone(),
                options.spawn_coordinator,
            ));
            Ok(())
        });
    });
    panel.update(window, |panel, cx| {
        panel.set_context(Some(42), Some("Team A".to_owned()));
        panel.set_active(true, None, cx);
    });
    draw(window);
    let start = window.debug_bounds("teams-start-team").unwrap();
    window.simulate_click(start.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(
        *recorded.lock().unwrap(),
        vec![("proj".to_owned(), Some(42), Some("Team A".to_owned()), false)]
    );
    assert!(window.debug_bounds("teams-control-notice").is_some());
}

#[gpui::test]
fn offline_member_shows_the_red_offline_label(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(offline_snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-member-m1").is_some());
    assert!(window.debug_bounds("teams-member-offline-m1").is_some());
}

#[gpui::test]
fn online_member_renders_no_restart_button(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-member-m1").is_some());
    assert!(window.debug_bounds("teams-member-offline-m1").is_none());
    assert!(
        window.debug_bounds("teams-restart-member-m1").is_none(),
        "only offline members can be restarted"
    );
}

#[gpui::test]
fn offline_member_restart_calls_the_seam_with_both_ids_and_refetches(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| {
        panel.fetch = counting_fetch(offline_snapshot(), calls.clone())
    });
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = recorded.clone();
    panel.update(window, |panel, _| {
        panel.restart_member_fn = Arc::new(move |project_id, member_id| {
            sink.lock().unwrap().push((project_id.to_owned(), member_id.to_owned()));
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-member-offline-m1").is_some());
    let restart = window.debug_bounds("teams-restart-member-m1").expect("restart button");
    window.simulate_click(restart.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(*recorded.lock().unwrap(), vec![("proj".to_owned(), "m1".to_owned())]);
    assert_eq!(calls.load(Ordering::SeqCst), 2, "a restart refetches the snapshot");
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert!(window.debug_bounds("teams-restart-error").is_none());
}

#[gpui::test]
fn a_second_restart_while_the_first_is_in_flight_is_ignored(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(offline_snapshot()));
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    panel.update(window, |panel, _| {
        panel.restart_member_fn = Arc::new(move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    // Two clicks inside one update: the background task cannot finish between
    // them, so the second call must hit the in-flight guard.
    panel.update(window, |panel, cx| {
        panel.restart_member("proj".to_owned(), "m1".to_owned(), cx);
        panel.restart_member("proj".to_owned(), "m1".to_owned(), cx);
    });
    window.run_until_parked();
    draw(window);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        window.debug_bounds("teams-restart-member-m1").is_some(),
        "the guard clears on success"
    );
}

#[gpui::test]
fn failed_restart_shows_the_restart_failed_notice(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(offline_snapshot()));
    panel.update(window, |panel, _| {
        panel.restart_member_fn = Arc::new(|_, _| Err("member is online".to_owned()));
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    let restart = window.debug_bounds("teams-restart-member-m1").expect("restart button");
    window.simulate_click(restart.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-restart-error").is_some());
    assert!(window.debug_bounds("teams-control-notice").is_none());
}

#[gpui::test]
fn approvals_are_limited_to_the_current_team(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut two_teams = snapshot();
    two_teams.approvals.push(Approval {
        id: "ap2".to_owned(),
        project_id: "other".to_owned(),
        project_name: "Other".to_owned(),
        ..two_teams.approvals[0].clone()
    });
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(two_teams));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-approval-ap1").is_some());
    assert!(
        window.debug_bounds("teams-approval-ap2").is_none(),
        "another team's approval must never render in this panel"
    );
}

#[gpui::test]
fn unbound_cwd_shows_the_empty_state_instead_of_a_team(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(TeamsSnapshot::default()));
    panel.update(window, |panel, cx| {
        panel.set_active(true, Some(PathBuf::from("/work/elsewhere")), cx)
    });
    draw(window);
    assert!(window.debug_bounds("teams-panel-content").is_some());
    assert!(window.debug_bounds("teams-empty").is_some());
    assert!(
        window.debug_bounds("teams-members-empty").is_none(),
        "the unbound state replaces the member list entirely"
    );
    assert!(
        window.debug_bounds("teams-current-project").is_none(),
        "no project may be presented for an unbound cwd"
    );
    assert!(window.debug_bounds("teams-toolbar").is_none());
}

#[gpui::test]
fn history_zone_is_collapsed_until_the_toggle_is_clicked(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut snapshot = snapshot();
    snapshot.jobs.push(job("done1", "Finished job", "done"));
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-zone-history-header").is_some());
    assert!(window.debug_bounds("teams-job-done1").is_none());

    let toggle = window.debug_bounds("teams-history-toggle").unwrap();
    window.simulate_click(toggle.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-job-done1").is_some());
}

#[gpui::test]
fn cwd_changes_resolve_the_hub_project_only_once(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let resolves = Arc::new(AtomicUsize::new(0));
    let counter = resolves.clone();
    panel.update(window, |panel, _| {
        panel.fetch = Arc::new(move |_cwd, resolve| {
            if resolve {
                counter.fetch_add(1, Ordering::SeqCst);
            }
            TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Ok(TeamsSnapshot::default()),
            }
        });
    });
    panel.update(window, |panel, cx| {
        panel.set_active(true, Some(PathBuf::from("/work/orch")), cx)
    });
    draw(window);
    assert_eq!(resolves.load(Ordering::SeqCst), 1);
    window.executor().advance_clock(POLL_INTERVAL * 2);
    window.run_until_parked();
    assert_eq!(
        resolves.load(Ordering::SeqCst),
        1,
        "polling the same cwd must not re-resolve every tick"
    );
    panel.update(window, |panel, cx| {
        panel.set_active(true, Some(PathBuf::from("/work/other")), cx)
    });
    window.run_until_parked();
    assert_eq!(
        resolves.load(Ordering::SeqCst),
        2,
        "a cwd change resolves the new directory once"
    );
}
