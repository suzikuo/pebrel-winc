//! Native chat-card interaction tests: form/quick submit, inline validation,
//! failure retry, duplicate guards, closed/expired states, keyboard and layout.

use super::*;
use crate::teams::{CardResponse, CardState, CardSubmitError, CardSubmitOutcome, ThreadInfo};
use std::sync::Mutex;

fn form_card_json() -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "title": "先做哪项？",
        "description": "请一次性选择并补充说明",
        "questions": [
            { "id": "priority", "type": "single", "prompt": "优先级", "required": true,
              "options": [
                { "id": "high", "label": "先做高优" },
                { "id": "low", "label": "先做低优" }
              ] },
            { "id": "areas", "type": "multi", "prompt": "涉及范围", "required": true, "min": 1, "max": 2,
              "options": [
                { "id": "ui", "label": "界面" },
                { "id": "hub", "label": "服务端" },
                { "id": "docs", "label": "文档" }
              ] },
            { "id": "note", "type": "text", "prompt": "补充反馈", "required": false, "max_length": 20,
              "placeholder": "一句话备注" }
        ],
        "quick_submit": false,
        "visibility": "author",
        "responders": ["human"]
    })
}

fn quick_card_json() -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "title": "现在继续吗？",
        "questions": [
            { "id": "go", "type": "single", "prompt": "确认", "required": true,
              "options": [
                { "id": "go", "label": "继续" },
                { "id": "stop", "label": "暂停" }
              ] }
        ],
        "quick_submit": true,
        "visibility": "author",
        "responders": ["human"]
    })
}

fn card_message(id: &str, card: serde_json::Value, state: serde_json::Value) -> TeamMessage {
    TeamMessage {
        id: id.to_owned(),
        thread_id: "general".to_owned(),
        from_id: "pm".to_owned(),
        to_id: "all".to_owned(),
        kind: "card".to_owned(),
        body: "卡片摘要".to_owned(),
        status: "acked".to_owned(),
        card: Some(serde_json::from_value(card).unwrap()),
        card_state: Some(serde_json::from_value(state).unwrap()),
        ..Default::default()
    }
}

fn card_snapshot(messages: Vec<TeamMessage>) -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.jobs.clear();
    data.members = vec![
        Member {
            id: "pm".into(),
            role: "产研主管".into(),
            state: "idle".into(),
            ..Default::default()
        },
        Member {
            id: "dev".into(),
            role: "研发".into(),
            state: "idle".into(),
            ..Default::default()
        },
    ];
    data.threads = vec![ThreadInfo {
        id: "general".into(),
        title: "general".into(),
        kind: "team".into(),
        ..Default::default()
    }];
    data.recent_messages = messages;
    data
}

fn open_cards(
    cx: &mut TestAppContext,
    data: TeamsSnapshot,
) -> (Entity<TeamsPanel>, &mut VisualTestContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    (panel, window)
}

fn click_id(window: &mut VisualTestContext, selector: &str) {
    let bounds =
        debug_bounds(window, selector).unwrap_or_else(|| panic!("missing control {selector}"));
    window.simulate_click(bounds.center(), Modifiers::default());
}

type RecordedCardCall = (String, String, CardResponse);

fn card_seam(
    handler: impl Fn(usize, &str, &str, &CardResponse) -> Result<CardSubmitOutcome, CardSubmitError>
        + Send
        + Sync
        + 'static,
) -> (TeamsSubmitCard, Arc<Mutex<Vec<RecordedCardCall>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sink = calls.clone();
    let handler = Arc::new(handler);
    let seam = Arc::new(move |project: &str, message: &str, response: &CardResponse| {
        let index = {
            let mut recorded = sink.lock().unwrap();
            recorded.push((project.to_owned(), message.to_owned(), response.clone()));
            recorded.len() - 1
        };
        handler(index, project, message, response)
    });
    (seam, calls)
}

fn answered_outcome(response: &CardResponse) -> CardSubmitOutcome {
    let state: CardState = serde_json::from_value(serde_json::json!({
        "status": "answered",
        "reason": "answered",
        "answered_by": "human",
        "answered_at": "2026-12-18T12:00:00.000Z",
        "response": response
    }))
    .unwrap();
    CardSubmitOutcome {
        ok: true,
        card_state: state,
        response: Some(response.clone()),
        idempotent: false,
        message: None,
        result_message: None,
    }
}

fn debug_bounds(
    window: &mut VisualTestContext,
    selector: impl Into<String>,
) -> Option<gpui::Bounds<gpui::Pixels>> {
    let selector: &'static str = Box::leak(selector.into().into_boxed_str());
    window.debug_bounds(selector)
}

#[gpui::test]
fn card_form_validates_in_place_and_submits_once_with_feedback(cx: &mut TestAppContext) {
    let data = card_snapshot(vec![card_message(
        "msg-card",
        form_card_json(),
        serde_json::json!({ "status": "open" }),
    )]);
    let (panel, window) = open_cards(cx, data);
    let (seam, calls) = card_seam(|_, _, _, response| Ok(answered_outcome(response)));
    panel.update(window, |panel, _| panel.card_ui.submit_card_fn = seam);
    panel.update(window, |panel, _| {
        panel.send_thread_message_fn = Arc::new(|_, _, _, _, _, _| {
            panic!("card interactions must not send chat messages");
        });
    });
    draw(window);
    assert!(window.debug_bounds("teams-card-title-msg-card").is_some());
    assert!(window.debug_bounds("teams-card-question-msg-card-priority").is_some());
    assert!(window.debug_bounds("teams-card-submit-msg-card").is_some());
    assert!(window.debug_bounds("teams-card-status-msg-card").is_none());

    // Empty form: inline required hints appear and no network call is made.
    click_id(window, "teams-card-submit-msg-card");
    draw(window);
    assert!(calls.lock().unwrap().is_empty());
    assert!(window.debug_bounds("teams-card-issue-msg-card-priority").is_some());
    assert!(window.debug_bounds("teams-card-issue-msg-card-areas").is_some());

    // Selecting toggles locally without waking the initiator.
    click_id(window, "teams-card-option-msg-card-priority-high");
    draw(window);
    assert!(calls.lock().unwrap().is_empty(), "option toggles never submit");
    assert!(window.debug_bounds("teams-card-issue-msg-card-priority").is_none());
    assert!(window.debug_bounds("teams-card-issue-msg-card-areas").is_some());

    // Multi limits show an inline error instead of submitting beyond max.
    click_id(window, "teams-card-option-msg-card-areas-ui");
    click_id(window, "teams-card-option-msg-card-areas-hub");
    click_id(window, "teams-card-option-msg-card-areas-docs");
    draw(window);
    click_id(window, "teams-card-submit-msg-card");
    draw(window);
    assert!(calls.lock().unwrap().is_empty());
    assert!(window.debug_bounds("teams-card-issue-msg-card-areas").is_some());
    click_id(window, "teams-card-option-msg-card-areas-docs");
    draw(window);
    assert!(window.debug_bounds("teams-card-issue-msg-card-areas").is_none());

    // Typing feedback never touches the group composer and Enter is consumed.
    click_id(window, "teams-card-input-msg-card-note");
    window.simulate_input("请尽快");
    draw(window);
    window.simulate_keystrokes("enter");
    draw(window);
    panel.read_with(window, |panel, cx| {
        assert_eq!(panel.card_ui.entries["msg-card"].draft.text("note"), "请尽快");
        assert!(panel.chat_input.as_ref().unwrap().read(cx).value().is_empty());
        assert!(!panel.chat_draft.has_text);
    });
    assert!(calls.lock().unwrap().is_empty());

    // Submit once; a second invocation before the background result finishes
    // must hit the in-flight guard.
    let submit = window.debug_bounds("teams-card-submit-msg-card").unwrap();
    window.simulate_click(submit.center(), Modifiers::default());
    panel.update(window, |panel, cx| {
        let card = panel.data.recent_messages[0].card.clone().unwrap();
        panel.card_submit("msg-card".into(), card, cx);
    });
    window.run_until_parked();
    draw(window);
    {
        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1, "duplicate click submits once");
        assert_eq!(recorded[0].0, "proj");
        assert_eq!(recorded[0].1, "msg-card");
        let answers = &recorded[0].2.answers;
        assert_eq!(answers[0].option_ids, vec!["high"]);
        assert_eq!(answers[1].option_ids, vec!["ui", "hub"]);
        assert_eq!(answers[2].text.as_deref(), Some("请尽快"));
    }
    assert!(window.debug_bounds("teams-card-status-msg-card").is_some());
    assert!(window.debug_bounds("teams-card-submit-msg-card").is_none());
    assert!(window.debug_bounds("teams-card-option-msg-card-priority-high").is_none());
    assert!(window.debug_bounds("teams-card-answer-msg-card-priority").is_some());
    assert!(window.debug_bounds("teams-card-answer-msg-card-areas").is_some());
    assert!(window.debug_bounds("teams-card-answer-msg-card-note").is_some());
    panel.read_with(window, |panel, _| {
        assert!(panel.card_ui.entries["msg-card"].override_state.as_ref().unwrap().is_answered());
    });
}

#[gpui::test]
fn card_failure_preserves_draft_and_retries_after_network_outage(cx: &mut TestAppContext) {
    let data = card_snapshot(vec![card_message(
        "msg-card",
        form_card_json(),
        serde_json::json!({ "status": "open" }),
    )]);
    let (panel, window) = open_cards(cx, data);
    let (seam, calls) = card_seam(|index, _, _, response| {
        if index == 0 {
            Err(CardSubmitError {
                status: 0,
                code: "hub_unavailable".into(),
                field: None,
                detail: Some("connection refused".into()),
                card_state: None,
            })
        } else {
            Ok(answered_outcome(response))
        }
    });
    panel.update(window, |panel, _| panel.card_ui.submit_card_fn = seam);
    draw(window);

    click_id(window, "teams-card-option-msg-card-priority-high");
    click_id(window, "teams-card-option-msg-card-areas-ui");
    click_id(window, "teams-card-input-msg-card-note");
    window.simulate_input("断网前填写");
    draw(window);
    click_id(window, "teams-card-submit-msg-card");
    window.run_until_parked();
    draw(window);
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(window.debug_bounds("teams-card-error-msg-card").is_some());
    assert!(window.debug_bounds("teams-card-retry-msg-card").is_some());
    assert!(window.debug_bounds("teams-card-submit-msg-card").is_some());
    panel.read_with(window, |panel, _| {
        let entry = &panel.card_ui.entries["msg-card"];
        assert_eq!(entry.draft.option_selections["priority"], vec!["high"]);
        assert_eq!(entry.draft.option_selections["areas"], vec!["ui"]);
        assert_eq!(entry.draft.text("note"), "断网前填写");
        assert!(!entry.submitting);
    });

    // While the panel knows the service is offline, submit reports locally and
    // leaves the draft untouched.
    panel.update(window, |panel, cx| {
        panel.data.daemon_offline = true;
        let card = panel.data.recent_messages[0].card.clone().unwrap();
        panel.card_submit("msg-card".into(), card, cx);
    });
    draw(window);
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(window.debug_bounds("teams-card-error-msg-card").is_some());
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.card_ui.entries["msg-card"].draft.text("note"), "断网前填写");
    });

    panel.update(window, |panel, _| panel.data.daemon_offline = false);
    click_id(window, "teams-card-retry-msg-card");
    window.run_until_parked();
    draw(window);
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert!(window.debug_bounds("teams-card-error-msg-card").is_none());
    assert!(window.debug_bounds("teams-card-status-msg-card").is_some());
    assert!(window.debug_bounds("teams-card-retry-msg-card").is_none());
}

#[gpui::test]
fn quick_card_click_submits_immediately_and_blocks_duplicate_clicks(cx: &mut TestAppContext) {
    let data = card_snapshot(vec![card_message(
        "msg-quick",
        quick_card_json(),
        serde_json::json!({ "status": "open" }),
    )]);
    let (panel, window) = open_cards(cx, data);
    let (seam, calls) = card_seam(|_, _, _, response| Ok(answered_outcome(response)));
    panel.update(window, |panel, _| panel.card_ui.submit_card_fn = seam);
    draw(window);
    assert!(window.debug_bounds("teams-card-quick-hint-msg-quick").is_some());
    assert!(window.debug_bounds("teams-card-submit-msg-quick").is_none());
    assert!(window.debug_bounds("teams-card-option-msg-quick-go-go").is_some());

    let option = window.debug_bounds("teams-card-option-msg-quick-go-go").unwrap();
    window.simulate_click(option.center(), Modifiers::default());
    panel.update(window, |panel, cx| {
        let card = panel.data.recent_messages[0].card.clone().unwrap();
        let question = card.questions[0].clone();
        panel.card_quick_submit(
            "msg-quick".into(),
            card.clone(),
            question.clone(),
            "go".into(),
            cx,
        );
        panel.card_quick_submit("msg-quick".into(), card, question, "go".into(), cx);
    });
    window.run_until_parked();
    draw(window);
    assert_eq!(calls.lock().unwrap().len(), 1, "double click records one answer");
    assert_eq!(calls.lock().unwrap()[0].2.answers[0].option_ids, vec!["go"]);
    assert!(window.debug_bounds("teams-card-status-msg-quick").is_some());
    assert!(window.debug_bounds("teams-card-option-msg-quick-go-go").is_none());
}

#[gpui::test]
fn closed_expired_and_answered_cards_show_reason_and_are_read_only(cx: &mut TestAppContext) {
    let mut shared = form_card_json();
    shared["visibility"] = serde_json::json!("shared");
    let answered_state = serde_json::json!({
        "status": "answered",
        "reason": "answered",
        "answered_by": "dev",
        "answered_at": "2026-12-18T12:00:00.000Z",
        "response": { "answers": [
            { "question_id": "priority", "option_ids": ["high"] },
            { "question_id": "areas", "option_ids": ["hub"] },
            { "question_id": "note", "text": "服务端优先" }
        ] }
    });
    let data = card_snapshot(vec![
        card_message(
            "msg-expired",
            form_card_json(),
            serde_json::json!({ "status": "expired", "reason": "expired" }),
        ),
        card_message(
            "msg-closed",
            form_card_json(),
            serde_json::json!({ "status": "closed", "reason": "已换方案" }),
        ),
        card_message("msg-answered", shared, answered_state),
    ]);
    let (panel, window) = open_cards(cx, data);
    let (seam, calls) = card_seam(|_, _, _, response| Ok(answered_outcome(response)));
    panel.update(window, |panel, _| panel.card_ui.submit_card_fn = seam);
    draw(window);
    for (id, state) in
        [("msg-expired", "expired"), ("msg-closed", "closed"), ("msg-answered", "answered")]
    {
        assert!(debug_bounds(window, format!("teams-card-status-{id}")).is_some());
        assert!(debug_bounds(window, format!("teams-card-option-{id}-priority-high")).is_none());
        assert!(debug_bounds(window, format!("teams-card-submit-{id}")).is_none());
        panel.read_with(window, |panel, _| {
            assert_eq!(
                panel
                    .data
                    .recent_messages
                    .iter()
                    .find(|m| m.id == id)
                    .unwrap()
                    .card_state
                    .as_ref()
                    .unwrap()
                    .status,
                state
            );
        });
    }
    assert!(window.debug_bounds("teams-card-answer-msg-answered-priority").is_some());
    assert!(window.debug_bounds("teams-card-answer-msg-answered-areas").is_some());
    assert!(window.debug_bounds("teams-card-answer-msg-answered-note").is_some());
    assert!(calls.lock().unwrap().is_empty());
    assert!(panel.read_with(window, |panel, _| panel.card_ui.entries.is_empty()));
}

#[gpui::test]
fn card_keyboard_tab_enter_operates_options_and_submit_without_sending_chat(
    cx: &mut TestAppContext,
) {
    let simple = serde_json::json!({
        "version": 1,
        "title": "继续吗？",
        "questions": [
            { "id": "go", "type": "single", "prompt": "确认", "required": true,
              "options": [
                { "id": "yes", "label": "继续" },
                { "id": "no", "label": "暂停" }
              ] }
        ],
        "quick_submit": false,
        "visibility": "author",
        "responders": ["human"]
    });
    let data = card_snapshot(vec![card_message(
        "msg-keys",
        simple,
        serde_json::json!({ "status": "open" }),
    )]);
    let (panel, window) = open_cards(cx, data);
    let (seam, calls) = card_seam(|_, _, _, response| Ok(answered_outcome(response)));
    let chat_sends = Arc::new(AtomicUsize::new(0));
    let sends = chat_sends.clone();
    panel.update(window, |panel, _| {
        panel.card_ui.submit_card_fn = seam;
        panel.send_thread_message_fn = Arc::new(move |_, _, _, _, _, _| {
            sends.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        });
    });
    draw(window);
    // Click focuses the first option; Tab moves to the second, Enter activates it.
    click_id(window, "teams-card-option-msg-keys-go-yes");
    draw(window);
    window.simulate_keystrokes("tab");
    draw(window);
    window.simulate_keystrokes("enter");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.card_ui.entries["msg-keys"].draft.option_selections["go"], vec!["no"]);
    });
    // Tab to the submit action and activate it with Enter.
    window.simulate_keystrokes("tab");
    draw(window);
    window.simulate_keystrokes("enter");
    window.run_until_parked();
    draw(window);
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(calls.lock().unwrap()[0].2.answers[0].option_ids, vec!["no"]);
    assert_eq!(chat_sends.load(Ordering::SeqCst), 0, "card key handling never sends chat");
    assert!(window.debug_bounds("teams-card-status-msg-keys").is_some());
}

#[gpui::test]
fn card_refresh_keeps_draft_and_long_options_wrap_in_narrow_sidebar(cx: &mut TestAppContext) {
    let long_label = "这是一条很长的选项文案，用来验证窄侧栏中自动换行和按钮纵向排列，并混合 English words for wrapping"
        .to_owned();
    let long_card = serde_json::json!({
        "version": 1,
        "title": "请选择一个非常长的标题来检查窄侧栏中的换行与阅读顺序",
        "questions": [
            { "id": "long", "type": "single", "prompt": "长题目：请确认这个选项在窄宽度下是否会正确换行而不遮挡其他控件",
              "required": true,
              "options": [
                { "id": "a", "label": long_label },
                { "id": "b", "label": "较短选项" }
              ] }
        ],
        "quick_submit": false,
        "visibility": "author",
        "responders": ["human"]
    });
    let data = card_snapshot(vec![
        TeamMessage {
            id: "history".into(),
            thread_id: "general".into(),
            from_id: "pm".into(),
            to_id: "all".into(),
            kind: "chat".into(),
            body: "历史消息".repeat(30),
            ..Default::default()
        },
        card_message("msg-long", long_card, serde_json::json!({ "status": "open" })),
    ]);
    let (panel, window) = open_cards(cx, data.clone());
    window.simulate_resize(size(px(360.0), px(900.0)));
    panel.update(window, |panel, cx| {
        panel.wide_chat = false;
        cx.notify();
    });
    draw(window);
    let stream = window.debug_bounds("teams-chat-stream").unwrap();
    let option = window.debug_bounds("teams-card-option-msg-long-long-a").unwrap();
    assert!(option.left() >= stream.left() && option.right() <= stream.right());
    assert!(option.size.height > px(34.0), "long option wraps: {option:?}");
    let submit = window.debug_bounds("teams-card-submit-msg-long").unwrap();
    assert!(submit.right() <= stream.right());

    click_id(window, "teams-card-option-msg-long-long-b");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.card_ui.entries["msg-long"].draft.option_selections["long"], vec!["b"]);
    });
    // A refresh that keeps the card open must not wipe the local draft.
    panel.update(window, |panel, cx| {
        panel.apply(
            TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Ok(data),
                matches: Vec::new(),
            },
            cx,
        );
        cx.notify();
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.card_ui.entries["msg-long"].draft.option_selections["long"], vec!["b"]);
    });
    assert!(window.debug_bounds("teams-card-option-msg-long-long-b").is_some());
}
