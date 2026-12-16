import { contextTokens } from './provider-adapter.mjs';

function positive(name, fallback) {
  const value = Number(process.env[name]);
  return Number.isSafeInteger(value) && value > 0 ? value : fallback;
}

export const contextLimit = () => positive('ORCH_CTX_LIMIT_TOKENS', 512000);

export function headlessGuard({ store, ledger, sessions, start, now }) {
  const limit = contextLimit();
  const silent = positive('ORCH_HEADLESS_SILENT_MS', 180000);
  const tool = positive('ORCH_HEADLESS_TOOL_TIMEOUT_MS', 900000);
  const grace = positive('ORCH_HEADLESS_CANCEL_GRACE_MS', 5000);
  const cancelling = new Map();
  const restarting = new Map();
  const maintenance = new Set();
  const pending = new Map();
  const observed = new Map();
  const audit = (target, action, decision, detail) => store.recordAudit({ actor: 'daemon:headless', target, action, decision, detail });
  const view = pane => ({
    last_input_tokens: contextTokens(pane?.turn_usage) ?? pane?.last_input_tokens ?? null,
    context_limit_tokens: limit,
  });

  async function reset(id, pane, automatic = false) {
    const member = store.getMember(id);
    if (!member || member.pane_id != null || !pane?.rpc_session) return { ok: false, error: 'agent_session_unavailable' };
    if (maintenance.has(id) || member.state === 'running' || member.current_job_id || ledger.active(id) ||
        pane.task_state === 'running' || pane.waiting_permission || pane.rpc_paused) return { ok: false, error: 'member_busy' };
    maintenance.add(id);
    try {
      let action = automatic && pane.can_compact ? 'compact' : 'new_session';
      const expected = { id: pane.rpc_session, expected_seq: pane.state_change_seq };
      let reply = await sessions.command(id, action, expected);
      if (action === 'compact' && ['compact_unavailable', 'PI_RPC_COMMAND'].includes(reply.error) &&
          !ledger.active(id) && store.getMember(id)?.state === 'idle') {
        action = 'new_session';
        reply = await sessions.command(id, action, expected);
      }
      audit(id, 'context_maintenance', reply.ok ? action : 'failed', reply.error ?? `limit=${limit}`);
      if (!reply.ok) return { ok: false, error: reply.error === 'agent_busy' ? 'member_busy' : reply.error };
      pending.delete(id);
      const current = reply.session.pane;
      Object.assign(pane, current);
      observed.set(id, `${pane.rpc_session}:${current.state_change_seq}`);
      return { ok: true, member_id: id, context_id: current.agent.session_id };
    } finally { maintenance.delete(id); }
  }

  async function tick(id, pane) {
    if (restarting.has(id)) {
      if (now() < restarting.get(id)) return;
      const member = store.getMember(id);
      if (!member || member.pane_id != null) { restarting.delete(id); return; }
      try {
        await start(member);
        restarting.delete(id);
        audit(id, 'headless_timeout', 'restarted', 'new session');
      } catch (error) {
        restarting.set(id, now() + 5000);
        audit(id, 'headless_timeout', 'restart_failed', error.message);
      }
      return;
    }
    if (!pane?.rpc_session || pane.pane_id != null || maintenance.has(id)) return;
    const key = `${pane.rpc_session}:${pane.state_change_seq}`;
    const attempt = cancelling.get(id);
    if (attempt && attempt.key !== key) cancelling.delete(id);
    if (pane.waiting_permission || pane.rpc_waiting_input || pane.rpc_pending_permissions?.length || pane.rpc_paused) return;
    if (pane.task_state !== 'running') {
      if (observed.get(id) !== key) {
        observed.set(id, key);
        if (view(pane).last_input_tokens >= limit) pending.set(id, pane.agent.session_id);
      }
      if (pending.has(id) && pending.get(id) !== pane.agent.session_id) pending.delete(id);
      if (pending.has(id)) {
        const result = await reset(id, pane, true);
        // Retry a failed provider operation on the next completed turn, not every 250 ms.
        if (!result.ok && result.error !== 'member_busy') pending.delete(id);
      }
      return;
    }
    const timeout = pane.active_tool_count > 0 ? tool : silent;
    const expected = { id: pane.rpc_session, expected_seq: pane.state_change_seq };
    const turn = ledger.active(id);
    if (attempt?.key !== key) {
      if (!Number.isFinite(pane.last_activity_at) || now() - pane.last_activity_at < timeout) return;
      const marker = { key, at: now() };
      cancelling.set(id, marker);
      audit(id, 'headless_timeout', 'cancel', `timeout_ms=${timeout} active_tools=${pane.active_tool_count ?? 0}`);
      const wake = ledger.wakes.get(turn?.turn_epoch);
      if (wake) wake.interrupted = true;
      // An unresponsive provider must not block the daemon or the grace timer.
      void sessions.command(id, 'cancel', { ...expected, expected_activity: pane.last_activity_at }).then(result => {
        if (result.error === 'stale_agent_session' && cancelling.get(id) === marker) {
          cancelling.delete(id);
          if (wake) wake.interrupted = false;
        }
      }).catch(() => {});
      return;
    }
    if (now() - attempt.at < grace) return;
    const closed = await sessions.command(id, 'close', expected);
    if (!closed.ok) return;
    cancelling.delete(id);
    if (turn) ledger.end(id, turn.turn_epoch, 'member_suspended');
    restarting.set(id, now());
    await tick(id);
  }
  return { view, reset, tick, restarting, maintenance };
}
