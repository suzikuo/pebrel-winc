import { AgentRuntimeHostClient } from "./agent-runtime-host.mjs";
import { hasAcp, normalizeCliName, usesAdapterHost } from "../scripts/cli-catalog.mjs";

export function streamSnapshotOptions(params) {
  const since = Number(params.get('since_seq') ?? 0);
  const limit = Number(params.get('limit') ?? 50);
  if (!Number.isSafeInteger(since) || since < 0 || !Number.isSafeInteger(limit) || limit < 1) return null;
  return { since, limit: Math.min(limit, 200), tail: since === 0 && params.get('tail') === '1' };
}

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

  wantsRpc(memberId, cli = null) {
    const seed = this.readTeam()?.members?.find((member) => member.id === memberId);
    return Boolean(seed && usesAdapterHost(cli || this.store.getMember(memberId)?.cli || seed.cli, seed));
  }

  watchTurns(onFinished) {
    if (this.watcher || !(this.client instanceof AgentRuntimeHostClient)) return;
    const watcher = this.watcher = new AbortController();
    const listen = async () => {
      let since = 0;
      while (!watcher.signal.aborted && this.store.headless.size) {
        const reply = await this.client.command('wait_turn_finished', { since }, watcher.signal);
        if (!reply.ok || !Number.isInteger(reply.revision) || watcher.signal.aborted) break;
        if (reply.revision !== since) onFinished();
        since = reply.revision;
      }
    };
    void listen().finally(() => { this.watcher = null; });
  }

  activeKey(id) {
    return this.store.db.prepare('SELECT active_key FROM member_quota WHERE member_id = ?').get(id)?.active_key ?? null;
  }

  async start(member, cwd) {
    return (await this.startResult(member, cwd)).session;
  }

  async startResult(member, cwd) {
    if (!this.wantsRpc(member.id, member.cli) || member.pane_id != null) return { session: null, created: false };
    const { session, created } = await this.startCandidateResult(member, cwd, this.activeKey(member.id));
    const active = Boolean(session && !session.pane.exited);
    if (active) this.store.headless.add(member.id);
    return { session, created: Boolean(created && active) };
  }

  async startCandidate(member, cwd, key = null) {
    return (await this.startCandidateResult(member, cwd, key)).session;
  }

  async startCandidateResult(member, cwd, key = null) {
    const { id: member_id, pane_id, window_id, pebrel_process_id, pebrel_generation } = member;
    const cli = normalizeCliName(member.cli || this.store.getMember(member_id)?.cli || "pi");
    const result = await this.client.command("start", {
      member: { id: member_id, cli, model: member.model, mode: member.mode, effort: member.effort, session_key: key },
      target: { member_id, pane_id, window_id, pebrel_process_id, pebrel_generation }, cwd,
    });
    if (!result.ok) throw Object.assign(new Error(result.error), { code: result.error, status: 502 });
    return { session: result.session, created: result.created !== false && result.reused !== true };
  }

  valid(session) {
    const { target } = session;
    const member = this.store.getMember(target.member_id);
    if (target.pane_id === null) return member?.pane_id === null && (this.store.headless.has(member.id) || this.wantsRpc(member.id));
    return member?.pane_id === target.pane_id && member?.window_id === target.window_id
      && member?.pebrel_process_id === target.pebrel_process_id && member?.pebrel_generation === target.pebrel_generation;
  }

  async listResult() {
    this.sessionListOk = true;
    if (!this.store.headless?.size && !this.readTeam()?.members?.some(member => this.wantsRpc(member.id))) return { ok: true, sessions: [] };
    const bindings = Object.fromEntries(this.store.db.prepare('SELECT member_id, active_key FROM member_quota WHERE active_key IS NOT NULL').all()
      .map(row => [row.member_id, row.active_key]));
    const active = this.store.db.prepare('SELECT member_id FROM turns WHERE ended_at IS NULL AND pane_id IS NULL').all().map(row => row.member_id);
    const reply = await this.client.command("list", { bindings, active });
    if (!reply?.ok) {
      this.sessionListOk = false;
      return { ok: false, error: reply?.error ?? 'agent_runtime_host_unavailable', sessions: [] };
    }
    return { ok: true, sessions: (reply.sessions ?? []).filter((session) => this.valid(session)) };
  }

  async list() {
    return (await this.listResult()).sessions;
  }

  async decorate(panes) {
    const listed = await this.listResult();
    const sessions = listed.sessions;
    if (listed.ok) {
      const active = sessions.filter(s => s.target.pane_id === null && !s.pane.exited);
      this.store.headless = new Set(active.map(s => s.target.member_id));
    }
    const active = sessions.filter(s => s.target.pane_id === null && !s.pane.exited);
    const decorate = (session) => ({ ...session.pane, rpc_session: session.id, rpc_paused: session.paused,
      rpc_pending_permissions: session.pending_permissions });
    const byPane = new Map(sessions.filter(s => s.target.pane_id != null).map(s => [s.target.pane_id, s]));
    return panes.map((pane) => {
      const session = byPane.get(pane.pane_id);
      if (!session || pane.exited || (session.target.window_id != null && pane.window_id !== session.target.window_id)) return pane;
      return { ...pane, ...decorate(session), window_id: pane.window_id };
    }).concat(active.map(decorate));
  }

  async command(memberId, action, input = {}) {
    const pane_id = this.store.getMember(memberId)?.pane_id;
    const member = { id: memberId, session_key: pane_id == null ? this.activeKey(memberId) : undefined };
    const current = await this.client.command("snapshot", { member, pane_id,
      id: input.id, limit: input.limit, tail: input.tail, since: action === 'snapshot' ? input.since : Number.MAX_SAFE_INTEGER });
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

  async close(memberId, { knownRpc = this.store.headless.has(memberId) || this.wantsRpc(memberId) } = {}) {
    if (!knownRpc) return;
    const current = await this.command(memberId, "snapshot");
    if (current.ok) await this.client.command("close", { member: { id: memberId }, id: current.session.id });
    this.store.headless.delete(memberId);
  }
}
