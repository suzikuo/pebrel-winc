//! Teams panel: injected hub snapshots, member focus events and poll lifetime.

use super::*;
use crate::teams::{Approval, ApprovalDecision, HubEndpoint, Job, Member, ProjectSummary};
use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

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

fn snapshot() -> TeamsSnapshot {
    TeamsSnapshot {
        projects: vec![project("proj", "/work/orch")],
        selected: Some(0),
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
        jobs: vec![Job { id: "job1".to_owned(), title: "Ship it".to_owned(), state: "running".to_owned() }],
    }
}

fn offline_fetch(calls: Arc<AtomicUsize>) -> TeamsFetch {
    Arc::new(move |_, _| {
        calls.fetch_add(1, Ordering::SeqCst);
        TeamsFetchResult { endpoint: Some(endpoint()), online: false, snapshot: Ok(TeamsSnapshot::default()) }
    })
}

fn online_fetch(calls: Arc<AtomicUsize>) -> TeamsFetch {
    Arc::new(move |_, _| {
        calls.fetch_add(1, Ordering::SeqCst);
        TeamsFetchResult { endpoint: Some(endpoint()), online: true, snapshot: Ok(snapshot()) }
    })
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
fn project_selection_prefers_manual_choice_then_longest_root_prefix() {
    let projects = vec![project("wide", "/work"), project("narrow", "/work/orch")];
    assert_eq!(select_project(Some(Path::new("/work/orch/src")), None, &projects), Some(1));
    assert_eq!(select_project(Some(Path::new("/work/other")), None, &projects), Some(0));
    assert_eq!(
        select_project(Some(Path::new("/work/orch/src")), Some("wide"), &projects),
        Some(0),
        "an explicit picker choice overrides the cwd"
    );
    assert_eq!(select_project(None, None, &projects), Some(0));
    assert_eq!(select_project(None, None, &[]), None);
}

#[test]
fn risk_colors_only_treat_high_severity_as_danger() {
    assert_eq!(risk_state("high"), "error");
    assert_eq!(risk_state("CRITICAL"), "error");
    assert_eq!(risk_state("medium"), "idle");
    assert_eq!(risk_state("low"), "running");
}

#[gpui::test]
fn offline_hub_renders_the_start_hint_without_members(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    panel.update(window, |panel, _| panel.fetch = offline_fetch(calls.clone()));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);
    assert!(window.debug_bounds("teams-panel-content").is_some());
    assert!(window.debug_bounds("teams-empty").is_some());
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
    assert!(window.debug_bounds("teams-project-proj").is_some());
    assert!(window.debug_bounds("teams-approval-ap1").is_some());
    assert!(window.debug_bounds("teams-approve-ap1").is_some());
    assert!(window.debug_bounds("teams-deny-ap1").is_some());
    assert!(window.debug_bounds("teams-member-m1").is_some());
    assert!(window.debug_bounds("teams-members-empty").is_none());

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
