import { randomUUID } from "node:crypto";
import { escalationNoticeInput, routeNotice } from "./notice-routing.mjs";
export { createLiveDeliverability, createRelayNoticePump, resolvePendingNotices } from "./notice-routing.mjs";

export const TURN_SCHEMA = `
CREATE TABLE IF NOT EXISTS turns (
  turn_epoch INTEGER PRIMARY KEY AUTOINCREMENT,
  thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
  member_id TEXT NOT NULL,
  pane_id INTEGER,
  session_id TEXT NOT NULL,
  start_seq INTEGER NOT NULL,
  running_seq INTEGER,
  started_at INTEGER NOT NULL,
  ended_at INTEGER,
  end_reason TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_turns_open_member ON turns(member_id) WHERE ended_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_turns_context ON turns(member_id, turn_epoch DESC);
CREATE TABLE IF NOT EXISTS obligations (
  id TEXT PRIMARY KEY,
  thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
  member_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  subject_id TEXT NOT NULL,
  generation TEXT NOT NULL,
  actions_json TEXT NOT NULL,
  escalation_target TEXT,
  turn_epoch INTEGER REFERENCES turns(turn_epoch) ON DELETE SET NULL,
  state TEXT NOT NULL DEFAULT 'open',
  failed_turns INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  result_json TEXT,
  UNIQUE(kind, subject_id, generation, member_id)
);
CREATE INDEX IF NOT EXISTS idx_obligations_open ON obligations(member_id, thread_id, created_at) WHERE state = 'open';
CREATE INDEX IF NOT EXISTS idx_obligations_turn ON obligations(turn_epoch) WHERE state = 'open';
CREATE TABLE IF NOT EXISTS turn_wake_messages (
  turn_epoch INTEGER NOT NULL,
  message_id TEXT NOT NULL,
  PRIMARY KEY (turn_epoch, message_id)
);
`;

export function collaborationError(code, status = 409) {
  return Object.assign(new Error(code), { code, status });
}

export class TurnLedger {
  constructor(store, { escalate, deliverability = null, now = Date.now } = {}) {
    this.store = store;
    this.db = store.db;
    this.escalate = escalate ?? (() => null);
    this.deliverability = deliverability;
    this.now = now;
  }

  open(emit, { thread_id, member_id, kind, subject_id, generation, actions, escalation_target = null }) {
    const inserted = this.db.prepare(`INSERT OR IGNORE INTO obligations
      (id, thread_id, member_id, kind, subject_id, generation, actions_json, escalation_target, created_at)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`)
      .run(randomUUID(), thread_id, member_id, kind, subject_id, generation, JSON.stringify(actions), escalation_target, this.now());
    if (inserted.changes) {
      const row = this.db.prepare("SELECT * FROM obligations WHERE rowid = ?").get(inserted.lastInsertRowid);
      emit("obligation.opened", "obligation", row.id, row);
      return row;
    }
    return this.db.prepare("SELECT * FROM obligations WHERE kind = ? AND subject_id = ? AND generation = ? AND member_id = ?")
      .get(kind, subject_id, generation, member_id);
  }

  active(memberId) {
    return this.db.prepare("SELECT * FROM turns WHERE member_id = ? AND ended_at IS NULL").get(memberId);
  }

  lastThread(memberId, sessionId) {
    return this.db.prepare("SELECT thread_id FROM turns WHERE member_id = ? AND session_id = ? ORDER BY turn_epoch DESC LIMIT 1")
      .get(memberId, sessionId)?.thread_id;
  }

  start(memberId, threadId, pane, obligationIds) {
    // A PTY reporting explicit null can still delimit an obligation by pane and
    // monotonically increasing lifecycle sequence. Never treat it as a reusable session.
    const session = pane?.agent?.session_id === null && obligationIds.length ? '' : pane?.agent?.session_id;
    const seq = pane?.state_change_seq;
    if (session == null || !Number.isSafeInteger(seq) || seq < 0) return null;
    return this.store.withTx((emit) => {
      if (this.active(memberId)) throw collaborationError("turn_already_active");
      const receipt = this.db.prepare(`INSERT INTO turns (thread_id, member_id, pane_id, session_id, start_seq, started_at)
        VALUES (?, ?, ?, ?, ?, ?)`).run(threadId, memberId, pane.pane_id ?? null, session, seq, this.now());
      const epoch = Number(receipt.lastInsertRowid);
      const bind = this.db.prepare(`UPDATE obligations SET turn_epoch = ? WHERE id = ? AND member_id = ? AND thread_id = ?
        AND state = 'open' AND turn_epoch IS NULL`);
      for (const id of obligationIds) bind.run(epoch, id, memberId, threadId);
      emit("turn.started", "turn", epoch, { turn_epoch: epoch, member_id: memberId, thread_id: threadId });
      return epoch;
    }).result;
  }

  wakes = new Map();

  trackWake(epoch, items) {
    const wake = this.wakes.get(epoch) ?? { messages: new Set(), replied: false };
    for (const item of items) {
      if (item.kind !== 'message') continue;
      wake.messages.add(item.item_id);
      if (item.from_id === 'human' && ['chat', 'reply', 'steer'].includes(item.message_kind)) wake.human = item.item_id;
    }
    this.wakes.set(epoch, wake);
    this.recordTurnMessages(epoch, items);
  }

  /// Durable association between a running turn and the messages that woke it,
  /// so a later recall can tell whether the turn still belongs to that message
  /// even after the in-memory wake map is gone.
  recordTurnMessages(epoch, items) {
    if (!epoch) return;
    const insert = this.db.prepare('INSERT OR IGNORE INTO turn_wake_messages (turn_epoch, message_id) VALUES (?, ?)');
    for (const item of items ?? []) {
      if (item?.kind === 'message' && item.item_id) insert.run(epoch, String(item.item_id));
    }
  }

  wakeMessageIds(epoch) {
    if (!epoch) return [];
    return this.wakes.get(epoch)?.messages ?? this.db.prepare(
      "SELECT message_id FROM turn_wake_messages WHERE turn_epoch = ? ORDER BY rowid",
    ).all(epoch).map(row => row.message_id);
  }

  turnAssociated(epoch, messageId) {
    if (!epoch || !messageId) return false;
    return Boolean(this.db.prepare('SELECT 1 FROM turn_wake_messages WHERE turn_epoch = ? AND message_id = ?')
      .get(epoch, String(messageId)));
  }

  /// Latest turn durably associated with a message (active or already ended).
  turnForMessage(messageId) {
    if (!messageId) return null;
    return this.db.prepare(`SELECT t.* FROM turns t
      JOIN turn_wake_messages w ON w.turn_epoch = t.turn_epoch
      WHERE w.message_id = ? ORDER BY t.turn_epoch DESC LIMIT 1`).get(String(messageId)) ?? null;
  }

  observe(panes, { completeSnapshot = false, skipMember = () => false } = {}) {
    for (const turn of this.db.prepare("SELECT * FROM turns WHERE ended_at IS NULL").all()) {
      if (skipMember(turn.member_id)) continue;
      const pane = panes.get(turn.pane_id ?? turn.member_id);
      if (!pane) {
        if (completeSnapshot) this.end(turn.member_id, turn.turn_epoch, "pane_closed");
        continue;
      }
      const identity = pane.agent?.session_id === null ? '' : pane.agent?.session_id;
      const seq = pane.state_change_seq;
      const state = String(pane.task_state ?? "").toLowerCase();
      if ((identity && identity !== turn.session_id) || pane.exited === true || state === "exited") {
        this.end(turn.member_id, turn.turn_epoch, "process_exit");
      } else if (identity === turn.session_id && Number.isSafeInteger(seq) && seq > turn.start_seq) {
        if (["running", "attention", "waiting-input"].includes(state)) {
          this.db.prepare(`UPDATE turns SET running_seq = COALESCE(running_seq, ?)
            WHERE turn_epoch = ? AND ended_at IS NULL`).run(seq, turn.turn_epoch);
        } else if (["idle", "finished"].includes(state)
            && (turn.running_seq != null ? seq > turn.running_seq : state === "finished" && seq > turn.start_seq + 1)) {
          this.end(turn.member_id, turn.turn_epoch, 'turn_end', pane.turn_usage, pane.turn_text);
        }
      }
    }
  }

  end(memberId, epoch, reason, usage = {}, text = '') {
    const wake = this.wakes.get(epoch);
    const result = this.store.withTx((emit) => {
      const changed = this.db.prepare(`UPDATE turns SET ended_at = ?, end_reason = ?, input_tokens = ?, output_tokens = ?,
        cache_read_tokens = ?, cache_write_tokens = ? WHERE turn_epoch = ? AND member_id = ? AND ended_at IS NULL`)
        .run(this.now(), reason, usage?.input_tokens ?? null, usage?.output_tokens ?? null,
          usage?.cache_read_tokens ?? null, usage?.cache_write_tokens ?? null, epoch, memberId);
      if (!changed.changes) return false;
      emit("turn.ended", "turn", epoch, { turn_epoch: epoch, member_id: memberId, reason });
      if (wake?.interrupted) {
        reason = 'member_suspended';
        for (const id of wake.messages) {
          const message = this.store.getMessage(id);
          if (!message || message.acked_at || (wake.replied && message.from_id === 'human')) continue;
          if (message.to_id === 'all') {
            const receipts = JSON.parse(message.receipts_json);
            if (!['seen', 'delivered'].includes(receipts[memberId])) continue;
            receipts[memberId] = 'queued';
            this.db.prepare('UPDATE messages SET receipts_json = ? WHERE id = ?').run(JSON.stringify(receipts), id);
          } else if (message.to_id === memberId) {
            this.db.prepare(`UPDATE messages SET status = 'queued' WHERE id = ? AND status IN ('seen','delivered')`).run(id);
          }
          this.db.prepare(`DELETE FROM delivery_wakes WHERE kind = 'message' AND member_id = ? AND item_id IN (?, ?)`).run(memberId, id, `${id}:${memberId}`);
        }
      }
      if (reason === 'turn_end' && wake?.human && !wake.replied && text?.trim()) {
        this.message(emit, { thread_id: this.store.getMessage(wake.human).thread_id, from_id: memberId,
          to_id: 'human', kind: 'reply', body: text.trim(), reply_to: wake.human });
      }
      if (reason === "not_submitted" || reason === "member_suspended") {
        this.db.prepare("UPDATE obligations SET turn_epoch = NULL WHERE state = 'open' AND turn_epoch = ?").run(epoch);
        return true;
      }
      const retry = this.db.prepare("UPDATE obligations SET failed_turns = ?, state = ?, turn_epoch = NULL WHERE id = ?");
      for (const row of this.db.prepare("SELECT * FROM obligations WHERE state = 'open' AND turn_epoch = ?").all(epoch)) {
        const attempts = row.failed_turns + 1;
        const escalated = attempts >= 3;
        retry.run(attempts, escalated ? "escalated" : "open", row.id);
        emit(escalated ? "obligation.escalated" : "obligation.correction_due", "obligation", row.id,
          { ...row, failed_turns: attempts, reason });
        if (escalated) this.notifyEscalation(emit, row, `Obligation ${row.id} (${row.kind}: ${row.subject_id}) remains unresolved after ${attempts} ended turns for ${memberId}.`);
      }
      return true;
    }).result;
    this.wakes.delete(epoch);
    return result;
  }

  notifyEscalation(emit, row, body) {
    const to = this.escalate(row.escalation_target);
    if (!to || !this.store.getMember(to)) return;
    routeNotice(this.store, emit, { ...escalationNoticeInput(row, to, body), probe: this.deliverability ?? undefined });
  }

  message(emit, args) {
    return this.store._insertMessage(emit, { msgId: `msg_${randomUUID()}`, ts: this.store._nowIso(), ...args });
  }

  pending(memberId, threadId = null) {
    const rows = this.db.prepare(`SELECT * FROM obligations WHERE member_id = ? AND state = 'open'
      ${threadId ? "AND thread_id = ?" : ""} ORDER BY created_at, id`).all(memberId, ...(threadId ? [threadId] : []));
    const pending_obligations = rows.map(({ actions_json, result_json: _, ...row }) => ({ ...row, actions: JSON.parse(actions_json) }));
    const next_allowed_actions = [...new Set(pending_obligations.filter((row) => row.turn_epoch !== null).flatMap((row) => row.actions))];
    return { pending_obligations, next_allowed_actions };
  }

  check(memberId, verb, input) {
    const row = this.db.prepare("SELECT * FROM obligations WHERE id = ? AND member_id = ?").get(input.obligation_id ?? "", memberId);
    if (!row) throw collaborationError("obligation_not_found", 404);
    if (!Number.isSafeInteger(input.turn_epoch) || row.turn_epoch !== input.turn_epoch) throw collaborationError("stale_turn_epoch");
    if (row.state === "fulfilled") {
      if (!row.result_json || JSON.parse(row.result_json).verb !== verb) throw collaborationError("obligation_already_fulfilled");
    } else {
      if (row.state !== "open" || this.active(memberId)?.turn_epoch !== row.turn_epoch) throw collaborationError("turn_not_active");
      if (!JSON.parse(row.actions_json).includes(verb)) throw collaborationError("action_not_allowed", 403);
    }
    return row;
  }

  perform(memberId, verb, input, execute) {
    return this.store.withTx((emit) => {
      const row = this.check(memberId, verb, input);
      if (row.state === "fulfilled") return JSON.parse(row.result_json).result;
      const result = execute(emit, row);
      if (result.keep_open) {
        const { keep_open: _, ...output } = result;
        return output;
      }
      this.db.prepare("UPDATE obligations SET state = 'fulfilled', result_json = ? WHERE id = ?")
        .run(JSON.stringify({ verb, result }), row.id);
      emit("obligation.fulfilled", "obligation", row.id, { verb, turn_epoch: row.turn_epoch });
      return result;
    }).result;
  }
}
