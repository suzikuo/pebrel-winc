# 主区群聊成员 / 任务 / 报告详情与局部返回栈

## Status

Accepted — implemented in `teams_panel/chat_details.rs`, `teams_panel/chat_follow.rs`,
`teams_panel/header.rs`, `workspace.rs` (`BackChatDetail`, `ChatDetailPrevious`,
`ChatDetailNext`, `ChatDetailOpen`) and `workspace/keyboard_bindings.rs`.

## Context

The main-area chat tab (`WorkspaceTab::Chat`) only showed the transcript and
composer. Members lived in the Overview segment and tasks were read-only rows there,
so a user reading a report could not see member/task details while typing, and
browser-style back had no local navigation to step through.

## Evidence

- `teams_panel/header.rs` rendered the chat view without any detail surface; the
  title bar had only thread management actions.
- `teams_views.rs` already owned `render_job_detail` and `render_open_path`, which
  cover brief/report opening through `OpenDocumentRequested`; the report reader is
  `report_content_fn` plus local-file probing.
- GPUI exposes `MouseButton::Navigate(NavigationDirection::Back)`; the pinned GPUI
  fork does not emit it on Windows, so the app installs its own native subclass (see
  `windowing/2026-12-18-windows-native-back.md`).
- Tests: `teams_panel_tests/chat_details.rs` (stack pops one level per back, back at
  root is unhandled and stays in the group, re-opening a root keeps depth, closing
  restores draft and input focus, wide side-by-side columns do not overlap, narrow
  overlay stays inside the conversation, report level and report reading, wide/narrow
  switch keeps report scroll, arrow keys/Enter move and open list rows, back restores
  row focus, composer focus keeps input priority, mouse Navigate(Back) pops one level,
  right-sidebar member detail restores the previous view and row focus) and
  `keyboard_bindings/tests.rs` (Alt+←/Esc/Up/Down/Enter bind only in `TeamsChatDetail`).

## Decision

- `ChatDetailState { stack, scroll, row_focus, selection, report_body, report_error,
  report_loading }` with `ChatDetailView::Members | Tasks | Member(id) | Task(id) |
  Report(ChatReportRef)`. Bottom of the stack is the list; one Back pops one level;
  an empty stack means chat. A report sits between a task detail and the task list.
- Title bar entries `成员` / `任务` show attention counts from existing snapshot data
  (pending approvals + quota-paused/failed members; jobs in `review`).
- Wide chat: detail pane sits beside the chat column so a report stays readable while
  typing. Narrow chat: the detail overlays the conversation with `occlude()`. The
  conversation/composer stay mounted in both layouts, and the detail scroll handle is
  shared across layout switches so draft, scroll position and focus restore.
- Back sources all call the same local back operation: the detail `←` button,
  `BackChatDetail` bound to `escape` and `alt-left` inside key context
  `TeamsChatDetail` (detail root tracked focus), `MouseButton::Navigate(Back)`, and
  the Windows native hook's `LocalBack` dispatch. Scoping the bindings and focus to
  the detail context keeps terminal Alt+← and composer Esc/IME/mention behavior
  intact. Lists also bind `up`/`down` to selection movement and `enter` to open the
  selected row in the same context.
- Task details reuse the existing `render_job_detail` action paths (brief/report) and
  add a report detail entry; report loading reuses `report_content_fn` with a local
  file probe. Member details reuse existing member data and pane/output focus helpers.
- Right-sidebar Overview member rows open a local member detail (its own back path)
  that restores the previous segment and the member row focus on return.
- Team following: drafts are stored per (team, channel) with the last channel per
  team; a non-empty draft defers automatic following of the terminal project and the
  chat shows a banner with the matched projects as explicit switch buttons.
  `teams-follow-restore` resumes following; the per-project reset helpers live in
  `chat_follow.rs`.

## Rejected alternatives

- A workspace-global `alt-left` binding: steals terminal word navigation.
- Closing the detail by unmounting the whole chat view: loses draft/scroll/focus.
- Re-implementing task operations in the detail pane: reuse the existing panel data
  and `render_job_detail` action paths instead.
- Relying on GPUI `MouseButton::Navigate(Back)` on Windows: the pinned fork never
  emits it, so the workspace subclasses its HWND and maps XButton1 / browser-back
  `WM_APPCOMMAND` to the same action.

## Consequences

- Windows side-button/browser-back delivery is owned by `windowing/native_back.rs`;
  terminal and IME input keep priority because the action is only handled by the
  focused detail subtree.
- Detail state resets on team switch and is independent from the sidebar drawer.

## Validation

`cargo test -p pebrel --bin pebrel --features gpui-shell,gpui-test-support --locked --
teams_panel::tests:: teams::tests:: keyboard_bindings::tests::` (232 pass on Linux;
Windows-only `native_back` message tests still require a Windows host), plus
`cargo check -p pebrel --bin pebrel --features gpui-shell,gpui-test-support --tests
--locked`.

## Supersedes

None.

## Revisit when

GPUI maps `Navigate(Back)` from Windows XButton events, or member/task editing actions
move into the detail pane.
