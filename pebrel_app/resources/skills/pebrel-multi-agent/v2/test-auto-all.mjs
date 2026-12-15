import assert from "node:assert/strict";
import test from "node:test";
import { ProjectAgentSessions } from "./project-agent-sessions.mjs";
import { resolveTeamRole } from "./team.mjs";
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
