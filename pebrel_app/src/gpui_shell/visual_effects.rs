//! 窗口视效：壳透明度、原生背景材质与 Tab 表面 alpha。
//!
//! 背景只保留纯色/透明语义；窗口模糊走 GPUI 的 `WindowBackgroundAppearance`，
//! 由平台层落到各自的原生 API。

use std::collections::HashSet;

use crate::platform::window_material::{apply_windows_accent_policy, background_appearance};
use gpui::{App, WindowBackgroundAppearance};
use pebrel_settings::BlurModeName;

pub struct VisualEffects {
    pub opacity: f32,
    pub blur: BlurModeName,
    pub tab_bar_material: pebrel_settings::TabBarMaterial,
}

impl gpui::Global for VisualEffects {}

/// Refresh prepared visual state without reading files on the UI thread.
pub fn refresh(cx: &mut App) {
    let rt = pebrel_settings::RuntimeSettings::load();
    let (opacity, blur) = cx
        .try_global::<crate::gpui_shell::config::Settings>()
        .map(|settings| (settings.visual_opacity, settings.visual_blur))
        .unwrap_or_else(|| effective_material(&rt));
    if !cx.has_global::<VisualEffects>() {
        cx.set_global(VisualEffects { opacity, blur, tab_bar_material: rt.tab_bar_material });
    } else {
        let effects = cx.global_mut::<VisualEffects>();
        effects.opacity = opacity;
        effects.blur = blur;
        effects.tab_bar_material = rt.tab_bar_material;
    }
    apply_window_effects(cx);
    if cx.has_global::<gpui_component::Theme>()
        && cx.has_global::<crate::gpui_shell::config::Settings>()
    {
        crate::gpui_shell::theme::reapply_prepared_surface_opacity(cx);
    }
    sync_root_background(cx);
}

/// Workspace paints each shell/card surface once. Keep Root transparent so it
/// does not add a second full-window surface.
fn sync_root_background(cx: &mut App) {
    cx.defer(move |cx| {
        for handle in cx.windows() {
            if let Err(error) = handle.update(cx, |_, window, cx| {
                let Some(Some(root)) = window.root::<gpui_component::Root>() else { return };
                root.update(cx, |root, cx| {
                    let background = Some(gpui::Fill::from(gpui::transparent_black()));
                    let style = gpui::Styled::style(root);
                    if style.background != background {
                        style.background = background;
                        cx.notify();
                    }
                });
            }) {
                log::warn!("failed to update window root background: {error}");
            }
        }
    });
}

pub fn native_underlay_active(_cx: &App) -> bool {
    false
}

/// 当前窗口透明度（无全局时视为不透明）。
pub fn window_opacity(cx: &App) -> f32 {
    cx.try_global::<VisualEffects>().map(|v| v.opacity).unwrap_or(1.0)
}

/// 拖不透明度滑块的快路径：只把新值写进视效全局。
pub fn set_opacity_live(opacity: f32, cx: &mut App) {
    let previous = native_blur(cx);
    if cx.has_global::<VisualEffects>() {
        cx.global_mut::<VisualEffects>().opacity = opacity.clamp(0.0, 1.0);
    }
    if previous != native_blur(cx) {
        apply_window_effects(cx);
    }
}

pub fn chrome_surface_opacity(cx: &App) -> f32 {
    cx.try_global::<VisualEffects>().map_or(1.0, |effects| effects.opacity.clamp(0.0, 1.0))
}

pub fn card_surface_opacity(cx: &App) -> f32 {
    chrome_surface_opacity(cx)
}

pub fn tab_bar_material_is_custom(cx: &App) -> bool {
    cx.try_global::<VisualEffects>().is_some_and(|effects| {
        effects.tab_bar_material.opacity.is_some() || effects.tab_bar_material.blur.is_some()
    })
}

pub fn tab_bar_surface_opacity(cx: &App) -> f32 {
    let Some(effects) = cx.try_global::<VisualEffects>() else { return 1.0 };
    effects.tab_bar_material.opacity.unwrap_or_else(|| chrome_surface_opacity(cx))
}

/// A different backdrop is safe only when all non-tab surfaces cover it.
pub(super) fn resolve_blur(
    window_blur: BlurModeName,
    tab_blur: Option<BlurModeName>,
    body_opaque: bool,
) -> (BlurModeName, Option<BlurModeName>) {
    match tab_blur {
        Some(requested) if requested != window_blur && !body_opaque => {
            (window_blur, Some(requested))
        },
        Some(requested) => (requested, None),
        None => (window_blur, None),
    }
}

fn native_blur(cx: &App) -> (BlurModeName, Option<BlurModeName>) {
    let Some(effects) = cx.try_global::<VisualEffects>() else {
        return (BlurModeName::None, None);
    };
    resolve_blur(
        effects.blur,
        effects.tab_bar_material.blur,
        chrome_surface_opacity(cx) >= 1.0 && card_surface_opacity(cx) >= 1.0,
    )
}

/// 开窗参数用。GPUI 通用层在窗口创建时就会把这个值下发到平台层。
pub fn initial_background_appearance() -> WindowBackgroundAppearance {
    let runtime = pebrel_settings::RuntimeSettings::load();
    let (opacity, blur) = effective_material(&runtime);
    background_appearance(resolve_blur(blur, runtime.tab_bar_material.blur, opacity >= 1.0).0)
}

fn effective_material(runtime: &pebrel_settings::RuntimeSettings) -> (f32, BlurModeName) {
    let resolved = crate::gpui_shell::theme::ResolvedTheme::from_runtime(runtime, runtime.theme);
    (resolved.effective_opacity(runtime), resolved.effective_blur(runtime))
}

/// 已经真正落到窗口上的模糊档位。拖不透明度滑块会每帧走一遍 [`refresh`]，
/// 档位没变时一次都不碰 DWM。
struct AppliedBlur {
    blur: BlurModeName,
    tab_bar_conflict: Option<BlurModeName>,
    windows: HashSet<gpui::WindowId>,
}

impl gpui::Global for AppliedBlur {}

/// 把窗口层效果应用到所有窗口。必须 `defer`：设置变更发生在某个窗口自己的
/// update 回调里，此时该窗口尚未归还 App 的窗口表。
fn apply_window_effects(cx: &mut App) {
    let (blur, tab_bar_conflict) = native_blur(cx);
    let appearance = background_appearance(blur);
    cx.defer(move |cx| {
        if tab_bar_conflict.is_some()
            && cx.try_global::<AppliedBlur>().and_then(|applied| applied.tab_bar_conflict)
                != tab_bar_conflict
        {
            log::warn!(
                "tab_bar_blur differs from blur while non-tab surfaces are translucent; \
                 retaining the window material. Independent tab blur requires opaque content"
            );
        }
        let handles = cx.windows();
        let window_ids = handles.iter().map(|handle| handle.window_id()).collect::<HashSet<_>>();
        let already_applied = cx
            .try_global::<AppliedBlur>()
            .filter(|applied| applied.blur == blur)
            .map(|applied| applied.windows.clone())
            .unwrap_or_default();
        let pending = handles
            .into_iter()
            .filter(|handle| !already_applied.contains(&handle.window_id()))
            .collect::<Vec<_>>();
        let mut applied =
            already_applied.intersection(&window_ids).copied().collect::<HashSet<_>>();
        for handle in pending {
            if let Err(err) = handle.update(cx, |_, window, _| {
                crate::platform::acrylic::remove(window.window_handle().window_id());
                window.set_background_appearance(appearance);
                apply_windows_accent_policy(window, blur, appearance);
                window.refresh();
            }) {
                log::warn!("failed to apply window visual effects: {err}");
            } else {
                applied.insert(handle.window_id());
            }
        }
        cx.set_global(AppliedBlur { blur, tab_bar_conflict, windows: applied });
    });
}

#[cfg(test)]
pub(crate) fn test_install_visual_effects(cx: &mut App, opacity: f32, blur: BlurModeName) {
    cx.set_global(VisualEffects {
        opacity,
        blur,
        tab_bar_material: pebrel_settings::TabBarMaterial::default(),
    });
}

#[cfg(test)]
pub(crate) fn test_apply_window_effects(cx: &mut App) {
    apply_window_effects(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_content_allows_tab_only_blur_but_translucent_content_keeps_its_material() {
        for tab_blur in [BlurModeName::Acrylic, BlurModeName::Mica, BlurModeName::Aero] {
            assert_eq!(resolve_blur(BlurModeName::None, Some(tab_blur), true), (tab_blur, None));
            assert_eq!(
                resolve_blur(BlurModeName::None, Some(tab_blur), false),
                (BlurModeName::None, Some(tab_blur))
            );
            assert_eq!(resolve_blur(tab_blur, Some(tab_blur), false), (tab_blur, None));
            assert_eq!(resolve_blur(tab_blur, None, false), (tab_blur, None));
        }
        assert_eq!(
            resolve_blur(BlurModeName::Acrylic, Some(BlurModeName::None), true),
            (BlurModeName::None, None)
        );
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn tab_alpha_and_live_window_opacity_remain_independent(cx: &mut gpui::TestAppContext) {
        use gpui_component::ActiveTheme as _;
        cx.update(gpui_component::init);
        cx.update(|cx| {
            test_install_visual_effects(cx, 1.0, BlurModeName::None);
            cx.global_mut::<VisualEffects>().tab_bar_material = pebrel_settings::TabBarMaterial {
                opacity: Some(0.6),
                blur: Some(BlurModeName::Acrylic),
            };
            assert_eq!(tab_bar_surface_opacity(cx), 0.6);
            let foreground = cx.theme().foreground;
            let shell = cx.theme().background;
            let tab_color = crate::gpui_shell::theme::tab_bar_background(cx);
            assert_eq!((tab_color.h, tab_color.s, tab_color.l), (shell.h, shell.s, shell.l));
            assert_eq!(tab_color.a, 0.6);
            assert_eq!(crate::gpui_shell::theme::card_content_bg(cx).a, 1.0);
            assert_eq!(chrome_surface_opacity(cx), 1.0);
            assert_eq!(card_surface_opacity(cx), 1.0);
            assert_eq!(native_blur(cx), (BlurModeName::Acrylic, None));
            set_opacity_live(0.7, cx);
            assert_eq!(tab_bar_surface_opacity(cx), 0.6);
            assert_eq!(card_surface_opacity(cx), 0.7);
            assert_eq!(crate::gpui_shell::theme::tab_bar_background(cx).a, 0.6);
            assert_eq!(crate::gpui_shell::theme::card_content_bg(cx).a, 0.7);
            assert_eq!(cx.theme().foreground, foreground);
            assert_eq!(native_blur(cx), (BlurModeName::None, Some(BlurModeName::Acrylic)));
            set_opacity_live(1.0, cx);
            assert_eq!(native_blur(cx), (BlurModeName::Acrylic, None));
            cx.global_mut::<VisualEffects>().tab_bar_material = Default::default();
            set_opacity_live(0.8, cx);
            assert_eq!(tab_bar_surface_opacity(cx), 0.8);
            assert_eq!(card_surface_opacity(cx), 0.8);
            assert_eq!(native_blur(cx), (BlurModeName::None, None));
        });
        cx.run_until_parked();
    }
}
