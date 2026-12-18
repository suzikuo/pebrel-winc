# 群聊个人未读游标（按团队 / 频道 / 成员）

## Status

Accepted — implemented in `db.mjs`, `orch-daemon.mjs`, `orch-hub.mjs`, `pebrel_app/src/teams/threads.rs` and the Teams chat panel.

## Context

The Teams chat list showed an unread badge computed in `listThreads()` from
`to_id='human' AND status IN ('queued','delivered','seen')`. `seen` never left that
set, so the badge never cleared; broadcasts were missed; there was no per-user or
per-channel read position, and nothing separated the desktop human from agents.

## Evidence

- `db.mjs` `listThreads()` query before the change counted status `seen` forever.
- `db.mjs` already stores direct recipients in `messages.to_id` and broadcast
  delivery per member in `messages.receipts_json`.
- Tests: `v2/test-thread-unread.mjs` (self messages excluded, per channel and
  member isolation, broadcast receipts, stale cursor cannot move backwards,
  reopen keeps the count, pagination/poll does not inflate) and the
  `threads/:id/read` flow in `v2/test-unified-control-plane.mjs`.

## Decision

- One table `thread_read_cursors(thread_id, member_id, last_rowid, updated_at)` per
  project database; the project database is the team isolation, so team × channel ×
  user are all part of the key. No foreign key so `general` can hold a cursor before
  its first message row exists.
- `last_rowid` is the highest `messages.rowid` already read. Rowid is insertion order
  and stable across refresh, pagination and reconnect.
- Unread = `messages` in the channel with `rowid > cursor`, kind `chat`/`reply`,
  sender neither the member nor `system`, and the member is a recipient
  (`to_id = member`, `to_id = 'all'`, or a `receipts_json` entry).
- `markThreadRead` only moves the cursor forward (`max(existing, target)`, clamped
  to the newest rowid) and returns the recomputed unread count.
- Daemon route `POST /threads/:id/read` (allowed for ephemeral chats); hub proxies it
  through the existing `threads` allowlist. Client: `HubClient::mark_thread_read`.
- Desktop: the panel posts read only when the conversation is rendered in an active
  window, the panel is visible, the transcript is parked at its tail, and the thread
  reports unread > 0; it remembers the tail message id so polls/re-renders never
  re-post it. Background windows, hidden sidebar and history views keep unread.

## Rejected alternatives

- Keeping status-based counting and adding a `seen` exclusion: still no per-user or
  per-channel position, and pagination/reconnect could not keep one counting rule.
- Timestamp cursors: equal timestamps and clock skew make boundaries ambiguous.
- Client-side unread computation from the 50-message feed: wrong for threads beyond
  the loaded window and duplicates hub authority.

## Consequences

- The badge count is per human member by default; other members need their own cursor.
- Messages from `system`, and kinds other than `chat`/`reply` (wake, alert, ack) do not
  count toward the badge, matching what the chat view shows.
- Old databases get the table on the next open (`CREATE TABLE IF NOT EXISTS`).

## Validation

`node --test v2/test-thread-unread.mjs` (6 pass), `node --test
v2/test-unified-control-plane.mjs` (8 pass), `node --test v2/test-delivery.mjs`
(58 pass), Rust `teams::tests` (59 pass) and `teams_panel::tests` (130 pass,
including `visible_tail_chat_advances_read_cursor_once_and_history_keeps_unread`).

## Supersedes

None.

## Revisit when

Agents also need unread badges, the desktop adds multiple human profiles, or
messages move to a different ordering key than rowid.
