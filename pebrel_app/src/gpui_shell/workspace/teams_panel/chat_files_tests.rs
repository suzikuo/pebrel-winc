//! Hosted attachment lifecycle, draft lease and bounded thumbnail cache tests.

use super::*;

#[cfg(test)]
mod hosted_attachment_tests {
    use super::*;

    fn encoded(width: u32, height: u32, rgba: [u8; 4], format: image::ImageFormat) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba(rgba));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, format).unwrap();
        bytes.into_inner()
    }

    fn png_bytes(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        encoded(width, height, rgba, image::ImageFormat::Png)
    }

    #[test]
    fn pasted_bmp_is_hosted_as_a_compact_png_under_the_project_bus() {
        clear_draft_leases();
        let project = tempfile::tempdir().unwrap();
        let bmp = encoded(64, 48, [255, 0, 0, 255], image::ImageFormat::Bmp);
        let relative = host_pasted_image(project.path(), &bmp).unwrap();
        assert!(relative.starts_with(".agent-bus/attachments/paste-"), "{relative}");
        assert!(relative.ends_with(".png"), "{relative}");
        let hosted = attachment_path(&relative, project.path(), None).unwrap();
        assert_eq!(
            hosted,
            attachments_dir(project.path()).join(Path::new(&relative).file_name().unwrap())
        );
        let stored = std::fs::read(&hosted).unwrap();
        assert_eq!(&stored[..8], b"\x89PNG\r\n\x1a\n");
        assert!(stored.len() < bmp.len(), "BMP is transcoded to compact PNG");
        let decoded = image::load_from_memory(&stored).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (64, 48));
        let names: Vec<_> = std::fs::read_dir(attachments_dir(project.path()))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with('.'))
            .collect();
        assert_eq!(names.len(), 1, "atomic temp file is gone: {names:?}");
        // Content-addressed: re-pasting identical bytes reuses one hosted file.
        assert_eq!(host_pasted_image(project.path(), &bmp).unwrap(), relative);
        let visible = std::fs::read_dir(attachments_dir(project.path()))
            .unwrap()
            .filter(|entry| {
                !entry.as_ref().unwrap().file_name().to_string_lossy().starts_with('.')
            })
            .count();
        assert_eq!(visible, 1);
        clear_draft_leases();
    }

    #[test]
    fn png_paste_keeps_original_bytes_and_image_attachment_detection_is_by_extension() {
        clear_draft_leases();
        let project = tempfile::tempdir().unwrap();
        let png = png_bytes(16, 8, [0, 255, 0, 255]);
        let relative = host_pasted_image(project.path(), &png).unwrap();
        let hosted = attachment_path(&relative, project.path(), None).unwrap();
        assert_eq!(std::fs::read(&hosted).unwrap(), png);
        assert!(is_image_attachment(&relative));
        assert!(is_image_attachment("C:\\Temp\\old.PNG"));
        assert!(is_image_attachment("%TEMP%/pebrel-chat-1.bmp"));
        assert!(is_image_attachment(".agent-bus/attachments/paste-x.webp"));
        assert!(!is_image_attachment("report.pdf"));
        assert!(!is_image_attachment("notes.md"));
        clear_draft_leases();
    }

    #[test]
    fn draft_removal_releases_lease_and_leaves_deletion_to_gc() {
        clear_draft_leases();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        // Hosted paste removed from draft: lease is dropped immediately, while
        // physical deletion is delegated to GC (which sees persistent SQLite refs).
        let unsent = host_pasted_image(root, &png_bytes(8, 8, [1, 2, 3, 255])).unwrap();
        let unsent_path = attachment_path(&unsent, root, None).unwrap();
        let unsent_name = unsent_path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(draft_ref_names(root).contains(&unsent_name));
        release_draft_attachment(root, &unsent, false);
        assert!(!draft_ref_names(root).contains(&unsent_name));
        assert!(unsent_path.exists(), "desktop app delegates physical unlink to GC");
        // Still referenced by another draft: keep both the file and lease.
        let shared = host_pasted_image(root, &png_bytes(8, 8, [4, 5, 6, 255])).unwrap();
        let shared_path = attachment_path(&shared, root, None).unwrap();
        let shared_name = shared_path.file_name().unwrap().to_string_lossy().into_owned();
        release_draft_attachment(root, &shared, true);
        assert!(shared_path.exists());
        assert!(draft_ref_names(root).contains(&shared_name));
        // Legacy Temp paths and user-picked files live outside the bus.
        let legacy = root.join("legacy-temp.png");
        std::fs::write(&legacy, b"legacy").unwrap();
        release_draft_attachment(root, legacy.to_str().unwrap(), false);
        assert!(legacy.exists());
        clear_draft_leases();
    }

    #[test]
    fn reusing_an_expired_orphan_registers_a_draft_lease_without_touching_mtime() {
        clear_draft_leases();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let bytes = png_bytes(8, 8, [9, 9, 9, 255]);
        let relative = host_pasted_image(root, &bytes).unwrap();
        let hosted = attachment_path(&relative, root, None).unwrap();
        let name = hosted.file_name().unwrap().to_string_lossy().into_owned();
        // Simulate a previous session closing and the file aging past 24h.
        clear_draft_leases();
        let _ = std::fs::remove_file(attachments_dir(root).join(lease::DRAFT_REFS_FILE));
        let old = SystemTime::now() - std::time::Duration::from_secs(72 * 3600);
        std::fs::OpenOptions::new().write(true).open(&hosted).unwrap().set_modified(old).unwrap();
        let old_mtime = std::fs::metadata(&hosted).unwrap().modified().unwrap();

        // Re-pasting identical bytes protects the file via .draft-refs.json
        // immediately while leaving mtime untouched so thumbnail cache stays hot.
        assert_eq!(host_pasted_image(root, &bytes).unwrap(), relative);
        assert!(draft_ref_names(root).contains(&name));
        assert_eq!(std::fs::metadata(&hosted).unwrap().modified().unwrap(), old_mtime);

        // Removing the reused draft drops the lease so GC can reclaim it again.
        release_draft_attachment(root, &relative, false);
        assert!(!draft_ref_names(root).contains(&name));
        assert!(hosted.exists());
        clear_draft_leases();
    }

    #[test]
    fn hosted_name_boundary_excludes_ordinary_files() {
        assert!(lease::is_hosted_attachment_name("paste-0123456789abcdef.png"));
        assert!(lease::is_hosted_attachment_name("paste-ABCDEF0123456789.jpg"));
        assert!(!lease::is_hosted_attachment_name("notes.txt"));
        assert!(!lease::is_hosted_attachment_name("diagram.png"));
        assert!(!lease::is_hosted_attachment_name("paste-short.png"));
        assert!(!lease::is_hosted_attachment_name("paste-0123456789abcdef.txt"));
        assert!(!lease::is_hosted_attachment_name(".paste-0123456789abcdef.png.tmp"));
        assert_eq!(
            lease::hosted_basename(".agent-bus/attachments/paste-0123456789abcdef.png"),
            Some("paste-0123456789abcdef.png".into())
        );
        assert_eq!(lease::hosted_basename(".agent-bus/attachments/notes.txt"), None);
    }

    #[test]
    fn creator_removing_draft_after_another_holder_sent_it_keeps_the_file_for_gc() {
        clear_draft_leases();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        // Holder A creates the hosted image (gets holder A's draft lease).
        let relative = host_pasted_image(root, &png_bytes(8, 8, [33, 44, 55, 255])).unwrap();
        let hosted = attachment_path(&relative, root, None).unwrap();
        let name = hosted.file_name().unwrap().to_string_lossy().into_owned();

        // Holder B reuses the same content-addressed image, sends it (persisted
        // in SQLite outside this desktop process), and releases B's draft lease.
        lease::register_draft_ref_for_holder(root, "process-b", &relative);
        let refs_path = attachments_dir(root).join(lease::DRAFT_REFS_FILE);
        let mut parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&refs_path).unwrap()).unwrap();
        parsed.get_mut("holders").unwrap().as_object_mut().unwrap().remove("process-b");
        std::fs::write(&refs_path, serde_json::to_vec(&parsed).unwrap()).unwrap();

        // Now creator A removes the draft: A's draft lease is cleared, and the
        // file MUST stay on disk so GC (which sees B's persisted SQLite message
        // reference under the shared lock) preserves it.
        release_draft_attachment(root, &relative, false);
        assert!(!draft_ref_names(root).contains(&name), "creator's draft lease is released");
        assert!(
            hosted.exists(),
            "creator must never unlink a hosted file that another holder may have sent"
        );

        // Corrupt sidecar: release must fail closed without touching the sidecar or file.
        let other = host_pasted_image(root, &png_bytes(8, 8, [66, 77, 88, 255])).unwrap();
        let other_path = attachment_path(&other, root, None).unwrap();
        std::fs::write(&refs_path, "{corrupt").unwrap();
        release_draft_attachment(root, &other, false);
        assert!(other_path.exists());
        assert_eq!(std::fs::read_to_string(&refs_path).unwrap(), "{corrupt");
        clear_draft_leases();
    }

    #[test]
    fn host_pasted_image_and_refresh_surface_lease_errors() {
        clear_draft_leases();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let dir = attachments_dir(root);
        std::fs::create_dir_all(&dir).unwrap();

        // Corrupt sidecar makes lease write fail on a brand-new paste: must
        // return Err and leave no unprotected image file on disk.
        std::fs::write(dir.join(lease::DRAFT_REFS_FILE), "{not-json").unwrap();
        let fresh_png = png_bytes(8, 8, [12, 34, 56, 255]);
        assert!(host_pasted_image(root, &fresh_png).is_err());
        let visible_files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with('.'))
            .collect();
        assert!(visible_files.is_empty(), "failed publish must clean new unprotected file: {visible_files:?}");

        // Reusing an existing file when lease write fails returns Err without
        // deleting the pre-existing file.
        std::fs::remove_file(dir.join(lease::DRAFT_REFS_FILE)).unwrap();
        let existing = host_pasted_image(root, &fresh_png).unwrap();
        let existing_path = attachment_path(&existing, root, None).unwrap();
        std::fs::write(dir.join(lease::DRAFT_REFS_FILE), "{still-corrupt").unwrap();
        assert!(host_pasted_image(root, &fresh_png).is_err());
        assert!(existing_path.exists(), "failed reuse must not delete existing file");

        // sync_panel_draft_refs must not advance last_refreshed when write fails.
        let panel_id = gpui::EntityId::from(1_u64);
        let stale_ts = Instant::now() - Duration::from_secs(600);
        lease::test_set_last_refreshed(root, stale_ts);
        let empty: [(&str, &[String]); 0] = [];
        lease::sync_panel_draft_refs(
            panel_id,
            Some(root),
            std::slice::from_ref(&existing),
            &[("p".into(), root.to_path_buf())],
            empty.into_iter(),
        );
        assert_eq!(lease::test_last_refreshed(root), Some(stale_ts));
        clear_draft_leases();
    }

    #[test]
    fn lock_stage_is_complete_before_atomic_hardlink_publish() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let dir = attachments_dir(root);
        let saw_complete_stage = std::cell::Cell::new(false);
        let (host, platform) = lease::test_host_and_platform();
        let guard = lease::acquire_lock_with_before_publish_for_test(
            root,
            Duration::from_millis(200),
            &|generation, stage_path| {
                assert_eq!(generation, 1);
                let text = std::fs::read_to_string(stage_path).unwrap();
                let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(parsed["pid"].as_u64(), Some(std::process::id() as u64));
                assert_eq!(parsed["host"].as_str(), Some(host.as_str()));
                assert_eq!(parsed["platform"].as_str(), Some(platform));
                assert!(!dir.join(".attachments.lock.g.1").exists());
                saw_complete_stage.set(true);
            },
        )
        .unwrap();
        assert!(saw_complete_stage.get());
        let stage_leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".attachments.lock.stage."))
            .collect();
        assert!(stage_leftovers.is_empty(), "stage file must be removed: {stage_leftovers:?}");
        drop(guard);
        assert!(dir.join(".attachments.lock.g.1.rel").exists());
    }

    #[test]
    fn generation_fenced_lock_protects_slow_live_holders_and_fences_stale_reclaimers() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let dir = attachments_dir(root);
        std::fs::create_dir_all(&dir).unwrap();
        let (host, platform) = lease::test_host_and_platform();
        let g1 = dir.join(".attachments.lock.g.1");

        // Aged live holder (current PID, 120s old): must never be reclaimed.
        std::fs::write(&g1, lease::test_lock_payload(std::process::id(), &host, platform, 1)).unwrap();
        assert!(lease::acquire_lock_with_hook_for_test(root, Duration::from_millis(60), &|_| {}).is_err());
        assert!(g1.exists());

        // Cross-host and cross-platform locks fail closed.
        let other_platform = if platform == "win32" { "linux" } else { "win32" };
        for payload in [
            lease::test_lock_payload(999_999, "other-host", platform, 1),
            lease::test_lock_payload(999_999, &host, other_platform, 1),
            String::new(),
            "{bad".into(),
        ] {
            std::fs::write(&g1, payload).unwrap();
            assert!(lease::acquire_lock_with_hook_for_test(root, Duration::from_millis(50), &|_| {}).is_err());
            assert!(g1.exists());
        }

        // Definitively dead holder on this host + platform: race with a newer g.3.
        let dead_pid = {
            #[cfg(unix)]
            {
                let mut child = std::process::Command::new("true").spawn().unwrap();
                let pid = child.id();
                let _ = child.wait();
                pid
            }
            #[cfg(windows)]
            {
                let mut child = std::process::Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap();
                let pid = child.id();
                let _ = child.wait();
                pid
            }
        };
        std::fs::write(&g1, lease::test_lock_payload(dead_pid, &host, platform, 1)).unwrap();
        let injected = std::cell::Cell::new(false);
        let res = lease::acquire_lock_with_hook_for_test(root, Duration::from_millis(60), &|generation| {
            if !injected.replace(true) {
                assert_eq!(generation, 2);
                std::fs::write(
                    dir.join(".attachments.lock.g.3"),
                    lease::test_lock_payload(std::process::id(), &host, platform, 3),
                )
                .unwrap();
            }
        });
        assert!(res.is_err(), "fenced reclaimer must yield when g.3 appears");
        assert!(!dir.join(".attachments.lock.g.2.rel").exists());
        assert!(dir.join(".attachments.lock.g.3").exists());
    }

    #[test]
    fn concurrent_holders_update_draft_refs_without_lost_updates() {
        clear_draft_leases();
        let project = tempfile::tempdir().unwrap();
        let root = project.path().to_path_buf();
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut expected = HashSet::new();
        let handles: Vec<_> = (0..8)
            .map(|idx| {
                let name = format!("paste-{idx:016x}.png");
                expected.insert(name.clone());
                let root = root.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    lease::register_draft_ref_for_holder(
                        &root,
                        &format!("holder-{idx}"),
                        &format!(".agent-bus/attachments/{name}"),
                    );
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(draft_ref_names(&root), expected, "every concurrent holder must survive");
        clear_draft_leases();
    }

    #[test]
    fn rejected_paste_does_not_create_files() {
        let project = tempfile::tempdir().unwrap();
        assert!(host_pasted_image(project.path(), b"not an image").is_err());
        assert!(host_pasted_image(project.path(), &[]).is_err());
        assert!(!attachments_dir(project.path()).exists());
    }

    #[test]
    fn hosted_paste_survives_reopen_and_legacy_temp_paths_still_resolve() {
        clear_draft_leases();
        clear_thumbnail_cache();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let relative = host_pasted_image(root, &png_bytes(24, 16, [5, 6, 7, 255])).unwrap();
        // Simulate an app restart: leases and caches are gone.
        clear_draft_leases();
        clear_thumbnail_cache();
        let reopened = attachment_path(&relative, root, None).unwrap();
        assert!(reopened.is_file());
        let thumbnail = load_thumbnail(&reopened).unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (24, 16));
        // A historical %TEMP%/pebrel-chat-* attachment still resolves and decodes.
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("pebrel-chat-old.bmp");
        let bmp = encoded(10, 10, [1, 2, 3, 255], image::ImageFormat::Bmp);
        std::fs::write(&legacy, bmp).unwrap();
        let resolved = attachment_path(legacy.to_str().unwrap(), root, None).unwrap();
        assert_eq!(resolved, legacy);
        let legacy_thumbnail = load_thumbnail(&resolved).unwrap();
        assert_eq!((legacy_thumbnail.width, legacy_thumbnail.height), (10, 10));
        clear_thumbnail_cache();
        clear_draft_leases();
    }

    #[test]
    fn wsl_attachments_resolve_guest_and_root_relative_paths_to_host_unc() {
        let posix_root = Path::new("/home/me/My Projects");
        let unc_root = Path::new(r"\\wsl.localhost\Ubuntu\home\me\My Projects");
        let legacy_unc_root = Path::new(r"\\wsl$\Ubuntu\home\me\My Projects");
        assert_eq!(
            attachment_path("/home/me/My Projects/pic.png", posix_root, Some("Ubuntu")),
            Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\home\me\My Projects\pic.png"))
        );
        assert_eq!(
            attachment_path("\"/tmp/a%20b.png\"", posix_root, Some("Ubuntu")),
            Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\tmp\a b.png"))
        );
        assert_eq!(
            attachment_path(".agent-bus/attachments/paste-a.png", posix_root, Some("  Ubuntu  ")),
            Some(PathBuf::from(
                r"\\wsl.localhost\Ubuntu\home\me\My Projects\.agent-bus\attachments\paste-a.png"
            ))
        );
        assert_eq!(
            attachment_path(".agent-bus\\attachments\\paste-b.png", unc_root, Some("Ubuntu")),
            Some(PathBuf::from(
                r"\\wsl.localhost\Ubuntu\home\me\My Projects\.agent-bus\attachments\paste-b.png"
            ))
        );
        assert_eq!(
            attachment_path("tmp/pic.png", legacy_unc_root, Some("Ubuntu")),
            Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\home\me\My Projects\tmp\pic.png"))
        );
        assert_eq!(
            attachment_path("pic.png", Path::new("/"), Some("Ubuntu")),
            Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\pic.png"))
        );
    }

    #[test]
    fn wsl_unc_attachments_round_trip_and_reject_other_unc_or_traversal() {
        let root = Path::new("/home/me/My Projects");
        let host = PathBuf::from(r"\\wsl.localhost\Ubuntu\home\me\My Projects\pic.png");
        let alias = PathBuf::from(r"\\wsl$\Ubuntu\home\me\My Projects\pic.png");
        assert_eq!(
            attachment_path(host.to_string_lossy().as_ref(), root, Some("Ubuntu")),
            Some(host.clone())
        );
        assert_eq!(
            attachment_path(alias.to_string_lossy().as_ref(), root, Some("Ubuntu")),
            Some(host.clone())
        );
        let guest = attachment_path("/home/me/My Projects/pic.png", root, Some("Ubuntu")).unwrap();
        assert_eq!(guest, host);
        assert_eq!(
            attachment_path(guest.to_string_lossy().as_ref(), root, Some("Ubuntu")),
            Some(host.clone())
        );
        let relative =
            attachment_path(".agent-bus/attachments/a%20b.png", root, Some("Ubuntu")).unwrap();
        assert_eq!(
            attachment_path(relative.to_string_lossy().as_ref(), root, Some("Ubuntu")),
            Some(relative.clone())
        );
        assert_eq!(
            attachment_path(
                r"//wsl.localhost/Ubuntu/home/me/My Projects/pic.png",
                root,
                Some("Ubuntu")
            ),
            Some(host.clone())
        );
        assert_eq!(
            attachment_path(
                r"\\wsl.localhost\Ubuntu\home\me%20space\pic.png",
                root,
                Some("Ubuntu")
            ),
            Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\home\me space\pic.png"))
        );
        assert_eq!(attachment_path(r"\\server\share\pic.png", root, Some("Ubuntu")), None);
        assert_eq!(
            attachment_path(r"\\wsl.localhost\Other\home\me\pic.png", root, Some("Ubuntu")),
            None
        );
        assert_eq!(attachment_path(host.to_string_lossy().as_ref(), root, None), None);
        assert_eq!(
            attachment_path(r"\\wsl.localhost\Ubuntu\home\me\..\pic.png", root, Some("Ubuntu")),
            None
        );
        assert_eq!(attachment_path(r"\\wsl$\Ubuntu\..\pic.png", root, Some("Ubuntu")), None);
    }

    #[test]
    fn local_attachments_keep_host_paths_and_wsl_rejects_traversal() {
        let local = tempfile::tempdir().unwrap();
        let relative = ".agent-bus/attachments/paste-a.png";
        assert_eq!(
            attachment_path(relative, local.path(), None),
            Some(local.path().join(relative))
        );
        assert_eq!(
            attachment_path(relative, local.path(), Some("Ubuntu")),
            Some(local.path().join(relative))
        );
        let absolute = std::env::temp_dir().join("pebrel-pic.png");
        assert_eq!(
            attachment_path(&absolute.to_string_lossy(), Path::new("/home/me"), Some("Ubuntu")),
            Some(absolute)
        );
        assert_eq!(
            attachment_path(relative, local.path(), Some("  ")),
            Some(local.path().join(relative))
        );
        assert_eq!(attachment_path("../escape.png", Path::new("/home/me"), Some("Ubuntu")), None);
        assert_eq!(
            attachment_path("/home/me/../escape.png", Path::new("/home/me"), Some("Ubuntu")),
            None
        );
        assert_eq!(attachment_path("../escape.png", local.path(), Some("Ubuntu")), None);
    }
}

#[cfg(test)]
mod thumbnail_cache_tests {
    use super::*;

    fn write_png(path: &Path, width: u32, height: u32, rgba: [u8; 4]) {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba(rgba));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        std::fs::write(path, bytes.into_inner()).unwrap();
    }

    fn thumb(width: u32, height: u32) -> Arc<Thumbnail> {
        let buffer = image::RgbaImage::from_pixel(width, height, image::Rgba([1, 2, 3, 255]));
        Arc::new(Thumbnail {
            image: Arc::new(gpui::RenderImage::new([image::Frame::new(buffer)])),
            width,
            height,
        })
    }

    #[test]
    fn thumbnails_scale_cache_and_invalidate_when_the_file_changes() {
        clear_thumbnail_cache();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.png");
        write_png(&path, 800, 400, [255, 0, 0, 255]);
        let first = load_thumbnail(&path).unwrap();
        assert_eq!((first.width, first.height), (800, 400));
        let size = first.image.size(0);
        assert_eq!((size.width.0, size.height.0), (320, 160));
        assert!(Arc::ptr_eq(&first, &load_thumbnail(&path).unwrap()), "cache hit");
        // Replacing the file changes the identity key and invalidates the entry.
        write_png(&path, 32, 24, [0, 0, 255, 255]);
        let second = load_thumbnail(&path).unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!((second.width, second.height), (32, 24));
        let second_size = second.image.size(0);
        assert_eq!((second_size.width.0, second_size.height.0), (32, 24), "small images are not upscaled");
        clear_thumbnail_cache();
    }

    #[test]
    fn missing_and_corrupt_attachments_fail_without_panicking() {
        clear_thumbnail_cache();
        let dir = tempfile::tempdir().unwrap();
        assert!(load_thumbnail(&dir.path().join("missing.png")).is_err());
        let corrupt = dir.path().join("corrupt.png");
        std::fs::write(&corrupt, b"not a png").unwrap();
        assert!(load_thumbnail(&corrupt).is_err());
        // The failure is cached (no repeated decode attempt) and still an error.
        assert!(load_thumbnail(&corrupt).is_err());
        clear_thumbnail_cache();
    }

    #[test]
    fn concurrent_decodes_share_one_result_and_the_cache_stays_bounded() {
        clear_thumbnail_cache();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.png");
        write_png(&path, 640, 320, [10, 20, 30, 255]);
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    load_thumbnail(&path).unwrap()
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|handle| handle.join().unwrap()).collect();
        for result in &results[1..] {
            assert!(Arc::ptr_eq(&results[0], result), "concurrent decodes share one result");
        }
        // Fill remaining cache slots up to THUMBNAIL_CACHE_ITEMS.
        for index in 0..(THUMBNAIL_CACHE_ITEMS - 1) {
            let file = dir.path().join(format!("many-{index}.png"));
            write_png(&file, 4, 4, [index as u8, 0, 0, 255]);
            load_thumbnail(&file).unwrap_or_else(|err| {
                panic!(
                    "many-{index} failed: {err} cache={:?} retired={:?}",
                    thumbnail_cache_len(),
                    retired_thumbnail_counts()
                )
            });
        }
        let (items, bytes) = thumbnail_cache_len();
        assert_eq!(items, THUMBNAIL_CACHE_ITEMS);
        assert!(bytes <= THUMBNAIL_CACHE_BYTES, "bytes={bytes}");

        // Under pressure (before atlas retirement runs), extra decodes move
        // evicted entries into `retired`, keep retired pixels fully charged,
        // never drop cleanup responsibility, and apply transient backpressure
        // (not negative-cached as corrupt).
        let overflow = dir.path().join("overflow.png");
        write_png(&overflow, 4, 4, [250, 10, 10, 255]);
        assert!(matches!(load_thumbnail(&overflow), Err(err) if err == CACHE_RECLAIMING_ERR));
        let (cached_items, cached_bytes) = thumbnail_cache_len();
        let (retired_items, retired_bytes) = retired_thumbnail_counts();
        assert_eq!(cached_items + retired_items, THUMBNAIL_CACHE_ITEMS);
        assert_eq!(retired_items, 1);
        assert!(cached_bytes + retired_bytes <= THUMBNAIL_CACHE_BYTES);
        clear_thumbnail_cache();
    }

    #[test]
    fn registry_caps_pending_and_settled_slots_without_evicting_ready_entries() {
        let mut state = RegistryState::default();
        let mut generations = Vec::new();
        for index in 0..THUMBNAIL_REGISTRY_PENDING {
            let key = format!("p-{index}");
            match state.admit(&key, 0) {
                Admission::Start(generation) => generations.push((key, generation)),
                _ => panic!("expected start for {index}"),
            }
        }
        assert!(matches!(state.admit("overflow-pending", 0), Admission::Degraded));
        assert_eq!(state.entries.len(), THUMBNAIL_REGISTRY_PENDING);
        assert!(matches!(state.admit("p-0", 0), Admission::Cached(ThumbnailState::Loading)));
        for (key, generation) in generations {
            assert!(state.accept(&key, generation, Ok(thumb(2, 2)), None, 0));
        }
        let mut settled = THUMBNAIL_REGISTRY_PENDING;
        let mut index = 0;
        while settled < THUMBNAIL_REGISTRY_SETTLED {
            let key = format!("s-{index}");
            match state.admit(&key, 0) {
                Admission::Start(generation) => {
                    assert!(state.accept(&key, generation, Ok(thumb(2, 2)), None, 0));
                    settled += 1;
                    index += 1;
                }
                _ => panic!("expected start for {key}"),
            }
        }
        assert!(matches!(state.admit("overflow-settled", 0), Admission::Degraded));
        assert!(matches!(state.state_for("p-0"), ThumbnailState::Ready(_)));
        assert_eq!(state.settled_count(), THUMBNAIL_REGISTRY_SETTLED);
    }

    #[test]
    fn registry_suppresses_backpressure_retries_until_retirement_epoch_advances() {
        let mut state = RegistryState::default();
        let generation = match state.admit("blocked.png", 5) {
            Admission::Start(generation) => generation,
            _ => panic!("expected initial start"),
        };
        assert!(state.accept(
            "blocked.png",
            generation,
            Err(CACHE_RECLAIMING_ERR.to_owned()),
            None,
            5,
        ));
        assert!(matches!(state.state_for("blocked.png"), ThumbnailState::Failed));
        assert_eq!(state.pending_count(), 0);
        // Same retirement epoch (pinned retired entries could not be freed):
        // stay degraded with zero decode retry and zero revalidation schedule.
        assert!(matches!(state.admit("blocked.png", 5), Admission::Degraded));
        assert!(!state.due_for_recheck("blocked.png"));
        // Once atlas cleanup actually drops something and increments the epoch,
        // the slot promotes back to Pending and retries once.
        let retry_gen = match state.admit("blocked.png", 6) {
            Admission::Start(generation) => generation,
            _ => panic!("expected retry after retirement epoch advanced"),
        };
        assert_ne!(retry_gen, generation);
        assert!(state.accept("blocked.png", retry_gen, Ok(thumb(4, 4)), None, 6));
        assert!(matches!(state.state_for("blocked.png"), ThumbnailState::Ready(_)));
    }

    #[test]
    fn registry_rejects_stale_generations_and_revalidates_changed_files() {
        clear_thumbnail_cache();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mutable.png");
        write_png(&path, 16, 12, [10, 20, 30, 255]);
        let key = path.to_string_lossy().into_owned();
        let registry = ThumbnailRegistry::default();
        let generation = match registry.state.lock().unwrap().admit(&key, 0) {
            Admission::Start(generation) => generation,
            _ => panic!("expected start"),
        };
        let first = load_thumbnail(&path).unwrap();
        let identity = thumbnail_identity(&path);
        // forget + re-request: the stale task's answer must be ignored.
        registry.forget(&key, dir.path(), None);
        let newer = match registry.state.lock().unwrap().admit(&key, 0) {
            Admission::Start(generation) => generation,
            _ => panic!("expected restart"),
        };
        assert!(!registry.state.lock().unwrap().accept(&key, generation, Err("stale".into()), None, 0));
        assert!(registry.state.lock().unwrap().accept(&key, newer, Ok(first.clone()), identity, 0));
        assert!(matches!(registry.state.lock().unwrap().state_for(&key), ThumbnailState::Ready(_)));

        // Unchanged file: revalidation is a no-op.
        assert!(!registry.revalidate(&key, &path));

        // Replaced file: revalidation refreshes the slot to the new dimensions.
        write_png(&path, 28, 20, [200, 10, 10, 255]);
        assert!(registry.revalidate(&key, &path));
        match registry.state.lock().unwrap().state_for(&key) {
            ThumbnailState::Ready(updated) => assert_eq!((updated.width, updated.height), (28, 20)),
            _ => panic!("expected refreshed ready thumbnail"),
        }

        // Deleted file: revalidation downgrades to Failed (chip fallback).
        std::fs::remove_file(&path).unwrap();
        assert!(registry.revalidate(&key, &path));
        assert!(matches!(registry.state.lock().unwrap().state_for(&key), ThumbnailState::Failed));

        // retain recycles slots outside the visible window.
        registry.retain(&[], dir.path(), None);
        assert!(registry.state.lock().unwrap().entries.is_empty());
        clear_thumbnail_cache();
    }
}
