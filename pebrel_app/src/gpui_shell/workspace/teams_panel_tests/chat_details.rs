//! Main-chat member/task details and the shared browser-style back stack.

use super::*;
use crate::gpui_shell::workspace::teams_panel::chat_details::ChatDetailView;
use gpui::Focusable as _;

#[path = "polish_interactions.rs"]
mod polish_interactions;
#[path = "drawer_polish.rs"]
mod drawer_polish;

fn chat_with_details() -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.threads = vec![crate::teams::ThreadInfo {
        id: "general".into(),
        title: "general".into(),
        kind: "team".into(),
        ..Default::default()
    }];
    let mut review = job("job1", "Ship it", "review");
    review.report_path = Some("F:/tmp/report.md".into());
    data.jobs = vec![review, job("job2", "Follow-up", "running")];
    data.recent_messages = vec![TeamMessage {
        id: "msg-general-1".into(),
        thread_id: "general".into(),
        from_id: "pm".into(),
        to_id: "human".into(),
        kind: "chat".into(),
        body: "hello".into(),
        ..Default::default()
    }];
    data
}

fn open_tasks(window: &mut VisualTestContext) {
    click_control(window, "teams-chat-details");
    draw(window);
    click_control(window, "teams-detail-tasks");
    draw(window);
}

fn open_conversation(cx: &mut TestAppContext) -> (Entity<TeamsPanel>, &mut VisualTestContext) {
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(chat_with_details());
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    (panel, window)
}

#[gpui::test]
fn message_mentions_open_the_member_drawer_from_chips_and_markdown(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    panel.update(window, |panel, cx| {
        let mut data = chat_with_details();
        data.members.push(Member { id: "qa".into(), ..Default::default() });
        data.recent_messages = vec![
            TeamMessage {
                id: "direct-mention".into(),
                thread_id: "general".into(),
                from_id: "human".into(),
                to_id: "m1".into(),
                kind: "chat".into(),
                body: "Hello".into(),
                ..Default::default()
            },
            TeamMessage {
                id: "group-mention".into(),
                thread_id: "general".into(),
                from_id: "human".into(),
                to_id: "all".into(),
                kind: "chat".into(),
                body: "!@m1在吗".into(),
                receipts_json: Some(r#"{"m1":"seen","removed":"queued"}"#.into()),
                ..Default::default()
            },
            TeamMessage {
                id: "broadcast-mention".into(),
                thread_id: "general".into(),
                from_id: "human".into(),
                to_id: "all".into(),
                kind: "chat".into(),
                body: "@全员 @m1".into(),
                receipts_json: Some(r#"{"m1":"seen"}"#.into()),
                ..Default::default()
            },
            TeamMessage {
                id: "cleaned-mention".into(),
                thread_id: "general".into(),
                from_id: "human".into(),
                to_id: "all".into(),
                kind: "chat".into(),
                body: "    @m1 revision=1\n\n@qa".into(),
                receipts_json: Some(r#"{"qa":"seen"}"#.into()),
                ..Default::default()
            },
        ];
        panel.fetch = snapshot_fetch(data);
        panel.start_fetch(cx);
    });
    wait_draws(window, |window| window.debug_bounds("teams-message-full-group-mention").is_some());

    for (width, wide) in [(1200., true), (760., false)] {
        window.simulate_resize(size(px(width), px(900.)));
        panel.update(window, |panel, cx| {
            panel.wide_chat = wide;
            cx.notify();
        });
        draw(window);
        // to_id == all never duplicates body mentions in the header.
        assert!(window.debug_bounds("teams-message-target-broadcast-mention").is_none());
        assert!(window.debug_bounds("teams-message-target-group-mention").is_none());
        assert!(window.debug_bounds("teams-message-target-group-mention-1").is_none());
        assert!(window.debug_bounds("teams-message-target-avatar-direct-mention").is_some());
        // Broadcast mentions keep a text chip without a fake avatar.
        assert!(window.debug_bounds("teams-mention-avatar-broadcast-mention-0").is_none());
        assert!(window.debug_bounds("teams-mention-avatar-broadcast-mention-1").is_some());

        let assert_card_then_drawer = |window: &mut VisualTestContext| {
            draw(window);
            assert!(window.debug_bounds("teams-member-agent-editor").is_some());
            assert!(window.debug_bounds("teams-member-output").is_some());
            assert!(window.debug_bounds("teams-detail-member").is_none());
            window.update(|_, cx| assert_eq!(cx.theme().popover.a, 1.0));
            click_control(window, "teams-member-output");
            draw(window);
            assert!(window.debug_bounds("teams-detail-member").is_some());
            window.update(|window, cx| {
                let panel = panel.read(cx);
                assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Member("m1".into())));
                assert!(panel.detail_focus.contains_focused(window, cx));
            });
            // Member card → details keeps the Members list underneath as a back level.
            assert!(window.debug_bounds("teams-detail-back").is_some());
            click_control(window, "teams-detail-close");
            draw(window);
            panel.read_with(window, |panel, _| assert!(!panel.chat_detail.is_open()));
        };
        click_control(window, "teams-message-target-direct-mention");
        assert_card_then_drawer(window);
        click_control(window, "teams-mention-chip-group-mention-0");
        assert_card_then_drawer(window);

        // Broadcast chips never open a card; complex Markdown text stays inert.
        click_control(window, "teams-mention-chip-broadcast-mention-0");
        draw(window);
        assert!(window.debug_bounds("teams-member-agent-editor").is_none());
        for (selector, opens) in [
            ("teams-message-full-broadcast-mention", false),
            ("teams-message-full-cleaned-mention", false),
        ] {
            let body = window.debug_bounds(selector).unwrap();
            let first_character = gpui::point(body.left() + px(5.), body.top() + px(9.));
            window.simulate_click(first_character, Modifiers::default());
            draw(window);
            assert_eq!(window.debug_bounds("teams-member-agent-editor").is_some(), opens, "{selector}");
            panel.read_with(window, |panel, _| assert!(!panel.chat_detail.is_open()));
        }
    }
}

#[gpui::test]
fn held_entry_opens_the_member_pending_section_and_releases_it_on_back(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    assert!(window.debug_bounds("teams-held-entry").is_none());
    panel.update(window, |panel, cx| {
        panel.data.pending_held = crate::teams::HeldSummary {
            total: 2,
            members: vec![crate::teams::HeldMember {
                member_id: "m1".into(), held_total: 2, batch_version: 3,
            }],
        };
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-held-entry");
    draw(window);
    click_control(window, "teams-held-member-m1");
    draw(window);
    assert!(window.debug_bounds("teams-pending-section").is_some());
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Member("m1".into())));
    });
    click_control(window, "teams-detail-back");
    draw(window);
    assert!(window.debug_bounds("teams-pending-section").is_none());
    assert!(window.debug_bounds("teams-member-pending").is_some());
    click_control(window, "teams-detail-back");
    draw(window);
    assert!(window.debug_bounds("teams-held-member-m1").is_some());
}

#[gpui::test]
fn approver_capsule_opens_the_effective_model_in_read_only_mode(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    panel.update(window, |panel, cx| {
        panel.data.members[0].is_approver = true;
        panel.data.approval_config.approver_model = Some(crate::teams::ApproverModel {
            configured_model: Some("env-model".into()),
            source: "env".into(),
            http_enabled: Some(true),
            effective_model: Some("env-model".into()),
            editable: false,
            apply_timing: "restart".into(),
            env_override: true,
        });
        cx.notify();
    });
    click_control(window, "teams-chat-details");
    draw(window);
    click_control(window, "teams-agent-capsule-m1");
    draw(window);
    assert!(window.debug_bounds("teams-approver-model-dialog").is_some());
    assert!(window.debug_bounds("teams-member-agent-dialog").is_none());
    assert!(window.debug_bounds("teams-approver-model-save").is_none());
}

#[gpui::test]
fn detail_navigation_pops_one_level_per_back_and_keeps_the_conversation_mounted(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_conversation(cx);
    assert!(window.debug_bounds("teams-chat-tasks").is_none());
    open_tasks(window);
    assert!(window.debug_bounds("teams-chat-detail").is_some());
    click_control(window, "teams-detail-task-job1");
    draw(window);
    assert!(window.debug_bounds("teams-detail-task").is_some());
    // A task detail links its report path through the existing open action.
    assert!(window.debug_bounds("teams-open-report-job1").is_some());
    // The conversation composer stays mounted beside/under the detail.
    assert!(window.debug_bounds("teams-chat-composer").is_some());

    click_control(window, "teams-detail-back");
    draw(window);
    let stack = panel.read_with(window, |p, _| p.chat_detail.stack.clone());
    assert!(
        window.debug_bounds("teams-chat-detail").is_some(),
        "pane missing after back, stack={stack:?} view={:?} composer={:?} tasks={:?}",
        window.debug_bounds("teams-view-messages"),
        window.debug_bounds("teams-chat-composer"),
        window.debug_bounds("teams-chat-details"),
    );
    assert!(window.debug_bounds("teams-detail-task").is_none());
    assert!(
        window.debug_bounds("teams-detail-task-job1").is_some(),
        "stack={stack:?} detail={:?} job2={:?}",
        window.debug_bounds("teams-detail-task"),
        window.debug_bounds("teams-detail-task-job2"),
    );
    click_control(window, "teams-detail-back");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_some());
    assert!(
        window.debug_bounds("teams-detail-back").is_none(),
        "drawer home page must not show a back arrow"
    );
    click_control(window, "teams-detail-close");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_none());
    panel.read_with(window, |panel, _| {
        assert!(!panel.chat_detail.is_open());
        assert_eq!(panel.chat_detail.stack.len(), 0);
    });
}

#[gpui::test]
fn browser_back_action_pops_the_stack_and_never_leaves_the_group(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    // No detail open: back is unhandled.
    panel.update_in(window, |panel, window, cx| {
        assert!(!panel.navigate_chat_detail_back(window, cx));
    });
    click_control(window, "teams-chat-details");
    draw(window);
    click_control(window, "teams-detail-member-m1");
    draw(window);
    panel.update_in(window, |panel, window, cx| {
        assert_eq!(panel.chat_detail.stack.len(), 2);
        assert!(panel.navigate_chat_detail_back(window, cx));
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Members));
        assert!(panel.navigate_chat_detail_back(window, cx));
        assert!(!panel.chat_detail.is_open());
        // Staying in the group: a further back press is not consumed.
        assert!(!panel.navigate_chat_detail_back(window, cx));
        assert_eq!(panel.selected_thread_id, "general");
    });
    draw(window);
    assert!(window.debug_bounds("teams-chat-composer").is_some());
}

#[gpui::test]
fn members_returns_to_full_roster_and_closing_returns_trigger_focus(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_conversation(cx);
    click_control(window, "teams-chat-details");
    draw(window);
    click_control(window, "teams-detail-member-m1");
    draw(window);
    // Back from a member detail returns to the full roster.
    click_control(window, "teams-detail-back");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.stack, vec![ChatDetailView::Members]);
    });
    // Top-bar trigger is a strict toggle: clicking while open closes it and
    // returns focus to itself (baseline docs/teams-ui-baseline.md:45).
    click_control(window, "teams-chat-details");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_none());
    window.update(|window, cx| {
        let panel = panel.read(cx);
        assert!(panel.chat_detail.trigger_focus(cx).is_focused(window));
    });
    // The draft typed before opening survives opening and closing the detail.
    click_control(window, "teams-chat-input");
    window.simulate_input("draft text");
    draw(window);
    open_tasks(window);
    click_control(window, "teams-detail-close");
    draw(window);
    panel.update(window, |panel, cx| {
        assert_eq!(panel.current_draft_text(cx), "draft text");
    });
}

#[gpui::test]
fn wide_chat_keeps_the_composer_bounds_when_details_open(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    window.simulate_resize(size(px(1200.), px(900.)));
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        cx.notify();
    });
    draw(window);
    let composer = window.debug_bounds("teams-chat-composer").unwrap();
    open_tasks(window);
    let detail = window.debug_bounds("teams-chat-detail").unwrap();
    assert!(detail.left() < composer.right());
    assert_eq!(window.debug_bounds("teams-chat-composer"), Some(composer));
}

#[gpui::test]
fn report_detail_is_a_level_between_the_task_and_back_to_chat(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    let calls: Arc<std::sync::Mutex<Vec<(String, String, String)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = calls.clone();
    panel.update(window, |panel, _| {
        panel.report_content_fn = Arc::new(move |project, run, name| {
            recorded.lock().unwrap().push((project.to_owned(), run.to_owned(), name.to_owned()));
            Ok("# Report\nbody line".to_owned())
        });
    });
    open_tasks(window);
    click_control(window, "teams-detail-task-job1");
    draw(window);
    assert!(window.debug_bounds("teams-detail-open-report-job1").is_some());
    click_control(window, "teams-detail-open-report-job1");
    wait_draws(window, |window| {
        panel.read_with(window, |panel, _| panel.chat_detail.report_body.is_some())
    });
    assert!(window.debug_bounds("teams-detail-report").is_some());
    assert!(window.debug_bounds("teams-detail-report-body").is_some());
    // Reading a report keeps the conversation and composer mounted alongside.
    assert!(window.debug_bounds("teams-chat-composer").is_some());
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.stack.len(), 4);
        assert!(matches!(panel.chat_detail.top(), Some(ChatDetailView::Report(_))));
        assert_eq!(panel.chat_detail.report_body.as_deref(), Some("# Report\nbody line"));
    });
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls, vec![("proj".to_owned(), "run1".to_owned(), "report.md".to_owned())]);

    // Report → task detail → task list → home, one level per back.
    click_control(window, "teams-detail-back");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.stack.len(), 3);
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Task("job1".into())));
    });
    assert!(window.debug_bounds("teams-detail-report").is_none());
    click_control(window, "teams-detail-back");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.stack, vec![ChatDetailView::Members, ChatDetailView::Tasks]);
    });
    assert!(window.debug_bounds("teams-detail-task").is_none());
    click_control(window, "teams-detail-back");
    draw(window);
    panel.read_with(window, |panel, _| assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Members)));
    assert!(window.debug_bounds("teams-detail-back").is_none());
    click_control(window, "teams-detail-close");
    draw(window);
    panel.read_with(window, |panel, _| assert!(!panel.chat_detail.is_open()));
    assert!(window.debug_bounds("teams-chat-composer").is_some());
}

#[gpui::test]
fn report_overlays_conversation_and_keeps_scroll_across_wide_narrow_switch(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_conversation(cx);
    let long_body = (0..120).map(|i| format!("report line {i}")).collect::<Vec<_>>().join("\n");
    let body = long_body.clone();
    window.simulate_resize(size(px(1200.), px(900.)));
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.report_content_fn = Arc::new(move |_, _, _| Ok(body.clone()));
        cx.notify();
    });
    draw(window);
    open_tasks(window);
    click_control(window, "teams-detail-task-job1");
    draw(window);
    click_control(window, "teams-detail-open-report-job1");
    wait_draws(window, |window| {
        panel.read_with(window, |panel, _| panel.chat_detail.report_body.is_some())
    });
    let conversation = window.debug_bounds("teams-view-messages").unwrap();
    let detail = window.debug_bounds("teams-chat-detail").unwrap();
    assert!(detail.left() < conversation.right(), "wide report overlays the chat");

    panel.update(window, |panel, _| {
        panel.chat_detail.scroll.set_offset(gpui::point(px(0.), px(-120.)));
    });
    draw(window);
    let scrolled = panel.read_with(window, |panel, _| panel.chat_detail.scroll.offset().y);
    assert!(scrolled < px(-60.), "report body must actually scroll, got {scrolled:?}");

    panel.update(window, |panel, cx| {
        panel.wide_chat = false;
        cx.notify();
    });
    draw(window);
    let conversation = window.debug_bounds("teams-view-messages").unwrap();
    let detail = window.debug_bounds("teams-chat-detail").unwrap();
    assert!(
        detail.left() >= conversation.left() && detail.right() <= conversation.right(),
        "narrow report overlays inside the conversation"
    );
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.stack.len(), 4, "layout switch keeps the open report");
        assert_eq!(panel.chat_detail.scroll.offset().y, scrolled, "scroll position survives narrow");
    });

    window.simulate_resize(size(px(1200.), px(900.)));
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        cx.notify();
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.stack.len(), 4);
        assert_eq!(panel.chat_detail.scroll.offset().y, scrolled, "scroll position survives wide again");
        assert_eq!(panel.chat_detail.report_body.as_deref(), Some(long_body.as_str()));
    });
}

#[gpui::test]
fn arrow_keys_enter_and_back_restore_list_row_focus_while_composer_keeps_input_priority(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_conversation(cx);
    window.update(|_, cx| crate::gpui_shell::workspace::keyboard_bindings::init(cx));
    window.simulate_resize(size(px(1200.), px(900.)));
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.data.members.push(Member {
            id: "m2".into(),
            role: "qa".into(),
            state: "idle".into(),
            pane_id: Some(8),
            ..Default::default()
        });
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-chat-details");
    draw(window);
    window.simulate_keystrokes("down");
    draw(window);
    panel.read_with(window, |panel, _| assert_eq!(panel.chat_detail.selection, 1));
    window.simulate_keystrokes("enter");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Member("m2".into())));
    });
    // Back returns to the list at the row that opened the detail.
    window.dispatch_action(BackChatDetail);
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Members));
        assert_eq!(panel.chat_detail.selection, 1);
    });
    panel.update_in(window, |panel, window, _| {
        let row = panel.chat_detail.row_focus.get("members/m2").expect("row focus handle");
        assert!(row.is_focused(window), "member row m2 regains focus");
    });

    // Composer focus keeps input priority: the detail back action is not handled.
    click_control(window, "teams-chat-input");
    draw(window);
    window.dispatch_action(BackChatDetail);
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Members));
        assert_eq!(panel.chat_detail.stack.len(), 1, "composer focus must not pop the detail");
    });

    // Focusing the detail again makes the same action pop one level.
    panel.update_in(window, |panel, window, cx| panel.detail_focus.focus(window, cx));
    draw(window);
    window.dispatch_action(BackChatDetail);
    draw(window);
    panel.read_with(window, |panel, _| assert!(!panel.chat_detail.is_open()));
}

#[gpui::test]
fn navigate_back_mouse_event_and_local_back_action_pop_one_level(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    open_tasks(window);
    click_control(window, "teams-detail-task-job1");
    draw(window);
    let detail = window.debug_bounds("teams-chat-detail").unwrap();
    window.simulate_mouse_down(
        detail.center(),
        MouseButton::Navigate(gpui::NavigationDirection::Back),
        Modifiers::default(),
    );
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.stack, vec![ChatDetailView::Members, ChatDetailView::Tasks]);
    });
    // The native Windows hook routes the same action through the shell.
    window.dispatch_action(BackChatDetail);
    draw(window);
    panel.read_with(window, |panel, _| assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Members)));
    // Back from tasks returns through the drawer home.
    window.dispatch_action(BackChatDetail);
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.chat_detail.is_open());
        assert_eq!(panel.selected_thread_id, "general");
    });
}

#[gpui::test]
fn right_sidebar_member_detail_back_restores_the_previous_view_and_row_focus(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(snapshot());
        panel.set_active(true, None, cx);
    });
    draw(window);
    assert!(window.debug_bounds("teams-member-m1").is_some());
    click_control(window, "teams-member-detail-m1");
    draw(window);
    assert!(window.debug_bounds("teams-sidebar-member-detail").is_some());
    assert!(window.debug_bounds("teams-sidebar-member-detail-body").is_some());
    assert!(window.debug_bounds("teams-member-m1").is_none());
    panel.read_with(window, |panel, _| {
        assert!(panel.sidebar_member_detail.is_some());
        assert_eq!(panel.segment, Segment::Overview);
    });
    // Native back / Alt+← / Esc action restores the Overview and member focus.
    window.dispatch_action(BackChatDetail);
    draw(window);
    assert!(window.debug_bounds("teams-sidebar-member-detail").is_none());
    panel.read_with(window, |panel, _| {
        assert!(panel.sidebar_member_detail.is_none());
        assert_eq!(panel.segment, Segment::Overview);
    });
    panel.update_in(window, |panel, window, cx| {
        let row = panel.member_row_focus("m1", cx);
        assert!(row.is_focused(window), "member row m1 regains focus after back");
    });

    // Re-open and take the back button path; focus elsewhere leaves it alone.
    click_control(window, "teams-member-detail-m1");
    draw(window);
    panel.update_in(window, |panel, window, cx| {
        let other = cx.focus_handle();
        window.focus(&other, cx);
        assert!(panel.sidebar_member_detail.is_some());
    });
    window.dispatch_action(BackChatDetail);
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.sidebar_member_detail.is_some(), "unfocused detail ignores back");
    });
    click_control(window, "teams-sidebar-member-back");
    draw(window);
    panel.read_with(window, |panel, _| assert!(panel.sidebar_member_detail.is_none()));
}
