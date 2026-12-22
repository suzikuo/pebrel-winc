import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

async function fixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-general-wake-"));
  const panes = new Map();
  const sends = [];
  let daemon;
  const ok = { ok: true };
  const controls = {
    sends,
    panes,
    root,
    bind(id, paneId, role = id) {
      panes.set(paneId, { pane_id: paneId, task_state: "idle", state_change_seq: 1,
        agent: { session_id: `session-${paneId}` } });
      daemon.store.upsertMember({ id, role, cli: "pi", pane_id: paneId });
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
  daemon = await orchFixture.standalone({
    projectRoot: root,
    keepaliveEnabled: false,
    pebrelListFn: () => ({ ok: true, result: { panes: [...panes.values()] } }),
    pebrelSendFn: (paneId, _windowId, text) => {
      sends.push({ paneId, text });
      return ok;
    },
    pebrelReadFn: () => ok,
    pebrelWaitFn: () => ok,
  });
  t.after(async () => {
    await daemon.stop();
    fs.rmSync(root, { recursive: true, force: true });
  });
  return controls;
}

function generalBroadcast(store, { from_id, body, kind = "chat", reply_to = null, recipients = ["lead"] }) {
  const message = store.sendMessage({ thread_id: "general", from_id, to_id: "all", kind, body, reply_to });
  store.db.prepare("UPDATE messages SET receipts_json = ? WHERE id = ?")
    .run(JSON.stringify(Object.fromEntries(recipients.map((id) => [id, "queued"]))), message.id);
  return store.getMessage(message.id);
}

function leadWakes(f) {
  return f.sends.filter(({ paneId }) => paneId === 1);
}

test("general direct chat from a member wakes Lead", async (t) => {
  const f = await fixture(t);
  f.bind("lead", 1, "lead");
  f.bind("dev", 2);
  const { store, reconcile } = f.daemon;

  const chat = await f.mcp("dev", "team_send", { to: "lead", body: "general 直发 chat" });
  assert.equal(chat.ok, true);
  assert.equal(chat.message.to_id, "lead");
  await reconcile();
  assert.equal(leadWakes(f).length, 1);
  assert.match(leadWakes(f)[0].text, new RegExp(chat.message.id));
  assert.equal(store.getMessage(chat.message.id).status, "delivered");
});

test("general direct chat also wakes another coordinator seat", async (t) => {
  const f = await fixture(t);
  f.bind("chair", 1, "chair");
  f.daemon.store.upsertMember({ id: "chair", is_coordinator: true });
  f.bind("dev", 2);
  const { reconcile } = f.daemon;

  const chat = await f.mcp("dev", "team_send", { to: "chair", body: "general 直发协调席" });
  assert.equal(chat.ok, true);
  await reconcile();
  assert.equal(leadWakes(f).length, 1);
  assert.match(leadWakes(f)[0].text, new RegExp(chat.message.id));
});

test("general direct reply from a member wakes Lead", async (t) => {
  const f = await fixture(t);
  f.bind("lead", 1, "lead");
  f.bind("dev", 2);
  const { store, reconcile } = f.daemon;
  const parent = store.sendMessage({ thread_id: "general", from_id: "lead", to_id: "dev", kind: "chat", body: "请回复" });

  const reply = await f.mcp("dev", "team_send", { to: "lead", kind: "reply", reply_to: parent.id, body: "general 直发 reply" });
  assert.equal(reply.ok, true);
  assert.equal(reply.message.kind, "reply");
  assert.equal(reply.message.to_id, "lead");
  await reconcile();
  assert.equal(leadWakes(f).length, 1);
  assert.match(leadWakes(f)[0].text, new RegExp(reply.message.id));
  assert.equal(store.getMessage(reply.message.id).status, "delivered");
});

test("general reply to a Lead broadcast addresses the original author and wakes Lead", async (t) => {
  const f = await fixture(t);
  f.bind("lead", 1, "lead");
  f.bind("dev", 2);
  const { store, reconcile } = f.daemon;
  const broadcast = store.sendMessage({ thread_id: "general", from_id: "lead", to_id: "all", kind: "chat", body: "全员同步" });

  const reply = await f.mcp("dev", "team_send", { to: broadcast.from_id, kind: "reply", reply_to: broadcast.id, body: "收到" });
  assert.equal(reply.ok, true);
  assert.equal(reply.message.to_id, "lead", "a group reply is addressed to the stored original author");
  assert.equal(reply.message.reply_to, broadcast.id);
  assert.equal(reply.message.thread_id, "general");
  await reconcile();
  assert.equal(leadWakes(f).length, 1);
  assert.match(leadWakes(f)[0].text, new RegExp(reply.message.id));
});

test("same-channel reply to Lead wakes from the stored author even when the row is a broadcast", async (t) => {
  const f = await fixture(t);
  f.bind("lead", 1, "lead");
  f.bind("dev", 2);
  const { store, reconcile } = f.daemon;
  const original = store.sendMessage({ thread_id: "general", from_id: "lead", to_id: "all", kind: "chat", body: "请确认" });
  const reply = generalBroadcast(store, { from_id: "dev", kind: "reply", reply_to: original.id, body: "确认" });
  assert.equal(reply.to_id, "all");
  assert.equal(store.getMessage(original.id).from_id, "lead");
  await reconcile();
  assert.equal(leadWakes(f).length, 1);
  assert.match(leadWakes(f)[0].text, new RegExp(reply.id));
});

test("non-direct general chatter, broadcasts, @text and invalid reply targets never wake Lead", async (t) => {
  const f = await fixture(t);
  f.bind("lead", 1, "lead");
  f.bind("dev", 2);
  f.bind("qa", 3);
  const { store, reconcile } = f.daemon;

  const broadcast = generalBroadcast(store, { from_id: "dev", body: "@lead 无目标广播" });
  const peerChat = store.sendMessage({ thread_id: "general", from_id: "dev", to_id: "qa", kind: "chat", body: "@lead 成员间聊天" });
  const otherAuthored = store.sendMessage({ thread_id: "general", from_id: "qa", to_id: "all", kind: "chat", body: "qa broadcast" });
  const replyToPeer = generalBroadcast(store, { from_id: "dev", kind: "reply", reply_to: otherAuthored.id, body: "回复他人消息" });
  const missingTarget = generalBroadcast(store, { from_id: "dev", kind: "reply", reply_to: "msg_missing_target", body: "原消息缺失" });
  store.ensureThread({ id: "group" });
  const crossThreadOriginal = store.sendMessage({ thread_id: "group", from_id: "lead", to_id: "all", kind: "chat", body: "其他线程" });
  const crossThreadReply = generalBroadcast(store, { from_id: "dev", kind: "reply", reply_to: crossThreadOriginal.id, body: "跨线程回复" });

  await reconcile();
  assert.equal(leadWakes(f).length, 0, "only direct or same-thread replies to Lead may wake Lead");
  const queuedForLead = [broadcast, replyToPeer, missingTarget, crossThreadReply];
  for (const message of queuedForLead) {
    assert.equal(store.getMessage(message.id).status, "queued", `${message.id} remains in the manual inbox`);
  }
  assert.notEqual(peerChat.to_id, "lead");

  const direct = await f.mcp("dev", "team_send", { to: "lead", body: "真正的直发" });
  await reconcile();
  assert.equal(leadWakes(f).length, 1, "filtering only blocks non-direct chatter");
  assert.match(leadWakes(f)[0].text, new RegExp(direct.message.id));
  for (const message of queuedForLead) {
    assert.equal(store.getMessage(message.id).status, "queued", `${message.id} is still not drained by a direct wake`);
  }
});
