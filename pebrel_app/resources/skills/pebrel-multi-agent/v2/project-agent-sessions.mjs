import { AgentRuntimeHostClient } from "./agent-runtime-host.mjs";
import { hasAcp, normalizeCliName } from "../scripts/cli-catalog.mjs";

const ADAPTER_TRANSPORTS = new Set(["rpc", "acp"]);

export class ProjectAgentSessions {
  constructor({ dir, bus, store, readTeam, client = new AgentRuntimeHostClient(dir, bus) }) {
    this.client = client;
    this.store = store;
    this.readTeam = readTeam;
  }

  supportsCli(cli) {
    const norm = normalizeCliName(cli);
    return norm === "pi" || hasAcp(norm);
  }

  wantsRpc(memberId) {
    const seed = this.readTeam()?.members?.find((member) => member.id === memberId);
    if (!seed || !ADAPTER_TRANSPORTS.has(seed.transport)) return false;
    return this.supportsCli(this.store.getMember(memberId)?.cli ?? seed.cli);
  }

  async start(member, cwd, { previous } = {}) {
    if (!this.wantsRpc(member.id)) return null;
    return this.startCandidate(member, cwd, null, previous);
  }

  async startCandidate(member, cwd, key = null, previous = null) {
    const { id: member_id, pane_id, window_id, pebrel_process_id, pebrel_generation } = member;
    const cli = normalizeCliName(member.cli || this.store.getMember(member_id)?.cli || "pi");
    const prior = previous?.pebrel_generation ? {
      pane_id: previous.pane_id, window_id: previous.window_id,
      pebrel_process_id: previous.pebrel_process_id, pebrel_generation: previous.pebrel_generation,
    } : undefined;
    const result = await this.client.command("start", {
      member: { id: member_id, cli, model: member.model, mode: member.mode, effort: member.effort, session_key: key },
      target: { member_id, pane_id, window_id, pebrel_process_id, pebrel_generation }, cwd, previous: prior,
    });
    if (!result.ok) throw Object.assign(new Error(result.error), { code: result.error, status: 502 });
    return result.session;
  }

  valid(session) {
    const { target } = session;
    const member = this.store.getMember(target.member_id);
    return member?.pane_id === target.pane_id && member?.window_id === target.window_id
      && member?.pebrel_process_id === target.pebrel_process_id && member?.pebrel_generation === target.pebrel_generation;
  }

  async list() {
    if (!this.readTeam()?.members?.some((member) => ADAPTER_TRANSPORTS.has(member.transport))) return [];
    const { sessions = [] } = await this.client.command("list");
    return sessions.filter((session) => this.valid(session));
  }

  async decorate(panes) {
    const sessions = await this.list();
    const byPane = new Map(sessions.map((session) => [session.target.pane_id, session]));
    return panes.map((pane) => {
      const session = byPane.get(pane.pane_id);
      if (!session || pane.exited || (session.target.window_id != null && pane.window_id !== session.target.window_id)) return pane;
      return {
        ...pane,
        ...session.pane,
        window_id: pane.window_id,
        rpc_session: session.id,
        rpc_paused: session.paused,
        ...(session.pending_permissions?.length ? { rpc_pending_permissions: session.pending_permissions } : {}),
      };
    });
  }

  async command(memberId, action, input = {}) {
    const member = { id: memberId };
    const current = await this.client.command("snapshot", { member, pane_id: this.store.getMember(memberId)?.pane_id, since: input.since });
    if (!current.ok) return current;
    if (!this.valid(current.session)) return { ok: false, error: "stale_pane_binding" };
    if (input.id != null && input.id !== current.session.id) return { ok: false, error: "stale_agent_session" };
    if (action === "snapshot") return current;
    return this.client.command(action, { member, ...input, pane_id: current.session.target.pane_id, id: current.session.id });
  }

  async candidateSnapshot(memberId, paneId, id) {
    const current = await this.client.command("snapshot", { member: { id: memberId }, pane_id: paneId, id });
    if (!current.ok || current.session.id !== id || current.session.target.pane_id !== paneId) {
      throw Object.assign(new Error("stale_agent_session"), { code: "stale_agent_session" });
    }
    return current.session;
  }

  async candidateCommand(memberId, pane, action, input = {}) {
    return this.client.command(action, { member: { id: memberId }, pane_id: pane.pane_id, id: pane.rpc_session, ...input });
  }

  async close(memberId, { knownRpc = this.wantsRpc(memberId) } = {}) {
    if (!knownRpc) return;
    const current = await this.command(memberId, "snapshot");
    if (current.ok) await this.client.command("close", { member: { id: memberId }, id: current.session.id });
  }
}
