import { setTimeout as delay } from "node:timers/promises";
import fs from "node:fs";
import path from "node:path";
import { buildMemberArgs, getCli, isTuiReady, normalizeCliName, prepareWorkerAgent } from "../scripts/cli-catalog.mjs";
import { writeMcpConfigFile } from "./orch.mjs";
import { isWsl, wrapWslTabCommand, wslDistro } from "./wsl-env.mjs";
import { memberOperationError, paneIdentity } from "./member-quota.mjs";
import { uniquePaneIds } from "./pebrel-agent-session.mjs";
import { samePaneBinding } from "./runtime-pane-binding.mjs";

export function settled(pane) {
  return pane && !pane.exited && !pane.rpc_paused && !pane.rpc_waiting_input &&
    ["idle", "finished", "failed"].includes(String(pane.task_state).toLowerCase()) && !pane.agent?.attention_kind;
}

export function bindingMatches(member, scan, pane) {
  if (member.pane_id === null) return Boolean(pane?.rpc_session && pane.member_id === (member.member_id ?? member.id));
  return pane && !pane.ambiguous && Number(pane.pane_id) === member.pane_id &&
    (member.window_id == null || pane.window_id === member.window_id) &&
    (member.pebrel_generation == null || scan.instance_generation === member.pebrel_generation) &&
    (member.pebrel_process_id == null || scan.process_id === member.pebrel_process_id);
}

// A successful send acknowledges input, so recheck the session before assigning its seat.
export async function verifyMemberCandidate(candidate, scan, rpcSessions) {
  if (candidate.rpc_session && candidate.pane_id === null) {
    const session = await rpcSessions.candidateSnapshot(candidate.member_id, null, candidate.rpc_session);
    if (session.pane.exited || session.target.member_id !== candidate.member_id || paneIdentity(session.pane) !== paneIdentity(candidate)) {
      throw memberOperationError('stale_member_candidate');
    }
    return;
  }
  const response = await scan();
  const runtime = response?.result;
  if (!response?.ok || !Array.isArray(runtime?.panes)) throw memberOperationError("member_runtime_unavailable", 503);
  if (runtime.instance_generation !== candidate.pebrel_generation) throw memberOperationError("stale_runtime_generation");
  let pane = uniquePaneIds(runtime.panes).get(candidate.pane_id);
  if (!pane || pane.exited) throw memberOperationError("member_candidate_exited", 502);
  if (!bindingMatches(candidate, runtime, pane)) throw memberOperationError("stale_member_candidate");
  if (candidate.rpc_candidate) {
    const session = await rpcSessions.candidateSnapshot(candidate.member_id, candidate.pane_id, candidate.rpc_session);
    if (session.target.member_id !== candidate.member_id || !samePaneBinding(candidate, session.target)) {
      throw memberOperationError("stale_member_candidate");
    }
    pane = session.pane;
  }
  if (!pane || pane.exited || pane.task_state === "exited") throw memberOperationError("member_candidate_exited", 502);
  if (pane.task_state === "failed") throw memberOperationError("member_candidate_failed", 502);
  if (!paneIdentity(pane) || paneIdentity(pane) !== paneIdentity(candidate)) throw memberOperationError("stale_member_candidate");
}

export async function launchMemberAgent({ member, target, key, current, root, bus, group, openTab, scan, readViewport,
    close, rpcSessions, useRpc, mcpReady, recordCandidate, timeout = 25_000, poll = delay }) {
  const configuration = target ?? member;
  const cli = normalizeCliName(configuration.cli);
  const entry = getCli(cli);
  if (!entry?.acp && !entry?.mcp?.config_flag && !entry?.mcp?.extension_flag) throw memberOperationError("switch_cli_unavailable", 400);
  const cwd = path.resolve(member.worktree || root);
  if (!fs.existsSync(cwd)) throw memberOperationError("member_worktree_unavailable");
  const supportsAdapter = rpcSessions?.supportsCli ? rpcSessions.supportsCli(cli) : (cli === "pi" || Boolean(entry?.acp));
  const rpc = (target?.channel ? target.channel !== "pty" : useRpc) && rpcSessions && supportsAdapter ? rpcSessions : null;
  if (target?.channel && target.channel !== "pty" && !rpc) throw memberOperationError("member_runtime_unavailable", 503);
  let argv = [];
  let tabCwd = cwd;
  if (!rpc) {
    const mcpConfig = (entry?.mcp?.config_flag || entry?.mcp?.extension_flag)
      ? writeMcpConfigFile(bus, member.id, { transport: "stdio", registration: entry.mcp.registration, sessionKey: key })
      : null;
    prepareWorkerAgent(cli, member.id);
    argv = buildMemberArgs({ ...configuration, cli, id: member.id }, { addDirs: [bus], mcpConfig });
    if (isWsl()) {
      const wrapped = wrapWslTabCommand(argv, { distro: wslDistro(), cwd });
      argv = wrapped.argv;
      tabCwd = wrapped.tabCwd;
    }
  }
  if (!current()) throw memberOperationError("stale_member_action");
  const created = rpc ? null : await openTab({ argv, cwd: tabCwd, group });
  const pane_id = rpc ? null : Number(created?.result?.action?.pane_id);
  const window_id = rpc ? null : Number(created?.result?.action?.window_id);
  const pebrel_generation = created?.result?.snapshot?.instance_generation;
  const pebrel_process_id = created?.result?.snapshot?.process_id;
  const receipt = { pane_id, window_id, pebrel_generation, pebrel_process_id, rpc_session: null,
    configuration: { cli, model: configuration.model, channel: configuration.channel, mode: configuration.mode, effort: configuration.effort } };
  if (!rpc && (!created?.ok || !Number.isSafeInteger(pane_id) || pane_id <= 0)) throw memberOperationError("agent_launch_failed", 502);
  try {
    if (!rpc && (!pebrel_generation || !Number.isSafeInteger(window_id) || window_id <= 0)) throw memberOperationError("agent_launch_unverified");
    receipt.member_id = member.id;
    recordCandidate(receipt);
    if (rpc) {
      const session = await rpc.startCandidate({ ...member, ...receipt, ...receipt.configuration }, cwd, key);
      receipt.rpc_session = session.id;
      recordCandidate(receipt);
    }
    const deadline = Date.now() + timeout;
    do {
      if (!current()) throw memberOperationError("stale_member_action");
      const result = rpc ? null : await scan();
      const info = result?.result;
      if (result?.ok && info?.instance_generation && info.instance_generation !== pebrel_generation) {
        throw memberOperationError("stale_runtime_generation");
      }
      const pane = info?.instance_generation === pebrel_generation && info?.panes?.find((item) =>
        Number(item.pane_id) === pane_id && item.window_id === window_id);
      if (pane?.exited || pane?.task_state === "failed") throw memberOperationError("agent_exited_during_startup", 502);
      if (rpc) {
        const session = await rpc.candidateSnapshot(member.id, pane_id, receipt.rpc_session);
        if (session.pane.exited) throw memberOperationError("agent_exited_during_startup", 502);
        if (settled(session.pane) && !session.paused && mcpReady()) return { ...receipt, ...session.pane, rpc_session: session.id, rpc_candidate: true };
      } else if (pane && settled(pane) && paneIdentity(pane) && normalizeCliName(pane.agent.kind) === cli) {
        const screen = await readViewport(pane);
        if (/\b(?:failed to (?:start|connect to|load) (?:the )?MCP|MCP (?:server )?(?:unavailable|failed))\b/i.test(screen ?? "")) {
          throw memberOperationError("member_mcp_unavailable", 502);
        }
        if (isTuiReady(cli, screen) && mcpReady()) return { ...receipt, ...pane };
      }
      if (Date.now() >= deadline) break;
      await poll(300);
    } while (true);
    throw memberOperationError(mcpReady() ? "agent_ready_timeout" : "member_mcp_unavailable", 504);
  } catch (error) {
    // Let generation-aware cleanup discard the candidate after a failed launch.
    await close(receipt).catch(() => {});
    throw error;
  }
}
