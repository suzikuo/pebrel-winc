import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { launchMemberAgent, verifyMemberCandidate } from "./member-agent-runtime.mjs";
import { providerQuota, resumeTime, terminalQuota } from "./member-quota-signals.mjs";
import { MemberQuota, memberOperationError, paneIdentity } from "./member-quota.mjs";
import { PiAgentSession } from "./pi-agent-session.mjs";
import { startPiRuntimeHost } from "./pi-runtime-host.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

const ok = { ok: true };
const ready = "❯\n";
const instance = { instance_generation: "runtime-1", process_id: 100 };
const working = "Existing diagnostic evidence for the assigned job";
const providerError = "API Error: HTTP 429 Too Many Requests; retry after 2 minutes";
const member = (id, extra = {}) => ({ id, role: id, cli: "pi", model: "default", isolation: "none", ...extra });
const pane = (id, cli = "pi", extra = {}) => ({ pane_id: id, window_id: 1, state_change_seq: 1, task_state: "idle",
  agent: { kind: cli, session_id: `${cli}-${id}`, generation: 1 }, ...extra });

async function fixture(t, { rpc = false } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "pebrel-quota-"));
  const bus = path.join(root, ".agent-bus");
  fs.mkdirSync(bus);
  const roster = [member("dev", { fallbacks: [{ cli: "qodercli", model: "dfmodel" }], ...(rpc ? { transport: "rpc" } : {}) }), member("qa"),
    member("lead", { is_coordinator: true })];
  fs.writeFileSync(path.join(bus, "team.json"), JSON.stringify({ team: "test", roots: [root], members: roster }));
  const panes = new Map([[1, pane(1)], [2, pane(2)], [3, pane(3)]]);
  const screens = new Map();
  const sends = [];
  const closed = [];
  const launches = [];
  let daemon, piHost, server, mount;
  let now = Date.parse("2026-12-10T12:00:00Z");
  const f = {
    get daemon() { return daemon; }, get now() { return now; },
    root, bus, panes, screens, sends, closed, launches,
    runtimeInstance: { ...instance },
    advance: (duration) => { now += duration; },
    async restart() { await daemon.stop(); await start(); },
    async request(route, input, headers = {}) {
      const response = await fetch(`${daemon.meta.url}${route}`, { method: input == null ? "GET" : "POST",
        body: input == null ? undefined : JSON.stringify(input),
        headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json", ...headers } });
      return { status: response.status, body: await response.json() };
    },
    async launch({ member, target, key, mcpReady, recordCandidate, rpcSessions, useRpc }) {
      const spec = target ?? member;
      const id = 21 + launches.length;
      let fresh = { ...pane(id, spec.cli), member_id: member.id, pebrel_generation: instance.instance_generation,
        pebrel_process_id: instance.process_id, configuration: { cli: spec.cli, model: spec.model } };
      launches.push({ member, target, key });
      if (useRpc && spec.cli === "pi") {
        panes.set(id, { ...pane(id), agent: null });
        const session = await rpcSessions.startCandidate({ ...fresh, id: member.id, model: spec.model }, root, key);
        fresh = { ...fresh, ...session.pane, rpc_session: session.id, rpc_candidate: true };
      } else {
        panes.set(id, fresh);
      }
      recordCandidate(fresh);
      const registered = await f.request("/member-session/ready", {}, { "X-Orch-Member": member.id, "X-Orch-Member-Session": key });
      assert.equal(registered.status, 200);
      assert.ok(mcpReady());
      return fresh;
    },
    async finish(id, screen, state = "finished") {
      const item = panes.get(id);
      screens.set(id, screen);
      item.task_state = state;
      item.state_change_seq += 2;
      await daemon.reconcile();
    },
    job(id = "job-1", role = "dev") {
      daemon.store.createRun({ id: `run-${id}`, title: "Quota test" });
      return daemon.store.enqueueJob({ id, title: `Work ${id}`, run_id: `run-${id}`, role, brief_path: `brief-${id}.md` });
    },
  };
  const start = async () => {
    daemon = await orchFixture.standalone({ projectRoot: root, busDir: bus,
      leaseTtlMs: 10_000, nowFn: () => now, jitterFn: () => 0, keepaliveEnabled: true, mount,
      pebrelListFn: () => ({ ok: true, result: { ...f.runtimeInstance, panes: [...panes.values()] } }),
      pebrelReadViewportFn: (p) => screens.get(p.pane_id) ?? ready,
      pebrelPaneCloseFn: (args) => { const id = Number(args[2]); closed.push(id); panes.delete(id); return ok; },
      pebrelSendFn: (id, _window, text) => { sends.push({ id, text }); return f.onSend?.(id, text) ?? ok; },
      memberAgentLaunch: (request) => f.launch(request),
    });
  };
  t.after(async () => {
    await daemon?.stop();
    await piHost?.stop();
    if (server) await new Promise((resolve) => server.close(resolve));
    fs.rmSync(root, { recursive: true, force: true });
  });
  if (rpc) {
    const dir = path.join(root, "pi-host");
    fs.mkdirSync(dir);
    piHost = await startPiRuntimeHost({ dir, createSession: (options) => {
      const { promise, resolve } = Promise.withResolvers();
      const close = () => { resolve({ code: 1 }); return promise; };
      return new PiAgentSession({ ...options, client: {
        closed: promise, close, subscribe() {}, request: async () => ({ data: {} }),
        async prompt(text) {
          f.onRpcHandoff?.(text, close);
          return { data: { disposition: "started" } };
        },
      } });
    } });
    fs.writeFileSync(path.join(dir, "host.json"), JSON.stringify(piHost.meta));
    server = http.createServer((req, res) => daemon.handleRequest(req, res));
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    mount = { id: "quota-fixture", url: `http://127.0.0.1:${server.address().port}`, runtimeHostDir: dir };
  }
  await start();
  for (let i = 0; i < roster.length; i++) daemon.store.upsertMember({ ...roster[i], pane_id: i + 1, window_id: 1,
    worktree: i === 0 ? root : null });
  return f;
}


test("provider diagnostics interpret retry headers and bound the jitter and backoff", () => {
  const now = Date.parse("2026-12-10T12:00:00Z");
  assert.equal(resumeTime(providerQuota({ status: 429, headers: { "retry-after": "20" } }), 1, now, () => 1), now + 22_000);
  assert.equal(resumeTime(providerQuota({ code: "insufficient_quota", reset_at: (now + 50_000) / 1_000 }), 1, now, () => 0), now + 50_000);
  assert.equal(resumeTime(terminalQuota(providerError), 1, now, () => 0), now + 120_000);
  assert.equal(resumeTime(null, 2, now, () => 0), now + 60_000);
  assert.equal(resumeTime({ retryAfter: "garbled" }, 99, now, () => 0), now + 3_600_000);
  assert.equal(terminalQuota(`How to use HTTP 429 or say rate limit, quota or usage limit in a message\n${ready}`), null);
  assert.equal(terminalQuota(`\`\`\`text\n${providerError}\n\`\`\``), null);
});

test("a fresh PTY failure freezes lease and obligations across restart, with other members dispatching", async (t) => {
  const f = await fixture(t);
  const job = f.job();
  await f.daemon.reconcile();
  const prev = f.daemon.store.getJob(job.id);
  assert.equal(prev.state, "assigned");
  await f.request("/messages", { kind: "ask", from_id: "lead", to_id: "dev", thread_id: `run:${job.run_id}`, body: "Resume this thread" });
  await f.finish(1, `${providerError}\n${ready}`, "failed");
  const status = (await f.request("/snapshot")).body.members.find((item) => item.id === "dev");
  assert.equal(status.state, "quota_paused");
  assert.equal(status.resume_at, new Date(f.now + 120_000).toISOString());
  const pending = f.daemon.store.db.prepare("SELECT * FROM obligations WHERE member_id='dev'").get();
  assert.equal(pending.failed_turns, 0);
  assert.equal(pending.turn_epoch, null);
  f.advance(50_000);
  f.job("job-qa", "qa");
  await f.restart();
  await f.daemon.reconcile();
  assert.equal(f.daemon.store.getJob(job.id).assigned_at, prev.assigned_at);
  assert.equal(f.daemon.store.getJob("job-qa").assigned_to, "qa");
  assert.equal(f.sends.filter((sent) => sent.id === 1).length, 1);
  assert.equal((await f.request("/jobs/job-1/ack", { member_id: "dev", assigned_at: prev.assigned_at })).status, 403);
  const results = await Promise.all([f.request("/members/dev/retry-quota", {}), f.request("/members/dev/retry-quota", {})]);
  assert.ok(results.some(({ body }) => body.ok && body.replaced === false));
  assert.equal(f.launches.length, 0);
  assert.equal(f.daemon.store.getJob(job.id).assigned_at, prev.assigned_at);
  assert.ok(Date.parse(f.daemon.store.getJob(job.id).lease_expires_at) > f.now);
});

test("historical diagnostics, ordinary messages and quoted code keep normal PTY delivery", async (t) => {
  const f = await fixture(t);
  f.screens.set(1, `${providerError}\n${ready}`);
  f.job();
  await f.daemon.reconcile();
  await f.finish(1, `${providerError}\nExamples of rate limit, quota and usage limit\n${ready}`, "failed");
  assert.equal(f.daemon.memberQuota.get("dev"), undefined);
  await f.finish(1, `\`\`\`text\n${providerError}\n\`\`\`\n${ready}`, "failed");
  assert.equal(f.daemon.memberQuota.get("dev"), undefined);
});

test("a successful PTY response containing an unquoted 429 example does not pause delivery", async (t) => {
  const f = await fixture(t);
  f.job();
  await f.daemon.reconcile();
  await f.finish(1, ["The server in your example returned this status:", providerError,
    "The application should report the delay to the caller.", ready].join("\n"));
  assert.equal(f.daemon.memberQuota.frozen("dev"), false);
});

test("a second identical PTY failure appended to the viewport advances the quota backoff", async (t) => {
  const f = await fixture(t);
  f.job();
  await f.daemon.reconcile();
  await f.finish(1, `${providerError}\n${ready}`, "failed");
  assert.equal(f.daemon.memberQuota.get("dev")?.attempts, 1);
  f.advance(121_000);
  assert.equal((await f.request("/members/dev/retry-quota", {})).status, 200);
  await f.daemon.reconcile();
  assert.equal(f.sends.filter(({ id }) => id === 1).length, 2);
  await f.finish(1, `${providerError}\n${providerError}\n${ready}`, "failed");
  const record = f.daemon.memberQuota.get("dev");
  assert.equal(record.attempts, 2);
  assert.equal(record.resume_at, f.now + 120_000);
  assert.equal(f.daemon.memberQuota.frozen("dev"), true);
});

test("typed provider failures survive restart and older hook events cannot postpone recovery", async (t) => {
  const f = await fixture(t);
  const original = f.panes.get(1);
  original.provider_failure = { context: "different-session", seq: 100, message: providerError };
  await f.daemon.reconcile();
  assert.equal(f.daemon.memberQuota.get("dev"), undefined);
  original.provider_failure.context = original.agent.session_id;
  await f.daemon.reconcile();
  const first = f.daemon.memberQuota.get("dev");
  assert.equal(first.attempts, 1);
  f.advance(50_000);
  original.provider_failure.seq = 99;
  await f.restart();
  await f.daemon.reconcile();
  assert.equal(f.daemon.memberQuota.get("dev").resume_at, first.resume_at);
  assert.equal(f.daemon.memberQuota.get("dev").attempts, 1);
  await f.daemon.memberQuota.retry("dev");
  original.provider_failure.seq = 101;
  await f.daemon.reconcile();
  assert.equal(f.daemon.memberQuota.get("dev").attempts, 2);
});

test("a provider failure on a reused pane ID cannot pause the previous runtime's member", async (t) => {
  const f = await fixture(t);
  f.daemon.store.upsertMember({ id: "dev", pane_id: 1, window_id: 1,
    pebrel_process_id: instance.process_id, pebrel_generation: instance.instance_generation }, { verifiedPane: true });
  f.runtimeInstance = { process_id: 200, instance_generation: "runtime-2" };
  const reused = f.panes.get(1);
  reused.provider_failure = { context: reused.agent.session_id, seq: 101, message: providerError };
  await f.daemon.reconcile();
  assert.equal(f.daemon.memberQuota.get("dev"), undefined);
});

test("retry after exit relaunches once and delivers the snapshot before the queue", async (t) => {
  const f = await fixture(t);
  const job = f.job();
  await f.daemon.reconcile();
  f.daemon.store.db.prepare("INSERT INTO working_snapshots (thread_id, content) VALUES (?, ?)").run(`run:${job.run_id}`, working);
  await f.finish(1, providerError, "failed");
  f.panes.delete(1);
  f.daemon.store.sendMessage({ thread_id: `run:${job.run_id}`, from_id: "lead", to_id: "dev", body: "Existing queued update" });
  f.advance(121_000);
  f.daemon.memberQuota.tick();
  f.daemon.memberQuota.tick();
  await f.daemon.memberQuota.retry("dev");
  await f.daemon.reconcile();
  const restored = f.sends.filter((sent) => sent.id === 21);
  assert.match(restored[0].text, /brief-job-1\.md/);
  assert.ok(restored[0].text.includes(working));
  assert.ok(restored[1], JSON.stringify({ sends: f.sends, job: f.daemon.store.getJob(job.id),
    wakes: f.daemon.store.db.prepare("SELECT * FROM delivery_wakes").all(), turns: f.daemon.store.db.prepare("SELECT * FROM turns").all() }));
  assert.match(restored[1].text, /team_inbox/);
  assert.equal(f.launches.length, 1);
  assert.equal(f.launches[0].member.worktree, f.root);
  const outdated = await f.request("/jobs/job-1/ack", { member_id: "dev" });
  assert.equal(outdated.status, 403);
  const current = await f.request("/jobs/job-1/ack", { member_id: "dev" }, {
    "X-Orch-Member": "dev", "X-Orch-Member-Session": f.launches[0].key,
  });
  assert.equal(current.status, 200);
});

test("controlled fallback rejects scoped callers and protected seats and preserves the verified old binding on failure", async (t) => {
  const f = await fixture(t);
  assert.equal((await f.request("/members/dev/switch-agent", { fallback_index: 0 }, { "X-Orch-Member": "dev" })).status, 403);
  assert.equal((await f.request("/members/lead/switch-agent", { cli: "pi", model: "default" })).status, 403);
  assert.equal((await f.request("/members/dev/switch-agent", { cli: "pi", model: "--rogue" })).status, 400);
  const runLaunch = f.launch;
  f.launch = async () => { throw memberOperationError("member_mcp_unavailable", 504); };
  const failure = await f.request("/members/dev/switch-agent", { fallback_index: 0 });
  assert.equal(failure.body.error, "member_mcp_unavailable");
  assert.equal(f.daemon.store.getMember("dev").pane_id, 1);
  assert.equal(f.daemon.memberQuota.frozen("dev"), false);
  f.launch = runLaunch;
  const result = await f.request("/members/dev/switch-agent", { fallback_index: 0 });
  assert.equal(result.body.member.cli, "qodercli");
  assert.equal(result.body.member.model, "dfmodel");
  assert.equal(f.daemon.store.getMember("dev").worktree, f.root);
});

test("a PTY candidate exiting after accepting the handoff preserves the original pane", async (t) => {
  const f = await fixture(t);
  f.onSend = (id, text) => {
    assert.equal(id, 21);
    assert.match(text, /Pebrel 会话恢复/);
    assert.equal(f.panes.delete(id), true);
    return ok;
  };
  const result = await f.request("/members/dev/switch-agent", { fallback_index: 0 });
  assert.equal(result.status, 502, JSON.stringify(result.body));
  assert.equal(result.body.error, "member_candidate_exited");
  await f.daemon.reconcile();
  assert.equal(f.daemon.store.getMember("dev").pane_id, 1);
  assert.equal(f.panes.has(1), true);
  assert.deepEqual(f.closed, []);
  assert.equal(f.daemon.memberQuota.frozen("dev"), false);
});

test("a replacement agent in the candidate pane cannot inherit the handoff", async (t) => {
  const f = await fixture(t);
  f.onSend = (id) => {
    f.panes.set(id, { ...f.panes.get(id), agent: { kind: "qodercli", session_id: "unrelated-session", generation: 2 } });
    return ok;
  };
  const result = await f.request("/members/dev/switch-agent", { fallback_index: 0 });
  assert.equal(result.status, 409, JSON.stringify(result.body));
  assert.equal(result.body.error, "stale_member_candidate");
  assert.equal(f.daemon.store.getMember("dev").pane_id, 1);
  assert.deepEqual(f.closed, []);
  assert.equal(f.panes.get(21).agent.session_id, "unrelated-session");
});

test("Pi RPC handoff checks the host candidate after acknowledgement and accepts one still running", async (t) => {
  const f = await fixture(t, { rpc: true });
  const switchToPi = () => f.request("/members/dev/switch-agent", { cli: "pi", model: "default" });
  f.onRpcHandoff = (text, close) => {
    assert.match(text, /Pebrel 会话恢复/);
    void close();
  };
  const failure = await switchToPi();
  assert.equal(failure.status, 502, JSON.stringify(failure.body));
  assert.equal(failure.body.error, "member_candidate_exited");
  assert.equal(f.daemon.store.getMember("dev").pane_id, 1);
  assert.equal(f.daemon.memberQuota.frozen("dev"), false);
  assert.deepEqual(f.closed, [21]);
  f.onRpcHandoff = undefined;
  const success = await switchToPi();
  assert.equal(success.status, 200, JSON.stringify(success.body));
  assert.equal(success.body.member.pane_id, 22);
  assert.deepEqual(f.closed, [21, 1]);
});

test("failed switch keeps the member paused if its previously ready session disappeared", async (t) => {
  const f = await fixture(t);
  f.launch = async () => {
    f.panes.delete(1);
    throw memberOperationError("agent_ready_timeout", 504);
  };
  assert.equal((await f.request("/members/dev/switch-agent", { fallback_index: 0 })).body.error, "agent_ready_timeout");
  const member = (await f.request("/members")).body.members.find(({ id }) => id === "dev");
  assert.equal(member.state, "quota_paused");
  assert.equal(member.agent_action_error, "agent_ready_timeout");
  assert.equal(member.pane_id, 1);
});

test("the Hub publishes paused members and proxies retry and switch with their upstream results", async (t) => {
  const f = await fixture(t);
  f.job();
  await f.daemon.reconcile();
  await f.finish(1, `${providerError}\n${ready}`, "failed");
  const registryPath = path.join(f.root, "hub", "registry.json");
  fs.mkdirSync(path.dirname(registryPath));
  fs.writeFileSync(registryPath, JSON.stringify({ projects: [
    { id: "fixture", name: "fixture", group: "member-quota-fixture", root: f.root, bus: f.bus },
  ] }));
  const hub = await orchFixture.hub({ quiet: true, port: 0, registryPath, unified: false });
  t.after(() => hub.stop());
  const request = async (route, body) => {
    const response = await fetch(`${hub.meta.url}/api/projects/fixture/${route}`, body == null ? {} : {
      method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
    });
    return { status: response.status, body: await response.json() };
  };
  const snapshot = await request("snapshot");
  assert.equal(snapshot.status, 200);
  const paused = snapshot.body.members.find(({ id }) => id === "dev");
  assert.equal(paused.state, "quota_paused");
  assert.equal(paused.resume_at, new Date(f.now + 120_000).toISOString());
  const retried = await request("members/dev/retry-quota", {});
  assert.equal(retried.status, 200, JSON.stringify(retried.body));
  assert.equal(retried.body.replaced, false);
  assert.equal((await request("members/dev/retry-quota", {})).body.error, "member_not_quota_paused");
  assert.equal((await request("members/dev/switch-agent", { fallback_index: 0 })).body.member.cli, "qodercli");
});

test("a protocol timeout keeps its remaining time across a quota pause and daemon restart", async (t) => {
  const f = await fixture(t);
  const thread = await f.request("/threads", { id: "quota-timed", participants: { dev: "owner" }, protocol: {
    id: "quota-timed", context_mode: "sticky", initial: "review", terminals: ["done", "timeout"], states: {
      review: { owner: "role:owner", allowed_actions: ["contribute"], timeout_ms: 1_000,
        on_timeout: { state: "timeout" }, transitions: { contribute: "done" } },
    },
  } });
  assert.equal(thread.status, 200, JSON.stringify(thread.body));
  assert.equal(thread.body.protocol.state, "review");
  await f.daemon.reconcile();
  f.advance(100);
  await f.finish(1, `${providerError}\n${ready}`, "failed");
  assert.equal(f.daemon.memberQuota.frozen("dev"), true);
  f.advance(50_000);
  await f.restart();
  await f.daemon.reconcile();
  await f.daemon.memberQuota.retry("dev");
  const state = async () => (await f.request("/threads/quota-timed/protocol")).body.protocol.state;
  f.advance(800);
  await f.daemon.reconcile();
  assert.equal(await state(), "review");
  f.advance(101);
  await f.daemon.reconcile();
  assert.equal(await state(), "timeout");
});

test("new PTY launch uses each catalog's MCP flag, validates readiness and discards blocked candidates", async (t) => {
  const f = await fixture(t);
  for (const cli of ["qodercli", "pi"]) {
    let command;
    const result = await launchMemberAgent({ member: member("dev", { cli, worktree: f.root }), key: cli.repeat(12),
      current: () => true, mcpReady: () => true, recordCandidate: () => {}, root: f.root, bus: f.bus, poll: async () => {},
      openTab: (input) => {
        command = input.argv.join(" ");
        return { ok: true, result: { action: { pane_id: 9, window_id: 1 },
          snapshot: instance } };
      },
      scan: () => ({ ok: true, result: { ...instance, panes: [pane(9, cli)] } }),
      readViewport: () => ready, close: async () => {},
    });
    assert.equal(result.configuration.cli, cli);
    assert.match(command, cli === "pi" ? /--extension/ : /--mcp-config/);
    assert.match(command, /dev-/);
  }
  const dropped = [];
  await assert.rejects(launchMemberAgent({ member: member("dev", { cli: "qodercli" }), key: "x".repeat(48),
    current: () => true, mcpReady: () => true, recordCandidate: () => {}, root: f.root, bus: f.bus, timeout: 0,
    openTab: () => ({ ok: true, result: { action: { pane_id: 9, window_id: 1 }, snapshot: instance } }),
    scan: () => ({ ok: true, result: { ...instance, panes: [pane(9, "qodercli")] } }),
    readViewport: () => `Do you trust the files in this folder\n${ready}`, close: async (receipt) => dropped.push(receipt.pane_id),
  }), { code: "agent_ready_timeout" });
  assert.deepEqual(dropped, [9]);
});

test("a paused pane-less RPC member restarts once after stop and ignores late close signals", async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "pebrel-quota-stop-"));
  const bus = path.join(root, ".agent-bus");
  fs.mkdirSync(bus);
  const roster = [
    member("dev", { transport: "rpc" }),
    member("qa"),
    member("relay", { transport: "rpc" }),
    member("lead", { is_coordinator: true }),
  ];
  fs.writeFileSync(path.join(bus, "team.json"), JSON.stringify({ team: "test", roots: [root], members: roster }));
  const quota = providerQuota({ message: "usage limit exceeded" });
  const rpcPane = (id) => ({ member_id: id, rpc_session: `rpc-${id}`, state_change_seq: 2, task_state: "failed",
    agent: { kind: "pi", session_id: `sess-${id}`, generation: 1 },
    provider_quota: { context: `sess-${id}`, seq: 2, signal: quota } });
  const identityFor = (id) => paneIdentity(rpcPane(id));
  let daemon;
  const closes = [];
  const late = [];
  const sessions = {
    wantsRpc: (id) => id === "dev" || id === "relay",
    async close(id) {
      closes.push(id);
      daemon.store.headless.add(id);
      const live = daemon.store.getMember(id);
      const identity = identityFor(id);
      daemon.memberQuota.signal(live, identity, `${identity}:rpc:4`, quota);
      daemon.store.headless.delete(id);
      setImmediate(() => {
        late.push(daemon.memberQuota.signal(daemon.store.getMember(id), identity, `${identity}:rpc:8`, quota));
      });
    },
    async startResult(member) {
      daemon.store.headless.add(member.id);
      return { created: true, session: { id: `next-${member.id}`, pane: { exited: false, task_state: "idle", member_id: member.id } } };
    },
  };
  daemon = await orchFixture.standalone({
    projectRoot: root, busDir: bus, leaseTtlMs: 10_000, keepaliveEnabled: false, agentSessions: sessions,
    pebrelListFn: () => ({ ok: true, result: { ...instance, panes: [] } }),
    pebrelReadViewportFn: () => ready,
    pebrelPaneCloseFn: () => ok,
    pebrelSendFn: () => ok,
  });
  t.after(async () => {
    await daemon?.stop();
    fs.rmSync(root, { recursive: true, force: true });
  });
  const request = async (route, input) => {
    const response = await fetch(`${daemon.meta.url}${route}`, { method: input == null ? "GET" : "POST",
      body: input == null ? undefined : JSON.stringify(input),
      headers: { Authorization: `Bearer ${daemon.meta.token}`, "Content-Type": "application/json" } });
    return { status: response.status, body: await response.json() };
  };
  for (const id of ["dev", "relay"]) {
    daemon.store.upsertMember({ ...roster.find((item) => item.id === id), pane_id: null, window_id: null, state: "running", worktree: root });
    daemon.store.headless.add(id);
    const identity = identityFor(id);
    assert.equal(daemon.memberQuota.signal(daemon.store.getMember(id), identity, `${identity}:rpc:1`, quota), true);
  }
  daemon.store.upsertMember({ ...roster[1], pane_id: 2, window_id: 1, state: "idle" });
  assert.equal(daemon.memberQuota.frozen("dev"), true, "seated RPC member still records quota");

  const stopped = await request("/members/dev/stop", {});
  assert.equal(stopped.status, 200, JSON.stringify(stopped.body));
  assert.equal(stopped.body.stopped, true);
  assert.deepEqual(closes, ["dev"]);
  assert.equal(daemon.store.getMember("dev").state, "offline");
  assert.equal(daemon.store.getMember("dev").pane_id, null);
  assert.equal(daemon.store.headless.has("dev"), false);
  assert.equal(daemon.memberQuota.get("dev"), undefined);
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(late, [false]);
  assert.equal(daemon.memberQuota.frozen("dev"), false);

  const probe = new MemberQuota({ store: daemon.store, now: () => Date.parse("2026-12-10T12:00:00Z"), runtime: {
    currentPane: () => true, readViewport: async () => ready, unbindTurn() {},
  } });
  await probe.observe(daemon.store.getMember("dev"), rpcPane("dev"), instance);
  assert.equal(probe.get("dev"), undefined);
  await probe.observe(daemon.store.getMember("qa"), { ...pane(2), provider_failure: { context: "pi-2", seq: 3, message: "usage limit exceeded" } }, instance);
  assert.equal(probe.frozen("qa"), true, "a live pane still pauses on a quota failure");

  const restarted = await request("/members", {
    id: "dev", role: "dev", cli: "pi", model: "default", adapter_host: true, pane_id: null, window_id: null, worktree: root,
  });
  assert.equal(restarted.status, 200, JSON.stringify(restarted.body));
  assert.equal(restarted.body.ok, true);
  assert.notEqual(restarted.body.member?.state, "quota_paused");
  assert.equal(daemon.memberQuota.frozen("dev"), false);
  assert.equal(daemon.store.headless.has("dev"), true);

  const teamStop = await request("/members/stop-team", { closed_pane_ids: [] });
  assert.equal(teamStop.status, 200, JSON.stringify(teamStop.body));
  assert.equal(closes.includes("relay"), true);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(daemon.store.getMember("relay").state, "offline");
  assert.equal(daemon.memberQuota.frozen("relay"), false);
  assert.equal(daemon.store.getMember("qa").state, "idle");
  assert.equal(probe.frozen("qa"), true);
});

test("pane-less Pi RPC switch-agent verifies the live candidate instead of rejecting stale_member_candidate", async (t) => {
  const f = await fixture(t, { rpc: true });
  const seed = member("dev", { cli: "pi", model: "default", transport: "rpc", worktree: f.root });
  f.daemon.store.upsertMember({ ...seed, pane_id: null, window_id: null, pebrel_generation: null, pebrel_process_id: null, state: "idle" });
  f.panes.delete(1);
  const existing = await f.daemon.rpcSessions.startResult({ ...seed, pane_id: null, window_id: null }, f.root);
  assert.ok(existing.session, "expected an existing pane-less RPC session");
  assert.equal(existing.session.pane.rpc_session, existing.session.id);
  assert.equal(existing.session.pane.pane_id, null);

  // Use the real launcher and acknowledge MCP readiness as soon as the RPC candidate exists.
  f.launch = (request) => launchMemberAgent({
    ...request,
    recordCandidate: (receipt) => {
      request.recordCandidate(receipt);
      if (receipt.rpc_session) {
        void f.request("/member-session/ready", {}, {
          "X-Orch-Member": request.member.id,
          "X-Orch-Member-Session": request.key,
        }).catch(() => {});
      }
    },
  });
  const result = await f.request("/members/dev/switch-agent", { cli: "pi", model: "default", channel: "rpc" });
  assert.equal(result.status, 200, JSON.stringify(result.body));
  assert.equal(result.body.member.channel, "rpc");
  assert.equal(f.daemon.store.getMember("dev").channel, "rpc");
  const persisted = JSON.parse(fs.readFileSync(path.join(f.bus, "team.json"), "utf8")).members.find(entry => entry.id === "dev");
  assert.equal(persisted.channel, "rpc");
  assert.equal(persisted.rpc, true);
  assert.equal(Object.hasOwn(persisted, "transport"), false);
  assert.equal(result.body.member.pane_id, null);
  assert.equal(result.body.member.cli, "pi");
  assert.equal(result.body.member.model, "default");
  assert.equal(f.daemon.memberQuota.frozen("dev"), false);
});

test("pane-less candidate verification rejects a genuinely stale session identity with 409", async () => {
  const candidate = { member_id: "dev", pane_id: null, window_id: null, rpc_session: "rpc-1",
    agent: { kind: "pi", session_id: "session-a", generation: "gen-a" } };
  const session = (sessionId) => ({
    target: { member_id: "dev" },
    pane: { member_id: "dev", pane_id: null, window_id: null, rpc_session: "rpc-1",
      agent: { kind: "pi", session_id: sessionId, generation: "gen-a" } },
  });
  await verifyMemberCandidate(candidate, async () => ({ ok: true, result: { panes: [] } }), {
    candidateSnapshot: async () => session("session-a"),
  });
  await assert.rejects(
    verifyMemberCandidate(candidate, async () => ({ ok: true, result: { panes: [] } }), {
      candidateSnapshot: async () => session("session-b"),
    }),
    (error) => error.code === "stale_member_candidate" && error.status === 409,
  );
});
