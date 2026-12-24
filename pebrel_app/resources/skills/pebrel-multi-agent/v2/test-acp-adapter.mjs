import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { finished, PassThrough, Writable } from "node:stream";
import { test } from "node:test";
import { setImmediate, setTimeout as delay } from "node:timers/promises";

import { AcpClient, normalizeMcpEnv, normalizeMcpServers } from "./acp-client.mjs";
import { AcpAgentSession, AcpProviderAdapter, acpToolCallToEvalRequest } from "./acp-agent-session.mjs";
import { PiAgentSession, PiProviderAdapter } from "./pi-agent-session.mjs";
import { assertProviderAdapter } from "./provider-adapter.mjs";
import { AgentRuntimeHostClient, startAgentRuntimeHost } from "./agent-runtime-host.mjs";
import { launchMemberAgent } from "./member-agent-runtime.mjs";
import { switchTarget } from "./member-quota-signals.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";
import { getAcpConfig, getTuiCommand, hasAcp, loadCatalog, validateCatalog } from "../scripts/cli-catalog.mjs";

const orchFixture = useOrchTestFixture();

// Real wire fixtures captured verbatim from local `agy acp --stdio` (Antigravity ACP Server 1.5.30).
const REAL_INIT_RESULT = {
  protocolVersion: 1,
  agentCapabilities: {
    loadSession: true,
    promptCapabilities: { image: true, audio: true, embeddedContext: true },
    sessionCapabilities: { resume: {}, close: {}, load: {}, list: {}, additionalDirectories: {}, fork: {} },
    mcpCapabilities: { http: true },
  },
  agentInfo: { name: "Antigravity ACP Server", version: "1.5.30" },
};

const REAL_SESSION_NEW_RESULT = (sessionId = "c1ac04f1-a124-4558-8cc7-fa7ce79c2240") => ({
  sessionId,
  models: {
    availableModels: [
      { modelId: "gemini-4-neon-high", name: "Gemini 4 Neon (High)" },
      { modelId: "gemini-4-hydrogen-high", name: "Gemini 4 Hydrogen (High)" },
    ],
    currentModelId: "gemini-4-neon-high",
  },
  modes: {
    currentModeId: "default",
    availableModes: [
      { id: "default", name: "Default" },
      { id: "accept-edits", name: "Accept edits" },
      { id: "plan", name: "Plan" },
    ],
  },
  configOptions: [
    {
      id: "model",
      category: "model",
      type: "select",
      currentValue: "gemini-4-neon",
      options: [
        { value: "gemini-4-neon", name: "Gemini 4 Neon" },
        { value: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen" },
      ],
    },
    {
      id: "thought_level",
      category: "thought_level",
      type: "select",
      currentValue: "high",
      options: [
        { value: "low", name: "Low" },
        { value: "medium", name: "Medium" },
        { value: "high", name: "High" },
      ],
    },
  ],
});

const REAL_PERMISSION_TOOLCALL_EXEC = {
  sessionUpdate: "tool_call",
  toolCallId: "call_17443543215420955007",
  name: "run_command",
  args: { CommandLine: "git status", WaitMsBeforeAsync: 5000, toolSummary: "Check git status" },
  status: "pending",
  kind: "execute",
  title: "git status",
  rawInput: { CommandLine: "git status", WaitMsBeforeAsync: 5000, toolSummary: "Check git status" },
};

const REAL_PERMISSION_TOOLCALL_REDLINE = {
  sessionUpdate: "tool_call",
  toolCallId: "call_redline_push",
  name: "run_command",
  args: { CommandLine: "git push --force origin main" },
  status: "pending",
  kind: "execute",
  title: "git push --force origin main",
  rawInput: { CommandLine: "git push --force origin main" },
};

const REAL_PERMISSION_TOOLCALL_MCP = {
  sessionUpdate: "tool_call",
  toolCallId: "call_4572236863852489968",
  name: "call_mcp_tool",
  args: { Arguments: {}, ServerName: "pebrel-orch", ToolName: "team_inbox" },
  status: "pending",
  kind: "execute",
  title: "MCP Tool team_inbox",
  rawInput: { Arguments: {}, ServerName: "pebrel-orch", ToolName: "team_inbox" },
};

const REAL_PERMISSION_OPTIONS = [
  { optionId: "allow", name: "Allow", kind: "allow_once" },
  { optionId: "deny", name: "Deny", kind: "reject_once" },
];

class FakeAcpChild extends EventEmitter {
  pid = 4242;
  records = [];
  stdout = new PassThrough();
  stderr = new PassThrough();
  kills = [];
  onWrite;
  autoHandshake = true;
  sessionCounter = 0;

  stdin = new Writable({
    highWaterMark: 1,
    write: (chunk, _encoding, done) => {
      const text = chunk.toString();
      assert.ok(text.endsWith("\n"));
      const msg = JSON.parse(text);
      this.records.push(msg);
      if (this.onWrite) {
        this.onWrite(done, msg);
      } else {
        done();
      }
      if (this.autoHandshake && msg.id !== undefined && typeof msg.method === "string") {
        queueMicrotask(() => this.#autoReply(msg));
      }
    },
  });

  #autoReply(msg) {
    if (msg.method === "initialize") {
      this.sendResult(msg.id, REAL_INIT_RESULT);
    } else if (msg.method === "session/new") {
      const sid = `acp-sess-${++this.sessionCounter}`;
      this.sendResult(msg.id, REAL_SESSION_NEW_RESULT(sid));
    } else if (
      msg.method === "session/set_mode" ||
      msg.method === "session/set_model" ||
      msg.method === "session/close"
    ) {
      this.sendResult(msg.id, {});
    } else if (msg.method === "session/set_config_option") {
      this.sendResult(msg.id, { configOptions: REAL_SESSION_NEW_RESULT().configOptions });
    }
  }

  sendRaw(record, eol = "\n") {
    this.stdout.write(JSON.stringify(record) + eol);
  }

  sendResult(id, result = {}) {
    this.sendRaw({ jsonrpc: "2.0", id, result });
  }

  sendError(id, code, message) {
    this.sendRaw({ jsonrpc: "2.0", id, error: { code, message } });
  }

  sendNotification(method, params) {
    this.sendRaw({ jsonrpc: "2.0", method, params });
  }

  sendServerRequest(id, method, params) {
    this.sendRaw({ jsonrpc: "2.0", id, method, params });
  }

  finish(code = 0, signal = null, beforeClose) {
    const streams = [this.stdout, this.stderr];
    let remaining = streams.length;
    for (const stream of streams) {
      const cleanup = finished(stream, () => {
        cleanup();
        if (--remaining === 0) this.emit("close", code, signal);
      });
    }
    this.emit("exit", code, signal);
    beforeClose?.();
    for (const stream of streams) stream.end();
    this.stdin.destroy();
  }

  kill(signal) {
    this.kills.push(signal);
    this.finish(null, signal);
  }
}

const target = { member_id: "dev-opus", pane_id: 12, window_id: 1, pebrel_process_id: 900, pebrel_generation: "gen-1" };

test("cli-catalog declares 12 verified agy tools and acp capabilities for supported CLIs", () => {
  const res = validateCatalog();
  assert.equal(res.ok, true, JSON.stringify(res));
  const catalog = loadCatalog();
  assert.equal(catalog.clis.agy.worker_guardrails.allowed_tools.length, 12);
  assert.ok(!catalog.clis.agy.worker_guardrails.allowed_tools.includes("view_file"));
  assert.deepEqual(getAcpConfig("agy")?.args, ["acp", "--stdio"]);
  assert.deepEqual(getAcpConfig("opencode")?.args, ["acp"]);
  assert.deepEqual(getAcpConfig("gemini")?.args, ["--acp"]);
  assert.deepEqual(getAcpConfig("qodercli")?.args, ["--acp"]);
  assert.equal(hasAcp("qodercli"), true);
});

test("AcpClient handles split UTF-8, CRLF, mcpServers env normalization, server requests, and protocol errors", async (t) => {
  const child = new FakeAcpChild();
  child.autoHandshake = false;
  const requests = [];
  const notifications = [];
  const client = new AcpClient({
    child,
    onRequest: async (req) => {
      requests.push(req);
      await client.respond(req.id, { outcome: { outcome: "selected", optionId: "allow" } });
    },
  });
  client.subscribe((n) => notifications.push(n));
  t.after(async () => {
    child.stdin.once("finish", () => child.finish(0));
    await client.close();
  });

  assert.deepEqual(normalizeMcpEnv({ ORCH_BUS_DIR: "/bus", ORCH_MEMBER_ID: "dev-opus" }), [
    { name: "ORCH_BUS_DIR", value: "/bus" },
    { name: "ORCH_MEMBER_ID", value: "dev-opus" },
  ]);
  const [normSrv] = normalizeMcpServers([
    { name: "pebrel-orch", command: "node", args: ["orch-mcp.mjs"], env: { ORCH_MEMBER_ID: "dev-opus" } },
  ]);
  assert.deepEqual(normSrv.env, [{ name: "ORCH_MEMBER_ID", value: "dev-opus" }]);

  const initP = client.initialize();
  await setImmediate();
  assert.equal(child.records[0].method, "initialize");
  child.sendResult(child.records[0].id, REAL_INIT_RESULT);
  assert.equal((await initP).agentInfo.name, "Antigravity ACP Server");

  const sessP = client.newSession({
    cwd: "/work",
    mcpServers: [{ name: "pebrel-orch", command: "node", args: ["orch-mcp.mjs"], env: { ORCH_BUS_DIR: "/bus", ORCH_MEMBER_ID: "dev", ORCH_MEMBER_SESSION_KEY: "k1" } }],
  });
  await setImmediate();
  assert.deepEqual(child.records[1].params.mcpServers[0].env, [
    { name: "ORCH_BUS_DIR", value: "/bus" },
    { name: "ORCH_MEMBER_ID", value: "dev" },
    { name: "ORCH_MEMBER_SESSION_KEY", value: "k1" },
  ]);
  child.sendResult(child.records[1].id, REAL_SESSION_NEW_RESULT("sess-utf8"));
  assert.equal((await sessP).sessionId, "sess-utf8");

  // Split UTF-8 + CRLF notification.
  const update = {
    jsonrpc: "2.0",
    method: "session/update",
    params: { sessionId: "sess-utf8", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "你好😀" } } },
  };
  const bytes = Buffer.from(JSON.stringify(update) + "\r\n");
  const split = bytes.indexOf(Buffer.from("😀")) + 1;
  child.stdout.write(bytes.subarray(0, split));
  assert.equal(notifications.length, 0);
  child.stdout.write(bytes.subarray(split));
  await setImmediate();
  assert.equal(notifications.length, 1);
  assert.equal(notifications[0].params.update.content.text, "你好😀");

  // Server-to-client request with string ID (matches agy wire behavior).
  child.sendServerRequest("2", "session/request_permission", {
    sessionId: "sess-utf8",
    toolCall: REAL_PERMISSION_TOOLCALL_EXEC,
    options: REAL_PERMISSION_OPTIONS,
  });
  await delay(10);
  assert.equal(requests.length, 1);
  assert.equal(child.records.at(-1).id, "2");
  assert.deepEqual(child.records.at(-1).result, { outcome: { outcome: "selected", optionId: "allow" } });
});

test("AcpClient rejects malformed JSON and truncated frames as ACP_PROTOCOL", async () => {
  const child = new FakeAcpChild();
  const client = new AcpClient({ child, maxFrameBytes: 256 });
  const req = assert.rejects(client.initialize(), { code: "ACP_PROTOCOL" });
  await setImmediate();
  child.stdout.write("not-json\n");
  await req;
  const exit = await client.closed;
  assert.equal(exit.error.code, "ACP_PROTOCOL");
  assert.deepEqual(child.kills, ["SIGKILL"]);
});

test("ProviderAdapter contract, streaming normalization, permissions, cancel and session reset work for ACP and Pi", async () => {
  const acpChild = new FakeAcpChild();
  const acpAdapter = new AcpProviderAdapter({
    kind: "agy",
    client: new AcpClient({ child: acpChild }),
    cwd: "/work",
    model: "gemini-4-hydrogen-high",
    mode: "accept-edits",
    effort: "medium",
  });
  assertProviderAdapter(acpAdapter);
  const piAdapter = new PiProviderAdapter({
    client: {
      pid: 99,
      closed: new Promise(() => {}),
      subscribe() {},
      request: async () => ({ data: {} }),
      close() {},
    },
  });
  assertProviderAdapter(piAdapter);

  const session = new AcpAgentSession({ target, adapter: acpAdapter });
  await session.ready();
  assert.equal(session.contextId, "acp-sess-1");
  assert.equal(session.pane.agent.kind, "agy");
  assert.equal(session.pane.agent.session_id, "acp-sess-1");

  // Verify initial mode, model, and effort were applied from session/new response.
  assert.deepEqual(
    acpChild.records.map((r) => r.method),
    ["initialize", "session/new", "session/set_mode", "session/set_model", "session/set_config_option"],
  );
  assert.equal(acpChild.records[2].params.modeId, "accept-edits");
  assert.equal(acpChild.records[3].params.modelId, "gemini-4-hydrogen-high");
  assert.deepEqual(acpChild.records[4].params, { sessionId: "acp-sess-1", configId: "thought_level", value: "medium" });

  // Start a turn -> should return immediately with task_state = running.
  await session.send_turn("run tests", session.contextId);
  assert.equal(session.pane.task_state, "running");

  // Thought / usage / available_commands must NOT leak raw JSON or text_delta.
  acpChild.sendNotification("session/update", {
    sessionId: "acp-sess-1",
    update: { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "internal thought" } },
  });
  for (const used of [90, 110, 100]) {
    acpChild.sendNotification("session/update", {
      sessionId: "acp-sess-1",
      update: { sessionUpdate: "usage_update", used, size: 1000 },
    });
  }

  // Real tool_call + duplicate tool_call_update + permission request + completed + message chunks.
  acpChild.sendNotification("session/update", {
    sessionId: "acp-sess-1",
    update: { ...REAL_PERMISSION_TOOLCALL_EXEC, status: "in_progress" },
  });
  acpChild.sendServerRequest("2", "session/request_permission", {
    sessionId: "acp-sess-1",
    toolCall: REAL_PERMISSION_TOOLCALL_EXEC,
    options: REAL_PERMISSION_OPTIONS,
  });
  await delay(10);
  assert.equal(session.pane.context_limit_tokens, 1000);
  assert.equal(session.pane.last_input_tokens, 100);
  assert.equal(session.pane.rpc_waiting_input, true);
  assert.equal(session.snapshot().pending_permissions.length, 1);
  await assert.rejects(session.send_turn("blocked", session.contextId), { code: "agent_paused" });

  await session.control("permission", { permission_id: "2", decision: "allow" });
  assert.equal(session.pane.rpc_waiting_input, undefined);
  assert.deepEqual(acpChild.records.at(-1).result, { outcome: { outcome: "selected", optionId: "allow" } });

  acpChild.sendNotification("session/update", {
    sessionId: "acp-sess-1",
    update: { ...REAL_PERMISSION_TOOLCALL_EXEC, sessionUpdate: "tool_call_update", status: "completed" },
  });
  acpChild.sendNotification("session/update", {
    sessionId: "acp-sess-1",
    update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Hello " } },
  });
  acpChild.sendNotification("session/update", {
    sessionId: "acp-sess-1",
    update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "ACP" } },
  });

  // Pause & queue injection while running, then finish turn and drain held queue.
  await session.control("pause");
  await session.control("inject", { text: "follow-up turn" });
  assert.equal(session.snapshot().queued, 1);

  const promptReq = acpChild.records.find((r) => r.method === "session/prompt");
  acpChild.sendResult(promptReq.id, { stopReason: "end_turn", usage: { inputTokens: 300 } });
  await delay(10);
  assert.equal(session.pane.turn_usage.input_tokens, 300);
  assert.equal(session.pane.turn_usage.context_tokens, 100);
  assert.equal(session.pane.last_input_tokens, 100);

  const events = session.snapshot().events;
  assert.equal(events.filter((e) => e.type === "tool_call" && e.data.phase === "start").length, 1);
  assert.equal(events.filter((e) => e.type === "tool_call" && e.data.phase === "end").length, 1);
  assert.equal(events.filter((e) => e.type === "text_delta").map((e) => e.data.text).join(""), "Hello ACP");
  assert.equal(events.some((e) => e.type === "turn" && e.data.phase === "end" && e.data.truncated === false), true);
  assert.equal(session.pane.task_state, "finished");

  // Resume drains queued prompt.
  await session.control("resume");
  await delay(10);
  const secondPrompt = acpChild.records.filter((r) => r.method === "session/prompt")[1];
  assert.equal(secondPrompt.params.prompt[0].text, "follow-up turn");

  // Cancel sends session/cancel notification.
  await session.control("cancel");
  assert.equal(acpChild.records.at(-1).method, "session/cancel");
  acpChild.sendResult(secondPrompt.id, { stopReason: "cancelled" });
  await delay(10);
  assert.equal(session.snapshot().events.at(-1).data.aborted, true);

  // New session reset closes old session and opens acp-sess-2.
  await session.control("new_session");
  assert.equal(session.contextId, "acp-sess-2");
  assert.equal(session.pane.task_state, "idle");

  // Quota error in session/prompt sets provider_quota.
  await session.send_turn("trigger quota", session.contextId);
  await delay(10);
  const thirdPrompt = acpChild.records.filter((r) => r.method === "session/prompt")[2];
  acpChild.sendError(thirdPrompt.id, 429, "HTTP 429 Too Many Requests; retry after 10 seconds");
  await delay(10);
  assert.equal(session.pane.provider_quota?.context, "acp-sess-2");

  acpChild.stdin.once("finish", () => acpChild.finish(0));
  await session.close();
  assert.equal(session.pane.task_state, "exited");
});

test("AgentRuntimeHost runs ACP and Pi sessions, supports client reattachment and mcpServers injection", async (t) => {
  const dir = await fs.promises.mkdtemp(path.join(os.tmpdir(), "orch-acp-host-"));
  const bus = path.join(dir, ".agent-bus");
  await fs.promises.mkdir(path.join(bus, "v2"), { recursive: true });
  await fs.promises.writeFile(path.join(bus, "v2", "daemon.json"), JSON.stringify({ url: "http://127.0.0.1:1", token: "tok" }));

  const spawnedOpts = [];
  const children = [];
  const host = await startAgentRuntimeHost({
    dir,
    createSession: (options) => {
      spawnedOpts.push(options);
      if (options.kind === "pi") {
        const { promise, resolve } = Promise.withResolvers();
        return new PiAgentSession({
          ...options,
          client: {
            pid: 101,
            closed: promise,
            subscribe() {},
            request: async () => ({ data: {} }),
            close() {
              resolve({ code: 0 });
              return promise;
            },
          },
        });
      }
      const child = new FakeAcpChild();
      children.push(child);
      return new AcpAgentSession({ ...options, client: new AcpClient({ child }) });
    },
  });
  t.after(async () => {
    for (const c of children) {
      c.stdin.once("finish", () => c.finish(0));
    }
    await host.stop();
    await fs.promises.rm(dir, { recursive: true, force: true });
  });

  const client = new AgentRuntimeHostClient(dir, bus);
  client.meta = host.meta;
  const started = await client.command("start", {
    member: { id: "dev-opus", cli: "agy", model: "gemini-4-hydrogen-high", mode: "auto", effort: "high", session_key: "sk-1" },
    cwd: dir,
    target,
  });
  assert.equal(started.ok, true, JSON.stringify(started));
  assert.equal(started.session.pane.agent.kind, "agy");
  assert.equal(spawnedOpts[0].mode, process.platform === "win32" ? "accept-edits" : "auto");
  assert.equal(spawnedOpts[0].mcpServers[0].name, "pebrel-orch");
  assert.deepEqual(spawnedOpts[0].mcpServers[0].env, {
    ORCH_BUS_DIR: bus,
    ORCH_MEMBER_ID: "dev-opus",
    ORCH_MEMBER_SESSION_KEY: "sk-1",
  });

  // Reattach from a second client instance and send turn + permission.
  const reattached = new AgentRuntimeHostClient(dir, bus);
  reattached.meta = host.meta;
  const snap = await reattached.command("snapshot", { member: { id: "dev-opus" } });
  assert.equal(snap.session.id, started.session.id);

  const turn = await reattached.command("send_turn", {
    member: { id: "dev-opus" },
    id: started.session.id,
    text: "hello",
    context: started.session.pane.agent.session_id,
  });
  assert.equal(turn.session.pane.task_state, "running");

  children[0].sendServerRequest("perm-7", "session/request_permission", {
    sessionId: started.session.pane.agent.session_id,
    toolCall: REAL_PERMISSION_TOOLCALL_MCP,
    options: REAL_PERMISSION_OPTIONS,
  });
  await delay(10);
  const permReply = await reattached.command("permission", {
    member: { id: "dev-opus" },
    id: started.session.id,
    permission_id: "perm-7",
    decision: "deny",
  });
  assert.equal(permReply.ok, true, JSON.stringify(permReply));
  assert.deepEqual(children[0].records.at(-1).result, { outcome: { outcome: "selected", optionId: "deny" } });

  const finished = reattached.command('wait_turn_finished', { since: 0 });
  children[0].sendResult(children[0].records.find(r => r.method === 'session/prompt').id, { stopReason: 'end_turn' });
  assert.equal((await finished).revision, 1);

  // Also verify Pi works on the same host.
  const piStart = await client.command("start", {
    member: { id: "pi-worker", cli: "pi" },
    cwd: dir,
    target: { ...target, member_id: "pi-worker", pane_id: 13 },
  });
  assert.equal(piStart.ok, true);
  assert.equal(piStart.session.pane.agent.kind, "pi");
});

for (const actor of ['dev-opus', 'lead', 'chair']) test(`headless ${actor} follows auto-safe, manual, auto-all and redlines`, async (t) => {
  const root = await fs.promises.mkdtemp(path.join(os.tmpdir(), "orch-acp-daemon-"));
  const bus = path.join(root, ".agent-bus");
  const hostDir = path.join(root, "host");
  await fs.promises.mkdir(bus, { recursive: true });
  await fs.promises.mkdir(hostDir, { recursive: true });
  await fs.promises.writeFile(
    path.join(bus, "policy.json"),
    JSON.stringify({
      schema_version: 1,
      approval_mode: "auto-safe",
      approval: { unattended_mode: true },
    }),
  );
  await fs.promises.writeFile(
    path.join(bus, "team.json"),
    JSON.stringify({
      team: "acp-perm-test",
      approval_mode: "auto-safe",
      approval_policy: { unattended: true },
      members: [
        { id: 'chair', role: 'chair', cli: 'agy', is_coordinator: true },
        { id: "lead", role: "CEO", cli: "agy", is_coordinator: true },
        { id: "dev-opus", role: "dev", cli: "agy", model: "gemini-4-hydrogen-high" },
      ],
    }),
  );

  const acpChildren = [];
  const host = await startAgentRuntimeHost({
    dir: hostDir,
    createSession: (options) => {
      const child = new FakeAcpChild();
      acpChildren.push(child);
      return new AcpAgentSession({ ...options, client: new AcpClient({ child }) });
    },
  });
  await fs.promises.writeFile(path.join(hostDir, "host.json"), JSON.stringify(host.meta));

  let daemon;
  const server = http.createServer((req, res) => daemon.handleRequest(req, res));
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const mount = { id: "acp-perm-test", url: `http://127.0.0.1:${server.address().port}`, runtimeHostDir: hostDir };
  const panes = new Map([[12, { pane_id: 12, window_id: 1, state_change_seq: 1, task_state: "idle" }]]);
  const instance = { instance_generation: "gen-1", process_id: 900 };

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
    for (const c of acpChildren) c.stdin.once("finish", () => c.finish(0));
    await host?.stop();
    await new Promise((resolve) => server.close(resolve));
    await fs.promises.rm(root, { recursive: true, force: true });
  });

  const headers = { Authorization: `Bearer ${daemon.meta.token}`, 'Content-Type': 'application/json' };
  const bound = await fetch(`${daemon.meta.url}/members`, { method: 'POST', headers,
    body: JSON.stringify({ id: actor, role: actor === 'lead' ? 'CEO' : 'dev', cli: 'agy', is_coordinator: actor !== 'dev-opus',
      worktree: root, pane_id: null, window_id: null, adapter_host: true }) });
  const { member: dev } = await bound.json();
  assert.equal(dev.pane_id, null);
  assert.equal(dev.state, 'idle');
  const stream = async (since = 0, limit = 50, tail = false) => (await fetch(
    `${daemon.meta.url}/members/${actor}/stream?since_seq=${since}&limit=${limit}${tail ? '&tail=1' : ''}`, { headers })).json();
  const started = (await daemon.rpcSessions.command(actor, 'snapshot')).session;
  assert.ok(started);

  if (actor === 'lead') {
    daemon.store.sendMessage({ from_id: 'human', to_id: 'all', body: '请回复' });
    await daemon.reconcile();
    const request = acpChildren[0].records.find(r => r.method === 'session/prompt');
    assert.ok(request);
    const busy = await fetch(`${daemon.meta.url}/members/lead/reset-session`, { method: 'POST', headers });
    assert.equal(busy.status, 409);
    assert.equal((await busy.json()).error, 'member_busy');
    for (let i = 0; i < 240; i++) {
      acpChildren[0].sendNotification('session/update', { sessionId: started.pane.agent.session_id,
        update: { sessionUpdate: 'agent_thought_chunk', content: { type: 'text', text: String(i) } } });
    }
    await delay(20);
    const tail = await stream(0, 500, true);
    assert.ok(tail.seq >= 240);
    assert.deepEqual(tail.events.map(e => e.seq), Array.from({ length: 200 }, (_, i) => tail.seq - 199 + i));
    assert.deepEqual((await stream(0, 2, true)).events, tail.events.slice(-2));
    assert.deepEqual((await stream(tail.seq)).events, []);
    for (const [sessionUpdate, text] of [['agent_thought_chunk', 'private'], ['agent_message_chunk', '原群'], ['agent_message_chunk', '回复']]) {
      acpChildren[0].sendNotification('session/update', { sessionId: started.pane.agent.session_id,
        update: { sessionUpdate, content: { type: 'text', text } } });
    }
    acpChildren[0].sendResult(request.id, { stopReason: 'end_turn', usage: { inputTokens: 41 } });
    await delay(20);
    await daemon.reconcile();
    const delta = await stream(tail.seq, 2);
    assert.deepEqual(delta.events.map(e => e.seq), [tail.seq + 1, tail.seq + 2]);
    assert.equal(delta.events[0].data.text, 'private');
    assert.equal((await stream(delta.events.at(-1).seq)).events[0].data.text, '回复');
    assert.equal((await stream()).last_input_tokens, 41);
    assert.deepEqual(daemon.store.listInbox('human').map(m => m.body), ['原群回复']);
  }

  if (actor === 'dev-opus') {
    daemon.store.enqueueJob({ id: 'null-pane', run_id: 'run', title: 'headless', role: 'dev' });
    await daemon.reconcile();
    assert.equal(daemon.store.getJob('null-pane').assigned_to, actor);
    const request = acpChildren[0].records.find(r => r.method === 'session/prompt');
    assert.ok(request);
    for (const sessionUpdate of ['agent_message_chunk', 'agent_thought_chunk']) {
      acpChildren[0].sendNotification('session/update', { sessionId: started.pane.agent.session_id,
        update: { sessionUpdate, content: { type: 'text', text: 'in memory' } } });
    }
    acpChildren[0].sendResult(request.id, { stopReason: 'end_turn', usage: {
      inputTokens: 31, outputTokens: 12, cachedReadTokens: 4, cachedWriteTokens: 0 } });
    await delay(20);
    await daemon.reconcile();
    const { session } = await (await fetch(`${daemon.meta.url}/agent-sessions/${actor}?since=0`, { headers })).json();
    assert.ok(session.events.some(e => e.type === 'thinking_delta'));
    assert.ok(session.events.some(e => e.type === 'text_delta'));
    const page = await stream(0, 2);
    assert.equal(page.member_id, actor);
    assert.equal(page.events.length, 2);
    assert.ok(page.events.every(e => e.member_id === actor && e.ts > 0 && e.type && e.data));
    const next = await stream(page.events.at(-1).seq);
    assert.deepEqual([...page.events, ...next.events], session.events);
    assert.deepEqual((await stream(next.seq)).events, []);
    assert.equal(session.pane.last_input_tokens, 35);
    assert.equal(session.events.at(-1).data.usage.input_tokens, 31);
    const turn = daemon.store.db.prepare('SELECT * FROM turns WHERE member_id = ? ORDER BY turn_epoch LIMIT 1').get(actor);
    assert.equal(turn.pane_id, null);
    assert.deepEqual([turn.input_tokens, turn.output_tokens, turn.cache_read_tokens, turn.cache_write_tokens], [31, 12, 4, 0]);
    assert.ok(!JSON.stringify(turn).includes('in memory'));
  }

  const waitReply = async (permId) => {
    for (let i = 0; i < 40; i++) {
      const hit = acpChildren[0].records.find((r) => r.id === permId);
      if (hit) return hit;
      await delay(15);
    }
    return acpChildren[0].records.find((r) => r.id === permId);
  };

  // 1) Safe command -> auto-safe 0ms allow.
  acpChildren[0].sendServerRequest("p-allow", "session/request_permission", {
    sessionId: started.pane.agent.session_id,
    toolCall: REAL_PERMISSION_TOOLCALL_EXEC,
    options: REAL_PERMISSION_OPTIONS,
  });
  await daemon.reconcile();
  assert.deepEqual((await waitReply("p-allow"))?.result, { outcome: { outcome: "selected", optionId: "allow" } });

  // 2) Redline command (`git push --force`) -> unattended instant deny.
  acpChildren[0].sendServerRequest("p-deny", "session/request_permission", {
    sessionId: started.pane.agent.session_id,
    toolCall: REAL_PERMISSION_TOOLCALL_REDLINE,
    options: REAL_PERMISSION_OPTIONS,
  });
  await daemon.reconcile();
  assert.deepEqual((await waitReply("p-deny"))?.result, { outcome: { outcome: "selected", optionId: "deny" } });

  // 3) Manual mode -> ask creates pending approval, human decides allowed -> ACP allows!
  const modeReq = await fetch(`${daemon.meta.url}/approval/config`, {
    method: "PUT",
    headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" },
    body: JSON.stringify({ approval_mode: "manual" }),
  });
  assert.equal((await modeReq.json()).ok, true);

  acpChildren[0].sendServerRequest("p-ask", "session/request_permission", {
    sessionId: started.pane.agent.session_id,
    toolCall: REAL_PERMISSION_TOOLCALL_MCP,
    options: REAL_PERMISSION_OPTIONS,
  });
  await daemon.reconcile();
  await delay(40);
  const pending = daemon.store.listApprovals("pending");
  assert.equal(pending.length, 1);
  assert.equal(pending[0].source, "acp");
  assert.equal(pending[0].kind, "mcp");
  const permission = (await stream(0, 50, true)).events.find(e => e.type === 'permission');
  assert.equal(permission.data.approval_id, pending[0].id);
  assert.equal(permission.data.status, 'pending');

  const decideRes = await fetch(`${daemon.meta.url}/approvals/${encodeURIComponent(pending[0].id)}/decide`, {
    method: "POST",
    headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" },
    body: JSON.stringify({ status: "allowed", decided_by: "human" }),
  });
  assert.equal((await decideRes.json()).ok, true);
  assert.deepEqual((await waitReply("p-ask"))?.result, { outcome: { outcome: "selected", optionId: "allow" } });

  const resolved = (await stream(permission.seq)).events.find(e => e.type === 'permission');
  assert.equal(resolved.data.approval_id, pending[0].id);
  assert.equal(resolved.data.status, 'allowed');

  // 4) auto-all keeps hard redlines and immediately resolves ordinary structured permissions.
  const autoAllReq = await fetch(`${daemon.meta.url}/approval/config`, {
    method: "PUT",
    headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" },
    body: JSON.stringify({ approval_mode: "auto-all" }),
  });
  assert.equal((await autoAllReq.json()).ok, true);

  acpChildren[0].sendServerRequest("p-auto-all", "session/request_permission", {
    sessionId: started.pane.agent.session_id,
    toolCall: REAL_PERMISSION_TOOLCALL_REDLINE,
    options: REAL_PERMISSION_OPTIONS,
  });
  await daemon.reconcile();
  assert.deepEqual((await waitReply("p-auto-all"))?.result, { outcome: { outcome: "selected", optionId: "deny" } });
  acpChildren[0].sendServerRequest("p-auto-ordinary", "session/request_permission", {
    sessionId: started.pane.agent.session_id,
    toolCall: REAL_PERMISSION_TOOLCALL_MCP,
    options: REAL_PERMISSION_OPTIONS,
  });
  await daemon.reconcile();
  assert.deepEqual((await waitReply("p-auto-ordinary"))?.result, { outcome: { outcome: "selected", optionId: "allow" } });
  assert.equal(daemon.store.listApprovals("pending").length, 0);
  const auditRows = daemon.store.listAudit(50).filter((row) => row.actor === "acp:L2-auto-all" && row.layer === "L2-auto-all");
  assert.equal(auditRows.length, 1);
  assert.equal(auditRows[0].decision, "allowed");
  assert.equal(auditRows[0].rule, "auto-all-pass");
  assert.equal(auditRows[0].mode, "auto-all");

  // Verify pure mapping helper for file_write too.
  const writeReq = acpToolCallToEvalRequest(
    { name: "write_file", kind: "edit", rawInput: { TargetFile: path.join(root, "a.js") } },
    dev,
  );
  assert.equal(writeReq.kind, "file_write");
  assert.equal(writeReq.target_path, path.join(root, "a.js"));
});

test("switch-agent supports ACP CLIs and cleanly falls back to PTY for non-ACP CLIs", async (t) => {
  const root = await fs.promises.mkdtemp(path.join(os.tmpdir(), "orch-acp-switch-"));
  const bus = path.join(root, ".agent-bus");
  const hostDir = path.join(root, "host");
  await fs.promises.mkdir(bus, { recursive: true });
  await fs.promises.mkdir(hostDir, { recursive: true });
  const seed = {
    id: "dev-opus",
    role: "dev",
    cli: "pi",
    model: "default",
    transport: "rpc",
    fallbacks: [
      { cli: "agy", model: "gemini-4-hydrogen-high", mode: "accept-edits" },
      { cli: "opencode", model: "default" },
      { cli: "gemini", model: "default" },
      { cli: "qodercli", model: "dfmodel" },
    ],
  };

  assert.equal(switchTarget(seed, seed, { fallback_index: 0 }).cli, "agy");
  assert.equal(switchTarget(seed, seed, { fallback_index: 1 }).cli, "opencode");
  assert.equal(switchTarget(seed, seed, { fallback_index: 2 }).cli, "gemini");
  assert.equal(switchTarget(seed, seed, { fallback_index: 3 }).cli, "qodercli");

  // Launch ACP candidate via launchMemberAgent + AgentRuntimeHost, then switch to a PTY launch.
  const acpChildren = [];
  const host = await startAgentRuntimeHost({
    dir: hostDir,
    createSession: (options) => {
      const child = new FakeAcpChild();
      acpChildren.push(child);
      return new AcpAgentSession({ ...options, client: new AcpClient({ child }) });
    },
  });
  await fs.promises.writeFile(path.join(hostDir, "host.json"), JSON.stringify(host.meta));
  await fs.promises.writeFile(path.join(bus, "team.json"), JSON.stringify({ team: "switch", members: [seed] }));

  let daemon;
  const server = http.createServer((req, res) => daemon.handleRequest(req, res));
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const mount = { id: "switch-test", url: `http://127.0.0.1:${server.address().port}`, runtimeHostDir: hostDir };
  const panes = new Map();
  daemon = await orchFixture.standalone({
    projectRoot: root,
    busDir: bus,
    mount,
    pebrelListFn: () => ({ ok: true, result: { instance_generation: "g1", process_id: 1, panes: [...panes.values()] } }),
    pebrelReadViewportFn: () => "❯\n",
    pebrelSendFn: () => ({ ok: true }),
    pebrelPaneCloseFn: () => ({ ok: true }),
  });

  t.after(async () => {
    await daemon?.stop();
    for (const c of acpChildren) c.stdin.once("finish", () => c.finish(0));
    await host?.stop();
    await new Promise((resolve) => server.close(resolve));
    await fs.promises.rm(root, { recursive: true, force: true });
  });

  let nextPaneId = 20;
  const openTab = async ({ argv }) => {
    const pane_id = nextPaneId++;
    const cliKind = argv.length ? "qodercli" : null;
    panes.set(pane_id, {
      pane_id,
      window_id: 1,
      state_change_seq: 1,
      task_state: "idle",
      ...(cliKind ? { agent: { kind: cliKind, session_id: `pty-${pane_id}`, generation: 1 } } : {}),
    });
    return {
      ok: true,
      result: { action: { pane_id, window_id: 1 }, snapshot: { instance_generation: "g1", process_id: 1 } },
    };
  };

  // ACP starts without creating a terminal.
  const acpCandidate = await launchMemberAgent({
    member: { id: "dev-opus", cli: "pi", worktree: root },
    target: { cli: "agy", model: "gemini-4-hydrogen-high", mode: "accept-edits" },
    key: "k-acp",
    current: () => true,
    root,
    bus,
    group: null,
    openTab,
    scan: () => ({ ok: true, result: { instance_generation: "g1", process_id: 1, panes: [...panes.values()] } }),
    readViewport: () => "❯\n",
    close: async () => {},
    rpcSessions: daemon.rpcSessions,
    useRpc: true,
    mcpReady: () => true,
    recordCandidate: () => {},
    poll: () => delay(10),
  });
  assert.equal(acpCandidate.pane_id, null);
  assert.equal(acpCandidate.rpc_candidate, true);
  assert.equal(acpCandidate.agent.kind, "agy");

  // Explicit PTY launch (adapter host disabled) -> launches normal PTY tab without RPC session.
  const ptyCandidate = await launchMemberAgent({
    member: { id: "dev-opus", cli: "agy", worktree: root },
    target: { cli: "qodercli", model: "dfmodel" },
    key: "k-pty",
    current: () => true,
    root,
    bus,
    group: null,
    openTab,
    scan: () => ({ ok: true, result: { instance_generation: "g1", process_id: 1, panes: [...panes.values()] } }),
    readViewport: () => "❯\n",
    close: async () => {},
    rpcSessions: daemon.rpcSessions,
    useRpc: false,
    mcpReady: () => true,
    recordCandidate: () => {},
    poll: () => delay(10),
  });
  assert.equal(ptyCandidate.rpc_candidate, undefined);
  assert.equal(ptyCandidate.agent.kind, "qodercli");
});

test("live agy acp --stdio smoke via AgentRuntimeHost", { skip: !process.env.PEBREL_TEST_AGY_ACP, timeout: 90_000 }, async (t) => {
  const dir = await fs.promises.mkdtemp(path.join(os.tmpdir(), "orch-live-agy-acp-"));
  const bus = path.join(dir, ".agent-bus");
  const fixtureToken = "live-agy-token";
  const sessionKey = "b".repeat(48);
  let readyCalls = 0;

  const daemon = http.createServer((req, res) => {
    const ready =
      req.method === "POST" &&
      req.url === "/member-session/ready" &&
      req.headers.authorization === `Bearer ${fixtureToken}` &&
      req.headers["x-orch-member"] === "dev-opus" &&
      req.headers["x-orch-member-session"] === sessionKey;
    if (ready) readyCalls++;
    res.writeHead(ready ? 200 : 404, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: ready }));
  });

  let host;
  t.after(async () => {
    await host?.stop();
    await new Promise((resolve) => daemon.close(resolve));
    await fs.promises.rm(dir, { recursive: true, force: true });
  });

  await new Promise((resolve) => daemon.listen(0, "127.0.0.1", resolve));
  await fs.promises.mkdir(path.join(bus, "v2"), { recursive: true });
  await fs.promises.writeFile(
    path.join(bus, "v2", "daemon.json"),
    JSON.stringify({ url: `http://127.0.0.1:${daemon.address().port}`, token: fixtureToken }),
  );

  host = await startAgentRuntimeHost({ dir: path.join(dir, "host") });
  const client = new AgentRuntimeHostClient(dir, bus);
  client.meta = host.meta;

  const started = await client.command("start", {
    member: { id: "dev-opus", cli: "agy", model: "gemini-4-hydrogen-low", mode: "default", effort: "low", session_key: sessionKey },
    cwd: dir,
    target,
  });
  assert.equal(started.ok, true, JSON.stringify(started));
  assert.equal(started.session.pane.agent.kind, "agy");
  assert.equal(started.session.pane.task_state, "idle");
  for (let i = 0; i < 50 && !readyCalls; i++) await delay(100);
  assert.equal(readyCalls, 1, "expected agy acp mcpServers to initialize orch-mcp and hit /member-session/ready");

  const sent = await client.command("send_turn", {
    member: { id: "dev-opus" },
    id: started.session.id,
    text: "Run `echo LIVE_ACP_SMOKE_OK` with run_command, then reply with ONLY LIVE_ACP_SMOKE_OK.",
    context: started.session.pane.agent.session_id,
  });
  assert.equal(sent.ok, true, JSON.stringify(sent));

  let session;
  let approved = false;
  const deadline = Date.now() + 60_000;
  do {
    await delay(150);
    ({ session } = await client.command("snapshot", { member: { id: "dev-opus" } }));
    if (!approved && session.pending_permissions?.length) {
      const perm = session.pending_permissions[0];
      const permRes = await client.command("permission", {
        member: { id: "dev-opus" },
        id: started.session.id,
        permission_id: perm.id,
        decision: "allow",
      });
      assert.equal(permRes.ok, true, JSON.stringify(permRes));
      approved = true;
    }
  } while (session.pane.task_state === "running" && Date.now() < deadline);

  assert.equal(session.pane.task_state, "finished");
  assert.equal(approved, true, "expected agy acp to emit structured session/request_permission");
  const text = session.events.filter((e) => e.type === "text_delta").map((e) => e.data.text).join("");
  assert.match(text, /LIVE_ACP_SMOKE_OK/);
  assert.ok(session.events.some((e) => e.type === "tool_call" && e.data.phase === "start"));
  assert.ok(session.events.some((e) => e.type === "turn" && e.data.phase === "end"));

  const reset = await client.command("new_session", { member: { id: "dev-opus" }, id: started.session.id });
  assert.equal(reset.ok, true);
  assert.notEqual(reset.session.pane.agent.session_id, started.session.pane.agent.session_id);

  await client.command("close", { member: { id: "dev-opus" }, id: started.session.id });
  console.log(JSON.stringify({
    live_acp_smoke: "PASS",
    session_id: started.session.pane.agent.session_id,
    reset_session_id: reset.session.pane.agent.session_id,
    mcp_ready_calls: readyCalls,
    text_preview: text.trim().slice(0, 80),
  }));
});

test("ACP compact follows the CLI catalog command and never sends undeclared slash commands", async () => {
  const commands = list => ({ sessionUpdate: "available_commands_update", availableCommands: list });
  assert.equal(getTuiCommand("gemini", "compact"), "/compress");
  for (const [kind, expected] of [["agy", "/compact"], ["claude", "/compact"], ["codex", "/compact"], ["opencode", "/compact"]]) {
    const child = new FakeAcpChild();
    const adapter = new AcpProviderAdapter({ kind, client: new AcpClient({ child }), cwd: "/work" });
    await adapter.start();
    assert.equal(adapter.canCompact, false, kind);
    assert.throws(() => adapter.compact(), { code: "compact_unavailable" });
    assert.equal(child.records.some(r => r.method === "session/prompt"), false, kind);
    child.sendNotification("session/update", { sessionId: "acp-sess-1", update: commands([{ name: "compact" }]) });
    await delay(10);
    assert.equal(adapter.canCompact, true, kind);
    await adapter.compact();
    assert.equal(child.records.filter(r => r.method === "session/prompt").at(-1).params.prompt[0].text, expected, kind);
  }
  // gemini declares /compress: a bare "compact" offer must not match.
  const gchild = new FakeAcpChild();
  const gemini = new AcpProviderAdapter({ kind: "gemini", client: new AcpClient({ child: gchild }), cwd: "/work" });
  await gemini.start();
  gchild.sendNotification("session/update", { sessionId: "acp-sess-1", update: commands([{ name: "compact" }]) });
  await delay(10);
  assert.equal(gemini.canCompact, false);
  assert.throws(() => gemini.compact(), { code: "compact_unavailable" });
  assert.equal(gchild.records.some(r => r.method === "session/prompt"), false);
  gchild.sendNotification("session/update", { sessionId: "acp-sess-1", update: commands([{ name: "/compress" }]) });
  await delay(10);
  assert.equal(gemini.canCompact, true);
  await gemini.compact();
  assert.equal(gchild.records.filter(r => r.method === "session/prompt").at(-1).params.prompt[0].text, "/compress");
  await gemini.resetSession();
  assert.equal(gemini.canCompact, false);

  // Unconfigured CLIs try compact/compress in order; explicit null or an override wins.
  for (const [compactCommand, available, expected] of [
    [undefined, [{ name: "other" }], null],
    [undefined, [{ name: "compress" }], "/compress"],
    [undefined, [{ name: "compact" }, { name: "compress" }], "/compact"],
    [null, [{ name: "compact" }], null],
    ["/compress", [{ name: "compact" }, { name: "compress" }], "/compress"],
  ]) {
    const child = new FakeAcpChild();
    const adapter = new AcpProviderAdapter({ kind: "cursor", client: new AcpClient({ child }), cwd: "/work", compactCommand });
    await adapter.start();
    child.sendNotification("session/update", { sessionId: "acp-sess-1", update: commands(available) });
    await delay(10);
    if (expected === null) {
      assert.equal(adapter.canCompact, false);
      assert.throws(() => adapter.compact(), { code: "compact_unavailable" });
      assert.equal(child.records.some(r => r.method === "session/prompt"), false);
    } else {
      assert.equal(adapter.canCompact, true);
      await adapter.compact();
      assert.equal(child.records.filter(r => r.method === "session/prompt").at(-1).params.prompt[0].text, expected);
    }
  }
});

test("pane-less agy ACP switch-agent verifies the live candidate instead of rejecting stale_member_candidate", async (t) => {
  const root = await fs.promises.mkdtemp(path.join(os.tmpdir(), "orch-acp-headless-switch-"));
  const bus = path.join(root, ".agent-bus");
  const hostDir = path.join(root, "host");
  await fs.promises.mkdir(bus, { recursive: true });
  await fs.promises.mkdir(hostDir, { recursive: true });
  const seed = {
    id: "dev-acp",
    role: "dev",
    cli: "agy",
    model: "gemini-4-hydrogen-high",
    transport: "acp",
    fallbacks: [{ cli: "agy", model: "gemini-4-neon-high" }],
  };
  const acpChildren = [];
  const host = await startAgentRuntimeHost({
    dir: hostDir,
    createSession: (options) => {
      const child = new FakeAcpChild();
      child.onWrite = (done, msg) => {
        done();
        if (msg.method === "session/prompt") {
          queueMicrotask(() => child.sendResult(msg.id, { stopReason: "end_turn" }));
        }
      };
      acpChildren.push(child);
      return new AcpAgentSession({ ...options, client: new AcpClient({ child }) });
    },
  });
  await fs.promises.writeFile(path.join(hostDir, "host.json"), JSON.stringify(host.meta));
  await fs.promises.writeFile(path.join(bus, "team.json"), JSON.stringify({ team: "switch", members: [seed] }));

  let daemon;
  const server = http.createServer((req, res) => daemon.handleRequest(req, res));
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const mount = { id: "acp-headless-switch", url: `http://127.0.0.1:${server.address().port}`, runtimeHostDir: hostDir };
  const panes = new Map();
  const launchMemberAgentReal = (request) => launchMemberAgent({
    ...request,
    recordCandidate: (receipt) => {
      request.recordCandidate(receipt);
      if (receipt.rpc_session) {
        void fetch(`${daemon.meta.url}/member-session/ready`, {
          method: "POST",
          headers: {
            Authorization: `Bearer ${daemon.meta.token}`,
            "Content-Type": "application/json",
            "X-Orch-Member": request.member.id,
            "X-Orch-Member-Session": request.key,
          },
          body: "{}",
        }).catch(() => {});
      }
    },
  });
  daemon = await orchFixture.standalone({
    projectRoot: root,
    busDir: bus,
    mount,
    pebrelListFn: () => ({ ok: true, result: { instance_generation: "g1", process_id: 1, panes: [...panes.values()] } }),
    pebrelReadViewportFn: () => "❯\n",
    pebrelSendFn: () => ({ ok: true }),
    pebrelPaneCloseFn: () => ({ ok: true }),
    memberAgentLaunch: launchMemberAgentReal,
  });
  t.after(async () => {
    await daemon?.stop();
    for (const c of acpChildren) c.stdin.once("finish", () => c.finish(0));
    await host?.stop();
    await new Promise((resolve) => server.close(resolve));
    await fs.promises.rm(root, { recursive: true, force: true });
  });

  daemon.store.upsertMember({ ...seed, pane_id: null, window_id: null, worktree: root, state: "idle" });
  const existing = await daemon.rpcSessions.startResult({ ...seed, pane_id: null, window_id: null }, root);
  assert.ok(existing.session, "expected an existing pane-less ACP session");
  assert.equal(existing.session.pane.rpc_session, existing.session.id);
  assert.equal(existing.session.pane.pane_id, null);

  const response = await fetch(`${daemon.meta.url}/members/dev-acp/switch-agent`, {
    method: "POST",
    headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" },
    body: JSON.stringify({ fallback_index: 0 }),
  });
  const body = await response.json();
  assert.equal(response.status, 200, JSON.stringify(body));
  assert.equal(body.member.pane_id, null);
  assert.equal(body.member.cli, "agy");
  assert.equal(body.member.model, "gemini-4-neon-high");
  assert.equal(daemon.memberQuota.frozen("dev-acp"), false);
});
