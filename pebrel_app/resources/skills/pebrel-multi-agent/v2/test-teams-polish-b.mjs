import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { OrchStore } from "./db.mjs";
import { resolveApproverModel, writeApproverModelFile } from "./approver.mjs";
import { applyPendingAgent, commitPendingAgentIfMatches, normalizeRosterPendingAgents, pendingAgentOf, stageNextStartAgentOnTeam } from "./member-agent-pending.mjs";
import { resolveTeamRole } from "./team.mjs";
import { messageDeliverableToRunning, deliverRunning } from "./delivery.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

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
  assert.deepEqual(resolveApproverModel({ configPath, env: {} }), {
    effective_model: "deepseek-chat", source: "default", editable: true, apply_timing: "hot", env_override: false,
  });
  writeApproverModelFile(configPath, "legacy-x");
  assert.equal(resolveApproverModel({ configPath, env: {} }).effective_model, "legacy-x");
  assert.equal(resolveApproverModel({ configPath, env: {} }).source, "config");
  const envView = resolveApproverModel({ configPath, env: { ORCH_APPROVER_MODEL: " env-model " } });
  assert.deepEqual(envView, { effective_model: "env-model", source: "env", editable: false, apply_timing: "restart", env_override: true });
  assert.equal(JSON.parse(fs.readFileSync(configPath, "utf8")).model, "legacy-x");
  // Legacy team member model / llm_guard never override the canonical approver model.
  const legacyDir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-polish-legacy-"));
  t.after(() => fs.rmSync(legacyDir, { recursive: true, force: true }));
  fs.writeFileSync(path.join(legacyDir, "team.json"), JSON.stringify({
    llm_guard: "agy:gemini-legacy:low",
    members: [{ id: "approver", role: "审批员", is_approver: true, cli: "agy", model: "gemini-legacy" }],
  }));
  assert.equal(resolveApproverModel({ configPath: path.join(legacyDir, "v2", "approver.json"), env: {} }).effective_model, "deepseek-chat");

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
});

test("B2 daemon approval model hot apply and env override read-only", async (t) => {
  const first = await daemonFixture(t, { env: {} });
  let res = await first.request("/approval/config");
  assert.equal(res.status, 200);
  assert.deepEqual(res.data.approver_model, {
    effective_model: "deepseek-chat", source: "default", editable: true, apply_timing: "hot", env_override: false,
  });
  res = await first.request("/approval/config", { approver_model: "qwen-max" }, "PUT");
  assert.equal(res.status, 200);
  assert.equal(res.data.approver_model.effective_model, "qwen-max");
  assert.equal(res.data.approver_model.source, "config");
  assert.equal(res.data.approver_model.env_override, false);
  assert.equal(res.data.approver_model_apply.applied, true);
  assert.equal(res.data.approver_model_apply.apply_timing, "hot");
  assert.equal(res.data.prev_approver_model, "deepseek-chat");
  assert.equal(first.daemon.approver.config.model, "qwen-max");
  assert.equal(JSON.parse(fs.readFileSync(path.join(first.bus, "v2", "approver.json"), "utf8")).model, "qwen-max");
  assert.ok(first.daemon.store.listAudit(20).some((row) => row.action === "approver_model_change" && row.decision === "qwen-max"));
  res = await first.request("/approval/config", { approver_model: "" }, "PUT");
  assert.equal(res.status, 400);
  assert.equal(res.data.error, "invalid_approver_model");

  const second = await daemonFixture(t, { env: { ORCH_APPROVER_MODEL: "env-forced" } });
  res = await second.request("/approval/config");
  assert.deepEqual(res.data.approver_model, {
    effective_model: "env-forced", source: "env", editable: false, apply_timing: "restart", env_override: true,
  });
  res = await second.request("/approval/config", { approver_model: "qwen-max" }, "PUT");
  assert.equal(res.status, 409);
  assert.equal(res.data.error, "approver_model_env_override");
  assert.equal(second.daemon.approver.config.model, "env-forced");
  assert.equal(fs.existsSync(path.join(second.bus, "v2", "approver.json")), false, "env override never writes config");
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
  // A fresh launch actually using the new config commits pending -> live.
  res = await seeded.request("/members", { id: "lead", role: "CEO", cli: "qodercli", model: "next-lead", pane_id: 12, is_coordinator: true });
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
  let res = await request(`/api/projects/${project.id}/members/lead/next-start-agent`, { cli: "qodercli", model: "offline-next" });
  assert.equal(res.status, 200);
  assert.equal(res.data.pending_next_start.cli, "qodercli");
  assert.equal(res.data.pending_next_start.model, "offline-next");
  assert.equal(res.data.current_live.model, "default");
  let team = JSON.parse(fs.readFileSync(teamPath, "utf8"));
  assert.equal(team.members.find((m) => m.id === "lead").model, "default");
  assert.equal(team.members.find((m) => m.id === "lead").pending_agent.model, "offline-next");
  // Offline approver model save reports next_start and writes approver.json.
  res = await request(`/api/projects/${project.id}/approval/config`, { approver_model: "offline-model" }, "PUT");
  assert.equal(res.status, 200);
  assert.equal(res.data.applied, "next_start");
  assert.equal(res.data.approver_model.effective_model, "offline-model");
  assert.equal(res.data.approver_model.apply_timing, "next_start");
  assert.equal(res.data.approver_model_apply.applied, false);
  assert.equal(res.data.approver_model_apply.apply_timing, "next_start");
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
  res = await request(`/api/projects/${project.id}/members/lead/next-start-agent`, { cli: "pi", model: "online-next" });
  assert.equal(res.status, 200);
  assert.equal(res.data.pending_next_start.model, "online-next");
  assert.equal(res.data.apply_timing, "next_start");
  assert.equal(res.data.current_live.model, "default");
  team = JSON.parse(fs.readFileSync(teamPath, "utf8"));
  assert.equal(team.members.find((m) => m.id === "lead").pending_agent.model, "online-next");
  assert.ok(daemon.store.listAudit(20).some((row) => row.action === "member.next_start_agent_saved"));
});
