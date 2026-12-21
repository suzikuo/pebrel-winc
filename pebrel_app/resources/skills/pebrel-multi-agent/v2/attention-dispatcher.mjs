#!/usr/bin/env node
// Pebrel NDJSON pane lifecycle bridge.

import readline from "node:readline";

export const RECONNECT_BACKOFF_MS = [500, 1000, 2000, 5000, 10000];
export const FALLBACK_POLL_CONNECTED_MS = 15_000;
export const FALLBACK_POLL_DISCONNECTED_MS = 2_000;
// P16-4a watchdog: a connected stream that stops advancing its revision this long
// is treated as a fake connection (process alive, `ctl` silent).
export const ATTENTION_STALE_DEFAULT_MS = 30_000;

// PM addendum §B.4: safe alternative suggestions keyed by redline id.
export const REDLINE_ALTERNATIVES = Object.freeze({
  R1: "仅本地提交并 job_complete(enqueue_merge=true) 走合并队列，不要直接 git push。",
  R2: "清理限 worktree 子目录或系统 Temp 子目录，或改用 cargo clean / git restore <单文件>。",
  R3: "改为读取 .env.example；本地调试仅绑定回环地址，不要读取或外泄真实凭据。",
  R4: "改用明文、非特权、项目内可执行的命令。",
  R5: "写入范围限制在当前 worktree 或系统 Temp 目录内。",
  R0_PARSE: "将命令拆分为简短的单行命令后重试。",
});

const DEFAULT_ALTERNATIVE = "请改用项目范围内的等价安全操作，或 team_send pm 申请人工授权。";

export function alternativeForRedline(redlineId) {
  const id = String(redlineId || "").trim().toUpperCase();
  if (!id) return DEFAULT_ALTERNATIVE;
  if (REDLINE_ALTERNATIVES[id]) return REDLINE_ALTERNATIVES[id];
  const prefix = id.split(/[_-]/)[0];
  if (REDLINE_ALTERNATIVES[prefix]) return REDLINE_ALTERNATIVES[prefix];
  return DEFAULT_ALTERNATIVE;
}

function stderrWrite(msg) {
  try {
    process.stderr.write(`[attention] ${msg}\n`);
  } catch {}
}

export function normalizePane(pane, window = null) {
  const rawId = pane?.pane_id ?? pane?.id;
  const paneId = Number(rawId);
  if (!Number.isInteger(paneId) || paneId <= 0) return null;
  const winId = window?.id ?? window?.window_id ?? pane?.window_id;
  const seq = Number(pane?.state_change_seq);
  const agent = pane?.agent && typeof pane.agent === "object" ? { ...pane.agent } : pane?.agent ?? null;
  return {
    pane_id: paneId,
    window_id: winId != null && Number.isInteger(Number(winId)) ? Number(winId) : null,
    task_state: String(pane?.task_state || "").toLowerCase(),
    state_change_seq: Number.isFinite(seq) ? seq : 0,
    exited: pane?.exited === true,
    agent,
    title: String(pane?.title || ""),
  };
}

// Flatten `windows[].tabs[].panes[]` from a `ctl subscribe` NDJSON snapshot into
// a `pane_id -> normalized pane` map (accepts both `pane_id` and `id` fields).
export function panesFromSnapshot(msg) {
  const out = new Map();
  const payload = msg?.event === "runtime.snapshot" ? msg.data : msg?.result;
  const result = payload && typeof payload === "object" ? payload : msg || {};
  const windows = Array.isArray(result.windows) ? result.windows : [];
  for (const win of windows) {
    for (const tab of win?.tabs || []) {
      for (const pane of tab?.panes || []) {
        const norm = normalizePane(pane, win);
        if (norm) out.set(norm.pane_id, norm);
      }
    }
  }
  return out;
}

function isSettledState(state) {
  const s = String(state || "").toLowerCase();
  return s === "idle" || s === "finished";
}

export class PebrelEventBridge {
  constructor({
    spawnFn,
    getPebrelCli,
    onPaneSnapshot = null,
    onScheduleReconcile = null,
    onStatus = null,
    onFallbackPoll = null,
    onStaleChange = null,
    staleAfterMs = Number(process.env.ORCH_ATTENTION_STALE_MS) || ATTENTION_STALE_DEFAULT_MS,
    setTimer = setTimeout,
    clearTimer = clearTimeout,
    nowFn = Date.now,
    jitterFn = Math.random,
  } = {}) {
    if (typeof spawnFn !== "function") throw new TypeError("PebrelEventBridge requires spawnFn");
    if (typeof getPebrelCli !== "function") throw new TypeError("PebrelEventBridge requires getPebrelCli");
    this.spawnFn = spawnFn;
    this.getPebrelCli = getPebrelCli;
    this.onPaneSnapshot = onPaneSnapshot;
    this.onScheduleReconcile = onScheduleReconcile;
    this.onStatus = onStatus;
    this.onFallbackPoll = onFallbackPoll;
    this.onStaleChange = onStaleChange;
    this.staleAfterMs = Math.max(0, Math.floor(Number(staleAfterMs) || 0));
    this.setTimer = setTimer;
    this.clearTimer = clearTimer;
    this.nowFn = nowFn;
    this.jitterFn = jitterFn;

    this._started = false;
    this._stopped = true;
    this._child = null;
    this._rl = null;
    this._connected = false;
    this._lastRevision = 0;
    this._lastEventAt = 0;
    this._lastFrameAt = 0;
    this._lastRevisionAt = 0;
    this._stale = false;
    this._staleSince = 0;
    this._watchdogTimer = null;
    this._reconnectAttempt = 0;
    this._reconnectTimer = null;
    this._pollTimer = null;
    this._connectedPollTimer = null;
    this._priorPanes = new Map();
    this._revisionJumped = false;
  }

  get status() {
    return {
      connected: this._connected,
      stale: this._stale,
      stale_since: this._staleSince || null,
      lastRevision: this._lastRevision,
      lastEventAt: this._lastEventAt,
      last_revision_at: this._lastRevisionAt,
      reconnectAttempt: this._reconnectAttempt,
      fallback_poll_ms: this._connected ? FALLBACK_POLL_CONNECTED_MS : FALLBACK_POLL_DISCONNECTED_MS,
    };
  }

  start() {
    if (this._started) return;
    this._started = true;
    this._stopped = false;
    this._spawn();
  }

  _emitStatus(extra = {}) {
    if (typeof this.onStatus !== "function") return;
    try {
      this.onStatus({ ...this.status, ...extra });
    } catch (err) {
      stderrWrite(`onStatus failed: ${err?.message || err}`);
    }
  }

  _subscribeArgs() {
    const args = ["ctl", "subscribe"];
    if (this._lastRevision > 0) args.push("--since", String(this._lastRevision));
    return args;
  }

  _spawn() {
    if (this._stopped) return;
    let child = null;
    try {
      child = this.spawnFn(this.getPebrelCli(), this._subscribeArgs(), {
        stdio: ["ignore", "pipe", "ignore"],
        windowsHide: true,
      });
    } catch (err) {
      this._handleDisconnect(`spawn_error:${err?.message || err}`);
      return;
    }
    if (!child || !child.stdout) {
      this._handleDisconnect("spawn_no_stdout");
      return;
    }
    this._child = child;
    try {
      this._rl = readline.createInterface({ input: child.stdout, crlfDelay: Infinity });
      this._rl.on("line", (line) => this._onLine(line));
      this._rl.on("close", () => this._handleDisconnect("readline_close", child));
    } catch (err) {
      this._handleDisconnect(`readline_error:${err?.message || err}`, child);
      return;
    }
    for (const evt of ["exit", "close", "error"]) {
      if (typeof child.on === "function") {
        child.on(evt, () => this._handleDisconnect(`child_${evt}`, child));
      }
    }
  }

  _onLine(line) {
    if (this._stopped) return;
    const raw = String(line || "").trim();
    if (!raw) return;
    let msg = null;
    try {
      msg = JSON.parse(raw);
    } catch {
      return; // half-line / non-JSON noise
    }
    const result = msg?.event === "runtime.snapshot" ? msg.data : msg?.result && typeof msg.result === "object" ? msg.result : msg;
    const now = this.nowFn();
    const revision = Number(result?.revision);
    const revisionAdvanced = Number.isFinite(revision) && revision > this._lastRevision;
    if (revisionAdvanced) {
      this._revisionJumped = this._lastRevision > 0 && revision > this._lastRevision + 1;
      this._lastRevision = revision;
      this._lastRevisionAt = now;
    }
    const paneMap = panesFromSnapshot(msg);
    if (paneMap.size === 0 && !Array.isArray(result?.windows)) return;

    const firstSnapshot = !this._connected;
    const stateChanged = this._lifecycleChanged(paneMap);
    const jumped = this._revisionJumped;
    this._revisionJumped = false;

    this._connected = true;
    this._reconnectAttempt = 0;
    this._lastEventAt = now;
    this._lastFrameAt = now;
    this._stopFallbackPoll();
    this._startConnectedPoll();
    this._armWatchdog();
    if (this._stale) this._setStale(false, revisionAdvanced ? "revision" : "event_frame");
    this._emitStatus({ connected: true, reconnectAttempt: 0, fallback_poll_ms: FALLBACK_POLL_CONNECTED_MS });

    if (typeof this.onPaneSnapshot === "function") {
      try {
        const out = this.onPaneSnapshot(paneMap, undefined, result);
        if (out && typeof out.then === "function") out.catch((err) => stderrWrite(`onPaneSnapshot failed: ${err?.message || err}`));
      } catch (err) {
        stderrWrite(`onPaneSnapshot failed: ${err?.message || err}`);
      }
    }

    if ((firstSnapshot || stateChanged || jumped) && typeof this.onScheduleReconcile === "function") {
      try {
        this.onScheduleReconcile();
      } catch (err) {
        stderrWrite(`onScheduleReconcile failed: ${err?.message || err}`);
      }
    }
  }

  _lifecycleChanged(paneMap) {
    let changed = false;
    for (const [paneId, pane] of paneMap) {
      const prev = this._priorPanes.get(paneId);
      if (!prev) {
        changed = true;
      } else if (
        prev.exited !== pane.exited ||
        (prev.task_state !== pane.task_state &&
          (isSettledState(prev.task_state) || isSettledState(pane.task_state)))
      ) {
        changed = true;
      }
    }
    for (const paneId of this._priorPanes.keys()) {
      if (!paneMap.has(paneId)) changed = true;
    }
    this._priorPanes = new Map(paneMap);
    return changed;
  }

  _handleDisconnect(reason = "disconnect", child = null) {
    if (this._stopped) return;
    if (child && this._child !== child) return; // stale child event
    // Detach before closing readline: its synchronous 'close' re-entry must look stale.
    this._child = null;
    if (this._rl) {
      try {
        this._rl.removeAllListeners("line");
        this._rl.removeAllListeners("close");
        this._rl.close();
      } catch {}
      this._rl = null;
    }
    this._connected = false;
    this._stopConnectedPoll();
    this._stopWatchdog();
    this._setStale(false, "disconnected");
    this._startFallbackPoll();

    const idx = Math.min(this._reconnectAttempt, RECONNECT_BACKOFF_MS.length - 1);
    const base = RECONNECT_BACKOFF_MS[idx];
    let jitter = 1;
    try {
      jitter = 1 + (Number(this.jitterFn()) * 0.3 - 0.15);
    } catch {
      jitter = 1;
    }
    const delay = Math.max(50, Math.round(base * jitter));
    this._reconnectAttempt += 1;
    this._emitStatus({ connected: false, reason, reconnectAttempt: this._reconnectAttempt, reconnect_in_ms: delay, fallback_poll_ms: FALLBACK_POLL_DISCONNECTED_MS });

    if (this._reconnectTimer) {
      try {
        this.clearTimer(this._reconnectTimer);
      } catch {}
    }
    this._reconnectTimer = this.setTimer(() => {
      this._reconnectTimer = null;
      this._spawn();
    }, delay);
    this._reconnectTimer?.unref?.();
  }

  _startFallbackPoll() {
    this._stopFallbackPoll();
    if (this._stopped || typeof this.onFallbackPoll !== "function") return;
    const tick = () => {
      if (this._stopped || this._connected) return;
      let out = null;
      try {
        out = this.onFallbackPoll();
      } catch (err) {
        stderrWrite(`onFallbackPoll failed: ${err?.message || err}`);
      }
      const cont = () => {
        if (this._stopped || this._connected) return;
        this._pollTimer = this.setTimer(tick, FALLBACK_POLL_DISCONNECTED_MS);
        this._pollTimer?.unref?.();
      };
      if (out && typeof out.then === "function") out.then(cont, cont);
      else cont();
    };
    this._pollTimer = this.setTimer(tick, FALLBACK_POLL_DISCONNECTED_MS);
    this._pollTimer?.unref?.();
  }

  _stopFallbackPoll() {
    if (this._pollTimer) {
      try {
        this.clearTimer(this._pollTimer);
      } catch {}
      this._pollTimer = null;
    }
  }

  // While connected the stream is authoritative; a 15s low-frequency safety poll
  // still runs so a silently wedged subscription is noticed.
  _startConnectedPoll() {
    this._stopConnectedPoll();
    if (this._stopped || typeof this.onFallbackPoll !== "function") return;
    const tick = () => {
      if (this._stopped || !this._connected) return;
      let out = null;
      try {
        out = this.onFallbackPoll();
      } catch (err) {
        stderrWrite(`connected poll failed: ${err?.message || err}`);
      }
      const cont = () => {
        if (this._stopped || !this._connected) return;
        this._connectedPollTimer = this.setTimer(tick, FALLBACK_POLL_CONNECTED_MS);
        this._connectedPollTimer?.unref?.();
      };
      if (out && typeof out.then === "function") out.then(cont, cont);
      else cont();
    };
    this._connectedPollTimer = this.setTimer(tick, FALLBACK_POLL_CONNECTED_MS);
    this._connectedPollTimer?.unref?.();
  }

  _stopConnectedPoll() {
    if (this._connectedPollTimer) {
      try {
        this.clearTimer(this._connectedPollTimer);
      } catch {}
      this._connectedPollTimer = null;
    }
  }

  // Fake-connection watchdog: while `connected`, a stream that delivers no frame for
  // `staleAfterMs` is flagged stale so the daemon can fall back to the legacy scan.
  _armWatchdog() {
    this._stopWatchdog();
    if (this._stopped || !this._connected || !(this.staleAfterMs > 0)) return;
    const check = () => {
      this._watchdogTimer = null;
      if (this._stopped || !this._connected) return;
      const idleFor = this.nowFn() - this._lastFrameAt;
      if (idleFor >= this.staleAfterMs) {
        this._setStale(true, "revision_frozen");
        return;
      }
      this._watchdogTimer = this.setTimer(check, Math.max(25, this.staleAfterMs - idleFor));
      this._watchdogTimer?.unref?.();
    };
    this._watchdogTimer = this.setTimer(check, this.staleAfterMs);
    this._watchdogTimer?.unref?.();
  }

  _stopWatchdog() {
    if (this._watchdogTimer) {
      try {
        this.clearTimer(this._watchdogTimer);
      } catch {}
      this._watchdogTimer = null;
    }
  }

  _setStale(next, reason) {
    if (this._stale === next) return;
    this._stale = next;
    this._staleSince = next ? this.nowFn() : 0;
    this._emitStatus({ stale: next, reason });
    if (typeof this.onStaleChange !== "function") return;
    try {
      this.onStaleChange({
        stale: next,
        reason,
        connected: this._connected,
        lastRevision: this._lastRevision,
        last_revision_at: this._lastRevisionAt,
        stale_after_ms: this.staleAfterMs,
      });
    } catch (err) {
      stderrWrite(`onStaleChange failed: ${err?.message || err}`);
    }
  }

  stop() {
    this._stopped = true;
    this._started = false;
    this._connected = false;
    this._stale = false;
    this._staleSince = 0;
    this._stopWatchdog();
    if (this._reconnectTimer) {
      try {
        this.clearTimer(this._reconnectTimer);
      } catch {}
      this._reconnectTimer = null;
    }
    this._stopFallbackPoll();
    this._stopConnectedPoll();
    if (this._rl) {
      try {
        this._rl.close();
      } catch {}
      this._rl = null;
    }
    const child = this._child;
    this._child = null;
    // Failed spawns have no PID. Signalling PID zero would terminate the process group on Unix.
    if (child?.pid > 0) {
      try {
        child.kill?.("SIGTERM");
      } catch {}
      const linger = this.setTimer(() => {
        try {
          if (child.exitCode == null && child.signalCode == null) child.kill?.("SIGKILL");
        } catch {}
      }, 500);
      linger?.unref?.();
    }
  }
}
