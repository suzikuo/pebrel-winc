// Durable, idempotent routing for completion and escalation notices.
// One logical notice owns one deterministic message id. The primary target and
// the human fallback share that key, so replay, restart or a target returning
// online can never produce a second notice for the same completion round or
// obligation generation.

import crypto from "node:crypto";

export const TERMINAL_RUN_STATES = new Set(["done", "failed", "cancelled", "archived"]);

export const NOTICE_ROUTE_SCHEMA = `
CREATE TABLE IF NOT EXISTS notice_routes (
  dedupe_key TEXT PRIMARY KEY,
  source TEXT NOT NULL,
  verify_json TEXT NOT NULL DEFAULT '{}',
  target_id TEXT NOT NULL,
  primary_json TEXT NOT NULL,
  fallback_json TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'pending',
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_notice_routes_state ON notice_routes(state, created_at);
`;

function noticeError(code, status = 400, extra = {}) {
  return Object.assign(new Error(code), { code, status }, extra);
}

export function noticeMessageId(dedupeKey) {
  return `msg_notice_${crypto.createHash("sha256").update(String(dedupeKey)).digest("hex").slice(0, 24)}`;
}

export function ensureNoticeSchema(db) {
  const runCols = new Set(db.prepare("PRAGMA table_info(runs)").all().map((column) => column.name));
  if (!runCols.has("distilled_at")) db.exec("ALTER TABLE runs ADD COLUMN distilled_at TEXT");
  if (!runCols.has("completion_round")) {
    db.exec("ALTER TABLE runs ADD COLUMN completion_round INTEGER NOT NULL DEFAULT 0");
  }
  db.exec(NOTICE_ROUTE_SCHEMA);
  const ts = new Date().toISOString();
  for (const name of ["notices", "delivery_relay"]) {
    db.prepare(`INSERT OR IGNORE INTO notice_cursors (name, seq, updated_at)
      VALUES (?, (SELECT COALESCE(MAX(seq), 0) FROM events), ?)`).run(name, ts);
  }
}

function defaultDeliverability(store, memberId) {
  const member = store.getMember(memberId);
  if (!member) return "offline";
  const busy = member.state === "running" || Boolean(member.current_job_id);
  if (member.pane_id != null || store.headless?.has(memberId)) return busy ? "busy" : "online";
  return "offline";
}

function probeTarget(store, probe, targetId) {
  let state = "unknown";
  try {
    state = typeof probe === "function" ? probe(targetId) : defaultDeliverability(store, targetId);
  } catch {
    state = "unknown";
  }
  return ["online", "busy", "offline", "unknown"].includes(state) ? state : "unknown";
}

export function verifyNoticeRoute(store, source, verify = {}) {
  if (source === "run.distilled") {
    const run = store.getRun(verify.run_id);
    return Boolean(run && TERMINAL_RUN_STATES.has(String(run.state || "")) && run.distilled_at
      && Number(run.completion_round || 0) === Number(verify.completion_round || 0));
  }
  if (source === "obligation.escalated") {
    const row = store.db.prepare("SELECT * FROM obligations WHERE id = ?").get(String(verify.obligation_id || ""));
    return Boolean(row && row.state === "escalated"
      && String(row.generation) === String(verify.generation));
  }
  if (source === "protocol.escalated") {
    const row = store.db.prepare("SELECT * FROM thread_protocols WHERE thread_id = ?").get(String(verify.thread_id || ""));
    return Boolean(row && row.paused === 1 && String(row.state) === String(verify.state)
      && Number(row.revision) === Number(verify.revision));
  }
  return true;
}

function insertNoticeMessage(store, emit, dedupeKey, spec, now) {
  const msgId = noticeMessageId(dedupeKey);
  const existing = store.getMessage(msgId);
  if (existing) return { message: existing, sent: false };
  const message = store._insertMessage(emit, {
    msgId,
    thread_id: spec.thread_id || "general",
    from_id: spec.from_id,
    to_id: spec.to_id,
    kind: spec.kind || "alert",
    body: String(spec.body || ""),
    attachments: [],
    reply_to: null,
    ts: now,
    actionable: spec.actionable === false ? 0 : 1,
  });
  return { message, sent: true };
}

function routeRow(store, row) {
  return {
    dedupe_key: row.dedupe_key,
    source: row.source,
    verify: JSON.parse(row.verify_json || "{}"),
    target_id: row.target_id,
    primary: JSON.parse(row.primary_json || "{}"),
    fallback: JSON.parse(row.fallback_json || "{}"),
  };
}

function saveRouteState(store, key, state, now) {
  store.db.prepare("UPDATE notice_routes SET state = ?, updated_at = ? WHERE dedupe_key = ?").run(state, now, key);
}

function resolveRouteInTx(store, emit, route, probe, now) {
  const msgId = noticeMessageId(route.dedupe_key);
  const existing = store.getMessage(msgId);
  if (existing) {
    saveRouteState(store, route.dedupe_key, "sent", now);
    return { status: "sent", message: existing, route: "existing" };
  }
  if (!verifyNoticeRoute(store, route.source, route.verify)) {
    saveRouteState(store, route.dedupe_key, "stale", now);
    return { status: "stale" };
  }
  const state = probeTarget(store, probe, route.target_id);
  if (state === "unknown") return { status: "pending" };
  const chosen = state === "offline" ? route.fallback : route.primary;
  const inserted = insertNoticeMessage(store, emit, route.dedupe_key, chosen, now);
  saveRouteState(store, route.dedupe_key, "sent", now);
  return { status: "sent", route: state === "offline" ? "human" : "target", ...inserted };
}

export function routeNotice(store, emit, input) {
  const key = String(input?.dedupe_key || "").trim();
  if (!key) throw noticeError("notice_key_required");
  const source = String(input.source || "notice");
  const now = input.now || new Date().toISOString();
  const probe = input.probe;
  const run = (emitFn) => {
    const existing = store.getMessage(noticeMessageId(key));
    if (existing) return { status: "sent", message: existing, route: "existing" };
    const pending = store.db.prepare("SELECT * FROM notice_routes WHERE dedupe_key = ?").get(key);
    if (pending) return resolveRouteInTx(store, emitFn, routeRow(store, pending), probe, now);
    if (!verifyNoticeRoute(store, source, input.verify || {})) return { status: "stale" };
    const state = probeTarget(store, probe, input.target_id);
    if (state === "unknown") {
      store.db.prepare(`INSERT INTO notice_routes
        (dedupe_key, source, verify_json, target_id, primary_json, fallback_json, state, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, 'pending', ?, ?)`)
        .run(key, source, JSON.stringify(input.verify || {}), String(input.target_id),
          JSON.stringify(input.primary || {}), JSON.stringify(input.fallback || {}), now, now);
      return { status: "pending" };
    }
    const chosen = state === "offline" ? input.fallback : input.primary;
    const inserted = insertNoticeMessage(store, emitFn, key, chosen || {}, now);
    return { status: "sent", route: state === "offline" ? "human" : "target", ...inserted };
  };
  return emit ? run(emit) : store.withTx(run).result;
}

export function resolvePendingNotices(store, probe, { limit = 100 } = {}) {
  const rows = store.db.prepare(
    "SELECT * FROM notice_routes WHERE state = 'pending' ORDER BY created_at ASC, dedupe_key ASC LIMIT ?",
  ).all(limit);
  let resolved = 0;
  for (const row of rows) {
    const now = new Date().toISOString();
    try {
      const out = store.withTx((emit) => resolveRouteInTx(store, emit, routeRow(store, row), probe, now)).result;
      if (out.status !== "pending") resolved += 1;
    } catch {
      // A failed durable write stays pending and retries on the next sweep.
    }
  }
  return { checked: rows.length, resolved };
}

export function runDistilledNoticeInput(run, target) {
  const round = Number(run.completion_round || 0);
  const title = run.title || run.id;
  return {
    dedupe_key: `run-relay:${run.id}:${round}`,
    source: "run.distilled",
    verify: { run_id: run.id, completion_round: round },
    target_id: target,
    primary: {
      thread_id: `run:${run.id}`,
      from_id: "scheduler",
      to_id: target,
      kind: "alert",
      body: `[Run 完结接力] Run ${run.id}「${title}」状态 ${run.state}，第 ${round} 轮完结已蒸馏。请协调后续收尾与交付。`,
    },
    fallback: {
      thread_id: "general",
      from_id: "scheduler",
      to_id: "human",
      kind: "alert",
      body: `[Run 完结提醒] Run ${run.id}「${title}」状态 ${run.state}，第 ${round} 轮完结已蒸馏；协调者 ${target} 当前离线，请人工查看并协调后续收尾。`,
    },
  };
}

export function escalationNoticeInput(row, target, body) {
  const obligation = row.id && row.generation != null;
  const key = obligation
    ? `obligation-escalated:${row.id}:${row.generation}`
    : `protocol-escalated:${row.thread_id}:${row.revision}:${row.state || ""}`;
  const verify = obligation
    ? { obligation_id: row.id, generation: row.generation }
    : { thread_id: row.thread_id, revision: row.revision, state: row.state };
  return {
    dedupe_key: key,
    source: obligation ? "obligation.escalated" : "protocol.escalated",
    verify,
    target_id: target,
    primary: {
      thread_id: row.thread_id,
      from_id: "scheduler:obligations",
      to_id: target,
      kind: "alert",
      body,
    },
    fallback: {
      thread_id: "general",
      from_id: "scheduler:obligations",
      to_id: "human",
      kind: "alert",
      body: `[升级提醒] ${body} 升级目标 ${target} 当前离线，已转人工关注。`,
    },
  };
}

// Replay committed `run.distilled` events through their own durable cursor.
// The cursor is seeded at the latest seq on first enable, so historical events
// from before this feature existed never replay into new notices.
export function createRelayNoticePump(store, { route, probe, cursorName = "delivery_relay" }) {
  let seq = store.getNoticeCursor(cursorName) ?? store.latestSeq();
  let pumping = false;
  const handle = (ev) => {
    if (ev?.kind !== "run.distilled") return;
    const run = store.getRun(ev.entity_id);
    if (!run || !TERMINAL_RUN_STATES.has(String(run.state || "")) || !run.distilled_at) return;
    if (ev.payload?.completion_round == null) return;
    const payloadRound = Number(ev.payload.completion_round);
    const round = Number(run.completion_round || 0);
    if (!Number.isFinite(payloadRound) || payloadRound !== round) return;
    const target = route("escalation");
    const curator = route("curation");
    if (!target || !store.getMember(target)) return;
    if (curator && curator === target) return;
    const input = runDistilledNoticeInput(run, target);
    routeNotice(store, null, { ...input, probe });
  };
  const pump = () => {
    if (pumping) return;
    pumping = true;
    try {
      for (;;) {
        const events = store.listEventsSince(seq, 200);
        if (!events.length) break;
        for (const ev of events) {
          handle(ev);
          seq = ev.seq;
          store.setNoticeCursor(seq, cursorName);
        }
      }
    } finally {
      pumping = false;
    }
  };
  return { pump, handle };
}

// Real-time deliverability probe shared by escalation fallback and run relays.
// A missing live pane is only "offline" after a complete scan (or an explicit
// offline member with no pane binding); incomplete observations stay unknown so
// the caller waits for one more detection before falling back to the human.
export function classifyMemberDeliverability(store, memberId, { member, pane, active, paneScanSettled }) {
  if (!member) return "offline";
  if (pane) {
    if (pane.ambiguous) return "unknown";
    const state = String(pane.task_state || "").toLowerCase();
    if (pane.exited === true || state === "exited") return "offline";
    const busy = Boolean(active || member.current_job_id) || ["running", "attention", "waiting-input"].includes(state)
      || member.state === "running";
    return busy ? "busy" : "online";
  }
  const headless = Boolean(store.headless?.has(memberId));
  if (member.state === "offline" && paneScanSettled) return "offline";
  if (member.pane_id == null && !headless) return paneScanSettled ? "offline" : "unknown";
  return "unknown";
}

// Daemon-side adapter: holds the mutable pane-scan settled state and reads the
// latest pane map lazily so startup wiring can run before the first scan.
export function createLiveDeliverability({ store, activeTurn, paneMap, settled = false }) {
  let settledNow = Boolean(settled);
  const probe = (memberId) => {
    const member = store.getMember(memberId);
    const key = member ? member.pane_id ?? (store.headless?.has(memberId) ? memberId : null) : null;
    return classifyMemberDeliverability(store, memberId, {
      member,
      pane: key == null ? null : paneMap().get(key),
      active: Boolean(activeTurn(memberId)),
      paneScanSettled: settledNow,
    });
  };
  probe.setSettled = (value) => { settledNow = Boolean(value); };
  return probe;
}
