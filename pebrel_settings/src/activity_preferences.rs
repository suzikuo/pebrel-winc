//! Per-user reminder toggles for the Teams activity journal (B12).
//!
//! The toggles only gate the top-bar capsule broadcast/warning; the backend
//! keeps recording every category and the timeline always shows the full page.

use crate::RawSettings;

/// Which activity categories may drive the Teams capsule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActivityReminderToggles {
    /// Blocking/throttling alerts (`alert`): quota pauses, approvals, recovery.
    pub alert: bool,
    /// Cache invalidation / cold starts (`cache`).
    pub cache: bool,
    /// Context resets and compaction (`reset_compact`).
    pub reset_compact: bool,
    /// Automatic keepalive refreshes (`keepalive`).
    pub keepalive: bool,
    /// Agent configuration changes (`agent`).
    pub agent: bool,
}

impl Default for ActivityReminderToggles {
    fn default() -> Self {
        Self { alert: true, cache: true, reset_compact: true, keepalive: true, agent: true }
    }
}

impl ActivityReminderToggles {
    pub const KEY: &'static str = "teams_activity_reminders";

    fn fields(&self) -> [(&'static str, bool); 5] {
        [
            ("alert", self.alert),
            ("cache", self.cache),
            ("reset_compact", self.reset_compact),
            ("keepalive", self.keepalive),
            ("agent", self.agent),
        ]
    }

    /// Missing, unreadable or partial values fall back to the all-on default so
    /// upgrades never silence blocking alerts, including after the preference
    /// was never saved.
    pub fn from_raw(raw: &RawSettings) -> Self {
        let mut toggles = Self::default();
        let Some(raw_value) = raw.value(Self::KEY) else { return toggles };
        for token in raw_value.split(',') {
            let Some((name, value)) = token.split_once('=') else { continue };
            let enabled = matches!(value.trim(), "1" | "true" | "on");
            match name.trim().to_ascii_lowercase().as_str() {
                "alert" => toggles.alert = enabled,
                "cache" => toggles.cache = enabled,
                "reset_compact" => toggles.reset_compact = enabled,
                "keepalive" => toggles.keepalive = enabled,
                "agent" => toggles.agent = enabled,
                _ => {},
            }
        }
        toggles
    }

    /// Reads the saved per-user preference from `pebrel_settings.txt`.
    pub fn load() -> Self {
        Self::from_raw(&RawSettings::load())
    }

    pub fn updates(&self) -> [(&'static str, String); 1] {
        let encoded = self
            .fields()
            .iter()
            .map(|(name, enabled)| format!("{name}={}", if *enabled { 1 } else { 0 }))
            .collect::<Vec<_>>()
            .join(",");
        [(Self::KEY, encoded)]
    }

    /// Persists only this preference, preserving unrelated settings.
    pub fn persist(&self) -> std::io::Result<()> {
        crate::persist_keys(&self.updates())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> ActivityReminderToggles {
        ActivityReminderToggles::from_raw(&RawSettings::from_text(text))
    }

    #[test]
    fn defaults_to_all_categories_on_for_first_use_and_upgrades() {
        assert_eq!(read(""), ActivityReminderToggles::default());
        assert_eq!(read("theme=nord\n"), ActivityReminderToggles::default());
        // A partial value keeps the other categories on the safe default.
        assert_eq!(
            read("teams_activity_reminders=alert=0\n"),
            ActivityReminderToggles { alert: false, ..ActivityReminderToggles::default() }
        );
    }

    #[test]
    fn saved_toggles_round_trip_and_ignore_unknown_names() {
        assert_eq!(
            read("teams_activity_reminders=ALERT=0,cache=0,reset_compact=1,keepalive=0,agent=0\n"),
            ActivityReminderToggles {
                alert: false,
                cache: false,
                reset_compact: true,
                keepalive: false,
                agent: false,
            }
        );
        let saved = ActivityReminderToggles { cache: false, ..ActivityReminderToggles::default() };
        let (key, value) = saved.updates()[0].clone();
        assert_eq!(key, ActivityReminderToggles::KEY);
        let updated = crate::apply_updates("theme=nord\n", &saved.updates());
        assert!(updated.contains("theme=nord"));
        assert_eq!(read(&updated), saved);
        assert_eq!(read(&updated), read(&format!("{key}={value}\n")));
        // Unknown names never flip a default.
        assert_eq!(
            read("teams_activity_reminders=quota=0,unknown=1\n"),
            ActivityReminderToggles::default()
        );
    }
}
