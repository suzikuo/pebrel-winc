// Tier 2 AgentSession. Pebrel owns PTYs and state; callers own obligations and approvals.
import { EventEmitter } from "node:events";
import { createHash } from "node:crypto";
import { RECONNECT_BACKOFF_MS } from "./attention-dispatcher.mjs";
import { PebrelRuntimeClient } from "./pebrel-runtime-client.mjs";

const keyOf = (pane) => `${pane.window_id}:${pane.pane_id}`;
const active = new Set(["running", "attention", "waiting_input"]);
const settled = new Set(["idle", "finished"]);
const sameAgent = (a, b) => a?.kind === b?.kind && a?.session_id === b?.session_id
  && a?.agent_id === b?.agent_id && a?.generation === b?.generation;

function snapshotPanes(snapshot) {
  const panes = new Map();
  for (const window of snapshot.windows) {
    for (const tab of window.tabs) {
      for (const pane of tab.panes) {
        const row = { ...pane, window_id: window.id, pane_id: pane.id, tab_index: tab.index };
        panes.set(keyOf(row), row);
      }
    }
  }
  for (const exit of snapshot.pane_lifecycles || []) {
    if (exit.event !== "exited") continue;
    const key = keyOf(exit);
    const pane = panes.get(key);
    panes.set(key, { ...exit, ...pane, exited: true, exit_code: exit.exit_code ?? null });
  }
  return panes;
}

export class PebrelAgentSession extends EventEmitter {
  constructor({ client = new PebrelRuntimeClient(), allowLegacy = false } = {}) {
    super();
    this.client = client;
    this.allowLegacy = allowLegacy;
    this.panes = new Map();
    this.lastExit = 0;
    this.attempts = 0;
    client.on("connect", ({ resumed, replaced }) => {
      if (!resumed) this.panes.clear();
      if (replaced) this.lastExit = 0;
      this.attempts = 0;
      if (this.legacy) this.emit("legacy", false);
      this.legacy = false;
    });
    client.on("disconnect", () => {
      this.emit("status", this.status);
      this.reconnect();
    });
    client.on("frame", (frame) => this.apply(frame));
  }

  get status() {
    return { connected: Boolean(this.client.socket?.ready), stale: false, transport: "persistent_ipc",
      lastRevision: this.client.revision, reconnectAttempt: this.attempts };
  }

  start() {
    this.started = true;
    this.reconnect(0);
  }

  stop() {
    this.started = false;
    clearTimeout(this.timer);
    this.timer = null;
    this.client.close();
  }

  reconnect(delay = RECONNECT_BACKOFF_MS[Math.min(this.attempts, RECONNECT_BACKOFF_MS.length - 1)]) {
    if (!this.started || this.timer) return;
    this.timer = setTimeout(async () => {
      this.timer = null;
      if (!this.started) return;
      try {
        const result = await this.client.open();
        if (result.ok || !this.started) return;
        const wasLegacy = this.legacy;
        this.legacy = this.canUseLegacy(result);
        if (this.legacy && !wasLegacy) this.emit("legacy", true);
      } catch {
        // Endpoint discovery or socket setup can fail before an envelope exists.
      } finally {
        if (!this.client.socket?.ready) {
          this.attempts++;
          this.reconnect();
        }
      }
    }, delay);
    this.timer.unref();
  }

  withLegacyBridge(legacyBridge, observe) {
    this.on("legacy", (fallback) => fallback ? legacyBridge.start() : legacyBridge.stop());
    this.on("snapshot", observe);
    const session = this;
    return {
      start: () => session.start(),
      stop: () => { session.stop(); legacyBridge.stop(); },
      get status() { return session.legacy ? legacyBridge.status : session.status; },
    };
  }

  canUseLegacy(result) {
    if (this.client.confirmed) return false;
    const code = result?.error?.code;
    return code === "method_not_found" || (this.allowLegacy
      && ["runtime_endpoint_unavailable", "runtime_connection_lost", "runtime_request_timeout"].includes(code));
  }

  apply({ event, data, revision }) {
    if (event === "process_exited") {
      if (data.sequence <= this.lastExit) return;
      this.lastExit = data.sequence;
      this.emit("process_exit", { ...data, agent: this.panes.get(keyOf(data))?.agent ?? null });
    }
    if (event === "runtime.synced") this.emit("status", this.status);
    if (event !== "runtime.snapshot") return;
    this.emit("instance", this.instance(data));
    const current = snapshotPanes(data);
    let changed = this.panes.size !== current.size;
    for (const [key, pane] of current) {
      const previous = this.panes.get(key);
      const same = previous && sameAgent(previous.agent, pane.agent);
      changed ||= !same || previous?.state_change_seq !== pane.state_change_seq || previous?.exited !== pane.exited
        || previous?.provider_failure?.seq !== pane.provider_failure?.seq;
      if (pane.exited || !pane.agent) continue;
      if (same && active.has(previous.task_state) && settled.has(pane.task_state)
          && pane.state_change_seq > previous.state_change_seq) this.emit("turn_end", pane);
      if (pane.task_state === "attention" && (!same || previous.state_change_seq !== pane.state_change_seq)
          && !["selection", "confirmation", "input"].includes(pane.agent.attention_kind)) {
        this.emit("permission_ask", pane);
      }
    }
    this.panes = current;
    this.emit("snapshot", current, { revision, changed, instance: this.instance(data) });
  }

  send_turn(target, text) {
    const { window_id, pane_id, state_change_seq, agent } = target;
    if (!agent) return this.client.request("pane.prompt", { window_id, pane_id, text, submit: true }, { mutation: true });
    return this.client.request("agent.send_turn", { window_id, pane_id, text, expected: {
      kind: agent.kind, session_id: agent.session_id ?? null, state_change_seq,
    } }, { mutation: true });
  }

  instance(snapshot) {
    const generation = snapshot.instance_generation || (this.client.token &&
      createHash("sha256").update(this.client.token).digest("hex"));
    return { process_id: snapshot.process_id, instance_generation: generation };
  }

  async list() {
    const response = await this.client.request("runtime.snapshot");
    if (!response.ok) return response;
    return { ...response, result: { revision: response.result.revision, ...this.instance(response.result),
      panes: [...snapshotPanes(response.result).values()] } };
  }

  async wait(pane_id, window_id, afterSeq, timeoutMs) {
    const response = await this.client.open();
    if (!response.ok) return response;
    return new Promise((resolve) => {
      const done = (result) => {
        clearTimeout(timer);
        this.off("snapshot", observe);
        this.client.off("disconnect", disconnect);
        resolve(result);
      };
      const disconnect = () => done({ ok: false, error: { code: "runtime_connection_lost" } });
      const observe = (panes) => {
        const matches = [...panes.values()].filter((p) => p.pane_id === pane_id && (window_id == null || p.window_id === window_id));
        if (matches.length !== 1) return;
        const [pane] = matches;
        if (pane.exited) done({ ok: false, error: { code: "pane_exited" } });
        else if (pane.state_change_seq > afterSeq && pane.task_state !== "running") done({ ok: true, result: pane });
      };
      const timer = setTimeout(() => done({ ok: false, error: { code: "timeout" } }), timeoutMs);
      this.on("snapshot", observe);
      this.client.once("disconnect", disconnect);
      observe(this.panes);
    });
  }
}

export function createPebrelPaneOperations(ipc, runCli) {
  async function viaRuntime(operation, legacy, stillCurrent = null) {
    if (!ipc) return legacy();
    const result = await operation();
    return ipc.canUseLegacy(result) && (!stillCurrent || stillCurrent()) ? legacy() : result;
  }

  const defaultSendToPane = (paneId, windowId, text, stillCurrent) => {
    const a = ["pane", "send", String(paneId), text];
    if (windowId != null) a.push("--window", String(windowId));
    return viaRuntime(() => ipc.client.request("pane.prompt", {
      pane_id: paneId, window_id: windowId ?? null, text, submit: true,
    }, { mutation: true }), () => runCli(a, 8000), stillCurrent);
  };
  const defaultReadPane = (paneId, windowId, lines = 80) => {
    const a = ["pane", "read", String(paneId), "--lines", String(lines)];
    if (windowId != null) a.push("--window", String(windowId));
    return viaRuntime(() => ipc.client.request("pane.read", {
      pane_id: paneId, window_id: windowId ?? null, lines,
    }), () => runCli(a, 6000));
  };
  const defaultListPanes = () => viaRuntime(() => ipc.list(), () => runCli(["pane", "list"], 6000));
  const defaultSendKeyToPane = (paneId, windowId, key) => {
    const a = ["ctl", "send-key", "--pane", String(paneId), "--key", key];
    if (windowId != null) a.push("--window", String(windowId));
    if (key === "c") a.push("--control");
    return viaRuntime(() => ipc.client.request("pane.send_key", {
      pane_id: paneId, window_id: windowId ?? null, key, modifiers: { control: key === "c" },
    }, { mutation: true }), () => runCli(a, 5000));
  };
  const defaultWaitPaneAdvance = (paneId, windowId, afterSeq, timeoutMs) => {
    const a = ["pane", "wait", String(paneId), "--after-seq", String(afterSeq), "--timeout-ms", String(timeoutMs)];
    if (windowId != null) a.push("--window", String(windowId));
    return viaRuntime(() => ipc.wait(paneId, windowId, afterSeq, timeoutMs), () => runCli(a, timeoutMs + 2000));
  };
  return { viaRuntime, defaultSendToPane, defaultReadPane, defaultListPanes, defaultSendKeyToPane,
    defaultWaitPaneAdvance };
}

export function uniquePaneIds(panes) {
  const next = new Map();
  const ambiguous = new Set();
  for (const p of panes) {
    if (p?.rpc_session && p.pane_id == null && p.member_id) {
      next.set(p.member_id, p);
      continue;
    }
    const pid = Number(p?.pane_id);
    if (!Number.isFinite(pid) || ambiguous.has(pid)) continue;
    if (next.has(pid) && next.get(pid).window_id !== p.window_id) {
      next.set(pid, { pane_id: pid, ambiguous: true });
      ambiguous.add(pid);
    } else {
      next.set(pid, p);
    }
  }
  return next;
}
