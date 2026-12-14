import { EventEmitter } from "node:events";
import { randomUUID } from "node:crypto";

export function codeError(code, status = 409) {
  return Object.assign(new Error(code), { code, status });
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
  #tail = Promise.resolve();
  #history = [];
  #held = [];
  #sequence = 0;
  #stateSequence = 0;
  #pendingPermissions = new Map();
  #unsubscribe = null;

  constructor({ target, adapter, initialContextId = randomUUID() }) {
    super();
    this.adapter = assertProviderAdapter(adapter);
    this.#adapter = adapter;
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

  #publish(kind, data = {}) {
    const event = { seq: ++this.#sequence, kind, ...data };
    this.#history.push(event);
    if (this.#history.length > 256) this.#history.shift();
    this.emit(kind, event);
    return event;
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
    if (event.kind === "running") {
      if (this.state !== "running") this.#stateSequence++;
      this.state = "running";
      this.stopReason = null;
      this.quota = null;
      this.#publish("running");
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
      const { kind: _k, ...rest } = event;
      this.#publish("permission_ask", { ...rest, id });
      return;
    }
    if (event.kind === "permission_resolved") {
      this.#pendingPermissions.delete(String(event.id));
      return;
    }
    if (event.kind === "context_changed") {
      if (event.contextId) this.contextId = event.contextId;
      else this.contextId = randomUUID();
      this.state = "idle";
      this.#stateSequence++;
      this.#pendingPermissions.clear();
      this.#publish("context_changed");
      return;
    }
    if (event.kind === "process_exit") {
      this.state = "exited";
      this.#stateSequence++;
      this.exit = { code: event.code ?? null, signal: event.signal ?? null };
      this.#pendingPermissions.clear();
      this.#publish("process_exit", this.exit);
      return;
    }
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
  }

  get pane() {
    const st = this.#adapter.status();
    const waiting = Boolean(st.waitingInput || this.#pendingPermissions.size > 0);
    return {
      ...this.target,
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

  snapshot(since = 0) {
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
      missed: since > 0 && since < (this.#history[0]?.seq ?? 1) - 1,
      events: this.#history.filter(({ seq }) => seq > since),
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

  control(action, { text, id, permission_id, confirmed, decision, optionId, method } = {}) {
    return this.#serialize(async () => {
      if (action === "pause" || action === "resume") {
        this.paused = action === "pause";
        this.#publish(action);
        await this.#drainHeld();
      } else if (action === "inject") {
        if (typeof text !== "string" || !text.trim() || text.length > 16384) throw codeError("invalid_injection");
        if (!this.paused) throw codeError("pause_required");
        if (this.state === "running" && typeof this.#adapter.steer === "function" && typeof this.#adapter.followUp === "function") {
          if (method === "follow_up") await this.#adapter.followUp(text);
          else await this.#adapter.steer(text);
          this.#publish("injected", { method: method === "follow_up" ? method : "steer" });
        } else {
          if (this.#held.length >= 16) throw codeError("pi_injection_queue_full");
          this.#held.push(text);
          this.#publish("queued", { count: this.#held.length });
        }
      } else if (action === "new_session") {
        if (this.state === "running" || this.paused) throw codeError("agent_busy");
        const res = await this.#adapter.resetSession();
        if (res?.cancelled) throw codeError("new_session_cancelled");
        if (res?.contextId) this.contextId = res.contextId;
        else this.contextId = randomUUID();
        this.state = "idle";
        this.#stateSequence++;
        this.#pendingPermissions.clear();
        this.#publish("context_changed");
      } else if (action === "permission") {
        const key = String(permission_id ?? id ?? "");
        const pending = this.#pendingPermissions.has(key)
          || this.#history.some((event) => event.kind === "permission_ask" && String(event.id) === key);
        const validDecision = typeof confirmed === "boolean"
          || ["allow", "deny", "cancel", "cancelled"].includes(decision)
          || (typeof optionId === "string" && optionId.length > 0);
        if (!pending || !validDecision) throw codeError("unknown_permission_request");
        await this.#adapter.respondPermission(key, { confirmed, decision, optionId });
        this.#pendingPermissions.delete(key);
      } else if (action === "cancel") {
        if (typeof this.#adapter.cancel === "function") await this.#adapter.cancel();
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
