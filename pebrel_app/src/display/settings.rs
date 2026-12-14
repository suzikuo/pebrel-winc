//! Settings special tab for Nebula's runtime appearance and completion settings.
//!
//! Mirrors the `command_palette` split, but goes one step further: besides the
//! *model* (sections, hit-testing, geometry, and the `nebula_settings.txt`
//! runtime store) this module also owns the panel's *rendering* — both the
//! background [`push_quads`] and the [`draw_text`] labels — so the giant
//! `display::mod` no longer carries the settings UI. The input layer stays the
//! only place that mutates state, reaching the `Display` methods that wrap this
//! model; rendering reads a snapshot [`SettingsView`] handed in each frame.
//!
//! Being a descendant module of `display`, this file can freely use the parent's
//! private helpers (`contains_rect`, `truncate_tab_label`, `nebula_data_dir`,
//! `NebulaTheme::palette`, `AcceptKey`, …) via `super::` — no visibility
//! churn needed in `mod.rs`.

use unicode_width::UnicodeWidthChar;

use pebrel_terminal::vte::ansi::CursorShape;

use crate::config::UiConfig;
use crate::display::color::Rgb;
use crate::encrypted_backup::BackupSelection;
use crate::renderer::image::{BackgroundImageAlignment, BackgroundImageFit};
use crate::renderer::ui::{Rgba, UiQuad};
use crate::renderer::{GlyphCache, Renderer};

pub use super::background_color_model::BgPickerPart;
pub(crate) use super::background_color_model::{BACKGROUND_SWATCHES, hsv_to_rgb, rgb_to_hsv};
use super::keymap;
pub(crate) use super::network_proxy_model::{
    MANUAL_PROXY_PROTOCOL_OPTIONS, ManualProxyProtocol, ProxyTestStatus, manual_proxy_parts,
};
use super::ui::theme::Skin;
use super::ui::{icons, os_icons, surface, text_field, tokens, widgets};
use super::{
    AcceptKey, CompletionStyle, LanguagePreference, NebulaShell, NebulaTheme, SizeInfo, UiLanguage,
    chrome_settings_button_rect, contains_rect, nebula_data_dir, truncate_tab_label,
};

// Visual language: one flat panel color, one hairline, three text grays, ONE
// accent — hierarchy comes from typography and spacing. Every color is a
// [`Skin`] token from `display::theme` (single source of truth), so the page
// flips correctly between the light and dark theme families.

/// WebDAV 同步还处于内部迭代阶段。保留状态、持久化与后端实现，但在交互闭环
/// 完成前不向用户暴露入口；集中守门可避免绘制、命中和滚动高度各自遗漏。
const SHOW_WEBDAV_SYNC_SETTINGS: bool = false;

/// 备份页对用户开放（2026-08-13）：本地加密导出/恢复此前已完整，本次加上
/// 多协议远程备份（目录/WebDAV/S3/SFTP，见 `crate::backup_remote`）后闭环
/// 成立。恢复的可视化预览仍是后续增强，不再作为门禁。
const SHOW_BACKUP_SETTINGS: bool = true;

/// Sidebar sections of the settings panel. Deliberately small: only sections
/// with real functionality behind them are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NebulaSettingsSection {
    /// Themes, custom colors, wallpaper, cursor and window opacity.
    #[default]
    Appearance,
    /// Completion behaviour plus the raw `nebula_settings.txt` config file.
    Profiles,
    /// OpenAI-compatible AI providers and their OS-backed API keys.
    Providers,
    /// Saved SSH destinations and hidden-host recovery.
    Ssh,
    /// Outbound proxy policy for SSH connections.
    Proxy,
    /// Selection/clipboard behaviour (the 「交互」 page).
    Interaction,
    /// Read-only shortcut sheet + pointer to `[[keyboard.bindings]]` remapping.
    Keymap,
    /// Power-user switches (session residency on close, …).
    Advanced,
    /// Password-protected export and restore of Nebula-owned data.
    Backup,
}

impl NebulaSettingsSection {
    fn label(self, language: UiLanguage) -> &'static str {
        match self {
            Self::Appearance => language.pick("外观", "Appearance"),
            Self::Profiles => language.pick("配置文件", "Profiles"),
            Self::Providers => language.pick("供应商", "Providers"),
            Self::Ssh => "SSH",
            Self::Proxy => language.pick("网络", "Network"),
            Self::Interaction => language.pick("交互", "Interaction"),
            Self::Keymap => language.pick("按键映射", "Key bindings"),
            Self::Advanced => language.pick("高级", "Advanced"),
            Self::Backup => language.pick("备份", "Backup"),
        }
    }
}

fn nav_icon(section: NebulaSettingsSection) -> icons::SettingsNavIcon {
    match section {
        NebulaSettingsSection::Appearance => icons::SettingsNavIcon::Appearance,
        NebulaSettingsSection::Profiles => icons::SettingsNavIcon::Profiles,
        NebulaSettingsSection::Providers => icons::SettingsNavIcon::Providers,
        NebulaSettingsSection::Ssh => icons::SettingsNavIcon::Ssh,
        NebulaSettingsSection::Proxy => icons::SettingsNavIcon::Proxy,
        NebulaSettingsSection::Interaction => icons::SettingsNavIcon::Interaction,
        NebulaSettingsSection::Keymap => icons::SettingsNavIcon::Keymap,
        NebulaSettingsSection::Advanced => icons::SettingsNavIcon::Advanced,
        NebulaSettingsSection::Backup => icons::SettingsNavIcon::Backup,
    }
}

/// Shortcut sheet shown in 设置→按键映射. Editable rows live in
/// [`keymap::EDITABLE_ACTIONS`]; the read-only extras in
/// [`keymap::READONLY_ROWS`] (spec 002).

/// Which independently draggable opacity control is being adjusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsOpacityTarget {
    Terminal,
    BackgroundImage,
}

/// Which inline dropdown (combobox) is currently expanded. At most one at a
/// time; the option list floats over later rows instead of pushing them down.
/// 用户范式（2026-07-23）：凡是多选项的设置一律做成内嵌下拉框，
/// 不再用"点击循环切换"——所有选项必须先可见再选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsDropdown {
    Shell,
    Font,
    BackgroundFit,
    BackgroundAlignment,
    Language,
    Accept,
    CompletionStyle,
    CursorShape,
    TabReveal,
    /// 备份：远程备份协议（关闭/目录/WebDAV/S3/SFTP）。
    BackupProtocol,
    /// 代理：SSH 连接代理模式（关闭/系统/自定义）。
    SshProxyMode,
    /// 网络→指定代理→手动填写：地址协议（SOCKS5/SOCKS5H/HTTP）。
    SshProxyProtocol,
    /// 网络→指定代理→SSH 跳板：已保存主机的选择下拉。
    SshJumpHost,
    /// 外观密度（标准/紧凑）。
    Density,
    NewTabPosition,
    CellWidthMode,
    /// 背景色：色板网格 + 16 进制输入的专用浮层（不是通用行列表）。
    BackgroundColor,
}

pub(super) const BACKGROUND_FIT_OPTIONS: [BackgroundImageFit; 4] = [
    BackgroundImageFit::Fill,
    BackgroundImageFit::Uniform,
    BackgroundImageFit::UniformToFill,
    BackgroundImageFit::None,
];

pub(super) const BACKGROUND_ALIGNMENT_OPTIONS: [BackgroundImageAlignment; 9] = [
    BackgroundImageAlignment::TopLeft,
    BackgroundImageAlignment::Top,
    BackgroundImageAlignment::TopRight,
    BackgroundImageAlignment::Left,
    BackgroundImageAlignment::Center,
    BackgroundImageAlignment::Right,
    BackgroundImageAlignment::BottomLeft,
    BackgroundImageAlignment::Bottom,
    BackgroundImageAlignment::BottomRight,
];

pub(super) const LANGUAGE_OPTIONS: &[LanguagePreference] = LanguagePreference::ALL;

pub(super) const ACCEPT_OPTIONS: [AcceptKey; 3] =
    [AcceptKey::Both, AcceptKey::Tab, AcceptKey::Right];

pub(super) const COMPLETION_STYLE_OPTIONS: [CompletionStyle; 3] = CompletionStyle::ALL;

pub(super) const TAB_REVEAL_OPTIONS: [TabRevealMotion; 2] =
    [TabRevealMotion::Slide, TabRevealMotion::Instant];

/// 远程备份协议下拉的行序。`display` 的 `set_backup_protocol_option`
/// 按同一数组下标持久化，两侧永不错位。
pub(crate) const BACKUP_PROTOCOL_OPTIONS: [crate::backup_remote::BackupProtocol; 5] = [
    crate::backup_remote::BackupProtocol::Off,
    crate::backup_remote::BackupProtocol::Folder,
    crate::backup_remote::BackupProtocol::WebDav,
    crate::backup_remote::BackupProtocol::S3,
    crate::backup_remote::BackupProtocol::Sftp,
];

/// 下拉行序即为这里的顺序；连接时的真正决策在 `crate::ssh_proxy`。
pub(super) const SSH_PROXY_MODE_OPTIONS: [crate::ssh_proxy::ProxyMode; 3] = [
    crate::ssh_proxy::ProxyMode::Off,
    crate::ssh_proxy::ProxyMode::System,
    crate::ssh_proxy::ProxyMode::Custom,
];

fn ssh_proxy_mode_label(mode: crate::ssh_proxy::ProxyMode, language: UiLanguage) -> &'static str {
    match mode {
        crate::ssh_proxy::ProxyMode::Off => language.pick("不使用代理", "No proxy"),
        crate::ssh_proxy::ProxyMode::System => language.pick("跟随系统", "Follow system"),
        crate::ssh_proxy::ProxyMode::Custom => language.pick("自定义代理", "Custom proxy"),
    }
}

fn manual_proxy_protocol_label(
    protocol: ManualProxyProtocol,
    _language: UiLanguage,
) -> &'static str {
    super::network_proxy_model::manual_proxy_protocol_label(protocol)
}

/// 设置页的悬停层使用当前主题的 accent，而不是固定的灰色或另一套绿色。
/// 透明度在浅色/深色主题分别取值，保证两种底色上都只是轻微提示。
fn settings_skin(theme: NebulaTheme) -> Skin {
    let mut skin = theme.skin();
    let (hover_alpha, strong_alpha) = if skin.is_light { (22, 34) } else { (30, 46) };
    skin.hover = Rgba::new(skin.accent.r, skin.accent.g, skin.accent.b, hover_alpha);
    skin.hover_strong = Rgba::new(skin.accent.r, skin.accent.g, skin.accent.b, strong_alpha);
    skin
}

/// 网络页几何的动态输入：模式与子模式决定下方内容的种类与高度，覆盖行数
/// 决定「每主机覆盖」列表的高度。命中 / 绘制 / 滚动上限三方共用同一份，
/// 保证控件与点击区不漂移（组件化范式：几何同源）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ProxyChoice {
    Detected(usize),
    #[default]
    Manual,
    Jump,
    Command,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ProxyPaneState {
    pub mode: crate::ssh_proxy::ProxyMode,
    /// 指定代理列表当前选中项。发现项的下标对应 `local_proxies` 快照。
    pub choice: ProxyChoice,
    pub found_count: usize,
    pub scanning: bool,
    /// 设置了每主机链路覆盖的主机数（profiles.json 的 `proxy` 字段）。
    pub override_count: usize,
}

/// 按键映射页几何的动态输入：搜索过滤后的每组可见行数 + 冲突提示占位。
/// 数组与 [`keymap::GROUPS`] 对齐（长度由 keymap 侧测试锁定为 5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeymapPaneState {
    pub visible: [u8; 5],
    pub readonly_visible: u8,
    /// 是否显示冲突提示条（占一段版面，无冲突不留空洞）。
    pub clash: bool,
}

/// 每主机覆盖行的摘要：`direct` / `jump:` / 代理 URL → 人话。解析失败时
/// 原样展示——错值也该被看见，而不是被摘要藏起来。
pub(super) fn ssh_proxy_override_summary(value: &str, language: UiLanguage) -> String {
    let value = value.trim();
    if value.eq_ignore_ascii_case("direct") {
        return language.pick("不走代理", "Direct (no proxy)").to_owned();
    }
    match crate::ssh_proxy::ProxyLink::parse(value) {
        Ok(crate::ssh_proxy::ProxyLink::Jump(target)) => {
            format!(
                "{}{}{}",
                language.pick("SSH 跳板 · 经 ", "Jump host · via "),
                target,
                language.pick(" 转发", "")
            )
        },
        Ok(crate::ssh_proxy::ProxyLink::Server(server)) => {
            format!("{} · {}", language.pick("指定代理", "Custom proxy"), server.display())
        },
        Ok(crate::ssh_proxy::ProxyLink::Command(_)) => language
            .pick("自定义命令 · stdin/stdout 转发", "Custom command · stdin/stdout")
            .to_owned(),
        Err(_) => value.to_owned(),
    }
}

pub(super) const DENSITY_OPTIONS: [super::ui::tokens::Density; 2] =
    [super::ui::tokens::Density::Standard, super::ui::tokens::Density::Compact];
pub(super) const NEW_TAB_POSITION_OPTIONS: [NewTabPosition; 2] =
    [NewTabPosition::AfterCurrent, NewTabPosition::End];
pub(super) const CELL_WIDTH_MODE_OPTIONS: [CellWidthMode; 2] =
    [CellWidthMode::Compact, CellWidthMode::Relaxed];

/// Order mirrors the appearance page the user referenced.
pub(super) const CURSOR_SHAPE_OPTIONS: [CursorShape; 4] =
    [CursorShape::Beam, CursorShape::Underline, CursorShape::Block, CursorShape::HollowBlock];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TabRevealMotion {
    #[default]
    Slide,
    Instant,
}

impl TabRevealMotion {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "slide" => Some(Self::Slide),
            "instant" => Some(Self::Instant),
            _ => None,
        }
    }

    fn settings_value(self) -> &'static str {
        match self {
            Self::Slide => "slide",
            Self::Instant => "instant",
        }
    }
}

fn tab_reveal_label(motion: TabRevealMotion, language: UiLanguage) -> &'static str {
    match motion {
        TabRevealMotion::Slide => language.pick("滑动", "Slide"),
        TabRevealMotion::Instant => language.pick("立即", "Instant"),
    }
}

pub(super) fn density_label(
    density: super::ui::tokens::Density,
    language: UiLanguage,
) -> &'static str {
    match density {
        super::ui::tokens::Density::Standard => language.pick("标准", "Standard"),
        super::ui::tokens::Density::Compact => language.pick("紧凑", "Compact"),
    }
}

pub(super) fn density_parse(value: &str) -> Option<super::ui::tokens::Density> {
    match value.trim().to_ascii_lowercase().as_str() {
        "standard" => Some(super::ui::tokens::Density::Standard),
        "compact" => Some(super::ui::tokens::Density::Compact),
        _ => None,
    }
}

pub(super) fn density_settings_value(density: super::ui::tokens::Density) -> &'static str {
    match density {
        super::ui::tokens::Density::Standard => "standard",
        super::ui::tokens::Density::Compact => "compact",
    }
}

/// 新标签插入策略：真正创建标签时，新标签在标签顺序中的落点。
/// 上游兼容默认是紧邻当前标签之后。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum NewTabPosition {
    #[default]
    AfterCurrent,
    End,
}

impl NewTabPosition {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "after_current" => Some(Self::AfterCurrent),
            "end" => Some(Self::End),
            _ => None,
        }
    }

    fn settings_value(self) -> &'static str {
        match self {
            Self::AfterCurrent => "after_current",
            Self::End => "end",
        }
    }
}

fn new_tab_position_label(position: NewTabPosition, language: UiLanguage) -> &'static str {
    match position {
        NewTabPosition::AfterCurrent => language.pick("当前标签之后", "After current"),
        NewTabPosition::End => language.pick("列表末尾", "End"),
    }
}

/// 单元格宽度模式：终端把字体的非整数设计宽度转换为整像素列宽的方式。
/// 「紧凑」保持上游的向下取整并作为兼容默认；「宽松」采用最接近整数取整，
/// 补足向下取整丢掉的那一像素。它只影响列宽，不改变单元格高度、
/// 字形比例或原生界面排版。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CellWidthMode {
    #[default]
    Compact,
    Relaxed,
}

impl CellWidthMode {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "compact" => Some(Self::Compact),
            "relaxed" => Some(Self::Relaxed),
            _ => None,
        }
    }

    fn settings_value(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Relaxed => "relaxed",
        }
    }
}

fn cell_width_mode_label(mode: CellWidthMode, language: UiLanguage) -> &'static str {
    match mode {
        CellWidthMode::Compact => language.pick("紧凑", "Compact"),
        CellWidthMode::Relaxed => language.pick("宽松", "Relaxed"),
    }
}

pub(super) fn cursor_shape_label(shape: CursorShape, language: UiLanguage) -> &'static str {
    match shape {
        CursorShape::Beam => language.pick("条形（│）", "Bar (│)"),
        CursorShape::Underline => language.pick("下划线（_）", "Underscore (_)"),
        CursorShape::Block => language.pick("实心框（█）", "Filled box (█)"),
        CursorShape::HollowBlock => language.pick("空心框（□）", "Empty box (□)"),
        CursorShape::Hidden => language.pick("隐藏", "Hidden"),
    }
}

fn accept_label(accept: AcceptKey, language: UiLanguage) -> &'static str {
    match accept {
        AcceptKey::Right => language.pick("右方向键", "Right arrow"),
        AcceptKey::Tab => "Tab",
        AcceptKey::Both => language.pick("Tab 或右方向键", "Tab or Right arrow"),
    }
}

fn completion_style_label(style: CompletionStyle, language: UiLanguage) -> &'static str {
    language.completion_style_label(style)
}

fn backup_protocol_label(
    protocol: crate::backup_remote::BackupProtocol,
    language: UiLanguage,
) -> &'static str {
    use crate::backup_remote::BackupProtocol;
    match protocol {
        BackupProtocol::Off => language.pick("关闭", "Off"),
        BackupProtocol::Folder => language.pick("本地 / 网络目录", "Local / network folder"),
        BackupProtocol::WebDav => "WebDAV",
        BackupProtocol::S3 => language.pick("S3 兼容存储", "S3-compatible storage"),
        BackupProtocol::Sftp => language.pick("SFTP（SSH 主机）", "SFTP (SSH host)"),
    }
}

/// 远程备份输入行的标签（槽位语义随协议变化）。
fn backup_remote_field_label(
    protocol: crate::backup_remote::BackupProtocol,
    index: usize,
    language: UiLanguage,
) -> &'static str {
    use crate::backup_remote::BackupProtocol;
    match (protocol, index) {
        (BackupProtocol::Folder, 0) => language.pick("备份目录", "Backup folder"),
        (BackupProtocol::WebDav, 0) => language.pick("目录 URL", "Directory URL"),
        (BackupProtocol::WebDav, 1) => language.pick("用户名", "Username"),
        (BackupProtocol::WebDav, 2) => language.pick("WebDAV 密码", "WebDAV password"),
        (BackupProtocol::S3, 0) => "Endpoint",
        (BackupProtocol::S3, 1) => language.pick("区域", "Region"),
        (BackupProtocol::S3, 2) => language.pick("存储桶 / 前缀", "Bucket / prefix"),
        (BackupProtocol::S3, 3) => "Access Key",
        (BackupProtocol::S3, 4) => "Secret Key",
        (BackupProtocol::Sftp, 0) => language.pick("SSH 目标", "SSH destination"),
        (BackupProtocol::Sftp, 1) => language.pick("远端目录", "Remote directory"),
        _ => "",
    }
}

/// 远程备份输入框的空值占位示例。
fn backup_remote_field_placeholder(
    protocol: crate::backup_remote::BackupProtocol,
    index: usize,
    language: UiLanguage,
) -> &'static str {
    use crate::backup_remote::BackupProtocol;
    match (protocol, index) {
        (BackupProtocol::Folder, 0) => r"D:\Backups\Nebula 或 \\nas\share\nebula",
        (BackupProtocol::WebDav, 0) => "https://dav.example.com/nebula/",
        (BackupProtocol::WebDav, 1) => language.pick("WebDAV 用户名", "WebDAV username"),
        (BackupProtocol::S3, 0) => "https://s3.us-east-1.amazonaws.com",
        (BackupProtocol::S3, 1) => "us-east-1",
        (BackupProtocol::S3, 2) => "my-bucket/nebula",
        (BackupProtocol::S3, 3) => "AKIA…",
        (BackupProtocol::Sftp, 0) => "user@host[:port]",
        (BackupProtocol::Sftp, 1) => "/home/user/backups",
        _ => language.pick("未设置", "Not set"),
    }
}

/// 远程备份输入框的展示内容：`(文本, 是否占位, 列数)`。密文槽显示为掩码
/// 点；超宽截尾部（编辑总发生在末尾）。列数供 caret 定位。
fn backup_remote_input_display(
    view: &SettingsView,
    index: usize,
    max_cols: usize,
) -> (String, bool, usize) {
    let language = view.language;
    let protocol = view.backup_protocol;
    let secret = crate::backup_remote::secret_field(protocol) == Some(index);
    let raw = &view.backup_remote_inputs[index];
    if raw.is_empty() {
        let text = if secret && view.backup_remote_secret_set {
            language.pick("已保存（输入以更换）", "Saved (type to replace)").to_owned()
        } else {
            backup_remote_field_placeholder(protocol, index, language).to_owned()
        };
        return (text, true, 0);
    }
    if secret {
        let dots = raw.chars().count().min(24);
        return ("●".repeat(dots), false, dots);
    }
    let (text, cols) = text_tail(raw, max_cols);
    (text, false, cols)
}

fn language_label(preference: LanguagePreference, language: UiLanguage) -> &'static str {
    match preference {
        LanguagePreference::System => language.pick("跟随系统", "Follow system"),
        _ => preference.shared().native_name(),
    }
}

/// Hit result for the top-left Nebula settings affordance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsHit {
    None,
    Toggle,
    Panel,
    Nav(NebulaSettingsSection),
    Theme(NebulaTheme),
    Language(LanguagePreference),
    SystemThemeToggle,
    GhostToggle,
    AcceptCycle,
    /// Completion style combobox trigger + its expanded option rows.
    CompletionStyleCycle,
    CompletionStyleOption(usize),
    ShellCycle,
    StartupDirectory,
    StartupDirectoryClear,
    /// One of the expanded shell picker rows (index into detected_shells).
    ShellPickerRow(usize),
    FontCycle,
    /// Imported-font picker rows; the final row is always "导入字体…".
    FontPickerRow(usize),
    /// 字体弹层顶部的搜索框。点它是定位光标，不是关掉弹层。
    FontSearchField,
    /// Font-size spinner steppers on the "字号" row.
    FontSizeUp,
    FontSizeDown,
    /// Cursor group: shape dropdown + its option rows, and the blink toggle.
    CursorShapeDropdown,
    CursorShapeOption(usize),
    CursorBlinkToggle,
    /// 交互: copy-on-select toggle row.
    CopyOnSelectToggle,
    /// 交互: 拖拽调节左侧栏宽 / 右抽屉宽。开启走确认框（reflow 开销）。
    /// SSH HOSTS 分界高度不归它管，始终可拖。
    PanelResizeToggle,
    /// 交互: 全宽字形 bold run 用 Regular 字形（粗体提亮不加粗）。
    CjkBoldToggle,
    TabRevealDropdown,
    TabRevealOption(usize),
    DensityDropdown,
    DensityOption(usize),
    NewTabPositionDropdown,
    NewTabPositionOption(usize),
    CellWidthModeDropdown,
    CellWidthModeOption(usize),
    /// Language combobox trigger (options resolve to [`SettingsHit::Language`]).
    LanguageDropdown,
    /// Expanded dropdown option rows for the cycle-style settings.
    AcceptOption(usize),
    FitOption(usize),
    AlignOption(usize),
    /// Restore one address from the persistent hidden-host list.
    RestoreHiddenSsh(usize),
    /// SSH 主机行本体：不是可点动作，只承载 hover 底色并让右缘三枚图标显形。
    /// 2026-08-11 用户裁定：静态那一行只留身份信息，动作藏进 hover。
    SshHostRow(usize),
    /// SSH settings page: connect to a saved destination.
    SshHostConnect(usize),
    /// SSH settings page: edit a saved destination.
    SshHostEdit(usize),
    /// SSH settings page: delete a saved destination (config aliases are
    /// hidden instead — Nebula never edits ~/.ssh/config).
    SshHostDelete(usize),
    /// SSH settings page: re-read ~/.ssh/config immediately.
    SshImportConfig,
    /// SSH settings page: open the existing SSH editor for a new host.
    SshAddHost,
    /// AI provider management: preset/add, select, edit and persist actions.
    ProviderAdd,
    ProviderRow(usize),
    ProviderField(usize),
    ProviderSave,
    ProviderTest,
    ProviderDelete,
    ProviderEnableToggle(usize),
    ProviderCodexGoalsToggle,
    ProviderCodexRemoteToggle,
    ProviderApplyCodex,
    FetchToggle,
    PowerlineToggle,
    BlurToggle,
    OpacitySlider,
    BackgroundColor,
    /// 背景色浮层：真调色盘的饱和度/明度面（按下开始拖拽取色）。
    BackgroundSvPlane,
    /// 背景色浮层：色相横条。
    BackgroundHueBar,
    /// 背景色浮层：色板网格里的一格。
    BackgroundSwatch(usize),
    /// 背景色浮层：16 进制输入框。
    BackgroundHexInput,
    /// 背景色浮层内部的空白（吞掉点击且不关闭浮层）。
    BackgroundPopupPanel,
    BackgroundImage,
    BackgroundImageClear,
    BackgroundImageFit,
    BackgroundImageAlignment,
    BackgroundImageCoverChrome,
    BackgroundImageOpacitySlider,
    OpenConfigFile,
    ImportTerminal,
    Reset,
    /// 高级: keep the resident server (detach) on window close.
    KeepSessionToggle,
    /// 高级: 启动时恢复上次会话（也是崩溃恢复的总开关）。
    RestoreSessionToggle,
    /// 高级: 冷恢复时自动接续各 pane 里的 AI 对话（claude/codex resume）。
    ResumeAiToggle,
    /// 高级: 常驻系统托盘图标（agent 等待输入时变 attention 态）。
    TrayToggle,
    /// 高级→同步: 输入框（0=url 1=用户名 2=WebDAV 密码 3=E2E 口令）。
    SyncInput(usize),
    SyncAutoPullToggle,
    SyncPushButton,
    SyncPullButton,
    /// 代理→SSH 连接代理: 模式下拉触发行。
    SshProxyModeDropdown,
    SshProxyModeOption(usize),
    /// 网络页：按当前已提交设置执行一次真实出网测试。
    SshProxyTest,
    /// 网络→指定代理→手动填写：协议下拉。
    SshProxyProtocolDropdown,
    SshProxyProtocolOption(usize),
    /// 网络: 输入框（0=代理地址（手动填写展开行） 1=绕过列表）。
    SshProxyInput(usize),
    /// 网络→指定代理: 列表单选行（先是本机发现，随后是三种其他方式）。
    SshProxyLinkPick(usize),
    /// 网络→指定代理: 重新执行本机协议握手扫描。
    SshProxyRescan,
    /// 网络→指定代理→SSH 跳板: 主机下拉触发行。
    SshJumpHostDropdown,
    SshJumpHostOption(usize),
    /// 网络: 每主机覆盖行（值=覆盖列表下标），点击开该主机的编辑器。
    SshProxyOverrideEdit(usize),
    /// 按键映射: 页顶搜索框（过滤动作名与按键）。
    KeymapSearchField,
    /// 按键映射: one editable action row (click → capture a new combo).
    /// 值 = **可见槽位**（过滤后的顺序），chrome 经 display 映射回 flat 行。
    KeymapRow(usize),
    /// 按键映射: one read-only extras row. 不可点击，但 hover 得有着落——
    /// 2026-08-09 裁定：列表每一项都要轻量色变反馈，无位移。
    KeymapReadonlyRow(usize),
    BackupSelection(usize),
    BackupExport,
    BackupRestore,
    /// 备份→远程备份: 协议下拉触发行 + 展开的选项行。
    BackupProtocolCycle,
    BackupProtocolOption(usize),
    /// 备份→远程备份: 输入框（槽位语义随协议变化）。
    BackupRemoteField(usize),
    BackupRemotePush,
    BackupRemotePull,
}

/// Stable animation slots for the settings switches. Rendering and the shared
/// motion clock both use this mapping, so one switch can never borrow another
/// switch's thumb position while the pointer moves between rows.
pub(super) const SETTINGS_TOGGLE_COUNT: usize = 17;

pub(super) fn settings_toggle_slot(hit: SettingsHit) -> Option<usize> {
    Some(match hit {
        SettingsHit::SystemThemeToggle => 0,
        SettingsHit::GhostToggle => 1,
        SettingsHit::CursorBlinkToggle => 2,
        SettingsHit::CopyOnSelectToggle => 3,
        SettingsHit::PanelResizeToggle => 4,
        SettingsHit::CjkBoldToggle => 5,
        SettingsHit::FetchToggle => 6,
        SettingsHit::PowerlineToggle => 7,
        SettingsHit::BlurToggle => 8,
        SettingsHit::KeepSessionToggle => 9,
        SettingsHit::RestoreSessionToggle => 10,
        SettingsHit::SyncAutoPullToggle => 11,
        SettingsHit::BackgroundImageCoverChrome => 12,
        SettingsHit::ProviderCodexGoalsToggle => 13,
        SettingsHit::ProviderCodexRemoteToggle => 14,
        // 追加在尾部：槽位是稳定映射，重排会让开关借走彼此的动画状态。
        SettingsHit::ResumeAiToggle => 15,
        SettingsHit::TrayToggle => 16,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        CELL_WIDTH_MODE_OPTIONS, CellWidthMode, KeymapPaneState, NEW_TAB_POSITION_OPTIONS,
        NebulaSettingsSection, NewTabPosition, ProxyChoice, ProxyPaneState, SHOW_BACKUP_SETTINGS,
        SHOW_WEBDAV_SYNC_SETTINGS, STANDARD_ROW_ACTION_W, SettingsHit, TabRevealMotion, UiLanguage,
        advanced_content_end, background_color_popup, cell_width_mode_label, font_popup_row_count,
        font_popup_slot, new_tab_position_label, opacity_from_pointer, proxy_section_title_y,
        row_action_rect, settings_geometry, settings_hit, ssh_proxy_manual_controls,
        ssh_proxy_mode_control, ssh_proxy_test_button,
    };
    use crate::display::SizeInfo;
    use crate::display::ui::tokens::Density;
    use crate::display::ui::widgets;

    #[test]
    fn color_picker_popup_keeps_sv_hue_and_swatches_disjoint() {
        // 三个交互区不重叠：SV 面、色相条、第一格色板按序垂直排布。
        let size = SizeInfo::new(1280.0, 900.0, 8.0, 16.0, 0.0, 0.0, false);
        let geometry = settings_geometry(
            &size,
            1.0,
            (0.0, 0.0, 1280.0, 900.0),
            0.0,
            0,
            0,
            Density::Standard,
            ProxyPaneState::default(),
            KeymapPaneState::default(),
        );
        let popup = background_color_popup(&geometry, 1.0);
        assert!(popup.sv.1 + popup.sv.3 <= popup.hue.1);
        assert!(popup.hue.1 + popup.hue.3 <= popup.swatch[0].1);
        assert!(popup.swatch[11].1 + popup.swatch[11].3 <= popup.hex.1);
        // 全部落在面板内。
        assert!(popup.hex.1 + popup.hex.3 <= popup.rect.1 + popup.rect.3);
    }

    #[test]
    fn the_font_popup_reserves_its_first_row_for_the_search_field() {
        // 搜索框占掉第 0 行，选项整体下移一行。用「多算一行」而不是另开一套
        // 几何：弹层的定位、上下翻转与裁剪都还归 combobox_popup_rect 管。
        assert_eq!(font_popup_row_count(0), 1, "一个字体都没有时也要有搜索框");
        assert_eq!(font_popup_row_count(7), 8);

        assert_eq!(font_popup_slot(0), None, "第 0 行是搜索框，不是选项");
        assert_eq!(font_popup_slot(1), Some(0));
        assert_eq!(font_popup_slot(4), Some(3));
    }

    #[test]
    fn slider_pointer_maps_to_clamped_fraction() {
        let slider = (100.0, 20.0, 200.0, 36.0);
        assert_eq!(opacity_from_pointer(50.0, slider), 0.0);
        assert_eq!(opacity_from_pointer(100.0, slider), 0.0);
        assert_eq!(opacity_from_pointer(200.0, slider), 0.5);
        assert_eq!(opacity_from_pointer(300.0, slider), 1.0);
        assert_eq!(opacity_from_pointer(350.0, slider), 1.0);
    }

    #[test]
    fn hidden_webdav_group_does_not_extend_advanced_content() {
        assert!(!SHOW_WEBDAV_SYNC_SETTINGS);
        // SSH 已迁到独立页面；隐藏同步组不能继续把 Advanced 撑高。会话组
        // 现为 4 行：保留会话 / 恢复会话 / 恢复时接续 AI 对话（resume_ai）
        // / 常驻托盘图标（tray）。
        assert_eq!(advanced_content_end(146.0, 308.0, 44.0), 322.0);
    }

    #[test]
    fn backup_settings_entry_is_exposed_with_remote_destinations() {
        // 2026-08-13：远程备份（目录/WebDAV/S3/SFTP）接入后备份页开放。
        assert!(SHOW_BACKUP_SETTINGS);
    }

    #[test]
    fn backup_remote_actions_track_visible_field_count() {
        let size = SizeInfo::new(1600.0, 1000.0, 8.0, 16.0, 0.0, 0.0, false);
        let area = (0.0, 40.0, 1600.0, 960.0);
        let geometry = settings_geometry(
            &size,
            1.0,
            area,
            0.0,
            0,
            0,
            Density::Standard,
            ProxyPaneState::default(),
            KeymapPaneState::default(),
        );
        // 满配（S3 = 5 字段）时动作行与几何里的静态槽位重合。
        let full = super::backup_remote_actions_rect(&geometry, 1.0, 5);
        assert!((full.1 - geometry.backup_remote_actions.1).abs() < 0.5);
        // 字段更少的协议动作行上移，且始终排在最后一个可见行之后。
        let folder = super::backup_remote_actions_rect(&geometry, 1.0, 1);
        assert!(folder.1 < full.1);
        let first_field = geometry.backup_remote_fields[0];
        assert!(folder.1 >= first_field.1 + first_field.3);
    }

    #[test]
    fn tab_reveal_motion_defaults_compatibly_and_round_trips() {
        assert_eq!(TabRevealMotion::default(), TabRevealMotion::Slide);
        assert_eq!(TabRevealMotion::parse("slide"), Some(TabRevealMotion::Slide));
        assert_eq!(TabRevealMotion::parse("INSTANT"), Some(TabRevealMotion::Instant));
        assert_eq!(TabRevealMotion::parse("unknown").unwrap_or_default(), TabRevealMotion::Slide);
        for value in [TabRevealMotion::Slide, TabRevealMotion::Instant] {
            assert_eq!(TabRevealMotion::parse(value.settings_value()), Some(value));
        }
    }

    #[test]
    fn settings_actions_keep_their_hit_area_on_the_button() {
        let row = (100.0, 200.0, 500.0, 44.0);
        let button = row_action_rect(row, 1.0, STANDARD_ROW_ACTION_W);
        assert!(button.0 > row.0);
        assert!(button.0 + button.2 <= row.0 + row.2);
        assert!(!super::contains_rect(button, row.0 + 8.0, row.1 + row.3 * 0.5));
        assert!(
            super::contains_rect(button, button.0 + button.2 * 0.5, button.1 + button.3 * 0.5,)
        );

        let toggle = widgets::toggle_rect(row, 1.0);
        assert!(!super::contains_rect(toggle, row.0 + 8.0, row.1 + row.3 * 0.5));
        assert!(
            super::contains_rect(toggle, toggle.0 + toggle.2 * 0.5, toggle.1 + toggle.3 * 0.5,)
        );
    }

    #[test]
    fn profile_import_and_open_actions_share_one_width() {
        let import = row_action_rect((100.0, 200.0, 500.0, 44.0), 1.5, STANDARD_ROW_ACTION_W);
        let open = row_action_rect((100.0, 400.0, 500.0, 44.0), 1.5, STANDARD_ROW_ACTION_W);
        assert_eq!(import.2, open.2);
        assert_eq!(import.2, STANDARD_ROW_ACTION_W * 1.5);
    }

    #[test]
    fn settings_geometry_releases_navigation_width_before_stacking_rows() {
        let size = proxy_test_size();
        let geometry = |width| {
            settings_geometry(
                &size,
                1.0,
                (0.0, 0.0, width, 900.0),
                0.0,
                0,
                0,
                Density::Standard,
                ProxyPaneState::default(),
                KeymapPaneState::default(),
            )
        };

        let wide = geometry(1200.0);
        assert!(!wide.compact_nav);
        assert!(!wide.stacked_rows);
        assert_eq!(wide.sidebar.2, 196.0);

        let medium = geometry(800.0);
        assert!(medium.compact_nav);
        assert!(!medium.stacked_rows);
        assert_eq!(medium.sidebar.2, 64.0);
        assert!(medium.content.0 + medium.content.2 <= medium.popup.0 + medium.popup.2);

        let narrow = geometry(600.0);
        assert!(narrow.compact_nav);
        assert!(narrow.stacked_rows);
        assert!(narrow.shell.3 >= 72.0);
        let shell_control = widgets::combobox_rect(narrow.shell, 1.0);
        assert!(shell_control.0 >= narrow.shell.0);
        assert!(shell_control.0 + shell_control.2 <= narrow.shell.0 + narrow.shell.2);
        assert!(shell_control.1 > narrow.shell.1 + 24.0);
    }

    fn proxy_test_size() -> SizeInfo {
        SizeInfo::new(1400.0, 1000.0, 10.0, 20.0, 0.0, 0.0, false)
    }

    #[test]
    fn provider_geometry_tracks_every_persisted_custom_entry() {
        let size = proxy_test_size();
        let area = (0.0, 0.0, 1200.0, 1800.0);
        let provider_count = 14;
        let mut geometry = settings_geometry(
            &size,
            1.0,
            area,
            0.0,
            0,
            0,
            Density::Standard,
            ProxyPaneState::default(),
            KeymapPaneState::default(),
        );
        let old_field_y = geometry.provider_fields[0].1;
        super::fit_provider_rows(&mut geometry, provider_count);
        assert_eq!(geometry.provider_row_count, provider_count);
        assert_eq!(geometry.provider_fields[0].1, old_field_y + geometry.provider_row_h * 8.0);

        let last_row = (
            geometry.provider_row0.0,
            geometry.provider_row0.1 + 13.0 * geometry.provider_row_h,
            geometry.provider_row0.2,
            geometry.provider_row_h,
        );
        let hit = settings_hit(
            &size,
            1.0,
            area,
            last_row.0 + 20.0,
            last_row.1 + last_row.3 * 0.5,
            true,
            NebulaSettingsSection::Providers,
            0.0,
            None,
            0,
            0,
            0,
            0,
            0,
            Density::Standard,
            ProxyPaneState::default(),
            KeymapPaneState::default(),
            provider_count,
            Default::default(),
        );
        assert_eq!(hit, SettingsHit::ProviderRow(13));
    }

    /// 网络页收口成单张紧凑卡后的几何合同：只有**模式 = 自定义**才展开
    /// 地址行（撑高滚动区）；旧扫描/发现列表/覆盖行已经全部收成零尺寸，
    /// 绘制与命中都不得再消费它们——这条测试原来验证的是旧多组件布局，
    /// 重设计时一并改写。
    #[test]
    fn custom_proxy_mode_expands_the_card_and_legacy_scan_geometry_stays_zero() {
        let size = proxy_test_size();
        let area = (0.0, 0.0, 1200.0, 900.0);
        let custom = ProxyPaneState {
            mode: crate::ssh_proxy::ProxyMode::Custom,
            choice: ProxyChoice::Manual,
            found_count: 3,
            override_count: 2,
            ..Default::default()
        };
        let custom_geometry = settings_geometry(
            &size,
            1.0,
            area,
            0.0,
            0,
            4,
            Density::Standard,
            custom,
            KeymapPaneState::default(),
        );
        let off_geometry = settings_geometry(
            &size,
            1.0,
            area,
            0.0,
            0,
            4,
            Density::Standard,
            ProxyPaneState::default(),
            KeymapPaneState::default(),
        );
        // 自定义模式追加地址行，页面必须比关闭模式高。
        assert!(custom_geometry.proxy_h > off_geometry.proxy_h);
        // 展开行紧跟模式行之后。
        assert!(custom_geometry.ssh_proxy_expand.1 > custom_geometry.ssh_proxy_mode.1);
        // 旧结构零尺寸（即便 found/override 计数非零也不得复活）。
        for legacy in [
            custom_geometry.ssh_proxy_list,
            custom_geometry.ssh_proxy_scan_button,
            custom_geometry.ssh_proxy_scan_head,
            custom_geometry.ssh_proxy_found_row0,
            custom_geometry.ssh_proxy_override_row0,
            custom_geometry.ssh_proxy_other_rows[0],
        ] {
            assert_eq!((legacy.2, legacy.3), (0.0, 0.0), "legacy proxy geometry must stay zero");
        }
    }

    #[test]
    fn proxy_section_title_stays_above_the_test_banner() {
        let size = proxy_test_size();
        let geometry = settings_geometry(
            &size,
            1.0,
            (0.0, 0.0, 1200.0, 900.0),
            0.0,
            0,
            0,
            Density::Standard,
            ProxyPaneState::default(),
            KeymapPaneState::default(),
        );
        let title_y = proxy_section_title_y(geometry.ssh_proxy_test.1, 1.0);
        assert!(title_y >= geometry.content_top);
        assert!(title_y + 26.0 <= geometry.ssh_proxy_test.1);
    }

    /// 紧凑代理卡的命中合同：自定义模式下可点的只有模式下拉、协议下拉、
    /// 地址输入和出网测试按钮四个控件；旧扫描按钮/发现行是零尺寸幽灵几何，
    /// 永远命不中。原测试断言旧布局的 Rescan/LinkPick，重设计时一并改写。
    #[test]
    fn custom_proxy_hit_test_exposes_mode_protocol_address_and_test_only() {
        let size = proxy_test_size();
        let area = (0.0, 0.0, 1200.0, 900.0);
        let proxy = ProxyPaneState {
            mode: crate::ssh_proxy::ProxyMode::Custom,
            choice: ProxyChoice::Manual,
            found_count: 2,
            ..Default::default()
        };
        let geometry = settings_geometry(
            &size,
            1.0,
            area,
            0.0,
            0,
            4,
            Density::Standard,
            proxy,
            KeymapPaneState::default(),
        );
        let hit = |rect: (f32, f32, f32, f32)| {
            settings_hit(
                &size,
                1.0,
                area,
                rect.0 + rect.2 * 0.5,
                rect.1 + rect.3 * 0.5,
                true,
                NebulaSettingsSection::Proxy,
                0.0,
                None,
                0,
                0,
                0,
                0,
                4,
                Density::Standard,
                proxy,
                KeymapPaneState::default(),
                6,
                Default::default(),
            )
        };
        // 命中矩形与绘制矩形同源：用 hit-test 内部同款控件几何函数取靶。
        assert_eq!(
            hit(ssh_proxy_mode_control(geometry.ssh_proxy_mode, 1.0)),
            SettingsHit::SshProxyModeDropdown
        );
        let (protocol, address) = ssh_proxy_manual_controls(geometry.ssh_proxy_expand, 1.0);
        assert_eq!(hit(protocol), SettingsHit::SshProxyProtocolDropdown);
        assert_eq!(hit(address), SettingsHit::SshProxyInput(0));
        assert_eq!(
            hit(ssh_proxy_test_button(geometry.ssh_proxy_test, 1.0)),
            SettingsHit::SshProxyTest
        );
    }

    #[test]
    fn manual_proxy_expand_has_separate_protocol_and_address_hit_targets() {
        let size = proxy_test_size();
        let area = (0.0, 0.0, 1200.0, 900.0);
        let proxy = ProxyPaneState {
            mode: crate::ssh_proxy::ProxyMode::Custom,
            choice: ProxyChoice::Manual,
            found_count: 1,
            ..Default::default()
        };
        let geometry = settings_geometry(
            &size,
            1.0,
            area,
            0.0,
            0,
            4,
            Density::Standard,
            proxy,
            KeymapPaneState::default(),
        );
        let hit = |rect: (f32, f32, f32, f32)| {
            settings_hit(
                &size,
                1.0,
                area,
                rect.0 + rect.2 * 0.5,
                rect.1 + rect.3 * 0.5,
                true,
                NebulaSettingsSection::Proxy,
                0.0,
                None,
                0,
                0,
                0,
                0,
                4,
                Density::Standard,
                proxy,
                KeymapPaneState::default(),
                6,
                Default::default(),
            )
        };
        let (protocol, address) = ssh_proxy_manual_controls(geometry.ssh_proxy_expand, 1.0);
        assert_eq!(hit(protocol), SettingsHit::SshProxyProtocolDropdown);
        assert_eq!(hit(address), SettingsHit::SshProxyInput(0));
        assert!(protocol.0 + protocol.2 < address.0, "两个控件之间必须保留间距");
    }

    #[test]
    fn new_tab_position_defaults_compatibly_and_round_trips() {
        assert_eq!(NewTabPosition::default(), NewTabPosition::AfterCurrent);
        assert_eq!(NewTabPosition::parse("after_current"), Some(NewTabPosition::AfterCurrent));
        assert_eq!(NewTabPosition::parse("END"), Some(NewTabPosition::End));
        assert_eq!(
            NewTabPosition::parse("unknown").unwrap_or_default(),
            NewTabPosition::AfterCurrent
        );
        for value in [NewTabPosition::AfterCurrent, NewTabPosition::End] {
            assert_eq!(NewTabPosition::parse(value.settings_value()), Some(value));
        }
    }

    #[test]
    fn cell_width_mode_defaults_compatibly_and_round_trips() {
        assert_eq!(CellWidthMode::default(), CellWidthMode::Compact);
        assert_eq!(CellWidthMode::parse("compact"), Some(CellWidthMode::Compact));
        assert_eq!(CellWidthMode::parse("RELAXED"), Some(CellWidthMode::Relaxed));
        assert_eq!(CellWidthMode::parse("unknown").unwrap_or_default(), CellWidthMode::Compact);
        for value in [CellWidthMode::Compact, CellWidthMode::Relaxed] {
            assert_eq!(CellWidthMode::parse(value.settings_value()), Some(value));
        }
    }

    #[test]
    fn new_tab_position_dropdown_offers_both_choices_with_the_compatible_one_first() {
        // 列表顺序即下拉顺序，也是持久化索引的来源。把兼容默认放在首位是
        // 合同的一部分——重排这个数组会让升级用户的选择悄悄改变。
        assert_eq!(NEW_TAB_POSITION_OPTIONS.len(), 2);
        assert_eq!(NEW_TAB_POSITION_OPTIONS[0], NewTabPosition::default());
        assert_eq!(NEW_TAB_POSITION_OPTIONS[1], NewTabPosition::End);
        // 下拉与标签共用同一张表：每个选项都要能渲染出各自的文案。
        for option in NEW_TAB_POSITION_OPTIONS {
            assert!(!new_tab_position_label(option, UiLanguage::ZhCn).is_empty());
            assert!(!new_tab_position_label(option, UiLanguage::EnUs).is_empty());
        }
    }

    #[test]
    fn cell_width_mode_dropdown_offers_both_choices_with_the_compatible_one_first() {
        // 列表顺序即下拉顺序，也是持久化索引的来源；兼容默认必须排第一。
        assert_eq!(CELL_WIDTH_MODE_OPTIONS.len(), 2);
        assert_eq!(CELL_WIDTH_MODE_OPTIONS[0], CellWidthMode::default());
        assert_eq!(CELL_WIDTH_MODE_OPTIONS[1], CellWidthMode::Relaxed);
        for option in CELL_WIDTH_MODE_OPTIONS {
            assert!(!cell_width_mode_label(option, UiLanguage::ZhCn).is_empty());
            assert!(!cell_width_mode_label(option, UiLanguage::EnUs).is_empty());
        }
    }
}
