import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { classifySessionCache, isLeadStaleResetDue, resolveCacheTtl } from "./cache-policy.mjs";
import { effectiveOrchConfig, loadOrchConfig } from "./orch-config.mjs";
import { validateTeam } from "./orch-hub.mjs";
import { loadCatalog, validateCatalog } from "../scripts/cli-catalog.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

const success = { ok: true };

async function fixture(t, { policy = null, ...options } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-cache-"));
  const bus = path.join(root, ".agent-bus");
  fs.mkdirSync(bus, { recursive: true });
  if (policy) fs.writeFileSync(path.join(bus, "policy.json"), JSON.stringify(policy));
  const panes = new Map();
  const sends = [];
  const rpcCalls = [];
  let now = Date.parse("2026-12-10T12:00:00.000Z");
  let daemon;
  const controls = {
    root,
    bus: path.join(root, ".agent-bus"),
    sends,
    rpcCalls,
    panes,
    failReset: false,
    ambiguousReset: false,
    holdReset: false,
    holdRpcReset: false,
    rpcSendResult: success,
    beforeRpcSendTurn: null,
    now: () => now,
    advance: (ms) => { now += ms; },
    list: () => ({ ok: true, result: { panes: [...panes.values()] } }),
    bind(id, paneId, role = id, { lifecycle = true, rpcSession = null, taskState = "idle" } = {}) {
      panes.set(paneId, {
        pane_id: paneId,
        task_state: taskState,
        state_change_seq: 1,
        agent: lifecycle ? { session_id: `session-${paneId}` } : {},
        ...(rpcSession ? { rpc_session: rpcSession, member_id: id } : {}),
      });
      daemon.store.upsertMember({ id, role, cli: "pi", pane_id: paneId });
    },
    paneState(paneId, state) {
      const pane = panes.get(paneId);
      pane.task_state = state;
      pane.state_change_seq += 1;
    },
    newSession(paneId, sessionId = null) {
      const pane = panes.get(paneId);
      pane.agent.session_id = sessionId == null ? `${pane.agent.session_id}-new` : String(sessionId);
      pane.state_change_seq += 1;
    },
    writeMemory(lines) {
      const dir = path.join(root, ".agent-bus", "memory");
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(path.join(dir, "MEMORY.md"), `${lines.join("\n")}\n`);
    },
    turn(memberId, sessionId, threadId, at) {
      const member = daemon.store.getMember(memberId);
      daemon.store.ensureThread({
        id: threadId,
        run_id: threadId.startsWith("run:") ? threadId.slice(4) : null,
        created_by: "test",
      });
      daemon.store.db.prepare(`INSERT INTO turns
        (thread_id, member_id, pane_id, session_id, start_seq, started_at, ended_at)
        VALUES (?, ?, ?, ?, ?, ?, ?)`)
        .run(threadId, memberId, Number(member.pane_id), sessionId, 1, at - 500, at);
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
    get daemon() { return daemon; },
  };
  daemon = await orchFixture.standalone({
    projectRoot: root,
    keepaliveEnabled: false,
    nowFn: () => now,
    pebrelListFn: () => controls.list(),
    pebrelSendFn: (paneId, _windowId, text) => {
      sends.push({ paneId, text });
      if (text === "/new") {
        if (controls.failReset) return { ok: false, error: { code: "pane_not_found" } };
        if (controls.ambiguousReset) return { ok: false, error: { code: "timeout", uncertain: true } };
        if (controls.holdReset) return success;
        const pane = panes.get(paneId);
        if (pane?.agent) pane.agent.session_id += "-new";
        if (pane) {
          pane.task_state = "idle";
          pane.state_change_seq += 1;
        }
      }
      return success;
    },
    pebrelReadFn: () => success,
    pebrelWaitFn: () => success,
    agentSessions: {
      decorate: async (panes) => panes,
      wantsRpc: () => false,
      command: async (memberId, name, args) => {
        rpcCalls.push({ memberId, name, args });
        if (name === "new_session") {
          if (controls.holdRpcReset) return success;
          const member = daemon.store.getMember(memberId);
          const pane = panes.get(Number(member?.pane_id));
          if (pane?.agent) {
            pane.agent.session_id += "-rpc";
            pane.state_change_seq += 1;
          }
        }
        if (name === "send_turn") {
          controls.beforeRpcSendTurn?.({ memberId, args });
          const member = daemon?.store.getMember(memberId);
          const pane = panes.get(Number(member?.pane_id));
          if (String(args?.id ?? "") !== String(pane?.rpc_session ?? "")
              || String(args?.context ?? "") !== String(pane?.agent?.session_id ?? "")) {
            return { ok: false, error: { code: "stale_agent_session", uncertain: false } };
          }
          return controls.rpcSendResult;
        }
        return success;
      },
    },
    ...options,
  });
  t.after(async () => {
    await daemon?.stop();
    fs.rmSync(root, { recursive: true, force: true });
  });
  return controls;
}

function obligation(receipt, kind) {
  const row = receipt.pending_obligations.find((candidate) => candidate.kind === kind);
  assert.ok(row?.turn_epoch, JSON.stringify(receipt));
  return { obligation_id: row.id, turn_epoch: row.turn_epoch };
}

// ---------------- cache-policy (pure) ----------------

const catalog = {
  clis: {
    pi: {
      cache_ttl_ms: 111_000,
      models: { items: [{ id: "m1", full: "full-m1", aliases: ["alias-m1"], cache_ttl_ms: 222_000 }] },
    },
  },
};

test("cache TTL precedence is member > model-catalog > model-policy > cli-catalog > cli-policy > baseline", () => {
  const sessionReset = {
    cache_ttl_ms: 300_000,
    cache_ttl_by_cli: { pi: 444_000 },
    cache_ttl_by_model: { "pi:m1": 333_000, m2: 335_000 },
  };
  const member = { cli: "pi", model: "alias-m1" };
  assert.deepEqual(resolveCacheTtl({ member, teamMember: { cache_ttl_ms: 999_000 }, sessionReset, catalog }),
    { cache_ttl_ms: 999_000, cache_ttl_source: "member:team.json" });
  assert.deepEqual(resolveCacheTtl({ member, sessionReset, catalog }),
    { cache_ttl_ms: 222_000, cache_ttl_source: "model:cli-catalog" });
  assert.deepEqual(resolveCacheTtl({ member: { cli: "pi", model: "m1" }, sessionReset, catalog: null }),
    { cache_ttl_ms: 333_000, cache_ttl_source: "model:policy.json" });
  assert.deepEqual(resolveCacheTtl({ member: { cli: "pi", model: "other" }, sessionReset, catalog }),
    { cache_ttl_ms: 111_000, cache_ttl_source: "cli:cli-catalog" });
  assert.deepEqual(resolveCacheTtl({ member: { cli: "pi", model: "other" }, sessionReset, catalog: null }),
    { cache_ttl_ms: 444_000, cache_ttl_source: "cli:policy.json" });
  assert.deepEqual(resolveCacheTtl({ member: { cli: "qodercli", model: "x" }, sessionReset, catalog: null }),
    { cache_ttl_ms: 300_000, cache_ttl_source: "baseline" });
  assert.deepEqual(resolveCacheTtl({ member: { cli: "pi" }, teamMember: { cache_ttl_ms: 0 }, sessionReset, catalog: null }),
    { cache_ttl_ms: null, cache_ttl_source: "disabled" });
  // Invalid overrides never win over a valid lower-precedence source.
  assert.deepEqual(resolveCacheTtl({
    member: { cli: "pi", model: "other" },
    teamMember: { cache_ttl_ms: -1 },
    sessionReset: { ...sessionReset, cache_ttl_by_cli: { pi: -1 } },
    catalog: null,
  }), { cache_ttl_ms: 300_000, cache_ttl_source: "baseline" });
});

test("cache classification distinguishes hot, expiring, expired and disabled sessions", () => {
  const base = { ttl_ms: 300_000, expiry_lead_ms: 30_000, on_expiry: true, now: 1_000_000 };
  assert.deepEqual(classifySessionCache({ ...base, activity_ms: 800_000 }), {
    enabled: true, ttl_ms: 300_000, expiry_lead_ms: 30_000, on_expiry: true,
    age_ms: 200_000, remaining_ms: 100_000, hot: true, expiring: false, expired: false, reset_due: false,
  });
  const expiring = classifySessionCache({ ...base, activity_ms: 720_000 });
  assert.equal(expiring.hot, false);
  assert.equal(expiring.expiring, true);
  assert.equal(expiring.reset_due, true);
  assert.equal(classifySessionCache({ ...base, on_expiry: false, activity_ms: 720_000 }).reset_due, false);
  const expired = classifySessionCache({ ...base, activity_ms: 600_000 });
  assert.equal(expired.expired, true);
  assert.equal(expired.hot, false);
  const disabled = classifySessionCache({ ...base, activity_ms: null });
  assert.equal(disabled.enabled, false);
  assert.equal(disabled.reset_due, false);
});

// ---------------- effective config + validation ----------------

test("effective config exposes baseline, per-CLI/model maps and per-member overrides", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-cache-config-"));
  try {
    fs.writeFileSync(path.join(root, "policy.json"), JSON.stringify({
      schema_version: 1,
      session_reset: { cache_ttl_ms: 240_000, cache_expiry_lead_ms: 15_000, on_expiry: true, cache_ttl_by_cli: { pi: 180_000 } },
    }));
    fs.writeFileSync(path.join(root, "team.json"), JSON.stringify({
      team_name: "cache",
      members: [{ id: "dev", role: "dev", cli: "pi", model: "default", cache_ttl_ms: 77_000 }],
    }));
    const config = loadOrchConfig(root);
    assert.deepEqual(config.errors, []);
    const effective = effectiveOrchConfig(config);
    assert.equal(effective.cache_ttl.baseline_ms, 240_000);
    assert.equal(effective.cache_ttl.expiry_lead_ms, 15_000);
    assert.deepEqual(effective.cache_ttl.by_cli, { pi: 180_000 });
    assert.deepEqual(effective.cache_ttl.members.dev, { cache_ttl_ms: 77_000, source: "member:team.json" });
    assert.equal(effective.session_reset.cache_ttl_ms, 240_000);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("invalid cache overrides are reported instead of silently applied", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-cache-invalid-"));
  try {
    fs.writeFileSync(path.join(root, "policy.json"), JSON.stringify({
      schema_version: 1,
      session_reset: { cache_ttl_ms: "fast", cache_ttl_by_cli: { pi: 0 } },
    }));
    const config = loadOrchConfig(root);
    const paths = config.errors.map((error) => error.path);
    assert.ok(paths.includes("policy.json.session_reset.cache_ttl_ms"), JSON.stringify(config.errors));
    assert.ok(paths.includes("policy.json.session_reset.cache_ttl_by_cli"), JSON.stringify(config.errors));
    assert.equal(effectiveOrchConfig(config).cache_ttl.baseline_ms, 300_000);

    const teamErrors = validateTeam({ members: [{ id: "dev", role: "dev", cache_ttl_ms: -1 }] });
    assert.ok(teamErrors.some((error) => error.path.endsWith("cache_ttl_ms")), JSON.stringify(teamErrors));

    const badCatalog = structuredClone(loadCatalog());
    badCatalog.clis.pi.cache_ttl_ms = 0;
    badCatalog.clis.pi.models.items[0].cache_ttl_ms = "slow";
    const catalogErrors = validateCatalog(badCatalog);
    assert.ok(catalogErrors.errors.some((line) => line.includes("cache_ttl_ms")), JSON.stringify(catalogErrors));
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

// ---------------- first-inbox MEMORY.md injection ----------------

test("the first inbox of a trusted session inlines MEMORY.md once; repeats and concurrent reads do not", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10, "dev");
  await f.daemon.reconcile();
  f.writeMemory(["# Project memory", "- run tests with node --test", "- never touch production bus"]);

  const first = await f.mcp("dev", "team_inbox");
  assert.equal(first.project_memory.injected, true, JSON.stringify(first.project_memory));
  assert.equal(first.project_memory.reason, "first_inbox");
  assert.equal(first.project_memory.path, "memory/MEMORY.md");
  assert.equal(first.project_memory.session_id, "session-10");
  assert.equal(first.project_memory.source, "runtime_pane");
  assert.match(first.project_memory.content, /never touch production bus/);

  const repeat = await f.mcp("dev", "team_inbox");
  assert.equal(repeat.project_memory.injected, false);
  assert.equal(repeat.project_memory.reason, "already_injected");

  f.bind("dev2", 11, "dev");
  await f.daemon.reconcile();
  const [a, b] = await Promise.all([f.mcp("dev2", "team_inbox"), f.mcp("dev2", "team_inbox")]);
  assert.equal([a, b].filter((result) => result.project_memory.injected).length, 1);
  assert.equal([a, b].filter((result) => result.project_memory.reason === "already_injected").length, 1);

  // Each seat keeps its own first-inbox record for the same project file.
  const seats = await f.mcp("dev", "team_inbox");
  assert.equal(seats.project_memory.injected, false);
});

test("oversized memory is truncated, missing memory and untrusted seats are skipped, secrets filtered", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10, "dev");
  f.bind("shell", 12, "dev", { lifecycle: false });
  await f.daemon.reconcile();

  const missing = await f.mcp("dev", "team_inbox");
  assert.equal(missing.project_memory.injected, false);
  assert.equal(missing.project_memory.reason, "memory_missing");

  const untrusted = await f.mcp("shell", "team_inbox");
  assert.equal(untrusted.project_memory.injected, false);
  assert.equal(untrusted.project_memory.reason, "no_trusted_session");

  const lines = Array.from({ length: 100 }, (_, i) => `line-${i + 1}`);
  lines.push(`token ghp_${"A".repeat(24)}`);
  f.writeMemory(lines);
  const injected = await f.mcp("dev", "team_inbox");
  assert.equal(injected.project_memory.injected, true);
  assert.equal(injected.project_memory.truncated, true);
  assert.equal(injected.project_memory.redacted_lines, 1);
  assert.equal(injected.project_memory.line_count, 80);
  assert.match(injected.project_memory.content, /^line-1$/m);
  assert.match(injected.project_memory.content, /^line-80$/m);
  assert.doesNotMatch(injected.project_memory.content, /line-81/);
  assert.doesNotMatch(injected.project_memory.content, /ghp_/);
});

test("a PTY /new session regains the skeleton on its first inbox", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10, "dev");
  await f.daemon.reconcile();
  f.writeMemory(["- fresh session rule"]);
  assert.equal((await f.mcp("dev", "team_inbox")).project_memory.injected, true);

  f.newSession(10);
  await f.daemon.reconcile();
  const again = await f.mcp("dev", "team_inbox");
  assert.equal(again.project_memory.injected, true);
  assert.equal(again.project_memory.session_id, "session-10-new");
  assert.match(again.project_memory.content, /fresh session rule/);
});

test("two projects inject their own MEMORY.md from their own bus", async (t) => {
  const a = await fixture(t);
  const b = await fixture(t);
  a.bind("dev", 10, "dev");
  b.bind("dev", 10, "dev");
  await a.daemon.reconcile();
  await b.daemon.reconcile();
  a.writeMemory(["- PROJECT-ALPHA rule"]);
  b.writeMemory(["- PROJECT-BETA rule"]);

  const alpha = await a.mcp("dev", "team_inbox");
  const beta = await b.mcp("dev", "team_inbox");
  assert.match(alpha.project_memory.content, /PROJECT-ALPHA/);
  assert.doesNotMatch(alpha.project_memory.content, /PROJECT-BETA/);
  assert.match(beta.project_memory.content, /PROJECT-BETA/);
  assert.doesNotMatch(beta.project_memory.content, /PROJECT-ALPHA/);
});

// ---------------- TTL reset and session protection ----------------

test("a hot PM and lead keep their sessions across Threads; two PM seats are both protected", async (t) => {
  const f = await fixture(t);
  f.bind("lead", 1, "lead");
  f.bind("pm", 2, "pm");
  f.bind("acting-pm", 3, "产品经理");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("pm", "session-2", "run:old", f.now() - 60_000);
  f.turn("acting-pm", "session-3", "run:old", f.now() - 60_000);
  f.turn("lead", "session-1", "run:old", f.now() - 400_000);
  const pm = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "pm", body: "next round" });
  const acting = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "acting-pm", body: "next round" });
  const lead = store.sendMessage({ thread_id: "run:new", from_id: "pm", to_id: "lead", body: "status" });

  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 0, JSON.stringify(f.sends));
  assert.equal(store.getMessage(pm.id).status, "delivered");
  assert.equal(store.getMessage(acting.id).status, "delivered");
  assert.equal(store.getMessage(lead.id).status, "delivered");
  assert.ok(store.listInbox("lead").some((item) => item.id === lead.id));
});

test("an expiring PM cache resets before the wake is delivered", async (t) => {
  const f = await fixture(t);
  f.bind("pm", 2, "pm");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("pm", "session-2", "run:old", f.now() - 295_000);
  const msg = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "pm", body: "new round" });

  await f.daemon.reconcile();
  assert.equal(f.sends[0].text, "/new");
  assert.equal(f.panes.get(2).agent.session_id, "session-2-new");
  assert.equal(store.getMessage(msg.id).status, "delivered");
  assert.ok(f.sends.slice(1).some((send) => send.text !== "/new"));
});

test("an expired PM cache resets before a new-round job is dispatched", async (t) => {
  const f = await fixture(t);
  f.bind("pm", 2, "pm");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("pm", "session-2", "run:old", f.now() - 400_000);
  store.createRun({ id: "run", title: "TTL" });
  store.enqueueJob({ id: "pm-round", run_id: "run", title: "pm-round", role: "pm" });

  await f.daemon.reconcile();
  assert.equal(f.sends[0].text, "/new");
  assert.equal(store.getJob("pm-round").assigned_to, "pm");
  assert.ok(f.sends.length >= 2, JSON.stringify(f.sends));
});

test("a hot normal reviewer is still reset when its Thread changes", async (t) => {
  const f = await fixture(t);
  f.bind("qa", 4, "qa");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("qa", "session-4", "run:old", f.now() - 30_000);
  const msg = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "qa", body: "review next" });

  await f.daemon.reconcile();
  assert.equal(f.sends[0].text, "/new");
  assert.equal(store.getMessage(msg.id).status, "delivered");
});

test("a Pi RPC new_session resets an expired seat and its first inbox re-injects memory", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 5, "dev", { rpcSession: "rpc-5" });
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.writeMemory(["- rpc session rule"]);
  f.turn("dev", "session-5", "run:old", f.now() - 400_000);
  const msg = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "dev", body: "next task" });

  await f.daemon.reconcile();
  assert.equal(f.rpcCalls.filter((call) => call.name === "new_session").length, 1);
  assert.equal(f.rpcCalls[0].name, "new_session");
  assert.equal(f.rpcCalls.filter((call) => call.name === "send_turn").length, 1);
  assert.equal(f.panes.get(5).agent.session_id, "session-5-rpc");
  assert.equal(store.getMessage(msg.id).status, "delivered");
  assert.equal(f.sends.length, 0, "RPC resets do not type a TUI command");

  const inbox = await f.mcp("dev", "team_inbox");
  assert.equal(inbox.project_memory.injected, true);
  assert.equal(inbox.project_memory.session_id, "session-5-rpc");
  assert.match(inbox.project_memory.content, /rpc session rule/);
});

test("a failed session reset keeps the wake queued and active turns are not interrupted", async (t) => {
  const f = await fixture(t);
  f.bind("pm", 2, "pm");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("pm", "session-2", "run:old", f.now() - 295_000);
  const msg = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "pm", body: "new round" });

  f.failReset = true;
  await f.daemon.reconcile();
  assert.equal(f.sends[0].text, "/new");
  assert.equal(f.panes.get(2).agent.session_id, "session-2");
  assert.equal(store.getMessage(msg.id).status, "queued");
  assert.equal(f.sends.length, 1, "no wake is emitted before the reset succeeds");

  f.failReset = false;
  await f.daemon.reconcile();
  assert.equal(f.panes.get(2).agent.session_id, "session-2-new");
  assert.equal(store.getMessage(msg.id).status, "delivered");

  // The delivered wake opened a turn, so the seat stays out of the wake loop
  // until that turn ends instead of being interrupted mid-round.
  const busy = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "pm", body: "while active" });
  await f.daemon.reconcile();
  assert.equal(store.getMessage(busy.id).status, "queued");
});

test("a PTY reset accepted before the snapshot updates is confirmed once, then the wake is delivered to the new session", async (t) => {
  const f = await fixture(t);
  f.bind("pm", 2, "pm");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("pm", "session-2", "run:old", f.now() - 295_000);
  const msg = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "pm", body: "new round" });

  // Runtime accepts /new but keeps reporting the old idle session for now.
  f.holdReset = true;
  await f.daemon.reconcile();
  assert.deepEqual(f.sends.map((send) => send.text), ["/new"]);
  assert.equal(store.getMessage(msg.id).status, "queued");

  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 1, "no second reset while the old identity is reported");
  assert.equal(store.getMessage(msg.id).status, "queued", "the wake waits for the new identity");

  f.holdReset = false;
  f.newSession(2);
  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 1, "observing the new identity does not reset again");
  assert.equal(store.getMessage(msg.id).status, "delivered");
  const wake = f.sends.at(-1);
  assert.notEqual(wake.text, "/new");
  assert.match(wake.text, /new round/);
});

test("a Pi RPC new_session accepted before the snapshot updates is confirmed once, then the wake is delivered", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 5, "dev", { rpcSession: "rpc-5" });
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("dev", "session-5", "run:old", f.now() - 400_000);
  const msg = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "dev", body: "next task" });

  f.holdRpcReset = true;
  await f.daemon.reconcile();
  assert.equal(f.rpcCalls.filter((call) => call.name === "new_session").length, 1);
  assert.equal(f.rpcCalls.filter((call) => call.name === "send_turn").length, 0);
  assert.equal(store.getMessage(msg.id).status, "queued");

  await f.daemon.reconcile();
  assert.equal(f.rpcCalls.filter((call) => call.name === "new_session").length, 1, "no second RPC reset while the old identity is reported");
  assert.equal(store.getMessage(msg.id).status, "queued");

  f.holdRpcReset = false;
  f.newSession(5);
  await f.daemon.reconcile();
  assert.equal(f.rpcCalls.filter((call) => call.name === "new_session").length, 1);
  assert.equal(f.rpcCalls.filter((call) => call.name === "send_turn").length, 1);
  assert.equal(store.getMessage(msg.id).status, "delivered");
  assert.equal(f.sends.length, 0);
});

test("an accepted PTY reset waits past the confirmation window without resending, then delivers once", async (t) => {
  const f = await fixture(t);
  f.bind("pm", 2, "pm");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("pm", "session-2", "run:old", f.now() - 295_000);
  const msg = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "pm", body: "new round" });

  f.holdReset = true;
  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 1);

  f.advance(5001);
  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 1, "an accepted reset is not resent after the window");
  assert.equal(store.getMessage(msg.id).status, "queued", "the pending wake stays recoverable");

  f.holdReset = false;
  f.newSession(2);
  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 1);
  assert.equal(store.getMessage(msg.id).status, "delivered");
  assert.match(f.sends.at(-1).text, /new round/);
});

test("an accepted Pi RPC reset waits past the confirmation window without resending, then delivers once", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 5, "dev", { rpcSession: "rpc-5" });
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("dev", "session-5", "run:old", f.now() - 400_000);
  const msg = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "dev", body: "next task" });

  f.holdRpcReset = true;
  await f.daemon.reconcile();
  assert.equal(f.rpcCalls.filter((call) => call.name === "new_session").length, 1);

  f.advance(5001);
  await f.daemon.reconcile();
  assert.equal(f.rpcCalls.filter((call) => call.name === "new_session").length, 1, "an accepted RPC reset is not resent after the window");
  assert.equal(f.rpcCalls.filter((call) => call.name === "send_turn").length, 0);
  assert.equal(store.getMessage(msg.id).status, "queued");

  f.holdRpcReset = false;
  f.newSession(5);
  await f.daemon.reconcile();
  assert.equal(f.rpcCalls.filter((call) => call.name === "new_session").length, 1);
  assert.equal(f.rpcCalls.filter((call) => call.name === "send_turn").length, 1);
  assert.equal(store.getMessage(msg.id).status, "delivered");
});

test("an ambiguous PTY reset retries only after the window and keeps the wake recoverable", async (t) => {
  const f = await fixture(t);
  f.bind("pm", 2, "pm");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("pm", "session-2", "run:old", f.now() - 295_000);
  const msg = store.sendMessage({ thread_id: "run:new", from_id: "lead", to_id: "pm", body: "new round" });

  f.ambiguousReset = true;
  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 1);
  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 1, "no retry inside the window");
  assert.equal(store.getMessage(msg.id).status, "queued");

  f.advance(5001);
  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 2, "an unconfirmed reset may retry after the window");
  assert.equal(store.getMessage(msg.id).status, "queued");

  f.ambiguousReset = false;
  f.newSession(2);
  await f.daemon.reconcile();
  assert.equal(store.getMessage(msg.id).status, "delivered");
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 2);
});

// ---------------- same-Run hot session affinity ----------------

test("scheduling prefers the same-Run hot session over a more recent other-Run session", async (t) => {
  const f = await fixture(t);
  f.bind("dev-a", 1, "dev");
  f.bind("dev-b", 2, "dev");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  store.createRun({ id: "run", title: "Affinity" });
  f.turn("dev-a", "session-1", "run:run", f.now() - 60_000);
  f.turn("dev-b", "session-2", "run:old", f.now() - 10_000);
  store.enqueueJob({ id: "task", run_id: "run", title: "task", role: "dev" });

  await f.daemon.reconcile();
  assert.equal(store.getJob("task").assigned_to, "dev-a");
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 0);
});

test("multiple hot same-Run sessions tie-break on the most recent activity", async (t) => {
  const f = await fixture(t);
  f.bind("dev-a", 1, "dev");
  f.bind("dev-b", 2, "dev");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  store.createRun({ id: "run", title: "Affinity" });
  f.turn("dev-a", "session-1", "run:run", f.now() - 50_000);
  f.turn("dev-b", "session-2", "run:run", f.now() - 10_000);
  store.enqueueJob({ id: "task", run_id: "run", title: "task", role: "dev" });

  await f.daemon.reconcile();
  assert.equal(store.getJob("task").assigned_to, "dev-b");
});

test("a non-hot same-Run seat falls back to roster order and resets before dispatch", async (t) => {
  const f = await fixture(t);
  f.bind("dev-a", 1, "dev");
  f.bind("dev-b", 2, "dev");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  store.createRun({ id: "run", title: "Affinity" });
  f.turn("dev-a", "session-1", "run:run", f.now() - 400_000);
  f.turn("dev-b", "session-2", "run:old", f.now() - 10_000);
  store.enqueueJob({ id: "task", run_id: "run", title: "task", role: "dev" });

  await f.daemon.reconcile();
  assert.equal(store.getJob("task").assigned_to, "dev-a");
  // An expired same-Run seat is not hotted by affinity but still resets before
  // its new task, and the hot other-Run seat is not preferred.
  assert.equal(f.sends[0].text, "/new");
  assert.ok(f.sends.slice(1).every((send) => send.paneId === 1), JSON.stringify(f.sends));
});

test("a busy same-Run hot seat is skipped and the idle seat receives the job immediately", async (t) => {
  const f = await fixture(t);
  f.bind("dev-a", 1, "dev", { taskState: "running" });
  f.bind("dev-b", 2, "dev");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  store.createRun({ id: "run", title: "Affinity" });
  f.turn("dev-a", "session-1", "run:run", f.now() - 10_000);
  store.enqueueJob({ id: "task", run_id: "run", title: "task", role: "dev" });

  await f.daemon.reconcile();
  const job = store.getJob("task");
  assert.equal(job.assigned_to, "dev-b");
  assert.ok(f.sends.every((send) => send.paneId === 2), JSON.stringify(f.sends));
});

test("a unique idle seat still takes a cross-Run job", async (t) => {
  const f = await fixture(t);
  f.bind("dev-c", 3, "dev");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  store.createRun({ id: "run", title: "Affinity" });
  f.turn("dev-c", "session-3", "run:old", f.now() - 10_000);
  store.enqueueJob({ id: "task", run_id: "run", title: "task", role: "dev" });

  await f.daemon.reconcile();
  assert.equal(store.getJob("task").assigned_to, "dev-c");
});

// ---------------- keepalive delivery ----------------

test("keepalive requires activity in the current PM session and skips expired caches", async (t) => {
  const ttl = 300_000;
  const f = await fixture(t, { keepaliveEnabled: true, keepaliveMaxCount: 8, cacheTtlMs: ttl });
  f.bind("pm", 4, "产研主管");
  f.bind("dev", 9, "dev");
  const { store } = f.daemon;
  store.enqueueJob({ id: "active", run_id: "keepalive", title: "active", role: "dev" });
  store.claimJob("active", "dev");
  const auditCount = () => store.db.prepare("SELECT COUNT(*) AS count FROM audit_log WHERE action = 'cache_keepalive'").get().count;
  const beforeActive = store.getMember("pm").last_active_at;
  const beforeSends = f.sends.length;

  f.panes.get(4).agent = {};
  assert.equal((await f.daemon.keepaliveTick()).sent, 0, "missing session identity is ineligible");
  f.panes.get(4).agent = { session_id: "cold-session" };
  store.db.prepare("UPDATE members SET last_active_at = ? WHERE id = ?").run(new Date(f.now()).toISOString(), "pm");
  store.markInboxMemoryInjected("pm", "cold-session", { source: "memory/MEMORY.md", lineCount: 1 });
  assert.equal((await f.daemon.keepaliveTick()).sent, 0, "member activity and memory injection do not prove business activity");

  f.panes.get(4).agent = { session_id: "old-session" };
  f.turn("pm", "old-session", "run:old-session", f.now() - 10_000);
  f.newSession(4, "new-session");
  assert.equal((await f.daemon.keepaliveTick()).sent, 0, "old session activity does not warm the /new session");
  assert.equal(auditCount(), 0);
  assert.equal(f.sends.length, beforeSends);

  store.markInboxMemoryInjected("pm", "new-session", { source: "memory/MEMORY.md", lineCount: 1 });
  assert.equal((await f.daemon.keepaliveTick()).sent, 0, "memory injection in a new session is not business activity");
  f.turn("pm", "new-session", "run:new-session", f.now() - 10_000);
  assert.equal((await f.daemon.keepaliveTick()).sent, 0, "warm sessions outside the trigger window skip keepalive");
  f.advance(200_000);
  assert.equal((await f.daemon.keepaliveTick()).sent, 1, "the trigger includes exactly 90 seconds remaining");
  assert.match(f.sends.at(-1).text, /1\/8\]/, "skipped ticks do not consume the success limit");
  assert.equal(auditCount(), 1);
  assert.notEqual(store.getMember("pm").last_active_at, beforeActive);

  f.newSession(4, "after-keepalive");
  assert.equal((await f.daemon.keepaliveTick()).sent, 0, "a prior keepalive cannot warm the next session");
  assert.equal(auditCount(), 1);
  assert.equal(f.sends.length, beforeSends + 1);

  f.newSession(4, "near-expiry");
  f.turn("pm", "near-expiry", "run:near-expiry", f.now() - ttl + 1);
  assert.equal((await f.daemon.keepaliveTick()).sent, 1, "a session still inside its TTL remains eligible, including the existing expiry lead window");
  assert.equal(auditCount(), 2);

  f.newSession(4, "expired-session");
  f.turn("pm", "expired-session", "run:expired", f.now() - ttl);
  const beforeExpired = store.getMember("pm").last_active_at;
  assert.equal((await f.daemon.keepaliveTick()).sent, 0, "the exact TTL boundary is expired");
  assert.equal(f.sends.length, beforeSends + 2);
  assert.equal(auditCount(), 2, "skipping an expired cache adds no success audit");
  assert.equal(store.getMember("pm").last_active_at, beforeExpired, "skipping does not rewarm member activity");
});

test("keepalive never targets the fallback lead reviewer", async (t) => {
  const f = await fixture(t, { keepaliveEnabled: true, cacheTtlMs: 300_000 });
  f.bind("lead", 4, "CEO");
  f.bind("dev", 9, "dev");
  const { store } = f.daemon;
  store.enqueueJob({ id: "active", run_id: "keepalive", title: "active", role: "dev" });
  store.claimJob("active", "dev");
  f.turn("lead", "session-4", "run:current", f.now() - 10_000);
  const beforeActive = store.getMember("lead").last_active_at;
  const beforeSends = f.sends.length;
  const auditCount = store.db.prepare("SELECT COUNT(*) AS count FROM audit_log WHERE action = 'cache_keepalive'").get().count;

  assert.equal((await f.daemon.keepaliveTick()).sent, 0);
  assert.equal(f.sends.length, beforeSends);
  assert.equal(store.db.prepare("SELECT COUNT(*) AS count FROM audit_log WHERE action = 'cache_keepalive'").get().count, auditCount);
  assert.equal(store.getMember("lead").last_active_at, beforeActive);
});

test("keepalive never targets lead through an explicit review route", async (t) => {
  const f = await fixture(t, { keepaliveEnabled: true, cacheTtlMs: 300_000 });
  fs.writeFileSync(path.join(f.root, ".agent-bus", "team.json"), JSON.stringify({ collaboration_routes: { review: "lead" } }));
  f.bind("lead", 4, "CEO");
  f.bind("dev", 9, "dev");
  const { store } = f.daemon;
  store.enqueueJob({ id: "active", run_id: "keepalive", title: "active", role: "dev" });
  store.claimJob("active", "dev");
  f.turn("lead", "session-4", "run:current", f.now() - 10_000);
  const beforeActive = store.getMember("lead").last_active_at;
  const beforeSends = f.sends.length;

  assert.equal((await f.daemon.keepaliveTick()).sent, 0);
  assert.equal(f.sends.length, beforeSends);
  assert.equal(store.db.prepare("SELECT COUNT(*) AS count FROM audit_log WHERE action = 'cache_keepalive'").get().count, 0);
  assert.equal(store.getMember("lead").last_active_at, beforeActive);
});

test("member projection reports only the current session and explicit lead keepalive opt-in", async (t) => {
  const f = await fixture(t, {
    policy: { keepalive: { enabled: true, include_lead: true, trigger_window_ms: 90_000 } },
    keepaliveEnabled: true,
    cacheTtlMs: 300_000,
  });
  f.bind("lead", 4, "CEO");
  f.bind("dev", 9, "dev");
  const { store, meta } = f.daemon;
  store.enqueueJob({ id: "active", run_id: "keepalive", title: "active", role: "dev" });
  store.claimJob("active", "dev");
  const at = f.now() - 210_000;
  f.turn("lead", "session-4", "run:current", at);
  const members = async () => (await fetch(`${meta.url}/members`, {
    headers: { Authorization: `Bearer ${meta.token}` },
  }).then(response => response.json())).members;
  await f.daemon.reconcile();
  let lead = (await members()).find(member => member.id === "lead");
  assert.equal(lead.keepalive_enabled, true);
  assert.equal(lead.auto_ttl_reset, false);
  assert.equal(lead.last_session_active_at, new Date(at).toISOString());
  assert.equal((await f.daemon.keepaliveTick()).sent, 1);
  assert.equal((await f.daemon.keepaliveTick()).sent, 0, "the same cache window only sends once after refresh");
  f.newSession(4, "lead-replacement");
  await f.daemon.reconcile();
  lead = (await members()).find(member => member.id === "lead");
  assert.equal(lead.last_session_active_at, null);
});

test("RPC keepalive sends use the verified RPC id and session context", async (t) => {
  const f = await fixture(t, { keepaliveEnabled: true, keepaliveMaxCount: 8, cacheTtlMs: 300_000 });
  f.bind("pm", 4, "pm", { rpcSession: "rpc-4" });
  f.bind("dev", 9, "dev");
  const { store } = f.daemon;
  store.enqueueJob({ id: "active", run_id: "keepalive", title: "active", role: "dev" });
  store.claimJob("active", "dev");
  f.turn("pm", "session-4", "run:current", f.now() - 210_000);

  assert.equal((await f.daemon.keepaliveTick()).sent, 1);
  assert.equal(f.sends.length, 0, "RPC keepalive must not type into the PTY");
  const calls = f.rpcCalls.filter((call) => call.name === "send_turn");
  assert.equal(calls.length, 1);
  assert.equal(calls[0].memberId, "pm");
  assert.equal(calls[0].args.id, "rpc-4");
  assert.equal(calls[0].args.context, "session-4");
  assert.match(calls[0].args.text, /1\/8\]/);
  assert.equal(store.db.prepare("SELECT COUNT(*) AS count FROM audit_log WHERE action = 'cache_keepalive'").get().count, 1);
});

test("stale RPC keepalive identity is rejected without PTY fallback or success accounting", async (t) => {
  const f = await fixture(t, { keepaliveEnabled: true, keepaliveMaxCount: 8, cacheTtlMs: 300_000 });
  f.bind("pm", 4, "pm", { rpcSession: "rpc-4" });
  f.bind("dev", 9, "dev");
  const { store } = f.daemon;
  store.enqueueJob({ id: "active", run_id: "keepalive", title: "active", role: "dev" });
  store.claimJob("active", "dev");
  f.turn("pm", "session-4", "run:current", f.now() - 210_000);
  const beforeActive = store.getMember("pm").last_active_at;
  f.beforeRpcSendTurn = () => {
    f.panes.get(4).rpc_session = "rpc-replacement";
    f.panes.get(4).agent.session_id = "session-replacement";
  };

  assert.equal((await f.daemon.keepaliveTick()).sent, 0);
  assert.equal(f.sends.length, 0);
  const call = f.rpcCalls.find((entry) => entry.name === "send_turn");
  assert.equal(call.args.id, "rpc-4");
  assert.equal(call.args.context, "session-4");
  assert.equal(store.db.prepare("SELECT COUNT(*) AS count FROM audit_log WHERE action = 'cache_keepalive'").get().count, 0);
  assert.equal(store.getMember("pm").last_active_at, beforeActive);

  f.beforeRpcSendTurn = null;
  f.panes.get(4).rpc_session = "rpc-4";
  f.panes.get(4).agent.session_id = "session-4";
  assert.equal((await f.daemon.keepaliveTick()).sent, 1);
  const sends = f.rpcCalls.filter((entry) => entry.name === "send_turn");
  assert.equal(sends.length, 2);
  assert.match(sends[1].args.text, /1\/8\]/, "rejected stale sends do not consume the success limit");
  assert.equal(store.db.prepare("SELECT COUNT(*) AS count FROM audit_log WHERE action = 'cache_keepalive'").get().count, 1);
});

test("failed RPC keepalive sends do not fall back or consume success accounting", async (t) => {
  const f = await fixture(t, { keepaliveEnabled: true, keepaliveMaxCount: 8, cacheTtlMs: 300_000 });
  f.bind("pm", 4, "pm", { rpcSession: "rpc-4" });
  f.bind("dev", 9, "dev");
  const { store } = f.daemon;
  store.enqueueJob({ id: "active", run_id: "keepalive", title: "active", role: "dev" });
  store.claimJob("active", "dev");
  f.turn("pm", "session-4", "run:current", f.now() - 210_000);
  const beforeActive = store.getMember("pm").last_active_at;
  f.rpcSendResult = { ok: false, error: { code: "rpc_send_failed", uncertain: false } };

  assert.equal((await f.daemon.keepaliveTick()).sent, 0);
  assert.equal(f.sends.length, 0);
  assert.equal(f.rpcCalls.filter((call) => call.name === "send_turn").length, 1);
  assert.equal(store.db.prepare("SELECT COUNT(*) AS count FROM audit_log WHERE action = 'cache_keepalive'").get().count, 0);
  assert.equal(store.getMember("pm").last_active_at, beforeActive);

  f.rpcSendResult = success;
  assert.equal((await f.daemon.keepaliveTick()).sent, 1);
  const sends = f.rpcCalls.filter((call) => call.name === "send_turn");
  assert.equal(sends.length, 2);
  assert.match(sends[1].args.text, /1\/8\]/, "failed sends do not consume the success limit");
  assert.equal(store.db.prepare("SELECT COUNT(*) AS count FROM audit_log WHERE action = 'cache_keepalive'").get().count, 1);
});

test("keepalive skips expired sessions even when automatic expiry reset is disabled", async (t) => {
  const f = await fixture(t, {
    keepaliveEnabled: true,
    cacheTtlMs: 1_000,
    policy: { session_reset: { on_expiry: false, cache_ttl_ms: 1_000 } },
  });
  f.bind("pm", 4, "pm");
  f.bind("dev", 9, "dev");
  const { store } = f.daemon;
  store.enqueueJob({ id: "active", run_id: "keepalive", title: "active", role: "dev" });
  store.claimJob("active", "dev");
  f.turn("pm", "session-4", "run:expired", f.now() - 1_000);
  assert.equal((await f.daemon.keepaliveTick()).sent, 0);
  assert.equal(store.db.prepare("SELECT COUNT(*) AS count FROM audit_log WHERE action = 'cache_keepalive'").get().count, 0);
});

// ---------------- summary-only delivery ----------------

test("a summary-only turn artifact (no report_path) still enters PM review", async (t) => {
  const f = await fixture(t);
  f.bind("builder", 10, "dev");
  f.bind("reviewer", 11, "review");
  const { store } = f.daemon;
  store.createRun({ id: "run", title: "Summary delivery" });
  store.enqueueJob({ id: "feature", run_id: "run", title: "feature", role: "dev" });

  await f.daemon.reconcile();
  const artifact = obligation(await f.mcp("builder", "team_inbox"), "job_artifact");
  const summary = [
    "SHA: 05c37c2b",
    "Files: v2/orch-daemon.mjs, v2/cache-policy.mjs",
    "Verify: node --test v2/test-session-cache.mjs (pass)",
    "Risks: none",
  ].join("\n");
  const delivery = await f.mcp("builder", "submit_turn_artifact", { ...artifact, body: summary });
  assert.equal(delivery.job.state, "review");
  assert.equal(delivery.job.summary, summary);
  assert.ok(delivery.job.report_path == null);

  f.paneState(10, "running");
  await f.daemon.reconcile();
  f.paneState(10, "finished");
  await f.daemon.reconcile();
  const review = obligation(await f.mcp("reviewer", "team_inbox"), "job_review");
  const approved = await f.mcp("reviewer", "approve_review", review);
  assert.equal(approved.job.state, "done");

  // An explicit report path keeps working and takes precedence in the summary slot.
  store.createRun({ id: "run2", title: "Explicit path" });
  store.enqueueJob({ id: "feature2", run_id: "run2", title: "feature2", role: "dev" });
  await f.daemon.reconcile();
  const second = obligation(await f.mcp("builder", "team_inbox"), "job_artifact");
  const withPath = await f.mcp("builder", "submit_turn_artifact", { ...second, body: "see report", report_path: "report.md" });
  assert.equal(withPath.job.state, "review");
  assert.equal(withPath.job.report_path, "report.md");
});

// ---------------- lead_stale_reset_hours (#4) ----------------

test("isLeadStaleResetDue requires positive hours and a recorded threshold-reaching activity", () => {
  const hour = 3_600_000;
  const now = Date.parse("2026-12-10T12:00:00.000Z");
  const due = (hours, activity) => isLeadStaleResetDue({
    sessionReset: { lead_stale_reset_hours: hours }, activity_ms: activity, now,
  });
  assert.equal(due(null, now - 24 * hour), false);
  assert.equal(due(undefined, now - 24 * hour), false);
  for (const bad of [0, -1, "8", Number.NaN, Number.POSITIVE_INFINITY]) assert.equal(due(bad, now - 24 * hour), false);
  for (const activity of [null, undefined, "123", Number.NaN]) assert.equal(due(8, activity), false);
  assert.equal(due(8, now - 7.9 * hour), false);
  assert.equal(due(8, now - 8 * hour), true, "exact threshold is due");
  assert.equal(due(8.5, now - 8.5 * hour), true, "fractional positive hours are supported");
});

test("default null lead_stale_reset_hours never auto resets a lead even after 24h idle", async (t) => {
  const f = await fixture(t, {
    policy: { session_reset: { lead_stale_reset_hours: null, cache_ttl_ms: 300_000, on_expiry: true } },
  });
  f.bind("lead", 1, "lead");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("lead", "session-1", "run:old", f.now() - 24 * 3_600_000);
  const cache = f.daemon.sessionCacheState(store.getMember("lead"), f.panes.get(1));
  assert.equal(cache.reset_due, true, "5-minute cache TTL is long expired");
  assert.equal(cache.lead_stale_reset_due, false);

  const msg = store.sendMessage({ thread_id: "general", from_id: "human", to_id: "lead", body: "morning" });
  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 0);
  assert.equal(f.panes.get(1).agent.session_id, "session-1");
  assert.equal(store.getMessage(msg.id).status, "delivered");
  assert.equal(store.db.prepare("SELECT COUNT(*) AS n FROM audit_log WHERE actor = 'scheduler:lead-stale-reset'").get().n, 0);
});

test("short cache_ttl_ms expiry alone still never auto resets lead", async (t) => {
  const f = await fixture(t, {
    policy: { session_reset: { lead_stale_reset_hours: null, cache_ttl_ms: 300_000, cache_expiry_lead_ms: 30_000 } },
  });
  f.bind("lead", 1, "lead");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("lead", "session-1", "run:old", f.now() - 295_000);
  const msg = store.sendMessage({ thread_id: "run:new", from_id: "human", to_id: "lead", body: "expiring but protected" });
  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 0);
  assert.equal(f.panes.get(1).agent.session_id, "session-1");
  assert.equal(store.getMessage(msg.id).status, "delivered");
});

test("lead_stale_reset_hours=8 resets only after 8h idle and keeps failed work queued for retry", async (t) => {
  const hour = 3_600_000;
  const policy = { session_reset: { lead_stale_reset_hours: 8, cache_ttl_ms: 300_000 } };
  const under = await fixture(t, { policy });
  under.bind("lead", 1, "lead");
  await under.daemon.reconcile();
  under.turn("lead", "session-1", "run:old", under.now() - 7.9 * hour);
  assert.equal(under.daemon.sessionCacheState(under.daemon.store.getMember("lead"), under.panes.get(1)).lead_stale_reset_due, false);
  const earlyMsg = under.daemon.store.sendMessage({ thread_id: "general", from_id: "human", to_id: "lead", body: "7.9h" });
  await under.daemon.reconcile();
  assert.equal(under.sends.filter((send) => send.text === "/new").length, 0, "7.9h must not reset");
  assert.equal(under.daemon.store.getMessage(earlyMsg.id).status, "delivered");

  const over = await fixture(t, { policy });
  over.bind("lead", 1, "lead");
  await over.daemon.reconcile();
  const { store } = over.daemon;
  over.turn("lead", "session-1", "run:old", over.now() - 8.1 * hour);
  assert.equal(over.daemon.sessionCacheState(store.getMember("lead"), over.panes.get(1)).lead_stale_reset_due, true);
  const msg = store.sendMessage({ thread_id: "general", from_id: "human", to_id: "lead", body: "8.1h idle wake" });

  // A definite reset failure is audited and leaves the wake queued for retry.
  over.failReset = true;
  await over.daemon.reconcile();
  assert.equal(over.sends.filter((send) => send.text === "/new").length, 1);
  assert.equal(over.panes.get(1).agent.session_id, "session-1");
  assert.notEqual(store.getMessage(msg.id).status, "delivered");
  const failedAudit = store.db.prepare("SELECT * FROM audit_log WHERE actor = 'scheduler:lead-stale-reset' AND decision = 'retry'").all();
  assert.equal(failedAudit.length, 1);
  assert.match(failedAudit[0].detail, /threshold_hours=8/);

  over.failReset = false;
  await over.daemon.reconcile();
  assert.equal(over.sends.filter((send) => send.text === "/new").length, 2);
  assert.notEqual(over.panes.get(1).agent.session_id, "session-1");
  assert.equal(store.getMessage(msg.id).status, "delivered");
  const doneAudit = store.db.prepare("SELECT * FROM audit_log WHERE actor = 'scheduler:lead-stale-reset' AND decision = 'reset'").all();
  assert.equal(doneAudit.length, 1);
  assert.match(doneAudit[0].detail, /idle_hours=8\.1/);
  assert.match(doneAudit[0].detail, /threshold_hours=8/);
});

test("busy lead or missing session activity never triggers lead stale reset", async (t) => {
  const f = await fixture(t, {
    policy: { session_reset: { lead_stale_reset_hours: 8, cache_ttl_ms: 300_000 } },
  });
  f.bind("lead", 1, "lead");
  await f.daemon.reconcile();
  const { store } = f.daemon;
  f.turn("lead", "session-1", "run:old", f.now() - 24 * 3_600_000);
  store.upsertMember({ id: "lead", role: "lead", cli: "pi", pane_id: 1, state: "running", current_job_id: "job-busy" });
  f.paneState(1, "running");
  const busyMsg = store.sendMessage({ thread_id: "general", from_id: "human", to_id: "lead", body: "while busy" });
  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 0, "busy lead is never reset");
  assert.notEqual(store.getMessage(busyMsg.id).status, "delivered");

  store.upsertMember({ id: "lead", role: "lead", cli: "pi", pane_id: 1, state: "idle", current_job_id: null });
  f.paneState(1, "idle");
  await f.daemon.reconcile();
  assert.equal(f.sends.filter((send) => send.text === "/new").length, 1, "once idle, queued wake triggers the stale reset");
  assert.equal(store.getMessage(busyMsg.id).status, "delivered");

  const cold = await fixture(t, {
    policy: { session_reset: { lead_stale_reset_hours: 8, cache_ttl_ms: 300_000 } },
  });
  cold.bind("lead", 1, "lead");
  await cold.daemon.reconcile();
  const coldStore = cold.daemon.store;
  assert.equal(cold.daemon.sessionCacheState(coldStore.getMember("lead"), cold.panes.get(1)).lead_stale_reset_due, false);
  const coldMsg = coldStore.sendMessage({ thread_id: "general", from_id: "human", to_id: "lead", body: "no prior turn" });
  await cold.daemon.reconcile();
  assert.equal(cold.sends.filter((send) => send.text === "/new").length, 0, "no activity_ms means no reset");
  assert.equal(coldStore.getMessage(coldMsg.id).status, "delivered");
});

test("manual POST /members/lead/reset-session returns 200 for an idle headless lead", async (t) => {
  const session = {
    id: "rpc-lead-1",
    paused: false,
    events: [],
    last_seq: 0,
    target: { member_id: "lead", pane_id: null },
    pane: {
      pane_id: null, member_id: "lead", task_state: "idle", state_change_seq: 1,
      agent: { session_id: "lead-ctx-1" },
    },
  };
  const calls = [];
  const agentSessions = {
    decorate: async (panes) => panes,
    wantsRpc: () => true,
    command: async (memberId, name) => {
      calls.push(`${memberId}:${name}`);
      if (name === "snapshot") return { ok: true, session };
      if (name === "new_session") {
        session.pane.agent.session_id = "lead-ctx-2";
        session.pane.state_change_seq += 1;
        return { ok: true, session };
      }
      return { ok: true };
    },
  };
  const f = await fixture(t, { agentSessions });
  const { store } = f.daemon;
  store.upsertMember({ id: "lead", role: "CEO", cli: "pi", pane_id: null, window_id: null, state: "idle", is_coordinator: true });
  store.headless.add("lead");

  const res = await fetch(`${f.daemon.meta.url}/members/lead/reset-session`, {
    method: "POST",
    headers: { Authorization: `Bearer ${f.daemon.meta.token}` },
  });
  const body = await res.json();
  assert.equal(res.status, 200, JSON.stringify(body));
  assert.equal(body.ok, true);
  assert.equal(body.context_id, "lead-ctx-2");
  assert.ok(calls.includes("lead:new_session"));
  assert.equal(store.getMember("lead").state, "idle");
});
