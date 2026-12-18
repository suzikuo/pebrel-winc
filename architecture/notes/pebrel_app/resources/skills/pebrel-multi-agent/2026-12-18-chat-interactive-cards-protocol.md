# 群聊交互卡片协议与一次性答复持久化

## Status

Accepted on branch `pebrel/dev/chat-interactive-cards` (base `1a7a8f91`); first release
covers one answer per card, explicit responder rules and expiry/close states.

## Context

Agents need to ask structured questions in an existing group chat without waking a
new turn for every option toggle. Old clients must still read a plain text
summary, while the native client renders Pebrel GPUI controls. The Hub owns card
state and submissions so double clicks, retries, concurrent submits and Hub
restarts converge on one persisted answer and one result delivery.

## Evidence

- Card rules and response validation live in
  `pebrel_app/resources/skills/pebrel-multi-agent/v2/cards.mjs`.
- Persistence and idempotent delivery live in
  `pebrel_app/resources/skills/pebrel-multi-agent/v2/db.mjs` (`messages.card_json`,
  `messages.card_result_json`, `card_states`) and are exercised by
  `test-chat-cards.mjs` (store reopen, idempotent retry, concurrent HTTP submits,
  expiry/close/permission/tamper, MCP send → Hub submit → initiator inbox).
- `orch-hub.mjs` stamps `X-Orch-Principal: human` on project routes and strips
  client-supplied member headers, so `POST /messages/:mid/card/submit` never trusts a
  client-supplied responder. MCP tools derive the responder from the member route.
- Card messages use `kind: "card"`, `to_id: "all"` and a generated text summary in
  `body`; creating a card queues no delivery wake. Only the first valid submission
  inserts a deterministic `msg_card_result_<hash>` reply to the initiator.

## Decision

1. Add a versioned optional `card` definition (`version: 1`) with `single`/`multi`/`text`
   questions, `quick_submit`, `visibility` (`author` default, `shared` opt-in),
   `responders` (default `["human"]`), optional `expires_at`/`expires_in_sec` and
   `submit_label`.
2. Normalize and validate card definitions on the server at creation, and
   normalize/validate one submission at a time against required questions,
   selection bounds, option membership and text length.
3. Persist mutable state in `card_states` with a primary key on the card message id;
   the first successful transaction writes `answered_by`/response/result id. Same
   responder retries return `idempotent: true`; another responder gets
   `card_already_answered`. Expiry is computed against stored `expires_at`; explicit
   closing records actor/reason. Result messages carry structured `card_result` plus
   the readable text body, and the deterministic id prevents a second delivery.
4. Expose MCP tools `team_card_send`, `team_card_submit` and `team_card_close`, plus
   HTTP `POST /messages/:mid/card/submit` and `/card/close` behind the existing Hub
   project proxy whitelist. `team_inbox`/thread messages include `card`,
   `card_state` and `card_result` with response values filtered by visibility.

## Rejected alternatives

- **Separate card service or live telemetry channel**: not needed for one answer and
  would bypass existing group-chat message ownership, unread and delivery.
- **Client-supplied responder id**: spoofable; the Hub/session identity is the
  authority for both native submissions and MCP member calls.
- **First answer per responder with live counts**: brief defers public voting/live
  counting; first-wins single-answer keeps once-only delivery and restart behavior
  unambiguous.
- **Storing only a text summary**: loses validation and structured result needed by
  the initiator; storing only card JSON would break old clients.

## Consequences

- Cards are one-shot: once any eligible responder answers, the card closes for
  other responders with `card_already_answered` and the initiator gets exactly one
  result reply.
- Readers without card support still see the generated summary in the message body;
  new clients render the native card from `card`/`card_state`.
- Changing question types or adding multi-answer voting requires a new card version
  and a migration decision rather than reinterpreting `version: 1`.

## Validation

- `node --test test-chat-cards.mjs` (8 tests passing).
- Full v2 Node suite (`node --test test-*.mjs`) passing with existing skips.
- Rust card domain tests in `pebrel_app/src/teams/cards.rs` and GPUI tests in
  `teams_panel_tests/cards.rs`.

## Supersedes

None.

## Revisit when

Multi-responder aggregation, public/shared live counts, anonymous voting or
cross-project cards are scheduled; those need a new protocol version and explicit
visibility counts instead of the first-wins record.
