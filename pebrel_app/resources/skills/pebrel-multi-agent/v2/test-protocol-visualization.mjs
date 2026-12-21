import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { startDaemon } from "./orch-daemon.mjs";

process.env.PEBREL_CLI = "pebrel-not-installed-for-tests";
process.env.ORCH_HUB_DISCOVERY = "0";

async function fixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-protocol-viz-"));
  const panes = new Map();
  const sends = [];
  let daemon;
  const controls = {
    sends,
    root,
    bind(id, paneId, role = id, coordinator = false) {
      panes.set(paneId, { pane_id: paneId, task_state: "idle", state_change_seq: 1, agent: { session_id: `session-${paneId}` } });
      daemon.store.upsertMember({ id, role, cli: "pi", pane_id: paneId, is_coordinator: coordinator });
    },
    async http(api, body, actor) {
      const headers = { Authorization: `Bearer ${daemon.meta.token}` };
      if (body !== undefined) headers["Content-Type"] = "application/json";
      const res = await fetch(`${daemon.meta.url}${api}`, {
        method: body === undefined ? "GET" : "POST",
        headers,
        ...(body === undefined ? {} : { body: JSON.stringify(actor ? { ...body, actor_id: actor } : body) }),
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
    get store() { return daemon.store; },
    get daemon() { return daemon; },
  };
  daemon = await startDaemon({
    projectRoot: root,
    hubUrl: "",
    hubMetaDir: path.join(root, "no-hub"),
    keepaliveEnabled: false,
    pebrelListFn: () => ({ ok: true, result: { panes: [...panes.values()] } }),
    pebrelSendFn: (paneId, _windowId, text) => {
      sends.push({ paneId, text });
      return { ok: true };
    },
    pebrelReadFn: () => ({ ok: true }),
    pebrelWaitFn: () => ({ ok: true }),
  });
  t.after(async () => {
    await daemon?.stop();
    fs.rmSync(root, { recursive: true, force: true });
  });
  return controls;
}

async function protocolObligation(f, member) {
  const inbox = await f.mcp(member, "team_inbox");
  const row = (inbox.pending_obligations || []).find((item) => item.kind === "protocol");
  return row ? { obligation_id: row.id, turn_epoch: row.turn_epoch, actions: row.actions } : null;
}

function protocolOf(snapshot, threadId) {
  return (snapshot.protocols || []).find((row) => row.thread_id === threadId) || null;
}

test("protocol describe exposes graph definition, owners, visits and only open obligations", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10, "impl");
  f.bind("qa", 11, "review");
  f.bind("chair", 12, "CEO", true);
  const created = await f.http("/threads", {
    id: "viz",
    protocol: "review-pair",
    participants: { dev: "impl", qa: "review" },
  });
  assert.equal(created.ok, true);

  const described = (await f.http("/threads/viz/protocol")).protocol;
  assert.equal(described.protocol, "review-pair");
  assert.equal(described.initial, "implementing");
  assert.deepEqual(described.terminals, ["approved", "aborted"]);
  assert.ok(described.states.reviewing.transitions.approve_delivery);
  assert.equal(described.current.owners[0], "dev");
  assert.equal(described.current.allowed_actions[0], "submit_draft");
  assert.equal(described.visits.implementing, 1);
  assert.deepEqual(described.owners_by_state.reviewing, ["qa"]);
  assert.equal(described.obligations.length, 1);
  assert.equal(described.obligations[0].member_id, "dev");
  assert.equal(described.obligations[0].state, "open");

  const snapshot = await f.http("/snapshot");
  const listed = protocolOf(snapshot, "viz");
  assert.ok(listed, "snapshot carries protocol projections for the console");
  assert.equal(listed.current.owner, "role:impl");

  const pending = await protocolObligation(f, "dev");
  assert.equal(pending.actions.length, 1);
  const submit = await f.mcp("dev", "submit_turn_artifact", {
    ...pending,
    body: "Draft",
    action: "submit_draft",
  });
  assert.equal(submit.state, "reviewing");

  const advanced = (await f.http("/threads/viz/protocol")).protocol;
  assert.equal(advanced.current.owners[0], "qa");
  assert.ok(advanced.obligations.every((row) => row.member_id === "qa"));
  assert.equal(advanced.obligations.length, 1);
});

test("human override succeeds, audits, preserves participants, and rejects stale/unauthorized writes", async (t) => {
  const f = await fixture(t);
  f.bind("dev", 10, "impl", true);
  f.bind("qa", 11, "review");
  f.bind("observer", 12, "review");
  const created = (await f.http("/threads", {
    id: "override",
    protocol: "review-pair",
    participants: { dev: "impl", qa: "review" },
  })).protocol;

  const stale = await f.http("/threads/override/human_override", {
    revision: created.revision - 1,
    state: "aborted",
  });
  assert.equal(stale.error, "stale_protocol_revision");

  const forbidden = await f.http(
    "/threads/override/human_override",
    { revision: created.revision, state: "aborted" },
    "intruder"
  );
  assert.equal(forbidden.error, "protocol_forbidden");

  const forced = await f.http("/threads/override/human_override", {
    revision: created.revision,
    state: "aborted",
    participants: { dev: "impl", qa: "review", observer: "review" },
    moderator: "observer",
  });
  assert.equal(forced.ok, true);
  assert.equal(forced.protocol.state, "aborted");
  assert.deepEqual(forced.protocol.participants.observer, "review");
  assert.equal(forced.protocol.moderator, "observer");

  const audits = f.store.db.prepare("SELECT * FROM audit_log WHERE action = 'protocol.human_override'").all();
  assert.equal(audits.length, 1);
  assert.equal(audits[0].decision, "allowed");

  const snapshot = await f.http("/snapshot");
  assert.equal(protocolOf(snapshot, "override").state, "aborted");
});
