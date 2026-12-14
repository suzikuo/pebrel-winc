//! Legacy shell adapter for the shared terminal encoder.

use smol_str::SmolStr;
use winit::event::{ElementState as State, KeyEvent};
use winit::keyboard::{Key as EventKey, KeyLocation as Location, NamedKey as Named};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
#[cfg(windows)]
use winit::platform::windows::KeyEventExtWindows;

use super::terminal_input::KeyInput;
#[cfg(windows)]
use crate::input_types::terminal::RawKeyEventInfo;
use crate::input_types::terminal::{ElementState, Key, KeyLocation, NamedKey};

impl From<&KeyEvent> for KeyInput {
    fn from(event: &KeyEvent) -> Self {
        Self {
            logical_key: terminal_key(&event.logical_key),
            state: match event.state {
                State::Pressed => ElementState::Pressed,
                State::Released => ElementState::Released,
            },
            location: terminal_location(event.location),
            repeat: event.repeat,
            key_without_modifiers: terminal_key(&event.key_without_modifiers()),
            text_with_all_modifiers: event.text_with_all_modifiers().map(SmolStr::new),
            #[cfg(windows)]
            raw: {
                let raw = KeyEventExtWindows::raw_key_event(event);
                RawKeyEventInfo {
                    virtual_key: raw.virtual_key,
                    scan_code: raw.scan_code,
                    repeat_count: raw.repeat_count,
                    is_extended: raw.is_extended,
                    unicode_char: raw.unicode_char,
                    control_key_state: raw.control_key_state,
                }
            },
        }
    }
}

fn terminal_location(location: Location) -> KeyLocation {
    match location {
        Location::Standard => KeyLocation::Standard,
        Location::Left => KeyLocation::Left,
        Location::Right => KeyLocation::Right,
        Location::Numpad => KeyLocation::Numpad,
    }
}

fn terminal_key(key: &EventKey) -> Key {
    let named = match key {
        EventKey::Named(named) => named,
        EventKey::Character(text) => return Key::Character(text.clone()),
        EventKey::Dead(value) => return Key::Dead(*value),
        EventKey::Unidentified(_) => return Key::Unidentified,
    };
    Key::Named(match named {
        Named::Alt => NamedKey::Alt,
        Named::ArrowDown => NamedKey::ArrowDown,
        Named::ArrowLeft => NamedKey::ArrowLeft,
        Named::ArrowRight => NamedKey::ArrowRight,
        Named::ArrowUp => NamedKey::ArrowUp,
        Named::AudioVolumeDown => NamedKey::AudioVolumeDown,
        Named::AudioVolumeMute => NamedKey::AudioVolumeMute,
        Named::AudioVolumeUp => NamedKey::AudioVolumeUp,
        Named::Backspace => NamedKey::Backspace,
        Named::CapsLock => NamedKey::CapsLock,
        Named::ContextMenu => NamedKey::ContextMenu,
        Named::Control => NamedKey::Control,
        Named::Delete => NamedKey::Delete,
        Named::End => NamedKey::End,
        Named::Enter => NamedKey::Enter,
        Named::Escape => NamedKey::Escape,
        Named::F1 => NamedKey::F1,
        Named::F2 => NamedKey::F2,
        Named::F3 => NamedKey::F3,
        Named::F4 => NamedKey::F4,
        Named::F5 => NamedKey::F5,
        Named::F6 => NamedKey::F6,
        Named::F7 => NamedKey::F7,
        Named::F8 => NamedKey::F8,
        Named::F9 => NamedKey::F9,
        Named::F10 => NamedKey::F10,
        Named::F11 => NamedKey::F11,
        Named::F12 => NamedKey::F12,
        Named::F13 => NamedKey::F13,
        Named::F14 => NamedKey::F14,
        Named::F15 => NamedKey::F15,
        Named::F16 => NamedKey::F16,
        Named::F17 => NamedKey::F17,
        Named::F18 => NamedKey::F18,
        Named::F19 => NamedKey::F19,
        Named::F20 => NamedKey::F20,
        Named::F21 => NamedKey::F21,
        Named::F22 => NamedKey::F22,
        Named::F23 => NamedKey::F23,
        Named::F24 => NamedKey::F24,
        Named::F25 => NamedKey::F25,
        Named::F26 => NamedKey::F26,
        Named::F27 => NamedKey::F27,
        Named::F28 => NamedKey::F28,
        Named::F29 => NamedKey::F29,
        Named::F30 => NamedKey::F30,
        Named::F31 => NamedKey::F31,
        Named::F32 => NamedKey::F32,
        Named::F33 => NamedKey::F33,
        Named::F34 => NamedKey::F34,
        Named::F35 => NamedKey::F35,
        Named::Home => NamedKey::Home,
        Named::Hyper => NamedKey::Hyper,
        Named::Insert => NamedKey::Insert,
        Named::MediaFastForward => NamedKey::MediaFastForward,
        Named::MediaPause => NamedKey::MediaPause,
        Named::MediaPlay => NamedKey::MediaPlay,
        Named::MediaPlayPause => NamedKey::MediaPlayPause,
        Named::MediaRecord => NamedKey::MediaRecord,
        Named::MediaRewind => NamedKey::MediaRewind,
        Named::MediaStop => NamedKey::MediaStop,
        Named::MediaTrackNext => NamedKey::MediaTrackNext,
        Named::MediaTrackPrevious => NamedKey::MediaTrackPrevious,
        Named::Meta => NamedKey::Meta,
        Named::NumLock => NamedKey::NumLock,
        Named::PageDown => NamedKey::PageDown,
        Named::PageUp => NamedKey::PageUp,
        Named::Pause => NamedKey::Pause,
        Named::PrintScreen => NamedKey::PrintScreen,
        Named::ScrollLock => NamedKey::ScrollLock,
        Named::Shift => NamedKey::Shift,
        Named::Space => NamedKey::Space,
        Named::Super => NamedKey::Super,
        Named::Tab => NamedKey::Tab,
        // Unsupported names still carry their native Win32 record.
        _ => return Key::Unidentified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_locations_preserve_side_and_keypad() {
        assert!(matches!(terminal_location(Location::Standard), KeyLocation::Standard));
        assert!(matches!(terminal_location(Location::Left), KeyLocation::Left));
        assert!(matches!(terminal_location(Location::Right), KeyLocation::Right));
        assert!(matches!(terminal_location(Location::Numpad), KeyLocation::Numpad));
    }

    #[test]
    fn legacy_keys_keep_text_and_composition_distinct() {
        let text = EventKey::Character("e\u{301}".into());
        assert!(matches!(terminal_key(&text).as_ref(), Key::Character("e\u{301}")));
        assert!(matches!(terminal_key(&EventKey::Dead(None)), Key::Dead(None)));
        assert!(matches!(terminal_key(&EventKey::Named(Named::F35)), Key::Named(NamedKey::F35)));
        assert!(matches!(terminal_key(&EventKey::Named(Named::Help)), Key::Unidentified));
    }
}
