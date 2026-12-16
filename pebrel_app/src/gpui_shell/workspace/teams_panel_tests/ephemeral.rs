use super::super::ephemeral::{Request, Response};
use super::*;
use std::cell::Cell;
use std::sync::Mutex;

fn temporary() -> ProjectSummary {
    ProjectSummary { ephemeral: true, ..project("temp", "/tmp/team") }
}

fn install(panel: &mut TeamsPanel, calls: Arc<Mutex<Vec<Vec<i64>>>>, ids: Vec<i64>) {
    panel.set_ephemeral_window(1);
    panel.pane_choices = Some(Box::new(move |_| {
        ids.iter().map(|id| (id.to_string(), format!("窗格 {id}"))).collect()
    }));
    panel.fetch = Arc::new(|query| {
        let mut snapshot = TeamsSnapshot::default();
        snapshot.all_projects.push(project("fixed", "/work"));
        if query.project_id.as_deref() == Some("temp") {
            snapshot.project = Some(temporary());
            snapshot.all_projects.push(temporary());
        }
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: true,
            snapshot: Ok(snapshot),
            matches: vec![],
        }
    });
    panel.ephemeral.send = Arc::new(move |_, request| {
        let mut calls = calls.lock().unwrap();
        match request {
            Request::Create(panes) => {
                assert!(panes.iter().all(|pane| pane.window_id == Some(1)));
                calls.push(panes.iter().map(|pane| pane.pane_id).collect());
                Ok(Response::Created(temporary()))
            },
            Request::Add(id, pane) => {
                assert_eq!(id, "temp");
                calls.push(vec![pane.pane_id]);
                Ok(Response::Added)
            },
            Request::Disband(id) => {
                assert_eq!(id, "temp");
                calls.push(vec![]);
                Ok(Response::Disbanded(id))
            },
        }
    });
}

#[gpui::test]
fn offline_picker_waits_for_hub_and_disbands_back_to_list(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let starts = Rc::new(Cell::new(0));
    let sink = starts.clone();
    let _subscription = window.update(|_, cx| {
        cx.subscribe(&panel, move |_, _: &OpenHubTabRequested, _| sink.set(sink.get() + 1))
    });
    panel.update(window, |panel, cx| {
        install(panel, calls.clone(), vec![7, 9]);
        let online = panel.fetch.clone();
        let count = AtomicUsize::new(0);
        panel.fetch = Arc::new(move |query| {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                TeamsFetchResult::default()
            } else {
                online(query)
            }
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    for selector in [
        "teams-ephemeral",
        "teams-ephemeral-pane-7",
        "teams-ephemeral-pane-9",
        "teams-ephemeral-start",
    ] {
        click_control(window, selector);
        draw(window);
    }
    assert_eq!(starts.get(), 1);
    assert!(calls.lock().unwrap().is_empty());
    window.executor().advance_clock(HUB_START_GRACE);
    draw(window);
    assert_eq!(*calls.lock().unwrap(), vec![vec![7, 9]]);
    panel.update(window, |panel, cx| {
        assert!(panel.in_conversation && panel.segment == Segment::Messages);
        assert_eq!(panel.selected_project.as_deref(), Some("temp"));
        panel.wide_chat = true;
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-chat-wide").is_some());
    click_control(window, "teams-ephemeral-disband");
    draw(window);
    assert_eq!(*calls.lock().unwrap(), vec![vec![7, 9], vec![]]);
    assert!(window.debug_bounds("teams-project-list").is_some());
    assert!(window.debug_bounds("teams-project-fixed").is_some());
    assert!(window.debug_bounds("teams-ephemeral-disband").is_none());
}

#[gpui::test]
fn closed_pane_or_rejected_request_does_not_replace_the_current_team(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    panel.update(window, |panel, cx| {
        panel.pane_choices = Some(Box::new(|_| vec![("7".into(), "窗格 7".into())]));
        panel.fetch = snapshot_fetch(snapshot());
        panel.ephemeral.send = Arc::new(move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            Err("invalid_agent_pane".into())
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    panel.update(window, |panel, cx| {
        panel.drop_ephemeral_pane(9, cx);
        assert!(panel.feedback.is_some());
        panel.drop_ephemeral_pane(7, cx);
        panel.drop_ephemeral_pane(7, cx);
    });
    draw(window);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.selected_project.as_deref(), Some("proj"));
        assert!(panel.feedback.is_some() && !panel.in_conversation);
    });
}

#[gpui::test]
fn dropping_terminal_tab_then_split_grip_keeps_the_original_layout(cx: &mut TestAppContext) {
    use crate::gpui_shell::workspace::pane_header::native_tests::open_split_fixture;
    let directory = tempfile::tempdir().unwrap();
    let (workspace, mut window, ids) =
        open_split_fixture(cx, pebrel_settings::TabsPositionName::Top, directory.path());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let panel = workspace.update(&mut window, |workspace, cx| {
        let panel = cx.new(|cx| {
            let mut panel = TeamsPanel::new(cx);
            install(&mut panel, calls.clone(), ids.iter().map(|id| *id as i64).collect());
            panel
        });
        workspace.details_panel.teams = Some(panel.clone());
        workspace.details_panel.teams_open = true;
        workspace.side_panel.open = true;
        cx.notify();
        panel
    });
    draw(&mut window);
    let drag = |window: &mut VisualTestContext, source| {
        let target = window.debug_bounds("teams-ephemeral-drop").unwrap().center();
        window.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
        window.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::default());
        window.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        draw(window);
    };
    let tab = window.debug_bounds("top-tab-0").unwrap().center();
    drag(&mut window, tab);
    panel.read_with(&window, |panel, _| {
        assert!(panel.in_conversation && panel.segment == Segment::Messages);
        assert_eq!(panel.selected_project.as_deref(), Some("temp"));
    });
    let header = workspace.read_with(&window, |workspace, _| {
        let area = *workspace.pane_bounds.borrow().get(&ids[0]).unwrap();
        gpui::point(area.center().x, area.top() + px(14.))
    });
    window.simulate_mouse_move(header, None, Modifiers::default());
    draw(&mut window);
    let selector = Box::leak(format!("pane-header-grip-{}", ids[0]).into_boxed_str());
    let grip = window.debug_bounds(selector).unwrap().center();
    window.simulate_mouse_move(grip, None, Modifiers::default());
    drag(&mut window, grip);
    assert_eq!(*calls.lock().unwrap(), vec![vec![ids[1] as i64], vec![ids[0] as i64]]);
    workspace.read_with(&window, |workspace, _| {
        assert_eq!(workspace.tabs.len(), 2);
        let WorkspaceTab::Terminal { tree, .. } = &workspace.tabs[0] else { panic!() };
        assert_eq!(tree.leaves(), ids);
    });
}
