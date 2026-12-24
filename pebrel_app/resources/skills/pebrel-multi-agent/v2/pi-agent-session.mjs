import { randomUUID } from "node:crypto";
import { PiRpcClient } from "./pi-rpc-client.mjs";
import { BaseAgentSession, codeError, contextTokens, reportedLimit } from "./provider-adapter.mjs";
import { providerQuota } from "./member-quota-signals.mjs";

export class PiProviderAdapter {
  #client;
  #listeners = new Set();
  #state = "idle";
  #stopReason = null;
  #limit;
  #usage = {};
  #quota = null;
  #exit = undefined;
  #dialogs = new Map();

  constructor({ client, ...options } = {}) {
    this.kind = "pi";
    this.#client = client ?? new PiRpcClient(options);
    this.#client.subscribe((event) => this.#receive(event));
    this.#client.closed.then(({ code, signal }) => {
      this.#state = "exited";
      this.#exit = { code, signal };
      this.#dialogs.clear();
      this.#emit({ kind: "process_exit", code, signal });
    });
  }

  get client() {
    return this.#client;
  }

  subscribe(listener) {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  #emit(event) {
    for (const listener of [...this.#listeners]) {
      try {
        listener(event);
      } catch {}
    }
  }

  status() {
    return {
      context_limit_tokens: this.#limit,
      state: this.#state,
      pid: this.#client.pid,
      exit: this.#exit,
      stopReason: this.#stopReason,
      quota: this.#quota,
      waitingInput: this.#dialogs.size > 0,
    };
  }

  async start() {
    const reply = await this.#client.request({ type: "get_state" });
    this.#limit = reportedLimit(reply?.data ?? reply);
  }

  send(text) {
    return this.#client.prompt(text);
  }

  steer(text) {
    return this.#client.steer(text);
  }

  followUp(text) {
    return this.#client.followUp(text);
  }

  compact() {
    return this.#client.request({ type: 'compact' });
  }

  cancel() {
    return this.#client.abort();
  }

  async resetSession() {
    const reply = await this.#client.request({ type: "new_session" });
    if (reply?.data?.cancelled) throw codeError("pi_new_session_cancelled");
    this.#state = "idle";
    this.#stopReason = null;
    this.#quota = null;
    this.#dialogs.clear();
    return { contextId: randomUUID() };
  }

  async respondPermission(id, { confirmed, decision, optionId } = {}) {
    const dialog = this.#dialogs.get(id);
    const allow = typeof confirmed === "boolean" ? confirmed : decision === "allow";
    if (dialog?.method === "select") {
      const opts = dialog.options || [];
      if (!allow) {
        const denyOpt = opts.find((o) => /deny|reject|block|cancel|no|拒绝|取消/i.test(String(o)));
        await this.#client.respondToExtensionUI(id, denyOpt != null ? { value: String(denyOpt) } : { cancelled: true });
      } else {
        const allowOpt = optionId ?? opts.find((o) => /allow.*once|once|allow|approve|yes|confirm|允许|放行|同意/i.test(String(o))) ?? opts[0];
        await this.#client.respondToExtensionUI(id, allowOpt != null ? { value: String(allowOpt) } : { confirmed: true });
      }
    } else {
      await this.#client.respondToExtensionUI(id, { confirmed: allow });
    }
    this.#dialogs.delete(id);
    this.#emit({ kind: "permission_resolved", id });
  }

  stop() {
    return this.#client.close();
  }

  #firstCacheRead;
  #sawAssistantEnd = false;

  #receive(event) {
    if (event.type === "agent_start") {
      this.#usage = {};
      this.#firstCacheRead = undefined;
      this.#sawAssistantEnd = false;
      this.#state = "running";
      this.#stopReason = null;
      this.#quota = null;
      this.#emit({ kind: "running" });
    } else if (event.type === 'message_update' && ['text_delta', 'thinking_delta'].includes(event.assistantMessageEvent?.type)) {
      this.#emit({ kind: event.assistantMessageEvent.type, text: String(event.assistantMessageEvent.delta).slice(0, 32768) });
    } else if (event.type === "tool_execution_start" || event.type === "tool_execution_end") {
      this.#emit({ kind: event.type, tool_call_id: event.toolCallId, tool_name: event.toolName ?? "", failed: Boolean(event.isError) });
    } else if (event.type === "message_end" && event.message?.role === "assistant") {
      const request = {};
      if (!this.#sawAssistantEnd) {
        this.#sawAssistantEnd = true;
        this.#firstCacheRead = event.message.usage?.cacheRead;
      }
      for (const [key, field] of Object.entries({ input: 'input_tokens', output: 'output_tokens', cacheRead: 'cache_read_tokens', cacheWrite: 'cache_write_tokens' })) {
        const n = event.message.usage?.[key];
        if (!Number.isSafeInteger(n) || n < 0) continue;
        request[field] = n;
        this.#usage[field] = (this.#usage[field] ?? 0) + n;
      }
      this.#limit = reportedLimit(event.message) ?? this.#limit;
      const context = contextTokens(request);
      if (context != null) {
        this.#usage.context_tokens = context;
        this.#emit({ kind: 'context_usage', context_tokens: context });
      }
      const cost = event.message.usage?.cost?.total;
      if (Number.isFinite(cost) && cost >= 0) this.#usage.cost_usd = (this.#usage.cost_usd ?? 0) + cost;
      this.#stopReason = event.message.stopReason ?? null;
      this.#quota = this.#stopReason === "error" ? providerQuota(event.message.error ?? event.message.errorMessage) : null;
    } else if (event.type === "auto_retry_end") {
      this.#quota = event.success ? null : providerQuota(event.finalError) ?? this.#quota;
    } else if (event.type === "agent_settled") {
      this.#state = "finished";
      this.#emit({
        kind: "turn_end",
        usage: Object.keys(this.#usage).length ? this.#usage : null,
        first_cache_read: this.#firstCacheRead,
        stop_reason: this.#stopReason,
        truncated: this.#stopReason === "length",
        aborted: Boolean(event.aborted),
      });
    } else if (event.type === "auto_compaction_end" && event.result && !event.aborted) {
      this.#emit({ kind: "compacted", mode: "auto", before_tokens: event.result.tokensBefore,
        after_tokens: event.result.tokensAfter });
    } else if (event.type === "extension_ui_request") {
      if (["select", "confirm", "input", "editor"].includes(event.method)) {
        this.#dialogs.set(event.id, { method: event.method, options: Array.isArray(event.options) ? event.options : [] });
      }
      if (event.method === "confirm" || event.method === "select") {
        const message = [event.title, event.message].filter(Boolean).join(": ") || "Permission required";
        this.#emit({ kind: "permission_ask", id: event.id, message, ...(Array.isArray(event.options) ? { options: event.options } : {}) });
      }
    }
  }
}

export class PiAgentSession extends BaseAgentSession {
  constructor({ target, client, adapter, ...options }) {
    const resolvedAdapter = adapter ?? new PiProviderAdapter({ client, ...options });
    super({ target, adapter: resolvedAdapter });
    this.client = resolvedAdapter.client;
  }
}
