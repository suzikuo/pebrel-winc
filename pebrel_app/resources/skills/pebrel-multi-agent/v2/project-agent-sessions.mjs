import { PiRuntimeHostClient } from "./pi-runtime-host.mjs";

export class ProjectAgentSessions {
  constructor({ dir, bus, store, readTeam, client = new PiRuntimeHostClient(dir, bus) }) {
    this.client = client;
    this.store = store;
    this.readTeam = readTeam;
  }

  wantsRpc(memberId) {
    return this.readTeam()?.members?.some((member) => member.id === memberId && member.cli === "pi" && member.transport === "rpc");
  }

  async start(member, cwd, { previous } = {}) {
    if (!this.wantsRpc(member.id)) return null;
    const { id: member_id, pane_id, window_id, pebrel_process_id, pebrel_generation } = member;
    const prior = previous?.pebrel_generation ? {
      pane_id: previous.pane_id, window_id: previous.window_id,
      pebrel_process_id: previous.pebrel_process_id, pebrel_generation: previous.pebrel_generation,
    } : undefined;
    const result = await this.client.command("start", {
      member: { id: member_id, model: member.model },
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
    if (!this.readTeam()?.members?.some((member) => member.cli === "pi" && member.transport === "rpc")) return [];
    const { sessions = [] } = await this.client.command("list");
    return sessions.filter((session) => this.valid(session));
  }

  async decorate(panes) {
    const sessions = await this.list();
    const byPane = new Map(sessions.map((session) => [session.target.pane_id, session]));
    return panes.map((pane) => {
      const session = byPane.get(pane.pane_id);
      if (!session || pane.exited || (session.target.window_id != null && pane.window_id !== session.target.window_id)) return pane;
      return { ...pane, ...session.pane, window_id: pane.window_id, rpc_session: session.id, rpc_paused: session.paused };
    });
  }

  async command(memberId, action, input = {}) {
    const member = { id: memberId };
    const current = await this.client.command("snapshot", { member, since: input.since });
    if (!current.ok) return current;
    if (!this.valid(current.session)) return { ok: false, error: "stale_pane_binding" };
    if (action === "snapshot") return current;
    return this.client.command(action, { member, ...input });
  }

  async close(memberId, { knownRpc = this.wantsRpc(memberId) } = {}) {
    if (!knownRpc) return;
    const current = await this.command(memberId, "snapshot");
    if (current.ok) await this.client.command("close", { member: { id: memberId }, id: current.session.id });
  }
}
