//! App-owned input types shared by the configuration model and UI frontends.
//!
//! These types describe binding data without exposing a windowing backend's
//! event types. Frontends convert their native input at the event boundary.

use bitflags::bitflags;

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
