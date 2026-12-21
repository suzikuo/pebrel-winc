import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { OrchStore } from "./db.mjs";
import { startDaemon } from "./orch-daemon.mjs";
import { startHub } from "./orch-hub.mjs";

async function fixture(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pebrel-inbox-"));
  const hub = await startHub({ port: 0, quiet: true, registryPath: path.join(dir, "registry.json"),
    pebrelRunner: () => ({ ok: true, result: { panes: [] } }) });
  const daemons = [];
  t.after(async () => {
    for (const daemon of daemons) await daemon.stop();
    await hub.stop();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  const request = async (route, body) => {
    const resp = await fetch(`${hub.meta.url}${route}`, body === undefined ? {} : {
      method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
    });
    return { status: resp.status, data: await resp.json() };
  };
  const project = async (name, online) => {
    const root = path.join(dir, name);
    fs.mkdirSync(root);
    const init = await request("/api/projects/init", { root, name, group: `group-${name}` });
    assert.equal(init.status, 201);
    const project = init.data.project;
    if (!online) return { project, store: new OrchStore(path.join(project.bus, "v2", "state.sqlite")) };
    const daemon = await startDaemon({ busDir: project.bus, projectRoot: root, port: 0, enablePebrel: false,
      hubUrl: hub.meta.url, hubToken: hub.hubToken, hubProjectId: project.id,
      pebrelListFn: () => ({ ok: false, error: "no_panes_in_fixture" }) });
    daemons.push(daemon);
    return { project, store: daemon.store };
  };
  return { project, request };
}

function message(store, body, time, to_id = "lead") {
  const msg = store.sendMessage({ from_id: "pm", to_id, body, thread_id: "release" });
  store.db.prepare("UPDATE messages SET created_at = ? WHERE id = ?").run(time, msg.id);
  return store.getMessage(msg.id);
}

test("Hub merges project inboxes, pages stable timestamp ties, and filters unread and recipient", async (t) => {
  const { project, request } = await fixture(t);
  const alpha = await project("alpha", true);
  const beta = await project("beta", true);
  const offline = await project("offline", false);
  const stale = await project("stale", false);
  const now = new Date().toISOString();
  const earlier = new Date(Date.now() - 5000).toISOString();
  const older = new Date(Date.now() - 10000).toISOString();
  const first = message(alpha.store, "latest", now);
  const tie = message(beta.store, "tie", now);
  alpha.store.ackMessage(first.id, "lead");
  const third = message(offline.store, "offline report", earlier);
  message(offline.store, "only for qa", now, "qa");
  offline.store.close();
  message(stale.store, "stale", "2020-01-01T00:00:00.000Z");
  stale.store.close();
  const fourth = message(beta.store, "older", older);

  const page = await request("/api/inbox?limit=1");
  assert.equal(page.status, 200);
  const expected = [first.id, tie.id].sort().reverse();
  assert.deepEqual(page.data.messages.map((msg) => msg.id), expected.slice(0, 1));
  const next = await request(`/api/inbox?limit=3&cursor=${page.data.next_cursor}`);
  assert.deepEqual(next.data.messages.map((msg) => msg.id), [expected[1], third.id, fourth.id]);
  assert.equal(next.data.next_cursor, null);
  assert.deepEqual(next.data.messages[1].group, "group-offline");
  assert.equal(next.data.messages[1].project_name, "offline");
  assert.equal(next.data.messages[1].project_id, offline.project.id);
  assert.ok(next.data.messages.every((msg) => msg.thread_id === "release"),
    "reminders keep their original channel for navigation");
  const unread = await request("/api/inbox?unread=1");
  assert.deepEqual(unread.data.messages.map((msg) => msg.id), [tie.id, third.id, fourth.id]);
  assert.ok(unread.data.messages.every((msg) => msg.unread));
  assert.equal((await request("/api/inbox?member=qa")).data.messages[0].body, "only for qa");
  assert.deepEqual((await request("/api/inbox?group=group-offline")).data.messages.map((msg) => msg.id), [third.id]);
  assert.ok((await request("/api/inbox?online=1")).data.messages.every((msg) => msg.project_id !== offline.project.id));
  assert.equal((await request(`/api/inbox?unread=1&cursor=${page.data.next_cursor}`)).status, 400);
});

test("project and approval summaries share the registered identity and counts", async (t) => {
  const { project, request } = await fixture(t);
  const { project: alpha, store } = await project("alpha", true);
  store.enqueueJob({ id: "current", title: "Current job", run_id: "release" });
  store.enqueueJob({ id: "next", run_id: "release" });
  store.enqueueJob({ id: "backlog", run_id: "backlog-roadmap" });
  store.enqueueJob({ id: "failed", run_id: "release" });
  store.db.prepare("UPDATE jobs SET state = 'running' WHERE id = 'current'").run();
  store.db.prepare("UPDATE jobs SET state = 'failed' WHERE id = 'failed'").run();
  store.upsertPendingApproval({ id: "approve-release", member_id: "dev", command: "echo ready" });
  const summary = (await request("/api/projects")).data.projects.find((row) => row.id === alpha.id);
  assert.equal(summary.project_id, alpha.id);
  assert.equal(summary.project_name, "alpha");
  assert.equal(summary.group, "group-alpha");
  assert.equal(summary.jobs.running, 1);
  assert.equal(summary.jobs.queued, 2);
  assert.equal(summary.jobs.todo, 1);
  assert.equal(summary.alert_count, 1);
  assert.deepEqual(summary.running_jobs, [{ id: "current", title: "Current job" }]);
  const approval = (await request("/api/approvals")).data.approvals[0];
  assert.equal(approval.id, "approve-release");
  assert.equal(approval.project_id, alpha.id);
  assert.equal(approval.project_name, summary.project_name);
  assert.equal(approval.group, summary.group);
  assert.deepEqual(approval.jobs, summary.jobs);
  assert.equal(approval.alert_count, summary.alert_count);
});

test("quick replies route to the selected team's PM and atomically acknowledge with safe retry", async (t) => {
  const { project, request } = await fixture(t);
  const alpha = await project("alpha", true);
  const beta = await project("beta", true);
  const original = message(beta.store, "blocker", new Date().toISOString());
  const payload = { project_id: beta.project.id, message_id: original.id, body: "Proceed after QA" };
  assert.equal((await request("/api/inbox/reply", { ...payload, project_id: alpha.project.id })).status, 404);
  const failed = await request("/api/inbox/reply", { ...payload, body: "  " });
  assert.equal(failed.status, 400);
  assert.equal(beta.store.getMessage(original.id).status, "queued");
  const reply = await request("/api/inbox/reply", payload);
  assert.equal(reply.status, 200, JSON.stringify(reply.data));
  assert.equal(reply.data.acknowledged.status, "acked");
  assert.equal(reply.data.message.from_id, "lead");
  assert.equal(reply.data.message.to_id, "pm");
  assert.equal(reply.data.message.thread_id, "release");
  assert.equal(reply.data.message.reply_to, original.id);
  assert.equal((await request("/api/inbox/reply", payload)).data.message.id, reply.data.message.id);
  assert.equal(beta.store.listRepliesTo(original.id).length, 1);
  assert.equal(alpha.store.listRepliesTo(original.id).length, 0);
  assert.deepEqual((await request("/api/inbox?unread=1")).data.messages, []);
});
