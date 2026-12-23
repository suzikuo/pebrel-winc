import { mentionTargets } from "./mentions.mjs";

// Joint review state shares the source message's transaction and the delivery queue.
export function openJointMessageReview(store, emit, message, requestedOwner, receipts) {
  if (!['human', 'user'].includes(message.from_id)) return null;
  const recipients = receipts.map(entry => entry.member).filter(id => store.getMember(id));
  const { broadcast, ids } = mentionTargets(message.body, store.listMembers().map(member => member.id));
  if (broadcast) return null;
  if (recipients.length < 2) return null;
  const ordered = [...new Set([...ids.filter(id => recipients.includes(id)), ...recipients])];
  const owner = recipients.includes(requestedOwner) ? requestedOwner : ordered[0];
  const reviewers = ordered.filter(id => id !== owner);
  store.db.prepare(`INSERT INTO joint_reviews
    (message_id, thread_id, owner_id, reviewers_json, state, approvals_json, dissent_json, revision, created_at, updated_at)
    VALUES (?, ?, ?, ?, 'awaiting_review', '{}', '[]', 1, ?, ?)`)
    .run(message.id, message.thread_id, owner, JSON.stringify(reviewers), message.created_at, message.created_at);
  const review = jointReviewView(store.db, store.getJointReview(message.id));
  emit('joint_review.opened', 'joint_review', message.id, review);
  return review;
}

export function jointReviewView(db, row) {
  if (!row) return null;
  const required = [row.owner_id, ...row.reviewers];
  const waiting_on = required.filter(member => row.approvals[member] !== 'approved');
  const state = row.job_id ? 'enqueued'
    : row.state === 'cancelled' ? 'cancelled'
      : row.dissent.length ? 'changes_requested'
        : waiting_on.length === 0 ? 'ready' : 'awaiting_review';
  const turn = db.prepare('SELECT member_id, deadline_at FROM joint_review_turn WHERE message_id = ?').get(row.message_id);
  const skipped = db.prepare(`SELECT member_id, skipped_reason FROM joint_review_delivery
    WHERE message_id = ? AND skipped_reason IS NOT NULL`).all(row.message_id);
  return {
    ...row, state, required, waiting_on,
    active_reviewer_id: turn?.member_id ?? null,
    review_deadline_at: turn?.deadline_at ?? null,
    delivery_skips: Object.fromEntries(skipped.map(entry => [entry.member_id, entry.skipped_reason])),
  };
}

export function listJointReviews(store, threadId) {
  const rows = threadId
    ? store.db.prepare('SELECT message_id FROM joint_reviews WHERE thread_id = ? ORDER BY created_at ASC').all(String(threadId))
    : store.db.prepare('SELECT message_id FROM joint_reviews ORDER BY created_at ASC').all();
  return rows.map(row => jointReviewView(store.db, store.getJointReview(row.message_id)));
}

export function jointReviewCanRespond(review, memberId) {
  if (!review?.waiting_on.includes(memberId)) return false;
  return review.active_reviewer_id === memberId || (review.active_reviewer_id == null &&
    (Object.hasOwn(review.delivery_skips, memberId) || review.dissent.includes(memberId)));
}

// A shared-thread read receipt alone does not establish a Runtime submission.
export function jointSubmittedMembers(db, messageId) {
  return new Set(db.prepare(`
    SELECT member_id FROM joint_review_delivery WHERE message_id = ? AND submitted_at IS NOT NULL
    UNION
    SELECT t.member_id FROM turn_wake_messages w JOIN turns t USING (turn_epoch)
      WHERE w.message_id = ? AND t.ended_at IS NULL
  `).all(messageId, messageId).map(row => row.member_id));
}

export function advanceJointDeliveries(store, now, timeoutMs, unavailable) {
  const turns = store.db.prepare('SELECT * FROM joint_review_turn').all();
  const reasonFor = turn => unavailable(turn.member_id) ??
    (turn.deadline_at != null && turn.deadline_at <= now ? 'timeout' : null);
  const changed = turns.filter(turn => turn.deadline_at == null || reasonFor(turn));
  if (!changed.length) return;
  store.withTx(emit => {
    const current = store.db.prepare('SELECT * FROM joint_review_turn WHERE message_id = ?');
    const save = store.db.prepare(`INSERT INTO joint_review_delivery (message_id, member_id, deadline_at, skipped_reason)
      VALUES (?, ?, ?, ?) ON CONFLICT(message_id, member_id) DO UPDATE SET skipped_reason = excluded.skipped_reason`);
    for (const { message_id } of changed) {
      let turn = current.get(message_id);
      while (turn) {
        const reason = reasonFor(turn);
        if (turn.deadline_at == null || reason) {
          save.run(message_id, turn.member_id, now + timeoutMs, reason);
        }
        if (!reason) break;
        turn = current.get(message_id);
      }
      emit('joint_review.updated', 'joint_review', message_id, jointReviewView(store.db, store.getJointReview(message_id)));
    }
  });
}

export function jointDeliveryDue(db, now) {
  return Boolean(db.prepare('SELECT 1 FROM joint_review_turn WHERE deadline_at IS NULL OR deadline_at <= ? LIMIT 1').get(now));
}
