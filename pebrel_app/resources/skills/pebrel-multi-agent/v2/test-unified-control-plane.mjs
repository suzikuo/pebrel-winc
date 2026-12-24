import assert from "node:assert/strict";
import { appendFile, cp, mkdtemp, mkdir, readdir, readFile, writeFile, rm } from "node:fs/promises";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import path from "node:path";
import os from "node:os";
import { createServer } from "node:http";
import { setTimeout as delay } from "node:timers/promises";
import { test } from "node:test";
import { startAgentRuntimeHost } from './agent-runtime-host.mjs';
import { ProjectMounts } from "./project-mounts.mjs";
import { readHostMetadata, startWslHost } from "./wsl-host.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

const send = (url, data, token) => fetch(url, {
  method: "POST", headers: { "Content-Type": "application/json", ...(token ? { Authorization: `Bearer ${token}` } : {}) },
  ...(data === undefined ? {} : { body: JSON.stringify(data) }),
});
const roster = [{ id: "lead", role: "lead", cli: "pi", is_coordinator: true }, { id: "other", role: "worker", cli: "pi", on_leave: true }];

async function project(dir, id, team = JSON.stringify({ members: roster })) {
  const root = path.join(dir, id);
  const bus = path.join(root, ".agent-bus");
  await mkdir(bus, { recursive: true });
  await writeFile(path.join(bus, "team.json"), team);
  return { id, root, bus, name: id, group: id };
}

test("mounted WSL proxy follows host health without a daemon beacon", async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), "orch-mounted-health-"));
  const previous = process.env.ORCH_WSL_BEACON_POLL_MS;
  let healthy = true;
  let hub;
  const host = createServer((req, res) => {
    if (req.url === "/project/health" && !healthy) res.statusCode = 503;
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ ok: healthy, members: [] }));
  });
  t.after(async () => {
    if (previous === undefined) delete process.env.ORCH_WSL_BEACON_POLL_MS;
    else process.env.ORCH_WSL_BEACON_POLL_MS = previous;
    await hub?.stop();
    host.close();
    host.closeAllConnections();
    await rm(dir, { recursive: true, force: true, maxRetries: 6 });
  });
  await new Promise(resolve => host.listen(0, "127.0.0.1", resolve));
  const registryPath = path.join(dir, "registry.json");
  const p = { ...await project(dir, "guest"), runtime: "wsl", control_plane: "mounted",
    wsl: { distro: "Mock", linux_root: "/guest" } };
  const daemon = { project_id: p.id, runtime: "wsl", status: "online", token: "mock",
    url: `http://127.0.0.1:${host.address().port}/project` };
  await writeFile(registryPath, JSON.stringify({ version: 1, projects: [p], daemons: [daemon] }));
  process.env.ORCH_WSL_BEACON_POLL_MS = "80";
  // Use the existing registration without launching a real distro at startup.
  hub = await orchFixture.hub({ registryPath, unified: false, mockServers: [host] });
  const entry = () => hub.registry.daemons[0];
  async function waitFor(status) {
    for (let i = 0; i < 100; i++) {
      if (entry()?.last_seen_at && entry().status === status) return;
      await delay(25);
    }
    assert.fail(`expected ${status}, got ${entry()?.status} (${entry()?.offline_reason})`);
  }
  await waitFor("online");
  const members = `${hub.meta.url}/api/projects/guest/members`;
  assert.equal((await fetch(members)).status, 200);
  healthy = false;
  await waitFor("offline");
  assert.equal(entry().offline_reason, "health_check_failed");
  healthy = true;
  await waitFor("online");
  assert.equal((await fetch(members)).status, 200);
});

test("unified HTTP, SSE and project databases isolate data and degraded mounts", async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), "orch-unified-"));
  let hub;
  t.after(async () => {
    await hub?.stop();
    await rm(dir, { recursive: true, force: true, maxRetries: 6 });
  });
  const registryPath = path.join(dir, "registry.json");
  const projects = await Promise.all([project(dir, "alpha"), project(dir, "beta"), project(dir, "broken", "{")]);
  await writeFile(registryPath, JSON.stringify({ version: 1, projects }));
  const options = { port: 0, quiet: true, registryPath, projectOptions: { enablePebrel: false } };
  hub = await orchFixture.hub(options);
  const url = (id, route) => `${hub.meta.url}/api/projects/${id}/${route}`;
  const [alpha, beta, broken] = await Promise.all(projects.map((p) => send(url(p.id, "mount")).then(async (res) => ({ status: res.status, data: await res.json() }))));
  assert.equal(alpha.data.daemon.pid, process.pid);
  assert.equal(beta.data.daemon.port, alpha.data.daemon.port);
  assert.equal(broken.status, 422);
  assert.equal((await hub.buildSummary(projects[2], { force: true })).state, "degraded");

  const events = new AbortController();
  try {
    const stream = await fetch(`${hub.meta.url}/api/events`, { signal: events.signal });
    const reader = stream.body.getReader();
    assert.equal((await send(url("alpha", "members"), { id: "alpha-only" })).status, 200);
    assert.equal((await send(url("beta", "members"), { id: "beta-only" })).status, 200);
    let frames = "";
    while (!frames.includes('"entity_id":"beta-only"')) {
      const chunk = await Promise.race([reader.read(), new Promise((_, reject) => setTimeout(() => reject(new Error("missing SSE")), 2000).unref())]);
      frames += Buffer.from(chunk.value ?? []).toString();
      assert.equal(chunk.done, false);
    }
    for (const id of ["alpha", "beta"]) {
      const frame = frames.split("\n").find((line) => line.startsWith("data: ") && line.includes(`\"entity_id\":\"${id}-only\"`));
      assert.equal(JSON.parse(frame.slice(6)).project_id, id);
      const result = await fetch(url(id, "members")).then((res) => res.json());
      assert.deepEqual(result.members.map((member) => member.id), [`${id}-only`]);
    }
  } finally { events.abort(); }

  await hub.stop();
  hub = await orchFixture.hub(options);
  const members = await fetch(url("alpha", "members")).then((res) => res.json());
  assert.equal(members.members[0].id, "alpha-only");
  assert.equal(await send(url("alpha", "unmount")).then((res) => res.status), 200);
  assert.equal(await fetch(url("beta", "members")).then((res) => res.status), 200);
});

test('mounted Hub persists channels and manages chat members and attachments', async t => {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'orch-chat-'));
  const registryPath = path.join(dir, 'registry.json');
  const hostDir = path.join(dir, 'pi-runtime');
  await mkdir(hostDir);
  let hub;
  const opened = [];
  const host = await startAgentRuntimeHost({ dir: hostDir, createSession: ({ target }) => ({
    target, id: target.member_id, ready: async () => { opened.push(target.member_id); }, close: async () => {},
    snapshot: () => ({ id: target.member_id, target, pane: { ...target, task_state: 'idle', agent: { session_id: 'ctx' } } }),
  }) });
  t.after(async () => { await hub?.stop(); await host.stop(); await rm(dir, { recursive: true, force: true, maxRetries: 6 }); });
  await writeFile(path.join(hostDir, 'host.json'), JSON.stringify(host.meta));
  const p = await project(dir, 'alpha', JSON.stringify({ members: roster.map(m => ({ ...m, rpc: true })) }));
  await writeFile(registryPath, JSON.stringify({ version: 1, projects: [p] }));
  hub = await orchFixture.hub({ registryPath, projectOptions: { enablePebrel: false } });
  const base = `${hub.meta.url}/api/projects/alpha`;
  const request = async (route, body, method = body ? 'POST' : 'GET') => {
    const res = await fetch(`${base}/${route}`, { method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
    const data = await res.json();
    assert.ok(res.ok, JSON.stringify(data));
    return data;
  };
  await request('mount', {});
  assert.equal((await send(`${base}/members/lead/channel`, { channel: 'acp' })).status, 400);
  const updated = await request('members/lead', { channel: 'rpc', restart: true }, 'PATCH');
  assert.equal(updated.restarted, false);
  assert.deepEqual(updated.member.supported_channels, ['rpc', 'pty']);
  const legacy = await request('threads', { title: 'pre-protocol' });
  const upgraded = await request(`threads/${legacy.thread.id}/members`, { revision: 0, members: ['lead'], auto_start: false });
  assert.deepEqual(upgraded.protocol.participants, { lead: 'member' });
  assert.deepEqual(upgraded.started_members, []);
  const chat = await request('threads', { title: 'test', members: ['lead'] });
  assert.deepEqual(chat.started_members, ['lead'], JSON.stringify(chat));
  const thread = `threads/${chat.thread.id}`;
  const renamed = await request(thread, { title: '  项目组 ', pinned_target_id: 'lead' }, 'PATCH');
  assert.equal(renamed.thread.title, '项目组');
  assert.equal(renamed.thread.pinned_target_id, 'lead');
  assert.ok(Object.hasOwn(renamed.thread, 'default_target_id'));
  for (const patch of [{ title: ' ' }, { pinned_target_id: 'other' }, { pinned_target_id: 'unknown' }]) {
    const result = await fetch(`${base}/${thread}`, { method: 'PATCH', body: JSON.stringify(patch) });
    assert.equal(result.status, 400);
  }
  const add = await request(`${thread}/members`, { members: ['other'] });
  assert.deepEqual(add.started_members, ['other'], JSON.stringify(add));
  assert.deepEqual(opened, ['lead', 'other']);
  const restart = await request('members/lead/channel', { channel: 'rpc', restart: true });
  assert.equal(restart.restarted, true);
  const files = ['C:/临时/a b.png'];
  await request(`${thread}/messages`, { body: 'hello', attachments: files });
  assert.deepEqual((await request(`${thread}/messages`)).messages.at(-1).attachments, files);
  const summary = (await request('threads')).threads.find(entry => entry.id === chat.thread.id);
  assert.equal(summary.title, '项目组');
  assert.equal(summary.pinned_target_id, 'lead');
  assert.equal(summary.last_message_preview, 'hello');
  assert.ok(summary.last_activity_at && summary.unread_count === 0);
  // Unread is per (channel, member): an agent reply to the human raises it,
  // marking the channel read clears it, and a newer reply counts again.
  await request(`${thread}/messages`, { from_id: 'lead', to_id: 'human', body: 'reply one' });
  const unreadSummary = (await request('threads')).threads.find(entry => entry.id === chat.thread.id);
  assert.equal(unreadSummary.unread_count, 1);
  const one = (await request(`${thread}/messages`)).messages.at(-1);
  assert.ok(Number.isSafeInteger(one.seq) && one.seq > 0, 'messages expose rowid seq');
  assert.equal(unreadSummary.first_unread_id, one.id);
  assert.equal(unreadSummary.first_unread_rowid, one.seq);
  const missingTail = await send(`${base}/${thread}/read`, { member_id: 'human' });
  assert.equal(missingTail.status, 400);
  assert.equal((await missingTail.json()).error, 'read_tail_required');
  const read = await request(`${thread}/read`, { member_id: 'human', upto_rowid: one.seq });
  assert.equal(read.cursor.unread_count, 0);
  assert.equal((await request('threads')).threads.find(entry => entry.id === chat.thread.id).unread_count, 0);
  await request(`${thread}/messages`, { from_id: 'lead', to_id: 'human', body: 'reply two' });
  const two = (await request(`${thread}/messages`)).messages.at(-1);
  assert.equal((await request('threads')).threads.find(entry => entry.id === chat.thread.id).unread_count, 1);
  const otherMember = await request(`${thread}/read`, { member_id: 'lead', upto_rowid: two.seq });
  assert.equal(otherMember.cursor.member_id, 'lead');
  assert.equal((await request('threads')).threads.find(entry => entry.id === chat.thread.id).unread_count, 1);
  const badTail = await send(`${base}/${thread}/read`, { member_id: 'human', upto_rowid: 999999 });
  assert.equal(badTail.status, 400);
  assert.equal((await badTail.json()).error, 'invalid_read_tail');
  const anchored = await request(`${thread}/messages?around_rowid=${one.seq}`);
  assert.equal(anchored.messages[0].id, one.id);
  assert.equal((await send(`${base}/${thread}/messages?around_rowid=x`)).status, 400);
  assert.equal((await send(`${base}/${thread}/read`, { member_id: ' ' })).status, 400);
  const removed = await request(`${thread}/members`, { members: ['other'], stop_members: ['other', 'lead'] }, 'DELETE');
  assert.deepEqual(removed.stopped_members, ['other']);
  assert.deepEqual((await request(thread, { stop_members: ['lead'] }, 'DELETE')).stopped_members, ['lead']);
});

test('Hub forwards member stream cursors and keeps each project scoped', async t => {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'orch-stream-'));
  let hub;
  t.after(async () => { await hub?.stop(); await rm(dir, { recursive: true, force: true, maxRetries: 6 }); });
  const registryPath = path.join(dir, 'registry.json');
  await writeFile(registryPath, JSON.stringify({ version: 1, projects: [await project(dir, 'alpha')] }));
  const agentSessions = {
    wantsRpc: () => true,
    command: async (member_id, action, { since, limit }) => {
      if (action === 'new_session' || since === Number.MAX_SAFE_INTEGER) {
        return { ok: true, session: { id: 'rpc', pane: { task_state: 'idle', state_change_seq: 1,
          agent: { session_id: action === 'new_session' ? 'fresh' : 'old' } } } };
      }
      assert.equal(action, 'snapshot');
      assert.deepEqual([since, limit], [12, 2]);
      return { ok: true, session: { last_seq: 13, events: [
        { seq: 13, ts: 100, member_id, type: 'text_delta', data: { text: 'hello' } },
      ] } };
    },
  };
  hub = await orchFixture.hub({ registryPath, projectOptions: { enablePebrel: false, agentSessions } });
  const base = `${hub.meta.url}/api/projects/alpha`;
  for (const path of ['/', '/index.html', '/app.js']) {
    const response = await fetch(`${hub.meta.url}${path}`);
    assert.equal(response.status, 404);
    assert.match(response.headers.get('content-type'), /application\/json/);
  }
  await send(`${base}/mount`);
  await send(`${base}/members`, { id: 'dev' });
  const page = await (await fetch(`${base}/members/dev/stream?since_seq=12&limit=2`)).json();
  assert.deepEqual(page, { ok: true, member_id: 'dev', seq: 13, last_input_tokens: null, context_limit_tokens: 512000,
    configured_context_limit_tokens: null, can_compact: false, events: [
    { seq: 13, ts: 100, member_id: 'dev', type: 'text_delta', data: { text: 'hello' } },
  ] });
  assert.equal((await fetch(`${base}/members/unknown/stream`)).status, 404);
  const response = await fetch(`${base}/members/dev/reset-session`, { method: 'POST' });
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), { ok: true, member_id: 'dev', context_id: 'fresh' });
});

test("explicit bind and launchSeat share pane ownership across projects and generations", async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), "orch-pane-owner-"));
  let hub;
  t.after(async () => {
    await hub?.stop();
    await rm(dir, { recursive: true, force: true, maxRetries: 6 });
  });
  const registryPath = path.join(dir, "registry.json");
  const projects = await Promise.all([project(dir, "alpha"), project(dir, "beta")]);
  await writeFile(registryPath, JSON.stringify({ version: 1, projects }));
  let instance = { process_id: 123, instance_generation: "before" };
  const pane = { id: 7, pane_id: 7, window_id: 1, task_state: "idle", active: true, agent: { kind: "pi" } };
  const pebrelRunner = (argv) => ({ ok: true, result: argv.includes("snapshot")
    ? { ...instance, windows: [{ id: 1, tabs: [{ index: 0, panes: [pane] }] }] }
    : { ...instance, panes: [pane] } });
  hub = await orchFixture.hub({ registryPath, pebrelRunner, projectOptions: {
    enablePebrel: false, pebrelListFn: () => ({ ok: true, result: { ...instance, panes: [pane] } }),
  } });
  const url = (id, route) => `${hub.meta.url}/api/projects/${id}/${route}`;
  const requests = ["alpha", "beta"].map((id) => send(url(id, "mount")));
  assert.deepEqual((await Promise.all(requests)).map((res) => res.status), [200, 200]);
  const teamStart = send(url("alpha", "start"), { coordinator_pane_id: 7, spawn_coordinator: false });
  const same = send(url("alpha", "members/other/bind"), { pane_id: 7 });
  const other = send(url("beta", "members/lead/bind"), { pane_id: 7 });
  const [started, direct, across] = await Promise.all([teamStart, same, other]);
  const launch = await started.json();
  assert.equal(launch.ok, true, JSON.stringify(launch));
  assert.equal(Number(launch.coordinator.bound) + Number(direct.ok) + Number(across.ok), 1);
  const members = async () => (await Promise.all(projects.map(({ id }) => fetch(url(id, "members")).then((res) => res.json())))).flatMap((r) => r.members);
  const firstOwners = (await members()).filter((m) => m.pane_id === 7);
  assert.equal(firstOwners.length, 1);
  assert.equal(firstOwners[0].pebrel_process_id, 123);
  assert.equal(firstOwners[0].pebrel_generation, "before");
  instance = { process_id: 456, instance_generation: "after" };
  const stale = await send(url("alpha", "members"), { id: "stale", pane_id: 7, pebrel_process_id: 123, pebrel_generation: "before" });
  assert.equal(stale.status, 409);
  assert.equal((await stale.json()).error, "stale_pebrel_instance");
  assert.equal((await members()).filter((m) => m.pane_id === 7).length, 0);
  assert.equal((await send(url("beta", "members/lead/bind"), { pane_id: 7 })).status, 200);
  const newOwners = (await members()).filter((m) => m.pane_id === 7);
  assert.equal(newOwners.length, 1);
  assert.equal(newOwners[0].pebrel_process_id, 456);
  assert.equal(newOwners[0].pebrel_generation, "after");
});

test("shared claims prevent collisions across independent runtime hosts", async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), "orch-shared-"));
  const claimsDir = path.join(dir, "owners");
  const mounts = [new ProjectMounts({ claimsDir }), new ProjectMounts({ claimsDir })];
  t.after(async () => {
    await Promise.all(mounts.map((mount) => mount.stop()));
    await rm(dir, { recursive: true, force: true, maxRetries: 6 });
  });
  const contexts = await Promise.all(mounts.map(async (mount, index) => {
    const id = `project-${index}`;
    const info = await project(dir, id);
    return mount.mount(id, { ...info, origin: "http://127.0.0.1:33333", options: { enablePebrel: false,
      pebrelListFn: () => ({ ok: true, result: { process_id: 1, instance_generation: "test", panes: [] } }),
    } });
  }));
  for (const { store } of contexts) store.paneOwnership.observe({ process_id: 1, instance_generation: "test" });
  contexts[0].store.upsertMember({ id: "one", pane_id: 8 });
  assert.throws(() => contexts[1].store.upsertMember({ id: "two", pane_id: 8 }), { code: "pane_already_bound" });
  contexts[0].store.stopMember("one");
  assert.equal(contexts[1].store.upsertMember({ id: "two", pane_id: 8 }).pane_id, 8);
});

test("WSL ensure reuses matching hosts and replaces stale code once under contention", { skip: process.platform !== "linux" }, async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), "orch-host-upgrade-"));
  const key = "0123456789abcdef";
  const metadata = path.join(home, ".cache", "pebrel-orch", "hosts", key, "host.json");
  const skill = path.join(home, "skill");
  const script = path.join(skill, "v2", "wsl-host.mjs");
  const hostDir = path.dirname(metadata);
  const replaceWithLegacyHost = async (payload) => {
    for (const name of await readdir(hostDir)) {
      if (name.startsWith("host.g.")) await rm(path.join(hostDir, name), { force: true });
    }
    await writeFile(metadata, JSON.stringify(payload));
  };
  t.after(async () => {
    const record = readHostMetadata(metadata)?.record;
    if (record) {
      const command = `/proc/${record.pid}/cmdline`;
      const isOurHost = async () => (await readFile(command, "utf8").catch(() => "")).split("\0")[3] === metadata;
      if (await isOurHost()) {
        process.kill(record.pid, "SIGTERM");
        for (let attempt = 0; attempt < 60 && await isOurHost(); attempt++) await delay(50);
        assert.equal(await isOurHost(), false, "fixture WSL Host did not exit");
      }
    }
    await rm(home, { recursive: true, force: true });
  });
  await cp(new URL("../", import.meta.url), skill, { recursive: true });
  const ensure = async () => {
    const { stdout } = await promisify(execFile)(process.execPath, [script, "ensure", key, path.join(home, "claims")], {
      env: orchFixture.childEnv({ home }), timeout: 9000,
    });
    return JSON.parse(stdout.trim().split("ORCH_WSL_HOST=").at(-1));
  };
  const health = host => fetch(`${host.url}/host`, {
    headers: { Authorization: `Bearer ${host.token}` }, signal: AbortSignal.timeout(1000),
  }).then(res => res.json());
  const first = await ensure();
  assert.match(first.fingerprint, /^[a-f0-9]{64}$/);
  assert.equal((await health(first)).version, first.version);
  assert.deepEqual(await ensure(), first);
  await appendFile(path.join(skill, "v2", "orch-daemon.mjs"), "\n// upgraded routes\n");
  const [second, concurrent] = await Promise.all([ensure(), ensure()]);
  assert.deepEqual(second, concurrent);
  assert.notEqual(second.pid, first.pid);
  assert.notEqual(second.fingerprint, first.fingerprint);
  assert.equal((await health(second)).fingerprint, second.fingerprint);
  await assert.rejects(health(first));
  await replaceWithLegacyHost({ ...second, version: "old" });
  const third = await ensure();
  assert.notEqual(third.pid, second.pid);
  assert.equal(third.version, first.version);
  assert.equal(readHostMetadata(metadata)?.source, "gen");
  const { version, fingerprint, ...legacy } = third;
  await replaceWithLegacyHost(legacy);
  const upgraded = await ensure();
  assert.notEqual(upgraded.pid, third.pid);
  assert.equal(upgraded.version, version);
  assert.equal(upgraded.fingerprint, fingerprint);
  assert.equal(readHostMetadata(metadata)?.source, "gen");
  assert.deepEqual(await ensure(), upgraded);

  let previous = upgraded;
  for (const file of ["collaboration.mjs", "headless-guard.mjs"]) {
    await appendFile(path.join(skill, "v2", file), "\n// same-version update\n");
    const next = await ensure();
    assert.notEqual(next.fingerprint, previous.fingerprint, file);
    assert.notEqual(next.pid, previous.pid, file);
    previous = next;
  }
});

test("one guest Host mounts two Linux SQLite databases and survives client reattachment", { skip: process.platform !== "linux" }, async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), "orch-wsl-host-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const host = await startWslHost({ options: { enablePebrel: false } });
  t.after(() => host.stop());
  const { url, token } = host.meta;
  const projects = await Promise.all([project(dir, "a"), project(dir, "b")]);
  await Promise.all(projects.map(async (item) => {
    const mount = () => send(`${url}/host/mount`, item, token).then((res) => res.json());
    const first = await mount();
    assert.equal(first.ok, true, JSON.stringify(first));
    assert.equal(first.pid, process.pid);
    assert.match(first.db_path, /state\.sqlite$/);
    await send(`${first.url}/members`, { id: item.id }, first.token);
    const attached = await mount();
    assert.equal(attached.already_running, true);
    const response = await fetch(`${attached.url}/members`, { headers: { Authorization: `Bearer ${attached.token}` } }).then((res) => res.json());
    assert.deepEqual(response.members.map((member) => member.id), [item.id]);
  }));
  const invalid = await send(`${url}/host/mount`, { id: "foreign", root: "C:\\repo", bus: "C:\\repo\\bus" }, token);
  assert.equal(invalid.status, 400);
});

test('PATCH /members/:id hot-updates context_limit_tokens online and offline', async t => {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'orch-limit-patch-'));
  const registryPath = path.join(dir, 'registry.json');
  const hostDir = path.join(dir, 'pi-runtime');
  await mkdir(hostDir);
  let hub;
  const opened = [];
  const host = await startAgentRuntimeHost({ dir: hostDir, createSession: ({ target }) => ({
    target, id: target.member_id, ready: async () => { opened.push(target.member_id); }, close: async () => {},
    snapshot: () => ({ id: target.member_id, target, pane: { ...target, task_state: 'idle', agent: { session_id: 'ctx' } } }),
  }) });
  t.after(async () => { await hub?.stop(); await host.stop(); await rm(dir, { recursive: true, force: true, maxRetries: 6 }); });
  await writeFile(path.join(hostDir, 'host.json'), JSON.stringify(host.meta));
  const rosterWithApprover = JSON.stringify({ members: [
    { id: 'lead', role: 'lead', cli: 'pi', is_coordinator: true, rpc: true },
    { id: 'approver', role: 'approver', cli: 'pi', is_approver: true, rpc: true },
  ] });
  const online = await project(dir, 'online', rosterWithApprover);
  const offline = await project(dir, 'offline', rosterWithApprover);
  const guest = { ...await project(dir, 'guest', rosterWithApprover), runtime: 'wsl',
    wsl: { distro: 'Mock', linux_root: '/guest' } };
  await writeFile(registryPath, JSON.stringify({ version: 1, projects: [online, offline, guest] }));
  hub = await orchFixture.hub({ registryPath, projectOptions: { enablePebrel: false } });
  const base = id => `${hub.meta.url}/api/projects/${id}`;
  const patch = async (id, member, body) => {
    const response = await fetch(`${base(id)}/members/${member}`, { method: 'PATCH',
      headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
    return { status: response.status, body: await response.json() };
  };
  const mounted = await send(`${base('online')}/mount`, {});
  assert.equal(mounted.status, 200, await mounted.text());
  const chat = await send(`${base('online')}/threads`, { title: 'limit-check', members: ['lead'] }).then(r => r.json());
  assert.deepEqual(chat.started_members, ['lead'], JSON.stringify(chat));

  // Online daemon: hot update without restart or a new runtime session.
  const sessionsBefore = opened.length;
  let res = await patch('online', 'lead', { context_limit_tokens: 256000 });
  assert.equal(res.status, 200, JSON.stringify(res.body));
  assert.equal(res.body.ok, true);
  assert.equal(res.body.restarted, false);
  assert.equal(res.body.member.configured_context_limit_tokens, 256000);
  assert.equal(res.body.member.context_limit_tokens, 256000);
  assert.equal(opened.length, sessionsBefore);
  let team = JSON.parse(await readFile(path.join(online.bus, 'team.json'), 'utf8'));
  assert.equal(team.members.find(m => m.id === 'lead').context_limit_tokens, 256000);
  assert.equal(team.members.find(m => m.id === 'lead').pending_agent, undefined);
  let members = await fetch(`${base('online')}/members`).then(r => r.json());
  assert.equal(members.members.find(m => m.id === 'lead').configured_context_limit_tokens, 256000);
  const stream = await fetch(`${base('online')}/members/lead/stream`);
  assert.equal(stream.status, 200);
  const page = await stream.json();
  assert.equal(page.configured_context_limit_tokens, 256000);
  assert.equal(page.context_limit_tokens, 256000);
  res = await patch('online', 'lead', { context_limit_tokens: null });
  assert.equal(res.status, 200);
  assert.equal(res.body.member.configured_context_limit_tokens, null);
  team = JSON.parse(await readFile(path.join(online.bus, 'team.json'), 'utf8'));
  assert.equal(Object.hasOwn(team.members.find(m => m.id === 'lead'), 'context_limit_tokens'), false);

  // Combined channel + limit applies both in one mutation; channel-only stays compatible.
  res = await patch('online', 'lead', { channel: 'rpc', context_limit_tokens: 128000 });
  assert.equal(res.status, 200, JSON.stringify(res.body));
  assert.equal(res.body.member.configured_context_limit_tokens, 128000);
  assert.deepEqual(res.body.member.supported_channels, ['rpc', 'pty']);
  res = await patch('online', 'lead', { channel: 'rpc' });
  assert.equal(res.status, 200, JSON.stringify(res.body));
  assert.deepEqual(res.body.member.supported_channels, ['rpc', 'pty']);

  // Approver protection and invalid input.
  res = await patch('online', 'approver', { context_limit_tokens: 128000 });
  assert.equal(res.status, 409);
  assert.equal(res.body.error, 'approver_protected');
  const beforeOnline = await readFile(path.join(online.bus, 'team.json'), 'utf8');
  for (const bad of [0, -1, 1.5, '512K']) {
    res = await patch('online', 'lead', { context_limit_tokens: bad });
    assert.equal(res.status, 400, String(bad));
    assert.equal(res.body.error, 'invalid_context_limit_tokens');
  }
  res = await patch('online', 'lead', {});
  assert.equal(res.status, 400);
  assert.equal(res.body.error, 'invalid_request');
  res = await patch('online', 'lead', { channel: 'bogus', context_limit_tokens: 999999 });
  assert.equal(res.status, 400);
  assert.equal(res.body.error, 'unsupported_channel');
  assert.equal(await readFile(path.join(online.bus, 'team.json'), 'utf8'), beforeOnline);

  // Offline project: atomic team.json write and offline projection.
  res = await patch('offline', 'lead', { context_limit_tokens: 512000 });
  assert.equal(res.status, 200, JSON.stringify(res.body));
  assert.equal(res.body.ok, true);
  assert.equal(res.body.restarted, false);
  assert.equal(res.body.member.configured_context_limit_tokens, 512000);
  assert.equal(res.body.member.context_limit_tokens, 512000);
  team = JSON.parse(await readFile(path.join(offline.bus, 'team.json'), 'utf8'));
  assert.equal(team.members.find(m => m.id === 'lead').context_limit_tokens, 512000);
  res = await patch('offline', 'lead', { context_limit_tokens: null });
  assert.equal(res.status, 200);
  assert.equal(res.body.member.configured_context_limit_tokens, null);
  team = JSON.parse(await readFile(path.join(offline.bus, 'team.json'), 'utf8'));
  assert.equal(Object.hasOwn(team.members.find(m => m.id === 'lead'), 'context_limit_tokens'), false);
  res = await patch('offline', 'approver', { context_limit_tokens: 512000 });
  assert.equal(res.status, 409);
  assert.equal(res.body.error, 'approver_protected');
  res = await patch('offline', 'ghost', { context_limit_tokens: 512000 });
  assert.equal(res.status, 404);
  assert.equal(res.body.error, 'member_not_found');
  const beforeOffline = await readFile(path.join(offline.bus, 'team.json'), 'utf8');
  res = await patch('offline', 'lead', { context_limit_tokens: -1 });
  assert.equal(res.status, 400);
  assert.equal(await readFile(path.join(offline.bus, 'team.json'), 'utf8'), beforeOffline);

  // WSL project without a bus path cannot be written through 9P while offline.
  hub.registry.projects.find(p => p.id === 'guest').bus = undefined;
  res = await patch('guest', 'lead', { context_limit_tokens: 512000 });
  assert.equal(res.status, 503);
  assert.equal(res.body.error, 'wsl_daemon_offline_9p_unavailable');
});
