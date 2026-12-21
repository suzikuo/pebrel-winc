# 群聊交互卡片原生渲染与提交状态

## Status

Accepted on branch `pebrel/dev/chat-interactive-cards` (base `1a7a8f91`); native
GPUI first version for the existing drawer and main-chat transcript surfaces.

## Context

The card protocol can deliver structured questions, but the group chat must keep
its message positions, bubble style, keyboard behavior and localization. Users need
local draft/validation state, in-place failure feedback and retry while the server
remains authoritative across refresh/reconnect. The transcript is cached separately
from the composer, so card state must be part of the cached feed snapshot without
letting composer repaints rebuild it.

## Evidence

- Card rendering and interaction live in
  `pebrel_app/src/gpui_shell/workspace/teams_panel/cards.rs`; the cached feed gets
  `card_entries`/`card_inputs` from `chat_feed.rs` and `chat.rs`.
- The existing message card container is reused (`chat_feed.rs`); card messages hide
  the duplicate text summary only in the new renderer while old clients read the
  summary body from the Hub.
- `pebrel_app/src/teams/cards.rs` owns parsing, draft toggling, validation and the
  submit call; `HubClient::submit_card` returns typed rejection codes/state.
- GPUI tests in `teams_panel_tests/cards.rs` cover inline required/multi-limit
  errors, local option toggles without submits, double-click guard, network failure
  draft preservation and retry, quick-card immediate submit, closed/expired/answered
  read-only states, keyboard Tab/Enter path, Enter-in-input not sending chat, draft
  preservation across refresh and long-label wrapping in a narrow sidebar.

## Decision

1. Keep the existing message row/bubble as the card host; render a native column
   with title/description, questions, option rows (native focusable divs with
   radio/checkbox semantics and visible focus), native `Input` for short feedback,
   explicit submit/retry actions and read-only status/summary for closed states.
2. Store drafts, validation issues, failure/retry data and submit overrides in one
   panel-owned `CardUiStore`, mirrored by value into the cached feed model so card
   changes notify the transcript while typing/repainting the composer stays isolated.
   Native text inputs are created per `(message id, question id)` and their `Change`
   events update the draft; card containers consume the input Enter/Escape actions so
   card keys never send the group composer message.
3. Submit through `TeamsSubmitCard` seam to `HubClient::submit_card`; the panel
   ignores duplicate invocations while submitting or after a terminal override, keeps
   the draft and last response on failure, shows localized error/retry inline, and
   applies the returned `card_state`/response to both the card entry and message
   snapshot. Poll refreshes never clear `CardUiStore`, preserving in-progress drafts.
4. Use semantic theme roles and localized `i18n/zh-CN.json` message IDs; status is
   expressed by text/checkmarks plus border/background, not color alone. Long options
   use full-width wrapping rows so narrow sidebars remain readable.

## Rejected alternatives

- **Native `Button` labels for long options**: button label layout does not wrap long
  option text reliably; focusable div rows keep wrapping and explicit radio/checkbox
  state.
- **Rebuilding the whole chat feed on every composer repaint**: would lose the
  existing transcript cache and scroll stability; mirrored card entries keep the
  cache contract.
- **Local-only success state**: would drift after reopen/other client; the server
  response is applied and survives Hub restarts via persisted card state.
- **Letting card Enter bubble to the composer/global handler**: could send the group
  message; card wrapper consumes the input Enter action explicitly.

## Consequences

- The panel owns card drafts per open team; switching teams clears the card UI store
  while transcript feed/scroll behavior continues to use the shared message path.
- Visual verification of light/dark themes, Windows display scaling, Chinese IME
  composition and real network disconnect remains a manual Windows acceptance step;
  automated tests cover interaction/state/layout paths with injected seams.
- First version renders quick cards as vertically stacked choice rows and forms with
  one explicit submit action; public tallies are intentionally absent.

## Validation

- `cargo test -p pebrel --bin pebrel --features gpui-shell,gpui-test-support --locked teams_panel::tests::chat::cards` (6 tests passing).
- `cargo test -p pebrel --bin pebrel --features gpui-shell,gpui-test-support --locked teams_panel` (148 tests passing).
- `cargo test -p pebrel --bin pebrel --features gpui-shell,gpui-test-support --locked teams::cards` (2 tests passing).
- `cargo test -p pebrel --test i18n_contract --locked` (12 tests passing).
- `cargo check -p pebrel --bin pebrel --features gpui-shell,gpui-test-support --tests --locked` passing.

## Supersedes

None.

## Revisit when

Inline rich cards, attachments inside cards, multiple responders per card, live
shared tallies, or Windows/IME-specific input behavior needs a different interaction
model; revisit the feed cache mirror and control primitives then.
