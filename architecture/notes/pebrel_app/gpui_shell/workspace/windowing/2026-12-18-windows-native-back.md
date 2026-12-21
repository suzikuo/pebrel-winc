# Windows 原生后退（侧键 / 浏览器后退命令）接入局部返回

## Status

Accepted — implemented in `windowing/native_back.rs` and wired from
`windowing.rs` / `gpui_shell/mod.rs`.

## Context

The chat/team detail stack uses browser-style local back (report → task detail →
list → chat). GPUI exposes `MouseButton::Navigate(NavigationDirection::Back)` and
`WM_XBUTTONDOWN`, but the pinned GPUI fork does not translate Windows `XButton1` or
`WM_APPCOMMAND(APPCOMMAND_BROWSER_BACKWARD)` into that mouse event, and it does not
provide an app-level browser-back action.

## Evidence

- `windowing.rs` already tracks each window's `native_hwnd` and routes shell events
  by HWND.
- The pinned GPUI fork's Windows platform layer has no `Navigate(Back)` mapping; the
  previous detail navigation note recorded this as a real-machine blocker.
- `native_back.rs` installs a per-window `SetWindowSubclass` callback that consumes
  `WM_XBUTTONDOWN`/`WM_XBUTTONUP` for `XBUTTON1` (forward stays untouched) and
  `WM_APPCOMMAND` with `APPCOMMAND_BROWSER_BACKWARD`, emitting
  `GpuiShellEvent::LocalBack { native_hwnd }`. `windowing::dispatch_shell_events`
  looks up the window by HWND and dispatches `BackChatDetail` to its focused node.
- Tests: `native_back.rs` `#[cfg(test)]` maps side-button/browser-back messages and
  creates a real hidden window, sends `WM_XBUTTONDOWN`/`WM_XBUTTONUP`/`WM_APPCOMMAND`
  with `SendMessageW`, and asserts exactly one `LocalBack` per trigger and that the
  release does not re-trigger. App-level GPUI tests cover `Navigate(Back)` mouse
  down, `BackChatDetail` dispatch with detail focus, and non-consumption when the
  composer has focus.

## Decision

- Own the Windows translation in this repository rather than depending on a GPUI
  fork bump: one subclass per top-level window installed when the window registers,
  removed on `WM_NCDESTROY`; the boxed event sender lives with the subclass.
- Emit one shell event per hardware/system trigger; the event is dispatched to the
  HWND's own window (falling back to the most recently used window if the HWND is not
  registered), and the focused node decides whether to handle `BackChatDetail`.
- Keep `escape`/`alt-left` key bindings and the GPUI `Navigate(Back)` mouse handler as
  the same `BackChatDetail` action so all sources pop exactly one level.

## Rejected alternatives

- Binding globally on the window or terminal: would steal terminal/IME input and
  browser back inside embedded content; current scope limits handling to focused
  detail nodes.
- Handling `WM_XBUTTONDOWN` only in GPUI after a fork update: leaves the system
  browser-back command (`WM_APPCOMMAND`) unmapped and depends on external release
  timing.
- Returning 0 from the subclass: Windows/GPUI would also process the button, risking
  double navigation or terminal side effects.

## Consequences

- Side-button and browser-back commands are consumed by the app while the detail
  action is handled; when no detail is focused the action is not consumed (event
  dispatch is harmless). Forward side button passes through unchanged.
- `GpuiShellEvent` gained a `LocalBack` variant; all shell event consumers handle it
  explicitly.

## Validation

Linux host: `cargo check -p pebrel --bin pebrel --features gpui-shell,gpui-test-support
--tests --locked` passes; app-level GPUI detail tests pass. Windows-only
`native_back` message tests and real device side-key tests remain field verification
(see task report).

## Supersedes

None.

## Revisit when

GPUI gains native `Navigate(Back)`/APPCOMMAND mapping, or window hosting changes away
from per-HWND subclassing.
