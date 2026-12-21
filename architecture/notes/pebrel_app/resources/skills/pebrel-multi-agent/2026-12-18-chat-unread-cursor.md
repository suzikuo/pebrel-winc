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
  reopen keeps the count, pagination/poll does not inflate, unconfirmable tails
  rejected, in-flight messages stay unread, anchored page reaches first unread),
  `v2/test-unified-control-plane.mjs` (`threads/:id/read` requires a rendered
  tail and `around_rowid` returns an anchored page) and
  `v2/test-command-inbox.mjs` (reminders keep their original channel).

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
- `markThreadRead` requires `upto_rowid`: it must name an existing message in the
  channel, otherwise it throws `invalid_read_tail`/`read_tail_required` and changes
  nothing. The cursor only moves forward (`max(existing, target)`), never defaults to
  the latest row, and returns the recomputed unread count. A message arriving while
  the request is in flight therefore stays unread.
- `listThreads` also returns `first_unread_id` and `first_unread_rowid` using the same
  unread predicate. `GET /threads/:id/messages?around_rowid=` returns an anchored page
  starting at the first unread row when it is older than the newest page. Every
  message view/around row carries `seq = messages.rowid`.
- Daemon route `POST /threads/:id/read` (allowed for ephemeral chats); hub proxies it
  through the existing `threads` allowlist. Client: `HubClient::mark_thread_read` and
  `HubClient::list_thread_messages_around`.
- Desktop: the panel posts read only when the conversation is rendered in an active
  window, the panel is visible, the transcript is parked at its tail, the channel
  reports unread > 0, and the feed exposes its rendered tail `(id, seq)` with
  `seq > 0`. The request pins that `seq`; a successful same-channel active render
  remembers `id#seq` for de-duplication. A failed request leaves the tail
  unremembered and the next poll arms one retry render. Background windows, hidden
  sidebar, anchored first-unread pages and history views keep unread.
- Reminder jumping reuses the command-center inbox entry: `InboxMessage.thread_id`
  preserves the reminder's original channel. Clicking `前往频道` resets to that
  project/channel, targets `first_unread_rowid` (fetching the anchored page when the
  first unread is outside the newest page), scrolls the anchored page to the top once
  and keeps it off the live tail so unread is not cleared by merely revealing it.

## Rejected alternatives

- Keeping status-based counting and adding a `seen` exclusion: still no per-user or
  per-channel position, and pagination/reconnect could not keep one counting rule.
- Timestamp cursors: equal timestamps and clock skew make boundaries ambiguous.
- Client-side unread computation from the 50-message feed: wrong for threads beyond
  the loaded window and duplicates hub authority.
- Advancing to the server's current maximum when a client omits the tail: a message
  arriving between render and request would be marked read before it was shown.

## Consequences

- The badge count is per human member by default; other members need their own cursor.
- Messages from `system`, and kinds other than `chat`/`reply` (wake, alert, ack) do not
  count toward the badge, matching what the chat view shows.
- Old databases get the table on the next open (`CREATE TABLE IF NOT EXISTS`).
- Callers that never expose a message rowid cannot advance the cursor; anchored
  reminders stay unread until the user returns to the live tail.

## Validation

`node --test v2/test-thread-unread.mjs` (7 pass), `v2/test-unified-control-plane.mjs`
(8 pass), `v2/test-delivery.mjs` (74 pass), `v2/test-command-inbox.mjs` (3 pass),
Node `test-chat-cards.mjs` pass; Rust `teams::tests`, `teams_panel::tests` and
`keyboard_bindings::tests` (232 pass combined with this change) including
`visible_tail_chat_advances_read_cursor_once_and_history_keeps_unread`,
`failed_tail_read_retries_same_tail_and_inflight_messages_stay_unread` and
`reminder_jump_opens_its_original_project_and_channel_at_first_unread`.

## Supersedes

None.

## Revisit when

Agents also need unread badges, the desktop adds multiple human profiles, or
messages move to a different ordering key than rowid.
