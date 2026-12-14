//! App-owned input types shared by the configuration model and UI frontends.
//!
//! These types describe binding data without exposing a windowing backend's
//! event types. Frontends convert their native input at the event boundary.

use bitflags::bitflags;

pub(crate) mod terminal;
#[cfg(feature = "legacy-shell")]
pub(crate) mod winit_compat;

bitflags! {
    /// Modifier keys stored in keyboard and mouse bindings.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct BindingModifiers: u8 {
        const SHIFT = 0b0001;
        const CONTROL = 0b0010;
        const ALT = 0b0100;
        const SUPER = 0b1000;
    }
}

/// Mouse button identity used by configurable bindings.
#[derive(Debug, Hash, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
pub enum BindingMouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other(u16),
}

/// A physical key identity used by a binding.
///
/// Codes are stored by their stable key name; unidentified native codes retain
/// their adapter supplied identity so event matching remains exact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingPhysicalKey {
    Code(String),
    Unidentified(String),
}

impl BindingPhysicalKey {
    pub fn code(code: impl Into<String>) -> Self {
        Self::Code(code.into())
    }
}

/// Logical key value used by a binding, independent of the frontend event type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingKeyValue {
    Named(String),
    Character(String),
    Unidentified(String),
    Dead(Option<char>),
}

impl BindingKeyValue {
    pub fn named(name: impl Into<String>) -> Self {
        Self::Named(name.into())
    }

    pub fn character(value: impl Into<String>) -> Self {
        Self::Character(value.into())
    }
}

/// Key location for matching bindings. `Any` matches both standard and numpad keys.
#[derive(Debug, Clone, Copy, Eq)]
pub enum KeyLocation {
    Standard,
    Numpad,
    Any,
}

impl PartialEq for KeyLocation {
    fn eq(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (_, Self::Any)
                | (Self::Any, _)
                | (Self::Standard, Self::Standard)
                | (Self::Numpad, Self::Numpad)
        )
    }
}

/// Backend-neutral trigger key stored in bindings and hints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindingKey {
    Scancode(BindingPhysicalKey),
    Keycode { key: BindingKeyValue, location: KeyLocation },
}

#[cfg(test)]
mod tests {
    use super::KeyLocation;

    #[test]
    fn any_key_location_matches_standard_and_numpad() {
        assert_eq!(KeyLocation::Any, KeyLocation::Standard);
        assert_eq!(KeyLocation::Standard, KeyLocation::Any);
        assert_eq!(KeyLocation::Any, KeyLocation::Numpad);
        assert_eq!(KeyLocation::Numpad, KeyLocation::Any);
        assert_ne!(KeyLocation::Standard, KeyLocation::Numpad);
    }
}
