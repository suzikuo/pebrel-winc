use super::*;

/// 主题下拉（展示名 = 持久化名，与旧壳一致）。
pub(super) const THEME_VALUES: [&str; ThemeName::BUILTIN.len()] = ThemeName::BUILTIN_NAMES;

pub(super) const REPOSITORY_URL: &str = "https://github.com/Kuddev/pebrel";
pub(super) const BUG_REPORT_TEMPLATE: &str = "bug_report.yml";

/// 稳定路由只追加；视觉顺序独立放在 NAV_GROUPS，避免旧入口指向另一页。
pub(super) const MOBILE_SECTION: usize = 11;
pub(super) const PLUGINS_SECTION: usize = 12;
pub(super) const SKILLS_SECTION: usize = 13;
pub(super) const SECTION_IDS: [&str; 14] = [
    "application",
    "appearance",
    "profiles",
    "providers",
    "ssh",
    "network",
    "interaction",
    "keymap",
    "advanced",
    "backup",
    "agents",
    "mobile",
    "plugins",
    "skills",
];

/// Catalog search aliases for each stable section route. English and Chinese
/// remain searchable in every locale alongside the current language.
pub(super) const SECTION_SEARCH_TERMS: [crate::i18n::Message; 14] = [
    crate::i18n::Message::SettingsSearchTermsApplication,
    crate::i18n::Message::SettingsSearchTermsAppearance,
    crate::i18n::Message::SettingsSearchTermsProfiles,
    crate::i18n::Message::SettingsSearchTermsProviders,
    crate::i18n::Message::SettingsSearchTermsSsh,
    crate::i18n::Message::SettingsSearchTermsNetwork,
    crate::i18n::Message::SettingsSearchTermsInteraction,
    crate::i18n::Message::SettingsSearchTermsKeymap,
    crate::i18n::Message::SettingsSearchTermsAdvanced,
    crate::i18n::Message::SettingsSearchTermsBackup,
    crate::i18n::Message::SettingsSearchTermsAgents,
    crate::i18n::Message::SettingsSearchTermsMobile,
    crate::i18n::Message::SettingsSearchTermsPlugins,
    crate::i18n::Message::SettingsSearchTermsSkills,
];

/// 保留原来的分组展开顺序，组名不再渲染；数组里仍保存稳定的 [`SECTION_IDS`]
/// 下标，不复制设置状态或路由。
pub(super) const NAV_GROUPS: [(&str, &[usize]); 3] = [
    ("workspace", &[0, 1, 2, 10, PLUGINS_SECTION, SKILLS_SECTION, 6, 7]),
    ("connections", &[3, 4, 5, MOBILE_SECTION]),
    ("system", &[8, 9]),
];

pub(super) fn section_label(index: usize, language: crate::display::UiLanguage) -> &'static str {
    match SECTION_IDS.get(index).copied() {
        Some("application") => language.tr("settings.sidebar.application"),
        Some("appearance") => language.tr("settings.sidebar.appearance"),
        Some("profiles") => language.tr("settings.sidebar.profiles"),
        Some("providers") => language.tr("settings.sidebar.providers"),
        Some("ssh") => language.tr("settings.sidebar.ssh"),
        Some("network") => language.tr("settings.sidebar.network"),
        Some("interaction") => language.tr("settings.sidebar.interaction"),
        Some("keymap") => language.tr("settings.sidebar.keymap"),
        Some("advanced") => language.tr("settings.sidebar.advanced"),
        Some("backup") => language.tr("settings.sidebar.backup"),
        Some("agents") => language.text(crate::i18n::Message::SettingsSidebarAgents),
        Some("mobile") => language.text(crate::i18n::Message::MobileTitle),
        Some("plugins") => language.text(crate::i18n::Message::SettingsSidebarPlugins),
        Some("skills") => language.text(crate::i18n::Message::SettingsSidebarSkills),
        _ => "",
    }
}

pub(super) fn is_nav_section_visible(index: usize) -> bool {
    index < SECTION_IDS.len() && index != 3
}

pub(super) fn visible_nav_sections() -> impl Iterator<Item = usize> {
    NAV_GROUPS
        .iter()
        .flat_map(|(_, sections)| sections.iter().copied())
        .filter(|index| is_nav_section_visible(*index))
}

// 导航使用组件的小字号，与搜索菜单一致；尺寸是逻辑像素，由窗口统一处理 DPI。
pub(in crate::gpui_shell) const SETTINGS_NAV_WIDTH: f32 = 248.0;
pub(super) const SETTINGS_NAV_ROW_HEIGHT: f32 = 34.0;
pub(super) const SETTINGS_NAV_ICON_SIZE: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppearanceSection {
    Theme,
    Terminal,
    Cursor,
    Interface,
    Background,
    SidebarSpacing,
}

impl AppearanceSection {
    const ALL: [Self; 6] = [
        Self::Theme,
        Self::Terminal,
        Self::Cursor,
        Self::Interface,
        Self::Background,
        Self::SidebarSpacing,
    ];

    pub(super) fn label(self, language: crate::display::UiLanguage) -> &'static str {
        use crate::i18n::Message;
        language.text(match self {
            Self::Theme => Message::CommonTheme,
            Self::Terminal => Message::SettingsAppearanceTerminalAppearance,
            Self::Cursor => Message::CommonCursor,
            Self::Interface => Message::ThemeEditorPreviewInterface,
            Self::Background => Message::SettingsAppearanceCustomBackground,
            Self::SidebarSpacing => Message::SettingsSidebarSpacingTitle,
        })
    }
}

impl SettingsPane {
    pub(super) fn show_appearance_section(&self, section: AppearanceSection, cx: &App) -> bool {
        self.appearance_section.is_none_or(|shown| shown == section)
            || !self.settings_search_input.read(cx).value().trim().is_empty()
    }

    pub(super) fn appearance_navigation(
        &self,
        glass: Option<crate::gpui_shell::theme::GlassSurface>,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let language = crate::gpui_shell::config::ui_language(cx);
        let open = self.appearance_expanded;
        let active = self.active_section == 1;
        let theme = cx.theme();
        let parent_selected = active && (!open || self.appearance_section.is_none());
        let parent = Button::new("settings-appearance-toggle")
            .debug_selector(|| "settings-nav-1".to_owned())
            .w_full()
            .h(px(SETTINGS_NAV_ROW_HEIGHT))
            .ghost()
            .selected(parent_selected)
            .toggled(open)
            .label(section_label(1, language))
            .icon(IconName::Palette)
            .justify_start()
            .relative()
            .text_color(if parent_selected { theme.foreground } else { theme.muted_foreground })
            .child(
                h_flex().absolute().right_2().top_0().bottom_0().items_center().child(
                    Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                        .xsmall(),
                ),
            )
            .when_some(glass.filter(|_| parent_selected), |button, glass| glass.apply(button))
            .on_click(cx.listener(|pane, _, _, cx| {
                pane.appearance_expanded = pane.active_section != 1 || !pane.appearance_expanded;
                pane.active_section = 1;
                pane.about_sponsor_open = false;
                cx.notify();
            }));

        v_flex().mx_1().gap_1().child(parent).when(open, |group| {
            group.child(
                v_flex()
                    .ml(px(16.0))
                    .pl(px(9.0))
                    .gap(px(2.0))
                    .border_l_1()
                    .border_color(crate::gpui_shell::theme::settings_hairline(cx))
                    .children(AppearanceSection::ALL.into_iter().enumerate().map(
                        |(index, section)| {
                            let selected = active && self.appearance_section == Some(section);
                            Button::new(("settings-appearance-child", index))
                                .debug_selector(move || {
                                    format!("settings-appearance-child-{index}")
                                })
                                .label(section.label(language))
                                .w_full()
                                .h(px(28.0))
                                .small()
                                .justify_start()
                                .ghost()
                                .selected(selected)
                                .text_color(if selected {
                                    theme.foreground
                                } else {
                                    theme.muted_foreground
                                })
                                .when_some(glass.filter(|_| selected), |button, glass| {
                                    glass.apply(button)
                                })
                                .on_click(cx.listener(move |pane, _, _, cx| {
                                    pane.active_section = 1;
                                    pane.appearance_section = Some(section);
                                    pane.about_sponsor_open = false;
                                    cx.notify();
                                }))
                        },
                    )),
            )
        })
    }
}

// 正文分组与表单继续沿用现有几何节奏。
pub(super) const SETTINGS_GROUP_GAP: f32 = 32.0;
pub(super) const SETTINGS_GROUP_TITLE_HEIGHT: f32 = 26.0;
pub(super) const SETTINGS_GROUP_TITLE_GAP: f32 = 16.0;
pub(super) const SETTINGS_ROW_HEIGHT: f32 = 48.0;
pub(super) const SETTINGS_ROW_GAP: f32 = 8.0;
/// 标准设置选择器的实际宽度。字体输入与 Select 共用，避免同列控件漂移。
pub(super) const SETTINGS_SELECT_WIDTH: f32 = 220.0;

/// 列表/触发条上的展示名：族名偶尔带着导入文件后缀，界面上剥掉。
pub(super) fn font_display_name(name: &str) -> String {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    for ext in [".ttf", ".otf", ".ttc", ".otc", ".woff", ".woff2"] {
        if let Some(stem) = lower.strip_suffix(ext) {
            return trimmed[..stem.len()].to_owned();
        }
    }
    trimmed.to_owned()
}

/// 导航图标。
///
/// 统一走路径字符串而不是 `IconName`：绝大多数取 lucide 的现成图标，但
/// 「按键映射」在 lucide 里没有对应项（原来错挂成 `ALargeSmall`，那是字号
/// 图标），只能自带一枚——两种来源用同一个类型表达，调用点就不必分叉。
pub(super) fn section_icon(index: usize) -> SharedString {
    use gpui_component::IconNamed as _;
    match index {
        0 => crate::gpui_shell::assets::nav::LAYOUT_GRID.into(),
        1 => IconName::Palette.path(),
        2 => IconName::SquareTerminal.path(),
        3 => IconName::Bot.path(),
        4 => IconName::Network.path(),
        5 => IconName::Globe.path(),
        6 => crate::gpui_shell::assets::nav::MOUSE_POINTER.into(),
        7 => crate::gpui_shell::assets::nav::KEYMAP.into(),
        8 => crate::gpui_shell::assets::nav::SLIDERS.into(),
        9 => crate::gpui_shell::assets::backup::DRIVE.into(),
        10 => IconName::Bot.path(),
        MOBILE_SECTION => crate::gpui_shell::assets::nav::PHONE.into(),
        PLUGINS_SECTION => crate::gpui_shell::assets::nav::PUZZLE.into(),
        SKILLS_SECTION => IconName::BookOpen.path(),
        _ => IconName::Inbox.path(),
    }
}

pub(super) fn chrome_theme(theme: ThemeName) -> crate::display::NebulaTheme {
    crate::gpui_shell::theme::chrome_theme(theme)
}

pub(super) fn rgb_hsla(r: u8, g: u8, b: u8) -> Hsla {
    GpuiRgba { r: f32::from(r) / 255.0, g: f32::from(g) / 255.0, b: f32::from(b) / 255.0, a: 1.0 }
        .into()
}

pub(super) fn query_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[(byte >> 4) as usize]));
            encoded.push(char::from(HEX[(byte & 0x0f) as usize]));
        }
    }
    encoded
}

/// GitHub issue form 预填合同：模板、版本、平台、安装来源
/// 和诊断摘要都来自当前运行实例，用户只需补充复现步骤与实际表现。
pub(super) fn issue_url() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let platform = match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        _ => "Other",
    };
    let install_source = if cfg!(debug_assertions) {
        "Built from source (cargo build / cargo run)"
    } else {
        "GitHub Release (.msi / .exe / portable archive)"
    };
    let build = if cfg!(debug_assertions) { "debug" } else { "release" };
    let logs = format!(
        "Reported from {} Settings ({} {version}).\n\nPlatform: {} {}\nBuild: {build}",
        crate::brand::NAME,
        crate::brand::NAME,
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    let params = [
        ("template", BUG_REPORT_TEMPLATE),
        ("title", "[Bug] "),
        ("version", version),
        ("platform", platform),
        ("install_source", install_source),
        ("logs", logs.as_str()),
    ]
    .into_iter()
    .map(|(key, value)| format!("{key}={}", query_component(value)))
    .collect::<Vec<_>>()
    .join("&");
    format!("{REPOSITORY_URL}/issues/new?{params}")
}

impl SettingsPane {
    pub(super) fn render_nav(
        &self,
        background: Hsla,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        let language = crate::gpui_shell::config::ui_language(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        // 选中底直接取 workspace 侧栏那一枚 token。两处都是"当前在哪"的
        // 指示，中间只隔着一条 hairline，用两种蓝会读成两套系统。
        let active_bg = theme.sidebar_accent;
        let active_fg = theme.sidebar_accent_foreground;
        let active_icon = theme.primary;
        let foreground = theme.foreground;
        let hover_bg = crate::gpui_shell::theme::settings_hover_bg(cx, false);
        let glass = crate::gpui_shell::theme::selection_glass(cx);
        // 返回入口和分类共用紧凑菜单尺寸；字号与搜索框一致，不继承终端配置字号。
        let nav = v_flex()
            .debug_selector(|| "settings-sidebar".to_owned())
            .w(px(SETTINGS_NAV_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(background)
            .px_2()
            .pt(px(12.0))
            .pb(px(8.0))
            .gap(px(2.0))
            .text_sm()
            .line_height(px(20.0))
            .opacity(if self.wallpaper_peeking() { 0.16 } else { 1.0 })
            .child(
                div()
                    .id("settings-back")
                    .mx_1()
                    .mb(px(10.0))
                    .h(px(SETTINGS_NAV_ROW_HEIGHT))
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(muted)
                    .hover(move |item| item.bg(hover_bg).text_color(foreground))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsPaneEvent::Close)))
                    .child(Icon::new(IconName::ArrowLeft).size(px(SETTINGS_NAV_ICON_SIZE)))
                    .child(language.pick("返回工作区", "Back to workspace")),
            )
            .child(self.render_nav_search(window, cx));
        let searching = !self.settings_search_input.read(cx).value().trim().is_empty();
        let mut items = v_flex().w_full().gap(px(2.0));
        let mut previous_group = None;
        for ix in self.matching_settings_sections(cx) {
            let group = NAV_GROUPS.iter().position(|(_, sections)| sections.contains(&ix));
            if !searching && previous_group.is_some() && previous_group != group {
                items = items.child(div().h(px(10.0)).flex_shrink_0());
            }
            previous_group = group;
            if ix == 1 && !searching {
                items = items.child(self.appearance_navigation(glass, cx));
                continue;
            }
            let active = ix == self.active_section;
            items = items.child(
                div()
                    .id(("settings-nav", ix))
                    .debug_selector(move || format!("settings-nav-{ix}"))
                    .px(px(10.0))
                    .ml_1()
                    .mr_1()
                    .h(px(SETTINGS_NAV_ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .rounded_md()
                    .cursor_pointer()
                    // 选中态同时改变底色、墨色和字重，余光扫过也能确认当前位置。
                    .font_weight(if active {
                        gpui::FontWeight::MEDIUM
                    } else {
                        gpui::FontWeight::NORMAL
                    })
                    .when_some(glass, |item, glass| {
                        if active { glass.apply(item) } else { glass.reserve(item) }
                    })
                    .when(active, |item| {
                        item.text_color(active_fg).when(glass.is_none(), |item| item.bg(active_bg))
                    })
                    .when(!active, |item| item.text_color(muted).hover(|s| s.bg(hover_bg)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_section = ix;
                        this.about_sponsor_open = false;
                        cx.notify();
                    }))
                    .child(
                        Icon::default()
                            .path(section_icon(ix))
                            .size(px(SETTINGS_NAV_ICON_SIZE))
                            .flex_shrink_0()
                            .text_color(if active { active_icon } else { muted }),
                    )
                    .child(section_label(ix, language)),
            );
        }
        nav.child(div().flex_1().min_h_0().overflow_y_scrollbar().child(items))
            .child(
                Button::new("settings-restore-defaults")
                    .icon(IconName::Undo2)
                    .label(language.pick("恢复默认设置", "Restore defaults"))
                    .ghost()
                    .small()
                    .w_full()
                    .h(px(SETTINGS_NAV_ROW_HEIGHT))
                    .justify_start()
                    .px_3()
                    .text_color(muted)
                    .tooltip(language.pick("恢复设置与快捷键；保留 SSH 主机、凭据和历史，并备份原设置。", "Restores settings and shortcuts. Keeps SSH hosts, credentials and history, and backs up current settings."))
                    .on_click(cx.listener(|this, _, window, cx| this.confirm_reset_all_settings(window, cx))),
            )
            .into_any_element()
    }
}
