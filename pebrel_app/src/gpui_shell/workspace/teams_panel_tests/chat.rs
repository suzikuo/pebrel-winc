//! Native group chat ("群聊") GPUI tests: discussion switching, creating a
//! protocol thread, noise filtering, @member/all sending, and decision ("拍板")
//! with draft-preserving failure protection.

use super::*;
use crate::teams::{CreateThreadOutcome, ProtocolCurrentState, ThreadInfo, ThreadProtocol};

#[path = "cards.rs"]
mod cards;
#[path = "chat_details.rs"]
mod chat_details;
#[path = "chat_member_identity.rs"]
mod chat_member_identity;

#[gpui::test]
fn placeholder_prefers_hub_then_latest_speaker_moderator_lead_pm_and_roster(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| {
        panel.data = chat_snapshot();
        panel.selected_thread_id = "review-arch".into();
        let ids = ["dev", "pm", "lead", "mod", "qa", "ops"];
        panel.data.members = ids.iter().map(|id| member(id, "idle", false, Some(7))).collect();
        panel.data.members[2].role = "CEO".into();
        panel.data.protocols[0].participants =
            ids.iter().map(|id| (id.to_string(), "member".into())).collect();
        panel.data.protocols[0].moderator = Some("mod".into());
        panel.data.threads[1].members = ids.iter().rev().map(|id| id.to_string()).collect();
        panel.data.threads[1].default_target_id = Some("lead".into());
        panel.data.thread_messages.clear();
        panel.data.recent_messages = ["dev", "qa", "human"]
            .into_iter()
            .map(|from| TeamMessage {
                thread_id: "review-arch".into(),
                from_id: from.into(),
                ..message()
            })
            .collect();
        panel.data.recent_messages.push(message());
        assert_eq!(panel.chat_placeholder(), "发给 CEO · lead（输入 @ 切换对象或 @全员）");
        panel.data.threads[1].pinned_target_id = Some("dev".into());
        assert!(panel.chat_placeholder().contains("已固定"));
        panel.data.members[0].on_leave = true;
        assert!(!panel.chat_placeholder().contains("已固定"));
        panel.data.members[0].on_leave = false;
        panel.data.threads[1].pinned_target_id = Some("outside".into());
        assert!(!panel.chat_placeholder().contains("已固定"));
        panel.data.threads[1].default_target_id = None;
        for i in [4, 3, 2, 1, 5, 0] {
            let name = format::member_name(&panel.data.members[i]);
            assert_eq!(panel.chat_placeholder(), format!("发给 {name}（输入 @ 切换对象或 @全员）"));
            panel.data.members[i].state = "offline".into();
        }
        assert_eq!(panel.chat_placeholder(), "输入消息…（输入 @ 指定成员或 @全员）");
    });
}

fn chat_snapshot() -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.members = vec![
        Member {
            id: "pm".to_owned(),
            role: "产研主管".to_owned(),
            state: "running".to_owned(),
            is_coordinator: true,
            ..Member::default()
        },
        Member {
            id: "dev".to_owned(),
            role: "研发".to_owned(),
            state: "idle".to_owned(),
            ..Member::default()
        },
    ];
    data.threads = vec![
        ThreadInfo {
            id: "general".to_owned(),
            title: "general".to_owned(),
            kind: "team".to_owned(),
            ..ThreadInfo::default()
        },
        ThreadInfo {
            id: "review-arch".to_owned(),
            title: "架构方案评审".to_owned(),
            kind: "protocol".to_owned(),
            ..ThreadInfo::default()
        },
    ];
    data.protocols = vec![ThreadProtocol {
        thread_id: "review-arch".to_owned(),
        state: "reviewing".to_owned(),
        participants: [("pm".into(), "review".into()), ("dev".into(), "impl".into())].into(),
        revision: 3,
        paused: false,
        protocol: "review-pair".to_owned(),
        title: Some("架构方案评审".to_owned()),
        terminals: vec!["approved".to_owned(), "aborted".to_owned()],
        current: ProtocolCurrentState {
            terminal: false,
            owners: vec!["pm".to_owned()],
            ..ProtocolCurrentState::default()
        },
        ..ThreadProtocol::default()
    }];
    data.threads.push(ThreadInfo {
        id: "run:build".into(),
        kind: "team".into(),
        ..Default::default()
    });
    data.threads.push(ThreadInfo {
        id: "pipeline".into(),
        kind: "run".into(),
        ..Default::default()
    });
    data.protocols.push(ThreadProtocol { thread_id: "run:review".into(), ..Default::default() });
    data.recent_messages = vec![
        TeamMessage {
            id: "run-note".into(),
            thread_id: "run:other".into(),
            body: "internal".into(),
            ..Default::default()
        },
        TeamMessage {
            id: "mine".into(),
            thread_id: "general".into(),
            from_id: "human".into(),
            body: "## **进展**\n\n- `go`\n\n```rust\n    let xs = [];\n```".into(),
            status: "seen".into(),
            to_id: "pm".into(),
            ..Default::default()
        },
        TeamMessage {
            id: "user".into(),
            thread_id: "general".into(),
            from_id: "user".into(),
            body: "hi".into(),
            ..Default::default()
        },
        TeamMessage {
            id: "lead".into(),
            thread_id: "general".into(),
            from_id: "lead".into(),
            body: "ok".into(),
            ..Default::default()
        },
        TeamMessage {
            seq: 1,
            id: "msg-general-1".to_owned(),
            sender_ctx_tokens: None,
            sender_ctx_limit: None,
            attachments: vec![],
            thread_id: "general".to_owned(),
            from_id: "pm".to_owned(),
            to_id: "all".to_owned(),
            kind: "chat".to_owned(),
            body: "大家好，今天集中推进反馈改造。".to_owned(),
            status: "delivered".to_owned(),
            receipts_json: None,
            reply_to: None,
            created_at: Some("2026-12-15T09:00:00.000Z".to_owned()),
            ..Default::default()
        },
        TeamMessage {
            seq: 2,
            id: "msg-orch-noise".to_owned(),
            sender_ctx_tokens: None,
            sender_ctx_limit: None,
            attachments: vec![],
            thread_id: "general".to_owned(),
            from_id: "scheduler".to_owned(),
            to_id: "dev".to_owned(),
            kind: "dispatch".to_owned(),
            body: "[orch · job dev-1] 待签收".to_owned(),
            status: "delivered".to_owned(),
            receipts_json: None,
            reply_to: None,
            created_at: Some("2026-12-15T09:01:00.000Z".to_owned()),
            ..Default::default()
        },
        TeamMessage {
            seq: 3,
            id: "msg-arch-1".to_owned(),
            sender_ctx_tokens: None,
            sender_ctx_limit: None,
            attachments: vec![],
            thread_id: "review-arch".to_owned(),
            from_id: "dev".to_owned(),
            to_id: "pm".to_owned(),
            kind: "report".to_owned(),
            body: "已完成原生群聊方案，请产研主管评审。".to_owned(),
            status: "delivered".to_owned(),
            receipts_json: None,
            reply_to: None,
            created_at: Some("2026-12-15T09:05:00.000Z".to_owned()),
            ..Default::default()
        },
    ];
    data
}

fn shared_fetch(state: Arc<std::sync::Mutex<TeamsSnapshot>>) -> TeamsFetch {
    Arc::new(move |_query: TeamsFetchQuery| TeamsFetchResult {
        endpoint: Some(endpoint()),
        online: true,
        snapshot: Ok(state.lock().unwrap().clone()),
        matches: Vec::new(),
    })
}

#[gpui::test]
fn chat_reply_menu_mentions_queue_and_global_approval(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = chat_snapshot();
    data.approvals = snapshot().approvals;
    let message = data.recent_messages.iter_mut().find(|m| m.id == "msg-general-1").unwrap();
    message.from_id = "human".into();
    message.receipts_json = Some(r#"{"pm":"queued"}"#.into());
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    assert!(window.debug_bounds("teams-approval-banner").is_some());
    panel.update(window, |panel, cx| {
        assert!(panel.processing_label().unwrap().contains("新消息已排队"));
        panel.data.approvals.clear();
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-approval-banner").is_none());
    open_member_menu(window, "teams-message-msg-general-1");
    assert!(window.debug_bounds("teams-chat-copy").is_some());
    click_control(window, "teams-chat-reply");
    draw(window);
    panel.read_with(window, |p, _| assert_eq!(p.reply.as_ref().unwrap().0, "msg-general-1"));
    click_control(window, "teams-chat-input");
    window.simulate_keystrokes("escape");
    draw(window);
    panel.read_with(window, |p, _| assert!(p.reply.is_none()));
    window.simulate_input("@");
    draw(window);
    window.simulate_keystrokes("down");
    draw(window);
    window.simulate_keystrokes("enter");
    draw(window);
    window.simulate_input("@");
    draw(window);
    click_control(window, "teams-mention-pm");
    draw(window);
    panel.read_with(window, |p, cx| {
        assert_eq!(p.chat_input.as_ref().unwrap().read(cx).value().as_str(), "@dev @pm ")
    });
}

#[gpui::test]
fn chat_only_badges_special_message_kinds(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = chat_snapshot();
    data.recent_messages = [("plain", "chat"), ("answer", " RePlY "), ("choice", "decision")]
        .into_iter()
        .map(|(id, kind)| TeamMessage {
            id: id.into(),
            thread_id: "general".into(),
            from_id: "pm".into(),
            to_id: "human".into(),
            kind: kind.into(),
            body: "已确认".into(),
            ..Default::default()
        })
        .collect();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    assert!(window.debug_bounds("teams-message-plain").is_some());
    assert!(window.debug_bounds("teams-message-kind-plain").is_none());
    assert!(window.debug_bounds("teams-message-answer").is_some());
    assert!(window.debug_bounds("teams-message-kind-answer").is_none());
    assert!(window.debug_bounds("teams-message-kind-choice").is_some());
}

#[gpui::test]
fn chat_bubbles_fit_conversation_across_main_tab_and_sidebar(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = chat_snapshot();
    let base = data.recent_messages.iter().find(|m| m.id == "msg-general-1").unwrap().clone();
    data.recent_messages = vec![
        TeamMessage {
            id: "short".into(),
            from_id: "human".into(),
            to_id: "lead".into(),
            body: "hi".into(),
            status: "seen".into(),
            ..base.clone()
        },
        TeamMessage {
            id: "reply".into(),
            kind: "reply".into(),
            to_id: "human".into(),
            reply_to: Some("short".into()),
            body: format!(
                "**进展**\n\n- {}\n\n```rust\nlet ready = true;\n```",
                base.body.repeat(5)
            ),
            attachments: vec!["report.md".into()],
            ..base.clone()
        },
        TeamMessage {
            id: "line".into(),
            from_id: "user".into(),
            to_id: "pm".into(),
            body: format!("[文档](https://example.org) {}", "GPUI 折行测试 mixed text ".repeat(22)),
            ..base.clone()
        },
        TeamMessage { id: "ack".into(), to_id: "user".into(), body: "收到".into(), ..base },
    ];
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    for (width, wide) in [(1200., true), (360., false)] {
        window.simulate_resize(size(px(width), px(1200.)));
        panel.update(window, |panel, cx| {
            panel.wide_chat = wide;
            cx.notify();
        });
        draw(window);
        assert_eq!(window.debug_bounds("teams-chat-wide").is_some(), wide);
        let mut bounds =
            |id: &'static str| window.debug_bounds(id).unwrap_or_else(|| panic!("missing {id}"));
        let stream = bounds("teams-chat-stream");
        let reply = bounds("teams-message-reply");
        let line = bounds("teams-message-line");
        let short = bounds("teams-message-short");
        let avatar = bounds("teams-avatar-reply");
        let time = bounds("teams-message-time-reply");
        crate::gpui_shell::try_write_stderr(format_args!(
            "viewport={width} stream={stream:?} reply={reply:?} line={line:?} short={short:?} avatar={avatar:?} time={time:?}"
        ));
        assert!(stream.size.width > px(width * 0.65) && stream.right() <= px(width));
        assert_eq!(avatar.size.width, px(26.));
        assert!(avatar.left() >= stream.left() && avatar.right() < reply.left());
        assert!(time.size.width > px(20.) && time.right() <= reply.right());
        assert!(short.size.width < stream.size.width * 0.6);
        assert_eq!(short.right(), line.right());
        assert!(short.right() <= stream.right() && short.left() > reply.left());
        for (bubble, body) in
            [(reply, bounds("teams-message-full-reply")), (line, bounds("teams-message-full-line"))]
        {
            assert!(bubble.left() >= stream.left() && bubble.right() <= stream.right());
            assert!(
                bubble.size.width > stream.size.width * 0.7
                    && bubble.size.width <= stream.size.width * 0.8
            );
            assert!(body.size.width > bubble.size.width * 0.85 && body.right() <= bubble.right());
            assert!(body.bottom() <= bubble.bottom());
        }
        let paragraph = bounds("teams-message-full-line");
        assert!(paragraph.size.height > px(48.));
        assert!(bounds("teams-message-ack").top() >= line.bottom());
        bounds("teams-message-target-short");
        bounds("teams-message-target-line");
        bounds("teams-message-receipt-short");
        assert!(window.debug_bounds("teams-message-kind-reply").is_none());
        assert!(window.debug_bounds("teams-message-target-reply").is_none());
        assert!(window.debug_bounds("teams-message-target-ack").is_none());
    }
}

#[gpui::test]
fn chat_follows_late_history_and_new_messages_until_scrolled_up(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = chat_snapshot();
    let message = |index| TeamMessage {
        id: format!("history-{index}"),
        from_id: "pm".into(),
        thread_id: "general".into(),
        body: format!("第 {index} 条消息 {}", "连续的长段落，英文 mixed text。".repeat(8)),
        ..Default::default()
    };
    data.recent_messages = (20..40).map(message).collect();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data.clone());
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    let scroll = panel.update(window, |panel, _| panel.chat_scroll.clone());
    let initial = scroll.max_offset().y;
    assert!(initial > px(120.));
    assert_eq!(scroll.offset().y, -initial);

    let poll = |window: &mut VisualTestContext, data: &TeamsSnapshot| {
        panel.update(window, |panel, cx| {
            panel.apply(TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Ok(data.clone()),
                matches: Vec::new(),
            }, cx);
            cx.notify();
        });
        draw(window);
    };
    data.active_thread_id = Some("general".into());
    data.thread_messages = (0..40).map(message).collect();
    poll(window, &data);
    assert!(scroll.max_offset().y > initial);
    assert_eq!(scroll.offset().y, -scroll.max_offset().y);

    let near = gpui::point(px(0.), -scroll.max_offset().y + px(12.));
    scroll.set_offset(near);
    poll(window, &data);
    assert_eq!(scroll.offset(), near);
    data.thread_messages.push(message(40));
    poll(window, &data);
    assert_eq!(scroll.offset().y, -scroll.max_offset().y);

    let history = gpui::point(px(0.), -scroll.max_offset().y + px(120.));
    scroll.set_offset(history);
    poll(window, &data);
    data.thread_messages.push(message(41));
    poll(window, &data);
    assert_eq!(scroll.offset(), history);
}

#[gpui::test]
fn member_reply_uses_id_while_picker_includes_role(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let data = chat_snapshot();
    assert_eq!(format::member_name(&data.members[0]), "产研主管 · pm");
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    open_member_menu(window, "teams-message-msg-general-1");
    click_control(window, "teams-chat-reply");
    draw(window);
    panel.read_with(window, |p, cx| {
        assert_eq!(p.chat_input.as_ref().unwrap().read(cx).value().as_str(), "@pm ")
    });
    click_control(window, "teams-avatar-msg-general-1");
    draw(window);
    assert!(window.debug_bounds("teams-member-output").is_some());
}

#[gpui::test]
fn group_chat_switches_threads_creates_discussion_and_filters_noise(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let state = Arc::new(std::sync::Mutex::new(chat_snapshot()));
    let state_for_create = state.clone();
    let created = Arc::new(std::sync::Mutex::new(Vec::new()));
    let created_sink = created.clone();
    panel.update(window, |panel, _| {
        panel.fetch = shared_fetch(state);
        panel.create_thread_fn = Arc::new(move |project, req, _roster| {
            created_sink.lock().unwrap().push((
                project.to_owned(),
                req.title.clone(),
                req.participant_ids.clone(),
            ));
            let thread = ThreadInfo {
                id: "topic-2".to_owned(),
                title: req.title.clone(),
                kind: "protocol".to_owned(),
                ..ThreadInfo::default()
            };
            let protocol = ThreadProtocol {
                thread_id: "topic-2".to_owned(),
                state: "propose".to_owned(),
                revision: 1,
                protocol: "brainstorm".to_owned(),
                title: Some(req.title),
                terminals: vec!["done".to_owned(), "aborted".to_owned()],
                current: ProtocolCurrentState {
                    owners: vec!["pm".to_owned(), "dev".to_owned()],
                    ..ProtocolCurrentState::default()
                },
                ..ThreadProtocol::default()
            };
            let mut guard = state_for_create.lock().unwrap();
            guard.threads.push(thread.clone());
            guard.protocols.push(protocol.clone());
            Ok(CreateThreadOutcome { thread, protocol: Some(protocol) })
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    let messages_tab = window.debug_bounds("teams-segment-messages").expect("messages segment");
    window.simulate_click(messages_tab.center(), Modifiers::default());
    draw(window);

    assert!(window.debug_bounds("teams-chat-threads").is_some());
    assert!(window.debug_bounds("teams-chat-composer").is_none());
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.threads.len(), 2);
        assert_eq!(panel.available_threads().len(), 2);
        assert_eq!(panel.data.protocols.len(), 1);
    });
    click_control(window, "teams-chat-thread-general");
    draw(window);
    assert!(window.debug_bounds("teams-chat-protocol-status").is_none());
    assert!(window.debug_bounds("teams-chat-open-tab").is_some());
    assert!(
        window.debug_bounds("teams-message-mine").unwrap().origin.x
            > window.debug_bounds("teams-message-msg-general-1").unwrap().origin.x
    );
    assert!(
        window.debug_bounds("teams-message-user").unwrap().origin.x
            > window.debug_bounds("teams-message-lead").unwrap().origin.x
    );
    assert_eq!(
        window.debug_bounds("teams-message-lead").unwrap().origin.x,
        window.debug_bounds("teams-message-msg-general-1").unwrap().origin.x
    );
    assert!(window.debug_bounds("teams-message-full-mine").is_some());
    assert!(window.debug_bounds("teams-message-target-mine").is_some());
    assert!(window.debug_bounds("teams-message-receipt-mine").is_some());
    assert!(window.debug_bounds("teams-chat-processing").is_some());
    panel.update(window, |panel, cx| {
        panel.data.members.push(Member {
            id: "qa".into(),
            state: "running".into(),
            ..Default::default()
        });
        assert_eq!(panel.processing_label().as_deref(), Some("【pm、qa】正在处理中..."));
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-message-receipt-msg-general-1").is_none());
    assert!(window.debug_bounds("teams-message-msg-general-1").is_some());
    assert!(
        window.debug_bounds("teams-message-msg-orch-noise").is_none(),
        "[orch ...] dispatch noise must be filtered out"
    );
    assert!(
        window.debug_bounds("teams-chat-decide").is_none(),
        "general thread has no protocol decide button"
    );

    click_control(window, "teams-chat-back");
    draw(window);
    assert!(window.debug_bounds("teams-chat-composer").is_none());
    let arch = window.debug_bounds("teams-chat-thread-review-arch").expect("arch thread");
    window.simulate_click(arch.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-message-msg-arch-1").is_some());
    assert!(window.debug_bounds("teams-chat-protocol-status").is_some());
    assert!(window.debug_bounds("teams-message-kind-msg-arch-1").is_some());
    assert!(window.debug_bounds("teams-message-target-msg-arch-1").is_some());
    panel.update(window, |panel, cx| {
        panel.data.members.push(Member {
            id: "outside".into(),
            state: "running".into(),
            ..Default::default()
        });
        assert_eq!(panel.processing_label().as_deref(), Some("【pm】正在处理中..."));
        panel.data.members[0].state = "idle".into();
        assert_eq!(panel.processing_label(), None);
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-chat-processing").is_none());
    assert!(
        window.debug_bounds("teams-chat-decide").is_some(),
        "protocol thread exposes decide button"
    );

    click_control(window, "teams-chat-back");
    draw(window);
    assert!(window.debug_bounds("teams-chat-composer").is_none());
    let new_btn = window.debug_bounds("teams-chat-new-thread").expect("new thread button");
    window.simulate_click(new_btn.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-new-thread-dialog").is_some());

    let title_input = window.debug_bounds("teams-new-thread-title").expect("title input");
    window.simulate_click(title_input.center(), Modifiers::default());
    window.simulate_input("UI 细节脑暴");
    draw(window);
    assert!(window.debug_bounds("teams-new-thread-preset-brainstorm").is_none());
    for expected in [true, false, true] {
        click_control(window, "teams-new-thread-member-dev");
        window.run_until_parked();
        window.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(window.debug_bounds("teams-new-thread-member-dev-checked").is_some(), expected);
    }
    let confirm = window.debug_bounds("teams-new-thread-confirm").expect("create confirm");
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);

    {
        let created = created.lock().unwrap();
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].1, "UI 细节脑暴");
        assert_eq!(created[0].2, ["dev"]);
    }
    assert!(window.debug_bounds("teams-new-thread-dialog").is_none());
    click_control(window, "teams-chat-back");
    draw(window);
    assert!(window.debug_bounds("teams-chat-composer").is_none());
    assert!(window.debug_bounds("teams-chat-thread-topic-2-checked").is_some());
}

#[gpui::test]
fn group_details_rename_pin_and_resume_automatic_routing(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let mut data = chat_snapshot();
    data.members[0].rpc = true;
    let source = Arc::new(std::sync::Mutex::new(data));
    panel.update(window, |panel, cx| {
        panel.fetch = shared_fetch(source.clone());
        let stop = source.clone();
        panel.stop_member_fn = Arc::new(move |_, member| {
            assert_eq!(member, "pm");
            stop.lock().unwrap().members[0].state = "offline".into();
            Ok(())
        });
        let restart = source.clone();
        panel.restart_member_fn = Arc::new(move |_, member| {
            assert_eq!(member, "pm");
            restart.lock().unwrap().members[0].state = "idle".into();
            Ok(())
        });
        panel.patch_thread_fn = Arc::new(move |_, id, patch| {
            assert_eq!(id, "review-arch");
            let mut data = source.lock().unwrap();
            let thread = &mut data.threads[1];
            if let Some(title) = &patch.title {
                thread.title.clone_from(title);
            }
            thread.pinned_target_id = patch.pinned_target_id.clone().unwrap();
            Ok(thread.clone())
        });
        panel.override_thread_fn = Arc::new(|_, _, _, _| panic!("unexpected roster edit"));
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-review-arch");
    draw(window);
    click_control(window, "teams-chat-manage");
    draw(window);
    click_control(window, "teams-group-title");
    window.simulate_keystrokes("ctrl-a");
    window.simulate_input("新名称");
    draw(window);
    click_control(window, "teams-group-pin-member-pm");
    draw(window);
    click_control(window, "teams-group-save");
    draw(window);
    panel.read_with(window, |p, _| {
        let thread = p.data.threads.iter().find(|t| t.id == "review-arch").unwrap();
        assert_eq!(
            super::super::chat::thread_display_title(
                crate::i18n::UiLanguage::ZhCn,
                thread,
                p.protocol_for_thread(&thread.id)
            ),
            "新名称"
        );
        assert!(p.chat_placeholder().contains("已固定"));
    });
    click_control(window, "teams-chat-manage");
    draw(window);
    click_control(window, "teams-group-toggle-pm");
    draw(window);
    panel.read_with(window, |p, _| assert!(!p.chat_placeholder().contains("已固定")));
    click_control(window, "teams-group-toggle-pm");
    draw(window);
    panel.read_with(window, |p, _| assert!(p.chat_placeholder().contains("已固定")));
    click_control(window, "teams-group-pin-auto");
    draw(window);
    click_control(window, "teams-group-save");
    draw(window);
    panel.read_with(window, |p, _| assert!(!p.chat_placeholder().contains("已固定")));
}

#[gpui::test]
fn message_usage_and_resizable_multiline_composer_on_both_surfaces(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = chat_snapshot();
    data.members[0].context_limit_tokens = Some(32_000);
    for msg in &mut data.recent_messages {
        if matches!(msg.id.as_str(), "msg-general-1" | "mine") {
            msg.sender_ctx_tokens = Some(28_000);
        }
    }
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = sent.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.send_thread_message_fn = Arc::new(move |_, _, body, _, _| {
            sink.lock().unwrap().push(body.to_owned());
            Ok(())
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    assert!(window.debug_bounds("teams-message-ctx-msg-general-1").is_some());
    assert!(window.debug_bounds("teams-message-ctx-mine").is_none());
    assert!(window.debug_bounds("teams-message-ctx-lead").is_none());
    for (width, wide, distance, height) in [(360., false, -350., 280.), (1100., true, 300., 56.)] {
        window.simulate_resize(size(px(width), px(1000.)));
        panel.update(window, |p, cx| {
            p.wide_chat = wide;
            cx.notify();
        });
        draw(window);
        let from = window.debug_bounds("teams-chat-resize").unwrap().center();
        let mut to = from;
        window.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        to.y -= px(8.);
        window.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        draw(window);
        to.y = from.y + px(distance);
        window.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        window.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        draw(window);
        let input = window.debug_bounds("teams-chat-input").unwrap();
        assert_eq!(input.size.height, px(height));
        assert!(input.right() <= px(width) && input.bottom() <= px(1000.));
        click_control(window, "teams-chat-input");
        window.simulate_input("第一行");
        window.simulate_keystrokes("shift-enter");
        window.simulate_input("第二行");
        draw(window);
        panel.read_with(window, |p, cx| {
            assert_eq!(p.chat_input.as_ref().unwrap().read(cx).value().as_str(), "第一行\n第二行")
        });
        window.simulate_keystrokes("enter");
        draw(window);
    }
    assert_eq!(*sent.lock().unwrap(), ["第一行\n第二行", "第一行\n第二行"]);
}

#[gpui::test]
fn group_chat_menu_edits_members_and_confirms_archive(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let mut data = chat_snapshot();
    data.members.push(member("qa", "idle", false, Some(9)));
    let state = Arc::new(std::sync::Mutex::new(data));
    let source = state.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = shared_fetch(state.clone());
        panel.override_thread_fn = Arc::new(move |_, id, revision, change| {
            let mut data = source.lock().unwrap();
            let p = &mut data.protocols[0];
            assert_eq!(id, p.thread_id);
            assert_eq!(revision, p.revision);
            match change {
                ThreadChange::Invite { .. } => panic!("protocol group should retain role mapping"),
                ThreadChange::Members { participants, .. } => p.participants = participants.clone(),
                ThreadChange::Decision { state, .. } => p.state = state.clone(),
            }
            p.revision += 1;
            Ok(p.clone())
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    open_member_menu(window, "teams-chat-thread-general");
    assert!(window.debug_bounds("teams-group-menu-dissolve").is_none());
    click_control(window, "teams-group-menu-config");
    draw(window);
    assert!(window.debug_bounds("teams-group-dialog").is_some());
    assert!(window.debug_bounds("teams-group-dissolve").is_none());
    click_control(window, "teams-group-cancel");
    draw(window);
    open_member_menu(window, "teams-chat-thread-review-arch");
    assert!(window.debug_bounds("teams-group-menu-manage").is_some());
    assert!(window.debug_bounds("teams-group-menu-dissolve").is_some());
    let opened = Rc::new(std::cell::Cell::new(false));
    let signal = opened.clone();
    let _sub = window.update(|_, cx| {
        cx.subscribe(&panel, move |_, _: &OpenChatTabRequested, _| signal.set(true))
    });
    click_control(window, "teams-group-menu-open");
    draw(window);
    assert!(opened.get());
    assert!(window.debug_bounds("teams-chat-targets").is_none());
    click_control(window, "teams-chat-input");
    window.simulate_input("@");
    draw(window);
    assert!(window.debug_bounds("teams-mention-qa").is_none());
    assert!(window.debug_bounds("teams-mention-dev").is_some());
    click_control(window, "teams-chat-manage");
    draw(window);
    click_control(window, "teams-group-member-dev");
    draw(window);
    click_control(window, "teams-group-member-qa");
    draw(window);
    click_control(window, "teams-group-save");
    draw(window);
    assert!(window.debug_bounds("teams-mention-qa").is_some());
    assert!(window.debug_bounds("teams-mention-dev").is_none());
    click_control(window, "teams-chat-manage");
    draw(window);
    click_control(window, "teams-group-dissolve");
    draw(window);
    assert_eq!(state.lock().unwrap().protocols[0].revision, 4);
    click_control(window, "teams-group-confirm-dissolve");
    draw(window);
    assert_eq!(state.lock().unwrap().protocols[0].state, "aborted");
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.active_thread_id(), "general");
        assert_eq!(panel.available_threads().len(), 1);
    });
}

#[gpui::test]
fn group_chat_decide_previews_and_preserves_draft_on_failure(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, window) = open(cx);
    let state_store = Arc::new(std::sync::Mutex::new(chat_snapshot()));
    let state_for_override = state_store.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_clone = attempts.clone();
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded_sink = recorded.clone();

    panel.update(window, |panel, _| {
        panel.fetch = shared_fetch(state_store);
        panel.override_thread_fn = Arc::new(move |project, tid, rev, change| {
            let ThreadChange::Decision { state: target_state, note } = change else { panic!() };
            let note = note.as_deref();
            let n = attempts_clone.fetch_add(1, Ordering::SeqCst);
            recorded_sink.lock().unwrap().push((
                project.to_owned(),
                tid.to_owned(),
                rev,
                target_state.to_owned(),
                note.map(str::to_owned),
            ));
            if n == 0 {
                return Err("stale_protocol_revision (HTTP 409)".to_owned());
            }
            let updated = ThreadProtocol {
                thread_id: tid.to_owned(),
                state: target_state.to_owned(),
                revision: rev + 1,
                protocol: "review-pair".to_owned(),
                title: Some("架构方案评审".to_owned()),
                terminals: vec!["approved".to_owned(), "aborted".to_owned()],
                current: ProtocolCurrentState {
                    terminal: true,
                    owners: Vec::new(),
                    ..ProtocolCurrentState::default()
                },
                ..ThreadProtocol::default()
            };
            let mut guard = state_for_override.lock().unwrap();
            guard.protocols.retain(|proto| proto.thread_id != updated.thread_id);
            guard.protocols.push(updated.clone());
            Ok(updated)
        });
    });
    panel.update(window, |panel, cx| panel.set_active(true, None, cx));
    draw(window);

    let messages_tab = window.debug_bounds("teams-segment-messages").unwrap();
    window.simulate_click(messages_tab.center(), Modifiers::default());
    draw(window);
    let arch = window.debug_bounds("teams-chat-thread-review-arch").unwrap();
    window.simulate_click(arch.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);

    let input = window.debug_bounds("teams-chat-input").expect("chat input");
    window.simulate_click(input.center(), Modifiers::default());
    window.simulate_input("拍板采用方案 A");
    draw(window);

    let decide = window.debug_bounds("teams-chat-decide").expect("decide button");
    window.simulate_click(decide.center(), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-decide-dialog").is_some());

    // First attempt fails -> dialog stays open with error AND draft is preserved!
    let confirm = window.debug_bounds("teams-decide-confirm").expect("decide confirm");
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-decide-dialog").is_some());
    assert!(window.debug_bounds("teams-decide-error").is_some());
    let draft = panel.read_with(window, |panel, cx| {
        panel.chat_input.as_ref().map(|input| input.read(cx).value().to_string())
    });
    assert_eq!(draft.as_deref(), Some("拍板采用方案 A"), "failed override must keep draft");

    // Second attempt succeeds -> closes dialog, clears draft, transitions to terminal!
    let confirm = window.debug_bounds("teams-decide-confirm").expect("decide confirm");
    window.simulate_click(confirm.center(), Modifiers::default());
    window.run_until_parked();
    draw(window);
    assert!(window.debug_bounds("teams-decide-dialog").is_none());
    let draft = panel.read_with(window, |panel, cx| {
        panel.chat_input.as_ref().map(|input| input.read(cx).value().to_string())
    });
    assert_eq!(draft.as_deref(), Some(""));
    assert!(
        window.debug_bounds("teams-chat-decide").is_none(),
        "decide button hides once the protocol thread reaches terminal state"
    );
    assert_eq!(recorded.lock().unwrap().len(), 2);
    assert_eq!(recorded.lock().unwrap()[1].3, "approved");
    assert_eq!(recorded.lock().unwrap()[1].4.as_deref(), Some("拍板采用方案 A"));
}

#[gpui::test]
fn equivalent_poll_results_skip_notify_while_changes_and_loading_notify(cx: &mut TestAppContext) {
    use std::{
        cell::Cell,
        rc::Rc,
        sync::{Arc, Mutex},
    };

    #[derive(Clone)]
    struct PollState {
        online: bool,
        snapshot: Result<TeamsSnapshot, String>,
    }

    let state =
        Arc::new(Mutex::new(PollState { online: true, snapshot: Ok(TeamsSnapshot::default()) }));
    let source = state.clone();
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| {
        panel.fetch = Arc::new(move |_query: TeamsFetchQuery| {
            let state = source.lock().unwrap();
            TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: state.online,
                snapshot: state.snapshot.clone(),
                matches: Vec::new(),
            }
        });
    });
    let notifies = Rc::new(Cell::new(0usize));
    let watched = notifies.clone();
    let _watch =
        window.update(|_, cx| cx.observe(&panel, move |_, _| watched.set(watched.get() + 1)));

    let mut data = snapshot();
    data.all_projects = vec![project("alpha", "/work/alpha"), project("beta", "/work/beta")];
    *state.lock().unwrap() = PollState { online: true, snapshot: Ok(data.clone()) };
    panel.update(window, |panel, cx| {
        panel.set_active(true, None, cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.online);
        assert_eq!(panel.data.all_projects.len(), 2);
        assert_eq!(panel.matches.len(), 1, "first snapshot seeds the matched project");
    });

    notifies.set(0);
    let mut reversed = data.clone();
    reversed.all_projects.reverse();
    *state.lock().unwrap() = PollState { online: true, snapshot: Ok(reversed) };
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert_eq!(notifies.get(), 0, "equivalent normalized poll must not notify");

    notifies.set(0);
    let mut with_message = data.clone();
    with_message.recent_messages.push(TeamMessage {
        id: "msg-new".into(),
        thread_id: "general".into(),
        from_id: "dev".into(),
        to_id: "all".into(),
        body: "新消息".into(),
        ..TeamMessage::default()
    });
    *state.lock().unwrap() = PollState { online: true, snapshot: Ok(with_message) };
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert_eq!(notifies.get(), 1, "new message must notify");
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.recent_messages.last().unwrap().id, "msg-new");
    });

    notifies.set(0);
    *state.lock().unwrap() = PollState { online: false, snapshot: Ok(data.clone()) };
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert_eq!(notifies.get(), 1, "online change must notify");
    panel.read_with(window, |panel, _| assert!(!panel.online));

    notifies.set(0);
    *state.lock().unwrap() = PollState { online: true, snapshot: Err("hub down".into()) };
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert_eq!(notifies.get(), 1, "first snapshot error must notify");
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.feedback.as_ref().unwrap().detail, "hub down");
    });
    notifies.set(0);
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert_eq!(notifies.get(), 0, "identical snapshot error must not notify again");

    notifies.set(0);
    *state.lock().unwrap() = PollState { online: true, snapshot: Err("hub timeout".into()) };
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert_eq!(notifies.get(), 1, "changed snapshot error must notify");
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.feedback.as_ref().unwrap().detail, "hub timeout");
    });

    *state.lock().unwrap() = PollState { online: true, snapshot: Ok(data) };
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    panel.update(window, |panel, cx| {
        panel.loading = true;
        cx.notify();
    });
    draw(window);
    notifies.set(0);
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    assert_eq!(notifies.get(), 1, "painted loading state must repaint when the poll finishes");
    panel.read_with(window, |panel, _| assert!(!panel.loading));
}

fn unread_chat_message(index: usize) -> TeamMessage {
    TeamMessage {
        seq: index as u64,
        id: format!("msg-{index}"),
        thread_id: "general".into(),
        from_id: "pm".into(),
        to_id: "human".into(),
        kind: "chat".into(),
        body: format!("第 {index} 条未读消息 {}", "连续的长段落，英文 mixed text。".repeat(8)),
        ..Default::default()
    }
}

fn unread_chat_snapshot() -> TeamsSnapshot {
    let mut data = chat_snapshot();
    data.threads[0].unread_count = 2;
    data.recent_messages = (1..=20).map(unread_chat_message).collect();
    data
}

fn wait_draws(window: &mut VisualTestContext, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        draw(window);
        if done(window) {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "condition was not reached");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[gpui::test]
fn visible_tail_chat_advances_read_cursor_once_and_history_keeps_unread(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    // TestPlatform starts windows inactive; reading requires an active window.
    window.update(|window, _| window.activate_window());
    let data = unread_chat_snapshot();
    let calls: Arc<std::sync::Mutex<Vec<(String, String, String, u64)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = calls.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data.clone());
        panel.mark_thread_read_fn = Arc::new(move |project, thread, member, tail| {
            recorded.lock().unwrap().push((
                project.to_owned(),
                thread.to_owned(),
                member.to_owned(),
                tail,
            ));
            Ok(crate::teams::ThreadReadCursor {
                thread_id: thread.to_owned(),
                member_id: member.to_owned(),
                last_rowid: tail,
                updated_at: None,
                unread_count: 0,
            })
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    // Merely listing discussions does not advance any cursor.
    click_control(window, "teams-segment-messages");
    draw(window);
    assert!(calls.lock().unwrap().is_empty(), "the thread list must not mark read");

    click_control(window, "teams-chat-thread-general");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(
            panel.active && panel.window_active && panel.chat_at_tail,
            "active={} window={} tail={} unread={} inflight={:?} thread={}",
            panel.active,
            panel.window_active,
            panel.chat_at_tail,
            panel.data.threads[0].unread_count,
            panel.chat_read_inflight,
            panel.selected_thread_id,
        );
    });
    wait_draws(window, |window| {
        !calls.lock().unwrap().is_empty()
            && panel.read_with(window, |panel, _| panel.data.threads[0].unread_count == 0)
    });
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &[("proj".to_owned(), "general".to_owned(), "human".to_owned(), 20)]
    );
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.threads[0].unread_count, 0, "badge clears to zero");
    });
    // The badge is hidden once read; repeated renders do not re-post the tail.
    draw(window);
    draw(window);
    assert_eq!(calls.lock().unwrap().len(), 1);

    // A new message arriving while the user reads at the tail advances again.
    let mut next = data.clone();
    next.threads[0].unread_count = 1;
    next.recent_messages.push(unread_chat_message(21));
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(next.clone());
        panel.refresh(cx);
    });
    wait_draws(window, |_| calls.lock().unwrap().len() == 2);

    // Scrolling up into history keeps the next unread message unread.
    let scroll = panel.read_with(window, |panel, _| panel.chat_scroll.clone());
    assert!(scroll.max_offset().y > px(120.), "fixture must overflow to scroll, max={:?}", scroll.max_offset());
    scroll.set_offset(gpui::point(px(0.), px(0.)));
    let mut history = next.clone();
    history.threads[0].unread_count = 1;
    history.recent_messages.push(unread_chat_message(22));
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(history.clone());
        panel.refresh(cx);
    });
    draw(window);
    draw(window);
    assert_eq!(calls.lock().unwrap().len(), 2, "reading history must not clear unread");
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.threads[0].unread_count, 1);
    });

    // A hidden panel never advances the cursor either.
    panel.update(window, |panel, cx| panel.set_active(false, None, cx));
    draw(window);
    assert_eq!(calls.lock().unwrap().len(), 2);

    // A backgrounded window likewise keeps unread messages unread.
    window.deactivate_window();
    window.update(|window, _| assert!(!window.is_window_active(), "window must be inactive"));
    let data = unread_chat_snapshot();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch({
            let mut d = data.clone();
            d.threads[0].unread_count = 1;
            d
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.window_active, "panel saw an active window while inactive");
    });
    draw(window);
    assert_eq!(calls.lock().unwrap().len(), 2, "inactive window must not mark read");
    // Reactivating and reading at the tail advances it again.
    window.update(|window, _| window.activate_window());
    wait_draws(window, |_| calls.lock().unwrap().len() == 3);
}

#[gpui::test]
fn failed_tail_read_retries_same_tail_and_inflight_messages_stay_unread(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    window.update(|window, _| window.activate_window());
    let data = unread_chat_snapshot();
    let calls: Arc<std::sync::Mutex<Vec<(String, String, String, u64)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let attempts = Arc::new(AtomicUsize::new(0));
    let recorded = calls.clone();
    let attempt = attempts.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data.clone());
        panel.mark_thread_read_fn = Arc::new(move |project, thread, member, tail| {
            recorded.lock().unwrap().push((
                project.to_owned(),
                thread.to_owned(),
                member.to_owned(),
                tail,
            ));
            let attempt_no = attempt.fetch_add(1, Ordering::SeqCst);
            if attempt_no == 0 {
                return Err("daemon_unreachable".into());
            }
            // The request pins the rendered rowid 20; a message arriving in
            // flight (rowid 21) keeps the returned unread at one.
            Ok(crate::teams::ThreadReadCursor {
                thread_id: thread.to_owned(),
                member_id: member.to_owned(),
                last_rowid: tail,
                updated_at: None,
                unread_count: 1,
            })
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    wait_draws(window, |window| {
        panel.read_with(window, |panel, _| panel.chat_read_tail.as_deref() == Some("msg-20#20"))
    });
    assert_eq!(calls.lock().unwrap().len(), 2, "a failed tail is retried, not remembered");
    assert_eq!(calls.lock().unwrap()[0].3, 20);
    assert_eq!(calls.lock().unwrap()[1].3, 20, "the retry pins the same rendered tail");
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.threads[0].unread_count, 1, "in-flight message stays unread");
    });

    // Once the newer message is part of the rendered tail, reading it pins 21.
    let mut next = data.clone();
    next.threads[0].unread_count = 1;
    next.recent_messages.push(unread_chat_message(21));
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(next.clone());
        panel.refresh(cx);
    });
    wait_draws(window, |window| {
        panel.read_with(window, |panel, _| panel.chat_read_tail.as_deref() == Some("msg-21#21"))
    });
    assert_eq!(calls.lock().unwrap().last().unwrap().3, 21);
}

#[gpui::test]
fn unsent_draft_defers_team_follow_until_cleared_or_sent(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let mut data = chat_snapshot();
    data.all_projects = vec![project("proj", "/work/orch"), project("beta", "/work/beta")];
    let queries: Arc<std::sync::Mutex<Vec<Option<String>>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = queries.clone();
    let fetched = data.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = Arc::new(move |query: TeamsFetchQuery| {
            recorded.lock().unwrap().push(query.project_id.clone());
            TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Ok(fetched.clone()),
                matches: Vec::new(),
            }
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    // No draft: moving the terminal to another project re-follows immediately.
    panel.update(window, |panel, cx| {
        panel.set_active(true, Some(PathBuf::from("/work/beta")), cx);
    });
    panel.read_with(window, |panel, _| {
        assert!(!panel.follow_deferred);
        assert_eq!(panel.selected_project, None);
    });

    // Restore the bound team, then type a draft.
    panel.update(window, |panel, cx| {
        panel.set_active(true, None, cx);
        cx.notify();
    });
    draw(window);
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    click_control(window, "teams-chat-input");
    window.simulate_input("未发送草稿");
    draw(window);
    panel.update(window, |panel, cx| {
        panel.set_active(true, Some(PathBuf::from("/work/beta")), cx);
    });
    panel.update(window, |panel, cx| {
        assert!(panel.follow_deferred, "a draft pauses automatic team switching");
        assert_eq!(panel.selected_project.as_deref(), Some("proj"));
        assert_eq!(panel.data.project.as_ref().map(|p| p.id.as_str()), Some("proj"));
        // The hub resolves the terminal cwd to the switchable project list.
        panel.matches = vec![matched("beta", "beta", "/work/beta")];
        cx.notify();
    });
    draw(window);
    assert!(
        window.debug_bounds("teams-follow-deferred").is_some(),
        "the chat view names the projects that can be switched to"
    );
    assert!(window.debug_bounds("teams-follow-switch-beta").is_some());

    // Clearing the draft resumes following the terminal's project.
    window.simulate_keystrokes(
        "backspace backspace backspace backspace backspace backspace",
    );
    draw(window);
    panel.read_with(window, |panel, _| assert!(!panel.follow_deferred));
    assert_eq!(
        queries.lock().unwrap().last().cloned(),
        Some(None),
        "clearing the draft resumes following the terminal project"
    );
}

#[gpui::test]
fn team_and_channel_drafts_restore_across_manual_switches(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let all_projects = vec![project("proj", "/work/orch"), project("beta", "/work/beta")];
    let mut alpha = chat_snapshot();
    alpha.all_projects = all_projects.clone();
    let mut beta = chat_snapshot();
    beta.all_projects = all_projects;
    beta.project = Some(project("beta", "/work/beta"));
    beta.threads[0].title = "general".into();
    beta.threads.push(ThreadInfo {
        id: "ops".into(),
        title: "运维".into(),
        kind: "team".into(),
        ..Default::default()
    });
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(alpha.clone());
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    click_control(window, "teams-chat-input");
    window.simulate_input("alpha draft");
    draw(window);

    // Switch to beta via the manual project picker path.
    let state = Arc::new(std::sync::Mutex::new(beta.clone()));
    let beta_state = state.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = Arc::new(move |query: TeamsFetchQuery| {
            let mut snapshot = beta_state.lock().unwrap().clone();
            if query.project_id.is_none() {
                snapshot.project = None;
            }
            TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Ok(snapshot),
                matches: Vec::new(),
            }
        });
        panel.switch_project("beta".to_owned(), cx);
    });
    draw(window);
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.project.as_ref().map(|p| p.id.as_str()), Some("beta"));
        assert_eq!(panel.selected_thread_id, "general");
        assert_eq!(panel.pending_draft_restore, None);
    });
    // Beta's ops channel keeps its own draft and last channel memory.
    panel.update(window, |panel, cx| {
        panel.select_thread("ops".to_owned(), cx);
    });
    draw(window);
    click_control(window, "teams-chat-input");
    window.simulate_input("beta ops draft");
    draw(window);

    // Switch back to alpha: the general draft and channel are restored.
    let alpha_state = alpha.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(alpha_state);
        panel.switch_project("proj".to_owned(), cx);
    });
    draw(window);
    draw(window);
    panel.update(window, |panel, cx| {
        assert_eq!(panel.selected_thread_id, "general");
        assert_eq!(panel.current_draft_text(cx), "alpha draft");
    });

    // And back to beta: it remembers the ops channel and its draft.
    let beta_state = beta.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(beta_state);
        panel.switch_project("beta".to_owned(), cx);
    });
    draw(window);
    draw(window);
    panel.update(window, |panel, cx| {
        assert_eq!(panel.selected_thread_id, "ops");
        assert_eq!(panel.current_draft_text(cx), "beta ops draft");
    });
}
