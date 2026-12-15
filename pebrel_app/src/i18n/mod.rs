mod format;

include!(concat!(env!("OUT_DIR"), "/translations.rs"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiLanguage {
    ZhCn,
}

impl UiLanguage {
    pub const fn code(self) -> &'static str {
        "zh-CN"
    }

    pub fn completion_style_label(
        self,
        style: pebrel_settings::CompletionStyleName,
    ) -> &'static str {
        use pebrel_settings::CompletionStyleName;
        self.text(match style {
            CompletionStyleName::Inline => Message::SettingsCompletionInline,
            CompletionStyleName::Popup => Message::SettingsCompletionPopup,
            CompletionStyleName::Hybrid => Message::SettingsCompletionHybrid,
        })
    }

    pub const fn text(self, message: Message) -> &'static str {
        MESSAGES[message as usize]
    }

    pub fn pick<'text>(self, zh_cn: &'text str, _: &str) -> &'text str {
        zh_cn
    }

    pub fn tr(self, key: &'static str) -> &'static str {
        message_id(key).map(|message| self.text(message)).unwrap_or(key)
    }

    pub fn format(self, message: Message, args: &[(&str, &str)]) -> String {
        format::substitute(self.text(message), args)
    }

    pub fn tr_args(self, key: &'static str, args: &[(&str, &str)]) -> String {
        format::substitute(self.tr(key), args)
    }
}

#[cfg(test)]
mod tests;
