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
        clear_unsent_attachments();
        clear_draft_leases();
        let project = tempfile::tempdir().unwrap();
        let bmp = encoded(64, 48, [255, 0, 0, 255], image::ImageFormat::Bmp);
        let relative = host_pasted_image(project.path(), &bmp).unwrap();
        assert!(relative.starts_with(".agent-bus/attachments/paste-"), "{relative}");
        assert!(relative.ends_with(".png"), "{relative}");
        let hosted = attachment_path(&relative, project.path()).unwrap();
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
        clear_unsent_attachments();
    }

    #[test]
    fn png_paste_keeps_original_bytes_and_image_attachment_detection_is_by_extension() {
        clear_unsent_attachments();
        clear_draft_leases();
        let project = tempfile::tempdir().unwrap();
        let png = png_bytes(16, 8, [0, 255, 0, 255]);
        let relative = host_pasted_image(project.path(), &png).unwrap();
        let hosted = attachment_path(&relative, project.path()).unwrap();
        assert_eq!(std::fs::read(&hosted).unwrap(), png);
        assert!(is_image_attachment(&relative));
        assert!(is_image_attachment("C:\\Temp\\old.PNG"));
        assert!(is_image_attachment("%TEMP%/pebrel-chat-1.bmp"));
        assert!(is_image_attachment(".agent-bus/attachments/paste-x.webp"));
        assert!(!is_image_attachment("report.pdf"));
        assert!(!is_image_attachment("notes.md"));
        clear_draft_leases();
        clear_unsent_attachments();
    }

    #[test]
    fn unsent_removal_deletes_only_hosted_files_owned_by_the_draft() {
        clear_unsent_attachments();
        clear_draft_leases();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        // Unsent hosted paste: removed from the draft, deleted at once and lease dropped.
        let unsent = host_pasted_image(root, &png_bytes(8, 8, [1, 2, 3, 255])).unwrap();
        let unsent_path = attachment_path(&unsent, root).unwrap();
        let unsent_name = unsent_path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(draft_ref_names(root).contains(&unsent_name));
        release_draft_attachment(root, &unsent, false);
        assert!(!unsent_path.exists(), "unsent hosted paste is deleted immediately");
        assert!(!draft_ref_names(root).contains(&unsent_name));
        // Still referenced by another draft: keep the shared file and lease.
        let shared = host_pasted_image(root, &png_bytes(8, 8, [4, 5, 6, 255])).unwrap();
        let shared_path = attachment_path(&shared, root).unwrap();
        release_draft_attachment(root, &shared, true);
        assert!(shared_path.exists());
        // Sending transfers ownership to the message: a later draft removal or
        // a restored "继续编辑" attachment must never delete the file.
        commit_sent_attachments(root, std::slice::from_ref(&shared));
        release_draft_attachment(root, &shared, false);
        assert!(shared_path.exists(), "sent message reference survives draft removal");
        // A file that existed before this paste (previous session / old
        // message) is never claimed as unsent by the new draft.
        let preexisting = host_pasted_image(root, &png_bytes(8, 8, [7, 8, 9, 255])).unwrap();
        let preexisting_path = attachment_path(&preexisting, root).unwrap();
        clear_unsent_attachments();
        release_draft_attachment(root, &preexisting, false);
        assert!(preexisting_path.exists());
        // Legacy Temp paths and user-picked files live outside the bus.
        let legacy = root.join("legacy-temp.png");
        std::fs::write(&legacy, b"legacy").unwrap();
        release_draft_attachment(root, legacy.to_str().unwrap(), false);
        assert!(legacy.exists());
        clear_draft_leases();
        clear_unsent_attachments();
    }

    #[test]
    fn reusing_an_expired_orphan_registers_a_draft_lease_without_touching_mtime() {
        clear_unsent_attachments();
        clear_draft_leases();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let bytes = png_bytes(8, 8, [9, 9, 9, 255]);
        let relative = host_pasted_image(root, &bytes).unwrap();
        let hosted = attachment_path(&relative, root).unwrap();
        let name = hosted.file_name().unwrap().to_string_lossy().into_owned();
        // Simulate a previous session closing and the file aging past 24h.
        clear_unsent_attachments();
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

        // Removing the reused draft drops the lease (without deleting the
        // pre-existing file) so GC can reclaim it again.
        release_draft_attachment(root, &relative, false);
        assert!(!draft_ref_names(root).contains(&name));
        assert!(hosted.exists());
        clear_draft_leases();
        clear_unsent_attachments();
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
        clear_unsent_attachments();
        clear_draft_leases();
        clear_thumbnail_cache();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let relative = host_pasted_image(root, &png_bytes(24, 16, [5, 6, 7, 255])).unwrap();
        // Simulate an app restart: session ownership and caches are gone.
        clear_unsent_attachments();
        clear_draft_leases();
        clear_thumbnail_cache();
        let reopened = attachment_path(&relative, root).unwrap();
        assert!(reopened.is_file());
        let thumbnail = load_thumbnail(&reopened).unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (24, 16));
        // A historical %TEMP%/pebrel-chat-* attachment still resolves and decodes.
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("pebrel-chat-old.bmp");
        let bmp = encoded(10, 10, [1, 2, 3, 255], image::ImageFormat::Bmp);
        std::fs::write(&legacy, bmp).unwrap();
        let resolved = attachment_path(legacy.to_str().unwrap(), root).unwrap();
        assert_eq!(resolved, legacy);
        let legacy_thumbnail = load_thumbnail(&resolved).unwrap();
        assert_eq!((legacy_thumbnail.width, legacy_thumbnail.height), (10, 10));
        clear_thumbnail_cache();
        clear_draft_leases();
        clear_unsent_attachments();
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
            match state.admit(&key) {
                Admission::Start(generation) => generations.push((key, generation)),
                _ => panic!("expected start for {index}"),
            }
        }
        assert!(matches!(state.admit("overflow-pending"), Admission::Degraded));
        assert_eq!(state.entries.len(), THUMBNAIL_REGISTRY_PENDING);
        assert!(matches!(state.admit("p-0"), Admission::Cached(ThumbnailState::Loading)));
        for (key, generation) in generations {
            assert!(state.accept(&key, generation, Ok(thumb(2, 2)), None));
        }
        let mut settled = THUMBNAIL_REGISTRY_PENDING;
        let mut index = 0;
        while settled < THUMBNAIL_REGISTRY_SETTLED {
            let key = format!("s-{index}");
            match state.admit(&key) {
                Admission::Start(generation) => {
                    assert!(state.accept(&key, generation, Ok(thumb(2, 2)), None));
                    settled += 1;
                    index += 1;
                }
                _ => panic!("expected start for {key}"),
            }
        }
        assert!(matches!(state.admit("overflow-settled"), Admission::Degraded));
        assert!(matches!(state.state_for("p-0"), ThumbnailState::Ready(_)));
        assert_eq!(state.settled_count(), THUMBNAIL_REGISTRY_SETTLED);
    }

    #[test]
    fn registry_rejects_stale_generations_and_revalidates_changed_files() {
        clear_thumbnail_cache();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mutable.png");
        write_png(&path, 16, 12, [10, 20, 30, 255]);
        let key = path.to_string_lossy().into_owned();
        let registry = ThumbnailRegistry::default();
        let generation = match registry.state.lock().unwrap().admit(&key) {
            Admission::Start(generation) => generation,
            _ => panic!("expected start"),
        };
        let first = load_thumbnail(&path).unwrap();
        let identity = thumbnail_identity(&path);
        // forget + re-request: the stale task's answer must be ignored.
        registry.forget(&key, dir.path());
        let newer = match registry.state.lock().unwrap().admit(&key) {
            Admission::Start(generation) => generation,
            _ => panic!("expected restart"),
        };
        assert!(!registry.state.lock().unwrap().accept(&key, generation, Err("stale".into()), None));
        assert!(registry.state.lock().unwrap().accept(&key, newer, Ok(first.clone()), identity));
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
        registry.retain(&[], dir.path());
        assert!(registry.state.lock().unwrap().entries.is_empty());
        clear_thumbnail_cache();
    }
}
