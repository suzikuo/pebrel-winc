//! Per-user default for messages that explicitly mention two or more members.

use crate::RawSettings;

/// What sending a multi-recipient message does by default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MultiMentionDefault {
    /// Notify every recipient and track one joint review before a single enqueue.
    #[default]
    Joint,
    /// Notify each recipient independently, without a joint review record.
    Separate,
}

impl MultiMentionDefault {
    pub const KEY: &'static str = "chat_multi_mention_default";

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Joint => "joint",
            Self::Separate => "separate",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Joint => "联合处理",
            Self::Separate => "分别通知",
        }
    }

    /// Missing or unreadable values fall back to 联合处理, including after upgrades
    /// where the preference was never saved.
    pub fn from_raw(raw: &RawSettings) -> Self {
        match raw.value(Self::KEY).map(|value| value.trim().to_ascii_lowercase()) {
            Some(value) if value == "separate" || value == "notify" => Self::Separate,
            _ => Self::Joint,
        }
    }

    /// Reads the saved per-user preference from `pebrel_settings.txt`.
    pub fn load() -> Self {
        Self::from_raw(&RawSettings::load())
    }

    pub fn updates(self) -> [(&'static str, String); 1] {
        [(Self::KEY, self.as_str().to_owned())]
    }

    /// Persists only this preference, preserving unrelated settings.
    pub fn persist(self) -> std::io::Result<()> {
        crate::persist_keys(&self.updates())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> MultiMentionDefault {
        MultiMentionDefault::from_raw(&RawSettings::from_text(text))
    }

    #[test]
    fn defaults_to_joint_for_first_use_and_upgrades() {
        assert_eq!(read(""), MultiMentionDefault::Joint);
        assert_eq!(read("theme=nord\n"), MultiMentionDefault::Joint);
        assert_eq!(read("chat_multi_mention_default=unknown\n"), MultiMentionDefault::Joint);
    }

    #[test]
    fn saved_separate_persists_and_round_trips() {
        assert_eq!(read("chat_multi_mention_default=separate\n"), MultiMentionDefault::Separate);
        assert_eq!(read("CHAT_MULTI_MENTION_DEFAULT=Separate\n"), MultiMentionDefault::Separate);
        let (key, value) = MultiMentionDefault::Separate.updates()[0].clone();
        assert_eq!((key, value.as_str()), (MultiMentionDefault::KEY, "separate"));
        let updated = crate::apply_updates("theme=nord\n", &MultiMentionDefault::Separate.updates());
        assert_eq!(read(&updated), MultiMentionDefault::Separate);
        let updated = crate::apply_updates(&updated, &MultiMentionDefault::Joint.updates());
        assert_eq!(read(&updated), MultiMentionDefault::Joint);
    }
}
