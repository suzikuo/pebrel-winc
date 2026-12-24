import assert from "node:assert/strict";
import { spawn, execFile } from "node:child_process";
import { promisify } from 'node:util';
import { contextLimit } from './headless-guard.mjs';
import { localOverview } from './local-overview.mjs';
import { CLI_LOGIN_SCRIPT } from './wsl-env.mjs';
import { OrchStore } from './db.mjs';
import { DatabaseSync } from 'node:sqlite';
import { TURN_SCHEMA } from './turn-ledger.mjs';
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { needsThreadIsolation } from "./orch-daemon.mjs";
import { panesFromSnapshot } from "./attention-dispatcher.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

const reset = { ok: false, error: { code: "cli_transport_error", message: "os error 10054" } };
const success = { ok: true };

async function fixture(t, options = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-delivery-"));
  const panes = new Map();
  const sends = [];
  let now = Date.now();
  let daemon;
  const controls = {
    advance: (ms) => { now += ms; },
    sends,
    panes,
    root,
    send: () => success,
    list: () => ({ ok: true, result: { panes: [...panes.values()] } }),
    bind(id, paneId, role = id, lifecycle = true) {
      panes.set(paneId, { pane_id: paneId, task_state: "idle", state_change_seq: 1,
        agent: lifecycle ? { session_id: `session-${paneId}` } : {} });
      daemon.store.upsertMember({ id, role, cli: "pi", pane_id: paneId });
    },
    paneState(paneId, state) {
      const pane = panes.get(paneId);
      pane.task_state = state;
      pane.state_change_seq += 1;
    },
    async end(paneId) {
      controls.paneState(paneId, "running");
      await daemon.reconcile();
      controls.paneState(paneId, "finished");
      await daemon.reconcile();
    },
    async http(api, body, method = body === undefined ? 'GET' : 'POST') {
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
    async confirm(member, token) {
      const res = await fetch(`${daemon.meta.url}/mcp/delivery-confirm`, {
        method: "POST",
        headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" },
        body: JSON.stringify({ token, member_id: member }),
      });
      return { status: res.status, body: await res.json() };
    },
    async restart() {
      await daemon.stop();
      await start();
    },
    get daemon() { return daemon; },
  };
  const start = async () => {
    daemon = await orchFixture.standalone({
      projectRoot: root,
      keepaliveEnabled: false,
      nowFn: () => now,
      pebrelListFn: () => controls.list(),
      pebrelSendFn: (paneId, _windowId, text) => {
        sends.push({ paneId, text });
        if (text === "/new") {
          const pane = panes.get(paneId);
          pane.agent.session_id += "-new";
          controls.paneState(paneId, "idle");
          return success;
        }
        return controls.send(paneId, text);
      },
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

for (const cli of ['pi', 'agy']) test(`headless ${cli} respects the active turn and drains after turn_finished`, async t => {
  const pane = { member_id: 'lead', pane_id: null, rpc_session: 'rpc', task_state: 'idle', state_change_seq: 1,
    agent: { session_id: 'context' } };
  const calls = [];
  let finished, fail = false;
  const f = await fixture(t, { agentSessions: {
    wantsRpc: () => true, decorate: async () => [pane], watchTurns: cb => { finished = cb; },
    command: async (_, action, input) => { calls.push({ action, ...input }); return { ok: !fail }; },
  } });
  const { store, reconcile } = f.daemon;
  store.upsertMember({ id: 'lead', cli, is_coordinator: true, state: 'idle', pane_id: null });
  store.headless.add('lead');
  const send = (thread_id, from_id, attachments = []) => store.sendMessage({ thread_id, from_id, to_id: 'lead', body: 'update', attachments });
  send('chat', 'human', ['/tmp/example file.png']);
  await reconcile();
  assert.match(calls[0].text, /example file.png/);
  const epoch = () => store.db.prepare('SELECT max(turn_epoch) AS n FROM turns').get().n;
  const first = epoch();
  pane.task_state = 'running'; pane.state_change_seq++;
  const user = send('chat', 'human', ['a.png']);
  f.advance(1);
  const peer = send('chat', 'worker');
  const other = send('different', 'human');
  await reconcile(); await reconcile();
  assert.equal(epoch(), first);
  assert.equal(store.getMessage(other.id).status, 'queued');
  assert.deepEqual(calls.slice(1).map(c => c.method), cli === 'pi' ? ['steer', 'follow_up'] : []);
  for (const msg of [user, peer]) assert.equal(store.getMessage(msg.id).status, cli === 'pi' ? 'delivered' : 'queued');
  fail = true;
  const retry = send('chat', 'human');
  await reconcile();
  assert.equal(store.getMessage(retry.id).status, 'queued');
  fail = false;
  const beforeRetry = calls.length;
  await reconcile();
  assert.equal(calls.length, beforeRetry);
  assert.equal(store.getMessage(retry.id).status, 'queued');
  pane.task_state = 'finished'; pane.state_change_seq++;
  finished();
  for (let i = 0; i < 30 && epoch() === first; i++) await new Promise(resolve => setImmediate(resolve));
  assert.ok(epoch() > first);
  assert.equal(calls.at(-1).action, 'send_turn');
});

function message(store, to_id = "dev", body = "Please check the build") {
  return store.sendMessage({ from_id: "lead", to_id, body });
}

test('thread history returns the newest hundred in chronological insertion order', async t => {
  const { store } = (await fixture(t)).daemon;
  const stamp = store.db.prepare('UPDATE messages SET created_at = ? WHERE id = ?');
  for (let i = 0; i < 105; i++) {
    const msg = message(store, 'dev', String(i));
    stamp.run(i < 53 ? '2026-12-16T00:00:00Z' : '2026-12-16T00:00:01Z', msg.id);
  }
  const rows = store.listThreadMessages('general', 100);
  assert.deepEqual(rows.map(row => row.body), Array.from({ length: 100 }, (_, i) => String(i + 5)));
});

function job(store, id, fields = {}) {
  return store.enqueueJob({ id, run_id: "run", title: id, role: "dev", ...fields });
}

function writeTeam(f, routes) {
  fs.writeFileSync(path.join(f.root, ".agent-bus", "team.json"), JSON.stringify({ collaboration_routes: routes }));
}

function audit(store, action) {
  return store.db.prepare("SELECT * FROM audit_log WHERE action = ? ORDER BY id").all(action);
}

test("Pebrel event envelopes expose the authoritative pane lifecycle snapshot", () => {
  const pane = { id: 10, task_state: "finished", state_change_seq: 7, agent: { session_id: "session-10", state_source: "osc7501" } };
  const frame = { event: "runtime.snapshot", revision: 42,
    data: { windows: [{ id: 1, tabs: [{ panes: [pane] }] }] } };
  const observed = panesFromSnapshot(frame).get(10);
  assert.equal(observed.state_change_seq, 7);
  assert.equal(observed.task_state, "finished");
  assert.equal(observed.agent.session_id, "session-10");
});

test("pane list retries transport errors and a confirmed send delivers the original message", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10);
  const { store, reconcile } = f.daemon;
  const msg = message(store);
  const idle = f.list;
  let listFailures = 2;
  f.list = () => listFailures-- > 0 ? reset : idle();
  await reconcile();
  assert.equal(f.sends.length, 1);
  assert.match(f.sends[0].text, new RegExp(msg.id));
  assert.equal(store.getMessage(msg.id).status, "delivered");
  assert.equal(store.getMessage(msg.id).retry_count, 1);
});

test("PTY attention never reads the terminal for approval", async (t) => {
  let reads = 0;
  const f = await fixture(t, {
    pebrelReadFn: () => {
      reads += 1;
      throw new Error('unexpected terminal read');
    },
  });
  f.bind("dev", 10);
  f.daemon.store.upsertMember({ id: "dev", cli: "agy" });
  f.panes.get(10).task_state = "attention";
  await f.daemon.reconcile();
  assert.equal(reads, 0);
  assert.deepEqual(f.sends, []);
});

test("previously delivered ordinary messages stay available without replay after restart", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10);
  const msg = message(f.daemon.store);
  f.daemon.store.db.prepare(`UPDATE messages SET status = 'delivered', retry_count = 3 WHERE id = ?`).run(msg.id);
  await f.restart();
  await f.daemon.reconcile();
  assert.equal(f.sends.length, 0);
  const seen = await f.mcp("dev", "team_inbox");
  assert.equal(seen.messages[0].status, "seen");
  assert.deepEqual((await f.mcp("dev", "team_inbox")).messages, []);
});

test("an ambiguous send does not repeat while the original turn may be running", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10);
  const { store, reconcile } = f.daemon;
  const msg = message(store);
  f.send = () => reset;
  await reconcile();
  f.advance(120_000);
  await reconcile();
  assert.equal(f.sends.length, 1);
  assert.equal(audit(store, "turn_delivery_uncertain").length, 1);
  assert.equal((await f.mcp("dev", "team_inbox")).messages[0].id, msg.id);
  await f.end(10);
  assert.equal(f.sends.length, 1);
  assert.equal(store.getMessage(msg.id).status, "seen");
  assert.match((await f.mcp("dev", "team_ack", { message_id: msg.id })).error, /unknown tool/);
});

function obligation(receipt, kind) {
  const row = receipt.pending_obligations.find((candidate) => candidate.kind === kind);
  assert.ok(row?.turn_epoch, JSON.stringify(receipt));
  return { obligation_id: row.id, turn_epoch: row.turn_epoch };
}

test("async ask, seen, restart, stale epoch, correction and callback are independent", async (t) => {
  const f = await fixture(t);
  f.bind("author", 10);
  f.bind("reviewer", 11, "review");
  const asked = await f.mcp("author", "team_ask", { to: "reviewer", question: "Check this result", thread_id: "check" });
  assert.equal(asked.state, "pending");
  await f.daemon.reconcile();
  const inbox = await f.mcp("reviewer", "team_inbox");
  const first = obligation(inbox, "ask");
  assert.equal(inbox.messages[0].status, "seen");
  assert.deepEqual(inbox.next_allowed_actions, ["reply_ask"]);
  await f.restart();
  f.advance(40_000);
  await f.daemon.reconcile();
  assert.equal(f.sends.length, 1);
  await f.end(11);
  assert.match(f.sends.at(-1).text, /correction\(1\)/);
  const next = obligation(await f.mcp("reviewer", "team_inbox"), "ask");
  assert.equal(next.obligation_id, first.obligation_id);
  assert.ok(next.turn_epoch > first.turn_epoch);
  assert.equal((await f.mcp("reviewer", "reply_ask", { ...first, body: "stale" })).error, "stale_turn_epoch");
  assert.equal((await f.mcp("author", "reply_ask", { ...next, body: "foreign" })).error, "obligation_not_found");
  const accepted = await f.mcp("reviewer", "reply_ask", { ...next, body: "Verified" });
  assert.equal(accepted.reply.reply_to, asked.question_id);
  assert.equal(accepted.reply.to_id, "author");
  assert.deepEqual(accepted.pending_obligations, []);
  assert.equal((await f.mcp("reviewer", "reply_ask", { ...next, body: "duplicate" })).reply.id, accepted.reply.id);
  await f.end(11);
  assert.equal(f.daemon.store.listRepliesTo(asked.question_id).length, 1);
  assert.equal((await f.mcp("author", "team_inbox")).messages[0].id, accepted.reply.id);
  const corrections = f.daemon.store.listEventsSince().filter((event) => event.kind === "obligation.correction_due");
  assert.equal(corrections.length, 1);
});

test("three ended review turns escalate to the configured coordinator and keep the DAG dependency gated", async (t) => {
  const f = await fixture(t);
  f.bind("case-owner", 11, "review");
  f.bind("director", 12, "CEO");
  f.bind("dev", 13);
  const { store } = f.daemon;
  store.createRun({ id: "run", title: "Review" });
  job(store, "for-review");
  store.completeJob("for-review", { status: "review" });
  job(store, "dependent", { depends_on: ["for-review"] });
  await f.daemon.reconcile();
  let last;
  for (let n = 0; n < 3; n += 1) {
    const pending = await f.mcp("case-owner", "team_inbox");
    last = obligation(pending, "job_review");
    await f.end(11);
  }
  const wakes = f.sends.filter(({ paneId }) => paneId === 11);
  assert.equal(wakes.length, 3);
  assert.match(wakes[1].text, /correction/);
  assert.match(wakes[2].text, /correction/);
  const escalated = store.db.prepare("SELECT state, failed_turns FROM obligations WHERE id = ?").get(last.obligation_id);
  assert.deepEqual({ ...escalated }, { state: "escalated", failed_turns: 3 });
  const alert = (await f.mcp("director", "team_inbox")).messages[0];
  assert.match(alert.body, /remains unresolved after 3 ended turns/);
  assert.equal(store.getJob("dependent").state, "queued");
});

test("a failed dispatch is queued, retries during its lease, and an old generation cannot ACK a replacement lease", async (t) => {
  const f = await fixture(t, { leaseTtlMs: 15_000 });
  f.bind("dev", 10, "dev", false);
  const { store, reconcile } = f.daemon;
  store.createRun({ id: "run", title: "Wake tests" });
  job(store, "assigned-work");
  f.send = () => ({ ok: false, error: { code: "pane_not_found" } });
  await reconcile();
  assert.equal(f.sends.length, 1, "business errors do not use short transport retries");
  const original = store.getJob("assigned-work");
  const [dispatch] = store.listInbox("dev");
  assert.equal(dispatch.status, "queued");
  f.advance(10_000);
  f.send = () => success;
  await reconcile();
  assert.equal(f.sends.length, 2);
  assert.equal(store.getMessage(dispatch.id).status, "delivered");
  assert.equal(store.getJob(original.id).assigned_at, original.assigned_at);

  f.advance(5_001);
  const expired = await f.mcp("dev", "job_ack", { job_id: original.id, assigned_at: original.assigned_at });
  assert.equal(expired.error, "lease_expired");
  await reconcile();
  const current = store.getJob(original.id);
  assert.notEqual(current.assigned_at, original.assigned_at);
  const stale = await f.mcp("dev", "job_ack", { job_id: original.id, assigned_at: original.assigned_at });
  assert.equal(stale.error, "lease_expired");
  assert.equal(store.getJob(original.id).state, "assigned");
  assert.deepEqual(store.listInbox("dev").map(({ id }) => id), [dispatch.id]);
  const args = { job_id: current.id, assigned_at: current.assigned_at };
  const first = await f.mcp("dev", "job_ack", args);
  const replayed = await f.mcp("dev", "job_ack", args);
  assert.deepEqual(replayed.job, first.job);
  assert.equal(first.job.state, "running");
  assert.equal(store.listEventsSince(0, 100).filter((event) => event.kind === "job.acknowledged").length, 1);
});

test("the periodic reconcile recovers after pane-list failure without an external kick", { timeout: 10_000 }, async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10);
  const idle = f.list;
  f.list = () => reset;
  const { store, reconcile } = f.daemon;
  const msg = message(store);
  await reconcile();
  assert.equal(f.sends.length, 0);
  assert.equal(store.getMessage(msg.id).status, "queued");
  f.list = idle;
  for (let i = 0; i < 65 && store.getMessage(msg.id).status === "queued"; i += 1) await sleep(100);
  assert.equal(store.getMessage(msg.id).status, "delivered");
  assert.equal(f.sends.length, 1);
});

test("HTTP and MCP inboxes only inject the first session skeleton and never query FTS", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10);
  const { store, reconcile } = f.daemon;
  store.createRun({ id: "run", title: "Delivery" });
  job(store, "feature");
  const dir = path.join(f.root, ".agent-bus", "memory");
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, "MEMORY.md"), "# Project rule\n");
  await reconcile();
  const match = t.mock.method(store, "matchMemories");
  const first = await f.mcp("dev", "team_inbox");
  assert.equal(first.jobs[0].id, "feature");
  assert.equal(first.project_memory.content, "# Project rule");
  const next = await f.http("/inbox/dev?seen=1");
  assert.equal(next.project_memory.reason, "already_injected");
  for (const inbox of [first, next]) {
    assert.deepEqual(inbox.memories, []);
    assert.equal(inbox.memory_hint, "");
  }
  assert.equal(match.mock.callCount(), 0);
  assert.equal((await f.mcp("dev", "memory_match", { query: "feature" })).ok, true);
  assert.equal(match.mock.callCount(), 1);
  assert.equal((await f.mcp("dev", "memory_list")).ok, true);
  f.panes.get(10).agent.session_id = "new-session";
  await reconcile();
  assert.equal((await f.http("/inbox/dev")).project_memory.injected, true);
  assert.equal(match.mock.callCount(), 1);
});

test("job artifact, rework and approval update the Task Pool atomically", async (t) => {
  const f = await fixture(t);
  f.bind("builder", 10, "dev");
  f.bind("reviewer", 11, "review");
  const { store, reconcile } = f.daemon;
  store.createRun({ id: "run", title: "Delivery" });
  job(store, "feature");
  await reconcile();
  const artifact = obligation(await f.mcp("builder", "team_inbox"), "job_artifact");
  assert.equal((await f.mcp("builder", "job_complete", { job_id: "feature" })).error, "use_compound_job_action");
  const delivery = await f.mcp("builder", "submit_turn_artifact", { ...artifact, report_path: "report.md" });
  assert.equal(delivery.job.state, "review");
  assert.equal(delivery.job.report_path, "report.md");
  await f.end(10);
  const review = obligation(await f.mcp("reviewer", "team_inbox"), "job_review");
  const restarted = await f.mcp("reviewer", "request_rework", { ...review, body: "Please revise" });
  assert.equal(restarted.job.rework_count, 1);
  assert.equal((await f.mcp("reviewer", "request_rework", { ...review, body: "retry" })).job.rework_count, 1);
  await f.end(11);
  const revised = obligation(await f.mcp("builder", "team_inbox"), "job_artifact");
  assert.notEqual(revised.obligation_id, artifact.obligation_id);
  await f.mcp("builder", "submit_turn_artifact", { ...revised, body: "Revised" });
  await f.end(10);
  const second = obligation(await f.mcp("reviewer", "team_inbox"), "job_review");
  const approved = await f.mcp("reviewer", "approve_review", second);
  assert.equal(approved.job.state, "done");
  assert.equal(store.getRun("run").state, "done");
  assert.equal((await f.mcp("reviewer", "approve_review", second)).job.state, "done");
});

async function contribution(f, member, tool, body, action) {
  const inbox = await f.mcp(member, "team_inbox");
  return f.mcp(member, tool, { ...obligation(inbox, "protocol"), body, action });
}

test("two-member review-pair keeps artifacts and routes repeated review without a PM seat", async (t) => {
  const f = await fixture(t);
  f.bind("writer", 10, "CEO");
  f.bind("reader", 11);
  const thread = await f.http("/threads", { id: "peer", protocol: "review-pair", participants: { writer: "impl", reader: "review" } });
  assert.equal(thread.protocol.state, "implementing");
  await f.daemon.reconcile();
  assert.equal((await contribution(f, "writer", "submit_turn_artifact", "Draft one")).state, "reviewing");
  await f.end(10);
  assert.equal((await contribution(f, "reader", "request_rework", "Clarify details")).state, "implementing");
  await f.end(11);
  assert.equal((await contribution(f, "writer", "submit_turn_artifact", "Draft two")).state, "reviewing");
  await f.end(10);
  const inbox = await f.mcp("reader", "team_inbox");
  assert.match(inbox.working_snapshot, /Draft one[\s\S]*Clarify details[\s\S]*Draft two/);
  assert.equal((await f.mcp("reader", "approve_review", obligation(inbox, "protocol"))).state, "approved");
  assert.equal(f.sends.filter(({ text }) => text === "/new").length, 0);
  assert.equal((await f.http("/threads/peer/protocol")).protocol.state, "approved");
});

test("brainstorm dispatches three parallel turns, waits for all and gives synthesis to its moderator", async (t) => {
  const f = await fixture(t);
  f.bind("a", 10, "CEO");
  f.bind("b", 11);
  f.bind("c", 12);
  const members = ["a", "b", "c"];
  const thread = await f.http("/threads", { id: "ideas", protocol: "brainstorm", participants: { a: "member", b: "member", c: "member" }, moderator: "a" });
  assert.equal(thread.ok, true);
  await f.daemon.reconcile();
  assert.deepEqual(f.sends.map((send) => send.paneId).sort(), [10, 11, 12]);
  for (const [i, member] of members.entries()) {
    const outcome = await contribution(f, member, "submit_turn_artifact", `Idea ${member}`);
    assert.equal(outcome.state, i === 2 ? "critique" : "propose");
  }
  for (const pane of [10, 11, 12]) await f.end(pane);
  for (const [i, member] of members.entries()) {
    const outcome = await contribution(f, member, "submit_turn_artifact", `Critique ${member}`);
    assert.equal(outcome.state, i === 2 ? "synthesize" : "critique");
  }
  for (const pane of [10, 11, 12]) await f.end(pane);
  assert.equal((await contribution(f, "a", "submit_turn_artifact", "Combined result")).state, "done");
  assert.ok(f.sends.some(({ text }) => text === "/new"));
  const stored = f.daemon.store.db.prepare("SELECT content FROM working_snapshots WHERE thread_id = 'ideas'").get();
  assert.match(stored.content, /Idea a[\s\S]*Critique c[\s\S]*Combined result/);
});

test("pipeline gates the Task Pool and transitions after DAG drain", async (t) => {
  const f = await fixture(t);
  f.bind("planner", 10, "CEO");
  f.bind("reviewer", 11, "review");
  f.bind("builder", 12, "dev");
  const { store, reconcile } = f.daemon;
  store.createRun({ id: "run", title: "Pipeline" });
  job(store, "dependency");
  job(store, "dependent", { depends_on: ["dependency"] });
  const thread = await f.http("/threads", { id: "pipeline", protocol: "pipeline", run_id: "run",
    participants: { planner: "planner", reviewer: "review" } });
  assert.equal(thread.protocol.state, "plan");
  await reconcile();
  assert.equal(store.getJob("dependency").state, "queued");
  assert.equal((await contribution(f, "planner", "submit_turn_artifact", "Implement dependency before dependent")).state, "execute");
  await f.end(10);
  assert.equal(store.getJob("dependency").state, "assigned");
  assert.equal(store.getJob("dependent").state, "queued");
  store.completeJob("dependency", { status: "done" });
  await f.end(12);
  assert.equal(store.getJob("dependent").state, "assigned");
  store.completeJob("dependent", { status: "done" });
  await f.end(12);
  assert.equal((await f.http("/threads/pipeline/protocol")).protocol.state, "accept");
  assert.equal((await contribution(f, "reviewer", "approve_review", "Accepted pipeline")).state, "done");
});

test("pair-chat supports explicit actions, a clean custom thread and compare-and-swap human override", async (t) => {
  const f = await fixture(t);
  f.bind("first", 10, "CEO");
  f.bind("second", 11);
  const thread = await f.http("/threads", { id: "pair", protocol: "pair-chat", participants: { first: "first", second: "second" } });
  assert.equal(thread.protocol.state, "first");
  await f.daemon.reconcile();
  assert.equal((await contribution(f, "first", "submit_turn_artifact", "One")).error, "protocol_action_required");
  const next = await contribution(f, "first", "submit_turn_artifact", "One", "contribute");
  assert.equal(next.state, "second");
  const stale = await f.http("/threads/pair/human_override", { revision: thread.protocol.revision, state: "aborted" });
  assert.equal(stale.error, "stale_protocol_revision");
  const forced = await f.http("/threads/pair/human_override", { revision: next.revision, state: "aborted", participants: { first: "first" } });
  assert.equal(forced.protocol.state, "aborted");
  const clean = await f.http("/threads", { id: "new", participants: { first: "speaker" }, protocol: {
    id: "clean", context_mode: "clean", initial: "begin", terminals: ["done"], states: {
      begin: { owner: "role:speaker", allowed_actions: ["contribute"], transitions: { contribute: "done" } },
    },
  } });
  assert.equal(clean.ok, true);
  await f.end(10);
  const inbox = await f.mcp("first", "team_inbox");
  assert.equal(inbox.active_thread, "new");
  assert.equal(inbox.working_snapshot, undefined);
  assert.ok(f.sends.some(({ text }) => text === "/new"));
  assert.equal((await contribution(f, "first", "submit_turn_artifact", "Fresh material")).state, "done");
  assert.equal(f.daemon.store.db.prepare("SELECT content FROM working_snapshots WHERE thread_id = 'new'").get(), undefined);
});

test("stdio exposes the same compound tools and routes an async ask through the daemon", async (t) => {
  const f = await fixture(t);
  f.bind("writer", 10);
  f.bind("reader", 11);
  const script = fileURLToPath(new URL("./orch-mcp.mjs", import.meta.url));
  const child = spawn(process.execPath, [script, "--bus", path.join(f.root, ".agent-bus"), "--member", "writer"], { stdio: ["pipe", "pipe", "ignore"] });
  t.after(() => child.kill());
  const lines = readline.createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  const call = async (id, method, params) => {
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    const line = await lines.next();
    return JSON.parse(line.value).result;
  };
  const tools = (await call(1, "tools/list")).tools.map((entry) => entry.name);
  assert.ok(tools.includes("approve_review") && tools.includes("reply_ask") && !tools.includes("team_ack"));
  const reply = await call(2, "tools/call", { name: "team_ask", arguments: { to: "reader", question: "Quick check" } });
  assert.equal(JSON.parse(reply.content[0].text).state, "pending");
  await f.daemon.reconcile();
  assert.ok(obligation(await f.mcp("reader", "team_inbox"), "ask"));
});


test("fallback observes a finished turn and corrects it within ten seconds without an MCP callback", { timeout: 11_000 }, async (t) => {
  const f = await fixture(t);
  f.bind("asking", 10);
  f.bind("answering", 11);
  await f.mcp("asking", "team_ask", { to: "answering", question: "What changed?" });
  await f.daemon.reconcile();
  f.paneState(11, "running");
  f.paneState(11, "finished");
  const ended = performance.now();
  while (f.sends.length < 2 && performance.now() - ended < 9000) await sleep(50);
  assert.match(f.sends[1]?.text ?? "", /correction\(1\)/);
  assert.ok(performance.now() - ended < 10000);
});

test("configured timeout hops to a terminal state and human override cancels abandoned obligations", async (t) => {
  const f = await fixture(t);
  f.bind("operator", 10, "CEO");
  const thread = await f.http("/threads", { id: "timed", participants: { operator: "owner" }, protocol: {
    id: "timed", context_mode: "sticky", initial: "review", terminals: ["done", "timeout"], states: {
      review: { owner: "role:owner", allowed_actions: ["contribute"], timeout_ms: 1000,
        on_timeout: { state: "timeout" }, transitions: { contribute: "done" } },
    },
  } });
  assert.equal(thread.protocol.state, "review");
  await f.daemon.reconcile();
  const work = obligation(await f.mcp("operator", "team_inbox"), "protocol");
  f.advance(1001);
  await f.daemon.reconcile();
  assert.equal((await f.http("/threads/timed/protocol")).protocol.state, "timeout");
  const stale = await f.mcp("operator", "submit_turn_artifact", { ...work, body: "Late" });
  assert.equal(stale.error, "turn_not_active");
  assert.deepEqual(stale.pending_obligations, []);
});

async function startDroppingProxy(targetUrl) {
  const target = new URL(targetUrl);
  const received = [];
  const server = net.createServer((client) => {
    const upstream = net.connect(Number(target.port), target.hostname);
    let buffered = Buffer.alloc(0);
    let headerEnd = -1;
    let contentLength = 0;
    let dropped = false;
    const drop = () => {
      if (dropped) return;
      dropped = true;
      client.destroy();
      upstream.destroy();
    };
    client.on("error", drop);
    upstream.on("error", drop);
    client.on("data", (chunk) => upstream.write(chunk));
    upstream.on("data", (chunk) => {
      buffered = Buffer.concat([buffered, chunk]);
      if (headerEnd < 0) {
        const idx = buffered.indexOf("\r\n\r\n");
        if (idx >= 0) {
          headerEnd = idx + 4;
          const match = /content-length:\s*(\d+)/i.exec(buffered.slice(0, idx).toString("latin1"));
          contentLength = match ? Number(match[1]) : 0;
        }
      }
      if (headerEnd >= 0 && buffered.length >= headerEnd + contentLength) {
        received.push(buffered.toString("utf8"));
        drop();
      }
    });
    upstream.on("end", () => { if (!dropped) drop(); });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = server.address().port;
  return {
    url: `http://127.0.0.1:${port}`,
    received,
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}

function threadMessage(store, to_id, thread_id, body = "Check this thread", from_id = "pm") {
  store.ensureThread({ id: thread_id });
  return store.sendMessage({ from_id, to_id, thread_id, body });
}

function memberBroadcast(store, from_id, thread_id, body, recipients = ["lead"]) {
  store.ensureThread({ id: thread_id });
  const message = store.sendMessage({ from_id, to_id: "all", thread_id, body });
  store.db.prepare("UPDATE messages SET receipts_json = ? WHERE id = ?")
    .run(JSON.stringify(Object.fromEntries(recipients.map((id) => [id, "queued"]))), message.id);
  return store.getMessage(message.id);
}

function previousTurn(store, memberId, paneId, threadId = "run:old") {
  store.ensureThread({ id: threadId });
  const ts = Date.now();
  store.db.prepare(`INSERT INTO turns (thread_id, member_id, pane_id, session_id, start_seq, started_at, ended_at, end_reason)
    VALUES (?, ?, ?, ?, 1, ?, ?, 'turn_end')`)
    .run(threadId, memberId, paneId, `session-${paneId}`, ts - 1000, ts - 500);
}

function committedThreadContext(store, member, session, thread, triggers = []) {
  const prepared = store.prepareThreadContext(member, session, thread, triggers);
  if (prepared?.plan?.session) store.commitThreadDelivery(prepared.plan);
  return prepared?.context ?? null;
}

function protocolThread(store, id, contextMode, snapshot = null) {
  store.ensureThread({ id });
  store.db.prepare(`INSERT INTO thread_protocols
    (thread_id, definition_json, participants_json, moderator, state, revision, entered_at, visits_json)
    VALUES (?, ?, '{}', NULL, 'start', 1, ?, '{}')`)
    .run(id, JSON.stringify({ context_mode: contextMode, states: { start: {} } }), Date.now());
  if (snapshot) {
    store.db.prepare("INSERT INTO working_snapshots (thread_id, content) VALUES (?, ?)").run(id, snapshot);
  }
}

test('human chat rings lead without draining internal messages or resetting', async t => {
  const f = await fixture(t);
  f.bind('lead', 1);
  const { store, reconcile } = f.daemon;
  previousTurn(store, 'lead', 1);
  const quiet = threadMessage(store, 'lead', 'general');
  const msg = threadMessage(store, 'lead', 'general', 'question', 'human');
  await reconcile();
  assert.equal(f.sends.length, 1);
  assert.match(f.sends[0].text, new RegExp(msg.id));
  assert.equal(store.getMessage(quiet.id).status, 'queued');
});

test('legacy turns retain obligations and accept NULL panes after migration and reopen', t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'turn-migration-'));
  const file = path.join(root, 'legacy.db');
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const legacy = new DatabaseSync(file);
  legacy.exec('PRAGMA foreign_keys = OFF');
  legacy.exec(TURN_SCHEMA.replace('pane_id INTEGER,', 'pane_id INTEGER NOT NULL,'));
  legacy.exec(`INSERT INTO turns(thread_id,member_id,pane_id,session_id,start_seq,started_at,ended_at)
    VALUES ('general','dev',2,'a',1,1,2);
    INSERT INTO obligations(id,thread_id,member_id,kind,subject_id,generation,turn_epoch,actions_json,created_at)
    VALUES ('o','general','dev','ask','q','g',1,'[]',1)`);
  legacy.close();
  for (let i = 0; i < 2; ++i) {
    const store = new OrchStore(file);
    try {
      store.ensureThread({ id: 'general' });
      const cols = store.db.prepare('PRAGMA table_info(turns)').all();
      assert.equal(cols.find(c => c.name === 'pane_id').notnull, 0);
      assert.equal(cols.filter(c => c.name.endsWith('_tokens')).length, 4);
      assert.equal(store.db.prepare('SELECT turn_epoch FROM obligations').get().turn_epoch, 1);
      assert.deepEqual(store.db.prepare('PRAGMA foreign_key_check').all(), []);
    } finally { store.close(); }
  }
});

test('group default follows last speaker, moderator, lead, pm, first online and nobody', async t => {
  const f = await fixture(t);
  const { store } = f.daemon;
  const ids = ['qa', 'pm', 'lead', 'chair', 'dev'];
  ids.forEach((id, i) => f.bind(id, i + 1));
  protocolThread(store, 'group', 'sticky');
  store.db.prepare(`UPDATE thread_protocols SET participants_json = ?, moderator = 'chair'`).run(JSON.stringify(Object.fromEntries(ids.map(id => [id,id]))));
  threadMessage(store, 'human', 'group', 'answer', 'dev');
  const send = body => threadMessage(store, 'all', 'group', body, 'human');
  assert.deepEqual(Object.keys(JSON.parse(send('@全员').receipts_json)).sort(), [...ids].sort());
  assert.deepEqual(JSON.parse(send('@pm').receipts_json), { pm: 'queued' });
  const patch = pinned_target_id => f.http('/threads/group', { pinned_target_id }, 'PATCH');
  assert.equal((await patch('qa')).thread.default_target_id, 'qa');
  assert.equal(send('继续').to_id, 'qa');
  assert.deepEqual(JSON.parse(send('@pm').receipts_json), { pm: 'queued' });
  store.upsertMember({ id: 'qa', state: 'offline' });
  assert.equal(send('继续').to_id, 'dev');
  store.upsertMember({ id: 'qa', state: 'idle' });
  assert.equal((await patch('')).thread.pinned_target_id, null);
  await patch('qa');
  assert.equal((await patch(null)).thread.default_target_id, 'dev');
  store.ensureThread({ id: 'general' });
  assert.equal((await f.http('/threads/general', { title: 'no' }, 'PATCH')).error, 'invalid_title');
  for (const id of ids.reverse()) {
    assert.equal(store.listThreads().find(row => row.id === 'group').default_target_id, id);
    assert.equal(send('继续').to_id, id);
    assert.equal(send('再问').to_id, id);
    store.upsertMember({ id, state: 'offline' });
  }
  assert.deepEqual(JSON.parse(send('离线').receipts_json), {});
});

test('legacy message and thread rows survive idempotent CTX and pin migration', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'legacy-chat-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const file = path.join(dir, 'test.db');
  const initial = new OrchStore(file);
  const message = initial.sendMessage({ from_id: 'human', to_id: 'lead', body: 'legacy' });
  initial.db.exec(`ALTER TABLE messages DROP COLUMN sender_ctx_tokens;
    ALTER TABLE messages DROP COLUMN sender_ctx_limit;
    ALTER TABLE threads DROP COLUMN pinned_target_id`);
  initial.close();
  for (let i = 0; i < 2; i++) {
    const store = new OrchStore(file);
    try {
      assert.equal(store.getThread('general').pinned_target_id, null);
      const saved = store.getMessage(message.id);
      assert.equal(saved.body, 'legacy');
      assert.equal(saved.sender_ctx_tokens, null);
      assert.equal(saved.sender_ctx_limit, null);
    } finally { store.close(); }
  }
});

test('context priority and offline overview', t => {
  const keys = ['ORCH_CONTEXT_LIMIT_TOKENS', 'ORCH_CTX_LIMIT_TOKENS'];
  const saved = Object.fromEntries(keys.map(key => [key, process.env[key]]));
  t.after(() => {
    for (const key of keys) {
      if (saved[key] === undefined) delete process.env[key];
      else process.env[key] = saved[key];
    }
  });
  for (const key of keys) delete process.env[key];
  const member = { id: 'lead', cli: 'pi', model: 'magpie/muyuan/gpt-6.2-sol', context_limit_tokens: 12345 };
  // An explicit soft cap clamps the live runtime window instead of being overridden by it.
  assert.equal(contextLimit(member, { maxContextTokens: 128000 }), 12345);
  assert.equal(contextLimit(member, { contextWindow: 0 }), 12345);
  assert.equal(contextLimit({ ...member, context_limit_tokens: -1 }), 1000000);
  assert.equal(contextLimit({ cli: 'claude' }), 200000);
  assert.equal(contextLimit({}, null, 55555), 55555);
  assert.equal(contextLimit(), 512000);
  const key = 'ORCH_CONTEXT_LIMIT_TOKENS';
  process.env[key] = '42000';
  assert.equal(contextLimit({ ...member, context_limit_tokens: -1 }), 42000);
  assert.equal(contextLimit({ cli: 'claude' }), 42000);
  assert.equal(contextLimit({}, null, 55555), 42000);
  delete process.env[key];
  assert.equal(contextLimit({}, null, 55555), 55555);
  const roster = { team: { members: [member] } };
  const offline = localOverview({}, { view: 'members', roster }).members[0];
  assert.equal(offline.context_limit_tokens, 12345);
  assert.equal(offline.configured_context_limit_tokens, 12345);
});

test('noninteractive login discovers user CLI bins', async t => {
  const bins = ['.local/bin', '.npm-global/bin', '.bun/bin', '.nvm/versions/node/v24/bin'];
  if (process.platform === 'win32') {
    for (const bin of bins) assert.ok(CLI_LOGIN_SCRIPT.includes(bin.replace('v24', '*')));
    return;
  }
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'cli home-'));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  for (const bin of bins) fs.mkdirSync(path.join(home, bin), { recursive: true });
  const { stdout } = await promisify(execFile)('/bin/bash', ['-c', CLI_LOGIN_SCRIPT, 'orch', '/usr/bin/printenv', 'PATH'],
    { env: { HOME: home, PATH: '/usr/bin' } });
  for (const bin of bins) assert.ok(stdout.trim().split(':').includes(path.join(home, bin)));
});

test('daemon snapshots CTX at send and applies the same limit to maintenance', async t => {
  const { f, pane, reconcile, calls } = await headlessFixture(t);
  fs.writeFileSync(path.join(f.root, '.agent-bus', 'team.json'), JSON.stringify({
    members: [{ id: 'lead', cli: 'agy', context_limit_tokens: 64000 }],
  }));
  assert.equal((await f.http('/members')).members[0].context_limit_tokens, 64000);
  pane.context_limit_tokens = 32000;
  pane.last_input_tokens = 31999;
  await reconcile();
  assert.equal((await f.http('/members')).members[0].context_limit_tokens, 32000);
  assert.equal((await f.http('/members/lead/stream')).context_limit_tokens, 32000);
  for (const from_id of ['lead', 'human', 'system', 'user']) {
    const { message } = await f.http('/messages', { from_id, to_id: 'human', body: 'test', sender_ctx_limit: 1 });
    assert.equal(message.sender_ctx_limit, from_id === 'lead' ? 32000 : null);
    assert.equal(message.sender_ctx_tokens, from_id === 'lead' ? 31999 : null);
  }
  pane.last_input_tokens++;
  pane.state_change_seq++;
  await reconcile();
  assert.ok(calls.includes('new_session'));
  assert.equal((await f.http('/threads/general/messages')).messages[0].sender_ctx_tokens, 31999);
});

test('team_send reads live CTX between polls and maintenance ignores cumulative input', async t => {
  const { f, pane, reconcile, calls, store } = await headlessFixture(t);
  pane.context_limit_tokens = 256000;
  pane.last_input_tokens = 42000;
  await reconcile();
  Object.assign(pane, { task_state: 'running', state_change_seq: 2, last_activity_at: Date.now(), last_input_tokens: 100000 });
  const sent = await f.mcp('lead', 'team_send', { to: 'human', body: 'in progress' });
  assert.ok(sent.ok);
  const saved = store.listThreadMessages('general').find(message => message.body === 'in progress');
  assert.equal(saved.sender_ctx_tokens, 100000);
  assert.equal(saved.sender_ctx_limit, 256000);
  Object.assign(pane, { task_state: 'finished', state_change_seq: 3, can_compact: true,
    turn_usage: { input_tokens: 6000, cache_read_tokens: 291000, cache_write_tokens: 3000, context_tokens: 100000 } });
  await reconcile();
  assert.equal((await f.http('/members/lead/stream')).last_input_tokens, 100000);
  assert.ok(!calls.includes('compact') && !calls.includes('new_session'));
  pane.turn_usage.context_tokens = 256000;
  pane.state_change_seq++;
  await reconcile();
  assert.equal(calls.filter(action => action === 'compact').length, 1);
});

async function headlessFixture(t) {
  const pane = { member_id: 'lead', pane_id: null, rpc_session: 'rpc', task_state: 'idle', state_change_seq: 1,
    agent: { session_id: 'context' }, last_input_tokens: null };
  const calls = [];
  const f = await fixture(t, { agentSessions: {
    wantsRpc: id => id === 'lead', decorate: async panes => [...panes, { ...pane }],
    startResult: async () => {
      calls.push('start');
      Object.assign(pane, { rpc_session: 'next', task_state: 'idle', state_change_seq: 1, agent: { session_id: 'next' } });
      return { session: { pane }, created: true };
    },
    command: async (_, action) => {
      calls.push(action);
      if (action === 'new_session') {
        pane.state_change_seq++;
        Object.assign(pane, { agent: { session_id: `new-${pane.state_change_seq}` }, last_input_tokens: null, task_state: 'idle' });
      }
      return { ok: true, session: { id: pane.rpc_session, pane, last_seq: 1, events: [] } };
    },
  } });
  const { store } = f.daemon;
  store.upsertMember({ id: 'lead', cli: 'agy', state: 'idle', pane_id: null });
  store.headless.add('lead');
  return { f, store, pane, calls, reconcile: f.daemon.reconcile };
}

async function compactFixture(t, { canCompact = true, compactReply = null } = {}) {
  const pane = { member_id: 'lead', pane_id: null, rpc_session: 'rpc', task_state: 'idle', state_change_seq: 1,
    agent: { session_id: 'context' }, last_input_tokens: 1000, can_compact: canCompact };
  const calls = [];
  const f = await fixture(t, { agentSessions: {
    wantsRpc: id => id === 'lead',
    decorate: async panes => [...panes, { ...pane }],
    command: async (_, action) => {
      calls.push(action);
      if (action === 'compact' && compactReply) return compactReply;
      if (action === 'new_session') {
        pane.state_change_seq++;
        Object.assign(pane, { agent: { session_id: `new-${pane.state_change_seq}` }, last_input_tokens: null, task_state: 'idle' });
      }
      return { ok: true, session: { id: pane.rpc_session, paused: Boolean(pane.paused), pane, last_seq: 1, events: [] } };
    },
  } });
  const { store } = f.daemon;
  store.upsertMember({ id: 'lead', cli: 'agy', state: 'idle', pane_id: null });
  store.headless.add('lead');
  return { f, store, pane, calls, reconcile: f.daemon.reconcile };
}

test('member views expose can_compact and configured_context_limit_tokens', async t => {
  const { f, pane, reconcile } = await compactFixture(t, { canCompact: false });
  await reconcile();
  for (const view of ['/members', '/snapshot']) {
    assert.equal((await f.http(view)).members.find(m => m.id === 'lead').can_compact, false, view);
  }
  assert.equal((await f.http('/members/lead/stream')).can_compact, false);
  assert.equal((await f.http('/members/lead/stream')).configured_context_limit_tokens, null);
  pane.can_compact = true; pane.state_change_seq++;
  await reconcile();
  for (const view of ['/members', '/snapshot']) {
    assert.equal((await f.http(view)).members.find(m => m.id === 'lead').can_compact, true, view);
  }
  assert.equal((await f.http('/members/lead/stream')).can_compact, true);
  fs.writeFileSync(path.join(f.root, '.agent-bus', 'team.json'), JSON.stringify({
    members: [{ id: 'lead', cli: 'agy', context_limit_tokens: 256000 }],
  }));
  await reconcile();
  const stream = await f.http('/members/lead/stream');
  assert.equal(stream.configured_context_limit_tokens, 256000);
  assert.equal(stream.context_limit_tokens, 256000);
  for (const view of ['/members', '/snapshot']) {
    assert.equal((await f.http(view)).members.find(m => m.id === 'lead').configured_context_limit_tokens, 256000, view);
  }
});

test('manual compact keeps the session, audits and preserves ACP approvals', async t => {
  const { f, store, calls, reconcile } = await compactFixture(t);
  await reconcile();
  const approval = store.upsertPendingApproval({ id: 'apr-acp-manual', member_id: 'lead', source: 'acp',
    fingerprint: 'rpc:perm-manual', command: 'git status' });
  const decided = store.upsertPendingApproval({ id: 'apr-acp-decided', member_id: 'lead', source: 'acp',
    fingerprint: 'rpc:perm-decided', command: 'git diff' });
  store.decideApprovalIfPending(decided.id, { status: 'allowed' });
  const res = await f.http('/members/lead/reset-session', { mode: 'compact' });
  assert.deepEqual(res, { ok: true, member_id: 'lead', action: 'compact', context_id: 'context' });
  assert.deepEqual(calls.filter(action => action === 'compact'), ['compact']);
  assert.equal(calls.includes('new_session'), false);
  const audit = store.listAudit().find(row => row.action === 'context_maintenance');
  assert.equal(audit.actor, 'daemon:headless');
  assert.equal(audit.decision, 'compact');
  assert.equal(audit.detail, 'manual');
  assert.equal(store.listApprovals('pending').some(row => row.id === approval.id), true);
  // Explicit reset mode still replaces the session and dismisses stale ACP approvals.
  const reset = await f.http('/members/lead/reset-session', { mode: 'reset' });
  assert.equal(reset.ok, true);
  assert.equal(reset.context_id, 'new-2');
  assert.equal(calls.filter(action => action === 'new_session').length, 1);
  assert.equal(store.listApprovals('pending').some(row => row.id === approval.id), false);
  const archived = store.listApprovals('allowed').find(row => row.id === decided.id);
  assert.equal(archived?.delivery_state, 'converged');
  assert.ok(store.listAudit().some(row => row.action === 'approval_auto_dismiss' && row.detail.includes(decided.id)));
});

test('manual compact refuses busy members, unavailable compact and never falls back to new_session', async t => {
  const { f, store, pane, calls, reconcile } = await compactFixture(t);
  await reconcile();
  const call = async body => {
    const response = await fetch(`${f.daemon.meta.url}/members/lead/reset-session`, {
      method: 'POST', headers: { Authorization: `Bearer ${f.daemon.meta.token}`, 'Content-Type': 'application/json' },
      ...(body === undefined ? {} : { body: typeof body === 'string' ? body : JSON.stringify(body) }),
    });
    return { status: response.status, body: await response.json() };
  };
  // Invalid input never reaches the guard.
  assert.deepEqual(await call({ mode: 'unknown' }), { status: 400, body: { ok: false, error: 'invalid_reset_mode' } });
  assert.deepEqual(await call({ mode: 123 }), { status: 400, body: { ok: false, error: 'invalid_reset_mode' } });
  assert.deepEqual(await call('{'), { status: 400, body: { ok: false, error: 'invalid_json' } });

  // running member (route precheck)
  store.db.prepare("UPDATE members SET state='running' WHERE id='lead'").run();
  let res = await call({ mode: 'compact' });
  assert.equal(res.status, 409);
  assert.equal(res.body.error, 'member_busy');
  store.db.prepare("UPDATE members SET state='idle' WHERE id='lead'").run();

  // ledger.active (route precheck)
  store.ensureThread({ id: 'general' });
  const turn = store.db.prepare(`INSERT INTO turns (thread_id, member_id, pane_id, session_id, start_seq, started_at)
    VALUES ('general', 'lead', NULL, 'rpc', 1, ?)`).run(Date.now());
  res = await call({ mode: 'compact' });
  assert.equal(res.status, 409);
  assert.equal(res.body.error, 'member_busy');
  store.db.prepare('DELETE FROM turns WHERE turn_epoch = ?').run(Number(turn.lastInsertRowid));

  // waiting_permission / rpc_paused / current_job_id (guard gate)
  pane.waiting_permission = true;
  res = await call({ mode: 'compact' });
  assert.equal(res.status, 409);
  assert.equal(res.body.error, 'member_busy');
  pane.waiting_permission = false;
  pane.paused = true;
  res = await call({ mode: 'compact' });
  assert.equal(res.status, 409);
  assert.equal(res.body.error, 'member_busy');
  pane.paused = false;
  store.db.prepare("UPDATE members SET current_job_id='job-1' WHERE id='lead'").run();
  res = await call({ mode: 'compact' });
  assert.equal(res.status, 409);
  assert.equal(res.body.error, 'member_busy');
  store.db.prepare('UPDATE members SET current_job_id=NULL WHERE id=\'lead\'').run();
  assert.equal(calls.includes('compact'), false);
  assert.equal(calls.includes('new_session'), false);

  // can_compact false
  pane.can_compact = false; pane.state_change_seq++;
  res = await call({ mode: 'compact' });
  assert.equal(res.status, 409);
  assert.equal(res.body.error, 'compact_unavailable');
  assert.equal(calls.includes('new_session'), false);
});

for (const [reply, expected] of [
  [{ ok: false, error: 'compact_unavailable' }, 'compact_unavailable'],
  [{ ok: false, error: 'PI_RPC_COMMAND' }, 'PI_RPC_COMMAND'],
  [{ ok: false, error: 'agent_busy' }, 'member_busy'],
]) test(`manual compact surfaces backend failure ${expected} without fallback`, async t => {
  const { f, store, calls, reconcile } = await compactFixture(t, { compactReply: reply });
  await reconcile();
  const res = await f.http('/members/lead/reset-session', { mode: 'compact' });
  assert.deepEqual(res, { ok: false, error: expected });
  assert.deepEqual(calls.filter(action => action === 'compact'), ['compact']);
  assert.equal(calls.includes('new_session'), false);
  const audit = store.listAudit().find(row => row.action === 'context_maintenance');
  assert.equal(audit.decision, 'failed');
  assert.equal(audit.detail, reply.error);
});

test('context soft cap is opt-in and only an explicit positive limit triggers auto compact', async t => {
  const keys = ['ORCH_CONTEXT_LIMIT_TOKENS', 'ORCH_CTX_LIMIT_TOKENS'];
  const saved = Object.fromEntries(keys.map(key => [key, process.env[key]]));
  t.after(() => {
    for (const key of keys) {
      if (saved[key] === undefined) delete process.env[key];
      else process.env[key] = saved[key];
    }
  });
  for (const key of keys) delete process.env[key];
  const { f, pane, calls, reconcile } = await headlessFixture(t);
  Object.assign(pane, { context_limit_tokens: 1000000, last_input_tokens: 512000, can_compact: true,
    task_state: 'finished', state_change_seq: 2 });
  await reconcile();
  assert.equal(calls.includes('compact') || calls.includes('new_session'), false, 'no explicit cap keeps the 1M runtime window');
  let stream = await f.http('/members/lead/stream');
  assert.equal(stream.context_limit_tokens, 1000000);
  assert.equal(stream.configured_context_limit_tokens, null);
  const teamPath = path.join(f.root, '.agent-bus', 'team.json');
  fs.writeFileSync(teamPath, JSON.stringify({ members: [{ id: 'lead', cli: 'agy', context_limit_tokens: 512000 }] }));
  await reconcile();
  assert.equal(calls.filter(action => action === 'compact').length, 1);
  stream = await f.http('/members/lead/stream');
  assert.equal(stream.context_limit_tokens, 512000);
  assert.equal(stream.configured_context_limit_tokens, 512000);
  // A cap above the live window clamps to the window and does not trigger compact.
  fs.writeFileSync(teamPath, JSON.stringify({ members: [{ id: 'lead', cli: 'agy', context_limit_tokens: 2000000 }] }));
  await reconcile();
  assert.equal(calls.filter(action => action === 'compact').length, 1);
  stream = await f.http('/members/lead/stream');
  assert.equal(stream.context_limit_tokens, 1000000);
  assert.equal(stream.configured_context_limit_tokens, 2000000);
  // Env cap is an explicit soft limit too.
  fs.writeFileSync(teamPath, JSON.stringify({ members: [{ id: 'lead', cli: 'agy' }] }));
  process.env.ORCH_CONTEXT_LIMIT_TOKENS = '512000';
  await reconcile();
  assert.equal(calls.filter(action => action === 'compact').length, 2);
  stream = await f.http('/members/lead/stream');
  assert.equal(stream.context_limit_tokens, 512000);
  assert.equal(stream.configured_context_limit_tokens, null);
});

test('PATCH /members/:id hot-updates context_limit_tokens without restarting the member', async t => {
  const { f, store, calls, reconcile } = await compactFixture(t);
  await reconcile();
  const teamPath = path.join(f.root, '.agent-bus', 'team.json');
  const writeTeam = members => fs.writeFileSync(teamPath, JSON.stringify({ members }, null, 2));
  writeTeam([
    { id: 'lead', role: 'lead', cli: 'agy', is_coordinator: true },
    { id: 'dev', role: 'dev', cli: 'agy' },
    { id: 'approver', role: 'approver', cli: 'agy' },
    { id: 'custom-approver', role: 'qa', cli: 'agy', is_approver: true },
  ]);
  store.upsertMember({ id: 'approver', role: 'approver', cli: 'agy', state: 'idle', pane_id: null });
  store.upsertMember({ id: 'custom-approver', role: 'qa', cli: 'agy', state: 'idle', pane_id: null });
  const patch = async (id, body, headers = {}) => {
    const response = await fetch(`${f.daemon.meta.url}/members/${id}`, {
      method: 'PATCH', headers: { Authorization: `Bearer ${f.daemon.meta.token}`, 'Content-Type': 'application/json', ...headers },
      body: JSON.stringify(body),
    });
    return { status: response.status, body: await response.json() };
  };
  const leadSeed = () => JSON.parse(fs.readFileSync(teamPath, 'utf8')).members.find(m => m.id === 'lead');

  // Running lead: hot update without restart or staged pending config.
  store.db.prepare("UPDATE members SET state='running' WHERE id='lead'").run();
  let res = await patch('lead', { context_limit_tokens: 256000 });
  assert.equal(res.status, 200, JSON.stringify(res.body));
  assert.equal(res.body.ok, true);
  assert.equal(res.body.restarted, false);
  assert.equal(res.body.member.configured_context_limit_tokens, 256000);
  assert.equal(res.body.member.pending_next_start, null);
  assert.equal(leadSeed().context_limit_tokens, 256000);
  assert.equal(leadSeed().pending_agent, undefined);
  assert.equal(store.getMember('lead').state, 'running');
  assert.equal(calls.includes('new_session'), false);
  assert.ok(store.listAudit().some(row => row.action === 'member.context_limit_updated' && row.target === 'lead'));
  await reconcile();
  const stream = await f.http('/members/lead/stream');
  assert.equal(stream.configured_context_limit_tokens, 256000);
  assert.equal(stream.context_limit_tokens, 256000);
  assert.equal((await f.http('/members')).members.find(m => m.id === 'lead').configured_context_limit_tokens, 256000);

  // Clearing removes the field and returns to the model window.
  res = await patch('lead', { context_limit_tokens: null });
  assert.equal(res.status, 200);
  assert.equal(res.body.member.configured_context_limit_tokens, null);
  assert.equal(Object.hasOwn(leadSeed(), 'context_limit_tokens'), false);

  // A regular running member is hot-updatable too.
  store.upsertMember({ id: 'dev', role: 'dev', cli: 'agy', state: 'running', pane_id: null });
  res = await patch('dev', { context_limit_tokens: 128000 });
  assert.equal(res.status, 200, JSON.stringify(res.body));
  assert.equal(res.body.restarted, false);
  assert.equal(res.body.member.configured_context_limit_tokens, 128000);
  assert.equal(store.getMember('dev').state, 'running');

  // Approver seats are protected.
  for (const id of ['approver', 'custom-approver']) {
    res = await patch(id, { context_limit_tokens: 128000 });
    assert.equal(res.status, 409, id);
    assert.equal(res.body.error, 'approver_protected');
  }
  res = await patch('ghost', { context_limit_tokens: 128000 });
  assert.equal(res.status, 404);
  assert.equal(res.body.error, 'member_not_found');

  // Invalid values/body never rewrite team.json.
  const before = fs.readFileSync(teamPath, 'utf8');
  for (const bad of [0, -1, 1.5, '512K']) {
    res = await patch('lead', { context_limit_tokens: bad });
    assert.equal(res.status, 400, String(bad));
    assert.equal(res.body.error, 'invalid_context_limit_tokens');
  }
  res = await patch('lead', {});
  assert.equal(res.status, 400);
  assert.equal(res.body.error, 'invalid_context_limit_tokens');
  assert.equal(fs.readFileSync(teamPath, 'utf8'), before);

  // Member-scoped callers cannot patch another member.
  res = await patch('lead', { context_limit_tokens: 128000 }, { 'x-orch-member': 'dev' });
  assert.equal(res.status, 403);
  assert.equal(res.body.error, 'member_action_forbidden');
});

test('headless chat validates team_send in the active group and bridges only unsent text once', async t => {
  const { f, store, pane, reconcile } = await headlessFixture(t);
  f.bind('qa', 2); f.bind('outside', 3);
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ lead: 'lead', qa: 'qa' }));
  const send = (to, body = 'answer', thread_id = 'group') => f.mcp('lead', 'team_send', { to, body, thread_id });
  threadMessage(store, 'lead', 'group', 'question', 'human');
  await reconcile();
  assert.equal((await send('human', 'x', 'other')).error, 'cross_thread_forbidden');
  assert.equal((await send('outside')).error, 'thread_membership_required');
  assert.equal((await send('human', '@outside')).error, 'thread_membership_required');
  assert.ok((await send('outside', 'contact', 'general')).ok);
  const finish = async text => {
    pane.task_state = 'finished'; pane.state_change_seq += 2; pane.turn_text = text;
    await reconcile(); await reconcile();
  };
  pane.turn_usage = { input_tokens: 10, cache_read_tokens: 20, cache_write_tokens: 3 };
  pane.context_limit_tokens = 128000;
  await finish('  自动回复  ');
  const replies = () => store.listThreadMessages('group').filter(m => m.to_id === 'human');
  assert.deepEqual(replies().map(m => m.body), ['自动回复']);
  assert.equal(replies()[0].sender_ctx_tokens, 33);
  assert.equal(replies()[0].sender_ctx_limit, 128000);
  assert.equal(replies()[0].kind, 'reply');
  threadMessage(store, 'lead', 'group', 'again', 'human');
  await reconcile();
  const sent = await send('human', '@符号 @decorator');
  assert.ok(sent.ok);
  assert.equal(Object.hasOwn(sent.message, 'sender_ctx_tokens'), false);
  assert.equal(replies()[1].sender_ctx_tokens, 33);
  assert.equal(store.listInbox('qa').length, 0);
  assert.ok((await send('all')).ok);
  await finish('duplicate');
  assert.equal(replies().length, 2);
  threadMessage(store, 'lead', 'group', 'again', 'human');
  await reconcile(); await finish('  ');
  assert.equal(replies().length, 2);
});

test('stream and overview CTX, manual reset, deferred maintenance and compact preference', async t => {
  const { f, pane, calls, reconcile } = await headlessFixture(t);
  const reset = () => f.http('/members/lead/reset-session', {});
  pane.last_input_tokens = 4000;
  await reconcile();
  assert.equal((await f.http('/members/lead/stream')).last_input_tokens, 4000);
  assert.equal((await f.http('/snapshot')).members[0].last_input_tokens, 4000);
  assert.equal((await reset()).context_id, 'new-2');
  assert.equal((await f.http('/members/lead/stream')).last_input_tokens, null);
  pane.turn_usage = { input_tokens: 3023, cache_read_tokens: 172352, cache_write_tokens: 0 };
  await reconcile();
  assert.equal((await f.http('/members/lead/stream')).last_input_tokens, 175375);
  Object.assign(pane, { turn_usage: { input_tokens: 3023, cache_read_tokens: 508977 }, task_state: 'running', state_change_seq: 3 });
  await reconcile();
  assert.equal((await reset()).error, 'member_busy');
  assert.equal(calls.filter(x => x === 'new_session').length, 1);
  pane.task_state = 'finished'; pane.state_change_seq++;
  await reconcile();
  assert.equal(calls.filter(x => x === 'new_session').length, 2);
  pane.turn_usage = { cache_read_tokens: 511999, cache_write_tokens: 2 };
  pane.can_compact = true; pane.state_change_seq++;
  await reconcile(); await reconcile();
  assert.equal(calls.filter(x => x === 'compact').length, 1);
});

for (const tools of [0, 1]) test(`silence guard exempts approvals and restores interrupted work, tools=${tools}`, async t => {
  const { f, store, calls, pane, reconcile } = await headlessFixture(t);
  const msg = threadMessage(store, 'lead', 'general', 'hello', 'human');
  await reconcile();
  await f.mcp('lead', 'team_inbox');
  Object.assign(pane, { task_state: 'running', state_change_seq: 2, last_activity_at: Date.now(), active_tool_count: tools });
  f.advance(179000); await reconcile();
  f.advance(2000); pane.waiting_permission = true; await reconcile();
  assert.ok(!calls.includes('cancel'));
  pane.waiting_permission = false;
  if (tools) {
    await reconcile(); assert.ok(!calls.includes('cancel'));
    f.advance(720000);
  }
  await reconcile();
  assert.equal(calls.at(-1), 'cancel');
  if (tools) { pane.task_state = 'finished'; pane.state_change_seq++; }
  f.advance(5100); await reconcile(); await reconcile();
  assert.equal(calls.includes('close'), !tools);
  assert.equal(calls.includes('start'), !tools);
  assert.equal(store.getMessage(msg.id).status, 'delivered');
  assert.equal(calls.filter(x => x === 'send_turn').length, 2);
});

test('CLI positional, named and thread ACK stay scoped to the recipient', async t => {
  const f = await fixture(t);
  f.bind('dev', 1); f.bind('qa', 2);
  const { store } = f.daemon;
  const cli = (...args) => promisify(execFile)(process.execPath, [fileURLToPath(new URL('./orch.mjs', import.meta.url)),
    'ack', ...args, '--member', 'dev', '--bus', path.join(f.root, '.agent-bus')], { env: orchFixture.childEnv() });
  for (const flag of [[], ['--id']]) {
    const m = threadMessage(store, 'all', 'general', '@全员 hello', 'human');
    await cli(...flag, m.id);
    assert.deepEqual(JSON.parse(store.getMessage(m.id).receipts_json), { dev: 'acked', qa: 'queued' });
    assert.equal(store.getMessage(m.id).acked_at, null);
    store.ackMessage(m.id, 'qa');
    assert.ok(store.getMessage(m.id).acked_at);
  }
  const other = threadMessage(store, 'dev', 'other');
  const direct = threadMessage(store, 'dev', 'general');
  const all = threadMessage(store, 'all', 'general', '@all hello', 'human');
  await cli('--thread', 'general');
  assert.equal(store.getMessage(direct.id).status, 'acked');
  assert.deepEqual(JSON.parse(store.getMessage(all.id).receipts_json), { dev: 'acked', qa: 'queued' });
  assert.equal(store.getMessage(other.id).status, 'queued');
});

test('HTTP and MCP reply_to ack only their own receipt and never overwrite an earlier ack', async t => {
  const f = await fixture(t);
  f.bind('dev', 1); f.bind('qa', 2);
  const { store } = f.daemon;
  const original = threadMessage(store, 'all', 'general', '@all hello', 'human');
  const reply = await f.http('/messages', { from_id: 'dev', to_id: 'human', reply_to: original.id, body: 'ok' });
  assert.equal(reply.ok, true);
  assert.equal(JSON.parse(store.getMessage(original.id).receipts_json).dev, 'acked');
  await f.mcp('dev', 'team_inbox', { include_acked: true });
  await f.mcp('qa', 'team_send', { to: 'dev', body: 'ok', reply_to: original.id });
  assert.deepEqual(JSON.parse(store.getMessage(original.id).receipts_json), { dev: 'acked', qa: 'acked' });
  const direct = threadMessage(store, 'dev', 'general');
  await f.mcp('qa', 'team_send', { to: 'dev', body: 'ok', reply_to: direct.id });
  assert.equal(store.getMessage(direct.id).acked_at, null);
  await f.mcp('dev', 'team_send', { to: 'qa', body: 'ok', reply_to: direct.id });
  assert.ok(store.getMessage(direct.id).acked_at);
});

test('MCP repairs reply targets from the active wake and reports unread receipts without marking them seen', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  f.bind('qa', 2);
  const { store } = f.daemon;
  const wake = threadMessage(store, 'dev', 'general', 'current request', 'human');
  await f.daemon.reconcile();
  const active = store.db.prepare("SELECT turn_epoch FROM turns WHERE member_id = 'dev' AND ended_at IS NULL").get();
  assert.ok(active);
  const separate = threadMessage(store, 'dev', 'general', 'still unread', 'qa');
  const posted = await f.mcp('dev', 'team_send', { to: 'human', body: 'finished', reply_to: 'missing-id' });
  assert.equal(posted.ok, true);
  assert.equal(posted.message.reply_to, wake.id);
  assert.equal(posted.unread_inbox_count, 1);
  assert.equal(store.getMessage(separate.id).status, 'queued');
  assert.match(posted.unread_hint, /team_inbox/);
  const done = await f.mcp('dev', 'team_send', { to: 'qa', body: 'seen', reply_to: separate.id });
  assert.equal(done.ok, true);
  assert.equal(Object.hasOwn(done, 'unread_inbox_count'), false);
  assert.equal(Object.hasOwn(done, 'unread_hint'), false);
});

test('adjacent mentions only ring named participants, old broadcasts skip and joins do not replay', async t => {
  const f = await fixture(t);
  for (const [i, id] of ['qa', 'dev', 'pm', 'other'].entries()) f.bind(id, i + 1);
  const { store, reconcile } = f.daemon;
  f.bind('lead', 5, 'CEO');
  store.ensureThread({ id: 'group', kind: 'team' });
  const { protocol } = await f.http('/threads/group/human_override', { revision: 0, participants: { qa: 'first', dev: 'second', pm: 'pm' } });
  assert.ok(protocol);
  const old = threadMessage(store, 'all', 'group', '@all hello', 'human');
  const beforeStart = threadMessage(store, 'all', 'group', '@pm', 'human');
  store.db.prepare('UPDATE messages SET created_at = ? WHERE id = ?').run(new Date(Date.now() - 1900000).toISOString(), old.id);
  f.panes.get(3).agent.started_at = Date.now() + 1;
  const { message: m } = await f.http('/messages', { thread_id: 'group', to: 'all', from_id: 'human',
    body: '@dev@qa @other @dev', reply_to: old.id });
  assert.equal(m.reply_to, old.id);
  await reconcile();
  assert.deepEqual(f.sends.map(s => s.paneId).sort(), [1, 2]);
  assert.deepEqual(JSON.parse(store.getMessage(m.id).receipts_json), { dev: 'delivered', qa: 'delivered' });
  assert.deepEqual(Object.values(JSON.parse(store.getMessage(old.id).receipts_json)), Array(3).fill('skipped'));
  assert.equal(JSON.parse(store.getMessage(beforeStart.id).receipts_json).pm, 'skipped');
  const change = await f.http('/threads/group/human_override', { revision: protocol.revision, participants: { qa: 'first', dev: 'second', pm: 'pm', other: 'other' } });
  assert.equal(change.ok, true, JSON.stringify(change));
  assert.equal(store.listInbox('other').length, 0);
});

test('thread_context uses per-session delivery cursor and bounded incremental history', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  const { store, reconcile } = f.daemon;
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ dev: 'dev' }));
  threadMessage(store, 'other', 'general', 'unrelated');
  for (let i = 0; i < 12; ++i) threadMessage(store, 'other', 'group', `history-${i}`);
  const first = threadMessage(store, 'dev', 'group', 'start');
  await reconcile();
  assert.doesNotMatch(f.sends[0].text, /history-/);
  const initialInbox = await f.mcp('dev', 'team_inbox');
  const initial = initialInbox.thread_context;
  assert.equal(initial.messages.length, 8);
  assert.equal(initial.omitted_count, 4);
  assert.equal(initial.messages.at(-1).body, 'history-7');
  assert.ok(Buffer.byteLength(JSON.stringify(initial.messages)) <= 2048);
  const initialIds = new Set(initial.messages.map((m) => m.id));
  assert.ok(initialInbox.delivery_ack_token);
  assert.equal(store.deliveryCursor('dev', 'group', 'session-1'), null, 'unconfirmed delivery must not advance the cursor');
  assert.equal((await f.confirm('dev', initialInbox.delivery_ack_token)).status, 200);
  await f.end(1);
  store.ackMessage(first.id, 'dev');
  store.sendMessage({ from_id: 'pm', to_id: 'other', kind: 'alert', body: 'noise', thread_id: 'group' });
  for (let i = 0; i < 18; ++i) threadMessage(store, 'other', 'group', `new-${i}`);
  threadMessage(store, 'dev', 'group', 'next');
  await reconcile();
  const nextInbox = await f.mcp('dev', 'team_inbox');
  const next = nextInbox.thread_context;
  assert.equal(next.messages.length, 15);
  assert.equal(next.messages[0].body, 'history-8');
  assert.ok(next.messages.every((m) => !initialIds.has(m.id)));
  assert.ok(Buffer.byteLength(JSON.stringify(next.messages)) <= 4096);
  assert.ok(nextInbox.delivery_ack_token);
  assert.equal((await f.confirm('dev', nextInbox.delivery_ack_token)).status, 200);
  threadMessage(store, 'other', 'group', '字'.repeat(900));
  const bounded = store.threadContext('dev', 'session-1', 'group', []);
  assert.equal(bounded.messages.at(-1).body.length, 900);
  assert.ok(Buffer.byteLength(JSON.stringify(bounded.messages)) <= 4096);
});

test('broadcast has independent receipts, honors roster and leaves busy panes alone', async t => {
  const f = await fixture(t);
  f.bind('dev', 1); f.bind('qa', 2); f.bind('other', 3);
  const { store, reconcile } = f.daemon;
  previousTurn(store, 'dev', 1);
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ dev: 'first', qa: 'second' }));
  f.paneState(2, 'running');
  const msg = threadMessage(store, 'all', 'group', '@all hello', 'human');
  await reconcile();
  assert.deepEqual(f.sends.map(s => s.paneId), [1]);
  assert.match(f.sends[0].text, new RegExp(msg.id));
  assert.equal((await f.mcp('dev', 'team_inbox')).messages[0].id, msg.id);
  assert.equal(store.listInbox('dev').length, 0);
  assert.equal(store.listInbox('qa')[0].status, 'queued');
  assert.deepEqual(JSON.parse(store.getMessage(msg.id).receipts_json), { dev: 'seen', qa: 'queued' });
  f.paneState(2, 'finished');
  await reconcile();
  assert.deepEqual(f.sends.map(s => s.paneId), [1, 2]);
  assert.equal(store.listThreadMessages('group').length, 1);
  await f.mcp('qa', 'team_inbox');
  assert.equal(store.getMessage(msg.id).status, 'seen');
  assert.equal(store.listInbox('other').length, 0);
});

test('dedicated group backlog wakes lead once and never resets the protected session', async t => {
  const f = await fixture(t);
  f.bind('lead', 1, 'CEO'); f.bind('pm', 2);
  const { store, reconcile } = f.daemon;
  store.upsertMember({ id: 'lead', state: 'running' });
  threadMessage(store, 'lead', 'group');
  store.sendMessage({ from_id: 'pm', to_id: 'lead', kind: 'reply', thread_id: 'group', body: 'latest' });
  await reconcile();
  assert.equal(f.sends.length, 0);
  store.upsertMember({ id: 'lead', state: 'idle' });
  await reconcile();
  assert.equal(f.sends.length, 1);
  assert.match(f.sends[0].text, /共 2 条积压未读/);
  assert.equal(store.ackThread('group', 'lead').acked_count, 2);
});

test('general broadcasts to bound seats and legacy chat can be archived', async t => {
  const f = await fixture(t);
  f.bind('lead', 1, 'CEO'); f.bind('qa', 2);
  const { store, reconcile } = f.daemon;
  store.upsertMember({ id: 'offline', role: 'dev' });
  f.bind('busy', 3);
  store.upsertMember({ id: 'busy', state: 'running' });
  threadMessage(store, 'all', 'general', '@全员 hello', 'human');
  await reconcile();
  assert.deepEqual(f.sends.map(s => s.paneId).sort(), [1, 2]);
  assert.equal(store.listInbox('offline').length, 0);
  store.ensureThread({ id: 'legacy', kind: 'team' });
  const result = await f.http('/threads/legacy/human_override', { state: 'aborted', revision: 0 });
  assert.equal(result.protocol.state, 'aborted');
});

test('sessionless finished PM gets an explicit thread wake even across TTL expiry', async t => {
  const input = { pmSeat: true, session: null, ttlReset: true, explicit: true, finished: true, mode: 'clean', thread: 'run:review' };
  assert.equal(needsThreadIsolation(input), false);
  assert.equal(needsThreadIsolation({ ...input, session: 'old' }), false);
  assert.equal(needsThreadIsolation({ ...input, pmSeat: false }), false);
  const f = await fixture(t);
  f.bind('pm', 1);
  f.panes.get(1).agent.session_id = null;
  f.paneState(1, 'finished');
  const { store, reconcile } = f.daemon;
  protocolThread(store, input.thread, 'clean');
  f.advance(360_000);
  const msg = threadMessage(store, 'pm', input.thread, 'review', 'dev');
  await reconcile();
  assert.equal(f.sends.length, 1);
  assert.match(f.sends[0].text, new RegExp(msg.id));
});

test('sessionless PTY binds and completes an obligation by pane lifecycle', async t => {
  const f = await fixture(t);
  f.bind('dev', 1); f.bind('pm', 2);
  f.panes.get(2).agent.session_id = null;
  f.paneState(2, 'finished');
  await f.mcp('dev', 'team_ask', { to: 'pm', question: 'Review?', thread_id: 'review' });
  await f.daemon.reconcile();
  const inbox = await f.mcp('pm', 'team_inbox');
  const [ask] = inbox.pending_obligations;
  assert.ok(ask.turn_epoch);
  assert.equal(paneSends(f, 2).length, 1);
  await f.mcp('pm', 'reply_ask', { obligation_id: ask.id, turn_epoch: ask.turn_epoch, body: 'yes' });
  await f.end(2);
  assert.equal(f.daemon.store.db.prepare('SELECT end_reason FROM turns WHERE turn_epoch = ?').get(ask.turn_epoch).end_reason, 'turn_end');
});

test('human override changes participants then archives group', async t => {
  const f = await fixture(t);
  f.bind('a', 1, 'CEO'); f.bind('b', 2); f.bind('c', 3);
  const { protocol } = await f.http('/threads', { id: 'pair', protocol: 'pair-chat', participants: { a: 'first', b: 'second' } });
  const path = '/threads/pair/human_override';
  const participants = { a: 'first', c: 'second' };
  const changed = await f.http(path, { revision: protocol.revision, participants });
  assert.deepEqual(changed.protocol.participants, participants);
  const result = await f.http(path, { revision: changed.protocol.revision, state: 'aborted' });
  assert.equal(result.protocol.state, 'aborted');
  assert.ok(!(await f.http('/threads')).threads.some(t => t.id === 'pair'));
  assert.equal((await f.http('/threads/general/human_override', { state: 'aborted' })).ok, false);
});

const paneSends = (f, paneId) => f.sends.filter(({ paneId: id }) => id === paneId).map(({ text }) => text);

test("lead and non-PM coordinator messages stay unread for manual inbox while PM and workers still receive delivery", async (t) => {
  const f = await fixture(t);
  f.bind("lead", 4);
  f.daemon.store.upsertMember({ id: "lead", cli: "agy" });
  f.bind("chair", 5);
  f.daemon.store.upsertMember({ id: "chair", cli: "qodercli", is_coordinator: true });
  f.bind("pm-seat", 6, "Product Manager");
  f.daemon.store.upsertMember({ id: "pm-seat", is_coordinator: true });
  f.bind("pm", 7, "产研主管");
  f.bind("dev", 10);
  f.bind("qa", 11, "测试");
  const { store, reconcile } = f.daemon;
  for (const [member, pane] of [["lead", 4], ["chair", 5], ["pm-seat", 6], ["pm", 7], ["dev", 10], ["qa", 11]]) previousTurn(store, member, pane);
  const messages = new Map([
    ["lead", memberBroadcast(store, "pm", "general", "@lead 群聊不直达")],
    ["chair", threadMessage(store, "chair", "run:chair-next")],
    ["pm-seat", threadMessage(store, "pm-seat", "run:pm-seat")],
    ["pm", threadMessage(store, "pm", "run:pm-next", "Lead asks PM to review", "lead")],
    ["dev", threadMessage(store, "dev", "run:dev-next")],
    ["qa", threadMessage(store, "qa", "run:qa-next")],
  ]);
  await reconcile();
  await reconcile();
  for (const [member, pane] of [["lead", 4], ["chair", 5]]) {
    assert.deepEqual(paneSends(f, pane), [], `${member} pane must not be woken`);
    assert.equal(store.getMessage(messages.get(member).id).status, "queued");
    const inbox = await f.mcp(member, "team_inbox");
    assert.ok(inbox.messages.some((item) => item.id === messages.get(member).id), `${member} can read its queued message through team_inbox`);
    assert.equal(store.getMessage(messages.get(member).id).status, "seen", `${member} manual inbox read applies the existing seen transition`);
  }
  for (const [member, pane, expectedSends] of [["pm-seat", 6, 1], ["pm", 7, 1], ["dev", 10, 2], ["qa", 11, 2]]) {
    assert.equal(paneSends(f, pane).length, expectedSends, `${member} receives normal delivery (including any required reset)`);
    assert.equal(store.getMessage(messages.get(member).id).status, "delivered");
  }
});

function fakeAgentSessions() {
  return {
    calls: [],
    sends: [],
    lastPanes: [],
    wantsRpc: () => false,
    async decorate(panes) { this.lastPanes = panes; return panes; },
    async list() { return []; },
    async start() { return null; },
    async close() {},
    async command(memberId, action, input = {}) {
      this.calls.push({ memberId, action, id: input.id });
      const pane = this.lastPanes.find((candidate) => candidate.member_id === memberId);
      if (action === "new_session") {
        if (pane) {
          pane.agent.session_id += "-rpc";
          pane.task_state = "idle";
          pane.state_change_seq += 1;
        }
        return { ok: true };
      }
      if (action === "send_turn") {
        this.sends.push({ memberId, paneId: pane?.pane_id, text: input.text, rpc: true });
        return { ok: true };
      }
      return { ok: true };
    },
  };
}

test("lead and non-PM coordinator RPC messages stay unread while PM and worker RPC delivery continues", async (t) => {
  const sessions = fakeAgentSessions();
  const f = await fixture(t, { agentSessions: sessions });
  f.bind("lead", 4);
  f.bind("chair", 5);
  f.daemon.store.upsertMember({ id: "chair", is_coordinator: true });
  f.bind("pm", 6, "pm");
  f.bind("dev", 10);
  for (const [member, pane] of [["lead", 4], ["chair", 5], ["pm", 6], ["dev", 10]]) {
    const state = f.panes.get(pane);
    state.member_id = member;
    state.rpc_session = `rpc-${pane}`;
  }
  const { store, reconcile } = f.daemon;
  for (const [member, pane] of [["lead", 4], ["chair", 5], ["pm", 6], ["dev", 10]]) previousTurn(store, member, pane);
  const messages = new Map([
    ["lead", memberBroadcast(store, "pm", "general", "@lead 群聊不直达")],
    ["chair", threadMessage(store, "chair", "run:chair-rpc")],
    ["pm", threadMessage(store, "pm", "run:pm-next", "Lead asks PM to review", "lead")],
    ["dev", threadMessage(store, "dev", "run:dev-rpc")],
  ]);
  await reconcile();
  await reconcile();
  const actions = (member) => sessions.calls.filter((call) => call.memberId === member).map((call) => call.action);
  assert.deepEqual(actions("lead"), []);
  assert.deepEqual(actions("chair"), []);
  assert.deepEqual(actions("pm"), ["send_turn"]);
  assert.deepEqual(actions("dev"), ["new_session", "send_turn"]);
  for (const member of ["lead", "chair"]) {
    assert.equal(store.getMessage(messages.get(member).id).status, "queued");
    const inbox = await f.mcp(member, "team_inbox");
    assert.ok(inbox.messages.some((item) => item.id === messages.get(member).id));
  }
  for (const member of ["pm", "dev"]) assert.equal(store.getMessage(messages.get(member).id).status, "delivered");
});

test("a configured reviewer keeps the real PM protected and the non-PM reviewer isolated", async (t) => {
  const f = await fixture(t);
  fs.writeFileSync(path.join(f.root, ".agent-bus", "team.json"),
    JSON.stringify({ collaboration_routes: { review: "qa" } }));
  f.bind("lead", 4, "CEO");
  f.bind("pm", 6, "产研主管");
  f.bind("qa", 11, "测试");
  const { store, reconcile } = f.daemon;
  for (const [member, pane] of [["lead", 4], ["pm", 6], ["qa", 11]]) previousTurn(store, member, pane);
  const pmMsg = threadMessage(store, "pm", "run:pm-protected");
  const qaMsg = threadMessage(store, "qa", "run:qa-isolated");
  await reconcile();
  assert.deepEqual(paneSends(f, 6).filter((text) => text === "/clear"), []);
  assert.equal(paneSends(f, 6).length, 1);
  assert.match(paneSends(f, 6)[0], new RegExp(pmMsg.id));
  const qaSends = paneSends(f, 11);
  assert.equal(qaSends[0], "/new");
  assert.match(qaSends[1], new RegExp(qaMsg.id));
  assert.match(qaSends[1], /Thread run:qa-isolated/);
  assert.equal(store.getMessage(pmMsg.id).status, "delivered");
  assert.equal(store.getMessage(qaMsg.id).status, "delivered");
});

test("a stable pm id and a coexisting PM role are both protected while review: qa stays isolated", async (t) => {
  const f = await fixture(t);
  fs.writeFileSync(path.join(f.root, ".agent-bus", "team.json"),
    JSON.stringify({ collaboration_routes: { review: "qa" } }));
  f.bind("pm", 6, "产研主管");
  f.bind("acting-pm", 7, "Product Manager");
  f.bind("qa", 11, "测试");
  const { store, reconcile } = f.daemon;
  for (const [member, pane] of [["pm", 6], ["acting-pm", 7], ["qa", 11]]) previousTurn(store, member, pane);
  const pmMsg = threadMessage(store, "pm", "run:pm-coexist");
  const actingMsg = threadMessage(store, "acting-pm", "run:acting-coexist");
  const qaMsg = threadMessage(store, "qa", "run:qa-isolated");
  await reconcile();
  for (const pane of [6, 7]) {
    assert.deepEqual(paneSends(f, pane).filter((text) => text === "/new" || text === "/clear"), []);
    assert.equal(paneSends(f, pane).length, 1);
  }
  assert.match(paneSends(f, 6)[0], new RegExp(pmMsg.id));
  assert.match(paneSends(f, 6)[0], /Thread run:pm-coexist/);
  assert.match(paneSends(f, 7)[0], new RegExp(actingMsg.id));
  assert.match(paneSends(f, 7)[0], /Thread run:acting-coexist/);
  const qaSends = paneSends(f, 11);
  assert.equal(qaSends[0], "/new");
  assert.match(qaSends[1], new RegExp(qaMsg.id));
  assert.match(qaSends[1], /Thread run:qa-isolated/);
  assert.equal(store.getMessage(pmMsg.id).status, "delivered");
  assert.equal(store.getMessage(actingMsg.id).status, "delivered");
  assert.equal(store.getMessage(qaMsg.id).status, "delivered");
});

test("RPC seats protect both pm and an explicit PM role while review: qa stays isolated", async (t) => {
  const sessions = fakeAgentSessions();
  const f = await fixture(t, { agentSessions: sessions });
  fs.writeFileSync(path.join(f.root, ".agent-bus", "team.json"),
    JSON.stringify({ collaboration_routes: { review: "qa" } }));
  f.bind("pm", 6, "产研主管");
  f.bind("acting-pm", 7, "Product Manager");
  f.bind("qa", 11, "测试");
  for (const [member, pane] of [["pm", 6], ["acting-pm", 7], ["qa", 11]]) {
    const state = f.panes.get(pane);
    state.member_id = member;
    state.rpc_session = `rpc-${pane}`;
  }
  const { store, reconcile } = f.daemon;
  for (const [member, pane] of [["pm", 6], ["acting-pm", 7], ["qa", 11]]) previousTurn(store, member, pane);
  const pmMsg = threadMessage(store, "pm", "run:pm-rpc-coexist");
  const actingMsg = threadMessage(store, "acting-pm", "run:acting-rpc-coexist");
  const qaMsg = threadMessage(store, "qa", "run:qa-rpc-isolated");
  await reconcile();
  const actions = (member) => sessions.calls.filter((call) => call.memberId === member).map((call) => call.action);
  assert.deepEqual(actions("pm"), ["send_turn"]);
  assert.deepEqual(actions("acting-pm"), ["send_turn"]);
  assert.deepEqual(actions("qa"), ["new_session", "send_turn"]);
  assert.equal(paneSends(f, 6).length + paneSends(f, 7).length + paneSends(f, 11).length, 0);
  assert.match(sessions.sends.find(({ memberId }) => memberId === "pm").text, new RegExp(pmMsg.id));
  assert.match(sessions.sends.find(({ memberId }) => memberId === "acting-pm").text, new RegExp(actingMsg.id));
  assert.match(sessions.sends.find(({ memberId }) => memberId === "qa").text, new RegExp(qaMsg.id));
});

test("protected seats skip clean and snapshot resets while workers still isolate", async (t) => {
  const f = await fixture(t);
  f.bind("lead", 4);
  f.daemon.store.upsertMember({ id: "lead", cli: "agy" });
  f.bind("dev", 10);
  const { store, reconcile } = f.daemon;
  previousTurn(store, "lead", 4);
  previousTurn(store, "dev", 10);
  const cleanLead = threadMessage(store, "lead", "run:clean");
  const cleanDev = threadMessage(store, "dev", "run:clean");
  protocolThread(store, "run:clean", "clean");
  await reconcile();
  assert.deepEqual(paneSends(f, 4), []);
  assert.equal(store.getMessage(cleanLead.id).status, "queued");
  assert.ok(store.listInbox("lead").some((item) => item.id === cleanLead.id));
  assert.equal(paneSends(f, 10).length, 2);
  assert.equal(paneSends(f, 10)[0], "/new");
  assert.match(paneSends(f, 10)[1], new RegExp(cleanDev.id));
  await f.end(4);
  await f.end(10);
  const snapLead = threadMessage(store, "lead", "run:snap");
  const snapDev = threadMessage(store, "dev", "run:snap");
  protocolThread(store, "run:snap", "snapshot", "SNAP-LEAD");
  await reconcile();
  assert.deepEqual(paneSends(f, 4), []);
  assert.equal(store.getMessage(snapLead.id).status, "queued");
  assert.ok(store.listInbox("lead").some((item) => item.id === snapLead.id));
  assert.equal(paneSends(f, 10).at(-2), "/new");
  const devSnap = paneSends(f, 10).at(-1);
  assert.match(devSnap, new RegExp(snapDev.id));
  assert.match(devSnap, /SNAP-LEAD/);
});

test("protected seats keep sessions on first delivery to a finished pane", async (t) => {
  const f = await fixture(t);
  f.bind("lead", 4);
  f.daemon.store.upsertMember({ id: "lead", cli: "agy" });
  f.bind("dev", 10);
  const { store, reconcile } = f.daemon;
  protocolThread(store, "run:first", "sticky");
  const leadMsg = threadMessage(store, "lead", "run:first");
  const devMsg = threadMessage(store, "dev", "run:first");
  f.paneState(4, "finished");
  f.paneState(10, "finished");
  await reconcile();
  assert.deepEqual(paneSends(f, 4), []);
  assert.equal(store.getMessage(leadMsg.id).status, "queued");
  assert.ok(store.listInbox("lead").some((item) => item.id === leadMsg.id));
  assert.equal(paneSends(f, 10)[0], "/new");
  assert.match(paneSends(f, 10)[1], new RegExp(devMsg.id));
});

test("a protected seat recovers from an in-flight reset state without another reset", async (t) => {
  let f;
  f = await fixture(t, {
    pebrelSendFn: (paneId, _windowId, text) => {
      f.sends.push({ paneId, text });
      return success;
    },
  });
  f.bind("dev", 10);
  const { store, reconcile } = f.daemon;
  previousTurn(store, "dev", 10);
  const msg = threadMessage(store, "dev", "run:new");
  await reconcile();
  assert.deepEqual(paneSends(f, 10), ["/new"]);
  assert.equal(store.getMessage(msg.id).status, "queued");
  store.upsertMember({ id: "dev", role: "Product Manager" });
  await reconcile();
  assert.equal(paneSends(f, 10).length, 2);
  assert.equal(paneSends(f, 10)[0], "/new");
  assert.match(paneSends(f, 10)[1], new RegExp(msg.id));
  assert.equal(store.getMessage(msg.id).status, "delivered");
});

test("protocol failure sends one durable PM triage notice and downstream jobs stay queued", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10, "dev");
  f.bind("pm", 11, "产研主管");
  const { store, reconcile } = f.daemon;
  store.createRun({ id: "run", title: "Failure triage" });
  job(store, "build");
  job(store, "qa-a", { depends_on: ["build"] });
  job(store, "qa-b", { depends_on: ["build"] });
  await reconcile();
  const work = obligation(await f.mcp("dev", "team_inbox"), "job_artifact");
  const failed = await f.mcp("dev", "submit_turn_artifact", {
    ...work, status: "failed", body: "compile failed", report_path: "reports/build.md",
  });
  assert.equal(failed.job.state, "failed");
  assert.equal(store.getJob("qa-a").state, "queued");
  assert.equal(store.getJob("qa-b").state, "queued");
  const triage = () => store.listInbox("pm").filter((m) => m.body.includes("[失败分诊]"));
  assert.equal(triage().length, 1);
  const notice = triage()[0];
  assert.equal(notice.kind, "wake");
  assert.match(notice.body, /Run run/);
  assert.match(notice.body, /build/);
  assert.match(notice.body, /compile failed/);
  assert.match(notice.body, /reports\/build\.md/);
  assert.match(notice.body, /qa-a/);
  assert.match(notice.body, /qa-b/);
  await reconcile();
  assert.ok(f.sends.some(({ paneId, text }) => paneId === 11 && text.includes("[失败分诊]")));

  store.completeJob("build", { status: "failed", summary: "duplicate submission" });
  assert.equal(triage().length, 1, "same failure generation must not wake twice");

  store.reworkJob("build", { reason: "retry build" });
  await f.end(10);
  await reconcile();
  const retry = obligation(await f.mcp("dev", "team_inbox"), "job_artifact");
  const failedAgain = await f.mcp("dev", "submit_turn_artifact", { ...retry, status: "failed", body: "second failure" });
  assert.equal(failedAgain.job.state, "failed");
  assert.equal(triage().length, 2, "a failure after rework is an independent generation");
  assert.ok(triage().some((m) => /second failure/.test(m.body)), "a new generation carries its own failure summary");
  assert.equal(store.getJob("qa-a").state, "queued");
  assert.equal(store.getJob("qa-b").state, "queued");
});

test("legacy completion and direct failure share the triage route with self-route fallback", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10, "dev");
  f.bind("lead", 11, "CEO");
  f.bind("pm", 12, "产研主管");
  writeTeam(f, { review: "dev", escalation: "lead", curation: "pm" });
  const { store, reconcile } = f.daemon;
  store.createRun({ id: "routes", title: "Routes" });
  job(store, "direct");
  job(store, "legacy");
  await reconcile();
  const triageTo = (member) => store.listInbox(member).filter((m) => m.body.includes("[失败分诊]"));

  store.completeJob("direct", { status: "failed", summary: "direct boom", report_path: "direct.txt" });
  assert.equal(triageTo("lead").length, 1, "a review route pointing at the submitter falls back to escalation");
  assert.equal(triageTo("dev").length, 0);
  assert.equal(triageTo("pm").length, 0);
  assert.match(triageTo("lead")[0].body, /direct boom/);
  assert.match(triageTo("lead")[0].body, /direct\.txt/);

  await reconcile();
  const legacy = await f.mcp("dev", "job_complete", { job_id: "legacy", status: "failed", summary: "legacy boom" });
  assert.equal(legacy.job.state, "failed");
  assert.equal(triageTo("lead").length, 2, "legacy completion uses the same single notice path");
});

test("legacy HTTP failure attributes the real submitter and escalates past the assignee", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10, "dev");
  f.bind("lead", 11, "CEO");
  f.bind("pm", 12, "产研主管");
  writeTeam(f, { review: "pm", escalation: "lead", curation: "pm" });
  const { store, reconcile } = f.daemon;
  store.createRun({ id: "http-actor", title: "HTTP actor" });
  job(store, "http-job");
  await reconcile();
  const res = await f.http("/jobs/http-job/complete", { status: "failed", summary: "reviewer rejected", member_id: "pm" });
  assert.equal(res.ok, true);
  assert.equal(res.job.state, "failed");
  assert.equal(store.getJob("http-job").assigned_to, "dev");
  const triageTo = (member) => store.listInbox(member).filter((m) => m.body.includes("[失败分诊]"));
  assert.equal(triageTo("lead").length, 1, "the escalation owner receives the triage");
  assert.equal(triageTo("pm").length, 0, "the submitter never receives their own triage");
  assert.equal(triageTo("dev").length, 0, "the assignee is not credited as the submitter");
  assert.equal(triageTo("lead")[0].from_id, "pm");
  assert.match(triageTo("lead")[0].body, /提交者: pm/);
});

test("the review gate keeps a one-job run open until approval and reminds once", async (t) => {
  const f = await fixture(t);
  const { store } = f.daemon;
  store.upsertMember({ id: "pm", role: "产研主管" });
  const distill = (runId) => store.listInbox("pm")
    .filter((m) => m.body.includes("[记忆蒸馏提醒]") && m.body.includes(`Run ${runId} `));

  store.createRun({ id: "gated", title: "Gated" });
  job(store, "impl", { run_id: "gated" });
  store.completeJob("impl", { status: "review", summary: "please review" });
  assert.equal(store.getJob("impl").state, "review");
  assert.equal(store.getRun("gated").state, "running", "a review job keeps the run unfinished");
  assert.equal(distill("gated").length, 0, "no reminder before the acceptance gate closes");

  store.reworkJob("impl", { reason: "changes requested" });
  assert.equal(store.getRun("gated").state, "running");
  store.completeJob("impl", { status: "done", summary: "approved" });
  assert.equal(store.getRun("gated").state, "done");
  assert.equal(distill("gated").length, 1);
  assert.match(distill("gated")[0].body, /状态: done/);

  // Legacy DBs were closed while the last job still awaited review.
  store.createRun({ id: "legacy", title: "Legacy" });
  job(store, "legacy-impl", { run_id: "legacy" });
  store.completeJob("legacy-impl", { status: "review" });
  store.db.prepare("UPDATE runs SET state = 'done' WHERE id = 'legacy'").run();
  assert.ok(store.reconcileRunStates() >= 1);
  assert.equal(store.getRun("legacy").state, "running", "premature completions are reopened");
  store.completeJob("legacy-impl", { status: "done" });
  assert.equal(store.getRun("legacy").state, "done");
  assert.equal(distill("legacy").length, 1);
});

test("failed notice writes replay from committed events after restart exactly once", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10, "dev");
  f.daemon.store.upsertMember({ id: "pm", role: "产研主管" });
  f.daemon.store.upsertMember({ id: "lead", role: "CEO" });
  writeTeam(f, { review: "pm", escalation: "lead", curation: "pm" });
  let { store } = f.daemon;
  store.createRun({ id: "crash", title: "Crash" });
  job(store, "boom", { run_id: "crash" });
  store.claimJob("boom", "dev");
  const triage = (s) => s.listInbox("lead").filter((m) => m.body.includes("[失败分诊]"));
  const distill = (s) => s.listInbox("pm")
    .filter((m) => m.body.includes("[记忆蒸馏提醒]") && m.body.includes("Run crash "));

  const realSendNotice = store.sendNotice;
  store.sendNotice = () => { throw new Error("injected durable write failure"); };
  store.completeJob("boom", { status: "failed", summary: "injected failure", actor: "pm" });
  assert.equal(store.getJob("boom").state, "failed");
  assert.equal(store.getRun("crash").state, "failed");
  assert.equal(triage(store).length, 0, "the failed write leaves no notice behind");
  assert.equal(distill(store).length, 0);

  store.sendNotice = realSendNotice;
  await f.restart();
  store = f.daemon.store;
  assert.equal(triage(store).length, 1, "failure triage is replayed from the committed event");
  assert.equal(distill(store).length, 1, "the distillation reminder is replayed too");
  assert.ok(store.listInbox("lead").some((m) => m.status === "queued"), "offline notices stay queued for redelivery");

  await f.daemon.reconcile();
  await f.restart();
  store = f.daemon.store;
  assert.equal(triage(store).length, 1);
  assert.equal(distill(store).length, 1);
});

test("rework reopens a finished run atomically and stale run.finished keeps the distill key free", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10, "dev");
  f.daemon.store.upsertMember({ id: "pm", role: "产研主管" });
  f.daemon.store.upsertMember({ id: "lead", role: "CEO" });
  writeTeam(f, { review: "pm", escalation: "lead", curation: "pm" });
  let { store } = f.daemon;
  store.createRun({ id: "rework-replay", title: "Rework replay" });
  job(store, "boom", { run_id: "rework-replay" });
  store.claimJob("boom", "dev");
  const triage = (s) => s.listInbox("lead").filter((m) => m.body.includes("[失败分诊]"));
  const distill = (s) => s.listInbox("pm")
    .filter((m) => m.body.includes("[记忆蒸馏提醒]") && m.body.includes("Run rework-replay "));

  const realSendNotice = store.sendNotice;
  store.sendNotice = () => { throw new Error("injected durable write failure"); };
  store.completeJob("boom", { status: "failed", summary: "injected failure", actor: "pm" });
  assert.equal(store.getRun("rework-replay").state, "failed");
  assert.equal(triage(store).length, 0);
  assert.equal(distill(store).length, 0);
  store.sendNotice = realSendNotice;

  store.reworkJob("boom", { reason: "retry after fix" });
  assert.equal(store.getJob("boom").state, "queued");
  assert.equal(store.getRun("rework-replay").state, "running", "rework reopens the run without a restart");
  await f.daemon.reconcile();
  assert.equal(store.getRun("rework-replay").state, "running");

  await f.restart();
  store = f.daemon.store;
  assert.equal(triage(store).length, 1, "the failure triage still replays");
  assert.equal(distill(store).length, 0, "a stale run.finished must not consume the distill key");

  store.completeJob("boom", { status: "done", summary: "approved after rework" });
  assert.equal(store.getRun("rework-replay").state, "done");
  assert.equal(distill(store).length, 1, "the real completion stores exactly one reminder");
  assert.match(distill(store)[0].body, /状态: done/);

  await f.restart();
  store = f.daemon.store;
  assert.equal(triage(store).length, 1);
  assert.equal(distill(store).length, 1);

  store.createRun({ id: "keep-archived", title: "Keep archived" });
  job(store, "archived-job", { run_id: "keep-archived" });
  assert.equal(store.archiveRun("keep-archived").ok, true);
  store.reworkJob("archived-job", { reason: "stays archived" });
  assert.equal(store.getRun("keep-archived").state, "archived", "archived runs keep their state");
});

test("every finished run reminds the curator exactly once and queued notices survive restart", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10, "dev");
  f.daemon.store.upsertMember({ id: "pm", role: "产研主管" });
  let { store } = f.daemon;
  const distill = (runId) => store.listInbox("pm")
    .filter((m) => m.body.includes("[记忆蒸馏提醒]") && m.body.includes(`Run ${runId} `));
  const emitFinished = (runId) => store.withTx((emit) => emit("run.finished", "run", runId, store.getRun(runId)));

  store.createRun({ id: "clean", title: "Clean" });
  job(store, "clean-job", { run_id: "clean" });
  store.completeJob("clean-job", { status: "done" });
  assert.equal(store.getRun("clean").state, "done");
  assert.equal(distill("clean").length, 1, "a clean run still asks the curator to distill");
  assert.match(distill("clean")[0].body, /候选经验 0 条，返工 0 次/);
  assert.match(distill("clean")[0].body, /状态: done/);
  emitFinished("clean");
  assert.equal(distill("clean").length, 1, "duplicate run.finished must not enqueue a second reminder");
  store.markRunDistilled("clean");
  emitFinished("clean");
  assert.equal(distill("clean").length, 1, "distilled runs stay silent");

  store.createRun({ id: "failed-run", title: "Failed" });
  job(store, "failed-job", { run_id: "failed-run" });
  store.completeJob("failed-job", { status: "failed", summary: "boom" });
  assert.equal(store.getRun("failed-run").state, "failed");
  assert.equal(distill("failed-run").length, 1, "failed runs also remind the curator");
  assert.match(distill("failed-run")[0].body, /状态: failed/);
  assert.equal(store.listInbox("pm").filter((m) => m.body.includes("[失败分诊]")).length, 1);

  store.createRun({ id: "running-run", title: "Running" });
  job(store, "r1", { run_id: "running-run" });
  job(store, "r2", { run_id: "running-run", depends_on: ["r1"] });
  store.completeJob("r1", { status: "done" });
  assert.equal(store.getRun("running-run").state, "running");
  assert.equal(store.getJob("r2").state, "queued");
  assert.equal(distill("running-run").length, 0, "a run with queued jobs is not finished");
  store.completeJob("r2", { status: "done" });
  assert.equal(distill("running-run").length, 1);

  await f.restart();
  store = f.daemon.store;
  f.bind("pm", 11, "产研主管");
  for (let i = 0; i < 6 && store.listInbox("pm", { statuses: ["queued"] }).length; i += 1) {
    f.advance(120_000);
    await f.daemon.reconcile();
    await f.end(11);
  }
  assert.equal(store.listInbox("pm", { statuses: ["queued"] }).length, 0, "restart redelivers the unacked notices");
  assert.ok(f.sends.some(({ paneId, text }) => paneId === 11 && text.includes("[记忆蒸馏提醒]")));
  emitFinished("failed-run");
  assert.equal(distill("failed-run").length, 1, "persistent dedupe survives restart");
});

// ---------------- Phase 1: delivery dedupe, direct reply & cursor ----------------

test('phase1.1 pure broadcasts persist for history but never wake; actionable notices still wake', async t => {
  const f = await fixture(t);
  f.bind('pm', 2, 'pm');
  f.bind('qa', 3, 'qa');
  const { store, reconcile } = f.daemon;
  const broadcast = store.sendMessage({ thread_id: 'general', from_id: 'system', to_id: 'pm',
    kind: 'system', actionable: false, body: '[团队变动] 新增成员 ghost (dev, pi/default)' });
  await reconcile();
  assert.equal(f.sends.filter(({ paneId }) => paneId === 2).length, 0);
  assert.equal(store.getMessage(broadcast.id).status, 'queued');
  assert.ok(store.listThreadMessages('general').some((m) => m.id === broadcast.id));
  const manual = await f.mcp('pm', 'team_inbox');
  assert.ok(manual.messages.some((m) => m.id === broadcast.id));
  const notice = store.sendNotice({ dedupe_key: 'phase1-actionable', thread_id: 'general',
    from_id: 'scheduler', to_id: 'qa', kind: 'wake', body: '[需行动] 请处理' });
  await reconcile();
  const qaSends = f.sends.filter(({ paneId }) => paneId === 3);
  assert.equal(qaSends.length, 1);
  assert.match(qaSends[0].text, new RegExp(notice.message.id));
});

test('phase1.1 PM structured ask in general wakes Lead while member chatter and @text do not', async t => {
  const f = await fixture(t);
  f.bind('lead', 1, 'lead');
  f.bind('pm', 2, 'pm');
  const { store, reconcile } = f.daemon;
  const chatter = memberBroadcast(store, 'pm', 'general', '@lead 普通闲聊，不触发唤醒');
  await reconcile();
  assert.equal(f.sends.filter(({ paneId }) => paneId === 1).length, 0);
  f.paneState(1, 'running');
  const asked = await f.mcp('pm', 'team_ask', { to: 'lead', question: '请在 general 评审结构化请求', thread_id: 'general' });
  assert.equal(asked.state, 'pending');
  await reconcile();
  assert.equal(f.sends.filter(({ paneId }) => paneId === 1).length, 0, 'busy Lead keeps work queued');
  f.paneState(1, 'finished');
  await reconcile();
  const wakes = f.sends.filter(({ paneId }) => paneId === 1);
  assert.equal(wakes.length, 1);
  assert.match(wakes[0].text, new RegExp(asked.message.id));
  assert.match(wakes[0].text, /obligation|ask/);
  await reconcile();
  assert.equal(f.sends.filter(({ paneId }) => paneId === 1).length, 1, 'reconcile must not replay delivered wake');
});

test('phase1.2 short message uses direct reply without team_inbox and does not wake again', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  const { store, reconcile } = f.daemon;
  const msg = store.sendMessage({ thread_id: 'general', from_id: 'human', to_id: 'dev', body: '今天构建通过了吗？' });
  await reconcile();
  const wake = f.sends.find(({ paneId }) => paneId === 1)?.text ?? '';
  assert.match(wake, new RegExp(msg.id));
  assert.match(wake, /今天构建通过了吗/);
  assert.match(wake, /无需先调 team_inbox/);
  const ackId = wake.match(/ack_delivery_id="([^"]+)"/)?.[1];
  assert.ok(ackId);
  const out = await f.mcp('dev', 'team_send', { to: 'human', body: '通过了', reply_to: msg.id, ack_delivery_id: ackId });
  assert.equal(out.ok, true);
  assert.equal(out.replayed, false);
  assert.equal(out.message.reply_to, msg.id);
  assert.equal(out.message.to_id, 'human');
  assert.equal(store.getMessage(msg.id).status, 'acked');
  await reconcile();
  await f.end(1);
  await reconcile();
  assert.equal(f.sends.filter(({ paneId }) => paneId === 1).length, 1);
});

test('phase1.2 direct reply write failure rolls back and can retry safely', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  const { store, reconcile } = f.daemon;
  const msg = store.sendMessage({ thread_id: 'general', from_id: 'human', to_id: 'dev', body: '短问题' });
  await reconcile();
  const wake = f.sends.find(({ paneId }) => paneId === 1).text;
  const ackId = wake.match(/ack_delivery_id="([^"]+)"/)[1];
  const originalInsert = store._insertMessage;
  let shouldFail = true;
  store._insertMessage = function (...args) {
    if (shouldFail) { shouldFail = false; throw new Error('simulated_write_failure'); }
    return originalInsert.apply(this, args);
  };
  const failed = await f.mcp('dev', 'team_send', { to: 'human', body: '重试回复', reply_to: msg.id, ack_delivery_id: ackId });
  assert.equal(failed.ok, false);
  assert.equal(store.listRepliesTo(msg.id).length, 0);
  assert.equal(store.getMessage(msg.id).status, 'delivered');
  const retried = await f.mcp('dev', 'team_send', { to: 'human', body: '重试回复', reply_to: msg.id, ack_delivery_id: ackId });
  assert.equal(retried.ok, true);
  assert.equal(retried.message.reply_to, msg.id);
  assert.equal(store.listRepliesTo(msg.id).length, 1);
  assert.equal(store.getMessage(msg.id).status, 'acked');
});

test('phase1.2 lost response retry is idempotent and returns the original reply id', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  const { store, reconcile } = f.daemon;
  const msg = store.sendMessage({ thread_id: 'general', from_id: 'human', to_id: 'dev', body: '请确认' });
  await reconcile();
  const ackId = f.sends.find(({ paneId }) => paneId === 1).text.match(/ack_delivery_id="([^"]+)"/)[1];
  const args = { to: 'human', body: '已确认', reply_to: msg.id, ack_delivery_id: ackId };
  const first = await f.mcp('dev', 'team_send', args);
  const replay = await f.mcp('dev', 'team_send', args);
  assert.equal(first.ok, true);
  assert.equal(replay.ok, true);
  assert.equal(replay.replayed, true);
  assert.equal(replay.message.id, first.message.id);
  assert.equal(store.listRepliesTo(msg.id).length, 1);
});

test('phase1.2 broadcast direct replies keep independent per-member receipts', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  f.bind('qa', 2);
  const { store, reconcile } = f.daemon;
  const msg = store.sendMessage({ thread_id: 'general', from_id: 'human', to_id: 'all', body: '@全员 请确认收到' });
  await reconcile();
  const wakeFor = (paneId) => f.sends.find(({ paneId: id }) => id === paneId).text;
  const devAck = wakeFor(1).match(/ack_delivery_id="([^"]+)"/)?.[1];
  const qaAck = wakeFor(2).match(/ack_delivery_id="([^"]+)"/)?.[1];
  assert.ok(devAck && qaAck && devAck !== qaAck);
  const devReply = await f.mcp('dev', 'team_send', { to: 'human', body: 'dev ok', reply_to: msg.id, ack_delivery_id: devAck });
  assert.equal(devReply.ok, true);
  let receipts = JSON.parse(store.getMessage(msg.id).receipts_json);
  assert.equal(receipts.dev, 'acked');
  assert.notEqual(receipts.qa, 'acked');
  const forged = await f.mcp('dev', 'team_send', { to: 'human', body: '代签', reply_to: msg.id, ack_delivery_id: qaAck });
  assert.equal(forged.ok, false);
  const qaReply = await f.mcp('qa', 'team_send', { to: 'human', body: 'qa ok', reply_to: msg.id, ack_delivery_id: qaAck });
  assert.equal(qaReply.ok, true);
  receipts = JSON.parse(store.getMessage(msg.id).receipts_json);
  assert.equal(receipts.dev, 'acked');
  assert.equal(receipts.qa, 'acked');
  assert.equal(store.listRepliesTo(msg.id).length, 2);
});

test('phase1.2 reply_to, attachments, backlog, obligations and long bodies fall back to team_inbox', async t => {
  const cases = [
    ['quote', (store) => {
      const original = store.sendMessage({ thread_id: 'general', from_id: 'pm', to_id: 'qa', body: 'original' });
      return store.sendMessage({ thread_id: 'general', from_id: 'human', to_id: 'dev', body: 'reply', reply_to: original.id });
    }],
    ['attachments', (store) => store.sendMessage({ thread_id: 'general', from_id: 'human', to_id: 'dev', body: 'see', attachments: ['a.png'] })],
    ['long', (store) => store.sendMessage({ thread_id: 'general', from_id: 'human', to_id: 'dev', body: 'x'.repeat(600) })],
  ];
  for (const [name, setup] of cases) {
    const f = await fixture(t);
    f.bind('dev', 1, 'dev', false);
    const { store, reconcile } = f.daemon;
    setup(store);
    await reconcile();
    assert.equal(f.sends.length, 1, name);
    assert.doesNotMatch(f.sends[0].text, /无需先调 team_inbox/, name);
    assert.match(f.sends[0].text, /Call team_inbox/, name);
  }
  // multiple backlog
  {
    const f = await fixture(t);
    f.bind('dev', 1);
    const { store, reconcile } = f.daemon;
    store.sendMessage({ thread_id: 'general', from_id: 'human', to_id: 'dev', body: 'one' });
    store.sendMessage({ thread_id: 'general', from_id: 'human', to_id: 'dev', body: 'two' });
    await reconcile();
    assert.equal(f.sends.length, 1);
    assert.doesNotMatch(f.sends[0].text, /无需先调 team_inbox/);
    assert.match(f.sends[0].text, /共 2 条积压未读/);
  }
  // pending obligation
  {
    const f = await fixture(t);
    f.bind('dev', 1);
    const { store, reconcile } = f.daemon;
    store.sendMessage({ thread_id: 'general', from_id: 'human', to_id: 'dev', body: 'short but obligation pending' });
    store.db.prepare(`INSERT INTO obligations
      (id, thread_id, member_id, kind, subject_id, generation, actions_json, state, failed_turns, created_at)
      VALUES ('obl-direct-block', 'general', 'dev', 'ask', 'question-x', 'g', '["reply_ask"]', 'open', 0, ?)`)
      .run(Date.now());
    await reconcile();
    assert.doesNotMatch(f.sends[0].text, /无需先调 team_inbox/);
  }
});

test('phase1.2 ordinary team_send(reply_to) without ack_delivery_id keeps follow-up replies', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  const { store } = f.daemon;
  const msg = store.sendMessage({ thread_id: 'general', from_id: 'human', to_id: 'dev', body: '请回复' });
  const first = await f.mcp('dev', 'team_send', { to: 'human', body: 'first', reply_to: msg.id });
  const second = await f.mcp('dev', 'team_send', { to: 'human', body: 'second', reply_to: msg.id });
  assert.equal(first.ok, true);
  assert.equal(second.ok, true);
  assert.notEqual(first.message.id, second.message.id);
  assert.equal(store.listRepliesTo(msg.id).length, 2);
});

test('phase1.3 delivery cursor delivers bounded chunks without repeats or skipping', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  const { store, reconcile } = f.daemon;
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ dev: 'dev', other: 'other' }));
  for (let i = 0; i < 10; i += 1) {
    threadMessage(store, 'other', 'group', `chunk-${i}-` + 'x'.repeat(330), 'pm');
  }
  threadMessage(store, 'dev', 'group', 'trigger', 'human');
  await reconcile();
  const firstInbox = await f.mcp('dev', 'team_inbox');
  const first = firstInbox.thread_context;
  assert.ok(first.messages.length > 0 && first.messages.length < 10);
  assert.equal(first.messages[0].body.slice(0, 7), 'chunk-0');
  assert.ok(first.omitted_count > 0);
  assert.ok(firstInbox.delivery_ack_token);
  assert.equal(store.deliveryCursor('dev', 'group', 'session-1'), null);
  assert.equal((await f.confirm('dev', firstInbox.delivery_ack_token)).status, 200);
  const cursor = store.deliveryCursor('dev', 'group', 'session-1');
  assert.ok(cursor);
  const lastDelivered = store.db.prepare('SELECT id FROM messages WHERE rowid = ?').get(cursor.last_rowid);
  assert.equal(lastDelivered.id, first.messages.at(-1).id);
  const second = (await f.mcp('dev', 'team_inbox')).thread_context;
  assert.ok(second.messages.length > 0);
  const firstIds = new Set(first.messages.map((m) => m.id));
  assert.ok(second.messages.every((m) => !firstIds.has(m.id)), 'cursor must not repeat delivered messages');
  assert.equal(second.messages[0].body.slice(0, 7), `chunk-${first.messages.length}`);
});

test('phase1.3 confirmed_session_id switch gets an independent cursor without missing context', t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'orch-cursor-'));
  const store = new OrchStore(path.join(dir, 'state.db'));
  t.after(() => { store.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  store.upsertMember({ id: 'dev', role: 'dev', cli: 'pi' });
  store.ensureThread({ id: 'group' });
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ dev: 'dev' }));
  store.sendMessage({ thread_id: 'group', from_id: 'pm', to_id: 'other', body: 'old-1' });
  store.sendMessage({ thread_id: 'group', from_id: 'pm', to_id: 'other', body: 'old-2' });
  const a1 = committedThreadContext(store, 'dev', 'sess-a', 'group');
  assert.deepEqual(a1.messages.map((m) => m.body), ['old-1', 'old-2']);
  store.sendMessage({ thread_id: 'group', from_id: 'pm', to_id: 'other', body: 'new-3' });
  const a2 = committedThreadContext(store, 'dev', 'sess-a', 'group');
  assert.deepEqual(a2.messages.map((m) => m.body), ['new-3']);
  const b1 = committedThreadContext(store, 'dev', 'sess-b', 'group');
  assert.deepEqual(b1.messages.map((m) => m.body), ['old-1', 'old-2', 'new-3']);
  assert.equal(store.db.prepare('SELECT COUNT(*) AS c FROM thread_delivery_cursors').get().c, 2);
  assert.deepEqual(store.threadContext('dev', 'sess-a', 'group').messages, []);
});

test('phase1.3 team_inbox quotes visible reply_to within budget and preserves reply_to when not visible/too large', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  const { store } = f.daemon;
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ dev: 'dev' }));
  const quoted = store.sendMessage({ thread_id: 'group', from_id: 'pm', to_id: 'dev', body: '被引用原文-完整' });
  const incoming = store.sendMessage({ thread_id: 'group', from_id: 'human', to_id: 'dev', body: '短回复', reply_to: quoted.id });
  const inbox = await f.mcp('dev', 'team_inbox');
  const message = inbox.messages.find((m) => m.id === incoming.id);
  assert.ok(message);
  assert.equal(message.reply_to, quoted.id);
  assert.equal(message.quoted_message?.body, '被引用原文-完整');
  const huge = store.sendMessage({ thread_id: 'group', from_id: 'pm', to_id: 'dev', body: '长'.repeat(1200) });
  const incoming2 = store.sendMessage({ thread_id: 'group', from_id: 'human', to_id: 'dev', body: '再次回复', reply_to: huge.id });
  const inbox2 = await f.mcp('dev', 'team_inbox');
  const message2 = inbox2.messages.find((m) => m.id === incoming2.id);
  assert.ok(message2);
  assert.equal(message2.reply_to, huge.id);
  assert.equal(message2.quoted_message, undefined);
  protocolThread(store, 'secret', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ pm: 'pm' }));
  const secret = store.sendMessage({ thread_id: 'secret', from_id: 'pm', to_id: 'pm', body: '机密原文' });
  const crossIncoming = store.sendMessage({ thread_id: 'group', from_id: 'human', to_id: 'dev', body: '跨群引用', reply_to: secret.id });
  const inbox3 = await f.mcp('dev', 'team_inbox');
  const message3 = inbox3.messages.find((m) => m.id === crossIncoming.id);
  assert.ok(message3);
  assert.equal(message3.reply_to, secret.id);
  assert.equal(message3.quoted_message, undefined);
  assert.equal(store.messageVisibleToMember('dev', secret), false);
});

test('phase1.3 team_inbox(message_id) is read-only, permission-checked and supports chunked continuation', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  await f.daemon.reconcile();
  const { store } = f.daemon;
  const memoryDir = path.join(f.root, '.agent-bus', 'memory');
  fs.mkdirSync(memoryDir, { recursive: true });
  fs.writeFileSync(path.join(memoryDir, 'MEMORY.md'), '# Project rule\n');
  const msg = store.sendMessage({ thread_id: 'general', from_id: 'pm', to_id: 'dev', body: 'X'.repeat(2500) });
  const read = await f.mcp('dev', 'team_inbox', { message_id: msg.id });
  assert.equal(read.ok, true);
  assert.equal(read.read_only, true);
  assert.equal(read.truncated, true);
  assert.equal(read.has_more, true);
  assert.equal(read.message.body.length, 2000);
  assert.equal(store.getMessage(msg.id).status, 'queued');
  assert.equal(store.db.prepare('SELECT COUNT(*) AS c FROM inbox_memory_injections').get().c, 0);
  assert.equal(store.db.prepare('SELECT COUNT(*) AS c FROM thread_delivery_cursors').get().c, 0);
  assert.equal(read.thread_context, undefined);
  assert.equal(read.messages, undefined);
  const rest = await f.mcp('dev', 'team_inbox', { message_id: msg.id, offset: read.next_offset });
  assert.equal(rest.ok, true);
  assert.equal(rest.truncated, false);
  assert.equal(read.message.body + rest.message.body, 'X'.repeat(2500));
  const normal = await f.mcp('dev', 'team_inbox');
  assert.equal(normal.project_memory.injected, true);
  assert.equal(store.getMessage(msg.id).status, 'seen');
  protocolThread(store, 'private', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ pm: 'pm' }));
  const hidden = store.sendMessage({ thread_id: 'private', from_id: 'pm', to_id: 'pm', body: '不可见' });
  const denied = await f.mcp('dev', 'team_inbox', { message_id: hidden.id });
  assert.equal(denied.ok, false);
  assert.equal(denied.error, 'message_not_visible');
  const missing = await f.mcp('dev', 'team_inbox', { message_id: 'msg_missing' });
  assert.equal(missing.ok, false);
  assert.equal(missing.error, 'message_not_found');
});

test('phase1.3 601-char history message is delivered intact instead of truncated at 600', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  const { store, reconcile } = f.daemon;
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ dev: 'dev' }));
  const longBody = 'a'.repeat(601);
  const history = threadMessage(store, 'other', 'group', longBody, 'pm');
  threadMessage(store, 'dev', 'group', 'trigger', 'human');
  await reconcile();
  const inbox = await f.mcp('dev', 'team_inbox');
  const delivered = inbox.thread_context.messages.find((m) => m.id === history.id);
  assert.ok(delivered);
  assert.equal(delivered.body, longBody);
  assert.notEqual(delivered.truncated, true);
  assert.equal((await f.confirm('dev', inbox.delivery_ack_token)).status, 200);
  const historyRowid = store.db.prepare('SELECT rowid FROM messages WHERE id = ?').get(history.id).rowid;
  const cursor = store.deliveryCursor('dev', 'group', 'session-1');
  assert.ok(cursor);
  assert.ok(cursor.last_rowid >= historyRowid);
  const again = (await f.mcp('dev', 'team_inbox')).thread_context;
  assert.ok(!again.messages.some((m) => m.id === history.id));
});

test('phase1.3 600-emoji first history message splits within budget and advances only after completion', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  const { store, reconcile } = f.daemon;
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ dev: 'dev' }));
  const emojiBody = '😀'.repeat(600);
  const history = threadMessage(store, 'other', 'group', emojiBody, 'pm');
  const shortAfter = threadMessage(store, 'other', 'group', 'short-after', 'pm');
  threadMessage(store, 'dev', 'group', 'trigger', 'human');
  await reconcile();
  const firstInbox = await f.mcp('dev', 'team_inbox');
  const first = firstInbox.thread_context;
  assert.ok(first.messages.length > 0);
  const firstChunk = first.messages[0];
  assert.equal(firstChunk.id, history.id);
  assert.equal(firstChunk.truncated, true);
  assert.equal(firstChunk.offset, 0);
  assert.ok(firstChunk.next_offset > 0 && firstChunk.next_offset < 600);
  assert.equal(Array.from(firstChunk.body).length, firstChunk.next_offset);
  assert.ok(first.omitted_count > 0);
  assert.equal(store.deliveryCursor('dev', 'group', 'session-1'), null);
  assert.equal((await f.confirm('dev', firstInbox.delivery_ack_token)).status, 200);
  const historyRowid = store.db.prepare('SELECT rowid FROM messages WHERE id = ?').get(history.id).rowid;
  const cursor1 = store.deliveryCursor('dev', 'group', 'session-1');
  assert.ok(cursor1);
  assert.ok(cursor1.last_rowid < historyRowid, 'partial message must not advance the cursor');
  assert.equal(cursor1.partial_message_id, history.id);
  assert.equal(cursor1.partial_offset, firstChunk.next_offset);

  const secondInbox = await f.mcp('dev', 'team_inbox');
  const second = secondInbox.thread_context;
  const continuation = second.messages.find((m) => m.id === history.id);
  assert.ok(continuation);
  assert.equal(continuation.offset, firstChunk.next_offset);
  assert.notEqual(continuation.truncated, true);
  assert.equal(firstChunk.body + continuation.body, emojiBody);
  assert.ok(second.messages.some((m) => m.id === shortAfter.id), 'later short message is not blocked');
  assert.equal((await f.confirm('dev', secondInbox.delivery_ack_token)).status, 200);
  const shortRowid = store.db.prepare('SELECT rowid FROM messages WHERE id = ?').get(shortAfter.id).rowid;
  const cursor2 = store.deliveryCursor('dev', 'group', 'session-1');
  assert.equal(cursor2.partial_message_id, null);
  assert.ok(cursor2.last_rowid >= shortRowid);

  const third = (await f.mcp('dev', 'team_inbox')).thread_context;
  assert.ok(!third.messages.some((m) => m.id === history.id));
  assert.ok(!third.messages.some((m) => m.id === shortAfter.id));
});

test('phase1.3 ahead tracking registers triggers past 500 rows and prunes caught-up entries', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'orch-ahead-'));
  const store = new OrchStore(path.join(dir, 'state.db'));
  t.after(() => { store.close(); fs.rmSync(dir, { recursive: true, force: true }); });
  store.upsertMember({ id: 'dev', role: 'dev', cli: 'pi' });
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ dev: 'dev' }));
  const ids = [];
  for (let i = 1; i <= 505; i += 1) {
    const trigger = i === 502;
    ids.push(store.sendMessage({
      thread_id: 'group', from_id: trigger ? 'human' : 'pm', to_id: trigger ? 'dev' : 'other',
      kind: 'chat', body: `m-${i}`,
    }));
  }
  const trigger = ids[501];
  const triggerRowid = store.db.prepare('SELECT rowid FROM messages WHERE id = ?').get(trigger.id).rowid;
  const first = committedThreadContext(store, 'dev', 'sess-high', 'group', [trigger]);
  assert.equal(first.messages.length, 8);
  assert.deepEqual(first.messages.map((m) => m.body), Array.from({ length: 8 }, (_, i) => `m-${i + 1}`));
  const cursor1 = store.deliveryCursor('dev', 'group', 'sess-high');
  assert.ok(cursor1);
  assert.ok(JSON.parse(cursor1.ahead_json).includes(trigger.id), 'trigger beyond the first 500 rows is remembered');
  const seen = new Set(first.messages.map((m) => m.id));
  seen.add(trigger.id);
  let passedTrigger = false;
  for (let i = 0; i < 100; i += 1) {
    const ctx = committedThreadContext(store, 'dev', 'sess-high', 'group');
    assert.ok(ctx.messages.every((m) => m.id !== trigger.id), 'trigger must not replay in history');
    for (const m of ctx.messages) seen.add(m.id);
    const cursor = store.deliveryCursor('dev', 'group', 'sess-high');
    if (cursor.last_rowid >= triggerRowid) {
      passedTrigger = true;
      assert.ok(!JSON.parse(cursor.ahead_json).includes(trigger.id), 'caught-up ahead entry is pruned');
    }
    if (!ctx.messages.length) break;
  }
  assert.ok(passedTrigger);
  assert.equal(seen.size, 505);
});

test('phase1.3 direct HTTP MCP advances the cursor only on caller-confirmed receipt and survives transport interruption', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  const { store, reconcile } = f.daemon;
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ dev: 'dev' }));
  const history = threadMessage(store, 'other', 'group', 'unconfirmed-history', 'pm');
  const trigger = threadMessage(store, 'dev', 'group', 'trigger', 'human');
  await reconcile();

  // Real transport interruption: the proxy consumes the complete upstream
  // response (the daemon sees its response finish) and then destroys the
  // downstream socket without delivering any bytes to the caller.
  const proxy = await startDroppingProxy(f.daemon.meta.url);
  t.after(() => proxy.close());
  await assert.rejects(() => fetch(`${proxy.url}/mcp?member=dev`, {
    method: 'POST',
    headers: { Authorization: `Bearer ${f.daemon.meta.token}`, 'Content-Type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'team_inbox', arguments: {} } }),
  }));
  assert.ok(proxy.received.length >= 1, 'proxy consumed the full upstream response before dropping the caller');
  assert.equal(store.deliveryCursor('dev', 'group', 'session-1'), null, 'dropped response must not advance the cursor');

  // Same-session retry still gets the unreceived history and a fresh token.
  const retry = await f.mcp('dev', 'team_inbox');
  assert.ok(retry.thread_context.messages.some((m) => m.id === history.id));
  assert.ok(retry.delivery_ack_token);
  assert.equal(store.deliveryCursor('dev', 'group', 'session-1'), null, 'retry without confirmation is still unconfirmed');

  // Another member cannot confirm someone else's delivery token.
  assert.equal((await f.confirm('qa', retry.delivery_ack_token)).status, 404);
  assert.equal(store.deliveryCursor('dev', 'group', 'session-1'), null);

  // Echoing the token on the next call confirms receipt before the new turn
  // context is prepared, so the confirmed history is not re-injected.
  const nextTurn = await f.mcp('dev', 'team_inbox', { ack_delivery_token: retry.delivery_ack_token });
  assert.ok(!nextTurn.thread_context.messages.some((m) => m.id === history.id), 'confirmed history must not replay');
  const cursor = store.deliveryCursor('dev', 'group', 'session-1');
  assert.ok(cursor);
  const triggerRowid = store.db.prepare('SELECT rowid FROM messages WHERE id = ?').get(trigger.id).rowid;
  assert.ok(cursor.last_rowid >= triggerRowid);
  assert.equal((await f.confirm('dev', retry.delivery_ack_token)).status, 404, 'delivery token is one-time');

  // New messages after the committed cursor are still delivered.
  const after = threadMessage(store, 'other', 'group', 'after-commit', 'pm');
  const later = await f.mcp('dev', 'team_inbox');
  assert.ok(later.thread_context.messages.some((m) => m.id === after.id));
  assert.ok(!later.thread_context.messages.some((m) => m.id === history.id));
});

test('phase1.3 direct HTTP MCP accepts X-Orch-Delivery-Ack and keeps unconfirmed context readable', async t => {
  const f = await fixture(t);
  f.bind('dev', 1);
  const { store, reconcile } = f.daemon;
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ dev: 'dev' }));
  const history = threadMessage(store, 'other', 'group', 'header-ack-history', 'pm');
  threadMessage(store, 'dev', 'group', 'trigger', 'human');
  await reconcile();
  const first = await f.mcp('dev', 'team_inbox');
  assert.ok(first.thread_context.messages.some((m) => m.id === history.id));
  assert.ok(first.delivery_ack_token);
  assert.equal(store.deliveryCursor('dev', 'group', 'session-1'), null);
  // Retry without confirmation re-reads the context and supersedes the old token.
  const retry = await f.mcp('dev', 'team_inbox');
  assert.ok(retry.thread_context.messages.some((m) => m.id === history.id));
  assert.ok(retry.delivery_ack_token);
  assert.notEqual(retry.delivery_ack_token, first.delivery_ack_token);
  assert.equal((await f.confirm('dev', first.delivery_ack_token)).status, 404, 'superseded token is not accepted');
  // Header confirmation on the next request commits before preparing its context.
  const res = await fetch(`${f.daemon.meta.url}/mcp?member=dev`, {
    method: 'POST',
    headers: {
      Authorization: `Bearer ${f.daemon.meta.token}`,
      'Content-Type': 'application/json',
      'X-Orch-Delivery-Ack': retry.delivery_ack_token,
    },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'team_inbox', arguments: {} } }),
  });
  const rpc = await res.json();
  const payload = JSON.parse(rpc.result.content[0].text);
  assert.ok(!payload.thread_context.messages.some((m) => m.id === history.id), 'header-confirmed history must not replay');
  assert.ok(store.deliveryCursor('dev', 'group', 'session-1'));
});

test('phase1.3 stdio MCP confirms only on the next host tool call and keeps unconfirmed context re-readable', async t => {
  const f = await fixture(t);
  f.bind('writer', 10);
  const { store, reconcile } = f.daemon;
  protocolThread(store, 'group', 'sticky');
  store.db.prepare('UPDATE thread_protocols SET participants_json = ?').run(JSON.stringify({ writer: 'writer' }));
  const history = threadMessage(store, 'other', 'group', 'stdio-history', 'pm');
  threadMessage(store, 'writer', 'group', 'stdio-trigger', 'human');
  await reconcile();
  const script = fileURLToPath(new URL('./orch-mcp.mjs', import.meta.url));
  const spawnBridge = () => {
    const child = spawn(process.execPath, [script, '--bus', path.join(f.root, '.agent-bus'), '--member', 'writer'], { stdio: ['pipe', 'pipe', 'ignore'] });
    const lines = readline.createInterface({ input: child.stdout })[Symbol.asyncIterator]();
    const call = async (id, method, params) => {
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
      const line = await lines.next();
      return JSON.parse(line.value).result;
    };
    return { child, call };
  };
  const bridge = spawnBridge();
  t.after(() => bridge.child.kill());
  // Simulate a real transport interruption between the stdio bridge and the
  // daemon: the dropping proxy consumes the upstream response and closes the
  // bridge's connection, so the host never receives a result or token.
  const metaPath = path.join(f.root, '.agent-bus', 'v2', 'daemon.json');
  const originalMeta = fs.readFileSync(metaPath, 'utf8');
  const proxy = await startDroppingProxy(f.daemon.meta.url);
  t.after(() => proxy.close());
  fs.writeFileSync(metaPath, JSON.stringify({ ...JSON.parse(originalMeta), url: proxy.url }));
  const dropped = await bridge.call(1, 'tools/call', { name: 'team_inbox', arguments: {} });
  assert.equal(dropped.isError, true);
  assert.ok(proxy.received.length >= 1);
  fs.writeFileSync(metaPath, originalMeta);
  assert.equal(store.deliveryCursor('writer', 'group', 'session-10'), null, 'dropped stdio response must not advance the cursor');
  // Host retry on the same bridge/session re-reads the unreceived history.
  const first = await bridge.call(2, 'tools/call', { name: 'team_inbox', arguments: {} });
  const firstPayload = JSON.parse(first.content[0].text);
  assert.ok(firstPayload.thread_context.messages.some((m) => m.id === history.id));
  assert.equal(firstPayload.delivery_ack_token, undefined, 'stdio bridge owns the receipt token');
  // Writing the response to stdout must not advance the cursor.
  assert.equal(store.deliveryCursor('writer', 'group', 'session-10'), null);
  // The next host tool call proves the host consumed the previous response;
  // the bridge confirms it before preparing this turn's context.
  const next = await bridge.call(3, 'tools/call', { name: 'team_inbox', arguments: {} });
  const nextPayload = JSON.parse(next.content[0].text);
  assert.ok(!nextPayload.thread_context.messages.some((m) => m.id === history.id), 'confirmed context is not replayed');
  assert.ok(store.deliveryCursor('writer', 'group', 'session-10'));
  // If the host disconnects without another tool call, the pending receipt is
  // never confirmed and a fresh bridge session can re-read the context.
  const secondHistory = threadMessage(store, 'other', 'group', 'stdio-after', 'pm');
  const unconfirmed = await bridge.call(4, 'tools/call', { name: 'team_inbox', arguments: {} });
  const unconfirmedPayload = JSON.parse(unconfirmed.content[0].text);
  assert.ok(unconfirmedPayload.thread_context.messages.some((m) => m.id === secondHistory.id));
  bridge.child.kill();
  await sleep(100);
  const restarted = spawnBridge();
  t.after(() => restarted.child.kill());
  const reread = await restarted.call(1, 'tools/call', { name: 'team_inbox', arguments: {} });
  const rereadPayload = JSON.parse(reread.content[0].text);
  assert.ok(rereadPayload.thread_context.messages.some((m) => m.id === secondHistory.id), 'unconfirmed delivery stays re-readable');
});
