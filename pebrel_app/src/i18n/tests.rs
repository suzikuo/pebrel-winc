use super::{Message, UiLanguage};

#[test]
fn chinese_lookup_preserves_unknown_keys_and_format_arguments() {
    let zh = UiLanguage::ZhCn;
    assert_eq!(zh.text(Message::SettingsSidebarNetwork), "网络");
    assert_eq!(zh.tr("settings.sidebar.network"), "网络");
    assert_eq!(zh.tr("missing.message.id"), "missing.message.id");
    assert_eq!(zh.pick("打开", "Open"), zh.text(Message::CommonOpen));
    assert!(zh.format(Message::FilesDeleteTitle, &[("name", "{name}.txt")]).contains("{name}.txt"));
}
