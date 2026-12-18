# 主区群聊成员 / 任务详情与局部返回栈

## Status

Accepted — implemented in `teams_panel/chat_details.rs`, `teams_panel/chat_follow.rs`,
`teams_panel/header.rs`, `workspace.rs` (`BackChatDetail`) and
`workspace/keyboard_bindings.rs`.

## Context

The main-area chat tab (`WorkspaceTab::Chat`) only showed the transcript and
composer. Members lived in the Overview segment and tasks were read-only rows there,
so a user reading a report could not see member/task details while typing, and
browser-style back had no local navigation to step through.

## Evidence

- `teams_panel/header.rs` rendered the chat view without any detail surface; the
  title bar had only thread management actions.
- `teams_views.rs` already owned `render_job_detail` and `render_open_path`, which
  cover brief/report opening through `OpenDocumentRequested`.
- GPUI exposes `MouseButton::Navigate(NavigationDirection::Back)`; the platform layer
  in the pinned GPUI fork does not emit it on Windows yet (no `WM_XBUTTON` mapping).
- Tests: `teams_panel_tests/chat_details.rs` (stack pops one level per back, back at
  root is unhandled and stays in the group, re-opening a root keeps depth, closing
  restores draft and input focus, wide side-by-side columns do not overlap, narrow
  overlay stays inside the conversation) and `keyboard_bindings/tests.rs` (Alt+← and
  Esc bind to `BackChatDetail` only in `TeamsChatDetail`).

## Decision

- `ChatDetailState { stack: Vec<ChatDetailView> }` with `Members | Tasks | Member(id)
  | Task(id)`. Bottom of the stack is the list; one Back pops one level; an empty
  stack means chat.
- Title bar entries `成员` / `任务` show attention counts from existing snapshot data
  (pending approvals + quota-paused/failed members; jobs in `review`).
- Wide chat: detail pane sits beside the chat column. Narrow chat: the detail
  overlays the conversation with `occlude()`. The conversation/composer stay mounted
  in both layouts, so draft, scroll position and focus restore on close.
- Back sources all call `navigate_chat_detail_back`: the detail `←` button, the
  `BackChatDetail` action bound to `escape` and `alt-left` inside key context
  `TeamsChatDetail` (detail root tracked focus), and
  `MouseButton::Navigate(NavigationDirection::Back)` on the detail root. Scoping the
  bindings to the detail context keeps terminal Alt+← and composer Esc/IME/mention
  behavior intact.
- Team following: drafts are stored per (team, channel) with the last channel per
  team; a non-empty draft defers automatic following of the terminal project and the
  chat shows a banner with the matched projects as explicit switch buttons.
  `teams-follow-restore` resumes following.

## Rejected alternatives

- A workspace-global `alt-left` binding: steals terminal word navigation.
- Closing the detail by unmounting the whole chat view: loses draft/scroll/focus.
- Re-implementing task operations in the detail pane: reuse the existing panel data
  and `render_job_detail` action paths instead.

## Consequences

- Windows mouse side-button delivery needs a platform mapping in GPUI (or a native
  hook) before real-machine acceptance; the in-app handler is ready and tested.
- Detail state resets on team switch and is independent from the sidebar drawer.

## Validation

`cargo test -p pebrel --bin pebrel --features gpui-shell,gpui-test-support --locked --
teams_panel::tests::` (130 pass), `cargo test ... -- keyboard_bindings` (30 pass),
`cargo check -p pebrel --bin pebrel --features gpui-shell --tests --locked` pass.

## Supersedes

None.

## Revisit when

GPUI maps `Navigate(Back)` from Windows XButton events, or member/task editing actions
move into the detail pane.
