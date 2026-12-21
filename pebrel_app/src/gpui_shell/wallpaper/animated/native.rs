//! Windows presents both GIF and Media Foundation frames in the GPUI scene.
//! There is no additional video underlay to manage.
use super::super::WallpaperLayout;
use gpui::{App, Bounds, Pixels, Window};

#[derive(Default)]
pub(in crate::gpui_shell::wallpaper) struct Animated;

pub(in crate::gpui_shell::wallpaper) fn configure(
    _: &pebrel_settings::RuntimeSettings,
    _: bool,
    _: &mut App,
) {
}
pub(in crate::gpui_shell::wallpaper) fn reload_media(_: &mut App) {}
pub(in crate::gpui_shell::wallpaper) fn source_failed(_: &App) -> bool {
    false
}
pub(in crate::gpui_shell::wallpaper) fn underlay_ready(_: &App) -> bool {
    false
}
pub(in crate::gpui_shell::wallpaper) fn media_ready(_: &App) -> bool {
    false
}
pub(in crate::gpui_shell::wallpaper) fn video_available() -> bool {
    false
}
pub(in crate::gpui_shell::wallpaper) fn media_available(
    kind: pebrel_settings::BackgroundMediaKind,
) -> bool {
    kind == pebrel_settings::BackgroundMediaKind::Image
}
pub(in crate::gpui_shell::wallpaper) fn paint(
    _: Bounds<Pixels>,
    _: bool,
    _: WallpaperLayout,
    _: &mut Window,
    _: &mut App,
) -> bool {
    false
}
