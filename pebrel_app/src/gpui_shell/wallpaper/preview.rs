//! Appearance saves immediately. Preview borrows the current wallpaper and playback
//! clock, so changing a source cannot leave a second decoder or stale image behind.
use super::*;
use crate::i18n::Message;
use gpui::InteractiveElement as _;
use pebrel_settings::RuntimeSettings;

pub(in crate::gpui_shell) fn layer(runtime: &RuntimeSettings, cx: &App) -> gpui::Div {
    let language = crate::gpui_shell::config::ui_language(cx);
    let kind = runtime.background_media_kind;
    let opacity = runtime.background_image_opacity;
    let frame = div()
        .debug_selector(|| "settings-wallpaper-preview".to_owned())
        .relative()
        .w_full()
        .h(px(128.0))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .bg(crate::gpui_shell::theme::card_content_bg(cx));
    if !media_available(kind) {
        return frame.child(language.text(if kind == pebrel_settings::BackgroundMediaKind::Gif {
            Message::WallpaperGifUnavailable
        } else {
            Message::WallpaperVideoUnavailable
        }));
    }
    // AVPlayerLayer is attached below the window and cannot be moved into a widget.
    if kind.is_animated() && !scene_decodes(kind) {
        return frame.child(language.text(Message::WallpaperVideoPreview));
    }
    let Some(effects) = cx.try_global::<VisualEffects>() else {
        return frame.child(language.text(Message::WallpaperPreviewLoading));
    };
    if !kind.is_animated() && !settings_wallpaper_visible(cx) && opacity > 0.0 {
        return frame.child(language.text(if effects.loading {
            Message::WallpaperPreviewLoading
        } else {
            Message::WallpaperLoadFailed
        }));
    }
    frame.child(
        div().size_full().opacity(opacity).child(
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let Some(effects) = cx.try_global::<VisualEffects>() else { return };
                    if effects.kind != kind || opacity <= 0.0 {
                        return;
                    }
                    let layout = WallpaperLayout { cover_chrome: false, opacity, ..effects.layout };
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        if kind.is_animated() {
                            animated::paint(bounds, false, layout, window, cx);
                            return;
                        }
                        let Some(wp) = cx.global::<VisualEffects>().wallpaper.as_ref() else {
                            return;
                        };
                        let Some(images) = wp.images.as_ref() else { return };
                        let target =
                            image_bounds(wp, layout, bounds, window.scale_factor().max(0.5));
                        if let Err(error) = window.paint_image(
                            bounds,
                            target,
                            image_corners(bounds, target, px(0.0)),
                            images.surface(layout).clone(),
                            0,
                            false,
                        ) {
                            log::warn!("wallpaper preview failed: {error}");
                        }
                    });
                },
            )
            .size_full(),
        ),
    )
}

fn scene_decodes(kind: pebrel_settings::BackgroundMediaKind) -> bool {
    #[cfg(feature = "video-background")]
    {
        crate::platform::background_media::decodes(kind)
    }
    #[cfg(not(feature = "video-background"))]
    {
        let _ = kind;
        false
    }
}
