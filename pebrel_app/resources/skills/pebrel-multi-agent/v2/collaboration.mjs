import { collaborationError, TurnLedger } from "./turn-ledger.mjs";
import { ProtocolEngine } from "./protocol-engine.mjs";
import { normalizeCardDefinition } from "./cards.mjs";
import { jointReviewCanRespond } from "./joint-review-store.mjs";
import { isBroadcastAlias, mentionTargets } from "./mentions.mjs";

export const COMPOUND_ACTIONS = ["reply_ask", "approve_review", "request_rework", "submit_turn_artifact"];

function tool(name, description, properties, required) {
  return { name, description, inputSchema: { type: "object", properties, required } };
}

const text = { type: "string" };
const obligationFields = { obligation_id: text, turn_epoch: { type: "integer" }, body: text };
const obligationRequired = ["obligation_id", "turn_epoch"];
export const COLLABORATION_TOOLS = [
  tool("team_inbox", "Read your inbox and mark messages seen. Returns pending obligations and allowed actions. Pass message_id for a strictly read-only single-message lookup; offset/cursor continue a truncated body. Pass ack_delivery_token from a previous inbox result to confirm receipt and advance your delivery cursor.",
    { include_acked: { type: "boolean" }, message_id: text, offset: { type: "integer", minimum: 0 }, cursor: text, ack_delivery_token: text }, []),
  tool("team_ask", "Ask asynchronously. A reply is delivered to your inbox when submitted.",
    { to: text, question: text, thread_id: text }, ["to", "question"]),
  tool("reply_ask", "Reply to a question and fulfill its obligation in this turn.", obligationFields, [...obligationRequired, "body"]),
  tool("approve_review", "Accept a review and fulfill its obligation in this turn.",
    { ...obligationFields, enqueue_merge: { type: "boolean" } }, obligationRequired),
  tool("request_rework", "Return a review for changes and fulfill its obligation in this turn.",
    { ...obligationFields, brief_path: text }, [...obligationRequired, "body"]),
  tool("submit_turn_artifact", "Submit a protocol contribution or job artifact in this turn.",
    { ...obligationFields, action: text, report_path: text, status: { type: "string", enum: ["review", "failed", "cancelled"] } }, obligationRequired),
  tool("joint_review_respond", "Confirm or request changes on a multi-recipient joint review message.",
    { message_id: text, decision: { type: "string", enum: ["approve", "request_changes"] }, body: text }, ["message_id", "decision"]),
  tool("joint_review_enqueue", "Owner only: enqueue the single task-pool job after every joint-review participant approved.",
    { message_id: text, title: text, role: text, priority: { type: "number" }, brief_path: text, report_path: text }, ["message_id"]),
  tool("team_card_send", "Send an interactive question card into the current group chat. Responders answer once; the structured result is delivered to you in the original thread.",
    {
      thread_id: text,
      title: text,
      description: text,
      questions: {
        type: "array",
        items: {
          type: "object",
          properties: {
            id: text,
            type: { type: "string", enum: ["single", "multi", "text"] },
            prompt: text,
            required: { type: "boolean" },
            options: { type: "array", items: { type: "object", properties: { id: text, label: text, description: text } } },
            min: { type: "integer" },
            max: { type: "integer" },
            max_length: { type: "integer" },
            placeholder: text,
          },
        },
      },
      quick_submit: { type: "boolean" },
      submit_label: text,
      visibility: { type: "string", enum: ["author", "shared"] },
      responders: { type: "array", items: text },
      expires_in_sec: { type: "integer" },
      expires_at: text,
    }, ["title", "questions"]),
  tool("team_card_submit", "Submit one answer to an interactive card as this member (only allowed when this member is a responder).",
    { message_id: text, card_id: text, answers: { type: "array", items: { type: "object" } } }, ["answers"]),
  tool("team_card_close", "Close an interactive card created by this member so no more answers are accepted.",
    { message_id: text, card_id: text, reason: text }, []),
];

export function resolveCollaborationRoute(members, team, route) {
  const configured = team?.collaboration_routes?.[route];
  if (typeof configured === "string" && configured) {
    if (configured.startsWith("role:")) {
      return members.find((member) => member.role === configured.slice(5))?.id ?? null;
    }
    return members.find(member => member.id === configured)?.id ?? null;
  }
  const coordinator = members.find((member) => member.is_coordinator || /^(?:CEO|主控|lead)$/i.test(member.role))?.id;
  if (route === "escalation") return coordinator ?? null;
  const reviewer = members.find((member) => /^(?:review|reviewer|product manager|pm|产研主管|产品经理)$/i.test(member.role))?.id;
  return reviewer ?? coordinator ?? null;
}

const generationFor = (job) => JSON.stringify([job.created_at, job.assigned_at, job.rework_count]);
const jobKind = (job) => job?.state === "review" ? "job_review" : job?.state === "running" ? "job_artifact" : null;

export class Collaboration {
  constructor(store, { route, now, deliverability = null, prepareCompletion = async () => null, applyCompletion, afterCompletion = () => {} }) {
    this.store = store;
    this.db = store.db;
    this.route = route;
    this.ledger = new TurnLedger(store, { escalate: (preferred) => {
      if (preferred?.startsWith("role:")) {
        return store.listMembers().find((member) => member.role === preferred.slice(5))?.id ?? route("escalation");
      }
      return preferred && store.getMember(preferred) ? preferred : route("escalation");
    }, deliverability, now });
    this.protocol = new ProtocolEngine(store, this.ledger);
    this.prepareCompletion = prepareCompletion;
    this.applyCompletion = applyCompletion ?? ((emit, job, body) => store._completeJob(emit, job.id, body));
    this.afterCompletion = afterCompletion;
  }

  reviewer(job) {
    const row = this.protocol.forRun(job.run_id);
    if (row) {
      const entries = Object.entries(JSON.parse(row.participants_json));
      const reviewer = entries.find(([member, role]) => role === "review" && member !== job.assigned_to)?.[0];
      if (reviewer) return reviewer;
    }
    const reviewer = this.route("review");
    if (reviewer && reviewer !== job.assigned_to) return reviewer;
    const escalation = this.route("escalation");
    return escalation !== job.assigned_to ? escalation : null;
  }

  // Failure triage lands on the configured PM/review route first, then the
  // escalation route, then any protocol reviewer or coordinator. The member
  // that submitted the failure is never the target, and a missing route falls
  // back to the widest coordinator/reviewer match.
  triageTarget(job, submitter = job?.assigned_to || null) {
    const candidates = [];
    const push = (id) => {
      if (!id || id === submitter || candidates.includes(id)) return;
      if (!this.store.getMember(id)) return;
      candidates.push(id);
    };
    push(this.route("review"));
    push(this.route("escalation"));
    const row = this.protocol.forRun(job.run_id);
    if (row) {
      const participants = Object.entries(JSON.parse(row.participants_json));
      for (const [member, role] of participants) if (role === "review") push(member);
    }
    const members = this.store.listMembers();
    for (const member of members) if (member.is_coordinator) push(member.id);
    for (const member of members) {
      if (/^(?:review|reviewer|product manager|pm|产研主管|产品经理|CEO|主控|lead)$/i.test(member.role)) push(member.id);
    }
    return candidates[0] ?? null;
  }

  inbox(member, { include_acked = false } = {}) {
    const thread = this.ledger.active(member)?.thread_id;
    const inbox = this.store.packageInbox(member, { include_acked, mark_seen: true, thread_id: thread });
    this.syncJobs();
    const canRespond = review => jointReviewCanRespond(review, member);
    const canEnqueue = review => review.owner_id === member && review.state === 'ready';
    const joint_reviews = this.store.listJointReviews(thread || null).filter(review =>
      ['awaiting_review', 'changes_requested', 'ready'].includes(review.state) && (canRespond(review) || canEnqueue(review)));
    const pending = this.pending(member, thread);
    const next_allowed_actions = [...new Set([
      ...(pending.next_allowed_actions || []),
      ...(joint_reviews.some(canRespond) ? ['joint_review_respond'] : []),
      ...(joint_reviews.some(canEnqueue) ? ['joint_review_enqueue'] : []),
    ])];
    return { ...inbox, ...pending, ...(joint_reviews.length ? { joint_reviews } : {}), next_allowed_actions };
  }

  pending(member, threadId = null) {
    const state = this.ledger.pending(member, threadId);
    for (const row of state.pending_obligations) {
      if (row.kind === "ask") row.question = this.store.getMessage(row.subject_id);
      if (row.kind.startsWith("job_")) row.job = this.store.getJob(row.subject_id);
      if (row.kind === "joint_enqueue") row.joint_review = this.store.jointReviewView(this.store.getJointReview(row.subject_id));
      if (row.kind === "protocol") {
        const protocol = this.protocol.get(row.thread_id);
        const node = JSON.parse(protocol.definition_json).states[protocol.state];
        row.protocol = { ...this.protocol.describe(protocol), allowed_actions: node?.allowed_actions ?? [] };
      }
    }
    const context = threadId ? this.protocol.context(threadId) : null;
    return { active_thread: threadId, ...state, ...(context?.snapshot ? { working_snapshot: context.snapshot } : {}) };
  }

  ask(actor, input) {
    const body = this.text(input.question, "question_required");
    const recipient = input.to;
    if (typeof recipient !== "string" || !this.store.getMember(recipient)) throw collaborationError("recipient_not_found", 404);
    const thread = this.ledger.active(actor)?.thread_id;
    const threadId = input.thread_id || thread || "general";
    if (thread && threadId !== thread) throw collaborationError("active_thread_mismatch");
    this.checkThread(threadId, actor, recipient);
    return this.store.withTx((emit) => {
      const message = this.ledger.message(emit, { from_id: actor, to_id: recipient, thread_id: threadId, kind: "ask", body });
      this.ledger.open(emit, { thread_id: threadId, member_id: recipient, kind: "ask", subject_id: message.id,
        generation: message.id, actions: ["reply_ask"] });
      return { question_id: message.id, state: "pending", message };
    }).result;
  }

  backfillAsks() {
    const unanswered = this.db.prepare(`SELECT question.* FROM messages AS question
      JOIN members ON members.id = question.to_id
      WHERE question.kind = 'ask' AND question.status IN ('queued','delivered')
        AND NOT EXISTS (SELECT 1 FROM obligations WHERE kind = 'ask' AND subject_id = question.id)
        AND NOT EXISTS (SELECT 1 FROM messages AS reply WHERE reply.reply_to = question.id
          AND reply.from_id = question.to_id AND reply.to_id = question.from_id AND reply.thread_id = question.thread_id)`).all();
    if (!unanswered.length) return;
    this.store.withTx((emit) => {
      for (const message of unanswered) this.ledger.open(emit, { thread_id: message.thread_id, member_id: message.to_id,
        kind: "ask", subject_id: message.id, generation: message.id, actions: ["reply_ask"] });
    });
  }

  legacyJobAction(member, jobId) {
    const active = this.ledger.active(member);
    if (!active) return;
    if (this.db.prepare("SELECT 1 FROM obligations WHERE member_id = ? AND subject_id = ? AND state = 'open' AND turn_epoch = ?")
      .get(member, jobId, active.turn_epoch)) throw collaborationError("use_compound_job_action");
  }

  checkThread(threadId, ...members) {
    const protocol = this.protocol.get(threadId);
    if (protocol && members.some((member) => !Object.hasOwn(JSON.parse(protocol.participants_json), member))) {
      throw collaborationError("thread_membership_required", 403);
    }
  }

  send(actor, input, senderContext) {
    if (input.kind === "ask") throw collaborationError("use_team_ask", 400);
    const original = input.reply_to ? this.store.getMessage(input.reply_to) : null;
    const turn = this.ledger.active(actor);
    const active = turn?.thread_id;
    if (input.ack_delivery_id != null && String(input.ack_delivery_id).trim()) {
      if (original?.kind === 'ask') throw collaborationError('use_reply_ask', 400);
      const outcome = this.store.directReplyAndAck({
        memberId: actor, replyTo: input.reply_to, ackDeliveryId: input.ack_delivery_id,
        to: input.to, body: input.body, attachments: input.attachments || [],
        kind: input.kind || "reply", threadId: input.thread_id || null,
      }, senderContext);
      const wake = this.ledger.wakes.get(turn?.turn_epoch);
      if (wake && original && original.thread_id === active) wake.replied = true;
      return { ...outcome, deliveryReply: true };
    }
    const wake = this.ledger.wakes.get(turn?.turn_epoch);
    const wakeMessages = [...(this.ledger.wakeMessageIds?.(turn?.turn_epoch) ?? wake?.messages ?? [])].reverse().map(id => this.store.getMessage(id))
      .filter(message => message?.thread_id === active && message.kind !== "ask");
    const matchingWake = wakeMessages.find(message => message.from_id === input.to);
    const wrongThread = original && active && original.thread_id !== "general" && original.thread_id !== (input.thread_id || active);
    // General chat allows explicitly quoting a direct message from another sender.
    const unrelated = original && matchingWake && original.from_id !== input.to
      && (active !== "general" || original.to_id !== actor)
      && !wakeMessages.some(message => message.from_id === original.from_id);
    const candidate = matchingWake ?? (input.reply_to ? wakeMessages[0] : null);
    const reply = original && !wrongThread && !unrelated ? original
      : candidate && (!input.thread_id || active === input.thread_id) ? candidate : null;
    if (reply?.kind === 'ask') throw collaborationError('use_reply_ask', 400);
    const threadId = input.thread_id || reply?.thread_id || active || 'general';
    if (active && threadId !== active && threadId !== 'general') throw collaborationError('cross_thread_forbidden', 403);
    const known = this.store.listMembers().map(member => member.id);
    const { ids } = mentionTargets(input.body, known);
    this.checkThread(threadId, actor, ...[input.to, ...ids].filter(id => id !== 'human' && !isBroadcastAlias(id)));
    const message = this.store.sendMessage({ from_id: actor, to_id: input.to, body: input.body, thread_id: threadId,
      kind: input.kind || (reply ? "reply" : "chat"), reply_to: reply?.id ?? null, attachments: input.attachments }, senderContext);
    if (wake && threadId === active) wake.replied = true;
    return message;
  }

  sendCard(actor, input, senderContext) {
    const active = this.ledger.active(actor);
    const threadId = String(input?.thread_id || active?.thread_id || "general").trim() || "general";
    if (active && threadId !== active.thread_id && threadId !== "general") throw collaborationError("cross_thread_forbidden", 403);
    const roster = this.store.listMembers()
      .filter((member) => member && member.id && member.id !== "approver" && !member.is_approver)
      .map((member) => member.id);
    const definition = normalizeCardDefinition(input ?? {}, { roster, nowMs: this.store._now() });
    const memberResponders = definition.responders.filter((id) => id !== "human");
    this.checkThread(threadId, actor, ...memberResponders);
    return this.store.sendCard({ thread_id: threadId, from_id: actor, card: definition }, senderContext);
  }

  submitCard(actor, input = {}) {
    const messageId = String(input.message_id || input.card_id || input.id || "").trim();
    if (!messageId) throw collaborationError("card_message_id_required", 400);
    const response = input.answers !== undefined ? { answers: input.answers } : (input.response ?? input);
    return { ok: true, ...this.store.submitCard({ messageId, responder: actor, response }) };
  }

  closeCard(actor, input = {}) {
    const messageId = String(input.message_id || input.card_id || input.id || "").trim();
    if (!messageId) throw collaborationError("card_message_id_required", 400);
    const message = this.store.getMessage(messageId);
    if (!message?.card) throw collaborationError("card_not_found", 404);
    if (message.from_id !== actor) throw collaborationError("card_not_closable", 403);
    return { ok: true, ...this.store.closeCard({ messageId, actor, reason: input.reason ?? "" }) };
  }

  syncJobs() {
    const jobs = this.db.prepare("SELECT * FROM jobs WHERE state IN ('running','review')").all();
    const desired = new Map();
    for (const job of jobs) {
      const memberId = job.state === "review" ? this.reviewer(job) : job.assigned_to;
      if (memberId) desired.set(job.id, { job, memberId });
    }
    const existing = this.db.prepare("SELECT * FROM obligations WHERE state IN ('open','escalated') AND kind IN ('job_artifact','job_review')").all();
    const matching = (row, entry) => entry && row.kind === jobKind(entry.job) && row.member_id === entry.memberId
      && row.generation === generationFor(entry.job);
    const stale = existing.filter((row) => !matching(row, desired.get(row.subject_id)));
    const currentIds = new Set(existing.filter((row) => matching(row, desired.get(row.subject_id))).map((row) => row.subject_id));
    const missing = [...desired.values()].filter(({ job }) => !currentIds.has(job.id));
    if (!stale.length && !missing.length) return;
    this.store.withTx((emit) => {
      for (const row of stale) {
        const job = this.store.getJob(row.subject_id);
        const completed = job && (row.kind === "job_review" ? job.state === "done" || job.rework_count > JSON.parse(row.generation)[2]
          : ["done", "review"].includes(job.state));
        this.db.prepare("UPDATE obligations SET state = ? WHERE id = ?").run(completed ? "fulfilled" : "cancelled", row.id);
        emit(completed ? "obligation.fulfilled" : "obligation.cancelled", "obligation", row.id, { job_id: row.subject_id });
      }
      for (const { job, memberId } of missing) {
        const thread = this.store._ensureThread(emit, { id: `run:${job.run_id}`, run_id: job.run_id, created_by: "scheduler" });
        const active = this.ledger.active(memberId);
        const review = job.state === "review";
        const row = this.ledger.open(emit, { thread_id: thread.id, member_id: memberId, kind: jobKind(job), subject_id: job.id,
          generation: generationFor(job), actions: review ? ["approve_review", "request_rework"] : ["submit_turn_artifact"] });
        // A lease is claimed on inbox read, after the pane received its dispatch.
        if (!review && active?.thread_id === thread.id && row.state === "open" && row.failed_turns === 0) {
          this.db.prepare("UPDATE obligations SET turn_epoch = ? WHERE id = ? AND turn_epoch IS NULL").run(active.turn_epoch, row.id);
        }
      }
    });
  }

  text(value, error, fallback = "") {
    if (value == null) value = fallback;
    if (typeof value !== "string" || !value.trim() || value.length > 32000) throw collaborationError(error, 400);
    return value.trim();
  }

  async act(member, verb, input) {
    for (const key of ["brief_path", "report_path"]) {
      if (input[key] != null && (typeof input[key] !== "string" || input[key].length > 4096)) throw collaborationError(`invalid_${key}`, 400);
    }
    if (input.status != null && !["review", "failed", "cancelled"].includes(input.status)) throw collaborationError("invalid_artifact_status", 400);
    const row = this.ledger.check(member, verb, input);
    const job = row.kind.startsWith("job_") ? this.store.getJob(row.subject_id) : null;
    let completion = null;
    let options = null;
    if (row.state === "open" && job && verb !== "request_rework") {
      const status = verb === "approve_review" ? "done" : input.status ?? (this.reviewer(job) ? "review" : "done");
      options = { status, summary: this.text(input.body, "artifact_required", input.report_path || job.summary || (status === "done" ? "Approved" : "")),
        report_path: input.report_path, enqueue_merge: input.enqueue_merge, actor: member };
      completion = await this.prepareCompletion(job, options);
    }
    const result = this.ledger.perform(member, verb, input, (emit, obligation) => {
      if (obligation.kind === "protocol") return this.protocol.act(emit, obligation, verb, {
        action: input.action, body: this.text(input.body, "artifact_required", input.report_path || (verb === "approve_review" ? "Approved" : "")),
      });
      if (obligation.kind === "ask") {
        const original = this.store.getMessage(obligation.subject_id);
        if (!original) throw collaborationError("question_not_found", 404);
        const body = this.text(input.body, "reply_required");
        const reply = this.ledger.message(emit, { from_id: member, to_id: original.from_id,
          thread_id: original.thread_id, reply_to: original.id, kind: "reply", body });
        this.protocol.appendSnapshot(original.thread_id, `${member} (reply) ${body}`);
        return { reply };
      }
      const current = this.store.getJob(obligation.subject_id);
      if (!current || jobKind(current) !== obligation.kind || generationFor(current) !== obligation.generation
          || (obligation.kind === "job_review" ? this.reviewer(current) : current.assigned_to) !== member) {
        throw collaborationError("stale_job_obligation");
      }
      if (verb === "request_rework") {
        if (current.rework_count >= current.max_rework) throw collaborationError("job_rework_limit");
        return { job: this.store._reworkJob(emit, current.id, { reason: this.text(input.body, "reason_required"), brief_path: input.brief_path }) };
      }
      const outcome = this.applyCompletion(emit, current, options, completion);
      this.protocol.appendSnapshot(obligation.thread_id, `${member} (${verb}) ${options.summary}`);
      return outcome;
    });
    if (options && result.job) this.afterCompletion(result, completion);
    this.syncJobs();
    return { ...result, ...this.pending(member, this.ledger.active(member)?.thread_id) };
  }
}
