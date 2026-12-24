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

fn open_discussion_sidebar(
    cx: &mut TestAppContext,
    list_threads: impl Fn(&str) -> Result<Vec<crate::teams::ThreadInfo>, crate::teams::HubError>
        + Send + Sync + 'static,
    fetches: Arc<std::sync::Mutex<Vec<TeamsFetchQuery>>>,
) -> (Entity<TeamsPanel>, &mut VisualTestContext) {
    let (panel, window) = open_default(cx);
    window.simulate_resize(size(px(1200.), px(900.)));
    let mut alpha = workspace_snapshot();
    let mut alpha_project = alpha.project.clone().unwrap();
    alpha_project.name = "Alpha".into();
    let beta_project = project("beta", "/work/beta");
    alpha.project = Some(alpha_project.clone());
    alpha.all_projects = vec![alpha_project, beta_project.clone()];
    let mut beta = alpha.clone();
    beta.project = Some(beta_project);
    beta.members[0].id = "beta-member".into();
    beta.threads.push(crate::teams::ThreadInfo {
        id: "beta-topic".into(),
        title: "Beta topic".into(),
        ..Default::default()
    });
    beta.threads.push(crate::teams::ThreadInfo {
        id: "created".into(),
        ..Default::default()
    });
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.discussion_sidebar.list_threads = Arc::new(move |_, id| list_threads(id));
        panel.fetch = Arc::new(move |query| {
            let snapshot = if query.project_id.as_deref() == Some("beta") {
                beta.clone()
            } else {
                alpha.clone()
            };
            fetches.lock().unwrap().push(query);
            TeamsFetchResult { endpoint: Some(endpoint()), online: true, snapshot: Ok(snapshot), matches: Vec::new() }
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    (panel, window)
}

#[gpui::test]
fn discussion_sidebar_expands_independently_and_retries_without_changing_conversation(
    cx: &mut TestAppContext,
) {
    let fetches = Arc::new(std::sync::Mutex::new(Vec::new()));
    let lists = Arc::new(AtomicUsize::new(0));
    let requests = lists.clone();
    let (panel, window) = open_discussion_sidebar(cx, move |id| {
        assert_eq!(id, "beta", "the selected team comes from the snapshot");
        if requests.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(crate::teams::HubError::Decode("fixture unavailable".into()));
        }
        Ok(vec![crate::teams::ThreadInfo { id: "review".into(), ..Default::default() }])
    }, fetches.clone());

    assert!(window.debug_bounds("teams-chat-thread-review").is_some());
    click(window, "teams-workspace-disclosure-beta");
    assert!(window.debug_bounds("teams-chat-thread-review").is_some());
    assert!(window.debug_bounds("teams-chat-thread-beta-review").is_none());
    click(window, "teams-retry-discussions-beta");
    assert!(window.debug_bounds("teams-chat-thread-beta-review").is_some());
    click(window, "teams-workspace-disclosure-proj");
    assert!(window.debug_bounds("teams-chat-thread-review").is_none());
    assert!(window.debug_bounds("teams-chat-thread-beta-review").is_some());
    assert!(window.debug_bounds("teams-chat-composer").is_some());

    window.simulate_resize(size(px(520.), px(850.)));
    draw(window);
    draw(window);
    click(window, "teams-workspace-list-toggle");
    window.simulate_keystrokes("tab");
    draw(window);
    let enter = gpui::Keystroke::parse("enter").unwrap();
    window.simulate_event(gpui::KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    window.simulate_event(gpui::KeyUpEvent { keystroke: enter });
    draw(window);
    assert!(window.debug_bounds("teams-chat-thread-review").is_some());
    assert!(window.debug_bounds("teams-workspace-list").is_some());
    click(window, "teams-workspace-disclosure-beta");
    assert!(window.debug_bounds("teams-workspace-list").is_some());
    assert!(window.debug_bounds("teams-chat-thread-beta-review").is_none());
    assert_eq!(fetches.lock().unwrap().len(), 1);
    assert_eq!(lists.load(Ordering::SeqCst), 2);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.selected_project.as_deref(), Some("proj"));
        assert_eq!(panel.selected_thread_id, "general");
    });
    window.executor().advance_clock(POLL_INTERVAL);
    draw(window);
    assert_eq!(lists.load(Ordering::SeqCst), 2, "collapsed teams do not poll");
}

#[gpui::test]
fn discussion_sidebar_targets_channels_and_creation_in_the_clicked_team(cx: &mut TestAppContext) {
    let fetches = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (panel, window) = open_discussion_sidebar(cx, |_| {
        Ok(["review", "beta-topic"].map(|id| crate::teams::ThreadInfo {
            id: id.into(),
            ..Default::default()
        }).to_vec())
    }, fetches.clone());
    click(window, "teams-chat-thread-review");
    click(window, "teams-workspace-disclosure-beta");

    let before = fetches.lock().unwrap().len();
    click(window, "teams-chat-thread-beta-beta-topic");
    let fetches_after_switch = fetches.lock().unwrap();
    let [query] = &fetches_after_switch[before..] else {
        panic!("expected one fetch for the clicked destination");
    };
    assert_eq!(query.project_id.as_deref(), Some("beta"));
    assert_eq!(query.thread_id.as_deref(), Some("beta-topic"));
    drop(fetches_after_switch);

    click(window, "teams-workspace-project-proj");
    assert_eq!(panel.read_with(window, |panel, _| panel.selected_thread_id.clone()), "review");
    click(window, "teams-workspace-project-beta");
    assert_eq!(panel.read_with(window, |panel, _| panel.selected_thread_id.clone()), "beta-topic");
    click(window, "teams-workspace-project-proj");

    let created = Arc::new(std::sync::Mutex::new(None));
    let outcome = created.clone();
    panel.update(window, |panel, _| {
        panel.create_thread_fn = Arc::new(move |project, request, roster| {
            *outcome.lock().unwrap() = Some((
                project.to_owned(),
                request.participant_ids,
                roster.iter().map(|member| member.id.clone()).collect::<Vec<_>>(),
            ));
            Ok(crate::teams::CreateThreadOutcome {
                thread: crate::teams::ThreadInfo { id: "created".into(), title: request.title, ..Default::default() },
                protocol: None,
            })
        });
    });
    click(window, "teams-chat-new-thread-beta");
    draw(window);
    assert!(window.debug_bounds("teams-new-thread-dialog").is_some());
    assert!(window.debug_bounds("teams-new-thread-member-m1").is_none());
    window.simulate_input("New discussion");
    click(window, "teams-new-thread-member-beta-member");
    click(window, "teams-new-thread-confirm");
    assert_eq!(*created.lock().unwrap(), Some((
        "beta".to_owned(),
        vec!["beta-member".to_owned()],
        vec!["beta-member".to_owned()],
    )));
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.selected_project.as_deref(), Some("beta"));
        assert_eq!(panel.selected_thread_id, "created");
    });
}

#[gpui::test]
fn discussion_sidebar_retries_full_snapshot_before_opening_target_roster(cx: &mut TestAppContext) {
    let fetches = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (panel, window) = open_discussion_sidebar(cx, |_| {
        Ok(vec![crate::teams::ThreadInfo { id: "beta-topic".into(), ..Default::default() }])
    }, fetches.clone());
    let attempts = Arc::new(AtomicUsize::new(0));
    let beta_fetches = attempts.clone();
    panel.update(window, |panel, _| {
        let fetch = panel.fetch.clone();
        panel.fetch = Arc::new(move |query| {
            let failed = query.project_id.as_deref() == Some("beta")
                && beta_fetches.fetch_add(1, Ordering::SeqCst) == 0;
            let mut outcome = fetch(query);
            if failed {
                let snapshot = outcome.snapshot.as_mut().unwrap();
                snapshot.project_snapshot_unavailable = true;
                snapshot.members.clear();
                // The lighter endpoint still returned the team's threads.
                assert!(!snapshot.discussion_list_failed && !snapshot.threads.is_empty());
            }
            outcome
        });
    });
    click(window, "teams-workspace-disclosure-beta");
    click(window, "teams-chat-new-thread-beta");
    draw(window);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(window.debug_bounds("teams-chat-thread-beta-topic").is_some());
    assert!(window.debug_bounds("teams-new-thread-roster-feedback").is_some());
    assert!(window.debug_bounds("teams-new-thread-dialog").is_none());

    click(window, "teams-new-thread-roster-retry");
    draw(window);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(fetches.lock().unwrap().last().unwrap().project_id.as_deref(), Some("beta"));
    assert!(window.debug_bounds("teams-new-thread-roster-feedback").is_none());
    assert!(window.debug_bounds("teams-new-thread-dialog").is_some());
    assert!(window.debug_bounds("teams-new-thread-member-beta-member").is_some());
    assert!(window.debug_bounds("teams-new-thread-member-m1").is_none());
}

#[gpui::test]
fn workspace_drawer_overlays_the_conversation_and_reopens_at_the_roster(cx: &mut TestAppContext) {
    use super::super::chat_details::ChatDetailView;

    let (panel, window) = open_workspace(cx);
    let fetches = Arc::new(AtomicUsize::new(0));
    let fetch_count = fetches.clone();
    panel.update(window, |panel, cx| {
        let fetch = panel.fetch.clone();
        panel.fetch = Arc::new(move |query| {
            fetch_count.fetch_add(1, Ordering::SeqCst);
            fetch(query)
        });
        panel.data.members.push(Member {
            id: "other-channel".into(),
            role: "qa".into(),
            state: "offline".into(),
            ..Default::default()
        });
        cx.notify();
    });
    draw(window);

    for (width, sidebar) in [(1200., Some(248.)), (900., Some(216.)), (520., None)] {
        window.simulate_resize(size(px(width), px(900.)));
        draw(window);
        let composer = window.debug_bounds("teams-chat-composer").unwrap();
        assert_eq!(window.debug_bounds("teams-workspace-list").map(|bounds| bounds.size.width), sidebar.map(px));
        assert!(window.debug_bounds("teams-chat-members").is_none());
        click(window, "teams-chat-details");
        let detail = window.debug_bounds("teams-chat-detail").unwrap();
        assert!(detail.left() < composer.right());
        assert_eq!(window.debug_bounds("teams-chat-composer"), Some(composer));
        assert!(window.debug_bounds("teams-group-settings").is_some());
        click(window, "teams-detail-member-other-channel");
        panel.read_with(window, |panel, _| {
            assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Member("other-channel".into())));
            assert!(panel.agent_stream.is_none());
        });
        click(window, "teams-detail-close");
        assert!(window.debug_bounds("teams-chat-detail").is_none());
        click(window, "teams-chat-details");
        panel.read_with(window, |panel, _| {
            assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Members));
        });
        click(window, "teams-detail-close");
    }
    assert_eq!(fetches.load(Ordering::SeqCst), 0);
    click(window, "teams-chat-details");
    click(window, "teams-agent-capsule-other-channel");
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());
    window.update(|window, cx| window.close_dialog(cx));
    draw(window);
    click(window, "teams-group-settings");
    assert!(window.debug_bounds("teams-group-dialog").is_some());
    window.update(|window, cx| window.close_dialog(cx));
    draw(window);
    click(window, "teams-detail-close");
    click(window, "teams-workspace-list-toggle");
    assert_eq!(window.debug_bounds("teams-workspace-list").unwrap().size.width, px(280.));
    assert!(window.debug_bounds("teams-workspace-active-group").is_some());
    assert!(window.debug_bounds("teams-chat-composer").is_some());
    click(window, "teams-chat-thread-general");
    assert!(window.debug_bounds("teams-workspace-list").is_none());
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
        panel.update_member_fn = Arc::new(move |_, project, member, update| {
            let agent = update.agent.as_ref().unwrap();
            let (cli, model) = (&agent.cli, &agent.model);
            requests.lock().unwrap().push((
                project.to_owned(),
                member.to_owned(),
                cli.to_owned(),
                model.to_owned(),
            ));
            Err("fixture rejected".into())
        });
    });
    click(window, "teams-chat-details");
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
            ("proj".into(), "m1".into(), "codex".into(), "new-model".into())
        );
    }
    panel.read_with(window, |panel, _| assert_eq!(panel.data.members[0].model, "current"));

    window.update(|window, cx| window.close_dialog(cx));
    draw(window);
    // Drawer stayed open behind the modal; reuse the same two-click entry path.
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
    let mut initial = workspace_snapshot();
    initial.members[0].state = "offline".into();
    initial.members[0].channel = Some("pty".into());
    let snapshot = Arc::new(std::sync::Mutex::new(initial));
    let server_snapshot = snapshot.clone();
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, reply) in [
            ("409 Conflict", r#"{"ok":false,"error":"fixture rejected"}"#),
            ("200 OK", r#"{"ok":true,"restarted":false,"member":{"cli":"codex","model":"current","channel":"acp"}}"#),
            ("200 OK", r#"{"ok":true,"restarted":false,"member":{"cli":"codex","model":"current","channel":"pty"}}"#),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("PATCH /api/projects/proj/members/m1 "));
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
            let update = serde_json::from_slice::<serde_json::Value>(&body).unwrap();
            if status == "200 OK" {
                let mut data = server_snapshot.lock().unwrap();
                data.members[0].channel = update["channel"].as_str().map(str::to_owned);
                data.members[0].state = "offline".into();
            }
            requests.push(update);
            write!(stream, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
        }
        requests
    });

    let (panel, window) = open_workspace(cx);
    panel.update(window, |panel, cx| {
        let snapshot = snapshot.clone();
        panel.fetch = Arc::new(move |_| TeamsFetchResult {
            endpoint: Some(endpoint.clone()),
            online: true,
            snapshot: Ok(snapshot.lock().unwrap().clone()),
            matches: Vec::new(),
        });
        panel.refresh(cx);
    });
    draw(window);
    click(window, "teams-chat-details");
    click(window, "teams-agent-capsule-m1");
    click(window, "teams-member-agent-channel-acp");
    assert!(window.debug_bounds("teams-member-agent-feedback").is_none());
    let apply_and_wait = |window: &mut VisualTestContext, expected_success: bool| {
        click(window, "teams-member-agent-apply");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            draw(window);
            if panel.read_with(window, |panel, _| {
                panel.member_editor_feedback.as_ref().is_some_and(|feedback| feedback.success == expected_success)
                    && panel.switching_models.is_empty()
            }) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let feedback = panel.read_with(window, |panel, _| {
            panel.member_editor_feedback.as_ref().map(|feedback| feedback.message.clone())
        });
        panic!("expected member settings success={expected_success}, got {feedback:?}");
    };
    apply_and_wait(window, false);
    assert!(window.debug_bounds("teams-member-agent-feedback").is_some());
    panel.read_with(window, |panel, _| {
        let feedback = panel.member_editor_feedback.as_ref().unwrap();
        assert!(!feedback.success);
        assert!(feedback.message.contains("fixture rejected"));
        assert_eq!(panel.data.members[0].channel.as_deref(), Some("pty"));
    });

    apply_and_wait(window, true);
    panel.read_with(window, |panel, _| {
        let feedback = panel.member_editor_feedback.as_ref().unwrap();
        assert!(feedback.success && feedback.message.contains("下次上线生效"));
        assert_eq!(panel.data.members[0].channel.as_deref(), Some("acp"));
    });

    // A live request can reach the Hub after the member goes offline.
    snapshot.lock().unwrap().members[0].state = "idle".into();
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    click(window, "teams-member-agent-channel-pty");
    apply_and_wait(window, true);
    panel.read_with(window, |panel, _| {
        let feedback = panel.member_editor_feedback.as_ref().unwrap();
        assert!(feedback.success && feedback.message.contains("下次上线生效"));
    });
    assert_eq!(
        server.join().unwrap(),
        [
            serde_json::json!({"cli":"codex","model":"current","channel":"acp"}),
            serde_json::json!({"cli":"codex","model":"current","channel":"acp"}),
            serde_json::json!({"cli":"codex","model":"current","channel":"pty"}),
        ]
    );
}

#[gpui::test]
fn workspace_header_keeps_its_controls_at_the_logical_breakpoints(cx: &mut TestAppContext) {
    let (panel, window) = open_workspace(cx);
    panel.update(window, |panel, cx| {
        panel.data.project.as_mut().unwrap().state = "idle".into();
        panel.data.threads[0].title = "这是一条需要截断的频道标题".repeat(8);
        panel.data.approvals = snapshot().approvals;
        panel.data.protocols.push(crate::teams::ThreadProtocol {
            thread_id: "general".into(),
            state: "running".into(),
            ..Default::default()
        });
        cx.notify();
    });
    for width in [439., 440., 520., 759., 760., 1100.] {
        window.simulate_resize(size(px(width), px(900.)));
        draw(window);
        draw(window);
        let header = window.debug_bounds("teams-chat-header").unwrap();
        let channel = window.debug_bounds("teams-chat-header-channel").unwrap();
        let details = window.debug_bounds("teams-chat-details").unwrap();
        let approvals = window.debug_bounds("teams-workspace-approval-strip").unwrap();
        assert!(details.right() <= header.right(), "{width}px");
        assert!(approvals.size.width >= header.size.width, "{width}px");
        assert_eq!(window.debug_bounds("teams-workspace-list-toggle").is_some(), width < 760.);
        if width < 760. {
            let start = window.debug_bounds("teams-workspace-start").unwrap();
            assert_eq!(start.bottom() <= channel.top(), width < 440., "{width}px");
        }
        if width == 1100. {
            let protocol = window.debug_bounds("teams-chat-protocol-status").unwrap();
            assert!(protocol.size.width <= px(160.));
            let composer = window.debug_bounds("teams-chat-composer").unwrap();
            click(window, "teams-chat-details");
            assert_eq!(window.debug_bounds("teams-chat-composer"), Some(composer));
            assert!(composer.size.width >= px(460.));
        }
    }
}

#[gpui::test]
fn workspace_team_overlay_focus_returns_or_enters_selected_channel(cx: &mut TestAppContext) {
    use gpui::{EntityInputHandler as _, Focusable as _};

    let (panel, window) = open_workspace(cx);
    window.simulate_resize(size(px(520.), px(720.)));
    draw(window);
    draw(window);
    click(window, "teams-chat-details");
    let input = window.debug_bounds("teams-chat-input").unwrap();
    click(window, "teams-workspace-list-toggle");
    assert_eq!(window.debug_bounds("teams-chat-input"), Some(input));
    window.update(|window, cx| {
        let search = panel.read(cx).workspace_team_search.as_ref().unwrap().clone();
        assert!(search.read(cx).focus_handle(cx).is_focused(window));
        search.update(cx, |search, cx| {
            search.replace_and_mark_text_in_range(None, "测", None, window, cx);
        });
    });
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-workspace-list").is_some());
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-workspace-list").is_none());
    assert!(window.debug_bounds("teams-chat-detail").is_some());
    window.update(|window, cx| assert!(panel.read(cx).workspace_team_toggle_focus.is_focused(window)));
    click(window, "teams-workspace-list-toggle");
    click(window, "teams-chat-thread-review");
    window.update(|window, cx| {
        let panel = panel.read(cx);
        assert_eq!(panel.selected_thread_id, "review");
        assert!(panel.chat_input.as_ref().unwrap().read(cx).focus_handle(cx).is_focused(window));
    });
}

#[gpui::test]
fn workspace_cross_team_approval_focus_waits_for_snapshot_and_survives_poll(cx: &mut TestAppContext) {
    let (panel, window) = open_workspace(cx);
    let mut beta = workspace_snapshot();
    let destination = project("beta", "/work/beta");
    beta.project = Some(destination.clone());
    beta.all_projects.push(destination.clone());
    beta.approvals = snapshot().approvals;
    beta.approvals[0].project_id = "beta".into();
    beta.approvals[0].command = Some("printf 'approval'".into());
    panel.update(window, |panel, cx| {
        panel.data.all_projects.push(destination);
        panel.fetch = snapshot_fetch(beta);
        panel.open_workspace_approvals("beta".into(), cx);
        assert!(panel.loading);
        assert!(!panel.chat_detail.is_open());
    });
    draw(window);
    window.update(|window, cx| assert!(panel.read(cx).detail_focus.is_focused(window)));
    click(window, "teams-approval-command-toggle-ap1");
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert!(window.debug_bounds("teams-approval-command-body-ap1").is_some());
    window.update(|window, cx| assert!(panel.read(cx).approval_command_focus.is_focused(window)));
}

#[gpui::test]
fn workspace_recipient_modes_stay_together_below_440px_of_composer_content(cx: &mut TestAppContext) {
    let (panel, window) = open_workspace(cx);
    panel.update(window, |panel, cx| {
        let mut second = panel.data.members[0].clone();
        second.id = "second".into();
        panel.data.members.push(second);
        panel.pending_draft_restore = Some("@m1 @second 内容".into());
        cx.notify();
    });
    for (width, stacked) in [(520., false), (439., true)] {
        window.simulate_resize(size(px(width), px(720.)));
        draw(window);
        draw(window);
        let summary = window.debug_bounds("teams-chat-recipients").unwrap();
        let independent = window.debug_bounds("teams-joint-separate").unwrap();
        let joint = window.debug_bounds("teams-joint-joint").unwrap();
        assert_eq!(independent.top(), joint.top());
        assert_eq!(summary.center().y < independent.top(), stacked);
    }
}

#[gpui::test]
fn workspace_approval_command_copies_the_raw_text_and_keeps_short_window_actions_visible(cx: &mut TestAppContext) {
    let (panel, window) = open_workspace(cx);
    let raw = format!("printf '%s' first\n{}\nlast --preserve-this-final-argument", "printf 'long line'\n".repeat(30));
    let mut approvals = snapshot().approvals;
    approvals[0].command = Some(raw.clone());
    approvals[0].pane_id = None;
    let mut second = approvals[0].clone();
    second.id = "ap2".into();
    second.command = Some("second\n--end".into());
    approvals.push(second);
    panel.update(window, |panel, cx| {
        panel.data.approvals = approvals;
        cx.notify();
    });
    window.simulate_resize(size(px(520.), px(360.)));
    draw(window);
    draw(window);
    click(window, "teams-workspace-approval-strip");
    click(window, "teams-approval-command-toggle-ap1");
    assert!(window.debug_bounds("teams-approval-locate-ap1").is_none());
    let drawer = window.debug_bounds("teams-chat-detail").unwrap();
    let command = window.debug_bounds("teams-approval-command-body-ap1").unwrap();
    let allow = window.debug_bounds("teams-approve-ap1").unwrap();
    assert!(command.size.height > px(0.) && command.size.height <= px(180.));
    assert!(allow.bottom() <= drawer.bottom());
    window.simulate_keystrokes("end enter");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.approval_command_scroll.offset().y < px(0.));
        assert!(panel.deciding.is_empty());
    });
    click(window, "teams-approval-copy-command");
    window.update(|_, cx| assert_eq!(cx.read_from_clipboard().unwrap().text().as_deref(), Some(raw.as_str())));
    click(window, "teams-approval-command-toggle-ap1");
    click(window, "teams-approval-command-toggle-ap2");
    assert!(window.debug_bounds("teams-approval-command-body-ap1").is_none());
    assert!(window.debug_bounds("teams-approval-command-body-ap2").is_some());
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
fn cold_start_confirms_once_preserves_the_draft_and_resets_serially(cx: &mut TestAppContext) {
    let (panel, window) = open_workspace(cx);
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("draft.txt"), "attachment").unwrap();
    let mut data = workspace_snapshot();
    data.project.as_mut().unwrap().root = directory.path().to_string_lossy().into_owned();
    let active = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
    data.members[0].last_session_active_at = Some(active.clone());
    data.members[0].last_input_tokens = Some(52_000);
    data.members.push(Member { id: "qa".into(), ..data.members[0].clone() });
    data.members.push(Member { id: "auto".into(), auto_ttl_reset: true, ..data.members[0].clone() });
    let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let reset_calls = calls.clone();
    let send_calls = calls.clone();
    let fail_reset = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let fail = fail_reset.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.cold_start_preference = Default::default();
        panel.reset_chat_session_fn = Arc::new(move |_, project, member| {
            assert_eq!(project, "proj");
            reset_calls.lock().unwrap().push(format!("reset {member}"));
            if member == "qa" && fail.load(Ordering::SeqCst) { Err("fixture reset rejected".into()) } else { Ok(()) }
        });
        panel.send_thread_message_fn = Arc::new(move |project, thread, body, reply, files, _| {
            assert_eq!((project, thread, body, reply), ("proj", "general", "@m1 @qa @auto Draft", Some("original")));
            assert_eq!(files, ["draft.txt"]);
            send_calls.lock().unwrap().push("send".into());
            Ok(None)
        });
        panel.refresh(cx);
    });
    draw(window);
    click(window, "teams-chat-input");
    window.simulate_input("@m1 @qa @auto Draft");
    panel.update(window, |panel, cx| {
        panel.reply = Some(("original".into(), "已知摘要".into()));
        panel.chat_files = vec!["draft.txt".into()];
        cx.notify();
    });
    draw(window);
    let original = panel.update(window, |panel, cx| panel.current_draft_text(cx));
    let assert_draft = |window: &mut VisualTestContext| panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_files, ["draft.txt"]);
        assert_eq!(panel.reply.as_ref().map(|reply| reply.0.as_str()), Some("original"));
    });
    click(window, "teams-chat-send");
    assert!(window.debug_bounds("teams-cold-start-dialog").is_some());
    assert!(window.debug_bounds("teams-cold-start-member-m1").is_some());
    assert!(window.debug_bounds("teams-cold-start-member-qa").is_some());
    assert!(window.debug_bounds("teams-cold-start-member-auto").is_none());
    click(window, "teams-cold-start-cancel");
    assert!(calls.lock().unwrap().is_empty());
    assert_draft(window);
    panel.update(window, |panel, cx| assert_eq!(panel.current_draft_text(cx), original));

    click(window, "teams-chat-send");
    click(window, "teams-cold-start-reset-send");
    assert_eq!(*calls.lock().unwrap(), ["reset m1", "reset qa"]);
    assert_draft(window);
    calls.lock().unwrap().clear();
    fail_reset.store(false, Ordering::SeqCst);
    click(window, "teams-chat-send");
    click(window, "teams-cold-start-reset-send");
    assert_eq!(*calls.lock().unwrap(), ["reset m1", "reset qa", "send"]);
}

#[gpui::test]
fn cold_start_uses_explicit_team_mentions_before_defaulting_in_a_protocol_channel(cx: &mut TestAppContext) {
    let (panel, window) = open_workspace(cx);
    let mut data = workspace_snapshot();
    let active = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
    data.members[0].last_session_active_at = Some(active);
    data.members[0].last_input_tokens = Some(52_000);
    data.members.push(Member { id: "dev".into(), ..data.members[0].clone() });
    data.members.push(Member { id: "qa".into(), ..data.members[0].clone() });
    let thread = data.threads.iter_mut().find(|thread| thread.id == "review").unwrap();
    thread.default_target_id = Some("m1".into());
    thread.members.push("dev".into());
    data.protocols.push(crate::teams::ThreadProtocol {
        thread_id: "review".into(),
        state: "active".into(),
        participants: [("m1".into(), "lead".into()), ("dev".into(), "dev".into())].into(),
        ..Default::default()
    });

    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let resets = events.clone();
    let sends = events.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.cold_start_preference = Default::default();
        panel.reset_chat_session_fn = Arc::new(move |_, project, member| {
            assert_eq!(project, "proj");
            resets.lock().unwrap().push(format!("reset {member}"));
            Ok(())
        });
        panel.send_thread_message_fn = Arc::new(move |_, thread, body, _, _, _| {
            assert_eq!(thread, "review");
            sends.lock().unwrap().push(body.to_owned());
            Ok(None)
        });
        panel.refresh(cx);
    });
    draw(window);
    click(window, "teams-chat-thread-review");

    let send = |window: &mut VisualTestContext, body: &str| {
        panel.update_in(window, |panel, window, cx| {
            panel.chat_input.as_ref().unwrap().update(cx, |input, cx| input.set_value(body, window, cx));
        });
        draw(window);
        click(window, "teams-chat-send");
    };

    send(window, "@qa outside the channel");
    assert!(window.debug_bounds("teams-cold-start-dialog").is_none());
    assert_eq!(*events.lock().unwrap(), ["@qa outside the channel"]);

    send(window, "@qa @dev review this");
    assert!(window.debug_bounds("teams-cold-start-member-dev").is_some());
    assert!(window.debug_bounds("teams-cold-start-member-m1").is_none());
    assert!(window.debug_bounds("teams-cold-start-member-qa").is_none());
    click(window, "teams-cold-start-reset-send");

    send(window, "Use the default target");
    assert!(window.debug_bounds("teams-cold-start-member-m1").is_some());
    assert!(window.debug_bounds("teams-cold-start-member-dev").is_none());
    click(window, "teams-cold-start-reset-send");
    assert_eq!(*events.lock().unwrap(), [
        "@qa outside the channel", "reset dev", "@qa @dev review this",
        "reset m1", "Use the default target",
    ]);
}

#[gpui::test]
fn workspace_dismiss_approval_posts_once_and_removes_the_card(cx: &mut TestAppContext) {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = HubEndpoint { url: format!("http://{}", listener.local_addr().unwrap()) };
    let dismissed = Arc::new(AtomicBool::new(false));
    let recorded = dismissed.clone();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut request = String::new();
        reader.read_line(&mut request).unwrap();
        assert!(request.starts_with("POST /api/projects/proj/approvals/ap1/dismiss "), "{request}");
        let mut length = 0;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            if header.trim().is_empty() { break; }
            if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        assert_eq!(body, b"{}");
        recorded.store(true, Ordering::SeqCst);
        write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 11\r\n\r\n{{\"ok\":true}}").unwrap();
    });
    let (panel, window) = open_workspace(cx);
    let mut data = workspace_snapshot();
    data.approvals = snapshot().approvals;
    data.approvals[0].delivery = Some(crate::teams::ApprovalDelivery { state: "delivery_failed".into(), ..Default::default() });
    data.project.as_mut().unwrap().pending_approvals = 1;
    data.all_projects = vec![data.project.clone().unwrap()];
    panel.update(window, |panel, cx| {
        let dismissed = dismissed.clone();
        panel.fetch = Arc::new(move |_| {
            let mut snapshot = data.clone();
            if dismissed.load(Ordering::SeqCst) {
                snapshot.approvals.clear();
                snapshot.project.as_mut().unwrap().pending_approvals = 0;
                snapshot.all_projects[0].pending_approvals = 0;
            }
            TeamsFetchResult { endpoint: Some(endpoint.clone()), online: true, snapshot: Ok(snapshot), matches: vec![] }
        });
        panel.refresh(cx);
    });
    draw(window);
    click(window, "teams-workspace-approval-strip");
    click(window, "teams-approval-dismiss-ap1");
    for _ in 0..50 {
        draw(window);
        if panel.read_with(window, |panel, _| panel.data.approvals.is_empty()) { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(dismissed.load(Ordering::SeqCst));
    server.join().unwrap();
    panel.read_with(window, |panel, _| {
        assert!(panel.data.approvals.is_empty());
        assert_eq!(panel.data.all_projects[0].pending_approvals, 0);
    });
    assert!(window.debug_bounds("teams-approval-ap1").is_none());
    assert!(window.debug_bounds("teams-workspace-approval-strip").is_none());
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
    click(window, "teams-detail-tasks");
    assert!(window.debug_bounds("teams-detail-board").is_some());
    click(window, "teams-detail-reports");
    assert!(window.debug_bounds("teams-report-run-delivery").is_some());
    click(window, "teams-report-0-0");
    assert_eq!(*paths.borrow(), vec![PathBuf::from("/bus/runs/delivery/report-final.md")]);
    assert!(window.debug_bounds("teams-chat-composer").is_some());
}
