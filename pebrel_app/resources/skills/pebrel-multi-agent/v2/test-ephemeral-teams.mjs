import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

const cli = fileURLToPath(new URL('./orch.mjs', import.meta.url));
const teams = '/api/ephemeral-teams';

async function fixture(t) {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'ephemeral-test-'));
  const registryPath = path.join(cwd, 'registry.json');
  const unsafe = [];
  const sent = [];
  const panes = [11, 12, 13].map(pane_id => ({ pane_id, window_id: 7, task_state: 'idle', agent: { kind: 'pi' } }));
  let delivered = Promise.withResolvers();
  const hub = await orchFixture.hub({ port: 0, registryPath, quiet: true,
    pebrelRunner: args => { unsafe.push(args); return { ok: false }; },
    projectOptions: {
      pebrelListFn: () => ({ ok: true, result: { process_id: 25, instance_generation: 'mock', panes } }),
      pebrelReadFn: () => unsafe.push('read'),
      pebrelReadViewportFn: () => unsafe.push('viewport'),
      pebrelPaneCloseFn: () => unsafe.push('close'),
      pebrelSendFn: (pane, window, text) => {
        sent.push({ pane, window, text });
        delivered.resolve();
        delivered = Promise.withResolvers();
        return { ok: true };
      },
    },
  });
  t.after(async () => {
    await hub.stop();
    fs.rmSync(cwd, { recursive: true, force: true });
    assert.deepEqual(unsafe, []);
  });
  async function api(route, method = 'GET', data, expected = 200) {
    const response = await fetch(hub.meta.url + route, { method, body: JSON.stringify(data),
      headers: { authorization: `Bearer ${hub.hubToken}`, 'content-type': 'application/json' } });
    const result = await response.json();
    assert.equal(response.status, expected, JSON.stringify(result));
    return result;
  }
  async function untilSent(n) {
    while (sent.length < n) await delivered.promise;
  }
  return { hub, api, cwd, registryPath, panes, sent, untilSent };
}

test('temporary PTYs use private storage, exclusive bindings and safe unmount', async t => {
  const { hub, api, cwd, registryPath } = await fixture(t);
  await api(teams, 'POST', { panes: [] }, 400);
  const { project, project_id: id } = await api(teams, 'POST', { name: '互审', panes: [{ pane_id: 11, cwd }] });
  assert.equal(project.ephemeral, true);
  assert.equal(project.root, path.join(os.tmpdir(), 'pebrel-ephemeral', id));
  assert.equal(project.bus, path.join(project.root, '.agent-bus'));
  assert.equal(fs.existsSync(path.join(cwd, '.agent-bus')), false);
  const team = () => JSON.parse(fs.readFileSync(path.join(project.bus, 'team.json'), 'utf8'));
  assert.equal(team().ephemeral, true);
  assert.equal(team().max_rounds, 3);
  assert.deepEqual(team().members.map(m => [m.id, m.pane_id, m.window_id, m.transport]), [['pane-1', 11, 7, 'pty']]);
  assert.equal((await api('/api/projects')).projects.find(p => p.id === id).ephemeral, true);
  assert.equal(fs.readFileSync(registryPath, 'utf8').includes(id), false);
  const base = `/api/projects/${id}`;
  const edit = `${teams}/${id}/panes`;
  await api(edit, 'POST', { panes: [{ pane_id: 12, label: 'review' }] });
  assert.equal((await api(base + '/members')).members.find(m => m.id === 'review').pane_id, 12);
  await api(teams, 'POST', { panes: [{ pane_id: 13 }, { pane_id: 12 }] }, 409);
  assert.equal(hub.registry.projects.length, 1);
  await api(edit, 'POST', { action: 'unbind', pane_id: 12 });
  assert.equal(team().members.length, 1);
  assert.equal((await api(base + '/members')).members.length, 1);
  await api(base + '/stop', 'POST', {}, 409);
  const health = project.daemon.url + '/health';
  assert.equal((await fetch(health)).status, 200);
  await api(`${teams}/${id}`, 'DELETE');
  assert.equal((await fetch(health)).status, 404);
  assert.equal(fs.existsSync(project.root), false);
  assert.equal(hub.registry.projects.length, 0);
  assert.equal(hub.registry.daemons.length, 0);
  const next = await api(teams, 'POST', { panes: [{ pane_id: 11 }, { pane_id: 12 }, { pane_id: 13 }] });
  await hub.stop();
  assert.equal(fs.existsSync(next.project.root), false);
  assert.deepEqual(fs.readdirSync(path.join(cwd, 'pane-owners')), []);
});

test('temporary chat sends only to idle peers, accepts CLI replies and pauses until a human speaks',
  { timeout: 15000 }, async t => {
    const { api, panes, sent, untilSent, cwd } = await fixture(t);
    const { project, project_id: id } = await api(teams, 'POST', { max_rounds: 2,
      panes: [{ pane_id: 11 }, { pane_id: 12 }] });
    const base = `/api/projects/${id}`;
    const send = (from_id, body, to_id = 'all') => api(base + '/messages', 'POST', { from_id, body, to_id });
    const history = async () => (await api(base + '/threads/general/messages')).messages;
    panes[1].task_state = 'running';
    await send('human', '请讨论', 'pane-1');
    await untilSent(1);
    assert.equal(sent[0].pane, 11);
    assert.equal(sent[0].window, 7);
    assert.ok(sent[0].text.includes('请讨论'));
    assert.ok(sent[0].text.endsWith(`node "${cli}" send --bus "${project.bus}" --from "pane-1" --to all --thread "general" --body "<你的回复>"`));
    assert.doesNotMatch(sent[0].text, /team_inbox|job_complete|submit_turn_artifact/);
    await promisify(execFile)(process.execPath, [cli, 'send', '--bus', project.bus, '--from', 'pane-1',
      '--to', 'all', '--thread', 'general', '--body', '第一轮'], { cwd, env: orchFixture.childEnv() });
    assert.equal(sent.length, 1);
    panes[1].task_state = 'idle';
    await untilSent(2);
    assert.equal(sent[1].pane, 12);
    assert.match(sent[1].text, /第一轮/);
    const capped = await send('pane-2', '第二轮');
    assert.deepEqual(JSON.parse(capped.message.receipts_json), {});
    await send('pane-1', '迟到的回复');
    const notices = (await history()).filter(m => m.from_id === 'system');
    assert.deepEqual(notices.map(m => m.body), ['已达 2 轮上限，等待你的插话或指令']);
    await send('human', '继续', 'pane-1');
    await untilSent(3);
    assert.match(sent[2].text, /继续/);
    await send('pane-1', '重新讨论');
    await untilSent(4);
    assert.match(sent[3].text, /重新讨论/);
    assert.deepEqual(sent.map(item => item.pane), [11, 12, 11, 12]);
  });
