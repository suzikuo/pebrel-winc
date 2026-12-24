//! Targeted unit and GPUI regressions for chat feed folding, card-result
//! receipt folding, local timestamps, and compact short model metadata.

use super::*;
use crate::teams::{CardOption, CardQuestion, CardState, MessageCard, ThreadInfo};

fn shared_fetch(state: Arc<std::sync::Mutex<TeamsSnapshot>>) -> TeamsFetch {
    Arc::new(move |_query: TeamsFetchQuery| TeamsFetchResult {
        endpoint: Some(endpoint()),
        online: true,
        snapshot: Ok(state.lock().unwrap().clone()),
        matches: Vec::new(),
    })
}

fn sample_snapshot() -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.members = vec![
        Member {
            id: "dev".to_owned(),
            role: "研发".to_owned(),
            state: "idle".to_owned(),
            cli: "pi".to_owned(),
            model: "openai/gpt-6.2-sol".to_owned(),
            context_limit_tokens: Some(64_000),
            ..Member::default()
        },
        Member {
            id: "no-model".to_owned(),
            role: "访客".to_owned(),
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
            id: "second".to_owned(),
            title: "第二频道".to_owned(),
            kind: "team".to_owned(),
            ..ThreadInfo::default()
        },
    ];
    data.recent_messages.clear();
    data.thread_messages.clear();
    data
}

fn long_text(prefix: &str, lines: usize) -> String {
    (1..=lines).map(|i| format!("{prefix} 第 {i} 行内容")).collect::<Vec<_>>().join("\n")
}

fn plain_msg(id: &str, thread_id: &str, from_id: &str, body: &str, seq: u64) -> TeamMessage {
    TeamMessage {
        seq,
        id: id.to_owned(),
        thread_id: thread_id.to_owned(),
        from_id: from_id.to_owned(),
        to_id: "all".to_owned(),
        kind: "chat".to_owned(),
        body: body.to_owned(),
        created_at: Some("2026-12-07T23:30:05Z".to_owned()),
        ..Default::default()
    }
}

#[test]
fn timestamps_convert_to_local_zone_with_offset_cross_day_and_legacy_fallback() {
    let plus8 = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
    let minus5 = chrono::FixedOffset::west_opt(5 * 3600).unwrap();

    // UTC Z → UTC+8 (same day).
    assert_eq!(
        format::format_time_in("2026-12-07T14:34:12.248Z", &plus8),
        Some(("22:34".to_owned(), "2026-12-07 22:34:12 +08:00".to_owned())),
    );
    // Explicit offset +09:00 → UTC+8.
    assert_eq!(
        format::format_time_in("2026-12-07T23:45:05+09:00", &plus8),
        Some(("22:45".to_owned(), "2026-12-07 22:45:05 +08:00".to_owned())),
    );
    // Cross-day forward (2026-12-07 23:30 UTC → 2026-12-08 07:30 +08:00).
    assert_eq!(
        format::format_time_in("2026-12-07T23:30:05Z", &plus8),
        Some(("07:30".to_owned(), "2026-12-08 07:30:05 +08:00".to_owned())),
    );
    // Cross-day backward (2026-12-08 01:30 +02:00 → 2026-12-07 18:30 -05:00).
    assert_eq!(
        format::format_time_in("2026-12-08T01:30:05+02:00", &minus5),
        Some(("18:30".to_owned(), "2026-12-07 18:30:05 -05:00".to_owned())),
    );
    // Unparseable legacy stamps return None from parser and remain intact for display.
    assert_eq!(format::format_time_in("no-timestamp", &plus8), None);
    assert_eq!(format::format_time_in("2026-12-07 14:34", &plus8), None);
    assert_eq!(format::format_time_in("   ", &plus8), None);
    assert_eq!(
        format::message_time_display("no-timestamp"),
        ("no-timestamp".to_owned(), "no-timestamp".to_owned()),
    );
    assert_eq!(
        format::message_time_display("昨天上午"),
        ("昨天上午".to_owned(), "昨天上午".to_owned()),
    );

    // System-local helper matches chrono::Local directly.
    let sample = "2026-12-07T23:30:05Z";
    let expected = chrono::DateTime::parse_from_rfc3339(sample)
        .unwrap()
        .with_timezone(&chrono::Local);
    assert_eq!(short_time(sample), expected.format("%H:%M").to_string());
    assert_eq!(
        format::message_time_display(sample).1,
        expected.format("%Y-%m-%d %H:%M:%S %:z").to_string(),
    );
}

#[test]
fn short_model_badge_strips_provider_prefix_and_handles_missing_metadata() {
    let make = |cli: &str, model: &str| Member {
        id: "dev".to_owned(),
        cli: cli.to_owned(),
        model: model.to_owned(),
        ..Default::default()
    };
    assert_eq!(
        format::short_model_badge(&make("pi", "openai/gpt-6.2-sol")),
        Some(("pi·gpt-6.2-sol".to_owned(), "pi · openai/gpt-6.2-sol".to_owned())),
    );
    assert_eq!(
        format::short_model_badge(&make("pi", "openrouter/anthropic/claude-sonnet-4")),
        Some((
            "pi·claude-sonnet-4".to_owned(),
            "pi · openrouter/anthropic/claude-sonnet-4".to_owned(),
        )),
    );
    assert_eq!(
        format::short_model_badge(&make("", "openai/gpt-6.2-sol")),
        Some(("gpt-6.2-sol".to_owned(), "openai/gpt-6.2-sol".to_owned())),
    );
    assert_eq!(
        format::short_model_badge(&make("ollama", "llama3:8b")),
        Some(("ollama·llama3:8b".to_owned(), "ollama · llama3:8b".to_owned())),
    );
    assert_eq!(
        format::short_model_badge(&make("codex", "default")),
        Some(("codex".to_owned(), "codex · default".to_owned())),
    );
    assert_eq!(
        format::short_model_badge(&make("codex", "")),
        Some(("codex".to_owned(), "codex".to_owned())),
    );
    assert_eq!(format::short_model_badge(&make("", "")), None);
    assert_eq!(format::short_model_badge(&make("  ", "default")), None);
}

#[gpui::test]
fn long_messages_fold_as_history_preserve_manual_state_and_anchor_on_collapse(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    window.simulate_resize(size(px(1000.), px(420.)));
    let mut data = sample_snapshot();
    let mut m1 = plain_msg("m-old", "general", "dev", &long_text("历史", 28), 1);
    m1.attachments = vec!["README.md".to_owned()];
    let m2 = plain_msg("m-latest", "general", "dev", &long_text("最新", 28), 2);
    let m3 = plain_msg("m-second", "second", "dev", "另一个频道消息", 3);
    data.recent_messages = vec![m1, m2, m3];

    let state = Arc::new(std::sync::Mutex::new(data));
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = shared_fetch(state.clone());
        panel.set_active(true, None, cx);
    });
    draw(window);

    // Historical long message defaults collapsed (with attachment chip still intact);
    // latest long message defaults expanded.
    assert!(window.debug_bounds("teams-message-collapsed-m-old").is_some());
    assert!(window.debug_bounds("teams-message-full-m-old").is_none());
    assert!(window.debug_bounds("teams-message-fold-toggle-m-old").is_some());
    assert!(window.debug_bounds("teams-message-files-m-old").is_some());
    assert!(window.debug_bounds("teams-message-full-m-latest").is_some());
    assert!(window.debug_bounds("teams-message-collapsed-m-latest").is_none());

    // Scroll m-old into view before clicking (on initial open the stream is pinned to bottom).
    panel.update(window, |panel, cx| {
        panel.pending_chat_bottom = false;
        panel.chat_scroll.set_offset(gpui::point(px(0.), px(0.)));
        if let Some(feed) = &panel.chat_feed {
            feed.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    });
    draw(window);

    // Clicking the message body itself does NOT toggle fold state.
    let body_center = window.debug_bounds("teams-message-collapsed-m-old").unwrap().center();
    window.simulate_click(body_center, Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-message-collapsed-m-old").is_some());
    assert!(window.debug_bounds("teams-message-full-m-old").is_none());

    // Clicking the fold toggle expands m-old.
    click_control(window, "teams-message-fold-toggle-m-old");
    draw(window);
    assert!(window.debug_bounds("teams-message-full-m-old").is_some());
    assert!(window.debug_bounds("teams-message-collapsed-m-old").is_none());

    // New message arriving makes m-latest history -> auto-collapses;
    // manual override on m-old survives polling!
    {
        let mut guard = state.lock().unwrap();
        guard
            .recent_messages
            .push(plain_msg("m-new", "general", "dev", "短新消息", 4));
    }
    panel.update(window, |panel, cx| {
        panel.data = state.lock().unwrap().clone();
        panel.sync_chat_feed(cx);
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-message-full-m-old").is_some());
    assert!(window.debug_bounds("teams-message-collapsed-m-latest").is_some());

    // Channel switch round-trip preserves m-old's manual expanded state.
    click_control(window, "teams-chat-thread-second");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    assert!(window.debug_bounds("teams-message-full-m-old").is_some());
    assert!(window.debug_bounds("teams-message-collapsed-m-latest").is_some());

    // Scroll so m-old's top is above the viewport while its collapse button is visible,
    // then collapse m-old and verify the viewport anchors back to m-old's top.
    let stream_bounds = window.debug_bounds("teams-chat-stream").unwrap();
    let toggle_bounds = window.debug_bounds("teams-message-fold-toggle-m-old").unwrap();
    let msg_bounds = window.debug_bounds("teams-message-m-old").unwrap();
    let current_y = panel.read_with(window, |panel, _| panel.chat_scroll.offset().y);
    let desired_toggle_bottom = stream_bounds.bottom() - px(24.);
    let target_y = current_y + (desired_toggle_bottom - toggle_bounds.bottom());
    let target_y = target_y.min(px(-40.));
    assert!(
        toggle_bounds.bottom() - msg_bounds.top() > px(100.),
        "expected expanded m-old to be taller than preview"
    );
    panel.update(window, |panel, cx| {
        panel.pending_chat_bottom = false;
        panel.chat_scroll.set_offset(gpui::point(px(0.), target_y));
        if let Some(feed) = &panel.chat_feed {
            feed.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    });
    draw(window);
    let pre_collapse_offset = panel.read_with(window, |panel, _| panel.chat_scroll.offset().y);
    assert!(
        pre_collapse_offset < px(0.),
        "expected scrolled down before collapse, got {pre_collapse_offset:?}"
    );
    click_control(window, "teams-message-fold-toggle-m-old");
    draw(window);
    assert!(window.debug_bounds("teams-message-collapsed-m-old").is_some());
    let stream_top = window.debug_bounds("teams-chat-stream").unwrap().top();
    let msg_top = window.debug_bounds("teams-message-m-old").unwrap().top();
    assert!(
        (msg_top - stream_top).abs() <= px(2.),
        "expected collapsed message anchored near top (stream_top={stream_top:?}, msg_top={msg_top:?})"
    );
}

#[gpui::test]
fn card_result_receipts_use_same_fold_state_even_when_latest_and_cards_stay_full(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    window.simulate_resize(size(px(1000.), px(700.)));
    let mut data = sample_snapshot();
    let make_card = |seq: u64, id: &str, title: &str| TeamMessage {
        seq,
        id: id.to_owned(),
        thread_id: "general".to_owned(),
        from_id: "dev".to_owned(),
        to_id: "human".to_owned(),
        kind: "card".to_owned(),
        body: long_text("卡片正文", 20),
        card: Some(MessageCard {
            version: 1,
            title: title.to_owned(),
            visibility: "shared".to_owned(),
            questions: vec![CardQuestion {
                id: "q1".to_owned(),
                prompt: "请拍板".to_owned(),
                kind: "single_choice".to_owned(),
                required: true,
                options: vec![CardOption {
                    id: "a".to_owned(),
                    label: "方案 A".to_owned(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }),
        card_state: Some(CardState { status: "open".to_owned(), ..Default::default() }),
        ..Default::default()
    };
    let card_msg = make_card(1, "msg-card-q", "选择方案");
    let old_long_msg = plain_msg("m-long-history", "general", "dev", &long_text("历史长消息", 20), 2);
    let long_msg = plain_msg("m-long", "general", "dev", &long_text("最新长消息", 20), 3);
    let receipt_msg = TeamMessage {
        seq: 4,
        id: "msg_card_result_1234567890abcdef".to_owned(),
        thread_id: "general".to_owned(),
        from_id: "human".to_owned(),
        to_id: "dev".to_owned(),
        kind: "reply".to_owned(),
        body: "【卡片答复】选择方案\n请拍板：方案 A".to_owned(),
        created_at: Some("2026-12-07T23:30:05Z".to_owned()),
        ..Default::default()
    };
    let trailing_card_msg = make_card(5, "msg-card-tail", "尾部交互卡");
    data.recent_messages =
        vec![card_msg, old_long_msg, long_msg, receipt_msg, trailing_card_msg];

    let state = Arc::new(std::sync::Mutex::new(data));
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = shared_fetch(state.clone());
        panel.set_active(true, None, cx);
    });
    draw(window);

    // Interactive cards (including trailing card) are always full and interactive.
    assert!(window.debug_bounds("teams-message-full-msg-card-q").is_some());
    assert!(window.debug_bounds("teams-message-fold-toggle-msg-card-q").is_none());
    assert!(window.debug_bounds("teams-card-option-msg-card-q-q1-a").is_some());
    assert!(window.debug_bounds("teams-message-full-msg-card-tail").is_some());
    assert!(window.debug_bounds("teams-message-fold-toggle-msg-card-tail").is_none());
    assert!(window.debug_bounds("teams-card-option-msg-card-tail-q1-a").is_some());

    // Historical plain long message defaults collapsed.
    assert!(window.debug_bounds("teams-message-collapsed-m-long-history").is_some());
    // Latest plain long message stays expanded despite trailing receipt and card.
    assert!(window.debug_bounds("teams-message-full-m-long").is_some());
    assert!(window.debug_bounds("teams-message-collapsed-m-long").is_none());
    // Card-result receipt defaults collapsed even when newer than the latest plain message.
    assert!(window.debug_bounds("teams-message-collapsed-msg_card_result_1234567890abcdef").is_some());
    assert!(window.debug_bounds("teams-message-full-msg_card_result_1234567890abcdef").is_none());

    // Scroll to the historical message before clicking its fold toggle (stream opens pinned to bottom).
    panel.update(window, |panel, cx| {
        panel.pending_chat_bottom = false;
        panel.chat_scroll.scroll_to_top_of_item(1);
        if let Some(feed) = &panel.chat_feed {
            feed.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-message-fold-toggle-m-long-history");
    draw(window);
    assert!(window.debug_bounds("teams-message-full-m-long-history").is_some());

    // Scroll back to the tail receipt before toggling it.
    panel.update(window, |panel, cx| {
        panel.pending_chat_bottom = false;
        panel.chat_scroll.scroll_to_bottom();
        if let Some(feed) = &panel.chat_feed {
            feed.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-message-fold-toggle-msg_card_result_1234567890abcdef");
    draw(window);
    assert!(window.debug_bounds("teams-message-full-m-long-history").is_some());
    assert!(window.debug_bounds("teams-message-full-m-long").is_some());
    assert!(window.debug_bounds("teams-message-full-msg_card_result_1234567890abcdef").is_some());

    // Polling refresh retains manual overrides and leaves latest plain & cards intact.
    panel.update(window, |panel, cx| {
        panel.data = state.lock().unwrap().clone();
        panel.sync_chat_feed(cx);
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-message-full-m-long-history").is_some());
    assert!(window.debug_bounds("teams-message-full-m-long").is_some());
    assert!(window.debug_bounds("teams-message-full-msg_card_result_1234567890abcdef").is_some());
    assert!(window.debug_bounds("teams-message-full-msg-card-tail").is_some());

    // Collapse receipt back to compact row.
    click_control(window, "teams-message-fold-toggle-msg_card_result_1234567890abcdef");
    draw(window);
    assert!(window.debug_bounds("teams-message-collapsed-msg_card_result_1234567890abcdef").is_some());
    assert!(window.debug_bounds("teams-message-full-m-long").is_some());

    // When the next plain message arrives, m-long becomes history and auto-collapses
    // while manual expand on m-long-history survives and the next long message opens.
    {
        let mut guard = state.lock().unwrap();
        guard.recent_messages.push(plain_msg(
            "m-next-long",
            "general",
            "dev",
            &long_text("下一条长消息", 20),
            6,
        ));
    }
    panel.update(window, |panel, cx| {
        panel.data = state.lock().unwrap().clone();
        panel.sync_chat_feed(cx);
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-message-full-m-long-history").is_some());
    assert!(window.debug_bounds("teams-message-collapsed-m-long").is_some());
    assert!(window.debug_bounds("teams-message-full-m-next-long").is_some());
    assert!(window.debug_bounds("teams-message-collapsed-msg_card_result_1234567890abcdef").is_some());
    assert!(window.debug_bounds("teams-message-full-msg-card-tail").is_some());
}

#[gpui::test]
fn message_header_shows_short_model_on_wide_hides_on_narrow_and_keeps_ctx_and_time(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    window.simulate_resize(size(px(1100.), px(700.)));
    let mut data = sample_snapshot();
    let mut with_model = plain_msg("m-dev", "general", "dev", "模型徽标测试", 1);
    with_model.sender_ctx_tokens = Some(28_000);
    let mut without_model = plain_msg("m-guest", "general", "no-model", "无模型成员", 2);
    without_model.sender_ctx_tokens = Some(12_000);
    data.recent_messages = vec![with_model, without_model];

    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);

    // Wide layout: model badge shown when sender has metadata, omitted when missing.
    assert!(window.debug_bounds("teams-message-model-m-dev").is_some());
    assert!(window.debug_bounds("teams-message-ctx-m-dev").is_some());
    assert!(window.debug_bounds("teams-message-time-m-dev").is_some());
    assert!(window.debug_bounds("teams-message-model-m-guest").is_none());
    assert!(window.debug_bounds("teams-message-ctx-m-guest").is_some());
    assert!(window.debug_bounds("teams-message-time-m-guest").is_some());

    // Narrow layout: hide short model badge so CTX and time always remain visible.
    window.simulate_resize(size(px(360.), px(700.)));
    panel.update(window, |_, cx| cx.notify());
    draw(window);
    assert!(window.debug_bounds("teams-message-model-m-dev").is_none());
    assert!(window.debug_bounds("teams-message-ctx-m-dev").is_some());
    assert!(window.debug_bounds("teams-message-time-m-dev").is_some());
}

#[gpui::test]
fn collaboration_capsule_opens_in_place_popover_then_member_detail(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    window.simulate_resize(size(px(900.), px(640.)));
    let mut data = sample_snapshot();
    data.members[0].state = "running".into();
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);

    assert!(window.debug_bounds("teams-detail-close").is_none());
    click_control(window, "teams-chat-processing");
    draw(window);
    assert!(window.debug_bounds("teams-collab-popover").is_some());
    assert!(window.debug_bounds("teams-detail-close").is_none(), "capsule opens its own popover");
    click_control(window, "teams-collab-member-dev");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top(), Some(&chat_details::ChatDetailView::Member("dev".into())));
    });
    assert!(window.debug_bounds("teams-detail-close").is_some());
}

#[gpui::test]
fn attachments_render_thumbnails_with_file_fallback_and_remove_drafts(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    window.simulate_resize(size(px(1050.), px(740.)));
    let root = tempfile::tempdir().unwrap();
    let png = root.path().join("preview.png");
    let image = image::RgbImage::from_pixel(48, 24, image::Rgb([40, 120, 210]));
    image.save(&png).unwrap();
    image.save(root.path().join("second.bmp")).unwrap();
    std::fs::create_dir(root.path().join(".agent-bus")).unwrap();
    image.save(root.path().join(".agent-bus/linked.png")).unwrap();
    std::fs::write(root.path().join("broken.png"), "not an image").unwrap();
    std::fs::write(root.path().join("report.txt"), "report").unwrap();
    let mut data = sample_snapshot();
    data.project.as_mut().unwrap().root = root.path().to_string_lossy().into_owned();
    let mut msg = plain_msg("media", "general", "dev", "图片与附件 `.agent-bus/linked.png`", 1);
    msg.attachments = ["preview.png", "missing.png", "broken.png", "report.txt", "second.bmp"]
        .map(str::to_owned).to_vec();
    data.recent_messages = vec![msg];
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);
    panel.update(window, |panel, cx| {
        panel.chat_files.push("preview.png".into());
        cx.notify();
    });
    draw(window);
    window.run_until_parked();
    draw(window);

    let first = window.debug_bounds("teams-attachment-thumbnail-media-0").unwrap();
    let second = window.debug_bounds("teams-attachment-thumbnail-media-4").unwrap();
    assert!(first.size.width <= px(144.) && second.size.height <= px(96.));
    assert!(window.debug_bounds("teams-attachment-thumbnail-draft-0").is_some());
    for (file, thumbnail) in [
        ("teams-attachment-file-media-1", "teams-attachment-thumbnail-media-1"),
        ("teams-attachment-file-media-2", "teams-attachment-thumbnail-media-2"),
        ("teams-attachment-file-media-3", "teams-attachment-thumbnail-media-3"),
        ("teams-attachment-file-media-5", "teams-attachment-thumbnail-media-5"),
    ] {
        assert!(window.debug_bounds(file).is_some());
        assert!(window.debug_bounds(thumbnail).is_none());
    }

    click_control(window, "remove-file-0");
    draw(window);
    panel.read_with(window, |panel, _| assert!(panel.chat_files.is_empty()));
    assert!(png.is_file());
    assert!(window.debug_bounds("teams-attachment-thumbnail-draft-0").is_none());
    click_control(window, "teams-attachment-thumbnail-media-0");
    window.run_until_parked();
    draw(window);
    panel.read_with(window, |panel, _| {
        let lightbox = panel.image_lightbox.as_ref().expect("image lightbox");
        assert_eq!(lightbox.paths.get(lightbox.index), Some(&png));
    });
    assert!(window.debug_bounds("teams-image-lightbox").is_some());
    assert!(window.debug_bounds("teams-report-preview").is_none());
    panel.read_with(window, |panel, _| assert!(panel.local_preview.is_none()));
}

#[gpui::test]
fn feed_thumbnails_reuse_slots_as_history_leaves_the_render_window(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let root = tempfile::tempdir().unwrap();
    let image = image::RgbImage::from_pixel(16, 8, image::Rgb([40, 120, 210]));
    let mut data = sample_snapshot();
    data.project.as_mut().unwrap().root = root.path().to_string_lossy().into_owned();
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);

    // Failed image resolutions also occupy settled slots. Mix them with a
    // valid new image on each page to exercise both reclamation and rendering.
    for page in 0..15 {
        let file = format!("feed-{page}.png");
        image.save(root.path().join(&file)).unwrap();
        panel.update(window, |panel, cx| {
            for index in 0..10 {
                let seq = (page * 10 + index + 1) as u64;
                let mut message =
                    plain_msg(&format!("image-{seq}"), "general", "dev", "Image attached", seq);
                message.attachments = vec![if index == 9 {
                    file.clone()
                } else {
                    format!("missing-{seq}.png")
                }];
                panel.data.recent_messages.push(message);
            }
            panel.sync_chat_feed(cx);
            cx.notify();
        });
        draw(window);
        draw(window);
        if page == 0 {
            assert!(window.debug_bounds("teams-attachment-thumbnail-image-10-0").is_some());
        }
    }
    assert!(window.debug_bounds("teams-attachment-thumbnail-image-10-0").is_none());
    assert!(window.debug_bounds("teams-attachment-thumbnail-image-150-0").is_some());
}

#[gpui::test]
fn draft_thumbnails_reuse_slots_after_attachments_are_removed_and_cleared(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    let root = tempfile::tempdir().unwrap();
    let image = image::RgbImage::from_pixel(16, 8, image::Rgb([40, 120, 210]));
    let mut data = sample_snapshot();
    data.project.as_mut().unwrap().root = root.path().to_string_lossy().into_owned();
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);

    for batch in 0..15 {
        panel.update(window, |panel, cx| {
            panel.chat_files.extend((0..10).map(|index| format!("missing-{batch}-{index}.png")));
            cx.notify();
        });
        draw(window);
        draw(window);
        panel.update(window, |panel, cx| {
            panel.chat_files.clear();
            cx.notify();
        });
        draw(window);
    }

    for file in ["draft-first.png", "draft-second.png"] {
        image.save(root.path().join(file)).unwrap();
        panel.update(window, |panel, cx| {
            panel.chat_files.push(file.into());
            cx.notify();
        });
        draw(window);
        draw(window);
        assert!(window.debug_bounds("teams-attachment-thumbnail-draft-0").is_some(), "{file}");
        click_control(window, "remove-file-0");
        draw(window);
        panel.read_with(window, |panel, _| assert!(panel.chat_files.is_empty()));
    }
}
