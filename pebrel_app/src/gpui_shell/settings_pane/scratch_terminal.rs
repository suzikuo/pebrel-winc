use super::appearance::FontSizeTarget;
use super::keymap::SCRATCH_TERMINAL_KEYMAP_ROW;
use super::*;
use crate::i18n::Message;
use pebrel_settings::{ScratchPlacement, ScratchTerminal};

impl SettingsPane {
    pub(super) fn scratch_terminal_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let language = crate::gpui_shell::config::ui_language(cx);
        let settings = &self.runtime.scratch_terminal;
        let clashes = self.keymap_clashes(language, true);
        let capturing = self.keymap_capture == Some(SCRATCH_TERMINAL_KEYMAP_ROW);
        let shortcut_display = crate::display::keymap::display_stored_combo(&settings.shortcut);
        let shortcut_custom = settings.shortcut != ScratchTerminal::DEFAULT_SHORTCUT;
        let cap_text = if capturing {
            if self.keymap_capture_preview.is_empty() {
                language.text(Message::SettingsKeymapPressANewKey).to_owned()
            } else {
                format!("{}…", self.keymap_capture_preview)
            }
        } else {
            shortcut_display
        };
        let shortcut_control = h_flex()
            .items_center()
            .gap_1()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("scratch-terminal-shortcut-capture")
                    .debug_selector(|| "scratch-terminal-shortcut-capture".into())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            if this.keymap_capture == Some(SCRATCH_TERMINAL_KEYMAP_ROW) {
                                this.keymap_capture = None;
                                this.keymap_capture_preview.clear();
                            } else {
                                this.keymap_capture = Some(SCRATCH_TERMINAL_KEYMAP_ROW);
                                this.keymap_capture_preview.clear();
                                window.focus(&this.focus_handle, cx);
                            }
                            cx.notify();
                        }),
                    )
                    .child(self.keymap_keycap(
                        &cap_text,
                        shortcut_custom,
                        clashes.scratch,
                        capturing,
                        cx,
                    )),
            )
            .child(
                Button::new("scratch-terminal-shortcut-clear")
                    .debug_selector(|| "scratch-terminal-shortcut-clear".into())
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .cursor_pointer()
                    .tooltip(language.text(Message::SettingsKeymapClear))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.keymap_clear_custom(SCRATCH_TERMINAL_KEYMAP_ROW, cx);
                    })),
            )
            .child(
                Button::new("scratch-terminal-shortcut-reset")
                    .debug_selector(|| "scratch-terminal-shortcut-reset".into())
                    .ghost()
                    .small()
                    .icon(IconName::Redo2)
                    .cursor_pointer()
                    .tooltip(language.text(Message::SettingsKeymapRestore))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.keymap_reset_binding(SCRATCH_TERMINAL_KEYMAP_ROW, cx);
                    })),
            );
        let mut placement = h_flex().flex_wrap().gap_1();
        for (value, label) in ScratchPlacement::ALL.into_iter().zip([
            Message::ScratchPlacementDocked,
            Message::ScratchPlacementBottom,
            Message::ScratchPlacementRight,
        ]) {
            placement = placement.child(
                Button::new(value.settings_value())
                    .debug_selector(move || format!("scratch-placement-{}", value.settings_value()))
                    .small()
                    .outline()
                    .selected(settings.placement == value)
                    .label(language.text(label))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.save_scratch_setting(
                            ScratchTerminal::PLACEMENT,
                            value.settings_value().into(),
                            window,
                            cx,
                        );
                    })),
            );
        }
        let mut sizes = h_flex().flex_wrap().gap_1();
        for size in ScratchTerminal::SIZES {
            sizes = sizes.child(
                Button::new(("scratch-size", size as usize))
                    .debug_selector(move || format!("scratch-size-{size}"))
                    .small()
                    .outline()
                    .selected(settings.size == size)
                    .label(format!("{size}%"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.save_scratch_setting(
                            ScratchTerminal::SIZE,
                            format!("{size}"),
                            window,
                            cx,
                        );
                    })),
            );
        }
        self.group(language.text(Message::ScratchTerminalTitle), cx)
            .when_some(clashes.scratch_note, |group, note| {
                group.child(Alert::warning("scratch-shortcut-clash-warning", note).small())
            })
            .child(self.maybe_marked(
                ScratchTerminal::SHORTCUT,
                language.text(Message::ScratchShortcut),
                language.text(Message::ScratchShortcutHelp),
                shortcut_control,
                cx,
            ))
            .child(self.maybe_marked(
                ScratchTerminal::PLACEMENT,
                language.text(Message::ScratchPlacement),
                "",
                placement,
                cx,
            ))
            .child(self.maybe_marked(
                ScratchTerminal::SIZE,
                language.text(Message::ScratchSize),
                "",
                sizes,
                cx,
            ))
            .child(self.font_size_row(FontSizeTarget::Scratch, cx))
            .child(self.switch_row(
                ScratchTerminal::INHERIT_DIRECTORY,
                language.text(Message::ScratchInheritDirectory),
                language.text(Message::ScratchInheritDirectoryHelp),
                settings.inherit_directory,
                cx,
            ))
            .child(self.switch_row(
                ScratchTerminal::ESCAPE_TO_HIDE,
                language.text(Message::ScratchEscape),
                language.text(Message::ScratchEscapeHelp),
                settings.escape_to_hide,
                cx,
            ))
    }

    pub(super) fn save_scratch_setting(
        &mut self,
        key: &'static str,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self.try_persist(&[(key, value)], cx) {
            let language = crate::gpui_shell::config::ui_language(cx);
            crate::gpui_shell::toast::toast(
                window,
                cx,
                crate::gpui_shell::toast::ToastKind::Warning,
                language.format(Message::SettingsSaveFailed, &[("error", &format!("{error}"))]),
            );
        }
    }
}

#[cfg(all(test, feature = "gpui-test-support"))]
mod tests {
    use super::super::plugins::PluginsState;
    use super::*;
    use crate::gpui_shell::settings_fixture::{
        SettingsBytesGuard, SettingsPaneHost, lock_theme_studio,
    };
    use crate::plugins::Grant;
    use crate::plugins::install::Library;

    #[gpui::test]
    fn scratch_terminal_shortcut_captures_clears_and_resets_from_plugins_card(
        cx: &mut gpui::TestAppContext,
    ) {
        let _fixture_guard = lock_theme_studio();
        let _settings_guard = SettingsBytesGuard::capture();
        pebrel_settings::persist_keybinds(&[]).unwrap();

        let source = tempfile::tempdir().unwrap();
        let manifest = include_str!("../../../examples/plugins/scratch-terminal/plugin.toml");
        std::fs::write(source.path().join("plugin.toml"), manifest).unwrap();
        let config = tempfile::tempdir().unwrap();
        let plugins_root = config.path().join("plugins");
        let themes_root = config.path().join("themes");
        let library = Library::new(&plugins_root);
        library.install(source.path(), &[Grant::WorkspaceUi]).unwrap();
        let mut listing = Some(Ok(library.list().unwrap()));

        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(crate::gpui_shell::config::Settings::load(ThemeName::Nord));
        });

        let mut pane_out = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let pane = cx.new(|cx| SettingsPane::new(window, cx));
            pane.update(cx, |pane, cx| {
                pane.active_section = PLUGINS_SECTION;
                pane.plugins = PluginsState::with_roots(plugins_root.clone(), themes_root.clone());
                pane.plugins.listing = listing.take();
                pane.persist(
                    &[(ScratchTerminal::SHORTCUT, ScratchTerminal::DEFAULT_SHORTCUT.into())],
                    cx,
                );
            });
            pane_out = Some(pane.clone());
            let host = cx.new(|_| SettingsPaneHost { pane });
            gpui_component::Root::new(host, window, cx)
        });
        let pane = pane_out.unwrap();
        cx.simulate_resize(gpui::size(px(1280.0), px(900.0)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });

        let capture = cx
            .debug_bounds("scratch-terminal-shortcut-capture")
            .expect("scratch shortcut capture control is rendered");
        cx.simulate_click(capture.center(), gpui::Modifiers::default());
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.keymap_capture),
            Some(SCRATCH_TERMINAL_KEYMAP_ROW)
        );

        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("ctrl-shift-j").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert_eq!(pane.read_with(cx, |pane, _| pane.keymap_capture), None);
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.runtime.scratch_terminal.shortcut.clone()),
            "ctrl+shift+j"
        );
        assert_eq!(
            pebrel_settings::RuntimeSettings::load().scratch_terminal.shortcut,
            "ctrl+shift+j"
        );

        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let clear = cx
            .debug_bounds("scratch-terminal-shortcut-clear")
            .expect("clear button is rendered");
        cx.simulate_click(clear.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.runtime.scratch_terminal.shortcut.clone()),
            ""
        );
        assert_eq!(pebrel_settings::RuntimeSettings::load().scratch_terminal.shortcut, "");

        let reset = cx
            .debug_bounds("scratch-terminal-shortcut-reset")
            .expect("reset button is rendered");
        cx.simulate_click(reset.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.runtime.scratch_terminal.shortcut.clone()),
            ScratchTerminal::DEFAULT_SHORTCUT
        );
        assert_eq!(
            pebrel_settings::RuntimeSettings::load().scratch_terminal.shortcut,
            ScratchTerminal::DEFAULT_SHORTCUT
        );
    }
}
