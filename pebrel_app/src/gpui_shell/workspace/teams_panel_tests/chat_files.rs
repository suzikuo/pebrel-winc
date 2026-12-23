//! Hosted chat attachments: draft removal, cross-project isolation, send
//! ownership transfer, draft lease lifecycle, RenderImage asset-cache bypass,
//! and legacy path compatibility through the real TeamsPanel lifecycle.

use super::*;
use crate::teams::ThreadInfo;

fn png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(width, height, image::Rgba(rgba));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

fn project_snapshot(id: &str, root: &str) -> TeamsSnapshot {
    let mut data = snapshot();
    data.approvals.clear();
    data.project = Some(project(id, root));
    data.recent_messages.clear();
    data
}

#[gpui::test]
fn draft_removal_deletes_unsent_hosted_paste_and_keeps_shared_or_legacy_files(
    cx: &mut TestAppContext,
) {
    super::super::chat_files::clear_unsent_attachments();
    super::super::chat_files::clear_draft_leases();
    let (panel, window) = open(cx);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().into_owned();
    let unsent =
        super::super::chat_files::host_pasted_image(dir.path(), &png(8, 8, [255, 0, 0, 255])).unwrap();
    let shared =
        super::super::chat_files::host_pasted_image(dir.path(), &png(8, 8, [0, 255, 0, 255])).unwrap();
    let unsent_path = dir.path().join(&unsent);
    let shared_path = dir.path().join(&shared);
    let legacy = dir.path().join("pebrel-chat-legacy.png");
    std::fs::write(&legacy, b"legacy temp").unwrap();

    panel.update(window, |panel, _| {
        panel.data = project_snapshot("proj", &root);
        panel.chat_files = vec![unsent.clone(), shared.clone(), legacy.to_string_lossy().into_owned()];
        // Another channel's stashed draft in the SAME project still references the shared paste.
        panel.drafts.insert(
            ("proj".into(), "ops".into()),
            super::super::chat_follow::SavedDraft { files: vec![shared.clone()], ..Default::default() },
        );
    });

    panel.update(window, |panel, cx| panel.remove_draft_file(&unsent, cx));
    assert!(!unsent_path.exists(), "unsent hosted paste is deleted immediately");
    panel.update(window, |panel, cx| panel.remove_draft_file(&shared, cx));
    assert!(shared_path.exists(), "a paste still held by another draft in the same project is kept");
    let shared_name = shared_path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        super::super::chat_files::draft_ref_names(dir.path()).contains(&shared_name),
        "stashed draft in the same project keeps the GC lease alive"
    );
    panel.update(window, |panel, cx| panel.remove_draft_file(&legacy.to_string_lossy(), cx));
    assert!(legacy.exists(), "legacy Temp paths are never deleted from the draft");
    panel.update(window, |panel, _| assert!(panel.chat_files.is_empty()));
    super::super::chat_files::clear_draft_leases();
    super::super::chat_files::clear_unsent_attachments();
}

#[gpui::test]
fn other_project_draft_with_same_relative_path_does_not_block_cleanup(cx: &mut TestAppContext) {
    super::super::chat_files::clear_unsent_attachments();
    super::super::chat_files::clear_draft_leases();
    let (panel, window) = open(cx);
    let proj_a_dir = tempfile::tempdir().unwrap();
    let proj_b_dir = tempfile::tempdir().unwrap();
    let bytes = png(10, 10, [12, 34, 56, 255]);
    // Content-addressed relative paths are identical across both projects.
    let rel_a = super::super::chat_files::host_pasted_image(proj_a_dir.path(), &bytes).unwrap();
    let rel_b = super::super::chat_files::host_pasted_image(proj_b_dir.path(), &bytes).unwrap();
    assert_eq!(rel_a, rel_b);
    let file_a = proj_a_dir.path().join(&rel_a);
    let file_b = proj_b_dir.path().join(&rel_b);

    panel.update(window, |panel, _| {
        let mut data = project_snapshot("proj-b", &proj_b_dir.path().to_string_lossy());
        data.all_projects = vec![
            project("proj-a", &proj_a_dir.path().to_string_lossy()),
            project("proj-b", &proj_b_dir.path().to_string_lossy()),
        ];
        panel.data = data;
        panel.chat_files = vec![rel_b.clone()];
        // Project A holds the same relative path in its stashed draft.
        panel.drafts.insert(
            ("proj-a".into(), "general".into()),
            super::super::chat_follow::SavedDraft { files: vec![rel_a.clone()], ..Default::default() },
        );
    });

    panel.update(window, |panel, cx| panel.remove_draft_file(&rel_b, cx));
    assert!(!file_b.exists(), "project B's unsent file must be deleted despite project A's draft");
    assert!(
        super::super::chat_files::draft_ref_names(proj_b_dir.path()).is_empty(),
        "project B's draft lease must be cleared"
    );
    assert!(file_a.exists(), "project A's hosted file must remain untouched");
    let name_a = file_a.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        super::super::chat_files::draft_ref_names(proj_a_dir.path()).contains(&name_a),
        "project A's draft lease must stay protected"
    );
    super::super::chat_files::clear_draft_leases();
    super::super::chat_files::clear_unsent_attachments();
}

#[gpui::test]
fn send_success_transfers_hosted_attachment_ownership_to_the_message(cx: &mut TestAppContext) {
    super::super::chat_files::clear_unsent_attachments();
    super::super::chat_files::clear_draft_leases();
    let (panel, window) = open(cx);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().into_owned();
    let relative =
        super::super::chat_files::host_pasted_image(dir.path(), &png(12, 12, [0, 0, 255, 255])).unwrap();
    let hosted = dir.path().join(&relative);
    assert!(hosted.exists());

    window.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.data = project_snapshot("proj", &root);
            panel.online = true;
            panel.enter_team_chat();
            panel.pending_draft_restore = Some("看这张图".into());
            panel.ensure_chat_input(window, cx);
            panel.chat_files = vec![relative.clone()];
            panel.sync_draft_refs(cx);
            let expected = relative.clone();
            panel.send_thread_message_fn = Arc::new(move |project, thread, _body, _reply, files, _| {
                assert_eq!((project, thread), ("proj", "general"));
                assert_eq!(files, [expected.clone()]);
                Ok(None)
            });
            panel.send_chat(window, cx);
        });
    });
    window.run_until_parked();
    panel.update(window, |panel, _| {
        assert!(!panel.chat_sending);
        assert!(panel.chat_files.is_empty(), "draft cleared after send");
    });
    assert!(
        super::super::chat_files::draft_ref_names(dir.path()).is_empty(),
        "draft lease is released once sent (message reference takes over)"
    );
    // A later removal or a restored "继续编辑" draft must not delete the file:
    // ownership already moved to the stored message.
    panel.update(window, |panel, cx| panel.remove_draft_file(&relative, cx));
    assert!(hosted.exists(), "sent attachment survives later draft removal");
    super::super::chat_files::clear_draft_leases();
    super::super::chat_files::clear_unsent_attachments();
}

#[gpui::test]
fn send_failure_keeps_ownership_so_removing_the_draft_cleans_the_paste(cx: &mut TestAppContext) {
    super::super::chat_files::clear_unsent_attachments();
    super::super::chat_files::clear_draft_leases();
    let (panel, window) = open(cx);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().into_owned();
    let relative =
        super::super::chat_files::host_pasted_image(dir.path(), &png(10, 10, [9, 9, 0, 255])).unwrap();
    let hosted = dir.path().join(&relative);

    window.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.data = project_snapshot("proj", &root);
            panel.online = true;
            panel.enter_team_chat();
            panel.pending_draft_restore = Some("会失败".into());
            panel.ensure_chat_input(window, cx);
            panel.chat_files = vec![relative.clone()];
            panel.sync_draft_refs(cx);
            panel.send_thread_message_fn = Arc::new(|_, _, _, _, _, _| Err("send rejected".into()));
            panel.send_chat(window, cx);
        });
    });
    window.run_until_parked();
    panel.update(window, |panel, cx| {
        assert!(!panel.chat_sending);
        assert_eq!(panel.chat_files, [relative.clone()], "failed send keeps the draft");
        panel.remove_draft_file(&relative, cx);
    });
    assert!(!hosted.exists(), "unsent paste is cleaned once removed from the draft");
    assert!(super::super::chat_files::draft_ref_names(dir.path()).is_empty());
    super::super::chat_files::clear_draft_leases();
    super::super::chat_files::clear_unsent_attachments();
}

#[gpui::test]
fn removing_a_draft_attachment_restores_deferred_terminal_follow(cx: &mut TestAppContext) {
    let (panel, window) = open(cx);
    panel.update(window, |panel, _| {
        panel.data = project_snapshot("proj", "/work/orch");
        panel.chat_files.push("report.md".into());
    });
    panel.update(window, |panel, cx| {
        panel.resume_terminal_follow(cx);
        assert!(panel.follow_deferred);
        panel.remove_draft_file("report.md", cx);
        assert!(!panel.follow_deferred, "emptying the draft releases the deferred follow");
    });
}

#[gpui::test]
fn switching_channels_restores_the_hosted_draft_and_removal_still_cleans_it(cx: &mut TestAppContext) {
    super::super::chat_files::clear_unsent_attachments();
    super::super::chat_files::clear_draft_leases();
    let (panel, window) = open(cx);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().into_owned();
    let relative =
        super::super::chat_files::host_pasted_image(dir.path(), &png(6, 6, [1, 2, 3, 255])).unwrap();
    let hosted = dir.path().join(&relative);
    let name = hosted.file_name().unwrap().to_string_lossy().into_owned();
    panel.update(window, |panel, cx| {
        let mut data = project_snapshot("proj", &root);
        data.threads = vec![
            ThreadInfo {
                id: "general".into(),
                title: "general".into(),
                kind: "team".into(),
                ..Default::default()
            },
            ThreadInfo {
                id: "ops".into(),
                title: "运维".into(),
                kind: "team".into(),
                ..Default::default()
            },
        ];
        panel.data = data;
        panel.chat_files = vec![relative.clone()];
        // Leaving "general" stashes its draft; "ops" starts empty.
        panel.stash_current_draft(cx);
        panel.selected_thread_id = "ops".into();
        panel.load_current_draft();
        panel.sync_draft_refs(cx);
        assert!(panel.chat_files.is_empty());
        assert!(
            super::super::chat_files::draft_ref_names(dir.path()).contains(&name),
            "stashed channel draft keeps its GC lease while user is on another channel"
        );
        // Returning restores the hosted attachment into the live composer.
        panel.stash_current_draft(cx);
        panel.selected_thread_id = "general".into();
        panel.load_current_draft();
        panel.sync_draft_refs(cx);
        assert_eq!(panel.chat_files, [relative.clone()]);
        assert!(!panel.drafts.contains_key(&("proj".to_owned(), "general".to_owned())));
        panel.remove_draft_file(&relative, cx);
    });
    assert!(!hosted.exists(), "restored draft paste is still owned by the unsent draft");
    assert!(super::super::chat_files::draft_ref_names(dir.path()).is_empty());
    super::super::chat_files::clear_draft_leases();
    super::super::chat_files::clear_unsent_attachments();
}

#[gpui::test]
fn thumbnail_render_image_bypasses_gpui_unbounded_asset_cache(cx: &mut TestAppContext) {
    super::super::chat_files::clear_thumbnail_cache();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.png");
    std::fs::write(&path, png(32, 16, [40, 80, 120, 255])).unwrap();
    let thumb = super::super::chat_files::load_thumbnail(&path).unwrap();
    let source = gpui::ImageSource::from(thumb.image.clone());
    cx.update(|cx| {
        assert!(
            !source.is_asset_cached(cx),
            "RenderImage thumbnails must never enter GPUI's unbounded app asset cache"
        );
    });
    super::super::chat_files::clear_thumbnail_cache();
}

#[gpui::test]
fn evicted_rendered_thumbnails_clear_real_window_atlas_entries_under_pressure(
    cx: &mut TestAppContext,
) {
    struct Gallery {
        images: Vec<Arc<gpui::RenderImage>>,
    }
    impl gpui::Render for Gallery {
        fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let mut row = div().flex();
            for image in &self.images {
                row = row.child(gpui::img(image.clone()).w(gpui::px(8.0)).h(gpui::px(8.0)));
            }
            row
        }
    }

    super::super::chat_files::clear_thumbnail_cache();
    let dir = tempfile::tempdir().unwrap();
    let mut owned = Vec::new();
    let mut raw_images = Vec::new();
    // Fill the full 64-entry cache with real decoded thumbnails.
    for index in 0..64_u8 {
        let path = dir.path().join(format!("tile-{index}.png"));
        std::fs::write(&path, png(8, 8, [index, 120, 200, 255])).unwrap();
        let thumb = super::super::chat_files::load_thumbnail(&path).unwrap_or_else(|err| {
            panic!(
                "tile-{index} failed: {err} cache={:?} retired={:?}",
                super::super::chat_files::thumbnail_cache_len(),
                super::super::chat_files::retired_thumbnail_counts()
            )
        });
        raw_images.push(thumb.image.clone());
        owned.push(thumb);
    }

    let window_handle = cx.add_window(|_, _| Gallery { images: raw_images.clone() });
    let root_view = window_handle.root(cx).unwrap();
    let handle = gpui::AnyWindowHandle::from(window_handle);
    handle
        .update(cx, |_, window, cx| {
            let _ = window.draw(cx);
            for image in &raw_images {
                assert!(
                    window.has_image_atlas_entry(image),
                    "rendered thumbnail must enter the window atlas"
                );
            }
        })
        .unwrap();

    // Pressure the cache by loading one more image after all 64 slots are full.
    // The evicted entry moves to `retired` (charged against budget, never
    // dropped) and backpressure rejects the overflow before atlas cleanup.
    let extra_path = dir.path().join("tile-overflow.png");
    std::fs::write(&extra_path, png(8, 8, [250, 20, 20, 255])).unwrap();
    assert!(super::super::chat_files::load_thumbnail(&extra_path).is_err());
    let (retired_before_release, _) = super::super::chat_files::retired_thumbnail_counts();
    assert_eq!(retired_before_release, 1);

    // While the view still holds Arc<Thumbnail>, flush MUST keep the atlas entry,
    // retain the entry in `retired`, AND keep its count/bytes continuously
    // charged in `flushing_*` while executing outside the mutex so concurrent
    // decodes cannot exceed the global budget.
    let hook_saw_flushing = std::cell::Cell::new(false);
    let hook_rejected_overflow = std::cell::Cell::new(false);
    cx.update(|cx| {
        super::super::chat_files::flush_retired_thumbnails_with_hook_for_test(cx, &|| {
            let (flushing_items, flushing_bytes) =
                super::super::chat_files::flushing_thumbnail_counts();
            assert_eq!(flushing_items, 1, "retired item must remain charged during flush");
            assert!(flushing_bytes > 0, "retired bytes must remain charged during flush");
            hook_saw_flushing.set(true);
            hook_rejected_overflow
                .set(super::super::chat_files::load_thumbnail(&extra_path).is_err());
            let (entries_after, _) = super::super::chat_files::thumbnail_cache_len();
            let (retired_after, _) = super::super::chat_files::retired_thumbnail_counts();
            assert_eq!(
                entries_after + retired_after + flushing_items,
                64,
                "concurrent decode during flush must never exceed the 64-item global budget"
            );
        });
    });
    assert!(hook_saw_flushing.get());
    assert!(hook_rejected_overflow.get(), "concurrent decode must stay backpressured during flush");
    assert_eq!(super::super::chat_files::flushing_thumbnail_counts(), (0, 0));
    let (cached_while_pinned, _) = super::super::chat_files::thumbnail_cache_len();
    let (retired_while_pinned, _) = super::super::chat_files::retired_thumbnail_counts();
    assert_eq!(retired_while_pinned, 2, "both pinned evicted thumbnails stay charged in retired");
    assert_eq!(cached_while_pinned + retired_while_pinned, 64);
    handle
        .update(cx, |_, window, _| {
            assert!(window.has_image_atlas_entry(&raw_images[0]));
            assert!(window.has_image_atlas_entry(&raw_images[1]));
        })
        .unwrap();

    // Release all owned Arc<Thumbnail> handles (simulating scrolling away /
    // clearing the gallery) and run the production retirement callback.
    // Note: `raw_images` still holds bare Arc<RenderImage> to query the atlas.
    root_view.update(cx, |view, cx| {
        view.images.clear();
        cx.notify();
    });
    drop(owned);
    cx.update(super::super::chat_files::flush_retired_thumbnails_for_test);
    cx.run_until_parked();

    let (retired_after, retired_bytes_after) = super::super::chat_files::retired_thumbnail_counts();
    assert_eq!((retired_after, retired_bytes_after), (0, 0));
    handle
        .update(cx, |_, window, _| {
            assert!(
                !window.has_image_atlas_entry(&raw_images[0]),
                "production retirement callback must remove evicted thumbnail from window atlas"
            );
            assert!(
                !window.has_image_atlas_entry(&raw_images[1]),
                "production retirement callback must remove second evicted thumbnail from window atlas"
            );
        })
        .unwrap();

    // After cleanup, the previously backpressured overflow image loads cleanly.
    let loaded_extra = super::super::chat_files::load_thumbnail(&extra_path);
    assert!(loaded_extra.is_ok(), "overflow image must succeed after retirement cleanup");
    super::super::chat_files::clear_thumbnail_cache();
}
