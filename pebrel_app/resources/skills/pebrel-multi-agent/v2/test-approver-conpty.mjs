import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { startHub } from "./orch-hub.mjs";

async function waitFor(check) {
  for (let attempt = 0; attempt < 100; attempt += 1) {
    const result = await check();
    if (result) return result;
    await delay(20);
  }
  assert.fail("state did not converge");
}

function fakeRuntime() {
  let instance = { process_id: 100, instance_generation: "first" };
  let panes = [7, 8];
  let lifecycle = [];
  let nextId = 9;
  let revision = 0;
  let child;
  const fake = {
    available: true,
    closeFails: false,
    opens: 0,
    closed: [],
    openGate: null,
    closeGate: null,
    snapshot() {
      return {
        ...instance, revision: ++revision,
        windows: [{ id: 1, tabs: [{ index: 0, panes: panes.map((id) => ({ id, task_state: "idle" })) }] }],
        pane_lifecycles: lifecycle,
      };
    },
    push(data = fake.snapshot()) {
      child.stdout.write(`${JSON.stringify({ event: "runtime.snapshot", data })}\n`);
    },
    endPane(id, event = "closed") {
      if (event === "closed") panes = panes.filter((pane) => pane !== id);
      lifecycle = [{ event, pane_id: id, window_id: 1, sequence: ++revision }];
    },
    replace(reusedId) {
      instance = { process_id: 200, instance_generation: "second" };
      panes = [7, 8, reusedId];
      lifecycle = [];
      nextId = reusedId + 1;
    },
    subscribe() {
      child = new EventEmitter();
      child.stdout = new PassThrough();
      child.kill = () => child.stdout.destroy();
      return child;
    },
    list() {
      return { ok: true, result: { ...instance, panes: panes.map((id) => ({ pane_id: id, window_id: 1 })) } };
    },
    async run(args) {
      if (args[1] === "snapshot") return fake.available ? { ok: true, result: fake.snapshot() } : { ok: false };
      if (args[1] === "new") {
        fake.opens += 1;
        await fake.openGate;
        const id = nextId++;
        panes.push(id);
        return { ok: true, result: { action: { pane_id: id, window_id: 1 }, snapshot: fake.snapshot() } };
      }
      if (args[1] === "close") {
        await fake.closeGate;
        assert.deepEqual(args.slice(3), ["--window", "1", "--force"]);
        if (fake.closeFails) return { ok: false, error: "fixture_close_failed" };
        fake.closed.push(Number(args[2]));
        fake.endPane(Number(args[2]));
        return { ok: true, result: { action: { closed: true } } };
      }
      assert.equal(args[1], "rename");
      return { ok: true };
    },
  };
  return fake;
}

test("Hub and daemon serialize approval pane lifecycle and publish verified state", async (t) => {
  const temp = await mkdtemp(path.join(os.tmpdir(), "orch-approval-"));
  const bus = path.join(temp, ".agent-bus");
  const registryPath = path.join(temp, "registry.json");
  const cfgPath = path.join(bus, "v2", "approver.json");
  const runtime = fakeRuntime();
  const stream = new AbortController();
  const project = { id: "test", root: temp, bus, name: "test", group: "test" };
  await mkdir(path.dirname(cfgPath), { recursive: true });
  await writeFile(path.join(bus, "team.json"), JSON.stringify({ approval_mode: "auto-safe", members: [
    { id: "guard", role: "approver", cli: "agy", is_approver: true },
  ] }));
  const guardConfig = { api_base: "https://example.test", api_key: "fixture-key", guard_spec: "agy:gemini-4-hydrogen-low:low" };
  await writeFile(cfgPath, JSON.stringify(guardConfig));
  await writeFile(registryPath, JSON.stringify({ version: 1, projects: [project] }));
  const projectOptions = {
    approverRunner: runtime.run, pebrelListFn: runtime.list, pebrelSubscribeFn: runtime.subscribe, approvalMode: "manual",
  };
  const hub = await startHub({ port: 0, quiet: true, registryPath, projectOptions });
  t.after(async () => {
    stream.abort();
    await hub.stop();
    await rm(temp, { recursive: true, force: true });
  });

  const request = async (route, method = "GET", body) => {
    const response = await fetch(`${hub.meta.url}/api/projects/test/${route}`, {
      method, ...(body && { headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) }),
    });
    return { status: response.status, data: await response.json() };
  };
  const config = async () => (await request("approval/config")).data;
  const setMode = (mode, action) => request("approval/config", "PUT", { mode, approver_pane_action: action });
  const toggle = (enabled) => request("approval/conpty", "PUT", { enabled });
  const disk = async () => JSON.parse(await readFile(cfgPath, "utf8"));
  const members = async () => (await request("members")).data.members;

  assert.deepEqual((await config()).approval_engine, { state: "not_started", mode: "auto-safe" });
  assert.equal((await toggle(true)).status, 503);
  assert.equal((await request("mount", "POST")).status, 200);
  delete projectOptions.approvalMode;
  await waitFor(async () => (await config()).conpty.state === "closed");
  assert.deepEqual((await config()).approval_engine, { state: "online", mode: "manual" });
  assert.equal((await hub.buildSummary(project, { force: true })).approval_mode, "manual");
  assert.deepEqual((await setMode("auto-safe")).data.approval_engine, { state: "online", mode: "auto-safe" });
  assert.deepEqual((await setMode("manual")).data.approval_engine, { state: "online", mode: "manual" });
  assert.equal((await toggle(true)).status, 409);
  assert.equal((await request("approval/conpty", "PUT", { enabled: "true" })).status, 400);
  assert.equal((await setMode("smart", "park")).data.conpty.can_open, true);
  assert.equal((await request("snapshot")).data.approval_config.approval_engine.mode, "smart");

  const sse = await fetch(`${hub.meta.url}/api/events`, { signal: stream.signal });
  const frames = [];
  const pump = (async () => {
    for await (const chunk of sse.body.pipeThrough(new TextDecoderStream())) frames.push(chunk);
  })().catch((err) => { if (!stream.signal.aborted) throw err; });

  const gatedOpen = Promise.withResolvers();
  runtime.openGate = gatedOpen.promise;
  const opening = toggle(true);
  await waitFor(async () => (await config()).conpty.state === "opening");
  const repeatedOpen = request("approval/config", "PUT", { approver_pane_action: "open" });
  gatedOpen.resolve();
  const open = await opening;
  assert.equal(open.status, 200);
  assert.equal((await repeatedOpen).data.approver_pane_result.action, "kept");
  const pane = open.data.conpty.pane_id;
  assert.equal(runtime.opens, 1);
  assert.equal((await disk()).conpty_pane_identity.instance_generation, "first");
  assert.equal((await members()).find(({ id }) => id === "guard").pane_id, pane);

  runtime.closeFails = true;
  const failed = await toggle(false);
  assert.equal(failed.status, 502);
  assert.equal(failed.data.error, "approver_conpty_close_failed");
  assert.equal(failed.data.conpty.state, "failed");
  assert.equal(failed.data.conpty.can_close, true);
  assert.equal((await disk()).conpty_pane_id, pane);
  assert.equal((await members()).find(({ id }) => id === "guard").pane_id, pane);

  runtime.closeFails = false;
  const gatedClose = Promise.withResolvers();
  runtime.closeGate = gatedClose.promise;
  const closing = toggle(false);
  await waitFor(async () => (await config()).conpty.state === "closing");
  const reopening = toggle(true);
  gatedClose.resolve();
  assert.equal((await closing).data.conpty.state, "closed");
  const second = (await reopening).data.conpty.pane_id;
  assert.notEqual(second, pane);
  assert.deepEqual(runtime.closed, [pane]);
  assert.deepEqual(runtime.snapshot().windows[0].tabs[0].panes.map(({ id }) => id), [7, 8, second]);

  runtime.endPane(second, "exited");
  const stale = runtime.snapshot();
  runtime.push(stale);
  await waitFor(async () => (await config()).conpty.state === "closed");
  assert.equal((await members()).find(({ id }) => id === "guard").pane_id, null);
  assert.deepEqual(await disk(), { ...guardConfig, conpty_pane_id: null, conpty_pane_identity: null, conpty_auto_disabled: true });
  assert.equal((await toggle(false)).data.approver_pane_result.action, "none");
  assert.equal((await config()).mode, "smart");
  await waitFor(() => {
    const text = frames.join("");
    return text.includes('"kind":"approval.conpty_changed"') && text.includes('"state":"closing"')
      && text.includes('"state":"closed","required":true') && text.includes('event: projects');
  });
  assert.equal((await hub.buildSummary(project)).conpty.state, "closed");

  assert.equal((await request("unmount", "POST")).status, 200);
  assert.deepEqual((await config()).approval_engine, { state: "not_started", mode: "smart" });
  assert.equal((await request("mount", "POST")).status, 200);
  await waitFor(async () => (await config()).conpty.can_open);
  assert.equal(runtime.opens, 2);

  const third = (await toggle(true)).data.conpty.pane_id;
  runtime.replace(third);
  const protectedPane = await toggle(false);
  assert.equal(protectedPane.status, 200);
  assert.deepEqual(runtime.closed, [pane]);
  assert(runtime.snapshot().windows[0].tabs[0].panes.some(({ id }) => id === third));
  const latest = (await toggle(true)).data.conpty.pane_id;
  runtime.push(stale);
  await request("reconcile", "POST");
  assert.equal((await config()).conpty.pane_id, latest);
  assert.equal((await disk()).conpty_pane_identity.instance_generation, "second");
  assert.equal((await request("unmount", "POST")).status, 200);
  assert.equal((await request("mount", "POST")).status, 200);
  await waitFor(async () => (await config()).conpty.state === "open");
  assert.equal((await config()).conpty.pane_id, latest);

  runtime.endPane(latest);
  await request("reconcile", "POST");
  assert.equal((await config()).conpty.state, "closed");
  assert.equal((await disk()).conpty_pane_id, null);
  assert.equal((await toggle(true)).data.conpty.state, "open");
  assert.equal((await setMode("manual", "park")).data.conpty.can_close, true);
  assert.equal((await config()).conpty.required, false);
  assert.equal((await toggle(false)).data.mode, "manual");
  runtime.available = false;
  await request("reconcile", "POST");
  assert.deepEqual((await config()).approval_engine, { state: "online", mode: "manual" });
  assert.equal((await config()).conpty.runtime_available, false);
  stream.abort();
  await pump;
});
