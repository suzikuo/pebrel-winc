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
