#!/usr/bin/env node
// V2 Single Resident Orchestration Daemon (`orch-daemon.mjs`).
// Responsibilities (cleanly separated internally):
//   1. Local HTTP + SSE API Server (authenticated via random token in `<bus>/v2/daemon.json`)
//   2. Event-sourced SQLite WAL Store (`db.mjs`)
//   3. Team & Messaging Outbox (queued -> delivered -> acked, retries & pane wake)
//   4. Task Pool DAG Scheduler (auto-dispatches unlocked jobs to idle matching members)
//   5. Resident Approval Engine (`approver.mjs`: Hook + Pebrel screen fallback, 0 black-window flash)
//   6. Pebrel `ctl subscribe` Event Bridge (push-driven + low-frequency fallback)

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import crypto from "node:crypto";
import { spawn, spawnSync, execFile } from "node:child_process";
import { fileURLToPath } from "node:url";
import { OrchStore, newId, appendAuditMirror } from "./db.mjs";
import {
  MAX_SKELETON_LINES,
  MAX_INJECTION_CHARS,
  readSkeleton,
  writeSkeletonAtomic,
  initSkeleton,
  extractJobContextSignals,
  formatMemoryInjection,
  extractReportCandidates,
  normalizeRole,
  tokenizeForSearchList,
} from "./memory.mjs";
import { runGc, pruneOrphanWorktrees } from "./gc.mjs";
import { ResidentApprover, computeFingerprint, APPROVAL_MODES } from "./approver.mjs";
import { deriveAllowlistPattern, matchSessionAllowlist } from "./allowlist.mjs";
import {
  PebrelEventBridge,
  AttentionDispatcher,
  alternativeForRedline,
} from "./attention-dispatcher.mjs";
import { parseAttentionScreen } from "../scripts/coord-wait.mjs";
import { validateTeam } from "./orch-hub.mjs";
import {
  isWsl,
  wslDistro,
  wslUser,
  resolvePebrelCli,
  wrapWslTabCommand,
  nodeVersionError,
  resolveWindowsHubDir,
  linuxToWslUnc,
  sha256_8,
} from "./wsl-env.mjs";
import { resolveTargetRepo, syncWorktreeToBase, reclaimWorktree } from "./worktree.mjs";
import { MergeWorker, recoverStaleMergeItems } from "./merge-worker.mjs";
import { RecoveryEngine, validateRecoveryPolicy } from "./recovery-engine.mjs";
import { ScriptSupervisor } from "./script-runner.mjs";
import { TEMPLATES as SCRIPT_TEMPLATES } from "./script-templates.mjs";

const SCRIPT_PATH = fileURLToPath(import.meta.url);

const KEEPALIVE_DEFAULT_INTERVAL_MS = 4 * 60_000;
const KEEPALIVE_DEFAULT_MAX_COUNT = 3;
const CACHE_TTL_DEFAULT_MS = 5 * 60_000;

// Extract a concrete run id from a thread id (`run:<id>`); anything else (e.g. `general`)
// yields null so message wakes cannot be mistaken for a cross-run switch.
export function runIdFromThread(threadId) {
  const m = /^run:(.+)$/.exec(String(threadId || "").trim());
  return m ? m[1] : null;
}

// Pure cache-guard decision shared by the reconcile loop and tests.
// crossRun requires a known previous run and a concrete new run (null new run never counts).
// Missing/invalid last_active_at is treated as not expired, preserving prior behavior.
export function planCacheReset({ prevRunId = null, newRunId = null, lastActiveAt = null, now = Date.now(), cacheTtlMs = CACHE_TTL_DEFAULT_MS } = {}) {
  const prevActiveAt = typeof lastActiveAt === "number"
    ? lastActiveAt
    : lastActiveAt
      ? Date.parse(String(lastActiveAt)) || 0
      : 0;
  const prevRun = prevRunId ? String(prevRunId) : null;
  const nextRun = newRunId ? String(newRunId) : null;
  const crossRun = Boolean(prevRun && nextRun && prevRun !== nextRun);
  const cacheExpired = Boolean(prevActiveAt && Number(now) - prevActiveAt > cacheTtlMs);
  if (!crossRun && !cacheExpired) {
    return { reset: false, command: null, reason: null, crossRun, cacheExpired };
  }
  const reason = crossRun
    ? `cross_run:${prevRun}->${nextRun}`
    : `cache_expired>${Math.round(cacheTtlMs / 1000)}s`;
  return { reset: true, command: "/clear", reason, crossRun, cacheExpired };
}

function parseBoolFlag(value) {
  if (value == null) return null;
  return !/^(0|off|false|no)$/i.test(String(value).trim());
}

function parseKeepaliveEnabledEnv() {
  const v = parseBoolFlag(process.env.ORCH_KEEPALIVE);
  return v == null ? true : v;
}

function clampPositiveInt(value, fallback, min) {
  const n = Number(value);
  if (!Number.isFinite(n)) return fallback;
  return Math.max(min, Math.floor(n));
}

function getPebrelCli() {
  // Shared resolver: Windows keeps the absolute `pebrel.exe` preference (never the
  // console `pebrel.com`/`.cmd` shim -> no black flash); WSL uses PEBREL_CLI (`/p`
  // translated by WSLENV) / PEBREL_BIN_DIR / PATH.
  return resolvePebrelCli(process.env);
}

function runPebrelJson(args, timeoutMs = 8000) {
  const r = spawnSync(getPebrelCli(), args, {
    encoding: "utf8",
    windowsHide: true,
    timeout: timeoutMs,
  });
  if (r.error || r.status !== 0) {
    return { ok: false, error: r.error?.message || (r.stderr || r.stdout || `exit ${r.status}`).trim().slice(0, 200) };
  }
  try {
    return JSON.parse(r.stdout);
  } catch (e) {
    return { ok: false, error: `parse:${e.message}` };
  }
}

// Async twin of runPebrelJson for the daemon event loop: never blocks HTTP/reconcile.
// Keep synchronous runPebrelJson only for startup/admin paths (`ensureApproverTab`,
// whose synchronous contract is pinned by tests).
function runPebrelJsonAsync(args, timeoutMs = 8000) {
  return new Promise((resolve) => {
    execFile(
      getPebrelCli(),
      args,
      { encoding: "utf8", windowsHide: true, timeout: timeoutMs },
      (err, stdout, stderr) => {
        if (err) {
          const detail = String(stderr || stdout || "").trim().slice(0, 200);
          return resolve({ ok: false, error: String(err.message || detail || "exec_failed").slice(0, 300) });
        }
        try {
          resolve(JSON.parse(stdout));
        } catch (e) {
          resolve({ ok: false, error: `parse:${e.message}` });
        }
      },
    );
  });
}

function readJsonBody(req, maxBytes = 1024 * 1024) {
  return new Promise((resolve, reject) => {
    let total = 0;
    const chunks = [];
    req.on("data", (chunk) => {
      total += chunk.length;
      if (total > maxBytes) {
        reject(new Error("body_too_large"));
        req.destroy();
        return;
      }
      chunks.push(chunk);
    });
    req.on("end", () => {
      const raw = Buffer.concat(chunks).toString("utf8").trim();
      if (!raw) return resolve({});
      try {
        resolve(JSON.parse(raw));
      } catch (e) {
        reject(new Error(`invalid_json:${e.message}`));
      }
    });
    req.on("error", reject);
  });
}

function sendJson(res, status, obj) {
  const body = JSON.stringify(obj);
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": Buffer.byteLength(body),
  });
  res.end(body);
}

function mergeError(code, { status = 400, ...extra } = {}) {
  return Object.assign(new Error(code), { code, status }, extra);
}

// Async `git -C <cwd> ...` for merge preflight/recovery paths. Never throws:
// callers branch on `code` (non-zero = git failure, 124 = timeout).
function runGitAsync(cwd, args, { timeoutMs = 60_000 } = {}) {
  return new Promise((resolve) => {
    execFile(
      "git",
      ["-C", String(cwd), ...args],
      { windowsHide: true, maxBuffer: 8 * 1024 * 1024, timeout: timeoutMs },
      (err, stdout, stderr) => {
        const timedOut = Boolean(err && (err.killed || err.signal));
        const code = err ? (timedOut ? 124 : typeof err.code === "number" ? err.code : 1) : 0;
        resolve({ code, timedOut, stdout: String(stdout || ""), stderr: String(stderr || "") });
      },
    );
  });
}

export function daemonMetaPath(busDir) {
  return path.join(path.resolve(busDir), "v2", "daemon.json");
}

export function readDaemonMeta(busDir) {
  const p = daemonMetaPath(busDir);
  if (!fs.existsSync(p)) return null;
  try {
    return JSON.parse(fs.readFileSync(p, "utf8"));
  } catch {
    return null;
  }
}

// Hub self-registration call. The hub is strictly optional: any failure must never
// disturb daemon operation (callers swallow / warn only).
async function hubPost(hubUrl, hubToken, apiPath, body, timeoutMs = 3000) {
  const base = String(hubUrl).replace(/\/+$/, "");
  const res = await fetch(`${base}${apiPath}`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Orch-Hub-Token": String(hubToken || ""),
    },
    body: JSON.stringify(body ?? {}),
    signal: AbortSignal.timeout(timeoutMs),
  });
  const text = await res.text();
  let data = null;
  try {
    data = text ? JSON.parse(text) : {};
  } catch {
    data = {};
  }
  if (!res.ok || data?.ok === false) throw new Error(data?.error || `HTTP ${res.status}`);
  return data;
}

// ---------------- Wave2: WSL beacon + reports helpers ----------------

function lastJsonObject(text) {
  const s = String(text || "");
  const end = s.lastIndexOf("}");
  if (end < 0) return null;
  for (let start = s.indexOf("{"); start >= 0 && start < end; start = s.indexOf("{", start + 1)) {
    try {
      return JSON.parse(s.slice(start, end + 1));
    } catch {}
  }
  return null;
}

function writeFileAtomicMode(filePath, content, mode = 0o600) {
  const dir = path.dirname(filePath);
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const tmp = path.join(dir, `.${path.basename(filePath)}.tmp.${process.pid}.${Date.now()}`);
  fs.writeFileSync(tmp, content, { mode });
  try {
    fs.renameSync(tmp, filePath);
  } catch (err) {
    try { fs.unlinkSync(tmp); } catch {}
    throw err;
  }
}

function wslEth0IPv4() {
  try {
    const nets = os.networkInterfaces();
    const list = nets.eth0 || [];
    const v4 = list.find((n) => n && n.family === "IPv4" && !n.internal);
    return v4?.address || null;
  } catch {
    return null;
  }
}

// DrvFs beacon (mechanism A, NAT/Mirrored universal channel). No-op when hubDir is null.
function startWslBeacon({ hubDir, distro, user, linuxRoot, linuxBus, name, group, projectId, host, port, url, token }) {
  if (!hubDir) return null;
  const dir = path.join(String(hubDir), "wsl-daemons");
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const file = path.join(dir, `${String(distro || "wsl")}--${sha256_8(linuxRoot)}.json`);
  const startedAt = new Date().toISOString();
  const wslIp = wslEth0IPv4();
  const write = () => {
    const payload = {
      schema_version: 1,
      runtime: "wsl",
      distro: String(distro || ""),
      user: user || null,
      linux_root: linuxRoot,
      linux_bus: linuxBus,
      unc_root: linuxToWslUnc(linuxRoot, distro),
      unc_bus: linuxToWslUnc(linuxBus, distro),
      name: name || path.basename(linuxRoot),
      group: group || name || path.basename(linuxRoot),
      project_id: projectId || null,
      pid: process.pid,
      host: host || "127.0.0.1",
      port,
      url,
      token,
      started_at: startedAt,
      heartbeat_at: new Date().toISOString(),
    };
    if (wslIp) payload.wsl_ip = wslIp;
    writeFileAtomicMode(file, JSON.stringify(payload, null, 2), 0o600);
  };
  try {
    write();
  } catch (err) {
    console.warn(`[orch-daemon] wsl beacon write failed: ${err?.message || err}`);
    return null;
  }
  const timer = setInterval(() => {
    try { write(); } catch {}
  }, 15_000);
  timer.unref?.();
  return {
    file,
    refresh: write,
    stop() {
      clearInterval(timer);
      try { fs.unlinkSync(file); } catch {}
    },
  };
}

function busRunsDir(absBus) {
  return path.join(absBus, "v2", "runs");
}

function safeRunId(raw) {
  const s = String(raw ?? "").trim();
  if (!s || s === "." || s === "..") return null;
  if (/[/\\]/.test(s) || path.isAbsolute(s) || /^[a-zA-Z]:/.test(s)) return null;
  return s;
}

function safeReportName(raw) {
  const s = String(raw ?? "").trim();
  if (!s || s === "." || s === "..") return null;
  if (/[/\\]/.test(s) || path.isAbsolute(s) || /^[a-zA-Z]:/.test(s)) return null;
  if (!/\.md$/i.test(s)) return null;
  return s;
}

function listBusReports(absBus, { distro = null } = {}) {
  const runsDir = busRunsDir(absBus);
  let runIds = [];
  try {
    runIds = fs.readdirSync(runsDir, { withFileTypes: true }).filter((d) => d.isDirectory()).map((d) => d.name);
  } catch {
    runIds = [];
  }
  runIds.sort().reverse();
  const runs = [];
  for (const runId of runIds) {
    const dir = path.join(runsDir, runId);
    let entries = [];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true }).filter((e) => e.isFile() && /\.md$/i.test(e.name));
    } catch {
      entries = [];
    }
    const reports = [];
    for (const e of entries) {
      const p = path.join(dir, e.name);
      let st = null;
      try { st = fs.statSync(p); } catch {}
      if (!st || !st.isFile()) continue;
      const report = {
        name: e.name,
        size: st.size,
        mtime: st.mtime.toISOString(),
        path: p,
        linux_path: p,
      };
      if (distro) {
        try { report.unc_path = linuxToWslUnc(p, distro); } catch {}
      }
      reports.push(report);
    }
    if (reports.length === 0) continue;
    reports.sort((a, b) => (a.mtime < b.mtime ? 1 : -1));
    const run = { run_id: runId, reports };
    if (distro) {
      try { run.linux_path = dir; run.unc_path = linuxToWslUnc(dir, distro); } catch {}
    }
    runs.push(run);
  }
  return runs;
}

function readBusReport(absBus, runIdRaw, nameRaw, { distro = null } = {}) {
  const runId = safeRunId(runIdRaw);
  const name = safeReportName(nameRaw);
  if (!runId || !name) return null;
  const runsDir = path.resolve(busRunsDir(absBus));
  const target = path.resolve(runsDir, runId, name);
  const base = path.resolve(runsDir, runId) + path.sep;
  if (!target.startsWith(base)) return null;
  let st = null;
  try { st = fs.statSync(target); } catch {}
  if (!st || !st.isFile()) return null;
  const out = { markdown: fs.readFileSync(target, "utf8"), linux_path: target, path: target };
  if (distro) {
    try { out.unc_path = linuxToWslUnc(target, distro); } catch {}
  }
  return out;
}

const ACTIVE_MERGE_STATUSES = ["queued", "pending", "rebasing", "verifying", "merging", "waiting_clean_main"];

export async function startDaemon({
  busDir,
  projectRoot,
  port = 0,
  host = "127.0.0.1",
  enablePebrel = true,
  approverConfigPath = null,
  fetchImpl = globalThis.fetch,
  pebrelSendFn = null,
  pebrelReadFn = null,
  pebrelListFn = null,
  pebrelSendKeyFn = null,
  pebrelWaitFn = null,
  leaseTtlMs = Number(process.env.ORCH_JOB_LEASE_MS) || 30_000,
  cacheTtlMs = Number(process.env.ORCH_CACHE_TTL_MS || CACHE_TTL_DEFAULT_MS),
  keepaliveEnabled = parseKeepaliveEnabledEnv(),
  keepaliveIntervalMs = process.env.ORCH_KEEPALIVE_INTERVAL_MS,
  keepaliveMaxCount = process.env.ORCH_KEEPALIVE_MAX_COUNT,
  nowFn = Date.now,
  hubUrl = process.env.ORCH_HUB_URL || null,
  hubToken = process.env.ORCH_HUB_TOKEN || null,
  hubProjectId = process.env.ORCH_PROJECT_ID || null,
  hubMetaDir = null,
  hubDir = null,
  group = null,
  approverSpec = null,
  approverGroup = null,
  approverRunner = null,
  approvalMode = null,
  escalationTimeoutSec = null,
  unattended = null,
  sessionId = null,
  pebrelSnapshotFn = null,
  pebrelTabCloseFn = null,
  pebrelSubscribeFn = null,
  attentionStaleMs = null,
  setTimer = (fn, ms) => setTimeout(fn, ms),
  clearTimer = (h) => clearTimeout(h),
  jitterFn = null,
} = {}) {
  const absBus = path.resolve(busDir || path.join(projectRoot || process.cwd(), ".agent-bus"));
  const absRoot = path.resolve(projectRoot || path.dirname(absBus));
  const wslRuntime = isWsl();
  const wslDistroName = wslRuntime ? wslDistro() : null;
  const v2Dir = path.join(absBus, "v2");
  fs.mkdirSync(v2Dir, { recursive: true });

  // Zero-config hub discovery: explicit URL/token always win; otherwise fall back to
  // `~/.pebrel-orch/hub.json` + `hub-token`. Missing hub metadata just means standalone.
  let effectiveHubUrl = hubUrl ? String(hubUrl).replace(/\/+$/, "") : null;
  let effectiveHubToken = hubToken || null;
  if (!effectiveHubUrl && (hubMetaDir || process.env.ORCH_HUB_DISCOVERY !== "0")) {
    const metaDir = hubMetaDir || path.join(os.homedir(), ".pebrel-orch");
    try {
      const meta = JSON.parse(fs.readFileSync(path.join(metaDir, "hub.json"), "utf8"));
      const discovered = String(meta?.url || "").trim().replace(/\/+$/, "");
      if (discovered) {
        effectiveHubUrl = discovered;
        if (!effectiveHubToken) {
          try {
            effectiveHubToken =
              fs.readFileSync(path.join(metaDir, "hub-token"), "utf8").trim() || null;
          } catch {}
        }
      }
    } catch {}
  }

  const dbPath = path.join(v2Dir, "state.sqlite");
  const store = new OrchStore(dbPath, { leaseTtlMs, nowFn });
  const token = crypto.randomBytes(24).toString("hex");

  // P22: members.repo_root was added by the P22-2 migration but upsertMember()
  // predates it, so persist it explicitly rather than widening the upsert path.
  function persistMemberRepoRoot(memberId, repoRoot) {
    if (repoRoot === undefined) return;
    try {
      store.db
        .prepare("UPDATE members SET repo_root = ? WHERE id = ?")
        .run(repoRoot == null ? null : String(repoRoot), String(memberId));
    } catch {}
  }

  // Approver liveness: the approver tab is launched outside the team flow, so its
  // pane binding lives in `approver.json`. Mirror it into the members table.
  const approverCfgPath = approverConfigPath || path.join(v2Dir, "approver.json");

  function readApproverPaneId() {
    try {
      const cfg = JSON.parse(fs.readFileSync(approverCfgPath, "utf8").replace(/^\uFEFF/, ""));
      const id = Number(cfg?.conpty_pane_id);
      return Number.isInteger(id) && id > 0 ? id : null;
    } catch {
      return null;
    }
  }

  function approverSeed() {
    try {
      const team = JSON.parse(fs.readFileSync(path.join(absBus, "team.json"), "utf8").replace(/^\uFEFF/, ""));
      const members = Array.isArray(team?.members) ? team.members : [];
      return members.find((m) => m && (m.is_approver === true || m.id === "approver")) || null;
    } catch {
      return null;
    }
  }

  function approverId() {
    return String(approverSeed()?.id || "approver");
  }

  // Restart spec: explicit launch flag > last known guard_spec > team.json > default.
  function approverRestartSpec() {
    const explicit = String(approverSpec || "").trim();
    if (explicit && explicit !== "off") return explicit;
    try {
      const cfg = JSON.parse(fs.readFileSync(approverCfgPath, "utf8"));
      const guard = String(cfg?.guard_spec || "").trim();
      if (guard) return guard;
    } catch {}
    try {
      const team = JSON.parse(fs.readFileSync(path.join(absBus, "team.json"), "utf8"));
      const guard = typeof team?.llm_guard === "string" ? team.llm_guard.trim() : "";
      if (guard) return guard;
    } catch {}
    const seed = approverSeed();
    if (seed) return `${seed.cli || "agy"}:${seed.model || "default"}:${seed.effort || "low"}`;
    return "agy:gemini-4-hydrogen-low:low";
  }

  function approverRestartGroup() {
    if (approverGroup) return String(approverGroup);
    try {
      const team = JSON.parse(fs.readFileSync(path.join(absBus, "team.json"), "utf8"));
      if (team?.group) return String(team.group);
    } catch {}
    return path.basename(absRoot);
  }

  function approverMemberFields(paneId, windowId, id = "approver") {
    const seed = approverSeed() || {};
    return {
      id,
      role: seed.role || "approver",
      cli: seed.cli || "agy",
      model: seed.model || "default",
      persona: seed.persona || "resident approver",
      pane_id: paneId,
      window_id: windowId,
      state: paneId != null ? "idle" : "offline",
    };
  }

  // PUT /team mirror: upsert every roster row, drop seats no longer listed.
  // The resident approver row and the coordinator are always preserved.
  function syncTeamMembers(team) {
    const members = Array.isArray(team?.members) ? team.members : [];
    const wanted = new Set();
    for (const m of members) {
      if (!m || typeof m.id !== "string" || !m.id) continue;
      wanted.add(m.id);
      try {
        store.upsertMember({
          id: m.id,
          role: m.role,
          cli: m.cli,
          model: m.model || "default",
          mode: m.mode ?? null,
          effort: m.effort ?? null,
          worktree: m.worktree ?? null,
          branch: m.branch ?? null,
          persona: m.persona || "",
          is_coordinator: Boolean(m.is_coordinator) || m.id === "lead",
          ...(m.pane_id != null ? { pane_id: Number(m.pane_id) } : {}),
          ...(m.window_id != null ? { window_id: Number(m.window_id) } : {}),
        });
      } catch {}
    }
    const protect = new Set(["approver", approverId()]);
    for (const existing of store.listMembers()) {
      if (wanted.has(existing.id) || protect.has(existing.id) || existing.is_coordinator) continue;
      try { store.removeMember(existing.id, { requeueRunningJobs: false }); } catch {}
    }
    setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
  }

  let approverPaneId = readApproverPaneId();
  if (approverPaneId != null) {
    try {
      store.upsertMember(approverMemberFields(approverPaneId, null));
    } catch {}
  }
  // Pane helpers are async: injected fns (tests) may return sync values or Promises;
  // thrown/rejected calls degrade to `{ok:false}` instead of escaping.
  async function invokePaneFn(fn, ...args) {
    try {
      return await Promise.resolve(fn(...args));
    } catch (err) {
      return { ok: false, error: String(err?.message || err || "pane_call_failed") };
    }
  }
  const defaultSendToPane = (paneId, windowId, text) => {
    const a = ["pane", "send", String(paneId), text];
    if (windowId != null) a.push("--window", String(windowId));
    return runPebrelJsonAsync(a, 8000);
  };
  const defaultReadPane = (paneId, windowId, lines = 80) => {
    const a = ["pane", "read", String(paneId), "--lines", String(lines)];
    if (windowId != null) a.push("--window", String(windowId));
    return runPebrelJsonAsync(a, 6000);
  };
  const defaultListPanes = () => runPebrelJsonAsync(["pane", "list"], 6000);
  const defaultSendKeyToPane = (paneId, windowId, key) => {
    const a = ["ctl", "send-key", "--pane", String(paneId), "--key", key];
    if (windowId != null) a.push("--window", String(windowId));
    return runPebrelJsonAsync(a, 5000);
  };
  const defaultWaitPaneAdvance = (paneId, windowId, afterSeq, timeoutMs) => {
    const a = ["pane", "wait", String(paneId), "--after-seq", String(afterSeq), "--timeout-ms", String(timeoutMs)];
    if (windowId != null) a.push("--window", String(windowId));
    return runPebrelJsonAsync(a, timeoutMs + 2000);
  };
  const sendToPane = (paneId, windowId, text) => invokePaneFn(pebrelSendFn || defaultSendToPane, paneId, windowId, text);
  const readPane = (paneId, windowId, lines = 80) => invokePaneFn(pebrelReadFn || defaultReadPane, paneId, windowId, lines);
  const listPanes = () => invokePaneFn(pebrelListFn || defaultListPanes);
  const sendKeyToPane = (paneId, windowId, key) => invokePaneFn(pebrelSendKeyFn || defaultSendKeyToPane, paneId, windowId, key);
  const waitPaneAdvance = (paneId, windowId, afterSeq, timeoutMs) =>
    invokePaneFn(pebrelWaitFn || defaultWaitPaneAdvance, paneId, windowId, afterSeq, timeoutMs);

  // Wait for a Pane screen to advance past `afterSeq` instead of blind fixed sleeps.
  // `enablePebrel:false` (tests / headless) must never incur extra waiting.
  async function waitPaneSeq(paneId, windowId, afterSeq, timeoutMs) {
    if (!enablePebrel) return { ok: true, skipped: true };
    const r = await waitPaneAdvance(paneId, windowId, Number(afterSeq) || 0, timeoutMs);
    return r && typeof r === "object" ? r : { ok: false };
  }

  function paneStateChangeSeq(pane) {
    const n = Number(pane?.state_change_seq);
    return Number.isFinite(n) ? n : 0;
  }

  async function readPaneSeqFromList(paneId) {
    const pr = await listPanes();
    if (!pr?.ok) return 0;
    const p = (pr.result?.panes || []).find((x) => Number(x.pane_id) === Number(paneId));
    return paneStateChangeSeq(p);
  }

  async function paneIsAttention(paneId) {
    const pr = await listPanes();
    if (!pr?.ok) return null;
    const p = (pr.result?.panes || []).find((x) => Number(x.pane_id) === Number(paneId));
    if (!p) return null;
    return ["attention", "waiting-input"].includes(String(p.task_state || "").toLowerCase());
  }

  async function verifyPaneLeftAttention(paneId, windowId, beforeSeq, timeoutMs = 1500) {
    const waitRes = await waitPaneSeq(paneId, windowId, beforeSeq, timeoutMs);
    let advanced = false;
    if (waitRes?.ok) {
      const after = Number(waitRes.result?.state_change_seq);
      advanced = Number.isFinite(after) ? after > beforeSeq : false;
    }
    const stillAttention = await paneIsAttention(paneId);
    return { verified: advanced || stillAttention === false, advanced, still_attention: stillAttention };
  }

  // Limited-window cache keepalive: per-member counters, reset on inactivity/message wake.
  const keepalive = {
    enabled: keepaliveEnabled !== false,
    intervalMs: clampPositiveInt(keepaliveIntervalMs, KEEPALIVE_DEFAULT_INTERVAL_MS, 1000),
    maxCount: clampPositiveInt(keepaliveMaxCount, KEEPALIVE_DEFAULT_MAX_COUNT, 1),
    counts: new Map(),
  };
  const isKeepaliveTarget = (m) => {
    if (!m || m.state !== "idle" || m.current_job_id || m.pane_id == null) return false;
    const role = String(m.role || "");
    const roleOk = m.id === "pm" || /产研主管|产品经理|(^|\W)pm(\W|$)/i.test(role);
    if (!roleOk) return false;
    if (m.is_coordinator || m.id === "lead") return false;
    return !/CEO|主控|审批/i.test(role);
  };

  // Resident ConPTY Approver Tab judge (0 black-window flashes; /clear every 20 judgments to balance context vs session history)
  let conptyTurns = 0;
  let conptyInFlight = 0;
  async function defaultConptyJudge(conptyPaneId, req) {
    conptyInFlight += 1;
    try {
      return await conptyJudgeInner(conptyPaneId, req);
    } finally {
      conptyInFlight = Math.max(0, conptyInFlight - 1);
    }
  }

  async function conptyJudgeInner(conptyPaneId, req) {
    const reqTag = crypto.randomBytes(3).toString("hex");
    if (conptyTurns > 0 && conptyTurns % 20 === 0) {
      const seq = await readPaneSeqFromList(conptyPaneId);
      await sendToPane(conptyPaneId, null, "/clear");
      await waitPaneSeq(conptyPaneId, null, seq, 5000);
    }
    conptyTurns += 1;
    const cmdOneLine = String(req.command || req.target_path || "").replace(/\s+/g, " ").slice(0, 420);
    const prompt = `[JUDGE:${reqTag}] Reply ONLY one raw JSON line: {"tag":"${reqTag}","decision":"allow"|"escalate","reason":"<=10 words","summary_zh":"<=20字中文","risk":"low"|"medium"|"high"}. Role=${req.member_role || "worker"} Policy=${req.policy || "mailbox"} Tool=${req.tool_name || "Bash"} Target=${cmdOneLine}`;
    let seq = await readPaneSeqFromList(conptyPaneId);
    const sent = await sendToPane(conptyPaneId, null, prompt);
    if (!sent?.ok) return { ok: false, error: sent?.error || "conpty_send_failed" };

    const deadline = Date.now() + 18_000;
    const tagRe = new RegExp(`\\{[^{}]*"tag"\\s*:\\s*"${reqTag}"[^{}]*"decision"\\s*:\\s*"(?:allow|escalate)"[^{}]*\\}`, "i");
    while (Date.now() < deadline) {
      const r = await readPane(conptyPaneId, null, 30);
      if (r?.ok) {
        const text = String(r.result?.text || "");
        const m = text.match(tagRe);
        if (m) {
          try {
            const parsed = JSON.parse(m[0]);
            const decision = String(parsed.decision || "").toLowerCase() === "allow" ? "allow" : "escalate";
            return {
              ok: true,
              decision,
              reason: String(parsed.reason || "conpty-judge").slice(0, 80),
              summary_zh: String(parsed.summary_zh || "").slice(0, 80),
              risk: ["low", "medium", "high"].includes(String(parsed.risk)) ? parsed.risk : "low",
            };
          } catch {}
        }
      }
      const nowSeq = await readPaneSeqFromList(conptyPaneId);
      if (nowSeq > seq) {
        seq = nowSeq;
        continue;
      }
      const remain = deadline - Date.now();
      if (remain <= 0) break;
      const wr = await waitPaneSeq(conptyPaneId, null, seq, Math.min(remain, 5000));
      if (wr?.skipped) await new Promise((r) => setTimeout(r, 100));
    }
    return { ok: false, error: "conpty_timeout" };
  }

  // ---- Approval mode / unattended policy (precedence: hot > CLI > env > team.json > default) ----
  function readTeamJson() {
    try {
      return JSON.parse(fs.readFileSync(path.join(absBus, "team.json"), "utf8").replace(/^\uFEFF/, ""));
    } catch {
      return null;
    }
  }

  // ---------------- P22-4b: Merge Queue wiring ----------------
  // The engine lives in merge-worker.mjs (P22-4a); the daemon only feeds it,
  // answers HTTP/MCP intake, and performs startup recovery (spec §5.3/§6/E6).
  function mergePolicy() {
    const p = readTeamJson()?.worktree_policy;
    return p && typeof p === "object" ? p : {};
  }

  function mergeLog(entry) {
    if (!entry || (entry.level !== "warn" && entry.level !== "error")) return;
    try {
      console.warn(`[orch-daemon] merge: ${JSON.stringify(entry)}`);
    } catch {}
  }

  async function notifyMergeMember(payload) {
    const to = String(payload?.member_id || "").trim();
    const body = String(payload?.message || "").trim();
    if (!to || !body) return;
    try {
      store.sendMessage({
        thread_id: `run:${payload?.run_id || "general"}`,
        from_id: "merge-worker",
        to_id: to,
        kind: "dispatch",
        body,
      });
      setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
    } catch (e) {
      mergeLog({ level: "warn", msg: "merge_member_notify_failed", member_id: to, error: String(e?.message || e) });
    }
  }

  async function notifyMergePm(payload) {
    const body = String(payload?.message || "").trim();
    if (!body) return;
    const pm = store.getMember("pm");
    if (!pm) return;
    try {
      store.sendMessage({
        thread_id: `run:${payload?.run_id || "general"}`,
        from_id: "merge-worker",
        to_id: "pm",
        kind: "wake",
        body,
      });
      setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
    } catch (e) {
      mergeLog({ level: "warn", msg: "merge_pm_notify_failed", error: String(e?.message || e) });
    }
  }

  const mergeWorker = new MergeWorker({
    db: store,
    policy: mergePolicy(),
    busRoot: absBus,
    log: mergeLog,
    notifyMember: notifyMergeMember,
    notifyPm: notifyMergePm,
    // Reuse the existing events table/SSE stream (no second channel): the hub
    // relays these as "daemon" events and the Web panel refreshes on merge.*.
    onEvent: (name, evt) =>
      emitDaemonEvent(name, "merge", evt?.id ?? "", {
        id: evt?.id ?? null,
        job_id: evt?.job_id ?? null,
        run_id: evt?.run_id ?? null,
        branch: evt?.branch ?? null,
        status: evt?.status ?? null,
        attempt_count: evt?.attempt_count ?? 0,
      }),
  });

  function kickMerge(repoRoot) {
    if (!repoRoot) return null;
    mergeWorker.policy = mergePolicy();
    return mergeWorker.kick(repoRoot);
  }

  async function resolveMergeTarget(job, member, body = {}) {
    const team = readTeamJson();
    let tr = null;
    try {
      tr = await resolveTargetRepo({ busRoot: absRoot, team, member, job });
    } catch (e) {
      tr = { isolated: false, reason: e?.code || String(e?.message || e).slice(0, 120) };
    }
    const repoRoot = String(body.repo_root || job?.repo_root || member?.repo_root || (tr?.isolated ? tr.repoRoot : "") || "").trim();
    const branch = String(body.branch || job?.branch || member?.branch || "").trim();
    const worktree = String(body.worktree || member?.worktree || "").trim();
    let baseBranch = String(body.base_branch || tr?.baseBranch || "").trim();
    return { repoRoot, branch, worktree, baseBranch };
  }

  // Spec §5.3 Preflight. Returns { skipped } or { repo_root, payload } where
  // payload is the exact enqueueMergeItem() argument set. Throws 409 when the
  // worktree has uncommitted changes so completion is refused, not half-merged.
  async function preflightMergeEnqueue({ job, member, body = {} }) {
    const target = await resolveMergeTarget(job, member, body);
    if (!target.repoRoot) return { skipped: "not_a_git_repo", legacy_enqueue: true };
    const top = await runGitAsync(target.repoRoot, ["rev-parse", "--show-toplevel"]);
    if (top.code !== 0) return { skipped: "not_a_git_repo", legacy_enqueue: true };
    const repoRoot = path.resolve(top.stdout.trim());
    if (!target.branch || !target.worktree) return { skipped: "no_worktree", legacy_enqueue: true };

    const worktree = path.resolve(target.worktree);
    if (!fs.existsSync(worktree)) return { skipped: "worktree_missing", legacy_enqueue: true };
    const status = await runGitAsync(worktree, ["status", "--porcelain"]);
    if (status.code !== 0) return { skipped: "worktree_unreadable", legacy_enqueue: true };
    const dirtyFiles = status.stdout.split(/\r?\n/).filter(Boolean);
    if (dirtyFiles.length > 0) {
      throw mergeError("worktree_dirty_uncommitted", {
        status: 409,
        files: dirtyFiles.slice(0, 50),
        file_count: dirtyFiles.length,
      });
    }

    const branchRef = await runGitAsync(repoRoot, ["rev-parse", "--verify", "--quiet", `${target.branch}^{commit}`]);
    if (branchRef.code !== 0) return { skipped: "branch_missing", legacy_enqueue: true };
    const branchSha = branchRef.stdout.trim();

    let baseBranch = target.baseBranch;
    if (!baseBranch) {
      const sym = await runGitAsync(repoRoot, ["symbolic-ref", "--quiet", "--short", "HEAD"]);
      if (sym.code === 0) baseBranch = sym.stdout.trim();
    }
    let ahead = null;
    if (baseBranch) {
      const cnt = await runGitAsync(repoRoot, ["rev-list", "--count", `${baseBranch}..${target.branch}`]);
      if (cnt.code === 0) ahead = Number(cnt.stdout.trim()) || 0;
    }
    const explicitSha = String(body.source_sha || "").trim();
    if (!explicitSha && ahead === 0) return { skipped: "no_commits_ahead" };
    if (explicitSha) {
      const v = await runGitAsync(repoRoot, ["rev-parse", "--verify", "--quiet", `${explicitSha}^{commit}`]);
      if (v.code !== 0) throw mergeError("invalid_source_sha", { status: 400 });
    }
    const sourceSha = explicitSha || branchSha;

    let diffStat = String(body.diff_stat || "").trim();
    if (!diffStat && baseBranch) {
      const ds = await runGitAsync(repoRoot, ["diff", "--shortstat", `${baseBranch}...${target.branch}`]);
      if (ds.code === 0) diffStat = ds.stdout.trim();
    }
    let baseSha = String(body.base_sha || "").trim();
    if (!baseSha && baseBranch) {
      const bs = await runGitAsync(repoRoot, ["rev-parse", "--verify", "--quiet", baseBranch]);
      if (bs.code === 0) baseSha = bs.stdout.trim();
    }

    return {
      repo_root: repoRoot,
      payload: {
        run_id: job?.run_id || body.run_id,
        job_id: job?.id || body.job_id,
        member_id: member?.id || body.member_id || job?.assigned_to || "unknown",
        repo_root: repoRoot,
        branch: target.branch,
        worktree,
        base_branch: baseBranch || "HEAD",
        source_sha: sourceSha,
        base_sha: baseSha,
        diff_stat: diffStat,
        verify_cmd: body.verify_cmd || "",
        priority: body.priority != null ? body.priority : job?.priority,
      },
    };
  }

  async function enqueueMergeRequest(body = {}, { actor = "http" } = {}) {
    const jobId = String(body.job_id || "").trim();
    const job = jobId ? store.getJob(jobId) : null;
    if (jobId && !job) throw mergeError("job_not_found", { status: 404 });
    if (!job && !body.run_id) throw mergeError("run_id_required", { status: 400 });
    if (!job && !body.member_id) throw mergeError("member_id_required", { status: 400 });
    const memberId = String(body.member_id || job?.assigned_to || "").trim();
    const member = memberId ? store.getMember(memberId) : null;
    const pre = await preflightMergeEnqueue({ job, member, body });
    if (pre.skipped) return { skipped: pre.skipped, merge_skipped: pre.skipped };
    const item = store.enqueueMergeItem(pre.payload);
    kickMerge(pre.repo_root);
    try {
      store.recordAudit({
        actor: `merge:${actor}`,
        action: "merge_enqueue",
        target: String(item.id),
        decision: "queued",
        rule: "merge_preflight",
        detail: `job=${item.job_id} repo=${item.repo_root} branch=${item.branch}`,
      });
    } catch {}
    return { item };
  }

  async function retryMergeRequest(id, body = {}) {
    const mid = Number(id);
    if (!Number.isInteger(mid) || mid <= 0) throw mergeError("merge_id_invalid", { status: 400 });
    const row = store.listMergeQueue().find((r) => Number(r.id) === mid);
    if (!row) throw mergeError("merge_not_found", { status: 404 });
    let sourceSha = String(body.source_sha || "").trim();
    if (!sourceSha && row.repo_root && row.branch) {
      const r = await runGitAsync(row.repo_root, ["rev-parse", "--verify", "--quiet", `${row.branch}^{commit}`]);
      if (r.code === 0) sourceSha = r.stdout.trim();
    }
    const item = store.retryMergeItem(mid, sourceSha ? { source_sha: sourceSha } : {});
    kickMerge(item.repo_root);
    return item;
  }

  function cancelMergeRequest(id, body = {}) {
    const mid = Number(id);
    if (!Number.isInteger(mid) || mid <= 0) throw mergeError("merge_id_invalid", { status: 400 });
    if (!store.listMergeQueue().some((r) => Number(r.id) === mid)) throw mergeError("merge_not_found", { status: 404 });
    return store.cancelMergeItem(mid, body.note || "");
  }

  function drainMergeQueue() {
    const repos = [
      ...new Set(
        store
          .listMergeItems()
          .filter((r) => r.repo_root && (r.status === "queued" || r.status === "waiting_clean_main"))
          .map((r) => r.repo_root),
      ),
    ];
    for (const repo of repos) kickMerge(repo);
    return { repos, kicked: repos.length };
  }

  function wantsMergeOnComplete(job, body, policy) {
    if ((body.status || "done") !== "done") return false;
    if (body.enqueue_merge === true) return true;
    return policy.auto_merge === true && body.enqueue_merge !== false;
  }

  // Single completion path for HTTP and MCP: Preflight (E1) -> completeJob ->
  // idempotent enqueue -> kick. completeJob itself is called with
  // enqueue_merge:false so db.mjs never writes the legacy "pending" row.
  async function completeJobWithPreflight(jobId, body = {}) {
    const job = store.getJob(jobId);
    if (!job) throw new Error(`job not found: ${jobId}`);
    const policy = mergePolicy();
    const member = job.assigned_to ? store.getMember(job.assigned_to) : null;
    let pre = null;
    if (wantsMergeOnComplete(job, body, policy)) {
      pre = await preflightMergeEnqueue({ job, member, body });
    }
    const diffStat = String(body.diff_stat || pre?.payload?.diff_stat || "");
    // Pre-P22 members may not have a real worktree on disk; keep the historical
    // "pending" queue row so PM still sees the job in the review queue.
    const comp = store.completeJob(jobId, {
      status: body.status || "done",
      summary: body.summary || "",
      report_path: body.report_path || null,
      enqueue_merge: Boolean(pre?.legacy_enqueue),
      diff_stat: diffStat,
    });
    let mergeItem = comp.merge || null;
    if (pre?.payload) {
      mergeItem = store.enqueueMergeItem(pre.payload);
      kickMerge(pre.repo_root);
    }
    clearRecoveryForJob(jobId);
    return {
      ...comp,
      merge: mergeItem,
      ...(pre?.skipped ? { merge_skipped: pre.skipped } : {}),
    };
  }


  function resolveModeSource() {
    const cliMode = String(approvalMode ?? "").trim();
    const envMode = String(process.env.ORCH_APPROVAL_MODE ?? "").trim();
    const teamMode = String(readTeamJson()?.approval_mode ?? "").trim();
    for (const [src, val] of [["cli", cliMode], ["env", envMode], ["team.json", teamMode]]) {
      if (val && APPROVAL_MODES.has(val)) return { mode: val, source: src };
    }
    // P16 sunset: no implicit smart. Stale approver specs/pane bindings never upgrade
    // the mode; smart must come from an explicit cli/env/team.json/hot-switch source.
    return { mode: "auto-safe", source: "default" };
  }

  const modeInit = resolveModeSource();
  const sessId = String(sessionId || newId("sess"));
  try {
    store.resetAllowlistExcept(sessId);
  } catch {}

  const approver = new ResidentApprover({
    configPath: approverConfigPath || path.join(v2Dir, "approver.json"),
    allowedRoots: [absRoot, absBus, path.dirname(absRoot)],
    conptyJudgeFn: defaultConptyJudge,
    fetchImpl,
    mode: modeInit.mode,
    policy: readTeamJson()?.approval_policy || {},
    busDir: absBus,
    projectRoot: absRoot,
  });

  // ---------------- Approval glue: session allowlist, audit dual-write, escalation ----------------
  let hotApprovalPolicy = {}; // last PUT /approval/config policy patch (hot > CLI > env > team.json)
  const teamPolicy = () => {
    const p = readTeamJson()?.approval_policy;
    return p && typeof p === "object" ? p : {};
  };
  const currentMode = () => {
    try {
      return approver.getConfig().mode;
    } catch {
      return modeInit.mode;
    }
  };

  function getSessionRules() {
    try {
      return store.listSessionAllowlist(sessId);
    } catch {
      return [];
    }
  }

  function effectiveUnattended() {
    if (hotApprovalPolicy.unattended_mode !== undefined) return hotApprovalPolicy.unattended_mode === true;
    if (unattended != null) return unattended === true;
    const env = process.env.ORCH_UNATTENDED;
    if (env != null) return /^(1|true|yes|on)$/i.test(String(env));
    const p = teamPolicy();
    return (p.unattended_mode ?? p.unattended) === true;
  }

  function effectiveTimeoutSec() {
    let t = parseTimeoutSec(hotApprovalPolicy.escalation_timeout_sec);
    if (t == null) t = parseTimeoutSec(escalationTimeoutSec);
    if (t == null) t = parseTimeoutSec(process.env.ORCH_ESCALATION_TIMEOUT_SEC);
    if (t == null) t = parseTimeoutSec(teamPolicy().escalation_timeout_sec);
    if (t == null) t = 0;
    if (t === 0 && effectiveUnattended()) t = 180;
    return t;
  }

  function policyMaxConsecutiveDenies() {
    const raw = hotApprovalPolicy.max_consecutive_denies_per_job ?? teamPolicy().max_consecutive_denies_per_job;
    const n = Number(raw);
    return Number.isInteger(n) && n >= 1 && n <= 10 ? n : 3;
  }

  function auditMirrorEnabled() {
    const v = hotApprovalPolicy.audit_file_mirror ?? teamPolicy().audit_file_mirror;
    return v !== false;
  }

  // Only non-empty arrays widen the audit meta, keeping legacy rows identical.
  function cleanupAuditMeta(targets) {
    return Array.isArray(targets) && targets.length > 0 ? { cleanup_targets: targets } : null;
  }

  function parseCleanupTargets(rawJson) {
    try {
      const parsed = JSON.parse(rawJson || "[]");
      return Array.isArray(parsed) ? parsed : [];
    } catch {
      return [];
    }
  }

  // Every approval-related decision lands in SQLite (`audit_log`) AND `audit.jsonl`.
  function auditApprovalDecision(entry = {}) {
    const e = {
      actor: entry.actor || "approver",
      action: entry.action || "approval_decision",
      target: entry.target || "",
      decision: entry.decision || "",
      rule: entry.rule || "",
      detail: entry.detail || "",
      mode: entry.mode ?? currentMode(),
      layer: entry.layer || "",
      risk: entry.risk || "",
      latency_ms: entry.latency_ms ?? null,
      meta: entry.meta || null,
    };
    try {
      store.recordAudit(e);
    } catch {}
    try {
      appendAuditMirror(
        absBus,
        {
          session_id: sessId,
          mode: e.mode,
          source: entry.source || "",
          member_id: entry.member_id || e.target || "",
          pane_id: entry.pane_id ?? null,
          kind: entry.kind || "",
          command: entry.command || "",
          target_path: entry.target_path || "",
          decision: e.decision,
          layer: e.layer,
          rule: e.rule,
          risk: e.risk,
          latency_ms: e.latency_ms,
          verified: entry.verified ?? null,
        },
        { auditFileMirror: auditMirrorEnabled() },
      );
    } catch {}
  }

  async function evaluateRequest(req) {
    const rules = getSessionRules();
    const evalRes = await approver.evaluate({ ...req, session_rules: rules });
    if (evalRes?.layer === "L2-session-allowlist") {
      const hit = rules.find((r) => r.pattern === evalRes.rule);
      if (hit) {
        try {
          store.bumpAllowlistHit(hit.id);
        } catch {}
      }
    }
    return evalRes;
  }

  function emitDaemonEvent(kind, entityType, entityId, payload) {
    try {
      store.withTx((emit) => emit(kind, entityType, String(entityId), payload || {}));
    } catch {}
  }

  // Circuit breaker: count consecutive AUTO denials per (member, current job).
  const denyStreak = new Map();
  const denyKey = (memberId, jobId) => `${memberId || ""}|${jobId || ""}`;
  function resetDenyStreak(memberId = null, jobId = null) {
    if (memberId == null) return denyStreak.clear();
    if (jobId == null) {
      for (const k of [...denyStreak.keys()]) if (k.startsWith(`${memberId}|`)) denyStreak.delete(k);
      return;
    }
    denyStreak.delete(denyKey(memberId, jobId));
  }

  function tripCircuitBreaker(memberId, jobId, redlineId, count) {
    resetDenyStreak(memberId, jobId);
    let tripped = false;
    try {
      const job = store.getJob(jobId);
      if (job && ["queued", "assigned", "running"].includes(job.state)) {
        store.completeJob(jobId, {
          status: "review",
          summary: `auto_denied_circuit_breaker:${redlineId || "unknown"}`,
        });
        tripped = true;
      }
    } catch {}
    try {
      store.sendMessage({
        thread_id: "approvals",
        from_id: "approver",
        to_id: "pm",
        kind: "wake",
        body: `[审批熔断] 成员 ${memberId} 在任务 ${jobId} 上连续 ${count} 次被自动拒绝（${redlineId || "unknown"}），已置 review 并释放工位，请人工介入。`,
      });
    } catch {}
    auditApprovalDecision({
      actor: "approver:circuit-breaker",
      action: "approval_circuit_breaker",
      target: memberId,
      member_id: memberId,
      decision: "review",
      rule: redlineId || "unknown",
      layer: "L0-circuit-breaker",
      risk: "high",
      detail: `job=${jobId} count=${count}`,
    });
    if (tripped) setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
  }

  function noteAutoDeny(memberId, redlineId = "") {
    if (!memberId) return;
    let jobId = null;
    try {
      jobId = store.getMember(memberId)?.current_job_id || null;
    } catch {}
    const key = denyKey(memberId, jobId);
    const n = (denyStreak.get(key) || 0) + 1;
    denyStreak.set(key, n);
    if (jobId && n >= policyMaxConsecutiveDenies()) tripCircuitBreaker(memberId, jobId, redlineId, n);
  }

  // Exact rebound protocol text (PM addendum §B.4); never silently drops the prompt.
  async function reboundDeniedApproval(row, { trigger, redlineId, reason }) {
    const suggestion = alternativeForRedline(redlineId);
    if (row?.source === "screen" && row?.pane_id != null && enablePebrel) {
      try {
        const stillAttention = await paneIsAttention(Number(row.pane_id));
        if (stillAttention !== false) {
          const seq = await readPaneSeqFromList(Number(row.pane_id));
          let screenText = "";
          try {
            const scr = await readPane(Number(row.pane_id), row.window_id, 60);
            screenText = String(scr?.result?.text || "");
          } catch {}
          if (/\[y\/n\]/i.test(screenText)) {
            // Classic `[y/n]` prompts need an explicit negative answer, not ESC.
            await sendKeyToPane(Number(row.pane_id), row.window_id, "n");
            await sendKeyToPane(Number(row.pane_id), row.window_id, "enter");
          } else {
            await sendKeyToPane(Number(row.pane_id), row.window_id, "escape");
          }
          await verifyPaneLeftAttention(Number(row.pane_id), row.window_id, seq, 1500);
        }
      } catch {}
    }
    const cmdPreview = String(row?.command || row?.target_path || "").replace(/\s+/g, " ").slice(0, 80);
    if (row?.member_id) {
      try {
        store.sendMessage({
          thread_id: "approvals",
          from_id: "approver",
          to_id: row.member_id,
          kind: "wake",
          body:
            `[审批自动拒绝 · ${redlineId || "approval"}] 命令 "${cmdPreview}" 已被本地安全红线拦截` +
            `（原因：${reason || "policy"}；触发：${trigger}）。请勿重试该高危命令。` +
            `推荐安全替代方案：${suggestion}。若任务确实依赖人工授权，请 team_send pm 报告阻塞并 job_complete(status="review") 释放工位。`,
        });
      } catch {}
    }
    return suggestion;
  }

  // Persist an escalate verdict; unattended redlines/fail-closed deny instantly (no pending).
  function escalateVerdict({ req, evalRes, fingerprint, latency_ms = null, source = "screen" }) {
    const redlineId = evalRes.redline_id || (evalRes.rule && evalRes.hard_deny ? evalRes.rule : "") || "";
    const suggestion = alternativeForRedline(redlineId);
    const instant =
      effectiveUnattended() &&
      (evalRes.hard_deny === true || Boolean(evalRes.redline_id) || evalRes.layer === "L2-fail-closed");
    if (instant) {
      noteAutoDeny(req.member_id, redlineId || evalRes.rule || "unattended_deny");
      auditApprovalDecision({
        actor: "approver:unattended",
        action: "approval_instant_deny",
        target: req.member_id || "",
        member_id: req.member_id,
        pane_id: req.pane_id,
        kind: req.kind,
        command: req.command,
        target_path: req.target_path,
        decision: "denied",
        rule: evalRes.rule || redlineId,
        layer: evalRes.layer,
        risk: evalRes.risk,
        latency_ms,
        source,
        detail: `redline=${redlineId}`,
        meta: cleanupAuditMeta(evalRes.cleanup_targets),
      });
      const reason = evalRes.summary_zh || evalRes.rule || "unattended_deny";
      // Fire-and-forget rebound (message + screen cancel); the row never exists in pending.
      Promise.resolve()
        .then(() =>
          reboundDeniedApproval(
            { source, pane_id: req.pane_id, window_id: req.window_id, member_id: req.member_id, command: req.command, target_path: req.target_path },
            { trigger: "unattended", redlineId, reason },
          ),
        )
        .catch(() => {});
      return {
        approval_id: null,
        denied: true,
        redline_id: redlineId,
        reason,
        suggestion_zh: suggestion,
        hard_deny: evalRes.hard_deny === true,
      };
    }
    const timeout = effectiveTimeoutSec();
    const pending = store.upsertPendingApproval({
      ...req,
      fingerprint: fingerprint || computeFingerprint(req),
      risk: evalRes.risk || "medium",
      summary_zh: evalRes.summary_zh || `待确认: ${(req.command || req.target_path || "").slice(0, 48)}`,
      escalated_at: new Date(nowFn()).toISOString(),
      timeout_sec: timeout > 0 ? timeout : null,
      suggestion_zh: suggestion,
      redline_id: redlineId,
      hard_deny: evalRes.hard_deny === true,
      ...(cleanupAuditMeta(evalRes.cleanup_targets)
        ? { cleanup_targets: evalRes.cleanup_targets }
        : {}),
    });
    return { approval_id: pending.id, denied: false, pending, redline_id: redlineId, suggestion_zh: suggestion };
  }

  async function sweepApprovals() {
    const timeout = effectiveTimeoutSec();
    if (!(timeout > 0)) return { ok: true, checked: 0, denied: 0, timeout_sec: 0 };
    const now = nowFn();
    const pending = store.listApprovals("pending");
    let denied = 0;
    for (const row of pending) {
      try {
        const base = Date.parse(row.escalated_at || row.created_at || "");
        if (!Number.isFinite(base)) continue;
        if (now < base + timeout * 1000) continue;
        const res = store.decideApprovalIfPending(row.id, {
          status: "denied",
          decided_by: "timeout",
          reason: `escalation_timeout>${timeout}s`,
        });
        if (!res?.ok) continue;
        denied += 1;
        const reason = res.row?.summary_zh || `超时 ${timeout}s 无人审批`;
        await reboundDeniedApproval(res.row, { trigger: "timeout", redlineId: res.row?.redline_id || "", reason });
        auditApprovalDecision({
          actor: "approver:timeout",
          action: "approval_timeout_deny",
          target: res.row?.member_id || "",
          member_id: res.row?.member_id,
          pane_id: res.row?.pane_id,
          kind: res.row?.kind,
          command: res.row?.command,
          target_path: res.row?.target_path,
          decision: "denied",
          rule: "escalation_timeout",
          layer: "L0-timeout",
          risk: "medium",
          source: res.row?.source || "",
          detail: `approval=${row.id} age>${timeout}s`,
        });
        noteAutoDeny(res.row?.member_id, res.row?.redline_id || "escalation_timeout");
      } catch (err) {
        try {
          store.recordAudit({
            actor: "approver:sweep",
            action: "approval_sweep_error",
            target: row.id,
            decision: "error",
            rule: "sweep_exception",
            detail: String(err?.message || err),
          });
        } catch {}
      }
    }
    return { ok: true, checked: pending.length, denied, timeout_sec: timeout };
  }

  function dismissPaneApprovals(paneId) {
    let dismissed = 0;
    for (const apr of store.listApprovals("pending")) {
      if (apr.source === "screen" && apr.pane_id != null && Number(apr.pane_id) === Number(paneId)) {
        try {
          store.decideApproval(apr.id, { status: "dismissed", decided_by: "daemon:auto-clear", reason: "pane_left_attention" });
          dismissed += 1;
        } catch {}
      }
    }
    return dismissed;
  }

  // Cascade newly allowed "similar" rules over the remaining pending queue.
  // Only rows whose (hard_deny-free) derivation matches the new rule may flip.
  function cascadeAllowlist(rule) {
    const ids = [];
    const rules = getSessionRules();
    for (const apr of store.listApprovals("pending")) {
      try {
        const req = {
          kind: apr.kind,
          command: apr.command,
          target_path: apr.target_path,
          member_id: apr.member_id,
          hard_deny: Number(apr.hard_deny) === 1,
        };
        if (req.hard_deny) continue;
        const matched = matchSessionAllowlist(req, null, rules);
        if (!matched || String(matched.id) !== String(rule?.id)) continue;
        const res = store.decideApprovalIfPending(apr.id, {
          status: "allowed",
          decided_by: "session-allowlist:cascade",
          reason: `rule=${rule.pattern}`,
        });
        if (res?.ok) {
          ids.push(apr.id);
          auditApprovalDecision({
            actor: "approver:cascade",
            action: "approval_cascade_allow",
            target: apr.member_id || "",
            member_id: apr.member_id,
            pane_id: apr.pane_id,
            kind: apr.kind,
            command: apr.command,
            target_path: apr.target_path,
            decision: "allowed",
            rule: rule.pattern,
            layer: "L2-session-allowlist",
            risk: apr.risk || "medium",
            source: apr.source || "",
            detail: `cascade_of=${apr.id}`,
          });
        }
      } catch {}
    }
    return ids;
  }

  function approvalConfigPayload() {
    const cfg = approver.getConfig();
    const timeout = effectiveTimeoutSec();
    const paneId = readApproverPaneId();
    let bridgeStat = null;
    try {
      bridgeStat = attention.bridge_status();
    } catch {}
    const bridgeStats = {
      connected: Boolean(bridgeStat?.connected),
      stale: Boolean(bridgeStat?.stale),
      last_revision_at: Number(bridgeStat?.last_revision_at) || 0,
    };
    return {
      ok: true,
      mode: cfg.mode,
      approval_mode: cfg.mode,
      mode_source: modeInit.source,
      policy: cfg.policy,
      approval_policy: cfg.policy,
      config: { mode: cfg.mode, policy: cfg.policy },
      escalation: {
        timeout_sec: timeout,
        unattended_mode: effectiveUnattended(),
        effective_sec: timeout,
        timeout_action: "deny",
      },
      session_id: sessId,
      conpty_pane_id: cfg.mode === "smart" ? paneId : null,
      stats: { ...(cfg.stats || {}), attention: { bridge: bridgeStats } },
    };
  }

  // Leaving `smart` disposes the approver Tab without touching guard_spec/HTTP config.
  // State machine: single-pane tab -> close; multi-pane tab -> park; failures -> parked.
  async function disposeApproverPane(targetMode) {
    if (targetMode === "smart") {
      if (enablePebrel && readApproverPaneId() == null) {
        setImmediate(() => {
          try {
            ensureApproverTab({
              root: absRoot,
              bus: absBus,
              group: approverRestartGroup(),
              spec: approverRestartSpec(),
            });
          } catch (err) {
            console.warn(`[orch-daemon] ensureApproverTab(smart): ${err?.message || err}`);
          }
        });
        return { action: "launch_scheduled", pane_id: null };
      }
      return { action: "kept", pane_id: readApproverPaneId() };
    }
    const paneId = readApproverPaneId();
    try {
      const cfg = JSON.parse(fs.readFileSync(approverCfgPath, "utf8").replace(/^\uFEFF/, ""));
      cfg.conpty_pane_id = null;
      fs.writeFileSync(approverCfgPath, JSON.stringify(cfg, null, 2));
    } catch {}
    try {
      store.upsertMember({ id: approverId(), state: "offline", pane_id: null, window_id: null });
    } catch {}
    if (paneId == null) return { action: "none", pane_id: null };
    const deadline = Date.now() + 2000;
    while (conptyInFlight > 0 && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 100));
    }
    if (!enablePebrel) return { action: "offline", pane_id: paneId };
    let windowId = null;
    let windowPaneCount = 0;
    try {
      const pr = await listPanes();
      for (const p of pr?.result?.panes || []) {
        if (Number(p.pane_id) === Number(paneId)) windowId = p.window_id ?? null;
      }
      if (windowId != null) {
        windowPaneCount = (pr?.result?.panes || []).filter((p) => Number(p.window_id) === Number(windowId)).length;
      }
    } catch {}
    if (windowId != null && windowPaneCount > 1) {
      return { action: "multi_pane_tab_preserved", pane_id: paneId, window_id: windowId };
    }
    try {
      const closeFn = pebrelTabCloseFn || null;
      if (typeof closeFn === "function") {
        const r = await invokePaneFn(closeFn, paneId, windowId);
        if (r?.ok !== false) return { action: "closed", pane_id: paneId, window_id: windowId };
      }
    } catch {}
    return { action: "close_failed_parked", pane_id: paneId, window_id: windowId };
  }

  // P16-4a fake-connection watchdog: a stale bridge re-enables the legacy pane scan
  // (reconcile round right away) and both transitions land on the dual audit channel.
  function onAttentionBridgeStale(evt = {}) {
    if (evt.stale === true) {
      auditApprovalDecision({
        actor: "daemon:attention-watchdog",
        action: "attention_bridge_stale",
        decision: "stale",
        rule: "attention_bridge_stale",
        layer: "L1-bridge-watchdog",
        source: "bridge",
        detail: `no revision advance for >=${evt.stale_after_ms ?? "?"}ms (last_revision=${evt.lastRevision ?? 0})`,
        meta: { last_revision: evt.lastRevision ?? 0, stale_after_ms: evt.stale_after_ms ?? null },
      });
      setImmediate(() => reconcile({ scanPanes: true }).catch(() => {}));
      return;
    }
    if (evt.connected === true) {
      auditApprovalDecision({
        actor: "daemon:attention-watchdog",
        action: "attention_bridge_recovered",
        decision: "recovered",
        rule: "attention_bridge_recovered",
        layer: "L1-bridge-watchdog",
        source: "bridge",
        detail: `${evt.reason || "revision"} resumed (last_revision=${evt.lastRevision ?? 0})`,
        meta: { last_revision: evt.lastRevision ?? 0, reason: evt.reason || null },
      });
    }
  }

  // ---------------- Attention fast path (PebrelEventBridge + AttentionDispatcher) ----------------
  const attention = {
    enabled: Boolean(enablePebrel),
    bridge: null,
    dispatcher: null,
    bridge_status: () => ({ connected: false, stale: false, stale_since: null, lastRevision: 0, last_revision_at: 0, reconnectAttempt: 0 }),
  };
  if (attention.enabled) {
    attention.dispatcher = new AttentionDispatcher({
      paneRead: (paneId, windowId, lines) => readPane(paneId, windowId, lines),
      sendKey: (paneId, windowId, key) => sendKeyToPane(paneId, windowId, key),
      verifyLeftAttention: (paneId, windowId, beforeSeq, timeoutMs) =>
        verifyPaneLeftAttention(paneId, windowId, beforeSeq, timeoutMs),
      readPaneSeq: (paneId) => readPaneSeqFromList(paneId),
      evaluate: ({ req }) => evaluateRequest(req),
      onVerdict: async (verdict, pane, ctx) => {
        const { req, fp, verified, latency_ms, member } = ctx || {};
        if (!req) return;
        if (verdict.decision === "allow") {
          resetDenyStreak(req.member_id);
          auditApprovalDecision({
            actor: `approver:${verdict.layer}`,
            action: "auto_allow",
            target: req.member_id || "",
            member_id: req.member_id,
            pane_id: req.pane_id,
            kind: req.kind,
            command: req.command,
            target_path: req.target_path,
            decision: "allowed",
            rule: verdict.rule,
            layer: verdict.layer,
            risk: verdict.risk,
            latency_ms,
            verified,
            source: "screen",
            detail: `${req.command || req.target_path || req.kind} verified=${verified}`,
          });
          try {
            store.touchMemberActivity?.(req.member_id, new Date(nowFn()).toISOString());
          } catch {}
          return;
        }
        await escalateVerdict({ req, evalRes: verdict, fingerprint: fp, latency_ms, source: "screen" });
        void member;
      },
      onPaneLeftAttention: ({ pane_id }) => dismissPaneApprovals(pane_id),
      getMembers: () =>
        store
          .listMembers()
          .filter((m) => m.pane_id != null && !m.is_coordinator && m.id !== "lead" && !/^(?:ceo|主控)$/i.test(String(m.role || ""))),
      debounceMs: Number(process.env.ORCH_ATTENTION_DEBOUNCE_MS) || undefined,
      setTimer,
      clearTimer,
      nowFn,
    });
    attention.bridge = new PebrelEventBridge({
      spawnFn: pebrelSubscribeFn || spawn,
      getPebrelCli,
      onPaneSnapshot: (paneMap) => {
        rememberPaneSnapshot(paneMap);
        attention.dispatcher.onPaneSnapshot(paneMap);
        try {
          engine?.onPaneSnapshot(paneMap);
        } catch {}
      },
      onScheduleReconcile: () => {
        setImmediate(() => reconcile({ scanPanes: false }).catch(() => {}));
      },
      onFallbackPoll: () => reconcile({ scanPanes: true }),
      onStatus: () => {},
      onStaleChange: onAttentionBridgeStale,
      ...(attentionStaleMs != null ? { staleAfterMs: attentionStaleMs } : {}),
      setTimer,
      clearTimer,
      nowFn,
      ...(jitterFn ? { jitterFn } : {}),
    });
    attention.bridge_status = () => attention.bridge.status;
  }

  // ---------------- P26: native recovery engine + companion scripts ----------------
  // Wiring only; all logic lives in recovery-engine.mjs / script-runner.mjs (P26-2/P26-3).
  let latestPaneById = new Map();
  function rememberPaneSnapshot(paneMap) {
    if (!paneMap) return;
    const panes = Array.isArray(paneMap)
      ? paneMap
      : paneMap instanceof Map
        ? [...paneMap.values()]
        : Array.isArray(paneMap.panes)
          ? paneMap.panes
          : Object.values(paneMap);
    const next = new Map();
    for (const p of panes) {
      const pid = Number(p?.pane_id);
      if (Number.isFinite(pid)) next.set(pid, p);
    }
    if (next.size > 0) latestPaneById = next;
  }

  function readTeamFile() {
    try {
      return JSON.parse(fs.readFileSync(path.join(absBus, "team.json"), "utf8").replace(/^\uFEFF/, ""));
    } catch {
      return null;
    }
  }

  function emitDaemonEvent(kind, entityType, entityId, payload) {
    try {
      store.withTx((emit) => {
        emit(kind, entityType, String(entityId ?? ""), payload || {});
        return null;
      });
    } catch {}
  }

  // Daemon-level member cooldown after a `requeue` circuit trip (no schema change).
  const memberCooldownUntil = new Map(); // member_id -> epoch ms
  function isMemberCooling(memberId) {
    const until = memberCooldownUntil.get(String(memberId));
    if (!until) return false;
    if (until > nowFn()) return true;
    memberCooldownUntil.delete(String(memberId));
    return false;
  }

  function recoveryAlertTargets() {
    return ["pm", "lead"].filter((id) => Boolean(store.getMember(id)));
  }

  async function handleRecoveryCircuit(info) {
    const tail = info.tail_snippet ? `\n尾屏摘录: ${String(info.tail_snippet).slice(0, 300)}` : "";
    const body =
      `[自愈熔断] job=${info.job_id} member=${info.member_id} ` +
      `category=${info.category} rule=${info.rule_id} reason=${info.tripped_reason}` +
      `${tail}\n建议: 由 PM 决定重试/换模型/改派，或 POST /recovery/reset 重置熔断。`;
    for (const to of recoveryAlertTargets()) {
      try {
        store.sendMessage({ thread_id: "general", from_id: "daemon:recovery", to_id: to, kind: "alert", body });
      } catch {}
    }
    if (info.mode !== "requeue") return;
    // Lossless requeue: free the seat's running job (never bump rework_count) and bench it for 300s.
    memberCooldownUntil.set(String(info.member_id), nowFn() + 300_000);
    try {
      store.withTx((emit) => {
        const row = store.db
          .prepare("SELECT id FROM jobs WHERE id = ? AND state IN ('assigned','running')")
          .get(String(info.job_id));
        if (!row) return null;
        const ts = new Date(nowFn()).toISOString();
        store.db
          .prepare("UPDATE jobs SET state='queued', assigned_to=NULL, assigned_at=NULL, lease_expires_at=NULL, updated_at=? WHERE id=?")
          .run(ts, row.id);
        store.db
          .prepare("UPDATE members SET current_job_id=NULL, state='idle', updated_at=? WHERE id=? AND current_job_id=?")
          .run(ts, String(info.member_id), row.id);
        emit("job.requeued", "job", row.id, { job_id: row.id, reason: "recovery_circuit_requeue" });
        return null;
      });
    } catch {}
    setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
  }

  function clearRecoveryForJob(jobId) {
    try {
      engine?.reset({ jobId: String(jobId) });
    } catch {}
    try {
      store.clearRecoveryForJob(jobId);
    } catch {}
  }

  // Engine-held slot state -> SSE kinds (spec §5.4).
  const RECOVERY_ACTION_KIND = {
    scheduled: "recovery.scheduled",
    injected: "recovery.injected",
    circuit_open: "recovery.circuit_open",
    reset: "recovery.reset",
    ignore: "recovery.detected",
  };

  let engine = null;
  {
    const fromTeam = readTeamFile()?.recovery_policy;
    const checked = validateRecoveryPolicy(fromTeam || {});
    const policy = checked.ok ? checked.policy : validateRecoveryPolicy({}).policy;
    engine = new RecoveryEngine({
      policy,
      readPane: async (paneId, windowId, lines) => {
        const r = await readPane(paneId, windowId, lines);
        return r?.result?.text || "";
      },
      sendToPane: (paneId, windowId, text) => sendToPane(paneId, windowId, text),
      getJob: (id) => store.getJob(id),
      getMember: (id) => store.getMember(id),
      hasPendingAsk: (memberId, windowMs) => {
        const since = new Date(nowFn() - (Number(windowMs) || 300_000)).toISOString();
        const row = store.db
          .prepare(
            `SELECT 1 AS hit FROM messages m
              WHERE m.from_id = ? AND m.kind = 'ask' AND m.created_at >= ?
                AND NOT EXISTS (SELECT 1 FROM messages r WHERE r.reply_to = m.id)
              LIMIT 1`,
          )
          .get(String(memberId), since);
        return Boolean(row);
      },
      hasPendingApproval: (paneId, memberId) =>
        store
          .listApprovals("pending")
          .some(
            (a) =>
              (paneId != null && Number(a.pane_id) === Number(paneId)) ||
              (memberId && String(a.member_id) === String(memberId)),
          ),
      onEvent: (evt) => {
        try {
          store.insertRecoveryEvent(evt);
        } catch {}
        const kind = RECOVERY_ACTION_KIND[evt.action] || "recovery.detected";
        emitDaemonEvent(kind, "recovery", evt.job_id, evt);
      },
      onStateChange: (row) => {
        try {
          store.upsertRecoveryState(row);
        } catch {}
      },
      onCircuitOpen: (info) => handleRecoveryCircuit(info),
      now: () => nowFn(),
      setTimer,
      clearTimer,
    });
  }

  // Fallback signal source: 5s tick over the last daemon pane snapshot. When the
  // P16 bridge is down/stale we refresh the snapshot ourselves so recovery stays live.
  async function recoveryTick() {
    if (!enablePebrel) return;
    const stat = attention.bridge?.status;
    if (!stat || !stat.connected || stat.stale) {
      try {
        const pr = await listPanes();
        if (pr?.ok) rememberPaneSnapshot(pr.result?.panes || []);
      } catch {}
    }
    try {
      engine?.tick(latestPaneById);
    } catch {}
  }
  const recoveryTimer = setInterval(() => {
    recoveryTick().catch(() => {});
  }, 5000);
  recoveryTimer.unref?.();

  // Companion scripts supervisor is instantiated after `listen` (needs baseUrl/token).
  let scriptSupervisor = null;
  function scriptEventKind(evt) {
    switch (evt?.type) {
      case "script.exited":
        return evt.status === "crashed" || evt.status === "timed_out" ? "script.crashed" : null;
      case "script.started":
      case "script.stopped":
      case "script.triggered":
      case "script.circuit_open":
      case "script.updated":
      case "script.deleted":
        return evt.type;
      default:
        return null;
    }
  }
  function onScriptEvent(evt) {
    const kind = scriptEventKind(evt);
    if (kind) emitDaemonEvent(kind, "script", evt.script_id || "", evt);
    if (evt?.type === "script.triggered" && evt.notify_pm === true) {
      const body =
        `[脚本告警] ${evt.script_id} severity=${evt.severity || "info"} ` +
        `${String(evt.summary || "").slice(0, 500)} (triggered ${evt.trigger_count ?? "?"}/h)`;
      for (const to of recoveryAlertTargets()) {
        try {
          store.sendMessage({ thread_id: "general", from_id: `script:${evt.script_id}`, to_id: to, kind: "alert", body });
        } catch {}
      }
    }
  }

  function persistRecoveryPolicy(policy) {
    let doc = readTeamFile();
    if (!doc || typeof doc !== "object" || Array.isArray(doc)) doc = {};
    doc.recovery_policy = policy;
    doc.updated_at = new Date(nowFn()).toISOString();
    writeFileAtomicMode(path.join(absBus, "team.json"), JSON.stringify(doc, null, 2) + "\n", 0o644);
  }

  function asEnabledFlag(raw) {
    if (raw === undefined || raw === null) return true;
    if (raw === false || raw === 0) return false;
    return !/^(?:false|0|no|off)$/i.test(String(raw).trim());
  }

  async function handleRecoveryRoute(req, res, url) {
    const p = url.pathname;
    if (req.method === "GET" && p === "/recovery/config") {
      return sendJson(res, 200, {
        ok: true,
        policy: engine.policy,
        summary: store.getRecoverySummary({ enabled: engine.policy.enabled }),
        members_override: engine.policy.disabled_members,
      });
    }
    if ((req.method === "PUT" && p === "/recovery/config") || (req.method === "POST" && p === "/recovery/toggle")) {
      const body = await readJsonBody(req);
      const patch = p === "/recovery/toggle" ? { enabled: asEnabledFlag(body.enabled) } : body || {};
      const checked = validateRecoveryPolicy({ ...engine.policy, ...patch });
      if (!checked.ok) {
        return sendJson(res, 400, { ok: false, error: "invalid_recovery_policy", detail: checked.error });
      }
      engine.configure(checked.policy);
      persistRecoveryPolicy(engine.policy);
      emitDaemonEvent("recovery.config_updated", "recovery", "config", {
        policy: engine.policy,
        at: new Date(nowFn()).toISOString(),
      });
      return sendJson(res, 200, { ok: true, policy: engine.policy });
    }
    const memberToggle = p.match(/^\/recovery\/members\/([^/]+)\/toggle$/);
    if (req.method === "POST" && memberToggle) {
      const mid = decodeURIComponent(memberToggle[1]);
      if (!store.getMember(mid)) return sendJson(res, 404, { ok: false, error: "member_not_found" });
      const body = await readJsonBody(req);
      const enabled = asEnabledFlag(body.enabled);
      const disabled = new Set(engine.policy.disabled_members || []);
      if (enabled) disabled.delete(mid);
      else disabled.add(mid);
      const checked = validateRecoveryPolicy({ ...engine.policy, disabled_members: [...disabled] });
      if (!checked.ok) return sendJson(res, 400, { ok: false, error: "invalid_recovery_policy", detail: checked.error });
      engine.configure(checked.policy);
      persistRecoveryPolicy(engine.policy);
      emitDaemonEvent("recovery.config_updated", "recovery", mid, {
        policy: engine.policy,
        member_id: mid,
        enabled,
      });
      return sendJson(res, 200, {
        ok: true,
        member_id: mid,
        enabled,
        disabled_members: [...(engine.policy.disabled_members || [])],
      });
    }
    if (req.method === "GET" && p === "/recovery/state") {
      const state = url.searchParams.get("state") || undefined;
      return sendJson(res, 200, {
        ok: true,
        states: store.listRecoveryState({ state }),
        summary: store.getRecoverySummary({ enabled: engine.policy.enabled }),
      });
    }
    if (req.method === "GET" && p === "/recovery/events") {
      return sendJson(res, 200, {
        ok: true,
        events: store.listRecoveryEvents({
          limit: url.searchParams.get("limit") || undefined,
          jobId: url.searchParams.get("job_id") || undefined,
          memberId: url.searchParams.get("member_id") || undefined,
          category: url.searchParams.get("category") || undefined,
        }),
      });
    }
    if (req.method === "POST" && p === "/recovery/reset") {
      const body = await readJsonBody(req);
      const jobId = body.job_id != null ? String(body.job_id) : null;
      const memberId = body.member_id != null ? String(body.member_id) : null;
      const all = body.all === true;
      if (!all && !jobId && !memberId) return sendJson(res, 400, { ok: false, error: "reset_target_required" });
      const engineCount = engine.reset({ jobId, memberId, all, resumeNow: body.resume_now === true });
      const dbCount = store.resetRecoveryState({ jobId, memberId, all, resumeNow: body.resume_now === true });
      emitDaemonEvent("recovery.reset", "recovery", jobId || memberId || "all", {
        job_id: jobId,
        member_id: memberId,
        all,
        count: Math.max(engineCount, dbCount),
      });
      return sendJson(res, 200, {
        ok: true,
        reset_count: Math.max(engineCount, dbCount),
        states: store.listRecoveryState({}),
      });
    }
    return sendJson(res, 404, { ok: false, error: `not_found:${p}` });
  }

  function mapScriptError(err) {
    const code = String(err?.code || "");
    const table = {
      script_not_found: [404, "script_not_found"],
      script_id_taken: [409, "script_exists"],
      too_many_scripts: [400, "script_limit_reached"],
      circuit_open: [409, "script_circuit_open"],
      script_disabled: [409, "script_disabled"],
      max_concurrent: [409, "script_concurrency_limit"],
      spawn_failed: [502, "script_spawn_failed"],
    };
    if (table[code]) {
      const [status, mapped] = table[code];
      return { status, body: { ok: false, error: mapped, ...(mapped !== code ? { detail: code } : {}) } };
    }
    const invalidCodes = new Set([
      "script_id_required", "invalid_id", "invalid_entry", "entry_missing", "invalid_runtime",
      "invalid_mode", "invalid_args", "invalid_env", "forbidden_env", "out_of_range",
      "invalid_timeout", "invalid_backoff", "invalid_restart_policy", "template_not_found",
      "path_escape", "unsupported_entry", "runtime_mismatch", "unsupported_runtime",
      "powershell_not_found", "bash_not_found",
    ]);
    if (invalidCodes.has(code)) return { status: 400, body: { ok: false, error: "invalid_script", detail: code } };
    return {
      status: Number(err?.status) || 400,
      body: { ok: false, error: code || String(err?.message || err) },
    };
  }

  async function handleScriptsRoute(req, res, url) {
    if (!scriptSupervisor) return sendJson(res, 503, { ok: false, error: "scripts_unavailable" });
    const p = url.pathname;
    const method = req.method;
    try {
      if (method === "GET" && p === "/scripts") {
        const scripts = scriptSupervisor.list();
        const summary = {
          total: scripts.length,
          running: scripts.filter((s) => s.running).length,
          circuit_open: scripts.filter((s) => s.circuit_open).length,
          stopped: scripts.filter((s) => !s.running && !s.circuit_open).length,
        };
        return sendJson(res, 200, { ok: true, scripts, summary, dir: path.join(absBus, "scripts") });
      }
      if (method === "GET" && p === "/scripts/templates") {
        const templates = SCRIPT_TEMPLATES.map((t) => ({
          id: t.id,
          name: t.name,
          description: t.description,
          default_entry: t.default_entry,
          runtime: t.runtime,
          mode: t.mode,
          defaults: t.defaults,
          source: t.files?.[t.default_entry] ?? Object.values(t.files || {})[0] ?? "",
        }));
        return sendJson(res, 200, { ok: true, templates });
      }
      if (method === "POST" && p === "/scripts/reload") {
        await readJsonBody(req).catch(() => ({}));
        const out = await scriptSupervisor.reload();
        return sendJson(res, 200, { ok: true, loaded: scriptSupervisor.list().length, ...out });
      }
      if (method === "POST" && p === "/scripts") {
        const body = await readJsonBody(req);
        const created = await scriptSupervisor.create(body);
        let run = null;
        if (body.start_now === true) {
          const started = await scriptSupervisor.start(created.id);
          run = started.run;
        }
        return sendJson(res, 200, { ok: true, script: scriptSupervisor.get(created.id) || created, ...(run ? { run } : {}) });
      }
      const logsMatch = p.match(/^\/scripts\/([^/]+)\/logs$/);
      if (method === "GET" && logsMatch) {
        const id = decodeURIComponent(logsMatch[1]);
        const out = scriptSupervisor.getLogs(id, {
          lines: Number(url.searchParams.get("lines") || 200),
          sinceSeq: Number(url.searchParams.get("since_seq") || 0),
        });
        return sendJson(res, 200, {
          ok: true,
          script_id: out.script_id,
          lines: out.lines,
          latest_seq: out.last_seq,
          log_path: scriptSupervisor.logPathFor(id),
        });
      }
      const actionMatch = p.match(/^\/scripts\/([^/]+)\/(start|stop|restart|reset|trigger)$/);
      if (method === "POST" && actionMatch) {
        const id = decodeURIComponent(actionMatch[1]);
        const action = actionMatch[2];
        let body = {};
        if (action === "trigger" || action === "reset") body = await readJsonBody(req);
        if (action === "start") {
          const out = await scriptSupervisor.start(id);
          return sendJson(res, 200, {
            ok: true,
            script: scriptSupervisor.get(id),
            run: out.run,
            already_running: Boolean(out.already_running),
          });
        }
        if (action === "stop") {
          const out = await scriptSupervisor.stop(id);
          return sendJson(res, 200, { ok: true, script: scriptSupervisor.get(id), stopped: out.stopped });
        }
        if (action === "restart") {
          const out = await scriptSupervisor.restart(id);
          return sendJson(res, 200, { ok: true, script: scriptSupervisor.get(id), run: out.run });
        }
        if (action === "reset") {
          await scriptSupervisor.reset(id, { startNow: body.start_now === true });
          return sendJson(res, 200, { ok: true, script: scriptSupervisor.get(id) });
        }
        const out = await scriptSupervisor.trigger(id, body, { source: "api" });
        const script = scriptSupervisor.get(id);
        return sendJson(res, 200, {
          ok: true,
          accepted: !out.suppressed,
          reason: out.suppressed || null,
          trigger_count: out.trigger_count ?? script?.trigger_count ?? 0,
          circuit_open: Boolean(script?.circuit_open),
        });
      }
      const idMatch = p.match(/^\/scripts\/([^/]+)$/);
      if (idMatch) {
        const id = decodeURIComponent(idMatch[1]);
        if (method === "GET") {
          const script = scriptSupervisor.get(id);
          if (!script) return sendJson(res, 404, { ok: false, error: "script_not_found" });
          let source = null;
          if (url.searchParams.get("include_source") === "1") {
            try {
              source = fs.readFileSync(path.join(absBus, "scripts", script.entry), "utf8");
            } catch {}
          }
          return sendJson(res, 200, { ok: true, script, source, runs: store.listScriptRuns(id, { limit: 10 }) });
        }
        if (method === "PATCH") {
          const body = await readJsonBody(req);
          const wasRunning = Boolean(scriptSupervisor.get(id)?.running);
          await scriptSupervisor.update(id, body);
          const script = scriptSupervisor.get(id);
          return sendJson(res, 200, { ok: true, script, restarted: wasRunning && Boolean(script?.running) });
        }
        if (method === "DELETE") {
          const deleteFile = url.searchParams.get("delete_file") === "1";
          await scriptSupervisor.remove(id, { deleteFile });
          return sendJson(res, 200, { ok: true, deleted: true, file_deleted: deleteFile });
        }
      }
      return sendJson(res, 404, { ok: false, error: `not_found:${p}` });
    } catch (err) {
      const mapped = mapScriptError(err);
      return sendJson(res, mapped.status, mapped.body);
    }
  }

  // SSE clients
  const sseClients = new Set();
  const unsubEvents = store.onEvent((ev) => {
    const payload = `id: ${ev.seq}\nevent: ${ev.kind}\ndata: ${JSON.stringify(ev)}\n\n`;
    for (const res of sseClients) {
      try {
        res.write(payload);
      } catch {
        sseClients.delete(res);
      }
    }
  });

  // ---------------- Memory wiring (spec §2.4 / §3 / §5) ----------------
  // Read-only use of db.mjs/memory.mjs/gc.mjs; all gating lives here in the daemon.
  const memoryAllowedRoots = [absRoot, absBus, path.dirname(absRoot)];

  function isCurator(actorId) {
    const id = String(actorId || "").trim();
    if (!id) return false;
    const lower = id.toLowerCase();
    if (lower === "pm" || lower === "lead" || lower === "ceo") return true;
    const member = store.getMember(id);
    if (!member) return false;
    if (member.is_coordinator) return true;
    return /^(?:pm|ceo|lead|主控|产研主管|产品经理)$/i.test(String(member.role || "").trim());
  }

  function memoryForbidden(action, actorId, target = "") {
    try {
      store.recordAudit({
        actor: String(actorId || "unknown"),
        action,
        target,
        decision: "denied",
        rule: "curation_forbidden",
      });
    } catch {}
    return Object.assign(new Error("curation_forbidden"), { code: "curation_forbidden", status: 403 });
  }

  function skeletonUpdatedAt(filePath) {
    try {
      return new Date(fs.statSync(filePath).mtimeMs).toISOString();
    } catch {
      return null;
    }
  }

  function publicMatchedMemory(m) {
    return {
      id: m.id,
      scope: m.scope,
      role: m.role,
      title: m.title,
      rule: m.rule,
      status: m.status,
      score: m.score,
      matched_by: m.matched_by,
    };
  }

  // Per-job hit dedupe: one memory hit counts at most once per job (LRU, 500 jobs).
  const memoryHitCache = new Map();
  function rememberJobHits(jobId, ids) {
    const key = String(jobId || "");
    if (!key || !Array.isArray(ids) || ids.length === 0) return [];
    const seen = memoryHitCache.get(key) || new Set();
    const fresh = [];
    for (const id of ids) {
      if (!id || seen.has(id)) continue;
      seen.add(id);
      fresh.push(id);
    }
    memoryHitCache.delete(key);
    memoryHitCache.set(key, seen);
    while (memoryHitCache.size > 500) memoryHitCache.delete(memoryHitCache.keys().next().value);
    if (fresh.length > 0) {
      try {
        store.recordMemoryHits(fresh);
      } catch {}
    }
    return fresh;
  }

  // Enrich an inbox package with active team memories matched against the first
  // actionable job's title/summary/brief head. Injection stays <= MAX_INJECTION_CHARS.
  function enrichInboxWithMemories(memberId, pkg) {
    const jobs = Array.isArray(pkg?.jobs) ? pkg.jobs : [];
    const job = jobs.find((j) => j.state === "assigned") || jobs.find((j) => j.state === "running") || jobs[0];
    if (!job) return { memories: [], memory_hint: "" };
    let role = normalizeRole(job.role || "");
    if (!role) role = normalizeRole(store.getMember(memberId)?.role || "");
    let signals;
    try {
      signals = extractJobContextSignals(
        { title: job.title, summary: job.summary, role, brief_path: job.brief_path },
        memoryAllowedRoots,
      );
    } catch {
      signals = { role, filePaths: [], commands: [], text: `${job.title || ""}\n${job.summary || ""}` };
    }
    let matches = [];
    try {
      matches = store.matchMemories({
        role: role || signals.role || "",
        queryText: signals.text || "",
        filePaths: signals.filePaths || [],
        commands: signals.commands || [],
        limit: 3,
      });
    } catch {
      matches = [];
    }
    if (matches.length > 0) rememberJobHits(job.id, matches.map((m) => m.id));
    return {
      memories: matches.map(publicMatchedMemory),
      memory_hint: formatMemoryInjection(matches, { maxChars: MAX_INJECTION_CHARS }),
    };
  }

  function inferMemoryScope(job) {
    const hay = `${job?.brief_path || ""} ${job?.title || ""}`;
    if (/(?:^|[\\/])v2(?:[\\/]|$)/i.test(hay) || /^v2[\\/]/i.test(hay)) return "module:v2";
    return "project";
  }

  // Rework reasons are captured as candidate memories (never auto-active).
  function buildReworkCandidate(job, reason) {
    const cleanReason = String(reason || "").trim();
    if (cleanReason.length < 12) return null;
    const role = normalizeRole(job.role || "");
    let signals;
    try {
      signals = extractJobContextSignals(
        { title: job.title, summary: cleanReason, role },
        memoryAllowedRoots,
      );
    } catch {
      signals = { filePaths: [], commands: [] };
    }
    const triggers = [];
    const push = (t) => {
      if (t && triggers.length < 5 && !triggers.includes(t)) triggers.push(t);
    };
    for (const p of signals.filePaths || []) push(`path:${p}`);
    for (const c of signals.commands || []) push(`cmd:${c}`);
    if (triggers.length < 5) {
      for (const tok of tokenizeForSearchList(`${job.title || ""} ${cleanReason}`)) {
        if (triggers.length >= 5) break;
        if (/^[0-9]+$/.test(tok)) continue;
        push(`kw:${tok}`);
      }
    }
    return {
      scope: inferMemoryScope(job),
      role: role || "*",
      triggers,
      title: `[返工] ${String(job.title || "").slice(0, 48)}`,
      rule: cleanReason.slice(0, 240),
      rationale: `返工原因（job ${job.id}）`,
      source_run: job.run_id || null,
      source_job: job.id || null,
      proposed_by: "system:rework",
      status: "candidate",
    };
  }

  function captureReworkMemory(job, reason, autoMemory) {
    if (autoMemory === false) return { memory_skipped: "auto_memory_disabled" };
    const input = buildReworkCandidate(job, reason);
    if (!input) return { memory_skipped: "reason_too_short" };
    try {
      const created = store.createMemory(input, { secrets: [token], actor: "system:rework" });
      return { memory: created.memory, memory_deduplicated: Boolean(created.deduplicated) };
    } catch (err) {
      return { memory_error: err?.code || String(err?.message || err) };
    }
  }

  // run.finished => one distillation reminder to pm per run (idempotent in-process).
  const distillNotified = new Set();
  function maybeNotifyRunDistill(runId) {
    const id = String(runId || "").trim();
    if (!id || distillNotified.has(id)) return;
    let run = null;
    try {
      run = store.getRun(id);
    } catch {}
    if (!run || run.distilled_at) {
      distillNotified.add(id);
      return;
    }
    const candidateCount = Number(
      store.db.prepare("SELECT COUNT(*) AS c FROM memories WHERE status = 'candidate'").get()?.c || 0,
    );
    const reworkCount = Number(
      store.db.prepare("SELECT COALESCE(SUM(rework_count), 0) AS c FROM jobs WHERE run_id = ?").get(id)?.c || 0,
    );
    if (candidateCount === 0 && reworkCount === 0) {
      distillNotified.add(id);
      return;
    }
    distillNotified.add(id);
    try {
      store.sendMessage({
        thread_id: `run:${id}`,
        from_id: "system",
        to_id: "pm",
        kind: "system",
        body: `[记忆蒸馏提醒] Run ${id} 已完结（候选经验 ${candidateCount} 条，返工 ${reworkCount} 次）。请调用 memory_list(status="candidate") 审核蒸馏并按需更新 MEMORY.md，完成后调用 run_distill(run_id) 解锁 orch gc。`,
      });
    } catch {}
  }

  const unsubDistill = store.onEvent((ev) => {
    if (ev?.kind !== "run.finished") return;
    try {
      maybeNotifyRunDistill(ev.entity_id);
    } catch {}
  });

  function pickMemoryListArgs(src) {
    const out = {};
    for (const key of ["status", "role", "scope", "q", "stale_days", "limit"]) {
      if (src && src[key] !== undefined && src[key] !== null) out[key] = src[key];
    }
    return out;
  }

  function pickGcPolicy(src) {
    const out = {};
    for (const key of [
      "keep_runs",
      "min_age_hours",
      "include_v1",
      "archive",
      "prune_db",
      "vacuum",
      "force_undistilled",
      "prune_archive_days",
      "log_max_bytes",
      "log_min_age_days",
      "archive_max_log_bytes",
      "prune_worktrees",
    ]) {
      if (src && src[key] !== undefined && src[key] !== null) out[key] = src[key];
    }
    return out;
  }

  // P22-5 member-remove: release the pane first (Windows handle order), then
  // reclaim the member worktree in safe mode — dirty/unmerged slots are kept.
  async function releaseMemberPane(member) {
    const paneId = Number(member?.pane_id);
    if (!enablePebrel || !Number.isInteger(paneId) || paneId <= 0) return { skipped: true };
    try {
      await sendKeyToPane(paneId, member.window_id, "c");
    } catch {}
    await new Promise((r) => setTimeout(r, 700));
    const args = ["pane", "close", String(paneId)];
    if (member.window_id != null) args.push("--window", String(member.window_id));
    let closed;
    try {
      closed = await runPebrelJsonAsync(args, 6000);
    } catch (err) {
      closed = { ok: false, error: String(err?.message || err) };
    }
    await new Promise((r) => setTimeout(r, 900));
    return closed;
  }

  async function reclaimMemberWorktree(member) {
    if (!member?.worktree) return null;
    let repoRoot = member.repo_root ? String(member.repo_root) : null;
    let baseBranch = null;
    if (!repoRoot) {
      let team = null;
      try {
        team = JSON.parse(fs.readFileSync(path.join(absBus, "team.json"), "utf8").replace(/^\uFEFF/, ""));
      } catch {}
      const resolved = await resolveTargetRepo({ busRoot: absBus, team, member });
      repoRoot = resolved?.repoRoot || null;
      baseBranch = resolved?.baseBranch || null;
      if (!repoRoot) {
        return { removed: false, preserved: true, reason: "not_a_git_repo", worktree: member.worktree };
      }
    }
    const branch = String(member.branch || "");
    let inMergeQueue = false;
    try {
      inMergeQueue = store
        .listMergeItems({ repoRoot, status: ACTIVE_MERGE_STATUSES })
        .some((row) => row.branch === branch);
    } catch {}
    let res = null;
    for (let attempt = 0; attempt < 3; attempt += 1) {
      res = await reclaimWorktree({
        repoRoot,
        worktreePath: member.worktree,
        branch,
        busDir: absBus,
        mode: "safe",
        baseBranch,
        inMergeQueue,
      });
      const busy =
        res?.removed === false &&
        res?.reason === "worktree_remove_failed" &&
        /EBUSY|busy|being used|permission denied/i.test(String(res?.stderr || ""));
      if (!busy) break;
      await new Promise((r) => setTimeout(r, 300 * (attempt + 1)));
    }
    try {
      store.recordAudit({
        actor: "daemon",
        action: res?.removed ? "worktree_reclaimed" : "worktree_preserved",
        target: String(member.worktree),
        decision: "allowed",
        rule: "member_remove",
        detail: JSON.stringify({
          member_id: member.id,
          branch,
          reason: res?.reason || null,
          patch_backup: res?.patch_backup || null,
        }),
      });
    } catch {}
    return res;
  }

  // P22-3 Pre-Job Sync: before a queued job is handed to a worktree member,
  // re-baseline its slot and refuse dispatch when the workspace is dirty. Rework
  // (rework_count>0) keeps the original branch/workspace untouched by contract.
  const preJobAlerts = new Map(); // "<member>:<job>:<reason>" -> sent-at (dedupe PM spam)
  function clearPreJobAlerts(memberId) {
    for (const key of preJobAlerts.keys()) {
      if (key.startsWith(`${memberId}:`)) preJobAlerts.delete(key);
    }
  }

  async function preJobSyncFor(member, job) {
    const wt = member.worktree;
    if (!wt) return { ok: true, skipped: "no_worktree" };
    const team = readTeamJson();
    const policy = team?.worktree_policy || {};
    if (policy.enabled === false) return { ok: true, skipped: "policy_disabled" };

    let tr;
    try {
      tr = await resolveTargetRepo({ busRoot: absRoot, team, member, job });
    } catch (e) {
      tr = { isolated: false, reason: e?.code || String(e?.message || e).slice(0, 120) };
    }
    if (!tr.isolated) {
      try {
        store.recordAudit({
          actor: "scheduler:prejob-sync",
          action: "prejob_sync_skipped",
          target: member.id,
          decision: "dispatch",
          rule: "not_a_git_repo",
          detail: `job=${job.id} worktree=${wt} reason=${tr.reason || ""}`,
        });
      } catch {}
      return { ok: true, skipped: "not_a_git_repo" };
    }

    let res;
    try {
      res = await syncWorktreeToBase({
        worktree: wt,
        repoRoot: tr.repoRoot,
        baseBranch: tr.baseBranch,
        job,
        member,
        policy,
      });
    } catch (e) {
      res = { ok: false, reason: e?.code || String(e?.message || e).slice(0, 120) };
    }

    const ts = new Date(nowFn()).toISOString();
    if (res.ok) {
      clearPreJobAlerts(member.id);
      member.worktree_dirty = false;
      try {
        store.db
          .prepare(
            "UPDATE jobs SET branch = COALESCE(?, branch), base_sha = COALESCE(?, base_sha), repo_root = COALESCE(NULLIF(repo_root,''), ?), updated_at = ? WHERE id = ?",
          )
          .run(res.branch || null, res.baseSha || null, tr.repoRoot, ts, job.id);
        store.db
          .prepare(
            "UPDATE members SET branch = COALESCE(?, branch), repo_root = COALESCE(NULLIF(repo_root,''), ?), updated_at = ? WHERE id = ?",
          )
          .run(res.branch || null, tr.repoRoot, ts, member.id);
      } catch {}
      try {
        store.recordAudit({
          actor: "scheduler:prejob-sync",
          action: res.preserved ? "prejob_sync_preserved" : "prejob_sync",
          target: member.id,
          decision: "dispatch",
          rule: res.preserved ? "rework_preserve" : policy.branch_strategy || "per-job",
          detail: `job=${job.id} worktree=${wt} branch=${res.branch || ""} base=${res.baseSha || ""}`,
          meta: { worktree_dirty: false },
        });
      } catch {}
      return {
        ok: true,
        worktree: wt,
        branch: res.branch || member.branch || null,
        baseSha: res.baseSha || job.base_sha || null,
        baseBranch: res.baseBranch || tr.baseBranch || null,
        repoRoot: tr.repoRoot,
        preserved: Boolean(res.preserved),
      };
    }

    const reason = res.dirty ? "worktree_dirty" : res.reason || "sync_failed";
    const dirtyFiles = Array.isArray(res.dirtyFiles) ? res.dirtyFiles : [];
    if (res.dirty) member.worktree_dirty = true;
    try {
      store.recordAudit({
        actor: "scheduler:prejob-sync",
        action: "prejob_dispatch_blocked",
        target: member.id,
        decision: "block",
        rule: reason,
        detail: `job=${job.id} worktree=${wt} dirty=${dirtyFiles.join(", ").slice(0, 300)}`,
        meta: { worktree_dirty: Boolean(res.dirty), dirty_files: dirtyFiles.slice(0, 50) },
      });
    } catch {}
    const alertKey = `${member.id}:${job.id}:${reason}`;
    if (!preJobAlerts.has(alertKey)) {
      preJobAlerts.set(alertKey, Date.now());
      try {
        store.sendMessage({
          thread_id: "general",
          from_id: "scheduler",
          to_id: "pm",
          kind: "wake",
          body: res.dirty
            ? `[工作区脏告警] 成员 ${member.id} 的 worktree (${wt}) 存在未提交改动（${dirtyFiles.slice(0, 5).join(", ") || "untracked"}），已暂停派发新任务 ${job.id}。请确认后提交或清理，绝不会自动 reset/clean。`
            : `[Pre-Job Sync 失败] 成员 ${member.id} 的 worktree (${wt}) 基线同步失败（${reason}），已暂停派发新任务 ${job.id}。`,
        });
      } catch {}
    }
    return { ok: false, reason, dirtyFiles };
  }

  // Outbox: wake idle members with queued/stale messages + dispatch unlocked DAG jobs
  let reconciling = false;
  let reconcilePending = false;
  let reconcileQueued = false;
  let reconcileIdleWaiters = [];
  function drainReconcileWaiters() {
    if (reconciling || reconcilePending || reconcileQueued) return;
    const waiters = reconcileIdleWaiters;
    reconcileIdleWaiters = [];
    for (const resolve of waiters) resolve();
  }
  async function reconcile({ scanPanes = true } = {}) {
    if (reconciling) {
      reconcilePending = true; // Bug B: an event during a running round must not be dropped
      // Explicit callers (tests / CLI) await a fully settled round instead of
      // returning before the in-flight round (which may be awaiting git) dispatches.
      await new Promise((resolve) => reconcileIdleWaiters.push(resolve));
      return;
    }
    if (reconcileQueued) {
      await new Promise((resolve) => reconcileIdleWaiters.push(resolve));
      return;
    }
    reconciling = true;
    try {
      // 0. Two-phase leases: expire stale `assigned` jobs first (same round may re-dispatch).
      store.expireLeases();

      const paneById = new Map();
      let paneScanOk = false;
      if (enablePebrel && scanPanes) {
        const pr = await listPanes();
        if (pr?.ok) {
          paneScanOk = true;
          for (const p of pr.result?.panes || []) {
            paneById.set(Number(p.pane_id), p);
          }
          rememberPaneSnapshot(paneById);
          try {
            engine?.tick(paneById);
          } catch {}
        }
      }

      const members = store.listMembers();
      const memberById = new Map(members.map((m) => [m.id, m]));

      // 0a. Rebind the approver when `approver.json` points at a new pane, or recover
      //     it when its bound pane is alive with an active agent while marked offline.
      if (enablePebrel && scanPanes && paneScanOk) {
        const cfgPane = readApproverPaneId();
        const aid = approverId();
        const curApprover = memberById.get(aid) || memberById.get("approver") || null;
        const cfgPaneObj = cfgPane != null ? paneById.get(Number(cfgPane)) : null;
        const approverAliveButOffline =
          cfgPane != null &&
          cfgPaneObj &&
          !cfgPaneObj.exited &&
          cfgPaneObj.agent != null &&
          (!curApprover || curApprover.state === "offline" || Number(curApprover.pane_id) !== cfgPane);
        if (cfgPane !== approverPaneId || approverAliveButOffline) {
          approverPaneId = cfgPane;
          try {
            if (cfgPane != null) {
              const saved = store.upsertMember(
                approverMemberFields(cfgPane, cfgPaneObj?.window_id ?? null, curApprover?.id || aid),
              );
              if (curApprover) {
                curApprover.state = saved.state;
                curApprover.pane_id = saved.pane_id;
                curApprover.window_id = saved.window_id;
              }
            } else if (curApprover) {
              const saved = store.upsertMember({ id: curApprover.id, state: "offline", pane_id: null, window_id: null });
              curApprover.state = saved.state;
              curApprover.pane_id = saved.pane_id;
              curApprover.window_id = saved.window_id;
            }
          } catch {}
        }
      }

      // 0b. Pane-lost reclamation: members whose Pane vanished/exited — or whose Pane
      //     fell back to a bare shell (agent null + title "shell") — go offline.
      //     The coordinator is bound to the user's own terminal, which may be a plain
      //     shell on purpose: a bare shell is not "agent lost" for that seat, so it
      //     survives until the pane itself disappears (paneLost still reclaims it).
      if (enablePebrel && scanPanes && paneScanOk) {
        for (const m of members) {
          if (m.pane_id == null) continue;
          const pane = paneById.get(Number(m.pane_id));
          const paneLost = !pane || pane.exited === true;
          const agentLost =
            !paneLost && pane.agent == null && /^shell$/i.test(String(pane.title || "").trim());
          if (!paneLost && !agentLost) continue;
          const isCoordinator = m.is_coordinator === true || m.id === "lead";
          if (!paneLost && agentLost && isCoordinator) continue;
          const oldPaneId = m.pane_id;
          const saved = store.upsertMember({ id: m.id, state: "offline", pane_id: null, window_id: null });
          try {
            store.recordAudit({
              actor: "daemon:reconcile",
              action: paneLost ? "member_pane_lost" : "member_agent_lost",
              target: m.id,
              decision: "offline",
              detail: `pane_id=${oldPaneId}`,
            });
          } catch {}
          m.state = saved.state;
          m.pane_id = saved.pane_id;
          m.window_id = saved.window_id;
        }
      }

      // 1. Screen-fallback approval scan for non-hook panes in `attention`.
      //    Native-hook CLIs (qodercli/claude) are exempt: they never get screen-scraped.
      //    When the NDJSON bridge is connected, AttentionDispatcher owns this path
      //    (rising/falling edges + debounce); the legacy scan must stay silent to
      //    avoid double `enter` keystrokes.
      const bridgeStat = attention.dispatcher && attention.bridge ? attention.bridge.status : null;
      const bridgeConnected = Boolean(bridgeStat?.connected) && bridgeStat?.stale !== true;
      if (enablePebrel && paneById.size > 0 && !bridgeConnected) {
        const activeAttentionPanes = new Set();
        for (const m of members) {
          if (m.is_coordinator || m.id === "lead" || /^(?:ceo|主控)$/i.test(String(m.role || ""))) continue;
          if (/^(qodercli|claude)$/i.test(String(m.cli || ""))) continue;
          if (m.pane_id == null) continue;
          const p = paneById.get(Number(m.pane_id));
          if (!p || p.exited) continue;
          const st = String(p.task_state || "").toLowerCase();
          if (st !== "attention" && st !== "waiting-input") continue;
          activeAttentionPanes.add(Number(m.pane_id));
          const screenRes = await readPane(m.pane_id, m.window_id ?? p.window_id, 90);
          if (!screenRes?.ok) continue;
          const parsed = parseAttentionScreen(screenRes.result?.text || "");
          if (!parsed || parsed.kind === "none") continue;

          const req = {
            pane_id: m.pane_id,
            window_id: m.window_id ?? p.window_id,
            member_id: m.id,
            member_role: m.role,
            source: "screen",
            kind: parsed.kind || "command",
            tool_name: parsed.kind === "file-write" ? "Write" : "Bash",
            command: parsed.command || "",
            target_path: parsed.targetPath || "",
            worktree: m.worktree || null,
            policy: m.worktree ? "worktree" : "mailbox",
            is_pm: m.id === "pm" || /主管|产品|pm/i.test(m.role),
          };
          const fp = computeFingerprint(req);
          const evalRes = await evaluateRequest(req);
          if (evalRes.decision === "allow") {
            resetDenyStreak(m.id);
            const seqBefore = paneStateChangeSeq(p);
            const sent = await sendKeyToPane(req.pane_id, req.window_id, "enter");
            let verified = false;
            if (sent?.ok) {
              const check = await verifyPaneLeftAttention(req.pane_id, req.window_id, seqBefore, 1500);
              verified = check.verified;
            }
            auditApprovalDecision({
              actor: `approver:${evalRes.layer}`,
              action: "auto_allow",
              target: m.id,
              member_id: m.id,
              pane_id: req.pane_id,
              kind: req.kind,
              command: req.command,
              target_path: req.target_path,
              decision: "allowed",
              rule: evalRes.rule,
              layer: evalRes.layer,
              risk: evalRes.risk,
              verified,
              source: "screen",
              detail: `${req.command || req.target_path || parsed.kind} verified=${verified}`,
            });
          } else {
            escalateVerdict({ req, evalRes, fingerprint: fp, source: "screen" });
          }
        }
        // Auto-clear stale screen-sourced pending approvals whose pane is no longer in attention
        for (const apr of store.listApprovals("pending")) {
          if (apr.source === "screen" && apr.pane_id != null && !activeAttentionPanes.has(Number(apr.pane_id))) {
            store.decideApproval(apr.id, { status: "dismissed", decided_by: "daemon:auto-clear", reason: "pane_left_attention" });
          }
        }
      }

      // 2. Collect undelivered messages per recipient (no send yet).
      const pendingMsgs = store.listUndeliveredMessages(20_000);
      const msgsByRecipient = new Map();
      for (const msg of pendingMsgs) {
        if (!msgsByRecipient.has(msg.to_id)) msgsByRecipient.set(msg.to_id, []);
        msgsByRecipient.get(msg.to_id).push(msg);
      }

      // 3. Reserve at most ONE dispatchable job per idle eligible member (priority order preserved).
      const readyJobs = store.selectDispatchableJobs();
      const jobByMember = new Map();
      for (const job of readyJobs) {
        const candidate = members.find((m) => {
          if (jobByMember.has(m.id)) return false;
          if (isMemberCooling(m.id)) return false;
          if (m.is_coordinator || m.id === "lead" || /^(?:ceo|主控)$/i.test(String(m.role || ""))) return false;
          if (m.pane_id == null || m.current_job_id) return false;
          const roleMatch =
            String(m.id).toLowerCase() === String(job.role).toLowerCase() ||
            String(m.role).toLowerCase() === String(job.role).toLowerCase() ||
            (job.role === "dev" && /dev|研发/i.test(`${m.id} ${m.role}`)) ||
            (job.role === "qa" && /qa|测试/i.test(`${m.id} ${m.role}`));
          if (!roleMatch) return false;
          if (!enablePebrel) return m.state === "idle";
          const pane = paneById.get(Number(m.pane_id));
          return pane && !pane.exited && ["idle", "finished"].includes(String(pane.task_state || "").toLowerCase());
        });
        if (!candidate) continue;
        jobByMember.set(candidate.id, job);
      }

      // 4. Single-flight doorbell: at most one Pane line per member per reconcile round.
      const targetIds = new Set([...msgsByRecipient.keys(), ...jobByMember.keys()]);
      for (const toId of targetIds) {
        const target = memberById.get(toId);
        if (!target || target.pane_id == null) continue;
        const list = msgsByRecipient.get(toId) || [];
        let job = jobByMember.get(toId) || null;
        if (list.length === 0 && !job) continue;
        const pane = paneById.get(Number(target.pane_id));
        const isIdle = !enablePebrel
          ? target.state === "idle"
          : pane && !pane.exited && ["idle", "finished"].includes(String(pane.task_state || "").toLowerCase());
        if (!isIdle) continue;
        const winId = target.window_id ?? pane?.window_id;

        // P22-3: worktree members get a baseline re-sync before every new job; a
        // dirty workspace suspends this dispatch (PM alerted once) but message
        // delivery still proceeds below.
        let jobSync = null;
        if (job && target.worktree) {
          jobSync = await preJobSyncFor(target, job);
          if (!jobSync.ok) {
            job = null;
            if (list.length === 0) continue;
          }
        }

        // Cache-guard applies to both dispatch and message-only wake paths; a hit
        // always resets via `/clear` (never `/compact`, which keeps stale context).
        const msgRunId = list.map((m) => runIdFromThread(m.thread_id)).find(Boolean) || null;
        const plan = job
          ? planCacheReset({
              prevRunId: target.last_run_id || null,
              newRunId: job.run_id,
              lastActiveAt: target.last_active_at,
              now: nowFn(),
              cacheTtlMs,
            })
          : list.length > 0
            ? planCacheReset({
                prevRunId: target.last_run_id || null,
                newRunId: msgRunId,
                lastActiveAt: target.last_active_at,
                now: nowFn(),
                cacheTtlMs,
              })
            : null;
        if (plan?.reset) {
          const seqBefore = paneStateChangeSeq(pane);
          await sendToPane(target.pane_id, winId, plan.command);
          store.recordAudit({
            actor: "scheduler:cache-guard",
            action: "cache_reset",
            target: target.id,
            decision: plan.command,
            rule: plan.reason,
            detail: job ? `job=${job.id}` : `msg=${list[0].id}`,
          });
          await waitPaneSeq(target.pane_id, winId, seqBefore, 5000);
          if (!job) {
            // Message-path reset must refresh the activity clock, otherwise the same
            // stale last_active_at keeps re-triggering cacheExpired on every wake.
            const ts = new Date(nowFn()).toISOString();
            try {
              store.touchMemberActivity(target.id, ts);
              target.last_active_at = ts;
            } catch {}
          }
        }

        let line;
        if (job && list.length > 0) {
          const preview = list[0].body.replace(/\s+/g, " ").slice(0, 70);
          line = `[orch · inbox(${list.length})+job ${job.id}] ${preview} + job "${job.title}" — Call MCP tool team_inbox to read messages and claim the job together (一并签收/读取).`;
        } else if (job) {
          line = `[orch · job ${job.id}] ${job.title} — 待签收：调用 MCP team_inbox 签收并读取 Brief。`;
        } else {
          const ids = list.map((x) => x.id).join(",");
          const preview = list[0].body.replace(/\s+/g, " ").slice(0, 90);
          line = `[orch · inbox(${list.length})] New message(s) [${ids}] from ${list[0].from_id}: "${preview}" — Call MCP tool team_inbox (or run orch inbox) to read and ack.`;
        }

        // Two-phase dispatch: job -> assigned (+ dispatch message into inbox), NEVER claim directly.
        if (job) {
          try {
            store.assignJob(job.id, target.id);
          } catch {
            continue;
          }
          const body = [
            `Assigned job ${job.id}: ${job.title}`,
            jobSync?.ok && jobSync.worktree
              ? `Worktree: ${jobSync.worktree} | Branch: ${jobSync.branch || "-"}${jobSync.baseSha ? ` | Base: ${jobSync.baseBranch || "-"}@${String(jobSync.baseSha).slice(0, 8)}` : ""}${jobSync.preserved ? " (rework: workspace preserved)" : ""}`
              : "",
            job.brief_path ? `Brief: ${job.brief_path}` : "",
            job.report_path ? `Report: ${job.report_path}` : "",
            "Call MCP tool team_inbox to ack/claim this job, then job_complete when done.",
          ]
            .filter(Boolean)
            .join(" | ");
          const dispatchMsg = store.sendMessage({
            thread_id: `run:${job.run_id}`,
            from_id: "scheduler",
            to_id: target.id,
            kind: "dispatch",
            body,
          });
          store.markMessageDelivered(dispatchMsg.id);
        }

        const sent = await sendToPane(target.pane_id, winId, line);
        if (!sent?.ok) continue;
        keepalive.counts.delete(toId); // a real delivery resets the idle-wait window
        for (const msg of list) {
          if (msg.status === "queued") store.markMessageDelivered(msg.id);
          else store.bumpMessageRetry(msg.id);
        }
      }
    } finally {
      reconciling = false;
      if (reconcilePending) {
        reconcilePending = false;
        reconcileQueued = true;
        setImmediate(() => {
          reconcileQueued = false;
          reconcile({ scanPanes }).catch(() => {});
        });
      } else {
        drainReconcileWaiters();
      }
    }
  }

  // HTTP Server
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url || "/", `http://${req.headers.host || "127.0.0.1"}`);
    const pathname = url.pathname;

    if (req.method === "GET" && pathname === "/health") {
      return sendJson(res, 200, {
        ok: true,
        pid: process.pid,
        seq: store.latestSeq(),
        approver_http: approver.config.httpEnabled,
      });
    }

    // Auth check for all non-health routes
    const authHeader = req.headers.authorization || "";
    const queryToken = url.searchParams.get("token") || "";
    if (authHeader !== `Bearer ${token}` && queryToken !== token) {
      return sendJson(res, 401, { ok: false, error: "unauthorized" });
    }

    try {
      // P26: native recovery + companion scripts
      if (pathname === "/recovery" || pathname.startsWith("/recovery/")) {
        return await handleRecoveryRoute(req, res, url);
      }
      if (pathname === "/scripts" || pathname.startsWith("/scripts/")) {
        return await handleScriptsRoute(req, res, url);
      }

      // Snapshot & SSE
      if (req.method === "GET" && pathname === "/snapshot") {
        const snap = store.snapshot(url.searchParams.get("run_id"));
        try {
          const teamDoc = JSON.parse(fs.readFileSync(path.join(absBus, "team.json"), "utf8").replace(/^\uFEFF/, ""));
          const onLeave = new Set((teamDoc?.members || []).filter((m) => m && m.on_leave === true).map((m) => m.id));
          if (Array.isArray(snap.members)) {
            snap.members = snap.members.map((m) => ({ ...m, on_leave: onLeave.has(m.id) }));
          }
        } catch {}
        return sendJson(res, 200, { ok: true, ...snap });
      }
      if (req.method === "GET" && pathname === "/events") {
        const since = Number(url.searchParams.get("since") || 0);
        res.writeHead(200, {
          "Content-Type": "text/event-stream; charset=utf-8",
          "Cache-Control": "no-cache",
          Connection: "keep-alive",
        });
        res.write(": connected\n\n");
        for (const ev of store.listEventsSince(since, 500)) {
          res.write(`id: ${ev.seq}\nevent: ${ev.kind}\ndata: ${JSON.stringify(ev)}\n\n`);
        }
        sseClients.add(res);
        req.on("close", () => sseClients.delete(res));
        return;
      }

      // Members
      if (req.method === "GET" && pathname === "/members") {
        return sendJson(res, 200, { ok: true, members: store.listMembers() });
      }
      if (req.method === "POST" && pathname === "/members") {
        const body = await readJsonBody(req);
        const existed = body.id ? Boolean(store.getMember(body.id)) : false;
        const member = store.upsertMember(body);
        persistMemberRepoRoot(member.id, body.repo_root);
        if (!existed && member.id !== "pm" && !member.is_coordinator) {
          const pm = store.getMember("pm");
          if (pm) {
            store.sendMessage({
              thread_id: "general",
              from_id: "system",
              to_id: "pm",
              kind: "system",
              body: `[团队变动] 新增成员 ${member.id} (${member.role}, ${member.cli}/${member.model})${member.persona ? ` — 职责: ${member.persona}` : ""}`,
            });
          }
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        }
        return sendJson(res, 200, { ok: true, member });
      }
      // Approver-only restart: the daemon owns the approver ConPTY tab.
      const restartMemberMatch = pathname.match(/^\/members\/([^/]+)\/restart$/);
      if (req.method === "POST" && restartMemberMatch) {
        const mid = decodeURIComponent(restartMemberMatch[1]);
        const wanted = approverId();
        if (mid !== "approver" && mid !== wanted) {
          return sendJson(res, 400, { ok: false, error: "unsupported_member_restart" });
        }
        try {
          const paneId = ensureApproverTab({
            root: absRoot,
            bus: absBus,
            group: approverRestartGroup(),
            spec: approverRestartSpec(),
            label: "v2/审批员",
            runCli: approverRunner || runPebrelJson,
          });
          if (paneId == null) {
            return sendJson(res, 502, { ok: false, error: "approver_restart_failed" });
          }
          approverPaneId = paneId;
          const member = store.upsertMember(approverMemberFields(paneId, null, wanted === mid ? mid : "approver"));
          return sendJson(res, 200, { ok: true, member });
        } catch (err) {
          return sendJson(res, 502, {
            ok: false,
            error: "approver_restart_failed",
            detail: String(err?.message || err).slice(0, 300),
          });
        }
      }
      // Take one member offline in place: clear its pane binding and requeue
      // its running jobs. The members row and team.json roster stay intact so
      // the seat can be restarted later. Coordinator/approver are protected.
      const stopMemberMatch = pathname.match(/^\/members\/([^/]+)\/stop$/);
      if (req.method === "POST" && stopMemberMatch) {
        const mid = decodeURIComponent(stopMemberMatch[1]);
        const existing = store.getMember(mid);
        if (!existing) return sendJson(res, 404, { ok: false, error: "member_not_found" });
        if (existing.is_coordinator || mid === "lead") {
          return sendJson(res, 409, { ok: false, error: "coordinator_protected" });
        }
        if (mid === "approver" || mid === approverId()) {
          return sendJson(res, 409, { ok: false, error: "approver_protected" });
        }
        const result = store.stopMember(mid);
        setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        return sendJson(res, 200, { ok: true, ...result });
      }
      const delMemberMatch = pathname.match(/^\/members\/([^/]+)$/);
      if (req.method === "DELETE" && delMemberMatch) {
        const mid = decodeURIComponent(delMemberMatch[1]);
        const existing = store.getMember(mid);
        const resObj = store.removeMember(mid, { requeueRunningJobs: true });
        let worktree = null;
        if (resObj.removed && existing?.worktree && !existing.is_coordinator) {
          await releaseMemberPane(existing);
          try {
            worktree = await reclaimMemberWorktree(existing);
          } catch (err) {
            worktree = { removed: false, preserved: true, reason: "reclaim_error", error: String(err?.message || err).slice(0, 300) };
          }
        }
        if (resObj.removed && mid !== "pm") {
          const pm = store.getMember("pm");
          if (pm) {
            const rqNote = resObj.requeued_jobs.length ? `；已自动释放并重新入队任务: ${resObj.requeued_jobs.join(",")}` : "";
            const wtNote = worktree
              ? worktree.removed
                ? "；worktree 已安全回收"
                : `；worktree 已保留（${worktree.reason || "preserved"}${worktree.patch_backup ? `，补丁: ${worktree.patch_backup}` : ""}）`
              : "";
            store.sendMessage({
              thread_id: "general",
              from_id: "system",
              to_id: "pm",
              kind: "system",
              body: `[团队变动] 移除成员 ${mid} (${resObj.member?.role || mid})${rqNote}${wtNote}`,
            });
          }
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        }
        return sendJson(res, 200, { ok: true, ...resObj, worktree });
      }

      // ---------------- Wave2: WSL federation endpoints (spec §3.3) ----------------
      if (req.method === "GET" && pathname === "/team") {
        const teamPath = path.join(absBus, "team.json");
        let teamDoc = null;
        try {
          teamDoc = JSON.parse(fs.readFileSync(teamPath, "utf8").replace(/^\uFEFF/, ""));
        } catch {}
        const errors = teamDoc ? validateTeam(teamDoc) : [{ path: "$", message: "team.json not found or unreadable" }];
        return sendJson(res, 200, { ok: true, team: teamDoc, path: teamPath, valid: errors.length === 0, errors });
      }
      if (req.method === "PUT" && pathname === "/team") {
        const body = await readJsonBody(req);
        const teamDoc = body && typeof body === "object" && body.team && typeof body.team === "object" ? body.team : body;
        const errors = validateTeam(teamDoc);
        if (errors.length > 0) return sendJson(res, 400, { ok: false, error: "invalid_team_json", errors });
        const next = { ...teamDoc, updated_at: new Date().toISOString() };
        writeFileAtomicMode(path.join(absBus, "team.json"), JSON.stringify(next, null, 2) + "\n", 0o644);
        syncTeamMembers(next);
        return sendJson(res, 200, { ok: true, team: next });
      }
      if (req.method === "GET" && pathname === "/reports") {
        return sendJson(res, 200, { ok: true, runs: listBusReports(absBus, { distro: wslDistroName }) });
      }
      const reportReadMatch = pathname.match(/^\/reports\/([^/]+)\/([^/]+)$/);
      if (req.method === "GET" && reportReadMatch) {
        const runId = decodeURIComponent(reportReadMatch[1]);
        const name = decodeURIComponent(reportReadMatch[2]);
        const rep = readBusReport(absBus, runId, name, { distro: wslDistroName });
        if (!rep) return sendJson(res, 404, { ok: false, error: "not_found" });
        return sendJson(res, 200, { ok: true, run_id: runId, name, ...rep });
      }
      if (req.method === "POST" && pathname === "/admin/shutdown") {
        sendJson(res, 200, { ok: true, shutting_down: true });
        setImmediate(() => {
          Promise.resolve()
            .then(() => stop())
            .catch(() => {})
            .finally(() => {
              if (process.env.ORCH_DAEMON_NO_EXIT === "1") return;
              // Exiting in the same tick as server.close() trips a libuv
              // uv_async assertion on Windows (exit 0xC0000409) when shutdown
              // is fast; let pending close callbacks drain, then exit 0.
              setTimeout(() => process.exit(0), 300);
            });
        });
        return;
      }
      const spawnMemberMatch = pathname.match(/^\/members\/([^/]+)\/spawn$/);
      if (req.method === "POST" && spawnMemberMatch) {
        const mid = decodeURIComponent(spawnMemberMatch[1]);
        let body = {};
        try { body = await readJsonBody(req); } catch {}
        let teamDoc = null;
        try { teamDoc = JSON.parse(fs.readFileSync(path.join(absBus, "team.json"), "utf8").replace(/^\uFEFF/, "")); } catch {}
        const seed = Array.isArray(teamDoc?.members) ? teamDoc.members.find((m) => m && m.id === mid) : null;
        if (!seed) return sendJson(res, 404, { ok: false, error: "member_not_found" });
        const teamScript = path.join(path.dirname(SCRIPT_PATH), "..", "scripts", "team.mjs");
        const workRoot =
          Array.isArray(teamDoc?.roots) && teamDoc.roots.length ? String(teamDoc.roots[0]) : absRoot;
        const groupName = String(body.group || teamDoc?.group || group || path.basename(absRoot));
        try {
          const r = spawnSync(
            process.execPath,
            [
              "--disable-warning=ExperimentalWarning", teamScript, "spawn",
              "--root", absRoot, "--cwd", workRoot, "--role", mid, "--group", groupName,
            ],
            { cwd: workRoot, encoding: "utf8", windowsHide: true, timeout: 90_000, env: { ...process.env } },
          );
          const json = lastJsonObject(String(r.stdout || ""));
          if (r.status !== 0 || !json || json.ok !== true || json.pane_id == null) {
            const detail = String(r.stderr || "").trim() || String(r.stdout || "").trim();
            return sendJson(res, 502, { ok: false, error: "spawn_failed", detail: (detail || `exit_${r.status}`).slice(-300) });
          }
          const saved = store.upsertMember({
            ...seed,
            pane_id: Number(json.pane_id),
            window_id: json.window_id != null ? Number(json.window_id) : null,
            worktree: json.worktree ?? seed?.worktree ?? null,
            branch: json.branch ?? seed?.branch ?? null,
            state: "idle",
          });
          persistMemberRepoRoot(saved.id, json.repo_root);
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          return sendJson(res, 200, { ok: true, member: saved, pane_id: Number(json.pane_id), window_id: json.window_id ?? null });
        } catch (err) {
          return sendJson(res, 502, { ok: false, error: "spawn_failed", detail: String(err?.message || err).slice(-300) });
        }
      }

      // Threads & Messages
      if (req.method === "GET" && pathname === "/threads") {
        return sendJson(res, 200, { ok: true, threads: store.listThreads() });
      }
      if (req.method === "POST" && pathname === "/threads") {
        const body = await readJsonBody(req);
        return sendJson(res, 200, { ok: true, thread: store.ensureThread(body) });
      }
      const thrMsgMatch = pathname.match(/^\/threads\/([^/]+)\/messages$/);
      if (req.method === "GET" && thrMsgMatch) {
        return sendJson(res, 200, { ok: true, messages: store.listThreadMessages(decodeURIComponent(thrMsgMatch[1])) });
      }
      const inboxMatch = pathname.match(/^\/inbox\/([^/]+)$/);
      if (req.method === "GET" && inboxMatch) {
        const includeAcked = url.searchParams.get("all") === "1";
        const member = decodeURIComponent(inboxMatch[1]);
        const pkg = store.packageInbox(member, { include_acked: includeAcked });
        const enriched = enrichInboxWithMemories(member, pkg);
        return sendJson(res, 200, { ok: true, jobs: pkg.jobs, messages: pkg.messages, ...enriched });
      }
      if (req.method === "POST" && pathname === "/messages") {
        const body = await readJsonBody(req);
        const message = store.sendMessage(body);
        setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        return sendJson(res, 200, { ok: true, message });
      }
      if (req.method === "POST" && pathname === "/messages/ack-all") {
        let body = {};
        try { body = await readJsonBody(req); } catch {}
        const result = store.ackAllMessages({ to_id: body?.to_id || null, actor_id: body?.by || "human" });
        return sendJson(res, 200, { ok: true, ...result });
      }
      const ackMatch = pathname.match(/^\/messages\/([^/]+)\/ack$/);
      if (req.method === "POST" && ackMatch) {
        const body = await readJsonBody(req);
        const message = store.ackMessage(decodeURIComponent(ackMatch[1]), body.actor_id || null);
        return sendJson(res, 200, { ok: true, message });
      }
      const repMatch = pathname.match(/^\/messages\/([^/]+)\/replies$/);
      if (req.method === "GET" && repMatch) {
        return sendJson(res, 200, { ok: true, replies: store.listRepliesTo(decodeURIComponent(repMatch[1])) });
      }

      // ---------------- Memory (spec §1 / §3 / §5 / §6) ----------------
      if (req.method === "GET" && pathname === "/memory/skeleton") {
        const sk = readSkeleton(absBus);
        return sendJson(res, 200, {
          ok: true,
          ...sk,
          max_lines: MAX_SKELETON_LINES,
          updated_at: sk.exists ? skeletonUpdatedAt(sk.path) : null,
        });
      }
      if (req.method === "POST" && pathname === "/memory/skeleton/init") {
        const body = await readJsonBody(req);
        const actor = body.actor_id || "pm";
        if (!isCurator(actor)) throw memoryForbidden("memory_skeleton_init", actor);
        const out = initSkeleton(absBus, body.project_name || path.basename(absRoot));
        try {
          store.recordAudit({ actor, action: "memory_skeleton_init", target: out.path, decision: "allowed", rule: "memory_skeleton" });
        } catch {}
        return sendJson(res, 200, { ok: true, ...out });
      }
      if (req.method === "PUT" && pathname === "/memory/skeleton") {
        const body = await readJsonBody(req);
        const actor = body.actor_id || "pm";
        if (!isCurator(actor)) throw memoryForbidden("memory_skeleton_update", actor);
        const written = writeSkeletonAtomic(absBus, body.content, { secrets: [token] });
        try {
          store.recordAudit({
            actor,
            action: "memory_skeleton_update",
            target: written.path,
            decision: "allowed",
            rule: "memory_skeleton",
            detail: `lines=${written.line_count}`,
          });
          store.withTx((emit) => {
            emit("memory.skeleton_updated", "memory", written.path, { actor, line_count: written.line_count });
            return null;
          });
        } catch {}
        return sendJson(res, 200, { ok: true, ...written });
      }
      if (req.method === "GET" && pathname === "/memories") {
        const memories = store.listMemories({
          status: url.searchParams.get("status"),
          role: url.searchParams.get("role"),
          scope: url.searchParams.get("scope"),
          q: url.searchParams.get("q"),
          stale_days: url.searchParams.get("stale_days"),
          limit: url.searchParams.get("limit"),
        });
        return sendJson(res, 200, { ok: true, memories, stats: store.memoryStats() });
      }
      if (req.method === "POST" && pathname === "/memories") {
        const body = await readJsonBody(req);
        const actor = body.actor_id || body.proposed_by || "agent";
        const { actor_id, ...input } = body || {};
        const created = store.createMemory(
          { ...input, status: "candidate", proposed_by: input.proposed_by || actor },
          { secrets: [token], actor },
        );
        return sendJson(res, 200, { ok: true, ...created });
      }
      if (req.method === "POST" && pathname === "/memories/extract") {
        const body = await readJsonBody(req);
        const actor = body.actor_id || "pm";
        if (!isCurator(actor)) throw memoryForbidden("memory_extract", actor, String(body.run_id || ""));
        const runId = String(body.run_id || "").trim();
        if (!runId) throw Object.assign(new Error("run_id_required"), { code: "run_id_required", status: 400 });
        const runDir = path.join(absBus, "v2", "runs", runId);
        if (!fs.existsSync(runDir)) {
          throw Object.assign(new Error("run_not_found"), { code: "run_not_found", status: 404 });
        }
        const reportFiles = fs
          .readdirSync(runDir)
          .filter((name) => /(?:^report\.md$|-report\.md$)/i.test(name));
        const skipped = [];
        const extracted = [];
        let deduplicated = 0;
        for (const name of reportFiles) {
          const file = path.join(runDir, name);
          const rel = path.relative(absBus, file).replace(/\\/g, "/");
          let real;
          try {
            real = fs.realpathSync.native(file);
          } catch {
            skipped.push({ file: rel, reason: "unreadable" });
            continue;
          }
          const busReal = fs.realpathSync.native(absBus);
          const prefix = busReal.endsWith(path.sep) ? busReal : `${busReal}${path.sep}`;
          const compare = process.platform === "win32" ? (v) => v.toLowerCase() : (v) => v;
          if (!compare(real).startsWith(compare(prefix))) {
            skipped.push({ file: rel, reason: "outside_bus" });
            continue;
          }
          let text = "";
          try {
            text = fs.readFileSync(real, "utf8");
          } catch {
            skipped.push({ file: rel, reason: "unreadable" });
            continue;
          }
          for (const candidate of extractReportCandidates(text)) {
            const created = store.createMemory(
              {
                scope: "project",
                role: candidate.role,
                triggers: candidate.triggers,
                title: candidate.title,
                rule: candidate.rule,
                rationale: `从 ${rel} 提取`,
                source_run: runId,
                proposed_by: actor,
                status: "candidate",
              },
              { secrets: [token], actor },
            );
            if (created.deduplicated) deduplicated += 1;
            else extracted.push(created.memory.id);
          }
        }
        try {
          store.recordAudit({ actor, action: "memory_extract", target: runId, decision: "allowed", rule: "memory_extract", detail: `created=${extracted.length}` });
        } catch {}
        return sendJson(res, 200, {
          ok: true,
          run_id: runId,
          reports: reportFiles.length,
          created: extracted.length,
          deduplicated,
          memories: extracted,
          skipped,
        });
      }
      if (req.method === "POST" && pathname === "/memories/match") {
        const body = await readJsonBody(req);
        const role = body.role || "";
        let signals;
        try {
          signals = extractJobContextSignals(
            { title: body.title || "", summary: body.query || "", role, brief_path: body.brief_path || null },
            memoryAllowedRoots,
          );
        } catch {
          signals = { role: normalizeRole(role), filePaths: [], commands: [], text: body.query || body.title || "" };
        }
        const matches = store.matchMemories({
          role: role || signals.role || "",
          queryText: body.query || signals.text || "",
          filePaths: Array.isArray(body.file_paths) ? body.file_paths : signals.filePaths || [],
          commands: Array.isArray(body.commands) ? body.commands : signals.commands || [],
          limit: body.limit || 3,
        });
        const hint = formatMemoryInjection(matches, { maxChars: MAX_INJECTION_CHARS });
        return sendJson(res, 200, {
          ok: true,
          memories: matches.map(publicMatchedMemory),
          memory_hint: hint,
          char_count: Array.from(hint).length,
        });
      }
      const memoryCurateMatch = pathname.match(/^\/memories\/([^/]+)\/curate$/);
      if (req.method === "POST" && memoryCurateMatch) {
        const body = await readJsonBody(req);
        const actor = body.actor_id || "pm";
        if (!isCurator(actor)) throw memoryForbidden("memory_curate", actor, decodeURIComponent(memoryCurateMatch[1]));
        const out = store.curateMemory(decodeURIComponent(memoryCurateMatch[1]), {
          action: body.action,
          actor_id: actor,
          patch: body.patch || null,
          replacement_id: body.replacement_id || null,
          replacement: body.replacement || null,
          reason: body.reason || "",
          secrets: [token],
        });
        return sendJson(res, 200, { ok: true, ...out });
      }
      const distillMatch = pathname.match(/^\/runs\/([^/]+)\/distill$/);
      if (req.method === "POST" && distillMatch) {
        const body = await readJsonBody(req);
        const actor = body.actor_id || "pm";
        const runId = decodeURIComponent(distillMatch[1]);
        if (!isCurator(actor)) throw memoryForbidden("run_distill", actor, runId);
        const run = store.markRunDistilled(runId);
        let gc = null;
        if (body.auto_gc === true) {
          gc = runGc({ busDir: absBus, store, policy: { ...pickGcPolicy(body.policy), offline: true }, dryRun: false });
        }
        try {
          store.recordAudit({ actor, action: "run_distill", target: runId, decision: "allowed", rule: "memory_distill" });
        } catch {}
        return sendJson(res, 200, { ok: true, run, gc });
      }
      if (req.method === "POST" && pathname === "/gc") {
        const body = await readJsonBody(req);
        const actor = body.actor_id || "pm";
        if (!isCurator(actor)) throw memoryForbidden("bus_gc", actor);
        const dryRun = body.dry_run !== false;
        const policy = { ...pickGcPolicy(body.policy || body), offline: true };
        const out = runGc({ busDir: absBus, store, policy, dryRun });
        if (policy.prune_worktrees) {
          out.worktrees = await pruneOrphanWorktrees({ busDir: absBus, store, dryRun });
        }
        try {
          store.recordAudit({
            actor,
            action: "bus_gc",
            target: absBus,
            decision: "allowed",
            rule: "gc",
            detail: `dry_run=${Boolean(out.dry_run)}`,
          });
        } catch {}
        return sendJson(res, 200, { ok: true, ...out });
      }

      // Runs & Jobs (Task Pool)
      if (req.method === "GET" && pathname === "/runs") {
        return sendJson(res, 200, { ok: true, runs: store.listRuns() });
      }
      if (req.method === "POST" && pathname === "/runs") {
        const body = await readJsonBody(req);
        return sendJson(res, 200, { ok: true, run: store.createRun(body) });
      }
      if (req.method === "POST" && pathname === "/runs/archive-completed") {
        const result = store.archiveCompletedRuns();
        return sendJson(res, 200, result);
      }
      const runArchiveMatch = pathname.match(/^\/runs\/([^/]+)\/(archive|unarchive)$/);
      if (req.method === "POST" && runArchiveMatch) {
        const rid = decodeURIComponent(runArchiveMatch[1]);
        const action = runArchiveMatch[2];
        const result = action === "archive" ? store.archiveRun(rid) : store.unarchiveRun(rid);
        return sendJson(res, result.ok ? 200 : result.error === "run_not_found" ? 404 : 409, result);
      }
      if (req.method === "GET" && pathname === "/jobs") {
        return sendJson(res, 200, { ok: true, jobs: store.listJobs(url.searchParams.get("run_id")) });
      }
      if (req.method === "POST" && pathname === "/jobs") {
        const body = await readJsonBody(req);
        const job = store.enqueueJob(body);
        setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        return sendJson(res, 200, { ok: true, job });
      }
      const claimMatch = pathname.match(/^\/jobs\/([^/]+)\/claim$/);
      if (req.method === "POST" && claimMatch) {
        const body = await readJsonBody(req);
        const job = store.claimJob(decodeURIComponent(claimMatch[1]), body.member_id);
        const enriched = enrichInboxWithMemories(body.member_id, { jobs: [job] });
        return sendJson(res, 200, { ok: true, job, ...enriched });
      }
      const jobAckMatch = pathname.match(/^\/jobs\/([^/]+)\/ack$/);
      if (req.method === "POST" && jobAckMatch) {
        const body = await readJsonBody(req);
        const job = store.ackJob(decodeURIComponent(jobAckMatch[1]), body.member_id);
        return sendJson(res, 200, { ok: true, job });
      }
      const compMatch = pathname.match(/^\/jobs\/([^/]+)\/complete$/);
      if (req.method === "POST" && compMatch) {
        const body = await readJsonBody(req);
        const resObj = await completeJobWithPreflight(decodeURIComponent(compMatch[1]), body);
        // Notify PM via reliable message inbox
        const pm = store.getMember("pm");
        if (pm) {
          store.sendMessage({
            thread_id: `run:${resObj.job.run_id}`,
            from_id: resObj.job.assigned_to || "scheduler",
            to_id: "pm",
            kind: "wake",
            body: `Job ${resObj.job.id} (${resObj.job.title}) finished with status=${resObj.job.state}. ${resObj.job.report_path ? `Report: ${resObj.job.report_path}` : ""} ${resObj.job.summary || ""}`.trim(),
          });
        }
        setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        return sendJson(res, 200, { ok: true, ...resObj });
      }
      const reworkMatch = pathname.match(/^\/jobs\/([^/]+)\/rework$/);
      if (req.method === "POST" && reworkMatch) {
        const body = await readJsonBody(req);
        const job = store.reworkJob(decodeURIComponent(reworkMatch[1]), body);
        const captured = captureReworkMemory(job, body.reason || "", body.auto_memory);
        setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        return sendJson(res, 200, { ok: true, job, ...captured });
      }
      const jobEditMatch = pathname.match(/^\/jobs\/([^/]+)$/);
      if (req.method === "PATCH" && jobEditMatch) {
        const body = await readJsonBody(req);
        const job = store.updateQueuedJob(decodeURIComponent(jobEditMatch[1]), body);
        setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        return sendJson(res, 200, { ok: true, job });
      }
      if (req.method === "DELETE" && jobEditMatch) {
        await readJsonBody(req); // optional { reason } — accepted but not persisted
        const deleted = store.deleteQueuedJob(decodeURIComponent(jobEditMatch[1]));
        setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        return sendJson(res, 200, { ok: true, deleted });
      }

      // Merge Queue
      if (req.method === "GET" && pathname === "/merge-queue") {
        return sendJson(res, 200, { ok: true, items: store.listMergeQueue(url.searchParams.get("run_id")) });
      }
      if (req.method === "POST" && pathname === "/merge-queue") {
        const body = await readJsonBody(req);
        return sendJson(res, 200, { ok: true, ...(await enqueueMergeRequest(body, { actor: "http" })) });
      }
      if (req.method === "POST" && pathname === "/merge-queue/drain") {
        await readJsonBody(req);
        return sendJson(res, 200, { ok: true, ...drainMergeQueue() });
      }
      const mqRetryMatch = pathname.match(/^\/merge-queue\/(\d+)\/retry$/);
      if (req.method === "POST" && mqRetryMatch) {
        const body = await readJsonBody(req);
        const item = await retryMergeRequest(mqRetryMatch[1], body);
        return sendJson(res, 200, { ok: true, item });
      }
      const mqCancelMatch = pathname.match(/^\/merge-queue\/(\d+)\/cancel$/);
      if (req.method === "POST" && mqCancelMatch) {
        const body = await readJsonBody(req);
        const item = cancelMergeRequest(mqCancelMatch[1], body);
        return sendJson(res, 200, { ok: true, item });
      }
      const mqMatch = pathname.match(/^\/merge-queue\/(\d+)\/status$/);
      if (req.method === "POST" && mqMatch) {
        const body = await readJsonBody(req);
        const item = store.updateMergeItem(Number(mqMatch[1]), body);
        return sendJson(res, 200, { ok: true, item });
      }

      // Approval config (hot switch) & session allowlist
      if (req.method === "GET" && pathname === "/approval/config") {
        return sendJson(res, 200, approvalConfigPayload());
      }
      if (req.method === "PUT" && pathname === "/approval/config") {
        const body = await readJsonBody(req);
        let nextMode = body?.mode ?? body?.approval_mode ?? null;
        if (nextMode != null) {
          nextMode = String(nextMode).trim().toLowerCase();
          if (!APPROVAL_MODES.has(nextMode)) throw approvalError("invalid_approval_mode");
        }
        let policyPatch = null;
        if (body?.policy !== undefined || body?.approval_policy !== undefined) {
          policyPatch = validateApprovalPolicyInput(body.policy ?? body.approval_policy);
        }
        const prev = approver.getConfig();
        const targetMode = nextMode || prev.mode;
        if (policyPatch) hotApprovalPolicy = { ...hotApprovalPolicy, ...policyPatch };
        if (nextMode || policyPatch) {
          approver.setConfig({
            ...(nextMode ? { mode: targetMode } : {}),
            ...(policyPatch ? { policy: { ...prev.policy, ...policyPatch } } : {}),
          });
        }
        // Persist (atomic-ish) into team.json; never touches pending approvals.
        if (nextMode || policyPatch) {
          try {
            const teamPath = path.join(absBus, "team.json");
            let team = {};
            try {
              team = JSON.parse(fs.readFileSync(teamPath, "utf8").replace(/^\uFEFF/, ""));
            } catch {}
            if (nextMode) team.approval_mode = targetMode;
            if (policyPatch) {
              const merged = { ...(team.approval_policy || {}), ...policyPatch };
              if (merged.unattended !== undefined) {
                merged.unattended_mode = merged.unattended === true;
                delete merged.unattended;
              }
              team.approval_policy = merged;
            }
            const tmp = `${teamPath}.${process.pid}.tmp`;
            fs.writeFileSync(tmp, JSON.stringify(team, null, 2));
            fs.renameSync(tmp, teamPath);
          } catch (err) {
            throw approvalError("team_write_failed", String(err?.message || err));
          }
        }
        let approverPaneResult = { action: "kept" };
        if (nextMode && nextMode !== prev.mode) {
          approverPaneResult = await disposeApproverPane(targetMode);
          auditApprovalDecision({
            actor: "human:approval-config",
            action: "approval_mode_change",
            target: "team.json",
            decision: targetMode,
            rule: `prev=${prev.mode}`,
            layer: "L0-config",
            detail: `source=hot pane=${approverPaneResult.action}`,
          });
          emitDaemonEvent("approval.mode_changed", "config", "approval", {
            prev_mode: prev.mode,
            mode: targetMode,
            approver_pane_result: approverPaneResult,
          });
        } else if (policyPatch) {
          auditApprovalDecision({
            actor: "human:approval-config",
            action: "approval_policy_change",
            target: "team.json",
            decision: "updated",
            rule: Object.keys(policyPatch).join(","),
            layer: "L0-config",
          });
          emitDaemonEvent("approval.mode_changed", "config", "approval", {
            prev_mode: prev.mode,
            mode: targetMode,
            policy_updated: true,
          });
        }
        return sendJson(res, 200, {
          ...approvalConfigPayload(),
          prev_mode: prev.mode,
          approver_pane_result: approverPaneResult,
        });
      }
      if (req.method === "GET" && pathname === "/approval/allowlist") {
        return sendJson(res, 200, { ok: true, session_id: sessId, rules: getSessionRules() });
      }
      const allowlistDelMatch = pathname.match(/^\/approval\/allowlist\/([^/]+)$/);
      if (req.method === "DELETE" && allowlistDelMatch) {
        const id = decodeURIComponent(allowlistDelMatch[1]);
        const res2 = store.removeAllowlistRule(id);
        return sendJson(res, 200, { ok: true, ...res2 });
      }
      if (req.method === "DELETE" && pathname === "/approval/allowlist") {
        const res2 = store.clearSessionAllowlist(sessId);
        return sendJson(res, 200, { ok: true, cleared: res2.cleared });
      }

      // Approvals & Native Hook
      if (req.method === "GET" && pathname === "/approvals") {
        const rows = store.listApprovals(url.searchParams.get("status") || "pending").map((row) => {
          const { cleanup_json, ...base } = row;
          const cleanup_targets = parseCleanupTargets(cleanup_json);
          let suggested_rule = null;
          try {
            const derived = deriveAllowlistPattern({
              kind: row.kind,
              command: row.command,
              target_path: row.target_path,
              member_id: row.member_id,
              hard_deny: Number(row.hard_deny) === 1,
            });
            suggested_rule = {
              allowlistable: derived?.allowlistable === true,
              kind: derived?.kind || row.kind,
              pattern: derived?.pattern || "",
              display_label: derived?.display_label || "",
              reason_if_disabled: derived?.reason_if_disabled || "",
            };
          } catch {}
          return { ...base, cleanup_targets, hard_deny: Number(row.hard_deny) === 1, suggested_rule };
        });
        return sendJson(res, 200, { ok: true, approvals: rows });
      }
      if (req.method === "POST" && pathname === "/hook/pre-tool-use") {
        const body = await readJsonBody(req);
        const member = body.member_id ? store.getMember(body.member_id) : (body.pane_id != null ? store.getMemberByPane(body.pane_id) : null);
        const evalReq = {
          pane_id: body.pane_id ?? member?.pane_id ?? null,
          window_id: body.window_id ?? member?.window_id ?? null,
          member_id: body.member_id || member?.id || "unknown",
          member_role: member?.role || "worker",
          source: "hook",
          kind: body.kind || "command",
          tool_name: body.tool_name || "Bash",
          command: body.command || "",
          target_path: body.target_path || "",
          worktree: body.worktree || member?.worktree || null,
          policy: body.policy || (member?.worktree ? "worktree" : "mailbox"),
          is_pm: (body.member_id || member?.id) === "pm",
        };
        const evalRes = await evaluateRequest(evalReq);
        if (evalRes.decision === "allow") {
          resetDenyStreak(evalReq.member_id);
          auditApprovalDecision({
            actor: `hook:${evalRes.layer}`,
            action: "pre_tool_use",
            target: evalReq.member_id,
            member_id: evalReq.member_id,
            kind: evalReq.kind,
            command: evalReq.command,
            target_path: evalReq.target_path,
            decision: "allowed",
            rule: evalRes.rule,
            layer: evalRes.layer,
            risk: evalRes.risk,
            source: "hook",
            detail: evalReq.command || evalReq.target_path,
            meta: cleanupAuditMeta(evalRes.cleanup_targets),
          });
          return sendJson(res, 200, { ok: true, decision: "allow", ...evalRes });
        }
        const escalation = escalateVerdict({
          req: evalReq,
          evalRes,
          fingerprint: computeFingerprint(evalReq),
          source: "hook",
        });
        if (escalation.denied) {
          return sendJson(res, 200, {
            ok: true,
            decision: "deny",
            redline_id: escalation.redline_id,
            reason: escalation.reason,
            suggestion_zh: escalation.suggestion_zh,
            message_for_agent: `命令已被本地安全红线拦截（${escalation.reason}）。请勿重试该高危命令。推荐安全替代方案：${escalation.suggestion_zh}。`,
            ...evalRes,
            decision: "deny",
          });
        }
        return sendJson(res, 200, {
          ok: true,
          ...evalRes,
          decision: "ask",
          approval_id: escalation.approval_id,
          suggestion_zh: escalation.suggestion_zh,
        });
      }
      const aprDecideMatch = pathname.match(/^\/approvals\/([^/]+)\/decide$/);
      if (req.method === "POST" && aprDecideMatch) {
        const body = await readJsonBody(req);
        const aid = decodeURIComponent(aprDecideMatch[1]);
        const rowBefore = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(aid);
        if (!rowBefore) return sendJson(res, 404, { ok: false, error: "approval_not_found" });
        let insertedRule = null;
        let cascadedIds = [];
        if (body.allow_similar) {
          // Server re-derives the rule; a client-supplied `pattern` is ignored on purpose.
          const derived = deriveAllowlistPattern({
            kind: rowBefore.kind,
            command: rowBefore.command,
            target_path: rowBefore.target_path,
            member_id: rowBefore.member_id,
            hard_deny: Number(rowBefore.hard_deny) === 1,
          });
          if (!derived?.allowlistable) return sendJson(res, 400, { ok: false, error: "pattern_not_allowlistable" });
          if (String(body.status || "allowed") !== "allowed") {
            return sendJson(res, 400, { ok: false, error: "allow_similar_requires_allowed" });
          }
          insertedRule = derived;
        }
        const row = store.decideApproval(aid, {
          status: body.status || "allowed",
          decided_by: body.decided_by || "human",
          reason: body.reason || "",
        });
        auditApprovalDecision({
          actor: `human:${body.decided_by || "human"}`,
          action: "approval_decide",
          target: row?.member_id || "",
          member_id: row?.member_id,
          pane_id: row?.pane_id,
          kind: row?.kind,
          command: row?.command,
          target_path: row?.target_path,
          decision: row?.status || "",
          rule: row?.redline_id || "",
          layer: "L0-human",
          risk: row?.risk || "",
          source: row?.source || "",
          detail: body.reason || "",
          meta: cleanupAuditMeta(parseCleanupTargets(row?.cleanup_json)),
        });
        let verified = null;
        if (row && row.source === "screen" && row.pane_id != null && enablePebrel) {
          if (row.status === "allowed" || row.status === "denied") {
            const seqBefore = await readPaneSeqFromList(row.pane_id);
            const key = row.status === "allowed" ? "enter" : "escape";
            const sent = await sendKeyToPane(row.pane_id, row.window_id, key);
            if (sent?.ok) {
              const check = await verifyPaneLeftAttention(row.pane_id, row.window_id, seqBefore, 1500);
              verified = check.verified;
            } else {
              verified = false;
            }
          }
        }
        if (row?.status === "allowed") resetDenyStreak(row.member_id);
        if (insertedRule) {
          try {
            const savedRule = store.insertAllowlistRule({
              session_id: sessId,
              kind: insertedRule.kind,
              pattern: insertedRule.pattern,
              display_label: insertedRule.display_label || insertedRule.pattern,
              scope: insertedRule.scope || "project",
              created_by: body.decided_by || "human",
              source_approval_id: row.id,
              sample_command: row.command || row.target_path || "",
            });
            cascadedIds = cascadeAllowlist(savedRule);
          } catch {}
        }
        return sendJson(res, 200, {
          ok: true,
          approval: row,
          verified,
          ...(insertedRule ? { rule: insertedRule, cascaded_ids: cascadedIds } : {}),
        });
      }

      // Manual reconcile trigger
      if (req.method === "POST" && pathname === "/reconcile") {
        await reconcile({ scanPanes: enablePebrel });
        return sendJson(res, 200, { ok: true, seq: store.latestSeq() });
      }

      // Streamable HTTP MCP Endpoint (`POST /mcp?member=<id>`) — ZERO stdio child processes, ZERO Windows conhost black windows!
      if (req.method === "POST" && pathname === "/mcp") {
        const rpc = await readJsonBody(req);
        const memberId = url.searchParams.get("member") || "agent";
        const { id, method, params } = rpc || {};
        if (id === undefined) {
          res.writeHead(202);
          return res.end();
        }
        const MCP_TOOLS = [
          { name: "team_members", description: "List all team members, roles, live states, worktrees, and current jobs.", inputSchema: { type: "object", properties: {} } },
          { name: "team_send", description: "Send a reliable, ACK-tracked message to another team member.", inputSchema: { type: "object", required: ["to", "body"], properties: { to: { type: "string" }, body: { type: "string" }, thread_id: { type: "string" }, kind: { type: "string" }, reply_to: { type: "string" }, attachments: { type: "array", items: { type: "string" } }, from: { type: "string" } } } },
          { name: "team_inbox", description: "Read your inbox: auto-claims assigned jobs, returns { jobs, messages }.", inputSchema: { type: "object", properties: { member_id: { type: "string" }, include_acked: { type: "boolean" } } } },
          { name: "team_ack", description: "Acknowledge receipt/processing of a message by id.", inputSchema: { type: "object", required: ["message_id"], properties: { message_id: { type: "string" } } } },
          { name: "team_ask", description: "Ask a blocking question to another member and wait for reply.", inputSchema: { type: "object", required: ["to", "question"], properties: { to: { type: "string" }, question: { type: "string" }, thread_id: { type: "string" }, timeout_sec: { type: "number" } } } },
          { name: "job_enqueue", description: "Enqueue a new DAG job into the Task Pool.", inputSchema: { type: "object", required: ["run_id", "title"], properties: { id: { type: "string" }, run_id: { type: "string" }, title: { type: "string" }, role: { type: "string" }, priority: { type: "number" }, depends_on: { type: "array", items: { type: "string" } }, brief_path: { type: "string" }, report_path: { type: "string" }, max_rework: { type: "number" } } } },
          { name: "job_list", description: "List jobs in the Task Pool.", inputSchema: { type: "object", properties: { run_id: { type: "string" } } } },
          { name: "job_claim", description: "Claim a queued job (queued -> running).", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, member_id: { type: "string" } } } },
          { name: "job_ack", description: "Acknowledge an assigned (待签收) job -> running. Errors: lease_expired / job_not_assigned.", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, member_id: { type: "string" } } } },
          { name: "job_complete", description: "Mark a job done/failed/review and notify PM.", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, status: { type: "string" }, summary: { type: "string" }, report_path: { type: "string" }, enqueue_merge: { type: "boolean" }, diff_stat: { type: "string" } } } },
          { name: "job_rework", description: "Send a job back to queued for rework.", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, reason: { type: "string" }, brief_path: { type: "string" } } } },
          { name: "job_update", description: "Edit a queued job (only state=queued; otherwise 409).", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, title: { type: "string" }, role: { type: "string" }, priority: { type: "number" }, depends_on: { type: "array", items: { type: "string" } }, brief_path: { type: "string" }, report_path: { type: "string" }, summary: { type: "string" } } } },
          { name: "job_delete", description: "Delete a queued job (only state=queued; otherwise 409).", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, reason: { type: "string" } } } },
          { name: "merge_queue_list", description: "List worktree branches queued for merge.", inputSchema: { type: "object", properties: { run_id: { type: "string" } } } },
          { name: "merge_enqueue", description: "Preflight + enqueue a job's worktree branch into the serial Merge Queue, then wake the worker.", inputSchema: { type: "object", properties: { job_id: { type: "string" }, run_id: { type: "string" }, member_id: { type: "string" }, repo_root: { type: "string" }, branch: { type: "string" }, worktree: { type: "string" }, source_sha: { type: "string" }, base_branch: { type: "string" }, diff_stat: { type: "string" }, verify_cmd: { type: "string" }, priority: { type: "number" } } } },
          { name: "merge_retry", description: "Requeue a conflict/failed merge item (optionally with a new source_sha) and wake the worker.", inputSchema: { type: "object", required: ["merge_id"], properties: { merge_id: { type: "number" }, source_sha: { type: "string" } } } },
          { name: "memory_skeleton_read", description: "Read MEMORY.md skeleton (path/exists/content/line_count/byte_length/updated_at).", inputSchema: { type: "object", properties: {} } },
          { name: "memory_skeleton_update", description: "Curator-only: overwrite MEMORY.md (UTF-8 no BOM, <=80 lines / 6KB, no secrets).", inputSchema: { type: "object", required: ["content"], properties: { content: { type: "string" }, actor_id: { type: "string" } } } },
          { name: "memory_propose", description: "Propose a candidate memory (never auto-active).", inputSchema: { type: "object", required: ["title", "rule"], properties: { title: { type: "string" }, rule: { type: "string" }, scope: { type: "string" }, role: { type: "string" }, triggers: { type: "array", items: { type: "string" } }, rationale: { type: "string" }, source_run: { type: "string" }, source_job: { type: "string" }, proposed_by: { type: "string" } } } },
          { name: "memory_list", description: "List memories by status/role/scope/query; includes queue stats.", inputSchema: { type: "object", properties: { status: { type: "string" }, role: { type: "string" }, scope: { type: "string" }, q: { type: "string" }, stale_days: { type: "number" }, limit: { type: "number" } } } },
          { name: "memory_curate", description: "Curator-only: approve/update/supersede/reject a candidate memory.", inputSchema: { type: "object", required: ["memory_id", "action"], properties: { memory_id: { type: "string" }, action: { type: "string" }, patch: { type: "object" }, replacement_id: { type: "string" }, replacement: { type: "object" }, reason: { type: "string" }, actor_id: { type: "string" } } } },
          { name: "run_distill", description: "Curator-only: mark a run distilled (unblock gc); optional auto_gc.", inputSchema: { type: "object", required: ["run_id"], properties: { run_id: { type: "string" }, auto_gc: { type: "boolean" }, actor_id: { type: "string" } } } },
          { name: "bus_gc", description: "Curator-only: run bus GC (dry_run defaults to true).", inputSchema: { type: "object", properties: { dry_run: { type: "boolean" }, policy: { type: "object" }, actor_id: { type: "string" } } } },
        ];
        if (method === "initialize") {
          return sendJson(res, 200, { jsonrpc: "2.0", id, result: { protocolVersion: "2024-11-05", capabilities: { tools: {} }, serverInfo: { name: "pebrel-orch-mcp", version: "2.1.0" } } });
        }
        if (method === "ping") {
          return sendJson(res, 200, { jsonrpc: "2.0", id, result: {} });
        }
        if (method === "tools/list") {
          return sendJson(res, 200, { jsonrpc: "2.0", id, result: { tools: MCP_TOOLS } });
        }
        if (method === "tools/call") {
          const tn = params?.name;
          const ta = params?.arguments || {};
          let resultObj;
          const mcpForbidden = (action, target = "") => {
            try {
              store.recordAudit({ actor: memberId, action, target, decision: "denied", rule: "curation_forbidden" });
            } catch {}
            return sendJson(res, 200, {
              jsonrpc: "2.0",
              id,
              result: { content: [{ type: "text", text: JSON.stringify({ ok: false, error: "curation_forbidden" }) }], isError: true },
            });
          };
          if (tn === "team_members") resultObj = { ok: true, members: store.listMembers() };
          else if (tn === "team_send") {
            resultObj = { ok: true, message: store.sendMessage({ from_id: ta.from || memberId, to_id: ta.to, body: ta.body, thread_id: ta.thread_id || "general", kind: ta.kind || (ta.reply_to ? "reply" : "chat"), reply_to: ta.reply_to || null, attachments: ta.attachments || [] }) };
            setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          } else if (tn === "team_inbox") {
            const inboxMember = ta.member_id || memberId;
            const pkg = store.packageInbox(inboxMember, { include_acked: Boolean(ta.include_acked) });
            const enriched = enrichInboxWithMemories(inboxMember, pkg);
            resultObj = { ok: true, jobs: pkg.jobs, messages: pkg.messages, ...enriched };
          } else if (tn === "team_ack") {
            resultObj = { ok: true, message: store.ackMessage(ta.message_id, memberId) };
          } else if (tn === "team_ask") {
            const qMsg = store.sendMessage({ from_id: memberId, to_id: ta.to, body: ta.question, thread_id: ta.thread_id || "general", kind: "ask" });
            setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
            const deadline = Date.now() + Math.min(300, Math.max(2, Number(ta.timeout_sec ?? 60))) * 1000;
            let reply = null;
            while (Date.now() < deadline) {
              const reps = store.listRepliesTo(qMsg.id);
              if (reps.length > 0) {
                reply = reps[reps.length - 1];
                break;
              }
              await new Promise((r) => setTimeout(r, 350));
            }
            resultObj = { ok: true, question_id: qMsg.id, answered: Boolean(reply), reply };
          } else if (tn === "job_enqueue") {
            resultObj = { ok: true, job: store.enqueueJob(ta) };
            setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          } else if (tn === "job_list") {
            resultObj = { ok: true, jobs: store.listJobs(ta.run_id || null) };
          } else if (tn === "job_claim") {
            const claimer = ta.member_id || memberId;
            const claimedJob = store.claimJob(ta.job_id, claimer);
            const enriched = enrichInboxWithMemories(claimer, { jobs: [claimedJob] });
            resultObj = { ok: true, job: claimedJob, ...enriched };
          } else if (tn === "job_ack") {
            try {
              resultObj = { ok: true, job: store.ackJob(ta.job_id, ta.member_id || memberId) };
            } catch (err) {
              if (!err?.code) throw err;
              const errBody = { ok: false, error: err.code };
              if (err.state) errBody.state = err.state;
              return sendJson(res, 200, { jsonrpc: "2.0", id, result: { content: [{ type: "text", text: JSON.stringify(errBody) }], isError: true } });
            }
          } else if (tn === "job_complete") {
            let comp;
            try {
              comp = await completeJobWithPreflight(ta.job_id, ta);
            } catch (err) {
              if (!err?.code) throw err;
              const errBody = { ok: false, error: err.code };
              for (const key of ["state", "field", "files", "file_count"]) {
                if (err?.[key] !== undefined) errBody[key] = err[key];
              }
              return sendJson(res, 200, { jsonrpc: "2.0", id, result: { content: [{ type: "text", text: JSON.stringify(errBody) }], isError: true } });
            }
            const pm = store.getMember("pm");
            if (pm) {
              store.sendMessage({ thread_id: `run:${comp.job.run_id}`, from_id: comp.job.assigned_to || memberId, to_id: "pm", kind: "wake", body: `Job ${comp.job.id} (${comp.job.title}) finished with status=${comp.job.state}. ${comp.job.report_path ? `Report: ${comp.job.report_path}` : ""} ${comp.job.summary || ""}`.trim() });
            }
            setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
            resultObj = { ok: true, ...comp };
          } else if (tn === "merge_enqueue") {
            try {
              resultObj = { ok: true, ...(await enqueueMergeRequest(ta, { actor: memberId })) };
            } catch (err) {
              if (!err?.code) throw err;
              const errBody = { ok: false, error: err.code };
              for (const key of ["state", "field", "files", "file_count"]) {
                if (err?.[key] !== undefined) errBody[key] = err[key];
              }
              return sendJson(res, 200, { jsonrpc: "2.0", id, result: { content: [{ type: "text", text: JSON.stringify(errBody) }], isError: true } });
            }
          } else if (tn === "merge_retry") {
            try {
              resultObj = { ok: true, item: await retryMergeRequest(ta.merge_id, ta) };
            } catch (err) {
              if (!err?.code) throw err;
              const errBody = { ok: false, error: err.code };
              for (const key of ["state", "field"]) {
                if (err?.[key] !== undefined) errBody[key] = err[key];
              }
              return sendJson(res, 200, { jsonrpc: "2.0", id, result: { content: [{ type: "text", text: JSON.stringify(errBody) }], isError: true } });
            }
          } else if (tn === "job_rework") {
            const reworkedJob = store.reworkJob(ta.job_id, { reason: ta.reason || "", brief_path: ta.brief_path || null });
            const captured = captureReworkMemory(reworkedJob, ta.reason || "", ta.auto_memory);
            setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
            resultObj = { ok: true, job: reworkedJob, ...captured };
          } else if (tn === "job_update" || tn === "job_delete") {
            // Business errors (404/409/400) must stay a JSON-RPC 200 with result.isError,
            // never fall through to the HTTP catch which would drop the JSON-RPC envelope.
            try {
              if (tn === "job_update") resultObj = { ok: true, job: store.updateQueuedJob(ta.job_id, ta) };
              else resultObj = { ok: true, deleted: store.deleteQueuedJob(ta.job_id) };
              setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
            } catch (err) {
              if (!err?.code) throw err;
              const errBody = { ok: false, error: err.code };
              if (err.state) errBody.state = err.state;
              if (err.field) errBody.field = err.field;
              return sendJson(res, 200, { jsonrpc: "2.0", id, result: { content: [{ type: "text", text: JSON.stringify(errBody) }], isError: true } });
            }
          } else if (tn === "merge_queue_list") {
            resultObj = { ok: true, items: store.listMergeQueue(ta.run_id || null) };
          } else if (tn === "memory_skeleton_read") {
            const sk = readSkeleton(absBus);
            resultObj = {
              ok: true,
              ...sk,
              max_lines: MAX_SKELETON_LINES,
              updated_at: sk.exists ? skeletonUpdatedAt(sk.path) : null,
            };
          } else if (tn === "memory_propose") {
            const created = store.createMemory(
              { ...ta, status: "candidate", proposed_by: ta.proposed_by || memberId },
              { secrets: [token], actor: memberId },
            );
            resultObj = { ok: true, ...created };
          } else if (tn === "memory_list") {
            resultObj = { ok: true, memories: store.listMemories(pickMemoryListArgs(ta)), stats: store.memoryStats() };
          } else if (tn === "memory_skeleton_update") {
            if (!isCurator(memberId)) return mcpForbidden("memory_skeleton_update");
            const written = writeSkeletonAtomic(absBus, ta.content, { secrets: [token] });
            try {
              store.recordAudit({ actor: memberId, action: "memory_skeleton_update", target: written.path, decision: "allowed", rule: "memory_skeleton", detail: `lines=${written.line_count}` });
              store.withTx((emit) => {
                emit("memory.skeleton_updated", "memory", written.path, { actor: memberId, line_count: written.line_count });
                return null;
              });
            } catch {}
            resultObj = { ok: true, ...written };
          } else if (tn === "memory_curate") {
            if (!isCurator(memberId)) return mcpForbidden("memory_curate", ta.memory_id || "");
            resultObj = {
              ok: true,
              ...store.curateMemory(ta.memory_id, {
                action: ta.action,
                actor_id: memberId,
                patch: ta.patch || null,
                replacement_id: ta.replacement_id || null,
                replacement: ta.replacement || null,
                reason: ta.reason || "",
                secrets: [token],
              }),
            };
          } else if (tn === "run_distill") {
            if (!isCurator(memberId)) return mcpForbidden("run_distill", ta.run_id || "");
            const run = store.markRunDistilled(ta.run_id);
            let gc = null;
            if (ta.auto_gc === true) {
              gc = runGc({ busDir: absBus, store, policy: { ...pickGcPolicy(ta.policy), offline: true }, dryRun: false });
            }
            try {
              store.recordAudit({ actor: memberId, action: "run_distill", target: String(ta.run_id || ""), decision: "allowed", rule: "memory_distill" });
            } catch {}
            resultObj = { ok: true, run, gc };
          } else if (tn === "bus_gc") {
            if (!isCurator(memberId)) return mcpForbidden("bus_gc");
            const dryRun = ta.dry_run !== false;
            const policy = { ...pickGcPolicy(ta.policy || ta), offline: true };
            const out = runGc({ busDir: absBus, store, policy, dryRun });
            if (policy.prune_worktrees) {
              out.worktrees = await pruneOrphanWorktrees({ busDir: absBus, store, dryRun });
            }
            try {
              store.recordAudit({ actor: memberId, action: "bus_gc", target: absBus, decision: "allowed", rule: "gc", detail: `dry_run=${Boolean(out.dry_run)}` });
            } catch {}
            resultObj = { ok: true, ...out };
          } else {
            return sendJson(res, 200, { jsonrpc: "2.0", id, result: { content: [{ type: "text", text: JSON.stringify({ ok: false, error: `unknown tool: ${tn}` }) }], isError: true } });
          }
          return sendJson(res, 200, { jsonrpc: "2.0", id, result: { content: [{ type: "text", text: JSON.stringify(resultObj, null, 2) }], isError: false } });
        }
        return sendJson(res, 200, { jsonrpc: "2.0", id, error: { code: -32601, message: `Method not found: ${method}` } });
      }

      return sendJson(res, 404, { ok: false, error: `not_found:${pathname}` });
    } catch (err) {
      const status = Number(err?.status) || 400;
      const body = { ok: false, error: err?.code || String(err?.message || err) };
      for (const key of ["state", "field", "pattern", "line_count", "byte_length", "max_lines", "max_bytes", "limit", "action", "files", "file_count", "merge_skipped"]) {
        if (err?.[key] !== undefined) body[key] = err[key];
      }
      return sendJson(res, status, body);
    }
  });

  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, host, resolve);
  });

  const addr = server.address();
  const baseUrl = `http://${host}:${addr.port}`;
  const meta = {
    pid: process.pid,
    url: baseUrl,
    port: addr.port,
    host,
    token,
    db_path: dbPath,
    bus_dir: absBus,
    project_root: absRoot,
    runtime: wslRuntime ? "wsl" : "local",
    wsl_distro: wslRuntime ? wslDistro() : null,
    wsl_user: wslRuntime ? wslUser() : null,
    started_at: new Date().toISOString(),
    session_id: sessId,
    approval_mode: currentMode(),
  };
  fs.writeFileSync(daemonMetaPath(absBus), JSON.stringify(meta, null, 2), { mode: 0o600 });

  // P26: companion script supervisor (loads scripts.json, auto-starts `auto_start` entries).
  scriptSupervisor = new ScriptSupervisor({
    busDir: absBus,
    store,
    daemonUrl: baseUrl,
    daemonToken: token,
    onEvent: onScriptEvent,
    now: () => nowFn(),
    setTimer,
    clearTimer,
  });
  try {
    await scriptSupervisor.init();
  } catch (err) {
    console.warn(`[orch-daemon] scripts init failed: ${err?.message || err}`);
  }

  // Optional Hub self-registration. Never blocks or degrades standalone operation.
  // WSL (mechanism B): 800ms probe; a NAT-mode failure stays silent and the DrvFs
  // beacon (mechanism A) carries discovery. Windows keeps its original behaviour.
  let hubTimer = null;
  let hubRegistered = false;
  let httpPushUnavailable = false;
  const startHubHeartbeat = () => {
    if (hubTimer) return;
    hubTimer = setInterval(() => {
      hubPost(effectiveHubUrl, effectiveHubToken, "/api/daemons/heartbeat", { pid: process.pid, url: baseUrl, port: addr.port, project_id: hubProjectId || undefined }).catch(() => {});
    }, 15_000);
    hubTimer.unref();
  };
  if (effectiveHubUrl) {
    const registerBody = {
      root: absRoot,
      name: path.basename(absRoot),
      bus: absBus,
      pid: process.pid,
      url: baseUrl,
      port: addr.port,
      project_id: hubProjectId || undefined,
    };
    if (wslRuntime) {
      const toUnc = (p) => { try { return linuxToWslUnc(p, wslDistroName); } catch { return null; } };
      registerBody.runtime = "wsl";
      registerBody.wsl = {
        distro: wslDistroName,
        user: wslUser(),
        linux_root: absRoot,
        linux_bus: absBus,
        unc_root: toUnc(absRoot),
        unc_bus: toUnc(absBus),
      };
    }
    hubPost(effectiveHubUrl, effectiveHubToken, "/api/daemons/register", registerBody, wslRuntime ? 800 : 3000)
      .then(() => {
        hubRegistered = true;
        startHubHeartbeat();
      })
      .catch((err) => {
        if (wslRuntime) {
          httpPushUnavailable = true; // NAT mode is expected to fail; beacon channel covers discovery
        } else {
          console.warn(`[orch-daemon] hub register failed: ${err?.message || err}`);
          startHubHeartbeat();
        }
      });
  }
  void httpPushUnavailable;

  // Mechanism A (DrvFs beacon): WSL-only, zero effect on Windows daemons.
  let wslBeacon = null;
  if (wslRuntime) {
    try {
      const beaconHubDir = hubDir || resolveWindowsHubDir();
      if (beaconHubDir) {
        let teamDocForBeacon = null;
        try {
          teamDocForBeacon = JSON.parse(fs.readFileSync(path.join(absBus, "team.json"), "utf8").replace(/^\uFEFF/, ""));
        } catch {}
        wslBeacon = startWslBeacon({
          hubDir: beaconHubDir,
          distro: wslDistroName || "wsl",
          user: wslUser(),
          linuxRoot: absRoot,
          linuxBus: absBus,
          name: teamDocForBeacon?.team_name || path.basename(absRoot),
          group: group || teamDocForBeacon?.group || path.basename(absRoot),
          projectId: hubProjectId || null,
          host,
          port: addr.port,
          url: baseUrl,
          token,
        });
      }
    } catch (err) {
      console.warn(`[orch-daemon] wsl beacon init failed: ${err?.message || err}`);
    }
  }

  // Pebrel push-driven bridge (`ctl subscribe` NDJSON) + low-frequency safety reconciliation.
  // Disconnected -> bridge keeps a 2s `pane list` fallback; reconcile itself still runs at 30s.
  const bridgeCli = getPebrelCli();
  const bridgeCliReady =
    Boolean(pebrelSubscribeFn) || wslRuntime || (path.isAbsolute(bridgeCli) && fs.existsSync(bridgeCli));
  if (enablePebrel && attention.bridge && bridgeCliReady) {
    try {
      attention.bridge.start();
    } catch {}
  }

  const fallbackTimer = setInterval(() => {
    reconcile({ scanPanes: enablePebrel }).catch(() => {});
  }, 30_000);
  fallbackTimer.unref();

  // Unattended / escalation timeout sweeper (10s + immediate first pass for restarts).
  let sweepTimer = null;
  const sweepIntervalMs = 10_000;
  const sweepTick = () => {
    sweepApprovals().catch(() => {});
  };
  sweepTick();
  sweepTimer = setInterval(sweepTick, sweepIntervalMs);
  sweepTimer.unref();

  // One keepalive sweep. Guard rails: active run required, only idle PM-type members, hard cap.
  async function keepaliveTick() {
    if (!keepalive.enabled) return { ok: true, sent: 0, skipped: true, running_jobs: 0 };
    const running = store.listJobs().filter((j) => j.state === "running");
    if (running.length === 0) {
      keepalive.counts.clear();
      return { ok: true, sent: 0, skipped: false, running_jobs: 0 };
    }
    const jobIds = running.map((j) => j.id);
    const members = store.listMembers();
    const targets = new Set();
    let sent = 0;
    for (const m of members) {
      if (!isKeepaliveTarget(m)) {
        keepalive.counts.delete(m.id);
        continue;
      }
      targets.add(m.id);
      const prev = keepalive.counts.get(m.id) || 0;
      if (prev >= keepalive.maxCount) continue;
      const n = prev + 1;
      const text =
        `[状态同步/缓存保活 ${n}/${keepalive.maxCount}] 当前仍有 ${running.length} 个任务执行中 ` +
        `(${jobIds.slice(0, 3).join(", ")}${running.length > 3 ? "…" : ""})，无需操作，回复 OK 即可。`;
      let res;
      try {
        res = await sendToPane(m.pane_id, m.window_id ?? null, text);
      } catch {
        res = { ok: false };
      }
      if (!res || res.ok === false) continue; // pane send failure: don't count, don't crash
      keepalive.counts.set(m.id, n);
      sent += 1;
      const ts = new Date(nowFn()).toISOString();
      try {
        store.db.prepare("UPDATE members SET last_active_at=?, updated_at=? WHERE id=?").run(ts, ts, m.id);
      } catch {}
      try {
        store.recordAudit({
          actor: "scheduler:keepalive",
          action: "cache_keepalive",
          target: m.id,
          decision: "sent",
          rule: `count=${n}/${keepalive.maxCount}`,
          detail: `jobs=${jobIds.join(",")}`,
        });
      } catch {}
    }
    for (const id of [...keepalive.counts.keys()]) {
      if (!targets.has(id)) keepalive.counts.delete(id);
    }
    return { ok: true, sent, skipped: false, running_jobs: running.length };
  }

  let keepaliveTimer = null;
  if (keepalive.enabled) {
    keepaliveTimer = setInterval(() => {
      keepaliveTick().catch(() => {});
    }, keepalive.intervalMs);
    keepaliveTimer.unref();
  }

  async function stop() {
    clearInterval(fallbackTimer);
    clearInterval(recoveryTimer);
    if (sweepTimer) clearInterval(sweepTimer);
    if (keepaliveTimer) clearInterval(keepaliveTimer);
    if (hubTimer) clearInterval(hubTimer);
    try {
      engine?.stop();
    } catch {}
    try {
      if (scriptSupervisor) await scriptSupervisor.stopAll({ graceMs: 2000 });
    } catch {}
    if (wslBeacon) {
      try { wslBeacon.stop(); } catch {}
    }
    if (effectiveHubUrl && hubRegistered) {
      try {
        await hubPost(effectiveHubUrl, effectiveHubToken, "/api/daemons/unregister", { pid: process.pid, url: baseUrl, project_id: hubProjectId || undefined }, 2000);
      } catch {}
    }
    unsubEvents();
    unsubDistill();
    memoryHitCache.clear();
    distillNotified.clear();
    try {
      attention.dispatcher?.stopAll();
    } catch {}
    try {
      attention.bridge?.stop();
    } catch {}
    for (const c of sseClients) {
      try {
        c.end();
      } catch {}
    }
    sseClients.clear();
    await new Promise((r) => server.close(r));
    store.close();
  }

  // P22-4b startup recovery (spec §5.4 / E6): reset rows that were mid-flight
  // when the daemon died, scrub leftover `_merge` slot state, then wake the
  // worker for every repo that still has runnable items.
  let mergeRecovery = { requeued: 0, cleaned_slots: [] };
  try {
    mergeRecovery = await recoverStaleMergeItems(store, { policy: mergePolicy(), log: mergeLog });
  } catch (e) {
    mergeLog({ level: "warn", msg: "merge_recovery_failed", error: String(e?.message || e) });
  }
  try {
    const repos = [...new Set(store.listMergeItems({ status: "queued" }).map((r) => r.repo_root).filter(Boolean))];
    for (const repo of repos) kickMerge(repo);
  } catch (e) {
    mergeLog({ level: "warn", msg: "merge_startup_kick_failed", error: String(e?.message || e) });
  }

  return {
    server,
    store,
    approver,
    meta,
    reconcile,
    stop,
    recovery: engine,
    scripts: scriptSupervisor,
    recoveryTick,
    keepaliveTick,
    attention,
    sweepApprovals,
    getApprovalConfig: approvalConfigPayload,
    session_id: sessId,
    mergeWorker,
    mergeRecovery,
    merge: {
      enqueue: enqueueMergeRequest,
      retry: retryMergeRequest,
      cancel: cancelMergeRequest,
      drain: drainMergeQueue,
      completeJob: completeJobWithPreflight,
    },
  };
}

function parseCliArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (!a.startsWith("--")) continue;
    const eq = a.indexOf("=");
    if (eq > 0) {
      out[a.slice(2, eq)] = a.slice(eq + 1);
    } else {
      const next = argv[i + 1];
      if (next !== undefined && !next.startsWith("--")) {
        out[a.slice(2)] = next;
        i += 1;
      } else {
        out[a.slice(2)] = true;
      }
    }
  }
  return out;
}

function parseGuardSpec(raw) {
  const s = String(raw || "agy:gemini-4-hydrogen-low:low").trim();
  const parts = s.split(":");
  return {
    cli: parts[0] || "agy",
    model: parts[1] || "gemini-4-hydrogen-low",
    effort: parts[2] || "low",
  };
}

function approvalError(code, detail = null) {
  return Object.assign(new Error(code), { code, status: 400, detail });
}

function parseTimeoutSec(value) {
  if (value == null || value === "") return null;
  const n = Number(value);
  if (!Number.isFinite(n) || n < 0) return null;
  return Math.floor(n);
}

// Validate + normalize an incoming `approval_policy` patch (PUT /approval/config).
// Unknown keys are preserved (approver.normalizePolicy keeps them verbatim).
function validateApprovalPolicyInput(input) {
  if (input == null) return {};
  if (typeof input !== "object" || Array.isArray(input)) throw approvalError("invalid_approval_policy");
  const out = { ...input };
  if (out.unattended !== undefined) {
    out.unattended_mode = out.unattended === true;
    delete out.unattended;
  }
  if (out.timeout_action !== undefined && String(out.timeout_action) !== "deny") {
    throw approvalError("invalid_approval_policy", "timeout_action");
  }
  if (out.escalation_timeout_sec !== undefined) {
    const n = Number(out.escalation_timeout_sec);
    if (!Number.isInteger(n) || n < 0 || n > 86400) throw approvalError("invalid_approval_policy", "escalation_timeout_sec");
    out.escalation_timeout_sec = n;
  }
  if (out.max_consecutive_denies_per_job !== undefined) {
    const n = Number(out.max_consecutive_denies_per_job);
    if (!Number.isInteger(n) || n < 1 || n > 10) {
      throw approvalError("invalid_approval_policy", "max_consecutive_denies_per_job");
    }
  }
  for (const key of ["unattended_mode", "allow_session_rules_in_manual", "audit_file_mirror", "block_all_git_push", "optional_http_review"]) {
    if (out[key] !== undefined && typeof out[key] !== "boolean") throw approvalError("invalid_approval_policy", key);
  }
  for (const key of ["protected_branches", "protected_cleanup_paths", "extra_write_roots", "extra_redline_patterns"]) {
    if (out[key] !== undefined && (!Array.isArray(out[key]) || out[key].some((v) => typeof v !== "string"))) {
      throw approvalError("invalid_approval_policy", key);
    }
  }
  if (out.extra_redline_patterns) {
    for (const p of out.extra_redline_patterns) {
      if (p.length > 200) throw approvalError("invalid_approval_policy", "extra_redline_patterns");
      try {
        new RegExp(p);
      } catch {
        throw approvalError("invalid_approval_policy", "extra_redline_patterns");
      }
    }
  }
  return out;
}

function paneIsLive(runCli, paneId) {
  try {
    const r = runCli(["pane", "list"]);
    if (!r?.ok) return false;
    return (r.result?.panes || []).some((p) => Number(p.id) === Number(paneId));
  } catch {
    return false;
  }
}

function createApproverTab({ root, group, spec, label = null, windowId = null, runCli = runPebrelJson }) {
  const parsed = parseGuardSpec(spec);
  const cmd = [parsed.cli, "--model", parsed.model];
  if (parsed.effort) cmd.push(parsed.cli === "qodercli" ? "--reasoning-effort" : "--effort", parsed.effort);
  if (parsed.cli === "agy") cmd.push("--mode", "plan", "--project", "_pebrel-approver");
  if (parsed.cli === "qodercli") cmd.push("--no-session-persistence");
  let wslWrap = null;
  if (isWsl()) {
    try {
      wslWrap = wrapWslTabCommand(cmd, { distro: wslDistro(), cwd: root });
    } catch (e) {
      console.warn(`[orch-daemon] approver wsl wrap failed: ${e?.code || e?.message}`);
      return null;
    }
  }
  const makeArgs = (withGroup) => {
    const a = ["tab", "new"];
    const tabCwd = wslWrap ? wslWrap.tabCwd : root;
    if (tabCwd) a.push("--cwd", tabCwd);
    if (windowId != null) a.push("--window", String(windowId));
    if (withGroup && group) a.push("--group", String(group));
    a.push("--command", ...(wslWrap ? wslWrap.argv : cmd));
    return a;
  };
  let r = runCli(makeArgs(true), 12000);
  if ((!r?.ok || !r.result?.action?.pane_id) && group && /--group|unknown field/i.test(String(r?.error || ""))) {
    r = runCli(makeArgs(false), 12000);
  }
  const paneId = r?.result?.action?.pane_id;
  if (!r?.ok || paneId == null) {
    console.warn(`[orch-daemon] approver tab failed: ${r?.error || "tab_new_failed"}`);
    return null;
  }
  const wId = r.result.action.window_id;
  const win = (r.result.snapshot?.windows || []).find((w) => Number(w.id) === Number(wId));
  const tab = (win?.tabs || []).find((t) => (t.panes || []).some((p) => Number(p.id) === Number(paneId)));
  if (tab && label) {
    const renameArgs = ["tab", "rename", String(tab.index), label];
    if (wId != null) renameArgs.push("--window", String(wId));
    runCli(renameArgs, 5000);
  }
  return Number(paneId);
}

// Ensure the resident approver tab exists (reuse a live pane, else create one).
export function ensureApproverTab({ root, bus, group, spec, label = "v2/审批员", runCli = runPebrelJson } = {}) {
  const rawSpec = String(spec || "").trim();
  if (rawSpec === "off") return null;
  const effective = rawSpec || "agy:gemini-4-hydrogen-low:low";
  const v2Dir = path.join(bus, "v2");
  fs.mkdirSync(v2Dir, { recursive: true });
  const aprCfgPath = path.join(v2Dir, "approver.json");
  let cfg = {};
  try {
    cfg = JSON.parse(fs.readFileSync(aprCfgPath, "utf8")) || {};
  } catch {}
  if (cfg.conpty_pane_id != null && paneIsLive(runCli, cfg.conpty_pane_id)) {
    return Number(cfg.conpty_pane_id);
  }
  const paneId = createApproverTab({ root, group, spec: effective, label, runCli });
  if (paneId == null) return null;
  const parsed = parseGuardSpec(effective);
  fs.writeFileSync(
    aprCfgPath,
    JSON.stringify(
      { ...cfg, conpty_pane_id: paneId, guard_spec: `${parsed.cli}:${parsed.model}:${parsed.effort}` },
      null,
      2,
    ),
    "utf8",
  );
  return paneId;
}

function launchDaemonTab(args) {
  const root = path.resolve(String(args.root || process.cwd()));
  const bus = path.resolve(String(args.bus || path.join(root, ".agent-bus")));
  const v2Dir = path.join(bus, "v2");
  fs.mkdirSync(v2Dir, { recursive: true });
  const slug = String(args.slug || "v2").trim();
  const winId = args.window != null ? String(args.window) : null;
  const callerPane = process.env.PEBREL_PANE_ID ? String(process.env.PEBREL_PANE_ID) : null;

  // Inherit caller's tab group automatically unless --group is explicitly provided
  let targetGroup = args.group ? String(args.group).trim() : null;
  if (!targetGroup && callerPane) {
    const snap = runPebrelJson(["ctl", "snapshot"], 5000);
    if (snap?.ok) {
      for (const win of snap.result?.windows || []) {
        for (const tab of win.tabs || []) {
          if ((tab.panes || []).some((p) => String(p.id) === callerPane) && tab.group_id != null) {
            const grp = (win.tab_groups || []).find((g) => g.id === tab.group_id);
            targetGroup = grp?.name ? String(grp.name) : String(tab.group_id);
            break;
          }
        }
        if (targetGroup) break;
      }
    }
  }

  const createTabSafe = (cmdArgv) => {
    let wslWrap = null;
    if (isWsl()) {
      try {
        wslWrap = wrapWslTabCommand(cmdArgv, { distro: wslDistro(), cwd: root });
      } catch (e) {
        return { ok: false, error: e.code || String(e?.message || e) };
      }
    }
    const makeArgs = (withGroup) => {
      const a = ["tab", "new"];
      const tabCwd = wslWrap ? wslWrap.tabCwd : root;
      if (tabCwd) a.push("--cwd", tabCwd);
      if (winId) a.push("--window", winId);
      if (withGroup && targetGroup) a.push("--group", targetGroup);
      a.push("--command", ...(wslWrap ? wslWrap.argv : cmdArgv));
      return a;
    };
    let r = runPebrelJson(makeArgs(true), 12000);
    if ((!r?.ok || !r.result?.action?.pane_id) && targetGroup && /--group|unknown field/i.test(String(r?.error || ""))) {
      r = runPebrelJson(makeArgs(false), 12000);
    }
    return r;
  };

  // 1. Optional resident ConPTY Approver Tab (default: agy:gemini-4-hydrogen-low:low)
  let approverPaneId = null;
  if (args["approver-spec"] !== "off") {
    approverPaneId = ensureApproverTab({
      root,
      bus,
      group: targetGroup,
      spec: args["approver-spec"] || "agy:gemini-4-hydrogen-low:low",
      label: `${slug}/审批员`,
      runCli: runPebrelJson,
    });
  }

  // 2. Launch orch-daemon in its own Pebrel tab
  const daemonCmd = [process.execPath, "--disable-warning=ExperimentalWarning", SCRIPT_PATH, "--root", root, "--bus", bus];
  if (args.port != null) daemonCmd.push("--port", String(args.port));
  const created = createTabSafe(daemonCmd);
  if (!created?.ok || !created.result?.action?.pane_id) {
    console.log(JSON.stringify({ ok: false, error: created?.error || "tab_new_failed" }));
    process.exit(1);
  }
  const daemonPaneId = created.result.action.pane_id;
  const wId = created.result.action.window_id;
  const win = (created.result.snapshot?.windows || []).find((w) => Number(w.id) === Number(wId));
  const tab = (win?.tabs || []).find((t) => (t.panes || []).some((p) => Number(p.id) === Number(daemonPaneId)));
  if (tab) runPebrelJson(["tab", "rename", String(tab.index), `${slug}/编排内核`, "--window", String(wId)], 5000);

  if (!args["no-focus-back"] && callerPane) {
    runPebrelJson(["ctl", "focus", "--pane", callerPane, "--window", String(wId)], 5000);
  }

  console.log(
    JSON.stringify(
      {
        ok: true,
        window_id: wId,
        daemon_pane_id: daemonPaneId,
        approver_pane_id: approverPaneId,
        bus_dir: bus,
        focused_back: Boolean(!args["no-focus-back"] && callerPane),
      },
      null,
      2,
    ),
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === path.resolve(SCRIPT_PATH)) {
  const nodeErr = nodeVersionError();
  if (nodeErr) {
    console.error(JSON.stringify(nodeErr));
    process.exit(1);
  }
  const args = parseCliArgs(process.argv.slice(2));
  if (args.launch === "tab") {
    launchDaemonTab(args);
    process.exit(0);
  }
  const root = path.resolve(String(args.root || process.cwd()));
  const bus = path.resolve(String(args.bus || path.join(root, ".agent-bus")));
  const port = args.port != null ? Number(args.port) : 0;
  const enablePebrel = !args["no-pebrel"];
  const hubUrl = args.hub || process.env.ORCH_HUB_URL || null;
  const hubToken = args["hub-token"] || process.env.ORCH_HUB_TOKEN || null;
  const hubProjectId = args["hub-project"] || process.env.ORCH_PROJECT_ID || null;
  const keepaliveEnabled = parseBoolFlag(args.keepalive);
  const keepaliveIntervalMs = args["keepalive-interval"];
  const keepaliveMaxCount = args["keepalive-max"];
  const approverSpec = args["approver-tab"] || args["approver-spec"] || null;
  const group = args.group != null ? String(args.group) : null;

  // --approval-mode auto-safe|smart|manual, --escalation-timeout-sec <n>, --unattended
  const approvalModeRaw =
    args["approval-mode"] != null ? String(args["approval-mode"]).trim().toLowerCase() : null;
  if (approvalModeRaw && !APPROVAL_MODES.has(approvalModeRaw)) {
    console.error(JSON.stringify({ ok: false, error: "invalid_approval_mode", value: approvalModeRaw }));
    process.exit(1);
  }
  const escalationTimeoutSec = args["escalation-timeout-sec"] != null
    ? parseTimeoutSec(args["escalation-timeout-sec"])
    : null;
  if (args["escalation-timeout-sec"] != null && escalationTimeoutSec == null) {
    console.error(JSON.stringify({ ok: false, error: "invalid_escalation_timeout_sec" }));
    process.exit(1);
  }
  const unattended =
    args.unattended === true ||
    (args.unattended != null && /^(1|true|yes|on)$/i.test(String(args.unattended)));
  let teamApprovalMode = null;
  try {
    const teamDoc = JSON.parse(fs.readFileSync(path.join(bus, "team.json"), "utf8").replace(/^\uFEFF/, ""));
    teamApprovalMode = teamDoc?.approval_mode ? String(teamDoc.approval_mode).trim() : null;
  } catch {}
  const requestedMode =
    approvalModeRaw || String(process.env.ORCH_APPROVAL_MODE || "").trim() || teamApprovalMode || null;
  // Only `smart` may own a resident approver Tab / LLM judge.
  const mayLaunchApprover = requestedMode ? requestedMode === "smart" : true;

  if (enablePebrel && approverSpec && mayLaunchApprover) {
    try {
      ensureApproverTab({ root, bus, group, spec: approverSpec });
    } catch (err) {
      console.warn(`[orch-daemon] ensureApproverTab: ${err?.message || err}`);
    }
  }

  startDaemon({
    busDir: bus,
    projectRoot: root,
    port,
    enablePebrel,
    hubUrl,
    hubToken,
    hubProjectId,
    group,
    approverSpec,
    approverGroup: group,
    approvalMode: approvalModeRaw,
    escalationTimeoutSec,
    unattended: args.unattended != null ? unattended : null,
    ...(keepaliveEnabled == null ? {} : { keepaliveEnabled }),
    ...(keepaliveIntervalMs == null ? {} : { keepaliveIntervalMs }),
    ...(keepaliveMaxCount == null ? {} : { keepaliveMaxCount }),
  })
    .then(({ meta, stop }) => {
      console.log(`[orch-daemon] listening on ${meta.url} (pid=${meta.pid}, db=${meta.db_path})`);
      process.on("SIGINT", async () => {
        await stop();
        process.exit(0);
      });
      process.on("SIGTERM", async () => {
        await stop();
        process.exit(0);
      });
    })
    .catch((err) => {
      console.error(`[orch-daemon] fatal: ${err?.message || err}`);
      process.exit(1);
    });
}
