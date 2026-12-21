# Chat recall and joint-review records

Status: Accepted for the chat mention/joint-review delivery branch.

## Context

Undo-send must withdraw still-queued recipients before waiting on runtime
interrupts, and must never interrupt a turn whose message/turn/session binding
cannot be verified. Multi-recipient messages also need one durable collaboration
record per source message while keeping the existing task-pool entry.

## Evidence

- Two simultaneous `POST /messages/:id/revoke` requests previously reached the
  per-recipient interrupt loop independently because the claim was persisted only
  after awaits; a queued recipient could still be delivered while a delivered
  recipient was being interrupted.
- The earlier turn-message fallback guessed the newest delivered message in the
  same thread, so a replacement turn or rebind pane could be interrupted by a
  recall for an older message.
- `thread_protocols` has one active state per thread, which cannot represent
  several independent joint-review messages in one chat thread.

## Decision

- `messages.revoked_at` is claimed atomically in `beginRevocation` together with
  queued receipt withdrawal and delivery-wake removal. Already delivered
  recipients become `stop_pending`; only the claim winner runs interrupts, while
  concurrent callers await the same in-flight result.
- A running turn is a valid recall target only when `turn_wake_messages` durably
  associates it with the recalled message, the turn is still the member's active
  turn, and the fresh pane snapshot matches the turn's pane, pane binding and
  live session id. PTY Escape is sent only for an active running/attention/
  waiting-input pane; unverifiable bindings return the actual outcome detail.
- Joint review is a separate `joint_reviews` row keyed by the source message id,
  with owner/reviewer confirmations, dissent, waiting state and a single task-pool
  job id. The existing MCP inbox surfaces pending joint reviews and owner enqueue
  actions; recall cancels an un-enqueued record and reports `already_enqueued`
  after a committed job.
- Running-turn injection (`deliverRunning`) re-reads the live message/receipt
  queue immediately before every RPC, so a recall that lands while an earlier
  item in the same batch is awaiting its response never delivers the recalled
  item. A delivery whose RPC is already in flight is tracked; the recall claim
  tombstones the queue entry and marks that recipient `stop_pending`
  (`delivery_in_flight`), then waits for the real RPC result before recording
  `stop_requested`/`completed` or `revoked` (`delivery_failed`).
- A review that becomes `ready` opens one durable `joint_enqueue` obligation for
  the owner, which flows through the existing `delivery_work`/obligation wake
  path and MCP `pending_obligations`. This wakes an owner that already exited its
  turn after approving. Enqueue fulfills the obligation, creates at most one job
  and posts one deterministic group conclusion (`reply` to the source message in
  the source thread); retries reuse the same message id. Recall or renewed
  dissent cancels/reopens the obligation with the review state.

## Rejected alternatives

- Persisting recall after interrupts: duplicates cancels and leaves a delivery
  race window before the claim.
- Keeping the newest-delivered-message fallback: cannot distinguish a replaced
  turn.
- Reusing one `thread_protocols` row per thread: multiple joint messages in the
  same thread would overwrite or share state.

## Consequences

- Recall responses may briefly contain `stop_pending` before the final per-member
  outcome; a concurrent request waits for the in-flight winner instead of sending
  another cancel.
- A crash mid-recall marks unresolved pending outcomes as `stop_failed` with
  detail `interrupted` on the next idempotent request rather than risking a new
  interrupt against an unverifiable turn.
- Joint-review records survive restarts and remain visible through `/snapshot`
  and the per-thread list route; the saved per-user default lives in
  `pebrel_settings` (`chat_multi_mention_default`).

## Validation

`test-chat-undo.mjs` covers concurrent claims, queue withdrawal before waits,
duplicate requests, replacement turns, missing durable association, stale session
and vanished pane, plus stale-batch recall and in-flight delivery settlement.
`test-chat-joint.mjs` covers unique records, concurrent creation, MCP
confirmations/enqueue permissions, idempotent enqueue and recall/enqueue races,
and waking an exited owner to enqueue once and post one group conclusion. Client
tests cover preference persistence and transcript state rendering.

## Supersedes

None.

## Revisit when

A runtime exposes durable turn identity that can replace live pane-session
verification, or the chat protocol gains a per-message protocol instance model.
