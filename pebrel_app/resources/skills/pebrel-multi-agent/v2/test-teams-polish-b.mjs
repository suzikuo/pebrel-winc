import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { OrchStore } from "./db.mjs";
import { loadApproverConfig, resolveApproverModel, writeApproverModelFile } from "./approver.mjs";
import { applyLaunchedAgent, applyPendingAgent, commitPendingAgentIfMatches, normalizeRosterPendingAgents, pendingAgentOf, stageNextStartAgentOnTeam } from "./member-agent-pending.mjs";
import { resolveTeamRole } from "./team.mjs";
import { messageDeliverableToRunning, deliverRunning } from "./delivery.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";
import { startAgentRuntimeHost } from "./agent-runtime-host.mjs";
import { ProjectAgentSessions } from "./project-agent-sessions.mjs";

const orchFixture = useOrchTestFixture();

function storeFixture(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-b-"));
  const dbPath = path.join(dir, "state.sqlite");
  const store = new OrchStore(dbPath);
  store.upsertMember({ id: "lead", role: "CEO", cli: "pi", is_coordinator: true });
  store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  store.upsertMember({ id: "qa", role: "qa", cli: "pi" });
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return { dir, dbPath, store };
}

const direct = (to_id, body, extra = {}) => ({ thread_id: "general", from_id: "human", to_id, body, ...extra });
const broadcast = (body, recipients, extra = {}) => [{ thread_id: "general", from_id: "human", to_id: "all", body, ...extra }, null, recipients];

async function daemonFixture(t, { seed = null, env = process.env } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-daemon-"));
  const bus = path.join(root, ".agent-bus");
  fs.mkdirSync(path.join(bus, "v2"), { recursive: true });
  const panes = new Map();
  const sends = [];
  if (seed) await seed({ root, bus });
  const daemon = await orchFixture.standalone({
    projectRoot: root,
    busDir: bus,
    enablePebrel: true,
    keepaliveEnabled: false,
    env,
    pebrelListFn: () => ({ ok: true, result: { panes: [...panes.values()] } }),
    pebrelSendFn: (paneId, _windowId, text) => { sends.push({ paneId, text }); return { ok: true }; },
    pebrelReadFn: () => ({ ok: true }),
    pebrelWaitFn: () => ({ ok: true }),
  });
  const request = async (route, body, method = body === undefined ? "GET" : "POST", headers = {}) => {
    const res = await fetch(`${daemon.meta.url}${route}`, {
      method,
      headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json", ...headers },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    return { status: res.status, data: await res.json() };
  };
  t.after(async () => {
    await daemon.stop().catch(() => {});
    fs.rmSync(root, { recursive: true, force: true });
  });
  return { root, bus, daemon, panes, sends, request };
}

test("B1 store gate holds only never-attempted ordinary chats per recipient and keeps other lifecycles", (t) => {
  const { store } = storeFixture(t);
  const directMsg = store.sendMessage(direct("dev", "old direct"));
  const replyMsg = store.sendMessage({ thread_id: "general", from_id: "human", to_id: "dev", kind: "reply", body: "old reply" });
  const steerMsg = store.sendMessage({ thread_id: "general", from_id: "human", to_id: "dev", kind: "steer", body: "old steer" });
  const cast = store.sendMessage(...broadcast("old broadcast", ["dev", "qa"]));
  const systemMsg = store.sendMessage({ thread_id: "general", from_id: "system", to_id: "dev", kind: "chat", body: "notice", actionable: true });
  const askMsg = store.sendMessage({ thread_id: "general", from_id: "human", to_id: "dev", kind: "ask", body: "question?" });
  const delivered = store.sendMessage(direct("dev", "already delivered"));
  store.markMessageDelivered(delivered.id);
  const attempted = store.sendMessage(direct("dev", "attempted"));
  store.db.prepare("INSERT INTO delivery_wakes (kind, item_id, member_id, generation, attempts, next_at) VALUES ('message', ?, 'dev', ?, 1, ?)")
    .run(attempted.id, attempted.created_at, Date.now() + 60000);
  const turnBound = store.sendMessage(direct("qa", "already in a turn"));
  store.db.prepare("INSERT INTO turns (thread_id, member_id, pane_id, session_id, start_seq, started_at) VALUES ('general', 'qa', NULL, 's1', 0, ?)")
    .run(Date.now());
  const epoch = store.db.prepare("SELECT MAX(turn_epoch) AS e FROM turns").get().e;
  store.db.prepare("INSERT INTO turn_wake_messages (turn_epoch, message_id) VALUES (?, ?)").run(epoch, turnBound.id);
  const jointMsg = store.sendMessage(direct("dev", "joint review"));
  const now = new Date().toISOString();
  store.db.prepare(`INSERT INTO joint_reviews (message_id, thread_id, owner_id, reviewers_json, state, approvals_json, dissent_json, revision, created_at, updated_at)
    VALUES (?, 'general', 'dev', '["qa"]', 'awaiting_review', '{}', '[]', 1, ?, ?)`).run(jointMsg.id, now, now);

  const gate = store.applyStartupDeliveryGate({});
  assert.equal(gate.created, true);
  assert.equal(gate.reason, "cold_start");
  assert.equal(gate.cutpoint_rowid, store.db.prepare("SELECT MAX(rowid) AS m FROM messages").get().m);
  for (const msg of [directMsg, replyMsg, steerMsg]) assert.equal(store.getMessage(msg.id).status, "held");
  const castAfter = store.getMessage(cast.id);
  assert.equal(JSON.parse(castAfter.receipts_json).dev, "held");
  assert.equal(JSON.parse(castAfter.receipts_json).qa, "held");
  assert.equal(store.getMessage(systemMsg.id).status, "queued");
  assert.equal(store.getMessage(askMsg.id).status, "queued");
  assert.equal(store.getMessage(delivered.id).status, "delivered");
  assert.equal(store.getMessage(attempted.id).status, "queued");
  assert.equal(store.getMessage(turnBound.id).status, "queued");
  assert.equal(store.getMessage(jointMsg.id).status, "queued");
  assert.equal(store.heldCount("dev"), 4, "3 direct/reply/steer + 1 broadcast receipt; joint excluded");
  assert.equal(store.heldCount("qa"), 1);
  assert.equal(store.heldBatchVersion("dev"), 1);
  assert.deepEqual(store.heldSummary(), { total: 5, members: [
    { member_id: "dev", held_total: 4, batch_version: 1 },
    { member_id: "qa", held_total: 1, batch_version: 1 },
  ] });
  assert.ok(store.listEventsSince(0, 100).some((ev) => ev.kind === "pending.held" && ev.payload.member_id === "dev"));
  const due = store.db.prepare("SELECT item_id, member_id FROM delivery_work").all();
  assert.ok(!due.some((item) => item.item_id === directMsg.id && item.member_id === "dev"));
  assert.ok(!store.listInbox("dev", { statuses: ["queued", "delivered"], limit: 50 }).some((m) => m.id === directMsg.id));

  // Read-only projection: source thread, sender, summary, statuses, obligations, current turn, batch.
  store.db.prepare(`INSERT INTO obligations (id, thread_id, member_id, kind, subject_id, generation, actions_json, escalation_target, state, failed_turns, created_at)
    VALUES ('ob1', 'general', 'dev', 'task', 'job-1', 'g1', '["claim"]', NULL, 'open', 0, ?)`).run(Date.now());
  const view = store.pendingMemberView("dev", { statuses: ["held"], limit: 2 });
  assert.equal(view.held_total, 4);
  assert.equal(view.batch_version, 1);
  assert.equal(view.messages.length, 2);
  assert.ok(view.messages.every((m) => m.status === "held" && m.held && m.thread_id === "general" && m.from_id === "human" && m.summary));
  assert.equal(view.page.has_more, true);
  assert.ok(view.page.next_cursor);
  assert.equal(view.obligations.length, 1);
  assert.equal(view.obligations[0].actions[0], "claim");
  assert.equal(view.current_turn, null);
  const page2 = store.pendingMemberView("dev", { statuses: ["held"], limit: 10, cursor: view.page.next_cursor });
  assert.equal(page2.messages.length, 2);
  assert.equal(page2.messages.at(-1).status, "held");
  const onlyHeld = store.pendingMemberView("dev", { statuses: ["held"], limit: 50 });
  assert.ok(onlyHeld.messages.every((m) => m.status === "held"));

  // Stale batch version is rejected.
  assert.throws(() => store.resolveHeldMessages({ memberId: "dev", action: "resume", batchVersion: 99 }), (err) => err.code === "stale_batch_version" && err.status === 409 && err.current_batch_version === 1);

  // Resume the broadcast receipt for dev only, skip the rest by item ids / batch.
  const resumed = store.resolveHeldMessages({ memberId: "dev", action: "resume", batchVersion: 1 });
  assert.equal(resumed.processed, 4);
  assert.equal(resumed.held_total, 0);
  assert.equal(resumed.idempotent, false);
  assert.equal(store.getMessage(directMsg.id).status, "queued");
  assert.equal(JSON.parse(store.getMessage(cast.id).receipts_json).dev, "queued");
  assert.equal(JSON.parse(store.getMessage(cast.id).receipts_json).qa, "held", "other recipient keeps held receipt");
  assert.equal(store.getMessage(replyMsg.id).status, "queued");
  assert.equal(store.getMessage(steerMsg.id).status, "queued");
  // Idempotent repeat with the same batch version.
  const repeat = store.resolveHeldMessages({ memberId: "dev", action: "resume", batchVersion: 1 });
  assert.equal(repeat.processed, 0);
  assert.equal(repeat.idempotent, true);
  // Skip the other recipient; history stays visible and the skip is per recipient.
  const skipped = store.resolveHeldMessages({ memberId: "qa", action: "skip", itemIds: [cast.id] });
  assert.equal(skipped.processed, 1);
  assert.equal(JSON.parse(store.getMessage(cast.id).receipts_json).qa, "skipped");
  assert.ok(store.listThreadMessages("general", 100, "qa").some((m) => m.id === cast.id), "chat history preserved after skip");
  assert.ok(store.listEventsSince(0, 200).some((ev) => ev.kind === "pending.resolved" && ev.payload.member_id === "dev"));
  assert.ok(store.listAudit(20).some((row) => row.action === "pending_messages_resumed" && row.target === "dev"));
  assert.ok(store.listAudit(20).some((row) => row.action === "pending_messages_skipped" && row.target === "qa"));

  // Reconnect/re-run does not re-hold resumed items or bump the batch again.
  store.persistStopCutpoint({ reason: "stop_team" });
  const reconnect = store.applyStartupDeliveryGate({});
  assert.equal(reconnect.total_added, 0);
  assert.equal(store.heldBatchVersion("dev"), 1);
  assert.equal(store.getMessage(directMsg.id).status, "queued");

  // Stop cutpoint: only messages inside the cutpoint are eligible; newer messages stay queued.
  const beforeStop = store.sendMessage(direct("dev", "before stop"));
  const stop = store.persistStopCutpoint({ reason: "stop_team" });
  const afterStop = store.sendMessage(direct("dev", "after stop"));
  const afterStopRowid = store.db.prepare("SELECT rowid AS r FROM messages WHERE id = ?").get(afterStop.id).r;
  assert.ok(afterStopRowid > stop.cutpoint_rowid);
  // Remove the earlier cutpoint row so the startup gate applies the new stop cutpoint.
  store.db.prepare("DELETE FROM delivery_cutpoint WHERE id = 1").run();
  store.db.prepare("INSERT INTO delivery_cutpoint (id, cutpoint_rowid, reason, created_at, updated_at) VALUES (1, ?, 'stop_team', ?, ?)")
    .run(stop.cutpoint_rowid, now, now);
  const stoppedGate = store.applyStartupDeliveryGate({});
  assert.equal(store.getMessage(beforeStop.id).status, "held");
  assert.equal(store.getMessage(afterStop.id).status, "queued");
  assert.equal(stoppedGate.total_added, 1);

  // Recall treats held items as undispatched and clears their hold records.
  store.beginRevocation(afterStop.id, { actor: "human" });
  assert.equal(store.getMessage(afterStop.id).status, "revoked", "queued recall path preserved");
  const heldBeforeRecall = store.heldCount("dev");
  store.beginRevocation(beforeStop.id, { actor: "human" });
  assert.equal(store.getMessage(beforeStop.id).status, "revoked");
  assert.equal(store.heldCount("dev"), heldBeforeRecall - 1);
  // ack-all must not consume held items.
  const heldMsg = store.sendMessage(direct("dev", "keep held"));
  store.persistStopCutpoint({ reason: "stop_team" });
  assert.equal(store.applyStartupDeliveryGate({}).total_added, 1);
  assert.equal(store.getMessage(heldMsg.id).status, "held");
  store.ackAllMessages({ to_id: "dev", actor_id: "human" });
  assert.equal(store.getMessage(heldMsg.id).status, "held");
});

test("B1 running injection excludes held items and accepts resumed ones", async (t) => {
  const { store } = storeFixture(t);
  const msg = store.sendMessage(direct("dev", "runtime injection"));
  store.applyStartupDeliveryGate({});
  const item = { kind: "message", item_id: msg.id, member_id: "dev", thread_id: "general", message_kind: "chat", from_id: "human", generation: msg.created_at, wake_key: msg.id, attempts: 0 };
  assert.equal(messageDeliverableToRunning(store, item), false);
  const calls = [];
  const pane = { task_state: "running", rpc_paused: false, rpc_session: "rpc", agent: { session_id: "s1" } };
  const turn = { member_id: "dev", thread_id: "general", session_id: "s1" };
  const sessions = { command: async (member, action, args) => { calls.push({ member, action, args }); return { ok: true }; } };
  await deliverRunning(store, sessions, pane, turn, [item], Date.now(), new Set(), null, null);
  assert.equal(calls.length, 0, "held item is not injected into a running turn");
  store.resolveHeldMessages({ memberId: "dev", action: "resume", batchVersion: 1 });
  assert.equal(messageDeliverableToRunning(store, item), true);
  await deliverRunning(store, sessions, pane, turn, [item], Date.now(), new Set(), null, null);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].args.method, "steer");
});

test("B3 human clear watermark filters all human views, keeps raw/agent/queue data, and preserves new messages", (t) => {
  const { store, dbPath } = storeFixture(t);
  const m1 = store.sendMessage({ thread_id: "general", from_id: "dev", to_id: "human", body: "one" });
  const m2 = store.sendMessage({ thread_id: "general", from_id: "qa", to_id: "human", body: "two" });
  const reply = store.sendMessage({ thread_id: "general", from_id: "dev", to_id: "human", kind: "reply", body: "reply to one", reply_to: m1.id });
  assert.equal(store.unreadCount("general", "human"), 3);
  const tail = store.db.prepare("SELECT MAX(rowid) AS m FROM messages WHERE thread_id = 'general'").get().m;
  const cleared = store.clearThreadForHuman({ thread_id: "general", tail_rowid: tail });
  assert.equal(cleared.advanced, true);
  assert.equal(cleared.cleared_rowid, tail);
  assert.equal(cleared.cleared_messages, 3);
  assert.equal(cleared.read_cursor_rowid, tail);
  assert.equal(store.listThreadMessages("general", 100, "human").length, 0);
  assert.equal(store.listThreadMessages("general", 100, "dev").length, 3, "agent view keeps history");
  assert.equal(store.listMessagePage({ limit: 20, viewer: "human" }).messages.length, 0);
  assert.equal(store.listMessagePage({ limit: 20, viewer: "dev" }).messages.length, 3);
  assert.equal(store.listRepliesTo(m1.id, "human").length, 0);
  assert.equal(store.listRepliesTo(m1.id, "dev").length, 1);
  assert.equal(store.unreadCount("general", "human"), 0);
  assert.equal(store.unreadCount("general", "dev"), 0);
  const summary = store.listThreads(10, "human").find((row) => row.id === "general");
  assert.equal(summary.last_message_preview, "");
  assert.equal(summary.unread_count, 0);
  assert.equal(summary.first_unread_id, null);
  assert.equal(summary.cleared_rowid, tail);
  const snap = store.snapshot(null, "human");
  assert.equal(snap.recent_messages.filter((m) => m.thread_id === "general").length, 0);
  assert.equal(store.db.prepare("SELECT COUNT(*) AS n FROM messages WHERE thread_id = 'general'").get().n, 3, "raw rows stay");
  assert.ok(store.db.prepare("SELECT 1 FROM delivery_work WHERE item_id = ?").get(m1.id), "queued delivery stays");

  // Message arriving during confirmation (rowid > locked tail) stays visible.
  const fresh = store.sendMessage({ thread_id: "general", from_id: "dev", to_id: "human", body: "new during confirm" });
  const freshRowid = store.db.prepare("SELECT rowid AS r FROM messages WHERE id = ?").get(fresh.id).r;
  assert.ok(freshRowid > tail);
  assert.deepEqual(store.listThreadMessages("general", 100, "human").map((m) => m.id), [fresh.id]);
  assert.deepEqual(store.listThreadMessagesAround("general", tail, 50, "human").map((m) => m.id), [fresh.id]);
  assert.equal(store.unreadCount("general", "human"), 1);
  // Retry with the same/older tail is monotonic and keeps the new message visible.
  const m1Rowid = store.db.prepare("SELECT rowid AS r FROM messages WHERE id = ?").get(m1.id).r;
  const staleTail = store.clearThreadForHuman({ thread_id: "general", tail_rowid: m1Rowid });
  assert.equal(staleTail.advanced, false);
  assert.equal(staleTail.cleared_rowid, tail);
  assert.deepEqual(store.listThreadMessages("general", 100, "human").map((m) => m.id), [fresh.id]);

  // Other threads and viewers are untouched.
  store.ensureThread({ id: "alpha", title: "Alpha", created_by: "human" });
  const alpha = store.sendMessage({ thread_id: "alpha", from_id: "dev", to_id: "human", body: "alpha" });
  assert.deepEqual(store.listThreadMessages("alpha", 100, "human").map((m) => m.id), [alpha.id]);
  assert.deepEqual(store.listThreadMessages("general", 100, "user").map((m) => m.id), [fresh.id], "human-like viewer uses same watermark");
  assert.equal(store.listThreadMessages("general", 100, "qa").length, 4);
  assert.throws(() => store.clearThreadForHuman({ thread_id: "general", tail_rowid: 99999 }), (err) => err.code === "invalid_clear_tail");
  assert.throws(() => store.clearThreadForHuman({ thread_id: "general" }), (err) => err.code === "clear_tail_required");

  // Persisted across reopen/reconnect.
  store.close();
  const reopened = new OrchStore(dbPath);
  try {
    assert.deepEqual(reopened.listThreadMessages("general", 100, "human").map((m) => m.id), [fresh.id]);
    assert.equal(reopened.unreadCount("general", "human"), 1);
  } finally {
    reopened.close();
  }
});

test("B2 approver model single source and lead pending-agent helpers", (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-b2-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const configPath = path.join(dir, "v2", "approver.json");
  const credential = ["local", "fixture", "credential"].join("-");
  const writeConfig = (value) => {
    fs.mkdirSync(path.dirname(configPath), { recursive: true });
    fs.writeFileSync(configPath, JSON.stringify(value));
  };
  // No config: rules approval, no effective model.
  assert.deepEqual(resolveApproverModel({ configPath, env: {} }), {
    configured_model: null, source: "none", http_enabled: false, effective_model: null,
    editable: true, apply_timing: "hot", env_override: false,
  });
  // Model-only config stays editable but is not an effective runtime model.
  writeApproverModelFile(configPath, "legacy-x");
  assert.deepEqual(resolveApproverModel({ configPath, env: {} }), {
    configured_model: "legacy-x", source: "config", http_enabled: false, effective_model: null,
    editable: true, apply_timing: "hot", env_override: false,
  });
  assert.deepEqual(resolveApproverModel({ configPath, env: {}, applyTiming: "next_start" }), {
    configured_model: "legacy-x", source: "config", http_enabled: false, effective_model: null,
    editable: true, apply_timing: "next_start", env_override: false,
  });
  // Environment model override stays read-only even without HTTP approval.
  const envView = resolveApproverModel({ configPath, env: { ORCH_APPROVER_MODEL: " env-model " } });
  assert.deepEqual(envView, {
    configured_model: "env-model", source: "env", http_enabled: false, effective_model: null,
    editable: false, apply_timing: "restart", env_override: true,
  });
  assert.equal(JSON.parse(fs.readFileSync(configPath, "utf8")).model, "legacy-x");
  // Only URL or only credential never enables HTTP approval.
  writeConfig({ model: "only-url-model", api_base: "http://127.0.0.1:9/v1" });
  assert.equal(resolveApproverModel({ configPath, env: {} }).http_enabled, false);
  assert.equal(resolveApproverModel({ configPath, env: {} }).effective_model, null);
  assert.equal(resolveApproverModel({ configPath, env: {} }).configured_model, "only-url-model");
  writeConfig({ model: "only-key-model", api_key: credential });
  assert.equal(resolveApproverModel({ configPath, env: {} }).http_enabled, false);
  assert.equal(resolveApproverModel({ configPath, env: {} }).effective_model, null);
  writeConfig({ model: "only-key-model" });
  assert.equal(resolveApproverModel({ configPath, env: { ORCH_APPROVER_API_BASE: "http://127.0.0.1:9/v1" } }).http_enabled, false);
  // Base and credential may come from different sources, as loadApproverConfig does.
  writeConfig({ model: "only-url-model", api_base: "http://127.0.0.1:9/v1" });
  const crossSource = resolveApproverModel({ configPath, env: { ORCH_APPROVER_API_KEY: credential } });
  assert.equal(crossSource.http_enabled, true);
  assert.equal(crossSource.effective_model, "only-url-model");
  // Real HTTP config makes the explicit model effective, or the default only then.
  writeConfig({ api_base: "http://127.0.0.1:9/v1", api_key: credential, model: "http-model" });
  assert.deepEqual(resolveApproverModel({ configPath, env: {} }), {
    configured_model: "http-model", source: "config", http_enabled: true, effective_model: "http-model",
    editable: true, apply_timing: "hot", env_override: false,
  });
  writeConfig({ api_base: "http://127.0.0.1:9/v1", api_key: credential });
  assert.deepEqual(resolveApproverModel({ configPath, env: {} }), {
    configured_model: null, source: "default", http_enabled: true, effective_model: "deepseek-chat",
    editable: true, apply_timing: "hot", env_override: false,
  });
  // Environment HTTP + model wins and is read-only.
  assert.deepEqual(resolveApproverModel({ configPath, env: {
    ORCH_APPROVER_API_BASE: "http://127.0.0.1:9/v1", ORCH_APPROVER_API_KEY: credential, ORCH_APPROVER_MODEL: "env-model",
  } }), {
    configured_model: "env-model", source: "env", http_enabled: true, effective_model: "env-model",
    editable: false, apply_timing: "restart", env_override: true,
  });
  // Whitespace-only env/config values are blank and share one parse with the projection.
  writeConfig({ api_base: "  http://127.0.0.1:9/v1  ", api_key: credential, model: "file-model" });
  const blankEnv = { ORCH_APPROVER_API_BASE: "   ", ORCH_APPROVER_API_KEY: "  ", ORCH_APPROVER_MODEL: "   ", ORCH_APPROVER_TIMEOUT_MS: "   " };
  const blankLoaded = loadApproverConfig(configPath, blankEnv);
  assert.equal(blankLoaded.model, "file-model");
  assert.equal(blankLoaded.httpEnabled, true);
  assert.equal(blankLoaded.timeoutMs, 12000);
  const blankProjection = resolveApproverModel({ configPath, env: blankEnv });
  assert.equal(blankProjection.configured_model, "file-model");
  assert.equal(blankProjection.source, "config");
  assert.equal(blankProjection.http_enabled, true);
  assert.equal(blankProjection.effective_model, blankLoaded.model);
  writeConfig({ api_base: "http://127.0.0.1:9/v1", api_key: credential, model: "   " });
  const blankModel = { ORCH_APPROVER_MODEL: "   " };
  const blankLoadedModel = loadApproverConfig(configPath, blankModel);
  assert.equal(blankLoadedModel.model, "deepseek-chat");
  const blankModelProjection = resolveApproverModel({ configPath, env: blankModel });
  assert.equal(blankModelProjection.configured_model, null);
  assert.equal(blankModelProjection.source, "default");
  assert.equal(blankModelProjection.effective_model, blankLoadedModel.model);
  writeConfig({ api_base: "http://127.0.0.1:9/v1", api_key: "   ", model: "file-model" });
  assert.equal(loadApproverConfig(configPath, {}).httpEnabled, false);
  assert.equal(resolveApproverModel({ configPath, env: {} }).http_enabled, false);
  assert.equal(resolveApproverModel({ configPath, env: {} }).effective_model, null);
  // Legacy team member model / llm_guard never override the canonical approver model.
  const legacyDir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-legacy-"));
  t.after(() => fs.rmSync(legacyDir, { recursive: true, force: true }));
  fs.writeFileSync(path.join(legacyDir, "team.json"), JSON.stringify({
    llm_guard: "agy:gemini-legacy:low",
    members: [{ id: "approver", role: "审批员", is_approver: true, cli: "agy", model: "gemini-legacy" }],
  }));
  assert.deepEqual(resolveApproverModel({ configPath: path.join(legacyDir, "v2", "approver.json"), env: {} }), {
    configured_model: null, source: "none", http_enabled: false, effective_model: null,
    editable: true, apply_timing: "hot", env_override: false,
  });

  const team = { members: [
    { id: "lead", role: "CEO", cli: "pi", model: "old-model", mode: "auto", effort: "high", is_coordinator: true },
    { id: "dev", role: "dev", cli: "qodercli", model: "worker", mode: "auto" },
  ] };
  const staged = stageNextStartAgentOnTeam(team, "lead", { cli: "qodercli", model: "new-model" });
  assert.equal(staged.ok, true);
  assert.deepEqual(staged.pending_next_start.cli, "qodercli");
  assert.equal(staged.pending_next_start.model, "new-model");
  assert.equal(staged.member.cli, "pi", "live roster fields stay untouched");
  assert.equal(team.members[1].pending_agent, undefined);
  assert.equal(stageNextStartAgentOnTeam(team, "dev", { cli: "pi", model: "x" }).error, "lead_only");
  // team.mjs spawn resolves the pending config for the next launch.
  const resolved = resolveTeamRole(team, "lead");
  assert.equal(resolved.cli, "qodercli");
  assert.equal(resolved.model, "new-model");
  assert.equal(resolved.mode, null);
  // A same-session rebind with the old config keeps pending; a launch using the new config commits.
  assert.equal(commitPendingAgentIfMatches(team, "lead", { cli: "pi", model: "old-model", mode: "auto", effort: "high" }), null);
  assert.equal(pendingAgentOf(team.members[0]).model, "new-model");
  const committed = commitPendingAgentIfMatches(team, "lead", applyPendingAgent(team.members[0]));
  assert.equal(committed.applied, true);
  assert.equal(team.members[0].cli, "qodercli");
  assert.equal(team.members[0].model, "new-model");
  assert.equal(team.members[0].pending_agent, undefined);
  // PUT /team normalization stages coordinator edits instead of overwriting live projection.
  const previous = { members: [{ id: "lead", role: "CEO", cli: "pi", model: "live-a", mode: "auto", is_coordinator: true }] };
  const next = { members: [{ id: "lead", role: "CEO", cli: "pi", model: "next-b", mode: "auto", is_coordinator: true }] };
  normalizeRosterPendingAgents(next, previous);
  assert.equal(next.members[0].model, "live-a");
  assert.equal(next.members[0].pending_agent.model, "next-b");
  // Clearing pending by saving the live config again.
  const cancel = stageNextStartAgentOnTeam(team, "lead", { cli: "qodercli", model: "new-model", mode: null, effort: null });
  assert.equal(cancel.ok, true);
  assert.equal(cancel.pending_next_start, null);

  // Explicit null mode/effort mean clear, not a wildcard. A launch still using
  // auto/high must publish its live config but keep the clear request staged.
  const clearTeam = { members: [{ id: "lead", cli: "qodercli", model: "second-lead", mode: "auto", effort: "high",
    pending_agent: { cli: "qodercli", model: "second-lead", mode: null, effort: null, saved_at: "2026-12-23T00:00:00.000Z" } }] };
  const keptClear = applyLaunchedAgent(clearTeam, "lead", { cli: "qodercli", model: "second-lead", mode: "auto", effort: "high" });
  assert.equal(keptClear.applied, false);
  assert.equal(clearTeam.members[0].mode, "auto");
  assert.equal(clearTeam.members[0].effort, "high");
  assert.equal(pendingAgentOf(clearTeam.members[0]).mode, null);
  assert.equal(pendingAgentOf(clearTeam.members[0]).effort, null);
  const appliedClear = applyLaunchedAgent(clearTeam, "lead", { cli: "qodercli", model: "second-lead", mode: null, effort: null });
  assert.equal(appliedClear.applied, true);
  assert.equal(clearTeam.members[0].mode, null);
  assert.equal(clearTeam.members[0].effort, null);
  assert.equal(clearTeam.members[0].pending_agent, undefined);

  // Legacy records that never stored mode/effort keys remain compatible.
  const legacyTeam = { members: [{ id: "lead", cli: "pi", model: "old", mode: "auto", effort: "high",
    pending_agent: { cli: "qodercli", model: "new-model", saved_at: "2026-12-23T00:00:00.000Z" } }] };
  const legacyApplied = applyLaunchedAgent(legacyTeam, "lead", { cli: "qodercli", model: "new-model", mode: "auto", effort: "high" });
  assert.equal(legacyApplied.applied, true);
  assert.equal(legacyTeam.members[0].pending_agent, undefined);
});

test("B2 daemon approval model hot apply and env override read-only", async (t) => {
  const first = await daemonFixture(t, { env: {} });
  let res = await first.request("/approval/config");
  assert.equal(res.status, 200);
  assert.deepEqual(res.data.approver_model, {
    configured_model: null, source: "none", http_enabled: false, effective_model: null,
    editable: true, apply_timing: "hot", env_override: false,
  });
  res = await first.request("/approval/config", { approver_model: "qwen-max" }, "PUT");
  assert.equal(res.status, 200);
  assert.equal(res.data.approver_model.configured_model, "qwen-max");
  assert.equal(res.data.approver_model.effective_model, null);
  assert.equal(res.data.approver_model.http_enabled, false);
  assert.equal(res.data.approver_model.source, "config");
  assert.equal(res.data.approver_model.env_override, false);
  assert.equal(res.data.approver_model_apply.applied, true);
  assert.equal(res.data.approver_model_apply.apply_timing, "hot");
  assert.equal(res.data.approver_model_apply.effective_model, null);
  assert.equal(res.data.prev_approver_model, null);
  assert.equal(first.daemon.approver.config.model, "qwen-max");
  assert.equal(JSON.parse(fs.readFileSync(path.join(first.bus, "v2", "approver.json"), "utf8")).model, "qwen-max");
  assert.ok(first.daemon.store.listAudit(20).some((row) => row.action === "approver_model_change" && row.decision === "qwen-max"));
  res = await first.request("/approval/config", { approver_model: "" }, "PUT");
  assert.equal(res.status, 400);
  assert.equal(res.data.error, "invalid_approver_model");

  const second = await daemonFixture(t, { env: { ORCH_APPROVER_MODEL: "env-forced" } });
  res = await second.request("/approval/config");
  assert.deepEqual(res.data.approver_model, {
    configured_model: "env-forced", source: "env", http_enabled: false, effective_model: null,
    editable: false, apply_timing: "restart", env_override: true,
  });
  res = await second.request("/approval/config", { approver_model: "qwen-max" }, "PUT");
  assert.equal(res.status, 409);
  assert.equal(res.data.error, "approver_model_env_override");
  assert.equal(second.daemon.approver.config.model, "env-forced");
  assert.equal(fs.existsSync(path.join(second.bus, "v2", "approver.json")), false, "env override never writes config");

  const credential = ["local", "fixture", "credential"].join("-");
  const httpFixture = await daemonFixture(t, {
    env: {},
    seed({ bus }) {
      fs.mkdirSync(path.join(bus, "v2"), { recursive: true });
      fs.writeFileSync(path.join(bus, "v2", "approver.json"), JSON.stringify({
        api_base: "http://127.0.0.1:9/v1", api_key: credential,
      }));
    },
  });
  res = await httpFixture.request("/approval/config");
  assert.deepEqual(res.data.approver_model, {
    configured_model: null, source: "default", http_enabled: true, effective_model: "deepseek-chat",
    editable: true, apply_timing: "hot", env_override: false,
  });
  // Online projection reflects the loaded runtime config, not later disk edits.
  const httpConfigPath = path.join(httpFixture.bus, "v2", "approver.json");
  fs.writeFileSync(httpConfigPath, JSON.stringify({
    api_base: "http://127.0.0.1:9/v1", api_key: credential, model: "disk-only-model",
  }));
  res = await httpFixture.request("/approval/config");
  assert.equal(res.data.approver_model.configured_model, null);
  assert.equal(res.data.approver_model.source, "default");
  assert.equal(res.data.approver_model.effective_model, "deepseek-chat");
  assert.equal(httpFixture.daemon.approver.config.model, "deepseek-chat");
  httpFixture.daemon.approver.reloadConfig();
  res = await httpFixture.request("/approval/config");
  assert.equal(res.data.approver_model.configured_model, "disk-only-model");
  assert.equal(res.data.approver_model.source, "config");
  assert.equal(res.data.approver_model.effective_model, "disk-only-model");
  // Restore the loaded runtime config before exercising the hot update path.
  fs.writeFileSync(httpConfigPath, JSON.stringify({
    api_base: "http://127.0.0.1:9/v1", api_key: credential,
  }));
  httpFixture.daemon.approver.reloadConfig();
  res = await httpFixture.request("/approval/config");
  assert.equal(res.data.approver_model.effective_model, "deepseek-chat");
  res = await httpFixture.request("/approval/config", { approver_model: "qwen-max" }, "PUT");
  assert.equal(res.status, 200);
  assert.equal(res.data.approver_model.effective_model, "qwen-max");
  assert.equal(res.data.approver_model.configured_model, "qwen-max");
  assert.equal(res.data.approver_model.source, "config");
  assert.equal(res.data.approver_model_apply.applied, true);
  assert.equal(res.data.approver_model_apply.effective_model, "qwen-max");
  assert.equal(res.data.prev_approver_model, "deepseek-chat");
  assert.equal(httpFixture.daemon.approver.config.model, "qwen-max");

  const blankFixture = await daemonFixture(t, {
    env: {
      ORCH_APPROVER_API_BASE: "http://127.0.0.1:9/v1", ORCH_APPROVER_API_KEY: credential, ORCH_APPROVER_MODEL: "   ",
    },
    seed({ bus }) {
      fs.mkdirSync(path.join(bus, "v2"), { recursive: true });
      fs.writeFileSync(path.join(bus, "v2", "approver.json"), JSON.stringify({ model: "file-model" }));
    },
  });
  res = await blankFixture.request("/approval/config");
  assert.equal(blankFixture.daemon.approver.config.model, "file-model");
  assert.equal(res.data.approver_model.configured_model, "file-model");
  assert.equal(res.data.approver_model.source, "config");
  assert.equal(res.data.approver_model.http_enabled, true);
  assert.equal(res.data.approver_model.effective_model, "file-model");
});

test("B1/B2/B3 daemon HTTP contracts: startup hold gate, pending API, lead next-start, clear watermark", async (t) => {
  const seeded = await daemonFixture(t, {
    async seed({ bus }) {
      fs.writeFileSync(path.join(bus, "team.json"), JSON.stringify({
        team_name: "polish",
        members: [
          { id: "lead", role: "CEO", cli: "pi", model: "old-lead", is_coordinator: true, isolation: "none" },
          { id: "dev", role: "dev", cli: "pi", model: "old-dev" },
          { id: "qa", role: "qa", cli: "pi", model: "old-qa" },
        ],
      }, null, 2));
      const store = new OrchStore(path.join(bus, "v2", "state.sqlite"));
      try {
        store.upsertMember({ id: "lead", role: "CEO", cli: "pi", model: "old-lead", is_coordinator: true });
        store.upsertMember({ id: "dev", role: "dev", cli: "pi", model: "old-dev" });
        store.upsertMember({ id: "qa", role: "qa", cli: "pi", model: "old-qa" });
        store.sendMessage({ thread_id: "general", from_id: "human", to_id: "dev", body: "pre-restart direct" });
        store.sendMessage({ thread_id: "general", from_id: "human", to_id: "all", body: "pre-restart broadcast" }, null, ["dev", "qa"]);
      } finally { store.close(); }
    },
  });
  assert.equal(seeded.daemon.startupHoldGate.created, true);
  assert.equal(seeded.daemon.startupHoldGate.total_added, 3);
  // Bind dev pane and run reconcile: held backlog must not be delivered.
  seeded.panes.set(11, { pane_id: 11, task_state: "idle", state_change_seq: 1, agent: { session_id: "s-dev" } });
  let res = await seeded.request("/members", { id: "dev", role: "dev", cli: "pi", model: "old-dev", pane_id: 11 });
  assert.equal(res.status, 200);
  await seeded.daemon.reconcile();
  assert.equal(seeded.sends.length, 0, "held backlog never wakes the member");
  const jobWakeCount = seeded.sends.length;

  // Read-only GET projection must not ack assigned jobs or mark messages seen.
  seeded.daemon.store.createRun({ id: "r1", title: "Run", goal: "", project_root: "/tmp" });
  seeded.daemon.store.enqueueJob({ id: "j1", run_id: "r1", title: "job", role: "dev" });
  seeded.daemon.store.db.prepare("UPDATE jobs SET state = 'assigned', assigned_to = 'dev', assigned_at = ?, lease_expires_at = ? WHERE id = 'j1'")
    .run(new Date().toISOString(), new Date(Date.now() + 60000).toISOString());
  const beforeJob = seeded.daemon.store.getJob("j1");
  const beforeMsgs = seeded.daemon.store.listInbox("dev", { statuses: ["held", "queued", "delivered", "seen"], limit: 50 }).map((m) => [m.id, m.status]);
  res = await seeded.request("/messages/pending?member_id=dev&limit=1");
  assert.equal(res.status, 200);
  assert.equal(res.data.member_id, "dev");
  assert.equal(res.data.held_total, 2);
  assert.equal(res.data.batch_version, 1);
  assert.equal(res.data.messages.length, 1);
  assert.equal(res.data.messages[0].status, "held");
  assert.ok(res.data.page.next_cursor);
  assert.ok(Array.isArray(res.data.obligations));
  assert.ok("current_turn" in res.data);
  assert.equal(seeded.daemon.store.getJob("j1").state, beforeJob.state, "GET does not ack assigned jobs via packageInbox");
  assert.deepEqual(seeded.daemon.store.listInbox("dev", { statuses: ["held", "queued", "delivered", "seen"], limit: 50 }).map((m) => [m.id, m.status]), beforeMsgs);
  res = await seeded.request("/snapshot");
  assert.deepEqual(res.data.pending_held, { total: 3, members: [
    { member_id: "dev", held_total: 2, batch_version: 1 },
    { member_id: "qa", held_total: 1, batch_version: 1 },
  ] });
  res = await seeded.request("/members");
  assert.equal(res.data.members.find((m) => m.id === "dev").held_total, 2);
  assert.equal(res.data.members.find((m) => m.id === "dev").held_batch_version, 1);
  // Drop the synthetic assigned job before observing chat delivery.
  seeded.daemon.store.db.prepare("UPDATE jobs SET state = 'cancelled' WHERE id = 'j1'").run();

  // Stale/expired batch rejected; explicit item resume wakes; skip preserves history.
  const devHeld = seeded.daemon.store.pendingMemberView("dev", { statuses: ["held"], limit: 10 }).messages;
  res = await seeded.request("/messages/pending/resolve", { member_id: "dev", action: "resume", batch_version: 9 });
  assert.equal(res.status, 409);
  assert.equal(res.data.error, "stale_batch_version");
  assert.equal(res.data.current_batch_version, 1);
  res = await seeded.request("/messages/pending/resolve", { member_id: "dev", action: "resume", item_ids: [devHeld[0].id] });
  assert.equal(res.status, 200);
  assert.equal(res.data.processed, 1);
  assert.equal(res.data.held_total, 1);
  await seeded.daemon.reconcile();
  assert.equal(seeded.sends.length, jobWakeCount + 1, "resumed item is delivered on the next reconcile");
  assert.match(seeded.sends.at(-1).text, /pre-restart (direct|broadcast)/);
  res = await seeded.request("/messages/pending/resolve", { member_id: "dev", action: "skip", batch_version: 1 });
  assert.equal(res.status, 200);
  assert.equal(res.data.processed, 1);
  await seeded.daemon.reconcile();
  assert.equal(seeded.sends.length, jobWakeCount + 1, "skipped item is not delivered");
  res = await seeded.request("/messages/pending/resolve", { member_id: "dev", action: "skip", batch_version: 1 });
  assert.equal(res.data.processed, 0);
  assert.equal(res.data.idempotent, true);
  assert.ok(seeded.daemon.store.listAudit(30).some((row) => row.action === "pending_messages_skipped"));

  // Finish the resumed turn before expecting another idle wake.
  const devPane = seeded.panes.get(11);
  devPane.task_state = "running"; devPane.state_change_seq += 1;
  await seeded.daemon.reconcile();
  devPane.task_state = "finished"; devPane.state_change_seq += 1;
  await seeded.daemon.reconcile();
  // A new message after startup is above the cutpoint and delivers normally.
  res = await seeded.request("/messages", { thread_id: "general", from_id: "human", to_id: "dev", body: "fresh message" });
  assert.equal(res.status, 200);
  await seeded.daemon.reconcile();
  assert.equal(seeded.sends.length, jobWakeCount + 2);
  assert.match(seeded.sends.at(-1).text, /fresh message/);

  // Stop-team persists the cutpoint and returns it.
  res = await seeded.request("/members/stop-team", { closed_pane_ids: [] });
  assert.equal(res.status, 200);
  assert.ok(Number.isSafeInteger(res.data.cutpoint_rowid));
  assert.equal(seeded.daemon.store.db.prepare("SELECT reason FROM delivery_cutpoint WHERE id = 1").get().reason, "stop_team");

  // B2: lead next-start staging over the project daemon endpoint.
  res = await seeded.request("/members/lead/next-start-agent", { cli: "qodercli", model: "next-lead" });
  assert.equal(res.status, 200);
  assert.equal(res.data.member_id, "lead");
  assert.equal(res.data.current_live.cli, "pi");
  assert.equal(res.data.current_live.model, "old-lead");
  assert.equal(res.data.pending_next_start.cli, "qodercli");
  assert.equal(res.data.pending_next_start.model, "next-lead");
  assert.equal(res.data.apply_timing, "next_start");
  assert.equal(res.data.restart_required, true);
  let teamDisk = JSON.parse(fs.readFileSync(path.join(seeded.bus, "team.json"), "utf8"));
  let leadSeed = teamDisk.members.find((m) => m.id === "lead");
  assert.equal(leadSeed.cli, "pi", "live roster projection untouched");
  assert.equal(leadSeed.model, "old-lead");
  assert.equal(leadSeed.pending_agent.model, "next-lead");
  assert.equal(seeded.daemon.store.getMember("lead").model, "old-lead", "live DB projection untouched");
  res = await seeded.request("/members/dev/next-start-agent", { cli: "pi", model: "other" });
  assert.equal(res.status, 400);
  assert.equal(res.data.error, "lead_only");
  res = await seeded.request("/members/lead/next-start-agent", { cli: "nope-cli", model: "x" });
  assert.equal(res.status, 400);
  assert.equal(res.data.error, "invalid_agent_config");
  // Same-session rebind/member sync with old config keeps pending staged.
  res = await seeded.request("/members", { id: "lead", role: "CEO", cli: "pi", model: "old-lead", is_coordinator: true });
  assert.equal(res.status, 200);
  assert.equal(pendingAgentOf(JSON.parse(fs.readFileSync(path.join(seeded.bus, "team.json"), "utf8")).members.find((m) => m.id === "lead")).model, "next-lead");
  // Bind the live lead pane, then attempt a same-pane rebind carrying pending fields:
  // the reused session keeps its actual running config and pending stays staged.
  res = await seeded.request("/members", { id: "lead", role: "CEO", cli: "pi", model: "old-lead", pane_id: 13, is_coordinator: true });
  assert.equal(res.status, 200);
  res = await seeded.request("/members", { id: "lead", role: "CEO", cli: "qodercli", model: "next-lead", pane_id: 13, launch_kind: "reuse", is_coordinator: true });
  assert.equal(res.status, 200);
  assert.equal(res.data.member.cli, "pi", "reused pane keeps live cli");
  assert.equal(res.data.member.model, "old-lead", "reused pane keeps live model");
  assert.equal(seeded.daemon.store.getMember("lead").model, "old-lead");
  assert.equal(pendingAgentOf(JSON.parse(fs.readFileSync(path.join(seeded.bus, "team.json"), "utf8")).members.find((m) => m.id === "lead")).model, "next-lead");
  // A fresh launch actually using the new config commits pending -> live.
  res = await seeded.request("/members", { id: "lead", role: "CEO", cli: "qodercli", model: "next-lead", pane_id: 14, is_coordinator: true });
  assert.equal(res.status, 200);
  teamDisk = JSON.parse(fs.readFileSync(path.join(seeded.bus, "team.json"), "utf8"));
  leadSeed = teamDisk.members.find((m) => m.id === "lead");
  assert.equal(leadSeed.cli, "qodercli");
  assert.equal(leadSeed.model, "next-lead");
  assert.equal(leadSeed.pending_agent, undefined);
  assert.equal(seeded.daemon.store.getMember("lead").model, "next-lead");

  // B3: human clear watermark over HTTP.
  res = await seeded.request("/messages", { thread_id: "general", from_id: "dev", to_id: "human", body: "visible one" });
  assert.equal(res.status, 200);
  const tailMsg = seeded.daemon.store.sendMessage({ thread_id: "general", from_id: "qa", to_id: "human", body: "visible two" });
  const tail = seeded.daemon.store.db.prepare("SELECT MAX(rowid) AS m FROM messages WHERE thread_id = 'general'").get().m;
  res = await seeded.request("/threads/general/clear", { tail_rowid: tail });
  assert.equal(res.status, 200);
  assert.equal(res.data.ok, true);
  assert.equal(res.data.cleared_rowid, tail);
  assert.equal(res.data.advanced, true);
  assert.equal(res.data.read_cursor_rowid, tail);
  assert.equal(res.data.unread_count, 0);
  assert.equal(seeded.daemon.store.heldCount("qa"), 1, "human clear is independent of pending skip/resume holds");
  res = await seeded.request("/threads/general/messages");
  assert.equal(res.status, 200);
  assert.ok(!res.data.messages.some((m) => m.id === tailMsg.id), "human history hides cleared messages");
  res = await seeded.request("/threads/general/messages", undefined, "GET", { "X-Orch-Principal": "dev" });
  assert.ok(res.data.messages.some((m) => m.id === tailMsg.id), "agent view keeps original history");
  res = await seeded.request("/threads");
  assert.equal(res.data.threads.find((row) => row.id === "general").last_message_preview, "");
  assert.equal(res.data.threads.find((row) => row.id === "general").unread_count, 0);
  // A message arriving after the locked tail stays visible, and retry is idempotent.
  const late = seeded.daemon.store.sendMessage({ thread_id: "general", from_id: "dev", to_id: "human", body: "late arrival" });
  res = await seeded.request("/threads/general/messages");
  assert.deepEqual(res.data.messages.map((m) => m.id), [late.id]);
  res = await seeded.request("/threads/general/clear", { tail_rowid: tail });
  assert.equal(res.status, 200);
  assert.equal(res.data.advanced, false);
  res = await seeded.request("/threads/general/clear", { tail_rowid: 999999 });
  assert.equal(res.status, 400);
  assert.equal(res.data.error, "invalid_clear_tail");
  assert.ok(seeded.daemon.store.listAudit(20).some((row) => row.action === "thread.cleared"));
});

test("B2 hub offline/online lead next-start staging and approval model offline", async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-hub-"));
  const hub = await orchFixture.hub({ port: 0, quiet: true, registryPath: path.join(dir, "registry.json"),
    pebrelRunner: () => ({ ok: true, result: { panes: [] } }) });
  let daemon = null;
  t.after(async () => {
    if (daemon) await daemon.stop().catch(() => {});
    await hub.stop();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  const request = async (route, body, method = body === undefined ? "GET" : "POST") => {
    const res = await fetch(`${hub.meta.url}${route}`, body === undefined ? {} : {
      method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
    });
    return { status: res.status, data: await res.json() };
  };
  const root = path.join(dir, "alpha");
  fs.mkdirSync(root);
  const init = await request("/api/projects/init", { root, name: "alpha", group: "g-alpha" });
  assert.equal(init.status, 201);
  const project = init.data.project;
  const teamPath = path.join(project.bus, "team.json");
  // Offline staging works without a daemon and never touches member rows.
  let res = await request(`/api/projects/${project.id}/members/lead/next-start-agent`, { cli: "qodercli", model: "offline-next", cache_ttl_ms: 0, keepalive_enabled: true });
  assert.equal(res.status, 200);
  assert.equal(res.data.pending_next_start.cli, "qodercli");
  assert.equal(res.data.pending_next_start.model, "offline-next");
  assert.equal(res.data.current_live.model, "default");
  let team = JSON.parse(fs.readFileSync(teamPath, "utf8"));
  assert.equal(team.members.find((m) => m.id === "lead").model, "default");
  const offlineLead = team.members.find((m) => m.id === "lead");
  assert.equal(offlineLead.pending_agent.model, "offline-next");
  assert.equal(offlineLead.cache_ttl_ms, 0);
  assert.equal(offlineLead.keepalive_enabled, true);
  // Offline approver model save reports next_start and writes approver.json.
  res = await request(`/api/projects/${project.id}/approval/config`, { approver_model: "offline-model" }, "PUT");
  assert.equal(res.status, 200);
  assert.equal(res.data.applied, "next_start");
  assert.equal(res.data.approver_model.configured_model, "offline-model");
  assert.equal(res.data.approver_model.effective_model, null);
  assert.equal(res.data.approver_model.http_enabled, false);
  assert.equal(res.data.approver_model.source, "config");
  assert.equal(res.data.approver_model.apply_timing, "next_start");
  assert.equal(res.data.approver_model_apply.applied, false);
  assert.equal(res.data.approver_model_apply.apply_timing, "next_start");
  assert.equal(res.data.approver_model_apply.effective_model, null);
  assert.equal(JSON.parse(fs.readFileSync(path.join(project.bus, "v2", "approver.json"), "utf8")).model, "offline-model");
  // Full PUT /team with a changed lead config is normalized into pending_agent.
  team = JSON.parse(fs.readFileSync(teamPath, "utf8"));
  const lead = team.members.find((m) => m.id === "lead");
  lead.cli = "pi";
  lead.model = "put-team-next";
  res = await request(`/api/projects/${project.id}/team`, { team }, "PUT");
  assert.equal(res.status, 200);
  team = JSON.parse(fs.readFileSync(teamPath, "utf8"));
  const leadAfter = team.members.find((m) => m.id === "lead");
  assert.equal(leadAfter.model, "default", "PUT /team never overwrites live coordinator projection");
  assert.equal(leadAfter.pending_agent.model, "put-team-next");
  // Online hub route proxies to the daemon endpoint and returns the live/pending projection.
  daemon = await orchFixture.connectedDaemon(hub, project.id, {
    busDir: project.bus, projectRoot: root, port: 0, enablePebrel: false,
    pebrelListFn: () => ({ ok: false, error: "no_panes_in_fixture" }),
  });
  res = await request(`/api/projects/${project.id}/members/lead/next-start-agent`, { cli: "pi", model: "online-next", cache_ttl_ms: null, keepalive_enabled: false });
  assert.equal(res.status, 200);
  assert.equal(res.data.pending_next_start.model, "online-next");
  assert.equal(res.data.apply_timing, "next_start");
  assert.equal(res.data.current_live.model, "default");
  team = JSON.parse(fs.readFileSync(teamPath, "utf8"));
  const onlineLead = team.members.find((m) => m.id === "lead");
  assert.equal(onlineLead.pending_agent.model, "online-next");
  assert.equal(Object.hasOwn(onlineLead, "cache_ttl_ms"), false);
  assert.equal(onlineLead.keepalive_enabled, false);
  assert.ok(daemon.store.listAudit(20).some((row) => row.action === "member.next_start_agent_saved"));
});

test("B1 independent cold starts resample the cutpoint while reconnects keep holds and batches", (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-coldstart-"));
  const dbPath = path.join(dir, "state.sqlite");
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  let store = new OrchStore(dbPath);
  store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  const first = store.applyStartupDeliveryGate({});
  assert.equal(first.created, true);
  assert.equal(first.cutpoint_rowid, 0, "empty first boot samples rowid 0");
  store.close();

  // A never-attempted message inserted while the daemon is down must be held by
  // the next independent abnormal cold start (not masked by the old cutpoint).
  store = new OrchStore(dbPath);
  const queued = store.sendMessage(direct("dev", "arrived between cold starts"));
  const queuedRowid = store.db.prepare("SELECT rowid AS r FROM messages WHERE id = ?").get(queued.id).r;
  store.close();

  store = new OrchStore(dbPath);
  const second = store.applyStartupDeliveryGate({});
  assert.equal(second.created, false);
  assert.equal(second.reason, "cold_start");
  assert.equal(second.cutpoint_rowid, queuedRowid, "subsequent cold start resamples the current tail");
  assert.equal(second.total_added, 1);
  assert.equal(store.getMessage(queued.id).status, "held");
  assert.equal(store.heldBatchVersion("dev"), 1);
  store.close();

  // Ordinary reconnect without new unattempted work keeps holds and batch version.
  store = new OrchStore(dbPath);
  const reconnect = store.applyStartupDeliveryGate({});
  assert.equal(reconnect.total_added, 0);
  assert.equal(store.getMessage(queued.id).status, "held");
  assert.equal(store.heldBatchVersion("dev"), 1);
  // Resuming then reconnecting keeps the resumed item queued (never re-held).
  store.resolveHeldMessages({ memberId: "dev", action: "resume", batchVersion: 1 });
  store.close();
  store = new OrchStore(dbPath);
  const afterResume = store.applyStartupDeliveryGate({});
  assert.equal(afterResume.total_added, 0);
  assert.equal(store.getMessage(queued.id).status, "queued");
  assert.equal(store.heldBatchVersion("dev"), 1);
  store.close();
});

test("B1 stop-team cutpoint serves only the next real daemon start; later cold restarts resample", async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-restart-"));
  const bus = path.join(root, ".agent-bus");
  fs.mkdirSync(path.join(bus, "v2"), { recursive: true });
  fs.writeFileSync(path.join(bus, "team.json"), JSON.stringify({
    team_name: "restart",
    members: [{ id: "dev", role: "dev", cli: "pi", model: "old-dev" }],
  }, null, 2));
  const dbPath = path.join(bus, "v2", "state.sqlite");
  const setup = new OrchStore(dbPath);
  setup.upsertMember({ id: "dev", role: "dev", cli: "pi", model: "old-dev" });
  setup.close();
  const started = [];
  const startDaemon = async () => {
    const daemon = await orchFixture.standalone({
      projectRoot: root,
      busDir: bus,
      enablePebrel: true,
      keepaliveEnabled: false,
      pebrelListFn: () => ({ ok: true, result: { panes: [] } }),
      pebrelSendFn: () => ({ ok: true }),
      pebrelReadFn: () => ({ ok: true }),
      pebrelWaitFn: () => ({ ok: true }),
    });
    started.push(daemon);
    const request = async (route, body) => {
      const res = await fetch(`${daemon.meta.url}${route}`, {
        method: "POST",
        headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      return { status: res.status, data: await res.json() };
    };
    return { daemon, request };
  };
  t.after(async () => {
    for (const daemon of started.reverse()) await daemon.stop().catch(() => {});
    fs.rmSync(root, { recursive: true, force: true });
  });

  const first = await startDaemon();
  assert.equal(first.daemon.startupHoldGate.reason, "cold_start");
  const beforeStop = first.daemon.store.sendMessage(direct("dev", "before stop"));
  const beforeStopRowid = first.daemon.store.db.prepare("SELECT rowid AS r FROM messages WHERE id = ?").get(beforeStop.id).r;
  const stopped = await first.request("/members/stop-team", { closed_pane_ids: [] });
  assert.equal(stopped.status, 200);
  assert.ok(stopped.data.cutpoint_rowid >= beforeStopRowid);
  assert.equal(first.daemon.store.db.prepare("SELECT consumed_at FROM delivery_cutpoint WHERE id = 1").get().consumed_at, null);
  const afterStop = first.daemon.store.sendMessage(direct("dev", "after stop"));
  await first.daemon.stop();

  const second = await startDaemon();
  assert.equal(second.daemon.startupHoldGate.reason, "stop_team");
  assert.equal(second.daemon.startupHoldGate.cutpoint_rowid, stopped.data.cutpoint_rowid);
  assert.equal(second.daemon.store.getMessage(beforeStop.id).status, "held");
  assert.equal(second.daemon.store.getMessage(afterStop.id).status, "queued");
  assert.ok(second.daemon.store.db.prepare("SELECT consumed_at FROM delivery_cutpoint WHERE id = 1").get().consumed_at);
  await second.daemon.stop();

  // Independent abnormal cold start: the old stop-team cutpoint is spent and a
  // message queued while down (plus the post-stop item) are held now.
  const offline = new OrchStore(dbPath);
  const whileDown = offline.sendMessage(direct("dev", "while down"));
  const whileDownRowid = offline.db.prepare("SELECT rowid AS r FROM messages WHERE id = ?").get(whileDown.id).r;
  offline.close();
  const third = await startDaemon();
  assert.equal(third.daemon.startupHoldGate.reason, "cold_start");
  assert.equal(third.daemon.startupHoldGate.cutpoint_rowid, whileDownRowid);
  assert.equal(third.daemon.store.getMessage(beforeStop.id).status, "held");
  assert.equal(third.daemon.store.getMessage(afterStop.id).status, "held");
  assert.equal(third.daemon.store.getMessage(whileDown.id).status, "held");
  assert.equal(third.daemon.store.heldCount("dev"), 3);
  await third.daemon.stop();
});

test("B1 startup gate failure blocks daemon startup instead of dispatching", async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-gatefail-"));
  const bus = path.join(root, ".agent-bus");
  fs.mkdirSync(path.join(bus, "v2"), { recursive: true });
  fs.writeFileSync(path.join(bus, "team.json"), JSON.stringify({
    team_name: "gate-fail",
    members: [{ id: "dev", role: "dev", cli: "pi" }],
  }, null, 2));
  const dbPath = path.join(bus, "v2", "state.sqlite");
  const setup = new OrchStore(dbPath);
  setup.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  const queued = setup.sendMessage(direct("dev", "must not dispatch without gate"));
  setup.db.exec("CREATE TRIGGER block_delivery_holds BEFORE INSERT ON delivery_holds BEGIN SELECT RAISE(ABORT, 'gate_forced_failure'); END;");
  setup.close();
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));

  await assert.rejects(
    () => orchFixture.standalone({ projectRoot: root, busDir: bus, enablePebrel: false }),
    /startup delivery gate failed|gate_forced_failure/,
  );
  assert.equal(fs.existsSync(path.join(bus, "v2", "daemon.json")), false, "failed gate never publishes a daemon endpoint");
  const verify = new OrchStore(dbPath);
  try {
    assert.equal(verify.getMessage(queued.id).status, "queued");
    assert.equal(verify.db.prepare("SELECT COUNT(*) AS n FROM delivery_holds").get().n, 0);
    assert.equal(verify.db.prepare("SELECT COUNT(*) AS n FROM delivery_cutpoint").get().n, 0, "failed gate transaction rolls back");
  } finally {
    verify.close();
  }
});

test("B2 hub launch keeps live agent config when reusing a pane and uses pending config only for a fresh spawn", async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-hub-bind-"));
  const root = path.join(dir, "mock-project");
  const bus = path.join(root, ".agent-bus");
  fs.mkdirSync(path.join(bus, "v2"), { recursive: true });
  const liveTeamMember = {
    id: "dev", role: "dev", cli: "pi", model: "live-dev", mode: null, effort: null,
    pending_agent: { cli: "qodercli", model: "next-dev", mode: null, effort: null, saved_at: "2026-12-23T00:00:00.000Z" },
  };
  const writeTeam = () => fs.writeFileSync(path.join(bus, "team.json"), JSON.stringify({ team_name: "mock", members: [liveTeamMember] }, null, 2));
  writeTeam();
  let members = [{
    id: "dev", role: "dev", cli: "pi", model: "live-dev", mode: null, effort: null,
    pane_id: 7, window_id: 1, pebrel_process_id: 123, pebrel_generation: "gen", state: "offline",
  }];
  const recorded = [];
  const server = http.createServer(async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const raw = Buffer.concat(chunks).toString("utf8");
    let body = null;
    try { body = raw ? JSON.parse(raw) : null; } catch {}
    const pathname = new URL(req.url, "http://127.0.0.1").pathname;
    const reply = (status, data) => { res.statusCode = status; res.setHeader("Content-Type", "application/json"); res.end(JSON.stringify(data)); };
    if (pathname === "/health") return reply(200, { ok: true });
    if (req.method === "GET" && pathname === "/members") return reply(200, { ok: true, members });
    if (req.method === "POST" && /^\/members\/[^/]+\/spawn$/.test(pathname)) return reply(200, { ok: true, pane_id: 9, window_id: 2 });
    if (req.method === "POST" && pathname === "/members") {
      recorded.push(body);
      return reply(200, { ok: true, member: {
        id: body.id, role: body.role, cli: body.cli, model: body.model, mode: body.mode ?? null, effort: body.effort ?? null,
        pane_id: body.pane_id ?? null, window_id: body.window_id ?? null, state: body.state ?? "idle",
        is_coordinator: Boolean(body.is_coordinator), pebrel_process_id: body.pebrel_process_id, pebrel_generation: body.pebrel_generation,
      } });
    }
    if (pathname.startsWith("/recovery/")) return reply(404, { ok: false, error: "not_found" });
    return reply(200, { ok: true });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const snapshotResult = {
    process_id: 123, instance_generation: "gen",
    windows: [{ id: 1, tabs: [{ active: true, panes: [{ id: 7, pane_id: 7, window_id: 1, cwd: root, agent: { kind: "pi" }, task_state: "running" }] }] }],
  };
  const registryPath = path.join(dir, "registry.json");
  fs.writeFileSync(registryPath, JSON.stringify({
    version: 1,
    projects: [{ id: "mock", name: "Mock", group: "mock-group", root, bus, runtime: "wsl",
      wsl: { distro: "MockDistro", linux_root: "/workspace", linux_bus: "/workspace/.agent-bus" } }],
    daemons: [{ project_id: "mock", runtime: "wsl", status: "online", token: "mock-token",
      url: `http://127.0.0.1:${server.address().port}`, last_seen_at: new Date().toISOString() }],
  }));
  const hub = await orchFixture.hub({
    port: 0, quiet: true, registryPath, unified: false, mockServers: [server],
    pebrelRunner: () => ({ ok: true, result: snapshotResult }),
  });
  t.after(async () => {
    await hub.stop();
    server.closeAllConnections?.();
    await new Promise((resolve) => server.close(resolve));
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 6 });
  });
  const start = async () => {
    const res = await fetch(`${hub.meta.url}/api/projects/mock/start`, {
      method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ spawn_coordinator: false }),
    });
    return { status: res.status, data: await res.json() };
  };

  // Reuse branch: a detected live pane with an offline bound member must send the
  // real running config (never the staged pending_agent) and mark launch_kind reuse.
  let res = await start();
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(res.data.members[0].pane_id, 7);
  assert.equal(recorded.length, 1);
  assert.equal(recorded[0].pane_id, 7);
  assert.equal(recorded[0].launch_kind, "reuse");
  assert.equal(recorded[0].cli, "pi");
  assert.equal(recorded[0].model, "live-dev");
  assert.equal(JSON.parse(fs.readFileSync(path.join(bus, "team.json"), "utf8")).members[0].pending_agent.model, "next-dev");

  // Fresh spawn branch: no reusable pane, spawn returns a new pane; the pending
  // config is sent with launch_kind fresh so the daemon may promote it.
  members = [{ id: "dev", role: "dev", cli: "pi", model: "live-dev", mode: null, effort: null, pane_id: null, window_id: null, state: "offline" }];
  res = await start();
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(res.data.members[0].pane_id, 9);
  assert.equal(recorded.length, 2);
  assert.equal(recorded[1].pane_id, 9);
  assert.equal(recorded[1].launch_kind, "fresh");
  assert.equal(recorded[1].cli, "qodercli");
  assert.equal(recorded[1].model, "next-dev");
});


test("B2 headless host start requires explicit created confirmation", async () => {
  const session = { id: "mock", pane: { exited: false, task_state: "idle" } };
  let reply = { ok: true, session };
  const sessions = new ProjectAgentSessions({
    dir: "/unused", bus: "/unused", readTeam: () => ({ members: [{ id: "lead", cli: "qodercli" }] }),
    store: { getMember: () => null, db: { prepare: () => ({ get: () => null }) } },
    client: { command: async () => reply },
  });
  const member = { id: "lead", cli: "qodercli", model: "second-lead", pane_id: null };
  assert.equal((await sessions.startCandidateResult(member, "/tmp")).created, false,
    "a host reply missing created is not a confirmed new session");
  reply = { ok: true, session, created: false };
  assert.equal((await sessions.startCandidateResult(member, "/tmp")).created, false);
  reply = { ok: true, session, created: true };
  assert.equal((await sessions.startCandidateResult(member, "/tmp")).created, true);
});

test("B2 mounted Hub+daemon reuses a real pane, passes staged Qoder config to the host, and keeps pending on failure", async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-mounted-b2-"));
  const hostDir = path.join(dir, "pi-runtime");
  fs.mkdirSync(hostDir, { recursive: true });
  const root = path.join(dir, "project");
  const bus = path.join(root, ".agent-bus");
  fs.mkdirSync(path.join(bus, "v2"), { recursive: true });
  const teamPath = path.join(bus, "team.json");
  const writeTeam = () => fs.writeFileSync(teamPath, JSON.stringify({
    team_name: "mounted", group: "mounted-group",
    members: [{ id: "lead", role: "CEO", cli: "pi", model: "old-lead", is_coordinator: true }],
  }, null, 2));
  writeTeam();

  const starts = [];
  let failStarts = true;
  const host = await startAgentRuntimeHost({
    dir: hostDir,
    createSession: (options) => {
      if (failStarts) throw Object.assign(new Error("mock_start_rejected"), { code: "mock_start_rejected", status: 400 });
      starts.push({ kind: options.kind, cli: options.member.cli, model: options.model, member_model: options.member.model,
        mode: options.mode ?? null, effort: options.effort ?? null, target: options.target });
      let closed = false;
      const { target, member } = options;
      const pane = { ...target, member_id: member.id, task_state: "idle", state_change_seq: 1,
        agent: { session_id: `mock-${member.id}` } };
      const session = {
        id: `mock-${member.id}`, target, pane, paused: false, pending_permissions: [],
        ready: async () => {}, close: async () => { closed = true; },
        snapshot: () => ({ id: session.id, target, pane: { ...pane }, paused: false, pending_permissions: [],
          last_seq: 0, events: [] }),
        control: async () => {}, send_turn: async () => {},
      };
      return session;
    },
  });
  fs.writeFileSync(path.join(hostDir, "host.json"), JSON.stringify(host.meta));

  let panesVisible = true;
  const snapshot = () => ({ ok: true, result: {
    process_id: 123, instance_generation: "gen-mounted",
    windows: panesVisible ? [{ id: 1, tabs: [{ active: true, panes: [{
      id: 7, pane_id: 7, window_id: 1, cwd: root, active: true, exited: false,
      task_state: "running", agent: { kind: "pi" },
    }] }] }] : [],
  } });
  const registryPath = path.join(dir, "registry.json");
  fs.writeFileSync(registryPath, JSON.stringify({
    version: 1,
    projects: [{ id: "mounted", name: "Mounted", group: "mounted-group", root, bus }],
  }));
  const hub = await orchFixture.hub({
    registryPath,
    unified: true,
    pebrelRunner: snapshot,
    projectOptions: { enablePebrel: false, pebrelListFn: snapshot },
  });
  t.after(async () => {
    await hub.stop();
    await host.stop();
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 6 });
  });

  const request = async (route, body, method = body === undefined ? "GET" : "POST") => {
    const res = await fetch(`${hub.meta.url}/api/projects/mounted/${route}`, {
      method,
      headers: body === undefined ? undefined : { "Content-Type": "application/json" },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    return { status: res.status, data: await res.json() };
  };
  let res = await request("mount", {});
  assert.equal(res.status, 200, JSON.stringify(res.data));

  // Seed an offline live member bound to a real pane, then stage a pending
  // adapter-hosted Qoder config for the next fresh start.
  res = await request("members", {
    id: "lead", role: "CEO", cli: "pi", model: "old-lead", mode: null, effort: null,
    pane_id: 7, window_id: 1, pebrel_process_id: 123, pebrel_generation: "gen-mounted",
    state: "offline", is_coordinator: true,
  });
  assert.equal(res.status, 200, JSON.stringify(res.data));
  res = await request("members/lead/next-start-agent", { cli: "qodercli", model: "next-lead" });
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(res.data.current_live.cli, "pi");
  assert.equal(res.data.pending_next_start.cli, "qodercli");

  // 1. The reusable pane wins over the staged adapter channel: rebind sends the
  // live config as reuse, starts no headless session, and keeps pending staged.
  res = await request("start", { spawn_coordinator: false });
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(starts.length, 0, "reusing a real pane must not start a headless session");
  let membersRes = await request("members");
  let lead = membersRes.data.members.find((member) => member.id === "lead");
  assert.equal(lead.cli, "pi");
  assert.equal(lead.model, "old-lead");
  assert.equal(lead.pane_id, 7);
  assert.equal(lead.pending_next_start.cli, "qodercli");
  assert.equal(lead.pending_next_start.model, "next-lead");
  let seed = JSON.parse(fs.readFileSync(teamPath, "utf8")).members.find((member) => member.id === "lead");
  assert.equal(seed.cli, "pi");
  assert.equal(seed.pending_agent.cli, "qodercli");

  // 2. After the pane is lost (member cleared to offline) the fresh launch
  // uses the staged config for adapter eligibility and reaches the runtime host;
  // a failed start keeps both the live projection and the staged pending value.
  panesVisible = false;
  res = await request("members", {
    id: "lead", role: "CEO", cli: "pi", model: "old-lead", mode: null, effort: null,
    pane_id: null, window_id: null, state: "offline", is_coordinator: true,
  });
  assert.equal(res.status, 200, JSON.stringify(res.data));
  res = await request("start", { spawn_coordinator: true });
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.match(res.data.members[0].error, /mock_start_rejected/);
  assert.equal(starts.length, 0);
  seed = JSON.parse(fs.readFileSync(teamPath, "utf8")).members.find((member) => member.id === "lead");
  assert.equal(seed.cli, "pi");
  assert.equal(seed.model, "old-lead");
  assert.equal(seed.pending_agent.cli, "qodercli");
  assert.equal(seed.pending_agent.model, "next-lead");
  lead = (await request("members")).data.members.find((member) => member.id === "lead");
  assert.equal(lead.cli, "pi");
  assert.equal(lead.model, "old-lead");
  assert.equal(lead.pane_id, null);
  assert.equal(lead.state, "offline");
  assert.equal(lead.pending_next_start.cli, "qodercli");

  // 3. Retry with a healthy host: the new session receives Qoder/next-lead,
  // then live state updates and pending clears only because the start succeeded.
  failStarts = false;
  res = await request("start", { spawn_coordinator: true });
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(starts.length, 1, JSON.stringify(res.data));
  assert.equal(starts[0].kind, "qodercli");
  assert.equal(starts[0].cli, "qodercli");
  assert.equal(starts[0].model, "next-lead");
  assert.equal(starts[0].member_model, "next-lead");
  lead = (await request("members")).data.members.find((member) => member.id === "lead");
  assert.equal(lead.cli, "qodercli");
  assert.equal(lead.model, "next-lead");
  assert.equal(lead.pane_id, null);
  assert.equal(lead.rpc, true);
  assert.equal(lead.pending_next_start, null);
  seed = JSON.parse(fs.readFileSync(teamPath, "utf8")).members.find((member) => member.id === "lead");
  assert.equal(seed.cli, "qodercli");
  assert.equal(seed.model, "next-lead");
  assert.equal(seed.pending_agent, undefined);
});


test("B2 mounted Hub+daemon pristine roster accepts staged Qoder eligibility and commits only after a real start", async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-mounted-pristine-"));
  const hostDir = path.join(dir, "pi-runtime");
  fs.mkdirSync(hostDir, { recursive: true });
  const root = path.join(dir, "project");
  const bus = path.join(root, ".agent-bus");
  fs.mkdirSync(path.join(bus, "v2"), { recursive: true });
  const teamPath = path.join(bus, "team.json");
  fs.writeFileSync(teamPath, JSON.stringify({
    team_name: "pristine", group: "pristine-group",
    members: [{ id: "lead", role: "CEO", cli: "pi", model: "old-lead", is_coordinator: true }],
  }, null, 2));
  const starts = [];
  const sessions = [];
  let failStarts = true;
  let readyGate = null;
  const host = await startAgentRuntimeHost({
    dir: hostDir,
    createSession: (options) => {
      if (failStarts) throw Object.assign(new Error("mock_start_rejected"), { code: "mock_start_rejected", status: 400 });
      starts.push({ kind: options.kind, cli: options.member.cli, model: options.model,
        member_model: options.member.model, mode: options.mode ?? null, effort: options.effort ?? null });
      const { target, member } = options;
      let state = "idle";
      const gate = readyGate;
      readyGate = null;
      const pane = { ...target, member_id: member.id, task_state: "idle", state_change_seq: 1,
        agent: { session_id: `mock-${member.id}-${starts.length}` } };
      const session = {
        id: `mock-${member.id}-${starts.length}`, target, pane, paused: false, pending_permissions: [],
        get state() { return state; },
        ready: () => gate ? gate.promise : Promise.resolve(),
        close: async () => { state = "exited"; },
        snapshot: () => ({ id: session.id, target, pane: { ...pane, exited: state === "exited", task_state: state },
          paused: false, pending_permissions: [], last_seq: 0, events: [] }),
        control: async () => {}, send_turn: async () => {},
      };
      sessions.push(session);
      return session;
    },
  });
  fs.writeFileSync(path.join(hostDir, "host.json"), JSON.stringify(host.meta));
  const registryPath = path.join(dir, "registry.json");
  fs.writeFileSync(registryPath, JSON.stringify({
    version: 1,
    projects: [{ id: "pristine", name: "Pristine", group: "pristine-group", root, bus }],
  }));
  const hub = await orchFixture.hub({ registryPath, unified: true, projectOptions: { enablePebrel: false } });
  t.after(async () => {
    await hub.stop();
    await host.stop();
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 6 });
  });
  const request = async (route, body) => {
    const res = await fetch(`${hub.meta.url}/api/projects/pristine/${route}`, {
      method: body === undefined ? "GET" : "POST",
      headers: body === undefined ? undefined : { "Content-Type": "application/json" },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    return { status: res.status, data: await res.json() };
  };
  const readSeed = () => JSON.parse(fs.readFileSync(teamPath, "utf8")).members.find((member) => member.id === "lead");
  const readLead = async () => (await request("members")).data.members.find((member) => member.id === "lead");
  const bindBody = (model, config = {}) => ({
    id: "lead", role: "CEO", cli: "qodercli", model,
    mode: Object.hasOwn(config, "mode") ? config.mode : null,
    effort: Object.hasOwn(config, "effort") ? config.effort : null,
    pane_id: null, window_id: null, adapter_host: true, launch_kind: "fresh", is_coordinator: true,
  });
  const stage = (model, config = {}) => request("members/lead/next-start-agent", { cli: "qodercli", model, ...config });
  let res = await request("mount", {});
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.deepEqual((await request("members")).data.members, []);
  res = await stage("next-lead");
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(res.data.current_live.cli, "pi");
  assert.equal(res.data.pending_next_start.model, "next-lead");

  res = await request("start", { spawn_coordinator: true });
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.match(res.data.members[0].error, /mock_start_rejected/);
  assert.doesNotMatch(res.data.members[0].error, /invalid_adapter_binding/);
  assert.equal(starts.length, 0);
  assert.deepEqual((await request("members")).data.members, [], "failed fresh start publishes no member projection");
  let seed = readSeed();
  assert.equal(seed.cli, "pi");
  assert.equal(seed.model, "old-lead");
  assert.equal(seed.pending_agent.cli, "qodercli");
  assert.equal(seed.pending_agent.model, "next-lead");

  failStarts = false;
  res = await request("start", { spawn_coordinator: true });
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(starts.length, 1);
  assert.equal(sessions.length, 1);
  assert.deepEqual(starts[0], { kind: "qodercli", cli: "qodercli", model: "next-lead",
    member_model: "next-lead", mode: null, effort: null });
  let lead = await readLead();
  assert.equal(lead.cli, "qodercli");
  assert.equal(lead.model, "next-lead");
  assert.equal(lead.rpc, true);
  assert.equal(lead.pending_next_start, null);
  seed = readSeed();
  assert.equal(seed.cli, "qodercli");
  assert.equal(seed.model, "next-lead");
  assert.equal(seed.pending_agent, undefined);

  // Stage a newer model, then rebind through POST /members with adapter_host and
  // launch_kind fresh. The host answers with the existing session snapshot, so
  // it is a reuse: live config, pending value and host creation count stay put.
  res = await stage("second-lead");
  assert.equal(res.status, 200, JSON.stringify(res.data));
  res = await request("members", bindBody("second-lead"));
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(res.data.member.model, "next-lead");
  assert.equal(sessions.length, 1);
  assert.equal(starts.length, 1);
  lead = await readLead();
  assert.equal(lead.model, "next-lead", "reused host session keeps the live model");
  assert.equal(lead.pending_next_start.model, "second-lead");
  seed = readSeed();
  assert.equal(seed.model, "next-lead");
  assert.equal(seed.pending_agent.model, "second-lead");

  // Duplicate and concurrent bindings of the same slot remain consistent.
  const repeats = await Promise.all([request("members", bindBody("second-lead")), request("members", bindBody("second-lead"))]);
  for (const repeat of repeats) assert.equal(repeat.status, 200, JSON.stringify(repeat.data));
  assert.equal(sessions.length, 1);
  assert.equal(starts.length, 1);
  lead = await readLead();
  assert.equal(lead.model, "next-lead");
  assert.equal(lead.pending_next_start.model, "second-lead");

  // Close the first host session so the next binding creates a new session
  // with auto/high. While it is in flight stage an explicit clear request for
  // the same CLI/model; after launch live shows auto/high but the clear request
  // stays staged rather than being mistaken for a wildcard match.
  sessions[0].close();
  let releaseGate;
  readyGate = { promise: new Promise((resolve) => { releaseGate = resolve; }) };
  let duringStart = request("members", bindBody("second-lead", { mode: "auto", effort: "high" }));
  for (let i = 0; i < 200 && sessions.length < 2; i++) await sleep(5);
  assert.equal(sessions.length, 2, "host session creation started");
  res = await stage("second-lead", { mode: null, effort: null });
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(res.data.pending_next_start.mode, null);
  assert.equal(res.data.pending_next_start.effort, null);
  releaseGate();
  res = await duringStart;
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(sessions.length, 2);
  assert.equal(starts.length, 2);
  assert.equal(starts[1].model, "second-lead");
  assert.equal(starts[1].mode, "auto");
  assert.equal(starts[1].effort, "high");
  lead = await readLead();
  assert.equal(lead.model, "second-lead");
  assert.equal(lead.mode, "auto");
  assert.equal(lead.effort, "high");
  assert.equal(lead.pending_next_start.model, "second-lead");
  assert.equal(lead.pending_next_start.mode, null, "explicit null mode clear survives the in-flight start");
  assert.equal(lead.pending_next_start.effort, null, "explicit null effort clear survives the in-flight start");
  seed = readSeed();
  assert.equal(seed.model, "second-lead");
  assert.equal(seed.mode, "auto");
  assert.equal(seed.effort, "high");
  assert.equal(seed.pending_agent.mode, null);
  assert.equal(seed.pending_agent.effort, null);

  // A subsequent real new launch applies that clear request.
  sessions[1].close();
  res = await request("members", bindBody("second-lead", { mode: null, effort: null }));
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(sessions.length, 3);
  assert.equal(starts.length, 3);
  assert.equal(starts[2].model, "second-lead");
  assert.equal(starts[2].mode, null);
  assert.equal(starts[2].effort, null);
  lead = await readLead();
  assert.equal(lead.model, "second-lead");
  assert.equal(lead.mode, null);
  assert.equal(lead.effort, null);
  assert.equal(lead.pending_next_start, null);
  seed = readSeed();
  assert.equal(seed.mode, null);
  assert.equal(seed.effort, null);
  assert.equal(seed.pending_agent, undefined);

  // A newer model written while another real start is in flight still survives,
  // and only the following real start applies it.
  sessions[2].close();
  readyGate = { promise: new Promise((resolve) => { releaseGate = resolve; }) };
  duringStart = request("members", bindBody("third-lead"));
  for (let i = 0; i < 200 && sessions.length < 4; i++) await sleep(5);
  assert.equal(sessions.length, 4, "second host session creation started");
  res = await stage("fourth-lead");
  assert.equal(res.status, 200, JSON.stringify(res.data));
  releaseGate();
  res = await duringStart;
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(sessions.length, 4);
  assert.equal(starts.length, 4);
  assert.equal(starts[3].model, "third-lead");
  lead = await readLead();
  assert.equal(lead.model, "third-lead");
  assert.equal(lead.pending_next_start.model, "fourth-lead");
  seed = readSeed();
  assert.equal(seed.model, "third-lead");
  assert.equal(seed.pending_agent.model, "fourth-lead");

  sessions[3].close();
  res = await request("members", bindBody("fourth-lead"));
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(sessions.length, 5);
  assert.equal(starts.length, 5);
  assert.equal(starts[4].model, "fourth-lead");
  lead = await readLead();
  assert.equal(lead.model, "fourth-lead");
  assert.equal(lead.pending_next_start, null);
  seed = readSeed();
  assert.equal(seed.model, "fourth-lead");
  assert.equal(seed.pending_agent, undefined);

  // bindSpawnedSeat uses the same rules: reuse preserves, failure preserves,
  // and only a confirmed new headless session publishes and commits.
  res = await stage("fifth-lead");
  assert.equal(res.status, 200, JSON.stringify(res.data));
  res = await request("members/lead/spawn", {});
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(sessions.length, 5, "spawn reuses the active host slot");
  assert.equal(starts.length, 5);
  lead = await readLead();
  assert.equal(lead.model, "fourth-lead");
  assert.equal(lead.pending_next_start.model, "fifth-lead");
  assert.equal(readSeed().pending_agent.model, "fifth-lead");

  sessions[4].close();
  failStarts = true;
  res = await request("members/lead/spawn", {});
  assert.equal(res.status, 502, JSON.stringify(res.data));
  assert.match(res.data.error, /mock_start_rejected/);
  lead = await readLead();
  assert.equal(lead.model, "fourth-lead", "failed spawn keeps the previous live projection");
  assert.equal(lead.pending_next_start.model, "fifth-lead");
  seed = readSeed();
  assert.equal(seed.model, "fourth-lead");
  assert.equal(seed.pending_agent.model, "fifth-lead");

  failStarts = false;
  res = await request("members/lead/spawn", {});
  assert.equal(res.status, 200, JSON.stringify(res.data));
  assert.equal(sessions.length, 6);
  assert.equal(starts.length, 6);
  assert.equal(starts[5].model, "fifth-lead");
  lead = await readLead();
  assert.equal(lead.model, "fifth-lead");
  assert.equal(lead.pending_next_start, null);
  seed = readSeed();
  assert.equal(seed.model, "fifth-lead");
  assert.equal(seed.pending_agent, undefined);
});
