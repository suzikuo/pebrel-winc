//! Polish-6 surface regressions: persistent transparency vs opaque popovers,
//! collapsible team rail and expanded hierarchy, header polish, in-place
//! collaboration popover, and daemon error display.

use super::*;
use crate::gpui_shell::theme::{
    teams_persistent_surface, TEAMS_BUBBLE_MIN_ALPHA, TEAMS_COMPOSER_MIN_ALPHA,
    TEAMS_DETAIL_DRAWER_MIN_ALPHA, TEAMS_JOINT_CARD_MIN_ALPHA, TEAMS_SIDEBAR_MIN_ALPHA,
};
use crate::gpui_shell::wallpaper::{
    card_surface_opacity, test_install_unified_wallpaper_effects,
    test_install_visual_effects, unified_workspace_backdrop, window_opacity,
};
use crate::gpui_shell::workspace::teams_panel::chat_details::ChatDetailView;
use crate::teams::{DaemonInfo, ProjectSummary, ThreadInfo};
use pebrel_settings::BlurModeName;
use gpui::{Modifiers, TestAppContext, VisualTestContext, point, px, size};

fn surface_project(id: &str, name: &str, state: &str) -> ProjectSummary {
    let mut project = project(id, &format!("/work/{id}"));
    project.name = name.to_owned();
    project.state = state.to_owned();
    project.daemon = Some(DaemonInfo { online: state == "running", url: None, error: None });
    project
}

fn surface_snapshot() -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.workspace_approvals.clear();
    data.members = vec![
        Member {
            id: "dev".into(),
            role: "研发".into(),
            state: "running".into(),
            cli: "pi".into(),
            model: "magpie/codex/gpt-6.2-sol".into(),
            current_job_id: Some("job1".into()),
            pane_id: Some(7),
            ..Member::default()
        },
        Member {
            id: "pm".into(),
            role: "产品经理".into(),
            state: "running".into(),
            cli: "claude".into(),
            ..Member::default()
        },
        Member {
            id: "qa".into(),
            role: "测试".into(),
            state: "running".into(),
            cli: "codex".into(),
            current_job_id: Some("job2".into()),
            ..Member::default()
        },
    ];
    data.jobs = vec![job("job1", "Ship it", "running"), job("job2", "Follow-up", "running")];
    data.threads = vec![
        ThreadInfo {
            id: "general".into(),
            title: "general".into(),
            kind: "team".into(),
            ..ThreadInfo::default()
        },
        ThreadInfo {
            id: "design".into(),
            title: "设计讨论".into(),
            kind: "discussion".into(),
            members: vec!["dev".into(), "pm".into()],
            last_message_preview: Some("设计预览".into()),
            ..ThreadInfo::default()
        },
    ];
    let mut alpha = surface_project("alpha", "Alpha", "running");
    alpha.pending_approvals = 2;
    alpha.unread_count = 7;
    let mut beta = surface_project("beta", "Beta", "degraded");
    beta.pending_approvals = 1;
    beta.daemon = Some(DaemonInfo {
        online: false,
        url: None,
        error: Some(
            "invalid_project_config: policy.json.session_reset.lead_stale_reset_hours: invalid or unknown setting; fix policy.json and retry"
                .into(),
        ),
    });
    data.project = Some(alpha.clone());
    data.all_projects = vec![alpha, beta];
    data.recent_messages = vec![TeamMessage {
        id: "msg-general-1".into(),
        thread_id: "general".into(),
        from_id: "pm".into(),
        to_id: "human".into(),
        kind: "chat".into(),
        body: "hello".into(),
        ..TeamMessage::default()
    }];
    data
}

fn workspace_fetch(alpha: TeamsSnapshot, beta: TeamsSnapshot) -> TeamsFetch {
    let alpha = Arc::new(alpha);
    let beta = Arc::new(beta);
    Arc::new(move |query| {
        let snapshot = if query.project_id.as_deref() == Some("beta") {
            (*beta).clone()
        } else {
            (*alpha).clone()
        };
        TeamsFetchResult {
            endpoint: Some(endpoint()),
            online: true,
            snapshot: Ok(snapshot),
            matches: Vec::new(),
        }
    })
}

fn open_surfaces(cx: &mut TestAppContext) -> (Entity<TeamsPanel>, &mut VisualTestContext) {
    let (panel, window) = open_default(cx);
    window.simulate_resize(size(px(1200.), px(900.)));
    let alpha = surface_snapshot();
    let mut beta = alpha.clone();
    beta.project = alpha.all_projects.iter().find(|project| project.id == "beta").cloned();
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = workspace_fetch(alpha, beta);
        panel.set_active(true, None, cx);
    });
    draw(window);
    (panel, window)
}

fn click(window: &mut VisualTestContext, selector: &'static str) {
    click_control(window, selector);
    draw(window);
}

#[gpui::test]
fn persistent_surface_follows_global_transparency_without_hiding_unified_wallpaper(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(crate::gpui_shell::config::Settings::load(pebrel_settings::ThemeName::Nord));
        crate::gpui_shell::theme::apply_chrome_theme(cx);
        let base = gpui::hsla(0.60, 0.20, 0.30, 1.0);
        // No VisualEffects: opaque fallback, byte-for-byte base color for every
        // Teams persistent surface floor.
        assert_eq!(window_opacity(cx), 1.0);
        assert_eq!(card_surface_opacity(cx), 1.0);
        for floor in [
            TEAMS_SIDEBAR_MIN_ALPHA,
            TEAMS_BUBBLE_MIN_ALPHA,
            TEAMS_JOINT_CARD_MIN_ALPHA,
            TEAMS_COMPOSER_MIN_ALPHA,
        ] {
            assert_eq!(teams_persistent_surface(base, floor, cx), base);
        }

        // Non-unified transparent window follows min(window, card).
        test_install_visual_effects(cx, 0.8, BlurModeName::None);
        assert_eq!(window_opacity(cx), 0.8);
        assert!((card_surface_opacity(cx) - 0.8).abs() < 1e-3);
        assert!(!unified_workspace_backdrop(cx));
        let translucent = teams_persistent_surface(base, TEAMS_SIDEBAR_MIN_ALPHA, cx);
        assert!(
            translucent.a > TEAMS_SIDEBAR_MIN_ALPHA && translucent.a < 1.0,
            "alpha={}",
            translucent.a
        );

        // Low window transparency lets the background show through below the
        // old 0.82 floor that used to make teams surfaces look too solid.
        test_install_visual_effects(cx, 0.4, BlurModeName::None);
        let low = teams_persistent_surface(base, TEAMS_SIDEBAR_MIN_ALPHA, cx);
        assert!(
            low.a >= TEAMS_SIDEBAR_MIN_ALPHA && low.a < 0.82,
            "low transparency alpha={}",
            low.a
        );

        // Static unified wallpaper: card_surface_opacity is 0.0, but panels
        // must stay visible (using window_opacity, never multiplying by 0).
        test_install_unified_wallpaper_effects(cx, 0.8);
        assert!(unified_workspace_backdrop(cx));
        assert_eq!(window_opacity(cx), 0.8);
        assert_eq!(card_surface_opacity(cx), 0.0);
        let wallpaper = teams_persistent_surface(base, TEAMS_SIDEBAR_MIN_ALPHA, cx);
        assert!(wallpaper.a > 0.0 && wallpaper.a < 1.0, "alpha={}", wallpaper.a);
        assert!(wallpaper.a >= TEAMS_SIDEBAR_MIN_ALPHA);

        // The right detail drawer deliberately keeps its 0.88 floor and is not
        // part of the chat/sidebar transparency follow.
        assert_eq!(TEAMS_DETAIL_DRAWER_MIN_ALPHA, 0.88);
        let drawer = teams_persistent_surface(cx.theme().popover, 0.88, cx);
        assert!(drawer.a >= 0.88, "drawer alpha={}", drawer.a);

        // Independent popover surfaces keep their opaque theme tokens.
        let theme = cx.theme();
        assert_eq!(theme.popover.a, 1.0);
        assert_eq!(theme.popover_foreground.a, 1.0);
        assert_eq!(theme.tokens.popover.a, 1.0);
    });
}

fn linear_channel(value: f32) -> f32 {
    if value <= 0.03928 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
}

fn relative_luminance(rgb: [f32; 3]) -> f32 {
    0.2126 * linear_channel(rgb[0]) + 0.7152 * linear_channel(rgb[1]) + 0.0722 * linear_channel(rgb[2])
}

fn contrast_ratio(left: [f32; 3], right: [f32; 3]) -> f32 {
    let (a, b) = (relative_luminance(left), relative_luminance(right));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn composite_over(color: gpui::Hsla, wallpaper: [f32; 3]) -> [f32; 3] {
    let color = gpui::Rgba::from(color);
    [
        color.r * color.a + wallpaper[0] * (1.0 - color.a),
        color.g * color.a + wallpaper[1] * (1.0 - color.a),
        color.b * color.a + wallpaper[2] * (1.0 - color.a),
    ]
}

#[gpui::test]
fn persistent_surface_readability_floor_keeps_text_contrast_over_black_and_white_wallpapers(
    cx: &mut TestAppContext,
) {
    for (theme_name, opacity) in [(pebrel_settings::ThemeName::Nord, 0.8), (pebrel_settings::ThemeName::BreezeLight, 0.8)] {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(crate::gpui_shell::config::Settings::load(theme_name));
            crate::gpui_shell::theme::apply_chrome_theme(cx);
        });
        // Opacity 0 exercises the readability floor itself; 0.8 is the typical
        // translucent window setting from the real screenshot.
        for driver in [0.7, opacity] {
            cx.update(|cx| {
                test_install_unified_wallpaper_effects(cx, driver);
                let theme = cx.theme();
                let surfaces = [
                    (theme.muted, TEAMS_SIDEBAR_MIN_ALPHA, "sidebar", vec![theme.foreground, theme.secondary_foreground]),
                    (theme.secondary, TEAMS_BUBBLE_MIN_ALPHA, "other bubble", vec![theme.secondary_foreground]),
                    (theme.list_active, TEAMS_BUBBLE_MIN_ALPHA, "own bubble", vec![theme.foreground]),
                    (theme.group_box, TEAMS_JOINT_CARD_MIN_ALPHA, "joint card", vec![theme.group_box_foreground]),
                    (theme.group_box, TEAMS_COMPOSER_MIN_ALPHA, "composer", vec![theme.group_box_foreground]),
                    (theme.popover, TEAMS_DETAIL_DRAWER_MIN_ALPHA, "drawer", vec![theme.popover_foreground]),
                ];
                for (base, floor, name, texts) in surfaces {
                    let surface = teams_persistent_surface(base, floor, cx);
                    assert!(surface.a >= floor && surface.a < 1.0, "{name} alpha={}", surface.a);
                    for wallpaper in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]] {
                        let backdrop = composite_over(surface, wallpaper);
                        for text in &texts {
                            let text_rgb = gpui::Rgba::from(*text);
                            let ratio = contrast_ratio([text_rgb.r, text_rgb.g, text_rgb.b], backdrop);
                            assert!(
                                ratio >= 4.5,
                                "{theme_name:?} driver={driver} {name} contrast={ratio:.2} wallpaper={wallpaper:?}"
                            );
                        }
                    }
                }
            });
        }
    }
}

#[gpui::test]
fn floating_dialog_picker_overlay_and_member_card_stay_opaque_under_transparency(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_default(cx);
    window.simulate_resize(size(px(1200.), px(900.)));
    let alpha = surface_snapshot();
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = snapshot_fetch(alpha);
        panel.set_active(true, None, cx);
    });
    window.update(|_, cx| test_install_unified_wallpaper_effects(cx, 0.8));
    draw(window);
    window.update(|_, cx| {
        let theme = cx.theme();
        assert_eq!(theme.popover.a, 1.0);
        assert_eq!(theme.tokens.popover.a, 1.0);
    });

    // Dialog + DialogPickerState popup stay opaque and still render.
    panel.update(window, |panel, cx| {
        panel.data.members[0].state = "idle".into();
        panel.data.members[0].current_job_id = None;
        cx.notify();
    });
    draw(window);
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("dev", window, cx));
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-dialog").is_some());
    click(window, "teams-member-agent-model");
    assert!(window.debug_bounds("teams-member-agent-model-popup").is_some());
    window.update(|_, cx| assert_eq!(cx.theme().tokens.popover.a, 1.0));
    window.update(|window, cx| window.close_dialog(cx));
    draw(window);

    // Member avatar quick card (PopupMenu) stays opaque.
    panel.update_in(window, |panel, window, cx| {
        panel.member_card("dev", point(px(240.), px(240.)), window, cx);
    });
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-editor").is_some());
    window.update(|_, cx| assert_eq!(cx.theme().tokens.popover.a, 1.0));
    panel.update(window, |panel, cx| {
        panel.member_menu = None;
        cx.notify();
    });
    draw(window);

    // Narrow overlay team list uses opaque popover even while the docked rail
    // is collapsed / transparency is active.
    panel.update(window, |panel, cx| {
        panel.discussion_sidebar.collapsed = true;
        cx.notify();
    });
    window.simulate_resize(size(px(520.), px(850.)));
    draw(window);
    click(window, "teams-workspace-list-toggle");
    assert_eq!(window.debug_bounds("teams-workspace-list").unwrap().size.width, px(280.0));
    window.update(|_, cx| assert_eq!(cx.theme().popover.a, 1.0));
}

#[gpui::test]
fn sidebar_collapses_to_icon_rail_widens_chat_and_switches_team(cx: &mut TestAppContext) {
    let (panel, window) = open_surfaces(cx);
    let sidebar = window.debug_bounds("teams-workspace-list").expect("sidebar");
    assert_eq!(sidebar.size.width, px(248.0));
    let composer_before = window.debug_bounds("teams-chat-composer").expect("composer").size.width;
    assert!(window.debug_bounds("teams-sidebar-collapse-toggle").is_some());
    assert!(window.debug_bounds("teams-workspace-project-alpha").is_some());
    assert!(window.debug_bounds("teams-workspace-project-beta").is_some());
    assert!(window.debug_bounds("teams-workspace-daemon-error-beta").is_some());
    assert!(window.debug_bounds("teams-chat-thread-design").is_some());

    click(window, "teams-sidebar-collapse-toggle");
    let rail = window.debug_bounds("teams-workspace-list").expect("collapsed rail");
    assert!(
        rail.size.width >= px(52.0) && rail.size.width <= px(64.0),
        "rail width={:?}",
        rail.size.width
    );
    let composer_after = window.debug_bounds("teams-chat-composer").expect("composer").size.width;
    assert!(composer_after > composer_before, "collapsed rail must widen the chat");
    assert!(window.debug_bounds("teams-workspace-project-alpha").is_some());
    assert!(window.debug_bounds("teams-workspace-project-beta").is_some());
    assert!(window.debug_bounds("teams-workspace-collapsed-badge-alpha").is_some());
    assert!(window.debug_bounds("teams-workspace-collapsed-unread-alpha").is_some());
    assert!(window.debug_bounds("teams-workspace-collapsed-unread-beta").is_none());
    panel.read_with(window, |panel, _| {
        let alpha = panel.data.all_projects.iter().find(|project| project.id == "alpha").unwrap();
        let tip = format::workspace_team_attention_tip(alpha, "Alpha", "运行中", None, 2);
        assert!(tip.contains("\n待审批 2\n未读消息 7"));
    });
    assert!(window.debug_bounds("teams-workspace-collapsed-status-beta").is_some());
    assert!(window.debug_bounds("teams-workspace-collapsed-error-beta").is_some());
    assert!(window.debug_bounds("teams-chat-thread-design").is_none());
    assert!(window.debug_bounds("teams-command-center").is_some());
    assert!(window.debug_bounds("teams-create-header").is_some());
    assert!(window.debug_bounds("teams-ephemeral").is_some());

    // Clicking the rail avatar switches teams while keeping the rail collapsed.
    click(window, "teams-workspace-project-beta");
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.selected_project.as_deref(), Some("beta"));
    });
    panel.read_with(window, |panel, _| {
        assert!(panel.discussion_sidebar.collapsed);
        assert_eq!(panel.data.project.as_ref().map(|p| p.id.as_str()), Some("beta"));
    });

    // Expanding restores the full team/channel tree and original width.
    click(window, "teams-sidebar-collapse-toggle");
    assert_eq!(window.debug_bounds("teams-workspace-list").unwrap().size.width, px(248.0));
    assert!(window.debug_bounds("teams-chat-thread-design").is_some());
    assert!(window.debug_bounds("teams-workspace-project-alpha").is_some());
    assert_eq!(window.debug_bounds("teams-chat-composer").unwrap().size.width, composer_before);

    // Narrow overlay never enters the collapsed rail, even when the docked
    // preference is collapsed.
    panel.update(window, |panel, cx| {
        panel.discussion_sidebar.collapsed = true;
        cx.notify();
    });
    window.simulate_resize(size(px(520.), px(850.)));
    draw(window);
    click(window, "teams-workspace-list-toggle");
    assert_eq!(window.debug_bounds("teams-workspace-list").unwrap().size.width, px(280.0));
    assert!(window.debug_bounds("teams-sidebar-collapse-toggle").is_none());
    assert!(window.debug_bounds("teams-workspace-project-alpha").is_some());
}

#[gpui::test]
fn expanded_sidebar_separates_team_headers_from_indented_discussions(cx: &mut TestAppContext) {
    let (panel, window) = open_surfaces(cx);
    let group = window.debug_bounds("teams-workspace-team-group-alpha").expect("team group");
    let team = window.debug_bounds("teams-workspace-project-alpha").expect("team row");
    let guide = window.debug_bounds("teams-workspace-thread-guide-alpha").expect("guide");
    let hash = window.debug_bounds("teams-thread-hash-design").expect("hash");
    let thread = window.debug_bounds("teams-chat-thread-design").expect("thread row");
    assert!(guide.left() >= group.left(), "guide must sit inside the team group");
    assert!(hash.left() > guide.left(), "discussion hash sits inside the guide");
    assert!(thread.left() > guide.left(), "discussion button is indented under the guide");
    assert!(guide.top() >= team.bottom(), "discussion guide follows the team header");
    assert!(window.debug_bounds("teams-workspace-disclosure-alpha").is_some());
    assert!(window.debug_bounds("teams-chat-new-thread").is_some());

    // Disabled new-discussion button stays present and inert while offline.
    panel.update(window, |panel, cx| {
        panel.data.daemon_offline = true;
        cx.notify();
    });
    draw(window);
    click(window, "teams-chat-new-thread");
    assert!(window.debug_bounds("teams-new-thread-dialog").is_none());
    panel.update(window, |panel, cx| {
        panel.data.daemon_offline = false;
        cx.notify();
    });
    draw(window);
    click(window, "teams-chat-new-thread");
    assert!(window.debug_bounds("teams-new-thread-dialog").is_some());
}

#[gpui::test]
fn header_protocol_capsule_has_wash_background_and_semibold_scaled_title(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_default(cx);
    window.simulate_resize(size(px(1200.), px(900.)));
    let mut data = surface_snapshot();
    data.protocols = vec![crate::teams::ThreadProtocol {
        thread_id: "general".into(),
        state: "running".into(),
        protocol: "review-pair".into(),
        ..Default::default()
    }];
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);
    assert!(window.debug_bounds("teams-chat-protocol-status").is_some());
    assert!(window.debug_bounds("teams-chat-channel-title").is_some());
    window.update(|_, cx| {
        let theme = cx.theme();
        let bg = TeamsPanel::protocol_capsule_background(theme.primary);
        assert!(bg.a > 0.0 && bg.a < 1.0, "protocol capsule needs a visible wash, alpha={}", bg.a);
        let (size, line, weight) = TeamsPanel::channel_title_style(theme);
        assert_eq!(size, theme.font_size);
        assert_eq!(line, theme.font_size * (20.0 / 14.0));
        assert_eq!(weight, gpui::FontWeight::SEMIBOLD);
    });
}

#[gpui::test]
fn collaboration_capsule_has_non_overlapping_avatar_stack_and_opens_in_place_popover(
    cx: &mut TestAppContext,
) {
    let (panel, window) = open_surfaces(cx);
    let avatars = window.debug_bounds("teams-collab-avatars").expect("avatar stack");
    let label = window.debug_bounds("teams-collab-label").expect("capsule label");
    let capsule = window.debug_bounds("teams-chat-processing").expect("capsule");
    assert_eq!(avatars.size.width, px(60.0), "3 avatars at 18px step + 24px avatar");
    assert!(label.left() >= avatars.right(), "label={:?} avatars={:?}", label, avatars);
    assert!(window.debug_bounds("teams-collab-chevron-down").is_some());

    click(window, "teams-chat-processing");
    assert!(window.debug_bounds("teams-chat-detail").is_none(), "capsule must not open the details drawer");
    assert!(window.debug_bounds("teams-detail-close").is_none());
    assert!(window.debug_bounds("teams-collab-chevron-up").is_some());
    let popover = window.debug_bounds("teams-collab-popover").expect("collaboration popover");
    assert!(popover.bottom() <= capsule.top(), "popover must open upward: {popover:?} capsule={capsule:?}");
    for selector in [
        "teams-collab-member-dev",
        "teams-collab-member-pm",
        "teams-collab-member-qa",
        "teams-collab-avatar-dev",
        "teams-collab-status-dev",
    ] {
        assert!(window.debug_bounds(selector).is_some(), "{selector}");
    }
    window.update(|_, cx| assert_eq!(cx.theme().popover.a, 1.0));

    // Clicking a member closes the popover and opens that member's live detail
    // with the roster underneath.
    click(window, "teams-collab-member-dev");
    assert!(window.debug_bounds("teams-collab-popover").is_none());
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.chat_detail.stack.first(), Some(&ChatDetailView::Members));
        assert_eq!(panel.chat_detail.top(), Some(&ChatDetailView::Member("dev".into())));
    });
    assert!(window.debug_bounds("teams-detail-member").is_some());
    click(window, "teams-detail-close");

    // Re-click toggles closed; outside click and Esc also close one layer.
    click(window, "teams-chat-processing");
    assert!(window.debug_bounds("teams-collab-popover").is_some());
    click(window, "teams-chat-processing");
    assert!(window.debug_bounds("teams-collab-popover").is_none());

    click(window, "teams-chat-processing");
    assert!(window.debug_bounds("teams-collab-popover").is_some());
    click(window, "teams-chat-header-channel");
    assert!(window.debug_bounds("teams-collab-popover").is_none());

    click(window, "teams-chat-processing");
    assert!(window.debug_bounds("teams-collab-popover").is_some());
    window.simulate_keystrokes("escape");
    draw(window);
    assert!(window.debug_bounds("teams-collab-popover").is_none());
}

#[gpui::test]
fn daemon_error_deserializes_and_surfaces_in_team_row_and_tooltip(cx: &mut TestAppContext) {
    let info: DaemonInfo = serde_json::from_value(serde_json::json!({
        "online": false,
        "url": null,
        "error": "invalid_project_config: policy.json.session_reset.lead_stale_reset_hours: invalid"
    }))
    .unwrap();
    assert_eq!(
        info.error.as_deref(),
        Some("invalid_project_config: policy.json.session_reset.lead_stale_reset_hours: invalid")
    );
    let summary: ProjectSummary = serde_json::from_value(serde_json::json!({
        "id": "beta",
        "state": "degraded",
        "daemon": {"online": false, "error": "mount_wsl_failed: WSL_HOST_FAILED: wsl mount transport failed"}
    }))
    .unwrap();
    assert_eq!(
        summary.daemon.as_ref().and_then(|daemon| daemon.error.as_deref()),
        Some("mount_wsl_failed: WSL_HOST_FAILED: wsl mount transport failed")
    );

    let error = "invalid_project_config: policy.json.session_reset.lead_stale_reset_hours: invalid or unknown setting; fix policy.json and retry";
    let short = format::daemon_error_summary(error, 46);
    assert!(short.chars().count() <= 47);
    assert!(short.ends_with('…'), "long reasons truncate on one line: {short}");
    assert_eq!(
        format::project_daemon_error(&summary),
        Some("mount_wsl_failed: WSL_HOST_FAILED: wsl mount transport failed")
    );

    let (panel, window) = open_surfaces(cx);
    assert!(window.debug_bounds("teams-workspace-daemon-error-beta").is_some());
    panel.read_with(window, |panel, _| {
        let beta = panel.data.all_projects.iter().find(|project| project.id == "beta").unwrap();
        let tip = format::workspace_team_attention_tip(beta, "Beta", "异常", None, beta.pending_approvals as usize);
        assert!(tip.contains("原因：invalid_project_config: policy.json.session_reset.lead_stale_reset_hours"), "{tip}");
        assert_eq!(format::project_daemon_error(beta), beta.daemon.as_ref().unwrap().error.as_deref());
        let running = panel.data.all_projects.iter().find(|project| project.id == "alpha").unwrap();
        assert_eq!(format::project_daemon_error(running), None);
    });
    click(window, "teams-sidebar-collapse-toggle");
    assert!(window.debug_bounds("teams-workspace-collapsed-error-beta").is_some());
}
