#!/usr/bin/env node
// P16-4 attention fast path: Pebrel NDJSON event bridge + per-pane attention dispatcher.
// Fully dependency-light (node builtins only) and decoupled from the daemon reconcile
// lock: a slow reconcile (e.g. waiting on `/clear`) must never stall approval decisions.

import readline from "node:readline";
import crypto from "node:crypto";
import { parseAttentionScreen } from "../scripts/coord-wait.mjs";

export const RECONNECT_BACKOFF_MS = [500, 1000, 2000, 5000, 10000];
export const FALLBACK_POLL_CONNECTED_MS = 15_000;
export const FALLBACK_POLL_DISCONNECTED_MS = 2_000;
export const ATTENTION_DEBOUNCE_DEFAULT_MS = 80;
export const HALF_FRAME_RETRY_DELAYS_MS = [150, 350];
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

function isNonApprovalState(state) {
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
    const stateChanged = this._nonApprovalChanged(paneMap);
    const jumped = this._revisionJumped;
    this._revisionJumped = false;

    this._connected = true;
    this._reconnectAttempt = 0;
    this._lastEventAt = now;
    this._lastFrameAt = now;
    this._stopFallbackPoll();
    this._startConnectedPoll();
    this._armWatchdog();
    // Any incoming frame ends a stale window; the daemon re-disables the legacy
    // pane scan so both paths never `enter` the same screen twice.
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

  _nonApprovalChanged(paneMap) {
    let changed = false;
    for (const [paneId, pane] of paneMap) {
      const prev = this._priorPanes.get(paneId);
      if (!prev) {
        changed = true;
      } else if (
        prev.exited !== pane.exited ||
        (prev.task_state !== pane.task_state &&
          (isNonApprovalState(prev.task_state) || isNonApprovalState(pane.task_state)))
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
    if (child) {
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

function fingerprintReq(req) {
  const raw = [
    req?.member_id || req?.pane_id || "",
    req?.kind || "command",
    req?.tool_name || "",
    String(req?.command || "").trim(),
    String(req?.target_path || "").trim(),
  ].join("|");
  return crypto.createHash("sha256").update(raw).digest("hex").slice(0, 16);
}

import { hasNativeHooks } from "../scripts/cli-catalog.mjs";

export class AttentionDispatcher {
  constructor({
    paneRead,
    sendKey = async () => ({ ok: true }),
    verifyLeftAttention = async () => ({ verified: true }),
    readPaneSeq = async () => 0,
    evaluate,
    onVerdict,
    onPaneLeftAttention = null,
    getMembers = () => [],
    debounceMs = Number(process.env.ORCH_ATTENTION_DEBOUNCE_MS) || ATTENTION_DEBOUNCE_DEFAULT_MS,
    halfFrameRetries = 2,
    setTimer = setTimeout,
    clearTimer = clearTimeout,
    nowFn = Date.now,
  } = {}) {
    if (typeof paneRead !== "function") throw new TypeError("AttentionDispatcher requires paneRead");
    if (typeof evaluate !== "function") throw new TypeError("AttentionDispatcher requires evaluate");
    if (typeof onVerdict !== "function") throw new TypeError("AttentionDispatcher requires onVerdict");
    this.paneRead = paneRead;
    this.sendKey = sendKey;
    this.verifyLeftAttention = verifyLeftAttention;
    this.readPaneSeq = readPaneSeq;
    this.evaluate = evaluate;
    this.onVerdict = onVerdict;
    this.onPaneLeftAttention = onPaneLeftAttention;
    this.getMembers = getMembers;
    this.debounceMs = Math.max(0, Number(debounceMs) || 0);
    this.halfFrameRetries = Math.max(0, Math.floor(Number(halfFrameRetries) || 0));
    this.setTimer = setTimer;
    this.clearTimer = clearTimer;
    this.nowFn = nowFn;
    this._states = new Map();
  }

  _slot(paneId) {
    let st = this._states.get(paneId);
    if (!st) {
      st = {
        prevAttn: false,
        lastProcessedSeq: -1,
        inFlight: false,
        rerunNeeded: false,
        retryCount: 0,
        lastPendingFp: null,
        enterRetry: 0,
        lastVerifyAt: 0,
        timer: null,
        latestPane: null,
        latestMember: null,
      };
      this._states.set(paneId, st);
    }
    return st;
  }

  _hookExempt(member, pane) {
    return pane?.agent?.hook_seen === true && hasNativeHooks(member?.cli);
  }

  onPaneSnapshot(paneMap) {
    const members = Array.isArray(this.getMembers()) ? this.getMembers() : [];
    const seen = new Set();
    for (const member of members) {
      if (!member || member.pane_id == null) continue;
      const paneId = Number(member.pane_id);
      if (!Number.isInteger(paneId)) continue;
      const pane = paneMap && typeof paneMap.get === "function" ? paneMap.get(paneId) : null;
      const isAttn = Boolean(
        pane && !pane.exited && ["attention", "waiting-input"].includes(String(pane.task_state || "").toLowerCase()),
      );
      const st = this._slot(paneId);
      seen.add(paneId);
      if (st.prevAttn && !isAttn) {
        this._onFallingEdge(paneId, st, member, pane);
      } else if (isAttn && (!st.prevAttn || Number(pane.state_change_seq) > st.lastProcessedSeq)) {
        st.latestPane = pane;
        st.latestMember = member;
        if (!this._hookExempt(member, pane)) this._schedule(paneId, st);
      }
      st.prevAttn = isAttn;
    }
    for (const [paneId, st] of this._states) {
      if (seen.has(paneId)) continue;
      if (st.prevAttn) this._onFallingEdge(paneId, st, st.latestMember, null);
      st.prevAttn = false;
    }
  }

  _onFallingEdge(paneId, st, member, pane) {
    this._cancelTimer(st);
    st.retryCount = 0;
    st.lastPendingFp = null;
    st.enterRetry = 0;
    if (typeof this.onPaneLeftAttention !== "function") return;
    try {
      const out = this.onPaneLeftAttention({ pane_id: paneId, member, pane });
      if (out && typeof out.then === "function") out.catch((err) => stderrWrite(`onPaneLeftAttention failed: ${err?.message || err}`));
    } catch (err) {
      stderrWrite(`onPaneLeftAttention failed: ${err?.message || err}`);
    }
  }

  _cancelTimer(st) {
    if (st.timer) {
      try {
        this.clearTimer(st.timer);
      } catch {}
      st.timer = null;
    }
  }

  _schedule(paneId, st) {
    this._cancelTimer(st);
    st.timer = this.setTimer(() => {
      st.timer = null;
      this._runPane(paneId, st).catch((err) => stderrWrite(`runPane failed: ${err?.message || err}`));
    }, this.debounceMs);
    st.timer?.unref?.();
  }

  async _runPane(paneId, st) {
    if (st.inFlight) {
      st.rerunNeeded = true;
      return;
    }
    st.inFlight = true;
    try {
      do {
        st.rerunNeeded = false;
        await this._processOnce(paneId, st);
      } while (st.rerunNeeded);
    } finally {
      st.inFlight = false;
    }
  }

  _sleep(ms) {
    return new Promise((resolve) => {
      const t = this.setTimer(resolve, ms);
      t?.unref?.();
    });
  }

  async _readScreen(pane) {
    const out = await this.paneRead(pane.pane_id, pane.window_id, 90);
    if (typeof out === "string") return out;
    return String(out?.result?.text || "");
  }

  _buildReq(member, pane, parsed) {
    const kind = parsed?.kind || "command";
    return {
      pane_id: pane.pane_id,
      window_id: pane.window_id ?? member?.window_id ?? null,
      member_id: member?.id || null,
      member_role: member?.role || "worker",
      source: "screen",
      kind,
      tool_name: kind === "file-write" ? "Write" : "Bash",
      command: parsed?.command || "",
      target_path: parsed?.targetPath || "",
      worktree: member?.worktree || null,
      policy: member?.worktree ? "worktree" : "mailbox",
      is_pm: Boolean(member?.is_pm),
      truncated: parsed?.truncated === true,
      screen_kind: parsed?.kind || "unknown",
    };
  }

  async _processOnce(paneId, st) {
    const pane = st.latestPane;
    const member = st.latestMember;
    if (!pane || !member) return;
    const seq = Number(pane.state_change_seq) || 0;
    if (st.prevAttn && seq <= st.lastProcessedSeq) return; // sequence unchanged: no re-read/re-eval

    const started = this.nowFn();

    let text = await this._readScreen(pane);
    let parsed = parseAttentionScreen(text);
    let retries = 0;
    while ((!parsed || parsed.kind === "unknown") && retries < this.halfFrameRetries) {
      await this._sleep(HALF_FRAME_RETRY_DELAYS_MS[Math.min(retries, HALF_FRAME_RETRY_DELAYS_MS.length - 1)]);
      retries += 1;
      st.retryCount = retries;
      text = await this._readScreen(pane);
      parsed = parseAttentionScreen(text);
      const latest = st.latestPane;
      if (latest && Number(latest.state_change_seq) > seq) {
        // A newer frame superseded this read; the coalesced run will pick it up.
        return;
      }
    }
    if (!parsed || parsed.kind === "none") return;

    const req = this._buildReq(member, pane, parsed);
    const fp = fingerprintReq(req);
    const now = this.nowFn();

    let verdict;
    if (parsed.kind === "unknown") {
      verdict = {
        decision: "escalate",
        layer: "L2-fail-closed",
        rule: "screen_unknown_fail_closed",
        risk: "medium",
        summary_zh: "屏幕提示无法自动识别，待人工确认",
        reason: parsed.reason || "no-affirmative-option-highlighted",
        hard_deny: false,
      };
    } else {
      verdict = await this.evaluate({ pane, screenText: text, parsed, req });
    }

    if (!verdict || typeof verdict !== "object") return;

    if (verdict.decision === "allow") {
      // Anti-loop: same fingerprint still stuck right after a resend => escalate, never re-enter.
      if (st.lastPendingFp === fp && st.enterRetry >= 1 && now - st.lastVerifyAt < 5000) {
        const esc = {
          decision: "escalate",
          layer: "L2-auto-allow-unverified",
          rule: "auto_allow_unverified",
          risk: "medium",
          summary_zh: "自动放行按键未生效，请人工查看窗格",
          hard_deny: false,
        };
        st.lastProcessedSeq = seq;
        await this.onVerdict(esc, pane, { req, fp, seq, verified: false, latency_ms: this.nowFn() - started, member });
        return;
      }
      if (now - st.lastVerifyAt >= 5000) st.enterRetry = 0;

      let verified = false;
      let seqBefore = 0;
      try {
        seqBefore = Number(await this.readPaneSeq(pane.pane_id)) || 0;
        const sent = await this.sendKey(pane.pane_id, pane.window_id, "enter");
        if (sent?.ok !== false) {
          const check = await this.verifyLeftAttention(pane.pane_id, pane.window_id, seqBefore, 1200);
          verified = Boolean(check?.verified);
        }
      } catch (err) {
        stderrWrite(`allow send/verify failed: ${err?.message || err}`);
        verified = false;
      }

      if (!verified && st.enterRetry < 1) {
        st.enterRetry = 1;
        try {
          const seq2 = Number(await this.readPaneSeq(pane.pane_id)) || 0;
          const sent2 = await this.sendKey(pane.pane_id, pane.window_id, "enter");
          if (sent2?.ok !== false) {
            const check2 = await this.verifyLeftAttention(pane.pane_id, pane.window_id, seq2, 1200);
            verified = Boolean(check2?.verified);
          }
        } catch {}
      }

      if (!verified) {
        st.lastPendingFp = fp;
        st.lastVerifyAt = this.nowFn();
        st.lastProcessedSeq = seq;
        const esc = {
          decision: "escalate",
          layer: "L2-auto-allow-unverified",
          rule: "auto_allow_unverified",
          risk: "medium",
          summary_zh: "自动放行按键未生效，请人工查看窗格",
          hard_deny: false,
        };
        await this.onVerdict(esc, pane, { req, fp, seq, verified: false, latency_ms: this.nowFn() - started, member });
        return;
      }

      st.enterRetry = 0;
      st.lastPendingFp = null;
      st.lastProcessedSeq = seq;
      await this.onVerdict(verdict, pane, { req, fp, seq, verified, latency_ms: this.nowFn() - started, member });
      return;
    }

    st.lastProcessedSeq = seq;
    st.lastPendingFp = fp;
    await this.onVerdict(verdict, pane, { req, fp, seq, latency_ms: this.nowFn() - started, member });
  }

  stopAll() {
    for (const st of this._states.values()) this._cancelTimer(st);
    this._states.clear();
  }
}
