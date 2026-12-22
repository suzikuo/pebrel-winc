// Joint review of multi-recipient chat messages: one record per source message,
// per-participant confirmation, single idempotent enqueue and recall interplay.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

async function fixture(t, options = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-joint-"));
  const panes = new Map();
  const sends = [];
  let daemon;
  const http = async (api, body, method = body === undefined ? "GET" : "POST") => {
    const res = await fetch(`${daemon.meta.url}${api}`, {
      method,
      headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    return { status: res.status, body: await res.json() };
  };
  const mcp = async (member, name, args = {}) => {
    const res = await http(`/mcp?member=${encodeURIComponent(member)}`, {
      jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args },
    });
    return JSON.parse(res.body.result.content[0].text);
  };
  daemon = await orchFixture.standalone({
    projectRoot: root,
    keepaliveEnabled: false,
    pebrelListFn: () => ({ ok: true, result: { panes: [...panes.values()] } }),
    pebrelSendFn: (paneId, _windowId, text) => { sends.push({ paneId, text }); return { ok: true }; },
    pebrelSendKeyFn: () => ({ ok: true }),
    pebrelReadFn: () => ({ ok: true }),
    pebrelWaitFn: () => ({ ok: true }),
    ...options,
  });
  t.after(async () => {
    await daemon?.stop();
    fs.rmSync(root, { recursive: true, force: true });
  });
  for (const id of ["pm", "dev", "qa"]) {
    daemon.store.upsertMember({ id, role: id, cli: "pi", state: "idle", pane_id: null });
  }
  const bind = (id, paneId, role = id) => {
    panes.set(paneId, { pane_id: paneId, task_state: "idle", state_change_seq: 1,
      agent: { session_id: `session-${paneId}` } });
    daemon.store.upsertMember({ id, role, cli: "pi", state: "idle", pane_id: paneId });
  };
  const paneState = (paneId, state) => {
    const pane = panes.get(paneId);
    pane.task_state = state;
    pane.state_change_seq += 1;
  };
  return { daemon, http, mcp, store: daemon.store, panes, sends, bind, paneState };
}

const sendJoint = (http, body = "@pm @dev 一起审查这个方案", extra = {}) =>
  http("/messages", { thread_id: "general", from_id: "human", to_id: "all", body, joint: true, ...extra });

test("joint message creates one record keyed by the source message", async t => {
  const { http, store } = await fixture(t);
  const created = await sendJoint(http);
  assert.equal(created.status, 200);
  const messageId = created.body.message.id;
  const review = created.body.joint_review;
  assert.equal(review.message_id, messageId);
  assert.equal(review.owner_id, "pm");
  assert.deepEqual(review.reviewers, ["dev"]);
  assert.equal(review.state, "awaiting_review");
  assert.deepEqual(review.waiting_on, ["pm", "dev"]);

  // Retrying creation returns the same record instead of forking a second one.
  const again = store.openJointReview({ message_id: messageId, owner_id: "dev", reviewers: ["pm"] });
  assert.equal(again.owner_id, "pm");
  assert.equal(store.listJointReviews("general").length, 1);

  // Without the joint flag (or with a single recipient) no record is created.
  const separate = await http("/messages", { thread_id: "general", from_id: "human", to_id: "all", body: "@pm @dev 分别通知" });
  assert.equal(separate.body.joint_review, undefined);
  assert.deepEqual(Object.keys(JSON.parse(store.getMessage(separate.body.message.id).receipts_json)).sort(), ["dev", "pm"]);
  const single = await sendJoint(http, "@pm 单人消息");
  assert.equal(single.body.joint_review, undefined);
  // Even with joint=true, a single explicit recipient stays on the normal path.
  const singleJoint = await sendJoint(http, "@pm 单人仍不联合");
  assert.equal(singleJoint.body.joint_review, undefined);
  // Broadcast (@all) remains a channel notification, never a joint review.
  const broadcast = await sendJoint(http, "@all 全员通知", { joint: true });
  assert.equal(broadcast.body.joint_review, undefined);
  assert.equal(store.listJointReviews("general").length, 1);
});

test("concurrent creation calls keep one record per source message", async t => {
  const { http, store } = await fixture(t);
  const messageId = (await sendJoint(http)).body.message.id;
  const opened = await Promise.all(Array.from({ length: 8 }, (_, index) =>
    Promise.resolve().then(() => store.openJointReview({
      message_id: messageId, thread_id: "general",
      owner_id: index === 0 ? "pm" : "dev", reviewers: index === 0 ? ["dev"] : ["pm"],
    }))));
  assert.ok(opened.every((review) => review.message_id === messageId));
  assert.equal(opened[0].owner_id, "pm");
  assert.ok(opened.slice(1).every((review) => review.owner_id === "pm"));
  assert.equal(store.listJointReviews("general").length, 1);
});

test("participants confirm through MCP inbox tools and only the owner enqueues once", async t => {
  const { http, mcp, store } = await fixture(t);
  const messageId = (await sendJoint(http)).body.message.id;
  const devInbox = await mcp("dev", "team_inbox");
  assert.ok(devInbox.next_allowed_actions.includes("joint_review_respond"));
  assert.equal(devInbox.joint_reviews[0].message_id, messageId);
  assert.equal(devInbox.joint_reviews[0].owner_id, "pm");
  const unauthorized = await mcp("qa", "joint_review_respond", { message_id: messageId, decision: "approve" });
  assert.equal(unauthorized.ok, false);
  assert.equal(unauthorized.error, "joint_review_forbidden");
  const devApproved = await mcp("dev", "joint_review_respond", { message_id: messageId, decision: "approve" });
  assert.equal(devApproved.ok, true);
  assert.deepEqual(devApproved.review.waiting_on, ["pm"]);
  const early = await mcp("pm", "joint_review_enqueue", { message_id: messageId });
  assert.equal(early.ok, false);
  assert.equal(early.error, "joint_waiting");
  const pmInbox = await mcp("pm", "team_inbox");
  assert.ok(pmInbox.next_allowed_actions.includes("joint_review_respond"));
  await mcp("pm", "joint_review_respond", { message_id: messageId, decision: "approve" });
  const readyInbox = await mcp("pm", "team_inbox");
  assert.ok(readyInbox.next_allowed_actions.includes("joint_review_enqueue"));
  const forbidden = await mcp("dev", "joint_review_enqueue", { message_id: messageId });
  assert.equal(forbidden.ok, false);
  assert.equal(forbidden.error, "joint_enqueue_forbidden");
  const enqueued = await mcp("pm", "joint_review_enqueue", { message_id: messageId });
  assert.equal(enqueued.ok, true);
  assert.equal(enqueued.review.state, "enqueued");
  const repeated = await mcp("pm", "joint_review_enqueue", { message_id: messageId });
  assert.equal(repeated.ok, true);
  assert.equal(repeated.idempotent, true);
  assert.equal(repeated.job.id, enqueued.job.id);
  assert.equal(store.listJobs().filter((job) => job.run_id === `chat-${messageId}`).length, 1);
});

test("recall racing a ready enqueue converges on one committed outcome", async t => {
  const { http, store } = await fixture(t);
  const messageId = (await sendJoint(http)).body.message.id;
  for (const member of ["pm", "dev"]) {
    await http(`/messages/${messageId}/joint/respond`, { member_id: member, decision: "approve" });
  }
  const [enqueue, recall] = await Promise.all([
    http(`/messages/${messageId}/joint/enqueue`, { member_id: "pm" }),
    http(`/messages/${messageId}/revoke`, { actor_id: "human" }),
  ]);
  const review = store.getJointReview(messageId);
  const jobs = store.listJobs().filter((job) => job.run_id === `chat-${messageId}`);
  assert.ok(jobs.length <= 1, "at most one committed job");
  assert.equal(recall.status, 200);
  if (enqueue.status === 200) {
    assert.equal(jobs.length, 1);
    assert.equal(review.job_id, enqueue.body.job.id);
    const outcomes = recall.body.result.outcomes;
    assert.ok(outcomes.every((entry) => entry.outcome === "completed" && entry.detail === "already_enqueued"));
  } else {
    assert.equal(enqueue.status, 409);
    assert.equal(enqueue.body.error, "joint_review_cancelled");
    assert.equal(jobs.length, 0);
    assert.equal(review.state, "cancelled");
    const outcomes = recall.body.result.outcomes;
    assert.ok(outcomes.length >= 2);
  }
});

test("confirmations, objections and re-review drive the record state", async t => {
  const { http, store } = await fixture(t);
  const messageId = (await sendJoint(http)).body.message.id;
  const respond = (member_id, decision) => http(`/messages/${messageId}/joint/respond`, { member_id, decision });

  assert.equal((await respond("qa", "approve")).status, 403, "non-participants cannot respond");
  assert.equal((await respond("dev", "maybe")).status, 400);

  let res = await respond("dev", "approve");
  assert.equal(res.body.review.state, "awaiting_review");
  assert.deepEqual(res.body.review.waiting_on, ["pm"]);

  res = await respond("dev", "request_changes");
  assert.equal(res.body.review.state, "changes_requested");
  assert.deepEqual(res.body.review.dissent, ["dev"]);
  // Objection blocks enqueue even after the owner approves.
  res = await respond("pm", "approve");
  assert.equal(res.body.review.state, "changes_requested");
  assert.deepEqual(res.body.review.waiting_on, ["dev"]);
  const blocked = await http(`/messages/${messageId}/joint/enqueue`, { member_id: "pm" });
  assert.equal(blocked.status, 409);
  assert.equal(blocked.body.error, "joint_waiting");
  assert.deepEqual(blocked.body.dissent, ["dev"]);

  res = await respond("dev", "approve");
  assert.equal(res.body.review.state, "ready");
  assert.deepEqual(res.body.review.waiting_on, []);
  assert.deepEqual(res.body.review.dissent, []);
  assert.ok(res.body.review.revision > 1);
  assert.equal(store.listJointReviews("general")[0].state, "ready");
});

test("owner enqueues exactly once even with repeats and concurrent requests", async t => {
  const { http, store } = await fixture(t);
  const messageId = (await sendJoint(http)).body.message.id;
  for (const member of ["pm", "dev"]) {
    await http(`/messages/${messageId}/joint/respond`, { member_id: member, decision: "approve" });
  }
  const forbidden = await http(`/messages/${messageId}/joint/enqueue`, { member_id: "dev" });
  assert.equal(forbidden.status, 403);
  assert.equal(forbidden.body.error, "joint_enqueue_forbidden");

  const [first, second, third] = await Promise.all([
    http(`/messages/${messageId}/joint/enqueue`, { member_id: "pm", role: "dev", priority: 60 }),
    http(`/messages/${messageId}/joint/enqueue`, { member_id: "pm", role: "dev", priority: 60 }),
    http(`/messages/${messageId}/joint/enqueue`, { member_id: "pm", role: "dev", priority: 60 }),
  ]);
  const jobs = [first, second, third].map((res) => res.body.job.id);
  assert.equal(new Set(jobs).size, 1, "concurrent enqueue must yield one job");
  const states = [first, second, third].map((res) => res.body.review.state);
  assert.deepEqual([...new Set(states)], ["enqueued"]);
  assert.equal(first.body.job.state, "queued");
  assert.equal(first.body.job.title, "一起审查这个方案");
  assert.equal(store.listJobs().filter((job) => job.run_id === `chat-${messageId}`).length, 1);
  const again = await http(`/messages/${messageId}/joint/enqueue`, { member_id: "pm" });
  assert.equal(again.body.idempotent, true);
  assert.equal(again.body.job.id, first.body.job.id);
});

test("recall cancels an unfinished review and reports committed enqueue truthfully", async t => {
  const { http, store } = await fixture(t);
  const first = (await sendJoint(http)).body.message.id;
  await http(`/messages/${first}/joint/respond`, { member_id: "pm", decision: "approve" });
  const revoked = await http(`/messages/${first}/revoke`, { actor_id: "human" });
  assert.equal(revoked.status, 200);
  assert.equal(store.getJointReview(first).state, "cancelled");
  // A late confirmation or enqueue cannot revive or double-submit a recalled review.
  const late = await http(`/messages/${first}/joint/respond`, { member_id: "dev", decision: "approve" });
  assert.equal(late.body.cancelled, true);
  assert.equal(late.body.review.state, "cancelled");
  const enqueue = await http(`/messages/${first}/joint/enqueue`, { member_id: "pm" });
  assert.equal(enqueue.status, 409);
  assert.equal(enqueue.body.error, "joint_review_cancelled");

  // Enqueued review: recall reports the committed outcome and keeps the job.
  const second = (await sendJoint(http)).body.message.id;
  for (const member of ["pm", "dev"]) {
    await http(`/messages/${second}/joint/respond`, { member_id: member, decision: "approve" });
  }
  const enqueued = await http(`/messages/${second}/joint/enqueue`, { member_id: "pm" });
  assert.equal(enqueued.body.review.state, "enqueued");
  const recall = await http(`/messages/${second}/revoke`, { actor_id: "human" });
  assert.equal(recall.status, 200);
  const outcomes = recall.body.result.outcomes;
  assert.ok(outcomes.length >= 2);
  assert.ok(outcomes.every((entry) => entry.outcome === "completed" && entry.detail === "already_enqueued"));
  const record = store.getJointReview(second);
  assert.equal(record.state, "enqueued");
  assert.equal(record.job_id, enqueued.body.job.id);
  assert.equal(store.getJob(record.job_id).state, "queued", "committed job is not withdrawn by recall");
  // Confirming after the committed enqueue reports the committed state idempotently.
  const after = await http(`/messages/${second}/joint/respond`, { member_id: "dev", decision: "request_changes" });
  assert.equal(after.body.committed, true);
  assert.equal(after.body.review.state, "enqueued");
});

test("waiting state names busy or offline members until they confirm", async t => {
  const { http, store } = await fixture(t);
  const messageId = (await sendJoint(http)).body.message.id;
  store.upsertMember({ id: "dev", role: "dev", cli: "pi", state: "offline", pane_id: null });
  await http(`/messages/${messageId}/joint/respond`, { member_id: "pm", decision: "approve" });
  const snapshot = await http("/snapshot");
  const review = snapshot.body.joint_reviews.find((entry) => entry.message_id === messageId);
  assert.equal(review.state, "awaiting_review");
  assert.deepEqual(review.waiting_on, ["dev"]);
  const member = snapshot.body.members.find((entry) => entry.id === "dev");
  assert.equal(member.state, "offline");
  const blocked = await http(`/messages/${messageId}/joint/enqueue`, { member_id: "pm" });
  assert.equal(blocked.body.error, "joint_waiting");
  assert.deepEqual(blocked.body.waiting_on, ["dev"]);
});

test("last reviewer approval wakes an exited owner to enqueue once and post one conclusion", async t => {
  const f = await fixture(t);
  const { daemon, http, mcp, store, bind, paneState, sends } = f;
  bind("pm", 5, "pm");
  const messageId = (await sendJoint(http)).body.message.id;

  // The owner approves in its active turn, then finishes that turn.
  await daemon.reconcile();
  assert.ok(store.db.prepare("SELECT 1 FROM turns WHERE member_id = 'pm' AND ended_at IS NULL").get());
  const approved = await mcp("pm", "joint_review_respond", { message_id: messageId, decision: "approve" });
  assert.equal(approved.ok, true);
  paneState(5, "running");
  await daemon.reconcile();
  paneState(5, "finished");
  await daemon.reconcile();
  assert.equal(store.db.prepare("SELECT count(*) AS n FROM turns WHERE member_id = 'pm' AND ended_at IS NULL").get().n, 0);
  assert.equal(store.db.prepare("SELECT count(*) AS n FROM obligations WHERE kind = 'joint_enqueue' AND subject_id = ?").get(messageId).n, 0);
  sends.length = 0;

  // The last reviewer confirms after the owner exited its turn.
  const reviewer = await mcp("dev", "joint_review_respond", { message_id: messageId, decision: "approve" });
  assert.equal(reviewer.review.state, "ready");
  const todo = store.db.prepare("SELECT * FROM obligations WHERE kind = 'joint_enqueue' AND subject_id = ? AND member_id = 'pm'").get(messageId);
  assert.ok(todo, "ready review opens one owner enqueue todo");
  assert.equal(todo.state, "open");
  const dueNow = store.db.prepare("SELECT count(*) AS n FROM delivery_work WHERE kind = 'obligation' AND item_id = ?").get(todo.id).n;
  const boundEpoch = store.db.prepare("SELECT turn_epoch FROM obligations WHERE id = ?").get(todo.id).turn_epoch;
  assert.ok(dueNow === 1 || boundEpoch != null, "ready review is a deliverable owner todo");
  await daemon.reconcile();
  assert.ok(sends.some((entry) => entry.paneId === 5 && entry.text.includes(todo.id)), "owner is woken with the pending enqueue todo");

  const inbox = await mcp("pm", "team_inbox");
  const pending = inbox.pending_obligations.find((row) => row.kind === "joint_enqueue");
  assert.ok(pending, "woken owner sees the deliverable todo in its inbox");
  assert.ok(pending.actions.includes("joint_review_enqueue"));
  assert.ok(inbox.next_allowed_actions.includes("joint_review_enqueue"));

  const enqueued = await mcp("pm", "joint_review_enqueue", { message_id: messageId });
  assert.equal(enqueued.ok, true);
  assert.equal(enqueued.review.state, "enqueued");
  assert.equal(store.db.prepare("SELECT state FROM obligations WHERE id = ?").get(todo.id).state, "fulfilled");
  const conclusions = () => store.listThreadMessages("general").filter((m) => m.from_id === "pm" && m.to_id === "human" && m.reply_to === messageId);
  assert.equal(conclusions().length, 1, "owner posts exactly one conclusion back to the source group");
  assert.match(conclusions()[0].body, new RegExp(enqueued.job.id));
  assert.equal(conclusions()[0].thread_id, "general");

  const repeated = await mcp("pm", "joint_review_enqueue", { message_id: messageId });
  assert.equal(repeated.idempotent, true);
  assert.equal(repeated.job.id, enqueued.job.id);
  await daemon.reconcile();
  assert.equal(conclusions().length, 1, "retries and reconcile never duplicate the conclusion");
  assert.equal(store.listJobs().filter((job) => job.run_id === `chat-${messageId}`).length, 1);
});
