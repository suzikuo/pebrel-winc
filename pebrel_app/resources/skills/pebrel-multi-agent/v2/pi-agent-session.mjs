import { EventEmitter } from "node:events";
import { randomUUID } from "node:crypto";
import { PiRpcClient } from "./pi-rpc-client.mjs";
import { providerQuota } from "./member-quota-signals.mjs";

function codeError(code) { return Object.assign(new Error(code), { code, status: 409 }); }

export class PiAgentSession extends EventEmitter {
  #tail = Promise.resolve();
  #history = [];
  #held = [];
  #sequence = 0;
  #stateSequence = 0;
  #stopReason = null;
  #quota = null;
  #dialogs = new Set();

  constructor({ target, client, ...options }) {
    super();
    this.target = Object.freeze({ ...target });
    this.id = randomUUID();
    this.contextId = this.id;
    this.client = client ?? new PiRpcClient(options);
    this.state = "idle";
    this.paused = false;
    this.client.subscribe((event) => this.#receive(event));
    this.client.closed.then(({ code, signal }) => {
      this.state = "exited";
      this.#stateSequence++;
      this.exit = { code, signal };
      this.#publish("process_exit", this.exit);
    });
  }

  #publish(kind, data = {}) {
    const event = { seq: ++this.#sequence, kind, ...data };
    this.#history.push(event);
    if (this.#history.length > 256) this.#history.shift();
    this.emit(kind, event);
  }

  #receive(event) {
    if (event.type === "agent_start") {
      if (this.state !== "running") this.#stateSequence++;
      this.state = "running";
      this.#stopReason = null;
      this.#quota = null;
      this.#publish("running");
    } else if (event.type === "message_update" && event.assistantMessageEvent?.type === "text_delta") {
      this.#publish("text_delta", { text: String(event.assistantMessageEvent.delta).slice(0, 32768) });
    } else if (event.type === "tool_execution_start" || event.type === "tool_execution_end") {
      this.#publish(event.type, { tool_name: event.toolName ?? "", failed: Boolean(event.isError) });
    } else if (event.type === "message_end" && event.message?.role === "assistant") {
      this.#stopReason = event.message.stopReason ?? null;
      this.#quota = this.#stopReason === "error" ? providerQuota(event.message.error ?? event.message.errorMessage) : null;
    } else if (event.type === "auto_retry_end") {
      this.#quota = event.success ? null : providerQuota(event.finalError) ?? this.#quota;
    } else if (event.type === "agent_settled") {
      this.state = "finished";
      this.#stateSequence++;
      const signal = this.#quota;
      this.#quota = !event.aborted && signal ? { context: this.contextId, seq: this.#stateSequence, signal } : null;
      this.#publish("turn_end", { stop_reason: this.#stopReason, truncated: this.#stopReason === "length", aborted: Boolean(event.aborted) });
      void this.#serialize(() => this.#drainHeld()).catch((error) => this.#publish("command_failed", { error: error.code ?? error.message }));
    } else if (event.type === "extension_ui_request") {
      if (["select", "confirm", "input", "editor"].includes(event.method)) this.#dialogs.add(event.id);
      if (event.method === "confirm" && event.title === "Pebrel permission") {
        this.#publish("permission_ask", { id: event.id, message: event.message });
      }
    }
  }

  #serialize(callback) {
    const result = this.#tail.then(() => {
      if (this.state === "exited") throw codeError("pi_process_exited");
      return callback();
    });
    this.#tail = result.catch(() => {});
    return result;
  }

  async ready() { await this.client.request({ type: "get_state" }); }

  get pane() {
    return { ...this.target, task_state: this.state, state_change_seq: this.#stateSequence,
      ...(this.#quota?.context ? { provider_quota: this.#quota } : {}),
      ...(this.#dialogs.size ? { rpc_waiting_input: true } : {}),
      exited: this.state === "exited", exit_code: this.exit?.code ?? null,
      agent: { kind: "pi", session_id: this.contextId, generation: this.id } };
  }

  snapshot(since = 0) {
    return { id: this.id, pid: this.client.pid, target: this.target,
      pane: this.pane, paused: this.paused, queued: this.#held.length, exit: this.exit,
      stop_reason: this.#stopReason, last_seq: this.#sequence,
      missed: since > 0 && since < (this.#history[0]?.seq ?? 1) - 1,
      events: this.#history.filter(({ seq }) => seq > since) };
  }

  send_turn(text, expectedContext) {
    return this.#serialize(() => {
      if (expectedContext && this.contextId !== expectedContext) throw codeError("stale_agent_session");
      if (this.paused || this.#dialogs.size) throw codeError("agent_paused");
      if (this.state === "running") throw codeError("target_busy");
      return this.#prompt(text);
    });
  }

  async #prompt(text) {
    const sequence = this.#stateSequence;
    const reply = await this.client.prompt(text);
    if (this.#stateSequence === sequence) {
      if (reply.data?.disposition === "handled") {
        this.state = "finished";
        this.#stateSequence += 2;
        this.#publish("turn_end", { handled: true });
      } else if (reply.data?.disposition === "started") {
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

  control(action, { text, id, confirmed, method } = {}) {
    return this.#serialize(async () => {
      if (action === "pause" || action === "resume") {
        this.paused = action === "pause";
        this.#publish(action);
        await this.#drainHeld();
      } else if (action === "inject") {
        if (typeof text !== "string" || !text.trim() || text.length > 16384) throw codeError("invalid_injection");
        if (!this.paused) throw codeError("pause_required");
        if (this.state === "running") {
          if (method === "follow_up") await this.client.followUp(text);
          else await this.client.steer(text);
          this.#publish("injected", { method: method === "follow_up" ? method : "steer" });
        } else {
          if (this.#held.length >= 16) throw codeError("pi_injection_queue_full");
          this.#held.push(text);
          this.#publish("queued", { count: this.#held.length });
        }
      } else if (action === "new_session") {
        if (this.state === "running" || this.paused) throw codeError("agent_busy");
        const reply = await this.client.request({ type: "new_session" });
        if (reply.data?.cancelled) throw codeError("pi_new_session_cancelled");
        this.contextId = randomUUID();
        this.state = "idle";
        this.#stateSequence++;
        this.#publish("context_changed");
      } else if (action === "permission") {
        const pending = this.#history.some((event) => event.kind === "permission_ask" && event.id === id);
        if (!pending || typeof confirmed !== "boolean") throw codeError("unknown_permission_request");
        await this.client.respondToExtensionUI(id, { confirmed });
        this.#dialogs.delete(id);
      } else throw codeError("unknown_pi_action");
      return this.snapshot(this.#sequence);
    });
  }

  close() { return this.client.close(); }
}
