//! Teams panel: injected hub snapshots, member focus events and poll lifetime.

use super::*;
use crate::teams::{
    Approval, ApprovalDecision, HubEndpoint, Job, Member, Message as TeamMessage, ProjectMatch,
    ProjectSummary, ReportFile, ReportRun,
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
        bus: format!("{root}/.agent-bus"),
        state: "running".to_owned(),
        members_total: 1,
        members_active: 1,
        members_online: 1,
        ..ProjectSummary::default()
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
        ..Job::default()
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
    Arc::new(move |_query: TeamsFetchQuery| {
        calls.fetch_add(1, Ordering::SeqCst);
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: false,
            snapshot: Ok(TeamsSnapshot::default()),
            matches: Vec::new(),
        }
    })
}

fn online_fetch(calls: Arc<AtomicUsize>) -> TeamsFetch {
    Arc::new(move |_query: TeamsFetchQuery| {
        calls.fetch_add(1, Ordering::SeqCst);
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: true,
            snapshot: Ok(snapshot()),
            matches: Vec::new(),
        }
    })
}

fn snapshot_fetch(snapshot: TeamsSnapshot) -> TeamsFetch {
    let snapshot = Arc::new(snapshot);
    Arc::new(move |_query: TeamsFetchQuery| TeamsFetchResult {
        endpoint: Some(endpoint()),
        online: true,
        snapshot: Ok((*snapshot).clone()),
        matches: Vec::new(),
    })
}

fn counting_fetch(snapshot: TeamsSnapshot, calls: Arc<AtomicUsize>) -> TeamsFetch {
    let snapshot = Arc::new(snapshot);
    Arc::new(move |_query: TeamsFetchQuery| {
        calls.fetch_add(1, Ordering::SeqCst);
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: true,
            snapshot: Ok((*snapshot).clone()),
            matches: Vec::new(),
        }
    })
}

fn matched(project_id: &str, name: &str, root: &str) -> ProjectMatch {
    ProjectMatch {
        project_id: project_id.to_owned(),
        name: name.to_owned(),
        root: root.to_owned(),
        matched_root: Some(root.to_owned()),
    }
}

/// Snapshot for one repo; the fetcher below picks it by `project_id` (or the
/// first match when no capsule was selected) so tests observe the real flow.
fn project_snapshot(project_id: &str, root: &str) -> TeamsSnapshot {
    let mut value = TeamsSnapshot::default();
    value.project = Some(project(project_id, root));
    value
}

fn capsule_fetch(
    matches: Vec<ProjectMatch>,
    calls: Arc<std::sync::Mutex<Vec<TeamsFetchQuery>>>,
) -> TeamsFetch {
    let matches = Arc::new(matches);
    Arc::new(move |query: TeamsFetchQuery| {
        let target = query
            .project_id
            .clone()
            .or_else(|| matches.first().map(|matched| matched.project_id.clone()));
        let snapshot = target
            .and_then(|id| matches.iter().find(|matched| matched.project_id == id))
            .map(|matched| project_snapshot(&matched.project_id, &matched.root))
            .unwrap_or_default();
        calls.lock().unwrap().push(query);
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: true,
            snapshot: Ok(snapshot),
            matches: (*matches).clone(),
        }
    })
}

fn reports_seam(runs: Vec<ReportRun>, calls: Arc<AtomicUsize>) -> TeamsReports {
    Arc::new(move |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(runs.clone())
    })
}

fn report_file(name: &str, path: &str) -> ReportFile {
    ReportFile {
        name: name.to_owned(),
        size: 2048,
        mtime: Some("2026-12-07T14:34:12.248Z".to_owned()),
        path: path.to_owned(),
    }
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
fn offline_hub_offers_start_hub_and_the_copy_hint(cx: &mut TestAppContext) {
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
fn start_hub_emits_an_open_tab_request_instead_of_spawning(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = offline_fetch(Arc::new(AtomicUsize::new(0))));
    let requests = Rc::new(RefCell::new(0));
    let sink = requests.clone();
    let _subscription = window.update(|_, cx| {
        cx.subscribe(&panel, move |_, _: &OpenHubTabRequested, _| {
            *sink.borrow_mut() += 1;
        })
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    let button = window.debug_bounds("teams-start-hub").expect("start hub button");
    window.simulate_click(button.center(), Modifiers::default());
    window.run_until_parked();
    assert_eq!(*requests.borrow(), 1, "the click must request a workspace tab");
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
    assert!(window.debug_bounds("teams-job-job1").is_none());
    assert!(window.debug_bounds("teams-message-msg1").is_none());

    let jobs = window.debug_bounds("teams-segment-jobs").unwrap();
    window.simulate_click(jobs.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-job-job1").is_some());
    let messages = window.debug_bounds("teams-segment-messages").unwrap();
    window.simulate_click(messages.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-message-msg1").is_some());
    let overview = window.debug_bounds("teams-segment-overview").unwrap();
    window.simulate_click(overview.center(), Modifiers::default());
    draw(window);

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
    let jobs = window.debug_bounds("teams-segment-jobs").unwrap();
    window.simulate_click(jobs.center(), Modifiers::default());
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
        panel.fetch = Arc::new(move |query: TeamsFetchQuery| {
            if query.resolve {
                counter.fetch_add(1, Ordering::SeqCst);
            }
            TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Ok(TeamsSnapshot::default()),
                matches: Vec::new(),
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

#[gpui::test]
fn segments_switch_between_four_views(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, _| {
        panel.reports_fn = reports_seam(Vec::new(), Arc::new(AtomicUsize::new(0)))
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-view-overview").is_some());
    assert!(window.debug_bounds("teams-view-jobs").is_none());
    for (button, view) in [
        ("teams-segment-jobs", "teams-view-jobs"),
        ("teams-segment-messages", "teams-view-messages"),
        ("teams-segment-reports", "teams-view-reports"),
        ("teams-segment-overview", "teams-view-overview"),
    ] {
        let target = window.debug_bounds(button).unwrap();
        window.simulate_click(target.center(), Modifiers::default());
        draw(window);
        assert!(window.debug_bounds(view).is_some(), "{view} must render for {button}");
    }
}

#[gpui::test]
fn reports_segment_fetches_on_open_and_opens_the_local_path(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| {
        panel.reports_fn = reports_seam(Vec::new(), calls.clone())
    });
    let paths = Rc::new(RefCell::new(Vec::new()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    let sink = paths.clone();
    let _subscription = window.update(|_, cx| {
        cx.subscribe(&panel, move |_, event: &OpenDocumentRequested, _| {
            sink.borrow_mut().push(event.path.clone());
        })
    });
    draw(window);
    let reports = window.debug_bounds("teams-segment-reports").unwrap();
    window.simulate_click(reports.center(), Modifiers::default());
    draw(window);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "opening the segment fetches reports");
    assert!(window.debug_bounds("teams-reports-empty").is_some());

    let runs = vec![ReportRun {
        run_id: "run1".to_owned(),
        reports: vec![report_file("fe.md", "/bus/runs/run1/fe.md")],
    }];
    let next_calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| {
        panel.reports_fn = reports_seam(runs, next_calls.clone())
    });
    let refresh = window.debug_bounds("teams-reports-refresh").unwrap();
    window.simulate_click(refresh.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-report-0-0").is_some());
    let open = window.debug_bounds("teams-report-open-0-0").unwrap();
    window.simulate_click(open.center(), Modifiers::default());
    window.run_until_parked();
    assert_eq!(*paths.borrow(), vec![PathBuf::from("/bus/runs/run1/fe.md")]);
}

#[gpui::test]
fn expanded_job_detail_opens_brief_and_report_paths(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    data.jobs[0].summary = "Implement the panel".to_owned();
    data.jobs[0].brief_path = Some("/bus/brief.md".to_owned());
    data.jobs[0].report_path = Some("/bus/report.md".to_owned());
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    let paths = Rc::new(RefCell::new(Vec::new()));
    let sink = paths.clone();
    let _subscription = window.update(|_, cx| {
        cx.subscribe(&panel, move |_, event: &OpenDocumentRequested, _| {
            sink.borrow_mut().push(event.path.clone());
        })
    });
    draw(window);
    let jobs = window.debug_bounds("teams-segment-jobs").unwrap();
    window.simulate_click(jobs.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-job-detail-job1").is_none());

    let row = window.debug_bounds("teams-job-job1").unwrap();
    window.simulate_click(row.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-job-detail-job1").is_some());
    let brief = window.debug_bounds("teams-open-brief-job1").unwrap();
    window.simulate_click(brief.center(), Modifiers::default());
    window.run_until_parked();
    let report = window.debug_bounds("teams-open-report-job1").unwrap();
    window.simulate_click(report.center(), Modifiers::default());
    window.run_until_parked();
    assert_eq!(
        *paths.borrow(),
        vec![PathBuf::from("/bus/brief.md"), PathBuf::from("/bus/report.md")]
    );
}

#[gpui::test]
fn team_json_buttons_emit_the_bus_path_and_disable_without_one(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    let paths = Rc::new(RefCell::new(Vec::new()));
    let sink = paths.clone();
    let _subscription = window.update(|_, cx| {
        cx.subscribe(&panel, move |_, event: &OpenDocumentRequested, _| {
            sink.borrow_mut().push(event.path.clone());
        })
    });
    draw(window);
    let expected = Path::new("/work/orch/.agent-bus").join("team.json");
    let open = window.debug_bounds("teams-open-team-json").unwrap();
    window.simulate_click(open.center(), Modifiers::default());
    window.run_until_parked();
    let edit = window.debug_bounds("teams-edit-team-json").unwrap();
    window.simulate_click(edit.center(), Modifiers::default());
    window.run_until_parked();
    assert_eq!(*paths.borrow(), vec![expected.clone(), expected]);
    assert!(window.debug_bounds("teams-team-json-hint").is_none());

    let mut unbound = snapshot();
    unbound.project.as_mut().unwrap().bus.clear();
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(unbound));
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert!(window.debug_bounds("teams-team-json-hint").is_some());
    assert!(window.debug_bounds("teams-edit-team-json").is_none());
}

#[gpui::test]
fn double_match_renders_capsules_with_the_longest_prefix_selected(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let matches = vec![
        matched("narrow", "Narrow", "/work/orch"),
        matched("wide", "Wide", "/work"),
    ];
    panel.update(window, |panel, _| panel.fetch = capsule_fetch(matches, calls.clone()));
    panel.update(window, |panel, cx| {
        panel.set_active(true, Some(PathBuf::from("/work/orch/src")), cx)
    });
    draw(window);

    assert!(window.debug_bounds("teams-project-capsules").is_some());
    assert!(window.debug_bounds("teams-project-capsule-narrow").is_some());
    assert!(window.debug_bounds("teams-project-capsule-wide").is_some());
    assert!(window.debug_bounds("teams-multi-repo-hint").is_some());
    let (selected, shown) = panel.read_with(window, |panel, _| {
        let shown = panel.data.project.as_ref().map(|project| project.id.clone());
        (panel.selected_project.clone(), shown)
    });
    assert_eq!(
        selected.as_deref(),
        Some("narrow"),
        "the hub orders matches longest-prefix first and that one is selected"
    );
    assert_eq!(shown.as_deref(), Some("narrow"));
}

#[gpui::test]
fn clicking_another_capsule_fetches_that_snapshot_without_resolving(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let matches = vec![
        matched("narrow", "Narrow", "/work/orch"),
        matched("wide", "Wide", "/work"),
    ];
    panel.update(window, |panel, _| panel.fetch = capsule_fetch(matches, calls.clone()));
    panel.update(window, |panel, cx| {
        panel.set_active(true, Some(PathBuf::from("/work/orch/src")), cx)
    });
    draw(window);
    assert_eq!(calls.lock().unwrap().len(), 1, "opening the picker fetches once");

    let wide = window.debug_bounds("teams-project-capsule-wide").expect("second capsule");
    window.simulate_click(wide.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);

    let recorded = calls.lock().unwrap();
    assert_eq!(recorded.len(), 2, "the click fetches exactly one more snapshot");
    assert_eq!(recorded[1].project_id.as_deref(), Some("wide"));
    assert!(!recorded[1].resolve, "switching capsules must not re-resolve the cwd");
    drop(recorded);
    let shown =
        panel.read_with(window, |panel, _| panel.data.project.as_ref().map(|p| p.id.clone()));
    assert_eq!(shown.as_deref(), Some("wide"));
    assert!(window.debug_bounds("teams-project-capsule-wide").is_some());
    assert!(window.debug_bounds("teams-control-error").is_none());
}

#[gpui::test]
fn a_single_match_renders_no_capsule_row(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let matches = vec![matched("only", "Only", "/work/orch")];
    panel.update(window, |panel, _| panel.fetch = capsule_fetch(matches, calls.clone()));
    panel.update(window, |panel, cx| {
        panel.set_active(true, Some(PathBuf::from("/work/orch")), cx)
    });
    draw(window);

    assert!(window.debug_bounds("teams-project-capsule-only").is_none());
    assert!(window.debug_bounds("teams-project-capsules").is_none());
    assert!(window.debug_bounds("teams-multi-repo-hint").is_none());
    let shown =
        panel.read_with(window, |panel, _| panel.data.project.as_ref().map(|p| p.id.clone()));
    assert_eq!(shown.as_deref(), Some("only"), "the single match still binds the panel");
}
