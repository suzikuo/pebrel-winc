// Joint review of multi-recipient chat messages: one record per source message,
// per-participant confirmation, single idempotent enqueue and recall interplay.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { deliverRunning, listDueWakes } from "./delivery.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

async function fixture(t, { onSend, teamMembers, ...options } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-joint-"));
  const panes = new Map();
  const sends = [];
  let daemon;
  const http = async (api, body, method = body === undefined ? "GET" : "POST", headers = {}) => {
    const res = await fetch(`${daemon.meta.url}${api}`, {
      method,
      headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json", ...headers },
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
  if (teamMembers) {
    const busDir = path.join(root, ".agent-bus");
    fs.mkdirSync(busDir);
    fs.writeFileSync(path.join(busDir, "team.json"), JSON.stringify({ members: teamMembers }));
  }
  const start = () => orchFixture.standalone({
    projectRoot: root,
    keepaliveEnabled: false,
    pebrelListFn: () => ({ ok: true, result: { panes: [...panes.values()] } }),
    pebrelSendFn: (paneId, _windowId, text) => {
      sends.push({ paneId, text });
      return onSend?.(paneId, text) ?? { ok: true };
    },
    pebrelSendKeyFn: () => ({ ok: true }),
    pebrelReadFn: () => ({ ok: true }),
    pebrelWaitFn: () => ({ ok: true }),
    ...options,
  });
  daemon = await start();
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
  const restart = async () => {
    await daemon.stop();
    daemon = await start();
    return daemon;
  };
  return { daemon, http, mcp, store: daemon.store, panes, sends, bind, paneState, restart };
}

const sendJoint = (http, body = "@pm @dev 一起审查这个方案", extra = {}) =>
  http("/messages", { thread_id: "general", from_id: "human", to_id: "all", body, joint: true, ...extra });

test("joint message creates one record keyed by the source message", async t => {
  const { http, store } = await fixture(t);
  const created = await sendJoint(http);
  assert.equal(created.status, 200, created.body.error);
  const messageId = created.body.message.id;
  const review = created.body.joint_review;
  assert.equal(review.message_id, messageId);
  assert.equal(review.owner_id, "pm");
  assert.deepEqual(review.reviewers, ["dev"]);
  assert.equal(review.state, "awaiting_review");
  assert.deepEqual(review.waiting_on, ["pm", "dev"]);

  assert.equal(review.active_reviewer_id, "pm");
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

test("concurrent HTTP creation publishes source messages and reviews atomically", async t => {
  const { http, store } = await fixture(t);
  const visibleAtCommit = new Map();
  const unsubscribe = store.onEvent(event => {
    if (event.kind === "message.queued") visibleAtCommit.set(event.entity_id, store.getJointReview(event.entity_id)?.owner_id);
  });
  try {
    const created = await Promise.all(Array.from({ length: 4 }, () => sendJoint(http)));
    for (const result of created) {
      assert.equal(result.status, 200, result.body.error);
      assert.equal(visibleAtCommit.get(result.body.message.id), "pm");
    }
    assert.equal(store.listJointReviews("general").length, 4);
  } finally {
    unsubscribe();
  }
});

test("participants confirm through MCP inbox tools and only the owner enqueues once", async t => {
  const { http, mcp, store } = await fixture(t);
  const messageId = (await sendJoint(http)).body.message.id;
  const devInbox = await mcp("dev", "team_inbox");
  assert.ok(!devInbox.next_allowed_actions.includes("joint_review_respond"));
  assert.ok(!devInbox.messages.some(message => message.id === messageId));
  assert.ok(!devInbox.joint_reviews);
  const earlyResponse = await mcp("dev", "joint_review_respond", { message_id: messageId, decision: "approve" });
  assert.equal(earlyResponse.error, "joint_review_not_current");
  const history = await http("/threads/general/messages");
  assert.ok(history.body.messages.some(message => message.id === messageId));
  const unauthorized = await mcp("qa", "joint_review_respond", { message_id: messageId, decision: "approve" });
  assert.equal(unauthorized.ok, false);
  assert.equal(unauthorized.error, "joint_review_forbidden");
  const early = await mcp("pm", "joint_review_enqueue", { message_id: messageId });
  assert.equal(early.ok, false);
  assert.equal(early.error, "joint_waiting");
  const pmInbox = await mcp("pm", "team_inbox");
  assert.ok(pmInbox.next_allowed_actions.includes("joint_review_respond"));
  await mcp("pm", "joint_review_respond", { message_id: messageId, decision: "approve" });
  const reviewerInbox = await mcp("dev", "team_inbox");
  assert.ok(reviewerInbox.next_allowed_actions.includes("joint_review_respond"));
  assert.equal(reviewerInbox.joint_reviews[0].message_id, messageId);
  const devApproved = await mcp("dev", "joint_review_respond", { message_id: messageId, decision: "approve" });
  assert.equal(devApproved.ok, true);
  assert.deepEqual(devApproved.review.waiting_on, []);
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

  assert.equal((await respond("dev", "approve")).status, 409);
  let res = await respond("pm", "approve");
  assert.equal(res.body.review.state, "awaiting_review");
  assert.deepEqual(res.body.review.waiting_on, ["dev"]);

  res = await respond("dev", "request_changes");
  assert.equal(res.body.review.state, "changes_requested");
  assert.equal(res.body.review.active_reviewer_id, null);
  assert.deepEqual(res.body.review.dissent, ["dev"]);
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

test("explicit owner and three participants wake in order across seen, ack and concurrent decisions", async t => {
  const sendStarted = Promise.withResolvers();
  const finishSend = Promise.withResolvers();
  const f = await fixture(t, {
    onSend(paneId, text) {
      if (paneId !== 5 || !text.includes("Call joint_review_respond")) return;
      sendStarted.resolve();
      return finishSend.promise;
    },
  });
  const { http, mcp, daemon, store, bind, sends } = f;
  bind("pm", 5);
  bind("dev", 6);
  bind("qa", 7);
  const result = await sendJoint(http, "@dev @qa @pm @dev 审查", { joint_owner: "pm" });
  assert.equal(result.status, 200, result.body.error);
  const { message, joint_review } = result.body;
  const { id } = message;
  assert.deepEqual(joint_review.reviewers, ["dev", "qa"]);
  const respond = (member_id, decision = "approve", headers) =>
    http(`/messages/${id}/joint/respond`, { member_id, decision }, "POST", headers);
  const sequence = () => sends.filter(entry => entry.text.includes(id)).map(entry => entry.paneId);
  try {
    await sendStarted.promise;
    assert.deepEqual(sequence(), [5]);
    const seen = await mcp("pm", "team_inbox");
    assert.equal(seen.messages.find(item => item.id === id).status, "seen");
    await http(`/messages/${id}/ack`, { actor_id: "pm" });
    await http("/messages/ack-thread", { actor_id: "dev", thread_id: "general" });
    assert.equal(store.listJointReviews()[0].active_reviewer_id, "pm");
    assert.equal((await respond("dev")).status, 409);
    assert.equal((await respond("pm", "approve", { "x-orch-member": "qa" })).status, 403);
    const approvals = await Promise.all([
      respond("pm").then(res => res.body),
      mcp("pm", "joint_review_respond", { message_id: id, decision: "approve" }),
    ]);
    assert.equal(approvals.filter(res => res.idempotent).length, 1);
    assert.ok(approvals.every(res => res.review.active_reviewer_id === "dev"));
    assert.equal((await respond("qa")).status, 409);
    assert.deepEqual(sequence(), [5], "the in-flight owner submission must settle before the reviewer wake");
  } finally {
    finishSend.resolve({ ok: true });
  }
  await daemon.reconcile();
  assert.deepEqual(sequence(), [5, 6], "previous thread ack cannot consume the reviewer wake");
  const objection = await respond("dev", "request_changes");
  assert.equal(objection.body.review.state, "changes_requested");
  assert.equal(objection.body.review.active_reviewer_id, "qa");
  assert.equal((await respond("dev", "request_changes")).body.idempotent, true);
  await daemon.reconcile();
  assert.deepEqual(sequence(), [5, 6, 7]);
  assert.equal((await respond("qa")).body.review.state, "changes_requested");
  assert.equal((await respond("dev")).body.review.state, "ready");
});

test("running RPC injection rechecks the joint seat after selection", async t => {
  const { daemon, http, mcp, store } = await fixture(t);
  const { id } = (await sendJoint(http)).body.message;
  const pending = memberId => listDueWakes(store, { now: Date.now(), memberId }).filter(item => item.item_id === id);
  await daemon.reconcile();
  const ownerSnapshot = pending("pm");
  assert.equal(ownerSnapshot.length, 1);
  assert.deepEqual(pending("dev"), []);
  await mcp("pm", "joint_review_respond", { message_id: id, decision: "approve" });
  await daemon.reconcile();
  const injections = [];
  const sessions = {
    async command(memberId, verb, request) {
      injections.push({ memberId, verb, text: request.text });
      return { ok: true };
    },
  };
  const pane = { task_state: "running", rpc_session: "rpc", agent: { session_id: "session" } };
  const inject = (member_id, items) => deliverRunning(store, sessions, pane,
    { member_id, thread_id: "general", session_id: "session" }, items, Date.now());
  await inject("pm", ownerSnapshot);
  await inject("dev", pending("dev"));
  assert.deepEqual(injections.map(item => [item.memberId, item.verb]), [["dev", "deliver_running"]]);
  assert.match(injections[0].text, /joint_review_respond/);
  assert.deepEqual(pending("dev"), []);
});

test("offline and on-leave seats are skipped, failed delivery retries, and timeout preserves missing votes", async t => {
  let now = Date.now();
  let attempts = 0;
  const { bind, daemon, http, mcp, sends, store } = await fixture(t, {
    nowFn: () => now, wakeMaxDelayMs: 30_000,
    teamMembers: ["pm", "dev", "qa", "last"].map(id => ({ id, role: id, cli: "pi", on_leave: id === "dev" })),
    onSend(paneId, text) {
      if (paneId !== 7 || !text.includes("Call joint_review_respond")) return;
      attempts += 1;
      if (attempts === 1) return { ok: false, error: { code: "target_busy", uncertain: false } };
    },
  });
  store.upsertMember({ id: "pm", state: "offline", pane_id: null });
  bind("dev", 6);
  bind("qa", 7);
  bind("last", 8);
  const { body } = await sendJoint(http, "@pm @dev @qa @last 审查");
  assert.ok(body.message, body.error);
  const { id } = body.message;
  const wakes = () => sends.filter(entry => entry.text.includes(id)).map(entry => entry.paneId);
  const review = () => store.listJointReviews()[0];
  await daemon.reconcile();
  assert.deepEqual(wakes(), [7]);
  assert.deepEqual(review().delivery_skips, { pm: "offline", dev: "on_leave" });
  assert.equal(review().review_deadline_at, now + 30_000);
  assert.deepEqual(review().approvals, {});
  const skippedInbox = await mcp("dev", "team_inbox");
  assert.ok(!skippedInbox.next_allowed_actions.includes("joint_review_respond"));
  now += 9_999;
  await daemon.reconcile();
  assert.deepEqual(wakes(), [7]);
  now += 1;
  await daemon.reconcile();
  assert.deepEqual(wakes(), [7, 7]);
  now += 20_000;
  await daemon.reconcile();
  assert.deepEqual(wakes(), [7, 7, 8]);
  assert.equal(review().delivery_skips.qa, "timeout");
  assert.equal(review().review_deadline_at, now + 30_000);
  assert.deepEqual(review().waiting_on, ["pm", "dev", "qa", "last"]);
  assert.equal((await mcp("last", "joint_review_respond", { message_id: id, decision: "approve" })).review.active_reviewer_id, null);
  assert.equal((await mcp("pm", "joint_review_enqueue", { message_id: id })).error, "joint_waiting");
  for (const member of ["pm", "dev", "qa"]) {
    const response = await mcp(member, "joint_review_respond", { message_id: id, decision: "approve" });
    assert.equal(response.ok, true);
  }
  assert.equal(review().state, "ready");
  assert.deepEqual(wakes(), [7, 7, 8]);
});

test("old reviews resume from saved decisions, and restart preserves a submitted wake and deadline", async t => {
  let now = Date.now();
  const f = await fixture(t, { nowFn: () => now, wakeMaxDelayMs: 30_000 });
  const { bind, http, sends, store } = f;
  const source = store.sendMessage({ from_id: "human", to_id: "all", body: "@pm @dev @qa 旧记录" });
  store.db.prepare(`INSERT INTO joint_reviews
    (message_id, thread_id, owner_id, reviewers_json, approvals_json, dissent_json, state, revision, created_at, updated_at)
    VALUES (?, 'general', 'pm', '["dev","qa"]', '{"pm":"approved","dev":"changes_requested"}', '["dev"]',
      'changes_requested', 3, ?, ?)`).run(source.id, source.created_at, source.created_at);
  bind("pm", 5);
  bind("dev", 6);
  bind("qa", 7);
  let daemon = await f.restart();
  await daemon.reconcile();
  const wakes = () => sends.filter(entry => entry.text.includes(source.id)).map(entry => entry.paneId);
  assert.deepEqual(wakes(), [7]);
  const initial = daemon.store.listJointReviews()[0];
  assert.equal(initial.active_reviewer_id, "qa");
  assert.equal(initial.review_deadline_at, now + 30_000);
  now += 10_000;
  daemon = await f.restart();
  await daemon.reconcile();
  assert.deepEqual(wakes(), [7]);
  const recovered = daemon.store.listJointReviews()[0];
  assert.equal(recovered.review_deadline_at, initial.review_deadline_at);
  assert.deepEqual(recovered.approvals, initial.approvals);
  now += 20_000;
  await daemon.reconcile();
  const expired = (await http("/threads/general/joint-reviews")).body.reviews[0];
  assert.equal(expired.active_reviewer_id, null);
  assert.deepEqual(expired.delivery_skips, { qa: "timeout" });
  assert.deepEqual(expired.approvals, { pm: "approved", dev: "changes_requested" });
});

test("recall waits for the in-flight joint wake and withdraws even a future seat that read the source", async t => {
  const submitted = Promise.withResolvers();
  const finishSend = Promise.withResolvers();
  const { bind, daemon, http, sends, store } = await fixture(t, {
    onSend(_paneId, text) {
      if (!text.includes("Call joint_review_respond")) return;
      submitted.resolve();
      return finishSend.promise;
    },
  });
  bind("pm", 5);
  bind("dev", 6);
  bind("qa", 7);
  const joint = (await sendJoint(http, "@pm @dev @qa 联合")).body.message.id;
  const revoked = Promise.withResolvers();
  const unsubscribe = store.onEvent(event => {
    if (event.kind === "message.revoked" && event.entity_id === joint) revoked.resolve();
  });
  let recall;
  try {
    await submitted.promise;
    await http("/messages/ack-thread", { actor_id: "dev", thread_id: "general" });
    recall = http(`/messages/${joint}/revoke`, { actor_id: "human" });
    await revoked.promise;
    const claim = JSON.parse(store.getMessage(joint).revoke_json).outcomes;
    assert.equal(claim.find(entry => entry.member_id === "pm").detail, "delivery_in_flight");
    assert.equal(claim.find(entry => entry.member_id === "dev").outcome, "revoked");
    const review = store.listJointReviews()[0];
    assert.equal(review.state, "cancelled");
    assert.equal(review.active_reviewer_id, null);
  } finally {
    unsubscribe();
    finishSend.resolve({ ok: true });
  }
  assert.equal((await recall).status, 200);
  await daemon.reconcile();
  assert.deepEqual(sends.filter(entry => entry.text.includes(joint)).map(entry => entry.paneId), [5]);
});

for (const [body, expected] of [
  ["@dev 单人", [6]],
  ["@dev @qa 分别通知", [6, 7]],
  ["@all 广播通知", [5, 6, 7]],
]) {
  test(`ordinary wake: ${body}`, async t => {
    const { bind, daemon, http, sends } = await fixture(t);
    bind("pm", 5);
    bind("dev", 6);
    bind("qa", 7);
    const res = await http("/messages", { from_id: "human", to_id: "all", body });
    await daemon.reconcile();
    assert.deepEqual(sends.filter(entry => entry.text.includes(res.body.message.id)).map(entry => entry.paneId).sort(), expected);
  });
}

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
