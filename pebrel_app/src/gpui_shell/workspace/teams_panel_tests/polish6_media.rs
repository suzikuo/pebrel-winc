//! Polish-6 rich media regressions: mention avatars/member card, image
//! lightbox, three-layer bubbles with reply jump, recipient dedupe, manual
//! compact control, and the member editor context-limit field.

use super::*;
use crate::gpui_shell::workspace::teams_panel::image_lightbox::LightboxLoad;
use crate::teams::{HubEndpoint, ThreadInfo};
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px, size};
use gpui_component::WindowExt as _;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn wait_media(window: &mut VisualTestContext, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        window.executor().advance_clock(Duration::from_millis(20));
        draw(window);
        if done(window) {
            return;
        }
        assert!(Instant::now() < deadline, "condition was not reached");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn media_snapshot() -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.members = vec![
        Member {
            id: "pm".into(),
            role: "产品".into(),
            state: "idle".into(),
            cli: "pi".into(),
            model: "openai/gpt-6.2-sol".into(),
            ..Default::default()
        },
        Member {
            id: "dev".into(),
            role: "研发".into(),
            state: "idle".into(),
            cli: "claude".into(),
            ..Default::default()
        },
        Member {
            id: "lead".into(),
            role: "主控".into(),
            state: "idle".into(),
            cli: "claude".into(),
            is_coordinator: true,
            ..Default::default()
        },
    ];
    data.threads = vec![ThreadInfo {
        id: "general".into(),
        title: "general".into(),
        kind: "team".into(),
        ..Default::default()
    }];
    data.recent_messages.clear();
    data.thread_messages.clear();
    data
}

fn msg(id: &str, from: &str, to: &str, body: &str, seq: u64) -> TeamMessage {
    TeamMessage {
        seq,
        id: id.to_owned(),
        thread_id: "general".into(),
        from_id: from.to_owned(),
        to_id: to.to_owned(),
        kind: "chat".into(),
        body: body.to_owned(),
        created_at: Some("2026-12-07T23:30:05Z".into()),
        ..Default::default()
    }
}

fn open_conversation_with(
    cx: &mut TestAppContext,
    data: TeamsSnapshot,
) -> (Entity<TeamsPanel>, &mut VisualTestContext) {
    let (panel, window) = open_default(cx);
    panel.update(window, |panel, cx| {
        panel.fetch = snapshot_fetch(data);
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-segment-messages");
    draw(window);
    click_control(window, "teams-chat-thread-general");
    draw(window);
    panel.update(window, |panel, cx| {
        panel.wide_chat = true;
        cx.notify();
    });
    draw(window);
    (panel, window)
}

#[gpui::test]
fn mention_chips_use_mini_avatars_and_open_the_opaque_member_card(cx: &mut TestAppContext) {
    let mut data = media_snapshot();
    data.recent_messages = vec![
        msg("head-target", "pm", "dev", "Hello", 1),
        msg("body-mention", "pm", "human", "请 @dev 看一下 @全员 @ghost", 2),
        msg("to-ghost", "pm", "ghost", "hello", 3),
        msg("selectable-mention", "pm", "human", "alpha beta @dev gamma delta", 4),
    ];
    let (panel, window) = open_conversation_with(cx, data);

    // Header target pill carries a 14px mini avatar.
    let avatar = window.debug_bounds("teams-message-target-avatar-head-target").expect("header avatar");
    assert!(avatar.size.width <= px(16.) && avatar.size.width >= px(12.), "{avatar:?}");
    // Body mentions render chips with avatars; broadcast and unknown handles do not.
    let body_avatar = window.debug_bounds("teams-mention-avatar-body-mention-0").expect("body avatar");
    assert!(body_avatar.size.width <= px(16.), "{body_avatar:?}");
    assert!(window.debug_bounds("teams-mention-avatar-body-mention-1").is_none());
    assert!(window.debug_bounds("teams-mention-avatar-body-mention-2").is_none());

    // Plain text runs stay inline selectable TextView segments, not full-row blocks.
    let text_before = window.debug_bounds("teams-mention-text-selectable-mention-0").expect("text segment");
    let chip = window.debug_bounds("teams-mention-chip-selectable-mention-0").expect("mention chip");
    let text_after = window.debug_bounds("teams-mention-text-selectable-mention-1").expect("text segment");
    assert!(text_before.size.width < px(140.), "text segment must not take a full row: {text_before:?}");
    assert!(text_before.right() <= chip.left() + px(2.), "text {text_before:?} chip {chip:?}");
    assert!(chip.right() <= text_after.left() + px(2.), "chip {chip:?} text {text_after:?}");
    assert!((text_before.top() - chip.top()).abs() <= px(8.), "text {text_before:?} chip {chip:?}");
    assert!((text_after.top() - chip.top()).abs() <= px(8.), "chip {chip:?} text {text_after:?}");
    let y = text_before.center().y;
    window.simulate_mouse_down(point(text_before.left() + px(1.), y), MouseButton::Left, Modifiers::default());
    window.simulate_mouse_move(point(text_before.right() - px(1.), y), Some(MouseButton::Left), Modifiers::default());
    window.simulate_mouse_up(point(text_before.right() - px(1.), y), MouseButton::Left, Modifiers::default());
    draw(window);
    window.update(|window, cx| {
        let selected = window.selected_text(cx);
        assert!(selected.contains("alpha") && selected.contains("beta"), "selected: {selected:?}");
    });
    window.simulate_keystrokes("ctrl-c");
    let copied = window.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
    assert!(copied.contains("alpha") && copied.contains("beta"), "copied: {copied:?}");
    // An unknown recipient keeps a text-only target pill (no fake avatar).
    assert!(window.debug_bounds("teams-message-target-to-ghost").is_some());
    assert!(window.debug_bounds("teams-message-target-avatar-to-ghost").is_none());

    for (trigger, expected_member) in [
        ("teams-message-target-head-target", "dev"),
        ("teams-mention-chip-body-mention-0", "dev"),
    ] {
        click_control(window, trigger);
        draw(window);
        assert!(window.debug_bounds("teams-member-agent-editor").is_some(), "{trigger}");
        assert!(window.debug_bounds("teams-member-output").is_some(), "{trigger}");
        assert!(window.debug_bounds("teams-detail-member").is_none(), "{trigger}");
        window.update(|_, cx| assert_eq!(cx.theme().popover.a, 1.0));
        click_control(window, "teams-member-output");
        draw(window);
        assert!(window.debug_bounds("teams-detail-member").is_some(), "{trigger}");
        panel.read_with(window, |panel, _| {
            assert_eq!(
                panel.chat_detail.top(),
                Some(&chat_details::ChatDetailView::Member(expected_member.into()))
            );
        });
        click_control(window, "teams-detail-close");
        draw(window);
    }
}

#[gpui::test]
fn complex_markdown_mentions_stay_in_text_view_and_open_the_member_card(cx: &mut TestAppContext) {
    let mut data = media_snapshot();
    data.recent_messages = vec![msg(
        "rich-mention",
        "pm",
        "human",
        "@dev 请检查\n\n```\n@dev\n@pm\n```\n\n- 列表 @dev\n\n> 引用 @pm",
        1,
    )];
    let (panel, window) = open_conversation_with(cx, data);
    // Complex Markdown falls back to the full TextView: no inline avatar chips,
    // and the code block @pm is not turned into a mention chip.
    assert!(window.debug_bounds("teams-mention-avatar-rich-mention-0").is_none());
    assert!(window.debug_bounds("teams-mention-chip-rich-mention-0").is_none());
    let body = window.debug_bounds("teams-message-full-rich-mention").expect("markdown body");
    window.simulate_click(point(body.left() + px(8.), body.top() + px(10.)), Modifiers::default());
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-editor").is_some());
    assert!(window.debug_bounds("teams-member-output").is_some());
    assert!(window.debug_bounds("teams-detail-member").is_none());
    click_control(window, "teams-member-output");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(
            panel.chat_detail.top(),
            Some(&chat_details::ChatDetailView::Member("dev".into()))
        );
    });
}

#[gpui::test]
fn image_attachments_open_the_lightbox_with_hd_decode_and_quick_close(cx: &mut TestAppContext) {
    let _cache_guard = super::THUMBNAIL_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::gpui_shell::workspace::teams_panel::chat_files::clear_thumbnail_cache();
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("wide.png");
    let second = root.path().join("second.png");
    image::RgbImage::from_pixel(1600, 800, image::Rgb([40, 120, 210])).save(&first).unwrap();
    image::RgbImage::from_pixel(320, 240, image::Rgb([200, 80, 40])).save(&second).unwrap();
    std::fs::write(root.path().join("report.md"), "# report").unwrap();
    let mut data = media_snapshot();
    data.project.as_mut().unwrap().root = root.path().to_string_lossy().into_owned();
    let mut message = msg("media", "dev", "human", "images", 1);
    message.attachments = vec!["wide.png".into(), "second.png".into(), "report.md".into()];
    data.recent_messages = vec![message];
    let (panel, window) = open_conversation_with(cx, data);
    wait_media(window, |window| window.debug_bounds("teams-attachment-thumbnail-media-0").is_some());

    click_control(window, "teams-attachment-thumbnail-media-0");
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| {
            matches!(
                panel.image_lightbox.as_ref().map(|lightbox| &lightbox.load),
                Some(LightboxLoad::Ready { .. })
            )
        })
    });
    panel.read_with(window, |panel, _| {
        let lightbox = panel.image_lightbox.as_ref().expect("lightbox open");
        assert_eq!(lightbox.paths.get(lightbox.index), Some(&first));
        match &lightbox.load {
            LightboxLoad::Ready { width, height, .. } => assert_eq!((*width, *height), (1600, 800)),
            _ => panic!("expected decoded image"),
        }
    });
    // The decoded PNG itself must exceed the 640px tooltip bound, while the
    // tooltip loader still produces a 640px-wide thumbnail.
    let hd = crate::platform::file_preview::load_hd(&first).expect("hd decode");
    let hd_image = image::load_from_memory(&hd.png).expect("hd png");
    assert_eq!((hd_image.width(), hd_image.height()), (1600, 800));
    let thumb = crate::platform::file_preview::load(&first).expect("thumbnail decode");
    let thumb_image = image::load_from_memory(&thumb.png).expect("thumbnail png");
    assert_eq!((thumb_image.width(), thumb_image.height()), (640, 320));
    assert!(window.debug_bounds("teams-image-lightbox").is_some());
    assert!(window.debug_bounds("teams-image-lightbox-image").is_some());
    assert!(window.debug_bounds("teams-image-lightbox-prev").is_some());
    assert!(window.debug_bounds("teams-image-lightbox-next").is_some());
    assert!(window.debug_bounds("teams-report-preview").is_none());

    // Next/previous switch images.
    click_control(window, "teams-image-lightbox-next");
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| {
            panel.image_lightbox.as_ref().is_some_and(|lightbox| lightbox.index == 1)
        })
    });
    window.simulate_keystrokes("left");
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| {
            panel.image_lightbox.as_ref().is_some_and(|lightbox| lightbox.index == 0)
        })
    });

    // Esc closes only the lightbox.
    window.simulate_keystrokes("escape");
    draw(window);
    panel.read_with(window, |panel, _| assert!(panel.image_lightbox.is_none()));
    assert!(window.debug_bounds("teams-image-lightbox").is_none());
    assert!(window.debug_bounds("teams-chat-stream").is_some());

    // Backdrop click closes.
    click_control(window, "teams-attachment-thumbnail-media-0");
    wait_media(window, |window| window.debug_bounds("teams-image-lightbox").is_some());
    let overlay = window.debug_bounds("teams-image-lightbox").unwrap();
    window.simulate_click(point(overlay.left() + px(6.), overlay.top() + px(6.)), Modifiers::default());
    draw(window);
    panel.read_with(window, |panel, _| assert!(panel.image_lightbox.is_none()));

    // Close button closes.
    click_control(window, "teams-attachment-thumbnail-media-0");
    wait_media(window, |window| window.debug_bounds("teams-image-lightbox").is_some());
    click_control(window, "teams-image-lightbox-close");
    draw(window);
    panel.read_with(window, |panel, _| assert!(panel.image_lightbox.is_none()));

    // Non-image attachments still use the read-only report preview.
    click_control(window, "teams-attachment-file-media-2");
    wait_media(window, |window| window.debug_bounds("teams-report-preview").is_some());
    assert!(window.debug_bounds("teams-image-lightbox").is_none());
    click_control(window, "teams-report-preview-close");
    draw(window);

    // A single-image message hides the gallery arrows.
    panel.update(window, |panel, cx| {
        let mut data = media_snapshot();
        data.project.as_mut().unwrap().root = root.path().to_string_lossy().into_owned();
        let mut single = msg("single-image", "dev", "human", "one", 2);
        single.attachments = vec!["wide.png".into()];
        data.recent_messages = vec![single];
        panel.fetch = snapshot_fetch(data);
        panel.start_fetch(cx);
    });
    wait_media(window, |window| window.debug_bounds("teams-attachment-thumbnail-single-image-0").is_some());
    click_control(window, "teams-attachment-thumbnail-single-image-0");
    wait_media(window, |window| window.debug_bounds("teams-image-lightbox").is_some());
    assert!(window.debug_bounds("teams-image-lightbox-prev").is_none());
    assert!(window.debug_bounds("teams-image-lightbox-next").is_none());
    window.simulate_keystrokes("escape");
    draw(window);
    crate::gpui_shell::workspace::teams_panel::chat_files::clear_thumbnail_cache();
}

#[gpui::test]
fn wsl_message_attachments_resolve_host_paths_for_preview_and_explorer(
    cx: &mut TestAppContext,
) {
    let _cache_guard = super::THUMBNAIL_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::gpui_shell::workspace::teams_panel::chat_files::clear_thumbnail_cache();
    let mut data = media_snapshot();
    let project = data.project.as_mut().unwrap();
    project.root = "/home/me/My Projects".into();
    project.runtime = Some("wsl".into());
    project.wsl_distro = Some("PebrelTestDistro".into());
    let mut message = msg("wsl-media", "dev", "human", "images", 1);
    message.attachments = vec![
        "/home/me/My Projects/pic.png".into(),
        ".agent-bus/attachments/second.png".into(),
    ];
    data.recent_messages = vec![message];
    let (panel, window) = open_conversation_with(cx, data);
    // The test-distro share does not exist, so the background decode settles
    // on the chip fallback without starting any installed distribution.
    wait_media(window, |window| {
        window.debug_bounds("teams-attachment-file-wsl-media-0").is_some()
            && window.debug_bounds("teams-attachment-file-wsl-media-1").is_some()
    });
    let first_host =
        PathBuf::from(r"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\pic.png");
    let second_host = PathBuf::from(
        r"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\.agent-bus\attachments\second.png",
    );
    let keys = panel.read_with(window, |panel, cx| {
        panel.chat_feed.as_ref().expect("chat feed").read(cx).thumbnail_keys()
    });
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert!(keys.contains(&first_host.to_string_lossy().into_owned()), "{keys:?}");
    assert!(keys.contains(&second_host.to_string_lossy().into_owned()), "{keys:?}");
    for (path, expected) in [
        (
            &first_host,
            r#"/select,"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\pic.png""#,
        ),
        (
            &second_host,
            r#"/select,"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\.agent-bus\attachments\second.png""#,
        ),
    ] {
        assert_eq!(
            crate::platform::file_manager::windows_reveal_argument(
                path,
                Some("PebrelTestDistro"),
            ),
            OsString::from(expected)
        );
    }

    click_control(window, "teams-attachment-file-wsl-media-0");
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| panel.image_lightbox.is_some())
    });
    panel.read_with(window, |panel, _| {
        let lightbox = panel.image_lightbox.as_ref().expect("lightbox open");
        assert_eq!(lightbox.index, 0);
        assert_eq!(lightbox.paths, vec![first_host.clone(), second_host.clone()]);
        assert_eq!(lightbox.wsl_distro.as_deref(), Some("PebrelTestDistro"));
        assert_eq!(
            crate::platform::file_manager::windows_reveal_argument(
                &lightbox.paths[lightbox.index],
                lightbox.wsl_distro.as_deref(),
            ),
            OsString::from(
                r#"/select,"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\pic.png""#
            )
        );
    });

    click_control(window, "teams-image-lightbox-next");
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| {
            panel.image_lightbox.as_ref().is_some_and(|lightbox| lightbox.index == 1)
        })
    });
    panel.read_with(window, |panel, _| {
        let lightbox = panel.image_lightbox.as_ref().expect("lightbox open");
        assert_eq!(lightbox.paths.get(lightbox.index), Some(&second_host));
        assert_eq!(
            crate::platform::file_manager::windows_reveal_argument(
                &lightbox.paths[lightbox.index],
                lightbox.wsl_distro.as_deref(),
            ),
            OsString::from(
                r#"/select,"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\.agent-bus\attachments\second.png""#
            )
        );
    });
    window.simulate_keystrokes("escape");
    draw(window);
    panel.read_with(window, |panel, _| assert!(panel.image_lightbox.is_none()));
    crate::gpui_shell::workspace::teams_panel::chat_files::clear_thumbnail_cache();
}

#[gpui::test]
fn wsl_unc_draft_attachments_round_trip_through_paste_thumbnails_and_gallery(
    cx: &mut TestAppContext,
) {
    let _cache_guard = super::THUMBNAIL_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::gpui_shell::workspace::teams_panel::chat_files::clear_thumbnail_cache();
    let mut data = media_snapshot();
    let project = data.project.as_mut().unwrap();
    project.root = "/home/me/My Projects".into();
    project.runtime = Some("wsl".into());
    project.wsl_distro = Some("PebrelTestDistro".into());
    let (panel, window) = open_conversation_with(cx, data);
    let first_host =
        PathBuf::from(r"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\pic.png");
    let second_host = PathBuf::from(
        r"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\.agent-bus\attachments\second.png",
    );
    let pasted_alias = PathBuf::from(
        r"\\wsl$\PebrelTestDistro\home\me\My Projects\.agent-bus\attachments\second.png",
    );
    panel.update(window, |panel, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem {
            entries: vec![gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                vec![first_host.clone(), pasted_alias.clone()].into(),
            ))],
        });
        panel.paste_chat_files(cx);
    });
    panel.read_with(window, |panel, _| {
        assert_eq!(
            panel.chat_files,
            vec![
                first_host.to_string_lossy().into_owned(),
                pasted_alias.to_string_lossy().into_owned(),
            ]
        );
    });
    // The test-distro share does not exist, so the background decode settles
    // on the chip fallback without starting any installed distribution.
    wait_media(window, |window| {
        window.debug_bounds("teams-attachment-file-draft-0").is_some()
            && window.debug_bounds("teams-attachment-file-draft-1").is_some()
    });
    let keys = panel.read_with(window, |panel, cx| {
        panel.chat_feed.as_ref().expect("chat feed").read(cx).draft_thumbnails.keys()
    });
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert!(keys.contains(&first_host.to_string_lossy().into_owned()), "{keys:?}");
    assert!(keys.contains(&second_host.to_string_lossy().into_owned()), "{keys:?}");

    click_control(window, "teams-attachment-file-draft-0");
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| panel.image_lightbox.is_some())
    });
    panel.read_with(window, |panel, _| {
        let lightbox = panel.image_lightbox.as_ref().expect("lightbox open");
        assert_eq!(lightbox.index, 0);
        assert_eq!(lightbox.paths, vec![first_host.clone(), second_host.clone()]);
        assert_eq!(lightbox.wsl_distro.as_deref(), Some("PebrelTestDistro"));
        for (path, expected) in [
            (
                &first_host,
                r#"/select,"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\pic.png""#,
            ),
            (&second_host, r#"/select,"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\.agent-bus\attachments\second.png""#),
        ] {
            assert_eq!(
                crate::platform::file_manager::windows_reveal_argument(
                    path,
                    lightbox.wsl_distro.as_deref(),
                ),
                OsString::from(expected)
            );
        }
    });

    click_control(window, "teams-image-lightbox-next");
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| {
            panel.image_lightbox.as_ref().is_some_and(|lightbox| lightbox.index == 1)
        })
    });
    panel.read_with(window, |panel, _| {
        let lightbox = panel.image_lightbox.as_ref().expect("lightbox open");
        assert_eq!(lightbox.paths.get(lightbox.index), Some(&second_host));
        assert_eq!(
            crate::platform::file_manager::windows_reveal_argument(
                &lightbox.paths[lightbox.index],
                lightbox.wsl_distro.as_deref(),
            ),
            OsString::from(
                r#"/select,"\\wsl.localhost\PebrelTestDistro\home\me\My Projects\.agent-bus\attachments\second.png""#
            )
        );
    });
    window.simulate_keystrokes("escape");
    draw(window);
    panel.read_with(window, |panel, _| assert!(panel.image_lightbox.is_none()));
    crate::gpui_shell::workspace::teams_panel::chat_files::clear_thumbnail_cache();
}

fn wait_lightbox_ready(panel: &Entity<TeamsPanel>, window: &mut VisualTestContext) {
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| {
            matches!(
                panel.image_lightbox.as_ref().map(|lightbox| &lightbox.load),
                Some(LightboxLoad::Ready { .. })
            )
        })
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        draw(window);
        if panel.read_with(window, |panel, _| {
            panel.image_lightbox.as_ref().is_some_and(|lightbox| lightbox.media_size.is_some())
        }) {
            return;
        }
        window.update(|window, cx| {
            let _ = window.simulate_next_frame(cx);
        });
        assert!(Instant::now() < deadline, "lightbox never measured its media bounds");
    }
}

#[gpui::test]
fn image_lightbox_fits_container_zooms_pans_and_resets_when_switching(cx: &mut TestAppContext) {
    let _cache_guard = super::THUMBNAIL_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::gpui_shell::workspace::teams_panel::chat_files::clear_thumbnail_cache();
    let root = tempfile::tempdir().unwrap();
    let wide = root.path().join("wide.png");
    let small = root.path().join("small.png");
    image::RgbImage::from_pixel(1600, 800, image::Rgb([40, 120, 210])).save(&wide).unwrap();
    image::RgbImage::from_pixel(160, 100, image::Rgb([200, 80, 40])).save(&small).unwrap();
    let mut data = media_snapshot();
    data.project.as_mut().unwrap().root = root.path().to_string_lossy().into_owned();
    data.project.as_mut().unwrap().wsl_distro = Some("Ubuntu".into());
    let mut message = msg("media-zoom", "dev", "human", "images", 1);
    message.attachments = vec!["wide.png".into(), "small.png".into()];
    data.recent_messages = vec![message];
    let (panel, window) = open_conversation_with(cx, data);
    wait_media(window, |window| {
        window.debug_bounds("teams-attachment-thumbnail-media-zoom-0").is_some()
    });

    click_control(window, "teams-attachment-thumbnail-media-zoom-0");
    wait_lightbox_ready(&panel, window);
    let (media_w, media_h, fit) = panel.read_with(window, |panel, _| {
        let lightbox = panel.image_lightbox.as_ref().expect("lightbox open");
        assert_eq!(lightbox.paths.get(lightbox.index), Some(&wide));
        assert_eq!(lightbox.zoom, 1.0);
        assert_eq!(lightbox.pan, (0.0, 0.0));
        assert_eq!(lightbox.wsl_distro.as_deref(), Some("Ubuntu"));
        let (max_w, max_h) = lightbox.media_size.expect("media bounds measured");
        (max_w, max_h, (max_w / 1600.0).min(max_h / 800.0).min(1.0).max(0.05))
    });
    assert!(fit < 1.0, "wide image must fit rather than enlarge: {fit}");
    let bounds = window.debug_bounds("teams-image-lightbox-image").expect("image");
    assert!((f32::from(bounds.size.width) - 1600.0 * fit).abs() <= 2.0, "{bounds:?} fit {fit}");
    assert!((f32::from(bounds.size.height) - 800.0 * fit).abs() <= 2.0, "{bounds:?} fit {fit}");
    assert!(f32::from(bounds.size.width) <= media_w + 1.0, "{bounds:?} media {media_w}");
    assert!(f32::from(bounds.size.height) <= media_h + 1.0, "{bounds:?} media {media_h}");

    // Clicking the picture itself never closes the backdrop.
    window.simulate_click(bounds.center(), Modifiers::default());
    draw(window);
    panel.read_with(window, |panel, _| assert!(panel.image_lightbox.is_some()));

    // Double click toggles from fit to absolute 100% and back to fit.
    let center = window.debug_bounds("teams-image-lightbox-image").unwrap().center();
    window.simulate_event(gpui::MouseDownEvent {
        position: center,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    window.simulate_event(gpui::MouseUpEvent {
        position: center,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        let zoom = panel.image_lightbox.as_ref().unwrap().zoom;
        assert!((zoom - 1.0 / fit).abs() <= 0.01, "double click must reach 100%: {zoom}");
    });
    let absolute = window.debug_bounds("teams-image-lightbox-image").unwrap();
    assert!((f32::from(absolute.size.width) - 1600.0).abs() <= 2.0, "{absolute:?}");
    assert!(f32::from(absolute.size.width) > media_w + 1.0);

    // Dragging a picture larger than the container pans and clamps to the edges.
    let drag_from = absolute.center();
    window.simulate_mouse_down(drag_from, MouseButton::Left, Modifiers::default());
    window.simulate_mouse_move(
        drag_from + point(px(80.), px(0.)),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    draw(window);
    let panned = panel.read_with(window, |panel, _| panel.image_lightbox.as_ref().unwrap().pan);
    assert!(panned.0 > 0.0, "drag must pan a 100% image: {panned:?}");
    window.simulate_mouse_move(
        drag_from + point(px(450.), px(0.)),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    draw(window);
    let clamped = panel.read_with(window, |panel, _| panel.image_lightbox.as_ref().unwrap().pan);
    let max_x = ((1600.0 - media_w) / 2.0).max(0.0);
    assert!((clamped.0 - max_x).abs() <= 1.0, "pan {} must clamp to {max_x}", clamped.0);
    window.simulate_mouse_up(
        drag_from + point(px(450.), px(0.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    draw(window);

    // Switching images keeps the gallery order, resets zoom/pan, and never enlarges a small image.
    click_control(window, "teams-image-lightbox-next");
    wait_lightbox_ready(&panel, window);
    panel.read_with(window, |panel, _| {
        let lightbox = panel.image_lightbox.as_ref().unwrap();
        assert_eq!(lightbox.index, 1);
        assert_eq!(lightbox.paths.get(lightbox.index), Some(&small));
        assert_eq!(lightbox.zoom, 1.0);
        assert_eq!(lightbox.pan, (0.0, 0.0));
    });
    let small_bounds = window.debug_bounds("teams-image-lightbox-image").expect("small image");
    assert!((f32::from(small_bounds.size.width) - 160.0).abs() <= 2.0, "{small_bounds:?}");
    assert!((f32::from(small_bounds.size.height) - 100.0).abs() <= 2.0, "{small_bounds:?}");
    assert!(window.debug_bounds("teams-image-lightbox-prev").is_some());
    assert!(window.debug_bounds("teams-image-lightbox-next").is_some());

    // Keyboard left and prev/next buttons still walk the same message gallery.
    window.simulate_keystrokes("left");
    wait_lightbox_ready(&panel, window);
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.image_lightbox.as_ref().unwrap().index, 0);
    });
    click_control(window, "teams-image-lightbox-next");
    wait_lightbox_ready(&panel, window);
    click_control(window, "teams-image-lightbox-prev");
    wait_lightbox_ready(&panel, window);
    panel.read_with(window, |panel, _| {
        let lightbox = panel.image_lightbox.as_ref().unwrap();
        assert_eq!(lightbox.index, 0);
        assert_eq!(lightbox.zoom, 1.0);
        assert_eq!(lightbox.pan, (0.0, 0.0));
    });

    // Wheel and toolbar controls scale the fitted image, with a readable percent.
    let image_center = window.debug_bounds("teams-image-lightbox-image").unwrap().center();
    window.simulate_event(gpui::ScrollWheelEvent {
        position: image_center,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(120.))),
        touch_phase: gpui::TouchPhase::Moved,
        modifiers: Modifiers::default(),
    });
    draw(window);
    let wheel_in = panel.read_with(window, |panel, _| panel.image_lightbox.as_ref().unwrap().zoom);
    assert!(wheel_in > 1.0, "wheel up must zoom in: {wheel_in}");
    window.simulate_event(gpui::ScrollWheelEvent {
        position: image_center,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-240.))),
        touch_phase: gpui::TouchPhase::Moved,
        modifiers: Modifiers::default(),
    });
    draw(window);
    let wheel_out = panel.read_with(window, |panel, _| panel.image_lightbox.as_ref().unwrap().zoom);
    assert!(wheel_out < wheel_in, "wheel down must zoom out: {wheel_out}");
    assert!(window.debug_bounds("teams-image-lightbox-zoom").is_some());

    click_control(window, "teams-image-lightbox-zoom-in");
    draw(window);
    let plus = panel.read_with(window, |panel, _| panel.image_lightbox.as_ref().unwrap().zoom);
    assert!(plus > wheel_out, "+ must zoom in: {plus}");
    click_control(window, "teams-image-lightbox-zoom-out");
    draw(window);
    let minus = panel.read_with(window, |panel, _| panel.image_lightbox.as_ref().unwrap().zoom);
    assert!(minus < plus, "- must zoom out: {minus}");

    // Double click from a non-fit zoom returns to fit; backdrop still closes.
    let image_center = window.debug_bounds("teams-image-lightbox-image").unwrap().center();
    window.simulate_event(gpui::MouseDownEvent {
        position: image_center,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    window.simulate_event(gpui::MouseUpEvent {
        position: image_center,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
    });
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!((panel.image_lightbox.as_ref().unwrap().zoom - 1.0).abs() <= 0.001);
    });
    let overlay = window.debug_bounds("teams-image-lightbox").unwrap();
    window.simulate_click(point(overlay.left() + px(6.), overlay.top() + px(6.)), Modifiers::default());
    draw(window);
    panel.read_with(window, |panel, _| assert!(panel.image_lightbox.is_none()));
    crate::gpui_shell::workspace::teams_panel::chat_files::clear_thumbnail_cache();
}

#[gpui::test]
fn bubbles_layer_header_quote_and_body_with_breathing_room_and_jump_to_origin(
    cx: &mut TestAppContext,
) {
    let mut data = media_snapshot();
    let mut messages = vec![msg("origin", "dev", "human", "原始消息内容", 1)];
    for index in 0..40 {
        messages.push(msg(
            &format!("history-{index}"),
            "pm",
            "human",
            &format!("历史消息 {index} {}", "很长的内容，用于撑开滚动区域。".repeat(6)),
            index as u64 + 2,
        ));
    }
    let mut reply = msg("reply", "dev", "human", "回复内容正文", 100);
    reply.reply_to = Some("origin".into());
    messages.push(reply);
    let mut missing = msg("missing-reply", "dev", "human", "找不到原消息", 101);
    missing.reply_to = Some("ghost-origin".into());
    messages.push(missing);
    data.recent_messages = messages;
    let (panel, window) = open_conversation_with(cx, data);

    let reply_bubble = window.debug_bounds("teams-message-reply").expect("reply bubble");
    let quote = window.debug_bounds("teams-message-reply-quote-reply").expect("quote card");
    let body = window.debug_bounds("teams-message-full-reply").expect("body");
    let header_bottom = quote.top();
    assert!(reply_bubble.top() <= header_bottom);
    assert!(quote.bottom() <= body.top(), "quote {quote:?} body {body:?}");
    let gap_after_quote = body.top() - quote.bottom();
    assert!(gap_after_quote >= px(5.), "quote→body gap {gap_after_quote:?}");
    // Header row sits above the quote with a matching 6–8px gap.
    let header = window.debug_bounds("teams-message-header-reply").expect("header row");
    let header_gap = quote.top() - header.bottom();
    assert!(header_gap >= px(5.) && header_gap <= px(9.), "header→quote gap {header_gap:?}");
    assert!(header.bottom() <= quote.top());

    // Clicking the quote jumps to the original message and leaves the tail.
    click_control(window, "teams-message-reply-quote-reply");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert!(!panel.chat_at_tail, "quote jump must leave the tail");
    });
    assert!(window.debug_bounds("teams-message-origin").is_some());

    // A reply whose origin is outside the loaded window is a safe no-op.
    click_control(window, "teams-message-reply-quote-missing-reply");
    draw(window);
}

#[gpui::test]
fn recipient_header_only_shows_real_routing_differences(cx: &mut TestAppContext) {
    let mut data = media_snapshot();
    let mut authored_by_lead = msg("lead-authored", "lead", "human", "由主控发出", 1);
    authored_by_lead.id = "lead-authored".into();
    let mut reply_to_lead = msg("reply-lead", "dev", "lead", "回复主控", 2);
    reply_to_lead.reply_to = Some("lead-authored".into());
    data.recent_messages = vec![
        msg("to-all", "pm", "all", "全员消息", 1),
        msg("to-human", "pm", "human", "给用户", 2),
        msg("to-empty", "pm", "", "空目标", 3),
        msg("to-mentioned", "lead", "pm", "@pm 请处理", 4),
        authored_by_lead,
        reply_to_lead,
        msg("code-only-mention", "lead", "pm", "```\n@pm\n```", 5),
        msg("diff-mention", "pm", "dev", "@pm 请跟进", 6),
        msg("diff-reply", "pm", "dev", "回复主控但发给研发", 7),
    ];
    data.recent_messages[8].reply_to = Some("lead-authored".into());
    let (panel, window) = open_conversation_with(cx, data);

    assert!(window.debug_bounds("teams-message-target-to-all").is_none());
    assert!(window.debug_bounds("teams-message-target-to-human").is_none());
    assert!(window.debug_bounds("teams-message-target-to-empty").is_none());
    assert!(window.debug_bounds("teams-message-target-to-mentioned").is_none());
    assert!(window.debug_bounds("teams-message-target-reply-lead").is_none());
    // Code-block @pm is not an effective display mention → real routing difference stays visible.
    assert!(window.debug_bounds("teams-message-target-code-only-mention").is_some());
    assert!(window.debug_bounds("teams-message-target-avatar-code-only-mention").is_some());
    // Body @pm does not hide a different recipient.
    assert!(window.debug_bounds("teams-message-target-diff-mention").is_some());
    // Replying to lead while sending to dev keeps the recipient pill.
    assert!(window.debug_bounds("teams-message-target-diff-reply").is_some());

    click_control(window, "teams-message-target-diff-mention");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-editor").is_some());
    assert!(window.debug_bounds("teams-member-output").is_some());
    assert!(window.debug_bounds("teams-detail-member").is_none());
    click_control(window, "teams-member-output");
    draw(window);
    panel.read_with(window, |panel, _| {
        assert_eq!(
            panel.chat_detail.top(),
            Some(&chat_details::ChatDetailView::Member("dev".into()))
        );
    });
}

type ProbeResponder = Arc<dyn Fn(&str, &str, &str) -> (u16, String) + Send + Sync>;

fn start_probe(
    responder: ProbeResponder,
) -> (HubEndpoint, Arc<Mutex<Vec<(String, String, String)>>>, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("probe listener");
    listener.set_nonblocking(true).unwrap();
    let endpoint = HubEndpoint { url: format!("http://{}", listener.local_addr().unwrap()) };
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let running = stop.clone();
    std::thread::spawn(move || {
        while !running.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        continue;
                    }
                    let mut len = 0usize;
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).unwrap_or(0) == 0 {
                            break;
                        }
                        if header.trim().is_empty() {
                            break;
                        }
                        if let Some(value) =
                            header.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            len = value.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = vec![0u8; len];
                    if len > 0 {
                        let _ = reader.read_exact(&mut body);
                    }
                    let body = String::from_utf8_lossy(&body).into_owned();
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    let method = parts.first().copied().unwrap_or("");
                    let path = parts.get(1).copied().unwrap_or("");
                    recorded.lock().unwrap().push((method.to_owned(), path.to_owned(), body.clone()));
                    let (status, response) = responder(method, path, &body);
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        response.len(),
                        response
                    );
                },
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                },
                Err(_) => break,
            }
        }
    });
    (endpoint, requests, stop)
}

fn stream_page(member: &str, can_compact: bool) -> String {
    serde_json::json!({
        "ok": true,
        "member_id": member,
        "seq": 1,
        "last_input_tokens": 28000,
        "context_limit_tokens": 128000,
        "can_compact": can_compact,
        "events": [],
    })
    .to_string()
}

fn stream_member(can_compact: bool) -> Member {
    Member {
        id: "m1".into(),
        role: "builder".into(),
        state: "idle".into(),
        channel: Some("acp".into()),
        pane_id: None,
        can_compact,
        ..Member::default()
    }
}

#[gpui::test]
fn compact_button_tracks_can_compact_runs_explicit_compact_and_keeps_context(cx: &mut TestAppContext) {
    let can_compact = Arc::new(AtomicBool::new(false));
    let page_flag = can_compact.clone();
    let compact_response = Arc::new(Mutex::new((
        200u16,
        r#"{"ok":true,"member_id":"m1","action":"compact","context_id":"c1"}"#.to_owned(),
    )));
    let compact_reply = compact_response.clone();
    let release = Arc::new(AtomicBool::new(false));
    let gate = release.clone();
    let (endpoint, requests, stop) = start_probe(Arc::new(move |method, path, body| {
        if path.contains("/stream") {
            return (200, stream_page("m1", page_flag.load(Ordering::SeqCst)));
        }
        if method == "POST" && path.contains("/reset-session") && body.contains("compact") {
            while !gate.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            let (status, body) = compact_reply.lock().unwrap().clone();
            return (status, body);
        }
        (200, "{}".to_owned())
    }));
    let (panel, window) = open(cx);
    let mut team = snapshot();
    team.members = vec![stream_member(true)];
    let fetch_endpoint = endpoint.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = Arc::new(move |_| TeamsFetchResult {
            endpoint: Some(fetch_endpoint.clone()),
            online: true,
            snapshot: Ok(team.clone()),
            matches: Vec::new(),
        });
        panel.endpoint = Some(endpoint.clone());
        panel.online = true;
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-agent-stream-m1");
    wait_media(window, |window| window.debug_bounds("teams-agent-transcript").is_some());
    // StreamPage.can_compact == Some(false) overrides the stale Member.can_compact.
    assert!(window.debug_bounds("teams-agent-compact").is_none());
    assert!(window.debug_bounds("teams-agent-reset").is_some());

    // Empty-event poll flipping can_compact to true must re-render immediately.
    can_compact.store(true, Ordering::SeqCst);
    wait_media(window, |window| window.debug_bounds("teams-agent-compact").is_some());

    // Triggering compact sends {"mode":"compact"}; while in flight it is busy
    // and repeated triggers are ignored.
    panel.update_in(window, |panel, window, cx| {
        panel.control_agent_stream("compact", window, cx);
        assert_eq!(
            panel.current_agent_stream().and_then(|stream| stream.busy_action()),
            Some("compact")
        );
        panel.control_agent_stream("compact", window, cx);
    });
    release.store(true, Ordering::SeqCst);
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| {
            panel.current_agent_stream().is_some_and(|stream| stream.compact_done())
        })
    });
    assert_eq!(
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(method, path, _)| method == "POST" && path.contains("/members/m1/reset-session"))
            .count(),
        1,
        "repeated compact trigger must not send a second request"
    );
    assert!(requests.lock().unwrap().iter().any(|(method, path, body)| {
        method == "POST" && path.contains("/members/m1/reset-session") && body.contains("\"mode\":\"compact\"")
    }));
    assert!(window.debug_bounds("teams-agent-compact-done").is_some());
    panel.read_with(window, |panel, _| {
        let stream = panel.current_agent_stream().unwrap();
        assert_eq!(stream.tokens(), Some(28000));
        assert_eq!(stream.resets(), 0);
    });

    // Running members disable both compact and reset.
    panel.update(window, |panel, cx| {
        panel.data.members[0].state = "running".into();
        cx.notify();
    });
    draw(window);
    let before = requests.lock().unwrap().len();
    click_control(window, "teams-agent-compact");
    draw(window);
    click_control(window, "teams-agent-reset");
    draw(window);
    assert_eq!(requests.lock().unwrap().len(), before);

    // Error mapping for 409 member_busy and compact_unavailable.
    panel.update(window, |panel, cx| {
        panel.data.members[0].state = "idle".into();
        cx.notify();
    });
    draw(window);
    for (status, error, expected) in [
        (409u16, "member_busy", "成员忙碌，请稍后压缩"),
        (409, "compact_unavailable", "当前会话不支持压缩"),
    ] {
        *compact_response.lock().unwrap() = (status, serde_json::json!({"ok": false, "error": error}).to_string());
        click_control(window, "teams-agent-compact");
        wait_media(window, |window| {
            panel.read_with(window, |panel, _| {
                panel.current_agent_stream().and_then(|stream| stream.send_error()) == Some(expected)
            })
        });
    }
    stop.store(true, Ordering::SeqCst);
}

#[gpui::test]
fn narrow_drawer_wraps_context_badge_compact_and_reset_without_clipping(cx: &mut TestAppContext) {
    let (endpoint, _requests, stop) = start_probe(Arc::new(|_, path, _| {
        if path.contains("/stream") {
            (200, stream_page("m1", true))
        } else {
            (200, "{}".to_owned())
        }
    }));
    let (panel, window) = open(cx);
    let mut team = snapshot();
    team.members = vec![stream_member(true)];
    let fetch_endpoint = endpoint.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = Arc::new(move |_| TeamsFetchResult {
            endpoint: Some(fetch_endpoint.clone()),
            online: true,
            snapshot: Ok(team.clone()),
            matches: Vec::new(),
        });
        panel.endpoint = Some(endpoint.clone());
        panel.online = true;
        panel.set_active(true, None, cx);
    });
    draw(window);
    click_control(window, "teams-agent-stream-m1");
    wait_media(window, |window| window.debug_bounds("teams-agent-compact").is_some());
    window.simulate_resize(size(px(360.), px(900.)));
    draw(window);
    let compact = window.debug_bounds("teams-agent-compact").unwrap();
    let reset = window.debug_bounds("teams-agent-reset").unwrap();
    let transcript = window.debug_bounds("teams-agent-transcript").unwrap();
    assert!(compact.left() >= transcript.left() - px(1.));
    assert!(compact.right() <= transcript.right() + px(1.));
    assert!(reset.left() >= transcript.left() - px(1.));
    assert!(reset.right() <= transcript.right() + px(1.));
    let overlap_x = compact.right().min(reset.right()) - compact.left().max(reset.left());
    let overlap_y = compact.bottom().min(reset.bottom()) - compact.top().max(reset.top());
    assert!(overlap_x <= px(1.) || overlap_y <= px(1.), "compact {compact:?} reset {reset:?} overlap");
    stop.store(true, Ordering::SeqCst);
}

#[gpui::test]
fn member_editor_context_limit_uses_immediate_patch_without_touching_agent_config(
    cx: &mut TestAppContext,
) {
    let state: Arc<Mutex<TeamsSnapshot>> = Arc::new(Mutex::new({
        let mut data = media_snapshot();
        data.members.push(Member {
            id: "approver".into(),
            role: "审批".into(),
            state: "idle".into(),
            is_approver: true,
            cli: "claude".into(),
            ..Default::default()
        });
        data.members[0].state = "running".into(); // pm
        data.members[2].state = "running".into(); // lead
        data.members[2].cli = "pi".into();
        data.members[2].configured_context_limit_tokens = Some(300_000);
        data
    }));
    let probe_state = state.clone();
    let (endpoint, requests, stop) = start_probe(Arc::new(move |method, path, body| {
        if method == "PATCH" && (path.ends_with("/members/lead") || path.ends_with("/members/dev") || path.ends_with("/members/pm")) {
            let limit: Option<u64> = serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|value| value.get("context_limit_tokens").cloned())
                .and_then(|value| value.as_u64());
            let id = path.rsplit('/').next().unwrap_or_default();
            if let Some(member) = probe_state.lock().unwrap().members.iter_mut().find(|m| m.id == id) {
                member.configured_context_limit_tokens = limit;
                member.context_limit_tokens = Some(limit.unwrap_or(1_000_000));
            }
            return (
                200,
                serde_json::json!({
                    "ok": true,
                    "restarted": false,
                    "member": {
                        "id": id,
                        "configured_context_limit_tokens": limit,
                        "context_limit_tokens": limit.unwrap_or(1_000_000),
                    }
                })
                .to_string(),
            );
        }
        if method == "POST" && path.contains("/members/lead/next-start-agent") {
            return (
                200,
                r#"{"current_live":{"cli":"pi","model":"openai/gpt-6.2-sol"},"pending_next_start":{"cli":"claude","model":"default"}}"#
                    .to_owned(),
            );
        }
        (200, "{}".to_owned())
    }));
    let (panel, window) = open(cx);
    let fetch_state = state.clone();
    let fetch_endpoint = endpoint.clone();
    panel.update(window, |panel, cx| {
        panel.fetch = Arc::new(move |_| TeamsFetchResult {
            endpoint: Some(fetch_endpoint.clone()),
            online: true,
            snapshot: Ok(fetch_state.lock().unwrap().clone()),
            matches: Vec::new(),
        });
        panel.endpoint = Some(endpoint.clone());
        panel.online = true;
        panel.set_active(true, None, cx);
    });
    draw(window);

    // Running lead: context limit is immediately editable even though agent edits are staged.
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("lead", window, cx));
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-context-limit").is_some());
    // A hand-written 300K value is echoed verbatim (not silently rewritten to
    // default): the picker's display label helper yields 300K for this value,
    // and applying without changes must not submit a null/default PATCH.
    assert_eq!(
        crate::gpui_shell::workspace::teams_panel::member_editor::context_limit_label(Some(300_000)),
        "300K"
    );
    let apply_before_edit = window.debug_bounds("teams-member-agent-apply").expect("apply");
    window.simulate_click(apply_before_edit.center(), Modifiers::default());
    draw(window);
    assert!(
        !requests.lock().unwrap().iter().any(|(method, path, _)| method == "PATCH"
            && path.ends_with("/members/lead")),
        "unchanged 300K limit must not be rewritten or submitted"
    );
    panel.read_with(window, |panel, _| {
        let lead = panel.data.members.iter().find(|m| m.id == "lead").unwrap();
        assert_eq!(lead.configured_context_limit_tokens, Some(300_000));
    });
    click_control(window, "teams-member-agent-context-limit");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-context-limit-option-default").is_some());
    assert!(window.debug_bounds("teams-member-agent-context-limit-option-512000").is_some());
    window.update(|_, cx| assert_eq!(cx.theme().popover.a, 1.0));
    click_control(window, "teams-member-agent-context-limit-option-512000");
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-context-limit").is_some());
    // No agent change: apply button is enabled and labelled for immediate apply.
    let apply = window.debug_bounds("teams-member-agent-apply").expect("apply");
    window.simulate_click(apply.center(), Modifiers::default());
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| {
            panel.member_editor_feedback.as_ref().is_some_and(|feedback| feedback.success)
        })
    });
    panel.read_with(window, |panel, _| {
        let lead = panel.data.members.iter().find(|m| m.id == "lead").unwrap();
        assert_eq!(lead.configured_context_limit_tokens, Some(512_000));
        assert_eq!(lead.context_limit_tokens, Some(512_000));
        assert_eq!(lead.state, "running");
        let feedback = panel.member_editor_feedback.as_ref().unwrap();
        assert!(feedback.message.contains("512K"), "{}", feedback.message);
    });
    let requests_snapshot = requests.lock().unwrap().clone();
    assert!(requests_snapshot.iter().any(|(method, path, body)| {
        method == "PATCH" && path.ends_with("/members/lead") && body.contains("\"context_limit_tokens\":512000")
    }));
    assert!(!requests_snapshot.iter().any(|(_, path, _)| path.contains("next-start-agent")));

    // Clearing back to the model default sends null.
    click_control(window, "teams-member-agent-context-limit");
    draw(window);
    click_control(window, "teams-member-agent-context-limit-option-default");
    draw(window);
    let apply = window.debug_bounds("teams-member-agent-apply").unwrap();
    window.simulate_click(apply.center(), Modifiers::default());
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| {
            panel
                .data
                .members
                .iter()
                .find(|m| m.id == "lead")
                .is_some_and(|m| m.configured_context_limit_tokens.is_none())
        })
    });
    assert!(requests.lock().unwrap().iter().any(|(method, path, body)| {
        method == "PATCH" && path.ends_with("/members/lead") && body.contains("\"context_limit_tokens\":null")
    }));
    window.update(|window, cx| window.close_dialog(cx));
    draw(window);

    // Regular running member: limit-only patch does not trigger the CLI/model seam.
    let switches = Arc::new(Mutex::new(Vec::new()));
    let sink = switches.clone();
    let original_switch = panel.read_with(window, |panel, _| panel.update_member_fn.clone());
    let update_member = original_switch.clone();
    panel.update(window, |panel, _| {
        panel.update_member_fn = Arc::new(move |endpoint, project, member, update| {
            if let Some(agent) = &update.agent {
                sink.lock().unwrap().push(agent.cli.clone());
            }
            update_member(endpoint, project, member, update)
        });
    });
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("pm", window, cx));
    draw(window);
    click_control(window, "teams-member-agent-context-limit");
    draw(window);
    click_control(window, "teams-member-agent-context-limit-option-256000");
    draw(window);
    let apply = window.debug_bounds("teams-member-agent-apply").unwrap();
    window.simulate_click(apply.center(), Modifiers::default());
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| {
            panel
                .data
                .members
                .iter()
                .find(|m| m.id == "pm")
                .is_some_and(|m| m.configured_context_limit_tokens == Some(256_000))
        })
    });
    assert!(switches.lock().unwrap().is_empty());
    window.update(|window, cx| window.close_dialog(cx));
    draw(window);
    // Clearing a regular running member back to the model default sends null.
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("pm", window, cx));
    draw(window);
    click_control(window, "teams-member-agent-context-limit");
    draw(window);
    click_control(window, "teams-member-agent-context-limit-option-default");
    draw(window);
    let apply = window.debug_bounds("teams-member-agent-apply").unwrap();
    window.simulate_click(apply.center(), Modifiers::default());
    wait_media(window, |window| {
        panel.read_with(window, |panel, _| {
            panel
                .data
                .members
                .iter()
                .find(|m| m.id == "pm")
                .is_some_and(|m| m.configured_context_limit_tokens.is_none())
        })
    });
    assert!(requests.lock().unwrap().iter().any(|(method, path, body)| {
        method == "PATCH" && path.ends_with("/members/pm") && body.contains("\"context_limit_tokens\":null")
    }));
    assert!(switches.lock().unwrap().is_empty());
    panel.update(window, |panel, _| panel.update_member_fn = original_switch);
    window.update(|window, cx| window.close_dialog(cx));
    draw(window);

    // Agent-only edit keeps the existing staged path for lead (next-start-agent, no PATCH limit).
    let patch_before = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(method, path, _)| method == "PATCH" && path.ends_with("/members/lead"))
        .count();
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("lead", window, cx));
    draw(window);
    click_control(window, "teams-member-agent-cli");
    draw(window);
    click_control(window, "teams-member-agent-cli-option-claude");
    draw(window);
    let apply = window.debug_bounds("teams-member-agent-apply").unwrap();
    window.simulate_click(apply.center(), Modifiers::default());
    wait_media(window, |window| {
        requests.lock().unwrap().iter().any(|(method, path, _)| {
            method == "POST" && path.contains("/members/lead/next-start-agent")
        })
    });
    let patch_after = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(method, path, _)| method == "PATCH" && path.ends_with("/members/lead"))
        .count();
    assert_eq!(patch_before, patch_after);
    window.update(|window, cx| window.close_dialog(cx));
    draw(window);

    // Approver editor stays on the approver model dialog and hides the limit field.
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("approver", window, cx));
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-context-limit").is_none());
    window.update(|window, cx| window.close_dialog(cx));
    draw(window);

    // Custom non-preset value is preserved (300K) instead of being rewritten.
    panel.update_in(window, |panel, window, cx| panel.open_member_agent_editor("lead", window, cx));
    draw(window);
    assert!(window.debug_bounds("teams-member-agent-context-limit").is_some());
    stop.store(true, Ordering::SeqCst);
}
