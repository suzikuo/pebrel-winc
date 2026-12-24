import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { test } from "node:test";
import { PiAgentSession } from "./pi-agent-session.mjs";
import { cacheMissDetail } from "./provider-cache-monitor.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const fixture = useOrchTestFixture();

test("Pi uses the first assistant request, skips missing telemetry and resets the baseline after compaction", async () => {
  let receive;
  const session = new PiAgentSession({ target: { member_id: "worker" }, client: {
    closed: new Promise(() => {}),
    subscribe(fn) { receive = fn; },
    request: async () => ({ data: {} }),
  } });
  const message = (usage) => receive({ type: "message_end", message: { role: "assistant", usage } });
  const turn = (...usages) => {
    receive({ type: "agent_start" });
    usages.forEach(message);
    receive({ type: "agent_settled" });
  };
  turn({ input: 25_000 });
  turn({ input: 25_000 }, { input: 25_000, cacheRead: 0 });
  assert.equal(session.pane.activity_notices, undefined);
  turn({ input: 25_000, cacheRead: 0 }, { input: 0, cacheRead: 25_000 });
  const miss = session.pane.activity_notices.at(-1);
  assert.equal(miss.detail.first_cache_read, 0);
  assert.equal(miss.detail.prev_ctx, 25_000);
  assert.equal(miss.detail.curr_ctx, 25_000);
  assert.equal(miss.detail.channel, "rpc");
  assert.ok(miss.detail.idle_ms >= 0);
  receive({ type: "auto_compaction_end", result: { tokensBefore: 25_000, tokensAfter: 22_000 } });
  turn({ input: 22_000, cacheRead: 0 });
  assert.deepEqual(session.pane.activity_notices.map(event => event.kind), ["cache_miss", "compact"]);
  assert.deepEqual(session.pane.activity_notices.at(-1).detail, {
    mode: "auto", before_tokens: 25_000, after_tokens: 22_000,
  });
  turn({ input: 22_000, cacheRead: 0 });
  assert.equal(session.pane.activity_notices.at(-1).kind, "cache_miss");
});

test("ACP separates context growth from unhit tokens and requires actual cache telemetry", () => {
  const previous = { context: 20_000, endedAt: 5000 };
  const turn = { context: 23_000, startedAt: 5100,
    usage: { input_tokens: 14_000, cache_write_tokens: 1000, cache_read_tokens: 0 } };
  const miss = cacheMissDetail("acp", previous, turn);
  assert.equal(miss.extra_unhit, 12_000);
  assert.equal(miss.idle_ms, 100);
  assert.equal(miss.prev_ctx, 20_000);
  assert.equal(miss.curr_ctx, 23_000);
  assert.equal(cacheMissDetail("acp", previous, { ...turn, context: 23_001 }), null);
  assert.equal(cacheMissDetail("acp", previous, { ...turn, usage: { ...turn.usage, cache_read_tokens: undefined } }), null);
  assert.equal(cacheMissDetail("acp", null, turn), null);
  assert.equal(cacheMissDetail("acp", { ...previous, context: 19_999 }, turn), null);
});

test("Hub merges persistent team activity, tracks approval resolution and sums unread by channel", async () => {
  const setup = id => {
    const root = path.join(fixture.root, id);
    const bus = path.join(root, ".agent-bus");
    fs.mkdirSync(bus, { recursive: true });
    fs.writeFileSync(path.join(bus, "team.json"), JSON.stringify({ team: id, members: [
      { id: "dev", role: "dev", cli: "agy", model: "gemini-4-hydrogen-low", channel: "acp" },
    ] }));
    return { id, root, bus, name: id, group: id };
  };
  const a = setup("activity-alpha");
  const b = setup("activity-beta");
  const registryPath = path.join(fixture.root, "activity-registry.json");
  fs.writeFileSync(registryPath, JSON.stringify({ version: 1, projects: [a, b] }));
  const hub = await fixture.hub({ registryPath, unified: false });
  const alpha = await fixture.connectedDaemon(hub, a.id, { projectRoot: a.root, busDir: a.bus });
  const beta = await fixture.connectedDaemon(hub, b.id, { projectRoot: b.root, busDir: b.bus });
  const get = route => fetch(`${hub.meta.url}${route}`).then(response => response.json());
  const mutate = (route, body, method = "POST") => fetch(`${hub.meta.url}${route}`, { method,
    headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
  const api = `/api/projects/${a.id}`;
  const patch = async (fields, prefix = api) => {
    const res = await mutate(`${prefix}/members/dev`, fields, "PATCH");
    return { status: res.status, body: await res.json() };
  };

  const original = fs.readFileSync(path.join(a.bus, "team.json"), "utf8");
  const invalid = await patch({ cli: "pi", channel: "acp", cache_ttl_ms: 0 });
  assert.equal(invalid.status, 400);
  assert.equal(invalid.body.error, "unsupported_channel");
  assert.equal(fs.readFileSync(path.join(a.bus, "team.json"), "utf8"), original);

  const saved = await patch({ cli: "pi", model: "default", cache_ttl_ms: 0, keepalive_enabled: true });
  assert.equal(saved.status, 200, JSON.stringify(saved.body));
  assert.deepEqual([saved.body.member.cli, saved.body.member.channel, saved.body.member.cache_ttl_source], ["pi", "rpc", "disabled"]);
  assert.equal(saved.body.member.configured_cache_ttl_ms, 0);
  assert.equal(saved.body.member.last_session_active_at, null);
  const restored = await patch({ cache_ttl_ms: null, keepalive_enabled: false });
  assert.equal(restored.body.member.configured_cache_ttl_ms, null);
  assert.equal(restored.body.member.keepalive_enabled, false);
  assert.ok(restored.body.member.cache_ttl_ms > 0);

  alpha.store.ensureThread({ id: "activity-thread", title: "second channel" });
  alpha.store.sendMessage({ from_id: "dev", to_id: "human", body: "first", thread_id: "general" });
  alpha.store.sendMessage({ from_id: "dev", to_id: "human", body: "second", thread_id: "activity-thread" });
  const aApproval = alpha.store.upsertPendingApproval({ member_id: "dev", source: "acp", fingerprint: "alpha", command: "git status" });
  beta.store.upsertPendingApproval({ member_id: "dev", source: "acp", fingerprint: "beta", command: "git status" });
  const snapshot = await get(`${api}/snapshot`);
  assert.equal(snapshot.active_alerts, 1);
  assert.deepEqual(new Set(snapshot.activity_events.map(event => event.category)), new Set(["alert", "agent"]));
  assert.equal(snapshot.activity_events[0].project_id, a.id);
  const summary = (await get("/api/projects")).projects.find(project => project.id === a.id);
  assert.equal(summary.unread_count, 2);
  assert.equal(summary.pending_approvals, 1);
  const all = await get("/api/activity?limit=10");
  assert.equal(all.active_alerts, 2);
  assert.deepEqual(new Set(all.activity_events.map(event => event.project_id)), new Set([a.id, b.id]));
  assert.ok(all.activity_events.every((event, index, list) => index === 0 || list[index - 1].ts >= event.ts));
  assert.equal((await get(`${api}/activity?limit=1`)).activity_events.length, 1);

  // Preserve original approval decision while archiving undelivered permissions.
  alpha.store.decideApprovalIfPending(aApproval.id, { status: "allowed" });
  const dismissPath = `${api}/approvals/${aApproval.id}/dismiss`;
  for (let retry = 0; retry < 2; retry++) {
    const response = await mutate(dismissPath, { reason: "stale permission" });
    assert.equal(response.status, 200);
    const result = await response.json();
    assert.equal(result.dismissed, true);
    assert.equal(result.approval.status, "allowed");
    assert.equal(result.approval.delivery_state, "dismissed");
  }
  assert.equal((await mutate(`${api}/approvals/missing/dismiss`, {})).status, 404);
  const after = await get(`${api}/activity`);
  assert.equal(after.active_alerts, 0);
  assert.equal(after.activity_events.find(event => event.kind === "approval_blocked").active, false);

  await beta.stop();
  const offline = await patch({ cli: "pi", channel: "pty", model: "default", cache_ttl_ms: 0 }, `/api/projects/${b.id}`);
  assert.equal(offline.status, 200, JSON.stringify(offline.body));
  assert.equal(offline.body.member.channel, "pty");
  assert.equal(offline.body.member.cache_ttl_source, "disabled");
  const history = await get(`/api/projects/${b.id}/activity`);
  assert.equal(history.activity_events[0].project_id, b.id);
});
