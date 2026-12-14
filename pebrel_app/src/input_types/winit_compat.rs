use winit::keyboard::{Key, KeyLocation as WinitKeyLocation, PhysicalKey};

use super::{BindingKeyValue, BindingPhysicalKey, KeyLocation};

/// Convert a Winit logical key into the app-owned binding value.
pub(crate) fn binding_key_value_from_winit(key: &Key) -> BindingKeyValue {
    match key {
        Key::Named(named) => BindingKeyValue::named(format!("{named:?}")),
        Key::Character(value) => BindingKeyValue::character(value.as_str()),
        Key::Unidentified(native) => BindingKeyValue::Unidentified(format!("{native:?}")),
        Key::Dead(value) => BindingKeyValue::Dead(*value),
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
        let convert = binding_key_location_from_winit;
        assert!(matches!(convert(WinitKeyLocation::Standard), KeyLocation::Standard));
        assert!(matches!(convert(WinitKeyLocation::Left), KeyLocation::Any));
        assert!(matches!(convert(WinitKeyLocation::Right), KeyLocation::Any));
        assert!(matches!(convert(WinitKeyLocation::Numpad), KeyLocation::Numpad));
    }
}
