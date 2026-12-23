//! Hosted attachment lifecycle and thumbnail cache unit tests.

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
            .collect();
        assert_eq!(names.len(), 1, "atomic temp file is gone: {names:?}");
        // Content-addressed: re-pasting identical bytes reuses one hosted file.
        assert_eq!(host_pasted_image(project.path(), &bmp).unwrap(), relative);
        assert_eq!(std::fs::read_dir(attachments_dir(project.path())).unwrap().count(), 1);
        clear_unsent_attachments();
    }

    #[test]
    fn png_paste_keeps_original_bytes_and_image_attachment_detection_is_by_extension() {
        clear_unsent_attachments();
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
        clear_unsent_attachments();
    }

    #[test]
    fn unsent_removal_deletes_only_hosted_files_owned_by_the_draft() {
        clear_unsent_attachments();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        // Unsent hosted paste: removed from the draft, deleted at once.
        let unsent = host_pasted_image(root, &png_bytes(8, 8, [1, 2, 3, 255])).unwrap();
        let unsent_path = attachment_path(&unsent, root).unwrap();
        release_draft_attachment(root, &unsent, false);
        assert!(!unsent_path.exists(), "unsent hosted paste is deleted immediately");
        // Still referenced by another draft: keep the shared file.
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
        clear_unsent_attachments();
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
        clear_thumbnail_cache();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let relative = host_pasted_image(root, &png_bytes(24, 16, [5, 6, 7, 255])).unwrap();
        // Simulate an app restart: session ownership and caches are gone.
        clear_unsent_attachments();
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
        clear_unsent_attachments();
    }

    #[test]
    fn touching_a_stashed_draft_refreshes_the_retention_window() {
        clear_unsent_attachments();
        let project = tempfile::tempdir().unwrap();
        let relative = host_pasted_image(project.path(), &png_bytes(8, 8, [9, 9, 9, 255])).unwrap();
        let hosted = attachment_path(&relative, project.path()).unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(72 * 3600);
        std::fs::OpenOptions::new().write(true).open(&hosted).unwrap().set_modified(old).unwrap();
        touch_draft_attachments(project.path(), std::slice::from_ref(&relative));
        let modified = std::fs::metadata(&hosted).unwrap().modified().unwrap();
        assert!(modified > old);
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

    #[test]
    fn thumbnails_scale_cache_and_invalidate_when_the_file_changes() {
        clear_thumbnail_cache();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.png");
        write_png(&path, 800, 400, [255, 0, 0, 255]);
        let first = load_thumbnail(&path).unwrap();
        assert_eq!((first.width, first.height), (800, 400));
        let decoded = image::load_from_memory(&first.image.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (320, 160));
        assert!(Arc::ptr_eq(&first, &load_thumbnail(&path).unwrap()), "cache hit");
        // Replacing the file changes the identity key and invalidates the entry.
        write_png(&path, 32, 24, [0, 0, 255, 255]);
        let second = load_thumbnail(&path).unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!((second.width, second.height), (32, 24));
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
        for index in 0..(THUMBNAIL_CACHE_ITEMS + 12) {
            let file = dir.path().join(format!("many-{index}.png"));
            write_png(&file, 4, 4, [index as u8, 0, 0, 255]);
            load_thumbnail(&file).unwrap();
        }
        let (items, bytes) = thumbnail_cache_len();
        assert!(items <= THUMBNAIL_CACHE_ITEMS, "items={items}");
        assert!(bytes <= THUMBNAIL_CACHE_BYTES, "bytes={bytes}");
        clear_thumbnail_cache();
    }

    #[test]
    fn registry_bounds_slots_and_rejects_stale_generations() {
        let mut state = RegistryState::default();
        let generation = state.begin("a").unwrap();
        assert!(matches!(state.state_for("a"), ThumbnailState::Loading));
        assert!(state.begin("a").is_none(), "one in-flight request per path");
        let thumbnail = Arc::new(Thumbnail {
            image: Arc::new(Image::from_bytes(ImageFormat::Png, vec![1, 2, 3])),
            width: 4,
            height: 2,
        });
        assert!(state.accept("a", generation, Ok(thumbnail.clone())));
        assert!(matches!(state.state_for("a"), ThumbnailState::Ready(_)));
        // forget + re-request: the stale task's answer must be ignored.
        state.entries.remove("a");
        let newer = state.begin("a").unwrap();
        assert!(!state.accept("a", generation, Err("stale".into())));
        assert!(matches!(state.state_for("a"), ThumbnailState::Loading));
        assert!(state.accept("a", newer, Err("decode failed".into())));
        assert!(matches!(state.state_for("a"), ThumbnailState::Failed));
        // Per-registry slot budget evicts the oldest settled observations.
        for index in 0..(THUMBNAIL_REGISTRY_SLOTS + 40) {
            let key = format!("slot-{index}");
            let generation = state.begin(&key).unwrap();
            state.accept(&key, generation, Ok(thumbnail.clone()));
        }
        assert!(state.entries.len() <= THUMBNAIL_REGISTRY_SLOTS, "{}", state.entries.len());
    }
}
