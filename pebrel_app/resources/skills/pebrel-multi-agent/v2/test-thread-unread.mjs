import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { OrchStore } from "./db.mjs";

function storeFixture(t, { reopen = false } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-unread-"));
  const dbPath = path.join(dir, "bus.sqlite");
  const store = new OrchStore(dbPath);
  store.upsertMember({ id: "lead", role: "lead", cli: "pi" });
  store.upsertMember({ id: "pm", role: "pm", cli: "pi" });
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return { dir, dbPath, store, reopen: () => new OrchStore(dbPath) };
}

const human = (thread_id, body, extra = {}) =>
  ({ thread_id, from_id: "human", to_id: "all", body, ...extra });
const agent = (thread_id, from_id, to_id, body, extra = {}) =>
  ({ thread_id, from_id, to_id, body, ...extra });

test("unread counts exclude self messages and clear at the read cursor", (t) => {
  const { store } = storeFixture(t);
  store.sendMessage(human("general", "hello team"));
  assert.equal(store.unreadCount("general", "human"), 0, "own messages never count");
  store.sendMessage(agent("general", "lead", "human", "on it"));
  store.sendMessage(agent("general", "pm", "human", "me too"));
  assert.equal(store.unreadCount("general", "human"), 2);
  const thread = store.listThreads().find((row) => row.id === "general");
  assert.equal(thread.unread_count, 2);

  // Marking read advances to the newest message and zeroes the badge.
  const cursor = store.markThreadRead({ thread_id: "general", member_id: "human" });
  assert.equal(cursor.unread_count, 0);
  assert.ok(cursor.last_rowid > 0);
  assert.equal(store.listThreads().find((row) => row.id === "general").unread_count, 0);

  // Only messages newer than the cursor count again.
  store.sendMessage(agent("general", "lead", "human", "next"));
  assert.equal(store.unreadCount("general", "human"), 1);
});

test("unread is isolated per channel and per member", (t) => {
  const { store } = storeFixture(t);
  store.ensureThread({ id: "alpha", title: "Alpha", created_by: "human" });
  store.ensureThread({ id: "beta", title: "Beta", created_by: "human" });
  store.sendMessage(agent("alpha", "lead", "human", "alpha unread"));
  store.sendMessage(agent("beta", "lead", "human", "beta unread"));
  assert.equal(store.unreadCount("alpha", "human"), 1);
  assert.equal(store.unreadCount("beta", "human"), 1);
  store.markThreadRead({ thread_id: "alpha", member_id: "human" });
  assert.equal(store.unreadCount("alpha", "human"), 0);
  assert.equal(store.unreadCount("beta", "human"), 1, "reading one channel leaves the other untouched");

  // Another member keeps an independent cursor in the same channel.
  store.sendMessage(agent("beta", "lead", "pm", "for pm"));
  assert.equal(store.unreadCount("beta", "pm"), 1);
  assert.equal(store.unreadCount("beta", "human"), 1, "a message addressed to pm is not unread for the human");
  store.markThreadRead({ thread_id: "beta", member_id: "pm" });
  assert.equal(store.unreadCount("beta", "pm"), 0);
  assert.equal(store.unreadCount("beta", "human"), 1, "a message addressed to pm is not unread for the human");
});

test("broadcasts with receipts count once for the human and never regress", (t) => {
  const { store } = storeFixture(t);
  store.sendMessage(human("general", "@all standup now"));
  const broadcast = store.listThreadMessages("general").at(-1);
  assert.equal(broadcast.to_id, "all");
  assert.equal(store.unreadCount("general", "human"), 0, "the human's own broadcast is not unread");
  store.sendMessage(agent("general", "lead", "all", "broadcast to all"));
  assert.equal(store.unreadCount("general", "human"), 1);

  const first = store.markThreadRead({ thread_id: "general", member_id: "human" });
  // A stale client pinning an older rowid cannot move the cursor backwards.
  const stale = store.markThreadRead({ thread_id: "general", member_id: "human", upto_rowid: 1 });
  assert.equal(stale.last_rowid, first.last_rowid);
  assert.equal(store.unreadCount("general", "human"), 0);
});

test("cursor survives reopen so refresh and reconnect keep the same count", (t) => {
  const { store, reopen } = storeFixture(t);
  store.sendMessage(agent("general", "lead", "human", "one"));
  store.sendMessage(agent("general", "lead", "human", "two"));
  const cursor = store.markThreadRead({ thread_id: "general", member_id: "human" });
  store.sendMessage(agent("general", "lead", "human", "three"));
  assert.equal(store.unreadCount("general", "human"), 1);

  const reopened = reopen();
  try {
    assert.equal(reopened.threadReadCursor("general", "human").last_rowid, cursor.last_rowid);
    assert.equal(reopened.unreadCount("general", "human"), 1);
    assert.equal(reopened.listThreads().find((row) => row.id === "general").unread_count, 1);
    // Repeated reads are idempotent.
    assert.equal(reopened.markThreadRead({ thread_id: "general", member_id: "human" }).unread_count, 0);
    assert.equal(reopened.unreadCount("general", "human"), 0);
  } finally {
    reopened.close?.();
  }
});

test("pagination and repeated syncs do not inflate the unread count", (t) => {
  const { store } = storeFixture(t);
  for (let i = 0; i < 6; i += 1) store.sendMessage(agent("general", "lead", "human", `m${i}`));
  const firstPage = store.listMessagePage({ limit: 3 });
  assert.equal(firstPage.messages.length, 3);
  assert.equal(store.unreadCount("general", "human"), 6, "paging through history is not reading it");
  const secondPage = store.listMessagePage({ limit: 3, beforeId: firstPage.next_before_id });
  assert.equal(secondPage.messages.length, 3);
  // Snapshot polls and thread lists are read-only: they never change the count.
  store.snapshot();
  store.listThreads();
  assert.equal(store.unreadCount("general", "human"), 6);
  // Marking read pins to the newest rendered row and stays stable across polls.
  store.markThreadRead({ thread_id: "general", member_id: "human" });
  store.snapshot();
  store.listThreads();
  assert.equal(store.unreadCount("general", "human"), 0);
});

test("markThreadRead rejects empty identifiers", (t) => {
  const { store } = storeFixture(t);
  assert.throws(() => store.markThreadRead({ thread_id: "  " }), /thread_id is required/);
  assert.throws(() => store.markThreadRead({ thread_id: "general", member_id: "" }), /member_id is required/);
});
