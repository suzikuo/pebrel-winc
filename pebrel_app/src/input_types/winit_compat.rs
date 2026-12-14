use serde::Deserialize;
use serde::de::IntoDeserializer;
use serde::de::value::Error as ValueError;
use winit::keyboard::{Key, KeyLocation as WinitKeyLocation, NamedKey, PhysicalKey};
use winit::platform::scancode::PhysicalKeyExtScancode;

use super::{BindingKey, BindingKeyValue, BindingPhysicalKey, KeyLocation};

/// Convert a Winit logical key into the app-owned binding value.
pub(crate) fn binding_key_value_from_winit(key: &Key) -> BindingKeyValue {
    match key {
        Key::Named(named) => BindingKeyValue::named(format!("{named:?}")),
        Key::Character(value) => BindingKeyValue::character(value.as_str()),
        Key::Unidentified(native) => BindingKeyValue::Unidentified(format!("{native:?}")),
        Key::Dead(value) => BindingKeyValue::Dead(*value),
    }
}

/// Parse a named or dead key name through Winit's complete key vocabulary.
pub(crate) fn binding_key_value_from_winit_name(name: &str) -> Result<BindingKeyValue, ValueError> {
    if name.starts_with("Dead") {
        let key = Key::deserialize(name.into_deserializer())?;
        Ok(binding_key_value_from_winit(&key))
    } else {
        let named = NamedKey::deserialize(name.into_deserializer())?;
        Ok(BindingKeyValue::named(format!("{named:?}")))
    }
}

/// Convert a Winit physical key into the app-owned binding identity.
pub(crate) fn binding_physical_key_from_winit(key: PhysicalKey) -> BindingPhysicalKey {
    match key {
        PhysicalKey::Code(code) => BindingPhysicalKey::Code(format!("{code:?}")),
        PhysicalKey::Unidentified(native) => {
            BindingPhysicalKey::Unidentified(format!("{native:?}"))
        },
    }
}

/// Decode numeric config bindings through one platform-specific scancode path.
pub(crate) fn binding_key_from_scancode(scancode: u32) -> BindingKey {
    BindingKey::Scancode(binding_physical_key_from_winit(PhysicalKey::from_scancode(scancode)))
}

/// Map frontend key positions into the app-owned matching behavior.
pub(crate) fn binding_key_location_from_winit(location: WinitKeyLocation) -> KeyLocation {
    match location {
        WinitKeyLocation::Standard => KeyLocation::Standard,
        WinitKeyLocation::Left | WinitKeyLocation::Right => KeyLocation::Any,
        WinitKeyLocation::Numpad => KeyLocation::Numpad,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use winit::keyboard::{KeyCode, NamedKey};

    #[test]
    fn logical_and_physical_key_names_convert_without_frontend_types_in_the_model() {
        assert_eq!(
            binding_key_value_from_winit(&Key::Named(NamedKey::AudioVolumeUp)),
            BindingKeyValue::named("AudioVolumeUp")
        );
        assert_eq!(
            binding_physical_key_from_winit(PhysicalKey::Code(KeyCode::Digit1)),
            BindingPhysicalKey::code("Digit1")
        );
    }

    #[test]
    fn winit_locations_keep_standard_and_numpad_distinct_and_sides_wildcarded() {
        assert_eq!(
            binding_key_location_from_winit(WinitKeyLocation::Standard),
            KeyLocation::Standard
        );
        assert_eq!(binding_key_location_from_winit(WinitKeyLocation::Left), KeyLocation::Any);
        assert_eq!(binding_key_location_from_winit(WinitKeyLocation::Right), KeyLocation::Any);
        assert_eq!(binding_key_location_from_winit(WinitKeyLocation::Numpad), KeyLocation::Numpad);
    }
}
