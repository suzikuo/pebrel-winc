// P26-2: native anomaly self-recovery engine (pure dependency injection).
//
// No imports from orch-daemon.mjs / db.mjs / orch-hub.mjs: clocks, timers,
// pane IO, DB lookups and notifications are all injected so the whole engine
// is unit-testable with fake timers and fake panes.
//
//   node --check v2/recovery-engine.mjs
import { createHash } from "node:crypto";
import fs from "node:fs";

// ---------------- defaults & policy validation ----------------

export const DEFAULT_RECOVERY_POLICY = Object.freeze({
  enabled: true,
  debounce_sec: 10,
  grace_after_ack_sec: 15,
  unknown_grace_sec: 30,
  tail_lines: 25,
  max_attempts_per_job: 3,
  backoff_sec: [15, 30, 60],
  resident_roles: Object.freeze(["pm"]),
  resident_auto_restart: true,
  resident_backoff_sec: Object.freeze([15, 30, 60]),
  resident_max_restarts: 3,
  transient_prompt: "continue",
  on_circuit_open: "notify",
  disabled_members: [],
  extra_rules: [],
});

const EXTRA_CATEGORIES = new Set(["unrecoverable", "output_truncated", "transient_error"]);
const CIRCUIT_MODES = new Set(["notify", "requeue"]);

function isPlainObject(v) {
  return v != null && typeof v === "object" && !Array.isArray(v);
}

function isIntIn(v, min, max) {
  const n = Number(v);
  return Number.isInteger(n) && n >= min && n <= max;
}

function policyError(message) {
  const err = new Error(message);
  err.code = "invalid_recovery_policy";
  return err;
}

function compileExtraRules(input) {
  if (input == null) return [];
  if (!Array.isArray(input)) throw policyError("extra_rules must be an array");
  if (input.length > 16) throw policyError("extra_rules supports at most 16 items");
  return input.map((raw, idx) => {
    if (!isPlainObject(raw)) throw policyError(`extra_rules[${idx}] must be an object`);
    const id = raw.id;
    if (typeof id !== "string" || !/^[A-Za-z][A-Za-z0-9_.-]{0,39}$/.test(id)) {
      throw policyError(`extra_rules[${idx}].id must match /^[A-Za-z][A-Za-z0-9_.-]{0,39}$/`);
    }
    if (!EXTRA_CATEGORIES.has(raw.category)) {
      throw policyError(`extra_rules[${idx}].category must be unrecoverable|output_truncated|transient_error`);
    }
    if (typeof raw.pattern !== "string" || raw.pattern.length === 0 || raw.pattern.length > 200) {
      throw policyError(`extra_rules[${idx}].pattern must be a string of 1..200 chars`);
    }
    try {
      new RegExp(raw.pattern, "i");
    } catch (err) {
      throw policyError(`extra_rules[${idx}].pattern is not a valid regex: ${err.message}`);
    }
    if (raw.prompt != null && (typeof raw.prompt !== "string" || raw.prompt.length > 1000)) {
      throw policyError(`extra_rules[${idx}].prompt must be a string <=1000 chars`);
    }
    if (raw.backoff_sec != null && !isIntIn(raw.backoff_sec, 1, 3600)) {
      throw policyError(`extra_rules[${idx}].backoff_sec must be an integer in [1,3600]`);
    }
    return {
      id,
      category: raw.category,
      pattern: raw.pattern,
      prompt: raw.prompt ?? null,
      backoff_sec: raw.backoff_sec ?? null,
    };
  });
}

function mergePolicy(input) {
  if (input != null && !isPlainObject(input)) throw policyError("recovery_policy must be an object");
  const src = input || {};
  const out = {
    enabled: DEFAULT_RECOVERY_POLICY.enabled,
    debounce_sec: DEFAULT_RECOVERY_POLICY.debounce_sec,
    grace_after_ack_sec: DEFAULT_RECOVERY_POLICY.grace_after_ack_sec,
    unknown_grace_sec: DEFAULT_RECOVERY_POLICY.unknown_grace_sec,
    tail_lines: DEFAULT_RECOVERY_POLICY.tail_lines,
    max_attempts_per_job: DEFAULT_RECOVERY_POLICY.max_attempts_per_job,
    backoff_sec: [...DEFAULT_RECOVERY_POLICY.backoff_sec],
    resident_roles: [...DEFAULT_RECOVERY_POLICY.resident_roles],
    resident_auto_restart: DEFAULT_RECOVERY_POLICY.resident_auto_restart,
    resident_backoff_sec: [...DEFAULT_RECOVERY_POLICY.resident_backoff_sec],
    resident_max_restarts: DEFAULT_RECOVERY_POLICY.resident_max_restarts,
    transient_prompt: DEFAULT_RECOVERY_POLICY.transient_prompt,
    on_circuit_open: DEFAULT_RECOVERY_POLICY.on_circuit_open,
    disabled_members: [],
    extra_rules: [],
  };
  for (const key of ["enabled", "resident_auto_restart"]) {
    if (!(key in src)) continue;
    if (typeof src[key] !== "boolean") throw policyError(`${key} must be a boolean`);
    out[key] = src[key];
  }
  for (const [key, min, max] of [
    ["debounce_sec", 5, 60],
    ["grace_after_ack_sec", 0, 600],
    ["unknown_grace_sec", 5, 3600],
    ["tail_lines", 15, 50],
    ["max_attempts_per_job", 1, 10],
    ["resident_max_restarts", 1, 10],
  ]) {
    if (key in src) {
      if (!isIntIn(src[key], min, max)) throw policyError(`${key} must be an integer in [${min},${max}]`);
      out[key] = Number(src[key]);
    }
  }
  for (const key of ["backoff_sec", "resident_backoff_sec"]) {
    if (!(key in src)) continue;
    const arr = src[key];
    if (!Array.isArray(arr) || arr.length < 1 || arr.length > 8) {
      throw policyError(`${key} must be an array of 1..8 integers`);
    }
    for (const v of arr) if (!isIntIn(v, 1, 3600)) throw policyError(`${key} items must be integers in [1,3600]`);
    out[key] = arr.map(Number);
  }
  if ("resident_roles" in src) {
    const roles = src.resident_roles;
    if (!Array.isArray(roles) || roles.length > 64 || roles.some((role) => typeof role !== "string" || !role.trim() || role.length > 64)) {
      throw policyError("resident_roles must be an array of up to 64 non-empty strings of at most 64 characters");
    }
    out.resident_roles = [...new Set(roles.map((role) => role.trim().toLowerCase()))];
  }
  if ("transient_prompt" in src) {
    if (typeof src.transient_prompt !== "string" || src.transient_prompt.length === 0 || src.transient_prompt.length > 200) {
      throw policyError("transient_prompt must be a string of 1..200 chars");
    }
    out.transient_prompt = src.transient_prompt;
  }
  if ("on_circuit_open" in src) {
    if (!CIRCUIT_MODES.has(src.on_circuit_open)) throw policyError("on_circuit_open must be notify|requeue");
    out.on_circuit_open = src.on_circuit_open;
  }
  if ("disabled_members" in src) {
    const arr = src.disabled_members;
    if (!Array.isArray(arr) || arr.length > 64) throw policyError("disabled_members must be an array of <=64 strings");
    for (const m of arr) {
      if (typeof m !== "string" || m.length === 0 || m.length > 64) throw policyError("disabled_members items must be non-empty strings");
    }
    out.disabled_members = [...arr];
  }
  if ("extra_rules" in src) out.extra_rules = compileExtraRules(src.extra_rules);
  return out;
}

// -> { ok: true, policy } | { ok: false, error }
export function validateRecoveryPolicy(input) {
  try {
    return { ok: true, policy: mergePolicy(input) };
  } catch (err) {
    return { ok: false, error: err?.message || String(err) };
  }
}

const RESIDENT_RESTART_WINDOW_MS = 10 * 60_000;

export function planResidentRestart(incident, policy, now) {
  const attempts = incident.attempts.filter((at) => at > now - RESIDENT_RESTART_WINDOW_MS);
  if (attempts.length >= policy.resident_max_restarts) {
    return { action: incident.circuit_open ? "wait" : "circuit_open", attempts, retry_at: attempts[0] + RESIDENT_RESTART_WINDOW_MS };
  }
  const backoff = policy.resident_backoff_sec;
  const delay = backoff[Math.min(attempts.length, backoff.length - 1)] * 1000;
  const retryAt = Math.max(incident.lost_at, attempts.at(-1) ?? 0) + delay;
  return now < retryAt ? { action: "wait" } : { action: "restart", attempts: [...attempts, now] };
}

// ---------------- tail normalization ----------------

const ANSI_CSI_RE = /\x1b\[[0-9;?]*[ -/]*[@-~]/g;
const ANSI_OSC_RE = /\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g;
const ANSI_OTHER_RE = /\x1b[@-_]/g;

// Same chrome rules as orch-hub.mjs:parseTerminalConversation (copied, not imported).
const CHROME_LINE_RE =
  /^(?:[─━═\-]{12,}|自动模式.*|默认模式.*|接受编辑.*|YOLO.*|按\s*\?\s*查看快捷键.*|MCP 服务器.*skill.*|credits.*used\s+\d+%.*|bal\s+\d+\s+credits.*|>\s*(?:输入消息.*|Type a message.*)?)$/i;

export function normalizePaneTail(rawText, maxLines = 25) {
  const raw = String(rawText ?? "")
    .replace(ANSI_OSC_RE, "")
    .replace(ANSI_CSI_RE, "")
    .replace(ANSI_OTHER_RE, "")
    .replace(/\r\n?/g, "\n");
  const lines = raw.split("\n").map((line) => line.replace(/\s+$/, ""));
  let end = lines.length;
  while (end > 0) {
    const line = lines[end - 1].trim();
    if (line === "" || CHROME_LINE_RE.test(line)) {
      end -= 1;
      continue;
    }
    break;
  }
  const kept = lines.slice(0, end);
  const limit = Math.max(1, Number(maxLines) || 25);
  return kept.slice(Math.max(0, kept.length - limit)).join("\n");
}

export function tailHashOf(cleanTail) {
  return createHash("sha256").update(String(cleanTail ?? ""), "utf8").digest("hex").slice(0, 16);
}

// Kept in sync with db.mjs:AUDIT_SECRET_MASKS (copied, not imported).
const SECRET_MASKS = [
  [/Bearer\s+[A-Za-z0-9._-]{20,}/g, "Bearer [REDACTED]"],
  [/\b(?:sk-[A-Za-z0-9]{20,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16})\b/g, "[REDACTED]"],
  [/-----BEGIN [A-Z ]+ PRIVATE KEY-----/g, "[REDACTED]"],
];

function maskSnippet(text) {
  let out = String(text ?? "");
  for (const [re, replacement] of SECRET_MASKS) out = out.replace(re, replacement);
  return out.slice(0, 600);
}

// ---------------- built-in rule table (P1~P3; P0/P4 handled contextually) ----------------

const OUTPUT_PROMPT =
  '[orch · 自动自愈 #{attempt}/{max}] 检测到上轮输出被截断（{rule_id}）。请不要重复已完成部分，直接从中断处继续，将剩余修改拆成更小步骤分批写文件；完成后调用 job_complete(job_id="{job_id}")。';
const FORGOT_PROMPT =
  '[orch · 自愈提醒 #{attempt}/{max}] 检测到你似乎已完成任务 {job_id} 但尚未交差，请核对后调用 job_complete(job_id="{job_id}")；若未完成请继续执行。';
const UNKNOWN_PROMPT =
  '[orch · 自动自愈 #{attempt}/{max}] 检测到任务 {job_id} 仍在进行但终端已空闲，请从当前进度继续；如已完工请调用 job_complete，如遇阻塞请 team_send pm。';
const COMPLETE_SEEN_RE = /job_complete/i;
const COMPLETE_STATE_RE = /"state"\s*:\s*"(?:done|review|failed)"/i;
const DONE_HINT_RE = /已完成|全部通过|报告已写入|all tests pass/i;

const BUILTIN_RULES = [
  {
    rule_id: "R1_BALANCE_QUOTA",
    category: "unrecoverable",
    cooldown_sec: 0,
    re: /insufficient[_ ]?(?:balance|funds|credits?|quota)|quota[_ ]?exceeded|out of (?:credits|quota|balance)|payment required|\b402\b|billing[_ ]?(?:limit|required|error)|余额不足|额度已用尽|欠费|配额不足/i,
  },
  {
    rule_id: "R1_AUTH_FORBIDDEN",
    category: "unrecoverable",
    cooldown_sec: 0,
    re: /(?:401|403)\b.*(?:unauthorized|forbidden|invalid[_ ]?api[_ ]?key|auth)|invalid[_ ]?api[_ ]?key|authentication failed|account (?:suspended|disabled|banned)|认证失败|API\s*Key\s*无效/i,
  },
  {
    rule_id: "R1_MODEL_INVALID",
    category: "unrecoverable",
    cooldown_sec: 0,
    re: /model[_ ]?not[_ ]?found|does not exist.*model|unsupported model/i,
  },
  {
    rule_id: "R2_OUTPUT_LIMIT",
    category: "output_truncated",
    cooldown_sec: 5,
    prompt: OUTPUT_PROMPT,
    re: /output token limit|response (?:is|was) incomplete|max[_ ]?tokens|maximum output (?:length|tokens)|truncated due to (?:length|token)|finish_reason["':\s]+length|输出(?:被)?截断|达到最大输出/i,
  },
  {
    rule_id: "R2_CONTEXT_LIMIT",
    category: "context_overflow",
    cooldown_sec: 5,
    re: /context[_ ]?(?:length|window)[_ ]?exceeded|prompt is too long|maximum context length|上下文(?:长度)?超限/i,
  },
  {
    rule_id: "R3_RATE_LIMIT",
    category: "transient_error",
    cooldown_sec: 0,
    re: /\b429\b|rate[_ ]?limit|too many requests|requests per minute|tokens per minute|限流|请求过于频繁/i,
  },
  {
    rule_id: "R3_NETWORK_UPSTREAM",
    category: "transient_error",
    cooldown_sec: 0,
    re: /\b50[234]\b|overloaded|service unavailable|bad gateway|gateway timeout|ECONNRESET|ETIMEDOUT|ECONNREFUSED|ENOTFOUND|EAI_AGAIN|socket hang up|fetch failed|stream (?:closed|aborted|reset)|connection (?:reset|closed|timed out)|服务繁忙|网络超时|连接重置/i,
  },
];

const CATEGORY_PRIORITY = { unrecoverable: 1, output_truncated: 2, context_overflow: 2, transient_error: 3 };

function compileRules(policy) {
  const groups = { unrecoverable: [], output_truncated: [], transient_error: [] };
  for (const rule of BUILTIN_RULES) {
    const bucket = groups[rule.category] || (groups[rule.category] = []);
    bucket.push({ ...rule, priority: CATEGORY_PRIORITY[rule.category] || 4 });
  }
  const extras = { unrecoverable: [], output_truncated: [], transient_error: [] };
  for (const raw of policy.extra_rules || []) {
    extras[raw.category].push({
      rule_id: raw.id,
      category: raw.category,
      priority: CATEGORY_PRIORITY[raw.category],
      cooldown_sec: raw.backoff_sec ?? (raw.category === "transient_error" ? 0 : 5),
      prompt: raw.prompt,
      backoff_sec: raw.backoff_sec,
      extra: true,
      re: new RegExp(raw.pattern, "i"),
    });
  }
  const ordered = [];
  for (const cat of ["unrecoverable", "output_truncated", "context_overflow", "transient_error"]) {
    ordered.push(...extras[cat] || [], ...groups[cat] || []);
  }
  return ordered;
}

// ---------------- helpers ----------------

function clampInt(v, min, max, fallback) {
  const n = Number(v);
  if (!Number.isFinite(n)) return fallback;
  return Math.min(max, Math.max(min, Math.round(n)));
}

function toMs(iso) {
  const t = Date.parse(String(iso ?? ""));
  return Number.isFinite(t) ? t : null;
}

function paneSeqOf(pane) {
  if (!pane) return null;
  const raw = pane.state_change_seq ?? pane.seq ?? pane.revision;
  const n = Number(raw);
  return Number.isFinite(n) ? n : null;
}

function paneIdOf(pane) {
  if (!pane) return null;
  const n = Number(pane.pane_id ?? pane.paneId ?? pane.id);
  return Number.isFinite(n) ? n : null;
}

function paneWindowOf(pane) {
  if (!pane) return null;
  const n = Number(pane.window_id ?? pane.windowId);
  return Number.isFinite(n) ? n : null;
}

function taskStateOf(pane) {
  return String(pane?.task_state ?? pane?.taskState ?? "").trim().toLowerCase();
}

function fillPrompt(template, vars) {
  return String(template ?? "")
    .replaceAll("{attempt}", String(vars.attempt))
    .replaceAll("{max}", String(vars.max))
    .replaceAll("{job_id}", String(vars.job_id))
    .replaceAll("{rule_id}", String(vars.rule_id));
}

function asBool(v) {
  return v === true || v === 1 || v === "1" || v === "true";
}

// ---------------- engine ----------------

export class RecoveryEngine {
  constructor({
    policy,
    readPane,
    sendToPane,
    getJob,
    getMember,
    hasPendingAsk,
    hasPendingApproval,
    onEvent,
    onStateChange,
    onCircuitOpen,
    isReportUpdated,
    waitForSeq,
    now = () => Date.now(),
    setTimer = (fn, ms) => setTimeout(fn, ms),
    clearTimer = (h) => clearTimeout(h),
    random = Math.random,
  } = {}) {
    const checked = validateRecoveryPolicy(policy || {});
    if (!checked.ok) {
      const err = policyError(`invalid_recovery_policy: ${checked.error}`);
      throw err;
    }
    this.policy = checked.policy;
    this._rules = compileRules(this.policy);
    this._readPane = typeof readPane === "function" ? readPane : async () => "";
    this._sendToPane = typeof sendToPane === "function" ? sendToPane : async () => {};
    this._getJob = typeof getJob === "function" ? getJob : () => null;
    this._getMember = typeof getMember === "function" ? getMember : () => null;
    this._hasPendingAsk = typeof hasPendingAsk === "function" ? hasPendingAsk : () => false;
    this._hasPendingApproval = typeof hasPendingApproval === "function" ? hasPendingApproval : () => false;
    this._onEvent = typeof onEvent === "function" ? onEvent : null;
    this._onStateChange = typeof onStateChange === "function" ? onStateChange : null;
    this._onCircuitOpen = typeof onCircuitOpen === "function" ? onCircuitOpen : null;
    this._isReportUpdated = typeof isReportUpdated === "function" ? isReportUpdated : null;
    this._waitForSeq = typeof waitForSeq === "function" ? waitForSeq : null;
    this._now = typeof now === "function" ? now : () => Date.now();
    this._setTimerFn = typeof setTimer === "function" ? setTimer : (fn, ms) => setTimeout(fn, ms);
    this._clearTimerFn = typeof clearTimer === "function" ? clearTimer : (h) => clearTimeout(h);
    this._random = typeof random === "function" ? random : Math.random;
    this._slots = new Map();
    this._stopped = false;
  }

  // ---- public entries -------------------------------------------------

  onPaneSnapshot(paneMap) {
    this._ingest(paneMap);
  }

  tick(paneById) {
    this._ingest(paneById);
  }

  configure(newPolicy) {
    const merged = { ...this.policy, ...(newPolicy || {}) };
    const checked = validateRecoveryPolicy(merged);
    if (!checked.ok) throw policyError(`invalid_recovery_policy: ${checked.error}`);
    this.policy = checked.policy;
    this._rules = compileRules(this.policy);
    if (!this.policy.enabled) {
      for (const slot of this._slots.values()) {
        if (slot.state === "cooldown" || slot.timer != null || slot.followupTimer != null) {
          this._cancel(slot, "global_disabled", { silent: true });
        }
      }
    } else {
      const now = this._now();
      for (const slot of this._slots.values()) {
        if (slot.state === "suspect") {
          this._clearTimer(slot);
          this._evaluate(slot, now);
        }
      }
    }
    return this.policy;
  }

  reset({ jobId = null, memberId = null, all = false, resumeNow = false } = {}) {
    const wantJob = jobId != null ? String(jobId) : null;
    const wantMember = memberId != null ? String(memberId) : null;
    if (!all && !wantJob && !wantMember) return 0;
    let count = 0;
    for (const slot of [...this._slots.values()]) {
      const match = all || (wantJob && slot.jobId === wantJob) || (wantMember && slot.memberId === wantMember);
      if (!match) continue;
      const hadState = this._softReset(slot, "manual_reset", { emit: true, action: "reset" });
      slot.resetAt = this._now();
      if (hadState) count += 1;
      if (resumeNow) {
        slot.skipDebounceOnce = true;
        this._setTimer(slot, 0, () => this._evaluate(slot, this._now()));
      }
    }
    return count;
  }

  stop() {
    this._stopped = true;
    for (const slot of this._slots.values()) {
      this._clearTimer(slot);
      this._clearTimer(slot, true);
    }
  }

  get summary() {
    const circuits = [];
    const cooldowns = [];
    for (const slot of this._slots.values()) {
      if (slot.state === "circuit_open") {
        circuits.push({
          job_id: slot.jobId,
          member_id: slot.memberId,
          category: slot.lastCategory || "",
          rule_id: slot.lastRuleId || "",
          tripped_reason: slot.trippedReason || "",
          tripped_at: slot.trippedAt ? new Date(slot.trippedAt).toISOString() : null,
          attempts: slot.attempts,
        });
      } else if (slot.state === "cooldown") {
        cooldowns.push({
          job_id: slot.jobId,
          member_id: slot.memberId,
          until: slot.cooldownUntil ? new Date(slot.cooldownUntil).toISOString() : null,
          rule_id: slot.pending?.rule?.rule_id || slot.lastRuleId || "",
          attempt: Math.min(slot.attempts + 1, this.policy.max_attempts_per_job),
        });
      }
    }
    return { enabled: this.policy.enabled, circuits, cooldowns };
  }

  // ---- ingestion ------------------------------------------------------

  _ingest(paneMap) {
    if (this._stopped || !this.policy.enabled) return;
    const panes = this._collectPanes(paneMap);
    const now = this._now();
    const touched = new Set();
    for (const pane of panes) {
      const resolved = this._resolvePane(pane);
      if (!resolved) continue;
      const key = `${resolved.jobId}\u0000${resolved.memberId}`;
      let slot = this._slots.get(key);
      if (!slot) {
        slot = this._newSlot(key, resolved.jobId, resolved.memberId);
        this._slots.set(key, slot);
      }
      slot.lastPane = pane;
      const pid = paneIdOf(pane);
      if (pid != null) slot.paneId = pid;
      const wid = paneWindowOf(pane);
      if (wid != null) slot.windowId = wid;
      touched.add(key);
      this._evaluate(slot, now);
    }
    for (const [key, slot] of [...this._slots]) {
      if (touched.has(key)) continue;
      if (slot.state === "normal" && slot.timer == null && slot.followupTimer == null && slot.attempts === 0) continue;
      const job = this._getJob(slot.jobId);
      if (!job || String(job.state) !== "running") this._dropTerminal(slot);
    }
  }

  _collectPanes(paneMap) {
    if (!paneMap) return [];
    if (Array.isArray(paneMap)) return paneMap.filter((p) => p && typeof p === "object");
    if (paneMap instanceof Map) return [...paneMap.values()].filter((p) => p && typeof p === "object");
    if (typeof paneMap === "object") {
      if (Array.isArray(paneMap.panes)) return paneMap.panes.filter((p) => p && typeof p === "object");
      return Object.values(paneMap).filter((p) => p && typeof p === "object");
    }
    return [];
  }

  _resolvePane(pane) {
    const memberName = typeof pane.member === "string" ? pane.member : null;
    let memberId = pane.member_id ?? pane.memberId ?? memberName ?? pane.agent?.member_id ?? null;
    let jobId = pane.job_id ?? pane.jobId ?? null;
    if (memberId != null) memberId = String(memberId);
    if (jobId != null) jobId = String(jobId);
    if (!jobId && memberId) {
      const member = this._getMember(memberId);
      if (member?.current_job_id != null) jobId = String(member.current_job_id);
    }
    if (!jobId) {
      const pid = paneIdOf(pane);
      if (pid != null) {
        for (const slot of this._slots.values()) {
          if (slot.paneId === pid && (!memberId || slot.memberId === memberId)) {
            jobId = slot.jobId;
            memberId = memberId || slot.memberId;
            break;
          }
        }
      }
    }
    if (!memberId || !jobId) return null;
    return { jobId, memberId };
  }

  _newSlot(key, jobId, memberId) {
    return {
      key,
      jobId,
      memberId,
      state: "normal",
      attempts: 0,
      consecutiveSameTail: 0,
      lastAnalysisHash: "",
      lastAnalyzeAt: null,
      lastInjectedTailHash: "",
      injectedSeq: null,
      firstIdleAt: null,
      edgeSeq: null,
      timer: null,
      followupTimer: null,
      cooldownUntil: 0,
      pending: null,
      lastCategory: "",
      lastRuleId: "",
      trippedAt: null,
      trippedReason: "",
      resetAt: null,
      lastIgnoreKey: "",
      busy: false,
      epoch: 0,
      lastPane: null,
      paneId: null,
      windowId: null,
      samples: [],
      forgotNotified: false,
      contextCompactUsed: false,
      jobCompleteSeenAt: null,
      skipDebounceOnce: false,
    };
  }

  // ---- evaluation (sync, called by snapshots / ticks / timers) --------

  _evaluate(slot, now) {
    if (this._stopped || slot.busy) return;
    if (!this.policy.enabled) return;

    const job = this._getJob(slot.jobId);
    if (!job || String(job.state) !== "running") {
      this._dropTerminal(slot);
      return;
    }
    if (!this._enabledFor(slot.memberId)) {
      if (slot.state !== "normal" || slot.timer != null || slot.followupTimer != null) {
        this._cancel(slot, "member_disabled", { silent: true });
      }
      return;
    }
    if (this._isProtected(slot.memberId)) {
      if (slot.state !== "normal" || slot.timer != null || slot.followupTimer != null) {
        this._cancel(slot, "protected_member", { silent: true });
      }
      return;
    }

    const pane = slot.lastPane;
    if (!pane) return;
    const ts = taskStateOf(pane);
    const seq = paneSeqOf(pane);
    const alive = !pane.exited && pane.agent != null;
    const idle = ts === "finished" || ts === "idle";
    const attention = ts === "attention" || ts === "waiting-input";

    if (attention) {
      this._cancel(slot, "attention_state", { ignoreEvent: true, rule_id: "GUARD_ATTENTION" });
      return;
    }
    if (!alive || !idle) {
      this._cancel(slot, ts === "running" || ts === "working" ? "pane_recovered" : "pane_unusable", {
        ignoreEvent: slot.state === "cooldown",
      });
      return;
    }

    let pendingApproval = false;
    try {
      pendingApproval = !!this._hasPendingApproval(slot.paneId, slot.memberId);
    } catch {}
    if (pendingApproval) {
      this._cancel(slot, "pending_approval", { ignoreEvent: slot.state === "cooldown", rule_id: "GUARD_PENDING_APPROVAL" });
      return;
    }

    const ackAt = this._ackTime(job);
    if (ackAt != null && now - ackAt < this.policy.grace_after_ack_sec * 1000) return;

    let pendingAsk = false;
    try {
      pendingAsk = !!this._hasPendingAsk(slot.memberId, 5 * 60 * 1000);
    } catch {}
    if (pendingAsk) {
      this._clearTimer(slot);
      this._clearTimer(slot, true);
      slot.cooldownUntil = 0;
      slot.pending = null;
      slot.state = "normal";
      slot.firstIdleAt = null;
      this._emitIgnoreOnce(slot, "R0_ASK_WAITING", "normal_handoff", "pending_ask");
      return;
    }
    slot.lastIgnoreKey = "";

    if (slot.state === "circuit_open") return;

    if (slot.state === "cooldown") {
      if (seq != null && slot.edgeSeq != null && seq > slot.edgeSeq) {
        this._cancel(slot, "canceled_self_recovered", { ignoreEvent: true, rule_id: slot.lastRuleId });
        return;
      }
      if (now >= slot.cooldownUntil) this._finishCooldown(slot);
      return;
    }

    if (slot.state === "analyzing") return;

    if (slot.state === "suspect" && seq != null && slot.edgeSeq != null && seq > slot.edgeSeq) {
      this._clearTimer(slot);
      slot.state = "normal";
      slot.firstIdleAt = null;
      slot.edgeSeq = seq;
      this._emitState(slot);
    }

    if (slot.state === "normal") {
      slot.state = "suspect";
      slot.firstIdleAt = now;
      slot.edgeSeq = seq;
      slot.lastIgnoreKey = "";
      this._emitState(slot);
    }

    if (slot.state !== "suspect") return;

    if (slot.firstIdleAt == null) slot.firstIdleAt = now;
    const elapsed = now - slot.firstIdleAt;
    if (elapsed < this.policy.debounce_sec * 1000 && !slot.skipDebounceOnce) {
      this._scheduleDebounce(slot, now);
      return;
    }
    if (!slot.skipDebounceOnce && slot.lastAnalyzeAt != null && now - slot.lastAnalyzeAt < 5000) {
      this._scheduleRecheck(slot);
      return;
    }
    slot.skipDebounceOnce = false;
    this._analyze(slot, now);
  }

  _scheduleDebounce(slot, now) {
    if (slot.timer != null) return;
    const remaining = Math.max(0, slot.firstIdleAt + this.policy.debounce_sec * 1000 - now);
    this._setTimer(slot, remaining, () => this._evaluate(slot, this._now()));
  }

  _scheduleRecheck(slot) {
    if (slot.state !== "suspect" || slot.timer != null) return;
    this._setTimer(slot, 5000, () => this._evaluate(slot, this._now()));
  }

  // ---- analysis -------------------------------------------------------

  async _analyze(slot, now) {
    if (slot.busy || slot.state === "circuit_open" || this._stopped) return;
    slot.busy = true;
    const epoch = slot.epoch;
    let settled = false;
    slot.lastAnalyzeAt = now;
    slot.state = "analyzing";
    this._emitState(slot);
    try {
      const pane = slot.lastPane;
      const job = this._getJob(slot.jobId);
      if (!job || String(job.state) !== "running" || !pane || !this._enabledFor(slot.memberId) || this._isProtected(slot.memberId)) {
        if (epoch === slot.epoch) this._cancel(slot, "precheck_failed", { silent: true });
        settled = true;
        return;
      }
      const tailLines = clampInt(this.policy.tail_lines, 15, 50, 25);
      let raw = "";
      try {
        raw = await this._readPane(slot.paneId, slot.windowId, tailLines);
      } catch {}
      if (epoch !== slot.epoch || this._stopped) {
        settled = true;
        return;
      }
      const clean = normalizePaneTail(raw, 25);
      const hash = tailHashOf(clean);

      if (hash === slot.lastAnalysisHash) slot.consecutiveSameTail += 1;
      else {
        slot.consecutiveSameTail = 1;
        slot.lastAnalysisHash = hash;
      }
      slot.samples.push({ at: now, hash });
      if (slot.samples.length > 12) slot.samples.splice(0, slot.samples.length - 12);

      // P0: fresh job_complete success JSON in the tail -> wait for DB sync.
      const completeSeen = COMPLETE_SEEN_RE.test(clean) && COMPLETE_STATE_RE.test(clean);
      if (completeSeen) {
        if (slot.jobCompleteSeenAt == null) slot.jobCompleteSeenAt = now;
        if (now - slot.jobCompleteSeenAt < 20000) {
          this._emitIgnoreOnce(slot, "R0_JOB_COMPLETE_SEEN", "normal_handoff", "job_complete_seen");
          settled = true;
          slot.state = "suspect";
          this._scheduleRecheck(slot);
          return;
        }
      } else {
        slot.jobCompleteSeenAt = null;
      }

      // Short-circuit guardrail: injected before and the tail is stuck.
      if (slot.attempts > 0 && slot.consecutiveSameTail >= 2) {
        this._trip(slot, {
          category: slot.lastCategory || "system",
          rule_id: slot.lastRuleId || "SHORT_CIRCUIT_SAME_TAIL",
          reason: "consecutive_same_tail",
          detail: `same tail hash observed ${slot.consecutiveSameTail}x after injection`,
          hash,
          snippet: clean,
        });
        settled = true;
        return;
      }

      const rule = this._matchBuiltin(clean);
      if (!rule) {
        const idleMs = now - (slot.firstIdleAt ?? now);
        if (idleMs >= this.policy.unknown_grace_sec * 1000) {
          if (DONE_HINT_RE.test(clean) || this._reportFresh(job)) {
            this._handleForgot(slot, job, hash, clean, now);
            settled = true;
            return;
          }
          if (this._hasDoubleSample(slot, hash, now)) {
            this._handleUnknown(slot, job, hash, clean, now);
            settled = true;
            return;
          }
        }
        slot.lastCategory = "";
        slot.lastRuleId = "";
        slot.state = "suspect";
        this._scheduleRecheck(slot);
        settled = true;
        return;
      }
      this._applyRule(slot, job, rule, hash, clean, now);
      settled = true;
    } finally {
      slot.busy = false;
      if (slot.state === "analyzing") {
        slot.state = "suspect";
        this._emitState(slot);
        if (!settled) this._scheduleRecheck(slot);
      }
    }
  }

  _matchBuiltin(cleanTail) {
    for (const rule of this._rules) {
      if (rule.re.test(cleanTail)) return rule;
    }
    return null;
  }

  _hasDoubleSample(slot, hash, now) {
    for (const sample of slot.samples) {
      if (sample.hash === hash && now - sample.at >= 5000) return true;
    }
    return false;
  }

  // ---- rule actions ---------------------------------------------------

  _applyRule(slot, job, rule, hash, clean, now) {
    slot.lastCategory = rule.category;
    slot.lastRuleId = rule.rule_id;

    if (rule.priority === 1 || rule.category === "unrecoverable") {
      this._trip(slot, {
        category: rule.category,
        rule_id: rule.rule_id,
        reason: this._reasonFor(rule, clean),
        detail: "unrecoverable_error",
        hash,
        snippet: clean,
      });
      return;
    }

    if (rule.rule_id === "R2_CONTEXT_LIMIT") {
      if (slot.contextCompactUsed) {
        this._trip(slot, {
          category: rule.category,
          rule_id: rule.rule_id,
          reason: "context_limit_repeat",
          detail: "context overflow recurred after /compact",
          hash,
          snippet: clean,
        });
        return;
      }
      if (!this._belowAttempts(slot, rule, hash, clean)) return;
      slot.contextCompactUsed = true;
      this._scheduleCooldown(slot, 5000, {
        type: "compact",
        rule,
        hash,
        snippet: clean,
        backoffSec: 5,
      });
      return;
    }

    if (rule.category === "output_truncated" || rule.category === "context_overflow") {
      if (!this._belowAttempts(slot, rule, hash, clean)) return;
      const delaySec = Number(rule.cooldown_sec) || 5;
      const text = fillPrompt(rule.prompt || OUTPUT_PROMPT, {
        attempt: slot.attempts + 1,
        max: this.policy.max_attempts_per_job,
        job_id: slot.jobId,
        rule_id: rule.rule_id,
      });
      this._scheduleCooldown(slot, delaySec * 1000, {
        type: "inject",
        rule,
        hash,
        snippet: clean,
        text,
        backoffSec: delaySec,
      });
      return;
    }

    if (rule.category === "transient_error") {
      if (!this._belowAttempts(slot, rule, hash, clean)) return;
      const tiers = this.policy.backoff_sec;
      const base = Number(rule.backoff_sec) || tiers[Math.min(slot.attempts, tiers.length - 1)] || 15;
      const jittered = Math.round(base * 1000 * (0.9 + this._random() * 0.2));
      const text = rule.prompt
        ? fillPrompt(rule.prompt, {
            attempt: slot.attempts + 1,
            max: this.policy.max_attempts_per_job,
            job_id: slot.jobId,
            rule_id: rule.rule_id,
          })
        : this.policy.transient_prompt;
      this._scheduleCooldown(slot, jittered, {
        type: "inject",
        rule,
        hash,
        snippet: clean,
        text,
        backoffSec: base,
      });
      return;
    }
  }

  _handleForgot(slot, job, hash, clean, now) {
    slot.lastCategory = "unknown_early_stop";
    slot.lastRuleId = "R4_FORGOT_COMPLETE";
    if (slot.forgotNotified) {
      this._trip(slot, {
        category: "unknown_early_stop",
        rule_id: "R4_FORGOT_COMPLETE",
        reason: "forgot_complete_repeat",
        detail: "job appears complete but still not handed off after one reminder",
        hash,
        snippet: clean,
      });
      return;
    }
    if (!this._belowAttempts(slot, { rule_id: "R4_FORGOT_COMPLETE" }, hash, clean)) return;
    slot.forgotNotified = true;
    const text = fillPrompt(FORGOT_PROMPT, {
      attempt: slot.attempts + 1,
      max: this.policy.max_attempts_per_job,
      job_id: slot.jobId,
      rule_id: "R4_FORGOT_COMPLETE",
    });
    this._scheduleCooldown(slot, 5000, {
      type: "inject",
      rule: { rule_id: "R4_FORGOT_COMPLETE", category: "unknown_early_stop" },
      hash,
      snippet: clean,
      text,
      backoffSec: 5,
    });
  }

  _handleUnknown(slot, job, hash, clean, now) {
    slot.lastCategory = "unknown_early_stop";
    slot.lastRuleId = "R4_UNKNOWN_STALL";
    if (!this._belowAttempts(slot, { rule_id: "R4_UNKNOWN_STALL" }, hash, clean)) return;
    const text = fillPrompt(UNKNOWN_PROMPT, {
      attempt: slot.attempts + 1,
      max: this.policy.max_attempts_per_job,
      job_id: slot.jobId,
      rule_id: "R4_UNKNOWN_STALL",
    });
    this._scheduleCooldown(slot, 10000, {
      type: "inject",
      rule: { rule_id: "R4_UNKNOWN_STALL", category: "unknown_early_stop" },
      hash,
      snippet: clean,
      text,
      backoffSec: 10,
    });
  }

  _belowAttempts(slot, rule, hash, clean) {
    if (slot.attempts >= this.policy.max_attempts_per_job) {
      this._trip(slot, {
        category: slot.lastCategory || rule.category || "system",
        rule_id: rule.rule_id,
        reason: "max_attempts_reached",
        detail: `attempts ${slot.attempts}/${this.policy.max_attempts_per_job}`,
        hash,
        snippet: clean,
      });
      return false;
    }
    return true;
  }

  _scheduleCooldown(slot, delayMs, pending) {
    const now = this._now();
    slot.state = "cooldown";
    slot.cooldownUntil = now + delayMs;
    slot.pending = pending;
    const previewAttempt = Math.min(slot.attempts + 1, this.policy.max_attempts_per_job);
    this._emitEvent(slot, {
      category: pending.rule.category || slot.lastCategory,
      rule_id: pending.rule.rule_id,
      action: "scheduled",
      attempt: previewAttempt,
      backoff_sec: pending.backoffSec ?? Math.round(delayMs / 1000),
      tail_hash: pending.hash,
      tail_snippet: maskSnippet(pending.snippet),
      detail: pending.type,
    });
    this._emitState(slot);
    this._clearTimer(slot);
    this._setTimer(slot, delayMs, () => this._finishCooldown(slot));
  }

  _finishCooldown(slot) {
    if (this._stopped || slot.state !== "cooldown") return;
    const now = this._now();
    slot.cooldownUntil = 0;
    const pane = slot.lastPane;
    const job = this._getJob(slot.jobId);
    let pendingApproval = false;
    try {
      pendingApproval = !!this._hasPendingApproval(slot.paneId, slot.memberId);
    } catch {}
    const ts = taskStateOf(pane);
    const idle = ts === "finished" || ts === "idle";
    const usable =
      job &&
      String(job.state) === "running" &&
      pane &&
      !pane.exited &&
      pane.agent != null &&
      idle &&
      !pendingApproval &&
      !(ts === "attention" || ts === "waiting-input") &&
      this._enabledFor(slot.memberId) &&
      !this._isProtected(slot.memberId);

    const pending = slot.pending;
    slot.pending = null;
    slot.state = "normal";
    if (!usable) {
      slot.firstIdleAt = null;
      this._emitEvent(slot, {
        category: pending?.rule?.category || slot.lastCategory || "system",
        rule_id: pending?.rule?.rule_id || slot.lastRuleId || "",
        action: "ignore",
        attempt: slot.attempts,
        backoff_sec: 0,
        tail_hash: pending?.hash || slot.lastAnalysisHash,
        tail_snippet: maskSnippet(pending?.snippet || ""),
        detail: "canceled_self_recovered",
      });
      this._emitState(slot);
      return;
    }
    slot.edgeSeq = paneSeqOf(pane);
    if (!pending) return;
    if (pending.type === "compact") this._injectCompact(slot, pending);
    else this._inject(slot, pending);
  }

  async _inject(slot, pending) {
    if (this._stopped) return;
    if (slot.attempts >= this.policy.max_attempts_per_job) {
      this._trip(slot, {
        category: pending.rule.category || slot.lastCategory,
        rule_id: pending.rule.rule_id,
        reason: "max_attempts_reached",
        detail: `attempts ${slot.attempts}/${this.policy.max_attempts_per_job}`,
        hash: pending.hash,
        snippet: pending.snippet,
      });
      return;
    }
    slot.attempts += 1;
    slot.lastInjectedTailHash = slot.lastAnalysisHash;
    slot.injectedSeq = paneSeqOf(slot.lastPane);
    slot.state = "normal";
    slot.firstIdleAt = null;
    let sendError = null;
    try {
      await this._sendToPane(slot.paneId, slot.windowId, pending.text);
    } catch (err) {
      sendError = err;
    }
    this._emitEvent(slot, {
      category: pending.rule.category || slot.lastCategory,
      rule_id: pending.rule.rule_id,
      action: "injected",
      attempt: slot.attempts,
      backoff_sec: 0,
      tail_hash: pending.hash,
      tail_snippet: maskSnippet(pending.snippet),
      detail: sendError ? `send_failed: ${sendError?.message || String(sendError)}` : "ok",
    });
    this._emitState(slot);
  }

  async _injectCompact(slot, pending) {
    if (this._stopped) return;
    if (slot.attempts >= this.policy.max_attempts_per_job) {
      this._trip(slot, {
        category: "context_overflow",
        rule_id: "R2_CONTEXT_LIMIT",
        reason: "max_attempts_reached",
        detail: `attempts ${slot.attempts}/${this.policy.max_attempts_per_job}`,
        hash: pending.hash,
        snippet: pending.snippet,
      });
      return;
    }
    slot.attempts += 1;
    slot.lastInjectedTailHash = slot.lastAnalysisHash;
    slot.injectedSeq = paneSeqOf(slot.lastPane);
    slot.state = "normal";
    slot.firstIdleAt = null;
    try {
      await this._sendToPane(slot.paneId, slot.windowId, "/compact");
    } catch (err) {
      this._emitEvent(slot, {
        category: "context_overflow",
        rule_id: "R2_CONTEXT_LIMIT",
        action: "ignore",
        attempt: slot.attempts,
        backoff_sec: 0,
        tail_hash: pending.hash,
        tail_snippet: maskSnippet(pending.snippet),
        detail: `send_failed: ${err?.message || String(err)}`,
      });
      return;
    }
    this._emitEvent(slot, {
      category: "context_overflow",
      rule_id: "R2_CONTEXT_LIMIT",
      action: "injected",
      attempt: slot.attempts,
      backoff_sec: 0,
      tail_hash: pending.hash,
      tail_snippet: maskSnippet(pending.snippet),
      detail: "compact_sent",
    });
    this._emitState(slot);

    const resume = async () => {
      if (this._stopped) return;
      const job = this._getJob(slot.jobId);
      const pane = slot.lastPane;
      const ts = taskStateOf(pane);
      const idle = ts === "finished" || ts === "idle";
      if (!job || String(job.state) !== "running" || !pane || pane.exited || pane.agent == null || !idle) return;
      try {
        await this._sendToPane(slot.paneId, slot.windowId, `继续任务 ${slot.jobId}，完成后调用 job_complete`);
        this._emitEvent(slot, {
          category: "context_overflow",
          rule_id: "R2_CONTEXT_LIMIT",
          action: "injected",
          attempt: slot.attempts,
          backoff_sec: 0,
          tail_hash: pending.hash,
          tail_snippet: maskSnippet(pending.snippet),
          detail: "resume_sent",
        });
      } catch {}
    };

    if (this._waitForSeq) {
      let advanced = false;
      try {
        advanced = await this._waitForSeq(slot.paneId, slot.windowId, slot.injectedSeq, 5000);
      } catch {}
      if (!advanced) this._setTimer(slot, 5000, resume, { followup: true });
      else await resume();
    } else {
      this._setTimer(slot, 5000, resume, { followup: true });
    }
  }

  // ---- circuit / reset / cancel --------------------------------------

  _trip(slot, { category, rule_id, reason, detail, hash, snippet }) {
    const now = this._now();
    this._clearTimer(slot);
    this._clearTimer(slot, true);
    slot.pending = null;
    slot.cooldownUntil = 0;
    slot.state = "circuit_open";
    slot.trippedAt = now;
    slot.trippedReason = reason;
    slot.lastCategory = category;
    slot.lastRuleId = rule_id;
    const masked = maskSnippet(snippet);
    this._emitEvent(slot, {
      category,
      rule_id,
      action: "circuit_open",
      attempt: slot.attempts,
      backoff_sec: 0,
      tail_hash: hash || slot.lastAnalysisHash,
      tail_snippet: masked,
      detail: detail || reason,
    });
    this._emitState(slot);
    if (this._onCircuitOpen) {
      const info = {
        job_id: slot.jobId,
        member_id: slot.memberId,
        pane_id: slot.paneId,
        category,
        rule_id,
        tripped_reason: reason,
        tail_snippet: masked,
        mode: this.policy.on_circuit_open,
        attempt: slot.attempts,
        max_attempts: this.policy.max_attempts_per_job,
      };
      try {
        const r = this._onCircuitOpen(info);
        if (r && typeof r.catch === "function") r.catch(() => {});
      } catch {}
    }
  }

  _cancel(slot, reason, { silent = false, ignoreEvent = false, rule_id = null } = {}) {
    // Only an explicit reset (or job termination) may clear a tripped circuit.
    if (slot.state === "circuit_open") return;
    const hadPending = slot.state === "cooldown";
    const hadActivity = hadPending || slot.state !== "normal" || slot.timer != null || slot.followupTimer != null;
    if (!hadActivity && !ignoreEvent) return;
    this._clearTimer(slot);
    this._clearTimer(slot, true);
    slot.cooldownUntil = 0;
    slot.pending = null;
    slot.state = "normal";
    slot.firstIdleAt = null;
    if (ignoreEvent && hadPending) {
      this._emitEvent(slot, {
        category: slot.lastCategory || "system",
        rule_id: rule_id || slot.lastRuleId || "",
        action: "ignore",
        attempt: slot.attempts,
        backoff_sec: 0,
        tail_hash: slot.lastAnalysisHash,
        tail_snippet: "",
        detail: reason,
      });
    }
    if (!silent && hadActivity) this._emitState(slot);
  }

  _softReset(slot, reason, { emit = true, action = "reset" } = {}) {
    const hadState = slot.state !== "normal" || slot.attempts > 0 || slot.trippedAt != null || slot.timer != null || slot.followupTimer != null;    this._clearTimer(slot);
    this._clearTimer(slot, true);
    slot.epoch += 1;
    slot.state = "normal";
    slot.attempts = 0;
    slot.consecutiveSameTail = 0;
    slot.lastAnalysisHash = "";
    slot.lastAnalyzeAt = null;
    slot.lastInjectedTailHash = "";
    slot.injectedSeq = null;
    slot.firstIdleAt = null;
    slot.edgeSeq = null;
    slot.cooldownUntil = 0;
    slot.pending = null;
    slot.lastCategory = "";
    slot.lastRuleId = "";
    slot.trippedAt = null;
    slot.trippedReason = "";
    slot.resetAt = this._now();
    slot.forgotNotified = false;
    slot.contextCompactUsed = false;
    slot.jobCompleteSeenAt = null;
    slot.samples = [];
    slot.lastIgnoreKey = "";
    slot.skipDebounceOnce = false;
    if (emit && hadState) {
      this._emitEvent(slot, {
        category: "system",
        rule_id: reason === "manual_reset" ? "MANUAL_RESET" : "AUTO_RESET",
        action,
        attempt: 0,
        backoff_sec: 0,
        tail_hash: "",
        tail_snippet: "",
        detail: reason,
      });
      this._emitState(slot);
    }
    return hadState;
  }

  _dropTerminal(slot) {
    const hadState = slot.state !== "normal" || slot.attempts > 0 || slot.trippedAt != null;
    this._clearTimer(slot);
    this._clearTimer(slot, true);
    slot.epoch += 1;
    slot.state = "normal";
    slot.attempts = 0;
    slot.consecutiveSameTail = 0;
    slot.lastAnalysisHash = "";
    slot.lastAnalyzeAt = null;
    slot.lastInjectedTailHash = "";
    slot.injectedSeq = null;
    slot.firstIdleAt = null;
    slot.cooldownUntil = 0;
    slot.pending = null;
    slot.trippedAt = null;
    slot.trippedReason = "";
    slot.forgotNotified = false;
    slot.contextCompactUsed = false;
    slot.jobCompleteSeenAt = null;
    slot.samples = [];
    if (hadState) {
      this._emitEvent(slot, {
        category: "system",
        rule_id: "AUTO_RESET",
        action: "reset",
        attempt: 0,
        backoff_sec: 0,
        tail_hash: "",
        tail_snippet: "",
        detail: "auto_job_terminal",
      });
      this._emitState(slot);
    }
    this._slots.delete(slot.key);
  }

  // ---- small utilities ------------------------------------------------

  _enabledFor(memberId) {
    if (!this.policy.enabled) return false;
    return !this.policy.disabled_members.includes(memberId);
  }

  _isProtected(memberId) {
    if (memberId === "lead" || memberId === "approver") return true;
    const member = this._getMember(memberId);
    if (!member) return false;
    const id = String(member.id ?? memberId);
    if (id === "lead" || id === "approver") return true;
    if (asBool(member.is_coordinator) || asBool(member.is_approver)) return true;
    return false;
  }

  _ackTime(job) {
    for (const key of ["started_at", "assigned_at", "updated_at", "created_at"]) {
      const t = toMs(job?.[key]);
      if (t != null) return t;
    }
    return null;
  }

  _reportFresh(job) {
    try {
      if (this._isReportUpdated) return !!this._isReportUpdated(job);
      const reportPath = job?.report_path;
      if (!reportPath) return false;
      const stat = fs.statSync(reportPath);
      const ackAt = this._ackTime(job);
      return ackAt == null ? true : stat.mtimeMs >= ackAt;
    } catch {
      return false;
    }
  }

  _reasonFor(rule, cleanTail) {
    const line = String(cleanTail || "")
      .split("\n")
      .find((l) => rule.re.test(l));
    return line ? `${rule.rule_id}: ${line.trim().slice(0, 120)}` : rule.rule_id;
  }

  _emitEvent(slot, partial) {
    const evt = {
      job_id: slot.jobId,
      run_id: this._getJob(slot.jobId)?.run_id ?? null,
      member_id: slot.memberId,
      pane_id: slot.paneId,
      category: partial.category || "system",
      rule_id: partial.rule_id || "",
      action: partial.action || "ignore",
      attempt: partial.attempt ?? slot.attempts,
      max_attempts: this.policy.max_attempts_per_job,
      backoff_sec: partial.backoff_sec ?? 0,
      tail_hash: partial.tail_hash || "",
      tail_snippet: partial.tail_snippet || "",
      detail: partial.detail || "",
      created_at: new Date(this._now()).toISOString(),
    };
    if (this._onEvent) {
      try {
        const r = this._onEvent(evt);
        if (r && typeof r.catch === "function") r.catch(() => {});
      } catch {}
    }
    return evt;
  }

  _emitIgnoreOnce(slot, ruleId, category, detail) {
    if (slot.lastIgnoreKey === ruleId) return;
    slot.lastIgnoreKey = ruleId;
    this._emitEvent(slot, {
      category,
      rule_id: ruleId,
      action: "ignore",
      attempt: slot.attempts,
      backoff_sec: 0,
      tail_hash: slot.lastAnalysisHash,
      tail_snippet: "",
      detail,
    });
  }

  _emitState(slot) {
    if (!this._onStateChange) return;
    const external = slot.state === "circuit_open" || slot.state === "cooldown" ? slot.state : "normal";
    const row = {
      job_id: slot.jobId,
      member_id: slot.memberId,
      state: external,
      attempts: slot.attempts,
      consecutive_same_tail: slot.consecutiveSameTail,
      last_tail_hash: slot.lastAnalysisHash || "",
      last_category: slot.lastCategory || "",
      last_rule_id: slot.lastRuleId || "",
      cooldown_until: slot.cooldownUntil ? new Date(slot.cooldownUntil).toISOString() : null,
      tripped_at: slot.trippedAt ? new Date(slot.trippedAt).toISOString() : null,
      tripped_reason: slot.trippedReason || "",
      reset_at: slot.resetAt ? new Date(slot.resetAt).toISOString() : null,
      updated_at: new Date(this._now()).toISOString(),
    };
    try {
      const r = this._onStateChange(row);
      if (r && typeof r.catch === "function") r.catch(() => {});
    } catch {}
  }

  _setTimer(slot, ms, fn, { followup = false } = {}) {
    if (followup) this._clearTimer(slot, true);
    else this._clearTimer(slot);
    const handle = this._setTimerFn(() => {
      if (followup) slot.followupTimer = null;
      else slot.timer = null;
      if (this._stopped) return;
      try {
        const r = fn();
        if (r && typeof r.catch === "function") r.catch(() => {});
      } catch {}
    }, Math.max(0, Math.round(ms)));
    try {
      handle?.unref?.();
    } catch {}
    if (followup) slot.followupTimer = handle;
    else slot.timer = handle;
    return handle;
  }

  _clearTimer(slot, followup = false) {
    const handle = followup ? slot.followupTimer : slot.timer;
    if (handle != null) {
      try {
        this._clearTimerFn(handle);
      } catch {}
    }
    if (followup) slot.followupTimer = null;
    else slot.timer = null;
  }
}
