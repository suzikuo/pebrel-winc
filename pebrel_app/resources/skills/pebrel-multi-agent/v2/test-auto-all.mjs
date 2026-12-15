import assert from "node:assert/strict";
import test from "node:test";
import { AttentionDispatcher } from "./attention-dispatcher.mjs";
import { ResidentApprover } from "./approver.mjs";
import { ProjectAgentSessions } from "./project-agent-sessions.mjs";
import { resolveTeamRole } from "./team.mjs";

function fixture(mode, verified = true) {
  const approver = new ResidentApprover({ mode });
  const verdicts = [], keys = [], delays = [], evaluations = [];
  let scheduled;
  let text = "Unrecognized permission request\n> Allow once";
  const dispatcher = new AttentionDispatcher({
    currentMode: () => mode,
    getMembers: () => [{ id: "dev", cli: "agy", pane_id: 1 }],
    paneRead: async () => text,
    evaluate: ({ req }) => {
      evaluations.push(req);
      return approver.evaluate(req);
    },
    onVerdict: (verdict) => verdicts.push(verdict),
    sendKey: async (...args) => { keys.push(args); return { ok: true }; },
    verifyLeftAttention: async () => ({ verified }),
    setTimer: (cb, ms) => { delays.push(ms); scheduled = cb; return 1; },
    clearTimer: () => { scheduled = null; },
    halfFrameRetries: mode === "auto-all" ? 2 : 0,
  });
  async function snapshot(seq, pane = {}) {
    dispatcher.onPaneSnapshot(new Map([[1, { pane_id: 1, task_state: "attention", state_change_seq: seq, ...pane }]]));
    const run = scheduled;
    scheduled = null;
    run?.();
    await new Promise((resolve) => setImmediate(resolve));
  }
  return { dispatcher, snapshot, keys, delays, evaluations, verdicts, screen(value) { text = value; } };
}

test("unknown screens use the approver, with no debounce or half-frame wait for auto-all", async () => {
  for (const mode of ["auto-all", "smart", "manual", "auto-safe"]) {
    const f = fixture(mode);
    await f.snapshot(1);
    assert.equal(f.evaluations.length, 1);
    assert.equal(f.evaluations[0].kind, "unknown");
    if (mode === "auto-all") {
      assert.deepEqual(f.delays, [0]);
      assert.equal(f.verdicts[0].rule, "auto-all-pass");
      assert.equal(f.keys.length, 1);
    } else {
      assert.equal(f.verdicts[0].decision, "escalate");
      assert.equal(f.keys.length, 0);
    }
  }
});

test("an unverified Enter is reported once until the pane leaves attention", async () => {
  const f = fixture("auto-all", false);
  await f.snapshot(1);
  await f.snapshot(2);
  assert.equal(f.keys.length, 1);
  assert.equal(f.verdicts.length, 1);
  assert.equal(f.verdicts[0].rule, "auto_allow_unverified");
  assert.match(f.verdicts[0].summary_zh, /停止自动按键/);
  await f.snapshot(3, { task_state: "running" });
  await f.snapshot(4);
  assert.equal(f.keys.length, 2);
});

test('PTY allow waits 3000ms, retries only the same prompt once and escalates failures', async () => {
  for (const outcome of ['changed', 'success', 'stuck', 'manual']) {
    const f = fixture('auto-all');
    const prompt = 'Permission Required\nTool: Bash\nCommand: git status\n> Yes';
    f.screen(prompt);
    f.dispatcher.readPaneSeq = async () => 1;
    f.dispatcher.verifyLeftAttention = async (_pane, _window, _seq, timeout) => {
      assert.equal(timeout, 3000);
      if (outcome === 'changed') f.screen(prompt.replace('status', 'diff'));
      if (outcome === 'manual') f.dispatcher.currentMode = () => 'manual';
      return { verified: outcome === 'success' && f.keys.length === 2, still_attention: true };
    };
    await f.snapshot(1);
    assert.equal(f.keys.length, ['changed', 'manual'].includes(outcome) ? 1 : 2, outcome);
    assert.equal(f.verdicts[0].decision, outcome === 'success' ? 'allow' : 'escalate');
  }
});

test("structured requests never enter the screen path and hard redlines never send Enter", async () => {
  const f = fixture("auto-all");
  await f.snapshot(1, { rpc_session: "structured" });
  assert.deepEqual(f.delays, []);
  f.screen("Permission Required\nTool: Bash\nCommand: git push --force origin main\n> Yes");
  await f.snapshot(2);
  assert.equal(f.verdicts[0].hard_deny, true);
  assert.deepEqual(f.keys, []);
});

test("team launch and runtime session selection agree on ACP defaults and explicit PTY", () => {
  for (const [cli, transport, expected] of [
    ["agy", undefined, true], ["antigravity", undefined, true], ["opencode", undefined, true],
    ["agy", "pty", false], ["qodercli", undefined, false], ["qodercli", "acp", false],
    ["pi", undefined, false], ["pi", "rpc", true],
  ]) {
    const member = { id: "worker", cli, transport };
    const team = { members: [member] };
    const sessions = new ProjectAgentSessions({ readTeam: () => team, store: { getMember: () => member }, client: {} });
    assert.equal(sessions.wantsRpc(member.id), expected, cli);
    assert.equal(resolveTeamRole(team, member.id).adapter_host, expected, cli);
  }
});
