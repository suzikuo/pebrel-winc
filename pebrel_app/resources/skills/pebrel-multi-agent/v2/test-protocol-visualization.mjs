import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { startDaemon } from "./orch-daemon.mjs";
import { renderDag } from "./web/render/dag.js";
import {
  renderOverrideDrawer,
  renderProtocolPanel,
  resolveSelectedProtocol,
  protocolLayout,
  applyProtocolPatch,
  overrideRequest,
} from "./web/render/protocol.js";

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

test("protocol graph renders current, blocked, terminal and action/transition details", () => {
  const protocol = {
    thread_id: "t1",
    title: "Review pair",
    run_id: "run-1",
    protocol: "review-pair",
    state: "reviewing",
    revision: 4,
    paused: false,
    participants: { dev: "impl", qa: "review" },
    moderator: "qa",
    context_mode: "sticky",
    initial: "implementing",
    terminals: ["approved", "aborted"],
    visits: { implementing: 2, reviewing: 1 },
    states: {
      implementing: {
        owner: "role:impl",
        quorum: "any:1",
        allowed_actions: ["submit_draft"],
        transitions: { submit_draft: "reviewing" },
      },
      reviewing: {
        owner: "role:review",
        quorum: "any:1",
        max_rounds: 3,
        allowed_actions: ["approve_delivery", "request_changes"],
        transitions: { approve_delivery: "approved", request_changes: "implementing" },
      },
    },
    owners_by_state: { implementing: ["dev"], reviewing: ["qa"] },
    current: {
      owner: "role:review",
      owners: ["qa"],
      allowed_actions: ["approve_delivery", "request_changes"],
      transitions: { approve_delivery: "approved", request_changes: "implementing" },
      quorum: "any:1",
      visits: 1,
    },
    obligations: [{ id: "o1", member_id: "qa", state: "open", actions: ["submit_turn_artifact"], generation: "4" }],
    entered_at: Date.now(),
  };
  const d = {
    id: "p1",
    snapshot: { protocols: [protocol], members: [{ id: "dev", role: "impl" }, { id: "qa", role: "review" }] },
    protocolThreadId: "t1",
    protocolNodeId: "reviewing",
  };

  assert.equal(resolveSelectedProtocol(d).thread_id, "t1");
  const layout = protocolLayout(protocol);
  assert.ok(layout.pos.get("reviewing").x > layout.pos.get("implementing").x);
  assert.ok(layout.pos.has("approved"));
  assert.equal(layout.edges.find((edge) => edge.to === "implementing").back, true);

  const html = renderProtocolPanel(d);
  assert.match(html, /is-current/);
  assert.match(html, /is-blocked/);
  assert.match(html, /⛔ 阻塞 1/);
  assert.match(html, /阻塞义务/);
  assert.match(html, /qa/);
  assert.match(html, /当前/);
  assert.match(html, /approved/);
  assert.match(html, /提交草稿/);
  assert.match(html, /要求修改/);

  const drawer = renderOverrideDrawer({ protocolOverrideError: "并发冲突，输入已保留" }, protocol);
  assert.match(drawer, /data-revision="4"/);
  assert.match(drawer, /name="state"/);
  assert.match(drawer, /name="participant-member" value="dev"/);
  assert.match(drawer, /并发冲突，输入已保留/);
  assert.match(drawer, /aborted/);
});

test("protocol and DAG rendering stay isolated per project selection", () => {
  const base = {
    states: {
      start: { owner: "role:dev", allowed_actions: ["contribute"], transitions: { contribute: "done" } },
    },
    initial: "start",
    terminals: ["done"],
    owners_by_state: { start: ["dev"] },
    current: { owners: ["dev"], allowed_actions: ["contribute"], transitions: { contribute: "done" }, quorum: "any:1" },
    obligations: [],
    visits: { start: 1 },
    participants: { dev: "dev" },
    moderator: null,
    context_mode: "clean",
    entered_at: Date.now(),
  };
  const protoA = { ...base, thread_id: "thread-a", title: "Project A", state: "start", revision: 1 };
  const protoB = { ...base, thread_id: "thread-b", title: "Project B", state: "done", revision: 9 };
  const detailA = { id: "a", snapshot: { protocols: [protoA], members: [{ id: "dev" }] }, protocolThreadId: "thread-a" };
  const detailB = { id: "b", snapshot: { protocols: [protoB], members: [{ id: "dev" }] }, protocolThreadId: "thread-b" };
  const htmlA = renderProtocolPanel(detailA);
  assert.match(htmlA, /Project A/);
  assert.doesNotMatch(htmlA, /Project B/);
  assert.match(htmlA, /data-state="start"/);
  const htmlB = renderProtocolPanel(detailB);
  assert.match(htmlB, /Project B/);
  assert.doesNotMatch(htmlB, /Project A/);
  assert.match(htmlB, /is-terminal/);
});

test("DAG drill-down filters by Run, explains protocol gates, external deps and keeps doc links", () => {
  const protocol = {
    thread_id: "run:run-1",
    run_id: "run-1",
    state: "execute",
    paused: false,
    current: { executor: "task_pool_dag" },
  };
  const snapshot = {
    runs: [
      { id: "run-1", title: "Run One", updated_at: "2026-01-02" },
      { id: "run-2", title: "Run Two", updated_at: "2026-01-01" },
    ],
    jobs: [
      { id: "a", run_id: "run-1", title: "A", role: "dev", state: "done", priority: 10, depends_on: [] },
      {
        id: "b",
        run_id: "run-1",
        title: "B",
        role: "dev",
        state: "queued",
        priority: 5,
        depends_on: ["a", "external-1"],
        brief_path: "runs/run-1/brief-b.md",
      },
      { id: "external-1", run_id: "run-2", title: "External", role: "dev", state: "running", priority: 1, depends_on: [] },
    ],
  };
  const html = renderDag(snapshot, { protocols: [protocol], runId: "run-1", selectedId: "b" });
  assert.match(html, /Run One/);
  assert.match(html, /Run Two/);
  assert.match(html, /dag-run-chip is-selected/);
  assert.match(html, /阻塞原因/);
  assert.match(html, /等待上游依赖/);
  assert.match(html, /external-1（运行中）/);
  assert.match(html, /dag-dep-chip[^"]*is-external/);
  assert.match(html, /Brief/);
  assert.match(html, /协议图/);
  assert.match(html, /回到 Run/);
  assert.match(html, /data-action="dag-select" data-id="a"/);
  const svg = html.match(/<svg[\s\S]*<\/svg>/)[0];
  assert.doesNotMatch(svg, /<g class="dag-node[^>]*data-id="external-1"/);

  const gated = renderDag(snapshot, {
    protocols: [{ ...protocol, state: "plan", current: { executor: null } }],
    runId: "run-1",
    selectedId: "b",
  });
  assert.match(gated, /协议门禁/);
  assert.match(gated, /任务池暂不可分派/);
});

function liveProtocol(state, revision, member) {
  return {
    thread_id: "alpha",
    title: "Alpha",
    protocol: "review-pair",
    state,
    revision,
    paused: false,
    participants: { dev: "impl", qa: "review" },
    moderator: null,
    context_mode: "sticky",
    initial: "implementing",
    terminals: ["approved", "aborted"],
    visits: state === "reviewing" ? { implementing: 1, reviewing: 1 } : { implementing: 1 },
    states: {
      implementing: { owner: "role:impl", quorum: "any:1", allowed_actions: ["submit_draft"], transitions: { submit_draft: "reviewing" } },
      reviewing: { owner: "role:review", quorum: "any:1", allowed_actions: ["approve_delivery"], transitions: { approve_delivery: "approved" } },
    },
    owners_by_state: { implementing: ["dev"], reviewing: ["qa"] },
    current: {
      owner: state === "implementing" ? "role:impl" : "role:review",
      owners: [member],
      allowed_actions: state === "implementing" ? ["submit_draft"] : ["approve_delivery"],
      transitions: state === "implementing" ? { submit_draft: "reviewing" } : { approve_delivery: "approved" },
      quorum: "any:1",
      visits: 1,
    },
    obligations: [{ id: `o-${state}`, member_id: member, state: "open", actions: ["submit_turn_artifact"], generation: String(revision) }],
    entered_at: Date.now(),
  };
}

test("focused Thread selector still converges graph and obligations on a new snapshot", () => {
  const d = {
    id: "p1",
    protocolThreadId: "alpha",
    protocolNodeId: "implementing",
    snapshot: { protocols: [liveProtocol("implementing", 7, "dev")], members: [{ id: "dev", role: "impl" }, { id: "qa", role: "review" }] },
  };
  const focusedSelect = { tagName: "SELECT", matches: () => false, dataset: {} };
  let html = "";
  const render = () => { html = renderProtocolPanel(d); };

  applyProtocolPatch(d, { active: focusedSelect, patch: render, focusNode: () => {} });
  assert.match(html, /revision 7/);
  assert.match(html, /class="proto-node[^"]*is-current[^"]*"[^>]*data-state="implementing"/);
  assert.match(html, /<b>dev<\/b>/);

  // SSE snapshot: revision 7 implementing -> revision 8 reviewing, selector still focused.
  d.snapshot.protocols = [liveProtocol("reviewing", 8, "qa")];
  const selected = applyProtocolPatch(d, { active: focusedSelect, patch: render, focusNode: () => {} });
  assert.equal(selected.thread_id, "alpha");
  assert.equal(d.protocolThreadId, "alpha");
  assert.match(html, /revision 8/);
  assert.match(html, /class="proto-node[^"]*is-current[^"]*"[^>]*data-state="reviewing"/);
  assert.match(html, /<b>qa<\/b>/);
  assert.doesNotMatch(html, /<b>dev<\/b>/);
});

test("override draft stays bound to its opening project, Thread and revision", () => {
  const d = {
    id: "p1",
    protocolThreadId: "beta",
    snapshot: { protocols: [liveProtocol("implementing", 7, "dev")], members: [{ id: "dev" }, { id: "qa" }] },
  };
  const alpha = { ...liveProtocol("implementing", 7, "dev"), thread_id: "beta", title: "Beta" };
  const drawer = renderOverrideDrawer(d, alpha);
  assert.match(drawer, /data-project="p1"/);
  assert.match(drawer, /data-thread="beta"/);

  const form = { dataset: { project: "p1", thread: "alpha", revision: "7" } };
  const body = { state: "aborted", participants: { dev: "impl" }, moderator: null, revision: 7 };
  const request = overrideRequest(d, form, body);
  assert.equal(request.threadId, "alpha");
  assert.equal(request.projectId, "p1");
  assert.match(request.path, /\/threads\/alpha\/human_override$/);
  assert.doesNotMatch(request.path, /beta/);
  assert.equal(request.body.revision, 7);
  assert.deepEqual(request.body.participants, { dev: "impl" });

  // 409 refresh: only the revision advances; the Target and local input stay put.
  form.dataset.revision = "8";
  const retry = overrideRequest(d, form, { ...body });
  assert.equal(retry.threadId, "alpha");
  assert.equal(retry.body.revision, 8);
  assert.deepEqual(retry.body.participants, { dev: "impl" });
  assert.match(retry.protocolPath, /\/threads\/alpha\/protocol$/);

  // A project switch invalidates the draft instead of writing elsewhere.
  assert.match(overrideRequest({ ...d, id: "p2" }, form, body).error, /项目已切换/);
  assert.match(overrideRequest(d, { dataset: {} }, body).error, /重新打开/);
});
