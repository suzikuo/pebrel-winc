//! Polish-7 UI regressions: collapsed team rail activity halo / stable
//! selection ring layering, and the chat jump-to-bottom affordance.

use super::*;
use crate::teams::{DaemonInfo, ThreadInfo};
use gpui::{Modifiers, TestAppContext, VisualTestContext, point, px, size};
use std::time::Duration;

fn shared_fetch(state: Arc<std::sync::Mutex<TeamsSnapshot>>) -> TeamsFetch {
    Arc::new(move |_query: TeamsFetchQuery| TeamsFetchResult {
        endpoint: Some(endpoint()),
        online: true,
        snapshot: Ok(state.lock().unwrap().clone()),
        matches: Vec::new(),
    })
}

fn counting_shared_fetch(
    state: Arc<std::sync::Mutex<TeamsSnapshot>>,
    calls: Arc<AtomicUsize>,
) -> TeamsFetch {
    Arc::new(move |_query: TeamsFetchQuery| {
        calls.fetch_add(1, Ordering::SeqCst);
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: true,
            snapshot: Ok(state.lock().unwrap().clone()),
            matches: Vec::new(),
        }
    })
}

fn long_text(prefix: &str, lines: usize) -> String {
    (1..=lines).map(|i| format!("{prefix} 第 {i} 行内容")).collect::<Vec<_>>().join("\n")
}

fn chat_msg(id: &str, thread_id: &str, seq: u64, body: &str) -> TeamMessage {
    TeamMessage {
        seq,
        id: id.to_owned(),
        thread_id: thread_id.to_owned(),
        from_id: "dev".to_owned(),
        to_id: "human".to_owned(),
        kind: "chat".to_owned(),
        body: body.to_owned(),
        created_at: Some("2026-12-07T23:30:05Z".to_owned()),
        ..Default::default()
    }
}

fn chat_snapshot() -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.workspace_approvals.clear();
    data.members = vec![Member {
        id: "dev".to_owned(),
        role: "研发".to_owned(),
        state: "idle".to_owned(),
        ..Member::default()
    }];
    data.jobs.clear();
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

fn rail_project(id: &str, state: &str, active: u32) -> ProjectSummary {
    let mut project = project(id, &format!("/work/{id}"));
    project.name = id.to_owned();
    project.state = state.to_owned();
    project.members_active = active;
    project.members_online = active;
    project.running_jobs.clear();
    project.pending_approvals = 0;
    project.daemon = Some(DaemonInfo {
        online: state == "running",
        url: None,
        error: None,
    });
    project
}

fn rail_snapshot() -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.workspace_approvals.clear();
    data.members.clear();
    data.jobs.clear();
    data.threads.clear();
    data.recent_messages.clear();
    let mut alpha = rail_project("alpha", "running", 1);
    alpha.pending_approvals = 2;
    let beta = rail_project("beta", "running", 0);
    let mut gamma = rail_project("gamma", "idle", 0);
    gamma.daemon = Some(DaemonInfo {
        online: false,
        url: None,
        error: Some("invalid_project_config: policy.json".to_owned()),
    });
    data.project = Some(beta.clone());
    data.all_projects = vec![alpha, beta, gamma];
    data
}

fn scroll_feed(window: &mut VisualTestContext, panel: &Entity<TeamsPanel>, offset_y: gpui::Pixels) {
    panel.update(window, |panel, cx| {
        panel.pending_chat_bottom = false;
        panel.chat_scroll.set_offset(point(px(0.), offset_y));
        if let Some(feed) = &panel.chat_feed {
            feed.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    });
    draw(window);
}

#[gpui::test]
fn collapsed_rail_uses_activity_halo_static_selection_ring_and_stops_when_idle(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    window.simulate_resize(size(px(1200.), px(900.)));
    let state = Arc::new(std::sync::Mutex::new(rail_snapshot()));
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = shared_fetch(state.clone());
        panel.selected_project = Some("beta".to_owned());
        panel.project_pinned = true;
        panel.set_active(true, None, cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.project.as_ref().map(|p| p.id.as_str()), Some("beta"));
    });

    click_control(window, "teams-sidebar-collapse-toggle");
    draw(window);

    // Busy team: animated halo, no static ring.
    let spinner = window
        .debug_bounds("teams-workspace-collapsed-spinner-alpha")
        .expect("busy team should show the activity halo");
    assert!(window.debug_bounds("teams-workspace-collapsed-ring-alpha").is_none());
    assert!(window.debug_bounds("teams-workspace-collapsed-spinner-beta").is_none());
    let ring = window
        .debug_bounds("teams-workspace-collapsed-ring-beta")
        .expect("selected idle team should show the stable selection ring");
    assert!(ring.size.width > px(30.0) && ring.size.height > px(30.0));
    assert!(window.debug_bounds("teams-workspace-collapsed-spinner-gamma").is_none());
    assert!(window.debug_bounds("teams-workspace-collapsed-ring-gamma").is_none());

    // Status dots stay painted above the halo/ring on every team, with the
    // pending-approval badge and daemon error dot still present.
    for selector in [
        "teams-workspace-collapsed-status-alpha",
        "teams-workspace-collapsed-status-beta",
        "teams-workspace-collapsed-status-gamma",
    ] {
        assert!(window.debug_bounds(selector).is_some(), "status dot missing: {selector}");
    }
    let alpha_dot = window.debug_bounds("teams-workspace-collapsed-status-alpha").unwrap();
    assert!(alpha_dot.left() >= spinner.left());
    assert!(alpha_dot.right() <= spinner.right());
    assert!(alpha_dot.top() >= spinner.top());
    assert!(alpha_dot.bottom() <= spinner.bottom());
    assert!(window.debug_bounds("teams-workspace-collapsed-badge-alpha").is_some());
    assert!(window.debug_bounds("teams-workspace-collapsed-error-gamma").is_some());

    panel.read_with(window, |panel, _| {
        assert!(panel.rail_spinner.visible.get(), "halo paint must request frames");
    });
    let phase_before = panel.read_with(window, |panel, _| panel.rail_spinner.phase);
    window.executor().advance_clock(Duration::from_millis(70));
    window.run_until_parked();
    draw(window);
    let phase_after = panel.read_with(window, |panel, _| panel.rail_spinner.phase);
    assert_ne!(phase_after, phase_before, "busy rail halo should animate");
    assert!(panel.read_with(window, |panel, _| panel.rail_spinner.visible.get()));

    // Once every team is idle the halo disappears, selection becomes a static
    // ring, and no spinner frame is scheduled.
    {
        let mut guard = state.lock().unwrap();
        for project in &mut guard.all_projects {
            project.members_active = 0;
            project.members_online = 0;
            project.running_jobs.clear();
        }
        guard.members.clear();
        guard.jobs.clear();
    }
    panel.update(window, |panel, cx| {
        panel.data = state.lock().unwrap().clone();
        panel.sync_chat_feed(cx);
        cx.notify();
    });
    draw(window);
    assert!(window.debug_bounds("teams-workspace-collapsed-spinner-alpha").is_none());
    assert!(window.debug_bounds("teams-workspace-collapsed-ring-beta").is_some());
    assert!(window.debug_bounds("teams-workspace-collapsed-spinner-beta").is_none());
    let idle_phase = panel.read_with(window, |panel, _| {
        assert!(!panel.rail_spinner.visible.get(), "idle rail must stop requesting frames");
        panel.rail_spinner.phase
    });
    window.executor().advance_clock(Duration::from_millis(200));
    window.run_until_parked();
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.rail_spinner.visible.get(), "idle rail must not request frames");
        assert_eq!(panel.rail_spinner.phase, idle_phase, "idle rail phase must freeze");
    });
    window.executor().advance_clock(Duration::from_millis(200));
    window.run_until_parked();
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.rail_spinner.visible.get(), "idle rail must stay stopped");
        assert_eq!(panel.rail_spinner.phase, idle_phase, "idle rail must not renew spinner timers");
    });
    assert!(window.debug_bounds("teams-workspace-collapsed-spinner-alpha").is_none());
    assert!(window.debug_bounds("teams-workspace-collapsed-ring-beta").is_some());
}

#[gpui::test]
fn chat_jump_to_bottom_counts_unseen_hides_near_tail_and_resets_on_channel_switch(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    window.simulate_resize(size(px(1000.), px(420.)));
    let mut data = chat_snapshot();
    data.recent_messages = vec![
        chat_msg("m1", "general", 1, &long_text("甲", 12)),
        chat_msg("m2", "general", 2, &long_text("乙", 12)),
        chat_msg("m3", "general", 3, &long_text("丙", 12)),
        chat_msg("m4", "general", 4, &long_text("丁", 12)),
        chat_msg("s1", "second", 5, "另一频道消息"),
    ];
    let state = Arc::new(std::sync::Mutex::new(data));
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = shared_fetch(state.clone());
        panel.set_active(true, None, cx);
    });
    draw(window);
    assert!(
        window.debug_bounds("teams-chat-jump-bottom").is_none(),
        "live tail must not show the jump button"
    );
    let max = panel.read_with(window, |panel, _| panel.chat_scroll.max_offset().y);
    assert!(max > px(140.0), "fixture must overflow the viewport, max={max:?}");

    // Leave the tail: button appears inside the stream at bottom-right.
    scroll_feed(window, &panel, px(0.));
    let stream = window.debug_bounds("teams-chat-stream").expect("chat stream");
    let jump = window.debug_bounds("teams-chat-jump-bottom").expect("jump button");
    assert!(jump.left() >= stream.left() && jump.right() <= stream.right());
    assert!(
        (stream.right() - jump.right() - px(12.0)).abs() <= px(1.5),
        "jump button should sit at stream right_3: {jump:?} in {stream:?}"
    );
    assert!(
        (stream.bottom() - jump.bottom() - px(8.0)).abs() <= px(1.5),
        "jump button should sit at stream bottom_2 without a toast: {jump:?} in {stream:?}"
    );
    panel.read_with(window, |panel, _| {
        assert!(panel.chat_jump_visible);
        assert!(!panel.chat_at_tail);
        assert_eq!(panel.chat_unseen_count, 0);
    });

    // New messages while off-tail accumulate unseen count.
    {
        let mut guard = state.lock().unwrap();
        guard.recent_messages.push(chat_msg("m5", "general", 6, "新消息一"));
        guard.recent_messages.push(chat_msg("m6", "general", 7, "新消息二"));
    }
    panel.update(window, |panel, cx| {
        panel.data = state.lock().unwrap().clone();
        panel.sync_chat_feed(cx);
        cx.notify();
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_unseen_count, 2);
        assert!(panel.chat_jump_visible);
    });
    assert!(window.debug_bounds("teams-chat-jump-bottom").is_some());

    // Clicking returns to the live tail, clears the count and resumes follow.
    click_control(window, "teams-chat-jump-bottom");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.chat_at_tail);
        assert_eq!(panel.chat_unseen_count, 0);
        assert!(!panel.chat_jump_visible);
        assert!(panel.chat_anchor_rowid.is_none());
        assert!(!panel.chat_anchor_scroll_pending);
        assert!(!panel.pending_anchor_refetch);
        assert!(!panel.pending_chat_bottom);
    });
    assert!(window.debug_bounds("teams-chat-jump-bottom").is_none());
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.chat_at_tail, "jump must stay pinned to the tail");
    });
    let gap = panel.read_with(window, |panel, _| {
        panel.chat_scroll.max_offset().y + panel.chat_scroll.offset().y
    });
    assert!(gap <= px(1.0), "jump should scroll to the bottom, gap={gap:?}");

    // Within the hide threshold the button disappears without pinning.
    panel.update(window, |panel, _| {
        let max = panel.chat_scroll.max_offset().y;
        panel.chat_scroll.set_offset(point(px(0.), -max + px(100.0)));
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.chat_jump_visible);
        assert!(!panel.chat_at_tail);
    });
    assert!(window.debug_bounds("teams-chat-jump-bottom").is_none());

    // Off-tail again with incoming messages, then switch channel: count and
    // button reset for the new channel.
    scroll_feed(window, &panel, px(0.));
    assert!(window.debug_bounds("teams-chat-jump-bottom").is_some());
    {
        let mut guard = state.lock().unwrap();
        guard.recent_messages.push(chat_msg("m7", "general", 8, "新消息三"));
    }
    panel.update(window, |panel, cx| {
        panel.data = state.lock().unwrap().clone();
        panel.sync_chat_feed(cx);
        cx.notify();
    });
    draw(window);
    panel.read_with(window, |panel, _| assert_eq!(panel.chat_unseen_count, 1));
    click_control(window, "teams-chat-thread-second");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.selected_thread_id, "second");
        assert_eq!(panel.chat_unseen_count, 0);
        assert!(!panel.chat_jump_visible);
    });
    assert!(window.debug_bounds("teams-chat-jump-bottom").is_none());
}

#[gpui::test]
fn anchored_page_jump_returns_to_latest_fetch_and_read_cursor(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    window.simulate_resize(size(px(1000.), px(700.)));
    let mut data = chat_snapshot();
    data.recent_messages = vec![
        chat_msg("a1", "general", 11, "历史页面第一条"),
        chat_msg("a2", "general", 12, "历史页面第二条"),
    ];
    let state = Arc::new(std::sync::Mutex::new(data));
    let calls = Arc::new(AtomicUsize::new(0));
    let reads: Arc<std::sync::Mutex<Vec<(String, String, u64)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let mark_reads = reads.clone();
    let server_state = state.clone();
    window.update(|window, _| window.activate_window());
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = counting_shared_fetch(state.clone(), calls.clone());
        panel.mark_thread_read_fn = Arc::new(move |project, thread, _member, tail| {
            mark_reads.lock().unwrap().push((project.to_owned(), thread.to_owned(), tail));
            if let Ok(mut snapshot) = server_state.lock()
                && let Some(entry) = snapshot.threads.iter_mut().find(|entry| entry.id == thread)
            {
                entry.unread_count = 0;
            }
            Ok(crate::teams::ThreadReadCursor {
                thread_id: thread.to_owned(),
                member_id: "human".to_owned(),
                last_rowid: tail,
                updated_at: None,
                unread_count: 0,
            })
        });
        panel.set_active(true, None, cx);
    });
    draw(window);
    assert!(reads.lock().unwrap().is_empty());
    calls.store(0, Ordering::SeqCst);

    // An anchored history page shows the jump button even when its few
    // messages fit the viewport.
    state
        .lock()
        .unwrap()
        .threads
        .iter_mut()
        .find(|thread| thread.id == "general")
        .expect("general thread")
        .unread_count = 3;
    panel.update(window, |panel, cx| {
        panel.pending_chat_bottom = false;
        panel.chat_at_tail = false;
        panel.chat_anchor_rowid = Some(42);
        panel.chat_anchor_scroll_pending = true;
        panel.pending_anchor_refetch = true;
        panel.chat_read_tail = None;
        panel.chat_read_inflight = None;
        panel.chat_read_retry_pending = false;
        if let Some(thread) = panel.data.threads.iter_mut().find(|thread| thread.id == "general") {
            thread.unread_count = 3;
        }
        cx.notify();
    });
    draw(window);
    assert!(
        window.debug_bounds("teams-chat-jump-bottom").is_some(),
        "anchored page must show the jump button"
    );
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_anchor_rowid, Some(42));
        assert_eq!(panel.chat_unseen_count, 0);
        assert!(!panel.chat_at_tail);
    });
    assert!(reads.lock().unwrap().is_empty(), "anchored page keeps unread");

    calls.store(0, Ordering::SeqCst);
    click_control(window, "teams-chat-jump-bottom");
    window.run_until_parked();
    assert!(
        calls.load(Ordering::SeqCst) >= 1,
        "anchored jump must refetch the latest page"
    );
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.chat_anchor_rowid.is_none());
        assert!(!panel.chat_anchor_scroll_pending);
        assert!(!panel.pending_anchor_refetch);
        assert!(panel.chat_anchor_live.is_none());
        assert_eq!(panel.chat_unseen_count, 0);
        assert!(!panel.chat_jump_visible);
        assert!(panel.chat_at_tail, "returning from anchor resumes live tail follow");
    });
    assert!(window.debug_bounds("teams-chat-jump-bottom").is_none());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        draw(window);
        let advanced = !reads.lock().unwrap().is_empty()
            && panel.read_with(window, |panel, _| {
                panel.chat_read_tail.as_deref() == Some("a2#12")
            });
        if advanced {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "read cursor was not advanced: reads={:?} inflight={:?} tail={:?}",
            reads.lock().unwrap().clone(),
            panel.read_with(window, |panel, _| panel.chat_read_inflight.clone()),
            panel.read_with(window, |panel, _| panel.chat_read_tail.clone()),
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let recorded = reads.lock().unwrap().clone();
    assert!(
        recorded.iter().any(|(project, thread, tail)| {
            project == "proj" && thread == "general" && *tail == 12
        }),
        "unexpected read cursor calls: {recorded:?}"
    );
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_read_tail.as_deref(), Some("a2#12"));
        assert!(panel.chat_at_tail);
    });
}

#[gpui::test]
fn anchored_fixed_page_counts_per_channel_live_messages_despite_team_projection_eviction(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open(cx);
    window.simulate_resize(size(px(1000.), px(700.)));
    let anchor_page: Vec<TeamMessage> = (101..=150)
        .map(|seq| chat_msg(&format!("anchor-{seq}"), "general", seq, "锚点历史消息"))
        .collect();
    let general_live: Vec<TeamMessage> = (161..=200)
        .map(|seq| chat_msg(&format!("live-{seq}"), "general", seq, "实时消息"))
        .collect();
    let mut data = chat_snapshot();
    data.active_thread_id = Some("general".to_owned());
    data.thread_messages = anchor_page.clone();
    data.recent_messages = general_live.clone();
    data.thread_live_messages = Some(general_live);
    data.threads
        .iter_mut()
        .find(|thread| thread.id == "general")
        .expect("general thread")
        .unread_count = 3;
    let state = Arc::new(std::sync::Mutex::new(data));
    let fetch_state = state.clone();
    let fetch: TeamsFetch = Arc::new(move |query: TeamsFetchQuery| {
        let mut snapshot = fetch_state.lock().unwrap().clone();
        let thread_id = query.thread_id.clone().unwrap_or_else(|| "general".to_owned());
        snapshot.thread_anchor_rowid = query.thread_anchor_rowid;
        snapshot.active_thread_id = Some(thread_id.clone());
        if query.thread_anchor_rowid.is_some() {
            snapshot.thread_messages = anchor_page.clone();
        } else {
            snapshot.thread_live_messages = None;
            snapshot.thread_messages = snapshot
                .recent_messages
                .iter()
                .filter(|message| message.thread_id == thread_id)
                .cloned()
                .collect();
        }
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: true,
            snapshot: Ok(snapshot),
            matches: Vec::new(),
        }
    });
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = fetch;
        panel.selected_thread_id = "general".to_owned();
        panel.set_active(true, None, cx);
    });
    draw(window);
    panel.update(window, |panel, cx| {
        panel.chat_anchor_rowid = Some(101);
        panel.chat_anchor_scroll_pending = true;
        panel.chat_at_tail = false;
        panel.pending_chat_bottom = false;
        panel.refresh(cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.thread_messages.len(), 50);
        assert_eq!(panel.data.thread_messages.last().map(|m| m.id.as_str()), Some("anchor-150"));
        assert_eq!(panel.chat_anchor_rowid, Some(101));
        assert_eq!(panel.chat_unseen_count, 0, "historical unread must not count as new");
        assert!(panel.chat_jump_visible);
        assert_eq!(
            panel.data.thread_live_messages.as_ref().and_then(|live| live.last()),
            Some(&chat_msg("live-200", "general", 200, "实时消息")),
            "the anchored snapshot carries the per-channel newest page"
        );
        assert_eq!(
            panel.chat_anchor_live.as_ref().and_then(|baseline| baseline.tail.as_deref()),
            Some("live-200")
        );
    });
    assert!(window.debug_bounds("teams-chat-jump-bottom").is_some());

    // One general message arrives, then 40 other-channel messages evict it from
    // the team-wide recent projection while the 50-row anchor page stays put.
    {
        let mut guard = state.lock().unwrap();
        let live = guard.thread_live_messages.as_mut().expect("per-channel live page");
        live.push(chat_msg("live-201", "general", 201, "新消息一"));
        guard
            .recent_messages
            .push(chat_msg("live-201", "general", 201, "新消息一"));
        for index in 1..=40 {
            guard.recent_messages.push(chat_msg(
                &format!("other-{index}"),
                "second",
                1000 + index,
                "其他频道消息",
            ));
        }
        while guard.recent_messages.len() > 40 {
            guard.recent_messages.remove(0);
        }
        assert_eq!(guard.recent_messages.len(), 40);
        assert!(
            guard.recent_messages.iter().all(|message| message.id != "live-201"),
            "team-wide projection must not carry the evicted general message"
        );
        assert_eq!(guard.thread_messages.len(), 50);
    }
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.thread_messages.last().map(|m| m.id.as_str()), Some("anchor-150"));
        assert!(
            panel.data.recent_messages.iter().all(|message| message.id != "live-201"),
            "fixture must reproduce the team-projection eviction"
        );
        assert_eq!(
            panel.data.thread_live_messages.as_ref().and_then(|live| live.last()).map(|m| m.id.as_str()),
            Some("live-201")
        );
        assert_eq!(panel.chat_unseen_count, 1, "per-channel live arrival must still count");
        assert!(panel.chat_jump_visible);
        assert_eq!(
            panel.chat_anchor_live.as_ref().and_then(|baseline| baseline.tail.as_deref()),
            Some("live-201")
        );
    });
    assert!(window.debug_bounds("teams-chat-jump-bottom").is_some());

    // Polling the same per-channel snapshot again must not count it twice.
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_unseen_count, 1);
        assert!(panel.chat_jump_visible);
    });

    // Noise messages stay hidden from the counter; only the next visible tail
    // message increments it.
    {
        let mut guard = state.lock().unwrap();
        let live = guard.thread_live_messages.as_mut().expect("per-channel live page");
        live.push(chat_msg("noise-202", "general", 202, "[orch 调度] 系统噪声"));
        live.push(chat_msg("live-203", "general", 203, "新消息二"));
    }
    panel.update(window, |panel, cx| panel.refresh(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_unseen_count, 2);
        assert_eq!(
            panel.chat_anchor_live.as_ref().and_then(|baseline| baseline.tail.as_deref()),
            Some("live-203")
        );
    });

    // Switching channels clears the anchored counter and baseline.
    click_control(window, "teams-chat-thread-second");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.selected_thread_id, "second");
        assert!(panel.chat_anchor_rowid.is_none());
        assert!(panel.chat_anchor_live.is_none());
        assert_eq!(panel.chat_unseen_count, 0);
        assert!(!panel.chat_jump_visible);
    });
    assert!(window.debug_bounds("teams-chat-jump-bottom").is_none());
}
