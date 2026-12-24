import { EventEmitter } from "node:events";
import { randomUUID } from "node:crypto";
import { createProviderCacheMonitor } from "./provider-cache-monitor.mjs";

export function codeError(code, status = 409) {
  return Object.assign(new Error(code), { code, status });
}

export function reportedLimit(value) {
  for (const source of [value, value?.model, value?.usage, value?._meta]) {
    for (const key of ['contextWindow', 'context_window', 'maxContextTokens', 'context_limit_tokens']) {
      const limit = source?.[key];
      if (Number.isSafeInteger(limit) && limit > 0) return limit;
    }
  }
}

export function contextTokens(usage) {
  if (usage?.context_tokens != null) {
    return Number.isSafeInteger(usage.context_tokens) && usage.context_tokens >= 0 ? usage.context_tokens : null;
  }
  const counts = [usage?.input_tokens, usage?.cache_read_tokens, usage?.cache_write_tokens].filter(Number.isFinite);
  return counts.length ? counts.reduce((sum, count) => sum + count) : null;
}

const REQUIRED_ADAPTER_METHODS = [
  "start",
  "send",
  "resetSession",
  "respondPermission",
  "stop",
  "status",
  "subscribe",
];

/**
 * Validate the minimal ProviderAdapter lifecycle contract shared by Pi RPC and ACP.
 */
export function assertProviderAdapter(adapter) {
  if (!adapter || typeof adapter !== "object") {
    throw new TypeError("ProviderAdapter must be an object");
  }
  for (const method of REQUIRED_ADAPTER_METHODS) {
    if (typeof adapter[method] !== "function") {
      throw new TypeError(`ProviderAdapter missing required method: ${method}`);
    }
  }
  return adapter;
}

/**
 * Shared runtime session state machine driven by a ProviderAdapter.
 * Owns turn serialization, bounded event history, pause/inject holding queue,
 * and pending permission tracking so Pi and ACP never duplicate host logic.
 */
export class BaseAgentSession extends EventEmitter {
  #adapter;
  #cacheMonitor;
  #tail = Promise.resolve();
  #history = []; // One bucket per turn, including session state until the next start.
  #turn = 0;
  #startedAt = Date.now();
  #usage = null;
  #lastInput = null;
  #lastActivity = Date.now();
  #activeTools = 0;
  #turnText = '';
  #held = [];
  #sequence = 0;
  #stateSequence = 0;
  #pendingPermissions = new Map();
  #unsubscribe = null;

  constructor({ target, adapter, initialContextId = randomUUID() }) {
    super();
    this.adapter = assertProviderAdapter(adapter);
    this.#adapter = adapter;
    this.#cacheMonitor = createProviderCacheMonitor(adapter.kind === "pi" ? "rpc" : "acp");
    this.target = Object.freeze({ ...target });
    this.id = randomUUID();
    this.contextId = initialContextId;
    this.state = "idle";
    this.paused = false;
    this.exit = undefined;
    this.stopReason = null;
    this.quota = null;

    this.#unsubscribe = adapter.subscribe((event) => this.#onAdapterEvent(event));
  }

  #publish(type, data = {}) {
    let kind = type;
    let phase;
    if (type === 'running' || type === 'turn_end') {
      kind = 'turn';
      phase = type === 'running' ? 'start' : 'end';
      if (phase === 'start') {
        this.#turnText = '';
        this.#activeTools = 0;
        this.#lastActivity = Date.now();
        this.#cacheMonitor.start(this.#lastActivity);
        this.#turn++;
        this.#usage = null;
        if (this.#history.length === 40) this.#history.shift();
        this.#history.push([]);
      } else {
        this.#activeTools = 0;
        // A live provider measurement belongs only to this turn. Billing may span many requests.
        const context = data.usage?.context_tokens ?? this.#usage?.context_tokens;
        this.#usage = context == null ? data.usage ?? null : { ...data.usage, context_tokens: context };
        this.#lastInput = contextTokens(this.#usage);
        this.#cacheMonitor.end({ context, usage: data.usage, first_cache_read: data.first_cache_read,
          aborted: data.aborted, failed: data.stop_reason === "error" }, this.#lastActivity);
        data.usage = this.#usage;
      }
    } else if (type === 'tool_execution_start' || type === 'tool_execution_end') {
      kind = 'tool_call';
      phase = type === 'tool_execution_start' ? 'start' : 'end';
    } else if (type === 'permission') {
      kind = 'permission';
    } else if (type !== 'text_delta' && type !== 'thinking_delta') {
      kind = 'session_state';
      phase = type;
      if (type === 'context_changed') {
        this.#startedAt = Date.now();
        this.#usage = this.#lastInput = null;
        this.#cacheMonitor.reset();
        this.#turnText = '';
      }
    }
    if (kind === 'turn') data = { phase, status: data.stop_reason ?? this.state, ...data };
    if (kind === 'tool_call') data = { phase, name: data.tool_name, call_id: data.tool_call_id ?? '',
      status: data.failed ? 'failed' : phase === 'end' ? 'completed' : 'running' };
    if (kind === 'session_state') data = { state: phase, pane_id: this.target.pane_id ?? null,
      transport: this.#adapter.kind === 'pi' ? 'pi-rpc' : 'acp', ...data };
    const event = { seq: ++this.#sequence, ts: Date.now(), member_id: this.target.member_id,
      turn_id: this.#turn ? `${this.id}:${this.#turn}` : undefined, type: kind, data };
    if (!this.#history.length) this.#history.push([]);
    this.#history.at(-1).push(event);
    this.emit(kind, event);
    return event;
  }

  #publishPermissionTerminal(pending, status, reason) {
    if (!pending?.approval_id) return;
    this.#publish("permission", {
      approval_id: pending.approval_id,
      title: pending.message,
      ...(pending.command != null ? { command: pending.command } : {}),
      status,
      ...(reason ? { reason } : {}),
    });
  }

  #clearPendingPermissions(status, reason) {
    const pending = [...this.#pendingPermissions.values()];
    this.#pendingPermissions.clear();
    for (const entry of pending) this.#publishPermissionTerminal(entry, status, reason);
  }

  #syncFromStatus() {
    const st = this.#adapter.status();
    if (st.contextId) this.contextId = st.contextId;
    if (st.stopReason !== undefined) this.stopReason = st.stopReason;
    if (st.quota !== undefined) this.quota = st.quota;
    if (st.exit !== undefined) this.exit = st.exit;
  }

  #onAdapterEvent(event) {
    if (!event || typeof event.kind !== "string") return;
    if (['running', 'text_delta', 'thinking_delta', 'tool_execution_start', 'tool_execution_end',
      'permission_ask', 'permission_resolved', 'turn_end'].includes(event.kind)) this.#lastActivity = Date.now();
    if (event.kind === 'tool_execution_start') this.#activeTools++;
    if (event.kind === 'tool_execution_end') this.#activeTools = Math.max(0, this.#activeTools - 1);
    if (event.kind === "running") {
      if (this.state === 'running') return;
      this.#stateSequence++;
      this.state = "running";
      this.stopReason = null;
      this.quota = null;
      this.#publish("running");
      return;
    }
    if (event.kind === 'context_usage') {
      if (this.state === 'running' && Number.isSafeInteger(event.context_tokens) && event.context_tokens >= 0) {
        this.#lastInput = event.context_tokens;
        this.#usage = { context_tokens: this.#lastInput };
      }
      return;
    }
    if (event.kind === "compacted") {
      const { mode, before_tokens, after_tokens } = event;
      this.#cacheMonitor.compact({ mode, before_tokens: before_tokens ?? this.#lastInput, after_tokens }, Date.now());
      return;
    }
    if (event.kind === "turn_end") {
      this.#syncFromStatus();
      this.state = "finished";
      this.#stateSequence++;
      const signal = this.quota;
      this.quota = !event.aborted && signal ? { context: this.contextId, seq: this.#stateSequence, signal } : null;
      const { kind: _k, ...rest } = event;
      this.#publish("turn_end", rest);
      void this.#serialize(() => this.#drainHeld()).catch((error) =>
        this.#publish("command_failed", { error: error.code ?? error.message }),
      );
      return;
    }
    if (event.kind === "permission_ask") {
      const id = String(event.id);
      this.#pendingPermissions.set(id, {
        id,
        message: event.message || "",
        ...(event.tool_call ? { tool_call: event.tool_call } : {}),
        ...(event.options ? { options: event.options } : {}),
      });
      return;
    }
    if (event.kind === 'permission_resolved') {
      const id = String(event.id);
      const pending = this.#pendingPermissions.get(id);
      this.#pendingPermissions.delete(id);
      if (pending && event.status) this.#publishPermissionTerminal(pending, event.status, event.reason);
      return;
    }
    if (event.kind === "context_changed") {
      if (event.contextId) this.contextId = event.contextId;
      else this.contextId = randomUUID();
      this.state = "idle";
      this.#stateSequence++;
      this.#clearPendingPermissions("cancelled", event.reason ?? "context_changed");
      this.#publish("context_changed");
      return;
    }
    if (event.kind === "process_exit") {
      this.state = "exited";
      this.#stateSequence++;
      this.exit = { code: event.code ?? null, signal: event.signal ?? null };
      this.#clearPendingPermissions("cancelled", event.reason ?? "process_exit");
      this.#publish("process_exit", this.exit);
      return;
    }
    if (event.kind === 'text_delta' && this.state === 'running') this.#turnText += event.text ?? '';
    const { kind, ...rest } = event;
    this.#publish(kind, rest);
  }

  #serialize(callback) {
    const result = this.#tail.then(() => {
      if (this.state === "exited") throw codeError(`${this.#adapter.kind || "agent"}_process_exited`);
      return callback();
    });
    this.#tail = result.catch(() => {});
    return result;
  }

  async ready() {
    await this.#adapter.start();
    this.#syncFromStatus();
    this.#publish('ready');
  }

  get turnText() { return this.state === 'finished' ? this.#turnText : ''; }

  get pane() {
    const st = this.#adapter.status();
    const waiting = Boolean(st.waitingInput || this.#pendingPermissions.size > 0);
    return {
      ...this.target,
      rpc_session: this.id,
      session_started_at: this.#startedAt,
      can_compact: typeof this.#adapter.compact === 'function' && this.#adapter.canCompact !== false,
      context_limit_tokens: st.context_limit_tokens,
      last_input_tokens: this.#lastInput,
      last_activity_at: this.#lastActivity,
      active_tool_count: this.#activeTools,
      waiting_permission: waiting,
      turn_usage: this.#usage,
      ...(this.#cacheMonitor.notices.length ? { activity_notices: this.#cacheMonitor.notices } : {}),
      task_state: this.state,
      state_change_seq: this.#stateSequence,
      ...(this.quota?.context ? { provider_quota: this.quota } : {}),
      ...(waiting ? { rpc_waiting_input: true } : {}),
      exited: this.state === "exited",
      exit_code: this.exit?.code ?? null,
      agent: {
        kind: this.#adapter.kind || "agent",
        session_id: this.contextId,
        generation: this.id,
      },
    };
  }

  snapshot(since = 0, limit = Infinity, tail = false) {
    const events = [];
    if (tail && since === 0) {
      for (let i = this.#history.length - 1; i >= 0 && events.length < limit; i--) {
        const bucket = this.#history[i];
        for (let j = bucket.length - 1; j >= 0 && events.length < limit; j--) events.push(bucket[j]);
      }
      events.reverse();
    } else if (since < this.#sequence) {
      for (const bucket of this.#history) {
        if (bucket.at(-1)?.seq <= since) continue;
        for (const event of bucket) {
          if (event.seq > since) events.push(event);
          if (events.length >= limit) break;
        }
        if (events.length >= limit) break;
      }
    }
    const st = this.#adapter.status();
    return {
      id: this.id,
      pid: st.pid ?? null,
      target: this.target,
      pane: this.pane,
      paused: this.paused,
      queued: this.#held.length,
      exit: this.exit,
      stop_reason: this.stopReason,
      last_seq: this.#sequence,
      missed: since > 0 && since < (this.#history[0]?.[0]?.seq ?? 1) - 1,
      events,
      pending_permissions: [...this.#pendingPermissions.values()],
    };
  }

  send_turn(text, expectedContext) {
    return this.#serialize(() => {
      if (expectedContext && this.contextId !== expectedContext) throw codeError("stale_agent_session");
      if (this.paused || this.#pendingPermissions.size || this.#adapter.status().waitingInput) {
        throw codeError("agent_paused");
      }
      if (this.state === "running") throw codeError("target_busy");
      return this.#prompt(text);
    });
  }

  async #prompt(text) {
    const sequence = this.#stateSequence;
    const reply = await this.#adapter.send(text);
    if (this.#stateSequence === sequence) {
      if (reply?.data?.disposition === "handled" || reply?.disposition === "handled") {
        this.state = "finished";
        this.#stateSequence += 2;
        this.#publish('running');
        this.#publish("turn_end", { handled: true });
      } else if (reply?.data?.disposition === "started" || reply?.disposition === "started") {
        this.state = "running";
        this.#stateSequence++;
        this.#publish("running");
      }
    }
    return reply;
  }

  async #drainHeld() {
    while (!this.paused && this.state !== "running" && this.#held.length) {
      await this.#prompt(this.#held[0]);
      this.#held.shift();
      this.#publish("queued", { count: this.#held.length });
    }
  }

  control(action, { text, id, permission_id, confirmed, decision, optionId, method, expected_seq, expected_activity, approval_id, command, status, maintenance_mode } = {}) {
    return this.#serialize(async () => {
      if (action === "pause" || action === "resume") {
        this.paused = action === "pause";
        this.#publish(action);
        await this.#drainHeld();
      } else if (action === 'inject' || action === 'deliver_running') {
        if (typeof text !== "string" || !text.trim() || text.length > 16384) throw codeError("invalid_injection");
        if (action === 'deliver_running') {
          if (expected_seq != null && expected_seq !== this.#stateSequence) throw codeError('stale_agent_session');
          if (this.paused || this.state !== 'running' || !this.#adapter.steer || !this.#adapter.followUp) throw codeError('agent_busy');
        } else if (!this.paused) throw codeError('pause_required');
        if (this.state === "running" && typeof this.#adapter.steer === "function" && typeof this.#adapter.followUp === "function") {
          if (method === "follow_up") await this.#adapter.followUp(text);
          else await this.#adapter.steer(text);
          this.#publish("injected", { method: method === "follow_up" ? method : "steer" });
        } else {
          if (this.#held.length >= 16) throw codeError("pi_injection_queue_full");
          this.#held.push(text);
          this.#publish("queued", { count: this.#held.length });
        }
      } else if (action === 'new_session' || action === 'compact') {
        if (this.state === 'running' || this.paused || this.pane.waiting_permission ||
            (expected_seq != null && expected_seq !== this.#stateSequence)) throw codeError('agent_busy');
        if (action === 'compact') {
          if (!this.pane.can_compact) throw codeError('compact_unavailable');
          const before = this.#lastInput;
          const result = await this.#adapter.compact();
          this.#cacheMonitor.compact({ mode: maintenance_mode === "auto" ? "auto" : "manual",
            before_tokens: result?.data?.tokensBefore ?? before, after_tokens: result?.data?.tokensAfter,
            waitForTurn: this.#adapter.kind !== "pi" }, Date.now());
          return this.snapshot(this.#sequence);
        }
        const res = await this.#adapter.resetSession();
        if (res?.cancelled) throw codeError("new_session_cancelled");
        if (res?.contextId) this.contextId = res.contextId;
        else this.contextId = randomUUID();
        this.state = "idle";
        this.#stateSequence++;
        this.#clearPendingPermissions("cancelled", "session_replaced");
        this.#publish("context_changed");
      } else if (action === 'bind_approval') {
        const pending = this.#pendingPermissions.get(String(permission_id));
        if (!pending || !approval_id) throw codeError('unknown_permission_request');
        if (pending.approval_id !== approval_id) {
          pending.approval_id = approval_id;
          pending.command = command;
          this.#publish('permission', { approval_id, command, title: pending.message, status: 'pending' });
        }
      } else if (action === "permission") {
        const key = String(permission_id ?? id ?? "");
        const pending = this.#pendingPermissions.get(key);
        const validDecision = typeof confirmed === "boolean"
          || ["allow", "deny", "cancel", "cancelled"].includes(decision)
          || (typeof optionId === "string" && optionId.length > 0);
        if (!pending || !validDecision) throw codeError("unknown_permission_request");
        await this.#adapter.respondPermission(key, { confirmed, decision, optionId });
        this.#pendingPermissions.delete(key);
        if (pending.approval_id) this.#publish('permission', { approval_id: pending.approval_id,
          title: pending.message, command: pending.command,
          status: status ?? (confirmed || decision === 'allow' ? 'allowed' : 'denied') });
      } else if (action === "cancel") {
        if (expected_seq != null && (this.state !== 'running' || expected_seq !== this.#stateSequence ||
            expected_activity !== this.#lastActivity || this.pane.waiting_permission)) throw codeError('stale_agent_session');
        if (typeof this.#adapter.cancel === "function") await this.#adapter.cancel();
        this.#clearPendingPermissions("cancelled", "cancelled");
      } else {
        throw codeError("unknown_agent_action");
      }
      return this.snapshot(this.#sequence);
    });
  }

  close() {
    return this.#adapter.stop();
  }
}
