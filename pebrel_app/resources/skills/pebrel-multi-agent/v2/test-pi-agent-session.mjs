import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { PiAgentSession } from "./pi-agent-session.mjs";
import { PiRuntimeHostClient, startPiRuntimeHost } from "./pi-runtime-host.mjs";

class FakePi extends EventEmitter {
  pid = 177;
  calls = [];
  closed = new Promise((resolve) => { this.exit = resolve; });
  subscribe(listener) { this.on("event", listener); }
  push(type, data) { this.emit("event", { type, ...data }); }
  async prompt(text) {
    this.calls.push(["prompt", text]);
    this.push("agent_start");
    return { data: { disposition: "started" } };
  }
  async respondToExtensionUI(id, reply) { this.calls.push([id, reply]); }
  async steer(text) { this.calls.push(["steer", text]); }
  async followUp(text) { this.calls.push(["follow_up", text]); }
  async request(input) {
    this.calls.push([input.type]);
    return { data: input.type === 'get_state' ? { model: { contextWindow: 200000 } } : {} };
  }
  close() { this.exit({ code: 17 }); return this.closed; }
}

const target = { member_id: "dev", pane_id: 7, window_id: 1, pebrel_process_id: 123, pebrel_generation: "first" };

test('Pi tracks live tool, permission, text and token state across maintenance', async () => {
  const client = new FakePi();
  const agent = new PiAgentSession({ target, client });
  await agent.ready();
  await agent.send_turn('hello');
  assert.equal(agent.pane.context_limit_tokens, 200000);
  const start = agent.pane.last_activity_at;
  client.push('tool_execution_start', { toolCallId: 'one' });
  assert.equal(agent.pane.active_tool_count, 1);
  client.push('extension_ui_request', { id: 'approval', method: 'confirm', title: 'confirm' });
  assert.ok(agent.pane.waiting_permission);
  await assert.rejects(agent.control('compact'), { code: 'agent_busy' });
  await agent.control('permission', { permission_id: 'approval', confirmed: true });
  assert.equal(agent.pane.waiting_permission, false);
  client.push('tool_execution_end', { toolCallId: 'one' });
  assert.equal(agent.pane.active_tool_count, 0);
  for (const type of ['thinking_delta', 'text_delta']) client.push('message_update', { assistantMessageEvent: { type, delta: type } });
  client.push('message_end', { message: { role: 'assistant', usage: {
    context_window: 256000, input: 3023, cacheRead: 172352, cacheWrite: 0, output: 42,
  } } });
  client.push('agent_settled', {});
  assert.ok(agent.pane.last_activity_at >= start);
  assert.equal(agent.turnText, 'text_delta');
  assert.equal(agent.pane.context_limit_tokens, 256000);
  assert.equal(agent.pane.last_input_tokens, 175375);
  await agent.control('compact');
  assert.deepEqual(client.calls.at(-1), ['compact']);
  await agent.control('new_session');
  assert.equal(agent.pane.last_input_tokens, null);
  assert.equal(agent.turnText, '');
  await agent.close();
});

test('Pi forwards extension confirmations and selects, then clears waiting input', async () => {
  const client = new FakePi();
  const agent = new PiAgentSession({ target, client });
  await agent.ready();
  for (const [id, options, answer, expected] of [
    ['confirm', null, { decision: 'allow' }, { confirmed: true }],
    ['decline', null, { confirmed: false }, { confirmed: false }],
    ['default', ['拒绝', 'Allow once'], { decision: 'allow' }, { value: 'Allow once' }],
    ['explicit', ['Allow once', 'Allow always'], { decision: 'allow', optionId: 'Allow always' }, { value: 'Allow always' }],
    ['deny', ['Allow', '拒绝'], { decision: 'deny' }, { value: '拒绝' }],
    ['cancel', ['A', 'B'], { decision: 'deny' }, { cancelled: true }],
  ]) {
    client.push('extension_ui_request', { id, method: options ? 'select' : 'confirm', title: '扩展确认', message: '继续吗', options });
    assert.equal(agent.pane.rpc_waiting_input, true);
    const pending = agent.snapshot().pending_permissions;
    assert.equal(pending.length, 1);
    assert.equal(pending[0].message, '扩展确认: 继续吗');
    if (options) assert.deepEqual(pending[0].options, options);
    await agent.control('permission', { permission_id: id, ...answer });
    assert.deepEqual(client.calls.at(-1), [id, expected]);
    assert.deepEqual(agent.snapshot().pending_permissions, []);
    assert.ok(!agent.pane.rpc_waiting_input);
  }
  await agent.close();
});

test("Pi uses native settlement and truncation with paused dispatch and scoped injection", async () => {
  const client = new FakePi();
  const agent = new PiAgentSession({ target, client });
  await agent.send_turn("scheduled", agent.contextId);
  await agent.control('deliver_running', { text: 'customer', method: 'steer' });
  await agent.control('deliver_running', { text: 'peer', method: 'follow_up' });
  await agent.control("pause");
  await assert.rejects(agent.send_turn("next", agent.contextId), { code: "agent_paused" });
  await agent.control("inject", { text: "intervene" });
  await agent.control("inject", { text: "follow", method: "follow_up" });
  client.push("message_update", { assistantMessageEvent: { type: "text_delta", delta: "output" } });
  client.push("message_end", { message: { role: "assistant", stopReason: "length" } });
  client.push("agent_end");
  assert.equal(agent.pane.task_state, "running");
  client.push("agent_settled", { aborted: false });
  await agent.control("inject", { text: "after resume" });
  assert.equal(agent.snapshot().queued, 1);
  await agent.control("resume");
  assert.equal(agent.snapshot().queued, 0);
  assert.deepEqual(client.calls, [["prompt", "scheduled"], ['steer', 'customer'], ['follow_up', 'peer'], ["steer", "intervene"], ["follow_up", "follow"], ["prompt", "after resume"]]);
  const turn = agent.snapshot().events.find((event) => event.type === "turn" && event.data.phase === "end");
  assert.equal(turn.data.stop_reason, "length");
  assert.equal(turn.data.truncated, true);
  await agent.close();
  assert.equal(agent.snapshot().exit.code, 17);
});

test('Pi refreshes CTX before tools run while billing all three requests', async () => {
  const client = new FakePi();
  const agent = new PiAgentSession({ target, client });
  await agent.ready();
  await agent.send_turn('tools');
  for (const input of [1000, 3000, 2000]) {
    client.push('message_end', { message: { role: 'assistant', usage: {
      input, cacheRead: 97000, cacheWrite: 1000, output: 10, cost: { total: 0.25 },
    } } });
    assert.equal(agent.pane.task_state, 'running');
    assert.equal(agent.pane.last_input_tokens, input + 98000);
  }
  client.push('agent_settled');
  assert.equal(agent.pane.last_input_tokens, 100000);
  assert.deepEqual(agent.pane.turn_usage, {
    input_tokens: 6000, cache_read_tokens: 291000, cache_write_tokens: 3000,
    output_tokens: 30, cost_usd: 0.75, context_tokens: 100000,
  });
});

test('Pi replays exactly forty complete turns with six event kinds and summed native usage', async () => {
  const client = new FakePi();
  const agent = new PiAgentSession({ target: { member_id: 'dev', pane_id: null, window_id: null }, client });
  await agent.ready();
  for (let i = 0; i < 42; ++i) {
    await agent.send_turn('start');
    for (const type of ['thinking_delta', 'text_delta']) client.push('message_update', { assistantMessageEvent: { type, delta: 'hi' } });
    client.push('tool_execution_start', { toolCallId: 't', toolName: 'read' });
    client.push('tool_execution_end', { toolCallId: 't', toolName: 'read' });
    for (let j = 0; j < 2; j++) client.push('message_end', { message: { role: 'assistant', stopReason: 'stop', usage: {
      input: 5, output: 2, cacheRead: 0, cacheWrite: 1 } } });
    client.push('agent_settled');
  }
  await agent.control('pause');
  client.push('extension_ui_request', { id: 'p', method: 'confirm', title: 'Pebrel permission', message: 'read?' });
  await agent.control('bind_approval', { permission_id: 'p', approval_id: 'apr_test' });
  const { events, last_seq, missed } = agent.snapshot(1);
  assert.equal(missed, true);
  assert.equal(events[0].turn_id, `${agent.id}:3`);
  assert.equal(events.filter(e => e.type === 'turn' && e.data.phase === 'end').length, 40);
  assert.deepEqual(new Set(events.map(e => e.type)), new Set(['turn', 'session_state', 'tool_call', 'permission', 'thinking_delta', 'text_delta']));
  assert.equal(agent.pane.last_input_tokens, 6);
  assert.deepEqual(events.find(e => e.type === 'turn' && e.data.phase === 'end').data.usage,
    { input_tokens: 10, output_tokens: 4, cache_read_tokens: 0, cache_write_tokens: 2, context_tokens: 6 });
  assert.ok(events.every(e => e.member_id === 'dev' && e.turn_id && Number.isInteger(e.seq)));
  assert.deepEqual(agent.snapshot(last_seq - 1).events, [events.at(-1)]);
  await agent.close();
});

test("Pi forwards only settled provider errors, ignoring assistant text and successful retries", async () => {
  const client = new FakePi();
  const agent = new PiAgentSession({ target, client });
  await agent.send_turn("ordinary", agent.contextId);
  client.push("message_update", { assistantMessageEvent: { type: "text_delta", delta: "API Error: HTTP 429 Too Many Requests" } });
  client.push("message_end", { message: { role: "assistant", stopReason: "stop" } });
  client.push("agent_settled");
  assert.equal(agent.pane.provider_quota, undefined);
  await agent.send_turn("provider attempt", agent.contextId);
  client.push("message_end", { message: { role: "assistant", stopReason: "error", errorMessage: "HTTP 429: Retry after 10 seconds" } });
  assert.equal(agent.pane.provider_quota, undefined);
  client.push("auto_retry_end", { success: true });
  client.push("agent_settled");
  assert.equal(agent.pane.provider_quota, undefined);
  await agent.send_turn("quota exhausted", agent.contextId);
  client.push("auto_retry_end", { success: false, finalError: "usage limit exceeded" });
  client.push("agent_settled");
  assert.equal(agent.pane.provider_quota.context, agent.contextId);
  assert.equal(agent.pane.provider_quota.signal.message, "usage limit exceeded");
  await agent.close();
});

test("the Pi host preserves session and process across client reattachment and rejects stale actions", async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), "orch-rpc-host-"));
  const host = await startPiRuntimeHost({ dir, createSession: (options) => new PiAgentSession({ ...options, client: new FakePi() }) });
  t.after(async () => { await host.stop(); await rm(dir, { recursive: true, force: true }); });
  const client = new PiRuntimeHostClient(dir, dir);
  client.meta = host.meta;
  const member = { id: "dev" };
  const start = await client.command("start", { member, cwd: dir, target });
  assert.equal(start.ok, true, JSON.stringify(start));
  const { id, pid } = start.session;
  const prompt = await client.command("send_turn", { member, id, text: "begin", context: start.session.pane.agent.session_id });
  assert.equal(prompt.session.pane.task_state, "running");
  const successor = new PiRuntimeHostClient(dir, dir);
  successor.meta = host.meta;
  const state = await successor.command("snapshot", { member });
  assert.equal(state.session.id, id);
  assert.equal(state.session.pid, pid);
  assert.equal(state.session.pane.task_state, "running");
  assert.equal((await successor.command("pause", { member, id: "stale" })).error, "stale_agent_session");
  const moved = { ...target, pane_id: 8 };
  assert.equal((await successor.command("start", { member, cwd: dir, target: moved, previous: target })).session.id, id);
  assert.equal((await successor.command("snapshot", { member, pane_id: 8 })).session.id, id);
  const candidate = await successor.command("start", { member: { ...member, session_key: "candidate" }, cwd: dir,
    target: { ...target, pane_id: 9 } });
  assert.notEqual(candidate.session.id, id);
  assert.equal((await successor.command("pause", { member, pane_id: 9, id })).error, "stale_agent_session");
});

test("real Pi starts a scoped candidate and initializes its orchestrator MCP bridge", { skip: !process.env.PEBREL_TEST_PI_CLI }, async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), "orch-scoped-pi-"));
  const bus = path.join(dir, ".agent-bus");
  const fixtureToken = "fixture-daemon";
  const sessionKey = "a".repeat(48);
  let readyCalls = 0;
  const daemon = http.createServer((req, res) => {
    const ready = req.method === "POST" && req.url === "/member-session/ready" &&
      req.headers.authorization === `Bearer ${fixtureToken}` && req.headers["x-orch-member"] === "dev" &&
      req.headers["x-orch-member-session"] === sessionKey;
    if (ready) readyCalls++;
    res.writeHead(ready ? 200 : 404, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: ready }));
  });
  let host;
  t.after(async () => {
    await host?.stop();
    await new Promise((resolve) => daemon.close(resolve));
    await rm(dir, { recursive: true, force: true });
  });
  await new Promise((resolve) => daemon.listen(0, "127.0.0.1", resolve));
  await mkdir(path.join(bus, "v2"), { recursive: true });
  await writeFile(path.join(bus, "v2", "daemon.json"), JSON.stringify({
    url: `http://127.0.0.1:${daemon.address().port}`, token: fixtureToken,
  }));
  host = await startPiRuntimeHost({ dir: path.join(dir, "host"), env: { ...process.env,
    PI_CODING_AGENT_DIR: path.join(dir, "pi"), ORCH_PI_RPC_CLI: process.env.PEBREL_TEST_PI_CLI } });
  const client = new PiRuntimeHostClient(dir, bus);
  client.meta = host.meta;
  const started = await client.command("start", { member: { id: "dev", session_key: sessionKey }, cwd: dir, target });
  assert.equal(started.ok, true, JSON.stringify(started));
  assert.equal(started.session.pane.task_state, "idle");
  for (let attempt = 0; attempt < 50 && !readyCalls; attempt++) await delay(100);
  assert.equal(readyCalls, 1);
});

test("real Pi emits native output through the runtime host", { skip: !process.env.PEBREL_TEST_PI_CLI || !process.env.PEBREL_TEST_PI_MODEL }, async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), "orch-live-pi-"));
  const host = await startPiRuntimeHost({ dir, env: { ...process.env, ORCH_PI_RPC_CLI: process.env.PEBREL_TEST_PI_CLI },
    createSession: (options) => new PiAgentSession({ ...options, args: [...options.args, "--no-session", "--no-extensions", "--no-skills", "--no-tools", "--no-context-files"] }) });
  t.after(async () => { await host.stop(); await rm(dir, { recursive: true, force: true }); });
  const client = new PiRuntimeHostClient(dir, dir);
  client.meta = host.meta;
  const member = { id: "dev" };
  const started = await client.command("start", { member, cwd: dir, target });
  assert.equal(started.ok, true, JSON.stringify(started));
  const { id, pid } = started.session;
  const before = await client.command("send_turn", { member, id, text: "Reply only with PHASE2_PI_OK." });
  assert.equal(before.ok, true, JSON.stringify(before));
  const reconnect = new PiRuntimeHostClient(dir, dir);
  reconnect.meta = host.meta;
  let session;
  const deadline = Date.now() + 35_000;
  do {
    await new Promise((resolve) => setTimeout(resolve, 40));
    ({ session } = await reconnect.command("snapshot", { member }));
    assert.equal(session.pid, pid);
  } while (session.pane.task_state === "running" && Date.now() < deadline);
  assert.equal(session.pane.task_state, "finished");
  const deltas = session.events.filter((event) => event.type === "text_delta");
  assert.match(deltas.map((event) => event.data.text).join(""), /PHASE2_PI_OK/);
  assert.equal(session.events.find((event) => event.type === "turn" && event.data.phase === "end").data.stop_reason, "stop");
  await reconnect.command("pause", { member, id });
  assert.equal((await reconnect.command("inject", { member, id, text: "Reply only with PHASE2_PI_INJECT." })).session.queued, 1);
  assert.equal((await reconnect.command("resume", { member, id })).session.paused, false);
  await reconnect.command("close", { member, id });
  const exited = await reconnect.command("snapshot", { member });
  assert.equal(exited.session.pane.task_state, "exited");
  console.log(JSON.stringify({ pid, deltas: deltas.length, stop_reason: "stop", exit: exited.session.exit }));
});
