// Chat undo-send: recall of own messages, queue withdrawal, and interrupting
// only the still-active turn that consumed the recalled message.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

async function fixture(t, options = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-undo-"));
  const panes = new Map();
  const sends = [];
  const keys = [];
  let now = Date.now();
  let daemon;
  const controls = {
    advance: (ms) => { now += ms; },
    sends,
    keys,
    panes,
    root,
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
    async http(api, body, method = body === undefined ? "GET" : "POST") {
      const res = await fetch(`${daemon.meta.url}${api}`, {
        method,
        headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      });
      return { status: res.status, body: await res.json() };
    },
    get daemon() { return daemon; },
  };
  daemon = await orchFixture.standalone({
    projectRoot: root,
    keepaliveEnabled: false,
    nowFn: () => now,
    pebrelListFn: () => ({ ok: true, result: { panes: [...panes.values()] } }),
    pebrelSendFn: (paneId, _windowId, text) => {
      sends.push({ paneId, text });
      return { ok: true };
    },
    pebrelSendKeyFn: (paneId, _windowId, key) => {
      keys.push({ paneId, key });
      return { ok: true };
    },
    pebrelReadFn: () => ({ ok: true }),
    pebrelWaitFn: () => ({ ok: true }),
    ...options,
  });
  t.after(async () => {
    await daemon?.stop();
    fs.rmSync(root, { recursive: true, force: true });
  });
  return controls;
}

const human = (store, to_id, body = "请处理") =>
  store.sendMessage({ from_id: "human", to_id, body, thread_id: "general" });

test("revoke withdraws a queued message, is idempotent and rejects non-human messages", async t => {
  const f = await fixture(t);
  const { store } = f.daemon;
  f.bind("dev", 7);
  const queued = human(store, "dev", "还没送达");
  const forbidden = store.sendMessage({ from_id: "dev", to_id: "human", body: "成员消息" });

  const denied = await f.http(`/messages/${forbidden.id}/revoke`, { actor_id: "human" });
  assert.equal(denied.status, 403);
  assert.equal(denied.body.error, "revoke_forbidden");
  assert.equal(store.getMessage(forbidden.id).revoked_at, null);

  const first = await f.http(`/messages/${queued.id}/revoke`, { actor_id: "human" });
  assert.equal(first.status, 200);
  assert.equal(first.body.ok, true);
  assert.equal(first.body.message.status, "revoked");
  assert.ok(first.body.message.revoked_at);
  assert.deepEqual(first.body.result.outcomes, [{ member_id: "dev", outcome: "revoked" }]);

  // Repeated clicks return the recorded result and never re-deliver.
  const again = await f.http(`/messages/${queued.id}/revoke`, { actor_id: "human" });
  assert.equal(again.status, 200);
  assert.equal(again.body.idempotent, true);
  assert.deepEqual(again.body.result.outcomes, [{ member_id: "dev", outcome: "revoked" }]);

  await f.daemon.reconcile();
  assert.equal(f.sends.length, 0, "recalled message must leave the delivery queue");
  assert.equal(store.getMessage(queued.id).status, "revoked");
});

test("broadcast revoke withdraws queued recipients and interrupts the member already running it", async t => {
  const f = await fixture(t);
  const { store } = f.daemon;
  // dev is bound to no live pane, so its receipt stays queued while pm starts.
  store.upsertMember({ id: "dev", role: "dev", cli: "pi", state: "offline", pane_id: null });
  f.bind("pm", 8);
  const broadcast = human(store, "all", "@dev @pm 一起看下");
  assert.equal(store.getMessage(broadcast.id).receipts_json, JSON.stringify({ dev: "queued", pm: "queued" }));

  // Only pm receives and starts the turn before the recall lands.
  await f.daemon.reconcile();
  const receipts = JSON.parse(store.getMessage(broadcast.id).receipts_json);
  assert.equal(receipts.pm, "delivered");
  f.paneState(8, "running");
  await f.daemon.reconcile();
  const turns = store.db.prepare("SELECT * FROM turns WHERE member_id = 'pm' AND ended_at IS NULL").all();
  assert.equal(turns.length, 1);

  const response = await f.http(`/messages/${broadcast.id}/revoke`, { actor_id: "human" });
  assert.equal(response.status, 200);
  const outcomes = response.body.result.outcomes;
  const byMember = Object.fromEntries(outcomes.map((entry) => [entry.member_id, entry]));
  assert.equal(byMember.dev.outcome, "revoked");
  assert.equal(byMember.pm.outcome, "stop_requested");
  assert.equal(byMember.pm.via, "pane_key");
  assert.deepEqual(f.keys, [{ paneId: 8, key: "escape" }]);
  const saved = store.getMessage(broadcast.id);
  const savedReceipts = JSON.parse(saved.receipts_json);
  assert.equal(savedReceipts.dev, "revoked");
  assert.equal(savedReceipts.pm, "delivered", "delivered receipts keep their state; the outcome lives in revoke_json");
  assert.ok(saved.revoked_at);
  assert.equal(JSON.parse(saved.revoke_json).outcomes.length, 2);

  // Second click must not send another interrupt.
  const repeat = await f.http(`/messages/${broadcast.id}/revoke`, { actor_id: "human" });
  assert.equal(repeat.body.idempotent, true);
  assert.equal(f.keys.length, 1);
});

test("rpc seat interrupt reuses agent-session cancel with the turn's session identity", async t => {
  const calls = [];
  const pane = { member_id: "lead", pane_id: null, rpc_session: "rpc-1", task_state: "idle",
    state_change_seq: 3, agent: { session_id: "ctx-1" } };
  const f = await fixture(t, {
    agentSessions: {
      wantsRpc: () => true,
      decorate: async () => [pane],
      watchTurns: () => {},
      command: async (memberId, action, input) => {
        calls.push({ memberId, action, ...input });
        return action === "cancel" ? { ok: true, session: { ...pane, rpc_session: "rpc-1" } } : { ok: true };
      },
    },
  });
  const { store } = f.daemon;
  store.upsertMember({ id: "lead", role: "lead", cli: "pi", state: "idle", pane_id: null });
  store.headless.add("lead");
  const message = human(store, "lead", "请立即处理");
  await f.daemon.reconcile();
  const turn = store.db.prepare("SELECT * FROM turns WHERE member_id = 'lead' AND ended_at IS NULL").get();
  assert.ok(turn, "turn started for headless lead");
  calls.length = 0;

  const response = await f.http(`/messages/${message.id}/revoke`, { actor_id: "human" });
  assert.equal(response.body.result.outcomes[0].outcome, "stop_requested");
  assert.equal(response.body.result.outcomes[0].via, "agent_session");
  const cancel = calls.find((call) => call.action === "cancel");
  assert.ok(cancel, "agent session cancel was invoked");
  assert.equal(cancel.memberId, "lead");
  assert.equal(cancel.id, "rpc-1");
  assert.equal(cancel.expected_seq, pane.state_change_seq);
});

test("recall avoids unrelated turns and reports completed or failed interrupts truthfully", async t => {
  const f = await fixture(t, {
    pebrelSendKeyFn: (paneId, _windowId, key) => {
      f.keys.push({ paneId, key });
      return { ok: false, error: "send_key_failed" };
    },
  });
  const { store } = f.daemon;
  f.bind("dev", 7);
  // A member with an active turn in a different thread: not interrupted.
  store.sendMessage({ from_id: "human", to_id: "dev", body: "旧任务", thread_id: "general" });
  await f.daemon.reconcile();
  f.paneState(7, "running");
  await f.daemon.reconcile();
  assert.equal(store.db.prepare("SELECT count(*) AS n FROM turns WHERE member_id = 'dev' AND ended_at IS NULL").get().n, 1);
  store.ensureThread({ id: "topic-2", title: "别的会话", kind: "team", created_by: "human" });
  const otherThread = store.sendMessage({ from_id: "human", to_id: "dev", body: "别处消息", thread_id: "topic-2" });
  store.db.prepare("UPDATE messages SET status = 'delivered' WHERE id = ?").run(otherThread.id);
  const unrelated = await f.http(`/messages/${otherThread.id}/revoke`, { actor_id: "human" });
  assert.equal(unrelated.body.result.outcomes[0].outcome, "completed");
  assert.equal(unrelated.body.result.outcomes[0].detail, "unrelated_turn");
  assert.equal(f.keys.length, 0);

  // A delivered message whose turn already ended is reported as completed.
  const done = store.sendMessage({ from_id: "human", to_id: "dev", body: "已结束" });
  store.db.prepare("UPDATE messages SET status = 'seen' WHERE id = ?").run(done.id);
  store.db.prepare("UPDATE turns SET ended_at = ? WHERE member_id = 'dev' AND ended_at IS NULL").run(Date.now());
  const ended = await f.http(`/messages/${done.id}/revoke`, { actor_id: "human" });
  assert.equal(ended.body.result.outcomes[0].outcome, "completed");
  assert.equal(ended.body.result.outcomes[0].detail, "turn_ended");

  // A failed interrupt is recorded as stop_failed, not as stopped.
  f.paneState(7, "idle");
  await f.daemon.reconcile();
  const fresh = store.sendMessage({ from_id: "human", to_id: "dev", body: "新任务" });
  await f.daemon.reconcile();
  f.paneState(7, "running");
  await f.daemon.reconcile();
  const failed = await f.http(`/messages/${fresh.id}/revoke`, { actor_id: "human" });
  const outcome = failed.body.result.outcomes[0];
  assert.equal(outcome.outcome, "stop_failed");
  assert.equal(outcome.detail, "send_key_failed");
  assert.equal(f.keys.length, 1);
  assert.ok(store.getMessage(fresh.id).revoked_at, "recall state is kept even when the interrupt fails");
});

test("concurrent recalls claim once, withdraw the queue first, and never duplicate interrupts", async t => {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  let interruptCalls = 0;
  const f = await fixture(t, {
    pebrelSendKeyFn: async (paneId, _windowId, key) => {
      interruptCalls += 1;
      await gate;
      f.keys.push({ paneId, key });
      return { ok: true };
    },
  });
  const { store } = f.daemon;
  store.upsertMember({ id: "dev", role: "dev", cli: "pi", state: "offline", pane_id: null });
  f.bind("pm", 8);
  const broadcast = human(store, "all", "@dev @pm 一起看下");
  await f.daemon.reconcile();
  const sendsBefore = f.sends.length;
  f.paneState(8, "running");
  await f.daemon.reconcile();

  const first = f.http(`/messages/${broadcast.id}/revoke`, { actor_id: "human" });
  const second = f.http(`/messages/${broadcast.id}/revoke`, { actor_id: "human" });
  await new Promise((resolve) => setTimeout(resolve, 40));

  // The atomic claim already withdrew queued dev and left pm pending interrupt.
  const during = store.getMessage(broadcast.id);
  assert.ok(during.revoked_at);
  assert.equal(JSON.parse(during.receipts_json).dev, "revoked");
  assert.equal(JSON.parse(during.receipts_json).pm, "delivered");
  const pendingOutcomes = JSON.parse(during.revoke_json).outcomes;
  assert.equal(pendingOutcomes.find((entry) => entry.member_id === "dev").outcome, "revoked");
  assert.equal(pendingOutcomes.find((entry) => entry.member_id === "pm").outcome, "stop_pending");
  const due = store.db.prepare("SELECT count(*) AS n FROM delivery_work WHERE item_id = ?").get(broadcast.id);
  assert.equal(due.n, 0, "queued recipient is out of the delivery view before interrupts finish");
  await f.daemon.reconcile();
  assert.equal(f.sends.length, sendsBefore, "no delivery race while recall is interrupting a running turn");
  assert.equal(interruptCalls, 1, "only the claim winner issues one interrupt");

  release();
  const [r1, r2] = await Promise.all([first, second]);
  assert.equal(r1.status, 200);
  assert.equal(r2.status, 200);
  assert.equal(interruptCalls, 1);
  for (const response of [r1, r2]) {
    const byMember = Object.fromEntries(response.body.result.outcomes.map((entry) => [entry.member_id, entry]));
    assert.equal(byMember.dev.outcome, "revoked");
    assert.equal(byMember.pm.outcome, "stop_requested");
    assert.equal(byMember.pm.via, "pane_key");
  }
  assert.equal(f.keys.length, 1);
});

test("old message recall never interrupts a replacement turn in the same thread", async t => {
  const f = await fixture(t);
  const { store } = f.daemon;
  f.bind("dev", 7);
  const first = human(store, "dev", "第一件事");
  await f.daemon.reconcile();
  f.paneState(7, "running");
  await f.daemon.reconcile();
  const firstTurn = store.db.prepare("SELECT * FROM turns WHERE member_id = 'dev' AND ended_at IS NULL").get();
  assert.ok(firstTurn);

  f.paneState(7, "idle");
  await f.daemon.reconcile();
  const second = human(store, "dev", "第二件事");
  await f.daemon.reconcile();
  f.paneState(7, "running");
  await f.daemon.reconcile();
  const secondTurn = store.db.prepare("SELECT * FROM turns WHERE member_id = 'dev' AND ended_at IS NULL").get();
  assert.ok(secondTurn);
  assert.notEqual(secondTurn.turn_epoch, firstTurn.turn_epoch);

  const revokedOld = await f.http(`/messages/${first.id}/revoke`, { actor_id: "human" });
  const oldOutcome = revokedOld.body.result.outcomes[0];
  assert.equal(oldOutcome.outcome, "completed");
  assert.ok(["turn_ended", "unrelated_turn"].includes(oldOutcome.detail));
  assert.equal(f.keys.length, 0, "replacement turn is untouched");
  assert.equal(store.db.prepare("SELECT count(*) AS n FROM turns WHERE member_id = 'dev' AND ended_at IS NULL").get().n, 1);

  const revokedCurrent = await f.http(`/messages/${second.id}/revoke`, { actor_id: "human" });
  assert.equal(revokedCurrent.body.result.outcomes[0].outcome, "stop_requested");
  assert.equal(f.keys.length, 1);
});

test("recall requires a durable message-turn association before interrupting", async t => {
  const f = await fixture(t);
  const { store } = f.daemon;
  f.bind("dev", 7);
  const message = human(store, "dev", "请立即处理");
  await f.daemon.reconcile();
  f.paneState(7, "running");
  await f.daemon.reconcile();

  // Without a durable wake association the active turn could belong to anything.
  const original = store.db.prepare("SELECT * FROM turn_wake_messages WHERE message_id = ?").get(message.id);
  assert.ok(original, "turn start recorded the message association");
  store.db.prepare("DELETE FROM turn_wake_messages WHERE message_id = ?").run(message.id);
  const unassociated = await f.http(`/messages/${message.id}/revoke`, { actor_id: "human" });
  assert.equal(unassociated.body.result.outcomes[0].outcome, "completed");
  assert.equal(unassociated.body.result.outcomes[0].detail, "unrelated_turn");
  assert.equal(f.keys.length, 0, "no Escape without a verifiable message-turn binding");
});

test("recall refuses Escape when the live pane session no longer matches the turn", async t => {
  const f = await fixture(t);
  const { store } = f.daemon;
  f.bind("dev", 7);
  const message = human(store, "dev", "请立即处理");
  await f.daemon.reconcile();
  f.paneState(7, "running");
  await f.daemon.reconcile();

  f.panes.get(7).agent.session_id = "session-replaced";
  const stale = await f.http(`/messages/${message.id}/revoke`, { actor_id: "human" });
  assert.equal(stale.body.result.outcomes[0].outcome, "completed");
  assert.equal(stale.body.result.outcomes[0].detail, "stale_turn_session");
  assert.equal(f.keys.length, 0, "no Escape after the pane switched sessions");
});

test("recall reports pane_unavailable without sending Escape to a vanished pane", async t => {
  const f = await fixture(t);
  const { store } = f.daemon;
  f.bind("dev", 7);
  const message = human(store, "dev", "请立即处理");
  await f.daemon.reconcile();
  f.paneState(7, "running");
  await f.daemon.reconcile();

  f.panes.delete(7);
  const missing = await f.http(`/messages/${message.id}/revoke`, { actor_id: "human" });
  assert.equal(missing.body.result.outcomes[0].outcome, "completed");
  assert.equal(missing.body.result.outcomes[0].detail, "pane_unavailable");
  assert.equal(f.keys.length, 0);
});

test("recall drops a later running-turn injection from a stale wake snapshot", async t => {
  const pane = { member_id: "lead", pane_id: null, rpc_session: "rpc-1", task_state: "idle",
    state_change_seq: 3, agent: { session_id: "ctx-1" } };
  const injectCalls = [];
  let releaseFirst;
  const firstGate = new Promise((resolve) => { releaseFirst = resolve; });
  const f = await fixture(t, {
    agentSessions: {
      wantsRpc: () => true,
      decorate: async () => [pane],
      watchTurns: () => {},
      command: async (memberId, action, input) => {
        if (action === "deliver_running") {
          injectCalls.push({ memberId, ...input });
          return injectCalls.length === 1 ? firstGate : { ok: true };
        }
        return { ok: true, session: { ...pane } };
      },
    },
  });
  const { store } = f.daemon;
  store.upsertMember({ id: "lead", role: "lead", cli: "pi", state: "idle", pane_id: null });
  store.headless.add("lead");
  human(store, "lead", "先开始一轮");
  await f.daemon.reconcile();
  assert.ok(store.db.prepare("SELECT 1 FROM turns WHERE member_id = 'lead' AND ended_at IS NULL").get());
  pane.task_state = "running";
  pane.state_change_seq += 1;

  human(store, "lead", "第一条插队");
  const second = human(store, "lead", "第二条随后撤销");
  const scanning = f.daemon.reconcile();
  while (injectCalls.length < 1) await new Promise((resolve) => setTimeout(resolve, 5));
  const revoked = await f.http(`/messages/${second.id}/revoke`, { actor_id: "human" });
  assert.equal(revoked.status, 200);
  assert.equal(revoked.body.result.outcomes[0].outcome, "revoked");
  releaseFirst({ ok: true });
  await scanning;

  assert.equal(injectCalls.length, 1, "a recalled item from the batch must not reach the running Pi");
  assert.match(injectCalls[0].text, /第一条插队/);
  assert.ok(!injectCalls.some((call) => call.text.includes("第二条随后撤销")));
  assert.equal(store.getMessage(second.id).status, "revoked");
});

test("recall waits for an in-flight running-turn delivery and records its real result", async t => {
  const pane = { member_id: "lead", pane_id: null, rpc_session: "rpc-1", task_state: "idle",
    state_change_seq: 3, agent: { session_id: "ctx-1" } };
  const injectCalls = [];
  const cancelCalls = [];
  let releaseInject;
  const gate = new Promise((resolve) => { releaseInject = resolve; });
  const f = await fixture(t, {
    agentSessions: {
      wantsRpc: () => true,
      decorate: async () => [pane],
      watchTurns: () => {},
      command: async (memberId, action, input) => {
        if (action === "deliver_running") {
          injectCalls.push({ memberId, ...input });
          return gate;
        }
        if (action === "cancel") {
          cancelCalls.push({ memberId, ...input });
          return { ok: true, session: { ...pane } };
        }
        return { ok: true, session: { ...pane } };
      },
    },
  });
  const { store } = f.daemon;
  store.upsertMember({ id: "lead", role: "lead", cli: "pi", state: "idle", pane_id: null });
  store.headless.add("lead");
  human(store, "lead", "先开始一轮");
  await f.daemon.reconcile();
  assert.ok(store.db.prepare("SELECT 1 FROM turns WHERE member_id = 'lead' AND ended_at IS NULL").get());
  pane.task_state = "running";
  pane.state_change_seq += 1;

  const message = human(store, "lead", "正在投递时撤销");
  const scanning = f.daemon.reconcile();
  while (injectCalls.length < 1) await new Promise((resolve) => setTimeout(resolve, 5));
  const revoking = f.http(`/messages/${message.id}/revoke`, { actor_id: "human" });
  await new Promise((resolve) => setTimeout(resolve, 20));

  const during = store.getMessage(message.id);
  assert.ok(during.revoked_at, "the claim is persisted before the in-flight RPC returns");
  assert.equal(JSON.parse(during.revoke_json).outcomes[0].outcome, "stop_pending");
  assert.equal(JSON.parse(during.revoke_json).outcomes[0].detail, "delivery_in_flight");
  assert.equal(store.db.prepare("SELECT count(*) AS n FROM delivery_work WHERE item_id = ?").get(message.id).n, 0);

  releaseInject({ ok: true });
  await scanning;
  const revoked = await revoking;
  assert.equal(revoked.status, 200);
  const outcome = revoked.body.result.outcomes[0];
  assert.equal(outcome.outcome, "stop_requested");
  assert.equal(outcome.via, "agent_session");
  assert.equal(injectCalls.length, 1, "the message is delivered exactly once");
  assert.equal(cancelCalls.length, 1, "the actual delivery is interrupted through its verified turn");
  const saved = store.getMessage(message.id);
  assert.ok(saved.revoked_at);
  assert.equal(saved.status, "delivered", "the real delivery result replaces the provisional tombstone");
  assert.equal(JSON.parse(saved.revoke_json).outcomes[0].outcome, "stop_requested");
});
