//! Stable visual identity for group members.
//!
//! Avatar initials and color are derived only from the immutable member id, so
//! the same member keeps the same badge across chat messages, rosters, mention
//! picker, rejoining and new sessions without persisting UI-only state.

use super::*;

/// Fixed hues spread around the wheel. The index comes from a mixed hash of the
/// id; the order keeps common same-role ids (dev / temp-dev-workbuddy) apart.
const AVATAR_HUES: [f32; 12] = [
    208.0, 24.0, 160.0, 328.0, 270.0, 92.0, 42.0, 188.0, 300.0, 132.0, 356.0, 244.0,
];

fn hash_member_id(id: &str) -> u32 {
    let mut hash = 2166136261u32;
    for byte in id.trim().bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(16777619);
    }
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x7feb352d);
    hash ^= hash >> 15;
    hash = hash.wrapping_mul(0x846ca68b);
    hash ^ (hash >> 16)
}

/// Compact initials taken from the id tokens, never from the shared role label.
pub(super) fn avatar_text(id: &str) -> String {
    let id = id.trim();
    if id.is_empty() {
        return "?".to_owned();
    }
    let tokens: Vec<&str> = id
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.len() >= 2 {
        let initials: String =
            tokens.iter().take(2).filter_map(|token| token.chars().next()).collect();
        if !initials.is_empty() {
            return initials.to_uppercase();
        }
    }
    let token = tokens.first().copied().unwrap_or(id);
    token.chars().take(2).collect::<String>().to_uppercase()
}

/// Deterministic badge color; fixed lightness keeps white initials readable.
pub(super) fn avatar_color(id: &str) -> gpui::Hsla {
    let index = (hash_member_id(id) as usize) % AVATAR_HUES.len();
    gpui::hsla(AVATAR_HUES[index] / 360.0, 0.60, 0.30, 1.0)
}

pub(super) fn avatar(id: &str, size: f32) -> gpui::Div {
    let initials = avatar_text(id);
    let font_size = if initials.chars().count() > 1 {
        (size * 0.38).max(8.0)
    } else {
        (size * 0.44).max(9.0)
    };
    div()
        .flex_shrink_0()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(avatar_color(id))
        .text_color(gpui::white())
        .text_size(px(font_size))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(initials)
}
