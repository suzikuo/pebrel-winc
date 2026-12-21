//! Native Windows back routing for the shared local-back action.
//!
//! GPUI receives `WM_XBUTTONDOWN` itself, but browser-back commands delivered
//! as `WM_APPCOMMAND` never reach its window procedure. A per-window subclass
//! turns both mouse side-button back and the system browser-back command into
//! one `LocalBack` shell event; the workspace dispatches `BackChatDetail` to
//! the focused detail, so terminal and IME input keep their own priority.

use std::sync::mpsc::Sender;

use crate::gpui_shell::GpuiShellEvent;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::SystemServices::APPCOMMAND_BROWSER_BACKWARD;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    WM_APPCOMMAND, WM_NCDESTROY, WM_XBUTTONDOWN, WM_XBUTTONUP, XBUTTON1,
};

const SUBCLASS_ID: usize = 0x4E42_424B;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeBack {
    Trigger,
    Release,
}

fn xbutton(wparam: WPARAM) -> u16 {
    ((wparam >> 16) & 0xFFFF) as u16
}

fn appcommand(lparam: LPARAM) -> u32 {
    (((lparam >> 16) as u16) & 0x0FFF) as u32
}

fn classify_native_back(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<NativeBack> {
    if msg == WM_XBUTTONDOWN && xbutton(wparam) == XBUTTON1 {
        return Some(NativeBack::Trigger);
    }
    if msg == WM_XBUTTONUP && xbutton(wparam) == XBUTTON1 {
        return Some(NativeBack::Release);
    }
    if msg == WM_APPCOMMAND && appcommand(lparam) == APPCOMMAND_BROWSER_BACKWARD {
        return Some(NativeBack::Trigger);
    }
    None
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid: usize,
    data: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        unsafe {
            RemoveWindowSubclass(hwnd, Some(window_proc), uid);
            // SAFETY: one boxed Sender was published by install and this
            // subclass is removed on the same window destruction event.
            drop(Box::from_raw(data as *mut Sender<GpuiShellEvent>));
        }
        return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    }
    match classify_native_back(msg, wparam, lparam) {
        Some(NativeBack::Trigger) => {
            // SAFETY: data is the live Box<Sender> owned by this subclass.
            let sender = unsafe { &*(data as *const Sender<GpuiShellEvent>) };
            let _ = sender.send(GpuiShellEvent::LocalBack { native_hwnd: hwnd as isize });
            return 1;
        },
        Some(NativeBack::Release) => return 1,
        None => {},
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

pub(super) fn install(hwnd: isize, sender: Sender<GpuiShellEvent>) {
    let data = Box::into_raw(Box::new(sender)) as usize;
    if unsafe { SetWindowSubclass(hwnd as HWND, Some(window_proc), SUBCLASS_ID, data) } == 0 {
        // SAFETY: SetWindowSubclass failed, so no callback owns the box.
        unsafe { drop(Box::from_raw(data as *mut Sender<GpuiShellEvent>)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SendMessageW,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[test]
    fn maps_side_button_and_system_browser_back_messages() {
        assert_eq!(
            classify_native_back(WM_XBUTTONDOWN, (XBUTTON1 as usize) << 16, 0),
            Some(NativeBack::Trigger)
        );
        assert_eq!(
            classify_native_back(WM_XBUTTONUP, (XBUTTON1 as usize) << 16, 0),
            Some(NativeBack::Release)
        );
        assert_eq!(
            classify_native_back(WM_XBUTTONDOWN, (2usize) << 16, 0),
            None,
            "forward side button stays untouched"
        );
        assert_eq!(
            classify_native_back(
                WM_APPCOMMAND,
                0,
                ((APPCOMMAND_BROWSER_BACKWARD as isize) << 16) | 0x8000_0000
            ),
            Some(NativeBack::Trigger)
        );
    }

    #[test]
    fn real_windows_messages_reach_the_app_subclass() {
        use std::time::Duration;
        let class = wide("STATIC");
        let title = wide("pebrel-native-back-test");
        // Predefined STATIC class keeps the test window alive without a custom
        // window class; it is hidden and destroyed before the test returns.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                0,
                0,
                0,
                1,
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW(STATIC) failed");
        let (tx, rx) = std::sync::mpsc::channel();
        install(hwnd as isize, tx);
        let down = unsafe { SendMessageW(hwnd, WM_XBUTTONDOWN, (XBUTTON1 as usize) << 16, 0) };
        assert_eq!(down, 1, "side button down is consumed by the app subclass");
        let event = rx.recv_timeout(Duration::from_secs(2)).expect("XButton LocalBack");
        assert!(
            matches!(event, GpuiShellEvent::LocalBack { native_hwnd } if native_hwnd == hwnd as isize)
        );
        let up = unsafe { SendMessageW(hwnd, WM_XBUTTONUP, (XBUTTON1 as usize) << 16, 0) };
        assert_eq!(up, 1);
        assert!(rx.try_recv().is_err(), "release never triggers a second back");
        let command = unsafe {
            SendMessageW(hwnd, WM_APPCOMMAND, 0, (APPCOMMAND_BROWSER_BACKWARD as isize) << 16)
        };
        assert_eq!(command, 1);
        let event = rx.recv_timeout(Duration::from_secs(2)).expect("APPCOMMAND LocalBack");
        assert!(
            matches!(event, GpuiShellEvent::LocalBack { native_hwnd } if native_hwnd == hwnd as isize)
        );
        unsafe {
            DestroyWindow(hwnd as HWND);
        }
    }
}
