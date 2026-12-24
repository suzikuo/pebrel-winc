import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { PassThrough, Writable } from "node:stream";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";

import { AcpClient } from "./acp-client.mjs";
import { AcpAgentSession } from "./acp-agent-session.mjs";
import { startAgentRuntimeHost } from "./agent-runtime-host.mjs";
import { evaluateRedlines } from "./redlines.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

const INIT_RESULT = {
  protocolVersion: 1,
  agentCapabilities: { loadSession: true, promptCapabilities: { image: true, audio: true, embeddedContext: true } },
  agentInfo: { name: "Recovery Test Agent", version: "1.0.0" },
};
const SESSION_NEW_RESULT = (sessionId) => ({
  sessionId,
  models: { availableModels: [{ modelId: "test-model", name: "Test Model" }], currentModelId: "test-model" },
  modes: { currentModeId: "default", availableModes: [{ id: "default", name: "Default" }] },
});
const PERMISSION_MCP = {
  sessionUpdate: "tool_call",
  toolCallId: "call_recovery_mcp",
  name: "call_mcp_tool",
  args: { Arguments: {}, ServerName: "pebrel-orch", ToolName: "team_inbox" },
  status: "pending",
  kind: "execute",
  title: "MCP Tool team_inbox",
  rawInput: { Arguments: {}, ServerName: "pebrel-orch", ToolName: "team_inbox" },
};
const PERMISSION_OPTIONS = [
  { optionId: "allow", name: "Allow", kind: "allow_once" },
  { optionId: "deny", name: "Deny", kind: "reject_once" },
];

class FakeAcpChild extends EventEmitter {
  pid = 5252;
  records = [];
  stdout = new PassThrough();
  stderr = new PassThrough();
  sessionCounter = 0;
  closed = false;

  stdin = new Writable({
    highWaterMark: 1,
    write: (chunk, _encoding, done) => {
      const text = chunk.toString();
      assert.ok(text.endsWith("\n"));
      const msg = JSON.parse(text);
      this.records.push(msg);
      done();
      if (msg.id !== undefined && typeof msg.method === "string") {
        queueMicrotask(() => this.#autoReply(msg));
      }
    },
  });

  #autoReply(msg) {
    if (msg.method === "initialize") this.sendResult(msg.id, INIT_RESULT);
    else if (msg.method === "session/new") this.sendResult(msg.id, SESSION_NEW_RESULT(`acp-sess-${++this.sessionCounter}`));
    else if (["session/set_mode", "session/set_model", "session/close", "session/set_config_option"].includes(msg.method)) {
      this.sendResult(msg.id, { configOptions: [] });
    }
  }

  sendRaw(record) {
    this.stdout.write(`${JSON.stringify(record)}\n`);
  }

  sendResult(id, result = {}) {
    this.sendRaw({ jsonrpc: "2.0", id, result });
  }

  sendServerRequest(id, method, params) {
    this.sendRaw({ jsonrpc: "2.0", id, method, params });
  }

  finish(code = 0) {
    if (this.closed) return;
    this.closed = true;
    for (const stream of [this.stdout, this.stderr]) stream.end();
    this.emit("exit", code, null);
    this.emit("close", code, null);
    this.stdin.destroy();
  }

  kill() {
    this.finish(0);
  }
}

async function setup(t, { timeoutSec = 0 } = {}) {
  const root = await fs.promises.mkdtemp(path.join(os.tmpdir(), "orch-approval-recovery-"));
  const bus = path.join(root, ".agent-bus");
  const hostDir = path.join(root, "host");
  await fs.promises.mkdir(bus, { recursive: true });
  await fs.promises.mkdir(hostDir, { recursive: true });
  const policy = {
    schema_version: 1,
    approval_mode: "manual",
    approval: { unattended_mode: false, ...(timeoutSec ? { escalation_timeout_sec: timeoutSec } : {}) },
  };
  await fs.promises.writeFile(path.join(bus, "policy.json"), JSON.stringify(policy));
  await fs.promises.writeFile(path.join(bus, "team.json"), JSON.stringify({
    team: "approval-recovery",
    approval_mode: "manual",
    approval_policy: { unattended_mode: false, ...(timeoutSec ? { escalation_timeout_sec: timeoutSec } : {}) },
    members: [{ id: "dev-opus", role: "dev", cli: "agy", model: "test-model" }],
  }));

  const children = [];
  const host = await startAgentRuntimeHost({
    dir: hostDir,
    createSession: (options) => {
      const child = new FakeAcpChild();
      children.push(child);
      return new AcpAgentSession({ ...options, client: new AcpClient({ child }) });
    },
  });
  await fs.promises.writeFile(path.join(hostDir, "host.json"), JSON.stringify(host.meta));

  let daemon;
  const server = http.createServer((req, res) => daemon.handleRequest(req, res));
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const mount = { id: "approval-recovery", url: `http://127.0.0.1:${server.address().port}`, runtimeHostDir: hostDir };
  const panes = new Map();
  const instance = { instance_generation: "gen-1", process_id: 901 };
  daemon = await orchFixture.standalone({
    projectRoot: root,
    busDir: bus,
    mount,
    pebrelListFn: () => ({ ok: true, result: { ...instance, panes: [...panes.values()] } }),
    pebrelReadViewportFn: () => "",
    pebrelSendFn: () => ({ ok: true }),
    pebrelPaneCloseFn: () => ({ ok: true }),
  });

  t.after(async () => {
    await daemon?.stop();
    for (const c of children) if (!c.closed) c.stdin.once("finish", () => c.finish(0));
    await host?.stop();
    await new Promise((resolve) => server.close(resolve));
    await fs.promises.rm(root, { recursive: true, force: true });
  });

  const headers = { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" };
  const bound = await fetch(`${daemon.meta.url}/members`, {
    method: "POST",
    headers,
    body: JSON.stringify({
      id: "dev-opus",
      role: "dev",
      cli: "agy",
      model: "test-model",
      worktree: root,
      pane_id: null,
      window_id: null,
      adapter_host: true,
    }),
  });
  const boundBody = await bound.json();
  assert.equal(boundBody.ok, true, JSON.stringify(boundBody));
  const started = (await daemon.rpcSessions.command("dev-opus", "snapshot")).session;
  assert.ok(started);

  const child = children[0];
  const stream = async (since = 0, limit = 100, tail = false) =>
    (await fetch(`${daemon.meta.url}/members/dev-opus/stream?since_seq=${since}&limit=${limit}${tail ? "&tail=1" : ""}`, { headers })).json();
  const snapshot = async () => (await fetch(`${daemon.meta.url}/snapshot`, { headers })).json();
  const approvals = async (status = "pending") => (await fetch(`${daemon.meta.url}/approvals?status=${status}`, { headers })).json();
  const members = async () => (await fetch(`${daemon.meta.url}/members`, { headers })).json();
  const post = async (pathname, body = {}) => {
    const res = await fetch(`${daemon.meta.url}${pathname}`, { method: "POST", headers, body: JSON.stringify(body) });
    return { status: res.status, data: await res.json() };
  };
  const permission = async (id) => {
    child.sendServerRequest(id, "session/request_permission", {
      sessionId: started.pane.agent.session_id,
      toolCall: { ...PERMISSION_MCP, toolCallId: id },
      options: PERMISSION_OPTIONS,
    });
    await daemon.reconcile();
    await delay(50);
    return (await approvals("pending")).approvals.find((row) => row.member_id === "dev-opus");
  };
  const replyFor = async (id) => {
    for (let i = 0; i < 60; i++) {
      const hit = child.records.find((record) => record.id === id && record.result);
      if (hit) return hit;
      await delay(20);
    }
    return child.records.find((record) => record.id === id && record.result);
  };
  return { root, bus, hostDir, daemon, child, headers, started, stream, snapshot, approvals, members, post, permission, replyFor };
}

test("auto-all degraded redline scan tolerates blank command heads without throwing", () => {
  assert.deepEqual(evaluateRedlines({ kind: "command", command: 'echo hi\n"' }, null, { autoAll: true }), { hit: false });
  assert.deepEqual(evaluateRedlines({ kind: "command", command: "$env:X = 'a'\n\n  \"\n; | &" }, null, { autoAll: true }), { hit: false });
  assert.equal(evaluateRedlines({ kind: "command", command: "mkfs.ext4 /dev/example" }, null, { autoAll: true }).hit, true);
});

test("pending permission shows a card, delivers decision, keeps failure diagnostics and recovers without requeue", async (t) => {
  const f = await setup(t);
  const row = await f.permission("p-recover");
  assert.ok(row);
  assert.equal(row.source, "acp");
  assert.equal(row.delivery.state, "awaiting_decision");

  const liveSnapshot = await f.snapshot();
  const liveMember = liveSnapshot.members.find((member) => member.id === "dev-opus");
  assert.equal(liveMember.waiting_permission, true);
  assert.equal(liveSnapshot.permission_issues.length, 1);
  assert.equal(liveSnapshot.permission_issues[0].approval_id, row.id);
  const liveStream = await f.stream(0, 100, true);
  assert.equal(liveStream.waiting_permission, true);
  assert.equal(liveStream.pending_permissions.length, 1);
  assert.equal((await f.members()).members.find((member) => member.id === "dev-opus").waiting_permission, true);

  const beforeMember = f.daemon.store.getMember("dev-opus");
  const beforeJobs = f.daemon.store.listJobs().length;
  const originalCommand = f.daemon.rpcSessions.command.bind(f.daemon.rpcSessions);
  let failDelivery = true;
  f.daemon.rpcSessions.command = async (memberId, action, input) => {
    if (failDelivery && action === "permission") return { ok: false, error: "agent_runtime_host_unavailable" };
    return originalCommand(memberId, action, input);
  };

  const decided = await f.post(`/approvals/${encodeURIComponent(row.id)}/decide`, { status: "allowed", decided_by: "human" });
  assert.equal(decided.status, 200);
  assert.equal(decided.data.ok, true);
  assert.equal(decided.data.approval.status, "allowed");
  assert.equal(decided.data.delivered, false);
  assert.equal(decided.data.delivery.state, "delivery_failed");
  assert.match(decided.data.delivery_error, /agent_runtime_host_unavailable/);
  assert.ok(decided.data.recovery_actions.some((action) => action.path === `/approvals/${row.id}/recover`));
  assert.equal(await f.replyFor("p-recover"), undefined, "failed delivery must not consume the ACP request");

  await f.daemon.reconcile();
  assert.equal((await f.approvals("pending")).approvals.length, 0);
  assert.equal((await f.approvals("all")).approvals.length, 1, "reconcile must not create a duplicate approval row");
  assert.equal((await f.approvals("all")).approvals[0].delivery.state, "delivery_failed");
  const issueSnapshot = await f.snapshot();
  assert.equal(issueSnapshot.permission_issues.length, 1);
  assert.match(issueSnapshot.permission_issues[0].reason_zh, /agent_runtime_host_unavailable/);
  assert.ok(issueSnapshot.permission_issues[0].recovery_actions.some((action) => action.path === `/approvals/${row.id}/recover`));
  const issueStream = await f.stream(0, 100, true);
  assert.equal(issueStream.permission_issues.length, 1);
  assert.ok(issueStream.recovery_actions.length > 0);

  failDelivery = false;
  const recovered = await f.post(`/approvals/${encodeURIComponent(row.id)}/recover`, {});
  assert.equal(recovered.status, 200);
  assert.equal(recovered.data.ok, true);
  assert.equal(recovered.data.recovered, true);
  assert.equal(recovered.data.outcome, "delivered");
  assert.equal(recovered.data.delivery.state, "delivered");
  assert.equal(recovered.data.approval.status, "allowed", "recovery must preserve the existing decision");
  assert.equal(recovered.data.workspace_preserved, true);
  assert.equal(recovered.data.current_job_id, beforeMember.current_job_id ?? null);
  assert.deepEqual(await f.replyFor("p-recover").then((reply) => reply.result), { outcome: { outcome: "selected", optionId: "allow" } });

  const afterMember = f.daemon.store.getMember("dev-opus");
  assert.equal(afterMember.state, beforeMember.state);
  assert.equal(afterMember.pane_id, beforeMember.pane_id);
  assert.equal(afterMember.current_job_id ?? null, beforeMember.current_job_id ?? null);
  assert.equal(f.daemon.store.listJobs().length, beforeJobs, "recovery must not requeue or duplicate jobs");

  const retried = await f.post(`/approvals/${encodeURIComponent(row.id)}/decide`, { status: "allowed", decided_by: "human" });
  assert.equal(retried.status, 200);
  assert.equal(retried.data.retried, true);
  assert.equal(retried.data.delivered, true);
  assert.equal(retried.data.approval.status, "allowed");
  const conflict = await f.post(`/approvals/${encodeURIComponent(row.id)}/decide`, { status: "denied", decided_by: "human" });
  assert.equal(conflict.status, 409);
  assert.equal(conflict.data.error, "approval_already_decided");

  const audit = f.daemon.store.listAudit(100);
  assert.ok(audit.some((entry) => entry.action === "approval_decide" && entry.decision === "allowed"));
  assert.ok(audit.some((entry) => entry.action === "acp_permission_delivery_failed"));
  assert.ok(audit.some((entry) => entry.action === "approval_recover" && entry.decision === "delivered"));
  assert.ok(audit.some((entry) => entry.action === "acp_permission_delivery_recovered"));
});

test("cancel, timeout, process exit and session replacement converge approvals and isolate old sessions", async (t) => {
  const f = await setup(t, { timeoutSec: 1 });

  const cancelledRow = await f.permission("p-cancel");
  assert.ok(cancelledRow);
  const cancelled = await f.post("/agent-sessions/dev-opus", { action: "cancel", session_id: f.started.id });
  assert.equal(cancelled.status, 200);
  await delay(30);
  assert.equal((await f.approvals("pending")).approvals.length, 0);
  const cancelledAfter = (await f.approvals("all")).approvals.find((row) => row.id === cancelledRow.id);
  assert.equal(cancelledAfter.status, "dismissed");
  assert.equal(await f.replyFor("p-cancel").then((reply) => reply.result.outcome.outcome), "cancelled");
  const cancelledStream = await f.stream(0, 100, true);
  assert.equal(Boolean(cancelledStream.waiting_permission), false);
  assert.equal(cancelledStream.events.filter((event) => event.type === "permission").at(-1).data.status, "cancelled");

  const timeoutRow = await f.permission("p-timeout");
  assert.ok(timeoutRow);
  f.daemon.store.db.prepare("UPDATE approvals SET escalated_at = ? WHERE id = ?").run("2000-01-01T00:00:00.000Z", timeoutRow.id);
  const swept = await f.daemon.sweepApprovals();
  assert.equal(swept.denied >= 1, true);
  assert.equal(await f.replyFor("p-timeout").then((reply) => reply.result.outcome.outcome), "selected");
  assert.equal(await f.replyFor("p-timeout").then((reply) => reply.result.outcome.optionId), "deny");
  assert.equal((await f.approvals("pending")).approvals.length, 0);
  assert.equal((await f.approvals("all")).approvals.find((row) => row.id === timeoutRow.id).status, "denied");
  assert.ok(f.daemon.store.listAudit(100).some((entry) => entry.action === "approval_timeout_deny"));
  assert.equal(Boolean((await f.stream(0, 100, true)).waiting_permission), false);

  const exitRow = await f.permission("p-exit");
  assert.ok(exitRow);
  const undelivered = f.daemon.store.upsertPendingApproval({
    member_id: exitRow.member_id, source: "acp", command: "git diff",
    fingerprint: exitRow.fingerprint.replace(/:[^:]+$/, ":p-exit-undelivered"),
  });
  assert.notEqual(undelivered.id, exitRow.id);
  assert.ok(f.daemon.store.decideApprovalIfPending(undelivered.id, { status: "allowed" }).ok);
  f.child.finish(0);
  await delay(80);
  await f.daemon.reconcile();
  await delay(30);
  assert.equal((await f.approvals("pending")).approvals.length, 0);
  const approvals = (await f.approvals("all")).approvals;
  assert.equal(approvals.find((row) => row.id === exitRow.id).status, "dismissed");
  const archived = approvals.find(row => row.id === undelivered.id);
  assert.equal(archived.status, "allowed");
  assert.equal(archived.delivery_state, "converged");
  assert.ok(f.daemon.store.listAudit(100).some(row => row.action === "approval_auto_dismiss" && row.detail.includes(undelivered.id)));
  assert.equal(f.daemon.store.getMember("dev-opus").waiting_permission, undefined);
  const exitSnapshot = await f.snapshot();
  assert.equal(exitSnapshot.members.find((member) => member.id === "dev-opus").waiting_permission, false);
  const exitStream = await f.stream(0, 100, true);
  assert.equal(Boolean(exitStream.waiting_permission), false);
  assert.equal(exitStream.events.filter((event) => event.type === "permission").at(-1).data.status, "cancelled");
});

test("member permission recovery preserves workspace and existing decision audit", async (t) => {
  const f = await setup(t);
  const row = await f.permission("p-member-recover");
  assert.ok(row);
  const beforeMember = f.daemon.store.getMember("dev-opus");
  const beforeJobs = f.daemon.store.listJobs().length;

  const inspected = await f.post("/members/dev-opus/permissions/recover", {});
  assert.equal(inspected.status, 200);
  assert.equal(inspected.data.ok, true);
  assert.equal(inspected.data.workspace_preserved, true);
  assert.equal(inspected.data.current_job_id ?? null, beforeMember.current_job_id ?? null);
  const inspectedPerm = inspected.data.permissions.find((item) => item.permission_id === "p-member-recover");
  assert.equal(inspectedPerm.approval_id, row.id);
  assert.equal(inspectedPerm.state, "awaiting_decision");
  assert.equal(await f.replyFor("p-member-recover"), undefined, "inspection must not consume the request");

  const decided = await f.post("/members/dev-opus/permissions/recover", {
    session_id: f.started.pane.agent.session_id,
    permission_id: "p-member-recover",
    approval_id: row.id,
    status: "allowed",
  });
  assert.equal(decided.status, 200);
  assert.equal(decided.data.ok, true);
  const decidedPerm = decided.data.permissions.find((item) => item.permission_id === "p-member-recover");
  assert.equal(decidedPerm.approval_status, "allowed");
  assert.equal(decidedPerm.state, "delivered");
  assert.deepEqual((await f.replyFor("p-member-recover")).result, { outcome: { outcome: "selected", optionId: "allow" } });
  assert.equal((await f.approvals("all")).approvals.find((item) => item.id === row.id).status, "allowed");

  const afterMember = f.daemon.store.getMember("dev-opus");
  assert.equal(afterMember.state, beforeMember.state);
  assert.equal(afterMember.pane_id, beforeMember.pane_id);
  assert.equal(afterMember.current_job_id ?? null, beforeMember.current_job_id ?? null);
  assert.equal(f.daemon.store.listJobs().length, beforeJobs);
  assert.equal((await f.snapshot()).members.find((member) => member.id === "dev-opus").waiting_permission, false);
  const audit = f.daemon.store.listAudit(100);
  assert.ok(audit.some((entry) => entry.action === "permission_recover" && entry.decision === "checked"));
  assert.ok(audit.some((entry) => entry.action === "approval_decide" && entry.decision === "allowed"));

  const cancelRow = await f.permission("p-member-cancel");
  assert.ok(cancelRow);
  const cancelled = await f.post("/members/dev-opus/permissions/recover", {
    session_id: f.started.pane.agent.session_id,
    permission_id: "p-member-cancel",
    status: "dismissed",
  });
  assert.equal(cancelled.status, 200);
  assert.equal((await f.approvals("all")).approvals.find((item) => item.id === cancelRow.id).status, "dismissed");
  assert.deepEqual((await f.replyFor("p-member-cancel")).result, { outcome: { outcome: "cancelled" } });
  assert.equal((await f.snapshot()).members.find((member) => member.id === "dev-opus").waiting_permission, false);
});

test("direct agent-session permission updates, audits and refuses conflicting decisions", async (t) => {
  const f = await setup(t);
  const row = await f.permission("p-direct");
  assert.ok(row);
  const direct = await f.post("/agent-sessions/dev-opus", {
    action: "permission",
    session_id: f.started.id,
    permission_id: "p-direct",
    status: "denied",
  });
  assert.equal(direct.status, 200);
  assert.equal(direct.data.ok, true);
  assert.equal(direct.data.delivery.delivered, true);
  assert.deepEqual((await f.replyFor("p-direct")).result, { outcome: { outcome: "selected", optionId: "deny" } });
  const after = (await f.approvals("all")).approvals.find((item) => item.id === row.id);
  assert.equal(after.status, "denied");
  assert.equal(after.decided_by, "human:agent-session");
  const audit = f.daemon.store.listAudit(100);
  assert.ok(audit.some((entry) => entry.action === "approval_decide" && entry.decision === "denied"));
  const deniedStream = await f.stream(0, 100, true);
  assert.equal(Boolean(deniedStream.waiting_permission), false);
  assert.equal(deniedStream.events.filter((event) => event.type === "permission").at(-1).data.status, "denied");

  const conflict = await f.post("/agent-sessions/dev-opus", {
    action: "permission",
    session_id: f.started.id,
    permission_id: "p-direct",
    status: "allowed",
  });
  assert.equal(conflict.status, 409);
  assert.equal(conflict.data.ok, false);
  assert.equal((await f.approvals("all")).approvals.find((item) => item.id === row.id).status, "denied");
});

test("old session permission requests cannot affect a replaced session", async (t) => {
  const f = await setup(t);
  const oldSessionId = f.started.pane.agent.session_id;
  const replaced = await f.daemon.rpcSessions.command("dev-opus", "new_session", { id: f.started.id });
  assert.equal(replaced.ok, true, JSON.stringify(replaced));
  const newSessionId = replaced.session.pane.agent.session_id;
  assert.notEqual(newSessionId, oldSessionId);

  f.child.sendServerRequest("p-old-session", "session/request_permission", {
    sessionId: oldSessionId,
    toolCall: PERMISSION_MCP,
    options: PERMISSION_OPTIONS,
  });
  let oldReply;
  for (let i = 0; i < 40; i++) {
    oldReply = f.child.records.find((record) => record.id === "p-old-session");
    if (oldReply) break;
    await delay(15);
  }
  assert.deepEqual(oldReply?.result, { outcome: { outcome: "cancelled" } });
  await f.daemon.reconcile();
  await delay(30);
  assert.equal((await f.approvals("pending")).approvals.length, 0);
  const snap = await f.daemon.rpcSessions.command("dev-opus", "snapshot");
  assert.equal(snap.ok, true);
  assert.equal((snap.session.pending_permissions ?? []).length, 0);
});
