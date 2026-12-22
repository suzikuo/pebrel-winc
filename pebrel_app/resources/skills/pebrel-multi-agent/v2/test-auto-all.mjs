import assert from "node:assert/strict";
import test from "node:test";
import { ProjectAgentSessions } from "./project-agent-sessions.mjs";
import { resolveTeamRole } from "./team.mjs";
import { evaluateRedlines } from './redlines.mjs';
import { AgentRuntimeHostClient, startAgentRuntimeHost, hostIdentity } from './agent-runtime-host.mjs';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

useOrchTestFixture();

test('auto-all filters each statement without masking later system guards', () => {
  for (const [command, expected] of [
    ['git push --force origin main', 'R1'], ['git push origin +HEAD:main', 'R1'],
    ['git push origin main', null], ['git push -f origin feature', null],
    ['rm -rf ../old', null], ['echo ok > ../other', null], ['echo "open', null],
    ['rm -rf ../old; sudo true', 'R4'], ['cat ~/.ssh/id_rsa', 'R3'], ['mkfs.ext4 /dev/example', 'R4'],
  ]) {
    const result = evaluateRedlines({ command }, null, { autoAll: true });
    assert.equal(result.redline_id ?? null, expected, command);
  }
  assert.equal(evaluateRedlines({ command: 'echo "open' }).redline_id, 'R0_PARSE');
});

test('stale host metadata retires the authenticated host', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'agent-upgrade-'));
  const host = await startAgentRuntimeHost({ dir });
  t.after(async () => { await host.stop(); fs.rmSync(dir, { recursive: true, force: true }); });
  const client = new AgentRuntimeHostClient(dir, dir);
  assert.match(hostIdentity.fingerprint, /^[a-f0-9]{64}$/);
  fs.writeFileSync(path.join(dir, 'host.json'), JSON.stringify(host.meta));
  assert.equal((await client.command('list')).ok, true);
  assert.equal(client.meta.fingerprint, hostIdentity.fingerprint);
  fs.writeFileSync(path.join(dir, 'host.json'), JSON.stringify({ ...host.meta, fingerprint: undefined }));
  await new AgentRuntimeHostClient(dir, dir).command('list');
  await assert.rejects(fetch(`${host.meta.url}/health`));
  // An invalid member stops before any CLI launch, but exercises a real replacement process.
  const replacement = new AgentRuntimeHostClient(dir, dir);
  try {
    const result = await replacement.command('start');
    assert.equal(result.error, 'invalid_member_identity');
    assert.notEqual(replacement.meta.url, host.meta.url);
    assert.equal(replacement.meta.fingerprint, hostIdentity.fingerprint);
  } finally {
    const meta = replacement.meta;
    if (meta) await fetch(`${meta.url}/health`, { method: 'DELETE', headers: { Authorization: `Bearer ${meta.token}` } });
  }
});
test("team launch and runtime session selection agree on ACP defaults and explicit PTY", () => {
  for (const [cli, transport, expected] of [
    ["agy", undefined, true], ["antigravity", undefined, true], ["opencode", undefined, true],
    ["agy", "pty", false], ["qodercli", undefined, true], ["qodercli", "acp", true], ["qodercli", "pty", false],
    ["pi", undefined, false], ["pi", "rpc", true],
  ]) {
    const member = { id: "worker", cli, transport };
    const team = { members: [member] };
    const sessions = new ProjectAgentSessions({ readTeam: () => team, store: { getMember: () => member }, client: {} });
    assert.equal(sessions.wantsRpc(member.id), expected, cli);
    assert.equal(resolveTeamRole(team, member.id).adapter_host, expected, cli);
  }
});
