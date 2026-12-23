import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { OrchStore } from "./db.mjs";
import { TurnLedger } from "./turn-ledger.mjs";
import { resolvePendingNotices } from "./notice-routing.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();
const success = { ok: true };

async function daemonFixture(t, options = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-notify-"));
  const panes = new Map();
  const sends = [];
  let daemon;
  const controls = {
    sends,
    panes,
    root,
    list: () => ({ ok: true, result: { panes: [...panes.values()] } }),
    bind(id, paneId, role = id) {
      panes.set(paneId, { pane_id: paneId, task_state: "idle", state_change_seq: 1,
        agent: { session_id: `session-${paneId}` } });
      daemon.store.upsertMember({ id, role, cli: "pi", pane_id: paneId });
    },
    paneState(paneId, state) {
      const pane = panes.get(paneId);
      pane.task_state = state;
      pane.state_change_seq += 1;
    },
    async restart() {
      await daemon.stop();
      await start();
    },
    async http(api, body, method = body === undefined ? "GET" : "POST") {
      const res = await fetch(`${daemon.meta.url}${api}`, {
        method,
        headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      });
      return res.json();
    },
    async mcp(member, name, args = {}) {
      const res = await fetch(`${daemon.meta.url}/mcp?member=${member}`, {
        method: "POST",
        headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } }),
      });
      const rpc = await res.json();
      return JSON.parse(rpc.result.content[0].text);
    },
    get daemon() { return daemon; },
  };
  const start = async () => {
    daemon = await orchFixture.standalone({
      projectRoot: root,
      keepaliveEnabled: false,
      pebrelListFn: () => controls.list(),
      pebrelSendFn: (paneId, _windowId, text) => { sends.push({ paneId, text }); return success; },
      pebrelReadFn: () => success,
      pebrelWaitFn: () => success,
      ...options,
    });
  };
  t.after(async () => {
    await daemon?.stop();
    fs.rmSync(root, { recursive: true, force: true });
  });
  await start();
  return controls;
}

function writeTeam(f, routes) {
  fs.writeFileSync(path.join(f.root, ".agent-bus", "team.json"), JSON.stringify({ collaboration_routes: routes }));
}
function job(store, id, fields = {}) {
  return store.enqueueJob({ id, run_id: "run", title: id, role: "dev", ...fields });
}
function humanNotices(store, needle) {
  return store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes(needle));
}

test("run distillation relays once to lead, keeps the curator reminder, and repeats stay silent", async (t) => {
  const f = await daemonFixture(t);
  f.bind("pm", 10, "产研主管");
  f.bind("lead", 11, "CEO");
  const { store } = f.daemon;
  store.upsertMember({ id: "dev", role: "dev" });
  store.createRun({ id: "ship", title: "Ship" });
  job(store, "ship-job", { run_id: "ship" });
  await f.daemon.reconcile();
  store.completeJob("ship-job", { status: "done", summary: "done" });
  await f.daemon.reconcile();
  const reminded = () => store.listThreadMessages("run:ship", 100, "pm")
    .filter((m) => m.body.includes("[记忆蒸馏提醒]"));
  assert.equal(reminded().length, 1, "existing completion reminder is preserved");

  const events = () => store.listEventsSince(0, 500).filter((ev) => ev.kind === "run.distilled");
  const run = store.markRunDistilled("ship");
  assert.ok(run.distilled_at);
  assert.equal(events().length, 1);
  assert.equal(store.markRunDistilled("ship").distilled_at, run.distilled_at);
  assert.equal(events().length, 1, "repeated markRunDistilled emits no second event");

  await f.daemon.reconcile();
  const relays = () => store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]"));
  assert.equal(relays().length, 1);
  assert.match(relays()[0].body, /Ship/);
  assert.match(relays()[0].body, /第 1 轮/);
  assert.equal(relays()[0].thread_id, "run:ship");
  assert.equal(humanNotices(store, "[Run 完结提醒]").length, 0);

  await f.restart();
  const after = f.daemon.store;
  assert.equal(after.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]")).length, 1, "restart does not replay the relay");
  assert.equal(after.listEventsSince(0, 500).filter((ev) => ev.kind === "run.distilled").length, 1);
});

test("run.distilled relay to an unbound offline lead falls back to one human summary and survives return-online replay", async (t) => {
  const f = await daemonFixture(t);
  f.daemon.store.upsertMember({ id: "pm", role: "产研主管", cli: "pi" });
  f.daemon.store.upsertMember({ id: "lead", role: "CEO", cli: "pi" });
  f.daemon.store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  const { store } = f.daemon;
  await f.daemon.reconcile();
  store.createRun({ id: "offline-run", title: "Offline Run" });
  job(store, "offline-job", { run_id: "offline-run" });
  store.completeJob("offline-job", { status: "done" });
  store.markRunDistilled("offline-run");
  await f.daemon.reconcile();
  const fallback = store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[Run 完结提醒]"));
  assert.equal(fallback.length, 1);
  assert.equal(fallback[0].thread_id, "general");
  assert.match(fallback[0].body, /Offline Run/);
  assert.match(fallback[0].body, /lead/);
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]")).length, 0, "offline target does not receive the primary notice");

  f.bind("lead", 12, "CEO");
  await f.daemon.reconcile();
  store.withTx((emit) => emit("run.distilled", "run", "offline-run", store.getRun("offline-run")));
  await f.daemon.reconcile();
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]")).length, 0, "returning online cannot double-notify");
  assert.equal(store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[Run 完结提醒]")).length, 1);
});

test("busy lead receives relay on the existing queue, not the human fallback", async (t) => {
  const f = await daemonFixture(t);
  f.bind("lead", 11, "CEO");
  f.bind("pm", 10, "产研主管");
  const { store } = f.daemon;
  store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  f.paneState(11, "running");
  await f.daemon.reconcile();
  store.createRun({ id: "busy-run", title: "Busy Run" });
  job(store, "busy-job", { run_id: "busy-run" });
  store.completeJob("busy-job", { status: "done" });
  store.markRunDistilled("busy-run");
  await f.daemon.reconcile();
  const notices = () => store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]"));
  assert.equal(notices().length, 1);
  assert.equal(humanNotices(store, "[Run 完结提醒]").length, 0);
  const before = f.sends.filter(({ paneId, text }) => paneId === 11 && text.includes("[Run 完结接力]")).length;
  f.paneState(11, "idle");
  await f.daemon.reconcile();
  const after = f.sends.filter(({ paneId, text }) => paneId === 11 && text.includes("[Run 完结接力]")).length;
  assert.equal(after, 1, "queued relay wakes the target once it becomes idle");
  assert.ok(after >= before);
});

test("unknown deliverability waits for one detection before choosing lead or human", async (t) => {
  const f = await daemonFixture(t);
  f.daemon.store.upsertMember({ id: "pm", role: "产研主管", cli: "pi" });
  f.daemon.store.upsertMember({ id: "lead", role: "CEO", cli: "pi" });
  const { store } = f.daemon;
  store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  f.list = () => ({ ok: false, error: { code: "pane_scan_unavailable" } });
  await f.daemon.reconcile();
  store.createRun({ id: "unknown-run", title: "Unknown Run" });
  job(store, "unknown-job", { run_id: "unknown-run" });
  store.completeJob("unknown-job", { status: "done" });
  store.markRunDistilled("unknown-run");
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]")).length, 0);
  assert.equal(humanNotices(store, "[Run 完结提醒]").length, 0);
  const pending = store.db.prepare("SELECT state, target_id FROM notice_routes WHERE dedupe_key = ?")
    .get("run-relay:unknown-run:1");
  assert.deepEqual({ ...pending }, { state: "pending", target_id: "lead" });

  f.bind("lead", 13, "CEO");
  f.list = () => ({ ok: true, result: { panes: [...f.panes.values()] } });
  await f.daemon.reconcile();
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]")).length, 1, "detection resolves to the online target");
  assert.equal(humanNotices(store, "[Run 完结提醒]").length, 0);
  assert.equal(store.db.prepare("SELECT state FROM notice_routes WHERE dedupe_key = ?")
    .get("run-relay:unknown-run:1").state, "sent");
});

test("unknown deliverability resolves to human only after a complete scan confirms offline", async (t) => {
  const f = await daemonFixture(t);
  f.daemon.store.upsertMember({ id: "pm", role: "产研主管", cli: "pi" });
  f.daemon.store.upsertMember({ id: "lead", role: "CEO", cli: "pi" });
  f.daemon.store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  const { store } = f.daemon;
  f.list = () => ({ ok: true, result: { panes: [], partial: true } });
  await f.daemon.reconcile();
  store.createRun({ id: "partial-run", title: "Partial Run" });
  job(store, "partial-job", { run_id: "partial-run" });
  store.completeJob("partial-job", { status: "done" });
  store.markRunDistilled("partial-run");
  assert.equal(store.db.prepare("SELECT state FROM notice_routes WHERE dedupe_key = ?")
    .get("run-relay:partial-run:1").state, "pending");
  assert.equal(humanNotices(store, "[Run 完结提醒]").length, 0, "partial scans never confirm offline");
  f.list = () => ({ ok: true, result: { panes: [] } });
  await f.daemon.reconcile();
  assert.equal(humanNotices(store, "[Run 完结提醒]").length, 1);
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]")).length, 0);
});

test("curator and coordinator sharing one seat skips the redundant run relay", async (t) => {
  const f = await daemonFixture(t);
  f.bind("lead", 11, "CEO");
  writeTeam(f, { review: "lead", escalation: "lead", curation: "lead" });
  const { store } = f.daemon;
  store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  await f.daemon.reconcile();
  store.createRun({ id: "same-seat", title: "Same Seat" });
  job(store, "same-job", { run_id: "same-seat" });
  store.completeJob("same-job", { status: "done" });
  store.markRunDistilled("same-seat");
  await f.daemon.reconcile();
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]")).length, 0);
  assert.equal(humanNotices(store, "[Run 完结提醒]").length, 0);
  assert.equal(store.listThreadMessages("run:same-seat", 100, "lead")
    .filter((m) => m.body.includes("[记忆蒸馏提醒]")).length, 1, "the curator completion reminder still exists");
});

test("non-terminal distillation is rejected and a rework round gets its own relay key", async (t) => {
  const f = await daemonFixture(t);
  f.bind("lead", 11, "CEO");
  f.bind("pm", 10, "产研主管");
  const { store } = f.daemon;
  store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  await f.daemon.reconcile();
  store.createRun({ id: "rounds", title: "Rounds" });
  job(store, "round-job", { run_id: "rounds" });
  assert.throws(() => store.markRunDistilled("rounds"), (err) => err.code === "run_not_terminal");
  store.claimJob("round-job", "dev");
  store.completeJob("round-job", { status: "done" });
  store.markRunDistilled("rounds");
  await f.daemon.reconcile();
  const relays = () => store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]"));
  assert.equal(relays().length, 1);
  assert.match(relays()[0].body, /第 1 轮/);
  store.reworkJob("round-job", { reason: "second pass" });
  assert.equal(store.getRun("rounds").state, "running");
  assert.equal(store.getRun("rounds").distilled_at, null, "rework clears the previous distillation");
  store.claimJob("round-job", "dev");
  store.completeJob("round-job", { status: "done" });
  store.markRunDistilled("rounds");
  await f.daemon.reconcile();
  assert.equal(relays().length, 2);
  assert.match(relays().at(-1).body, /第 2 轮/);
  assert.equal(store.listEventsSince(0, 500).filter((ev) => ev.kind === "run.distilled").length, 2);
});

test("first enable seeds the relay cursor past historical run.distilled events", async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-notify-seed-"));
  const bus = path.join(root, ".agent-bus");
  fs.mkdirSync(path.join(bus, "v2"), { recursive: true });
  const dbPath = path.join(bus, "v2", "state.sqlite");
  let store = new OrchStore(dbPath);
  store.upsertMember({ id: "pm", role: "产研主管", cli: "pi" });
  store.upsertMember({ id: "lead", role: "CEO", cli: "pi" });
  store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  store.createRun({ id: "old-run", title: "Old Run" });
  store.enqueueJob({ id: "old-job", run_id: "old-run", title: "Old", role: "dev" });
  store.claimJob("old-job", "dev");
  store.completeJob("old-job", { status: "done" });
  store.markRunDistilled("old-run");
  // Simulate an upgraded DB that predates the dedicated relay cursor.
  store.db.prepare("DELETE FROM notice_cursors WHERE name = 'delivery_relay'").run();
  store.close();

  const daemon = await orchFixture.standalone({
    projectRoot: root, busDir: bus, keepaliveEnabled: false,
    pebrelListFn: () => ({ ok: true, result: { panes: [] } }),
    pebrelSendFn: () => success, pebrelReadFn: () => success, pebrelWaitFn: () => success,
  });
  t.after(async () => {
    await daemon.stop();
    fs.rmSync(root, { recursive: true, force: true });
  });
  store = daemon.store;
  await daemon.reconcile();
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]")).length, 0, "historical events must not replay");
  assert.ok(store.getNoticeCursor("delivery_relay") >= store.latestSeq());

  store.createRun({ id: "new-run", title: "New Run" });
  store.enqueueJob({ id: "new-job", run_id: "new-run", title: "New", role: "dev" });
  store.claimJob("new-job", "dev");
  store.completeJob("new-job", { status: "done" });
  store.markRunDistilled("new-run");
  await daemon.reconcile();
  const fallback = store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[Run 完结提醒]"));
  assert.equal(fallback.filter((m) => m.body.includes("New Run")).length, 1);
  assert.equal(fallback.filter((m) => m.body.includes("Old Run")).length, 0, "old event stayed silent");
});

test("daemon turn-end escalation falls back to general human when the coordinator is offline", async (t) => {
  const f = await daemonFixture(t);
  f.bind("case-owner", 11, "review");
  f.daemon.store.upsertMember({ id: "lead", role: "CEO", cli: "pi" });
  f.daemon.store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  const { store } = f.daemon;
  await f.daemon.reconcile();
  store.createRun({ id: "esc-run", title: "Escalation" });
  job(store, "for-review", { run_id: "esc-run" });
  store.completeJob("for-review", { status: "review" });
  await f.daemon.reconcile();
  for (let n = 0; n < 3; n += 1) {
    const inbox = await f.mcp("case-owner", "team_inbox");
    const row = inbox.pending_obligations.find((c) => c.kind === "job_review");
    assert.ok(row?.turn_epoch);
    f.paneState(11, "running");
    await f.daemon.reconcile();
    f.paneState(11, "finished");
    await f.daemon.reconcile();
  }
  const row = store.db.prepare("SELECT state, failed_turns FROM obligations WHERE kind = 'job_review' AND subject_id = 'for-review'").get();
  assert.deepEqual({ ...row }, { state: "escalated", failed_turns: 3 });
  const human = store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[升级提醒]"));
  assert.equal(human.length, 1);
  assert.match(human[0].body, /for-review/);
  assert.match(human[0].body, /lead/);
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.kind === "alert").length, 0);
});

test("a discarded pane snapshot keeps settled false and defers run relay to pending instead of a false human fallback", async (t) => {
  const f = await daemonFixture(t);
  f.daemon.store.upsertMember({ id: "pm", role: "产研主管", cli: "pi" });
  f.daemon.store.upsertMember({ id: "lead", role: "CEO", cli: "pi", state: "offline" });
  f.daemon.store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  const { store } = f.daemon;
  f.list = () => ({ ok: false, error: { code: "pane_scan_unavailable" } });
  await f.daemon.reconcile();
  store.createRun({ id: "race-run", title: "Race Run" });
  job(store, "race-job", { run_id: "race-run" });
  store.claimJob("race-job", "dev");
  store.completeJob("race-job", { status: "done" });
  let first = true;
  f.list = async () => {
    if (first) {
      first = false;
      await f.http("/members", { id: "dev", role: "dev", cli: "pi", pane_id: 21, window_id: 1 });
    }
    return { ok: true, result: { panes: [{ pane_id: 21, task_state: "idle", state_change_seq: 1, agent: { session_id: "s21" } }] } };
  };
  await f.daemon.reconcile();
  store.markRunDistilled("race-run");
  assert.equal(store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[Run 完结提醒]")).length, 0,
  "discarded snapshot must not misclassify the offline row as confirmed");
  const pending = store.db.prepare("SELECT state, target_id FROM notice_routes WHERE dedupe_key = ?")
    .get("run-relay:race-run:1");
  assert.deepEqual({ ...pending }, { state: "pending", target_id: "lead" });
  f.list = () => ({ ok: true, result: { panes: [] } });
  await f.daemon.reconcile();
  await f.daemon.reconcile();
  assert.equal(store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[Run 完结提醒]") && m.body.includes("Race Run")).length, 1);
  assert.equal(store.db.prepare("SELECT state FROM notice_routes WHERE dedupe_key = ?")
    .get("run-relay:race-run:1").state, "sent");
});

test("an offline unbound target stays pending before the first complete scan and falls back only after detection", async (t) => {
  const f = await daemonFixture(t);
  f.daemon.store.upsertMember({ id: "pm", role: "产研主管", cli: "pi" });
  f.daemon.store.upsertMember({ id: "lead", role: "CEO", cli: "pi", state: "offline" });
  f.daemon.store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  const { store } = f.daemon;
  store.createRun({ id: "first-scan", title: "First Scan" });
  job(store, "first-job", { run_id: "first-scan" });
  store.claimJob("first-job", "dev");
  store.completeJob("first-job", { status: "done" });
  store.markRunDistilled("first-scan");
  assert.equal(store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[Run 完结提醒]")).length, 0,
  "no complete pane scan yet: persistent offline state waits for detection");
  assert.equal(store.db.prepare("SELECT state FROM notice_routes WHERE dedupe_key = ?")
    .get("run-relay:first-scan:1").state, "pending");
  f.list = () => ({ ok: true, result: { panes: [] } });
  await f.daemon.reconcile();
  const fallback = store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[Run 完结提醒]") && m.body.includes("First Scan"));
  assert.equal(fallback.length, 1);
  assert.equal(store.db.prepare("SELECT state FROM notice_routes WHERE dedupe_key = ?")
    .get("run-relay:first-scan:1").state, "sent");
});

test("null completion_round payloads never match legacy zero-round runs", async (t) => {
  const f = await daemonFixture(t);
  f.bind("lead", 11, "CEO");
  f.bind("pm", 10, "产研主管");
  const { store } = f.daemon;
  store.upsertMember({ id: "dev", role: "dev", cli: "pi" });
  await f.daemon.reconcile();
  const ts = new Date().toISOString();
  store.db.prepare(`INSERT INTO runs (id, title, goal, project_root, state, created_at, updated_at, completion_round, distilled_at)
    VALUES ('legacy-null', 'Legacy Null', '', 'x', 'done', ?, ?, 0, ?)`).run(ts, ts, ts);
  const legacyDone = store.getRun("legacy-null");
  store.withTx((emit) => emit("run.distilled", "run", "legacy-null", { ...legacyDone, completion_round: null }));
  store.db.prepare(`INSERT INTO runs (id, title, goal, project_root, state, created_at, updated_at, completion_round)
    VALUES ('legacy-finished', 'Legacy Finished', '', 'x', 'done', ?, ?, 0)`).run(ts, ts);
  const legacyFinished = store.getRun("legacy-finished");
  store.withTx((emit) => emit("run.finished", "run", "legacy-finished", { ...legacyFinished, completion_round: null }));
  await f.daemon.reconcile();
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[Run 完结接力]")).length, 0);
  assert.equal(store.listInbox("pm", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("[记忆蒸馏提醒]") && m.body.includes("Legacy Finished")).length, 0);
  assert.equal(store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("Legacy Null")).length, 0);
});

function storeFixture(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-notify-store-"));
  const store = new OrchStore(path.join(dir, "state.sqlite"));
  store.upsertMember({ id: "lead", role: "CEO", cli: "pi", is_coordinator: true });
  store.upsertMember({ id: "qa", role: "qa", cli: "pi" });
  store.ensureThread({ id: "job-thread", created_by: "lead" });
  t.after(() => {
    try { store.close(); } catch {}
    fs.rmSync(dir, { recursive: true, force: true });
  });
  return store;
}
function addEscalatedObligation(store, id, generation = "g1") {
  store.db.prepare(`INSERT INTO obligations
    (id, thread_id, member_id, kind, subject_id, generation, actions_json, escalation_target, state, failed_turns, created_at)
    VALUES (?, 'job-thread', 'dev', 'job_review', ?, ?, '["approve_review","request_rework"]', NULL, 'escalated', 3, ?)`)
    .run(id, id, generation, Date.now());
  return store.db.prepare("SELECT * FROM obligations WHERE id = ?").get(id);
}

test("escalation keeps the original route for online and busy targets and dedupes replay", (t) => {
  const store = storeFixture(t);
  let state = "online";
  const ledger = new TurnLedger(store, {
    escalate: (preferred) => preferred && store.getMember(preferred) ? preferred : "lead",
    deliverability: () => state,
  });
  const row = addEscalatedObligation(store, "ob-online");
  const body = "Obligation ob-online remains unresolved after 3 ended turns for dev.";
  const invoke = (target = row) => store.withTx((emit) => ledger.notifyEscalation(emit, target, body));
  invoke();
  invoke();
  state = "busy";
  const row2 = addEscalatedObligation(store, "ob-busy");
  invoke(row2);
  const toLead = store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.kind === "alert");
  assert.equal(toLead.length, 2, "online/busy target keeps the configured escalation route");
  assert.equal(store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[升级提醒]")).length, 0);
});

test("confirmed offline escalation writes one human summary and remains deduped across return-online", (t) => {
  const store = storeFixture(t);
  let state = "offline";
  const ledger = new TurnLedger(store, {
    escalate: () => "lead",
    deliverability: () => state,
  });
  const row = addEscalatedObligation(store, "ob-offline");
  const body = "Obligation ob-offline remains unresolved after 3 ended turns for dev.";
  const invoke = () => store.withTx((emit) => ledger.notifyEscalation(emit, row, body));
  invoke();
  const human = () => store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[升级提醒]"));
  assert.equal(human().length, 1);
  assert.match(human()[0].body, /ob-offline/);
  assert.match(human()[0].body, /lead/);
  assert.equal(human()[0].from_id, "scheduler:obligations");
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 }).length, 0);
  state = "online";
  invoke();
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 }).length, 0);
  assert.equal(human().length, 1, "return-online cannot send a second notice");
});

test("unknown escalation waits for a detection, then resolves either online or offline", (t) => {
  const store = storeFixture(t);
  let state = "unknown";
  const ledger = new TurnLedger(store, {
    escalate: () => "lead",
    deliverability: () => state,
  });
  const row = addEscalatedObligation(store, "ob-unknown");
  const body = "Obligation ob-unknown remains unresolved after 3 ended turns for dev.";
  (() => store.withTx((emit) => ledger.notifyEscalation(emit, row, body)))();
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 }).length, 0);
  assert.equal(store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[升级提醒]")).length, 0);
  assert.equal(store.db.prepare("SELECT state FROM notice_routes WHERE dedupe_key = ?")
    .get("obligation-escalated:ob-unknown:g1").state, "pending");

  state = "online";
  resolvePendingNotices(store, () => state);
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("ob-unknown")).length, 1);
  assert.equal(store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("[升级提醒]")).length, 0);

  state = "unknown";
  const row2 = addEscalatedObligation(store, "ob-unknown-offline", "g2");
  (() => store.withTx((emit) => ledger.notifyEscalation(emit, row2, "second escalation")))();
  assert.equal(store.db.prepare("SELECT state FROM notice_routes WHERE dedupe_key = ?")
    .get("obligation-escalated:ob-unknown-offline:g2").state, "pending");
  state = "offline";
  resolvePendingNotices(store, () => state);
  assert.equal(store.listThreadMessages("general", 100, "human")
    .filter((m) => m.to_id === "human" && m.body.includes("second escalation")).length, 1);
});

test("stale escalation rows are dropped after rework or fulfillment and protocol preferred routing is kept", (t) => {
  const store = storeFixture(t);
  let state = "unknown";
  const ledger = new TurnLedger(store, {
    escalate: (preferred) => preferred?.startsWith("role:")
      ? store.listMembers().find((m) => m.role === preferred.slice(5))?.id ?? "lead"
      : preferred && store.getMember(preferred) ? preferred : "lead",
    deliverability: () => state,
  });
  const row = addEscalatedObligation(store, "ob-stale");
  store.withTx((emit) => ledger.notifyEscalation(emit, row, "stale escalation"));
  assert.equal(store.db.prepare("SELECT state FROM notice_routes WHERE dedupe_key = ?")
    .get("obligation-escalated:ob-stale:g1").state, "pending");
  store.db.prepare("UPDATE obligations SET state = 'cancelled' WHERE id = 'ob-stale'").run();
  state = "online";
  resolvePendingNotices(store, () => state);
  assert.equal(store.db.prepare("SELECT state FROM notice_routes WHERE dedupe_key = ?")
    .get("obligation-escalated:ob-stale:g1").state, "stale");
  assert.equal(store.listInbox("lead", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("stale escalation")).length, 0);

  store.db.prepare(`INSERT INTO thread_protocols
    (thread_id, definition_json, participants_json, moderator, state, revision, entered_at, visits_json, paused)
    VALUES ('job-thread', '{"id":"p","escalation_target":"role:qa","context_mode":"sticky","initial":"s","terminals":["d"],"states":{"s":{"owner":"moderator","allowed_actions":["go"],"transitions":{"go":"d"}}}}', '{"lead":"moderator"}', 'lead', 's', 3, ?, '{}', 1)`)
    .run(Date.now());
  const protocolRow = store.db.prepare("SELECT * FROM thread_protocols WHERE thread_id = 'job-thread'").get();
  store.withTx((emit) => ledger.notifyEscalation(emit, { ...protocolRow, escalation_target: "role:qa" }, "protocol paused"));
  const qa = store.listInbox("qa", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("protocol paused"));
  assert.equal(qa.length, 1, "protocol-specified preferred escalation target is preserved");
  store.withTx((emit) => ledger.notifyEscalation(emit, { ...protocolRow, escalation_target: "role:qa" }, "protocol paused"));
  assert.equal(store.listInbox("qa", { statuses: ["queued", "delivered", "seen"], limit: 200 })
    .filter((m) => m.body.includes("protocol paused")).length, 1, "protocol replay is idempotent");
});
