import { createHash } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";
import { advanceJointDeliveries } from "./joint-review-store.mjs";

export function queryInbox(db, memberId, {
  statuses = ["queued", "delivered"], limit = 50, thread_id = null, currentJointOnly = false, countOnly = false,
} = {}) {
  const placeholders = statuses.map(() => "?").join(", ");
  const query = db
    .prepare(
      `SELECT ${countOnly ? "COUNT(*) AS count" : "m.*, COALESCE(r.value, m.status) AS inbox_status"} FROM messages m
       LEFT JOIN json_each(m.receipts_json) r ON r.key = ?
       WHERE (m.to_id = ? OR (r.key IS NOT NULL AND r.key <> m.to_id AND (m.to_id <> 'all' OR m.acked_at IS NULL OR r.value = 'acked')))
       AND COALESCE(r.value, m.status) IN (${placeholders})
       ${currentJointOnly ? `AND (
         NOT EXISTS (SELECT 1 FROM joint_reviews j WHERE j.message_id = m.id)
         OR EXISTS (SELECT 1 FROM joint_review_turn j WHERE j.message_id = m.id AND j.member_id = r.key)
       )` : ""}
       ${thread_id ? "AND thread_id = ?" : ""} ${countOnly ? "" : "ORDER BY created_at ASC, m.id ASC LIMIT ?"}`,
    );
  const args = [String(memberId), String(memberId), ...statuses, ...(thread_id ? [thread_id] : [])];
  if (countOnly) return query.get(...args).count;
  return query.all(...args, limit);
}

const TRANSPORT_ERROR = /\b(?:cli_transport_error|10054|ECONNRESET|EPIPE)\b/i;

export async function retryPaneTransport(invoke, beforeRetry = null) {
  let result = await invoke();
  for (const delay of [200, 500]) {
    const error = result?.error;
    if (result?.ok || ![error, error?.code, error?.message, result?.code].some((value) => TRANSPORT_ERROR.test(String(value ?? "")))) break;
    await sleep(delay);
    if (beforeRetry && !(await beforeRetry())) break;
    result = await invoke();
  }
  return result;
}

// Joint turns use the first unanswered, unskipped participant. Append the owner
// when expanding the JSON array, then sort its final index before the reviewers.
export const DELIVERY_SCHEMA = `
CREATE TABLE IF NOT EXISTS delivery_wakes (
  kind TEXT NOT NULL,
  item_id TEXT NOT NULL,
  member_id TEXT NOT NULL,
  generation TEXT NOT NULL,
  attempts INTEGER NOT NULL,
  next_at INTEGER NOT NULL,
  PRIMARY KEY (kind, item_id)
);
CREATE TABLE IF NOT EXISTS delivery_replies (
  member_id TEXT NOT NULL,
  message_id TEXT NOT NULL,
  ack_delivery_id TEXT NOT NULL,
  reply_message_id TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (member_id, message_id),
  UNIQUE (ack_delivery_id)
);
CREATE TABLE IF NOT EXISTS joint_review_delivery (
  message_id TEXT NOT NULL REFERENCES joint_reviews(message_id) ON DELETE CASCADE,
  member_id TEXT NOT NULL,
  deadline_at INTEGER NOT NULL,
  skipped_reason TEXT,
  submitted_at INTEGER,
  PRIMARY KEY (message_id, member_id)
);
CREATE INDEX IF NOT EXISTS idx_joint_reviews_active ON joint_reviews(message_id)
  WHERE state IN ('awaiting_review', 'changes_requested');
CREATE TABLE IF NOT EXISTS delivery_cutpoint (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  cutpoint_rowid INTEGER NOT NULL,
  reason TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  consumed_at TEXT
);
CREATE TABLE IF NOT EXISTS delivery_holds (
  message_id TEXT NOT NULL,
  member_id TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  batch_version INTEGER NOT NULL,
  state TEXT NOT NULL DEFAULT 'held',
  source TEXT NOT NULL,
  cutpoint_rowid INTEGER NOT NULL,
  created_at TEXT NOT NULL,
  resolved_at TEXT,
  resolved_by TEXT,
  PRIMARY KEY (message_id, member_id)
);
CREATE INDEX IF NOT EXISTS idx_delivery_holds_member_state ON delivery_holds(member_id, state, batch_version);
CREATE TABLE IF NOT EXISTS delivery_hold_state (
  member_id TEXT PRIMARY KEY,
  batch_version INTEGER NOT NULL DEFAULT 0,
  updated_at TEXT NOT NULL
);
DROP VIEW IF EXISTS delivery_work;
DROP VIEW IF EXISTS joint_review_turn;
CREATE VIEW joint_review_turn AS
  SELECT j.message_id, seat.value AS member_id, d.deadline_at, d.submitted_at
    FROM joint_reviews j
    JOIN messages source ON source.id = j.message_id AND source.revoked_at IS NULL
    JOIN json_each(json_insert(j.reviewers_json, '$[#]', j.owner_id)) seat
      ON seat.key = (
        SELECT candidate.key
          FROM json_each(json_insert(j.reviewers_json, '$[#]', j.owner_id)) candidate
          LEFT JOIN json_each(j.approvals_json) vote ON vote.key = candidate.value
          LEFT JOIN joint_review_delivery previous ON previous.message_id = j.message_id
            AND previous.member_id = candidate.value
         WHERE vote.key IS NULL AND previous.skipped_reason IS NULL
         ORDER BY candidate.key <> json_array_length(candidate.json) - 1, candidate.key LIMIT 1
      )
    LEFT JOIN joint_review_delivery d ON d.message_id = j.message_id AND d.member_id = seat.value
   WHERE j.state IN ('awaiting_review', 'changes_requested');
CREATE INDEX IF NOT EXISTS idx_messages_pending_wake ON messages(to_id, created_at) WHERE acked_at IS NULL;
CREATE VIEW delivery_work AS
  SELECT 'message' AS kind, id AS item_id, to_id AS member_id, created_at AS generation,
         thread_id, body, from_id, kind AS message_kind, status, NULL AS run_id, NULL AS title,
         NULL AS lease_expires_at, 0 AS blocking, id AS wake_key
    FROM messages WHERE status = 'queued' AND to_id <> 'all' AND actionable = 1 AND NOT EXISTS (
      SELECT 1 FROM obligations WHERE kind = 'ask' AND subject_id = messages.id
    ) AND NOT EXISTS (SELECT 1 FROM joint_reviews j WHERE j.message_id = messages.id)
      AND NOT EXISTS (SELECT 1 FROM delivery_holds h WHERE h.message_id = messages.id
        AND h.member_id = messages.to_id AND h.state = 'held')
  UNION ALL
  SELECT 'message', m.id, r.key, m.created_at, m.thread_id, m.body, m.from_id, m.kind,
         r.value, NULL, NULL, NULL, 0, m.id || ':' || r.key
    FROM messages m, json_each(m.receipts_json) r
    WHERE r.key <> m.to_id AND r.value = 'queued' AND m.revoked_at IS NULL AND m.actionable = 1
      AND (m.to_id <> 'all' OR m.acked_at IS NULL)
      AND NOT EXISTS (SELECT 1 FROM joint_reviews j WHERE j.message_id = m.id)
      AND NOT EXISTS (SELECT 1 FROM delivery_holds h WHERE h.message_id = m.id
        AND h.member_id = r.key AND h.state = 'held')
  UNION ALL
  SELECT 'message', m.id, j.member_id, m.created_at, m.thread_id, m.body, m.from_id, m.kind,
         'queued', NULL, NULL, NULL, 0, m.id || ':' || j.member_id
    FROM joint_review_turn j JOIN messages m ON m.id = j.message_id
    WHERE j.deadline_at IS NOT NULL AND j.submitted_at IS NULL AND m.actionable = 1
  UNION ALL
  SELECT 'assigned', id, assigned_to, COALESCE(assigned_at, updated_at),
         'run:' || run_id, NULL, NULL, NULL, state, run_id, title, lease_expires_at, 0, id
    FROM jobs WHERE state = 'assigned' AND assigned_to IS NOT NULL
  UNION ALL
  SELECT 'obligation', id, member_id, generation || ':' || failed_turns, thread_id, NULL, NULL, kind, state,
         NULL, subject_id, NULL, failed_turns + 1, id
    FROM obligations WHERE state = 'open' AND turn_epoch IS NULL;
`;

// Deterministic member-scoped fallback used when a delivery has no stable
// transport key. The direct-reply path prefers the existing wake_key so
// retries reuse the same identifier.
export function directReplyAckId(memberId, messageId) {
  return `ack_${createHash("sha256").update(JSON.stringify([String(memberId), String(messageId)])).digest("hex").slice(0, 24)}`;
}

export function deliveryAckId(memberId, message) {
  if (!message) return null;
  if (message.to_id === memberId) return message.id;
  if (message.to_id === "all") return `${message.id}:${memberId}`;
  let receipts = null;
  try { receipts = JSON.parse(message.receipts_json || "null"); } catch { receipts = null; }
  if (receipts && Object.hasOwn(receipts, memberId)) return `${message.id}:${memberId}`;
  return null;
}

const DIRECT_REPLY_MAX_CHARS = 500;
const DIRECT_REPLY_MAX_BYTES = 1200;

export function directReplyPlan(store, memberId, target, item, pane) {
  if (!item || item.kind !== "message" || item.joint || !["chat", "reply", "steer"].includes(item.message_kind)) return null;
  const message = store.getMessage(item.item_id, memberId);
  if (!message || Number(message.actionable) === 0) return null;
  if (message.reply_to || (message.attachments && message.attachments.length)) return null;
  if (!["human", "user"].includes(message.from_id) && !store.getMember(message.from_id)) return null;
  const body = String(message.body ?? "");
  if (!body.trim() || Array.from(body).length > DIRECT_REPLY_MAX_CHARS || Buffer.byteLength(body) > DIRECT_REPLY_MAX_BYTES) return null;
  if (store.db.prepare("SELECT 1 FROM obligations WHERE member_id = ? AND state IN ('open','escalated') LIMIT 1").get(memberId)) return null;
  if (target?.current_job_id) return null;
  if (store.db.prepare("SELECT 1 FROM jobs WHERE assigned_to = ? AND state IN ('assigned','running') LIMIT 1").get(memberId)) return null;
  const unprocessed = store.listInbox(memberId, { statuses: ["queued", "delivered"], limit: 2, currentJointOnly: true });
  if (unprocessed.length !== 1 || unprocessed[0].id !== message.id) return null;
  if (pane && pane.exited === true) return null;
  const ackDeliveryId = item.wake_key || deliveryAckId(memberId, message) || directReplyAckId(memberId, message.id);
  return { message_id: message.id, thread_id: message.thread_id, from_id: message.from_id, body, ack_delivery_id: ackDeliveryId };
}

export function allowedAckDeliveryIds(memberId, message) {
  const ids = new Set([directReplyAckId(memberId, message.id)]);
  const existing = deliveryAckId(memberId, message);
  if (existing) ids.add(existing);
  return ids;
}

// Keep retry keys per recipient without rewriting existing delivery_wakes tables.
const generationMatch = `work.kind = wake.kind AND work.wake_key = wake.item_id
  AND work.member_id = wake.member_id AND work.generation = wake.generation`;

export function advanceJointWakes(store, { now, timeoutMs, readTeam }) {
  let onLeave;
  advanceJointDeliveries(store, now, timeoutMs, memberId => {
    onLeave ??= new Set((readTeam()?.members ?? []).filter(m => m.on_leave === true).map(m => m.id));
    if (onLeave.has(memberId)) return "on_leave";
    const member = store.getMember(memberId);
    return !member || member.state === "offline" ? "offline" : null;
  });
}

export function listDueWakes(store, { now, memberId = null, limit = -1, excludePaused = false }) {
  return store.db.prepare(`
    SELECT work.*, m.attachments_json, j.message_id IS NOT NULL AS joint, COALESCE(wake.attempts, 0) AS attempts
      FROM delivery_work AS work
      LEFT JOIN messages m ON work.kind='message' AND work.item_id=m.id
      LEFT JOIN joint_reviews j ON j.message_id = m.id
      LEFT JOIN delivery_wakes AS wake ON ${generationMatch}
     WHERE (wake.next_at IS NULL OR wake.next_at <= ?)
       AND (work.lease_expires_at IS NULL OR work.lease_expires_at >= ?)
       ${memberId == null ? "" : "AND work.member_id = ?"}
       ${excludePaused ? "AND NOT EXISTS (SELECT 1 FROM member_quota AS quota WHERE quota.member_id = work.member_id AND quota.phase <> 'active')" : ""}
     ORDER BY work.blocking DESC, work.generation ASC, work.item_id ASC
     LIMIT ?
  `).all(now, new Date(now).toISOString(),
    ...(memberId == null ? [] : [memberId]), limit);
}

export function pruneClosedWakes(store) {
  store.db.exec(`DELETE FROM delivery_wakes AS wake
    WHERE NOT EXISTS (SELECT 1 FROM delivery_work AS work WHERE ${generationMatch})`);
}

export function recordWakeAttempt(store, items, { sent, now, maxDelayMs, rejected = false }) {
  const upsert = store.db.prepare(`
    INSERT INTO delivery_wakes (kind, item_id, member_id, generation, attempts, next_at)
    SELECT kind, wake_key, member_id, generation, ?, ? FROM delivery_work
     WHERE kind = ? AND item_id = ? AND member_id = ? AND generation = ?
    ON CONFLICT(kind, item_id) DO UPDATE SET member_id = excluded.member_id,
      generation = excluded.generation, attempts = excluded.attempts, next_at = excluded.next_at
  `);
  for (const item of items) {
    const { kind, item_id: id, member_id: memberId, generation } = item;
    if (kind === "obligation" && !rejected) continue;
    if (kind === "message" && store.isMessageHeld?.(id, memberId)) continue;
    const delay = Math.min(maxDelayMs, 10_000 * 2 ** Math.min(item.attempts, 30));
    const persisted = upsert.run(Math.min(item.attempts + 1, 31), now + delay, kind, id, memberId, generation);
    if (sent && item.joint) {
      // The member can respond while the Runtime request is in flight. Record
      // the accepted submission even if its seat has since left delivery_work.
      store.db.prepare(`UPDATE joint_review_delivery SET submitted_at = ?
        WHERE message_id = ? AND member_id = ? AND submitted_at IS NULL`).run(now, id, memberId);
    }
    if (!persisted.changes && !(sent && item.joint)) continue;
    if (sent && kind === "message") {
      const sideReceipt = item.wake_key !== id;
      if (sideReceipt) {
        // Never resurrect a receipt the human already recalled while the send was in flight.
        store.db.prepare(`UPDATE messages SET receipts_json = json_patch(receipts_json, json_object(?, 'delivered'))
          WHERE id = ? AND json_extract(receipts_json, ?) = 'queued'`)
          .run(memberId, id, `$."${String(memberId).replaceAll('"', '\\"')}"`);
      }
      // A mention beside a direct target must not mark the whole message delivered.
      const marksMessage = !sideReceipt || store.getMessage(id)?.to_id === "all";
      if (item.status === "queued") { if (marksMessage) store.markMessageDelivered(id); }
      else store.bumpMessageRetry(id);
    }
    if (item.attempts > 0) {
      store.recordAudit({
        actor: "scheduler:delivery",
        action: "delivery_replayed",
        target: memberId,
        decision: sent ? "sent" : "retry_pending",
        detail: `${kind}=${id}${item.blocking ? " blocks_queued_jobs=true" : ""}`,
      });
    }
  }
}

export function wakeBackoff(value) {
  return Number.isInteger(value) && value > 0 ? Math.min(value, 2_147_483_647) : 120_000;
}

export function formatDispatch(job, sync) {
  return [
    `Assigned job ${job.id}: ${job.title}`,
    sync?.ok && sync.worktree
      ? `Worktree: ${sync.worktree} | Branch: ${sync.branch || "-"}${sync.baseSha ? ` | Base: ${sync.baseBranch || "-"}@${String(sync.baseSha).slice(0, 8)}` : ""}${sync.preserved ? " (rework: workspace preserved)" : ""}`
      : "",
    job.brief_path ? `Brief: ${job.brief_path}` : "",
    job.report_path ? `Report: ${job.report_path}` : "",
    "Call MCP tool team_inbox to ack/claim this job, then submit_turn_artifact when done.",
  ].filter(Boolean).join(" | ");
}

export function dispatchMessage(job, memberId, body, ts) {
  // A new lease can return the same job revision to the same member.
  const key = JSON.stringify([job.run_id, job.id, job.created_at, memberId, job.rework_count]);
  const msgId = `msg_dispatch_${createHash("sha256").update(key).digest("hex").slice(0, 24)}`;
  return { msgId, thread_id: `run:${job.run_id}`, from_id: "scheduler", to_id: memberId, kind: "dispatch", body, ts };
}

function attachmentContext(items) {
  const files = items.flatMap(item => JSON.parse(item.attachments_json || '[]'));
  return files.length ? `\n附件路径 ${JSON.stringify(files)}` : '';
}

// Re-reads the live queue for one running-turn injection. A wake snapshot may
// be stale by the time an earlier RPC in the same batch returns: a human recall
// may have tombstoned the message or withdrawn the recipient's receipt.
export function jointWakeCurrent(store, item) {
  return Boolean(store.db.prepare(`SELECT 1 FROM delivery_work
    WHERE kind = 'message' AND item_id = ? AND member_id = ? AND generation = ?`)
    .get(item.item_id, item.member_id, item.generation));
}

export function messageDeliverableToRunning(store, item) {
  if (item?.kind !== 'message' || !item.item_id || !item.member_id) return false;
  const message = store.getMessage(item.item_id);
  if (!message || message.revoked_at || message.status === 'revoked') return false;
  if (store.isMessageHeld?.(item.item_id, item.member_id)) return false;
  if (item.joint) return jointWakeCurrent(store, item);
  let receipts = null;
  if (message.receipts_json) {
    try { receipts = JSON.parse(message.receipts_json); } catch { return false; }
  }
  if (message.to_id !== item.member_id && receipts?.[item.member_id] === 'queued') return true;
  if (message.acked_at || message.to_id === 'all') return false;
  return message.to_id === item.member_id && message.status === 'queued';
}

export async function deliverRunning(store, sessions, pane, turn, items, now, deferred = new Set(), onDelivered, tracker = null) {
  if (!turn || pane?.task_state !== 'running' || pane.rpc_paused || !pane.rpc_session ||
      pane.agent?.session_id !== turn.session_id) return;
  for (const item of items) {
    if (deferred.has(item.wake_key) || item.kind !== 'message' || item.thread_id !== turn.thread_id || item.member_id !== turn.member_id ||
        !['chat', 'reply', 'steer'].includes(item.message_kind)) continue;
    // Check immediately before each RPC so a recall that landed while an earlier
    // delivery was in flight never reaches the recipient.
    if (!messageDeliverableToRunning(store, item)) continue;
    const handle = tracker?.begin?.(item) ?? null;
    const method = item.from_id === 'human' || item.message_kind === 'steer' ? 'steer' : 'follow_up';
    const text = `[${item.thread_id} · ${item.from_id}] ${item.body}${attachmentContext([item])}`
      + (item.joint ? `\nJoint review ${item.item_id}. Call joint_review_respond with your decision.` : "");
    let result = null;
    try {
      result = await sessions.command(item.member_id, 'deliver_running', { id: pane.rpc_session,
        expected_seq: pane.state_change_seq, method, text }).catch(() => null);
    } catch {
      result = null;
    }
    if (!result?.ok) {
      handle?.settle?.(result);
      deferred.add(item.wake_key);
      break;
    }
    try {
      onDelivered?.(item);
      recordWakeAttempt(store, [item], { sent: true, now, maxDelayMs: 0 });
    } finally {
      // Resolve only after the turn association and delivery attempt are
      // recorded, so a waiting recall observes the real delivery outcome.
      handle?.settle?.(result);
    }
  }
}

export function formatWake(items, { epoch, context, snapshot, directReply = null } = {}) {
  const jobs = items.filter((item) => item.kind === "assigned");
  const obligations = items.filter((item) => item.kind === "obligation");
  const messages = items.filter((item) => item.kind === "message" &&
    !(jobs.length && item.from_id === "scheduler" && item.message_kind === "dispatch"));
  const label = [];
  const detail = [];
  if (messages.length) {
    if (messages.length > 1) detail.push(`共 ${messages.length} 条积压未读，请结合最新上下文统一处理，勿逐条补回已过时寒暄`);
    label.push(`inbox(${messages.length})`);
    if (directReply) {
      detail.push(`Message ${directReply.message_id} from ${directReply.from_id} in ${directReply.thread_id}: ${JSON.stringify(directReply.body)}`);
    } else {
      detail.push(`Messages [${messages.slice(0, 5).map((item) => item.item_id).join(",")}] from ${messages[0].from_id}: "${messages[0].body.replace(/\s+/g, " ").slice(0, 90)}"`);
    }
  }
  if (jobs.length) {
    label.push(`job ${jobs[0].item_id}`);
    detail.push(`待签收 ${jobs.slice(0, 5).map((item) => `${item.item_id} (${item.title.slice(0, 60)})`).join(", ")}`);
  }
  if (obligations.length) {
    const corrections = obligations.filter((item) => item.blocking > 1);
    label.push(corrections.length ? `correction(${corrections.length})` : `obligation(${obligations.length})`);
    detail.push(obligations.map((item) => `${item.message_kind} ${item.title} [${item.item_id}]`).join(", "));
  }
  const jointIds = messages.filter(item => item.joint).map(item => item.item_id);
  if (jointIds.length) detail.push(`Joint review [${jointIds.join(",")}]. Call joint_review_respond with your decision.`);
  if (messages.some(item => item.from_id === 'human' && !item.joint) && !directReply) detail.push('请用 team_send(to="human") 在原群回复客户。');
  if (epoch) detail.push(`Turn ${epoch}.`);
  if (directReply) {
    detail.push(`短消息直回: 无需先调 team_inbox，可直接调用 team_send(to=${JSON.stringify(directReply.from_id)}, reply_to=${JSON.stringify(directReply.message_id)}, ack_delivery_id=${JSON.stringify(directReply.ack_delivery_id)}, body="<回复内容>") 回复；回执会随回复原子确认。`);
  } else {
    detail.push("Call team_inbox to read this thread and execute its pending actions.");
  }
  if (context) detail.push(`Thread ${items[0].thread_id}, context ${context}.`);
  const raw = `[orch · ${label.join("+")}] ${detail.join(" ")}`;
  const prompt = directReply ? raw : raw.replace(/\s+/g, " ");
  return (snapshot ? `${prompt} Working memory for this thread ${JSON.stringify(snapshot)}` : prompt) + (directReply ? "" : attachmentContext(messages));
}
