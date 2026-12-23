//! Delivery progress and the independent backlog count in the Teams overview.

use super::*;
use crate::i18n::UiLanguage;
use crate::teams::{ApprovalConfig, ApprovalEscalation, Member, Message as TeamMessage, Run};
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
    assert!(window.debug_bounds("teams-member-menu-focus-m1").is_none());
    assert!(window.debug_bounds("teams-member-menu-leave-m1").is_some());
    assert!(window.debug_bounds("teams-member-menu-dismiss-m1").is_some());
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

    close_member_menu(&panel, window);
    let row = window.debug_bounds("teams-member-m1").unwrap();
    window.simulate_click(row.center(), Modifiers::default());
    draw(window);
    assert!(events.borrow().is_empty());
    click_control(window, "teams-detail-focus-pane");
    draw(window);
    assert_eq!(*events.borrow(), vec![(7, Some(1))]);
    assert!(
        window.debug_bounds("teams-member-menu").is_none(),
        "row focus keeps the menu closed"
    );
}


fn global_teams() -> TeamsFetch {
    let mut stopped = project("a", "/other/a");
    stopped.state = "stopped".into();
    stopped.group = Some("other".into());
    let mut first = project("z", "/other/z");
    first.name = "Bravo".into();
    let mut second = project("b", "/other/b");
    second.name = "Charlie".into();
    let projects = vec![stopped, second, first];
    Arc::new(move |query| TeamsFetchResult {
        endpoint: Some(endpoint()),
        online: true,
        snapshot: Ok(TeamsSnapshot {
            project: projects.iter().find(|p| Some(&p.id) == query.project_id.as_ref()).cloned(),
            all_projects: projects.clone(),
            ..Default::default()
        }),
        matches: vec![],
    })
}

#[gpui::test]
fn global_picker_orders_by_activity_then_name_and_keeps_choice_until_cwd_changes(cx: &mut TestAppContext) {
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        assert_eq!(panel.segment, Segment::Messages);
        panel.fetch = global_teams();
        panel.set_active(true, Some("/unrelated".into()), cx);
    });
    draw(window);
    let first = window.debug_bounds("teams-project-z").unwrap().origin.y;
    let second = window.debug_bounds("teams-project-b").unwrap().origin.y;
    let stopped = window.debug_bounds("teams-project-a").unwrap().origin.y;
    assert!(first < second && second < stopped);
    assert!(window.debug_bounds("teams-create-empty").is_some());
    click_control(window, "teams-project-z");
    draw(window);
    assert!(window.debug_bounds("teams-chat-back").is_some());
    panel.update(window, |panel, cx| {
        panel.set_context(Some(17), None, None);
        panel.set_active(true, Some("/unrelated".into()), cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.selected_project.as_deref(), Some("z"));
        assert_eq!(panel.data.project.as_ref().unwrap().id, "z");
        assert!(panel.in_conversation);
    });
    panel.update(window, |panel, cx| panel.set_active(true, Some("/elsewhere".into()), cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.project_pinned);
        assert!(panel.selected_project.is_none());
    });
}

#[gpui::test]
fn reused_numeric_pane_id_drops_legacy_owner_through_panel_fetch(cx: &mut TestAppContext) {
    use super::super::fetch::route_poll;
    use super::super::route::{RootHealthMap, RouteOutcome};

    let (panel, window) = open_default(cx);
    let phase = Arc::new(AtomicUsize::new(0));
    let fetch_phase = phase.clone();
    let pane_instance = gpui::EntityId::from(1);
    let replacement = gpui::EntityId::from(2);
    panel.update(window, |panel, cx| {
        panel.fetch = Arc::new(move |query| {
            let mut owner = project("owner", "/other/owner");
            owner.member_bindings = match fetch_phase.load(Ordering::SeqCst) {
                0 => Some(vec![crate::teams::MemberBinding { pane_id: Some(42), worktree: None }]),
                1 => None,
                _ => Some(Vec::new()),
            };
            let all_projects = vec![owner.clone()];
            let (routed, _) = route_poll(&query, None, &all_projects, |_, _| RootHealthMap::default());
            TeamsFetchResult {
                endpoint: None,
                online: true,
                snapshot: Ok(TeamsSnapshot {
                    project: matches!(routed.outcome, RouteOutcome::Selected { .. }).then_some(owner),
                    all_projects,
                    ..Default::default()
                }),
                matches: routed.matches,
            }
        });
        panel.set_context(Some(42), Some(pane_instance), None);
        panel.set_active(true, Some("/elsewhere".into()), cx);
    });
    let selected = |window: &mut gpui::VisualTestContext| {
        draw(window);
        panel.read_with(window, |panel, _| panel.selected_project.clone())
    };
    assert_eq!(selected(window).as_deref(), Some("owner"));

    phase.store(1, Ordering::SeqCst);
    panel.update(window, |panel, cx| panel.refresh(cx));
    assert_eq!(selected(window).as_deref(), Some("owner"));

    phase.store(2, Ordering::SeqCst);
    panel.update(window, |panel, cx| panel.refresh(cx));
    assert_eq!(selected(window), None);
    phase.store(1, Ordering::SeqCst);
    panel.update(window, |panel, cx| panel.refresh(cx));
    assert_eq!(selected(window), None, "an empty list clears a prior legacy owner");

    phase.store(0, Ordering::SeqCst);
    panel.update(window, |panel, cx| panel.refresh(cx));
    assert_eq!(selected(window).as_deref(), Some("owner"));
    phase.store(1, Ordering::SeqCst);
    panel.update(window, |panel, cx| {
        panel.set_context(Some(42), Some(replacement), None);
        panel.set_active(true, Some("/elsewhere".into()), cx);
    });
    assert_eq!(selected(window), None, "a different pane instance reused id 42");
}

#[gpui::test]
fn global_start_is_scoped_to_the_target_and_only_enters_chat_on_success(cx: &mut TestAppContext) {
    let (panel, window) = open_default(cx);
    let calls = Arc::new(AtomicUsize::new(0));
    let starts = calls.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = global_teams();
        panel.start_fn = Arc::new(move |_, id, options| {
            assert_eq!(id, "a");
            assert_eq!(options.coordinator_pane_id, None);
            assert_eq!(options.group.as_deref(), Some("other"));
            assert!(options.spawn_coordinator);
            if starts.fetch_add(1, Ordering::SeqCst) == 0 {
                Err("启动失败".into())
            } else {
                Ok(())
            }
        });
        panel.set_context(Some(17), None, Some("unrelated".into()));
        panel.set_active(true, Some("/unrelated".into()), cx);
    });
    draw(window);
    click_control(window, "teams-project-a");
    draw(window);
    assert!(window.debug_bounds("teams-control-error").is_some());
    assert!(window.debug_bounds("teams-chat-back").is_none());
    click_control(window, "teams-start-team");
    draw(window);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(window.debug_bounds("teams-chat-back").is_some());
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.selected_project.as_deref(), Some("a"));
        assert_eq!(panel.segment, Segment::Messages);
    });
}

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

#[test]
fn progress_summary_is_one_plain_chinese_sentence_for_each_state() {
    let zh = UiLanguage::ZhCn;
    let config = ApprovalConfig::default();
    let working = vec![Member {
        id: "be".into(),
        role: "研发".into(),
        state: "running".into(),
        ..Member::default()
    }];
    let jobs = vec![
        job("job0", "准备", "done"),
        job("job1", "原生团队面板", "running"),
    ];
    assert_eq!(
        format::progress_summary(zh, &jobs, &[], &working, &config, 0, false),
        "正在推进「原生团队面板」 · 已完成 1/2"
    );
    assert_eq!(
        format::progress_summary(zh, &jobs, &[], &working, &config, 2, false),
        "有 2 项操作等待确认"
    );
    assert_eq!(
        format::progress_summary(zh, &jobs, &[], &working, &config, 0, true),
        "团队进程离线 · 当前显示本地快照"
    );
    assert_eq!(
        format::progress_summary(
            zh,
            &[job("f", "构建", "failed")],
            &[],
            &working,
            &config,
            0,
            false
        ),
        "有 1 项任务失败，待处理"
    );
    assert_eq!(
        format::progress_summary(
            zh,
            &[job("a", "签收", "assigned")],
            &[],
            &working,
            &config,
            0,
            false
        ),
        "有 1 项任务待签收"
    );
    assert_eq!(
        format::progress_summary(
            zh,
            &[job("q", "排队", "queued")],
            &[],
            &working,
            &config,
            0,
            false
        ),
        "有 1 项任务排队等待"
    );
    assert_eq!(
        format::progress_summary(
            zh,
            &[job("r", "评审", "review")],
            &[],
            &working,
            &config,
            0,
            false
        ),
        "有 1 项成果等待评审"
    );
    assert_eq!(
        format::progress_summary(
            zh,
            &[job("d", "完成", "done")],
            &[],
            &working,
            &config,
            0,
            false
        ),
        "本轮任务已全部完成"
    );
    assert_eq!(
        format::progress_summary(zh, &[], &[], &working, &config, 0, false),
        "团队工作中"
    );
    let idle = vec![Member {
        id: "fe".into(),
        role: "前端".into(),
        state: "idle".into(),
        ..Member::default()
    }];
    assert_eq!(
        format::progress_summary(zh, &[], &[], &idle, &config, 0, false),
        "团队空闲"
    );
}

#[test]
fn station_labels_channels_and_message_sanitizing_are_plain() {
    let zh = UiLanguage::ZhCn;
    let mut engine = ApprovalConfig::default();
    engine.approval_engine.state = "online".into();
    let approver = Member {
        id: "approver".into(),
        role: "审批员".into(),
        state: "idle".into(),
        is_approver: true,
        ..Member::default()
    };
    assert_eq!(
        format::station_state(&approver, &engine),
        format::StationState::Idle
    );
    assert_eq!(
        format::member_status_label(zh, &approver, &engine),
        "引擎在线"
    );
    let busy_approver = Member {
        state: "running".into(),
        ..approver.clone()
    };
    assert_eq!(
        format::station_state(&busy_approver, &engine),
        format::StationState::Working
    );
    assert_eq!(
        format::station_state_label(zh, format::StationState::Working),
        "工作中"
    );
    let pending = Member {
        state: "assigned".into(),
        ..Member::default()
    };
    assert_eq!(
        format::station_state(&pending, &ApprovalConfig::default()),
        format::StationState::Pending
    );
    assert_eq!(
        format::station_state_label(zh, format::StationState::Pending),
        "待处理"
    );
    let quota_paused = Member {
        state: "quota_paused".into(),
        ..Member::default()
    };
    assert_eq!(
        format::station_state(&quota_paused, &ApprovalConfig::default()),
        format::StationState::Pending
    );
    let offline = Member {
        state: "offline".into(),
        ..Member::default()
    };
    assert_eq!(
        format::station_state(&offline, &ApprovalConfig::default()),
        format::StationState::OfflineOrLeave
    );
    let on_leave = Member {
        state: "idle".into(),
        on_leave: true,
        ..Member::default()
    };
    assert_eq!(
        format::station_state(&on_leave, &ApprovalConfig::default()),
        format::StationState::OfflineOrLeave
    );
    assert_eq!(
        format::station_state_label(zh, format::StationState::OfflineOrLeave),
        "离线/冻结"
    );
    for (key, chinese) in [
        (Message::WorkspaceTeamsStopMember, "离线"),
        (Message::WorkspaceTeamsFreezeMember, "冻结"),
        (Message::WorkspaceTeamsFrozen, "冻结"),
        (Message::WorkspaceTeamsRemoveMember, "移除"),
        (Message::WorkspaceTeamsAdoptPane, "接入当前终端"),
    ] {
        assert_eq!(zh.text(key), chinese);
    }
    let idle = Member {
        state: "idle".into(),
        ..Member::default()
    };
    assert_eq!(
        format::station_state_label(
            zh,
            format::station_state(&idle, &ApprovalConfig::default())
        ),
        "空闲"
    );

    assert_eq!(
        format::member_channel_label(zh, &Member::default()),
        "终端"
    );
    let rpc = Member {
        rpc: true,
        cli: "pi".into(),
        ..Member::default()
    };
    assert_eq!(format::member_channel_label(zh, &rpc), "RPC");
    let acp = Member {
        rpc: true,
        cli: "claude".into(),
        ..Member::default()
    };
    assert_eq!(format::member_channel_label(zh, &acp), "ACP");

    assert_eq!(format::approval_mode_label(zh, "auto-all"), "完全放行");
    assert_eq!(format::approval_mode_label(zh, "auto-safe"), "自动安全");
    assert_eq!(format::approval_mode_label(zh, "smart"), "智能审批");
    assert_eq!(format::approval_mode_label(zh, "manual"), "手动确认");

    let members = vec![
        Member {
            id: "pm".into(),
            role: "产品经理".into(),
            is_coordinator: true,
            cli: "claude".into(),
            model: "claude-sonnet-4".into(),
            ..Member::default()
        },
        Member {
            id: "be".into(),
            role: "研发".into(),
            cli: "codex".into(),
            model: "default".into(),
            ..Member::default()
        },
    ];
    assert_eq!(
        format::primary_model_label(zh, &members).as_deref(),
        Some("claude · claude-sonnet-4")
    );
    assert_eq!(
        format::primary_model_label(zh, &members[1..]).as_deref(),
        Some("codex · 默认模型")
    );
    assert_eq!(format::primary_model_label(zh, &[]), None);

    assert_eq!(format::message_kind_label(zh, "dispatch"), "派发");
    assert_eq!(format::message_kind_label(zh, "merge_failed"), "合并");
    assert_eq!(format::message_kind_label(zh, "custom_raw_kind"), "动态");
    assert_eq!(format::participant_label(zh, &members, "be"), "研发 · be");
    assert_eq!(format::participant_label(zh, &members, "system"), "系统");
    assert_eq!(format::participant_label(zh, &members, "merge-worker"), "合并助手");

    let body = "已完成 (rework_count=2, turn_epoch: 7) obligation=job1 \
                lease_expires_at=2026-12-14 schemaVersion=2 下一步提交简报";
    let cleaned = format::sanitize_message_body(body, zh);
    for hidden in ["rework_count", "turn_epoch", "obligation", "lease", "schemaVersion"] {
        assert!(!cleaned.contains(hidden), "leaked {hidden}: {cleaned}");
    }
    assert!(cleaned.contains("已完成"), "kept the useful text: {cleaned}");
    assert!(cleaned.contains("下一步提交简报"), "kept the useful text: {cleaned}");
    assert_eq!(
        format::sanitize_message_body("rework_count=2 turn_epoch=7", zh),
        "（内部协议消息已隐藏）"
    );

    let orch_noise = TeamMessage {
        id: "n1".into(),
        kind: "dispatch".into(),
        body: "[orch · job dev-1] 待签收".into(),
        ..TeamMessage::default()
    };
    assert!(format::is_noise_message(&orch_noise, zh));
    let json_noise = TeamMessage {
        id: "n2".into(),
        kind: "system".into(),
        body: r#"{"obligation_id":"1","turn_epoch":2}"#.into(),
        ..TeamMessage::default()
    };
    assert!(format::is_noise_message(&json_noise, zh));
    let real_chat = TeamMessage {
        id: "c1".into(),
        kind: "chat".into(),
        body: "方案 A 更稳妥，先按这个推进。".into(),
        ..TeamMessage::default()
    };
    assert!(!format::is_noise_message(&real_chat, zh));
}

#[gpui::test]
fn overview_shows_compact_status_bar_merged_progress_and_four_state_stations(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    data.approvals.clear();
    data.members = vec![
        Member {
            id: "pm".into(),
            role: "主控".into(),
            state: "running".into(),
            pane_id: Some(1),
            window_id: Some(1),
            is_coordinator: true,
            cli: "claude".into(),
            model: "claude-sonnet-4".into(),
            ..Member::default()
        },
        Member {
            id: "be".into(),
            role: "研发".into(),
            state: "idle".into(),
            pane_id: Some(2),
            window_id: Some(1),
            rpc: true,
            cli: "codex".into(),
            model: "gpt-5".into(),
            ..Member::default()
        },
        Member {
            id: "fe".into(),
            role: "前端".into(),
            state: "assigned".into(),
            pane_id: Some(3),
            window_id: Some(1),
            rpc: true,
            cli: "pi".into(),
            model: "default".into(),
            ..Member::default()
        },
        Member {
            id: "off1".into(),
            role: "测试".into(),
            state: "offline".into(),
            ..Member::default()
        },
        Member {
            id: "leave1".into(),
            role: "设计师".into(),
            state: "idle".into(),
            on_leave: true,
            ..Member::default()
        },
    ];
    data.jobs = vec![job("j1", "原生团队面板", "running")];
    data.approval_config = ApprovalConfig {
        mode: "auto-all".into(),
        approval_mode: "auto-all".into(),
        escalation: ApprovalEscalation {
            timeout_sec: 120,
            unattended_mode: false,
            effective_sec: 120,
            timeout_action: "deny".into(),
        },
        ..ApprovalConfig::default()
    };
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    assert!(window.debug_bounds("teams-overview-status-bar").is_some());
    assert!(window.debug_bounds("teams-settings-button").is_some());
    assert!(window.debug_bounds("teams-approval-mode").is_some());
    assert!(window.debug_bounds("teams-common-params").is_none(), "common params moved into settings dialog");
    assert!(window.debug_bounds("teams-approval-engine").is_none(), "duplicate approval strip removed");

    let run_progress = window.debug_bounds("teams-run-progress").expect("run progress card");
    let summary = window.debug_bounds("teams-progress-summary").expect("merged summary");
    assert!(summary.top() >= run_progress.top() && summary.bottom() <= run_progress.bottom());

    let panel_body = window.debug_bounds("teams-panel-body").expect("panel body");
    let station_title =
        window.debug_bounds("teams-station-overview-title").expect("station title");
    assert!(
        station_title.left() >= panel_body.left() + px(12.0),
        "station overview must have clean left breathing room: title={station_title:?} body={panel_body:?}"
    );
    assert!(window.debug_bounds("teams-station-overview").is_some());
    assert!(window.debug_bounds("teams-station-counts").is_some());
    assert!(window.debug_bounds("teams-member-channel-pm").is_some());
    assert!(window.debug_bounds("teams-member-channel-be").is_some());
    assert!(window.debug_bounds("teams-member-channel-fe").is_some());
    assert!(window.debug_bounds("teams-member-state-pm").is_some());
    assert!(window.debug_bounds("teams-member-state-be").is_some());
    assert!(window.debug_bounds("teams-member-state-fe").is_some());
    assert!(window.debug_bounds("teams-offline-members-toggle").is_some());
    assert!(window.debug_bounds("teams-member-off1").is_none(), "offline group collapsed by default");
    assert!(window.debug_bounds("teams-member-leave1").is_none(), "on-leave group collapsed by default");

    let toggle = window.debug_bounds("teams-offline-members-toggle").unwrap();
    window.simulate_click(toggle.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-member-off1").is_some());
    assert!(window.debug_bounds("teams-member-leave1").is_some());
}

#[test]
fn chat_keeps_markdown_structure_when_filtering_internal_fields() {
    let body = "## 标题\n\n**加粗** *强调* `代码` [文档](https://example.org)\n\n- 项目\n  1. 子项\n\n```rust\n    let values = [];\n```\n\n|列|\n|---|\n|值|";
    assert_eq!(format::sanitize_message_body(body, UiLanguage::ZhCn), body);
}

#[gpui::test]
fn messages_render_timeline_with_plain_labels(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = snapshot();
    data.approvals.clear();
    data.members = vec![
        Member {
            id: "pm".into(),
            role: "产品经理".into(),
            state: "running".into(),
            ..Member::default()
        },
        Member {
            id: "be".into(),
            role: "研发".into(),
            state: "idle".into(),
            ..Member::default()
        },
    ];
    data.recent_messages = vec![
        TeamMessage {
            seq: 1,
            id: "msg-plain".into(),
            sender_ctx_tokens: None,
            sender_ctx_limit: None,
            attachments: vec![],
            thread_id: "general".into(),
            from_id: "pm".into(),
            to_id: "be".into(),
            kind: "dispatch".into(),
            body: "已分派 (rework_count=2) 任务：搭建面板".into(),
            status: "delivered".into(),
            receipts_json: None,
            reply_to: None,
            created_at: Some("2026-12-07T14:34:12.248Z".into()),
            ..Default::default()
        },
        TeamMessage {
            seq: 2,
            id: "msg-internal".into(),
            sender_ctx_tokens: None,
            sender_ctx_limit: None,
            attachments: vec![],
            thread_id: "general".into(),
            from_id: "system".into(),
            to_id: "pm".into(),
            kind: "system".into(),
            body: "obligation=job1 lease_expires_at=2026-12-14".into(),
            status: "delivered".into(),
            receipts_json: None,
            reply_to: None,
            created_at: Some("2026-12-07T14:35:12.248Z".into()),
            ..Default::default()
        },
        TeamMessage {
            seq: 3,
            id: "msg-merge".into(),
            sender_ctx_tokens: None,
            sender_ctx_limit: None,
            attachments: vec![],
            thread_id: "general".into(),
            from_id: "merge-worker".into(),
            to_id: "pm".into(),
            kind: "merge_failed".into(),
            body: "合并失败，需要返工\n第二行\n第三行\n第四行".into(),
            status: "delivered".into(),
            receipts_json: None,
            reply_to: None,
            created_at: Some("2026-12-07T14:36:12.248Z".into()),
            ..Default::default()
        },
    ];
    panel.update(window, |panel, _| panel.fetch = snapshot_fetch(data));
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    let messages = window.debug_bounds("teams-segment-messages").unwrap();
    window.simulate_click(messages.center(), Modifiers::default());
    draw(window);
    let thread_tab = window.debug_bounds("teams-chat-thread-general").unwrap();
    window.simulate_click(thread_tab.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-message-msg-plain").is_some());
    assert!(
        window.debug_bounds("teams-message-msg-internal").is_none(),
        "pure internal protocol noise is filtered out of group chat"
    );
    assert!(window.debug_bounds("teams-message-msg-merge").is_some());
    assert!(window.debug_bounds("teams-message-kind-msg-merge").is_some());
    let card = window.debug_bounds("teams-message-msg-merge").unwrap();
    window.simulate_click(card.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-message-full-msg-merge").is_some());
}

#[gpui::test]
fn explicit_selection_survives_a_missing_project_and_shows_a_hint(cx: &mut TestAppContext) {
    let (panel, window) = open_default(cx);
    let all = vec![project("alpha", "/work/alpha"), project("beta", "/work/beta")];
    let mut initial = TeamsSnapshot::default();
    initial.project = Some(all[0].clone());
    initial.all_projects = all.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(initial);
        panel.set_active(true, None, cx);
    });
    draw(window);
    // A manual pick pins alpha as the explicit selection intent.
    panel.update(window, |panel, cx| panel.switch_project("alpha".to_owned(), cx));
    draw(window);

    let mut missing = TeamsSnapshot::default();
    missing.all_projects = vec![all[1].clone()];
    missing.missing_project = Some("alpha".to_owned());
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(missing);
        panel.refresh(cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.selected_project.as_deref(), Some("alpha"));
        assert!(panel.project_pinned);
        assert!(panel.data.project.is_none());
    });
    assert!(window.debug_bounds("teams-selection-missing").is_some());
    assert!(window.debug_bounds("teams-project-beta").is_some());

    panel.update(window, |panel, cx| panel.set_active(true, Some("/other".into()), cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.selected_project.as_deref(), Some("alpha"));
        assert!(panel.project_pinned);
    });
}

#[gpui::test]
fn ambiguous_same_root_shows_options_instead_of_picking_api_order(cx: &mut TestAppContext) {
    let (panel, window) = open_default(cx);
    let mut data = TeamsSnapshot::default();
    data.all_projects = vec![project("first", "/work/shared"), project("second", "/work/shared")];
    data.ambiguous_projects = vec!["first".to_owned(), "second".to_owned()];
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, Some("/work/shared/src".into()), cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.data.project.is_none());
        assert_eq!(panel.selected_project, None);
    });
    assert!(window.debug_bounds("teams-route-ambiguous").is_some());
    assert!(window.debug_bounds("teams-project-first").is_some());
    assert!(window.debug_bounds("teams-project-second").is_some());
}
