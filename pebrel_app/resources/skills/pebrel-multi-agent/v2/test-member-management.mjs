import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { PassThrough } from "node:stream";
import { test } from "node:test";
import { OrchStore } from "./db.mjs";
import { coordinatorCwdMatches } from "./orch-hub.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

const roster = [
  { id: "lead", role: "lead", cli: "pi", is_coordinator: true },
  { id: "guard", role: "guard", cli: "pi", is_approver: true },
  { id: "dev", role: "dev", cli: "pi", model: "kept", persona: "roster", pane_id: 2, window_id: 1 },
  { id: "leave", role: "qa", cli: "pi", on_leave: true },
  { id: "spare", role: "dev", cli: "pi" },
];

async function fixture(t, members = roster) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-member-management-"));
  const bus = path.join(root, ".agent-bus");
  const teamPath = path.join(bus, "team.json");
  const dbPath = path.join(bus, "v2", "state.sqlite");
  fs.mkdirSync(path.dirname(dbPath), { recursive: true });
  fs.writeFileSync(teamPath, JSON.stringify({ members }));
  const registryPath = path.join(root, "registry.json");
  fs.writeFileSync(registryPath, JSON.stringify({ version: 1, projects: [{ id: "demo", root, bus, name: "Demo", group: "member-management-fixture" }] }));
  const runtime = { instance: { process_id: 123, instance_generation: "first" }, available: true, panes: [] };
  const pane = (id, cwd = root, window_id = 1) => ({ id, pane_id: id, window_id, cwd, agent: { kind: "pi" }, task_state: "running" });
  const listed = () => ({ ok: true, result: { ...runtime.instance, panes: runtime.panes } });
  const closed = [];
  const projectOptions = {
    enablePebrel: false, pebrelListFn: listed,
    pebrelPaneCloseFn: (args) => { closed.push(args); return { ok: true }; },
  };
  const hub = await orchFixture.hub({ port: 0, quiet: true, registryPath, projectOptions, pebrelRunner: () => {
    if (!runtime.available) return { ok: false };
    const ids = [...new Set(runtime.panes.map((p) => p.window_id))];
    return { ok: true, result: { ...runtime.instance, windows: ids.map((id) => ({
      id, focused: id === runtime.focus, tabs: [{ active: true, panes: runtime.panes.filter((p) => p.window_id === id) }],
    })) } };
  } });
  const url = (route = "") => `${hub.meta.url}/api/projects/demo${route ? `/${route}` : ""}`;
  const call = async (route, { method = "GET", body } = {}) => {
    const response = await fetch(url(route), { method,
      ...(body === undefined ? {} : { headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) }) });
    return { status: response.status, data: await response.json() };
  };
  const post = (route, body) => call(route, { method: "POST", body });
  let daemon;
  t.after(async () => {
    await daemon?.stop();
    await hub.stop();
    fs.rmSync(root, { force: true, recursive: true, maxRetries: 5 });
  });
  const startLegacy = async (options = {}) => {
    daemon = await orchFixture.connectedDaemon(hub, "demo", { busDir: bus, projectRoot: root, ...projectOptions, ...options });
    return daemon;
  };
  return { root, bus, teamPath, dbPath, url, call, post, runtime, pane, listed, closed, startLegacy };
}

function seedHistory(store, projectRoot) {
  store.createRun({ id: "history", title: "History", project_root: projectRoot });
  store.createRun({ id: "other", title: "Other", project_root: projectRoot });
  store.enqueueJob({ id: "render", run_id: "history", title: "Render", role: "arch" });
  store.enqueueJob({ id: "archived", run_id: "other", title: "Archive", role: "arch" });
  store.completeJob("archived", { status: "done" });
  store.assignJob("render", "dev");
  store.ackJob("render", "dev");
}

test("startup cwd matching respects Windows, UNC, WSL and registered worktree boundaries", () => {
  const match = (cwd, project, fields = {}, members = []) => coordinatorCwdMatches({ cwd, ...fields }, { root: project }, { members });
  assert.equal(match("c:/PROJ/src", "C:\\proj"), true);
  assert.equal(match("C:/proj", "c:/PROJ"), true);
  assert.equal(match("C:/proj-sibling/src", "C:/proj"), false);
  assert.equal(match("C:/proj/../other", "C:/proj"), false);
  assert.equal(match("C:/proj-worktrees/near/src", "C:/proj"), false);
  assert.equal(match("C:/proj-worktrees/known/src", "C:/proj", {}, [{ worktree: "C:/proj-worktrees/known" }]), true);
  assert.equal(match("\\\\Server\\SHARE\\Team\\src", "\\\\server\\share\\team"), true);
  assert.equal(match("\\\\wsl$\\Ubuntu\\home\\Me\\proj\\src", "\\\\wsl.localhost\\ubuntu\\home\\Me\\proj"), true);
  assert.equal(match("\\\\wsl$\\Debian\\home\\Me\\proj", "\\\\wsl.localhost\\Ubuntu\\home\\Me\\proj"), false);
  assert.equal(match("/home/Me/proj/src", "\\\\wsl.localhost\\Ubuntu\\home\\Me\\proj", { wsl_distro: "ubuntu" }), true);
  assert.equal(match("/home/me/proj", "\\\\wsl.localhost\\Ubuntu\\home\\Me\\proj"), false);
  assert.equal(match("/home/Me/proj", "/home/Me/proj", { ssh_destination: "remote" }), false);
  assert.equal(match(null, "C:/proj"), false);
});

test("team start skips a foreign, unknown or exited coordinator pane", async (t) => {
  const f = await fixture(t, [roster[0]]);
  for (const candidate of [f.pane(2, `${f.root}-sibling`), f.pane(2, null), { ...f.pane(2), exited: true }]) {
    f.runtime.panes = [candidate];
    const start = await f.post("start", { coordinator_pane_id: 2, coordinator_cwd: f.root, spawn_coordinator: false });
    assert.equal(start.status, 200);
    assert.equal(start.data.ok, true);
    assert.equal(start.data.coordinator.bound, false);
    assert.equal((await f.call("snapshot")).data.source, "daemon");
  }
  f.runtime.panes = [f.pane(2, path.join(f.root, "subdir"))];
  const accepted = await f.post("start", { coordinator_pane_id: 2, spawn_coordinator: false });
  assert.equal(accepted.data.coordinator.bound, true, JSON.stringify(accepted));
});

test("manual bind verifies current pane, preserves identity and work, and ignores a late scan", async (t) => {
  const f = await fixture(t);
  f.runtime.panes = [{ ...f.pane(2, `${f.root}-different`), active: true }, { ...f.pane(3, null, 4), active: true }];
  f.runtime.focus = 4;
  const emitter = new EventEmitter();
  emitter.stdout = new PassThrough();
  emitter.kill = () => emitter.stdout.end();
  let intercept;
  const daemon = await f.startLegacy({ enablePebrel: true, pebrelSubscribeFn: () => emitter, pebrelListFn: () => {
    if (!intercept) return f.listed();
    const run = intercept;
    intercept = null;
    return run();
  } });
  const bind = (id, body) => f.post(`members/${id}/bind`, body);
  assert.equal((await bind("lead", { pane_id: 2, window_id: 4 })).data.error, "pane_window_conflict");
  assert.equal((await bind("lead", { pane_id: 99 })).data.error, "pane_not_found");
  f.runtime.available = false;
  assert.equal((await bind("lead", { pane_id: 2 })).data.error, "pane_unverifiable");
  f.runtime.available = true;
  assert.equal((await bind("guard", { pane_id: 2 })).data.error, "approver_protected");
  const initial = await bind("lead", {});
  assert.equal(initial.data.member?.pane_id, 3, JSON.stringify(initial));
  assert.equal(initial.data.member.is_coordinator, true);
  assert.equal((await bind("dev", { pane_id: 3 })).data.error, "pane_already_bound");
  assert.equal((await bind("dev", { pane_id: 2 })).data.member.role, "dev");
  daemon.store.upsertMember({ id: "dev", model: "daemon-config", persona: "active profile" });
  seedHistory(daemon.store, f.root);
  await daemon.reconcile();

  let finishOldScan;
  let entered;
  const started = new Promise((resolve) => { entered = resolve; });
  intercept = () => new Promise((resolve) => { finishOldScan = resolve; entered(); });
  const oldScan = daemon.reconcile();
  await started;
  const oldSnapshot = f.listed();
  f.runtime.panes = [f.pane(2), f.pane(3, null, 4), f.pane(5), f.pane(6)];
  const moved = await bind("dev", { pane_id: 5 });
  finishOldScan(oldSnapshot);
  await oldScan;
  assert.equal(moved.data.member?.current_job_id, "render", JSON.stringify(moved));
  assert.equal(moved.data.member.state, "running");
  assert.equal(moved.data.member.model, "daemon-config");
  assert.equal(moved.data.member.persona, "active profile");
  assert.equal(daemon.store.getJob("render").assigned_to, "dev");
  assert.equal(daemon.store.getMember("dev").pane_id, 5);
  const same = await bind("dev", { pane_id: 5 });
  assert.equal(same.data.member.updated_at, moved.data.member.updated_at);
  const coordinator = await bind("lead", { pane_id: 6 });
  assert.equal(coordinator.data.member.pane_id, 6);
  assert.equal(coordinator.data.member.is_coordinator, true);

  const dismissal = await f.post("members/dev/dismiss");
  assert.equal(dismissal.data.pane_closed, true, JSON.stringify(dismissal));
  assert.deepEqual(dismissal.data.requeued_jobs, ["render"]);
  assert.deepEqual(f.closed.map((args) => args[2]), ["5"]);
  assert.equal((await f.post("members/spare/dismiss")).data.dismissed, true);
  assert.equal((await f.call("members/leave", { method: "DELETE" })).data.dismissed, true);
});

test("offline reads share roster and WAL history, and dismissal survives restarting the daemon", async (t) => {
  const f = await fixture(t);
  const store = new OrchStore(f.dbPath);
  let closed = false;
  t.after(() => { if (!closed) store.close(); });
  store.upsertMember({ id: "dev", pane_id: 2, window_id: 1, state: "idle" });
  store.upsertMember({ id: "daemon-only", role: "qa" });
  seedHistory(store, f.root);
  const updated = store.getJob("render").updated_at;
  const reports = path.join(f.bus, "v2", "runs", "history");
  fs.mkdirSync(reports, { recursive: true });
  fs.writeFileSync(path.join(reports, "report.md"), "# Historic report\n");
  const archives = path.join(f.bus, "v2", "archive");
  fs.mkdirSync(archives);
  fs.writeFileSync(path.join(archives, "previous.json.gz"), "archive receipt");

  const dbBefore = fs.readFileSync(f.dbPath);
  store.db.exec("BEGIN IMMEDIATE; UPDATE jobs SET title = 'uncommitted' WHERE id = 'render'");
  try {
    const snapshot = (await f.call("snapshot?run_id=history")).data;
    assert.deepEqual(snapshot.degradation, []);
    assert.equal(snapshot.source, "local");
    assert.equal(snapshot.daemon_offline, true);
    assert.equal(snapshot.members.some(({ id }) => id === "daemon-only"), false);
    assert.equal(snapshot.members.find(({ id }) => id === "dev").pane_id, null);
    assert.equal(snapshot.members.find(({ id }) => id === "leave").on_leave, true);
    assert.equal(snapshot.jobs.length, 1);
    assert.equal(snapshot.jobs[0].title, "Render");
    assert.equal(snapshot.jobs[0].state, "running");
    assert.equal(snapshot.jobs[0].updated_at, updated);
    assert.equal(snapshot.jobs[0].historical, true);
    assert.deepEqual((await f.call("jobs?run_id=history")).data.jobs, snapshot.jobs);
    assert.deepEqual((await f.call("members")).data.members, snapshot.members);
    assert.deepEqual((await f.call("runs")).data.runs, snapshot.runs);
    const summary = (await f.call("")).data.project;
    assert.equal(summary.jobs.running, 1);
    assert.equal(summary.members_online, 0);
    assert.equal(summary.running_jobs[0].historical, true);
    assert.equal((await f.call("reports")).data.archived_runs[0].run_id, "previous");
    assert.equal((await f.call("reports/history/report.md")).data.markdown, "# Historic report\n");
    assert.deepEqual(fs.readFileSync(f.dbPath), dbBefore);
  } finally { store.db.exec("ROLLBACK"); }

  assert.equal((await f.post("members/lead/dismiss")).data.error, "coordinator_protected");
  assert.equal((await f.post("members/guard/dismiss")).data.error, "approver_protected");
  const stream = new AbortController();
  t.after(() => stream.abort());
  const response = await fetch(new URL("/api/events", f.url()), { signal: stream.signal });
  const reader = response.body.getReader();
  const offline = await f.post("members/dev/dismiss");
  assert.equal(offline.data.daemon_offline, true);
  assert.equal(offline.data.pane_closed, null);
  let events = "";
  while (!events.includes('"kind":"member.removed"')) {
    const chunk = await Promise.race([reader.read(), new Promise((_, reject) => setTimeout(() => reject(new Error("missing member event")), 2000).unref())]);
    assert.equal(chunk.done, false);
    events += Buffer.from(chunk.value).toString();
  }
  stream.abort();
  assert.equal(store.getMember("dev").pane_id, 2);
  assert.equal(store.getJob("render").state, "running");
  assert.equal((await f.call("")).data.project.members_total, roster.length - 1);
  assert.equal((await f.call("reports/history/report.md")).status, 200);
  store.close();
  closed = true;
  const files = fs.readdirSync(path.dirname(f.dbPath));
  assert.equal((await f.call("snapshot")).data.jobs.length, 2);
  assert.deepEqual(fs.readdirSync(path.dirname(f.dbPath)), files);

  assert.equal((await f.post("mount")).status, 200);
  const online = (await f.call("snapshot")).data;
  assert.equal(online.source, "daemon");
  assert.equal(online.members.some(({ id }) => id === "dev"), false);
  assert.equal(online.members.some(({ id }) => id === "daemon-only"), true);
  assert.equal(online.jobs.find(({ id }) => id === "render").state, "queued");
  assert.equal(online.jobs.find(({ id }) => id === "archived").state, "done");
  assert.equal((await f.post("unmount")).status, 200);
  assert.equal((await f.call("snapshot")).data.source, "local");
  assert.deepEqual(f.closed, []);
});

test("missing, corrupt, locked and partial history keep roster readable", async (t) => {
  const f = await fixture(t);
  const read = async (reason) => {
    const snapshot = (await f.call("snapshot")).data;
    assert.ok(snapshot.degradation.includes(reason), JSON.stringify(snapshot));
    assert.equal(snapshot.members.length, roster.length);
    assert.equal(snapshot.degraded, true);
    return snapshot;
  };
  await read("history_missing");
  assert.equal(fs.existsSync(f.dbPath), false);
  fs.writeFileSync(f.dbPath, "invalid SQLite file");
  await read("history_invalid");
  fs.unlinkSync(f.dbPath);
  const db = new DatabaseSync(f.dbPath);
  try {
    db.exec("CREATE TABLE runs (id TEXT, updated_at TEXT); INSERT INTO runs VALUES ('legacy', '2026-12-10')");
    assert.equal((await read("history_schema")).runs[0].id, "legacy");
    db.exec("BEGIN EXCLUSIVE; UPDATE runs SET id = 'locked'");
    await read("history_locked");
    db.exec("ROLLBACK");
  } finally { db.close(); }
});

test("a reachable daemon error is retryable and leaves the roster untouched", async (t) => {
  const f = await fixture(t);
  const server = http.createServer((_req, res) => {
    res.writeHead(503, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: false, error: "warming_up" }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => server.close());
  fs.writeFileSync(path.join(f.bus, "v2", "daemon.json"), JSON.stringify({
    url: `http://127.0.0.1:${server.address().port}`, token: "local-fixture", pid: process.pid,
  }));
  const rosterBefore = fs.readFileSync(f.teamPath);
  const result = await f.post("members/dev/dismiss");
  assert.equal(result.status, 503);
  assert.equal(result.data.retryable, true);
  assert.deepEqual(fs.readFileSync(f.teamPath), rosterBefore);
  const snapshot = (await f.call("snapshot")).data;
  assert.equal(snapshot.source, "local");
  assert.equal(snapshot.daemon_status, "unreachable");
  assert.equal(snapshot.daemon_offline, false);
});
