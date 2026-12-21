//! Store application notices as outcomes so a cached result follows the UI language.
//! Command output and user content remain verbatim.

use crate::i18n::{Message, UiLanguage};

#[derive(Clone, Debug)]
pub(crate) enum PanelNotice {
    Raw(String),
    DirectoryUnavailable,
    FollowingDirectory,
    CommandFailed(String),
    TaskStartFailed(String),
    PathUnavailable,
    DeleteFailed(String),
    IgnoreAdded(String),
    IgnoreRemoved(String),
    IgnorePresent(String),
    IgnoreVisible(String),
    IgnoreFailed(String),
}

impl Default for PanelNotice {
    fn default() -> Self {
        Self::Raw(String::new())
    }
}

impl From<String> for PanelNotice {
    fn from(value: String) -> Self {
        Self::Raw(value)
    }
}

impl From<&str> for PanelNotice {
    fn from(value: &str) -> Self {
        Self::Raw(value.to_owned())
    }
}

impl PanelNotice {
    pub(super) fn text(&self, language: UiLanguage) -> String {
        match self {
            Self::Raw(text) => text.clone(),
            Self::DirectoryUnavailable => {
                language.text(Message::VcsDirectoryUnavailable).to_owned()
            },
            Self::FollowingDirectory => language.text(Message::VcsFollowingDirectory).to_owned(),
            Self::CommandFailed(program) => {
                language.format(Message::VcsCommandFailed, &[("program", program)])
            },
            Self::TaskStartFailed(error) => {
                language.format(Message::VcsTaskStartFailed, &[("error", error)])
            },
            Self::PathUnavailable => language.text(Message::FilesPathUnavailable).to_owned(),
            Self::DeleteFailed(error) => {
                language.format(Message::FilesDeleteFailed, &[("error", error)])
            },
            Self::IgnoreAdded(entry) => {
                language.format(Message::FilesIgnoreAdded, &[("entry", entry)])
            },
            Self::IgnoreRemoved(entry) => {
                language.format(Message::FilesIgnoreRemoved, &[("entry", entry)])
            },
            Self::IgnorePresent(entry) => {
                language.format(Message::FilesIgnorePresent, &[("entry", entry)])
            },
            Self::IgnoreVisible(entry) => {
                language.format(Message::FilesIgnoreVisible, &[("entry", entry)])
            },
            Self::IgnoreFailed(error) => {
                language.format(Message::FilesIgnoreFailed, &[("error", error)])
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_notices_use_chinese() {
        let notice = PanelNotice::FollowingDirectory;
        assert_eq!(notice.text(UiLanguage::ZhCn), "所选目录不可用，已跟随当前目录");
        assert_eq!(PanelNotice::CommandFailed("git".into()).text(UiLanguage::ZhCn), "git 失败");
    }

    #[test]
    fn external_errors_and_placeholder_like_arguments_are_preserved() {
        let stderr = "fatal: 无法读取 分支/{error}";
        for language in &[UiLanguage::ZhCn] {
            assert_eq!(PanelNotice::Raw(stderr.into()).text(*language), stderr);
        }
        let notice = PanelNotice::TaskStartFailed("OS error: {program}".into());
        assert!(notice.text(UiLanguage::ZhCn).contains("OS error: {program}"));
    }
}
