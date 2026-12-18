//! Main-chat member/task details and the shared browser-style back stack.

use super::*;
use crate::gpui_shell::workspace::teams_panel::chat_details::ChatDetailView;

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
fn detail_navigation_pops_one_level_per_back_and_keeps_the_conversation_mounted(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_conversation(cx);
    // The task entry advertises the job waiting for review.
    assert!(window.debug_bounds("teams-chat-tasks").is_some());
    click_control(window, "teams-chat-tasks");
    draw(window);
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
        window.debug_bounds("teams-chat-tasks"),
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
    click_control(window, "teams-chat-members");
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
fn opening_the_same_root_keeps_depth_and_closing_restores_input_focus(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_conversation(cx);
    click_control(window, "teams-chat-members");
    draw(window);
    click_control(window, "teams-detail-member-m1");
    draw(window);
    // Re-opening "members" from the title bar must not stack a second root.
    click_control(window, "teams-chat-members");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.stack.len(), 2);
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Member("m1".into())));
    });
    click_control(window, "teams-detail-close");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_none());
    // The draft typed before opening survives opening and closing the detail.
    window.simulate_input("draft text");
    draw(window);
    click_control(window, "teams-chat-tasks");
    draw(window);
    click_control(window, "teams-detail-close");
    draw(window);
    panel.update(window, |panel, cx| {
        assert_eq!(panel.current_draft_text(cx), "draft text");
    });
}

#[gpui::test]
fn wide_chat_places_the_detail_beside_the_conversation(cx: &mut TestAppContext) {
    let (panel, window) = open_conversation(cx);
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-chat-tasks");
    draw(window);
    let conversation = window.debug_bounds("teams-view-messages").unwrap();
    let detail = window.debug_bounds("teams-chat-detail").unwrap();
    // Side by side: the two columns never overlap.
    assert!(
        detail.left() >= conversation.right(),
        "conversation={conversation:?} detail={detail:?}"
    );
    // Narrow keeps the overlay inside the conversation bounds as well.
    panel.update(window, |panel, cx| {
        panel.wide_chat = false;
        cx.notify();
    });
    draw(window);
    let conversation = window.debug_bounds("teams-view-messages").unwrap();
    let detail = window.debug_bounds("teams-chat-detail").unwrap();
    assert!(
        detail.left() >= conversation.left() && detail.right() <= conversation.right(),
        "conversation={conversation:?} detail={detail:?}"
    );
}
