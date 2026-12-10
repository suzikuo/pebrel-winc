//! Teams panel: injected hub snapshots, member focus events and poll lifetime.

mod rpc_stream;

use super::*;
use crate::teams::{
    Approval, ApprovalDecision, DisbandPaneError, DisbandResult, HubEndpoint, Job, Member,
    Message as TeamMessage, ProjectMatch, ProjectSummary, ReportFile, ReportRun,
};
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, size};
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
            is_approver: false,
            on_leave: false,
            rpc: false,
            ..Member::default()
        }],
        jobs: vec![job("job1", "Ship it", "running")],
        runs: Vec::new(),
        recent_messages: vec![message()],
        recovery_summary: Default::default(),
        scripts_summary: Default::default(),
        approval_config: Default::default(),
        source: "daemon".to_owned(),
        daemon_offline: false,
        daemon_status: "online".to_owned(),
        degraded: false,
        degradation: Vec::new(),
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

type DisbandCall = (String, bool, Option<i64>);

fn disband_seam(
    result: DisbandResult,
    calls: Arc<std::sync::Mutex<Vec<DisbandCall>>>,
) -> TeamsDisband {
    Arc::new(move |_endpoint, project_id, options| {
        calls.lock().unwrap().push((
            project_id.to_owned(),
            options.delete_bus,
            options.origin_pane_id,
        ));
        Ok(result.clone())
    })
}

fn disbanded_ok(project_id: &str) -> DisbandResult {
    DisbandResult {
        ok: true,
        project_id: project_id.to_owned(),
        disbanded: true,
        ..DisbandResult::default()
    }
}

/// Opens the overflow menu and clicks the dangerous disband item.
fn open_disband_dialog(window: &mut VisualTestContext) {
    let more = window.debug_bounds("teams-more-menu").expect("overflow menu");
    window.simulate_click(more.center(), Modifiers::default());
    draw(window);
    let item = window.debug_bounds("teams-disband-menu").expect("disband menu item");
    window.simulate_click(item.center(), Modifiers::default());
    draw(window);
}

fn type_disband_id(window: &mut VisualTestContext, text: &str) {
    let input = window.debug_bounds("teams-disband-input").expect("confirm input");
    window.simulate_click(input.center(), Modifiers::default());
    window.simulate_input(text);
    draw(window);
}

fn report_file(name: &str, path: &str) -> ReportFile {
    ReportFile {
        name: name.to_owned(),
        size: 2048,
        mtime: Some("2026-12-07T14:34:12.248Z".to_owned()),
        path: path.to_owned(),
        host_path: None,
    }
}

fn offline_snapshot() -> TeamsSnapshot {
    let mut snapshot = snapshot();
    snapshot.members[0].state = "offline".to_owned();
    snapshot
}

/// The real workspace mounts the dialog layer above the panel; the test root
/// mirrors that so modals opened from the panel render and record their bounds.
struct PanelRoot {
    panel: Entity<TeamsPanel>,
}

impl Render for PanelRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(self.panel.clone())
            .children(Root::render_dialog_layer(window, cx))
    }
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
        let probe = cx.new(|_| PanelRoot { panel: view });
        gpui_component::Root::new(probe, window, cx)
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
    let select = fetch::select_project;
    assert_eq!(select(Some(Path::new("/work/orch/src")), &projects), Some(1));
    assert_eq!(select(Some(Path::new("/work")), &projects), Some(0));
    assert_eq!(
        select(Some(Path::new("/work/other")), &projects),
        Some(0),
        "a cwd under the wide root still belongs to it"
    );
    assert_eq!(
        select(Some(Path::new("/srv/other")), &projects),
        None,
        "an unrelated cwd must not borrow another team"
    );
    assert_eq!(select(None, &projects), None);
    assert_eq!(select(Some(Path::new("/work/orch")), &[]), None);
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

fn run_job(run_id: &str, state: &str, priority: i64, updated_at: Option<&str>) -> Job {
    Job {
        id: format!("{run_id}-{state}-{priority}"),
        run_id: run_id.to_owned(),
        state: state.to_owned(),
        priority,
        updated_at: updated_at.map(str::to_owned),
        ..Job::default()
    }
}

#[test]
fn active_run_ignores_priority_order_and_prefers_unfinished_work() {
    // P90 finished job leads the array exactly like the hub's priority sort.
    let jobs = vec![
        run_job("20261208-pebrel-local-pkg", "done", 90, Some("2026-12-08T05:48:21.000Z")),
        run_job("20261208-preview-polish", "queued", 10, Some("2026-12-08T06:29:23.000Z")),
    ];
    assert_eq!(select_active_run(&jobs, &[]).as_deref(), Some("20261208-preview-polish"));

    // Among runs with unfinished work the most recently touched one wins.
    let jobs = vec![
        run_job("run-old", "queued", 90, Some("2026-12-08T04:00:00.000Z")),
        run_job("run-new", "running", 10, Some("2026-12-08T06:00:00.000Z")),
    ];
    assert_eq!(select_active_run(&jobs, &[]).as_deref(), Some("run-new"));

    // Review still counts as unfinished even though the Jobs view treats it as
    // a settled card.
    let jobs = vec![
        run_job("run-done", "done", 90, Some("2026-12-08T06:00:00.000Z")),
        run_job("run-review", "review", 10, Some("2026-12-08T05:00:00.000Z")),
    ];
    assert_eq!(select_active_run(&jobs, &[]).as_deref(), Some("run-review"));
}

#[test]
fn active_run_never_picks_the_backlog() {
    let jobs = vec![
        run_job("backlog-roadmap", "queued", 90, Some("2026-12-08T06:59:00.000Z")),
        run_job("20261208-preview-polish", "queued", 10, Some("2026-12-08T06:00:00.000Z")),
    ];
    assert_eq!(select_active_run(&jobs, &[]).as_deref(), Some("20261208-preview-polish"));

    let only_backlog = vec![run_job("backlog-roadmap", "queued", 90, None)];
    assert_eq!(select_active_run(&only_backlog, &[]), None);
}

#[test]
fn active_run_falls_back_to_the_freshest_finished_run() {
    let jobs = vec![
        run_job("run-a", "done", 90, Some("2026-12-08T05:00:00.000Z")),
        run_job("run-b", "completed", 10, Some("2026-12-08T06:00:00.000Z")),
    ];
    assert_eq!(select_active_run(&jobs, &[]).as_deref(), Some("run-b"));

    // Equal (or missing) activity resolves to the higher run id: run ids carry
    // a date prefix, so this is still the newer run.
    let tied = vec![run_job("run-a", "done", 90, None), run_job("run-b", "done", 10, None)];
    assert_eq!(select_active_run(&tied, &[]).as_deref(), Some("run-b"));
    assert_eq!(select_active_run(&[], &[]), None);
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
    assert!(window.debug_bounds("teams-member-menu-button-m1").is_some());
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
    open_member_menu(window, "teams-member-m1");
    let restart = window.debug_bounds("teams-restart-member-m1").expect("restart item");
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
        panel.read_with(window, |panel, _| panel.restarting.is_empty()),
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
    open_member_menu(window, "teams-member-m1");
    let restart = window.debug_bounds("teams-restart-member-m1").expect("restart item");
    window.simulate_click(restart.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-restart-error").is_some());
    assert!(window.debug_bounds("teams-control-notice").is_none());
}

#[gpui::test]
fn member_rows_use_the_role_as_title_and_keep_the_id_below(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    data.approvals.clear();
    data.members = vec![
        member_with_role("fe1", "前端工程师", "idle", false, Some(3)),
        member_with_role("be1", "", "idle", false, Some(4)),
    ];
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-member-role-fe1").is_some());
    assert!(window.debug_bounds("teams-member-id-fe1").is_some());
    assert!(
        window.debug_bounds("teams-member-role-be1").is_some(),
        "an empty role falls back to the id as the row title"
    );
    assert!(window.debug_bounds("teams-member-id-be1").is_some());
}

#[gpui::test]
fn right_click_opens_the_member_menu_for_online_members(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let _subscription = window.update(|_, cx| {
        cx.subscribe(&panel, move |_, event: &FocusPaneRequested, _| {
            sink.borrow_mut().push((event.pane_id, event.window_id));
        })
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    open_member_menu(window, "teams-member-m1");
    assert!(window.debug_bounds("teams-member-menu").is_some());
    assert!(window.debug_bounds("teams-member-menu-focus-m1").is_some());
    assert!(
        window.debug_bounds("teams-restart-member-m1").is_none(),
        "online members are not restarted from the menu"
    );
    assert!(
        window.debug_bounds("teams-member-menu-bind-m1").is_some(),
        "any member can be rebound to the current pane"
    );
    assert!(
        window.debug_bounds("teams-member-menu-bind-specified-m1").is_some(),
        "any member can be rebound to a typed pane"
    );
    assert!(events.borrow().is_empty(), "opening the menu must not focus the pane");

    let focus = window.debug_bounds("teams-member-menu-focus-m1").unwrap();
    window.simulate_click(focus.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(*events.borrow(), vec![(7, Some(1))]);
    assert!(
        window.debug_bounds("teams-member-menu").is_none(),
        "acting closes the menu"
    );
}

#[gpui::test]
fn hover_button_opens_the_same_menu_without_focusing_the_row(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let _subscription = window.update(|_, cx| {
        cx.subscribe(&panel, move |_, event: &FocusPaneRequested, _| {
            sink.borrow_mut().push(event.pane_id);
        })
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    let button = window.debug_bounds("teams-member-menu-button-m1").expect("hover ⋯");
    window.simulate_click(button.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-member-menu-focus-m1").is_some());
    assert!(events.borrow().is_empty(), "the ⋯ must not double as row focus");
}

#[gpui::test]
fn restart_item_is_disabled_while_a_restart_is_in_flight(cx: &mut TestAppContext) {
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
    panel.update(window, |panel, _| {
        panel.restarting.insert("m1".to_owned());
    });
    draw(window);
    open_member_menu(window, "teams-member-m1");
    let item = window.debug_bounds("teams-restart-member-m1").expect("restart item");
    window.simulate_click(item.center(), Modifiers::default());
    window.run_until_parked();
    assert_eq!(calls.load(Ordering::SeqCst), 0, "a disabled item must not restart");
}

/// Three seats at once: only the plain worker is stoppable; the coordinator
/// and the daemon-owned approver stay untouched.
fn stop_menu_snapshot() -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.members = vec![
        member_with_role("dev", "研发", "running", false, Some(5)),
        member_with_role("lead", "CEO", "running", true, Some(1)),
        member_with_role("approver", "审批员", "running", false, Some(6)),
    ];
    data
}

fn close_member_menu(panel: &Entity<TeamsPanel>, window: &mut VisualTestContext) {
    panel.update(window, |panel, cx| {
        panel.member_menu = None;
        cx.notify();
    });
    draw(window);
}

#[gpui::test]
fn stop_item_shows_for_workers_only(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(stop_menu_snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    open_member_menu(window, "teams-member-dev");
    assert!(
        window.debug_bounds("teams-member-menu-stop-dev").is_some(),
        "a plain worker can be stopped from the menu"
    );
    close_member_menu(&panel, window);

    open_member_menu(window, "teams-member-lead");
    assert!(
        window.debug_bounds("teams-member-menu-stop-lead").is_none(),
        "the coordinator is protected by design"
    );
    close_member_menu(&panel, window);

    open_member_menu(window, "teams-member-approver");
    assert!(
        window.debug_bounds("teams-member-menu-stop-approver").is_none(),
        "the approver's ConPTY tab is daemon-owned"
    );
}

#[gpui::test]
fn stop_asks_for_confirmation_and_confirm_calls_the_seam_once(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| {
        panel.fetch = counting_fetch(stop_menu_snapshot(), calls.clone());
    });
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = recorded.clone();
    panel.update(window, |panel, _| {
        panel.stop_member_fn = Arc::new(move |project_id, member_id| {
            sink.lock().unwrap().push((project_id.to_owned(), member_id.to_owned()));
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    open_member_menu(window, "teams-member-dev");
    let item = window.debug_bounds("teams-member-menu-stop-dev").expect("stop item");
    window.simulate_click(item.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-member-stop-dialog").is_some());
    assert!(window.debug_bounds("teams-member-stop-confirm").is_some());
    assert!(window.debug_bounds("teams-member-stop-cancel").is_some());
    assert!(recorded.lock().unwrap().is_empty(), "the menu must not stop on its own");

    let confirm = window.debug_bounds("teams-member-stop-confirm").unwrap();
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(*recorded.lock().unwrap(), vec![("proj".to_owned(), "dev".to_owned())]);
    assert_eq!(calls.load(Ordering::SeqCst), 2, "a stop refetches the snapshot");
    assert!(window.debug_bounds("teams-member-stop-confirm").is_none(), "confirm closes the modal");
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert!(window.debug_bounds("teams-stop-member-error").is_none());
}

#[gpui::test]
fn cancelling_the_stop_dialog_sends_nothing(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(stop_menu_snapshot());
        panel.stop_member_fn = Arc::new(move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    open_member_menu(window, "teams-member-dev");
    let item = window.debug_bounds("teams-member-menu-stop-dev").expect("stop item");
    window.simulate_click(item.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    let cancel = window.debug_bounds("teams-member-stop-cancel").expect("cancel button");
    window.simulate_click(cancel.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(window.debug_bounds("teams-member-stop-confirm").is_none(), "cancel closes the modal");
    assert!(window.debug_bounds("teams-control-notice").is_none());
}

#[gpui::test]
fn failed_stop_shows_the_stop_failed_notice(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(stop_menu_snapshot());
        panel.stop_member_fn =
            Arc::new(|_, _| Err("coordinator_protected".to_owned()));
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    open_member_menu(window, "teams-member-dev");
    let item = window.debug_bounds("teams-member-menu-stop-dev").expect("stop item");
    window.simulate_click(item.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    let confirm = window.debug_bounds("teams-member-stop-confirm").unwrap();
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-stop-member-error").is_some());
    assert!(window.debug_bounds("teams-control-notice").is_none());
}

#[gpui::test]
fn a_second_stop_while_the_first_is_in_flight_is_ignored(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(stop_menu_snapshot()));
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    panel.update(window, |panel, _| {
        panel.stop_member_fn = Arc::new(move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    panel.update(window, |panel, cx| {
        panel.stop_member("proj".to_owned(), "dev".to_owned(), cx);
        panel.stop_member("proj".to_owned(), "dev".to_owned(), cx);
    });
    window.run_until_parked();
    draw(window);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        panel.read_with(window, |panel, _| panel.stopping.is_empty()),
        "the guard clears on success"
    );
}

/// Two offline seats: both can bind or restart; only the coordinator skips restart.
fn coordinator_offline_snapshot() -> TeamsSnapshot {
    let mut data = snapshot();
    data.members = vec![
        member("lead", "offline", true, None),
        member("dev", "offline", false, None),
    ];
    data
}

#[gpui::test]
fn offline_coordinator_menu_binds_instead_of_restart(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(coordinator_offline_snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(
        window.debug_bounds("teams-bind-member-lead").is_none(),
        "row-end buttons gave way to the context menu"
    );

    open_member_menu(window, "teams-member-lead");
    assert!(
        window.debug_bounds("teams-member-menu-bind-lead").is_some(),
        "an offline coordinator is rebound to a pane"
    );
    assert!(
        window.debug_bounds("teams-bind-member-lead").is_some(),
        "the pre-menu bind selector still resolves inside the item"
    );
    assert!(
        window.debug_bounds("teams-restart-member-lead").is_none(),
        "rebinding must not go through the restart (new Tab) path"
    );

    panel.update(window, |panel, cx| {
        panel.member_menu = None;
        cx.notify();
    });
    draw(window);
    open_member_menu(window, "teams-member-dev");
    assert!(
        window.debug_bounds("teams-restart-member-dev").is_some(),
        "workers still restart normally"
    );
    assert!(
        window.debug_bounds("teams-member-menu-bind-dev").is_some(),
        "plain members bind too, not just the coordinator"
    );
    assert!(
        window.debug_bounds("teams-member-menu-bind-specified-dev").is_some(),
        "plain members can pick an explicit pane"
    );
}

#[gpui::test]
fn binding_the_coordinator_uses_the_active_pane_and_refetches(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| {
        panel.fetch = counting_fetch(coordinator_offline_snapshot(), calls.clone());
    });
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = recorded.clone();
    panel.update(window, |panel, _| {
        panel.bind_member_fn = Arc::new(move |project_id, member_id, pane_id, window_id| {
            sink.lock().unwrap().push((
                project_id.to_owned(),
                member_id.to_owned(),
                pane_id,
                window_id,
            ));
            Ok(())
        });
    });
    panel.update(window, |panel, cx| {
        panel.set_context(Some(77), None);
        panel.set_active(true, None, cx);
    });
    draw(window);
    open_member_menu(window, "teams-member-lead");
    let bind = window.debug_bounds("teams-member-menu-bind-lead").expect("bind item");
    window.simulate_click(bind.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(
        *recorded.lock().unwrap(),
        vec![("proj".to_owned(), "lead".to_owned(), 77, None)]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2, "a bind refetches the snapshot");
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert!(window.debug_bounds("teams-bind-error").is_none());
}

#[gpui::test]
fn bind_without_an_active_pane_falls_back_to_the_hub_resolved_pane(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(coordinator_offline_snapshot()));
    let explicit = Arc::new(AtomicUsize::new(0));
    let explicit_calls = explicit.clone();
    panel.update(window, |panel, _| {
        panel.bind_member_fn = Arc::new(move |_, _, _, _| {
            explicit_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    });
    let resolved = Arc::new(AtomicUsize::new(0));
    let resolved_calls = resolved.clone();
    panel.update(window, |panel, _| {
        panel.bind_current_member_fn = Arc::new(move |_, _| {
            resolved_calls.fetch_add(1, Ordering::SeqCst);
            Err("hub has no current pane".to_owned())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    open_member_menu(window, "teams-member-lead");
    let bind = window.debug_bounds("teams-member-menu-bind-lead").expect("bind item");
    window.simulate_click(bind.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(explicit.load(Ordering::SeqCst), 0, "no pane id is fabricated");
    assert_eq!(resolved.load(Ordering::SeqCst), 1, "the hub resolves the pane server-side");
    assert!(
        window.debug_bounds("teams-bind-error").is_some(),
        "a server-side resolve failure is reported instead of pretending success"
    );
}

#[gpui::test]
fn specified_pane_dialog_opens_for_a_plain_member(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    open_member_menu(window, "teams-member-m1");
    let item = window
        .debug_bounds("teams-member-menu-bind-specified-m1")
        .expect("specified bind item");
    window.simulate_click(item.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(
        window.debug_bounds("teams-bind-pane-input").is_some(),
        "the dialog asks for a pane id"
    );
}

#[gpui::test]
fn specified_pane_bind_uses_the_typed_pane_and_refetches(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| {
        panel.fetch = counting_fetch(snapshot(), calls.clone());
    });
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = recorded.clone();
    panel.update(window, |panel, _| {
        panel.bind_member_fn = Arc::new(move |project_id, member_id, pane_id, window_id| {
            sink.lock().unwrap().push((
                project_id.to_owned(),
                member_id.to_owned(),
                pane_id,
                window_id,
            ));
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    panel.update(window, |panel, cx| {
        panel.bind_member_to_pane("proj".to_owned(), "m1".to_owned(), 12, cx);
    });
    window.run_until_parked();
    draw(window);
    assert_eq!(
        *recorded.lock().unwrap(),
        vec![("proj".to_owned(), "m1".to_owned(), 12, None)]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2, "a bind refetches the snapshot");
}

#[gpui::test]
fn pane_ids_must_be_non_negative_integers() {
    assert_eq!(parse_pane_id("7"), Some(7));
    assert_eq!(parse_pane_id(" 12 "), Some(12));
    assert_eq!(parse_pane_id("0"), Some(0));
    assert_eq!(parse_pane_id("-1"), None);
    assert_eq!(parse_pane_id("pane"), None);
    assert_eq!(parse_pane_id(""), None);
}

#[gpui::test]
fn start_without_an_active_pane_reports_an_error_and_skips_the_hub(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut idle = snapshot();
    idle.project.as_mut().unwrap().state = "idle".to_owned();
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(idle));
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    panel.update(window, |panel, _| {
        panel.start_fn = Arc::new(move |_, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    let start = window.debug_bounds("teams-start-team").unwrap();
    window.simulate_click(start.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(calls.load(Ordering::SeqCst), 0, "no start without a coordinator pane");
    assert!(window.debug_bounds("teams-control-error").is_some());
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
fn team_json_menu_opens_the_bus_path_and_disables_without_one(cx: &mut TestAppContext) {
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
    assert!(
        window.debug_bounds("teams-open-team-json").is_none(),
        "the menu is closed until the overflow button is clicked"
    );
    let expected = Path::new("/work/orch/.agent-bus").join("team.json");
    let more = window.debug_bounds("teams-more-menu").unwrap();
    window.simulate_click(more.center(), Modifiers::default());
    draw(window);
    let open = window.debug_bounds("teams-open-team-json").unwrap();
    window.simulate_click(open.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(*paths.borrow(), vec![expected]);
    assert!(
        window.debug_bounds("teams-edit-team-json").is_none(),
        "open and edit are merged into one menu item"
    );
    assert!(window.debug_bounds("teams-team-json-hint").is_none());
    assert!(
        window.debug_bounds("teams-open-team-json").is_none(),
        "picking an item dismisses the menu"
    );

    let mut unbound = snapshot();
    unbound.project.as_mut().unwrap().bus.clear();
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(unbound));
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    let more = window.debug_bounds("teams-more-menu").unwrap();
    window.simulate_click(more.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-team-json-hint").is_some());
    assert!(window.debug_bounds("teams-open-team-json").is_some());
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

#[gpui::test]
fn skeleton_stacks_hero_approvals_segments_and_a_scrollable_body(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    assert!(window.debug_bounds("teams-status-bar").is_some());
    assert!(window.debug_bounds("teams-hero").is_some());
    assert!(window.debug_bounds("teams-pending-approvals").is_some());
    assert!(window.debug_bounds("teams-segments").is_some());
    assert!(window.debug_bounds("teams-panel-body").is_some());
    assert!(window.debug_bounds("teams-toolbar").is_some());
    assert!(window.debug_bounds("teams-more-menu").is_some());
    assert!(window.debug_bounds("teams-open-console").is_some());

    let segments = window.debug_bounds("teams-segments").unwrap();
    let body = window.debug_bounds("teams-panel-body").unwrap();
    assert!(
        body.origin.y >= segments.origin.y,
        "the body starts below the fixed chrome"
    );
    assert!(
        window.debug_bounds("teams-member-summary").is_some(),
        "the health line lives in the hero card"
    );
}

/// The drawer is allowed down to 240px: the four short segment labels stay on
/// one line and neither the chrome nor the body spills past the right edge.
/// Widths mirror the design hand-off (240/280/320).
#[gpui::test]
fn narrow_drawer_keeps_the_segments_on_one_line(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    let segments =
        ["teams-segment-overview", "teams-segment-jobs", "teams-segment-messages", "teams-segment-reports"];
    for width in [240.0, 280.0, 320.0] {
        window.simulate_resize(size(px(width), px(900.0)));
        draw(window);
        let bounds = segments.map(|id| window.debug_bounds(id).unwrap_or_else(|| panic!("{id} at {width}px")));
        let top = bounds[0].top();
        for bound in &bounds {
            assert!(
                (bound.top() - top).abs() < px(0.5),
                "segment labels wrap at {width}px: {bound:?}"
            );
            assert!(bound.right() <= px(width) + px(0.5), "segment overflows {width}px: {bound:?}");
        }
        let body = window.debug_bounds("teams-panel-body").expect("body");
        assert!(body.right() <= px(width) + px(0.5), "body overflows {width}px: {body:?}");
        let hero = window.debug_bounds("teams-hero").expect("hero");
        assert!(hero.right() <= px(width) + px(0.5), "hero overflows {width}px: {hero:?}");
    }
}

#[gpui::test]
fn pending_approval_strip_shows_one_card_until_expanded(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    let mut second = data.approvals[0].clone();
    second.id = "ap2".to_owned();
    second.pane_id = None;
    data.approvals.push(second);
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    assert!(window.debug_bounds("teams-approval-ap1").is_some());
    assert!(
        window.debug_bounds("teams-approval-ap2").is_none(),
        "only the first card is pinned until the strip is expanded"
    );
    assert!(window.debug_bounds("teams-approvals-more").is_some());

    let more = window.debug_bounds("teams-approvals-more").unwrap();
    window.simulate_click(more.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-approval-ap1").is_some());
    assert!(window.debug_bounds("teams-approval-ap2").is_some());
    assert!(window.debug_bounds("teams-approvals-more").is_none());

    let toggle = window.debug_bounds("teams-approvals-toggle").unwrap();
    window.simulate_click(toggle.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-approval-ap2").is_none());
    assert!(window.debug_bounds("teams-approvals-more").is_some());
}

#[gpui::test]
fn approvals_do_not_occupy_space_when_the_queue_is_empty(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    data.approvals.clear();
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-pending-approvals").is_none());
}

#[gpui::test]
fn success_feedback_auto_dismisses_and_can_be_closed(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut idle = snapshot();
    idle.project.as_mut().unwrap().state = "idle".to_owned();
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(idle));
    panel.update(window, |panel, _| {
        panel.start_fn = Arc::new(|_, _, _| Ok(()));
    });
    panel.update(window, |panel, cx| {
        panel.set_context(Some(42), None);
        panel.set_active(true, None, cx);
    });
    draw(window);

    let start = window.debug_bounds("teams-start-team").unwrap();
    window.simulate_click(start.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert!(window.debug_bounds("teams-feedback").is_some());
    assert!(window.debug_bounds("teams-feedback-close").is_some());

    window.executor().advance_clock(Duration::from_millis(3100));
    window.run_until_parked();
    draw(window);
    assert!(
        window.debug_bounds("teams-control-notice").is_none(),
        "success notices fade out instead of stacking above the body"
    );

    let start = window.debug_bounds("teams-start-team").unwrap();
    window.simulate_click(start.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    let close = window.debug_bounds("teams-feedback-close").unwrap();
    window.simulate_click(close.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-feedback").is_none());
}

fn member(id: &str, state: &str, coordinator: bool, pane: Option<i64>) -> Member {
    Member {
        id: id.to_owned(),
        role: "member".to_owned(),
        state: state.to_owned(),
        pane_id: pane,
        window_id: Some(1),
        current_job_id: None,
        is_coordinator: coordinator,
        is_approver: false,
        on_leave: false,
        rpc: false,
        ..Member::default()
    }
}

fn member_with_role(
    id: &str,
    role: &str,
    state: &str,
    coordinator: bool,
    pane: Option<i64>,
) -> Member {
    Member { role: role.to_owned(), ..member(id, state, coordinator, pane) }
}

/// Right-click a member row and let the context-menu layer draw.
fn open_member_menu(window: &mut VisualTestContext, row: &'static str) {
    let bounds = window.debug_bounds(row).expect("member row");
    window.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::default());
    window.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::default());
    window.run_until_parked();
    draw(window);
}

#[gpui::test]
fn overview_shows_run_progress_and_sorts_members(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    data.approvals.clear();
    data.members = vec![
        member("off", "offline", false, None),
        member("fe", "idle", false, Some(3)),
        member("be", "running", false, Some(2)),
        member("pm", "idle", true, Some(1)),
    ];
    data.jobs = vec![
        job("j-done", "Done job", "done"),
        job("j-run", "Run job", "running"),
        job("j-queue", "Queue job", "queued"),
        job("j-fail", "Fail job", "failed"),
    ];
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    assert!(window.debug_bounds("teams-run-progress").is_some());
    assert!(window.debug_bounds("teams-run-progress-bar").is_some());
    assert!(window.debug_bounds("teams-run-progress-metrics").is_some());
    assert!(window.debug_bounds("teams-member-coordinator-pm").is_some());
    assert!(window.debug_bounds("teams-member-pane-pm").is_some());

    let top = |selector: &'static str, window: &mut VisualTestContext| {
        window.debug_bounds(selector).unwrap().origin.y
    };
    let pm = top("teams-member-pm", window);
    let be = top("teams-member-be", window);
    let fe = top("teams-member-fe", window);
    let offline = top("teams-member-off", window);
    assert!(pm < be, "coordinator first, then busy");
    assert!(be < fe, "busy before idle");
    assert!(fe < offline, "offline last");
}

#[gpui::test]
fn overview_progress_follows_the_active_run_not_the_stale_priority(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    data.approvals.clear();
    data.jobs = vec![
        // A P90 finished job from the previous run leads the hub's priority
        // order; the current run's unfinished work must still own the bar.
        run_job("20261208-pebrel-local-pkg", "done", 90, Some("2026-12-08T05:48:21.000Z")),
        run_job("20261208-preview-polish", "done", 10, Some("2026-12-08T06:29:23.000Z")),
        run_job("20261208-preview-polish", "queued", 10, Some("2026-12-08T06:30:00.000Z")),
    ];
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    assert!(window.debug_bounds("teams-run-progress").is_some());
    assert!(window.debug_bounds("teams-run-progress-bar").is_some());
    assert!(window.debug_bounds("teams-run-progress-metrics").is_some());
}

#[gpui::test]
fn job_cards_show_meta_and_flag_unmet_dependencies(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    data.approvals.clear();
    let mut target = job("job1", "Ship it", "running");
    target.assigned_to = Some("be1".to_owned());
    target.depends_on = vec!["dep-done".to_owned(), "dep-missing".to_owned()];
    data.jobs = vec![target, job("dep-done", "Foundations", "done")];
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    let jobs = window.debug_bounds("teams-segment-jobs").unwrap();
    window.simulate_click(jobs.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-job-meta-job1").is_some());
    assert!(window.debug_bounds("teams-job-deps-job1").is_none());

    let row = window.debug_bounds("teams-job-job1").unwrap();
    window.simulate_click(row.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-job-dep-job1-dep-done").is_some());
    assert!(window.debug_bounds("teams-job-dep-unmet-job1-dep-done").is_none());
    assert!(window.debug_bounds("teams-job-dep-unmet-job1-dep-missing").is_some());
}

#[gpui::test]
fn messages_show_latest_twenty_and_expand_to_the_full_body(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    data.approvals.clear();
    data.recent_messages = (0..25)
        .map(|index| TeamMessage {
            id: format!("msg-{index:02}"),
            thread_id: "run:run1".to_owned(),
            from_id: "pm".to_owned(),
            to_id: "fe".to_owned(),
            kind: "report".to_owned(),
            body: format!("line one {index}\nline two {index}\nline three {index}"),
            status: "delivered".to_owned(),
            created_at: Some("2026-12-07T14:34:12.248Z".to_owned()),
        })
        .collect();
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    let messages = window.debug_bounds("teams-segment-messages").unwrap();
    window.simulate_click(messages.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-message-msg-24").is_some());
    assert!(window.debug_bounds("teams-message-msg-05").is_some());
    assert!(
        window.debug_bounds("teams-message-msg-04").is_none(),
        "only the newest 20 are rendered"
    );
    assert!(window.debug_bounds("teams-message-full-msg-24").is_none());

    let card = window.debug_bounds("teams-message-msg-24").unwrap();
    window.simulate_click(card.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-message-full-msg-24").is_some());
}

#[gpui::test]
fn reports_fold_by_run_and_open_from_the_whole_row(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let runs = vec![
        ReportRun {
            run_id: "run2".to_owned(),
            reports: vec![report_file("latest.md", "/bus/runs/run2/latest.md")],
        },
        ReportRun {
            run_id: "run1".to_owned(),
            reports: vec![report_file("old.md", "/bus/runs/run1/old.md")],
        },
    ];
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(snapshot()));
    panel.update(window, |panel, _| {
        panel.reports_fn = reports_seam(runs, Arc::new(AtomicUsize::new(0)))
    });
    let paths = Rc::new(RefCell::new(Vec::new()));
    let sink = paths.clone();
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    let _subscription = window.update(|_, cx| {
        cx.subscribe(&panel, move |_, event: &OpenDocumentRequested, _| {
            sink.borrow_mut().push(event.path.clone());
        })
    });
    draw(window);

    let reports = window.debug_bounds("teams-segment-reports").unwrap();
    window.simulate_click(reports.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-report-0-0").is_some(), "latest run starts open");
    assert!(window.debug_bounds("teams-report-1-0").is_none(), "history starts folded");

    let history = window.debug_bounds("teams-report-run-run1").unwrap();
    window.simulate_click(history.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-report-1-0").is_some());

    let old = window.debug_bounds("teams-report-1-0").unwrap();
    window.simulate_click(old.center(), Modifiers::default());
    window.run_until_parked();
    assert_eq!(*paths.borrow(), vec![PathBuf::from("/bus/runs/run1/old.md")]);
}

#[gpui::test]
fn disband_menu_opens_a_modal_with_cancel_focused_and_enter_sends_nothing(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(snapshot());
        panel.disband_fn = disband_seam(disbanded_ok("proj"), calls.clone());
    });
    panel.update(window, |panel, cx| {
        panel.set_context(Some(42), None);
        panel.set_active(true, None, cx);
    });
    draw(window);
    open_disband_dialog(window);

    assert!(window.debug_bounds("teams-disband-confirm").is_some());
    assert!(window.debug_bounds("teams-disband-cancel").is_some());
    assert!(window.debug_bounds("teams-disband-input").is_some());
    assert!(window.debug_bounds("teams-disband-delete-bus").is_some());
    let cancel_focus = panel
        .read_with(window, |panel, _| panel.disband_cancel_focus.clone())
        .expect("the dialog stores the cancel focus handle");
    window.update(|window, _| {
        assert!(cancel_focus.is_focused(window), "取消 must own the initial focus")
    });

    window.simulate_keystrokes("enter");
    window.run_until_parked();
    draw(window);
    assert!(calls.lock().unwrap().is_empty(), "Enter must never disband");
    assert!(
        window.debug_bounds("teams-disband-confirm").is_some(),
        "the dialog stays open after Enter"
    );

    window.simulate_keystrokes("escape");
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-disband-confirm").is_none());
    assert!(calls.lock().unwrap().is_empty());
    assert!(window.debug_bounds("teams-control-notice").is_none());
}

#[gpui::test]
fn disband_confirm_requires_the_exact_id_and_sends_the_origin_pane(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(snapshot());
        panel.disband_fn = disband_seam(disbanded_ok("proj"), calls.clone());
    });
    panel.update(window, |panel, cx| {
        panel.set_context(Some(42), None);
        panel.set_active(true, None, cx);
    });
    draw(window);

    // A wrong id cannot confirm: the button stays disabled and nothing is sent.
    open_disband_dialog(window);
    type_disband_id(window, "nope");
    let confirm = window.debug_bounds("teams-disband-confirm").unwrap();
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(calls.lock().unwrap().is_empty(), "a mismatching id must not disband");
    assert!(window.debug_bounds("teams-disband-confirm").is_some());

    // The exact id confirms with delete_bus off by default.
    let input = window.debug_bounds("teams-disband-input").unwrap();
    window.simulate_click(input.center(), Modifiers::default());
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("proj");
    draw(window);
    let confirm = window.debug_bounds("teams-disband-confirm").unwrap();
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(*calls.lock().unwrap(), vec![("proj".to_owned(), false, Some(42))]);
    assert!(
        window.debug_bounds("teams-disband-confirm").is_none(),
        "a valid confirm closes the modal"
    );
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert_eq!(
        panel.read_with(window, |panel, _| panel.feedback.as_ref().map(|f| f.kind)),
        Some(FeedbackKind::Success)
    );
}

#[gpui::test]
fn disband_checkbox_opts_into_deleting_the_bus(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(snapshot());
        panel.disband_fn = disband_seam(disbanded_ok("proj"), calls.clone());
    });
    panel.update(window, |panel, cx| {
        panel.set_context(Some(42), None);
        panel.set_active(true, None, cx);
    });
    draw(window);
    open_disband_dialog(window);
    assert!(
        panel.read_with(window, |panel, _| panel.disband_cancel_focus.is_some()),
        "the dialog is open"
    );
    let checkbox = window.debug_bounds("teams-disband-delete-bus").expect("delete bus checkbox");
    window.simulate_click(checkbox.center(), Modifiers::default());
    draw(window);
    type_disband_id(window, "proj");
    let confirm = window.debug_bounds("teams-disband-confirm").unwrap();
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert_eq!(*calls.lock().unwrap(), vec![("proj".to_owned(), true, Some(42))]);
}

#[gpui::test]
fn partial_disband_keeps_the_team_and_reports_close_errors(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let partial = DisbandResult {
        ok: false,
        partial: true,
        close_errors: vec![DisbandPaneError {
            pane_id: 42,
            error: "window gone".to_owned(),
        }],
        ..DisbandResult::default()
    };
    panel.update(window, |panel, _| {
        panel.fetch = snapshot_fetch(snapshot());
        panel.disband_fn = disband_seam(partial, calls.clone());
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    open_disband_dialog(window);
    type_disband_id(window, "proj");
    let confirm = window.debug_bounds("teams-disband-confirm").unwrap();
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);

    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(window.debug_bounds("teams-control-notice").is_some());
    assert_eq!(
        panel.read_with(window, |panel, _| panel.feedback.as_ref().map(|f| f.kind)),
        Some(FeedbackKind::Error)
    );
    assert!(
        window.debug_bounds("teams-current-project").is_some(),
        "a partial disband keeps the team registered"
    );
}


#[gpui::test]
fn narrow_drawer_views_keep_long_lines_inside_the_panel(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    data.approvals.clear();
    data.members[0].id = "builder-with-a-very-long-member-identifier".to_owned();
    data.members[0].role = "frontend-and-design-systems-engineer".to_owned();
    data.jobs[0].title =
        "A very long job title that must truncate instead of widening the panel".to_owned();
    data.jobs[0].assigned_to = Some("an-extremely-long-assignee-name".to_owned());
    data.jobs[0].depends_on = vec!["an-extremely-long-dependency-identifier".to_owned()];
    data.recent_messages[0].body =
        "first line of a long message body that must not widen the drawer\nsecond line\nthird line"
            .to_owned();
    data.recent_messages[0].kind = "blocked".to_owned();
    panel.update(window, |embed, _| embed.fetch = snapshot_fetch(data));
    panel.update(window, |embed, _| {
        embed.reports_fn = reports_seam(
            vec![ReportRun {
                run_id: "run-with-a-long-identifier".to_owned(),
                reports: vec![report_file(
                    "a-very-long-report-file-name-that-needs-truncation-in-a-narrow-drawer.md",
                    "/bus/runs/report.md",
                )],
            }],
            Arc::new(AtomicUsize::new(0)),
        )
    });
    panel.update(window, |embed, cx| embed.set_active(true, None, cx));
    draw(window);

    let views = [
        ("teams-segment-overview", "teams-view-overview"),
        ("teams-segment-jobs", "teams-view-jobs"),
        ("teams-segment-messages", "teams-view-messages"),
        ("teams-segment-reports", "teams-view-reports"),
    ];
    for width in [240.0, 280.0, 320.0] {
        window.simulate_resize(size(px(width), px(900.0)));
        draw(window);
        for (segment, view) in views {
            let button = window.debug_bounds(segment).unwrap();
            window.simulate_click(button.center(), Modifiers::default());
            draw(window);
            let bounds =
                window.debug_bounds(view).unwrap_or_else(|| panic!("{view} at {width}px"));
            assert!(
                bounds.right() <= px(width) + px(0.5),
                "{view} overflows {width}px: {bounds:?}"
            );
        }
    }

    let jobs = window.debug_bounds("teams-segment-jobs").unwrap();
    window.simulate_click(jobs.center(), Modifiers::default());
    draw(window);
    let card = window.debug_bounds("teams-job-job1").unwrap();
    window.simulate_click(card.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-job-deps-job1").is_some());
    for width in [240.0, 280.0, 320.0] {
        window.simulate_resize(size(px(width), px(900.0)));
        draw(window);
        let deps = window.debug_bounds("teams-job-deps-job1").expect("dependency row");
        assert!(
            deps.right() <= px(width) + px(0.5),
            "dependency row overflows {width}px: {deps:?}"
        );
    }
}


mod board;
mod command_center;
mod create;
mod overview;

mod watchers;

mod wsl;
