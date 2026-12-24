import { randomUUID } from "node:crypto";
import { AcpClient } from "./acp-client.mjs";
import { BaseAgentSession, codeError, reportedLimit } from "./provider-adapter.mjs";
import { providerQuota } from "./member-quota-signals.mjs";
import { getCli } from "../scripts/cli-catalog.mjs";

const TUI_COMMAND = /^\/[a-z][a-z0-9_-]*$/i;
const DEFAULT_COMPACT_CANDIDATES = ["compact", "compress"];

function compactCandidates(configured) {
  if (configured === null) return [];
  if (configured === undefined) return DEFAULT_COMPACT_CANDIDATES;
  if (typeof configured === "string" && TUI_COMMAND.test(configured)) return [configured.slice(1).toLowerCase()];
  return [];
}

const EDIT_TOOL_RE = /^(?:write_file|edit_file|replace_file_content|multi_replace_file_content|create_file|delete_file|write|edit|apply_patch|str_replace_editor|notebook_edit)$/i;
const EXEC_TOOL_RE = /^(?:run_command|bash|sh|powershell|execute|execute_command|terminal|command)$/i;

/**
 * Translate an ACP session/request_permission toolCall payload into an
 * orch-daemon approval engine request (evaluated by L0..L3 + redlines).
 */
export function acpToolCallToEvalRequest(toolCall, member = {}, isPm = false) {
  const tc = toolCall && typeof toolCall === "object" ? toolCall : {};
  const raw = tc.rawInput && typeof tc.rawInput === "object"
    ? tc.rawInput
    : tc.args && typeof tc.args === "object"
      ? tc.args
      : {};
  const name = String(tc.name || "");
  const acpKind = String(tc.kind || "").toLowerCase();
  const locPath = Array.isArray(tc.locations) ? tc.locations.find((l) => l?.path)?.path : "";
  const targetPath = String(
    raw.TargetFile || raw.Path || raw.path || raw.file_path || raw.filePath || raw.DirectoryPath || locPath || "",
  );

  let kind = "command";
  let toolName = name || acpKind || "tool";
  let command = "";

  if (name === "call_mcp_tool" || name.startsWith("mcp__")) {
    kind = "mcp";
    toolName = raw.ServerName ? `${raw.ServerName}:${raw.ToolName || ""}` : name;
  } else if (acpKind === "edit" || acpKind === "delete" || EDIT_TOOL_RE.test(name)) {
    kind = "file_write";
  } else if (acpKind === "read" || acpKind === "search" || acpKind === "fetch") {
    kind = "read";
  } else if (acpKind === "execute" || EXEC_TOOL_RE.test(name)) {
    kind = "command";
    command = String(raw.CommandLine || raw.command || raw.cmd || tc.title || "");
  } else if (targetPath) {
    kind = "read";
  } else {
    command = String(raw.CommandLine || raw.command || raw.cmd || tc.title || "");
  }

  return {
    pane_id: member.pane_id ?? null,
    window_id: member.window_id ?? null,
    member_id: member.id || "unknown",
    member_role: member.role || "worker",
    member_approve: member.approve,
    source: "acp",
    kind,
    tool_name: toolName,
    command,
    target_path: targetPath,
    worktree: member.worktree || null,
    policy: member.worktree ? "worktree" : "mailbox",
    is_pm: Boolean(isPm),
  };
}

function pickPermissionOutcome(options = [], { confirmed, decision, optionId } = {}) {
  if (typeof optionId === "string" && optionId) {
    return { outcome: "selected", optionId };
  }
  if (decision === "cancel" || decision === "cancelled") {
    return { outcome: "cancelled" };
  }
  const allow = confirmed === true || decision === "allow";
  if (allow) {
    const opt =
      options.find((o) => o?.kind === "allow_once") ??
      options.find((o) => o?.kind === "allow_always") ??
      options.find((o) => o?.optionId === "allow") ??
      options.find((o) => !String(o?.kind || "").startsWith("reject"));
    return opt?.optionId ? { outcome: "selected", optionId: opt.optionId } : { outcome: "cancelled" };
  }
  const deny =
    options.find((o) => o?.kind === "reject_once") ??
    options.find((o) => o?.kind === "reject_always") ??
    options.find((o) => o?.optionId === "deny") ??
    options.find((o) => String(o?.kind || "").startsWith("reject"));
  return deny?.optionId ? { outcome: "selected", optionId: deny.optionId } : { outcome: "cancelled" };
}

function resolveModeId(availableModes, requestedMode) {
  if (!requestedMode || !Array.isArray(availableModes) || !availableModes.length) return null;
  const raw = String(requestedMode).trim().toLowerCase();
  const normalized = raw === "accept_edits" || raw === "acceptedits" ? "accept-edits" : raw;
  const hit = availableModes.find((m) => {
    const id = String(m?.id || "").toLowerCase();
    return id === raw || id === normalized;
  });
  return hit?.id ?? null;
}

function resolveModelId(availableModels, requestedModel) {
  if (!requestedModel || requestedModel === "default" || !Array.isArray(availableModels) || !availableModels.length) {
    return null;
  }
  const raw = String(requestedModel).trim().toLowerCase();
  const hit = availableModels.find((m) => String(m?.modelId || m?.id || "").toLowerCase() === raw);
  return hit?.modelId ?? hit?.id ?? null;
}

export class AcpProviderAdapter {
  #client;
  #listeners = new Set();
  #cwd;
  #mcpServers;
  #protocolVersion;
  #limit;
  #model;
  #mode;
  #effort;
  #sessionId = null;
  #compactCandidates = [];
  #compactCommand = null;

  get canCompact() { return Boolean(this.#compactCommand); }

  compact() {
    if (!this.#compactCommand) throw codeError("compact_unavailable");
    return this.send(`/${this.#compactCommand}`);
  }
  #contextId = randomUUID();
  #state = "idle";
  #stopReason = null;
  #quota = null;
  #exit = undefined;
  #startPromise = null;
  #pendingPermissions = new Map();
  #activeTools = new Map();

  constructor({
    kind = "acp",
    client,
    command = "agy",
    args = ["acp", "--stdio"],
    cwd = process.cwd(),
    env,
    useShell = false,
    mcpServers = [],
    protocolVersion = 1,
    model = null,
    mode = null,
    effort = null,
    compactCommand,
    requestTimeoutMs,
    shutdownGraceMs,
    maxFrameBytes,
  } = {}) {
    this.kind = kind;
    this.#cwd = cwd;
    this.#mcpServers = Array.isArray(mcpServers) ? mcpServers : [];
    this.#protocolVersion = protocolVersion;
    this.#model = model;
    this.#mode = mode;
    this.#effort = effort;
    this.#compactCandidates = compactCandidates(
      compactCommand !== undefined ? compactCommand : getCli(kind)?.tui?.compact,
    );
    this.#client =
      client ??
      new AcpClient({
        command,
        args,
        cwd,
        env,
        useShell,
        requestTimeoutMs,
        shutdownGraceMs,
        maxFrameBytes,
      });

    this.#client.setRequestHandler((req) => this.#onServerRequest(req));
    this.#client.subscribe((notification) => this.#onNotification(notification));
    this.#client.closed.then(({ code, signal }) => {
      this.#state = "exited";
      this.#exit = { code, signal };
      const pending = [...this.#pendingPermissions.keys()];
      this.#pendingPermissions.clear();
      this.#activeTools.clear();
      for (const id of pending) this.#emit({ kind: "permission_resolved", id, status: "cancelled", reason: "process_exit" });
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
      contextId: this.#contextId,
      pid: this.#client.pid ?? null,
      exit: this.#exit,
      stopReason: this.#stopReason,
      quota: this.#quota,
      waitingInput: this.#pendingPermissions.size > 0,
    };
  }

  async start() {
    if (this.#sessionId) return;
    if (this.#startPromise) return this.#startPromise;
    this.#startPromise = (async () => {
      await this.#client.initialize({ protocolVersion: this.#protocolVersion });
      const created = await this.#client.newSession({ cwd: this.#cwd, mcpServers: this.#mcpServers });
      if (!created?.sessionId) throw codeError("acp_session_missing", 502);
      this.#sessionId = created.sessionId;
      this.#contextId = created.sessionId;
      await this.#applyConfig(created);
    })();
    try {
      await this.#startPromise;
    } catch (error) {
      this.#startPromise = null;
      throw error;
    }
  }

  async #applyConfig(created) {
    const sessionId = this.#sessionId;
    if (!sessionId) return;
    const modeId = resolveModeId(created?.modes?.availableModes, this.#mode);
    if (modeId && modeId !== created?.modes?.currentModeId) {
      await this.#client.setMode({ sessionId, modeId }).catch(() => {});
    }
    this.#limit = reportedLimit(created);
    const modelId = resolveModelId(created?.models?.availableModels, this.#model);
    if (modelId && modelId !== created?.models?.currentModelId) {
      await this.#client.setModel({ sessionId, modelId }).then(reply => {
        const selected = created.models.availableModels.find(m => (m.modelId ?? m.id) === modelId);
        this.#limit = reportedLimit(reply) ?? reportedLimit(selected) ?? this.#limit;
      }).catch(() => {});
    } else if (created?.models?.currentModelId) {
      const current = created.models.availableModels?.find(m => (m.modelId ?? m.id) === created.models.currentModelId);
      this.#limit ??= reportedLimit(current);
    }
    if (this.#effort && Array.isArray(created?.configOptions)) {
      const opt = created.configOptions.find(
        (c) => c?.id === "thought_level" || c?.category === "thought_level",
      );
      const valid = opt?.options?.some((o) => String(o?.value).toLowerCase() === String(this.#effort).toLowerCase());
      if (opt && valid && String(opt.currentValue).toLowerCase() !== String(this.#effort).toLowerCase()) {
        await this.#client.setConfigOption({
          sessionId,
          configId: opt.id,
          value: String(this.#effort).toLowerCase(),
        }).catch(() => {});
      }
    }
  }

  async send(text) {
    if (this.#state === "exited") throw codeError(`${this.kind}_process_exited`);
    await this.start();
    const sessionId = this.#sessionId;
    this.#state = "running";
    this.#stopReason = null;
    this.#quota = null;
    this.#activeTools.clear();
    this.#emit({ kind: "running" });

    const turn = this.#client.prompt({ sessionId, text });
    void turn.then(
      (res) => {
        if (this.#state === "exited" || this.#sessionId !== sessionId) return;
        const stopReason = res?.stopReason ?? "end_turn";
        this.#stopReason = stopReason;
        this.#state = "finished";
        this.#activeTools.clear();
        const truncated = stopReason === "max_tokens" || stopReason === "length";
        const aborted = stopReason === "cancelled";
        this.#limit = reportedLimit(res) ?? this.#limit;
        const native = res?.usage;
        const usage = native ? { input_tokens: native.inputTokens, output_tokens: native.outputTokens,
          cache_read_tokens: native.cachedReadTokens ?? native.cacheReadTokens,
          cache_write_tokens: native.cachedWriteTokens ?? native.cacheWriteTokens } : null;
        this.#emit({ kind: "turn_end", stop_reason: stopReason, truncated, aborted, usage });
      },
      (error) => {
        if (this.#state === "exited" || this.#sessionId !== sessionId) return;
        const message = error?.rpcError?.message || error?.message || "acp_prompt_failed";
        this.#quota = providerQuota(error?.rpcError ?? message);
        this.#stopReason = "error";
        this.#state = "finished";
        this.#activeTools.clear();
        this.#emit({ kind: "turn_end", stop_reason: "error", truncated: false, aborted: false, error: message });
      },
    );
    return { disposition: "started" };
  }

  async resetSession() {
    await this.start();
    this.#compactCommand = null;
    const prevId = this.#sessionId;
    if (prevId) {
      await this.#client.closeSession(prevId).catch(() => {});
    }
    const created = await this.#client.newSession({ cwd: this.#cwd, mcpServers: this.#mcpServers });
    if (!created?.sessionId) throw codeError("acp_session_missing", 502);
    this.#sessionId = created.sessionId;
    this.#contextId = created.sessionId;
    this.#state = "idle";
    this.#stopReason = null;
    this.#quota = null;
    const pending = [...this.#pendingPermissions.keys()];
    this.#pendingPermissions.clear();
    this.#activeTools.clear();
    for (const id of pending) this.#emit({ kind: "permission_resolved", id, status: "cancelled", reason: "session_replaced" });
    await this.#applyConfig(created);
    return { contextId: this.#contextId };
  }

  async cancel() {
    if (this.#sessionId) await this.#client.cancel(this.#sessionId);
    const pending = [...this.#pendingPermissions.entries()];
    if (!pending.length) return;
    this.#pendingPermissions.clear();
    for (const [id, entry] of pending) {
      try { await this.#client.respond(entry.rpcId, { outcome: { outcome: "cancelled" } }); } catch {}
      this.#emit({ kind: "permission_resolved", id, status: "cancelled", reason: "cancelled" });
    }
  }

  async respondPermission(id, decision = {}) {
    const key = String(id ?? "");
    const entry = this.#pendingPermissions.get(key);
    if (!entry) throw codeError("unknown_permission_request");
    const outcome = pickPermissionOutcome(entry.options, decision);
    await this.#client.respond(entry.rpcId, { outcome });
    this.#pendingPermissions.delete(key);
    this.#emit({ kind: "permission_resolved", id: key });
  }

  stop() {
    return this.#client.close();
  }

  #onServerRequest(record) {
    if (record.method === "session/request_permission") {
      const params = record.params || {};
      if (params.sessionId && this.#sessionId && params.sessionId !== this.#sessionId) {
        return this.#client.respond(record.id, { outcome: { outcome: "cancelled" } });
      }
      const key = String(record.id);
      const toolCall = params.toolCall || null;
      const options = Array.isArray(params.options) ? params.options : [];
      this.#pendingPermissions.set(key, { rpcId: record.id, toolCall, options });
      this.#emit({
        kind: "permission_ask",
        id: key,
        message: toolCall?.title || toolCall?.name || "Permission required",
        tool_call: toolCall,
        options,
      });
      return undefined;
    }
    return this.#client.respondError(record.id, -32601, `Method not supported: ${record.method}`);
  }

  #onNotification(record) {
    if (record.method !== "session/update") return;
    const params = record.params || {};
    if (params.sessionId && this.#sessionId && params.sessionId !== this.#sessionId) return;
    const u = params.update;
    if (!u || typeof u !== "object") return;
    const kind = u.sessionUpdate;
    if (kind === 'usage_update') {
      this.#limit = reportedLimit(u) ?? reportedLimit({ contextWindow: u.size }) ?? this.#limit;
      this.#emit({ kind: 'context_usage', context_tokens: u.used });
    }
    if (kind === 'available_commands_update') {
      const names = new Set((Array.isArray(u.availableCommands) ? u.availableCommands : [])
        .map(command => String(command?.name ?? "").replace(/^\//, "").toLowerCase())
        .filter(Boolean));
      this.#compactCommand = this.#compactCandidates.find(name => names.has(name)) ?? null;
      return;
    }
    if (kind === 'agent_message_chunk' || kind === 'agent_thought_chunk') {
      const text = typeof u.content?.text === "string"
        ? u.content.text
        : typeof u.content === "string"
          ? u.content
          : "";
      if (text) this.#emit({ kind: kind === 'agent_thought_chunk' ? 'thinking_delta' : 'text_delta', text: text.slice(0, 32768) });
    } else if (kind === "tool_call") {
      const toolCallId = String(u.toolCallId || "");
      const toolName = String(u.name || u.title || u.kind || "tool");
      if (!toolCallId || !this.#activeTools.has(toolCallId)) {
        if (toolCallId) this.#activeTools.set(toolCallId, toolName);
        this.#emit({ kind: "tool_execution_start", tool_name: toolName, ...(toolCallId ? { tool_call_id: toolCallId } : {}) });
      }
    } else if (kind === "tool_call_update") {
      const toolCallId = String(u.toolCallId || "");
      const toolName = String(u.name || (toolCallId ? this.#activeTools.get(toolCallId) : null) || u.title || u.kind || "tool");
      if (toolCallId && !this.#activeTools.has(toolCallId)) {
        this.#activeTools.set(toolCallId, toolName);
        this.#emit({ kind: "tool_execution_start", tool_name: toolName, tool_call_id: toolCallId });
      }
      if (["completed", "failed", "error", "cancelled"].includes(u.status)) {
        if (toolCallId) this.#activeTools.delete(toolCallId);
        this.#emit({
          kind: "tool_execution_end",
          tool_name: toolName,
          ...(toolCallId ? { tool_call_id: toolCallId } : {}),
          failed: u.status !== "completed",
        });
      }
    }
  }
}

export class AcpAgentSession extends BaseAgentSession {
  constructor({ target, adapter, client, ...options }) {
    const resolvedAdapter = adapter ?? new AcpProviderAdapter({ client, ...options });
    super({ target, adapter: resolvedAdapter });
    this.client = resolvedAdapter.client;
  }
}
