//! GPUI coverage of the independent Teams workspace entry points.

use super::*;
use gpui_component::WindowExt as _;

fn workspace_snapshot() -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.members[0].state = "idle".into();
    data.members[0].current_job_id = None;
    data.members[0].cli = "codex".into();
    data.members[0].model = "current".into();
    data.threads = ["general", "review"]
        .map(|id| crate::teams::ThreadInfo {
            id: id.into(),
            title: id.into(),
            members: vec!["m1".into()],
            ..Default::default()
        })
        .to_vec();
    data.recent_messages = vec![TeamMessage {
        id: "agent-message".into(),
        thread_id: "general".into(),
        from_id: "m1".into(),
        to_id: "human".into(),
        kind: "chat".into(),
        body: "Ready".into(),
        ..Default::default()
    }];
    data
}

fn open_workspace(cx: &mut TestAppContext) -> (Entity<TeamsPanel>, &mut VisualTestContext) {
    let (panel, window) = open_default(cx);
    window.simulate_resize(size(px(1200.), px(900.)));
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = snapshot_fetch(workspace_snapshot());
        panel.set_active(true, None, cx);
    });
    draw(window);
    (panel, window)
}

fn click(window: &mut VisualTestContext, selector: &'static str) {
    click_control(window, selector);
    draw(window);
}

#[gpui::test]
fn workspace_drawer_and_team_list_use_three_widths_and_preserve_the_page_per_channel(
    cx: &mut TestAppContext,
) {
    use super::super::chat_details::{ChatDetailView, DetailPage};
    let (panel, window) = open_workspace(cx);
    let width_of = |window: &mut VisualTestContext, selector| {
        window.debug_bounds(selector).unwrap().size.width
    };
    assert!(window.debug_bounds("teams-chat-detail").is_none());
    assert_eq!(width_of(window, "teams-workspace-list"), px(248.));
    click(window, "teams-chat-details");
    assert_eq!(width_of(window, "teams-chat-detail"), px(352.));
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Group))
    });
    click(window, "teams-detail-team-tab");
    click(window, "teams-detail-close");
    click(window, "teams-chat-thread-review");
    assert!(window.debug_bounds("teams-chat-detail").is_none());
    click(window, "teams-chat-details");
    panel.read_with(window, |panel, _| assert_eq!(panel.chat_detail.page, DetailPage::Group));
    click(window, "teams-detail-close");
    click(window, "teams-chat-thread-general");
    click(window, "teams-chat-details");
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Team))
    });
    click(window, "teams-chat-members");
    assert!(window.debug_bounds("teams-agent-capsule-m1").is_some());
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Members));
        assert_eq!(panel.chat_detail.page, DetailPage::Team);
    });

    window.simulate_resize(size(px(900.), px(900.)));
    draw(window);
    assert_eq!(width_of(window, "teams-workspace-list"), px(216.));
    assert_eq!(width_of(window, "teams-chat-detail"), px(320.));
    assert!(
        window.debug_bounds("teams-chat-detail").unwrap().left()
            < window.debug_bounds("teams-chat-stream").unwrap().right()
    );
    click(window, "teams-detail-close");
    window.simulate_resize(size(px(520.), px(900.)));
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_none());
    assert!(window.debug_bounds("teams-workspace-list").is_none());
    click(window, "teams-workspace-list-toggle");
    assert_eq!(width_of(window, "teams-workspace-list"), px(280.));
    click(window, "teams-chat-thread-general");
    assert!(window.debug_bounds("teams-workspace-list").is_none());
    click(window, "teams-chat-details");
    assert_eq!(width_of(window, "teams-chat-detail"), px(360.));
}

#[gpui::test]
fn workspace_team_search_and_start_use_the_current_registry_state(cx: &mut TestAppContext) {
    let (panel, window) = open_workspace(cx);
    panel.update(window, |panel, cx| {
        let mut project = panel.data.project.clone().unwrap();
        project.state = "offline".into();
        panel.data.project = Some(project.clone());
        panel.data.all_projects = std::iter::once(project)
            .chain((1..=5).map(|n| {
                let mut other = super::project(&format!("team-{n}"), "/work/team");
                other.state = "idle".into();
                other
            }))
            .collect();
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-workspace-search").is_none());
    assert!(
        window.debug_bounds("teams-workspace-start").is_none(),
        "offline is not a confirmed stop"
    );
    panel.update(window, |panel, cx| {
        let mut project = panel.data.project.clone().unwrap();
        project.state = "idle".into();
        panel.data.project = Some(project.clone());
        panel.data.all_projects[0] = project;
        panel.data.all_projects.push(super::project("team-6", "/work/team"));
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-workspace-start").is_some());
    click(window, "teams-workspace-search");
    window.simulate_input("team-6");
    draw(window);
    assert!(window.debug_bounds("teams-workspace-project-team-6").is_some());
    assert!(window.debug_bounds("teams-workspace-project-team-1").is_none());
    assert!(window.debug_bounds("teams-workspace-project-proj").is_some());
    panel.update(window, |panel, cx| {
        let mut project = panel.data.project.clone().unwrap();
        project.state = "running".into();
        panel.data.project = Some(project.clone());
        panel.data.all_projects[0] = project;
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-workspace-start").is_none());
    click(window, "teams-workspace-status");
    assert!(window.debug_bounds("teams-workspace-stop").is_some());
}

#[gpui::test]
fn workspace_member_entries_share_the_editor_and_failed_submission_preserves_input(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_workspace(cx);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let requests = calls.clone();
    panel.update(window, |panel, _| {
        panel.switch_member_model_fn = Arc::new(move |project, member, cli, model, live| {
            requests.lock().unwrap().push((
                project.to_owned(),
                member.to_owned(),
                cli.to_owned(),
                model.to_owned(),
                live,
            ));
            Err("fixture rejected".into())
        });
    });
    click(window, "teams-chat-members");
    click(window, "teams-agent-capsule-m1");
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());
    click(window, "teams-member-agent-model-input");
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("new-model");
    draw(window);
    click(window, "teams-member-agent-apply");
    assert!(window.debug_bounds("teams-member-agent-feedback").is_some());
    click(window, "teams-member-agent-apply");
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], calls[1]);
        assert_eq!(
            calls[0],
            ("proj".into(), "m1".into(), "codex".into(), "new-model".into(), true)
        );
    }
    panel.read_with(window, |panel, _| assert_eq!(panel.data.members[0].model, "current"));

    window.update(|window, cx| window.close_dialog(cx));
    draw(window);
    click(window, "teams-chat-details");
    click(window, "teams-agent-capsule-m1");
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());
    window.update(|window, cx| window.close_dialog(cx));
    draw(window);
    click(window, "teams-detail-close");
    click(window, "teams-avatar-agent-message");
    click(window, "teams-member-agent-editor");
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());
}

#[gpui::test]
fn workspace_member_channel_reports_confirmed_save_and_retries_rejections(cx: &mut TestAppContext) {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = HubEndpoint { url: format!("http://{}", listener.local_addr().unwrap()) };
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, reply) in [
            ("409 Conflict", r#"{"ok":false,"error":"fixture rejected"}"#),
            ("200 OK", r#"{"ok":true,"restarted":false}"#),
            ("200 OK", r#"{"ok":true,"restarted":false}"#),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("POST /api/projects/proj/members/m1/channel "));
            let mut len = 0;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            requests.push(serde_json::from_slice::<serde_json::Value>(&body).unwrap());
            write!(stream, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
        }
        requests
    });

    let (panel, window) = open_workspace(cx);
    panel.update(window, |panel, cx| {
        panel.data.members[0].state = "offline".into();
        panel.data.members[0].channel = Some("pty".into());
        panel.endpoint = Some(endpoint.clone());
        cx.notify();
    });
    draw(window);
    click(window, "teams-chat-members");
    click(window, "teams-agent-capsule-m1");
    click(window, "teams-member-agent-channel-acp");
    assert!(window.debug_bounds("teams-member-agent-feedback").is_some());
    panel.read_with(window, |panel, _| {
        let feedback = panel.member_editor_feedback.as_ref().unwrap();
        assert!(!feedback.success);
        assert!(feedback.message.contains("fixture rejected"));
        assert_eq!(panel.data.members[0].channel.as_deref(), Some("pty"));
    });

    let mut saved = workspace_snapshot();
    saved.members[0].state = "offline".into();
    saved.members[0].channel = Some("acp".into());
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(saved));
    click(window, "teams-member-agent-channel-acp");
    panel.read_with(window, |panel, _| {
        let feedback = panel.member_editor_feedback.as_ref().unwrap();
        assert!(feedback.success && feedback.message.contains("下次上线生效"));
        assert_eq!(panel.data.members[0].channel.as_deref(), Some("acp"));
    });

    // A live request can reach the Hub after the member goes offline.
    let mut saved = workspace_snapshot();
    saved.members[0].state = "offline".into();
    saved.members[0].channel = Some("pty".into());
    panel.update(window, |panel, cx| {
        panel.data.members[0].state = "idle".into();
        panel.endpoint = Some(endpoint);
        panel.fetch = snapshot_fetch(saved);
        cx.notify();
    });
    draw(window);
    click(window, "teams-member-agent-channel-pty");
    panel.read_with(window, |panel, _| {
        let feedback = panel.member_editor_feedback.as_ref().unwrap();
        assert!(feedback.success && feedback.message.contains("下次上线生效"));
    });
    assert_eq!(
        server.join().unwrap(),
        [
            serde_json::json!({"channel":"acp","restart":false}),
            serde_json::json!({"channel":"acp","restart":false}),
            serde_json::json!({"channel":"pty","restart":true}),
        ]
    );
}

#[gpui::test]
fn workspace_approval_strip_survives_channel_changes_and_exposes_recovery(cx: &mut TestAppContext) {
    let (panel, window) = open_workspace(cx);
    assert!(window.debug_bounds("teams-workspace-approval-strip").is_none());
    let mut data = workspace_snapshot();
    data.approvals = snapshot().approvals;
    assert!(!data.approvals.is_empty());
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.refresh(cx);
    });
    draw(window);
    assert!(window.debug_bounds("teams-workspace-approval-strip").is_some());
    click(window, "teams-chat-thread-review");
    assert!(window.debug_bounds("teams-workspace-approval-strip").is_some());
    click(window, "teams-workspace-approval-strip");
    assert!(window.debug_bounds("teams-approval-ap1").is_some());
    click(window, "teams-detail-close");

    panel.update(window, |panel, cx| {
        let approval = &mut panel.data.approvals[0];
        approval.status = "approved".into();
        approval.delivery_error = Some("delivery failed".into());
        cx.notify();
    });
    draw(window);
    click(window, "teams-workspace-approval-strip");
    assert!(window.debug_bounds("teams-approval-retry-ap1").is_some());
}

#[gpui::test]
fn workspace_tasks_open_reports_by_run_without_leaving_the_conversation(cx: &mut TestAppContext) {
    let (panel, window) = open_workspace(cx);
    panel.update(window, |panel, _| {
        panel.reports_fn = reports_seam(
            vec![ReportRun {
                run_id: "delivery".to_owned(),
                reports: vec![report_file("report-final.md", "/bus/runs/delivery/report-final.md")],
            }],
            Arc::new(AtomicUsize::new(0)),
        );
    });
    let paths = Rc::new(RefCell::new(Vec::new()));
    let sink = paths.clone();
    let _subscription = window.update(|_, cx| {
        cx.subscribe(&panel, move |_, event: &OpenDocumentRequested, _| {
            sink.borrow_mut().push(event.path.clone());
        })
    });
    click(window, "teams-chat-details");
    click(window, "teams-detail-tasks-tab");
    assert!(window.debug_bounds("teams-detail-board").is_some());
    click(window, "teams-detail-reports");
    assert!(window.debug_bounds("teams-report-run-delivery").is_some());
    click(window, "teams-report-0-0");
    assert_eq!(*paths.borrow(), vec![PathBuf::from("/bus/runs/delivery/report-final.md")]);
    assert!(window.debug_bounds("teams-chat-composer").is_some());
}
