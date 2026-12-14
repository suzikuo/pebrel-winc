//! 系统托盘常驻图标 + agent attention 状态（future_planning `T1-3`）。
//!
//! 终端最常见的姿态是「压在别的窗口底下跑着 agent」：任务栏闪烁会被忽略、
//! toast 会过期，而托盘图标一直在。任一 agent 停下来等输入时图标翻转成
//! attention 态（右上角小橙点），右键菜单列出所有 agent pane 与状态，点击
//! 直达来源 pane——由宿主壳体路由到对应窗口的同一条聚焦语义。
//!
//! # 线程模型
//!
//! `Shell_NotifyIconW` 的回调消息需要一个窗口收；不能挂在 winit 的窗口上
//! （fork 治理红线：不往窗口层塞策略）。托盘因此拥有自己的线程：一扇永不
//! 显示的 Win32 窗口 + 独立消息泵。app 侧只做两件事——把 agent 清单写进
//! [`STATE`]、`PostMessageW` 摇醒托盘线程；托盘线程反向只通过注册的
//! [`TrayAction`] 回调把用户动作交回所属壳体。两个方向都不共享锁跨越阻塞调用。
//!
//! 状态推送挂在既有的 1 Hz chrome 时钟（与会话自动保存同一节拍）：托盘是
//! 环境信息面，秒级延迟无感，换来的是零新增定时器与天然去抖。

/// GPUI 托盘动作：聚焦某个 pane，或真正退出驻留进程。
/// 旧壳回调路径不使用此枚举，菜单也没有「退出」。
#[derive(Debug, Clone, Copy)]
pub enum GpuiTrayCommand {
    Focus(Option<u64>),
    Quit,
}

/// 壳体私有的窗口路由令牌：旧壳编码宿主窗口 id，GPUI 托盘不使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrayRoute(u64);

impl TrayRoute {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// 托盘交回壳体的动作。事件循环细节由各壳体的回调处理器决定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Focus { pane: Option<u64>, route: Option<TrayRoute> },
    Quit,
}

/// 托盘菜单里的一行：一个正在跑 AI CLI 的 pane。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayAgent {
    /// 宿主壳体的路由令牌；旧壳用它把焦点送回来源窗口。
    pub route: TrayRoute,
    pub pane: u64,
    /// 菜单文案：「claude · nebula」（程序名 + cwd 尾段）。
    pub label: String,
    /// CLI 停在半路等用户（权限确认/提问），比「回合完成」更强。
    pub needs_attention: bool,
}

/// 托盘在独立线程上构建，拿不到 GPUI 应用状态里的语言，只能读已保存的设置。
pub(crate) fn menu_language() -> crate::i18n::UiLanguage {
    crate::i18n::LanguagePreference::from(pebrel_settings::RuntimeSettings::load().language)
        .resolved()
}

#[cfg(all(windows, feature = "legacy-shell"))]
pub(crate) fn set_action_handler(handler: impl Fn(TrayAction) + Send + Sync + 'static) {
    win::set_action_handler(false, handler);
}
#[cfg(all(windows, feature = "gpui-shell"))]
pub use win::init_gpui;
#[cfg(windows)]
pub use win::{refresh_app_icon, set_enabled, shutdown, update};

#[cfg(not(windows))]
pub use crate::platform::tray_native::{
    init_gpui, refresh_app_icon, set_enabled, shutdown, update,
};

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Mutex, OnceLock};

    use super::TrayAgent;
    use crate::i18n::{Message, UiLanguage};

    /// 托盘回调（lParam 携带鼠标消息；未 SETVERSION 的经典 v0 语义，
    /// Win7 至今行为一致，不依赖 v4 的坐标打包）。
    const WM_APP_TRAY: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 1;
    /// STATE.agents 变了：重读并 NIM_MODIFY 图标/气泡提示。
    const WM_APP_REFRESH: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 2;
    /// STATE.enabled 变了：NIM_ADD / NIM_DELETE。
    const WM_APP_SET: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 3;
    /// 进程收尾：删图标 + 退出消息泵（不删的话图标要等用户悬停才消失）。
    const WM_APP_SHUTDOWN: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 4;
    const WM_APP_ICON: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 5;

    /// 菜单命令 id 的起点；`MENU_AGENT_BASE + i` = 聚焦第 i 个 agent。
    const MENU_AGENT_BASE: usize = 1000;
    /// 「显示 Pebrel」——没有 agent 时托盘仍要能把窗口捞回来。
    const MENU_SHOW: usize = 1;
    /// GPUI 驻留：hide 之后可能只剩托盘，需要一条真退出。旧壳没有此项。
    const MENU_QUIT: usize = 2;

    struct Shared {
        agents: Vec<TrayAgent>,
        enabled: bool,
    }

    struct ActionSink {
        include_quit: bool,
        handler: Box<dyn Fn(super::TrayAction) + Send + Sync>,
    }

    /// 宿主壳体的动作回调：GPUI 映射为命令，旧壳映射为窗口事件。
    static ACTIONS: OnceLock<ActionSink> = OnceLock::new();
    static STATE: Mutex<Shared> = Mutex::new(Shared { agents: Vec::new(), enabled: false });
    /// 托盘窗口句柄（isize 形态跨线程存取；0 = 线程未起或窗口未建）。
    static HWND: AtomicIsize = AtomicIsize::new(0);
    static THREAD_STARTED: AtomicBool = AtomicBool::new(false);
    static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

    fn state() -> std::sync::MutexGuard<'static, Shared> {
        // 中毒只表示某线程带锁 panic；清单本身是普通数据，继续用。
        STATE.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn set_action_handler(
        include_quit: bool,
        handler: impl Fn(super::TrayAction) + Send + Sync + 'static,
    ) {
        let _ = ACTIONS.set(ActionSink { include_quit, handler: Box::new(handler) });
    }

    /// GPUI 主窗：点击托盘时发 [`super::GpuiTrayCommand`]。
    #[cfg_attr(not(feature = "gpui-shell"), allow(dead_code))]
    pub fn init_gpui(on_command: impl Fn(super::GpuiTrayCommand) + Send + Sync + 'static) {
        set_action_handler(true, move |action| on_command(gpui_command(action)));
    }

    fn gpui_command(action: super::TrayAction) -> super::GpuiTrayCommand {
        match action {
            super::TrayAction::Focus { pane, .. } => super::GpuiTrayCommand::Focus(pane),
            super::TrayAction::Quit => super::GpuiTrayCommand::Quit,
        }
    }

    /// 开/关托盘图标（设置·高级）。开 = 保证线程在跑并 NIM_ADD；
    /// 关 = 只删图标，线程留着（重开是高频往复，不值得反复建窗）。
    pub fn set_enabled(enabled: bool) {
        state().enabled = enabled;
        if enabled {
            ensure_thread();
        }
        post(WM_APP_SET);
    }

    /// 发布最新 agent 清单。内容没变就不打扰托盘线程（1 Hz 调用方无需去抖）。
    /// 关闭期间仍保留最新清单，下次启用时菜单与提示不用等下一拍。
    pub fn update(agents: Vec<TrayAgent>) {
        let enabled = {
            let mut shared = state();
            if shared.agents == agents {
                return;
            }
            shared.agents = agents;
            shared.enabled
        };
        if enabled {
            post(WM_APP_REFRESH);
        }
    }

    /// 进程退出前删掉图标。best-effort：托盘线程没起过就什么都不用做。
    pub fn shutdown() {
        post(WM_APP_SHUTDOWN);
    }

    pub fn refresh_app_icon() {
        post(WM_APP_ICON);
    }

    fn post(message: u32) {
        let hwnd = HWND.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: hwnd 由托盘线程发布且只在 WM_APP_SHUTDOWN 后失效；
            // PostMessageW 对已销毁窗口安全失败。
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd as _, message, 0, 0);
            }
        }
    }

    fn ensure_thread() {
        if THREAD_STARTED.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Err(err) = std::thread::Builder::new().name("nebula-tray".into()).spawn(tray_thread)
        {
            THREAD_STARTED.store(false, Ordering::SeqCst);
            log::warn!("tray: failed to spawn tray thread: {err}");
        }
    }

    // ─── 托盘线程 ────────────────────────────────────────────────────────

    /// 托盘线程本地资源：两个状态图标 + 图标是否已挂在通知区。
    struct Icons {
        normal: isize,
        attention: isize,
        added: bool,
    }

    impl Drop for Icons {
        fn drop(&mut self) {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon(self.normal as _);
                windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon(self.attention as _);
            }
        }
    }

    thread_local! {
        static ICONS: RefCell<Option<Icons>> = const { RefCell::new(None) };
    }

    fn tray_thread() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CW_USEDEFAULT, CreateWindowExW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
            RegisterWindowMessageW, TranslateMessage, WNDCLASSW, WS_OVERLAPPED,
        };

        // Explorer broadcasts this to top-level windows after rebuilding the taskbar.
        let taskbar_created = unsafe { RegisterWindowMessageW(windows_sys::w!("TaskbarCreated")) };
        if taskbar_created != 0 {
            let _ = TASKBAR_CREATED.set(taskbar_created);
        } else {
            log::warn!("tray: could not register the taskbar restart message");
        }

        let class_name = wide("NebulaTrayWindow");
        // SAFETY: 类名/实例句柄在调用期间有效；重复注册返回 0 也无妨——
        // 单进程只会走到这里一次（THREAD_STARTED 闸）。
        unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(tray_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);
            // 隐藏顶层窗口（不是 message-only：通知区回调对 HWND_MESSAGE
            // 窗口在部分 Windows 版本上不投递）。永不 ShowWindow。
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                wide("Nebula Tray").as_ptr(),
                WS_OVERLAPPED,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                log::warn!("tray: CreateWindowExW failed; tray icon disabled");
                return;
            }
            HWND.store(hwnd as isize, Ordering::Release);

            let icons = build_icons();
            ICONS.with(|slot| {
                *slot.borrow_mut() = Some(Icons {
                    normal: icons.0 as isize,
                    attention: icons.1 as isize,
                    added: false,
                })
            });
            // init 与首次 set_enabled 之间可能已经积累了状态：起跑先对齐。
            apply_enabled(hwnd);

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: windows_sys::Win32::Foundation::HWND,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DefWindowProcW, PostQuitMessage, WM_LBUTTONUP, WM_RBUTTONUP,
        };
        if TASKBAR_CREATED.get() == Some(&msg) {
            // The same broadcast can follow a DPI change. Delete any surviving
            // registration before re-adding so this is safe to run repeatedly.
            remove_icon(hwnd);
            apply_enabled(hwnd);
            return 0;
        }
        match msg {
            WM_APP_TRAY => {
                match lparam as u32 {
                    // 左键 = 最短路径：直达最需要人的 pane。
                    WM_LBUTTONUP => focus_best(),
                    WM_RBUTTONUP => show_menu(hwnd),
                    _ => {},
                }
                0
            },
            WM_APP_REFRESH => {
                refresh_icon(hwnd);
                0
            },
            WM_APP_SET => {
                apply_enabled(hwnd);
                0
            },
            WM_APP_ICON => {
                replace_app_icon(hwnd);
                0
            },
            WM_APP_SHUTDOWN => {
                remove_icon(hwnd);
                // SAFETY: 本线程的消息泵，退出后线程结束。
                unsafe { PostQuitMessage(0) };
                0
            },
            // SAFETY: 转发给默认过程，参数原样透传。
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    /// 左键/菜单兜底的聚焦策略：先挑等输入的，再挑任意 agent，最后裸窗口。
    fn focus_best() {
        let target = {
            let shared = state();
            shared
                .agents
                .iter()
                .find(|agent| agent.needs_attention)
                .or_else(|| shared.agents.first())
                .cloned()
        };
        send_focus(target);
    }

    fn focus_action(agent: Option<&TrayAgent>) -> super::TrayAction {
        match agent {
            Some(agent) => {
                super::TrayAction::Focus { pane: Some(agent.pane), route: Some(agent.route) }
            },
            // 没有 agent：把第一扇窗捞到前台（旧壳对 None 窗口 id 的
            // FocusWindow 就是这个语义）。
            None => super::TrayAction::Focus { pane: None, route: None },
        }
    }

    fn send_focus(agent: Option<TrayAgent>) {
        let Some(sink) = ACTIONS.get() else { return };
        (sink.handler)(focus_action(agent.as_ref()));
    }

    fn build_menu(
        agents: &[TrayAgent],
        include_quit: bool,
        language: UiLanguage,
    ) -> windows_sys::Win32::UI::WindowsAndMessaging::HMENU {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, MF_SEPARATOR, MF_STRING,
        };

        // 构建与模态展示分开，回归测试才能检查真实 HMENU，而不启动托盘线程。
        // SAFETY: 文案缓冲活过 AppendMenuW（菜单复制内容）；调用方负责销毁菜单。
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return menu;
            }
            for (index, agent) in agents.iter().enumerate() {
                // 状态点进文案：菜单不画自定义图形，实心/空心圈已经把
                // 「等你」和「在跑」分开。
                let text = wide(&if agent.needs_attention {
                    format!(
                        "● {}",
                        language.format(Message::TrayAgentWaiting, &[("agent", &agent.label)])
                    )
                } else {
                    format!("○ {}", agent.label)
                });
                AppendMenuW(menu, MF_STRING, MENU_AGENT_BASE + index, text.as_ptr());
            }
            // 没有 agent 时整组都不存在，避免空提示或孤立分隔线占据菜单顶部。
            if !agents.is_empty() {
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            }
            let show = wide(language.text(Message::TrayShow));
            AppendMenuW(menu, MF_STRING, MENU_SHOW, show.as_ptr());
            // 旧壳没有托盘「退出」：真退出是 window+detached 都空。GPUI hide
            // 之后可能只剩托盘，所以只在支持退出的壳体回调路径上加这一项。
            if include_quit {
                let quit = wide(language.text(Message::TrayQuit));
                AppendMenuW(menu, MF_STRING, MENU_QUIT, quit.as_ptr());
            }
            menu
        }
    }

    fn show_menu(hwnd: windows_sys::Win32::Foundation::HWND) {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DestroyMenu, GetCursorPos, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
            TPM_RIGHTBUTTON, TrackPopupMenu, WM_NULL,
        };

        // 菜单期间用快照：TrackPopupMenu 是模态泵，STATE 可能被 1 Hz 更新，
        // 命令 id 必须映射回打开菜单那一刻的清单。
        let agents = state().agents.clone();

        // SAFETY: 菜单由本函数持有/销毁。SetForegroundWindow + WM_NULL 保留
        // TrackPopupMenu 在托盘场景中点外部收合的行为。
        unsafe {
            let include_quit = ACTIONS.get().is_some_and(|sink| sink.include_quit);
            let menu = build_menu(&agents, include_quit, super::menu_language());
            if menu.is_null() {
                return;
            }
            let mut point = POINT { x: 0, y: 0 };
            GetCursorPos(&mut point);
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                point.x,
                point.y,
                0,
                hwnd,
                std::ptr::null(),
            ) as usize;
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);

            if cmd == MENU_SHOW {
                send_focus(None);
            } else if cmd == MENU_QUIT {
                if let Some(sink) = ACTIONS.get() {
                    (sink.handler)(super::TrayAction::Quit);
                }
            } else if cmd >= MENU_AGENT_BASE {
                send_focus(agents.get(cmd - MENU_AGENT_BASE).cloned());
            }
        }
    }

    // ─── 通知区图标 ──────────────────────────────────────────────────────

    fn notify_data(
        hwnd: windows_sys::Win32::Foundation::HWND,
    ) -> windows_sys::Win32::UI::Shell::NOTIFYICONDATAW {
        // SAFETY: NOTIFYICONDATAW 是纯 POD，零值是合法起点。
        let mut data: windows_sys::Win32::UI::Shell::NOTIFYICONDATAW =
            unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<windows_sys::Win32::UI::Shell::NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data
    }

    /// 依据 STATE 计算图标形态并 NIM_MODIFY；未挂图标时什么都不做。
    fn refresh_icon(hwnd: windows_sys::Win32::Foundation::HWND) {
        use windows_sys::Win32::UI::Shell::{NIF_ICON, NIF_TIP, NIM_MODIFY, Shell_NotifyIconW};

        let (agent_count, attention_count) = {
            let shared = state();
            let attention = shared.agents.iter().filter(|agent| agent.needs_attention).count();
            (shared.agents.len(), attention)
        };
        ICONS.with(|slot| {
            let slot = slot.borrow();
            let Some(icons) = slot.as_ref().filter(|icons| icons.added) else { return };
            let mut data = notify_data(hwnd);
            data.uFlags = NIF_ICON | NIF_TIP;
            data.hIcon = (if attention_count > 0 { icons.attention } else { icons.normal }) as _;
            let tip = if agent_count == 0 {
                crate::brand::NAME.to_owned()
            } else if attention_count > 0 {
                super::menu_language()
                    .format(Message::TrayTipWaiting, &[("count", &attention_count.to_string())])
            } else {
                super::menu_language()
                    .format(Message::TrayTipRunning, &[("count", &agent_count.to_string())])
            };
            copy_tip(&mut data.szTip, &tip);
            // SAFETY: data 完整初始化且 hwnd 属于本线程。
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        });
    }

    fn apply_enabled(hwnd: windows_sys::Win32::Foundation::HWND) {
        use windows_sys::Win32::UI::Shell::{
            NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, Shell_NotifyIconW,
        };

        let enabled = state().enabled;
        ICONS.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(icons) = slot.as_mut() else { return };
            if enabled && !icons.added {
                let mut data = notify_data(hwnd);
                data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                data.uCallbackMessage = WM_APP_TRAY;
                data.hIcon = icons.normal as _;
                copy_tip(&mut data.szTip, crate::brand::NAME);
                // SAFETY: 同上；失败（如 explorer 未起）留 added=false，
                // 下一次 WM_APP_SET 重试。
                if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0 {
                    icons.added = true;
                }
            } else if !enabled && icons.added {
                let data = notify_data(hwnd);
                // SAFETY: 删除只需要 hWnd/uID。
                unsafe {
                    windows_sys::Win32::UI::Shell::Shell_NotifyIconW(
                        windows_sys::Win32::UI::Shell::NIM_DELETE,
                        &data,
                    )
                };
                icons.added = false;
            }
        });
        if enabled {
            refresh_icon(hwnd);
        }
    }

    fn remove_icon(hwnd: windows_sys::Win32::Foundation::HWND) {
        ICONS.with(|slot| {
            let mut slot = slot.borrow_mut();
            if let Some(icons) = slot.as_mut().filter(|icons| icons.added) {
                let data = notify_data(hwnd);
                // SAFETY: 同 apply_enabled 的删除分支。
                unsafe {
                    windows_sys::Win32::UI::Shell::Shell_NotifyIconW(
                        windows_sys::Win32::UI::Shell::NIM_DELETE,
                        &data,
                    )
                };
                icons.added = false;
            }
        });
    }

    // ─── 图标像素 ────────────────────────────────────────────────────────

    fn replace_app_icon(hwnd: windows_sys::Win32::Foundation::HWND) {
        let (normal, attention) = build_icons();
        let replacement =
            Icons { normal: normal as isize, attention: attention as isize, added: false };
        if normal.is_null() || attention.is_null() {
            return;
        }
        remove_icon(hwnd);
        ICONS.with(|slot| *slot.borrow_mut() = Some(replacement));
        apply_enabled(hwnd);
    }

    /// 从内嵌 logo 造两个 HICON：常态 + attention（右上角小橙点）。
    /// 失败退化为空句柄——Shell_NotifyIconW 会用系统默认图标，托盘仍可用。
    fn build_icons() -> (
        windows_sys::Win32::UI::WindowsAndMessaging::HICON,
        windows_sys::Win32::UI::WindowsAndMessaging::HICON,
    ) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};

        // SAFETY: GetSystemMetrics 无前置条件。
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64) as u32;
        let Some(base) = crate::app_icon::rgba(crate::app_icon::selected(), size) else {
            log::warn!("tray: embedded logo failed to decode");
            return (std::ptr::null_mut(), std::ptr::null_mut());
        };
        let normal = create_icon(size, base.as_raw());

        let mut attention_pixels = base.clone();
        crate::app_icon::draw_attention_dot(attention_pixels.as_mut(), size);
        let attention = create_icon(size, attention_pixels.as_raw());
        (normal, attention)
    }

    /// RGBA（直 alpha）→ HICON：32bpp 预乘 BGRA DIB + 单色掩码。
    fn create_icon(size: u32, rgba: &[u8]) -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
            DeleteObject,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};

        // SAFETY: header 描述的缓冲由 CreateDIBSection 分配并在拷贝期间有效；
        // 两个位图在 CreateIconIndirect 后立即释放（图标持有自己的副本）。
        unsafe {
            let mut header: BITMAPINFOHEADER = std::mem::zeroed();
            header.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            header.biWidth = size as i32;
            // 负高 = 自顶向下，行序与解码像素一致，免得手工翻转。
            header.biHeight = -(size as i32);
            header.biPlanes = 1;
            header.biBitCount = 32;
            header.biCompression = BI_RGB;
            let info = BITMAPINFO { bmiHeader: header, bmiColors: std::mem::zeroed() };

            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let color = CreateDIBSection(
                std::ptr::null_mut(),
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if color.is_null() || bits.is_null() {
                return std::ptr::null_mut();
            }
            let out = std::slice::from_raw_parts_mut(bits.cast::<u8>(), rgba.len());
            for (dst, src) in out.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
                let alpha = src[3] as u32;
                // 预乘：DWM 按 premultiplied 合成托盘图标，直 alpha 会在
                // 深色任务栏上泛白边。
                dst[0] = (src[2] as u32 * alpha / 255) as u8;
                dst[1] = (src[1] as u32 * alpha / 255) as u8;
                dst[2] = (src[0] as u32 * alpha / 255) as u8;
                dst[3] = src[3];
            }

            let mask = CreateBitmap(size as i32, size as i32, 1, 1, std::ptr::null());
            let icon_info =
                ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
            let icon = CreateIconIndirect(&icon_info);
            DeleteObject(color);
            DeleteObject(mask);
            icon
        }
    }

    // ─── 小工具 ─────────────────────────────────────────────────────────

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// UTF-16 截断拷贝进 szTip（128 wchar，含 NUL）。
    fn copy_tip(tip: &mut [u16; 128], text: &str) {
        let mut cursor = 0;
        for unit in text.encode_utf16() {
            if cursor >= tip.len() - 1 {
                break;
            }
            tip[cursor] = unit;
            cursor += 1;
        }
        tip[cursor] = 0;
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DestroyMenu, GetMenuItemCount, GetMenuItemID, GetMenuState, GetMenuStringW, HMENU,
            MF_BYPOSITION, MF_GRAYED, MF_SEPARATOR,
        };

        struct Menu(HMENU);

        impl Drop for Menu {
            fn drop(&mut self) {
                // SAFETY: 测试独占此菜单，断言失败时也要释放原生句柄。
                unsafe { DestroyMenu(self.0) };
            }
        }

        #[test]
        fn native_tray_menu_omits_empty_agent_group_and_preserves_commands() {
            let agents = [
                TrayAgent {
                    route: super::super::TrayRoute::default(),
                    pane: 11,
                    label: "Codex".into(),
                    needs_attention: false,
                },
                TrayAgent {
                    route: super::super::TrayRoute::default(),
                    pane: 22,
                    label: "Claude".into(),
                    needs_attention: true,
                },
            ];
            // 两条菜单路径都覆盖空/非空；不修改进程级回调或真实托盘状态。
            for include_quit in [false, true] {
                for entries in [&[][..], &agents[..]] {
                    let menu = Menu(build_menu(entries, include_quit, UiLanguage::ZhCn));
                    assert!(!menu.0.is_null());
                    let show_index = if entries.is_empty() { 0 } else { 3 };
                    // SAFETY: 句柄有效，索引受构建的菜单长度约束，字符缓冲可写。
                    unsafe {
                        assert_eq!(
                            GetMenuItemCount(menu.0),
                            show_index + 1 + i32::from(include_quit)
                        );
                        assert_eq!(GetMenuItemID(menu.0, show_index), MENU_SHOW as u32);
                        assert_eq!(
                            GetMenuState(menu.0, 0, MF_BYPOSITION) & (MF_SEPARATOR | MF_GRAYED),
                            0
                        );
                        if include_quit {
                            assert_eq!(GetMenuItemID(menu.0, show_index + 1), MENU_QUIT as u32);
                        }
                        if !entries.is_empty() {
                            assert_eq!(GetMenuItemID(menu.0, 0), MENU_AGENT_BASE as u32);
                            assert_eq!(GetMenuItemID(menu.0, 1), (MENU_AGENT_BASE + 1) as u32);
                            assert_ne!(GetMenuState(menu.0, 2, MF_BYPOSITION) & MF_SEPARATOR, 0);
                            let mut text = [0u16; 128];
                            let count = GetMenuStringW(
                                menu.0,
                                1,
                                text.as_mut_ptr(),
                                text.len() as i32,
                                MF_BYPOSITION,
                            );
                            assert_eq!(
                                String::from_utf16(&text[..count as usize]).unwrap(),
                                "● Claude — 等待输入"
                            );
                        }
                    }
                }
            }
        }

        #[test]
        fn native_tray_menu_follows_ui_language() {
            let agents = [TrayAgent {
                route: super::super::TrayRoute::default(),
                pane: 22,
                label: "Claude".into(),
                needs_attention: true,
            }];
            let menu = Menu(build_menu(&agents, true, UiLanguage::EnUs));
            let text = |index| {
                let mut text = [0u16; 128];
                // SAFETY: 句柄有效，索引受构建的菜单长度约束，字符缓冲可写。
                let count = unsafe {
                    GetMenuStringW(
                        menu.0,
                        index,
                        text.as_mut_ptr(),
                        text.len() as i32,
                        MF_BYPOSITION,
                    )
                };
                String::from_utf16(&text[..count as usize]).unwrap()
            };
            assert_eq!(text(0), "● Claude — waiting for input");
            assert_eq!(text(2), "Show Pebrel");
            assert_eq!(text(3), "Quit");
        }

        #[test]
        fn tray_focus_action_preserves_route_and_shells_map_actions_independently() {
            use crate::tray::{GpuiTrayCommand, TrayAction, TrayRoute};

            let route = TrayRoute::new(7);
            let agent =
                TrayAgent { route, pane: 11, label: "Codex".into(), needs_attention: false };
            let focused = TrayAction::Focus { pane: Some(11), route: Some(route) };
            assert_eq!(focus_action(Some(&agent)), focused);
            assert_eq!(focus_action(None), TrayAction::Focus { pane: None, route: None });
            // GPUI 不消费旧壳路由令牌，只按 pane 聚焦；退出动作原样透传。
            assert!(matches!(gpui_command(focused), GpuiTrayCommand::Focus(Some(11))));
            assert!(matches!(
                gpui_command(TrayAction::Focus { pane: None, route: None }),
                GpuiTrayCommand::Focus(None)
            ));
            assert!(matches!(gpui_command(TrayAction::Quit), GpuiTrayCommand::Quit));
        }
    }
}
