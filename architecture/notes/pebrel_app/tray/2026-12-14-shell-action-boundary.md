# Shell-neutral tray actions and legacy window routing

## Status
Proposed

Superseded by [GPUI-only tray commands](2026-12-14-gpui-only-tray-commands.md).

## Context
The desktop tray is shared by the GPUI shell and the legacy winit shell, while only the legacy shell needs a window identifier and an event-loop proxy to route a click back to its originating window. Keeping those types in the tray module forced the GPUI residency code to fabricate a dummy winit window id and coupled the shared tray to `EventType::FocusWindow`.

## Evidence
[Tray state and native Windows icon](../../../../pebrel_app/src/tray.rs) can stay shell-neutral: its menu is built from the agent list and it only needs to hand one of three actions (focus a pane, show, quit) to the owning shell. The [legacy event proxy](../../../../pebrel_app/src/event/proxy.rs) already has the event loop proxy and window id mapping, while the legacy [window context agents](../../../../pebrel_app/src/window_context/agents.rs) supplies the real source window. The GPUI [residency tray projection](../../../../pebrel_app/src/gpui_shell/workspace/residency.rs) and the [native Unix tray](../../../../pebrel_app/src/platform/tray_native.rs) focus panes without a legacy window id.

## Decision
`TrayAgent` carries an opaque `TrayRoute` token and `TrayAction` is the shell-neutral callback payload. The Windows tray registers one action sink: GPUI maps actions to `GpuiTrayCommand` with quit enabled, while the legacy shell calls `event::proxy::init_tray_proxy`, which encodes the real host window id into `TrayRoute` and translates focus actions back into `EventType::FocusWindow`. GPUI residency uses the default route instead of a dummy winit id. Hide, reveal, quit confirmation, tray shutdown and menu language remain owned by the shell lifecycle; the shared tray only caches the agent list while disabled, refreshes pending state on Unix init, and rebuilds the Unix menu when settings hot-apply language changes.

## Rejected alternatives
Keeping the legacy `EventLoopProxy` and `WindowId` in the tray module would preserve the GPUI dummy window id and shell coupling. Passing a synthetic route through GPUI would add a second window identity. Moving hide, reveal or quit handling into the tray would split residency ownership across shells.

## Consequences
The shared tray knows no event loop, window type or quit policy. Legacy cross-window focus still targets the source window because pane ids are not globally unique across legacy windows. GPUI keeps pane focus and its explicit tray quit path. The legacy build diagnostics remain at their preexisting baseline.

## Validation
Windows tray tests cover menu commands, language text, route preservation and independent shell mapping. GPUI tests cover tray focus pane selection, zoom reset, unknown pane/show fallback and residency/notifications on hidden windows. Legacy build comparison confirms no new diagnostics.

## Supersedes
None

## Revisit when
The legacy shell is removed or the GPUI tray needs window-scoped routing instead of pane-scoped focus.
