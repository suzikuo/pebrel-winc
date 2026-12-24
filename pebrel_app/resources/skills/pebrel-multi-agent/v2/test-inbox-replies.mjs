import assert from "node:assert/strict";
import path from "node:path";
import { test } from "node:test";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const fixture = useOrchTestFixture();

test("team_send corrects an older sender's reply target in the active run", async () => {
  const daemon = await fixture.standalone({ projectRoot: path.join(fixture.root, "reply"), enablePebrel: false });
  const { store, meta } = daemon;
  store.upsertMember({ id: "dev" });
  store.upsertMember({ id: "qa" });
  store.createRun({ id: "replies", title: "Reply target regression" });
  const thread = store.ensureThread({ id: "run:replies", run_id: "replies", kind: "run" }).id;
  const older = store.sendMessage({ thread_id: thread, from_id: "qa", to_id: "dev", body: "Earlier question" });
  const wake = store.sendMessage({ thread_id: thread, from_id: "human", to_id: "dev", body: "Current request" });
  const turn = store.db.prepare(`INSERT INTO turns (thread_id, member_id, session_id, start_seq, started_at)
    VALUES (?, 'dev', 'current-session', 1, ?)`).run(thread, Date.now());
  store.db.prepare("INSERT INTO turn_wake_messages (turn_epoch, message_id) VALUES (?, ?)").run(turn.lastInsertRowid, wake.id);

  async function call(name, args) {
    const response = await fetch(`${meta.url}/mcp?member=dev`, { method: "POST",
      headers: { Authorization: `Bearer ${meta.token}`, "Content-Type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call",
        params: { name, arguments: args } }) });
    assert.equal(response.status, 200);
    const { result } = await response.json();
    assert.equal(result.isError, false);
    return JSON.parse(result.content[0].text);
  }

  const send = (to, reply_to) => call("team_send", { to, body: "Reply", reply_to });

  let unreadChecks = 0;
  const unreadInboxCount = store.unreadInboxCount.bind(store);
  store.unreadInboxCount = memberId => {
    ++unreadChecks;
    return unreadInboxCount(memberId);
  };
  await call("config_show", {});
  assert.equal(unreadChecks, 0);

  const corrected = await send("human", older.id);
  assert.equal(unreadChecks, 1);
  assert.equal(corrected.message.thread_id, thread);
  assert.equal(corrected.message.reply_to, wake.id);
  assert.equal(corrected.unread_inbox_count, 1);
  assert.match(corrected.unread_hint, /team_inbox/);
  assert.equal(store.getMessage(older.id).status, "queued");
  assert.equal((await send("human", "missing-id")).message.reply_to, wake.id);
  assert.equal((await send("human", wake.id)).message.reply_to, wake.id);
  assert.equal((await send("human")).message.reply_to, wake.id);

  const valid = await send("qa", older.id);
  assert.equal(valid.message.reply_to, older.id);
  assert.equal(Object.hasOwn(valid, "unread_inbox_count"), false);
  assert.equal(Object.hasOwn(valid, "unread_hint"), false);
});
