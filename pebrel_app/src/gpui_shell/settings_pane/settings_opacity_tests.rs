//! The preference is exercised through the production switch and reset controls.
use super::*;
use crate::gpui_shell::settings_fixture::{
    SettingsBytesGuard, SettingsPaneHost, lock_theme_studio,
};
use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
use gpui_component::Root;
use pebrel_settings::ThemeName;

const TEST_SETTINGS: &str = "theme=Nord\nfollow_system_theme=0\nfont_size=15\n";

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx.debug_bounds(selector).unwrap_or_else(|| panic!("missing hitbox {selector}"));
    click_point(bounds.center(), cx);
}

fn click_point(point: gpui::Point<gpui::Pixels>, cx: &mut VisualTestContext) {
    cx.simulate_click(point, Modifiers::default());
    draw(cx);
}

fn press(key: &str, cx: &mut VisualTestContext) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    draw(cx);
}

fn open_settings(cx: &mut TestAppContext) -> (Entity<SettingsPane>, VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
        cx.set_global(crate::gpui_shell::config::Settings::load(ThemeName::Nord));
    });
    let mut pane = None;
    let (_, window) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| SettingsPane::new(window, cx));
        pane = Some(view.clone());
        let host = cx.new(|_| SettingsPaneHost { pane: view });
        Root::new(host, window, cx)
    });
    window.simulate_resize(size(px(1280.0), px(1000.0)));
    window.update(|window, _| window.activate_window());
    draw(window);
    (pane.unwrap(), (*window).clone())
}

#[gpui::test]
fn wallpaper_appearance_shows_preview_and_clears_only_the_image(cx: &mut TestAppContext) {
    let _lock = lock_theme_studio();
    let _settings = SettingsBytesGuard::capture();
    std::fs::create_dir_all(pebrel_settings::settings_dir()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("photo.png");
    image::RgbaImage::new(80, 40).save(&path).unwrap();
    std::fs::write(
        pebrel_settings::settings_path(),
        format!(
            "{TEST_SETTINGS}background_image={}\nbackground_image_fit=contain\n",
            path.display()
        ),
    )
    .unwrap();
    let (pane, mut window) = open_settings(cx);
    pane.update(&mut window, |pane, cx| {
        pane.active_section = 1;
        pane.appearance_section = Some(AppearanceSection::Background);
        crate::gpui_shell::wallpaper::refresh(cx);
        cx.notify();
    });
    draw(&mut window);
    assert!(window.debug_bounds("settings-wallpaper-preview").is_some());
    assert!(window.debug_bounds("settings-select-background_image_fit").is_some());
    click("nebula-switch-background_image_blur", &mut window);
    assert!(RuntimeSettings::load().background_image_blur);
    let reset = window.read(|cx| {
        format!(
            "setting-reset-{}",
            crate::gpui_shell::config::ui_language(cx).pick("背景图片", "Background image")
        )
    });
    let bounds = window.update(|window, _| window.debug_bounds_for_selector(&reset)).unwrap();
    click_point(bounds.center(), &mut window);
    assert!(window.debug_bounds("settings-wallpaper-preview").is_none());
    let runtime = RuntimeSettings::load();
    assert!(runtime.background_image.is_none());
    assert!(runtime.background_image_blur);
    assert_eq!(runtime.background_image_fit.as_deref(), Some("contain"));
    assert!(path.exists());
}

#[gpui::test]
fn settings_opacity_switch_supports_keyboard_mouse_and_reset(cx: &mut TestAppContext) {
    let _lock = lock_theme_studio();
    let _settings = SettingsBytesGuard::capture();
    std::fs::create_dir_all(pebrel_settings::settings_dir()).unwrap();
    std::fs::write(
        pebrel_settings::settings_path(),
        format!("{TEST_SETTINGS}opacity=0.3\ncustom=keep\n"),
    )
    .unwrap();
    let (pane, mut window) = open_settings(cx);
    pane.update(&mut window, |pane, cx| {
        pane.runtime = RuntimeSettings::load();
        pane.active_section = 1;
        pane.appearance_section = Some(AppearanceSection::Interface);
        cx.notify();
    });
    window.simulate_resize(size(px(1100.0), px(1200.0)));
    draw(&mut window);
    let selector = "nebula-switch-settings_follow_opacity";
    let bounds = window.debug_bounds(selector).expect("visible opacity choice");
    assert!(bounds.top() >= px(0.0) && bounds.bottom() <= px(1200.0));
    assert!(!RuntimeSettings::load().settings_follow_opacity);
    window.update(|window, cx| {
        pane.read(cx).select_of("blur").unwrap().read(cx).focus_handle(cx).focus(window, cx);
    });
    draw(&mut window);
    press("shift-tab", &mut window); // Background blur's details button.
    press("shift-tab", &mut window); // The preceding opacity switch.
    for enabled in [true, false] {
        press("space", &mut window);
        assert_eq!(RuntimeSettings::load().settings_follow_opacity, enabled);
        assert_eq!(
            pane.read_with(&window, |pane, _| pane.runtime.settings_follow_opacity),
            enabled
        );
        assert_eq!(
            window.read(|cx| cx
                .global::<crate::gpui_shell::config::Settings>()
                .settings_follow_opacity),
            enabled
        );
    }
    click(selector, &mut window);
    assert!(RuntimeSettings::load().settings_follow_opacity);
    let reset = window.read(|cx| {
        format!(
            "setting-reset-{}",
            crate::gpui_shell::config::ui_language(cx)
                .text(crate::i18n::Message::SettingsOpacityFollow)
        )
    });
    let reset_bounds = window.update(|window, _| window.debug_bounds_for_selector(&reset)).unwrap();
    click_point(reset_bounds.center(), &mut window);
    assert!(!RuntimeSettings::load().settings_follow_opacity);
    assert_eq!(RuntimeSettings::load().opacity, 0.3);
    assert!(
        std::fs::read_to_string(pebrel_settings::settings_path()).unwrap().contains("custom=keep")
    );
    assert!(window.update(|window, _| window.debug_bounds_for_selector(&reset)).is_none());

    window.simulate_resize(size(px(620.0), px(800.0)));
    draw(&mut window);
    let bounds = window.debug_bounds(selector).unwrap();
    window.simulate_event(gpui::ScrollWheelEvent {
        position: gpui::point(px(450.0), px(700.0)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(400.0) - bounds.center().y)),
        touch_phase: gpui::TouchPhase::Moved,
        modifiers: Modifiers::default(),
    });
    draw(&mut window);
    let bounds = window.debug_bounds(selector).unwrap();
    assert!(bounds.left() >= px(0.0) && bounds.right() <= px(620.0));
    assert!(bounds.top() >= px(0.0) && bounds.bottom() <= px(800.0));
    let padding = gpui::point(bounds.left() + px(1.0), bounds.top() + px(1.0));
    window.simulate_mouse_move(padding, None, Modifiers::default());
    window.simulate_mouse_down(padding, MouseButton::Left, Modifiers::default());
    draw(&mut window);
    assert!(!RuntimeSettings::load().settings_follow_opacity);
    window.simulate_mouse_up(padding, MouseButton::Left, Modifiers::default());
    draw(&mut window);
    assert!(RuntimeSettings::load().settings_follow_opacity);
    click(selector, &mut window);

    // Exercise a real failed save without changing permissions or user settings.
    let path = pebrel_settings::settings_path();
    let saved = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    click(selector, &mut window);
    let (visible, applied, notified) = window.update(|window, cx| {
        let root = window.root::<Root>().flatten().unwrap();
        (
            pane.read(cx).runtime.settings_follow_opacity,
            cx.global::<crate::gpui_shell::config::Settings>().settings_follow_opacity,
            !root.read(cx).notification.read(cx).notifications().is_empty(),
        )
    });
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, &saved).unwrap();
    assert!(!visible && !applied, "failed saves keep the committed choice");
    assert!(notified, "failed saves have visible feedback");
    assert_eq!(std::fs::read(&path).unwrap(), saved);
}

#[gpui::test]
fn settings_opacity_choice_fades_surfaces_and_keeps_text_and_popups_opaque(
    cx: &mut TestAppContext,
) {
    use crate::gpui_shell::{config::Settings, theme};
    use pebrel_settings::{RawSettings, RuntimeSettings};

    let _lock = lock_theme_studio();
    cx.update(|cx| {
        gpui_component::init(cx);
        for name in [ThemeName::Nord, ThemeName::NordLight] {
            let runtime = RuntimeSettings::from_raw(&RawSettings::default());
            cx.set_global(Settings::load_with_runtime(name, runtime));
            crate::gpui_shell::theme::apply_chrome_theme(cx);
            crate::gpui_shell::wallpaper::test_install_visual_effects(
                cx,
                1.0,
                pebrel_settings::BlurModeName::None,
            );
            let foreground = cx.theme().foreground;
            let default_card =
                design::settings_card(cx).style().background.as_ref().unwrap().color().unwrap();
            for enabled in [false, true] {
                cx.global_mut::<Settings>().settings_follow_opacity = enabled;
                for opacity in [1.0, 0.5, 0.0, 1.0] {
                    crate::gpui_shell::wallpaper::set_opacity_live(opacity, cx);
                    let expected = if enabled { opacity } else { 1.0 };
                    assert_eq!(
                        theme::settings_readability_bg(cx).a,
                        if enabled { 0.0 } else { 1.0 }
                    );
                    assert!((theme::settings_content_bg(cx).a - opacity).abs() < 1e-6);
                    assert_eq!(
                        theme::settings_card_fill(cx, Some(cx.theme().link.opacity(0.07))).a,
                        expected,
                    );
                    let mut card = design::settings_card(cx);
                    let background = card.style().background.as_ref().unwrap().color().unwrap();
                    assert_eq!(background, default_card.opacity(expected));
                    assert_eq!(background.is_transparent(), expected == 0.0);
                    assert_eq!(card.style().opacity, None, "children retain their opacity");
                    if expected == 0.0 {
                        assert!(
                            crate::gpui_shell::theme::settings_card_shadow(cx)
                                .iter()
                                .all(|shadow| shadow.color.a == 0.0)
                        );
                        assert_eq!(crate::gpui_shell::theme::settings_canvas_tint(cx).a, 0.0);
                    }
                    assert_eq!(crate::gpui_shell::theme::settings_panel_bg(cx).a, 1.0);
                    assert_eq!(cx.theme().foreground, foreground);
                }
            }
        }
    });
}
