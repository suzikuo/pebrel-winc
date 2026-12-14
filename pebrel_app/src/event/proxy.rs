//! Legacy event delivery for application services and movable terminal panes.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use winit::event_loop::EventLoopProxy;
use winit::window::WindowId;

use pebrel_terminal::event::{Event as TerminalEvent, EventListener};

use super::{Event, EventType};
use crate::display::window::Window;
use crate::message_bar::Message;
use crate::notify::Notification;
use crate::runtime_api::RuntimeCallback;

static TOAST_PROXY: OnceLock<EventLoopProxy<Event>> = OnceLock::new();

pub(crate) fn init_toast_proxy(proxy: EventLoopProxy<Event>) {
    let _ = TOAST_PROXY.set(proxy);
}

/// 托盘动作经旧壳事件循环路由：保留来源窗口 id，裸显示落到第一扇窗。
#[cfg(windows)]
pub(crate) fn init_tray_proxy(proxy: EventLoopProxy<Event>) {
    crate::tray::set_action_handler(move |action| {
        let (pane, window) = match action {
            crate::tray::TrayAction::Focus { pane, route } => {
                (pane, route.map(|route| WindowId::from(route.raw())))
            },
            crate::tray::TrayAction::Quit => return,
        };
        let _ = proxy.send_event(Event::new(EventType::FocusWindow { pane }, window));
    });
}

/// Flash even when the toast is throttled. Capture only IDs for the WinRT callback.
pub(crate) fn deliver(window: &Window, notification: &Notification, pane: Option<u64>) {
    window.set_urgent(true);
    crate::notify::deliver_legacy(notification, || {
        let window_id = window.id();
        let proxy = TOAST_PROXY.get()?.clone();
        Some(Arc::new(move || {
            let _ = proxy.send_event(Event::new(EventType::FocusWindow { pane }, window_id));
        }))
    });
}

pub(crate) fn message_sink(proxy: EventLoopProxy<Event>) -> impl Fn(Message) {
    move |message| {
        let _ = proxy.send_event(Event::new(EventType::Message(message), None));
    }
}

#[cfg(windows)]
pub(crate) fn start_hook_server(proxy: EventLoopProxy<Event>) {
    crate::ai_hook::spawn_pipe_server(move |event| {
        proxy.send_event(Event::new(EventType::AiHook(event), None)).is_ok()
    });
}

pub(crate) fn runtime_sink(proxy: EventLoopProxy<Event>) -> impl Fn(RuntimeCallback) -> bool {
    move |callback| {
        let payload = match callback {
            RuntimeCallback::Attach => EventType::NebulaAttach,
            RuntimeCallback::Control(dispatch) => EventType::RuntimeControl(dispatch),
        };
        proxy.send_event(Event::new(payload, None)).is_ok()
    }
}

#[derive(Debug, Clone)]
pub struct EventProxy {
    proxy: EventLoopProxy<Event>,
    /// Shared routing target lets a detached PTY move to a new window without
    /// replacing every proxy clone held by the terminal and I/O loop.
    window_id: Arc<AtomicU64>,
    tab_id: Option<u64>,
}

impl EventProxy {
    pub fn new(proxy: EventLoopProxy<Event>, window_id: WindowId) -> Self {
        Self { proxy, window_id: Arc::new(AtomicU64::new(window_id.into())), tab_id: None }
    }

    pub fn new_tab(proxy: EventLoopProxy<Event>, route: Arc<AtomicU64>, tab_id: u64) -> Self {
        Self { proxy, window_id: route, tab_id: Some(tab_id) }
    }

    fn target(&self) -> WindowId {
        WindowId::from(self.window_id.load(Ordering::Relaxed))
    }

    pub fn send_event(&self, event: EventType) {
        let _ = self.proxy.send_event(Event {
            window_id: Some(self.target()),
            tab_id: self.tab_id,
            payload: event,
        });
    }
}

impl crate::ssh_session::SshEventHost for EventProxy {
    fn ssh_stage(&self, stage: crate::ssh_session::SshStage) {
        self.send_event(EventType::SshConnect(stage));
    }
}

impl EventListener for EventProxy {
    fn send_event(&self, event: TerminalEvent) {
        if let TerminalEvent::AiHookEnvelope(envelope) = event {
            if let Some(hook) = crate::ai_hook::parse_remote_envelope(&envelope, self.tab_id) {
                self.send_event(EventType::AiHook(hook));
            }
            return;
        }
        let _ = self.proxy.send_event(Event {
            window_id: Some(self.target()),
            tab_id: self.tab_id,
            payload: event.into(),
        });
    }
}
