import { randomBytes } from "node:crypto";
import { providerQuota, resumeTime, switchTarget, terminalQuota, terminalQuotaRows } from "./member-quota-signals.mjs";

export const MEMBER_QUOTA_SCHEMA = `
CREATE TABLE IF NOT EXISTS member_quota (
  member_id TEXT PRIMARY KEY REFERENCES members(id) ON DELETE CASCADE,
  generation INTEGER NOT NULL DEFAULT 0,
  phase TEXT NOT NULL,
  paused_at INTEGER,
  resume_at INTEGER,
  attempts INTEGER NOT NULL DEFAULT 0,
  last_resume_at INTEGER,
  signal_key TEXT,
  identity TEXT,
  active_key TEXT,
  candidate_json TEXT,
  handoff_thread TEXT,
  handoff_identity TEXT,
  error TEXT
);
CREATE TABLE IF NOT EXISTS quota_protocol_clock (
  thread_id TEXT PRIMARY KEY REFERENCES thread_protocols(thread_id) ON DELETE CASCADE,
  revision INTEGER NOT NULL,
  paused_at INTEGER NOT NULL
);`;

export function memberOperationError(code, status = 409) {
  return Object.assign(new Error(code), { code, status });
}

export function paneIdentity(pane) {
  const agent = pane?.agent;
  if (!agent?.kind || !agent.session_id) return null;
  const seat = pane.pane_id ?? (pane.rpc_session ? pane.member_id : null);
  if (seat == null) return null;
  return JSON.stringify([seat, pane.window_id ?? null, agent.kind, agent.session_id, agent.generation ?? null]);
}

export function quotaView(member, record) {
  if (!record) return member;
  if (record.phase === "active") return record.error ? { ...member, agent_action_error: record.error } : member;
  return { ...member, quota_paused: record.phase === "quota", resume_at: record.resume_at == null ? null : new Date(record.resume_at).toISOString(),
    state: record.phase === "quota" ? "quota_paused" : "switching_agent", agent_action_error: record.error };
}

export class MemberQuota {
  constructor({ store, now = Date.now, random = Math.random, runtime }) {
    this.store = store;
    this.db = store.db;
    this.now = now;
    this.random = random;
    this.runtime = runtime;
    this.inFlight = new Map();
    this.terminal = new Map();
    this.candidates = new Map();
    this.stopping = false;
    // A daemon that died during a switch has never committed the new binding.
    this.db.prepare(`UPDATE member_quota SET phase = 'quota', resume_at = ?, error = 'agent_switch_interrupted'
      WHERE phase = 'switch'`).run(this.now());
  }

  get(id) { return this.db.prepare("SELECT * FROM member_quota WHERE member_id = ?").get(id); }
  frozen(id) { const row = this.get(id); return Boolean(row && row.phase !== "active"); }
  view(member) { return quotaView(member, this.get(member.id)); }

  // A stopped seat has no live session left to pause. Closing an RPC member can
  // still emit the turn's trailing provider error after the row was cancelled.
  closedSeat(id) {
    if (typeof this.store.getMember !== "function") return false;
    const member = this.store.getMember(id);
    if (!member) return true;
    return String(member.state || "").toLowerCase() === "offline" && member.pane_id == null && !this.store.headless?.has?.(id);
  }

  save(id, patch, kind, detail = {}) {
    const row = { generation: 0, attempts: 0, phase: "active", paused_at: null, resume_at: null, last_resume_at: null,
      signal_key: null, identity: null, active_key: null, candidate_json: null, handoff_thread: null,
      handoff_identity: null, error: null, ...this.get(id), ...patch, member_id: id };
    this.db.prepare(`INSERT INTO member_quota VALUES ($member_id, $generation, $phase, $paused_at, $resume_at,
      $attempts, $last_resume_at, $signal_key, $identity, $active_key, $candidate_json, $handoff_thread, $handoff_identity, $error)
      ON CONFLICT(member_id) DO UPDATE SET generation = excluded.generation, phase = excluded.phase,
        paused_at = excluded.paused_at, resume_at = excluded.resume_at, attempts = excluded.attempts,
        last_resume_at = excluded.last_resume_at, signal_key = excluded.signal_key, identity = excluded.identity,
        active_key = excluded.active_key, candidate_json = excluded.candidate_json, handoff_thread = excluded.handoff_thread,
        handoff_identity = excluded.handoff_identity, error = excluded.error`).run(row);
    if (kind) this.store.withTx((emit) => emit(kind, "member", id, { ...this.view(this.store.getMember(id)), ...detail }));
    return row;
  }

  signal(member, identity, key, signal) {
    if (this.stopping || !identity || !signal || !key || this.closedSeat(member?.id)) return false;
    const previous = this.get(member.id);
    if (previous?.signal_key) {
      const incoming = key.lastIndexOf(":");
      const latest = previous.signal_key.lastIndexOf(":");
      if (key.slice(0, incoming) === previous.signal_key.slice(0, latest) &&
          Number(key.slice(incoming + 1)) <= Number(previous.signal_key.slice(latest + 1))) return false;
    }
    const now = this.now();
    const attempts = previous?.phase !== "active" || now - (previous?.last_resume_at ?? 0) < 300_000
      ? Math.min(32, (previous?.attempts ?? 0) + 1) : 1;
    this.save(member.id, { phase: "quota", generation: (previous?.generation ?? 0) + 1,
      paused_at: previous?.paused_at ?? now, resume_at: resumeTime(signal, attempts, now, this.random),
      attempts, signal_key: key, identity, error: null }, "member.quota_paused", {
      quota_reason: /429|rate.limit|too many requests/i.test(signal.message ?? "") ? "rate_limit" : "quota",
    });
    this.runtime.unbindTurn(member.id);
    this.syncProtocolClocks();
    return true;
  }

  rememberTurn(member, pane, screen) {
    const identity = paneIdentity(pane);
    if (identity && screen != null) this.terminal.set(member.id, { identity, seq: pane.state_change_seq, rows: terminalQuotaRows(screen) });
  }

  async observe(member, pane, runtimeInstance) {
    if (!member || this.closedSeat(member.id)) return;
    const identity = paneIdentity(pane);
    if (!identity || !this.runtime.currentPane(member, pane, runtimeInstance)) return;
    const native = pane.rpc_session ? pane.provider_quota : pane.provider_failure;
    if (native?.context === pane.agent.session_id && Number.isSafeInteger(native.seq)) {
      const quota = pane.rpc_session ? native.signal : providerQuota({ message: native.message });
      if (quota) this.signal(member, identity, `${identity}:${pane.rpc_session ? "rpc" : "hook"}:${native.seq}`, quota);
      // A typed completion provides the authoritative result for this turn.
      this.terminal.delete(member.id);
      return;
    }
    const before = this.terminal.get(member.id);
    const exited = pane.exited || pane.task_state === "exited";
    if (!before || before.identity !== identity || pane.state_change_seq <= before.seq ||
        !(exited || ["finished", "idle", "failed"].includes(pane.task_state))) return;
    // Screen output can quote diagnostics. Require a runtime failure before reading it as evidence.
    const failed = exited ? Number.isInteger(pane.exit_code) && pane.exit_code !== 0 : pane.task_state === "failed";
    if (!failed || pane.rpc_session) {
      this.terminal.delete(member.id);
      return;
    }
    const screen = await this.runtime.readViewport(pane).catch(() => null);
    if (this.terminal.get(member.id) !== before || !this.runtime.currentPane(member, pane, runtimeInstance)) return;
    this.terminal.delete(member.id);
    this.signal(member, identity, `${identity}:pty:${pane.state_change_seq}`, terminalQuota(screen, before.rows));
  }

  authorize(id, key) {
    const row = this.get(id);
    if (!row) return !key;
    return row.phase === "active" && (row.active_key ?? "") === (key ?? "");
  }

  handoffMatches(id, pane, thread) {
    const record = this.get(id);
    return Boolean(record?.handoff_identity && record.handoff_identity === paneIdentity(pane) && record.handoff_thread === thread);
  }

  clearHandoff(id) {
    this.db.prepare("UPDATE member_quota SET handoff_thread = NULL, handoff_identity = NULL WHERE member_id = ? AND handoff_thread IS NOT NULL").run(id);
  }

  acknowledgeMcp(id, key) {
    const candidate = this.candidates.get(id);
    if (!key || !candidate || candidate.key !== key) return this.authorize(id, key);
    candidate.ready = true;
    return true;
  }

  retry(id) { return this.run(id, null); }

  switch(id, input, settings = {}) {
    const member = this.store.getMember(id);
    const seed = this.runtime.seed(id);
    if (!member || !seed) throw memberOperationError("member_not_configured", 404);
    if (this.runtime.protected(member)) throw memberOperationError("protected_member", 403);
    if (this.inFlight.has(id)) throw memberOperationError("member_action_in_progress");
    return this.run(id, { ...switchTarget(seed, member, input), settings });
  }

  run(id, target) {
    if (this.stopping) throw memberOperationError("daemon_stopping", 503);
    const existing = this.inFlight.get(id);
    if (existing) return existing;
    const member = this.store.getMember(id);
    if (!member) throw memberOperationError("member_not_found", 404);
    if (target && this.runtime.protected(member)) throw memberOperationError("protected_member", 403);
    const before = this.get(id);
    if (!target && before?.phase !== "quota") throw memberOperationError("member_not_quota_paused");
    this.runtime.validate(member, target);
    const row = this.save(id, { phase: target ? "switch" : "quota", paused_at: before?.paused_at ?? this.now(),
      generation: (before?.generation ?? 0) + 1, error: null }, target ? "member.agent_switch_started" : "member.quota_retry_started");
    this.syncProtocolClocks();
    const operation = this.perform(member, row, target, before).finally(() => {
      this.inFlight.delete(id);
      this.candidates.delete(id);
    });
    this.inFlight.set(id, operation);
    return operation;
  }

  async perform(member, row, target, before) {
    const id = member.id;
    const current = () => !this.stopping && this.get(id)?.generation === row.generation && this.runtime.sameBinding(member);
    let prior;
    let candidate;
    let saved;
    let key = row.active_key;
    let handoffThread = null;
    // Persist the candidate on window creation so an interrupted daemon can discard it by generation.
    const recordCandidate = (receipt) => {
      if (current()) this.save(id, { candidate_json: JSON.stringify({ ...receipt, member_id: id }) });
    };
    try {
      if (row.candidate_json) {
        await this.runtime.close(JSON.parse(row.candidate_json));
        if (!current()) throw memberOperationError("stale_member_action");
        this.save(id, { candidate_json: null });
      }
      prior = await this.runtime.inspect(member, target ? null : row.identity);
      if (!current()) throw memberOperationError("stale_member_action");
      if (prior && target && row.identity && paneIdentity(prior) !== row.identity) throw memberOperationError("stale_agent_session");
      if (!prior || target) {
        if (this.runtime.protected(member)) throw memberOperationError("protected_member_restart_required", 403);
        key = randomBytes(24).toString("hex");
        const handshake = { key, ready: false };
        this.candidates.set(id, handshake);
        candidate = await this.runtime.launch(member, target, key, current, () => handshake.ready, recordCandidate);
        if (!current()) throw memberOperationError("stale_member_action");
        recordCandidate(candidate);
        this.runtime.validate(member, target);
        if (prior) await this.runtime.inspect(member, paneIdentity(prior));
        handoffThread = await this.runtime.handoff(member, candidate, current);
        if (!current()) throw memberOperationError("stale_member_action");
        await this.runtime.verifyCandidate(candidate);
      }
      if (!current()) throw memberOperationError("stale_member_action");
      this.runtime.validate(member, target);
      saved = this.release(member, row, candidate, key, null, handoffThread, target);
    } catch (failure) {
      const error = failure?.code ?? "member_recovery_failed";
      if (candidate) await this.runtime.close(candidate).catch(() => {});
      const canRollback = current() && target && prior && before?.phase !== "quota" &&
        await this.runtime.inspect(member, paneIdentity(prior)).catch(() => null);
      if (current()) {
        if (canRollback) this.release(member, row, null, row.active_key, error);
        else {
          const attempts = Math.min(32, row.attempts + 1);
          this.save(id, { phase: "quota", attempts, resume_at: resumeTime(failure?.quota, attempts, this.now(), this.random), error }, "member.agent_action_failed");
        }
      }
      throw memberOperationError(error, failure?.status ?? 409);
    }
    if (candidate && prior) await this.runtime.close(prior).catch(() => {});
    return { ok: true, member: this.view(saved), replaced: Boolean(candidate) };
  }

  release(member, row, candidate, activeKey, error = null, handoffThread = null, target = null) {
    const now = this.now();
    const commit = (emit, saved) => {
      // Preserve the lease identity and credit back the period spent paused.
      const leases = this.db.prepare(`SELECT id, lease_expires_at FROM jobs
        WHERE assigned_to = ? AND state = 'assigned' AND lease_expires_at IS NOT NULL`).all(member.id);
      const extend = this.db.prepare("UPDATE jobs SET lease_expires_at = ? WHERE id = ?");
      for (const lease of leases) {
        const expires = Date.parse(lease.lease_expires_at);
        if (Number.isFinite(expires)) extend.run(new Date(expires + Math.max(0, now - row.paused_at)).toISOString(), lease.id);
      }
      this.save(member.id, { phase: "active", paused_at: null, resume_at: null, last_resume_at: now,
        active_key: activeKey, identity: null, candidate_json: null, error,
        ...(candidate ? { handoff_thread: handoffThread, handoff_identity: paneIdentity(candidate) } : {}) });
      emit(error ? "member.agent_action_failed" : "member.agent_ready", "member", member.id, this.view(saved));
    };
    const saved = candidate ? this.runtime.bind(member, candidate, commit, target) : this.store.withTx((emit) => {
      const active = this.store.getMember(member.id);
      commit(emit, active);
      return active;
    }).result;
    this.syncProtocolClocks();
    this.runtime.released();
    return saved;
  }

  tick() {
    if (this.stopping) return;
    for (const { member_id } of this.db.prepare("SELECT member_id FROM member_quota WHERE phase = 'quota' AND resume_at <= ?").all(this.now())) {
      try { void this.retry(member_id).catch(() => {}); } catch {}
    }
  }

  syncProtocolClocks() {
    if (!this.db.prepare(`SELECT 1 FROM member_quota WHERE phase <> 'active'
      UNION ALL SELECT 1 FROM quota_protocol_clock LIMIT 1`).get()) return;
    const blocked = `SELECT 1 FROM obligations AS o JOIN member_quota AS q ON q.member_id = o.member_id
      WHERE o.thread_id = p.thread_id AND o.kind = 'protocol' AND o.generation = CAST(p.revision AS TEXT)
        AND o.state = 'open' AND q.phase <> 'active'`;
    this.store.withTx(() => {
      this.db.exec(`DELETE FROM quota_protocol_clock WHERE NOT EXISTS (SELECT 1 FROM thread_protocols AS p
        WHERE p.thread_id = quota_protocol_clock.thread_id AND p.revision = quota_protocol_clock.revision)`);
      this.db.prepare(`INSERT OR IGNORE INTO quota_protocol_clock SELECT p.thread_id, p.revision, ?
        FROM thread_protocols AS p WHERE EXISTS (${blocked})`).run(this.now());
      this.db.prepare(`UPDATE thread_protocols AS p SET entered_at = entered_at + MAX(0, ? - MAX(entered_at,
        (SELECT paused_at FROM quota_protocol_clock WHERE thread_id = p.thread_id)))
        WHERE EXISTS (SELECT 1 FROM quota_protocol_clock WHERE thread_id = p.thread_id) AND NOT EXISTS (${blocked})`).run(this.now());
      this.db.exec(`DELETE FROM quota_protocol_clock WHERE EXISTS (SELECT 1 FROM thread_protocols AS p
        WHERE p.thread_id = quota_protocol_clock.thread_id AND NOT EXISTS (${blocked}))`);
    });
  }

  cancel(id) {
    this.db.prepare("DELETE FROM member_quota WHERE member_id = ?").run(id);
    this.terminal.delete(id);
  }

  async stop() {
    this.stopping = true;
    await Promise.allSettled(this.inFlight.values());
  }
}
