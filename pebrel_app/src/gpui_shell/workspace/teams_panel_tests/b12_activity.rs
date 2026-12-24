//! B12 activity regressions: journal-driven capsule broadcast/warning, the
//! reminder toggles popover with its Esc layer, the current/all-teams scope,
//! drawer exclusivity with 「详情」, and the narrow-header compact capsule.

use super::*;
use crate::gpui_shell::workspace::teams_panel::chat_details::ChatDetailView;
use crate::teams::{ActivityEvent, ThreadInfo};
use gpui::{Modifiers, px, size};
use std::sync::Mutex;

fn activity_event(id: &str, seq: u64, category: &str, active: bool, summary: &str) -> ActivityEvent {
    ActivityEvent {
        id: id.into(),
        seq,
        ts: format!("2026-12-24T09:{:02}:00Z", seq % 60),
        project_id: "proj".into(),
        member_id: Some("m1".into()),
        category: category.into(),
        kind: "kind".into(),
        severity: if active { "warning" } else { "info" }.into(),
        active,
        summary: summary.into(),
        detail: serde_json::from_str(r#"{"idle_ms":4200,"prev_ctx":51000,"curr_ctx":98000}"#)
            .unwrap(),
    }
}

fn activity_snapshot(events: Vec<ActivityEvent>) -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.workspace_approvals.clear();
    data.threads = vec![ThreadInfo {
        id: "general".into(),
        title: "general".into(),
        kind: "team".into(),
        ..ThreadInfo::default()
    }];
    data.activity_events = events;
    data
}

type SharedState = Arc<Mutex<TeamsSnapshot>>;

/// Serves the current-team page by default and the aggregate page whenever the
/// query asks for the all-teams scope, recording every query.
fn scoped_fetch(
    queries: Arc<Mutex<Vec<TeamsFetchQuery>>>,
    state: SharedState,
    all: TeamsSnapshot,
) -> TeamsFetch {
    let all = Arc::new(all);
    Arc::new(move |query: TeamsFetchQuery| {
        queries.lock().unwrap().push(query.clone());
        let snapshot =
            if query.activity_all { (*all).clone() } else { state.lock().unwrap().clone() };
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: true,
            snapshot: Ok(snapshot),
            matches: Vec::new(),
        }
    })
}

/// Serves a failed read first (e.g. a hub hiccup), then the shared snapshot.
/// Failed reads must leave the journal cursor untouched.
fn failing_then_fetch(
    queries: Arc<Mutex<Vec<TeamsFetchQuery>>>,
    state: SharedState,
) -> TeamsFetch {
    let failed = Arc::new(Mutex::new(false));
    Arc::new(move |query: TeamsFetchQuery| {
        queries.lock().unwrap().push(query.clone());
        let mut failed = failed.lock().unwrap();
        if !*failed {
            *failed = true;
            return TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Err("fixture read failure".into()),
                matches: Vec::new(),
            };
        }
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: true,
            snapshot: Ok(state.lock().unwrap().clone()),
            matches: Vec::new(),
        }
    })
}

/// One healthy poll result for the given snapshot.
fn result_of(snapshot: TeamsSnapshot) -> TeamsFetchResult {
    TeamsFetchResult {
        endpoint: Some(endpoint()),
        online: true,
        snapshot: Ok(snapshot),
        matches: Vec::new(),
    }
}

/// The real degraded shape `default_fetch` produces when
/// `/api/projects/:id/snapshot` fails: an outer `Ok` with an empty activity
/// page and `project_snapshot_unavailable`.
fn degraded_snapshot(project_id: &str) -> TeamsSnapshot {
    let mut data = activity_snapshot(Vec::new());
    data.project = Some(project(project_id, &format!("/work/{project_id}")));
    data.project_snapshot_unavailable = true;
    data.discussion_list_failed = true;
    data
}

/// Serves canned poll results in order, then repeats the last one.
fn staged_fetch(pages: Vec<TeamsFetchResult>) -> TeamsFetch {
    let pages = Arc::new(Mutex::new(pages));
    Arc::new(move |_query: TeamsFetchQuery| {
        let mut pages = pages.lock().unwrap();
        if pages.len() > 1 {
            pages.remove(0)
        } else {
            pages.first().cloned().expect("at least one staged result")
        }
    })
}

fn open_activity_chat(
    cx: &mut TestAppContext,
    state: SharedState,
    all: TeamsSnapshot,
    queries: Arc<Mutex<Vec<TeamsFetchQuery>>>,
) -> (Entity<TeamsPanel>, &mut VisualTestContext) {
    let (panel, window) = open_default(cx);
    window.update(|_, cx| crate::gpui_shell::workspace::keyboard_bindings::init(cx));
    panel.update(window, |panel, cx| {
        panel.fetch = scoped_fetch(queries, state, all);
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    (panel, window)
}

fn assert_drawer_top(panel: &Entity<TeamsPanel>, window: &VisualTestContext, expected: bool) {
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top() == Some(&ChatDetailView::Activity), expected);
    });
}

#[gpui::test]
fn activity_capsule_opens_the_timeline_and_is_exclusive_with_details(cx: &mut TestAppContext) {
    let state = Arc::new(Mutex::new(activity_snapshot(vec![activity_event(
        "a1",
        1,
        "alert",
        true,
        "m1 等待权限审批",
    )])));
    let (panel, window) = open_activity_chat(
        cx,
        state,
        TeamsSnapshot::default(),
        Arc::new(Mutex::new(Vec::new())),
    );
    assert!(window.debug_bounds("teams-activity-capsule").is_some());

    // The capsule opens the timeline drawer.
    click_control(window, "teams-activity-capsule");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_some());
    assert_drawer_top(&panel, window, true);

    // 「详情」 is a strict toggle: while the timeline is open it closes the
    // single drawer slot instead of swapping roots.
    click_control(window, "teams-chat-details");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_none());
    panel.read_with(window, |panel, _| {
        assert!(panel.chat_detail.top().is_none());
    });

    // Reopening 「详情」 mounts the Members root in the same slot…
    click_control(window, "teams-chat-details");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Members));
    });

    // …and the capsule swaps it for the timeline (mutually exclusive roots).
    click_control(window, "teams-activity-capsule");
    draw(window);
    assert_drawer_top(&panel, window, true);
    panel.read_with(window, |panel, _| {
        assert!(!panel.chat_detail.stack.contains(&ChatDetailView::Members));
    });

    // Esc collapses the drawer and returns focus to the top-bar trigger.
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_none());
    window.update(|window, cx| {
        assert!(panel.read(cx).chat_detail.trigger_focus(cx).is_focused(window));
    });
}

#[gpui::test]
fn reminder_toggles_popover_survives_esc_layer_and_persists_via_seam(
    cx: &mut TestAppContext,
) {
    let state = Arc::new(Mutex::new(activity_snapshot(vec![activity_event(
        "a1",
        1,
        "alert",
        true,
        "m1 等待权限审批",
    )])));
    let (panel, window) = open_activity_chat(
        cx,
        state,
        TeamsSnapshot::default(),
        Arc::new(Mutex::new(Vec::new())),
    );
    click_control(window, "teams-activity-capsule");
    draw(window);
    // Timeline rows render even while the drawer just opened.
    assert!(window.debug_bounds("teams-activity-row-a1").is_some());

    let saved: Arc<Mutex<Vec<pebrel_settings::ActivityReminderToggles>>> =
        Arc::new(Mutex::new(Vec::new()));
    panel.update(window, |panel, cx| {
        let saved = saved.clone();
        panel.activity.save_fn = Arc::new(move |toggles| {
            saved.lock().unwrap().push(toggles.clone());
            Ok(())
        });
        cx.notify();
    });
    click_control(window, "teams-activity-filter");
    draw(window);
    assert!(window.debug_bounds("teams-activity-filter-popover").is_some());

    // Flipping one category updates the toggles and hits the save seam only.
    click_control(window, "nebula-switch-cache");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.activity.reminders.cache);
        assert!(panel.activity.reminders.alert);
    });
    assert_eq!(saved.lock().unwrap().len(), 1);
    assert!(!saved.lock().unwrap()[0].cache);

    // Esc closes only the popover; the timeline drawer stays open.
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-activity-filter-popover").is_none());
    assert!(window.debug_bounds("teams-chat-detail").is_some());
    assert_drawer_top(&panel, window, true);

    // The second Esc collapses the drawer itself.
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-chat-detail").is_none());

    // Reopening the drawer keeps the saved toggles (alert still on).
    click_control(window, "teams-activity-capsule");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.activity.reminders.alert);
    });
}

#[gpui::test]
fn scope_toggle_shows_the_aggregate_page_and_records_the_query(cx: &mut TestAppContext) {
    let state = Arc::new(Mutex::new(activity_snapshot(vec![activity_event(
        "a1",
        1,
        "alert",
        false,
        "仅当前团队",
    )])));
    // A real aggregate poll still carries the current team's own events in
    // the same snapshot; only the all-teams page is added.
    let mut all = activity_snapshot(vec![activity_event("a1", 1, "alert", false, "仅当前团队")]);
    all.all_activity_events = vec![
        activity_event("b1", 9, "cache", false, "全部团队的缓存事件"),
        activity_event("a1", 1, "alert", false, "仅当前团队"),
    ];
    let queries: Arc<Mutex<Vec<TeamsFetchQuery>>> = Arc::new(Mutex::new(Vec::new()));
    let (panel, window) = open_activity_chat(cx, state, all, queries.clone());
    click_control(window, "teams-activity-capsule");
    draw(window);
    assert!(window.debug_bounds("teams-activity-row-a1").is_some());
    assert!(window.debug_bounds("teams-activity-row-b1").is_none());
    // Current-scope polls never request the aggregate feed.
    assert!(queries.lock().unwrap().iter().all(|query| !query.activity_all));

    click_control(window, "teams-activity-scope-all");
    draw(window);
    assert!(window.debug_bounds("teams-activity-row-b1").is_some());
    assert!(window.debug_bounds("teams-activity-row-a1").is_some());
    assert!(queries.lock().unwrap().last().is_some_and(|query| query.activity_all));

    click_control(window, "teams-activity-scope-current");
    draw(window);
    assert!(window.debug_bounds("teams-activity-row-b1").is_none());
    assert!(window.debug_bounds("teams-activity-row-a1").is_some());
    assert!(!panel.read_with(window, |panel, _| panel.activity_drawer_all_open()));
}

#[gpui::test]
fn new_checked_event_broadcasts_then_returns_to_quiet(cx: &mut TestAppContext) {
    let state = Arc::new(Mutex::new(activity_snapshot(vec![activity_event(
        "a1",
        1,
        "alert",
        false,
        "基线事件",
    )])));
    let queries: Arc<Mutex<Vec<TeamsFetchQuery>>> = Arc::new(Mutex::new(Vec::new()));
    let (panel, window) = open_activity_chat(
        cx,
        state.clone(),
        TeamsSnapshot::default(),
        queries,
    );
    // The first page after open stays quiet (baseline).
    panel.read_with(window, |panel, _| {
        assert!(panel.activity.broadcast.is_none());
        assert_eq!(panel.activity.seen_seq, Some(1));
    });

    // A newer checked event arrives with the next poll: gentle broadcast.
    *state.lock().unwrap() = activity_snapshot(vec![
        activity_event("a2", 2, "alert", false, "dev 触发卡顿恢复"),
        activity_event("a1", 1, "alert", false, "基线事件"),
    ]);
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(
            panel.activity.broadcast.as_ref().map(|broadcast| broadcast.summary.as_str()),
            Some("dev 触发卡顿恢复")
        );
    });
    let wide_bounds = window.debug_bounds("teams-activity-capsule").expect("capsule");
    assert!(wide_bounds.size.width > px(40.0), "broadcast line should widen the capsule");

    // A newer unchecked event only advances the cursor, no broadcast.
    *state.lock().unwrap() = activity_snapshot(vec![
        activity_event("a3", 3, "cache", false, "缓存失效不播报"),
        activity_event("a2", 2, "alert", false, "dev 触发卡顿恢复"),
        activity_event("a1", 1, "alert", false, "基线事件"),
    ]);
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    // The unchecked arrival only advances the cursor; the pending broadcast
    // finishes its own gentle window instead of being cut short.
    panel.read_with(window, |panel, _| {
        assert!(panel.activity.broadcast.is_some());
        assert_eq!(panel.activity.seen_seq, Some(3));
    });

    // Back on a broadcast: the gentle line dismisses itself after a few seconds.
    *state.lock().unwrap() = activity_snapshot(vec![
        activity_event("a4", 4, "agent", false, "dev 已应用 Agent 配置"),
        activity_event("a3", 3, "cache", false, "缓存失效不播报"),
        activity_event("a2", 2, "alert", false, "dev 触发卡顿恢复"),
        activity_event("a1", 1, "alert", false, "基线事件"),
    ]);
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.activity.broadcast.is_some());
    });
    window.executor().advance_clock(std::time::Duration::from_secs(5));
    window.run_until_parked();
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.activity.broadcast.is_none());
    });
}

#[gpui::test]
fn unresolved_checked_alerts_keep_the_capsule_wide_until_resolved(cx: &mut TestAppContext) {
    let state = Arc::new(Mutex::new({
        let mut data = activity_snapshot(vec![activity_event(
            "a1",
            1,
            "alert",
            true,
            "m1 等待权限审批",
        )]);
        data.active_alerts = 1;
        data
    }));
    let (panel, window) = open_activity_chat(
        cx,
        state,
        TeamsSnapshot::default(),
        Arc::new(Mutex::new(Vec::new())),
    );
    // The backend count rides the same snapshot into the panel data.
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.active_alerts, 1);
    });
    // The blocking warning keeps a visible line (not the quiet dot).
    let wide_bounds = window.debug_bounds("teams-activity-capsule").expect("capsule");
    assert!(wide_bounds.size.width > px(40.0), "warning capsule should show its line");

    // Narrow headers collapse the same warning capsule to its dot.
    window.simulate_resize(size(px(420.0), px(900.0)));
    draw(window);
    let narrow_bounds = window.debug_bounds("teams-activity-capsule").expect("capsule");
    assert!(
        narrow_bounds.size.width < px(30.0),
        "compact capsule should be icon-only, got {:?}",
        narrow_bounds.size
    );
    assert!(narrow_bounds.size.width > px(10.0), "compact capsule must stay clickable");
}

#[gpui::test]
fn active_alerts_warn_after_scrolling_out_of_the_recent_page(cx: &mut TestAppContext) {
    // The recent page holds only resolved events while two approvals are still
    // pending off-page: the backend counter must keep the warning alive.
    let state = Arc::new(Mutex::new({
        let mut data = activity_snapshot(vec![
            activity_event("a2", 2, "agent", false, "dev 已应用 Agent 配置"),
            activity_event("a1", 1, "alert", false, "已解除的阻塞"),
        ]);
        data.active_alerts = 2;
        data
    }));
    let queries: Arc<Mutex<Vec<TeamsFetchQuery>>> = Arc::new(Mutex::new(Vec::new()));
    let (panel, window) = open_activity_chat(cx, state.clone(), TeamsSnapshot::default(), queries);
    panel.read_with(window, |panel, _| {
        let warning = crate::gpui_shell::workspace::teams_panel::activity::active_warning(
            &panel.data.activity_events,
            &panel.activity.reminders,
            panel.data.active_alerts,
        )
        .expect("off-page alerts still warn");
        assert_eq!(warning.count, 2);
        assert_eq!(warning.summary, None);
    });
    let wide_bounds = window.debug_bounds("teams-activity-capsule").expect("capsule");
    assert!(wide_bounds.size.width > px(40.0), "count-only warning keeps a line");

    // Disabling the alert toggle retires even backend-counted warnings.
    panel.update(window, |panel, cx| {
        let noop: crate::gpui_shell::workspace::teams_panel::activity::ActivitySaveFn =
            Arc::new(|_| Ok(()));
        panel.activity.save_fn = noop;
        panel.set_activity_reminders(crate::teams::ActivityCategory::Alert, false, cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.activity.reminders.alert);
        assert!(
            crate::gpui_shell::workspace::teams_panel::activity::active_warning(
                &panel.data.activity_events,
                &panel.activity.reminders,
                panel.data.active_alerts,
            )
            .is_none()
        );
    });
    let quiet_bounds = window.debug_bounds("teams-activity-capsule").expect("capsule");
    assert!(quiet_bounds.size.width < px(30.0), "warning cleared with the toggle");

    // Resolving the pending approvals (counter back to 0) restores quiet too.
    *state.lock().unwrap() = {
        let mut data = activity_snapshot(vec![activity_event(
            "a2",
            2,
            "agent",
            false,
            "dev 已应用 Agent 配置",
        )]);
        data.active_alerts = 0;
        data
    };
    panel.update(window, |panel, cx| {
        panel.activity.reminders.alert = true;
        panel.start_fetch(cx);
    });
    draw(window);
    let bounds = window.debug_bounds("teams-activity-capsule").expect("capsule");
    assert!(bounds.size.width < px(30.0), "resolved alerts return to quiet");
}

#[gpui::test]
fn empty_first_page_then_first_event_broadcasts(cx: &mut TestAppContext) {
    let state = Arc::new(Mutex::new(activity_snapshot(Vec::new())));
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = scoped_fetch(
            Arc::new(Mutex::new(Vec::new())),
            state.clone(),
            TeamsSnapshot::default(),
        );
        panel.set_active(true, None, cx);
    });
    draw(window);
    // A successful empty page is a real baseline: the team's first event must
    // still broadcast instead of being swallowed as pre-open history.
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.activity.seen_seq, Some(0));
        assert!(panel.activity.broadcast.is_none());
    });
    *state.lock().unwrap() = activity_snapshot(vec![activity_event(
        "a1",
        1,
        "alert",
        false,
        "第一条团队动态",
    )]);
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(
            panel.activity.broadcast.as_ref().map(|b| b.summary.as_str()),
            Some("第一条团队动态")
        );
    });
}

#[gpui::test]
fn failed_reads_stay_baseline_pending_and_history_stays_quiet(cx: &mut TestAppContext) {
    let state = Arc::new(Mutex::new(activity_snapshot(vec![activity_event(
        "a1",
        1,
        "alert",
        false,
        "打开前已有的事件",
    )])));
    let queries: Arc<Mutex<Vec<TeamsFetchQuery>>> = Arc::new(Mutex::new(Vec::new()));
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = failing_then_fetch(queries, state.clone());
        panel.set_active(true, None, cx);
    });
    draw(window);
    // The failed read leaves the cursor unset without inventing a baseline.
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.activity.seen_seq, None);
    });

    // The next successful page with existing history baselines quietly…
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.activity.seen_seq, Some(1));
        assert!(panel.activity.broadcast.is_none());
    });

    // …and only strictly newer events broadcast afterwards.
    *state.lock().unwrap() = activity_snapshot(vec![
        activity_event("a2", 2, "alert", false, "dev 触发卡顿恢复"),
        activity_event("a1", 1, "alert", false, "打开前已有的事件"),
    ]);
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(
            panel.activity.broadcast.as_ref().map(|b| b.summary.as_str()),
            Some("dev 触发卡顿恢复")
        );
    });
}

#[gpui::test]
fn unchecking_broadcast_category_retires_the_line_and_keeps_the_row(cx: &mut TestAppContext) {
    let state = Arc::new(Mutex::new(activity_snapshot(vec![activity_event(
        "a1",
        1,
        "alert",
        false,
        "基线事件",
    )])));
    let (panel, window) = open_activity_chat(
        cx,
        state.clone(),
        TeamsSnapshot::default(),
        Arc::new(Mutex::new(Vec::new())),
    );
    *state.lock().unwrap() = activity_snapshot(vec![
        activity_event("a2", 2, "alert", false, "dev 等待额度或限流恢复"),
        activity_event("a1", 1, "alert", false, "基线事件"),
    ]);
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.activity.broadcast.is_some());
    });

    // Unchecking the broadcasting category applies immediately — no lingering
    // summary until the dismiss timer.
    panel.update(window, |panel, cx| {
        let noop: crate::gpui_shell::workspace::teams_panel::activity::ActivitySaveFn =
            Arc::new(|_| Ok(()));
        panel.activity.save_fn = noop;
        panel.set_activity_reminders(crate::teams::ActivityCategory::Alert, false, cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.activity.reminders.alert);
        assert!(panel.activity.broadcast.is_none());
    });
    // The broadcast event remains on the timeline, just silent.
    click_control(window, "teams-activity-capsule");
    draw(window);
    assert!(window.debug_bounds("teams-activity-row-a2").is_some());

    // The retired timer must not resurrect anything later.
    window.executor().advance_clock(std::time::Duration::from_secs(5));
    window.run_until_parked();
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.activity.broadcast.is_none());
    });
}

#[gpui::test]
fn degraded_first_open_keeps_cursor_unset_and_recovers_quietly(cx: &mut TestAppContext) {
    let healthy = activity_snapshot(vec![activity_event(
        "a1",
        1,
        "alert",
        false,
        "打开前已有的事件",
    )]);
    let later = activity_snapshot(vec![
        activity_event("a2", 2, "alert", false, "dev 触发卡顿恢复"),
        activity_event("a1", 1, "alert", false, "打开前已有的事件"),
    ]);
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = staged_fetch(vec![
            TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Ok(degraded_snapshot("proj")),
                matches: Vec::new(),
            },
            result_of(healthy),
            result_of(later),
        ]);
        panel.set_active(true, None, cx);
    });
    draw(window);
    // The degraded Ok snapshot must not baseline the journal early: the team
    // may already hold history the panel has never seen.
    panel.read_with(window, |panel, _| {
        assert!(panel.data.project_snapshot_unavailable);
        assert_eq!(panel.activity.seen_seq, None);
        assert!(panel.activity.broadcast.is_none());
    });

    // Recovery baselines from the real history — old events stay quiet.
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.data.project_snapshot_unavailable);
        assert_eq!(panel.activity.seen_seq, Some(1));
        assert!(panel.activity.broadcast.is_none());
    });

    // Only genuinely newer events broadcast afterwards.
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(
            panel.activity.broadcast.as_ref().map(|b| b.summary.as_str()),
            Some("dev 触发卡顿恢复")
        );
    });
}

#[gpui::test]
fn same_team_degraded_poll_keeps_page_count_then_recovery_clears(cx: &mut TestAppContext) {
    let pending = {
        let mut data = activity_snapshot(vec![activity_event(
            "a1",
            1,
            "alert",
            true,
            "m1 等待权限审批",
        )]);
        data.active_alerts = 1;
        data
    };
    let resolved = {
        let mut data = activity_snapshot(vec![activity_event(
            "a1",
            1,
            "alert",
            false,
            "m1 等待权限审批",
        )]);
        data.active_alerts = 0;
        data
    };
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = staged_fetch(vec![
            result_of(pending),
            TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Ok(degraded_snapshot("proj")),
                matches: Vec::new(),
            },
            result_of(resolved),
        ]);
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    let wide_bounds = window.debug_bounds("teams-activity-capsule").expect("capsule");
    assert!(wide_bounds.size.width > px(40.0), "unresolved alert warns");

    // Same-team degraded poll: the last page and blocking count survive, so
    // the warning must not drop while the snapshot read is failing.
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.data.project_snapshot_unavailable);
        assert_eq!(panel.data.activity_events.len(), 1);
        assert_eq!(panel.data.active_alerts, 1);
        assert_eq!(panel.activity.seen_seq, Some(1));
        assert!(
            crate::gpui_shell::workspace::teams_panel::activity::active_warning(
                &panel.data.activity_events,
                &panel.activity.reminders,
                panel.data.active_alerts,
            )
            .is_some()
        );
    });
    let degraded_bounds = window.debug_bounds("teams-activity-capsule").expect("capsule");
    assert!(
        degraded_bounds.size.width > px(40.0),
        "warning must survive the degraded poll"
    );

    // Recovery with a resolved alert clears the warning.
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.data.project_snapshot_unavailable);
        assert_eq!(panel.data.active_alerts, 0);
        assert!(
            crate::gpui_shell::workspace::teams_panel::activity::active_warning(
                &panel.data.activity_events,
                &panel.activity.reminders,
                panel.data.active_alerts,
            )
            .is_none()
        );
    });
    let bounds = window.debug_bounds("teams-activity-capsule").expect("capsule");
    assert!(bounds.size.width < px(30.0), "resolved alerts return to quiet");
}

#[gpui::test]
fn degraded_team_switch_drops_the_old_journal(cx: &mut TestAppContext) {
    let healthy = activity_snapshot(vec![activity_event("a1", 1, "alert", true, "m1 等待权限审批")]);
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = staged_fetch(vec![result_of(healthy)]);
        panel.set_active(true, None, cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.activity.seen_seq, Some(1));
        assert_eq!(panel.data.activity_events.len(), 1);
    });

    // A degraded poll that also switches the bound team drops the old team's
    // journal entirely instead of leaking it into the new team.
    panel.update(window, |panel, cx| {
        panel.apply(
            TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Ok(degraded_snapshot("beta")),
                matches: Vec::new(),
            },
            cx,
        );
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.data.project_snapshot_unavailable);
        assert!(panel.data.activity_events.is_empty());
        assert_eq!(panel.data.active_alerts, 0);
        assert_eq!(panel.activity.seen_seq, None);
        assert!(panel.activity.broadcast.is_none());
    });
}

#[gpui::test]
fn mixed_failure_keeps_the_fresh_aggregate_page(cx: &mut TestAppContext) {
    // Same team: `/snapshot` fails while the independent `GET /api/activity`
    // read succeeds with a page that also covers the other team.
    let healthy = {
        let mut data = activity_snapshot(vec![activity_event(
            "a1",
            1,
            "alert",
            true,
            "m1 等待权限审批",
        )]);
        data.active_alerts = 1;
        data.all_activity_events = vec![activity_event("x1", 7, "cache", false, "旧聚合页")];
        data
    };
    let mixed = {
        let mut data = degraded_snapshot("proj");
        data.all_activity_events = vec![
            activity_event("x2", 9, "cache", false, "新聚合页含 beta 团队"),
            activity_event("x1", 7, "cache", false, "旧聚合页"),
        ];
        data
    };
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = staged_fetch(vec![result_of(healthy), result_of(mixed)]);
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.activity.seen_seq, Some(1));
    });

    // The degraded poll inherits the per-team page and blocking count, but
    // the aggregate page must be the fresh one, not the stale previous page.
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.data.project_snapshot_unavailable);
        assert_eq!(panel.data.activity_events.len(), 1);
        assert_eq!(panel.data.active_alerts, 1);
        let aggregate = &panel.data.all_activity_events;
        assert_eq!(aggregate.len(), 2, "fresh aggregate page must survive");
        assert_eq!(aggregate[0].id, "x2", "stale page must not be re-served");
        // The aggregate request stayed on-demand: ordinary polls skip it, so
        // only the drawer-driven poll carried the fresh page here.
    });

    // The all-teams timeline renders the fresh page, including the beta row.
    click_control(window, "teams-activity-capsule");
    draw(window);
    click_control(window, "teams-activity-scope-all");
    draw(window);
    assert!(window.debug_bounds("teams-activity-row-x2").is_some());
    assert!(window.debug_bounds("teams-activity-row-x1").is_some());
}

#[gpui::test]
fn degraded_team_switch_keeps_the_fresh_aggregate_page(cx: &mut TestAppContext) {
    let healthy = {
        let mut data = activity_snapshot(vec![activity_event(
            "a1",
            1,
            "alert",
            false,
            "proj 团队事件",
        )]);
        data.all_activity_events = vec![activity_event("x1", 7, "cache", false, "proj 旧聚合页")];
        data
    };
    let mixed = {
        let mut data = degraded_snapshot("beta");
        data.all_activity_events = vec![activity_event("x2", 9, "cache", false, "beta 新聚合页")];
        data
    };
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = staged_fetch(vec![result_of(healthy), result_of(mixed.clone())]);
        panel.set_active(true, None, cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.activity.seen_seq, Some(1));
    });

    // The switch drops the old team's journal and cursor, but the fresh
    // aggregate page rides the same poll and must not be zeroed.
    panel.update(window, |panel, cx| {
        panel.apply(
            TeamsFetchResult {
                endpoint: Some(endpoint()),
                online: true,
                snapshot: Ok(mixed.clone()),
                matches: Vec::new(),
            },
            cx,
        );
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.data.project_snapshot_unavailable);
        assert_eq!(panel.data.project.as_ref().map(|p| p.id.as_str()), Some("beta"));
        assert!(panel.data.activity_events.is_empty());
        assert_eq!(panel.activity.seen_seq, None);
        let aggregate = &panel.data.all_activity_events;
        assert_eq!(aggregate.len(), 1);
        assert_eq!(aggregate[0].id, "x2");
    });
}

#[gpui::test]
fn successful_empty_aggregate_clears_stale_entries(cx: &mut TestAppContext) {
    let with_aggregate = {
        let mut data = activity_snapshot(vec![activity_event(
            "a1",
            1,
            "agent",
            false,
            "proj 团队事件",
        )]);
        data.all_activity_events = vec![activity_event("x1", 7, "cache", false, "旧聚合页")];
        data
    };
    // A healthy poll whose aggregate read succeeded but returned an empty
    // page: the stale entries must go, per-team events stay untouched.
    let mut emptied = activity_snapshot(vec![activity_event(
        "a1",
        1,
        "agent",
        false,
        "proj 团队事件",
    )]);
    assert!(emptied.all_activity_events.is_empty());
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = staged_fetch(vec![result_of(with_aggregate), result_of(emptied)]);
        panel.set_active(true, None, cx);
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.all_activity_events.len(), 1);
    });
    panel.update(window, |panel, cx| panel.start_fetch(cx));
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(panel.data.all_activity_events.is_empty());
        assert_eq!(panel.data.activity_events.len(), 1);
        assert_eq!(panel.activity.seen_seq, Some(1));
    });
}
