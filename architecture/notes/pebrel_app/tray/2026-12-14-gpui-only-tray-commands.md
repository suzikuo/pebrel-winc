# GPUI-only tray commands

## Status
Accepted

## Context
Tray actions were previously passed through a shell-neutral payload with an opaque window route token because both the GPUI shell and the legacy winit shell consumed tray clicks. After the legacy shell consumers were removed, only GPUI remains, so route tokens, action translation and the conditional quit item have no consumers.

## Evidence
[The tray module](../../../../pebrel_app/src/tray.rs) registers a single callback that now receives `GpuiTrayCommand` directly. The [GPUI residency projection](../../../../pebrel_app/src/gpui_shell/workspace/residency.rs) builds agents with pane ids only, and the [native Unix tray](../../../../pebrel_app/src/platform/tray_native.rs) already focuses panes without window routing. Static reference checks show no remaining `TrayRoute`, `TrayAction` or `set_action_handler` consumers.

## Decision
The Windows tray always exposes Show, agent entries and Quit, and sends `GpuiTrayCommand::Focus(pane)` or `GpuiTrayCommand::Quit` to the registered GPUI handler. `TrayAgent` carries only pane identity, label and attention state. Residency keeps pane focus, hide and explicit quit ownership, language hot-update through menu-language refresh, disabled-state agent caching, and the Unix/macOS native tray behavior.

## Rejected alternatives
Keeping the route token and action translation would preserve dead legacy-only fields and a second command vocabulary. Moving hide, reveal or quit confirmation into `tray.rs` would split residency ownership across modules. Dropping the conditional quit item without adding an explicit GPUI quit path would remove the only exit path after hiding to tray.

## Consequences
The tray knows no event loop, window type, route token or legacy callback policy. GPUI keeps per-pane focus and the explicit tray Quit path whether or not agents are listed. Residency and notification behavior on hidden windows is unchanged.

## Validation
Windows tray tests cover menu command layout, language text and pane/main-window focus mapping. GPUI tests cover tray focus pane selection, zoom reset, unknown pane and show fallback, residency close behavior and hidden-window notifications.

## Supersedes
[Shell-neutral tray actions and legacy window routing](2026-12-14-shell-action-boundary.md)

## Revisit when
The GPUI tray needs window-scoped routing beyond pane focus, or a second UI shell is added.
