import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { OrchStore } from "./db.mjs";
import { Collaboration } from "./collaboration.mjs";
import { mentionTargets, scanMentions } from "./mentions.mjs";
import { validateTeam } from "./orch-hub.mjs";

function fixture(t, members = ["pm", "dev", "qa"]) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "orch-mentions-"));
  const store = new OrchStore(path.join(dir, "state.sqlite"));
  members.forEach((id, index) => store.upsertMember({
    id, role: id, cli: "pi", state: "idle", pane_id: index + 1,
  }));
  store.ensureThread({ id: "general", kind: "team" });
  t.after(() => {
    store.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  return { store, dir };
}

const receipts = (store, message) => JSON.parse(store.getMessage(message.id).receipts_json);

test("mention scanner preserves ids, Chinese adjacency, longest match and protected spans", () => {
  const ids = ["pm", "pm2", "dev", "dev-long", "qa", "张三", "张三丰", "all"];
  assert.deepEqual(mentionTargets("请@pm在吗", ids), { broadcast: false, ids: ["pm"] });
  assert.deepEqual(mentionTargets("@所有人在吗", ids), { broadcast: true, ids: [] });
  assert.deepEqual(mentionTargets("@pm@qa 同行相邻", ids), { broadcast: false, ids: ["pm", "qa"] });
  // ASCII id runs stay whole: known longer id wins, unknown continuation splits nothing.
  assert.deepEqual(mentionTargets("@pm2 hi", ids), { broadcast: false, ids: ["pm2"] });
  assert.deepEqual(mentionTargets("@pm-long hi", ids), { broadcast: false, ids: [] });
  assert.deepEqual(mentionTargets("@dev-longx hi", ids), { broadcast: false, ids: [] });
  assert.deepEqual(mentionTargets("@dev-long hi", ids), { broadcast: false, ids: ["dev-long"] });
  // Historical Unicode ids remain matchable, with longest-prefix preference.
  assert.deepEqual(mentionTargets("@张三在吗", ids), { broadcast: false, ids: ["张三"] });
  assert.deepEqual(mentionTargets("@张三丰在吗", ids), { broadcast: false, ids: ["张三丰"] });
  // Case constraints stay exact for both member ids and the `all` alias.
  assert.deepEqual(mentionTargets("@PM @All @qa", ids), { broadcast: false, ids: ["qa"] });
  // Protected spans never produce recipients.
  assert.deepEqual(mentionTargets("`@pm` @qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets("```\n@pm @全员\n```\n@dev", ids), { broadcast: false, ids: ["dev"] });
  assert.deepEqual(mentionTargets("~~~\n@pm\n~~~\n@qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets("    @pm", ids), { broadcast: false, ids: [] });
  assert.deepEqual(mentionTargets("    @pm @全员", ids), { broadcast: false, ids: [] });
  // Mixed space/tab indentation reaches four columns by tab stops.
  assert.deepEqual(mentionTargets("   \t@全员\n\n@qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets(" \t@pm\n\n@qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets(">   \t@pm\n\n@qa", ids), { broadcast: false, ids: ["qa"] });
  // Tab stops are measured from the container content column, not column zero.
  assert.deepEqual(mentionTargets("> \t@pm", ids), { broadcast: false, ids: ["pm"] });
  assert.deepEqual(mentionTargets("- \t@pm", ids), { broadcast: false, ids: ["pm"] });
  // A tab crossing a list content column keeps its remaining columns as indent.
  assert.deepEqual(mentionTargets("- note\n\n\t  @全员\n\n@qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets("- note\n\n      @全员\n\n@qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets("- note\n\n\t@pm", ids), { broadcast: false, ids: ["pm"] });
  assert.deepEqual(mentionTargets("说明\n    @pm @全员\n结束 @qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets("> ~~~js\n> @pm\n> ~~~\n@qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets("> ~~~\n> @全员\n> ~~~", ids), { broadcast: false, ids: [] });
  assert.deepEqual(mentionTargets("> @pm", ids), { broadcast: false, ids: ["pm"] });
  assert.deepEqual(mentionTargets(">     @pm", ids), { broadcast: false, ids: [] });
  // A quote that ends closes the fence opened inside it.
  assert.deepEqual(mentionTargets("> ~~~\n> @pm\n\n@qa", ids), { broadcast: false, ids: ["qa"] });
  // A fence inside a list item protects its body and still closes normally.
  assert.deepEqual(mentionTargets("- ~~~\n  @pm\n  ~~~\n\n@qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets("\\@pm @qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets("https://example.com/@pm @qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets("mail pm@example.com @qa", ids), { broadcast: false, ids: ["qa"] });
  assert.deepEqual(mentionTargets("@unknown @pm2x", ids), { broadcast: false, ids: [] });
  assert.deepEqual(scanMentions("@全员 @pm", ids).map(({ id, broadcast }) => [id, broadcast]), [["全员", true], ["pm", false]]);
  const aliases = mentionTargets("@all @全员 @所有人", ids);
  assert.deepEqual(aliases, { broadcast: true, ids: [] });
});

test("mention scanner keeps legacy Unicode db members supported while config ids stay ASCII", () => {
  assert.ok(validateTeam({ members: [{ id: "张三", role: "dev", cli: "pi" }] })
    .some((error) => error.path === "members[0].id"));
});

test("human group delivery uses one scanner for ordinary, broadcast and unknown mentions", (t) => {
  const { store } = fixture(t);
  const send = (body) => store.sendMessage({ thread_id: "general", from_id: "human", to_id: "all", body });
  assert.deepEqual(receipts(store, send("请@pm在吗")), { pm: "queued" });
  assert.deepEqual(receipts(store, send("请@pm在吗 @qa")), { pm: "queued", qa: "queued" });
  // Broadcast wins even when named ids are present.
  assert.deepEqual(receipts(store, send("@所有人在吗 @pm")), { pm: "queued", dev: "queued", qa: "queued" });
  assert.deepEqual(receipts(store, send("@全员 同步")), { pm: "queued", dev: "queued", qa: "queued" });
  assert.deepEqual(receipts(store, send("@all 同步")), { pm: "queued", dev: "queued", qa: "queued" });
  // Unknown, protected and split ASCII runs do not notify known short ids.
  assert.equal(receipts(store, send("@unknown @pm2")), null);
  assert.deepEqual(receipts(store, send("`@pm` \\@pm https://x.test/@pm pm@example.com @qa")), { qa: "queued" });
  // Indented code and fenced code inside a quote produce no recipients.
  assert.equal(receipts(store, send("    @pm")), null);
  assert.equal(receipts(store, send("    @pm @全员")), null);
  assert.deepEqual(receipts(store, send("   \t@全员\n\n@qa")), { qa: "queued" });
  assert.deepEqual(receipts(store, send(" \t@pm\n\n@qa")), { qa: "queued" });
  assert.deepEqual(receipts(store, send(">   \t@pm\n\n@qa")), { qa: "queued" });
  assert.deepEqual(receipts(store, send("- note\n\n\t  @全员\n\n@qa")), { qa: "queued" });
  assert.deepEqual(receipts(store, send("- note\n\n      @全员\n\n@qa")), { qa: "queued" });
  assert.deepEqual(receipts(store, send("- note\n\n\t@pm")), { pm: "queued" });
  assert.deepEqual(receipts(store, send("说明\n    @pm @全员\n结束 @qa")), { qa: "queued" });
  assert.equal(receipts(store, send("> ~~~js\n> @pm\n> @全员\n> ~~~")), null);
  // Container boundaries: a quote closes its fence, a list item keeps its own.
  assert.deepEqual(receipts(store, send("> ~~~\n> @pm\n\n@qa")), { qa: "queued" });
  assert.deepEqual(receipts(store, send("- ~~~\n  @pm\n  ~~~\n\n@qa")), { qa: "queued" });
});

test("legacy Unicode member ids still resolve in ordinary delivery", (t) => {
  const { store } = fixture(t, ["pm", "dev", "张三"]);
  const message = store.sendMessage({ thread_id: "general", from_id: "human", to_id: "all", body: "请@张三在吗" });
  assert.deepEqual(receipts(store, message), { 张三: "queued" });
});

test("group protocol delivery limits recipients and checks mentioned protocol members", (t) => {
  const { store } = fixture(t, ["pm", "dev", "qa", "outside"]);
  store.ensureThread({ id: "group", kind: "chat" });
  const collaboration = new Collaboration(store, { route: () => "pm" });
  collaboration.protocol.override("group", { revision: 0, participants: { pm: "member", qa: "member" } });
  // Human routing only delivers to the protocol participant roster.
  const message = store.sendMessage({ thread_id: "group", from_id: "human", to_id: "all", body: "请@qa在吗 @dev" });
  assert.deepEqual(receipts(store, message), { qa: "queued" });
  // Agent sends validate every known mentioned member against the protocol.
  assert.throws(() => collaboration.send("pm", { to: "all", thread_id: "group", body: "请@outside在吗" }),
    (error) => error.code === "thread_membership_required" && error.status === 403);
  assert.throws(() => collaboration.send("pm", { to: "dev", thread_id: "group", body: "hi" }),
    (error) => error.code === "thread_membership_required" && error.status === 403);
  assert.equal(collaboration.send("pm", { to: "all", thread_id: "group", body: "请@qa在吗" }).thread_id, "group");
  // Broadcast aliases and protected mentions never trigger membership checks.
  assert.equal(collaboration.send("pm", { to: "all", thread_id: "group", body: "@所有人在吗" }).thread_id, "group");
  assert.equal(collaboration.send("pm", { to: "all", thread_id: "group", body: "`@outside` @unknown" }).thread_id, "group");
  assert.equal(collaboration.send("pm", { to: "all", thread_id: "group", body: "    @outside" }).thread_id, "group");
  assert.equal(collaboration.send("pm", { to: "all", thread_id: "group", body: "   \t@outside" }).thread_id, "group");
  assert.equal(collaboration.send("pm", { to: "all", thread_id: "group", body: ">   \t@outside" }).thread_id, "group");
  assert.equal(collaboration.send("pm", { to: "all", thread_id: "group", body: "- note\n\n\t  @outside" }).thread_id, "group");
  assert.equal(collaboration.send("pm", { to: "all", thread_id: "group", body: "> ~~~\n> @outside\n> ~~~" }).thread_id, "group");
});

test("joint review uses scanned mention order and treats protected broadcast text literally", (t) => {
  const { store } = fixture(t, ["pm", "dev", "qa", "张三"]);
  const sendJoint = (body, extra = {}) => store.sendJointMessage({
    thread_id: "general", from_id: "human", to_id: "all", body, ...extra,
  });
  const first = sendJoint("请@qa在吗 @dev 复核", { joint_owner: "dev" });
  assert.ok(first.joint_review);
  assert.equal(first.joint_review.owner_id, "dev");
  assert.deepEqual(first.joint_review.reviewers, ["qa"]);
  assert.deepEqual(receipts(store, first.message), { qa: "queued", dev: "queued" });

  const second = sendJoint("`@所有人` 请@qa @dev 复核");
  assert.ok(second.joint_review);
  assert.equal(second.joint_review.owner_id, "qa");
  assert.deepEqual(second.joint_review.reviewers, ["dev"]);

  // A real broadcast stays a channel notification, never a joint review.
  const broadcast = sendJoint("@所有人在吗 @pm @dev");
  assert.equal(broadcast.joint_review, null);
  assert.deepEqual(receipts(store, broadcast.message), { pm: "queued", dev: "queued", qa: "queued", 张三: "queued" });

  // Legacy Unicode member participates in joint ordering like any other id.
  const unicode = sendJoint("请@张三 @dev 复核", { joint_owner: "dev" });
  assert.ok(unicode.joint_review);
  assert.equal(unicode.joint_review.owner_id, "dev");
  assert.deepEqual(unicode.joint_review.reviewers, ["张三"]);
  const unicodeOwner = sendJoint("请@张三 @dev 复核");
  assert.equal(unicodeOwner.joint_review.owner_id, "张三");
  assert.deepEqual(unicodeOwner.joint_review.reviewers, ["dev"]);
});

test("agent chat mentions wake each permitted teammate once without taking the direct target", (t) => {
  const { store } = fixture(t, ["pm", "dev", "qa", "approver"]);
  store.upsertMember({ id: "qa", role: "qa", cli: "pi", state: "offline", pane_id: null });
  const send = (body, extra = {}) => store.sendMessage({
    thread_id: "general", from_id: "dev", to_id: "human", kind: "chat", body, ...extra,
  });
  const message = send("请@pm @pm @dev @approver @qa 看一下");
  assert.equal(message.to_id, "human");
  assert.deepEqual(receipts(store, message), { pm: "queued", qa: "queued" });
  assert.deepEqual(due(store, message.id), ["human", "pm", "qa"]);

  assert.equal(receipts(store, send("`@pm` \\@qa https://x.test/@pm pm@example.com")), null);
  assert.equal(receipts(store, send("@all @全员 @所有人")), null);
  assert.equal(receipts(store, send("@pm", { kind: "dispatch" })), null);
  assert.equal(receipts(store, send("@pm", { kind: "wake" })), null);
  assert.equal(receipts(store, send("@pm", { kind: "system" })), null);

  const direct = store.sendMessage({
    thread_id: "general", from_id: "dev", to_id: "pm", kind: "reply", body: "@pm @qa @unknown",
  });
  assert.equal(direct.to_id, "pm");
  assert.deepEqual(receipts(store, direct), { qa: "queued" });
  assert.deepEqual(due(store, direct.id), ["pm", "qa"]);

  store.ackMessage(message.id, "pm");
  assert.equal(store.getMessage(message.id).status, "queued");
  assert.equal(store.getMessage(message.id).acked_at, null);
  assert.equal(JSON.parse(store.getMessage(message.id).receipts_json).pm, "acked");
  assert.deepEqual(due(store, message.id), ["human", "qa"]);
  store.packageInbox("qa", { mark_seen: true });
  assert.equal(store.getMessage(direct.id).status, "queued");
  assert.equal(JSON.parse(store.getMessage(direct.id).receipts_json).qa, "seen");
  assert.deepEqual(due(store, message.id), ["human"]);

  const human = store.sendMessage({ thread_id: "general", from_id: "human", to_id: "all", body: "@pm @qa" });
  assert.deepEqual(receipts(store, human), { pm: "queued", qa: "queued" });
});

test("agent mentions stay inside an active thread protocol", (t) => {
  const { store } = fixture(t, ["pm", "dev", "qa", "outside"]);
  store.ensureThread({ id: "group", kind: "chat" });
  const collaboration = new Collaboration(store, { route: () => "pm" });
  collaboration.protocol.override("group", { revision: 0, participants: { pm: "member", qa: "member" } });
  assert.throws(() => collaboration.send("pm", { to: "human", thread_id: "group", body: "请@outside" }),
    (error) => error.code === "thread_membership_required");
  const message = collaboration.send("pm", { to: "human", thread_id: "group", body: "请@qa @pm" });
  assert.equal(message.to_id, "human");
  assert.deepEqual(receipts(store, message), { qa: "queued" });
  assert.deepEqual(due(store, message.id), ["human", "qa"]);
  store.beginRevocation(message.id, { actor: "pm" });
  assert.deepEqual(due(store, message.id), []);
});

test("side receipts stay readable after the direct ack and settle per recipient", (t) => {
  const { store } = fixture(t);
  const message = store.sendMessage({ thread_id: "general", from_id: "dev", to_id: "pm", body: "@qa" });
  store.ackMessage(message.id, "pm");
  assert.equal(store.getMessage(message.id).status, "acked");
  assert.equal(JSON.parse(store.getMessage(message.id).receipts_json).qa, "queued");
  assert.deepEqual(due(store, message.id), ["qa"]);
  const seen = store.packageInbox("qa", { mark_seen: true });
  assert.equal(seen.messages.length, 1);
  assert.equal(seen.messages[0].status, "seen");
  assert.equal(store.getMessage(message.id).status, "acked");
  assert.equal(store.getMessage(message.id).acked_at == null, false);

  const stale = store.sendMessage({ thread_id: "general", from_id: "dev", to_id: "pm", body: "@qa" });
  store.ackMessage(stale.id, "pm");
  store.db.prepare("UPDATE messages SET created_at = ? WHERE id = ?").run("2000-01-01T00:00:00.000Z", stale.id);
  store.skipOldBroadcasts(Date.now());
  assert.equal(JSON.parse(store.getMessage(stale.id).receipts_json).qa, "skipped");
  assert.deepEqual(due(store, stale.id), []);
  assert.equal(store.listInbox("qa").some((row) => row.id === stale.id), false);

  const recalled = store.sendMessage({ thread_id: "general", from_id: "dev", to_id: "pm", body: "@qa" });
  const tombstone = store.beginRevocation(recalled.id, { actor: "dev" }).message.revoked_at;
  const delivered = store.settleInflightDelivery(recalled.id, "qa", { delivered: true });
  assert.equal(delivered.status, "revoked");
  assert.equal(delivered.revoked_at, tombstone);
  assert.equal(JSON.parse(delivered.receipts_json).qa, "delivered");
  assert.deepEqual(due(store, recalled.id), []);
  const failed = store.sendMessage({ thread_id: "general", from_id: "dev", to_id: "pm", body: "@qa" });
  const failedAt = store.beginRevocation(failed.id, { actor: "dev" }).message.revoked_at;
  const missed = store.settleInflightDelivery(failed.id, "qa", { delivered: false });
  assert.equal(missed.status, "revoked");
  assert.equal(missed.revoked_at, failedAt);
  assert.equal(JSON.parse(missed.receipts_json).qa, "revoked");
  assert.deepEqual(due(store, failed.id), []);

  const broadcast = store.sendMessage({ thread_id: "general", from_id: "human", to_id: "all", body: "@all" });
  const first = store.packageInbox("pm", { mark_seen: true });
  assert.equal(first.messages.find((row) => row.id === broadcast.id).status, "seen");
  assert.equal(JSON.parse(store.getMessage(broadcast.id).receipts_json).pm, "seen");
  assert.equal(store.getMessage(broadcast.id).status, "queued");
});

function due(store, messageId) {
  return store.db.prepare("SELECT member_id FROM delivery_work WHERE item_id = ? ORDER BY member_id")
    .all(messageId).map((row) => row.member_id);
}
