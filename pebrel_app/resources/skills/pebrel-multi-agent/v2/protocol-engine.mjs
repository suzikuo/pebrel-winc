import { readFileSync } from "node:fs";
import { collaborationError } from "./turn-ledger.mjs";

const MODES = new Set(["sticky", "snapshot", "clean"]);
const REVIEW_VERBS = { approve_delivery: "approve_review", request_changes: "request_rework" };
const TEMPLATES = ["pipeline", "review-pair", "brainstorm", "pair-chat"];
const stateName = (value) => typeof value === "string" && /^[a-z][a-z0-9_-]*$/.test(value);

export const PROTOCOL_SCHEMA = `
CREATE TABLE IF NOT EXISTS thread_protocols (
  thread_id TEXT PRIMARY KEY REFERENCES threads(id) ON DELETE CASCADE,
  definition_json TEXT NOT NULL,
  participants_json TEXT NOT NULL,
  moderator TEXT,
  state TEXT NOT NULL,
  revision INTEGER NOT NULL DEFAULT 1,
  entered_at INTEGER NOT NULL,
  visits_json TEXT NOT NULL,
  paused INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS working_snapshots (
  thread_id TEXT PRIMARY KEY REFERENCES threads(id) ON DELETE CASCADE,
  content TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS protocol_actions (
  thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
  revision INTEGER NOT NULL,
  member_id TEXT NOT NULL,
  action TEXT NOT NULL,
  artifact TEXT NOT NULL,
  PRIMARY KEY(thread_id, revision, member_id)
);
`;

export function validateProtocol(definition) {
  const { id, context_mode, initial, terminals, states } = definition ?? {};
  if (!stateName(id) || !MODES.has(context_mode) || !states || typeof states !== "object" || Array.isArray(states)
      || !Object.hasOwn(states, initial) || !Array.isArray(terminals) || !terminals.length
      || terminals.some((name) => !stateName(name) || Object.hasOwn(states, name))) {
    throw collaborationError("invalid_protocol", 400);
  }
  const validTarget = (target) => stateName(target) && (Object.hasOwn(states, target) || terminals.includes(target));
  for (const [name, state] of Object.entries(states)) {
    const { owner, quorum = "any:1", executor, transitions, allowed_actions, max_rounds, timeout_ms } = state ?? {};
    if (!stateName(name) || !transitions || typeof transitions !== "object" || Array.isArray(transitions)
        || (executor === "task_pool_dag" ? quorum !== "dag_drained" || !transitions.dag_drained || owner !== undefined
          : executor !== undefined || !/^(?:role:[\w-]+|moderator|parallel:participants)$/.test(owner ?? "")
            || !["all", "any:1", "majority"].includes(quorum) || !Array.isArray(allowed_actions)
            || allowed_actions.some((action) => !stateName(action)))
        || Object.keys(transitions).length === 0
        || Object.entries(transitions).some(([action, target]) => !stateName(action) || !validTarget(target)
          || (!executor && !allowed_actions.includes(action)))
        || [max_rounds, timeout_ms].some((limit) => limit !== undefined && (!Number.isSafeInteger(limit) || limit < 1))) {
      throw collaborationError("invalid_protocol_state", 400);
    }
    for (const outcome of [state.on_timeout, state.on_max_rounds]) {
      if (outcome != null && !validTarget(outcome.state) && typeof outcome.escalate_to !== "string") {
        throw collaborationError("invalid_protocol_outcome", 400);
      }
    }
  }
  return definition;
}

const templates = new Map(TEMPLATES.map((name) => [name, validateProtocol(
  JSON.parse(readFileSync(new URL(`./protocols/${name}.json`, import.meta.url), "utf8")),
)]));

function owners(row, state) {
  if (!state?.owner) return [];
  const participants = JSON.parse(row.participants_json);
  if (state.owner === "moderator") return row.moderator ? [row.moderator] : [];
  return Object.entries(participants).filter(([, role]) => state.owner === "parallel:participants" || state.owner === `role:${role}`)
    .map(([id]) => id);
}

function actionVerb(action) {
  return Object.hasOwn(REVIEW_VERBS, action) ? REVIEW_VERBS[action] : "submit_turn_artifact";
}

export class ProtocolEngine {
  constructor(store, ledger) {
    this.store = store;
    this.db = store.db;
    this.ledger = ledger;
  }

  get(threadId) {
    return this.db.prepare("SELECT * FROM thread_protocols WHERE thread_id = ?").get(threadId ?? "");
  }

  create(input, actor) {
    const definition = typeof input.protocol === "string" ? templates.get(input.protocol) : validateProtocol(input.protocol);
    if (!definition) throw collaborationError("protocol_not_found", 404);
    const participants = this.participants(input.participants, input.moderator, definition);
    const runId = input.run_id || null;
    if ((runId && !this.store.getRun(runId)) || (!runId && Object.values(definition.states).some((state) => state.executor))) {
      throw collaborationError("protocol_run_required", 400);
    }
    return this.store.withTx((emit) => {
      const thread = this.store._ensureThread(emit, { id: input.id, title: input.title, kind: "protocol", run_id: runId, created_by: actor });
      if (thread.kind !== "protocol" || thread.run_id !== runId || this.get(thread.id)) throw collaborationError("protocol_thread_exists");
      if (runId && this.forRun(runId)) throw collaborationError("run_already_has_protocol");
      this.db.prepare(`INSERT INTO thread_protocols
        (thread_id, definition_json, participants_json, moderator, state, entered_at, visits_json) VALUES (?, ?, ?, ?, ?, ?, '{}')`)
        .run(thread.id, JSON.stringify(definition), JSON.stringify(participants), input.moderator ?? null, definition.initial, this.ledger.now());
      return this.enter(emit, this.get(thread.id), definition.initial);
    }).result;
  }

  participants(participants, moderator, definition, requireOwners = true) {
    if (!participants || typeof participants !== "object" || Array.isArray(participants)) throw collaborationError("invalid_participants", 400);
    for (const [member, role] of Object.entries(participants)) {
      if (typeof role !== "string" || !/^[\w-]+$/.test(role) || !this.store.getMember(member)) throw collaborationError("invalid_participant", 400);
    }
    if (moderator != null && !Object.hasOwn(participants, moderator)) throw collaborationError("invalid_moderator", 400);
    const preview = { participants_json: JSON.stringify(participants), moderator };
    if (requireOwners && Object.values(definition.states).some((state) => state.owner && !owners(preview, state).length)) {
      throw collaborationError("protocol_owner_missing", 400);
    }
    return participants;
  }

  forRun(runId) {
    return this.db.prepare(`SELECT protocol.* FROM thread_protocols AS protocol JOIN threads ON threads.id = protocol.thread_id
      WHERE threads.run_id = ?`).get(runId);
  }

  openObligations(threadId) {
    return this.db.prepare(`SELECT id, member_id, state, actions_json, generation FROM obligations
      WHERE kind = 'protocol' AND thread_id = ? AND state IN ('open','escalated') ORDER BY created_at`).all(threadId)
      .map((row) => ({ id: row.id, member_id: row.member_id, state: row.state, actions: JSON.parse(row.actions_json),
        generation: row.generation }));
  }

  describe(row) {
    const definition = JSON.parse(row.definition_json);
    const participants = JSON.parse(row.participants_json);
    const visits = JSON.parse(row.visits_json || "{}");
    const thread = this.store.getThread(row.thread_id);
    const state = Object.hasOwn(definition.states, row.state) ? definition.states[row.state] : null;
    const ownersByState = {};
    for (const [name, candidate] of Object.entries(definition.states)) ownersByState[name] = owners(row, candidate);
    const current = state
      ? { owner: state.owner ?? null, executor: state.executor ?? null, quorum: state.quorum ?? "any:1",
        owners: owners(row, state), allowed_actions: state.allowed_actions ?? [], transitions: state.transitions,
        max_rounds: state.max_rounds ?? null, timeout_ms: state.timeout_ms ?? null, visits: visits[row.state] ?? 0 }
      : { terminal: true, owners: [], allowed_actions: [], transitions: {} };
    return { thread_id: row.thread_id, state: row.state, revision: row.revision, paused: Boolean(row.paused),
      protocol: definition.id, participants, moderator: row.moderator, run_id: thread?.run_id ?? null,
      title: thread?.title ?? null, context_mode: definition.context_mode, entered_at: row.entered_at,
      initial: definition.initial, terminals: definition.terminals, states: definition.states,
      visits, owners_by_state: ownersByState, current, obligations: this.openObligations(row.thread_id) };
  }

  list() {
    return this.db.prepare("SELECT * FROM thread_protocols ORDER BY entered_at DESC").all().map((row) => this.describe(row));
  }

  enter(emit, row, next, override = false) {
    const definition = JSON.parse(row.definition_json);
    if (!Object.hasOwn(definition.states, next) && !definition.terminals.includes(next)) throw collaborationError("invalid_protocol_target", 400);
    const visits = JSON.parse(row.visits_json);
    const state = Object.hasOwn(definition.states, next) ? definition.states[next] : null;
    const visitCount = Object.hasOwn(visits, next) ? visits[next] : 0;
    if (!override && state?.max_rounds && visitCount >= state.max_rounds) {
      return this.outcome(emit, row, state.on_max_rounds, "max_rounds");
    }
    this.db.prepare("UPDATE obligations SET state = 'cancelled' WHERE kind = 'protocol' AND thread_id = ? AND state IN ('open','escalated')")
      .run(row.thread_id);
    visits[next] = visitCount + 1;
    this.db.prepare(`UPDATE thread_protocols SET state = ?, revision = revision + 1, entered_at = ?, visits_json = ?, paused = 0
      WHERE thread_id = ? AND revision = ?`).run(next, this.ledger.now(), JSON.stringify(visits), row.thread_id, row.revision);
    const current = this.get(row.thread_id);
    for (const member of owners(current, state)) {
      this.ledger.open(emit, { thread_id: row.thread_id, member_id: member, kind: "protocol", subject_id: row.thread_id,
        generation: String(current.revision), actions: [...new Set(state.allowed_actions.map(actionVerb))],
        escalation_target: definition.escalation_target });
    }
    const result = this.describe(current);
    emit("protocol.entered", "thread", row.thread_id, result);
    return result;
  }

  outcome(emit, row, outcome, reason) {
    if (outcome?.state) return this.enter(emit, row, outcome.state, true);
    this.db.prepare("UPDATE thread_protocols SET paused = 1 WHERE thread_id = ?").run(row.thread_id);
    this.db.prepare("UPDATE obligations SET state = 'cancelled' WHERE kind = 'protocol' AND thread_id = ? AND state = 'open'").run(row.thread_id);
    this.ledger.notifyEscalation(emit, { ...row, escalation_target: outcome?.escalate_to ?? JSON.parse(row.definition_json).escalation_target },
      `Protocol thread ${row.thread_id} paused in ${row.state} (${reason}).`);
    emit("protocol.paused", "thread", row.thread_id, { reason, state: row.state });
    return this.describe(this.get(row.thread_id));
  }

  act(emit, obligation, verb, { action, body }) {
    const row = this.get(obligation.thread_id);
    if (!row || row.paused || String(row.revision) !== obligation.generation) throw collaborationError("stale_protocol_revision");
    const state = JSON.parse(row.definition_json).states[row.state];
    const allowed = state.allowed_actions.filter((candidate) => actionVerb(candidate) === verb);
    const selected = action ?? (allowed.length === 1 ? allowed[0] : null);
    if (!allowed.includes(selected)) throw collaborationError("protocol_action_required", 400);
    this.db.prepare("INSERT INTO protocol_actions VALUES (?, ?, ?, ?, ?)")
      .run(row.thread_id, row.revision, obligation.member_id, selected, body);
    this.appendSnapshot(row.thread_id, `${obligation.member_id} (${selected}) ${body}`);
    const target = Object.hasOwn(state.transitions, selected) ? state.transitions[selected] : null;
    emit("protocol.contribution", "thread", row.thread_id, { revision: row.revision, member_id: obligation.member_id, action: selected, body });
    if (!target) {
      // Side actions may provide a comment without consuming the user's vote.
      this.db.prepare("DELETE FROM protocol_actions WHERE thread_id = ? AND revision = ? AND member_id = ?")
        .run(row.thread_id, row.revision, obligation.member_id);
      return { ...this.describe(row), keep_open: true };
    }
    const threshold = state.quorum === "all" ? owners(row, state).length
      : state.quorum === "majority" ? Math.floor(owners(row, state).length / 2) + 1 : 1;
    const votes = this.db.prepare("SELECT COUNT(*) AS count FROM protocol_actions WHERE thread_id = ? AND revision = ? AND action = ?")
      .get(row.thread_id, row.revision, selected).count;
    return votes >= threshold ? this.enter(emit, row, target) : this.describe(row);
  }

  tick() {
    const candidates = this.db.prepare("SELECT * FROM thread_protocols WHERE paused = 0").all().filter((row) => {
      const state = JSON.parse(row.definition_json).states[row.state];
      return state?.executor || (state?.timeout_ms && row.entered_at + state.timeout_ms <= this.ledger.now());
    });
    if (!candidates.length) return;
    this.store.withTx((emit) => {
      for (const candidate of candidates) {
        const row = this.get(candidate.thread_id);
        if (!row || row.revision !== candidate.revision || row.paused) continue;
        const state = JSON.parse(row.definition_json).states[row.state];
        if (state.executor === "task_pool_dag") {
          const jobs = this.store.listJobs(this.store.getThread(row.thread_id).run_id);
          if (jobs.length && jobs.every((job) => ["done", "failed", "cancelled"].includes(job.state))) {
            this.enter(emit, row, state.transitions.dag_drained);
            continue;
          }
        }
        if (state.timeout_ms && row.entered_at + state.timeout_ms <= this.ledger.now() &&
            !this.db.prepare("SELECT 1 FROM quota_protocol_clock WHERE thread_id = ? AND revision = ?").get(row.thread_id, row.revision)) {
          this.outcome(emit, row, state.on_timeout, "timeout");
        }
      }
    });
  }

  canDispatch(runId) {
    const row = this.forRun(runId);
    return !row || (!row.paused && JSON.parse(row.definition_json).states[row.state]?.executor === "task_pool_dag");
  }

  override(threadId, { state, participants, moderator, revision }) {
    return this.store.withTx((emit) => {
      let row = this.get(threadId);
      // Older team chats have no protocol row. Attach the same revisioned roster
      // on first edit, without starting a workflow or assigning obligations.
      if (!row && revision === 0 && threadId !== 'general' && !threadId.startsWith('run:')) {
        const thread = this.store.getThread(threadId);
        if (thread && !thread.run_id && ['team', 'chat', 'discussion'].includes(thread.kind)) {
          const definition = { id: 'chat', context_mode: 'sticky', initial: 'active', states: { active: {} }, terminals: ['aborted'] };
          this.db.prepare(`INSERT INTO thread_protocols (thread_id, definition_json, participants_json, state, revision, entered_at, visits_json)
            VALUES (?, ?, '{}', 'active', 0, ?, '{}')`).run(threadId, JSON.stringify(definition), this.ledger.now());
          row = this.get(threadId);
        }
      }
      if (!row) throw collaborationError("protocol_thread_not_found", 404);
      if (row.revision !== revision) throw collaborationError("stale_protocol_revision");
      if (participants !== undefined || moderator !== undefined) {
        const chosen = moderator === undefined ? row.moderator : moderator;
        const roster = this.participants(participants ?? JSON.parse(row.participants_json), chosen, JSON.parse(row.definition_json), false);
        this.db.prepare(`UPDATE threads SET pinned_target_id = NULL WHERE id = ?
          AND pinned_target_id NOT IN (SELECT key FROM json_each(?))`).run(threadId, JSON.stringify(roster));
        this.db.prepare("UPDATE thread_protocols SET participants_json = ?, moderator = ? WHERE thread_id = ?")
          .run(JSON.stringify(roster), chosen, threadId);
      }
      if (participants !== undefined || state === 'aborted') {
        // Only prune the original recipients. Joining never subscribes to past broadcasts.
        this.db.prepare(`UPDATE messages SET receipts_json = (
          SELECT json_group_object(key, value) FROM json_each(messages.receipts_json)
          WHERE value <> 'queued' OR key IN (SELECT key FROM json_each(?)))
          WHERE thread_id = ? AND receipts_json IS NOT NULL`)
          .run(JSON.stringify(state === 'aborted' ? {} : participants), threadId);
      }
      emit("protocol.overridden", "thread", threadId, { from: row.state, to: state ?? row.state });
      return this.enter(emit, this.get(threadId), state ?? row.state, true);
    }).result;
  }

  context(threadId) {
    const row = this.get(threadId);
    const mode = row ? JSON.parse(row.definition_json).context_mode : "sticky";
    const snapshot = this.db.prepare("SELECT content FROM working_snapshots WHERE thread_id = ?").get(threadId)?.content;
    return { mode, snapshot: mode === "clean" ? "" : snapshot ?? "" };
  }

  appendSnapshot(threadId, entry) {
    const { mode, snapshot } = this.context(threadId);
    if (mode === "clean") return;
    const lines = `${snapshot}\n${entry}`.split(/\r?\n/).map((line) => line.trim().slice(0, 300)).filter(Boolean);
    this.db.prepare(`INSERT INTO working_snapshots VALUES (?, ?) ON CONFLICT(thread_id) DO UPDATE SET content = excluded.content`)
      .run(threadId, lines.slice(-30).join("\n"));
  }
}
