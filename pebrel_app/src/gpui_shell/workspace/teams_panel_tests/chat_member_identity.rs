//! Same-role member identity: stable badges, disambiguated text and ID-based
//! mention recipients across chat messages, member lists and the @ picker.

use super::*;

fn same_role_snapshot() -> TeamsSnapshot {
    let mut data = chat_snapshot();
    data.members = vec![
        Member {
            id: "dev".to_owned(),
            role: "研发".to_owned(),
            state: "idle".to_owned(),
            pane_id: Some(11),
            window_id: Some(1),
            ..Member::default()
        },
        Member {
            id: "temp-dev-workbuddy".to_owned(),
            role: "研发".to_owned(),
            state: "running".to_owned(),
            pane_id: Some(12),
            window_id: Some(1),
            ..Member::default()
        },
    ];
    data.thread_messages.clear();
    data.active_thread_id = None;
    data.recent_messages = vec![
        TeamMessage {
            seq: 1,
            id: "msg-dev".to_owned(),
            thread_id: "general".to_owned(),
            from_id: "dev".to_owned(),
            to_id: "temp-dev-workbuddy".to_owned(),
            kind: "chat".to_owned(),
            body: "来自常驻研发".to_owned(),
            status: "delivered".to_owned(),
            created_at: Some("2026-12-15T09:00:00.000Z".to_owned()),
            ..Default::default()
        },
        TeamMessage {
            seq: 2,
            id: "msg-temp".to_owned(),
            thread_id: "general".to_owned(),
            from_id: "temp-dev-workbuddy".to_owned(),
            to_id: "dev".to_owned(),
            kind: "chat".to_owned(),
            body: "来自临时研发".to_owned(),
            status: "delivered".to_owned(),
            created_at: Some("2026-12-15T09:01:00.000Z".to_owned()),
            ..Default::default()
        },
    ];
    data
}

#[test]
fn same_role_avatar_initials_and_colors_are_stable_and_distinct() {
    let dev = member_identity::avatar_text("dev");
    let temp = member_identity::avatar_text("temp-dev-workbuddy");
    assert_eq!(dev, "DE");
    assert_eq!(temp, "TD");
    assert_ne!(dev, temp);
    assert_eq!(member_identity::avatar_text("temp-dev-workbuddy"), temp);
    let dev_color = member_identity::avatar_color("dev");
    let temp_color = member_identity::avatar_color("temp-dev-workbuddy");
    assert_eq!(member_identity::avatar_color("dev"), dev_color);
    assert_eq!(member_identity::avatar_color("temp-dev-workbuddy"), temp_color);
    assert_ne!(dev_color, temp_color);
    assert_eq!(member_identity::avatar_text(""), "?");
}

#[test]
fn participant_label_uses_the_same_disambiguated_name_as_lists_and_mentions() {
    let members = same_role_snapshot().members;
    let zh = crate::i18n::UiLanguage::ZhCn;
    assert_eq!(format::participant_label(zh, &members, "dev"), "研发 · dev");
    assert_eq!(
        format::participant_label(zh, &members, "temp-dev-workbuddy"),
        "研发 · temp-dev-workbuddy"
    );
    assert_eq!(format::participant_label(zh, &members, "system"), "系统");
    assert_eq!(format::participant_label(zh, &members, "merge-worker"), "合并助手");
    assert_eq!(format::member_name(&members[0]), "研发 · dev");
}

#[gpui::test]
fn same_role_members_are_visually_distinct_in_chat_lists_and_mention_picker(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(same_role_snapshot());
        panel.set_active(true, None, cx);
    });
    draw(window);

    // Overview roster rows carry the stable per-member avatar.
    assert!(window.debug_bounds("teams-member-avatar-dev").is_some());
    assert!(window.debug_bounds("teams-member-avatar-temp-dev-workbuddy").is_some());

    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    // Both senders render an avatar even though their role text is identical.
    assert!(window.debug_bounds("teams-avatar-msg-dev").is_some());
    assert!(window.debug_bounds("teams-avatar-msg-temp").is_some());

    // Main-chat member detail list repeats the same avatar for the same ids.
    click_control(window, "teams-chat-details");
    draw(window);
    assert!(window.debug_bounds("teams-detail-member-avatar-dev").is_some());
    assert!(window.debug_bounds("teams-detail-member-avatar-temp-dev-workbuddy").is_some());
    click_control(window, "teams-detail-close");
    draw(window);

    // The grouped @ picker keeps the broadcast row and gives each same-role
    // member its own avatar; keyboard selection confirms by member id.
    click_control(window, "teams-chat-input");
    window.simulate_input("@");
    draw(window);
    assert!(window.debug_bounds("teams-mention-all").is_some());
    assert!(window.debug_bounds("teams-mention-avatar-dev").is_some());
    assert!(window.debug_bounds("teams-mention-avatar-temp-dev-workbuddy").is_some());
    window.simulate_keystrokes("down");
    draw(window);
    assert!(window.debug_bounds("teams-mention-dev-checked").is_some());
    window.simulate_keystrokes("enter");
    draw(window);
    panel.read_with(window, |panel, cx| {
        let value = panel.chat_input.as_ref().unwrap().read(cx).value();
        assert_eq!(value.as_str(), "@dev ");
    });
    // Choosing the other same-role member inserts its own member id.
    window.simulate_input("@");
    draw(window);
    assert!(window.debug_bounds("teams-mention-all").is_some());
    assert!(window.debug_bounds("teams-mention-avatar-temp-dev-workbuddy").is_some());
    click_control(window, "teams-mention-temp-dev-workbuddy");
    draw(window);
    panel.read_with(window, |panel, cx| {
        let value = panel.chat_input.as_ref().unwrap().read(cx).value();
        assert_eq!(value.as_str(), "@dev @temp-dev-workbuddy ");
    });
}
