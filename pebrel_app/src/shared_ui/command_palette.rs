//! Command palette (`Ctrl+Shift+P`): a fuzzy-searchable launcher for every
//! Nebula action — the discoverable entry point for features whose shortcuts
//! are hard to remember.
//!
//! This module owns only the shared model: the action list, the query/selection
//! state, fuzzy filtering, and the popup layout maths. The GPUI shell renders
//! it, and execution stays with the shell's input and workspace layer.

use std::path::PathBuf;

use super::ui::geometry as layout_geometry;
use super::{NebulaTheme, SizeInfo, UiLanguage};
use crate::config::ui_config::Profile;
use crate::shell_detect::DetectedShell;
use unicode_width::UnicodeWidthChar;

#[path = "command_palette/catalog.rs"]
mod catalog;
use catalog::ITEMS;

/// A dynamic quick-launch row: a config profile (launched by index) or a
/// detected shell (spec carried inline). Built fresh on every menu open.
#[derive(Debug, Clone)]
enum ProfileRow {
    /// Config profile at this index — routed through `TabRequest::NewProfile`.
    Config { label: String, hint: String, search: String, profile: Profile },
    /// Detected shell — routed through `TabRequest::NewShell`. `hint` is the
    /// program path, shown dimmed — the familiar profile-menu layout.
    Shell { label: String, hint: String, search: String, shell: DetectedShell },
}

impl ProfileRow {
    fn label(&self) -> &str {
        match self {
            Self::Config { label, .. } | Self::Shell { label, .. } => label,
        }
    }

    fn hint(&self) -> &str {
        match self {
            Self::Config { hint, .. } => hint,
            Self::Shell { hint, .. } => hint,
        }
    }

    fn search(&self) -> &str {
        match self {
            Self::Config { search, .. } | Self::Shell { search, .. } => search,
        }
    }

    /// Leading Nerd Font glyph. Detected shells carry their own; config
    /// profiles get a generic launch mark.
    fn icon(&self) -> &'static str {
        match self {
            Self::Shell { shell, .. } => shell.icon(),
            Self::Config { profile, .. } => profile
                .shell_id
                .as_deref()
                .map(crate::shell_detect::icon_for_id)
                .unwrap_or("\u{ea60}"),
        }
    }

    /// Stable shell id for the full-color brand icon lookup, or `""` for
    /// config profiles (which have no brand asset and keep their glyph).
    fn color_id(&self) -> &str {
        match self {
            Self::Shell { shell, .. } => &shell.id,
            Self::Config { profile, .. } => profile.shell_id.as_deref().unwrap_or(""),
        }
    }

    fn is_shell(&self) -> bool {
        matches!(self, Self::Shell { .. } | Self::Config { .. })
    }
}

/// An SSH destination shown by the launcher. The display label may be a saved
/// alias while `host` remains the exact launch payload.
#[derive(Debug, Clone)]
struct SshRow {
    label: String,
    hint: String,
    search: String,
    host: String,
    /// Same persisted id used by Settings -> SSH and the sidebar. Keeping the
    /// id on the row avoids a second host-name heuristic in the launcher.
    icon_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherFilter {
    All,
    Ssh,
    Shell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LauncherGroup {
    Recommended,
    Shell,
    Ssh,
}

impl LauncherGroup {
    fn label(self, language: super::UiLanguage) -> &'static str {
        match self {
            Self::Recommended => language.pick("推荐", "Recommended"),
            Self::Shell => language.pick("所有 Shell", "All shells"),
            Self::Ssh => language.pick("SSH 主机", "SSH hosts"),
        }
    }
}

impl LauncherFilter {
    pub(crate) fn label(self, language: super::UiLanguage) -> &'static str {
        match self {
            Self::All => language.pick("全部", "All"),
            Self::Ssh => "SSH",
            Self::Shell => "Shell",
        }
    }

    fn next(self, delta: i32) -> Self {
        const FILTERS: [LauncherFilter; 3] =
            [LauncherFilter::All, LauncherFilter::Ssh, LauncherFilter::Shell];
        let index = FILTERS.iter().position(|filter| *filter == self).unwrap_or(0) as i32;
        FILTERS[(index + delta).rem_euclid(FILTERS.len() as i32) as usize]
    }
}

/// 命令面板只负责展示目录；候选的匹配与 frecency 排序由共享目录服务完成，
/// 避免 UI 再维护一套会逐渐分叉的目录搜索规则。
#[derive(Debug, Clone)]
struct DirectoryRow {
    path: PathBuf,
    label: String,
    hint: String,
}

impl DirectoryRow {
    fn new(path: PathBuf) -> Self {
        let label = path
            .file_name()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let hint = path.display().to_string();
        Self { path, label, hint }
    }
}

/// 「恢复 AI 会话」模式的一行：标题 + 右侧「位置 · 相对时间」+ 确认时敲进
/// 终端的 resume 命令行。由 `Display` 用 `ai_sessions::scan` 的结果构造。
pub struct AiSessionRow {
    pub label: String,
    pub hint: String,
    pub search: String,
    pub command: String,
    /// claude / codex——决定行首的品牌 logo 与右缘的来源 chip。
    pub source: crate::ai_sessions::AiSessionSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PaletteCandidate {
    Item(usize),
    Profile(usize),
    Ssh(usize),
    Directory(usize),
    AiSession(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaletteMode {
    Commands,
    Profiles,
    DefaultShell,
    Directories,
    AiSessions,
}

/// A single executable action reachable from the command palette.
///
/// Deliberately flat so the input layer can match on it after the palette
/// closes, without holding any borrow. Each variant maps onto either a
/// `TabRequest` (tab / split / window operations) or a `Display` method
/// (theme / settings / appearance) — see `keyboard.rs::run_palette_action`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    NewTab,
    /// 复制聚焦 pane 的工作目录到剪贴板。
    CopyCwd,
    /// 在系统文件管理器里打开工作目录。
    RevealCwd,
    /// 折叠 / 展开左侧标签侧栏。
    ToggleSidebar,
    /// 设置·交互「拖拽调节侧栏宽度」开关（关→开要过确认框）。
    TogglePanelResize,
    /// Open the frecency-ranked directory picker; this is a UI workflow, not a
    /// shell-specific command or alias.
    OpenDirectoryPicker,
    /// 打开「恢复 AI 会话」列表（claude / codex 的本地历史会话）。
    OpenAiSessionPicker,
    /// 把这条 resume 命令行敲进当前聚焦的终端执行。
    ResumeAiSession(String),
    CloseTab,
    NextTab,
    PrevTab,
    NewWindow,
    SplitRight,
    SplitDown,
    OpenSettings,
    OpenSettingsFile,
    ToggleGhost,
    CycleCompletionStyle,
    PickBackgroundImage,
    CycleBackground,
    ResetAppearance,
    SelectTheme(NebulaTheme),
    /// Launch the quick-launch profile at this config index in a new tab.
    LaunchProfile(Profile),
    /// Launch a detected shell (the new-tab dropdown) in a new tab.
    LaunchShell(DetectedShell),
    /// Launch a saved SSH destination in a new tab.
    LaunchSsh(String),
    /// Set a detected shell as the default (the settings "默认 Shell" picker).
    SetDefaultShell(DetectedShell),
    SetDefaultProfile(Profile),
    /// Open a local terminal whose PTY starts directly in this directory.
    NewAtDirectory(PathBuf),
    ToggleFilesPanel,
    ToggleGitPanel,
    /// Save every terminal tab as a workspace file.
    ExportWorkspace,
    /// Pick a workspace file and append its tabs to this window.
    ImportWorkspace,
    /// WebDAV 同步（spec 003）：推送本机设置到远端。
    SyncPush,
    /// WebDAV 同步：拉取远端设置并合并到本机。
    SyncPull,
}

/// One palette row.
///
/// * `label`  — localized text shown on the left.
/// * `hint`   — optional shortcut / aux text, dimmed and right-aligned (ASCII,
///   so its on-screen width equals its `char` count).
/// * `search` — the haystack matched against the query. Includes the label plus
///   latin aliases (pinyin / English) so the palette is reachable even when the
///   IME can't feed CJK into it.
/// * `action` — what to run on confirm.
pub(crate) struct PaletteItem {
    pub(crate) label: &'static str,
    pub(crate) hint: &'static str,
    pub(crate) search: &'static str,
    pub(crate) action: PaletteAction,
}

/// Shared command catalog for alternate presentation layers.
///
/// The old renderer and the GPUI overlay consume the same labels, aliases,
/// shortcuts and actions. GPUI may filter actions it cannot execute yet, but
/// must not maintain a second command table that would drift from this one.
pub(crate) fn catalog() -> &'static [PaletteItem] {
    ITEMS
}

/// How many recently-run actions are remembered for the empty-query ordering.
const RECENT_MAX: usize = 6;

/// 「工作目录」表头右缘那段路径的列宽上限。超出从头部省略——超过这个宽度
/// 后路径就开始跟表头横线抢地方，横线一短，分组的视觉边界就散了。
const CWD_CONTEXT_COLS: usize = 40;

/// 命令列表左侧勾选态列的宽度。与带图标行的缩进（`s(26.0)`）取同一个值：
/// shell 行画品牌标、命令行画 ✓ 或留空，三种行的标签因此落在同一个 x 上。
const CHECK_COL_W: f32 = 26.0;

/// Command palette UI + filtering state, embedded in `Display`.
pub struct CommandPalette {
    language: super::UiLanguage,
    open: bool,
    query: String,
    query_selection: super::text_input::SelectAllState,
    /// 已排序的可见候选。显式区分类型，避免动态列表长度变化后用“偏移量索引”
    /// 把目录误解释成 Profile 或静态命令。
    filtered: Vec<PaletteCandidate>,
    /// Selected row *within `filtered`*. `None` when nothing is selected yet
    /// (initial state — keyboard nav or hover will activate selection).
    selected: Option<usize>,
    /// 可见窗口的首项，必须与 `selected` 分开：滚轮/滑块只移动视口，不能让
    /// Enter 悄悄执行已经滚出屏幕的旧选中项。
    scroll_offset: usize,
    /// 拖动滑块时，指针相对滑块顶部的偏移；保留它才能避免按下瞬间跳位。
    scrollbar_drag: Option<f32>,
    /// Recently-run `ITEMS` indices, most-recent first (deduped, capped at
    /// `RECENT_MAX`). Lifts frequent actions to the top of an empty query.
    /// Static items only: profile indices shift whenever the config changes.
    recent: Vec<usize>,
    /// Dynamic quick-launch rows, refreshed on every open so live config
    /// reloads and shell (re)detection are picked up. In profiles-only (the
    /// new-tab dropdown) these are detected shells + config profiles; in the
    /// full palette they're the config profiles appended after the actions.
    profiles: Vec<ProfileRow>,
    /// Saved/configured SSH destinations used only by the launcher picker.
    ssh_hosts: Vec<SshRow>,
    /// Stable id of the default shell, used by the shell/profile picker badge.
    default_shell_id: Option<String>,
    launcher_filter: LauncherFilter,
    /// Frecency-ranked directory rows supplied by `DirectoryHistory`.
    directories: Vec<DirectoryRow>,
    /// 「恢复 AI 会话」的行，打开时由 `ai_sessions::scan` 现扫——历史会话
    /// 随时在长，缓存一份很快就是旧账。
    ai_sessions: Vec<AiSessionRow>,
    mode: PaletteMode,
    /// Mouse-hovered row within the visible window (`None` when not hovering).
    hover: Option<usize>,
    launcher_chip_hover: Option<LauncherFilter>,
    /// 打开时武装：指针从首次上报位置真正移动（>2px）前不点亮 hover。
    /// 「+」的下拉紧贴按钮弹出，首行往往恰在指针正下方——立即点亮会被
    /// 读成「PowerShell 被默认选中」（2026-07-28 用户反馈：全部待选）。
    hover_armed: bool,
    /// 武装期间首次上报的指针位置（解除武装的位移基准）。
    pointer_baseline: Option<(f32, f32)>,
    /// 打开这一刻对窗口状态的取样（见 [`PaletteContext`]）。
    context: PaletteContext,
}

/// 命令面板打开时对窗口状态的一次取样。
///
/// 面板是**模态**的：打开期间用户碰不到侧栏、也换不了目录，所以这些值取样
/// 一次就够。让面板每帧回读 `Display` 会把面板的渲染路径和窗口状态绑在
/// 一起——命令行为随后台事件（cwd 上报）在面板打开期间跳变，是比省一次
/// 拷贝更贵的问题。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaletteContext {
    /// 聚焦 pane 的工作目录。`None` = shell 没上报：此时整个「工作目录」
    /// 组不出现，而不是留一组作用在空路径上的死命令。
    pub cwd: Option<PathBuf>,
    /// 左侧标签侧栏是否展开（勾选态 ✓）。
    pub sidebar: bool,
    /// 「拖拽调节侧栏宽度」是否已开（勾选态 ✓）。
    pub panel_resize: bool,
    /// 新建标签页会不会真的落在 `cwd` 里。配了启动目录时不会——`spawn_tab`
    /// 那边启动目录优先，此时这条命令必须留在「标签页」组，否则组标题就在
    /// 说谎（用户读到「工作目录 · D:\…」，敲下去却开在别处）。
    pub new_tab_inherits_cwd: bool,
}

impl CommandPalette {
    pub fn new() -> Self {
        let mut palette = Self {
            language: super::UiLanguage::ZhCn,
            open: false,
            query: String::new(),
            query_selection: Default::default(),
            filtered: Vec::new(),
            selected: None, // No selection until user navigates
            scroll_offset: 0,
            scrollbar_drag: None,
            recent: Vec::new(),
            profiles: Vec::new(),
            ssh_hosts: Vec::new(),
            default_shell_id: None,
            launcher_filter: LauncherFilter::All,
            directories: Vec::new(),
            ai_sessions: Vec::new(),
            mode: PaletteMode::Commands,
            hover: None,
            launcher_chip_hover: None,
            hover_armed: false,
            pointer_baseline: None,
            context: PaletteContext::default(),
        };
        palette.refilter();
        palette
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn set_language(&mut self, language: super::UiLanguage) {
        self.language = language;
        self.refilter();
    }

    /// 灌入打开这一刻的窗口状态。cwd 决定「工作目录」组在不在，所以变了
    /// 就得重新过滤——不然 shell 刚上报 cwd 时列表还是旧的那几行。
    pub fn set_context(&mut self, context: PaletteContext) {
        if self.context == context {
            return;
        }
        self.context = context;
        self.refilter();
    }

    /// Whether the palette is in default-shell picking mode.
    pub fn is_picking_default(&self) -> bool {
        self.mode == PaletteMode::DefaultShell
    }

    /// Shell/profile selector mode. This identity is used only for natural
    /// dismissal on window focus loss; the selector remains searchable because
    /// a long shell/profile list otherwise becomes needlessly hard to scan.
    pub fn is_picker(&self) -> bool {
        self.open && self.mode != PaletteMode::Commands
    }

    /// 命令列表左侧那条**勾选态列**在不在。只有命令面板有开关类命令；
    /// picker 的左列是类型图标 / 品牌标，两者不能共用同一列。
    pub fn has_check_column(&self) -> bool {
        self.open && self.mode == PaletteMode::Commands
    }

    pub fn is_picking_directory(&self) -> bool {
        self.open && self.mode == PaletteMode::Directories
    }

    /// Launcher rows are intentionally uniform. The default target may sort
    /// first and carry a badge, but it must never grow into a taller hero row.
    pub fn hero_row(&self) -> bool {
        false
    }

    /// 打开「恢复 AI 会话」列表。行已按最近活动排好序，这里不再重排。
    pub fn open_ai_sessions(&mut self, rows: Vec<AiSessionRow>) {
        self.ai_sessions = rows;
        self.open = true;
        self.mode = PaletteMode::AiSessions;
        self.query.clear();
        self.query_selection = Default::default();
        self.hover = None;
        self.launcher_chip_hover = None;
        self.hover_armed = false;
        self.pointer_baseline = None;
        self.refilter();
    }

    /// Refresh the dynamic quick-launch rows from the config's profile names.
    /// Called by the full-palette open path so a reloaded config is reflected.
    pub fn set_profiles(&mut self, profiles: &[Profile]) {
        self.profiles = profiles
            .iter()
            .map(|profile| ProfileRow::Config {
                label: profile.name.clone(),
                hint: profile.command.clone(),
                search: format!(
                    "{} {} profile launch connect qidong",
                    profile.name, profile.command
                ),
                profile: profile.clone(),
            })
            .collect();
    }

    /// Populate the new-tab dropdown: detected shells first (installed-shell
    /// order), then config profiles. The label carries no verb prefix here —
    /// this menu IS the shell picker, so bare names read cleaner.
    pub fn set_shell_menu(
        &mut self,
        shells: &[DetectedShell],
        profiles: &[Profile],
        default_shell_id: &str,
    ) {
        let mut rows: Vec<ProfileRow> = shells
            .iter()
            .map(|shell| ProfileRow::Shell {
                label: shell.name.clone(),
                hint: shell.program.clone(),
                search: format!("{} {} shell profile", shell.name, shell.id),
                shell: shell.clone(),
            })
            .collect();
        rows.extend(profiles.iter().map(|profile| ProfileRow::Config {
            label: profile.name.clone(),
            hint: profile.command.clone(),
            search: format!("{} {} profile launch connect qidong", profile.name, profile.command),
            profile: profile.clone(),
        }));
        // 图4 版式：默认 shell 是"推荐"大卡片，必须占首行 —— Enter 直接
        // 打开推荐项，检测顺序不再决定谁排第一。
        if let Some(position) = rows.iter().position(|row| match row {
            ProfileRow::Shell { shell, .. } => shell.id == default_shell_id,
            ProfileRow::Config { profile, .. } => profile.matches_settings_id(default_shell_id),
        }) {
            let default_row = rows.remove(position);
            rows.insert(0, default_row);
        }
        self.profiles = rows;
        self.default_shell_id = Some(default_shell_id.to_owned());
    }

    /// Refresh SSH rows independently from shell/profile rows. This keeps
    /// saved destinations out of the settings default-shell picker while
    /// still making imported or auto-saved hosts available immediately.
    pub fn set_ssh_hosts(&mut self, hosts: &[(String, String)]) {
        let rows: Vec<_> = hosts
            .iter()
            .map(|(label, host)| {
                (label.clone(), host.clone(), super::ui::os_icons::DEFAULT_ID.to_owned())
            })
            .collect();
        self.set_ssh_hosts_with_icons(&rows);
    }

    pub fn set_ssh_hosts_with_icons(&mut self, hosts: &[(String, String, String)]) {
        self.ssh_hosts = hosts
            .iter()
            .map(|(label, host, icon_id)| SshRow {
                label: label.clone(),
                hint: host.clone(),
                search: format!("{label} {host} ssh host remote").to_lowercase(),
                host: host.clone(),
                icon_id: icon_id.clone(),
            })
            .collect();
        if self.mode == PaletteMode::Profiles {
            self.refilter();
        }
    }

    /// Populate the settings "默认 Shell" picker: detected shells only (no
    /// config profiles — you can't default to an ssh jump), and confirming
    /// sets the default instead of launching.
    pub fn set_default_shell_menu(
        &mut self,
        shells: &[DetectedShell],
        profiles: &[Profile],
        default_shell_id: &str,
    ) {
        let mut rows: Vec<ProfileRow> = shells
            .iter()
            .map(|shell| ProfileRow::Shell {
                label: shell.name.clone(),
                hint: shell.program.clone(),
                search: format!("{} {} shell profile", shell.name, shell.id),
                shell: shell.clone(),
            })
            .collect();
        rows.extend(profiles.iter().filter(|profile| profile.settings_id().is_some()).map(
            |profile| ProfileRow::Config {
                label: profile.name.clone(),
                hint: profile.command.clone(),
                search: format!("{} {} shell profile", profile.name, profile.command),
                profile: profile.clone(),
            },
        ));
        self.profiles = rows;
        self.default_shell_id = Some(default_shell_id.to_owned());
    }

    pub fn set_directories(&mut self, paths: Vec<PathBuf>) {
        self.directories = paths.into_iter().map(DirectoryRow::new).collect();
        if self.mode == PaletteMode::Directories {
            self.refilter();
        }
    }

    /// Open (or re-open) the palette with a cleared query and the full list.
    pub fn open(&mut self) {
        self.arm_pointer_hover();
        self.open = true;
        self.mode = PaletteMode::Commands;
        self.query.clear();
        self.query_selection.clear();
        self.refilter();
    }

    /// Open showing only the quick-launch profiles (the "+" dropdown).
    pub fn open_profiles(&mut self) {
        self.arm_pointer_hover();
        self.open = true;
        self.mode = PaletteMode::Profiles;
        self.launcher_filter = LauncherFilter::All;
        self.query.clear();
        self.query_selection.clear();
        self.refilter();
    }

    /// Open the default-shell picker (settings row): profile rows only, and
    /// confirm SETS the default rather than launching.
    pub fn open_default_picker(&mut self) {
        self.arm_pointer_hover();
        self.open = true;
        self.mode = PaletteMode::DefaultShell;
        self.query.clear();
        self.query_selection.clear();
        self.refilter();
    }

    /// Open the generic directory picker. Search results are refreshed by
    /// `Display` after every query edit so ranking remains owned by one service.
    pub fn open_directories(&mut self) {
        self.arm_pointer_hover();
        self.open = true;
        self.mode = PaletteMode::Directories;
        self.query.clear();
        self.query_selection.clear();
        self.refilter();
    }

    pub fn close(&mut self) {
        self.open = false;
        self.mode = PaletteMode::Commands;
        self.hover = None;
        self.scrollbar_drag = None;
        self.query_selection.clear();
        self.default_shell_id = None;
        self.launcher_filter = LauncherFilter::All;
    }

    pub fn is_launcher(&self) -> bool {
        self.open && self.mode == PaletteMode::Profiles
    }

    pub fn launcher_filter(&self) -> LauncherFilter {
        self.launcher_filter
    }

    pub fn launcher_chip_counts(&self) -> [(LauncherFilter, usize); 3] {
        let shell_count = self.profiles.iter().filter(|row| row.is_shell()).count();
        [
            (LauncherFilter::All, shell_count + self.ssh_hosts.len()),
            (LauncherFilter::Ssh, self.ssh_hosts.len()),
            (LauncherFilter::Shell, shell_count),
        ]
    }

    pub fn set_launcher_filter(&mut self, filter: LauncherFilter) -> bool {
        if !self.is_launcher() || self.launcher_filter == filter {
            return false;
        }
        self.launcher_filter = filter;
        self.refilter();
        true
    }

    pub fn cycle_launcher_filter(&mut self, delta: i32) -> bool {
        self.set_launcher_filter(self.launcher_filter.next(delta))
    }

    /// 指针驱动的 hover 更新（武装门在此）：打开后指针必须从首次上报
    /// 位置移动超过 2px 才开始点亮；解除一次后恢复普通 hover 跟随。
    pub fn pointer_hover(
        &mut self,
        pos: (f32, f32),
        row: Option<usize>,
        chip: Option<LauncherFilter>,
    ) -> bool {
        if self.hover_armed {
            match self.pointer_baseline {
                None => {
                    self.pointer_baseline = Some(pos);
                    return self.set_hover(None, None);
                },
                Some(base) if (base.0 - pos.0).abs() < 2.0 && (base.1 - pos.1).abs() < 2.0 => {
                    return self.set_hover(None, None);
                },
                Some(_) => {
                    self.hover_armed = false;
                    self.pointer_baseline = None;
                },
            }
        }
        self.set_hover(row, chip)
    }

    /// 每次打开（任何模式）都重新武装 hover。
    fn arm_pointer_hover(&mut self) {
        self.hover_armed = true;
        self.pointer_baseline = None;
        self.hover = None;
        self.launcher_chip_hover = None;
    }

    /// Update hover based on mouse position. `row` is the index within the
    /// visible window (`0..max_rows`), or `None` when the mouse left. Returns
    /// whether the hover changed, so the caller only redraws on transitions.
    pub fn set_hover(&mut self, row: Option<usize>, chip: Option<LauncherFilter>) -> bool {
        if self.hover == row && self.launcher_chip_hover == chip {
            return false;
        }
        self.hover = row;
        self.launcher_chip_hover = chip;
        true
    }

    /// 光标该不该画。相位来自 [`ui::caret`](super::ui::caret) 的共享节律，
    /// 与标签重命名框、SSH 编辑器、侧栏搜索框完全一致——打字时常亮、
    /// 停手后按系统的 `GetCaretBlinkTime` 呼吸。
    ///
    /// 这里曾经自带一个 1060ms、占空比 0.5 的 `Pulse`。它的问题不在参数，
    /// 而在于**每个输入框各造一套节律**：同一个窗口里两个光标以不同相位
    /// 闪烁，读起来像界面有两个焦点。
    pub fn cursor_visible(&self) -> bool {
        super::ui::caret::is_on()
    }

    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    /// Append a typed character (control chars ignored) and re-filter.
    pub fn input_char(&mut self, c: char) {
        if c.is_control() {
            return;
        }
        let mut encoded = [0u8; 4];
        self.query_selection.insert(&mut self.query, c.encode_utf8(&mut encoded));
        self.refilter();
    }

    pub fn input_text(&mut self, text: &str) {
        self.query_selection.insert(&mut self.query, text);
        self.refilter();
    }

    pub fn backspace(&mut self) {
        self.query_selection.backspace(&mut self.query);
        self.refilter();
    }

    pub fn select_all(&mut self) {
        self.query_selection.select(&self.query);
    }

    pub fn selected_text(&self) -> Option<String> {
        self.query_selection.selected_text(&self.query)
    }

    pub fn query_all_selected(&self) -> bool {
        self.query_selection.is_selected()
    }

    /// Move the selection by `delta` rows, wrapping at both ends and keeping it
    /// inside the independently scrollable visible window.
    pub fn move_selection(&mut self, delta: i32, max_rows: usize) {
        if self.filtered.is_empty() {
            return;
        }
        let len = self.filtered.len() as i32;
        let current = self.selected.unwrap_or(self.scroll_offset.min(self.filtered.len() - 1));
        let selected = ((current as i32 + delta).rem_euclid(len)) as usize;
        self.selected = Some(selected);
        self.hover = None;

        if max_rows == 0 {
            return;
        }
        if selected < self.scroll_offset {
            self.scroll_offset = selected;
        } else if selected >= self.scroll_offset + max_rows {
            self.scroll_offset = selected + 1 - max_rows;
        }
    }

    /// Confirm the current selection: records it as recent, closes the palette,
    /// and returns the action to run, or `None` when nothing matches.
    pub fn confirm(&mut self) -> Option<PaletteAction> {
        // Enter executes the first row before arrow navigation. The full
        // command palette also paints that row selected; lightweight pickers
        // start visually neutral per稿二 but keep this efficient keyboard path.
        let selected = self.selected.unwrap_or(self.scroll_offset.min(self.filtered.len() - 1));
        let candidate = *self.filtered.get(selected)?;
        // 必须在 close() 清空模式之前计算动作；旧实现先关闭再判断
        // picking_default，导致“设置默认 Shell”被错误执行成“启动 Shell”。
        let action = match candidate {
            PaletteCandidate::Item(index) => ITEMS[index].action.clone(),
            PaletteCandidate::Profile(profile) => match &self.profiles[profile] {
                ProfileRow::Config { profile, .. } if self.mode == PaletteMode::DefaultShell => {
                    PaletteAction::SetDefaultProfile(profile.clone())
                },
                ProfileRow::Config { profile, .. } => PaletteAction::LaunchProfile(profile.clone()),
                ProfileRow::Shell { shell, .. } if self.mode == PaletteMode::DefaultShell => {
                    PaletteAction::SetDefaultShell(shell.clone())
                },
                ProfileRow::Shell { shell, .. } => PaletteAction::LaunchShell(shell.clone()),
            },
            PaletteCandidate::Ssh(index) => {
                PaletteAction::LaunchSsh(self.ssh_hosts[index].host.clone())
            },
            PaletteCandidate::Directory(directory) => {
                PaletteAction::NewAtDirectory(self.directories[directory].path.clone())
            },
            PaletteCandidate::AiSession(session) => {
                PaletteAction::ResumeAiSession(self.ai_sessions[session].command.clone())
            },
        };
        self.close();
        if let PaletteCandidate::Item(index) = candidate {
            self.record_recent(index);
        }
        Some(action)
    }

    /// Confirm the visible row at `row` (0 = topmost visible line, mirroring
    /// [`Self::visible`]'s scroll window) — the mouse-click path.
    /// 滚动窗口的首行下标。选中行越过最后一行时窗口整体下移，让它停在底行。
    ///
    /// 行、表头、点击换算**必须**共用这一个算式。此前它被重复实现两次（`visible`
    /// 与 `click` 各一份）而表头那份压根没算，于是列表一滚动，行走了、表头
    /// 还停在开头那套分组上——分组标题指着一批已经滚走的行。
    fn scroll_start(&self, max_rows: usize) -> usize {
        self.scroll_offset.min(self.filtered.len().saturating_sub(max_rows))
    }

    fn max_scroll(&self, max_rows: usize) -> usize {
        self.filtered.len().saturating_sub(max_rows)
    }

    /// 独立滚动视口。已有选中项一旦离开视口，就钳到最近边缘，确保 Enter
    /// 永远只会执行用户当前看得见的行。
    pub fn scroll_by(&mut self, delta: i32, max_rows: usize) -> bool {
        if max_rows == 0 {
            return false;
        }
        let target = (self.scroll_offset as i64 + delta as i64)
            .clamp(0, self.max_scroll(max_rows) as i64) as usize;
        self.set_scroll_offset(target, max_rows)
    }

    fn set_scroll_offset(&mut self, target: usize, max_rows: usize) -> bool {
        let target = target.min(self.max_scroll(max_rows));
        if target == self.scroll_offset {
            return false;
        }
        self.scroll_offset = target;
        self.hover = None;
        if let Some(selected) = self.selected {
            let last = (target + max_rows.saturating_sub(1)).min(self.filtered.len() - 1);
            self.selected = Some(selected.clamp(target, last));
        }
        true
    }

    pub fn scrollbar_press(
        &mut self,
        x: f32,
        y: f32,
        max_rows: usize,
        scrollbar: PaletteScrollbar,
    ) -> bool {
        if !scrollbar.hit_test(x, y) {
            return false;
        }
        let (_, thumb_y, _, thumb_h) = scrollbar.thumb;
        let grab = if y >= thumb_y && y < thumb_y + thumb_h { y - thumb_y } else { thumb_h * 0.5 };
        self.scrollbar_drag = Some(grab);
        self.scrollbar_drag_to(y, max_rows, scrollbar);
        true
    }

    pub fn scrollbar_drag_to(
        &mut self,
        y: f32,
        max_rows: usize,
        scrollbar: PaletteScrollbar,
    ) -> bool {
        let Some(grab) = self.scrollbar_drag else { return false };
        let (_, track_y, _, track_h) = scrollbar.track;
        let (_, _, _, thumb_h) = scrollbar.thumb;
        let travel = (track_h - thumb_h).max(0.0);
        let max_scroll = self.max_scroll(max_rows);
        if travel <= f32::EPSILON || max_scroll == 0 {
            return false;
        }
        let fraction = ((y - grab - track_y) / travel).clamp(0.0, 1.0);
        let target = (fraction * max_scroll as f32).round() as usize;
        self.set_scroll_offset(target, max_rows)
    }

    pub fn scrollbar_dragging(&self) -> bool {
        self.scrollbar_drag.is_some()
    }

    pub fn end_scrollbar_drag(&mut self) -> bool {
        self.scrollbar_drag.take().is_some()
    }

    pub fn click(&mut self, row: usize, max_rows: usize) -> Option<PaletteAction> {
        if self.filtered.is_empty() || max_rows == 0 {
            return None;
        }
        let filtered_index = self.scroll_start(max_rows) + row;
        if filtered_index >= self.filtered.len() {
            return None;
        }
        self.selected = Some(filtered_index);
        self.confirm()
    }

    /// Remember `idx` as the most-recently run command (deduped, capped), so a
    /// freshly-opened (empty-query) palette lists frequent actions first.
    fn record_recent(&mut self, idx: usize) {
        self.recent.retain(|&i| i != idx);
        self.recent.insert(0, idx);
        self.recent.truncate(RECENT_MAX);
    }

    /// Re-score every item against the query and rebuild `filtered`. With a
    /// query: fuzzy score, best first, ties in declaration order. Empty query:
    /// recently-run first, then declaration order (a stable sort keeps the
    /// declared order for the un-recent tail), then profiles. Resets the
    /// selection to the top.
    /// 每个可见行前面要不要起一条分组表头：`Some((标签, 右缘上下文))` = 这
    /// 一行是新一组的第一行。上下文为空串表示这一组不挂东西；「工作目录」
    /// 组挂当前 cwd——那一组的动作全作用在它身上，路径写在标题上一次，好过
    /// 每行重复一遍。返回 `None` 表示这个模式不分组（shell 选择器…）。
    ///
    /// 参数是 `max_rows` 而不是可见行数：表头必须落在**滚动之后**的那个窗口
    /// 上（见 [`Self::scroll_start`]），拿行数算不出窗口从哪儿开始。窗口首行
    /// 永远起一条表头（`previous` 从 `None` 开始）——组标题滚走之后，列表顶
    /// 上仍然写着「你在哪一组」。
    ///
    /// 分组的前提是同组的行**连续**，那件事由 [`Self::refilter`] 末尾的稳定
    /// 排序保证。
    fn group_labels(&self, max_rows: usize) -> Option<Vec<Option<(String, String)>>> {
        let start = self.scroll_start(max_rows);
        let window: Vec<PaletteCandidate> =
            self.filtered.iter().skip(start).take(max_rows).copied().collect();
        if window.is_empty() {
            return None;
        }
        match self.mode {
            PaletteMode::AiSessions => {
                let mut labels = Vec::with_capacity(window.len());
                let mut previous = None;
                for candidate in &window {
                    let PaletteCandidate::AiSession(index) = candidate else {
                        labels.push(None);
                        continue;
                    };
                    let source = self.ai_sessions[*index].source;
                    labels.push(
                        (previous != Some(source))
                            .then(|| (source_group_label(source), String::new())),
                    );
                    previous = Some(source);
                }
                Some(labels)
            },
            PaletteMode::Commands => {
                let mut labels = Vec::with_capacity(window.len());
                let mut previous = None;
                for candidate in &window {
                    let group = self.command_group(*candidate);
                    labels.push((previous != Some(group)).then(|| {
                        let context = if group == CommandGroup::Cwd {
                            self.cwd_context()
                        } else {
                            String::new()
                        };
                        (group.label(self.language), context)
                    }));
                    previous = Some(group);
                }
                Some(labels)
            },
            PaletteMode::Profiles => {
                let mut labels = Vec::with_capacity(window.len());
                let mut previous = None;
                for candidate in &window {
                    let Some(group) = self.launcher_group(*candidate) else {
                        labels.push(None);
                        continue;
                    };
                    labels.push(
                        (previous != Some(group))
                            .then(|| (group.label(self.language).to_owned(), String::new())),
                    );
                    previous = Some(group);
                }
                Some(labels)
            },
            _ => None,
        }
    }

    fn profile_is_default(&self, index: usize) -> bool {
        match &self.profiles[index] {
            ProfileRow::Shell { shell, .. } => {
                self.default_shell_id.as_deref() == Some(shell.id.as_str())
            },
            ProfileRow::Config { profile, .. } => {
                self.default_shell_id.as_deref().is_some_and(|id| profile.matches_settings_id(id))
            },
        }
    }

    /// Launcher 的推荐身份只来自真实默认 Shell；SSH 没有可靠的使用频率数据，
    /// 不能为了匹配静态原型而伪造推荐项。开始搜索后隐藏推荐分组，结果只按类别分段。
    fn launcher_group(&self, candidate: PaletteCandidate) -> Option<LauncherGroup> {
        match candidate {
            PaletteCandidate::Profile(index)
                if self.query.trim().is_empty() && self.profile_is_default(index) =>
            {
                Some(LauncherGroup::Recommended)
            },
            PaletteCandidate::Profile(_) => Some(LauncherGroup::Shell),
            PaletteCandidate::Ssh(_) => Some(LauncherGroup::Ssh),
            _ => None,
        }
    }

    /// 「工作目录」表头右缘的路径。原样显示（技术值不美化），过长时砍掉
    /// **头部**——路径的辨识信息在尾部（项目名 / 子目录），砍尾等于把整行
    /// 变成一串没用的盘符。
    fn cwd_context(&self) -> String {
        let Some(cwd) = self.context.cwd.as_ref() else { return String::new() };
        fit_tail(&cwd.display().to_string(), CWD_CONTEXT_COLS)
    }

    /// 一条候选属于哪个分组。动态的 shell / profile 行自成一组。
    fn command_group(&self, candidate: PaletteCandidate) -> CommandGroup {
        let PaletteCandidate::Item(index) = candidate else { return CommandGroup::Shells };
        let group = CommandGroup::of(&ITEMS[index].action);
        // 工作目录组的成立条件逐条命令判定：cwd 未知时整组不存在；「新建
        // 标签页」还要额外满足**它确实会开在那里**（见 `new_tab_inherits_cwd`）。
        // 不满足就退回标签页组——留一条孤儿表头，或者让组标题指着一个命令
        // 并不会去的目录，都比少一行糟。
        if group == CommandGroup::Cwd {
            let inherits =
                ITEMS[index].action != PaletteAction::NewTab || self.context.new_tab_inherits_cwd;
            if self.context.cwd.is_none() || !inherits {
                return CommandGroup::Tabs;
            }
        }
        group
    }

    /// 让同一来源的会话连续排列。排在前面的是**拥有最新一条会话的那个来源**
    /// ——既满足了分组表头「同组成块」的前提，又不至于把「我刚才在做的那件
    /// 事」压到第二组去。组内顺序原样保留（空查询=最近优先，有查询=模糊得分
    /// 优先），所以这里只做一次稳定划分，不重新排序。
    fn group_ai_sessions_by_source(&mut self) {
        let lead = match self.filtered.first() {
            Some(PaletteCandidate::AiSession(index)) => self.ai_sessions[*index].source,
            _ => return,
        };
        let rows = std::mem::take(&mut self.filtered);
        let (mut head, tail): (Vec<_>, Vec<_>) =
            rows.into_iter().partition(|candidate| match candidate {
                PaletteCandidate::AiSession(index) => self.ai_sessions[*index].source == lead,
                _ => true,
            });
        head.extend(tail);
        self.filtered = head;
    }

    /// 一条命令这一轮出不出现在列表里。
    ///
    /// 两类：形态没打磨完的（`OpenAiSessionPicker` —— 筛选芯片、类型标、按
    /// 对象推导的页脚动词都还没做，先不让用户撞见半成品），和依赖的状态压根
    /// 不存在的（cwd 未知时的工作目录组）。
    ///
    /// 放行只需删掉对应分支；不要改 `ITEMS`，那样会连带丢掉搜索词和本地化
    /// 文案。
    fn parked(&self, action: &PaletteAction) -> bool {
        match action {
            PaletteAction::OpenAiSessionPicker => true,
            PaletteAction::CopyCwd | PaletteAction::RevealCwd => self.context.cwd.is_none(),
            _ => false,
        }
    }

    fn refilter(&mut self) {
        let candidates: Vec<PaletteCandidate> = match self.mode {
            PaletteMode::Commands => (0..ITEMS.len())
                .filter(|index| !self.parked(&ITEMS[*index].action))
                .map(PaletteCandidate::Item)
                .chain((0..self.profiles.len()).map(PaletteCandidate::Profile))
                .collect(),
            PaletteMode::Profiles => {
                let profiles = (0..self.profiles.len())
                    .filter(|_| self.launcher_filter != LauncherFilter::Ssh)
                    .map(PaletteCandidate::Profile);
                let ssh = (0..self.ssh_hosts.len())
                    .filter(|_| self.launcher_filter != LauncherFilter::Shell)
                    .map(PaletteCandidate::Ssh);
                profiles.chain(ssh).collect()
            },
            PaletteMode::DefaultShell => {
                (0..self.profiles.len()).map(PaletteCandidate::Profile).collect()
            },
            PaletteMode::Directories => {
                (0..self.directories.len()).map(PaletteCandidate::Directory).collect()
            },
            PaletteMode::AiSessions => {
                (0..self.ai_sessions.len()).map(PaletteCandidate::AiSession).collect()
            },
        };
        let combined_search = |candidate: PaletteCandidate| -> &str {
            match candidate {
                PaletteCandidate::Item(index) => ITEMS[index].search,
                PaletteCandidate::Profile(index) => self.profiles[index].search(),
                PaletteCandidate::Ssh(index) => &self.ssh_hosts[index].search,
                // 目录模式已经由 DirectoryHistory 完成匹配和排序；这里
                // 不再二次模糊排序，以免破坏 frecency 的确定性。
                PaletteCandidate::Directory(_) => "",
                PaletteCandidate::AiSession(index) => &self.ai_sessions[index].search,
            }
        };
        let query = self.query.trim();
        if self.mode == PaletteMode::Directories {
            self.filtered = candidates;
        } else if query.is_empty() {
            let mut order = candidates;
            order.sort_by_key(|candidate| match candidate {
                PaletteCandidate::Item(index) => {
                    self.recent.iter().position(|recent| recent == index).unwrap_or(usize::MAX)
                },
                PaletteCandidate::Profile(_)
                | PaletteCandidate::Ssh(_)
                | PaletteCandidate::Directory(_)
                | PaletteCandidate::AiSession(_) => usize::MAX,
            });
            self.filtered = order;
        } else {
            let mut matcher = pebrel_completions::command_search::CommandQuery::new(query);
            let mut scored: Vec<(u32, PaletteCandidate)> = candidates
                .into_iter()
                .filter_map(|candidate| {
                    matcher.score(combined_search(candidate)).map(|score| (score, candidate))
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            self.filtered = scored.into_iter().map(|(_, candidate)| candidate).collect();
        }
        // 分组表头要求同组的行连续；上面两种排序（最近优先 / 模糊得分）都会把
        // 分类打散，所以这一步必须在**所有**排序之后。`sort_by_key` 是稳定
        // 排序，组内既有的先后原样保留。
        match self.mode {
            PaletteMode::AiSessions => self.group_ai_sessions_by_source(),
            PaletteMode::Commands => {
                let groups: Vec<_> = self.filtered.iter().map(|c| self.command_group(*c)).collect();
                let mut paired: Vec<_> = groups.into_iter().zip(self.filtered.drain(..)).collect();
                paired.sort_by_key(|(group, _)| *group);
                self.filtered = paired.into_iter().map(|(_, candidate)| candidate).collect();
            },
            _ => {},
        }
        self.selected = None; // Reset selection on refilter
        self.scroll_offset = 0;
        self.scrollbar_drag = None;
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn is_empty(&self) -> bool {
        self.filtered.is_empty()
    }

    /// The at-most `max_rows` visible rows, scrolled so the selection stays in
    /// view, plus the selected row's index *within that window* (`None` when the
    /// list is empty OR nothing is selected yet). Collected so the result borrows nothing.
    pub fn visible(&self, max_rows: usize) -> (Vec<PaletteRow>, Option<usize>) {
        if self.filtered.is_empty() || max_rows == 0 {
            return (Vec::new(), None);
        }
        let start = self.scroll_start(max_rows);
        // No stored selection yet: the first visible row is the default target.
        // `selected` stays None until navigation so Up from a fresh palette
        // still wraps to the last row, matching the existing keyboard model.
        let Some(selected) = self.selected else {
            let rows = self
                .filtered
                .iter()
                .skip(start)
                .take(max_rows)
                .map(|&row| self.row_for(row))
                .collect();
            // Commands and the Shell/SSH launcher both execute the first row
            // on Enter before explicit navigation, so both must paint that
            // target. Keeping `self.selected` as None preserves Up-to-wrap.
            let selected =
                matches!(self.mode, PaletteMode::Commands | PaletteMode::Profiles).then_some(0);
            return (rows, selected);
        };
        let rows: Vec<_> =
            self.filtered.iter().skip(start).take(max_rows).map(|&row| self.row_for(row)).collect();
        let selected_row =
            (selected >= start && selected < start + rows.len()).then_some(selected - start);
        (rows, selected_row)
    }

    fn row_for(&self, candidate: PaletteCandidate) -> PaletteRow {
        match candidate {
            PaletteCandidate::Item(index) => PaletteRow {
                os_icon_id: String::new(),
                icon: String::new(),
                color_id: String::new(),
                label: localized_item_label(&ITEMS[index], self.language).to_owned(),
                hint: ITEMS[index].hint.to_string(),
                is_default: false,
                chip: String::new(),
                // 开关类命令带当前状态：勾上的是「已经开着」，不是「点了会
                // 开」。列表里同时有开关和一次性动作时，这是唯一能把两者分开
                // 的信号。
                checked: match ITEMS[index].action {
                    PaletteAction::ToggleSidebar => Some(self.context.sidebar),
                    PaletteAction::TogglePanelResize => Some(self.context.panel_resize),
                    _ => None,
                },
            },
            PaletteCandidate::Profile(index) => PaletteRow {
                os_icon_id: String::new(),
                icon: self.profiles[index].icon().to_string(),
                color_id: self.profiles[index].color_id().to_string(),
                label: self.profiles[index].label().to_string(),
                hint: self.profiles[index].hint().to_string(),
                is_default: self.profile_is_default(index),
                chip: String::new(),
                checked: None,
            },
            PaletteCandidate::Ssh(index) => PaletteRow {
                // Settings, the sidebar and the launcher all resolve the same
                // persisted id. Unknown/auto ids intentionally fall back to
                // the shared terminal outline in `os_icons::resolve`.
                icon: super::ui::os_icons::resolve(Some(&self.ssh_hosts[index].icon_id))
                    .glyph
                    .to_string(),
                os_icon_id: self.ssh_hosts[index].icon_id.clone(),
                color_id: String::new(),
                label: self.ssh_hosts[index].label.clone(),
                hint: self.ssh_hosts[index].hint.clone(),
                is_default: false,
                chip: String::new(),
                checked: None,
            },
            PaletteCandidate::Directory(index) => PaletteRow {
                os_icon_id: String::new(),
                icon: "\u{f07b}".to_owned(),
                color_id: String::new(),
                label: self.directories[index].label.clone(),
                hint: self.directories[index].hint.clone(),
                is_default: false,
                chip: String::new(),
                checked: None,
            },
            PaletteCandidate::AiSession(index) => {
                PaletteRow {
                    os_icon_id: String::new(),
                    // 双星（mdi-creation）：AI 会话的**通用**标，不按 claude /
                    // codex 分。来源交给分组承担，行首再放品牌标是同一条信息
                    // 说两遍；而且品牌标每行长得都不一样，混合列表里就没有一个
                    // 稳定的「这是会话」的记号可扫。
                    //
                    // 必须是双星不能是单颗四角星——单星是 Gemini 的标识，拿它
                    // 当通用 AI 标会被读成某一家的品牌入口（用户 08-02 裁定）。
                    //
                    // 走字形而不是纹理，顺带解决主题自适应：字形用 skin 的墨色
                    // 画，深浅主题自动跟随；纹理要为每个主题各备一版并重采样。
                    icon: AI_SESSION_GLYPH.to_owned(),
                    color_id: String::new(),
                    label: self.ai_sessions[index].label.clone(),
                    hint: self.ai_sessions[index].hint.clone(),
                    is_default: false,
                    // 右缘是**类型**标，不是来源标。
                    chip: self.language.pick("会话", "Session").to_owned(),
                    checked: None,
                }
            },
        }
    }
}

pub(crate) fn localized_item_label(item: &PaletteItem, language: UiLanguage) -> &'static str {
    use PaletteAction::*;
    if matches!(item.action, CycleCompletionStyle) {
        return language.text(crate::i18n::Message::SettingsCompletionCycle);
    } else if language == super::UiLanguage::ZhCn {
        return item.label;
    }
    match item.action {
        NewTab => "New tab",
        CopyCwd => "Copy path",
        RevealCwd => "Reveal in file manager",
        ToggleSidebar => "Show tab sidebar",
        TogglePanelResize => "Drag to resize panels",
        OpenDirectoryPicker => "New terminal in a frequent directory...",
        OpenAiSessionPicker => "Open quickly...",
        CloseTab => "Close tab",
        NextTab => "Next tab",
        PrevTab => "Previous tab",
        NewWindow => "New window",
        SplitRight => "Split right",
        SplitDown => "Split down",
        ToggleFilesPanel => "Files panel",
        ToggleGitPanel => "Git panel",
        OpenSettings => "Open settings",
        OpenSettingsFile => "Open configuration file",
        ToggleGhost => "Toggle ghost completion",
        CycleCompletionStyle => "Cycle completion mode (inline / list / hybrid)",
        PickBackgroundImage => "Choose background image...",
        CycleBackground => "Cycle background color",
        ResetAppearance => "Restore appearance defaults",
        SelectTheme(theme) => theme.command_label(),
        ExportWorkspace => "Export workspace...",
        ImportWorkspace => "Open workspace...",
        SyncPush => "Sync: push settings",
        SyncPull => "Sync: pull settings",
        LaunchProfile(_) | LaunchShell(_) | LaunchSsh(_) | SetDefaultShell(_)
        | SetDefaultProfile(_) | NewAtDirectory(_) | ResumeAiSession(_) => item.label,
    }
}

/// 命令的分类。分组表头按它分，组的先后也按它排（`ordinal`）。
///
/// 分组的前提是同组的行**连续**，而空查询要把最近用过的命令顶上来、有查询
/// 要按模糊得分排——两种排序都会把分类打散。所以 refilter 末尾再按 ordinal
/// 做一次**稳定**排序：组的顺序固定下来，组内仍然是「最近优先 / 得分优先」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CommandGroup {
    /// 作用在聚焦 pane 工作目录上的动作。排在最前：面板打开时用户十有八九
    /// 是要对「手头这个目录」做点什么。
    Cwd,
    Tabs,
    Jump,
    View,
    Workspace,
    Appearance,
    Settings,
    /// 动态的 shell / profile 行，永远排在静态命令之后。
    Shells,
}

impl CommandGroup {
    fn of(action: &PaletteAction) -> Self {
        use PaletteAction::*;
        match action {
            NewTab | CopyCwd | RevealCwd => Self::Cwd,
            OpenDirectoryPicker | CloseTab | NextTab | PrevTab | NewWindow | SplitRight
            | SplitDown => Self::Tabs,
            OpenAiSessionPicker => Self::Jump,
            ToggleFilesPanel | ToggleGitPanel | ToggleSidebar | TogglePanelResize => Self::View,
            ExportWorkspace | ImportWorkspace | SyncPush | SyncPull => Self::Workspace,
            PickBackgroundImage | CycleBackground | ResetAppearance | SelectTheme(_) => {
                Self::Appearance
            },
            _ => Self::Settings,
        }
    }

    fn label(self, language: super::UiLanguage) -> String {
        match self {
            Self::Cwd => language.pick("工作目录", "WORKING DIRECTORY"),
            Self::Tabs => language.pick("标签页", "TABS"),
            Self::Jump => language.pick("跳转", "JUMP"),
            Self::View => language.pick("视图", "VIEW"),
            Self::Workspace => language.pick("工作区", "WORKSPACE"),
            Self::Appearance => language.pick("外观", "APPEARANCE"),
            Self::Settings => language.pick("设置", "SETTINGS"),
            Self::Shells => language.pick("SHELL 与 PROFILE", "SHELLS & PROFILES"),
        }
        .to_owned()
    }
}

/// Alternate presentation layers must use the same category mapping and order
/// as the legacy palette instead of maintaining a second action table.
pub(crate) fn command_group_metadata(
    action: &PaletteAction,
    language: super::UiLanguage,
    cwd_available: bool,
    new_tab_inherits_cwd: bool,
) -> (usize, String) {
    let mut group = CommandGroup::of(action);
    if group == CommandGroup::Cwd
        && (!cwd_available || (*action == PaletteAction::NewTab && !new_tab_inherits_cwd))
    {
        group = CommandGroup::Tabs;
    }
    (group as usize, group.label(language))
}

pub(crate) fn source_group_label(source: crate::ai_sessions::AiSessionSource) -> String {
    format!("{} 会话", source.display_name().to_uppercase())
}

/// AI 会话行的行首字形：mdi-creation，一大一小两颗四角星。见 `row_for`
/// 的 `AiSession` 分支说明为什么是「双星 + 通用 + 字形」这三条。
const AI_SESSION_GLYPH: &str = "\u{f0674}";

/// One rendered palette row. `icon` is the Nerd Font fallback glyph (empty for
/// built-in action rows); `color_id` names a full-color brand PNG when the row
/// is a detected shell, or an `ai:*` id for AI-session brand logos (empty
/// otherwise, so the glyph shows instead).
pub struct PaletteRow {
    pub icon: String,
    /// SSH 行的持久化 OS 图标 id（空 = 非 SSH 行）。绘制端据此走
    /// renderer 的真实栅格墨迹对齐，而不是拿字形当普通文字画。
    pub os_icon_id: String,
    pub color_id: String,
    pub label: String,
    pub hint: String,
    pub is_default: bool,
    /// 右缘小药丸的文字（AI 会话行 = 来源 `claude` / `codex`）；空 = 无。
    pub chip: String,
    /// 开关类命令的当前状态：`Some(true)` 画 ✓。`None` = 这行不是开关（一次
    /// 性动作），左列留空但**仍然占位**——同一组里一行缩进一行不缩进，标签
    /// 就成了锯齿。
    pub checked: Option<bool>,
}

/// Subsequence fuzzy score, or `None` if the needle isn't a subsequence of the
/// haystack. Consecutive runs and word-start matches are rewarded so intuitive
/// queries rank first (e.g. "nt" prefers "new tab" over "next"). An empty
/// needle matches everything with score 0, preserving declaration order.
#[cfg(test)]
fn fuzzy_score(needle: &str, haystack: &str) -> Option<i32> {
    pebrel_completions::command_search::CommandQuery::new(needle)
        .score(haystack)
        .map(|score| score as i32)
}

/// Scrollbar geometry shared by rendering and pointer input.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaletteScrollbar {
    /// Visual track `(x, y, w, h)`.
    pub track: (f32, f32, f32, f32),
    /// Visual thumb `(x, y, w, h)`.
    pub thumb: (f32, f32, f32, f32),
    /// Widened pointer target around the thin visual track.
    hit: (f32, f32, f32, f32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LauncherChip {
    pub filter: LauncherFilter,
    pub label: &'static str,
    pub count: usize,
    pub rect: (f32, f32, f32, f32),
    pub selected: bool,
}

impl LauncherChip {
    pub fn hit_test(&self, x: f32, y: f32) -> bool {
        let (cx, cy, cw, ch) = self.rect;
        x >= cx && x < cx + cw && y >= cy && y < cy + ch
    }
}

/// 与 `launcher-unified.html` 的 `.chip` 保持同一套水平节奏：左右 11px，
/// 标签与计数之间 6px。宽度必须基于 UI 字体的真实 cell，而不是经验常数；
/// 否则 CJK 双列标签或两位数计数会先于圆角底溢出。
const LAUNCHER_CHIP_PAD_X: f32 = 11.0;
const LAUNCHER_CHIP_TEXT_GAP: f32 = 6.0;

fn launcher_chip_width(label: &str, count: usize, cell_w: f32, scale: f32) -> f32 {
    let count = count.to_string();
    let text_w = (text_width_cols(label) + text_width_cols(&count)) as f32 * cell_w;
    text_w + (LAUNCHER_CHIP_PAD_X * 2.0 + LAUNCHER_CHIP_TEXT_GAP) * scale
}

fn launcher_chip_text_x(chip: &LauncherChip, count: &str, cell_w: f32, scale: f32) -> (f32, f32) {
    let label_x = chip.rect.0 + LAUNCHER_CHIP_PAD_X * scale;
    let count_w = text_width_cols(count) as f32 * cell_w;
    let count_x = chip.rect.0 + chip.rect.2 - LAUNCHER_CHIP_PAD_X * scale - count_w;
    (label_x, count_x)
}

impl PaletteScrollbar {
    pub fn hit_test(&self, x: f32, y: f32) -> bool {
        let (hx, hy, hw, hh) = self.hit;
        x >= hx && x < hx + hw && y >= hy && y < hy + hh
    }
}

/// Popup layout rectangles, all in physical pixels for the given `scale`.
pub struct PaletteLayout {
    /// Outer panel `(x, y, w, h)`.
    pub panel: (f32, f32, f32, f32),
    /// Query input box `(x, y, w, h)`.
    pub input: (f32, f32, f32, f32),
    /// Launcher-only group controls and their containing strip.
    pub chips: Vec<LauncherChip>,
    pub chip_band: Option<(f32, f32, f32, f32)>,
    /// Height of one standard result row.
    pub row_h: f32,
    /// Top Y of the first result row (or of its section header).
    pub list_y: f32,
    /// Scrollable list bounds `(x, y, w, h)`. Launcher rows use the HTML
    /// prototype's outer 6px list inset; other modes retain their current
    /// alignment with the query field.
    pub list: (f32, f32, f32, f32),
    /// Maximum rows drawn before the list scrolls.
    pub max_rows: usize,
    /// Keyboard-hint footer for picker modes; absent in the full command list.
    pub footer: Option<(f32, f32, f32, f32)>,
    /// Per-visible-row rects `(y, h)`; x/w span the panel's inner width. The
    /// picker's card geometry is non-uniform (hero card, section gaps), so
    /// rendering AND hit-testing must both read row rects from here instead
    /// of dividing by `row_h`.
    pub rows: Vec<(f32, f32)>,
    /// 分组表头：`(y, 标签, 右缘上下文)`。标签左对齐、右边拉一条淡色发丝线
    /// 到面板右缘；上下文非空时贴在线的右端（如「工作目录」那组挂当前 cwd
    /// ——这组动作作用在谁身上，写在标题上而不是每行重复）。
    ///
    /// 通用化之前这里是一对 `Option<f32>`，只够 hero 版式的「推荐 / 所有
    /// 选项」两条用；现在 hero 也走这个 vec，不再有第二套机制。
    pub groups: Vec<(f32, String, String)>,
    /// Present only when the filtered result set exceeds `max_rows`.
    pub scrollbar: Option<PaletteScrollbar>,
}

impl PaletteLayout {
    /// Visible-row index under a point, honoring the non-uniform card
    /// geometry. Points on section captions or card gaps return `None`.
    pub fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        let (lx, _, lw, _) = self.list;
        if x < lx || x >= lx + lw {
            return None;
        }
        self.rows.iter().position(|&(ry, rh)| y >= ry && y < ry + rh)
    }

    pub fn chip_at(&self, x: f32, y: f32) -> Option<LauncherFilter> {
        self.chips.iter().find(|chip| chip.hit_test(x, y)).map(|chip| chip.filter)
    }
}

/// Compute the centered popup layout for a window of `win_w` × `win_h`. The
/// command list and AI-session picker keep a fixed panel height (sized for
/// `max_rows`) so they don't jump as the match count changes while typing;
/// smaller one-shot pickers shrink to their content. Every palette mode uses
/// the same search-input geometry, keeping rendering, hover and click
/// hit-testing on one contract.
pub fn palette_layout(
    model: &CommandPalette,
    win_w: f32,
    win_h: f32,
    scale: f32,
    cell_w: f32,
    density: super::ui::tokens::Density,
) -> PaletteLayout {
    palette_layout_with_workspace_bounds(model, win_w, win_h, scale, cell_w, density, None)
}

pub(crate) fn palette_layout_with_workspace_bounds(
    model: &CommandPalette,
    win_w: f32,
    win_h: f32,
    scale: f32,
    cell_w: f32,
    density: super::ui::tokens::Density,
    workspace_bounds: Option<(f32, f32)>,
) -> PaletteLayout {
    let s = |v: f32| v * scale;
    let cell_w = cell_w.max(s(1.0));
    let margin = s(8.0);
    let pad = s(12.0);
    let cards = model.is_picker();
    let launcher = model.is_launcher();
    let row_h = s(if launcher { 42.0 } else { super::ui::tokens::control::dense_row(density) });
    // HTML launcher 的搜索行比结果行矮，空间来自 pal-in 的上下留白；其他模式
    // 继续保持输入框与结果行等高，避免改变既有命令面板。
    let input_h = if launcher { s(34.0) } else { row_h };
    let footer_h = if cards { s(36.0) } else { 0.0 };
    let header_h = if launcher { s(LAUNCHER_GROUP_HEADER_H) } else { s(24.0) };
    let gap = s(6.0);
    let hero_h = s(58.0);
    let chip_h = s(24.0);
    let chip_band_h = if launcher { chip_h + s(10.0) } else { 0.0 };
    let launcher_top_pad = s(14.0);
    let launcher_input_gap = s(6.0);
    // HTML launcher geometry: the list has 8px horizontal inset, 6px top
    // breathing room, and 8px bottom breathing room. Keeping these axes
    // separate prevents the icon tile from reading as glued to the panel.
    let launcher_list_pad_x = s(8.0);
    let launcher_list_pad_top = s(6.0);
    let launcher_list_pad_bottom = s(8.0);
    // 固定预留推荐 / Shell / SSH 三条标题，筛选或搜索不会改变面板高度。
    let launcher_group_reserve = header_h * 3.0;
    let max_rows = if launcher {
        let fixed = launcher_top_pad
            + input_h
            + launcher_input_gap
            + chip_band_h
            + launcher_list_pad_top
            + launcher_list_pad_bottom
            + launcher_group_reserve
            + footer_h;
        (((win_h - margin * 2.0 - fixed).max(row_h) / row_h).floor() as usize).clamp(1, 5)
    } else if model.mode == PaletteMode::AiSessions {
        // Session recovery is a quick chooser, not a history browser. Six
        // rows keep the pane scan-friendly while the existing scrollbar still
        // exposes older sessions.
        6usize
    } else if cards {
        10usize
    } else {
        8usize
    };
    let visible = model.filtered.len().min(max_rows);
    let hero = model.hero_row() && visible > 0;

    // List geometry relative to the list's top edge. Pickers lay cards out
    // with section captions and gaps (图4); the command list stays a dense
    // uniform grid.
    let mut rel_rows: Vec<(f32, f32)> = Vec::with_capacity(visible);
    let mut rel_groups: Vec<(f32, String, String)> = Vec::new();
    let mut y = 0.0f32;
    if launcher {
        // Launcher 与 HTML 一样同时保留 chips 和类别标题。标题本身承担分隔，
        // 行之间不再额外插缝，因此推荐项与普通项始终等高。
        let labels = model.group_labels(max_rows).unwrap_or_default();
        for group in &labels {
            if let Some((label, context)) = group {
                rel_groups.push((y, label.clone(), context.clone()));
                y += header_h;
            }
            rel_rows.push((y, row_h));
            y += row_h;
        }
        y = y.max(launcher_group_reserve + max_rows as f32 * row_h);
    } else if cards {
        let slots = visible.max(1);
        let mut rest = slots;
        if hero {
            rel_groups.push((
                y,
                model.language.pick("推荐", "Recommended").to_owned(),
                String::new(),
            ));
            y += header_h;
            rel_rows.push((y, hero_h));
            y += hero_h + s(10.0);
            rest = slots - 1;
            if rest > 0 {
                rel_groups.push((
                    y,
                    model.language.pick("所有选项", "All options").to_owned(),
                    String::new(),
                ));
                y += header_h;
            }
        } else if let Some(labels) = model.group_labels(max_rows) {
            // 分组版式：每遇到新的一组就插一条表头，然后铺该组的行。
            let count = labels.len();
            for (index, group) in labels.iter().enumerate() {
                if let Some((label, context)) = group {
                    rel_groups.push((y, label.clone(), context.clone()));
                    y += header_h;
                }
                rel_rows.push((y, row_h));
                y += row_h;
                if index + 1 < count {
                    y += gap;
                }
            }
            y += s(4.0);
            rest = 0;
        }
        for extra in 0..rest {
            if rel_rows.len() < visible {
                rel_rows.push((y, row_h));
            }
            y += row_h;
            if extra + 1 < rest {
                y += gap;
            }
        }
        if rest > 0 {
            y += s(4.0);
        }
    } else if let Some(labels) = model.group_labels(max_rows) {
        // 命令列表：均匀行距，但每组前面插一条表头。组与组之间再留半行呼吸，
        // 首组紧贴列表顶——顶上那条线不该和输入框贴出一道双边。
        for (index, group) in labels.iter().enumerate() {
            if let Some((label, context)) = group {
                if index > 0 {
                    y += s(6.0);
                }
                rel_groups.push((y, label.clone(), context.clone()));
                y += header_h;
            }
            rel_rows.push((y, row_h));
            y += row_h;
        }
        // 行少时也把面板撑到固定高度：否则每敲一个字面板都在长高缩矮。
        y = y.max(max_rows as f32 * row_h);
    } else {
        for _ in 0..max_rows {
            if rel_rows.len() < visible {
                rel_rows.push((y, row_h));
            }
            y += row_h;
        }
    }

    if model.mode == PaletteMode::AiSessions {
        // AI 会话只有 Claude/Codex 两组。为两条组标题和完整十行预留稳定高度，
        // 搜索过滤时只减少行，不移动面板边界和底栏，避免输入过程中整块 UI 跳动。
        let group_reserve = header_h * 2.0;
        let row_gaps = max_rows.saturating_sub(1) as f32 * gap;
        y = y.max(group_reserve + max_rows as f32 * row_h + row_gaps + s(4.0));
    }

    // 三个快捷面板属于同一个 UI 族：Shell launcher、命令面板和 AI 会话
    // 跳转都以终端工作区为水平基准。此前只有 launcher 使用工作区边界，另外
    // 两个仍固定请求 960 logical px，在 150% DPI 下会比 launcher 宽 216px。
    let desired_pw = workspace_bounds
        .map_or(s(960.0), |(left, right)| (right - left).max(0.0))
        .min(win_w - 2.0 * margin);
    let ph = if launcher {
        launcher_top_pad
            + input_h
            + launcher_input_gap
            + chip_band_h
            + launcher_list_pad_top
            + y
            + launcher_list_pad_bottom
            + footer_h
    } else {
        pad + input_h + s(8.0) + chip_band_h + y + if cards { footer_h } else { pad }
    };
    let top = launcher.then_some(96.0);
    let pane = workspace_bounds.map_or_else(
        || layout_geometry::pane_geometry(win_w, win_h, scale, desired_pw, ph, 8.0, 12.0, top),
        |bounds| {
            layout_geometry::pane_geometry_in_horizontal_bounds(
                win_w, win_h, scale, desired_pw, ph, 8.0, 12.0, top, bounds,
            )
        },
    );
    let (px, py, pw, ph) = pane.panel;

    let input = if launcher {
        (
            px + s(LAUNCHER_CONTENT_INSET),
            py + launcher_top_pad,
            pw - s(LAUNCHER_CONTENT_INSET * 2.0),
            input_h,
        )
    } else {
        (px + pad, py + pad, pw - 2.0 * pad, input_h)
    };
    let chip_band = launcher.then_some((
        // chip 与 SSH glyph 共用 `launcher_icon_ink_span` 的左线；绘制端会用
        // 实际 raster bounds 把墨迹精确放到这里，而不是假定 glyph 从 cell x 起墨。
        launcher_icon_ink_span(px + s(LAUNCHER_CONTENT_INSET), scale).0,
        input.1 + input_h + launcher_input_gap,
        pw - s(LAUNCHER_CONTENT_INSET * 2.0),
        chip_band_h,
    ));
    let mut chips = Vec::new();
    if let Some((band_x, band_y, _, band_h)) = chip_band {
        // 胶囊属于整条分组背景带，必须在带内居中；直接拿 band_y 会把全部
        // 10px 留白压到底部，文字虽在胶囊内居中，整组仍会显得向上漂。
        let chip_y = layout_geometry::centered_y(band_y, band_h, chip_h);
        let mut chip_x = band_x;
        for (filter, count) in model.launcher_chip_counts() {
            let label = filter.label(model.language);
            let chip_w = launcher_chip_width(label, count, cell_w, scale);
            chips.push(LauncherChip {
                filter,
                label,
                count,
                rect: (chip_x, chip_y, chip_w, chip_h),
                selected: model.launcher_filter() == filter,
            });
            chip_x += chip_w + s(6.0);
        }
    }
    let list_y = if launcher {
        chip_band.map_or(input.1 + input_h, |(_, by, _, bh)| by + bh) + launcher_list_pad_top
    } else {
        py + pad + input_h + s(8.0) + chip_band_h
    };
    let needs_scrollbar = model.filtered.len() > max_rows && max_rows > 0;
    let (list_x, list_w) = if launcher {
        // 滚动条占据右侧原本的 8px inset。再预留同样一份间距后，选中行
        // 到滚动条的可见空隙才与选中行到面板左缘一致，不会右边贴住。
        let right_pad =
            if needs_scrollbar { launcher_list_pad_x * 2.0 } else { launcher_list_pad_x };
        (px + launcher_list_pad_x, pw - launcher_list_pad_x - right_pad)
    } else {
        (input.0, input.2)
    };
    let rows = rel_rows.into_iter().map(|(ry, rh)| (list_y + ry, rh)).collect();
    let groups = rel_groups.into_iter().map(|(gy, label, ctx)| (list_y + gy, label, ctx)).collect();

    let footer = cards.then_some((px, py + ph - footer_h, pw, footer_h));
    let scrollbar = needs_scrollbar.then(|| {
        let track_w = s(3.0);
        let track_x = px + pw - s(8.0);
        let track_h = y.max(row_h);
        let visible_fraction = max_rows as f32 / model.filtered.len() as f32;
        let thumb_h = (track_h * visible_fraction).max(s(28.0)).min(track_h);
        let max_scroll = model.max_scroll(max_rows);
        let fraction = if max_scroll == 0 {
            0.0
        } else {
            model.scroll_start(max_rows) as f32 / max_scroll as f32
        };
        let thumb_y = list_y + (track_h - thumb_h) * fraction;
        PaletteScrollbar {
            track: (track_x, list_y, track_w, track_h),
            thumb: (track_x, thumb_y, track_w, thumb_h),
            // 细滚动条保持克制，但命中区必须足够宽，避免高 DPI 下难以抓取。
            hit: (track_x - s(6.0), list_y, track_w + s(12.0), track_h),
        }
    });

    PaletteLayout {
        panel: (px, py, pw, ph),
        input,
        chips,
        chip_band,
        row_h,
        list_y,
        list: (list_x, list_y, list_w, y),
        max_rows,
        footer,
        rows,
        groups,
        scrollbar,
    }
}

/// Launcher 搜索区与 icon tile 外框共用的基础内容线。
const PICKER_ICON_BOX: f32 = 28.0;
const LAUNCHER_CONTENT_INSET: f32 = 16.0;
/// SSH glyph 的真实墨迹在 28px tile 内左右各留出的安全边距。过滤 chip 与
/// glyph 墨迹共用这条线，不能再分别用 tile、cell 或经验槽宽推算。
const LAUNCHER_ICON_OPTICAL_INSET: f32 = 6.0;
const LAUNCHER_ICON_INK_W: f32 = PICKER_ICON_BOX - LAUNCHER_ICON_OPTICAL_INSET * 2.0;

fn launcher_icon_ink_span(tile_left: f32, scale: f32) -> (f32, f32) {
    (tile_left + LAUNCHER_ICON_OPTICAL_INSET * scale, LAUNCHER_ICON_INK_W * scale)
}

const LAUNCHER_GROUP_HEADER_H: f32 = 28.0;

fn text_width_cols(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// Paths keep their root context; overflow is cut at the tail with an
/// ellipsis, matching the mockup's right-aligned path column.
fn fit_head(value: &str, budget: usize) -> String {
    let width = |ch: char| ch.width().unwrap_or(0);
    let total: usize = value.chars().map(width).sum();
    if total <= budget {
        return value.to_owned();
    }
    if budget <= 1 {
        return "…".to_owned();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in value.chars() {
        let w = width(ch);
        if used + w > budget - 1 {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

fn fit_right_detail(value: &str, budget: usize, right: f32, cell_w: f32) -> (String, f32) {
    let shown = fit_head(value, budget);
    let x = right - text_width_cols(&shown) as f32 * cell_w;
    (shown, x)
}

/// 路径的**头部**省略：`D:\a\b\…\nebula`。与 [`fit_head`] 相反，因为这两处
/// 要保住的信息在两头——picker 的路径列扫的是共同前缀（哪个盘、哪个用户），
/// 分组表头挂的那个 cwd 扫的是尾巴（在哪个项目里）。
fn fit_tail(value: &str, budget: usize) -> String {
    let width = |ch: char| ch.width().unwrap_or(0);
    let total: usize = value.chars().map(width).sum();
    if total <= budget {
        return value.to_owned();
    }
    if budget <= 1 {
        return "…".to_owned();
    }
    let mut tail: Vec<char> = Vec::new();
    let mut used = 0usize;
    for ch in value.chars().rev() {
        let w = width(ch);
        if used + w > budget - 1 {
            break;
        }
        tail.push(ch);
        used += w;
    }
    let mut out = String::from("…");
    out.extend(tail.into_iter().rev());
    out
}

/// `PaletteRow::color_id` 的 `ai:` 命名空间曾在这里解析成 claude / codex 的
/// 品牌纹理。2026-08-02 撤掉：AI 会话统一走 [`AI_SESSION_GLYPH`] 双星字形，
/// 来源由分组承担。Shell / Profile 行的彩色真标不受影响——那是识别不同的
/// **程序**，与「同一类事物的不同来源」不是一回事。
#[cfg(test)]
#[path = "command_palette/tests.rs"]
mod tests;
