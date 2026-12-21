//! Exact terminal key facts. Binding wildcard locations do not apply here.

use smol_str::SmolStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ElementState {
    Pressed,
    Released,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyLocation {
    Standard,
    Left,
    Right,
    Numpad,
}

#[derive(Clone, Debug)]
pub(crate) enum Key<S = SmolStr> {
    Named(NamedKey),
    Character(S),
    Dead(Option<char>),
    Unidentified,
}

impl Key {
    pub(crate) fn as_ref(&self) -> Key<&str> {
        match self {
            Self::Named(key) => Key::Named(*key),
            Self::Character(text) => Key::Character(text.as_str()),
            Self::Dead(value) => Key::Dead(*value),
            Self::Unidentified => Key::Unidentified,
        }
    }
}

/// Only keys with a terminal encoding need an identity here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NamedKey {
    Alt,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    AudioVolumeDown,
    AudioVolumeMute,
    AudioVolumeUp,
    Backspace,
    CapsLock,
    ContextMenu,
    Control,
    Delete,
    End,
    Enter,
    Escape,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    F25,
    F26,
    F27,
    F28,
    F29,
    F30,
    F31,
    F32,
    F33,
    F34,
    F35,
    Home,
    Hyper,
    Insert,
    MediaFastForward,
    MediaPause,
    MediaPlay,
    MediaPlayPause,
    MediaRecord,
    MediaRewind,
    MediaStop,
    MediaTrackNext,
    MediaTrackPrevious,
    Meta,
    NumLock,
    PageDown,
    PageUp,
    Pause,
    PrintScreen,
    ScrollLock,
    Shift,
    Space,
    Super,
    Tab,
}

/// Native facts captured before translation to text, including key-up events.
#[cfg(windows)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct RawKeyEventInfo {
    pub virtual_key: u16,
    pub scan_code: u8,
    pub repeat_count: u16,
    pub is_extended: bool,
    pub unicode_char: u16,
    pub control_key_state: u32,
}
