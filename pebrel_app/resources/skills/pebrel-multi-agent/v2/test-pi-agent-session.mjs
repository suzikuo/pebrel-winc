import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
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
  async steer(text) { this.calls.push(["steer", text]); }
  async followUp(text) { this.calls.push(["follow_up", text]); }
  async request(input) { this.calls.push([input.type]); return { data: {} }; }
  close() { this.exit({ code: 17 }); return this.closed; }
}

const target = { member_id: "dev", pane_id: 7, window_id: 1, pebrel_process_id: 123, pebrel_generation: "first" };

test("Pi uses native settlement and truncation with paused dispatch and scoped injection", async () => {
  const client = new FakePi();
  const agent = new PiAgentSession({ target, client });
  await agent.send_turn("scheduled", agent.contextId);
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
  assert.deepEqual(client.calls, [["prompt", "scheduled"], ["steer", "intervene"], ["follow_up", "follow"], ["prompt", "after resume"]]);
  const turn = agent.snapshot().events.find((event) => event.kind === "turn_end");
  assert.equal(turn.stop_reason, "length");
  assert.equal(turn.truncated, true);
  await agent.close();
  assert.equal(agent.snapshot().exit.code, 17);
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
  const deltas = session.events.filter((event) => event.kind === "text_delta");
  assert.match(deltas.map((event) => event.text).join(""), /PHASE2_PI_OK/);
  assert.equal(session.events.find((event) => event.kind === "turn_end").stop_reason, "stop");
  await reconnect.command("pause", { member, id });
  assert.equal((await reconnect.command("inject", { member, id, text: "Reply only with PHASE2_PI_INJECT." })).session.queued, 1);
  assert.equal((await reconnect.command("resume", { member, id })).session.paused, false);
  await reconnect.command("close", { member, id });
  const exited = await reconnect.command("snapshot", { member });
  assert.equal(exited.session.pane.task_state, "exited");
  console.log(JSON.stringify({ pid, deltas: deltas.length, stop_reason: "stop", exit: exited.session.exit }));
});
