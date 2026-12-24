#!/usr/bin/env node
// V2 Single Resident Orchestration Daemon (`orch-daemon.mjs`).
// Responsibilities (cleanly separated internally):
//   1. Local HTTP + SSE API Server (authenticated via random token in `<bus>/v2/daemon.json`)
//   2. Event-sourced SQLite WAL Store (`db.mjs`)
//   3. Team & Messaging Outbox (queued -> delivered -> acked, retries & pane wake)
//   4. Task Pool DAG Scheduler (auto-dispatches unlocked jobs to idle matching members)
//   5. Resident Approval Engine (`approver.mjs`: Hook + ACP/RPC)
//   6. Pebrel `ctl subscribe` Event Bridge (push-driven + low-frequency fallback)

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import crypto from "node:crypto";
import { spawn, spawnSync, execFile } from "node:child_process";
import { fileURLToPath } from "node:url";
import { isMain } from "../scripts/is-main.mjs";
import { OrchStore, newId, appendAuditMirror } from "./db.mjs";
import { daemonInboxPage, replyToInbox } from "./command-inbox.mjs";
import { Collaboration, COLLABORATION_TOOLS, COMPOUND_ACTIONS, resolveCollaborationRoute } from "./collaboration.mjs";
import { headlessGuard } from './headless-guard.mjs';
import { collaborationError, createLiveDeliverability, createRelayNoticePump, resolvePendingNotices } from "./turn-ledger.mjs";
import { advanceJointWakes, deliverRunning, directReplyPlan, formatDispatch, formatWake, jointWakeCurrent, listDueWakes, pruneClosedWakes, recordWakeAttempt, retryPaneTransport, wakeBackoff } from "./delivery.mjs";
import { jointDeliveryDue } from "./joint-review-store.mjs";
import {
  MEMORY_MATCH_TOOL,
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
  detectSecrets,
} from "./memory.mjs";
import { isLeadStaleResetDue, resolveSessionCache } from "./cache-policy.mjs";
import { runGc, pruneOrphanWorktrees } from "./gc.mjs";
import { ResidentApprover, computeFingerprint, APPROVAL_MODES, approverModelFromConfig, writeApproverModelFile } from "./approver.mjs";
import { applyLaunchedAgent, applyPendingAgent, buildNextStartAgent, commitPendingAgentIfMatches, nextStartAgentProjection, normalizeRosterPendingAgents, pendingAgentOf, stageNextStartAgentOnTeam } from "./member-agent-pending.mjs";
import { resolveRuntimeEndpoint } from "./pebrel-runtime-client.mjs";
import { deriveAllowlistPattern, matchSessionAllowlist } from "./allowlist.mjs";
import {
  PebrelEventBridge,
  alternativeForRedline,
} from "./attention-dispatcher.mjs";
import { ProjectAgentSessions, streamSnapshotOptions } from "./project-agent-sessions.mjs";
import { acpToolCallToEvalRequest } from "./acp-agent-session.mjs";
import { MemberQuota, memberOperationError, paneIdentity } from "./member-quota.mjs";
import { bindingMatches, launchMemberAgent, settled, verifyMemberCandidate } from "./member-agent-runtime.mjs";
import { createPebrelPaneOperations, PebrelAgentSession, uniquePaneIds } from "./pebrel-agent-session.mjs";
import { persistApprovalConfig } from "./approval-config-http.mjs";
import { createTeamActivity } from "./team-activity.mjs";
import { applyMemberSettings, memberSettings } from "./member-settings.mjs";
import { channelInfo, getCli, getTuiCommand, isTuiReady, loadCatalog, normalizeCliName, prepareWorkerAgent, usesAdapterHost } from "../scripts/cli-catalog.mjs";
import { CONFIG_TOOLS, DEFAULT_POLICY, approvalPolicyErrors, effectiveOrchConfig, loadOrchConfig, normalizeApprovalPolicy, queryOrchConfig } from "./orch-config.mjs";
import { validateTeam } from "./orch-hub.mjs";
import { dismissedRosterIds } from "./local-overview.mjs";
import { createMemberManagement } from "./member-management.mjs";
import { samePaneBinding } from "./runtime-pane-binding.mjs";
import {
  isWsl,
  wslDistro,
  wslUser,
  resolvePebrelCli,
  wrapWslTabCommand,
  nodeVersionError,
  localWslNodeError,
  resolveWindowsHubDir,
  linuxToWslUnc,
  sha256_8,
} from "./wsl-env.mjs";
import { resolveTargetRepo, syncWorktreeToBase, reclaimWorktree } from "./worktree.mjs";
import { MergeWorker, recoverStaleMergeItems } from "./merge-worker.mjs";
import { RecoveryEngine, planResidentRestart, validateRecoveryPolicy } from "./recovery-engine.mjs";
import { lastJsonObject, parseCliArgs } from './control-plane-cli.mjs';
import { ephemeralChat, ephemeralWake, updateEphemeralPanes } from './ephemeral-chat.mjs';
import { createKeepaliveTick, memberKeepaliveEnabled, ttlProtected } from "./keepalive.mjs";
import { ScriptSupervisor } from "./script-runner.mjs";
import { TEMPLATES as SCRIPT_TEMPLATES } from "./script-templates.mjs";

const SCRIPT_PATH = fileURLToPath(import.meta.url);


// Extract a concrete run id from a thread id (`run:<id>`); anything else (e.g. `general`)
// yields null so message wakes cannot be mistaken for a cross-run switch.
export function needsThreadIsolation({ pmSeat, session, mode, thread, previous, explicit, finished, ttlReset }) {
  // PM can reset only for cache expiry. A PTY without a session cannot confirm a reset.
  if ((pmSeat && ttlReset) || !session) return false;
  if (mode === 'sticky' && !thread.startsWith('run:')) return false;
  return Boolean((previous && previous !== thread) || mode === 'clean' || (mode === 'snapshot' && previous)
    || (explicit && !previous && finished));
}

export function runIdFromThread(threadId) {
  const m = /^run:(.+)$/.exec(String(threadId || "").trim());
  return m ? m[1] : null;
}

function parseBoolFlag(value) {
  if (value == null) return null;
  return !/^(0|off|false|no)$/i.test(String(value).trim());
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

// Async twin of runPebrelJson for the daemon event loop.
function runPebrelJsonAsync(args, timeoutMs = 8000, env = process.env) {
  return new Promise((resolve) => {
    execFile(
      getPebrelCli(),
      args,
      { encoding: "utf8", windowsHide: true, timeout: timeoutMs, env },
      (err, stdout, stderr) => {
        try {
          const response = JSON.parse(stdout);
          if (!err || response?.ok === false) return resolve(response);
        } catch (e) {
          if (!err) return resolve({ ok: false, error: `parse:${e.message}` });
        }
        const detail = String(stderr || stdout || err?.code || "exec_failed").trim().slice(0, 300);
        resolve({ ok: false, error: detail, code: err?.code });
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
  env = process.env,
  port = 0,
  host = "127.0.0.1",
  enablePebrel = true,
  approverConfigPath = null,
  fetchImpl = globalThis.fetch,
  pebrelSendFn = null,
  pebrelReadFn = null,
  pebrelListFn = null,
  pebrelPaneCloseFn = null,
  teamSpawnScript = path.join(path.dirname(SCRIPT_PATH), "team.mjs"),
  pebrelSendKeyFn = null,
  pebrelWaitFn = null,
  leaseTtlMs = Number(process.env.ORCH_JOB_LEASE_MS) || 30_000,
  wakeMaxDelayMs = Number(process.env.ORCH_WAKE_MAX_DELAY_MS),
  cacheTtlMs,
  keepaliveEnabled,
  keepaliveIntervalMs,
  keepaliveMaxCount,
  nowFn = Date.now,
  hubUrl = process.env.ORCH_HUB_URL || null,
  hubToken = process.env.ORCH_HUB_TOKEN || null,
  hubProjectId = process.env.ORCH_PROJECT_ID || null,
  hubMetaDir = null,
  hubDir = null,
  group = null,
  approvalMode = null,
  escalationTimeoutSec = null,
  unattended = null,
  sessionId = null,
  pebrelSnapshotFn = null,
  memberAgentLaunch = null,
  pebrelReadViewportFn = null,
  pebrelTabCloseFn = null,
  pebrelSubscribeFn = null,
  pebrelRuntimeClient = null,
  agentSessions = null,
  attentionStaleMs = null,
  setTimer = (fn, ms) => setTimeout(fn, ms),
  clearTimer = (h) => clearTimeout(h),
  jitterFn = null,
  mount = null,
} = {}) {
  const absBus = path.resolve(busDir || path.join(projectRoot || process.cwd(), ".agent-bus"));
  const absRoot = path.resolve(projectRoot || path.dirname(absBus));
  const configOverrides = { approvalMode, escalationTimeoutSec, unattended, cacheTtlMs, keepaliveEnabled, keepaliveIntervalMs, keepaliveMaxCount };
  const config = loadOrchConfig(absBus);
  if (mount && config.errors.length) {
    throw Object.assign(new Error(config.errors.map(({ path, message }) => `${path}: ${message}`).join("; ")), { code: "invalid_project_config", status: 422 });
  }
  const startupConfig = effectiveOrchConfig(config, configOverrides);
  const wslRuntime = isWsl();
  const injectedRuntime = pebrelSubscribeFn || pebrelSendFn || pebrelListFn || pebrelSnapshotFn;
  const ipc = enablePebrel && (!injectedRuntime || pebrelRuntimeClient)
    ? new PebrelAgentSession({ client: pebrelRuntimeClient ?? undefined, allowLegacy: wslRuntime }) : null;
  const wslDistroName = wslRuntime ? wslDistro() : null;
  const v2Dir = path.join(absBus, "v2");
  fs.mkdirSync(v2Dir, { recursive: true });

  // Zero-config hub discovery: explicit URL/token always win; otherwise fall back to
  // `~/.pebrel-orch/hub.json` + `hub-token`. Missing hub metadata just means standalone.
  let effectiveHubUrl = !mount && hubUrl ? String(hubUrl).replace(/\/+$/, "") : null;
  let effectiveHubToken = hubToken || null;
  if (!mount && !effectiveHubUrl && (hubMetaDir || process.env.ORCH_HUB_DISCOVERY !== "0")) {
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
  const ephemeral = config.team?.ephemeral === true;
  const store = new OrchStore(dbPath, { leaseTtlMs, nowFn });
  const activity = createTeamActivity(store, hubProjectId || mount?.id || path.basename(absRoot));
  // Startup gate: persist the fallback cutpoint (if any) and hold never-attempted
  // ordinary chats inside the cutpoint before the first reconcile can dispatch.
  let startupHoldGate = null;
  if (!ephemeral) {
    try {
      startupHoldGate = store.applyStartupDeliveryGate({ skipMembers: [approverId()] });
    } catch (err) {
      // Never let dispatch start without a successful hold gate: fail startup explicitly.
      try { store.close(); } catch {}
      throw Object.assign(new Error(`startup delivery gate failed: ${err?.message || err}`), {
        code: "startup_delivery_gate_failed",
        cause: err,
      });
    }
  }
  const sendEphemeral = ephemeral && ephemeralChat(store, config.team.max_rounds);
  if (ephemeral) store.ensureThread({ id: 'general', title: config.team.team_name, created_by: 'human' });
  const paneOwnership = mount?.paneOwnership;
  const unmountPanes = paneOwnership?.attach(store, mount.id);
  const rpcSessions = agentSessions ?? (mount?.runtimeHostDir ? new ProjectAgentSessions({ dir: mount.runtimeHostDir, bus: absBus, store, readTeam: readTeamJson }) : null);
  const refreshPaneOwnership = async () => {
    if (!paneOwnership) return;
    const response = await (ipc?.list() ?? invokePaneFn(pebrelListFn || defaultListPanes));
    if (response?.ok && response.result?.instance_generation) {
      paneOwnership.observe(response.result);
    } else if (!pebrelListFn) {
      const snapshot = await runPebrelJsonAsync(["ctl", "snapshot"], 4000);
      if (snapshot?.ok && snapshot.result?.instance_generation) paneOwnership.observe(snapshot.result);
      else paneOwnership.offline();
    } else paneOwnership.offline();
  };
  if (paneOwnership && ipc) ipc.on("instance", (instance) => paneOwnership.observe(instance));
  const maxWakeDelay = wakeBackoff(wakeMaxDelayMs);
  const dueWakes = (memberId = null, limit = -1) => listDueWakes(store, { now: nowFn(), memberId, limit, excludePaused: true });
  // Human recall removes the message/receipt from the delivery view; this guard
  // also covers a wake snapshot taken just before the recall was recorded.
  const isRecalledMessage = (store, item) => {
    if (item?.kind !== 'message') return false;
    const message = store.getMessage(item.item_id);
    return !message || Boolean(message.revoked_at) || message.status === 'revoked';
  };
  // A turn is tied to the recalled message only through the durable wake
  // association; guessing from the newest delivered message in the thread can
  // pick a later turn that already replaced the original one.
  const turnConsumesMessage = (turn, message) => ledger.turnAssociated(turn.turn_epoch, message.id);
  // Interrupts only the still-active turn durably bound to the recalled message
  // after verifying the live pane/session identity. When the binding cannot be
  // verified, no key or cancel is sent and the caller records the actual state.
  const interruptMemberTurn = async (memberId, turn, message, panes) => {
    const bindingFailure = (detail, outcome = 'completed') => ({ ok: false, outcome, detail });
    const member = store.getMember(memberId);
    if (!member) return bindingFailure('member_not_found');
    if (turn.member_id && turn.member_id !== memberId) return bindingFailure('turn_unverified', 'stop_failed');
    const active = ledger.active(memberId);
    if (!active || active.turn_epoch !== turn.turn_epoch) return bindingFailure('turn_ended');
    if (!turnConsumesMessage(turn, message)) {
      const previous = ledger.turnForMessage(message.id);
      return bindingFailure(previous && previous.turn_epoch !== turn.turn_epoch ? 'turn_ended' : 'unrelated_turn');
    }
    if (!panes) return bindingFailure('pane_unavailable');
    const paneKey = turn.pane_id ?? member.pane_id ?? (member.pane_id == null ? member.id : null);
    if (paneKey == null) return bindingFailure('pane_unavailable');
    const pane = panes.get(paneKey);
    if (!pane || pane.ambiguous || pane.exited || pane.task_state === 'exited') return bindingFailure('pane_unavailable');
    if (turn.pane_id != null && (member.pane_id !== turn.pane_id || pane.pane_id !== turn.pane_id)) {
      return bindingFailure('pane_rebound');
    }
    if (turn.pane_id == null && member.pane_id != null) return bindingFailure('pane_rebound');
    const liveSession = typeof pane.agent?.session_id === 'string' ? pane.agent.session_id : null;
    if (!turn.session_id || liveSession == null) return bindingFailure('session_unverified', 'stop_failed');
    if (liveSession !== turn.session_id) return bindingFailure('stale_turn_session');
    const rpc = Boolean(rpcSessions && (pane.rpc_session || (member.pane_id == null && store.headless.has(memberId))));
    if (rpc) {
      if (turn.pane_id == null && pane.member_id != null && pane.member_id !== memberId) {
        return bindingFailure('pane_rebound');
      }
      const result = await rpcSessions.command(memberId, 'cancel', {
        id: pane.rpc_session ?? turn.session_id, expected_seq: pane.state_change_seq,
      });
      if (!result?.ok) {
        const error = result?.error ?? 'cancel_failed';
        if (['stale_agent_session', 'stale_pane_binding'].includes(error)) {
          return bindingFailure('stale_turn_session');
        }
        return { ok: false, outcome: 'stop_failed', detail: error };
      }
      if (result.session) projectSessionPane(memberId, result.session);
      dismissMemberAcpApprovals(memberId, 'permission_cancelled', {
        sessionId: result.session?.id ?? pane.rpc_session ?? turn.session_id, trigger: 'chat_undo',
      });
      return { ok: true, via: 'agent_session' };
    }
    if (turn.pane_id == null) return bindingFailure('pane_unavailable');
    const state = String(pane.task_state ?? '').toLowerCase();
    if (!['running', 'attention', 'waiting-input'].includes(state)) {
      return ['idle', 'finished'].includes(state)
        ? bindingFailure('turn_ended') : bindingFailure('turn_unverified', 'stop_failed');
    }
    const result = await sendKeyToPane(turn.pane_id, pane.window_id ?? member.window_id, 'escape');
    if (!result?.ok) return { ok: false, outcome: 'stop_failed', detail: result?.error || 'send_key_failed' };
    return { ok: true, via: 'pane_key' };
  };
  const route = (name) => resolveCollaborationRoute(store.listMembers(), readTeamJson(), name);
  const collaboration = new Collaboration(store, { route, now: nowFn, deliverability: createLiveDeliverability({ store, activeTurn: (id) => ledger.active(id), paneMap: () => latestPaneById, settled: !enablePebrel }), prepareCompletion, applyCompletion, afterCompletion });
  const { ledger, protocol } = collaboration;
  const guard = headlessGuard({ store, ledger, sessions: rpcSessions, start: startHeadless, now: nowFn,
    policyLimit: config.contextLimitTokens, onActivity: (kind, id, detail) => {
      if (kind === "reset") {
        dismissMemberAcpApprovals(id, "session_reset");
        activity.record("reset_compact", "reset", id, `${id} 已重置会话`, { detail });
      }
      if (kind === "stalled") activity.record("alert", "member_stalled", id, `${id} 长时间无进展`, {
        severity: "warning", alertKey: `stall:${id}`, detail,
      });
      if (kind === "unstalled" || kind === "restarted") activity.clear(`stall:${id}`);
      if (kind === "restarted") {
        activity.clear(`exit:${id}`);
        dismissMemberAcpApprovals(id, "session_restarted");
        activity.record("alert", "process_restarted", id, `${id} 的进程已自动重启`);
      }
    },
  });
  let contextRoster = Array.isArray(config.team?.members) ? config.team.members : [];
  const reviewRoute = () => route("review");
  // PM seat identity is independent of collaboration_routes.review: that route is a
  // workflow assignment (e.g. `review: qa`) and does not denote the PM seat, so it
  // must not widen session protection to a QA/worker reviewer or drop the real PM.
  const isPmRole = (member) =>
    /^(?:product manager|pm|产研主管|产品经理)$/i.test(String(member?.role || ""));
  // Session protection matches each seat independently: the stable `pm` id and an
  // explicit PM role are both protected, so a coexisting `acting-pm` cannot take
  // over the single-seat resolution and leave `pm` exposed to an auto reset.
  const isPmSeat = (member) =>
    Boolean(member) && (String(member.id) === "pm" || isPmRole(member));
  // Single-PM selection kept for callers that need one seat; protection above does
  // not use it because it can only ever return one of several PM seats.
  const pmSeatId = () => {
    const byRole = store.listMembers().find(isPmRole)?.id;
    return byRole ?? store.getMember("pm")?.id ?? null;
  };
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

  const approverCfgPath = approverConfigPath || path.join(v2Dir, "approver.json");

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

  const isApproverSeat = (id) => id === "approver" || id === approverId();

  // PUT /team mirror: upsert every roster row, drop seats no longer listed.
  // The resident approver row and the coordinator are always preserved.
  function syncTeamMembers(team) {
    const members = Array.isArray(team?.members) ? team.members : [];
    const wanted = new Set();
    for (const m of members) {
      if (!m || typeof m.id !== "string" || !m.id) continue;
      wanted.add(m.id);
      try {
        const pinned = store.db.prepare("SELECT 1 FROM member_quota WHERE member_id = ? AND (phase <> 'active' OR active_key IS NOT NULL)").get(m.id);
        store.upsertMember({
          id: m.id,
          role: m.role,
          ...(!pinned ? { cli: m.cli, model: m.model || "default", channel: channelInfo(m.cli, m).channel, mode: m.mode ?? null,
            effort: m.effort ?? null, worktree: m.worktree ?? null, branch: m.branch ?? null } : {}),
          persona: m.persona || "",
          is_coordinator: Boolean(m.is_coordinator) || m.id === "lead",
          ...(!pinned && !store.getMember(m.id)?.pebrel_generation && !mount && !isApproverSeat(m.id) && m.pane_id != null ? { pane_id: Number(m.pane_id) } : {}),
          ...(!pinned && !store.getMember(m.id)?.pebrel_generation && !mount && !isApproverSeat(m.id) && m.window_id != null ? { window_id: Number(m.window_id) } : {}),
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

  function writeTeamDoc(team) {
    writeFileAtomicMode(path.join(absBus, "team.json"), JSON.stringify({ ...team, updated_at: new Date(nowFn()).toISOString() }, null, 2) + "\n", 0o644);
  }

  // A fresh launch that actually used the staged config promotes it to live.
  function commitStagedAgent(memberId, launched) {
    try {
      const team = readTeamJson();
      if (!team) return null;
      const committed = commitPendingAgentIfMatches(team, memberId, launched);
      if (!committed) return null;
      writeTeamDoc(team);
      try {
        store.recordAudit({ actor: "daemon:member", action: "member.next_start_agent_applied", target: memberId,
          decision: "applied", rule: "next_start_agent", detail: `cli=${committed.agent.cli} model=${committed.agent.model}` });
      } catch {}
      emitDaemonEvent("member.next_start_agent_applied", "member", memberId, { member_id: memberId, agent: committed.agent });
      return committed;
    } catch {
      return null;
    }
  }

  // Publish a newly created host session: the roster reflects the launched
  // config, clearing pending only when the currently staged value matches it.
  function recordHeadlessLaunchedAgent(memberId, launched) {
    try {
      const team = readTeamJson();
      if (!team) return null;
      const applied = applyLaunchedAgent(team, memberId, launched);
      if (!applied) return null;
      writeTeamDoc(team);
      if (applied.applied) {
        try {
          store.recordAudit({ actor: "daemon:member", action: "member.next_start_agent_applied", target: memberId,
            decision: "applied", rule: "next_start_agent", detail: `cli=${applied.agent.cli} model=${applied.agent.model}` });
        } catch {}
        emitDaemonEvent("member.next_start_agent_applied", "member", memberId, { member_id: memberId, agent: applied.agent });
      }
      return applied;
    } catch {
      return null;
    }
  }

  function nextStartAgentResponse(memberId, team, live = null) {
    const seed = team?.members?.find((entry) => entry?.id === memberId) ?? null;
    const effectiveLive = live ? { ...live, online: live.online === true || live.pane_id != null || store.headless.has(memberId) } : null;
    return { ok: true, ...nextStartAgentProjection(seed ?? { id: memberId }, effectiveLive) };
  }

  // Pane helpers are async: injected fns (tests) may return sync values or Promises;
  // thrown/rejected calls degrade to `{ok:false}` instead of escaping.
  async function invokePaneFn(fn, ...args) {
    try {
      return await Promise.resolve(fn(...args));
    } catch (err) {
      return { ok: false, error: String(err?.message || err || "pane_call_failed"), code: err?.code };
    }
  }
  const { viaRuntime, defaultSendToPane, defaultReadPane, defaultListPanes, defaultSendKeyToPane,
    defaultWaitPaneAdvance } = createPebrelPaneOperations(ipc, runPebrelJsonAsync);
  const sendToPane = (paneId, windowId, text, stillCurrent) =>
    invokePaneFn(pebrelSendFn || defaultSendToPane, paneId, windowId, text, stillCurrent);
  const sendTurn = async (pane, text, stillCurrent) => {
    if (pane?.rpc_session) {
      const result = await rpcSessions.command(pane.member_id, "send_turn", { id: pane.rpc_session, text, context: pane.agent.session_id });
      return result.ok ? result : { ok: false, error: { code: result.error, uncertain: Boolean(result.uncertain) } };
    }
    return viaRuntime(() => ipc.send_turn(pane, text),
      () => sendToPane(pane.pane_id, pane.window_id, text, stillCurrent), stillCurrent);
  };
  const readPane = (paneId, windowId, lines = 80) => retryPaneTransport(() =>
    invokePaneFn(pebrelReadFn || defaultReadPane, paneId, windowId, lines));
  const fetchPanes = async () => {
    if (rpcSessions && store.headless.size && store.listMembers().every(m => m.pane_id == null)) {
      return { ok: true, result: { panes: await rpcSessions.decorate([]) } };
    }
    const response = await invokePaneFn(pebrelListFn || defaultListPanes);
    if (!response?.ok && rpcSessions) {
      return { ok: true, result: { partial: true, panes: await rpcSessions.decorate([]) } };
    }
    if (response?.ok) {
      if (paneOwnership && response.result?.instance_generation && !paneOwnership.observe(response.result)) {
        return { ok: false, error: "stale_pebrel_instance" };
      }
      if (rpcSessions && response.result?.panes) response.result.panes = await rpcSessions.decorate(response.result.panes);
    }
    return response;
  };
  const listPanes = () => retryPaneTransport(fetchPanes);
  const sendKeyToPane = (paneId, windowId, key) => invokePaneFn(pebrelSendKeyFn || defaultSendKeyToPane, paneId, windowId, key);
  const memberManagement = createMemberManagement({
    store, readTeam: readTeamJson, approverId, rpcSessions, root: absRoot, reviewRoute,
    writeTeam: (team) => writeFileAtomicMode(path.join(absBus, "team.json"), JSON.stringify(team, null, 2) + "\n", 0o644),
    probe: async () => {
      const listed = await invokePaneFn(pebrelListFn || defaultListPanes);
      if (listed?.result?.instance_generation || pebrelListFn) return listed;
      return runPebrelJsonAsync(["ctl", "snapshot"], 4000);
    },
    closePane: enablePebrel ? closeRecoveryPane : null, sendKeyToPane, reclaimMemberWorktree,
    onChange: () => setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {})), emit: emitDaemonEvent,
  });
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

  // Limited-window cache keepalive: per-member counters, reset on inactivity/message wake.
  const keepalive = { counts: new Map(), refresh: new Map() };
  function configureKeepalive(config) {
    Object.assign(keepalive, {
      enabled: !ephemeral && config.enabled,
      intervalMs: config.interval_ms,
      maxCount: config.max_count,
      triggerWindowMs: config.trigger_window_ms,
      include_lead: config.include_lead,
    });
  }
  configureKeepalive(startupConfig.keepalive);
  const canAutoTtlReset = (member, cache) => enablePebrel && !ephemeral && !ttlProtected(member)
    && cache.on_expiry && cache.ttl_ms != null;
  function keepaliveEnabledFor(member, seed) {
    return memberKeepaliveEnabled(member, seed, keepalive, reviewRoute());
  }
  const isKeepaliveTarget = (member) => member?.state === "idle" && !member.current_job_id
    && (member.pane_id != null || store.headless.has(member.id)) && !ledger.active(member.id)
    && keepaliveEnabledFor(member, memberSeed(member.id));

  function auditLeadStaleReset(target, decision, { idleHours, thresholdHours, reason = "" } = {}) {
    try {
      const cleanReason = String(reason).replace(/[^a-zA-Z0-9_.:-]/g, "_").slice(0, 80);
      store.recordAudit({
        actor: "scheduler:lead-stale-reset",
        action: "session_reset",
        target,
        decision,
        rule: "lead_stale_reset_hours",
        detail: `idle_hours=${idleHours.toFixed(2)} threshold_hours=${thresholdHours}${cleanReason ? ` reason=${cleanReason}` : ""}`,
      });
    } catch {}
  }

  function auditSkippedSessionReset(actor, target, cli, reason) {
    store.recordAudit({
      actor,
      action: "cache_reset_skipped",
      target,
      decision: "skipped",
      rule: "no_tui_clear_command",
      detail: `cli=${cli || "unknown"} reason=${reason}`,
    });
  }

  // ---- Approval mode / unattended policy (precedence: hot > CLI > env > team.json > default) ----
  function readTeamJson() {
    try {
      const team = JSON.parse(fs.readFileSync(path.join(absBus, "team.json"), "utf8").replace(/^\uFEFF/, ""));
      contextRoster = Array.isArray(team?.members) ? team.members : [];
      return team;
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
    const reviewer = reviewRoute();
    if (!reviewer) return;
    try {
      store.sendMessage({
        thread_id: `run:${payload?.run_id || "general"}`,
        from_id: "merge-worker",
        to_id: reviewer,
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
    // relays these as "daemon" events.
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
    if (!target.repoRoot) return { skipped: "not_a_git_repo" };
    const top = await runGitAsync(target.repoRoot, ["rev-parse", "--show-toplevel"]);
    if (top.code !== 0) return { skipped: "not_a_git_repo" };
    const repoRoot = path.resolve(top.stdout.trim());
    if (!target.branch || !target.worktree) return { skipped: "no_worktree" };

    const worktree = path.resolve(target.worktree);
    if (!fs.existsSync(worktree)) return { skipped: "worktree_missing" };
    const status = await runGitAsync(worktree, ["status", "--porcelain"]);
    if (status.code !== 0) return { skipped: "worktree_unreadable" };
    const dirtyFiles = status.stdout.split(/\r?\n/).filter(Boolean);
    if (dirtyFiles.length > 0) {
      throw mergeError("worktree_dirty_uncommitted", {
        status: 409,
        files: dirtyFiles.slice(0, 50),
        file_count: dirtyFiles.length,
      });
    }

    const explicitSha = String(body.source_sha || "").trim();
    const source = await runGitAsync(repoRoot, ["rev-parse", "--verify", "--quiet", "--end-of-options", `${explicitSha || target.branch}^{commit}`]);
    if (source.code !== 0 && explicitSha) throw mergeError("invalid_source_sha");
    if (source.code !== 0) return { skipped: "branch_missing" };
    const sourceSha = source.stdout.trim();

    const sym = await runGitAsync(repoRoot, ["symbolic-ref", "--quiet", "--short", "HEAD"]);
    const baseBranch = !target.baseBranch || target.baseBranch === "HEAD" ? sym.stdout.trim() : target.baseBranch;
    if (!baseBranch) return { skipped: "base_branch_missing" };
    const base = await runGitAsync(repoRoot, ["rev-parse", "--verify", "--quiet", "--end-of-options", `refs/heads/${baseBranch}^{commit}`]);
    if (base.code !== 0) return { skipped: "base_branch_missing" };
    const baseSha = base.stdout.trim();
    const ahead = await runGitAsync(repoRoot, ["merge-base", "--is-ancestor", sourceSha, baseSha]);
    if (ahead.code === 0) return { skipped: "no_commits_ahead" };
    if (ahead.code !== 1) return { skipped: "ancestry_unreadable" };

    let diffStat = String(body.diff_stat || "").trim();
    if (!diffStat) {
      const ds = await runGitAsync(repoRoot, ["diff", "--shortstat", `${baseSha}...${sourceSha}`]);
      if (ds.code === 0) diffStat = ds.stdout.trim();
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
        base_branch: baseBranch,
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
    if (!["conflict", "failed"].includes(row.status)) throw mergeError("merge_not_retryable", { status: 409 });
    if (!row.repo_root || !row.source_sha) throw mergeError("merge_requires_reenqueue", { status: 409 });
    const requested = String(body.source_sha || row.source_sha).trim();
    const resolved = await runGitAsync(row.repo_root, ["rev-parse", "--verify", "--quiet", "--end-of-options", `${requested}^{commit}`]);
    if (resolved.code !== 0) throw mergeError("invalid_source_sha");
    const item = store.retryMergeItem(mid, { source_sha: resolved.stdout.trim() });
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

  async function prepareCompletion(job, body) {
    if (!wantsMergeOnComplete(job, body, mergePolicy())) return null;
    const member = job.assigned_to ? store.getMember(job.assigned_to) : null;
    const pre = await preflightMergeEnqueue({ job, member, body });
    if (body.enqueue_merge === true && pre.skipped && pre.skipped !== "no_commits_ahead") {
      throw mergeError(pre.skipped, { status: 409 });
    }
    return pre;
  }

  function applyCompletion(emit, job, body, pre) {
    const comp = store._completeJob(emit, job.id, {
      status: body.status || "done", summary: body.summary || "", report_path: body.report_path || null,
      actor: body.actor || null,
    });
    const merge = pre?.payload ? store._enqueueMergeItem(emit, pre.payload) : null;
    return { ...comp, merge, ...(pre?.skipped ? { merge_skipped: pre.skipped } : {}) };
  }

  function afterCompletion(result, pre) {
    if (pre?.payload) kickMerge(pre.repo_root);
    clearRecoveryForJob(result.job.id);
  }

  async function completeJobWithPreflight(jobId, body = {}, actor = null) {
    const job = store.getJob(jobId);
    if (!job) throw new Error(`job not found: ${jobId}`);
    const payload = actor ? { ...body, actor } : body;
    const pre = await prepareCompletion(job, payload);
    const result = store.withTx((emit) => applyCompletion(emit, job, payload, pre)).result;
    afterCompletion(result, pre);
    return result;
  }

  function notifyJobCompletion(job, actor = "scheduler") {
    if (!job || job.state === "review" || job.state === "failed") return;
    const reviewer = collaboration.reviewer(job);
    if (!reviewer) return;
    store.sendMessage({ thread_id: `run:${job.run_id}`, from_id: job.assigned_to || actor, to_id: reviewer, kind: "wake",
      body: `Job ${job.id} (${job.title}) finished with status=${job.state}. ${job.report_path ? `Report: ${job.report_path}` : ""} ${job.summary || ""}`.trim() });
  }

  // Single failure triage entry: every transition into `failed` (protocol
  // submit_turn_artifact, legacy job_complete, direct store completion) emits
  // job.failed, so the durable notice is produced here exactly once per
  // generation. A rework changes the generation and may wake again.
  function notifyJobFailure(job, actor = null) {
    if (!job || job.state !== "failed") return;
    // The member that actually submitted the failure outranks the assignee;
    // legacy HTTP callers may complete a job assigned to someone else.
    const submitter = actor || job.assigned_to || null;
    const target = collaboration.triageTarget(job, submitter);
    if (!target) return;
    const blocked = store
      .listJobs(job.run_id)
      .filter((row) => Array.isArray(row.depends_on) && row.depends_on.includes(job.id)
        && ["queued", "assigned", "running"].includes(row.state));
    const blockedText = blocked.length
      ? blocked.map((row) => `${row.id}「${row.title}」`).join("、")
      : "无已登记下游";
    const run = store.getRun(job.run_id);
    const body = [
      `[失败分诊] Run ${job.run_id}（${run?.title || job.run_id}）任务 ${job.id}「${job.title}」已失败。`,
      `提交者: ${submitter || "unknown"}；失败摘要: ${String(job.summary || "").trim() || "（未提供）"}。`,
      job.report_path ? `报告: ${job.report_path}。` : "",
      `阻塞下游: ${blockedText}。`,
      `请在 run:${job.run_id} 会话内分诊（返工/升级/取消），并同步相关成员。`,
    ].filter(Boolean).join(" ");
    store.sendNotice({
      dedupe_key: `job-failed:${job.id}:${JSON.stringify([job.created_at, job.assigned_at, job.rework_count])}`,
      thread_id: `run:${job.run_id}`,
      from_id: submitter || "system",
      to_id: target,
      kind: "wake",
      body,
    });
  }

  const modeInit = { mode: startupConfig.mode, source: startupConfig.mode_source };
  const sessId = String(sessionId || newId("sess"));
  try {
    store.resetAllowlistExcept(sessId);
  } catch {}

  const approver = new ResidentApprover({
    configPath: approverCfgPath,
    allowedRoots: [absRoot, absBus, path.dirname(absRoot)],
    fetchImpl,
    mode: modeInit.mode,
    policy: startupConfig.approval,
    layers: startupConfig.approval_layers,
    busDir: absBus,
    projectRoot: absRoot,
    env,
  });

  // ---------------- Approval glue: session allowlist, audit dual-write, escalation ----------------
  let hotMode = false;
  let hotApprovalPolicy = {};
  const teamPolicy = () => effectiveOrchConfig(loadOrchConfig(absBus), configOverrides).approval;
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
    return (hotApprovalPolicy.unattended_mode ?? teamPolicy().unattended_mode) === true;
  }

  function effectiveTimeoutSec() {
    const seconds = hotApprovalPolicy.escalation_timeout_sec ?? teamPolicy().escalation_timeout_sec;
    if (seconds === 0 && effectiveUnattended()) return startupConfig.approval_layers.unattended_timeout_sec;
    return seconds;
  }

  function policyMaxConsecutiveDenies() {
    const raw = hotApprovalPolicy.max_consecutive_denies_per_job ?? teamPolicy().max_consecutive_denies_per_job;
    const n = Number(raw);
    return Number.isInteger(n) && n >= 1 && n <= 10 ? n : DEFAULT_POLICY.approval.max_consecutive_denies_per_job;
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
    const rules = currentMode() === "auto-all" ? [] : getSessionRules();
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
        to_id: reviewRoute(),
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
            `推荐安全替代方案：${suggestion}。若任务确实依赖人工授权，请向工作流验收负责人报告阻塞，再用 submit_turn_artifact 提交阻塞记录。`,
        });
      } catch {}
    }
    return suggestion;
  }

  // Persist an escalate verdict; unattended redlines/fail-closed deny instantly (no pending).
  function escalateVerdict({ req, evalRes, fingerprint, latency_ms = null, source }) {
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
      // Fire-and-forget rebound; the row never exists in pending.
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

  const acpPermissions = new Map();
  const acpApprovalBindings = new Map();
  const acpPermissionKey = (sessionId, permissionId) => `${sessionId}:${permissionId}`;
  const acpErrorText = (error) => String(error?.message || error || "unknown_error").replace(/\s+/g, " ").slice(0, 240);
  const acpStatusFor = (status) => status === "allowed" ? "allowed" : status === "denied" ? "denied" : "dismissed";
  const acpDecisionForStatus = (status) => status === "allowed" ? "allow" : status === "dismissed" || status === "cancelled" ? "cancel" : "deny";
  const acpKeyFromFingerprint = (fingerprint) => {
    const match = /^[0-9a-f]{16}:(.+)$/.exec(String(fingerprint || ""));
    return match ? match[1] : null;
  };
  const acpTouch = (state) => { state.updatedAt = new Date(nowFn()).toISOString(); return state; };

  function auditAcpEvent(action, state, decision, detail, extra = {}) {
    auditApprovalDecision({
      actor: extra.actor || "acp:delivery",
      action,
      target: state?.memberId || "",
      member_id: state?.memberId,
      pane_id: state?.paneId ?? null,
      kind: state?.evalReq?.kind || "command",
      command: state?.evalReq?.command || "",
      target_path: state?.evalReq?.target_path || "",
      decision,
      rule: extra.rule || action,
      layer: extra.layer || "L2-acp-approval",
      risk: extra.risk || "medium",
      source: "acp",
      detail,
      meta: {
        approval_id: state?.approvalId ?? null,
        session_id: state?.sessionId,
        permission_id: state?.permissionId,
        ...(extra.meta || {}),
      },
    });
  }

  function acpRecoveryActions(state, row = null) {
    if (!state?.memberId) return [];
    const base = {
      session_id: state.sessionId,
      permission_id: state.permissionId,
      ...(state.approvalId ? { approval_id: state.approvalId } : {}),
      ...(row?.id ? { approval_id: row.id } : {}),
    };
    const actions = [
      {
        action: "recover",
        method: "POST",
        path: `/members/${encodeURIComponent(state.memberId)}/permissions/recover`,
        label_zh: "重试恢复：保留工作区与任务归属并投递原权限请求",
        body: base,
      },
    ];
    if (row?.id) {
      actions.push({
        action: "recover_approval",
        method: "POST",
        path: `/approvals/${encodeURIComponent(row.id)}/recover`,
        label_zh: "重试此审批的投递",
        body: {},
      });
      if (row.status === "pending") {
        actions.push({
          action: "allow",
          method: "POST",
          path: `/approvals/${encodeURIComponent(row.id)}/decide`,
          label_zh: "允许并投递原请求",
          body: { status: "allowed" },
        });
        actions.push({
          action: "deny",
          method: "POST",
          path: `/approvals/${encodeURIComponent(row.id)}/decide`,
          label_zh: "拒绝并投递原请求",
          body: { status: "denied" },
        });
      }
    }
    actions.push({
      action: "cancel_permission",
      method: "POST",
      path: `/members/${encodeURIComponent(state.memberId)}/permissions/recover`,
      label_zh: "取消该权限请求（保留工作区与任务归属）",
      body: { ...base, status: "dismissed", reason: "permission_cancelled_by_recovery" },
    });
    return actions;
  }

  function acpStateForRow(row) {
    if (!row || row.source !== "acp") return null;
    const bound = acpApprovalBindings.get(row.id);
    if (bound) return bound;
    const key = acpKeyFromFingerprint(row.fingerprint);
    return key ? acpPermissions.get(key) ?? null : null;
  }

  function acpDeliveryView(row, explicitState = null) {
    const state = explicitState || acpStateForRow(row);
    if (!row && !state) return null;
    if (["converged", "dismissed", "delivered"].includes(row?.delivery_state)) {
      return { state: row.delivery_state, status: row.status, bound: Boolean(state),
        delivered: row.delivery_state === "delivered", error: null, recovery_actions: [] };
    }
    if (!state) {
      if (row?.source !== "acp") {
        return { state: "not_applicable", bound: false, delivered: false, error: null, reason_zh: null, recovery_actions: [] };
      }
      return {
        state: row.status === "pending" ? "awaiting_binding" : "no_delivery_target",
        bound: false,
        delivered: false,
        decision: row.status === "allowed" ? "allow" : row.status === "pending" ? null : "deny",
        status: row.status,
        attempts: 0,
        bind_attempts: 0,
        error: null,
        reason_zh: row.status === "pending" ? "审批请求尚未关联到工位权限请求" : null,
        recovery_actions: row.member_id ? [{
          action: "recover_approval",
          method: "POST",
          path: `/approvals/${encodeURIComponent(row.id)}/recover`,
          label_zh: "恢复并投递此审批",
          body: {},
        }] : [],
      };
    }
    let deliveryState = "awaiting_decision";
    let reasonZh = null;
    let error = null;
    if (state.evaluationError) {
      deliveryState = "evaluation_failed";
      error = state.evaluationError;
      reasonZh = `权限评估异常，审批卡片未能建立：${error}`;
    } else if (state.bindingError) {
      deliveryState = "bind_failed";
      error = state.bindingError;
      reasonZh = `审批卡片无法关联原权限请求：${error}`;
    } else if (state.delivery?.state === "failed") {
      deliveryState = "delivery_failed";
      error = state.delivery.error || state.lastError;
      reasonZh = `权限决定未能交付原请求：${error}`;
    } else if (state.delivery?.state === "delivered") {
      deliveryState = "delivered";
    } else if (state.converged || state.delivery?.state === "gone") {
      deliveryState = "converged";
      reasonZh = "原权限请求或会话已结束，决定无需再交付";
    } else if (state.decision) {
      deliveryState = "delivering";
    } else if (state.approvalId && state.bound) {
      deliveryState = "awaiting_decision";
    } else if (state.approvalId) {
      deliveryState = "awaiting_binding";
      reasonZh = "审批卡片已建立，等待关联原权限请求";
    } else if (!state.approvalId && !state.phase?.startsWith("evaluation")) {
      deliveryState = "unmanaged";
      reasonZh = "等待中的权限请求尚未建立审批卡片";
    } else {
      deliveryState = "evaluating";
    }
    const blocked = ["evaluation_failed", "bind_failed", "delivery_failed", "awaiting_binding", "unmanaged"].includes(deliveryState)
      || Boolean(row?.status === "pending" && state.approvalId && !state.bound && !state.bindingError);
    return {
      state: deliveryState,
      bound: Boolean(state.bound),
      delivered: state.delivery?.state === "delivered",
      decision: state.decision || null,
      status: state.status || null,
      attempts: state.delivery?.attempts ?? 0,
      bind_attempts: state.bindingAttempts ?? 0,
      error,
      last_error: error,
      reason_zh: reasonZh,
      updated_at: state.updatedAt ?? null,
      recovery_actions: blocked ? acpRecoveryActions(state, row) : [],
    };
  }

  function dismissAcpApprovalRow(approvalId, { reason = "acp_session_ended", actor = "daemon:auto-clear", trigger = "reconcile", status = "dismissed", manual = false } = {}) {
    if (!approvalId) return null;
    try {
      const changed = store.decideApprovalIfPending(approvalId, { status, decided_by: actor, reason });
      let row = changed?.row || store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(String(approvalId)) || null;
      const archived = row?.source === "acp" && store.db.prepare(`UPDATE approvals
        SET delivery_state = ? WHERE id = ? AND COALESCE(delivery_state, '') NOT IN ('converged', 'dismissed', 'delivered')`)
        .run(manual ? "dismissed" : "converged", row.id).changes > 0;
      if (archived) row = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(row.id);
      if (row) activity.clear(`approval:${row.id}`);
      if ((changed?.ok || archived) && row) {
        auditApprovalDecision({
          actor,
          action: manual ? "approval_dismissed" : "approval_auto_dismiss",
          target: row.member_id || "",
          member_id: row.member_id,
          pane_id: row.pane_id,
          kind: row.kind,
          command: row.command,
          target_path: row.target_path,
          decision: row.status,
          rule: row.redline_id || "",
          layer: "L0-auto-clear",
          risk: row.risk || "medium",
          source: row.source || "acp",
          detail: `approval=${approvalId} reason=${reason} trigger=${trigger}`,
        });
      }
      return row;
    } catch {
      return null;
    }
  }

  function projectSessionPane(memberId, session) {
    if (!session?.pane) return;
    const member = store.getMember(memberId);
    if (member) activity.observeProvider(memberId, session.pane);
    const pane = {
      ...session.pane,
      rpc_session: session.id,
      rpc_paused: session.paused,
      rpc_pending_permissions: session.pending_permissions ?? [],
      member_id: member?.id ?? memberId,
    };
    if (member?.pane_id != null) {
      const existing = latestPaneById.get(member.pane_id) || {};
      latestPaneById.set(member.pane_id, { ...existing, ...pane, pane_id: member.pane_id, window_id: existing.window_id ?? member.window_id });
    } else {
      latestPaneById.set(memberId, pane);
    }
  }

  async function attemptBindAcpApproval(state) {
    if (!state?.approvalId) return { ok: false, error: "approval_missing", retryable: false };
    if (state.bound) return { ok: true };
    const command = state.evalReq?.command || state.evalReq?.target_path || state.evalReq?.tool_name || "";
    const result = await rpcSessions?.command?.(state.memberId, "bind_approval", {
      id: state.sessionId,
      permission_id: state.permissionId,
      approval_id: state.approvalId,
      command,
    }).catch((error) => ({ ok: false, error: acpErrorText(error) }));
    state.bindingAttempts = (state.bindingAttempts ?? 0) + 1;
    acpTouch(state);
    if (result?.ok) {
      if (result.session) projectSessionPane(state.memberId, result.session);
      state.bound = true;
      state.bindingError = null;
      state.lastAuditedBindError = null;
      if (state.bindingAttempts > 1) {
        auditAcpEvent("acp_permission_bind_recovered", state, "recovered", `approval=${state.approvalId} attempts=${state.bindingAttempts}`);
      }
      if (state.phase === "binding" || state.phase === "bind_failed") state.phase = state.decision ? "delivering" : "awaiting_decision";
      return { ok: true };
    }
    const error = acpErrorText(result?.error || "agent_runtime_host_unavailable");
    const terminal = ["unknown_permission_request", "stale_agent_session", "rpc_session_not_found"].includes(result?.error);
    state.bindingError = error;
    state.lastError = error;
    state.phase = terminal ? "converged" : "bind_failed";
    if (terminal) state.converged = true;
    if (state.lastAuditedBindError !== error) {
      state.lastAuditedBindError = error;
      auditAcpEvent("acp_permission_bind_failed", state, "error", `approval=${state.approvalId} error=${error}`);
    }
    if (terminal && state.approvalId) {
      dismissAcpApprovalRow(state.approvalId, { reason: "acp_permission_unavailable", trigger: "bind_failed" });
    }
    return { ok: false, error, retryable: !terminal, terminal };
  }

  async function attemptDeliverAcpPermission(state, { force = false } = {}) {
    if (!state?.decision) return { ok: false, delivered: false, error: "no_decision", retryable: false };
    if (state.delivery?.state === "delivered" && !state.converged) return { ok: true, delivered: true, attempts: state.delivery.attempts };
    if (state.converged && !force) return { ok: false, delivered: false, error: state.lastError || "permission_gone", retryable: false, terminal: true };
    const result = await rpcSessions?.command?.(state.memberId, "permission", {
      id: state.sessionId,
      permission_id: state.permissionId,
      decision: state.decision,
      status: state.status === "dismissed" ? "cancelled" : state.status || undefined,
    }).catch((error) => ({ ok: false, error: acpErrorText(error) }));
    const attempts = (state.delivery?.attempts ?? 0) + 1;
    state.deliveryAttempts = attempts;
    acpTouch(state);
    if (result?.ok) {
      const recovered = state.delivery?.state === "failed" || state.delivery?.state === "gone";
      state.delivery = { state: "delivered", attempts, error: null, delivered_at: state.updatedAt };
      if (state.approvalId) activity.clear(`approval:${state.approvalId}`);
      if (state.approvalId) store.db.prepare(`UPDATE approvals SET delivery_state = 'delivered'
        WHERE id = ? AND COALESCE(delivery_state, '') NOT IN ('converged', 'dismissed')`).run(state.approvalId);
      state.phase = "delivered";
      state.converged = false;
      state.deliveryError = null;
      state.bindingError = null;
      state.lastAuditedDeliveryError = null;
      if (result.session) projectSessionPane(state.memberId, result.session);
      if (recovered) {
        auditAcpEvent("acp_permission_delivery_recovered", state, state.status || "delivered", `approval=${state.approvalId || "-"} attempts=${attempts}`);
      }
      return { ok: true, delivered: true, attempts };
    }
    const error = acpErrorText(result?.error || "agent_runtime_host_unavailable");
    const terminal = ["unknown_permission_request", "stale_agent_session", "rpc_session_not_found"].includes(result?.error);
    state.delivery = { state: terminal ? "gone" : "failed", attempts, error, retryable: !terminal, failed_at: state.updatedAt };
    if (state.approvalId && !terminal) store.db.prepare(`UPDATE approvals SET delivery_state = 'failed'
      WHERE id = ? AND COALESCE(delivery_state, '') NOT IN ('delivered', 'converged', 'dismissed')`).run(state.approvalId);
    state.deliveryError = error;
    state.phase = terminal ? "converged" : "delivery_failed";
    state.converged = terminal;
    if (terminal) {
      state.lastError = error;
      auditAcpEvent("acp_permission_delivery_converged", state, "converged", `approval=${state.approvalId || "-"} status=${state.status || "-"} error=${error}`);
      if (state.approvalId) dismissAcpApprovalRow(state.approvalId, { reason: "acp_permission_unavailable", trigger: "delivery_converged" });
    } else if (state.lastAuditedDeliveryError !== error) {
      state.lastAuditedDeliveryError = error;
      if (state.approvalId) activity.record("alert", "approval_delivery_failed", state.memberId,
        `${state.memberId} 的审批决定尚未送达`, { severity: "warning", alertKey: `approval:${state.approvalId}`,
          detail: { approval_id: state.approvalId, attempts } });
      auditAcpEvent("acp_permission_delivery_failed", state, "error", `approval=${state.approvalId || "-"} status=${state.status || "-"} error=${error}`);
    }
    return { ok: false, delivered: false, error, retryable: !terminal, terminal, attempts };
  }

  async function driveAcpPermissionState(state) {
    if (!state || state.phase === "evaluating" || state.phase === "evaluation_failed" || state.phase === "converged") return;
    if (state.approvalId && !state.bound && !state.decision) {
      const bound = await attemptBindAcpApproval(state);
      if (!bound.ok) return;
    }
    if (state.approvalId && !state.decision) {
      const row = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(state.approvalId);
      if (row && row.status !== "pending") {
        state.status = row.status;
        state.decision = acpDecisionForStatus(row.status);
        state.phase = "delivering";
      }
    }
    if (state.decision) {
      if (state.delivery?.state === "delivered") return;
      await attemptDeliverAcpPermission(state);
    }
  }

  async function evaluateAcpPermissionState(pane, perm, state) {
    state.phase = "evaluating";
    state.lastPerm = perm;
    state.lastPane = pane;
    try {
      const member = pane.member_id ? store.getMember(pane.member_id) : store.getMemberByPane(pane.pane_id);
      if (!member) throw new Error("member_not_found");
      const seed = memberSeed(member.id);
      const evalReq = acpToolCallToEvalRequest(
        perm.tool_call ?? { title: perm.message },
        { ...member, approve: seed?.approve },
        member.id === reviewRoute(),
      );
      state.evalReq = evalReq;
      state.paneId = pane.pane_id ?? null;
      state.fingerprint = `${computeFingerprint(evalReq)}:${state.key}`;
      const existing = store.db.prepare("SELECT * FROM approvals WHERE fingerprint = ? ORDER BY created_at DESC LIMIT 1").get(state.fingerprint);
      if (existing) {
        state.approvalId = existing.id;
        acpApprovalBindings.set(existing.id, state);
        if (existing.status === "pending") {
          state.phase = "binding";
          const bound = await attemptBindAcpApproval(state);
          if (bound.ok) state.phase = "awaiting_decision";
          auditAcpEvent("acp_permission_reused_pending", state, "pending", `approval=${existing.id}`);
          return;
        }
        state.status = existing.status;
        state.decision = acpDecisionForStatus(existing.status);
        state.phase = "delivering";
        auditAcpEvent("acp_permission_reused_decision", state, existing.status, `approval=${existing.id}`);
        await attemptDeliverAcpPermission(state, { force: true });
        return;
      }
      const evalRes = await evaluateRequest(evalReq);
      state.evalRes = evalRes;
      if (evalRes.decision === "allow") {
        resetDenyStreak(evalReq.member_id);
        auditApprovalDecision({
          actor: `acp:${evalRes.layer}`,
          action: "acp_permission",
          target: evalReq.member_id,
          member_id: evalReq.member_id,
          pane_id: evalReq.pane_id,
          kind: evalReq.kind,
          command: evalReq.command,
          target_path: evalReq.target_path,
          decision: "allowed",
          rule: evalRes.rule,
          layer: evalRes.layer,
          risk: evalRes.risk,
          source: "acp",
          detail: evalReq.command || evalReq.target_path || evalReq.tool_name,
          meta: cleanupAuditMeta(evalRes.cleanup_targets),
        });
        state.decision = "allow";
        state.status = "allowed";
        state.phase = "delivering";
        await attemptDeliverAcpPermission(state);
        return;
      }
      const escalation = escalateVerdict({
        req: evalReq,
        evalRes,
        fingerprint: state.fingerprint,
        source: "acp",
      });
      if (escalation.denied) {
        state.decision = "deny";
        state.status = "denied";
        state.phase = "delivering";
        await attemptDeliverAcpPermission(state);
        return;
      }
      if (escalation.approval_id) {
        state.approvalId = escalation.approval_id;
        acpApprovalBindings.set(state.approvalId, state);
        state.phase = "binding";
        const bound = await attemptBindAcpApproval(state);
        if (bound.ok) state.phase = "awaiting_decision";
        return;
      }
      throw new Error("approval_not_escalated");
    } catch (error) {
      const errorText = acpErrorText(error);
      auditAcpEvent("acp_permission_evaluation_error", state, "error", `error=${errorText} fingerprint=${state.fingerprint || ""}`, {
        rule: "evaluator_exception",
        layer: "L2-fail-closed",
        risk: "high",
      });
      if (state.approvalId) {
        state.phase = state.bound ? "awaiting_decision" : "bind_failed";
        return;
      }
      if (state.decision) {
        state.phase = state.delivery?.state === "delivered" ? "delivered" : "delivery_failed";
        return;
      }
      try {
        const evalReq = state.evalReq || {
          pane_id: pane?.pane_id ?? null,
          window_id: pane?.window_id ?? null,
          member_id: pane?.member_id || "unknown",
          member_role: "worker",
          kind: "command",
          tool_name: perm?.tool_call?.name || "tool",
          command: String(perm?.tool_call?.rawInput?.command || perm?.tool_call?.rawInput?.CommandLine || perm?.message || ""),
          target_path: "",
          worktree: null,
          policy: "mailbox",
          is_pm: false,
        };
        const fingerprint = state.fingerprint || `${computeFingerprint(evalReq)}:${state.key}`;
        state.evalReq = evalReq;
        state.fingerprint = fingerprint;
        const fallback = escalateVerdict({
          req: evalReq,
          evalRes: {
            decision: "escalate",
            layer: "L2-fail-closed",
            rule: "acp_evaluator_exception",
            redline_id: "acp_evaluator_exception",
            risk: "high",
            summary_zh: `权限评估异常，已转人工确认：${errorText}`,
            hard_deny: false,
          },
          fingerprint,
          source: "acp",
        });
        if (fallback.denied) {
          state.decision = "deny";
          state.status = "denied";
          state.phase = "delivering";
          await attemptDeliverAcpPermission(state);
          return;
        }
        if (fallback.approval_id) {
          state.approvalId = fallback.approval_id;
          acpApprovalBindings.set(state.approvalId, state);
          state.phase = "binding";
          const bound = await attemptBindAcpApproval(state);
          if (bound.ok) {
            state.phase = "awaiting_decision";
            state.evaluationError = null;
            state.fallbackReason = errorText;
          }
          return;
        }
      } catch (fallbackError) {
        state.evaluationError = `${errorText}; fallback=${acpErrorText(fallbackError)}`;
      }
      state.phase = "evaluation_failed";
      state.evaluationError = state.evaluationError || errorText;
      state.retryAt = nowFn() + 5000;
      acpTouch(state);
    }
  }

  async function handleAcpPermission(pane, perm) {
    const key = acpPermissionKey(pane.rpc_session, perm.id);
    if (archivedAcpPermission(key)) return null;
    let state = acpPermissions.get(key);
    if (!state) {
      const member = pane.member_id ? store.getMember(pane.member_id) : store.getMemberByPane(pane.pane_id);
      if (!member) return null;
      state = {
        key,
        memberId: member.id,
        sessionId: pane.rpc_session,
        permissionId: String(perm.id),
        paneId: pane.pane_id ?? null,
        phase: "evaluating",
        createdAt: new Date(nowFn()).toISOString(),
        updatedAt: new Date(nowFn()).toISOString(),
        delivery: null,
        bindingAttempts: 0,
      };
      acpPermissions.set(key, state);
      await evaluateAcpPermissionState(pane, perm, state);
      return state;
    }
    if (state.phase === "evaluating") return state;
    if (state.phase === "evaluation_failed" && nowFn() >= (state.retryAt ?? 0)) {
      await evaluateAcpPermissionState(pane, perm, state);
      return state;
    }
    if (state.phase === "delivered" || state.phase === "converged") return state;
    await driveAcpPermissionState(state);
    return state;
  }

  function acpPermissionDiagnostic(pane, perm, fallbackMemberId = null) {
    const key = acpPermissionKey(pane.rpc_session, perm.id);
    const state = acpPermissions.get(key) ?? null;
    const memberId = state?.memberId || pane.member_id || fallbackMemberId || (pane.pane_id != null ? store.getMemberByPane(pane.pane_id)?.id : null) || null;
    const approvalId = state?.approvalId || null;
    const row = approvalId ? store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(approvalId) : null;
    const delivery = state ? acpDeliveryView(row, state) : {
      state: "unmanaged",
      bound: false,
      delivered: false,
      decision: null,
      status: null,
      attempts: 0,
      bind_attempts: 0,
      error: "pending_permission_unmanaged",
      reason_zh: "检测到等待中的权限请求，但审批卡片尚未建立或已丢失",
      recovery_actions: memberId ? acpRecoveryActions({
        memberId,
        sessionId: pane.rpc_session,
        permissionId: String(perm.id),
        approvalId: null,
        evalReq: { command: perm.tool_call?.rawInput?.command || perm.message || "", kind: "command" },
      }, null) : [],
    };
    const blocked = delivery.state === "unmanaged"
      || ["evaluation_failed", "bind_failed", "delivery_failed", "awaiting_binding"].includes(delivery.state);
    return {
      member_id: memberId,
      session_id: pane.rpc_session,
      permission_id: String(perm.id),
      key,
      approval_id: approvalId,
      approval_status: row?.status ?? null,
      waiting_permission: true,
      blocked,
      state: delivery.state,
      error: delivery.error,
      reason: delivery.error,
      reason_zh: delivery.reason_zh,
      delivery,
      recovery_actions: blocked ? delivery.recovery_actions : [],
      tool_name: perm.tool_call?.name || "",
      title: perm.message || perm.tool_call?.title || perm.tool_call?.name || "",
      command: state?.evalReq?.command || "",
      thread: "command",
    };
  }

  function archivedAcpPermission(key) {
    return Boolean(store.db.prepare(`SELECT 1 FROM approvals WHERE source = 'acp' AND substr(fingerprint, 18) = ?
      AND delivery_state IN ('dismissed', 'converged') LIMIT 1`).get(key));
  }

  function acpPermissionDiagnosticsForPane(pane, fallbackMemberId = null) {
    if (!pane?.rpc_session) return [];
    return (pane.rpc_pending_permissions ?? [])
      .filter(perm => !archivedAcpPermission(acpPermissionKey(pane.rpc_session, perm.id)))
      .map(perm => acpPermissionDiagnostic(pane, perm, fallbackMemberId));
  }

  function acpStateDiagnostic(state, fallbackMemberId = null) {
    if (!state) return null;
    const memberId = state.memberId || fallbackMemberId;
    const row = state.approvalId ? store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(state.approvalId) : null;
    const delivery = acpDeliveryView(row, state);
    const blocked = delivery.state === "unmanaged"
      || ["evaluation_failed", "bind_failed", "delivery_failed", "awaiting_binding"].includes(delivery.state);
    return {
      member_id: memberId,
      session_id: state.sessionId,
      permission_id: String(state.permissionId),
      key: state.key,
      approval_id: state.approvalId ?? null,
      approval_status: row?.status ?? null,
      waiting_permission: !["delivered", "converged"].includes(state.phase),
      blocked,
      state: delivery.state,
      error: delivery.error,
      reason: delivery.error,
      reason_zh: delivery.reason_zh,
      delivery,
      recovery_actions: blocked ? delivery.recovery_actions : [],
      tool_name: state.lastPerm?.tool_call?.name || state.evalReq?.tool_name || "",
      title: state.lastPerm?.message || state.lastPerm?.tool_call?.title || state.lastPerm?.tool_call?.name || "",
      command: state.evalReq?.command || "",
      thread: "command",
    };
  }

  function acpMemberPermissionView(memberId, pane) {
    const items = acpPermissionDiagnosticsForPane(pane, memberId);
    const seen = new Set(items.map((item) => item.key));
    for (const [key, state] of acpPermissions) {
      if (state.memberId !== memberId || seen.has(key)) continue;
      if (state.phase === "delivered" || state.phase === "converged") continue;
      const item = acpStateDiagnostic(state, memberId);
      if (item) {
        items.push(item);
        seen.add(key);
      }
    }
    const issues = items.filter((item) => item.blocked);
    const waiting = Boolean(items.some(item => item.waiting_permission) ||
      (!pane?.rpc_pending_permissions?.length && (pane?.waiting_permission || pane?.rpc_waiting_input)));
    const recovery = waiting && issues.length
      ? issues.flatMap((item) => item.recovery_actions ?? [])
      : waiting && !items.length
        ? [{
            action: "recover",
            method: "POST",
            path: `/members/${encodeURIComponent(memberId)}/permissions/recover`,
            label_zh: "检查并恢复该工位的权限请求（保留工作区与任务归属）",
            body: {},
          }]
        : [];
    return {
      waiting_permission: waiting,
      permission_issues: issues,
      recovery_actions: recovery,
      acp_permissions: items,
    };
  }

  function acpPermissionIssues(panesMap = latestPaneById) {
    const items = [];
    const seen = new Set();
    if (panesMap?.values) {
      for (const pane of panesMap.values()) {
        for (const item of acpPermissionDiagnosticsForPane(pane)) {
          seen.add(item.key);
          if (item.blocked || item.approval_status === "pending") items.push(item);
        }
      }
    }
    for (const [key, state] of acpPermissions) {
      if (seen.has(key) || state.phase === "delivered" || state.phase === "converged") continue;
      const item = acpStateDiagnostic(state);
      if (item && (item.blocked || item.approval_status === "pending")) items.push(item);
    }
    return items;
  }

  async function resolveAcpApproval(approvalId, status) {
    const row = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(String(approvalId)) || null;
    let state = acpApprovalBindings.get(approvalId) || acpStateForRow(row);
    if (!state) {
      return {
        ok: false,
        delivered: false,
        state: "no_delivery_target",
        error: null,
        reason_zh: "该审批没有关联的 ACP 权限请求（可能为 PTY hook 审批）",
        recovery_actions: [],
      };
    }
    const normalized = acpStatusFor(status);
    state.status = normalized;
    state.decision = acpDecisionForStatus(status);
    state.converged = false;
    state.deliveryError = null;
    state.phase = "delivering";
    acpTouch(state);
    const delivery = await attemptDeliverAcpPermission(state, { force: true });
    const latestRow = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(String(approvalId)) || row;
    const view = acpDeliveryView(latestRow, state);
    return {
      ...delivery,
      ...view,
      ok: Boolean(delivery.ok),
      delivered: Boolean(delivery.delivered),
      error: view?.error ?? delivery.error ?? null,
      retryable: delivery.retryable ?? false,
      terminal: delivery.terminal ?? false,
      status: normalized,
      decision: state.decision,
    };
  }

  function reconcileAcpPermissions(panesMap) {
    if (!rpcSessions || !panesMap) return;
    const reliable = rpcSessions.sessionListOk !== false;
    const pending = new Map();
    for (const pane of panesMap.values()) {
      if (!pane?.rpc_session) continue;
      for (const perm of pane.rpc_pending_permissions ?? []) {
        const key = acpPermissionKey(pane.rpc_session, perm.id);
        pending.set(key, { pane, perm });
        void handleAcpPermission(pane, perm).catch((error) => {
          const state = acpPermissions.get(key);
          if (state) {
            state.lastError = acpErrorText(error);
            acpTouch(state);
          }
        });
      }
    }
    if (!reliable) return;
    const liveSessions = new Set([...panesMap.values()].filter(pane => !pane.exited).map(pane => pane.rpc_session));
    const gone = [];
    for (const [key, state] of [...acpPermissions.entries()]) {
      if (pending.has(key)) continue;
      gone.push([key, state]);
      acpPermissions.delete(key);
      if (state.approvalId) acpApprovalBindings.delete(state.approvalId);
    }
    for (const [approvalId, state] of [...acpApprovalBindings.entries()]) {
      if (!acpPermissions.has(state.key)) acpApprovalBindings.delete(approvalId);
    }
    for (const [key, state] of gone) {
      if (state.approvalId) {
        const row = dismissAcpApprovalRow(state.approvalId, {
          reason: "acp_session_ended",
          actor: "daemon:auto-clear",
          trigger: state.delivery?.state === "failed" ? "session_ended_after_delivery_failure" : "session_ended",
        });
        if (!row || row.status !== "dismissed") {
          if (state.delivery?.state === "failed" || state.bindingError || state.evaluationError) {
            auditAcpEvent("acp_permission_converged", state, "converged", `approval=${state.approvalId} reason=acp_session_ended error=${state.delivery?.error || state.bindingError || state.evaluationError}`);
          }
        }
      } else if (state.lastError || state.evaluationError) {
        auditAcpEvent("acp_permission_converged", state, "converged", `key=${key} reason=acp_session_ended error=${state.lastError || state.evaluationError}`);
      }
    }
    const undelivered = store.db.prepare(`SELECT * FROM approvals WHERE source = 'acp'
      AND (delivery_state IS NULL OR delivery_state = 'failed')`).all();
    for (const row of undelivered) {
      const key = acpKeyFromFingerprint(row.fingerprint);
      if (!key) continue;
      if (pending.has(key) || acpPermissions.has(key)) continue;
      if (row.status !== "pending" && liveSessions.has(key.slice(0, key.indexOf(":")))) continue;
      const bound = acpApprovalBindings.get(row.id);
      if (bound) acpApprovalBindings.delete(row.id);
      dismissAcpApprovalRow(row.id, {
        reason: "acp_session_ended",
        actor: "daemon:auto-clear",
        trigger: "reconcile_missing_permission",
      });
    }
  }

  function dismissMemberAcpApprovals(memberId, reason, { sessionId = null, trigger = null } = {}) {
    let dismissed = 0;
    for (const [key, state] of [...acpPermissions.entries()]) {
      if (state.memberId !== memberId) continue;
      if (sessionId && state.sessionId !== sessionId) continue;
      acpPermissions.delete(key);
      if (state.approvalId) {
        acpApprovalBindings.delete(state.approvalId);
        const row = dismissAcpApprovalRow(state.approvalId, { reason, trigger: trigger || reason });
        if (row?.status === "dismissed") dismissed += 1;
      } else if (state.lastError || state.evaluationError) {
        auditAcpEvent("acp_permission_converged", state, "converged", `reason=${reason}`);
      }
    }
    const approvals = store.db.prepare(`SELECT * FROM approvals WHERE source = 'acp' AND member_id = ?
      AND COALESCE(delivery_state, '') NOT IN ('delivered', 'dismissed', 'converged')`).all(memberId);
    for (const row of approvals) {
      const key = acpKeyFromFingerprint(row.fingerprint);
      if (sessionId && key && !key.startsWith(`${sessionId}:`)) continue;
      if (acpApprovalBindings.has(row.id)) continue;
      const changed = dismissAcpApprovalRow(row.id, { reason, trigger: trigger || reason });
      if (changed?.status === "dismissed") dismissed += 1;
    }
    return dismissed;
  }

  async function liveMemberSnapshot(memberId) {
    if (!rpcSessions) return { ok: false, error: "agent_session_unavailable" };
    const result = await rpcSessions.command(memberId, "snapshot", { since: Number.MAX_SAFE_INTEGER })
      .catch((error) => ({ ok: false, error: acpErrorText(error) }));
    return result?.ok ? result : { ok: false, error: result?.error || "agent_session_unavailable" };
  }

  async function recoverAcpApproval(approvalId, body = {}) {
    let row = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(String(approvalId));
    if (!row) return { status: 404, body: { ok: false, error: "approval_not_found" } };
    if (["converged", "dismissed", "delivered"].includes(row.delivery_state)) {
      return { status: 200, body: { ok: true, approval: row, outcome: row.delivery_state,
        recovered: false, delivery: acpDeliveryView(row), recovery_actions: [], workspace_preserved: true } };
    }
    if (row.source !== "acp") {
      return {
        status: 200,
        body: {
          ok: true,
          approval: row,
          outcome: "not_applicable",
          recovered: false,
          delivery: acpDeliveryView(row),
          reason_zh: "该审批不需要 ACP 投递恢复",
          recovery_actions: [],
          workspace_preserved: true,
        },
      };
    }
    const actor = body.decided_by || "human:recovery";
    const key = acpKeyFromFingerprint(row.fingerprint);
    let state = acpApprovalBindings.get(row.id) || (key ? acpPermissions.get(key) : null) || acpStateForRow(row);
    let outcome = "pending";
    let delivery = null;
    if (state) {
      if (row.status === "pending" && body.status && ["allowed", "denied", "dismissed", "cancelled"].includes(String(body.status))) {
        const status = acpStatusFor(body.status);
        const changed = store.decideApprovalIfPending(row.id, {
          status,
          decided_by: actor,
          reason: body.reason || "approval_recovered",
        });
        if (changed?.ok && changed.row) {
          row = changed.row;
          auditApprovalDecision({
            actor,
            action: "approval_decide",
            target: row.member_id || "",
            member_id: row.member_id,
            pane_id: row.pane_id,
            kind: row.kind,
            command: row.command,
            target_path: row.target_path,
            decision: status,
            rule: row.redline_id || "",
            layer: "L0-recovery",
            risk: row.risk || "medium",
            source: "acp",
            detail: `approval=${row.id} status=${status} reason=${body.reason || "approval_recovered"}`,
          });
        }
      }
      if (row.status === "pending") {
        if (!state.bound) await attemptBindAcpApproval(state);
        if (state.phase === "evaluation_failed" && state.lastPerm) {
          await evaluateAcpPermissionState(state.lastPane || { rpc_session: state.sessionId, pane_id: state.paneId, member_id: state.memberId }, state.lastPerm, state);
          row = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(row.id) || row;
        } else if (state.decision) {
          await attemptDeliverAcpPermission(state, { force: true });
        } else if (state.bound) {
          state.phase = "awaiting_decision";
        }
        delivery = acpDeliveryView(row, state);
        outcome = delivery.state;
      } else {
        const rowStatus = acpStatusFor(row.status);
        const rowDecision = acpDecisionForStatus(rowStatus);
        state.status = rowStatus;
        state.decision = rowDecision;
        state.converged = false;
        state.phase = "delivering";
        acpTouch(state);
        if (!state.bound) await attemptBindAcpApproval(state);
        await attemptDeliverAcpPermission(state, { force: true });
        row = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(row.id) || row;
        delivery = acpDeliveryView(row, state);
        outcome = delivery.state;
      }
    } else {
      const snap = await liveMemberSnapshot(row.member_id);
      const fallbackSession = key ? key.split(":")[0] : null;
      const fallbackPermission = key ? key.slice(key.indexOf(":") + 1) : null;
      if (!snap.ok) {
        delivery = {
          state: "delivery_failed",
          bound: false,
          delivered: false,
          error: snap.error,
          reason_zh: `无法读取工位会话快照：${snap.error}`,
          recovery_actions: fallbackSession ? acpRecoveryActions({
            memberId: row.member_id,
            sessionId: fallbackSession,
            permissionId: fallbackPermission,
            approvalId: row.id,
            evalReq: { kind: row.kind, command: row.command, target_path: row.target_path, tool_name: row.tool_name },
          }, row) : [],
        };
        outcome = "unavailable";
      } else {
        const session = snap.session;
        const live = (session.pending_permissions ?? []).find((item) => String(item.id) === String(fallbackPermission));
        if (!session || (fallbackSession && session.id !== fallbackSession) || !live) {
          if (row.status === "pending") {
            const closed = dismissAcpApprovalRow(row.id, {
              reason: fallbackSession && session?.id && session.id !== fallbackSession ? "acp_session_replaced" : "acp_permission_gone",
              actor,
              trigger: "approval_recover",
            });
            if (closed) row = closed;
          }
          delivery = {
            state: "converged",
            bound: false,
            delivered: false,
            error: "permission_gone",
            reason_zh: fallbackSession && session?.id && session.id !== fallbackSession ? "原会话已被替换，权限请求已结束" : "原权限请求已不再等待",
            recovery_actions: [],
          };
          outcome = row.status === "pending" ? "dismissed" : "converged";
        } else {
          const pane = {
            rpc_session: session.id,
            pane_id: latestPaneById.get(row.member_id)?.pane_id ?? null,
            window_id: latestPaneById.get(row.member_id)?.window_id ?? null,
            member_id: row.member_id,
            rpc_pending_permissions: session.pending_permissions,
          };
          state = {
            key: acpPermissionKey(session.id, live.id),
            memberId: row.member_id,
            sessionId: session.id,
            permissionId: String(live.id),
            paneId: pane.pane_id,
            approvalId: row.id,
            bound: false,
            decision: row.status === "pending" ? null : acpDecisionForStatus(row.status),
            status: row.status === "pending" ? null : row.status,
            evalReq: { kind: row.kind, command: row.command, target_path: row.target_path, tool_name: row.tool_name },
            phase: row.status === "pending" ? "binding" : "delivering",
            createdAt: new Date(nowFn()).toISOString(),
            updatedAt: new Date(nowFn()).toISOString(),
            delivery: null,
            bindingAttempts: 0,
            lastPerm: live,
            lastPane: pane,
          };
          acpPermissions.set(state.key, state);
          acpApprovalBindings.set(row.id, state);
          if (row.status === "pending") {
            if (body.status && ["allowed", "denied", "dismissed", "cancelled"].includes(String(body.status))) {
              const status = acpStatusFor(body.status);
              const changed = store.decideApprovalIfPending(row.id, { status, decided_by: actor, reason: body.reason || "approval_recovered" });
              if (changed?.ok && changed.row) {
                row = changed.row;
                auditApprovalDecision({
                  actor,
                  action: "approval_decide",
                  target: row.member_id || "",
                  member_id: row.member_id,
                  pane_id: row.pane_id,
                  kind: row.kind,
                  command: row.command,
                  target_path: row.target_path,
                  decision: status,
                  rule: row.redline_id || "",
                  layer: "L0-recovery",
                  risk: row.risk || "medium",
                  source: "acp",
                  detail: `approval=${row.id} status=${status} reason=${body.reason || "approval_recovered"}`,
                });
              }
            }
            if (row.status === "pending") {
              const bound = await attemptBindAcpApproval(state);
              if (bound.ok) state.phase = "awaiting_decision";
              delivery = acpDeliveryView(row, state);
              outcome = bound.ok ? "awaiting_decision" : delivery.state;
            } else {
              state.status = acpStatusFor(row.status);
              state.decision = acpDecisionForStatus(state.status);
              state.phase = "delivering";
              await attemptBindAcpApproval(state);
              await attemptDeliverAcpPermission(state, { force: true });
              delivery = acpDeliveryView(row, state);
              outcome = delivery.state;
            }
          } else {
            await attemptBindAcpApproval(state);
            await attemptDeliverAcpPermission(state, { force: true });
            delivery = acpDeliveryView(row, state);
            outcome = delivery.state;
          }
        }
      }
    }
    row = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(row.id) || row;
    delivery = delivery || acpDeliveryView(row, state);
    const member = row.member_id ? store.getMember(row.member_id) : null;
    const recovered = Boolean(delivery?.delivered || outcome === "awaiting_decision");
    auditApprovalDecision({
      actor,
      action: "approval_recover",
      target: row.member_id || "",
      member_id: row.member_id,
      pane_id: row.pane_id,
      kind: row.kind,
      command: row.command,
      target_path: row.target_path,
      decision: outcome,
      rule: row.redline_id || "",
      layer: "L0-recovery",
      risk: row.risk || "medium",
      source: "acp",
      detail: `approval=${row.id} status=${row.status} outcome=${outcome} delivery=${delivery?.state || "unknown"}${delivery?.error ? ` error=${delivery.error}` : ""}`,
    });
    return {
      status: 200,
      body: {
        ok: true,
        approval: row,
        recovered,
        outcome,
        delivery,
        recovery_actions: delivery?.recovery_actions ?? [],
        workspace_preserved: true,
        member_id: row.member_id,
        current_job_id: member?.current_job_id ?? null,
        member_state: member?.state ?? null,
      },
    };
  }

  async function recoverMemberPermissions(memberId, body = {}) {
    const member = store.getMember(memberId);
    if (!member) return { status: 404, body: { ok: false, error: "member_not_found" } };
    const snap = await liveMemberSnapshot(memberId);
    if (!snap.ok) {
      return {
        status: 409,
        body: {
          ok: false,
          error: snap.error,
          member_id: memberId,
          workspace_preserved: true,
          current_job_id: member.current_job_id ?? null,
          member_state: member.state ?? null,
        },
      };
    }
    const session = snap.session;
    const pane = {
      ...(session.pane || {}),
      rpc_session: session.id,
      member_id: memberId,
      pane_id: latestPaneById.get(memberId)?.pane_id ?? member.pane_id ?? null,
      window_id: latestPaneById.get(memberId)?.window_id ?? member.window_id ?? null,
      rpc_pending_permissions: session.pending_permissions ?? [],
    };
    const permissions = (session.pending_permissions ?? []).filter((perm) =>
      !body.permission_id || String(perm.id) === String(body.permission_id));
    const actor = body.decided_by || "human:recovery";
    const results = [];
    for (const perm of permissions) {
      const key = acpPermissionKey(session.id, perm.id);
      let state = acpPermissions.get(key);
      if (!state) {
        state = {
          key,
          memberId,
          sessionId: session.id,
          permissionId: String(perm.id),
          paneId: pane.pane_id,
          phase: "evaluating",
          createdAt: new Date(nowFn()).toISOString(),
          updatedAt: new Date(nowFn()).toISOString(),
          delivery: null,
          bindingAttempts: 0,
        };
        acpPermissions.set(key, state);
        await evaluateAcpPermissionState(pane, perm, state);
      } else if (state.phase !== "awaiting_decision" && state.phase !== "delivered") {
        await driveAcpPermissionState(state);
      }
      if (body.status && ["allowed", "denied", "dismissed", "cancelled"].includes(String(body.status))) {
        const status = acpStatusFor(body.status);
        const decision = acpDecisionForStatus(body.status);
        if (state.decision && state.decision !== decision) {
          results.push({ ...acpPermissionDiagnostic(pane, perm, memberId), conflict: true, error: "permission_already_decided" });
          continue;
        }
        let row = state.approvalId ? store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(state.approvalId) : null;
        if (row?.status === "pending") {
          const changed = store.decideApprovalIfPending(row.id, {
            status,
            decided_by: actor,
            reason: body.reason || "member_permission_recovered",
          });
          if (changed?.ok && changed.row) {
            row = changed.row;
            auditApprovalDecision({
              actor,
              action: "approval_decide",
              target: memberId,
              member_id: memberId,
              pane_id: row.pane_id,
              kind: row.kind,
              command: row.command,
              target_path: row.target_path,
              decision: status,
              rule: row.redline_id || "",
              layer: "L0-recovery",
              risk: row.risk || "medium",
              source: "acp",
              detail: `approval=${row.id} status=${status} reason=${body.reason || "member_permission_recovered"}`,
            });
          }
        } else if (!row) {
          auditApprovalDecision({
            actor,
            action: "agent_session_permission",
            target: memberId,
            member_id: memberId,
            pane_id: pane.pane_id,
            kind: state.evalReq?.kind || "command",
            command: state.evalReq?.command || perm.tool_call?.rawInput?.command || perm.message || "",
            target_path: state.evalReq?.target_path || "",
            decision: status,
            rule: "direct_permission_recovery",
            layer: "L0-recovery",
            risk: "medium",
            source: "acp",
            detail: `permission=${perm.id} session=${session.id} reason=${body.reason || "member_permission_recovered"}`,
          });
        }
        state.status = status;
        state.decision = decision;
        state.phase = "delivering";
        state.converged = false;
        acpTouch(state);
        await attemptDeliverAcpPermission(state, { force: true });
      }
      results.push(acpPermissionDiagnostic(pane, perm, memberId));
    }
    const issues = results.filter((item) => item.blocked);
    auditApprovalDecision({
      actor,
      action: "permission_recover",
      target: memberId,
      member_id: memberId,
      pane_id: pane.pane_id,
      kind: "command",
      command: body.command || "",
      target_path: "",
      decision: body.status ? acpStatusFor(body.status) : "checked",
      rule: "member_permission_recover",
      layer: "L0-recovery",
      risk: "medium",
      source: "acp",
      detail: `session=${session.id} permissions=${results.length} issues=${issues.length}`,
    });
    return {
      status: 200,
      body: {
        ok: true,
        member_id: memberId,
        session_id: session.id,
        permissions: results,
        issues,
        recovery_actions: issues.flatMap((item) => item.recovery_actions ?? []),
        workspace_preserved: true,
        current_job_id: member.current_job_id ?? null,
        member_state: member.state ?? null,
      },
    };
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
        await resolveAcpApproval(row.id, "denied");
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
          void resolveAcpApproval(apr.id, "allowed");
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

  const configResult = (action, cli) => queryOrchConfig(absBus, action, { cli, validateTeam });
  function queryConfig(action, cli) {
    if (action === "validate") return configResult(action, cli);
    const { mode, policy } = approver.getConfig();
    const effective = {
      ...startupConfig,
      mode,
      mode_source: hotMode ? "hot" : modeInit.source,
      approval: {
        ...policy,
        unattended_mode: effectiveUnattended(),
        escalation_timeout_sec: effectiveTimeoutSec(),
        audit_file_mirror: auditMirrorEnabled(),
        max_consecutive_denies_per_job: policyMaxConsecutiveDenies(),
      },
    };
    return queryOrchConfig(absBus, action, { cli, effective, validateTeam });
  }

  function approverModelProjection(applyTiming = "hot") {
    return approverModelFromConfig(approver.config, { applyTiming });
  }

  function approvalConfigPayload() {
    const cfg = approver.getConfig();
    const timeout = effectiveTimeoutSec();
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
      mode_source: hotMode ? "hot" : modeInit.source,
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
      approval_engine: { state: "online", mode: cfg.mode },
      approver_model: approverModelProjection("hot"),
      stats: { ...(cfg.stats || {}), attention: { bridge: bridgeStats } },
    };
  }

  let approverRuntimeCaps = null;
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

  const attention = {
    enabled: Boolean(enablePebrel),
    bridge: null,
    bridge_status: () => ({ connected: false, stale: false, stale_since: null, lastRevision: 0, last_revision_at: 0, reconnectAttempt: 0 }),
  };
  if (attention.enabled) {
    let observation = 0;
    async function observePanes(paneMap, completeSnapshot = false, instance = {}) {
      const revision = ++observation;
      const bindings = memberManagement.revision;
      const panes = rpcSessions ? await rpcSessions.decorate([...paneMap.values()]) : paneMap;
      if (revision !== observation || bindings !== memberManagement.revision) return;
      rememberPaneSnapshot(panes, instance); ledger.deliverability.setSettled(completeSnapshot);
      reconcileAcpPermissions(latestPaneById);
      await observeQuotaPanes(latestPaneById, instance);
      if (revision !== observation) return;
      collaboration.syncJobs();
      ledger.observe(latestPaneById, { completeSnapshot, skipMember: (id) => memberQuota.frozen(id) });
      try { engine?.onPaneSnapshot(latestPaneById); } catch {}
    }
    const legacyBridge = new PebrelEventBridge({
      spawnFn: pebrelSubscribeFn || spawn,
      getPebrelCli,
      onPaneSnapshot: (panes, complete, snapshot) => {
        void observePanes(panes, complete, snapshot).catch(() => {});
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
    attention.bridge = ipc?.withLegacyBridge(legacyBridge, (panes, { changed, instance }) => {
      void observePanes(panes, true, instance).catch(() => {});
      if (changed) setImmediate(() => reconcile({ scanPanes: true }).catch(() => {}));
    }) ?? legacyBridge;
    attention.bridge_status = () => attention.bridge.status;
  }

  // ---------------- P26: native recovery engine + companion scripts ----------------
  // Wiring only; all logic lives in recovery-engine.mjs / script-runner.mjs (P26-2/P26-3).
  let latestPaneById = new Map();
  store.senderContext = id => {
    const member = store.getMember(id);
    const seed = contextRoster.find(entry => entry?.id === id);
    if (member || seed) return guard.view(latestPaneById.get(member?.pane_id ?? id), seed ?? member);
  };
  async function liveSenderContext(id) {
    // team_send can arrive before the daemon's next pane poll. Read only the current snapshot.
    if (!rpcSessions || !store.headless.has(id)) return;
    try {
      const snapshot = await rpcSessions.command(id, 'snapshot', { since: Number.MAX_SAFE_INTEGER });
      if (snapshot.ok && snapshot.session?.pane) {
        return guard.view(snapshot.session.pane, memberSeed(id) ?? store.getMember(id));
      }
    } catch {
      // Keep delivery available with the last observed context if the host is unavailable.
    }
  }
  let latestRuntimeInstance = {};
  function memberSeed(id) { return readTeamJson()?.members?.find((entry) => entry.id === id); }
  function ensureRosterMember(id, seed = memberSeed(id)) {
    const existing = store.getMember(id);
    if (existing || !seed) return existing;
    return store.upsertMember({ id, role: seed.role, cli: seed.cli, model: seed.model, persona: seed.persona,
      is_coordinator: seed.is_coordinator || id === 'lead', state: 'offline' });
  }
  function memberView(member, seed = memberSeed(member.id)) {
    const pane = member.state !== "offline" ? latestPaneById.get(member.pane_id ?? member.id) : null;
    const permissions = acpMemberPermissionView(member.id, pane);
    const cache = sessionCacheState(member, pane, nowFn(), seed);
    return { ...memberQuota.view(member), ...guard.view(pane, seed ?? member), ...channelInfo(member.cli || seed?.cli, seed ?? member),
      on_leave: seed?.on_leave === true, rpc: store.headless.has(member.id),
      last_session_active_at: Number.isFinite(cache.activity_ms) ? new Date(cache.activity_ms).toISOString() : null,
      cache_ttl_ms: cache.ttl_ms,
      configured_cache_ttl_ms: seed?.cache_ttl_ms ?? null,
      cache_ttl_source: cache.cache_ttl_source,
      auto_ttl_reset: canAutoTtlReset(member, cache),
      keepalive_enabled: keepaliveEnabledFor(member, seed),
      pending_next_start: pendingAgentOf(seed),
      held_total: store.heldCount(member.id), held_batch_version: store.heldBatchVersion(member.id),
      waiting_permission: permissions.waiting_permission,
      permission_issues: permissions.permission_issues,
      recovery_actions: permissions.recovery_actions,
      acp_permissions: permissions.acp_permissions };
  }
  function saveMemberSettings(id, settings, agent, binding = {}, commit = null) {
    const team = readTeamJson();
    const index = team?.members?.findIndex(entry => entry.id === id) ?? -1;
    if (index < 0) throw memberOperationError("member_not_configured", 404);
    const members = [...team.members];
    members[index] = { ...members[index] };
    const { settings: ignored, ...configuration } = agent ?? {};
    applyMemberSettings(members[index], settings, agent ? configuration : null);
    const next = { ...team, members };
    if (!agent && !commit) {
      writeTeamDoc(next);
      return ensureRosterMember(id, members[index]);
    }
    let wroteTeam = false;
    try {
      return store.upsertMember({ id, ...(!store.getMember(id) ? { state: "offline", role: members[index].role } : {}),
        ...binding, ...configuration }, {
        verifiedPane: Boolean(commit),
        afterSave: (emit, saved) => {
          commit?.(emit, saved);
          if (agent || Object.keys(settings).length) {
            writeTeamDoc(next);
            wroteTeam = true;
          }
        },
      });
    } catch (error) {
      if (wroteTeam) writeTeamDoc(team);
      throw error;
    }
  }
  function recordAgentChange(member) {
    activity.record("agent", "agent_changed", member.id, `${member.id} 已应用 Agent 配置`, {
      detail: { cli: member.cli, model: member.model, channel: member.channel },
    });
  }

  function protectedMember(member) {
    const seed = memberSeed(member.id);
    return member.is_coordinator || seed?.is_coordinator || seed?.is_approver || seed?.on_leave ||
      ["lead", "approver", approverId()].includes(member.id) || /^(?:ceo|主控)$/i.test(member.role);
  }
  function sameMemberBinding(member) {
    const latest = store.getMember(member.id);
    return latest && ["pane_id", "window_id", "pebrel_generation", "pebrel_process_id", "worktree", "cli", "model"]
      .every((field) => latest[field] === member[field]);
  }
  async function liveScreen(pane) {
    if (pebrelReadViewportFn) return pebrelReadViewportFn(pane);
    if (!ipc || ipc.legacy) return null;
    const result = await ipc.client.request("pane.read", { pane_id: pane.pane_id, window_id: pane.window_id, lines: 1, screen: true });
    return result?.ok ? result.result?.screen?.rows?.map((row) => row.map(([text]) => text).join("")).join("\n") ?? null : null;
  }
  async function observeQuotaPanes(panes, instance) {
    if (ephemeral) return;
    const members = store.listMembers().filter(member => member.pane_id != null || store.headless.has(member.id));
    await Promise.all(members.map(async member => {
      const pane = panes.get(member.pane_id ?? member.id);
      if (pane && bindingMatches(member, instance, pane)) activity.observeProvider(member.id, pane);
      await memberQuota.observe(member, pane, instance);
    }));
  }
  const memberQuota = new MemberQuota({ store, now: nowFn, random: jitterFn ?? Math.random, runtime: {
    seed: memberSeed,
    protected: protectedMember,
    currentPane: (member, pane, instance) => sameMemberBinding(member) && bindingMatches(member, instance, pane) &&
      instance.instance_generation === latestRuntimeInstance.instance_generation && instance.process_id === latestRuntimeInstance.process_id &&
      paneIdentity(latestPaneById.get(pane.pane_id ?? pane.member_id)) === paneIdentity(pane) &&
      latestPaneById.get(pane.pane_id ?? pane.member_id)?.state_change_seq === pane.state_change_seq,
    readViewport: liveScreen,
    sameBinding: sameMemberBinding,
    unbindTurn: (id) => {
      const active = ledger.active(id);
      if (active) ledger.end(id, active.turn_epoch, "member_suspended");
    },
    validate: (member, target) => {
      if (!enablePebrel) throw memberOperationError("member_runtime_unavailable", 503);
      const seed = memberSeed(member.id);
      if (seed?.on_leave || (target && (!seed || protectedMember(member)))) {
        throw memberOperationError("member_not_configured", 403);
      }
      if (memberManagement.isDismissing(member.id) || residentRecoveryInFlight.has(member.id)) throw memberOperationError("member_action_in_progress");
      if (store.listApprovals("pending").some((item) => item.member_id === member.id || (member.pane_id != null && item.pane_id === member.pane_id))) {
        throw memberOperationError("member_has_pending_approval");
      }
      const pane = latestPaneById.get(member.pane_id ?? member.id);
      if (target && paneIdentity(pane) && ["running", "attention", "waiting-input"].includes(pane.task_state)) {
        throw memberOperationError("member_agent_busy");
      }
    },
    inspect: async (member, expectedIdentity) => {
      const response = await listPanes();
      if (!response?.ok || !Array.isArray(response.result?.panes)) throw memberOperationError("member_runtime_unavailable", 503);
      const pane = uniquePaneIds(response.result.panes).get(member.pane_id ?? member.id);
      if (pane?.ambiguous) throw memberOperationError("ambiguous_member_pane");
      if (!pane || pane.exited || (response.result.instance_generation && member.pebrel_generation &&
          response.result.instance_generation !== member.pebrel_generation) || isBareShell(pane)) return null;
      if (!bindingMatches(member, response.result, pane) || !paneIdentity(pane) ||
          (expectedIdentity && paneIdentity(pane) !== expectedIdentity) || normalizeCliName(pane.agent.kind) !== normalizeCliName(member.cli)) {
        throw memberOperationError("stale_agent_session");
      }
      if (!settled(pane)) throw memberOperationError("member_agent_not_ready");
      if (!pane.rpc_session) {
        const screen = await liveScreen(pane);
        if (!isTuiReady(member.cli, screen)) {
          throw memberOperationError("member_agent_not_ready");
        }
      }
      return { ...pane, pebrel_generation: response.result.instance_generation, pebrel_process_id: response.result.process_id };
    },
    launch: (member, target, key, current, mcpReady, recordCandidate) => (memberAgentLaunch ?? launchMemberAgent)({ member, target, key, current,
      mcpReady, recordCandidate, root: absRoot, bus: absBus, group: readTeamJson()?.group || group, scan: listPanes, readViewport: liveScreen,
      rpcSessions, useRpc: target ? target.channel !== "pty" : usesAdapterHost(member.cli, memberSeed(member.id)), close: discardMemberAgent,
      openTab: ({ argv, cwd, group }) => runPebrelJsonAsync(["tab", "new", "--cwd", cwd,
        ...(group ? ["--group", group] : []), ...(argv.length ? ["--command", ...argv] : [])], 12_000),
    }),
    bind: (member, candidate, commit, target) => {
      const saved = saveMemberSettings(member.id, target?.settings ?? {}, target, {
        ...candidate.configuration, pane_id: candidate.pane_id, window_id: candidate.window_id,
        pebrel_generation: candidate.pebrel_generation, pebrel_process_id: candidate.pebrel_process_id,
        state: store.getMember(member.id)?.current_job_id ? "running" : "idle",
      }, commit);
      if (candidate.rpc_session && candidate.pane_id == null) store.headless.add(member.id);
      else store.headless.delete(member.id);
      latestPaneById.set(saved.pane_id ?? saved.id, candidate);
      dismissMemberAcpApprovals(member.id, "session_restarted");
      if (target) recordAgentChange(saved);
      return saved;
    },
    handoff: async (member, candidate, current) => {
      const job = member.current_job_id ? store.getJob(member.current_job_id) : null;
      const latest = store.db.prepare("SELECT thread_id FROM turns WHERE member_id = ? ORDER BY turn_epoch DESC LIMIT 1").get(member.id);
      const pending = ledger.pending(member.id).pending_obligations;
      const threadId = latest?.thread_id ?? pending[0]?.thread_id ?? (job ? `run:${job.run_id}` : "general");
      const { snapshot } = protocol.context(threadId);
      const text = ["[Pebrel 会话恢复] 以下为当前任务上下文。请保留上下文，等待下一次编排投递后再继续执行。",
        `成员 ${member.id} / ${member.role} · Thread ${threadId}`, job && formatDispatch(job),
        snapshot && `Working snapshot:\n${snapshot}`].filter(Boolean).join("\n\n");
      if (!current()) throw memberOperationError("stale_member_action");
      const result = candidate.rpc_candidate ? await rpcSessions.candidateCommand(member.id, candidate, "send_turn", {
        text, context: candidate.agent.session_id,
      }) : await sendTurn(candidate, text);
      if (!result?.ok) throw memberOperationError("member_context_delivery_failed", 502);
      if (!current()) throw memberOperationError("stale_member_action");
      const active = ledger.active(member.id);
      if (active) ledger.end(member.id, active.turn_epoch, "member_suspended");
      return threadId;
    },
    verifyCandidate: (candidate) => verifyMemberCandidate(candidate, listPanes, rpcSessions),
    close: discardMemberAgent,
    released: () => setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {})),
  } });
  const memberQuotaTimer = setInterval(() => memberQuota.tick(), 2000);
  memberQuotaTimer.unref?.();

  async function discardMemberAgent(candidate) {
    if (candidate.rpc_session) await rpcSessions?.candidateCommand(candidate.member_id, candidate, "close");
    if (candidate.pane_id == null) return;
    const response = await listPanes();
    if (!response?.ok) throw memberOperationError("member_runtime_unavailable", 503);
    if (!candidate.pebrel_generation || response.result?.instance_generation !== candidate.pebrel_generation) return;
    const pane = uniquePaneIds(response.result.panes || []).get(candidate.pane_id);
    if (bindingMatches(candidate, response.result, pane) &&
        (!candidate.agent || paneIdentity(pane) === paneIdentity(candidate) || (candidate.rpc_session && !pane.agent))) {
      const closed = await closeRecoveryPane(pane.pane_id, pane.window_id, { force: true });
      if (!closed?.ok) throw memberOperationError("member_candidate_cleanup_failed", 502);
    }
  }
  function rememberPaneSnapshot(paneMap, instance) {
    if (!paneMap) return;
    latestRuntimeInstance = { process_id: instance?.process_id, instance_generation: instance?.instance_generation };
    const panes = Array.isArray(paneMap)
      ? paneMap
      : paneMap instanceof Map
        ? [...paneMap.values()]
        : Array.isArray(paneMap.panes)
          ? paneMap.panes
          : Object.values(paneMap);
    latestPaneById = uniquePaneIds(panes);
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
    return [...new Set([reviewRoute(), route("escalation")].filter(Boolean))];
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
    engine = new RecoveryEngine({
      policy: ephemeral ? { ...startupConfig.recovery, enabled: false } : startupConfig.recovery,
      readPane: async (paneId, windowId, lines) => {
        const r = await readPane(paneId, windowId, lines);
        return r?.result?.text || "";
      },
      sendToPane: (paneId, windowId, text) => {
        const member = store.getMemberByPane(paneId);
        return member && memberQuota.frozen(member.id) ? { ok: false, error: "member_delivery_paused" } : sendToPane(paneId, windowId, text);
      },
      getJob: (id) => store.getJob(id),
      getMember: (id) => memberQuota.frozen(id) ? null : store.getMember(id),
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

  const residentRecoveryInFlight = new Map();
  let residentRecoveryPaused = false;
  let shuttingDown = false;

  function residentSeed(member, team) {
    const policy = engine.policy;
    if (!member || !policy.enabled || !policy.resident_auto_restart || member.is_coordinator || member.id === "lead") return null;
    if (policy.disabled_members.includes(member.id)) return null;
    const seed = (Array.isArray(team?.members) ? team.members : []).find((entry) => entry?.id === member.id);
    if (!seed || seed.on_leave === true || seed.is_coordinator || seed.is_approver || member.id === "approver" || member.id === approverId()) return null;
    const matches = [member.id, seed.role].some((value) => policy.resident_roles.includes(String(value ?? "").trim().toLowerCase()));
    return matches ? seed : null;
  }

  function residentNeedsRecovery(memberId) {
    return Boolean(store.db.prepare("SELECT 1 FROM runs WHERE state = 'running' LIMIT 1").get()) ||
      store.listInbox(memberId, { limit: 1, currentJointOnly: true }).length > 0;
  }

  function currentResidentSeed(incident) {
    if (residentRecoveryPaused || shuttingDown || !store.hasResidentLoss(incident.member_id, incident.loss_id)) return null;
    const member = store.getMember(incident.member_id);
    if (memberQuota.frozen(incident.member_id) || member?.state !== "offline" || member.pane_id != null) return null;
    return residentSeed(member, readTeamJson());
  }

  function announceResident(action, incident, detail) {
    const memberId = incident.member_id;
    const payload = { member_id: memberId, reason: incident.reason, rule_id: "resident_auto_restart", ...detail };
    const circuit = action === "resident_circuit_open";
    store.recordAudit({
      actor: "daemon:recovery", action, target: memberId,
      decision: circuit ? "notify" : "restarted", rule: incident.reason, meta: payload,
    });
    emitDaemonEvent(circuit ? "recovery.circuit_open" : "recovery.resident_restarted", "member", memberId, payload);
    const leadId = store.getMember("lead")?.id || store.listMembers().find((member) => member.is_coordinator)?.id || "lead";
    const body = circuit
      ? `[常驻自愈熔断] ${memberId} 在 10 分钟内已重试 ${detail.attempts} 次，自动重启暂停至 ${detail.retry_at}。请人工检查 CLI。`
      : `[常驻自愈] ${memberId} 已重启并绑定窗格 ${detail.pane_id}。`;
    store.sendMessage({ thread_id: "general", from_id: "daemon:recovery", to_id: leadId, kind: "alert", body, actionable: circuit });
  }

  function isBareShell(pane) {
    return (!ipc || ipc.legacy) && pane && !pane.exited && pane.agent == null && /^shell$/i.test(String(pane.title || "").trim());
  }

  function closeRecoveryPane(paneId, windowId, { force = false } = {}) {
    const args = ["pane", "close", String(paneId)];
    if (windowId != null) args.push("--window", String(windowId));
    if (force) args.push("--force");
    return pebrelPaneCloseFn ? invokePaneFn(pebrelPaneCloseFn, args, 6000)
      : viaRuntime(() => ipc.client.request("pane.close", {
        pane_id: paneId, window_id: windowId ?? null, force,
      }, { mutation: true }), () => runPebrelJsonAsync(args, 6000));
  }

  async function restartResident(incident) {
    const paneScan = await listPanes();
    if (!paneScan?.ok || !Array.isArray(paneScan.result?.panes) || !currentResidentSeed(incident)) return;
    const oldPane = incident.pane_id == null ? null : paneScan.result.panes.find((pane) => Number(pane.pane_id) === incident.pane_id);
    let cleanup = "not_needed";
    if (isBareShell(oldPane) &&
        (incident.window_id == null || Number(oldPane.window_id) === incident.window_id) && !store.getMemberByPane(incident.pane_id)) {
      const closed = await closeRecoveryPane(incident.pane_id, oldPane.window_id ?? incident.window_id);
      cleanup = closed?.ok ? "closed" : "close_failed";
    }
    const seed = currentResidentSeed(incident);
    if (!seed || !residentNeedsRecovery(incident.member_id)) return;
    const plan = planResidentRestart(incident, engine.policy, nowFn());
    if (plan.action !== "restart" || !store.saveResidentAttempt(incident.member_id, incident.loss_id, plan.attempts)) return;
    try {
      const receipt = await spawnResidentSeat(seed.id, readTeamJson());
      const current = currentResidentSeed(incident);
      if (!current) {
        if (receipt.pane_id != null && !store.getMemberByPane(receipt.pane_id)) {
          await closeRecoveryPane(receipt.pane_id, receipt.window_id, { force: true });
        }
        return;
      }
      const saved = await bindSpawnedSeat(current, receipt);
      announceResident("resident_auto_restarted", incident, { pane_id: saved.pane_id, attempts: plan.attempts.length, cleanup });
      setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
    } catch (err) {
      if (!store.hasResidentLoss(incident.member_id, incident.loss_id)) return;
      store.recordAudit({ actor: "daemon:recovery", action: "resident_restart_failed", target: incident.member_id,
        decision: "retry", rule: incident.reason, detail: String(err?.message || err).slice(0, 300) });
    }
  }

  function tickResidentRecovery() {
    if (!enablePebrel || residentRecoveryPaused || shuttingDown || !engine.policy.enabled || !engine.policy.resident_auto_restart) return;
    for (const incident of store.listResidentLosses()) {
      const memberId = incident.member_id;
      if (residentRecoveryInFlight.has(memberId) || !currentResidentSeed(incident) || !residentNeedsRecovery(memberId)) continue;
      const plan = planResidentRestart(incident, engine.policy, nowFn());
      if (plan.action === "circuit_open") {
        if (store.saveResidentAttempt(memberId, incident.loss_id, plan.attempts, true)) {
          announceResident("resident_circuit_open", incident, {
            attempts: plan.attempts.length,
            retry_at: new Date(plan.retry_at).toISOString(),
            tripped_reason: "resident_max_restarts",
          });
        }
      } else if (plan.action === "restart") {
        const operation = restartResident(incident).catch(() => {}).finally(() => residentRecoveryInFlight.delete(memberId));
        residentRecoveryInFlight.set(memberId, operation);
      }
    }
  }

  function spawnResidentSeat(memberId, team, groupOverride = null) {
    const teamRoot = path.basename(absBus) === ".agent-bus" ? path.dirname(absBus) : absRoot;
    const workRoot = Array.isArray(team?.roots) && team.roots.length ? String(team.roots[0]) : absRoot;
    const groupName = String(groupOverride || team?.group || group || path.basename(teamRoot));
    const spawnSeed = applyPendingAgent(team?.members?.find((entry) => entry?.id === memberId) ?? store.getMember(memberId));
    const args = [
      "--disable-warning=ExperimentalWarning", teamSpawnScript, "spawn", "--root", teamRoot, "--bus", absBus,
      "--cwd", workRoot, "--role", memberId, "--group", groupName, "--no-register",
      ...(rpcSessions?.wantsRpc?.(memberId, spawnSeed?.cli) ? ["--adapter-host"] : []),
    ];
    // Let the parent own registration so a completed child cannot undo a concurrent stop/remove.
    return new Promise((resolve, reject) => {
      execFile(process.execPath, args, { cwd: workRoot, windowsHide: true, timeout: 90_000 }, (err, stdout, stderr) => {
        const receipt = lastJsonObject(stdout);
        const paneId = receipt?.adapter_host ? null : Number(receipt?.pane_id);
        if (err || receipt?.ok !== true || (!receipt.adapter_host && (!Number.isSafeInteger(paneId) || paneId <= 0))) {
          const detail = String(stderr || stdout || err?.message || "spawn_failed").trim();
          reject(new Error(detail.slice(-300)));
          return;
        }
        resolve({ ...receipt, pane_id: paneId, window_id: receipt.window_id == null ? null : Number(receipt.window_id) });
      });
    });
  }

  async function startHeadlessSession(member) {
    let result;
    if (typeof rpcSessions.startResult === 'function') {
      result = await rpcSessions.startResult(member, member.worktree || absRoot);
    } else {
      const session = await rpcSessions.start(member, member.worktree || absRoot);
      result = { session, created: session?.created === true };
    }
    const session = result?.session;
    if (!session || session.pane.exited) throw memberOperationError('adapter_start_failed', 502);
    return { session, created: result.created === true,
      state: member.current_job_id || session.pane.task_state === 'running' ? 'running' : 'idle' };
  }

  async function startHeadless(member) {
    const { state } = await startHeadlessSession(member);
    return store.upsertMember({ id: member.id, state });
  }

  async function bindSpawnedSeat(seed, receipt, state = store.getMember(seed.id)?.current_job_id ? "running" : "idle") {
    const effective = applyPendingAgent(seed);
    const before = store.getMember(seed.id);
    if (receipt.adapter_host) {
      const candidate = {
        ...effective,
        pane_id: null,
        window_id: null,
        worktree: receipt.worktree ?? seed.worktree ?? before?.worktree ?? null,
        current_job_id: before?.current_job_id ?? null,
      };
      const started = await startHeadlessSession(candidate);
      if (!started.created) {
        // Host reused an existing session: keep its live projection and pending.
        return store.getMember(seed.id) ?? before ?? { ...seed, pane_id: null, window_id: null };
      }
      const saved = store.upsertMember({
        ...effective,
        pebrel_process_id: receipt.pebrel_process_id,
        pebrel_generation: receipt.pebrel_generation,
        pane_id: null,
        window_id: null,
        worktree: candidate.worktree,
        branch: receipt.branch ?? seed.branch ?? null,
        state: started.state,
      });
      persistMemberRepoRoot(saved.id, receipt.repo_root);
      recordHeadlessLaunchedAgent(seed.id, saved);
      return saved;
    }
    const saved = store.upsertMember({
      ...effective,
      pebrel_process_id: receipt.pebrel_process_id,
      pebrel_generation: receipt.pebrel_generation,
      pane_id: receipt.pane_id,
      window_id: receipt.window_id == null ? null : Number(receipt.window_id),
      worktree: receipt.worktree ?? seed.worktree ?? null,
      branch: receipt.branch ?? seed.branch ?? null,
      state,
    });
    persistMemberRepoRoot(saved.id, receipt.repo_root);
    commitStagedAgent(seed.id, saved);
    return saved;
  }

  // Fallback signal source: 5s tick over the last daemon pane snapshot. When the
  // P16 bridge is down/stale we refresh the snapshot ourselves so recovery stays live.
  async function recoveryTick() {
    if (!enablePebrel || ephemeral) return;
    const stat = attention.bridge?.status;
    if (!stat || !stat.connected || stat.stale) {
      try {
        await refreshPaneOwnership();
        const pr = await listPanes();
        if (pr?.ok) rememberPaneSnapshot(pr.result?.panes || [], pr.result);
      } catch {}
    }
    try {
      reconcileAcpPermissions(latestPaneById);
      engine?.tick(latestPaneById);
      tickResidentRecovery();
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

  function persistRecoveryPolicy(patch) {
    let doc = readTeamJson();
    if (!doc || typeof doc !== "object" || Array.isArray(doc)) doc = {};
    doc.recovery_policy = { ...doc.recovery_policy, ...patch };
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
    if (req.method === "PUT" && p === "/recovery/resident/lifecycle") {
      const body = await readJsonBody(req);
      if (typeof body?.member_id === "string" && body.member_id) {
        store.cancelResidentRecovery(body.member_id);
        await residentRecoveryInFlight.get(body.member_id);
      } else if (typeof body?.paused === "boolean") {
        residentRecoveryPaused = body.paused;
        if (body.paused && body.cancel === true) store.cancelResidentRecovery();
        if (body.paused) await Promise.allSettled(residentRecoveryInFlight.values());
      } else {
        return sendJson(res, 400, { ok: false, error: "invalid_resident_lifecycle" });
      }
      return sendJson(res, 200, { ok: true, paused: residentRecoveryPaused });
    }
    if ((req.method === "PUT" && p === "/recovery/config") || (req.method === "POST" && p === "/recovery/toggle")) {
      const body = await readJsonBody(req);
      const patch = p === "/recovery/toggle" ? { enabled: asEnabledFlag(body.enabled) } : body || {};
      const checked = validateRecoveryPolicy({ ...engine.policy, ...patch });
      if (!checked.ok) {
        return sendJson(res, 400, { ok: false, error: "invalid_recovery_policy", detail: checked.error });
      }
      persistRecoveryPolicy(Object.fromEntries(Object.keys(patch)
        .filter((key) => Object.hasOwn(checked.policy, key)).map((key) => [key, checked.policy[key]])));
      engine.configure(checked.policy);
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
      persistRecoveryPolicy({ disabled_members: checked.policy.disabled_members });
      engine.configure(checked.policy);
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
    activity.onEvent(ev);
  });

  // ---------------- Memory wiring (spec §2.4 / §3 / §5) ----------------
  // Read-only use of db.mjs/memory.mjs/gc.mjs; all gating lives here in the daemon.
  const memoryAllowedRoots = [absRoot, absBus, path.dirname(absRoot)];

  function isCurator(actorId) {
    const id = String(actorId || "").trim();
    if (!id) return false;
    return id === route("curation") || id === route("escalation") || Boolean(store.getMember(id)?.is_coordinator);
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

  // Only an explicit claim records hits. Reading the inbox never performs a match.
  function claimMemories(memberId, job) {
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

  function matchMemories(body) {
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
    return { ok: true, memories: matches.map(publicMatchedMemory), memory_hint: hint, char_count: Array.from(hint).length };
  }

  function inferMemoryScope(job) {
    const hay = `${job?.brief_path || ""} ${job?.title || ""}`;
    if (/(?:^|[\\/])v2(?:[\\/]|$)/i.test(hay) || /^v2[\\/]/i.test(hay)) return "module:v2";
    return "project";
  }

  // Trusted session identity comes from the Runtime pane snapshot, never from
  // client-supplied arguments. A member without an observed pane session cannot
  // be de-duplicated safely, so the skeleton is not inlined for it.
  function memberSessionIdentity(memberId) {
    const member = store.getMember(memberId);
    if (!member) return { member, session_id: null, source: null };
    const pane = latestPaneById.get(member.pane_id ?? member.id);
    if (!pane || pane.exited === true) return { member, session_id: null, source: null, pane: pane || null };
    const sessionId = pane.agent?.session_id ? String(pane.agent.session_id) : "";
    return { member, session_id: sessionId || null, source: sessionId ? (pane.rpc_session ? 'adapter' : 'runtime_pane') : null, pane };
  }

  function filterSkeletonLines(content) {
    const kept = [];
    let redacted = 0;
    for (const line of String(content ?? "").split(/\r?\n/)) {
      if (line.trim() && detectSecrets(line, [token])) { redacted += 1; continue; }
      kept.push(line);
    }
    return { lines: kept, redacted };
  }

  const REPLY_QUOTE_BUDGET_BYTES = 2048;
  function enrichReplyQuotes(memberId, pkg) {
    let budget = REPLY_QUOTE_BUDGET_BYTES;
    for (const message of pkg.messages || []) {
      if (!message?.reply_to) continue;
      const original = store.getMessage(message.reply_to, memberId);
      if (!original || original.thread_id !== message.thread_id || !store.messageVisibleToMember(memberId, original)) continue;
      const quote = { id: original.id, from_id: original.from_id, body: String(original.body ?? ""), created_at: original.created_at };
      const cost = Buffer.byteLength(JSON.stringify(quote));
      if (cost > budget) continue;
      budget -= cost;
      message.quoted_message = quote;
    }
    return pkg;
  }

  function inboxPayload(memberId, pkg, { advanceCursor = false, onDeliveryPlan = null } = {}) {
    enrichReplyQuotes(memberId, pkg);
    const thread = pkg.active_thread || pkg.messages?.[0]?.thread_id;
    const sessionId = memberSessionIdentity(memberId).session_id;
    let thread_context = null;
    if (advanceCursor) {
      const prepared = store.prepareThreadContext(memberId, sessionId, thread, pkg.messages || []);
      thread_context = prepared?.context ?? null;
      // The cursor is never committed while building the result: it only moves
      // after the caller/host confirms receipt with the one-time token.
      if (prepared?.plan?.session && onDeliveryPlan) onDeliveryPlan(prepared.plan);
    } else {
      thread_context = store.threadContext(memberId, sessionId, thread, pkg.messages || []);
    }
    return { ok: true, ...pkg, thread_context, memories: [], memory_hint: "", project_memory: projectMemoryForInbox(memberId) };
  }

  function readOnlyInboxPayload(memberId, input = {}) {
    const messageId = typeof input.message_id === "string" ? input.message_id : "";
    if (!messageId) return { ok: false, error: "message_id_required" };
    let offset = Number.isSafeInteger(input.offset) ? input.offset : null;
    if (offset == null && input.cursor != null) {
      const parsed = Number(input.cursor);
      if (Number.isSafeInteger(parsed)) offset = parsed;
    }
    if ((offset ?? 0) < 0) return { ok: false, error: "invalid_offset" };
    return store.readMessageForMember(memberId, messageId, { offset: offset ?? 0 });
  }

  // Inline only the bounded project skeleton, once per trusted runtime session.
  function projectMemoryForInbox(memberId) {
    const identity = memberSessionIdentity(memberId);
    const base = { path: "memory/MEMORY.md", session_id: identity.session_id, source: identity.source };
    if (!identity.session_id) return { ...base, injected: false, reason: "no_trusted_session" };
    if (store.inboxMemoryInjected(memberId, identity.session_id)) return { ...base, injected: false, reason: "already_injected" };
    const skeleton = readSkeleton(absBus);
    if (!skeleton.exists) return { ...base, injected: false, reason: "memory_missing" };
    const filtered = filterSkeletonLines(skeleton.content);
    const truncated = filtered.lines.length > MAX_SKELETON_LINES;
    const lines = filtered.lines.slice(0, MAX_SKELETON_LINES);
    while (lines.length && !lines[lines.length - 1].trim()) lines.pop();
    if (!lines.some((line) => line.trim())) {
      return { ...base, injected: false, reason: "memory_empty", redacted_lines: filtered.redacted };
    }
    const content = lines.join("\n");
    const contentHash = crypto.createHash("sha256").update(content).digest("hex");
    if (!store.markInboxMemoryInjected(memberId, identity.session_id, { source: "memory/MEMORY.md", lineCount: lines.length, contentHash })) {
      return { ...base, injected: false, reason: "already_injected" };
    }
    return { ...base, injected: true, reason: "first_inbox", line_count: lines.length,
      truncated, redacted_lines: filtered.redacted, content };
  }

  // Effective session-cache state for one member: the trusted pane session id
  // plus the latest turn activity recorded for that session generation.
  function sessionCacheState(member, pane, now = nowFn(), teamMember = memberSeed(member.id)) {
    const sessionId = !pane?.exited && pane?.agent?.session_id ? String(pane.agent.session_id) : null;
    const activityMs = sessionId ? store.sessionActivity(member.id, sessionId) : null;
    const refresh = keepalive.refresh.get(member.id);
    const cacheActivity = refresh?.sessionId === sessionId && Number.isFinite(activityMs)
      ? Math.max(refresh.at, activityMs) : activityMs;
    const state = resolveSessionCache({
      member,
      teamMember,
      sessionReset: startupConfig.session_reset,
      catalog: loadCatalog(),
      activity_ms: cacheActivity,
      now,
    });
    const lead_stale_reset_due = isLeadStaleResetDue({
      sessionReset: startupConfig.session_reset, activity_ms: activityMs, now,
    });
    return { ...state, session_id: sessionId, activity_ms: activityMs, lead_stale_reset_due };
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

  // run.finished => one distillation reminder to the curator per run. The
  // reminder is sent even for clean runs (no candidates, no rework) and is
  // persisted with a deterministic id so restarts/duplicate events cannot
  // wake the curator twice.
  function maybeNotifyRunDistill(runId, payload = null) {
    const id = String(runId || "").trim();
    if (!id) return;
    let run = null;
    try {
      run = store.getRun(id);
    } catch {}
    if (!run || run.distilled_at) return;
    // A replayed run.finished can be stale after the run was reopened by a
    // rework; only the currently terminal run may consume the dedupe key.
    const round = Number(run.completion_round || 0); if (!["done", "failed", "cancelled"].includes(run.state)) return; if (payload && (payload.completion_round == null || Number(payload.completion_round) !== round)) return;
    const candidateCount = Number(
      store.db.prepare("SELECT COUNT(*) AS c FROM memories WHERE status = 'candidate'").get()?.c || 0,
    );
    const reworkCount = Number(
      store.db.prepare("SELECT COALESCE(SUM(rework_count), 0) AS c FROM jobs WHERE run_id = ?").get(id)?.c || 0,
    );
    const curator = route("curation");
    if (!curator) return;
    // No local try/catch: a failed durable write must leave the cursor behind
    // so the notice is replayed instead of being silently lost.
    store.sendNotice({
      dedupe_key: `run-distill:${id}:${round}`,
      thread_id: `run:${id}`,
      from_id: "system",
      to_id: curator,
      kind: "system",
      body: `[记忆蒸馏提醒] Run ${id} 已完结（状态: ${run.state}；候选经验 ${candidateCount} 条，返工 ${reworkCount} 次）。请调用 memory_list(status="candidate") 审核蒸馏并按需更新 MEMORY.md，完成后调用 run_distill(run_id) 解锁 orch gc。`,
    });
  }

  // Failure triage and distillation reminders are replayed from committed
  // events through a durable cursor. The cursor only advances after the notice
  // is enqueued, so a failed write or a crash right after COMMIT retries on the
  // next event, reconcile round, or daemon restart without double-sending.
  function handleNoticeEvent(ev) {
    if (ev?.kind === "run.finished") maybeNotifyRunDistill(ev.entity_id, ev.payload);
    else if (ev?.kind === "job.failed") {
      notifyJobFailure(ev.payload?.job || store.getJob(ev.entity_id), ev.payload?.actor || null);
    }
  }

  const relayNotices = createRelayNoticePump(store, { route, probe: ledger.deliverability }); let noticeSeq = store.getNoticeCursor("notices") ?? store.latestSeq();
  let noticePumping = false;
  function pumpNotices() {
    if (noticePumping) return;
    noticePumping = true;
    try {
      for (;;) {
        const events = store.listEventsSince(noticeSeq, 200);
        if (!events.length) break;
        for (const ev of events) {
          handleNoticeEvent(ev);
          noticeSeq = ev.seq;
          store.setNoticeCursor(noticeSeq, "notices");
        }
      }
    } finally {
      noticePumping = false;
    }
  }

  const unsubNotices = store.onEvent(() => {
    try {
      pumpNotices(); relayNotices.pump();
    } catch {}
  });
  try {
    pumpNotices(); relayNotices.pump();
  } catch {}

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
      "attachments_min_age_hours",
      "prune_worktrees",
    ]) {
      if (src && src[key] !== undefined && src[key] !== null) out[key] = src[key];
    }
    return out;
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
          to_id: reviewRoute(),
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
  const deferredInjections = new Map();
  let reconciling = false;
  // In-flight recall claims: a concurrent repeat awaits the winning request's
  // interrupt outcomes instead of sending a second cancel.
  const revocationsInFlight = new Map();
  // A recall waits for running-turn injections and joint wakes already in flight
  // instead of reporting them as withdrawn before the transport returns.
  const inflightDeliveries = new Map();
  const beginInflightDelivery = (item) => {
    const key = `${item.item_id}:${item.member_id}`;
    let settle;
    const promise = new Promise((resolve) => { settle = resolve; });
    const handle = { key, item, promise, settle: (result) => {
      if (inflightDeliveries.get(key) === handle) inflightDeliveries.delete(key);
      settle(result);
    } };
    inflightDeliveries.set(key, handle);
    return handle;
  };
  // Accepted-but-unobserved session resets: Runtime may report the old session
  // for a while after accepting /new or new_session. While it does, the work
  // stays queued and an accepted request is never resent on timeout. Definite
  // failures retry immediately; ambiguous results retry only after the window
  // and only against the identity Runtime reports.
  const contextResets = new Map();
  const RESET_CONFIRM_WINDOW_MS = 5000;
  function isDefiniteTransportFailure(result) {
    return Boolean(result?.error) && (result.error.uncertain === false
      || ["pane_not_found", "target_not_found", "target_busy", "stale_agent_session",
        "cannot_target_remote_pane", "input_in_progress"].includes(result.error.code));
  }
  function isWakeIdle(member, pane) {
    if (ephemeral && (!pane?.agent || pane.rpc_session)) return false;
    return enablePebrel
      ? settled(pane)
      : member.state === "idle" || (member.state === "running" && store.getJob(member.current_job_id)?.state === "assigned");
  }
  // Same-Run hot-session affinity: only idle eligible seats are considered and a
  // miss falls straight back to roster order, so affinity never waits on a busy
  // member. The session generation (pane agent session_id) plus the latest turn
  // activity in that generation are the trusted cold/hot signals.
  function pickRunAffinityCandidate(job, candidates, paneById, now = nowFn()) {
    const threadId = `run:${job.run_id}`;
    let best = null;
    for (const member of candidates) {
      const pane = paneById.get(member.pane_id ?? member.id);
      const sessionId = pane?.agent?.session_id ? String(pane.agent.session_id) : null;
      if (!sessionId || ledger.lastThread(member.id, sessionId) !== threadId) continue;
      const cache = sessionCacheState(member, pane, now);
      if (!cache.hot) continue;
      const activity = store.sessionActivity(member.id, sessionId) ?? 0;
      if (!best || activity > best.activity) best = { member, activity };
    }
    return best?.member || null;
  }

  let stopping = false;
  let reconcilePending = false;
  let pendingPaneScan = false;
  let reconcileQueued = false;
  let reconcileIdleWaiters = [];
  function drainReconcileWaiters() {
    if (reconciling || reconcilePending || reconcileQueued) return;
    const waiters = reconcileIdleWaiters;
    reconcileIdleWaiters = [];
    for (const resolve of waiters) resolve();
  }
  async function reconcile({ scanPanes = true } = {}) {
    if (stopping) return;
    if (reconciling) {
      reconcilePending = true; // Bug B: an event during a running round must not be dropped
      pendingPaneScan ||= scanPanes;
      // Explicit callers (tests / CLI) await a fully settled round instead of
      // returning before the in-flight round (which may be awaiting git) dispatches.
      await new Promise((resolve) => reconcileIdleWaiters.push(resolve));
      return;
    }
    if (reconcileQueued) {
      pendingPaneScan ||= scanPanes;
      await new Promise((resolve) => reconcileIdleWaiters.push(resolve));
      return;
    }
    reconciling = true;
    try {
      // 0. Retry any notice left behind by a failed durable write.
      try {
        pumpNotices(); relayNotices.pump();
      } catch {}
      // 0. Two-phase leases: expire stale `assigned` jobs first (same round may re-dispatch).
      store.expireLeases();

      let paneById = new Map(!scanPanes ? latestPaneById : undefined);
      let paneScanOk = false;
      if (enablePebrel && scanPanes) {
        const bindings = memberManagement.revision;
        const pr = await listPanes();
        if (bindings !== memberManagement.revision) {
          reconcilePending = true;
          pendingPaneScan = true; ledger.deliverability.setSettled(false);
          return;
        }
        if (pr?.ok && Array.isArray(pr.result?.panes)) {
          paneScanOk = !pr.result.partial;
          paneById = uniquePaneIds(pr.result.panes);
          rememberPaneSnapshot(paneById, pr.result); ledger.deliverability.setSettled(paneScanOk);
          reconcileAcpPermissions(paneById);
          await observeQuotaPanes(paneById, pr.result);
          try {
            engine?.tick(paneById);
          } catch {}
        } else ledger.deliverability.setSettled(false);
      }

      collaboration.backfillAsks();
      collaboration.syncJobs();
      if (store.headless.size) rpcSessions?.watchTurns?.(() => void reconcile({ scanPanes: true }).catch(() => {}));
      ledger.observe(paneById, { completeSnapshot: paneScanOk, skipMember: (id) => memberQuota.frozen(id) });
      memberQuota.syncProtocolClocks();
      for (const [id, batch] of deferredInjections) {
        if (ledger.active(id)?.turn_epoch !== batch.epoch) deferredInjections.delete(id);
      }
      protocol.tick();
      const members = store.listMembers();
      const memberById = new Map(members.map((m) => [m.id, m]));


      if (enablePebrel && scanPanes && paneScanOk) {
        const team = readTeamJson();
        for (const m of members) {
          if (isApproverSeat(m.id) || memberQuota.frozen(m.id)) continue;
          if (m.pane_id == null) {
            if (!guard.restarting.has(m.id) && !store.headless.has(m.id) && !rpcSessions?.wantsRpc?.(m.id)) continue;
            const session = paneById.get(m.id);
            const state = !session || session.exited ? 'offline' : session.task_state === 'running' || m.current_job_id ? 'running' : 'idle';
            if (state !== m.state) {
              if (state === "offline") {
                dismissMemberAcpApprovals(m.id, "session_exited");
                activity.record("alert", "process_exited", m.id, `${m.id} 的进程已退出`, {
                  severity: "warning", alertKey: `exit:${m.id}`, detail: { exit_code: session?.exit_code ?? null },
                });
              } else if (m.state === "offline") activity.clear(`exit:${m.id}`);
              m.state = store.upsertMember({ id: m.id, state }).state;
            }
            await guard.tick(m.id, session, team?.members?.find(entry => entry.id === m.id) ?? m);
            continue;
          }
          const pane = paneById.get(m.pane_id ?? m.id);
          if (pane?.ambiguous) continue;
          const paneLost = !pane || pane.exited;
          const isCoordinator = m.is_coordinator === true || m.id === "lead";
          if (!paneLost && (isCoordinator || pane.agent != null) && m.state === "offline") {
            const state = m.current_job_id ? "running" : "idle";
            m.state = store.upsertMember({ id: m.id, state }).state;
            activity.clear(`exit:${m.id}`);
            try {
              store.recordAudit({
                actor: "daemon:reconcile",
                action: "member_pane_recovered",
                target: m.id,
                decision: state,
                detail: `pane_id=${m.pane_id}`,
              });
            } catch {}
            continue;
          }
          const agentLost = isBareShell(pane) && !memberManagement.isExplicit(m);
          if (!paneLost && (!agentLost || isCoordinator)) continue;
          const oldPaneId = m.pane_id;
          const reason = paneLost ? "member_pane_lost" : "member_agent_lost";
          const residentLoss = !residentRecoveryPaused && !shuttingDown && residentSeed(m, team)
            ? { reason, pane_id: agentLost ? oldPaneId : null, window_id: pane?.window_id ?? m.window_id ?? null }
            : null;
          const saved = store.upsertMember({ id: m.id, state: "offline", pane_id: null, window_id: null }, { residentLoss });
          dismissMemberAcpApprovals(m.id, "session_exited");
          activity.record("alert", "process_exited", m.id, `${m.id} 的进程已退出`, {
            severity: "warning", alertKey: `exit:${m.id}`, detail: { reason, exit_code: pane?.exit_code ?? null },
          });
          try {
            store.recordAudit({
              actor: "daemon:reconcile",
              action: reason,
              target: m.id,
              decision: "offline",
              detail: `pane_id=${oldPaneId}`,
            });
          } catch {}
          m.state = saved.state;
          m.pane_id = saved.pane_id;
          m.window_id = saved.window_id;
        }
        tickResidentRecovery(); try { resolvePendingNotices(store, ledger.deliverability); } catch {}
      }

      // 2. Reserve one dispatchable job per eligible member in priority order.
      //    Same-role idle seats prefer a hot session already in this Run; ties go
      //    to the most recently active session, otherwise existing roster order.
      const readyJobs = store.selectDispatchableJobs().filter((job) => protocol.canDispatch(job.run_id));
      const jobByMember = new Map();
      for (const job of readyJobs) {
        const eligible = members.filter((m) => {
          if (jobByMember.has(m.id) || memberQuota.frozen(m.id) || isMemberCooling(m.id) || ledger.active(m.id)) return false;
          if (m.is_coordinator || m.id === "lead" || /^(?:ceo|主控)$/i.test(String(m.role || ""))) return false;
          if ((m.pane_id == null && !store.headless.has(m.id)) || m.current_job_id) return false;
          const roleMatch =
            String(m.id).toLowerCase() === String(job.role).toLowerCase() ||
            String(m.role).toLowerCase() === String(job.role).toLowerCase() ||
            (job.role === "dev" && /dev|研发/i.test(`${m.id} ${m.role}`)) ||
            (job.role === "qa" && /qa|测试/i.test(`${m.id} ${m.role}`));
          return roleMatch && isWakeIdle(m, paneById.get(m.pane_id ?? m.id));
        });
        const candidate = pickRunAffinityCandidate(job, eligible, paneById) || eligible[0];
        if (candidate) jobByMember.set(candidate.id, job);
      }

      // 3. Send one doorbell per member for all its currently due work.
      store.skipOldBroadcasts(nowFn(), new Map([...paneById.values()].flatMap(p => {
        if (p.rpc_session && p.pane_id == null) return []; // Session rotation preserves queued group receipts.
        const started = p.agent?.started_at ?? p.session_started_at;
        const member = p.member_id ?? store.getMemberByPane(p.pane_id)?.id;
        return started && member ? [[member, typeof started === 'number' ? started : Date.parse(started)]] : [];
      })));
      advanceJointWakes(store, { now: nowFn(), timeoutMs: maxWakeDelay, readTeam: readTeamJson });
      const targetIds = new Set([...dueWakes().map((item) => item.member_id), ...jobByMember.keys()]);
      for (const toId of targetIds) {
        if (stopping) break;
        const target = store.getMember(toId);
        if (!target) continue;
        // Coordinator seats only wake for direct user messages and server-side
        // actionable work (jobs, obligations, actionable notices); member chatter
        // stays unread in the manual inbox regardless of @text or channel name.
        const coordinator = (toId === 'lead' || target.is_coordinator) && !isPmSeat(target);
        const chatKinds = ['chat', 'reply', 'steer'];
        const pendingForSeat = () => dueWakes(toId).filter(item => {
          const chat = item.kind === 'message' && chatKinds.includes(item.message_kind);
          const humanChat = chat && ['human', 'user'].includes(item.from_id);
          const message = chat ? store.getMessage(item.item_id) : null;
          const memberChat = chat && Boolean(message) && Boolean(store.getMember(item.from_id));
          const directMemberChat = memberChat && message.to_id === toId
            && (item.thread_id === 'general' || toId === 'lead' || Boolean(protocol.get(item.thread_id)));
          // In general a reply is addressed by the stored original author, never
          // by @text or a thread-wide broadcast that did not target the seat.
          const replyTarget = memberChat && item.thread_id === 'general' && message.reply_to
            ? store.getMessage(message.reply_to) : null;
          const replyToCoordinator = Boolean(replyTarget)
            && replyTarget.thread_id === item.thread_id && replyTarget.from_id === toId;
          const dedicatedMemberChat = memberChat
            && (item.thread_id === 'general' ? directMemberChat || replyToCoordinator : directMemberChat);
          const actionableWork = item.kind === 'obligation' || item.kind === 'assigned';
          const actionableNotice = item.kind === 'message' && !chat;
          if (coordinator && !humanChat && !dedicatedMemberChat && !actionableWork && !actionableNotice) return false;
          return !chat || (!isApproverSeat(toId) && (store.headless.has(toId) || (target.state !== 'running' && !target.current_job_id)));
        });
        if ((target.pane_id == null && !store.headless.has(toId)) || memberQuota.frozen(toId)) continue;
        const paneId = target.pane_id ?? toId;
        const pane = paneById.get(paneId);
        const active = ledger.active(toId);
        if (active) {
          if (target.pane_id == null && normalizeCliName(target.cli) === 'pi') {
            const batch = deferredInjections.get(toId) ?? { epoch: active.turn_epoch, failed: new Set() };
            await deliverRunning(store, rpcSessions, pane, active, dueWakes(toId), nowFn(), batch.failed,
              item => ledger.trackWake(active.turn_epoch, [item]), { begin: beginInflightDelivery });
            if (batch.failed.size) deferredInjections.set(toId, batch);
          }
          continue;
        }
        if (!isWakeIdle(target, pane) || (target.window_id != null && pane?.window_id != null
          && Number(target.window_id) !== Number(pane.window_id))) continue;
        const winId = target.window_id ?? pane?.window_id;
        const stillBound = () => !memberQuota.frozen(toId) && sameMemberBinding(target);
        const refreshPane = async () => {
          const result = await listPanes();
          return result?.ok ? uniquePaneIds(result.result?.panes || []).get(paneId) : null;
        };
        let expectedPane = pane;
        let job = target.current_job_id ? null : jobByMember.get(toId);
        const pendingWakes = pendingForSeat();
        if (!job && !pendingWakes.length) continue;
        const next = pendingWakes[0];
        if (next?.kind === "obligation" || (next && job && next.thread_id !== `run:${job.run_id}`)) job = null;
        let jobSync = null;
        if (job && target.worktree) {
          jobSync = await preJobSyncFor(target, job);
          if (!jobSync.ok) job = null;
        }
        if (enablePebrel) {
          expectedPane = await refreshPane();
          if (!isWakeIdle(target, expectedPane) || !stillBound() || (winId != null && expectedPane.window_id !== winId)) continue;
        }
        // TTL/cache reset happens before a new round is dispatched or woken, so
        // no dispatch message or wake is produced against a session that must be
        // reset first. A failed transport reset keeps the work queued for retry.
        const prospectiveThread = job ? `run:${job.run_id}` : pendingForSeat()[0]?.thread_id;
        if (!prospectiveThread) continue;
        const context = protocol.context(prospectiveThread);
        const session = expectedPane?.agent?.session_id;
        const previous = session ? ledger.lastThread(toId, session) : null;
        const explicit = Boolean(protocol.get(prospectiveThread));
        const permanentProtected = ttlProtected(target);
        const pmSeat = isPmSeat(target);
        const cache = sessionCacheState(target, expectedPane);
        // PM seats keep cross-Thread/cross-Run protection while the cache is hot;
        // an expiring/expired cache (ttlReset) overrides it. lead/coordinator stay
        // exempt from cache_ttl and Thread resets, and opt into only the separate
        // lead_stale_reset_hours policy after a long idle period.
        const ttlReset = canAutoTtlReset(target, cache) && cache.reset_due;
        const protectedSeat = permanentProtected || (pmSeat && !ttlReset);
        const leadStaleIdle = !target.current_job_id && target.state !== "running"
          && !ledger.active(toId) && !guard.maintenance.has(toId)
          && !expectedPane?.waiting_permission && isWakeIdle(target, expectedPane);
        const leadStaleReset = !ephemeral && enablePebrel && permanentProtected
          && cache.lead_stale_reset_due && leadStaleIdle;
        const leadStaleAudit = (decision, reason = "") => {
          const activityMs = store.sessionActivity(toId, session);
          const thresholdHours = Number(startupConfig.session_reset.lead_stale_reset_hours);
          const idleHours = Number.isFinite(activityMs) ? Math.max(0, (nowFn() - activityMs) / 3_600_000) : 0;
          auditLeadStaleReset(toId, decision, { idleHours, thresholdHours, reason });
        };
        const restoredContext = memberQuota.handoffMatches(toId, expectedPane, prospectiveThread);
        const contextReset = needsThreadIsolation({ pmSeat, session, ttlReset, mode: context.mode,
          thread: prospectiveThread, previous, explicit, finished: expectedPane?.task_state === 'finished' });
        const resetRequired = !ephemeral && !restoredContext &&
          (leadStaleReset || (!protectedSeat && (contextReset || ttlReset)));
        const inFlightReset = contextResets.get(toId);
        const resetOnSamePane = Boolean(inFlightReset) && inFlightReset.paneId === paneId;
        const resetPending = resetOnSamePane && inFlightReset.session === session;
        const resetObserved = resetOnSamePane && Boolean(session) && inFlightReset.session !== session;
        const resetWindowElapsed = resetPending && nowFn() - inFlightReset.sentAt >= RESET_CONFIRM_WINDOW_MS;
        const resetAccepted = resetPending && inFlightReset.accepted === true;
        if (resetObserved || (resetPending && !resetRequired)) contextResets.delete(toId);
        // The previous reset was accepted but Runtime still reports the same
        // session: keep the dispatch and wake queued and never resend because of
        // a timeout. Only unconfirmed requests may retry after the window.
        if (enablePebrel && resetPending && resetRequired && (resetAccepted || !resetWindowElapsed)) continue;
        if (enablePebrel && resetRequired && !resetObserved) {
          const command = expectedPane?.rpc_session ? null : getTuiCommand(target.cli, "clear");
          const canReset = Boolean(session) && Boolean(command || expectedPane?.rpc_session);
          if (!canReset) {
            if (leadStaleReset) {
              leadStaleAudit("retry", "lead_stale_reset_unavailable");
              continue;
            }
            if (contextReset) {
              auditSkippedSessionReset("scheduler:thread-context", toId, target.cli, "thread_context_isolation");
              continue;
            }
            // TTL-only reset without a usable transport must not strand the work.
            auditSkippedSessionReset("scheduler:cache-ttl", toId, target.cli, "cache_ttl_reset_unavailable");
          } else {
            const marker = resetPending ? inFlightReset : { paneId, session, sentAt: 0, attempts: 0, accepted: false };
            marker.sentAt = nowFn();
            marker.attempts += 1;
            marker.accepted = false;
            contextResets.set(toId, marker);
            const reset = expectedPane.rpc_session
              ? await rpcSessions.command(toId, "new_session", { id: expectedPane.rpc_session })
              : await sendToPane(paneId, winId, command);
            // Definite transport failures stay retryable on the next reconcile.
            // An ambiguous result stays unconfirmed and may be retried only after
            // the confirmation window, based on the identity Runtime reports.
            if (!reset?.ok) {
              if (isDefiniteTransportFailure(reset)) contextResets.delete(toId);
              if (leadStaleReset) {
                const code = typeof reset?.error === "string" ? reset.error : (reset?.error?.code || "reset_failed");
                leadStaleAudit("retry", code);
              }
              continue;
            }
            marker.accepted = true;
            if (expectedPane.rpc_session) dismissMemberAcpApprovals(toId, "session_reset", { sessionId: expectedPane.rpc_session });
            activity.record("reset_compact", "reset", toId, `${toId} 已请求重置会话`, {
              detail: { mode: "auto", reason: leadStaleReset ? "lead_stale" : ttlReset ? "cache_ttl" : "thread_context" },
            });
            if (!expectedPane.rpc_session) await waitPaneSeq(paneId, winId, paneStateChangeSeq(expectedPane), 5000);
            expectedPane = await refreshPane();
            if (!isWakeIdle(target, expectedPane) || !stillBound() || !expectedPane?.agent?.session_id
                || expectedPane.agent.session_id === session) continue;
            contextResets.delete(toId);
            if (leadStaleReset) leadStaleAudit("reset");
          }
        }
        if (!stillBound() || stopping || guard.maintenance.has(toId)) continue;
        if (job && !store.getMember(toId)?.current_job_id) {
          try { store.assignJob(job.id, toId, { dispatchBody: formatDispatch(job, jobSync) }); } catch {}
        }
        const items = pendingForSeat();
        const threadId = items[0]?.thread_id;
        if (!threadId || !stillBound() || stopping) continue;
        if (!ephemeral && enablePebrel && !expectedPane?.rpc_session && paneIdentity(expectedPane)) {
          const screen = await liveScreen(expectedPane).catch(() => null);
          if (!stillBound() || stopping) continue;
          memberQuota.rememberTurn(target, expectedPane, screen);
        }
        // The seat can change while fetching the screen or setting up the turn.
        const work = items.filter(item => item.thread_id === threadId &&
          (item.joint ? jointWakeCurrent(store, item) : !isRecalledMessage(store, item) && !store.isMessageHeld(item.item_id, item.member_id)));
        if (!work.length) continue;
        const protectedWork = work.some((item) => item.kind === "obligation");
        const pending = work.filter((item) => item.kind === "obligation").map((item) => item.item_id);
        store.ensureThread({ id: threadId, run_id: runIdFromThread(threadId), created_by: "scheduler" });
        const epoch = enablePebrel ? ledger.start(toId, threadId, expectedPane, pending) : null;
        if (epoch) ledger.recordTurnMessages(epoch, work);
        if (protectedWork && !epoch) {
          if (enablePebrel) {
            store.recordAudit({ actor: "scheduler", action: "turn_lifecycle_unavailable", target: toId,
              decision: "deferred", detail: `pane=${paneId} thread=${threadId}` });
            recordWakeAttempt(store, work.filter((item) => item.kind === "obligation"), { sent: false,
              now: nowFn(), maxDelayMs: maxWakeDelay, rejected: true });
          }
          continue;
        }
        if (epoch && expectedPane?.rpc_session && target.pane_id == null) ledger.trackWake(epoch, work);
        const directReply = !ephemeral && work.length === 1 ? directReplyPlan(store, toId, target, work[0], expectedPane) : null;
        const prompt = ephemeral ? ephemeralWake(absBus, toId, threadId, work) : formatWake(work, { epoch, context: context.mode,
          snapshot: context.mode === "snapshot" || previous !== threadId || explicit ? context.snapshot : "",
          directReply });
        const jointWork = work.filter(item => item.joint);
        const inflight = jointWork.map(beginInflightDelivery);
        const stillCurrent = work.length ? () => work.every(item =>
          item.kind !== 'message' || (item.joint ? jointWakeCurrent(store, item)
            : (!isRecalledMessage(store, item) && !store.isMessageHeld(item.item_id, item.member_id)))) : null;
        let sent;
        let rejected;
        try {
          sent = ipc || expectedPane?.rpc_session
            ? await sendTurn(expectedPane, prompt, stillCurrent) : await sendToPane(paneId, winId, prompt, stillCurrent);
          rejected = !sent?.ok && isDefiniteTransportFailure(sent);
          if (epoch && rejected) ledger.end(toId, epoch, "not_submitted");
          recordWakeAttempt(store, work, { sent: Boolean(sent?.ok), now: nowFn(), maxDelayMs: maxWakeDelay, rejected });
        } finally {
          for (const handle of inflight) handle.settle(sent);
        }
        if (epoch && !sent?.ok && !rejected) {
          store.recordAudit({ actor: "scheduler", action: "turn_delivery_uncertain", target: toId,
            decision: "await_turn_evidence", detail: `turn_epoch=${epoch}` });
        }
        if (!sent?.ok && work.some(item => item.attempts === 2)) {
          activity.record("alert", "delivery_failed", toId, `${toId} 连续三次投递失败`, {
            severity: "warning", alertKey: `delivery:${toId}`, detail: { thread_id: threadId, attempts: 3 },
          });
        }
        if (sent?.ok) {
          activity.clear(`delivery:${toId}`);
          memberQuota.clearHandoff(toId);
          keepalive.counts.delete(toId);
        }
      }
    } finally {
      reconciling = false;
      if (reconcilePending && !stopping) {
        reconcilePending = false;
        reconcileQueued = true;
        setImmediate(() => {
          const scan = pendingPaneScan;
          pendingPaneScan = false;
          reconcileQueued = false;
          if (stopping) drainReconcileWaiters();
          else reconcile({ scanPanes: scan }).catch(() => {});
        });
      } else {
        reconcilePending = false;
        drainReconcileWaiters();
      }
    }
  }

  // HTTP Server
  const handleRequest = async (req, res, routedUrl = req.url) => {
    const url = new URL(routedUrl || "/", `http://${req.headers.host || "127.0.0.1"}`);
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

    if (ephemeral && req.method !== 'GET' && !(req.method === 'POST' && /^\/(?:messages(?:\/.*)?|threads\/[^/]+\/(?:messages|read))$/.test(pathname))) {
      return sendJson(res, 409, { ok: false, error: 'ephemeral_chat_only' });
    }
    const scopedMember = req.headers["x-orch-member"];
    const sessionKey = req.headers["x-orch-member-session"];
    const requireCurrentMember = (id) => {
      if ((sessionKey && scopedMember !== id) || (id && !memberQuota.authorize(id, sessionKey))) {
        throw memberOperationError("stale_or_paused_member_session", 403);
      }
    };
    // The Hub stamps the authenticated local user on proxied requests; direct
    // calls fall back to the trusted loopback human. MCP routes use their own
    // member identity instead of this helper.
    const requestPrincipal = (fallback = "human") => {
      const raw = req.headers["x-orch-principal"] ?? req.headers["x-orch-member"];
      const value = Array.isArray(raw) ? raw[0] : raw;
      const text = String(value ?? "").trim();
      return text || fallback;
    };
    try {
      if (req.method === "POST" && pathname === "/member-session/ready") {
        if (!scopedMember || !sessionKey || !memberQuota.acknowledgeMcp(scopedMember, sessionKey)) {
          throw memberOperationError("stale_member_session", 403);
        }
        return sendJson(res, 200, { ok: true });
      }
      if (req.method === "POST" && pathname === "/mcp/delivery-confirm") {
        const body = await readJsonBody(req);
        const memberId = String(body?.member_id || scopedMember || url.searchParams.get("member") || "").trim();
        if (!memberId) return sendJson(res, 400, { ok: false, error: "member_id_required" });
        requireCurrentMember(memberId);
        if (!store.confirmPendingDelivery(body?.token, memberId)) {
          return sendJson(res, 404, { ok: false, error: "delivery_token_not_found" });
        }
        return sendJson(res, 200, { ok: true });
      }
      if (scopedMember) requireCurrentMember(scopedMember);
      const memberAction = pathname.match(/^\/members\/([a-z0-9][a-z0-9_-]{0,63})\/(retry-quota|switch-agent)$/i);
      if (req.method === "POST" && memberAction) {
        if (scopedMember || url.searchParams.has("member") || authHeader !== `Bearer ${token}`) {
          throw memberOperationError("member_action_forbidden", 403);
        }
        const [, id, action] = memberAction;
        const body = await readJsonBody(req);
        if (!body || typeof body !== "object" || Array.isArray(body)) throw memberOperationError("invalid_request", 400);
        const result = action === "retry-quota" ? await memberQuota.retry(id) : await memberQuota.switch(id, body);
        return sendJson(res, 200, { ...result, member: memberView(result.member) });
      }
      // P26: native recovery + companion scripts
      if (pathname === "/recovery" || pathname.startsWith("/recovery/")) {
        return await handleRecoveryRoute(req, res, url);
      }
      if (pathname === "/scripts" || pathname.startsWith("/scripts/")) {
        return await handleScriptsRoute(req, res, url);
      }

      // Snapshot & SSE
      if (req.method === "GET" && ["/config/show", "/config/validate"].includes(pathname)) {
        return sendJson(res, 200, queryConfig(pathname.split("/").pop(), url.searchParams.get("cli")));
      }
      if (req.method === "GET" && pathname === "/activity") {
        return sendJson(res, 200, { ok: true, ...activity.read(url.searchParams.get("limit")) });
      }
      if (req.method === "GET" && pathname === "/snapshot") {
        const snap = store.snapshot(url.searchParams.get("run_id"), requestPrincipal());
        const seeds = new Map((readTeamJson()?.members ?? []).map(seed => [seed.id, seed]));
        snap.members = snap.members.map(member => memberView(member, seeds.get(member.id)));
        if (Array.isArray(snap.pending_approvals)) {
          snap.pending_approvals = snap.pending_approvals.map((row) => {
            const delivery = acpDeliveryView(row);
            return {
              ...row,
              delivery,
              delivered: Boolean(delivery?.delivered),
              delivery_error: delivery?.error ?? null,
              recovery_actions: delivery?.recovery_actions ?? [],
            };
          });
        }
        snap.protocols = protocol.list();
        snap.joint_reviews = store.listJointReviews();
        const permission_issues = acpPermissionIssues(latestPaneById);
        return sendJson(res, 200, {
          ok: true,
          ...snap,
          ...activity.read(),
          approval_config: approvalConfigPayload(),
          permission_issues,
          waiting_permissions: permission_issues.filter((item) => item.waiting_permission),
        });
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

      const resetRoute = pathname.match(/^\/members\/([^/]+)\/reset-session$/);
      if (req.method === 'POST' && resetRoute) {
        const id = decodeURIComponent(resetRoute[1]);
        let body;
        try {
          body = await readJsonBody(req);
        } catch {
          return sendJson(res, 400, { ok: false, error: 'invalid_json' });
        }
        const mode = body && typeof body === 'object' && !Array.isArray(body) ? body.mode : undefined;
        if (!body || typeof body !== 'object' || Array.isArray(body) ||
            (mode !== undefined && mode !== null && mode !== 'reset' && mode !== 'compact')) {
          return sendJson(res, 400, { ok: false, error: 'invalid_reset_mode' });
        }
        const member = store.getMember(id);
        if (!member) return sendJson(res, 404, { ok: false, error: 'member_not_found' });
        if (member.state === 'running' || ledger.active(id)) return sendJson(res, 409, { ok: false, error: 'member_busy' });
        const current = member.pane_id == null && await rpcSessions?.command(id, 'snapshot', { since: Number.MAX_SAFE_INTEGER });
        if (!current?.ok) return sendJson(res, 409, { ok: false, error: 'agent_session_unavailable' });
        const pane = { ...current.session.pane, rpc_session: current.session.id, rpc_paused: current.session.paused };
        if (mode === 'compact') {
          // Manual compaction keeps the live session: never dismiss ACP approvals here.
          const result = await guard.compact(id, pane);
          if (result.ok) {
            latestPaneById.set(id, pane);
            activity.observeProvider(id, pane);
          }
          return sendJson(res, result.ok ? 200 : 409, result);
        }
        const result = await guard.reset(id, pane);
        if (result.ok) {
          latestPaneById.set(id, pane);
        }
        return sendJson(res, result.ok ? 200 : 409, result);
      }
      const recoverMemberPermissionsRoute = pathname.match(/^\/members\/([^/]+)\/permissions\/recover$/);
      if (req.method === 'POST' && recoverMemberPermissionsRoute) {
        const id = decodeURIComponent(recoverMemberPermissionsRoute[1]);
        const body = await readJsonBody(req);
        const outcome = await recoverMemberPermissions(id, body);
        return sendJson(res, outcome.status, outcome.body);
      }
      const streamRoute = pathname.match(/^\/members\/([^/]+)\/stream$/);
      if (req.method === 'GET' && streamRoute) {
        const member_id = decodeURIComponent(streamRoute[1]);
        if (!store.getMember(member_id)) return sendJson(res, 404, { ok: false, error: 'member_not_found' });
        const options = streamSnapshotOptions(url.searchParams);
        if (!options) return sendJson(res, 400, { ok: false, error: 'invalid_stream_page' });
        const result = await rpcSessions?.command(member_id, 'snapshot', options);
        if (!result?.ok) return sendJson(res, 409, { ok: false, error: result?.error ?? 'agent_session_unavailable' });
        const { last_seq: seq, events } = result.session;
        const pane = result.session.pane;
        const permissions = acpMemberPermissionView(member_id, { ...pane, rpc_session: result.session.id,
          member_id, rpc_pending_permissions: result.session.pending_permissions });
        const permissionFields = permissions.waiting_permission || permissions.permission_issues.length || permissions.recovery_actions.length
          ? {
              waiting_permission: permissions.waiting_permission,
              pending_permissions: result.session.pending_permissions ?? [],
              permission_issues: permissions.permission_issues,
              recovery_actions: permissions.recovery_actions,
              acp_permissions: permissions.acp_permissions,
            }
          : {};
        return sendJson(res, 200, { ok: true, member_id, seq, events,
          ...guard.view(pane, memberSeed(member_id) ?? store.getMember(member_id) ?? undefined),
          ...permissionFields });
      }
      const agentRoute = pathname.match(/^\/agent-sessions\/([^/]+)$/);
      if (rpcSessions && agentRoute && ["GET", "POST"].includes(req.method)) {
        const memberId = decodeURIComponent(agentRoute[1]);
        const input = req.method === "POST" ? await readJsonBody(req) : { since: Number(url.searchParams.get("since") ?? 0) };
        const action = req.method === "GET" ? "snapshot" : input.action;
        if (!["snapshot", "pause", "resume", "inject", "permission", "cancel"].includes(action)) return sendJson(res, 400, { ok: false, error: "unknown_pi_action" });
        const sessionId = input.session_id ?? (action === "permission" && input.permission_id == null ? undefined : input.id);
        const permissionId = input.permission_id ?? (action === "permission" && input.session_id ? input.id : undefined);
        if (action === "permission") {
          const rawStatus = input.status ?? input.decision ?? (input.confirmed === true ? "allow" : input.confirmed === false ? "deny" : null);
          const normalizedStatus = ["allowed", "allow", "approved", "confirmed"].includes(String(rawStatus)) ? "allowed"
            : ["denied", "deny", "denied_once", "rejected"].includes(String(rawStatus)) ? "denied"
              : ["dismissed", "cancelled", "canceled", "cancel"].includes(String(rawStatus)) ? "dismissed"
                : null;
          const decision = normalizedStatus === "allowed" ? "allow" : normalizedStatus === "dismissed" ? "cancel" : "deny";
          const current = await rpcSessions.command(memberId, "snapshot", { since: Number.MAX_SAFE_INTEGER });
          if (!current.ok) return sendJson(res, 409, current);
          const liveSession = current.session;
          const effectiveSession = sessionId ?? liveSession.id;
          const effectivePermission = permissionId ?? (liveSession.pending_permissions?.length === 1 ? liveSession.pending_permissions[0].id : undefined);
          if (effectiveSession !== liveSession.id) {
            return sendJson(res, 409, { ok: false, error: "stale_agent_session" });
          }
          const key = effectivePermission != null ? acpPermissionKey(effectiveSession, effectivePermission) : null;
          const state = key ? acpPermissions.get(key) : null;
          const livePerm = (liveSession.pending_permissions ?? []).find((perm) => String(perm.id) === String(effectivePermission));
          if (state?.decision && normalizedStatus && state.decision !== decision) {
            return sendJson(res, 409, { ok: false, error: "permission_already_decided", approval_id: state.approvalId ?? null,
              existing_decision: state.decision, existing_status: state.status ?? null });
          }
          if (!livePerm) {
            if (state?.delivery?.state === "delivered") {
              return sendJson(res, 200, { ok: true, idempotent: true, delivered: true, status: state.status, decision: state.decision });
            }
            if (state?.decision && normalizedStatus && state.decision === decision) {
              return sendJson(res, 200, { ok: true, idempotent: true, delivered: false, status: state.status, decision: state.decision });
            }
            return sendJson(res, 409, { ok: false, error: "unknown_permission_request" });
          }
          const result = await rpcSessions.command(memberId, "permission", {
            id: effectiveSession,
            permission_id: effectivePermission,
            status: normalizedStatus === "dismissed" ? "cancelled" : normalizedStatus ?? undefined,
            decision: input.decision ?? decision,
            confirmed: input.confirmed,
            optionId: input.optionId,
          });
          if (result.ok && livePerm) {
            if (result.session) projectSessionPane(memberId, result.session);
            const row = state?.approvalId ? store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(state.approvalId) : null;
            const decidedStatus = normalizedStatus;
            if (state && normalizedStatus && row?.status === "pending") {
              const changed = store.decideApprovalIfPending(row.id, {
                status: decidedStatus,
                decided_by: input.decided_by || "human:agent-session",
                reason: input.reason || "agent_session_permission",
              });
              if (changed?.ok && changed.row) {
                auditApprovalDecision({
                  actor: input.decided_by || "human:agent-session",
                  action: "approval_decide",
                  target: memberId,
                  member_id: memberId,
                  pane_id: changed.row.pane_id,
                  kind: changed.row.kind,
                  command: changed.row.command,
                  target_path: changed.row.target_path,
                  decision: changed.row.status,
                  rule: changed.row.redline_id || "",
                  layer: "L0-human",
                  risk: changed.row.risk || "medium",
                  source: changed.row.source || "acp",
                  detail: `approval=${changed.row.id} via=agent_session status=${changed.row.status}`,
                });
              }
            } else if (normalizedStatus) {
              auditApprovalDecision({
                actor: input.decided_by || "human:agent-session",
                action: "agent_session_permission",
                target: memberId,
                member_id: memberId,
                pane_id: liveSession.pane?.pane_id ?? null,
                kind: state?.evalReq?.kind || "command",
                command: state?.evalReq?.command || livePerm.tool_call?.rawInput?.command || livePerm.message || "",
                target_path: state?.evalReq?.target_path || "",
                decision: normalizedStatus,
                rule: "agent_session_permission",
                layer: "L0-human",
                risk: "medium",
                source: "acp",
                detail: `permission=${effectivePermission} session=${effectiveSession} approval=${row?.id ?? "-"}`,
              });
            }
            if (state && normalizedStatus) {
              state.status = normalizedStatus;
              state.decision = decision;
              state.phase = "delivered";
              state.delivery = { state: "delivered", attempts: (state.delivery?.attempts ?? 0) + 1, error: null, delivered_at: new Date(nowFn()).toISOString(), via: "agent_session" };
              acpTouch(state);
            }
          }
          const delivery = state ? acpDeliveryView(store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(state.approvalId) || null, state) : null;
          return sendJson(res, result.ok ? 200 : 409, {
            ...result,
            ...(normalizedStatus ? { status: normalizedStatus } : {}),
            ...(delivery ? { delivery, delivered: delivery.delivered, delivery_error: delivery.error, recovery_actions: delivery.recovery_actions } : {}),
          });
        }
        const result = await rpcSessions.command(memberId, action, { since: input.since, id: sessionId,
          permission_id: permissionId, text: input.text, method: input.method, confirmed: input.confirmed,
          decision: input.decision, optionId: input.optionId });
        if (result.ok && action === "cancel") {
          if (result.session) projectSessionPane(memberId, result.session);
          const current = await liveMemberSnapshot(memberId);
          const session = current.ok ? current.session.id : sessionId;
          dismissMemberAcpApprovals(memberId, "permission_cancelled", { sessionId: session, trigger: "agent_session_cancel" });
        }
        return sendJson(res, result.ok ? 200 : 409, result);
      }

      // Members
      if (req.method === "GET" && pathname === "/members") {
        const seeds = new Map((readTeamJson()?.members ?? []).map(seed => [seed.id, seed]));
        return sendJson(res, 200, { ok: true, members: store.listMembers().map(member => memberView(member, seeds.get(member.id))) });
      }
      const channelMatch = pathname.match(/^\/members\/([^/]+)\/channel$/);
      const patchMemberMatch = pathname.match(/^\/members\/([^/]+)$/);
      if (req.method === 'PATCH' && patchMemberMatch) {
        if (scopedMember || url.searchParams.has("member") || authHeader !== `Bearer ${token}`) {
          throw memberOperationError("member_action_forbidden", 403);
        }
        const id = decodeURIComponent(patchMemberMatch[1]);
        let body;
        try {
          body = await readJsonBody(req);
        } catch {
          return sendJson(res, 400, { ok: false, error: 'invalid_request' });
        }
        const seed = memberSeed(id);
        if (!seed) return sendJson(res, 404, { ok: false, error: "member_not_found" });
        if (isApproverSeat(id) || seed.is_approver === true) return sendJson(res, 409, { ok: false, error: "approver_protected" });
        const current = store.getMember(id) ?? seed;
        const { settings, agent } = memberSettings(seed, current, body);
        const online = current.state !== "offline" && (current.pane_id != null || store.headless.has(id));
        const changesAgent = agent && (agent.cli !== normalizeCliName(current.cli)
          || agent.model !== (current.model ?? "default")
          || agent.channel !== channelInfo(current.cli, { ...seed, channel: current.channel ?? seed.channel }).channel);
        if (changesAgent && online) {
          const result = await memberQuota.switch(id, body, settings);
          return sendJson(res, 200, { ...result, member: memberView(result.member), restarted: result.replaced });
        }
        if (agent && memberQuota.frozen(id)) throw memberOperationError("member_action_in_progress");
        const saved = saveMemberSettings(id, settings, agent);
        if (changesAgent) recordAgentChange(saved);
        if (Object.hasOwn(settings, "context_limit_tokens")) {
          store.recordAudit({ actor: "human", action: "member.context_limit_updated", target: id,
            decision: settings.context_limit_tokens === null ? "cleared" : "updated", detail: `context_limit_tokens=${settings.context_limit_tokens}` });
        }
        setImmediate(() => reconcile({ scanPanes: false }).catch(() => {}));
        return sendJson(res, 200, { ok: true, member: memberView(saved), restarted: false });
      }
      if (req.method === 'POST' && channelMatch) {
        const id = decodeURIComponent(channelMatch[1]);
        const { channel } = await readJsonBody(req);
        const team = readTeamJson();
        const seed = team?.members?.find(m => m.id === id);
        if (!seed || !ensureRosterMember(id, seed)) return sendJson(res, 404, { ok: false, error: 'member_not_found' });
        if (!channelInfo(seed.cli).supported_channels.includes(channel)) return sendJson(res, 400, { ok: false, error: 'unsupported_channel' });
        seed.channel = channel;
        seed.rpc = channel === 'rpc';
        delete seed.transport;
        writeFileAtomicMode(path.join(absBus, 'team.json'), JSON.stringify(team, null, 2) + '\n', 0o644);
        store.db.prepare('UPDATE members SET channel=? WHERE id=?').run(channel, id);
        recordAgentChange(store.getMember(id));
        return sendJson(res, 200, { ok: true, member: memberView(store.getMember(id), seed), restarted: false });
      }
      const bindMemberMatch = pathname.match(/^\/members\/([^/]+)\/bind$/);
      if (req.method === "POST" && bindMemberMatch) {
        const id = decodeURIComponent(bindMemberMatch[1]);
        const body = await readJsonBody(req);
        if (memberQuota.frozen(id)) throw memberOperationError("member_delivery_paused");
        const before = store.getMember(id);
        const result = await memberManagement.bind(id, body);
        if (before && !samePaneBinding(before, result.member)) memberQuota.cancel(id);
        return sendJson(res, 200, { ok: true, ...result });
      }
      if (req.method === "POST" && pathname === "/members") {
        let body = await readJsonBody(req);
        const before = store.getMember(body.id);
        const pinned = memberQuota.get(body.id);
        if (body.roster_sync && (pinned?.active_key || memberQuota.frozen(body.id))) {
          body = { id: body.id, role: body.role, persona: body.persona, is_coordinator: body.is_coordinator };
        } else if (memberQuota.frozen(body.id)) {
          throw memberOperationError("member_delivery_paused");
        }
        if (memberManagement.isDismissing(body.id)) return sendJson(res, 409, { ok: false, error: "member_control_in_progress" });
        const verifiedPane = !paneOwnership && body.pane_id != null && body.window_id != null && Boolean(body.pebrel_generation);
        if (verifiedPane) await memberManagement.verify(body);
        else if (body.pane_id != null) await refreshPaneOwnership();
        if (memberManagement.isDismissing(body.id)) return sendJson(res, 409, { ok: false, error: "member_control_in_progress" });
        const existed = Boolean(before);
        if (body.pane_id != null && store.headless.has(body.id)) throw memberOperationError('agent_session_active');
        const headless = body.adapter_host === true;
        if (headless && before?.pane_id != null && before.state !== 'offline') throw memberOperationError('pane_already_bound');
        const reusedPane = Boolean(before && body.pane_id != null && samePaneBinding(before, body));
        const launchKind = String(body.launch_kind || "").trim().toLowerCase();
        const reusedBinding = reusedPane || launchKind === "reuse";
        // Rebinding the same session keeps the actually running Agent config;
        // staged next-start edits must never leak into a live binding.
        if (reusedBinding && before) {
          body = { ...body, cli: before.cli, model: before.model, mode: before.mode ?? null, effort: before.effort ?? null };
        }
        // Adapter eligibility follows the effective config about to launch and
        // the roster channel rules: a fresh binding may use a staged CLI while a
        // reused binding has already been normalized back to its live config.
        if (headless && (body.pane_id != null || !rpcSessions?.wantsRpc(body.id, body.cli))) {
          throw memberOperationError('invalid_adapter_binding', 400);
        }
        let member;
        if (headless) {
          // Start the new session before publishing the member projection so a
          // failed start leaves the live row and staged pending config untouched.
          const candidate = {
            ...body,
            pane_id: null,
            window_id: null,
            worktree: body.worktree ?? before?.worktree ?? null,
            current_job_id: body.current_job_id ?? before?.current_job_id ?? null,
          };
          const started = await startHeadlessSession(candidate);
          if (!started.created) {
            // The host reused the slot's existing session. Keep the actual
            // live config and staged pending value, and publish no projection.
            const current = store.getMember(body.id) ?? before;
            return sendJson(res, 200, { ok: true, member: current });
          }
          member = store.upsertMember({ ...body, pane_id: null, window_id: null, state: started.state }, { verifiedPane });
        } else {
          member = store.upsertMember(body, { verifiedPane });
        }
        if (before && body.pane_id != null && !samePaneBinding(before, member)) memberQuota.cancel(member.id);
        persistMemberRepoRoot(member.id, body.repo_root);
        if (body.pane_id != null || headless) memberManagement.changed(member.id);
        // Only a fresh binding / freshly created headless session may promote
        // pending_agent; a same-session reuse or explicit reuse keeps it staged.
        if (headless && !reusedBinding) recordHeadlessLaunchedAgent(member.id, member);
        else if (body.pane_id != null && !reusedBinding) commitStagedAgent(member.id, member);
        {
          const reviewer = reviewRoute();
          if (reviewer && !existed && member.id !== reviewer && !member.is_coordinator) {
            store.sendMessage({
              thread_id: "general",
              from_id: "system",
              to_id: reviewer,
              kind: "system",
              actionable: false,
              body: `[团队变动] 新增成员 ${member.id} (${member.role}, ${member.cli}/${member.model})${member.persona ? ` — 职责: ${member.persona}` : ""}`,
            });
          }
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        }
        return sendJson(res, 200, { ok: true, member });
      }
      if (req.method === "POST" && pathname === "/members/stop-team") {
        const body = await readJsonBody(req);
        if (!Array.isArray(body?.closed_pane_ids) || body.closed_pane_ids.some((id) => !Number.isInteger(id))) {
          return sendJson(res, 400, { ok: false, error: "invalid_closed_panes" });
        }
        // Explicit team stop pins the message cutpoint before members are released.
        const cutpoint = store.persistStopCutpoint({ reason: "stop_team" });
        const closed = new Set(body.closed_pane_ids);
        const remaining = [];
        const requeuedJobs = [];
        for (const member of store.listMembers()) {
          if (!store.headless.has(member.id) && (member.is_coordinator || member.id === "lead" || /^(?:ceo|主控)$/i.test(String(member.role || "")))) continue;
          store.cancelResidentRecovery(member.id);
          if (member.pane_id != null && !closed.has(member.pane_id)) {
            remaining.push({ member_id: member.id, pane_id: member.pane_id });
            continue;
          }
          if (store.headless.has(member.id)) await rpcSessions.close(member.id);
          dismissMemberAcpApprovals(member.id, "member_stopped", { trigger: "stop_team" });
          memberQuota.cancel(member.id);
          requeuedJobs.push(...store.stopMember(member.id).requeued_jobs);
        }
        return sendJson(res, 200, { ok: true, remaining, requeued_jobs: requeuedJobs, cutpoint_rowid: cutpoint.cutpoint_rowid });
      }
      // Take one member offline in place: clear its pane binding and requeue
      // its running jobs. The members row and team.json roster stay intact so
      // the seat can be restarted later. Coordinator/approver are protected.
      const stopMemberMatch = pathname.match(/^\/members\/([^/]+)\/stop$/);
      if (req.method === "POST" && stopMemberMatch) {
        const mid = decodeURIComponent(stopMemberMatch[1]);
        if (memberManagement.isDismissing(mid)) return sendJson(res, 409, { ok: false, error: "member_control_in_progress" });
        const existing = store.getMember(mid);
        if (!existing) return sendJson(res, 404, { ok: false, error: "member_not_found" });
        if ((existing.is_coordinator || mid === 'lead') && !store.headless.has(mid) && !(await readJsonBody(req))?.switch_channel) {
          return sendJson(res, 409, { ok: false, error: "coordinator_protected" });
        }
        if (mid === "approver" || mid === approverId()) {
          return sendJson(res, 409, { ok: false, error: "approver_protected" });
        }
        await rpcSessions?.close(mid);
        dismissMemberAcpApprovals(mid, "member_stopped", { trigger: "member_stop" });
        const result = store.stopMember(mid);
        memberQuota.cancel(mid);
        setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        return sendJson(res, 200, {
          ok: true, ...result, previous_binding: { pane_id: existing.pane_id, window_id: existing.window_id },
        });
      }
      const nextStartAgentMatch = pathname.match(/^\/members\/([^/]+)\/next-start-agent$/);
      if (req.method === "POST" && nextStartAgentMatch) {
        const id = decodeURIComponent(nextStartAgentMatch[1]);
        let body = {};
        try { body = (await readJsonBody(req)) ?? {}; } catch { body = {}; }
        const team = readTeamJson();
        if (!team || !Array.isArray(team.members)) return sendJson(res, 404, { ok: false, error: "team_not_found" });
        const member = team.members.find((entry) => entry?.id === id);
        if (!member) return sendJson(res, 404, { ok: false, error: "member_not_found" });
        const built = buildNextStartAgent(member, body);
        if (!built.ok) return sendJson(res, 400, { ok: false, error: built.error, detail: built.detail });
        if (!getCli(normalizeCliName(built.desired.cli))) return sendJson(res, 400, { ok: false, error: "invalid_agent_config", detail: "unknown cli" });
        const candidate = { ...team, members: team.members.map((entry) => entry?.id === id ? { ...entry, ...built.desired } : entry) };
        const errors = validateTeam(candidate);
        if (errors.length) return sendJson(res, 400, { ok: false, error: "invalid_agent_config", errors });
        const staged = stageNextStartAgentOnTeam(team, id, body, { now: new Date(nowFn()).toISOString() });
        if (!staged.ok) return sendJson(res, staged.error === "member_not_found" ? 404 : 400, { ok: false, error: staged.error });
        writeTeamDoc(team);
        try {
          store.recordAudit({ actor: requestPrincipal(), action: "member.next_start_agent_saved", target: id, decision: staged.pending_next_start ? "pending_next_start" : "cleared",
            rule: "next_start_agent", detail: staged.pending_next_start ? `cli=${staged.pending_next_start.cli} model=${staged.pending_next_start.model}` : "same_as_live",
            meta: { member_id: id, pending_next_start: staged.pending_next_start } });
        } catch {}
        emitDaemonEvent("member.next_start_agent_saved", "member", id, { member_id: id, pending_next_start: staged.pending_next_start });
        return sendJson(res, 200, nextStartAgentResponse(id, team, store.getMember(id)));
      }
      const dismissMatch = req.method === "POST" ? pathname.match(/^\/members\/([^/]+)\/dismiss$/) : null;
      const delMemberMatch = req.method === "DELETE" ? pathname.match(/^\/members\/([^/]+)$/) : null;
      if (dismissMatch || delMemberMatch) {
        const mid = decodeURIComponent((dismissMatch || delMemberMatch)[1]);
        if (memberQuota.inFlight.has(mid)) throw memberOperationError("member_action_in_progress");
        const result = await memberManagement.remove(mid, { dismiss: Boolean(dismissMatch) });
        if (result.removed) memberQuota.cancel(mid);
        return sendJson(res, 200, { ok: true, ...result });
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
        const previousTeam = readTeamJson();
        const next = { ...teamDoc, dismissed_member_ids: dismissedRosterIds({
          ...teamDoc, dismissed_member_ids: dismissedRosterIds(previousTeam),
        }), updated_at: new Date().toISOString() };
        normalizeRosterPendingAgents(next, previousTeam);
        writeFileAtomicMode(path.join(absBus, "team.json"), JSON.stringify(next, null, 2) + "\n", 0o644);
        const updated = loadOrchConfig(absBus);
        engine.configure(updated.recovery);
        configureKeepalive(effectiveOrchConfig(updated, configOverrides).keepalive);
        if (!ephemeral && !keepaliveRunning) {
          clearTimeout(keepaliveTimer);
          scheduleKeepalive();
        }
        for (const member of next.members || []) {
          if (member?.on_leave === true) store.cancelResidentRecovery(member.id);
        }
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
        if (mount) return sendJson(res, 409, { ok: false, error: "use_control_plane_unmount" });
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
        store.cancelResidentRecovery(mid);
        await residentRecoveryInFlight.get(mid);
        const team = readTeamJson();
        const seed = Array.isArray(team?.members) ? team.members.find((member) => member?.id === mid) : null;
        if (!seed) return sendJson(res, 404, { ok: false, error: "member_not_found" });
        try {
          const receipt = await spawnResidentSeat(mid, team, body.group);
          await refreshPaneOwnership();
          const saved = await bindSpawnedSeat(seed, receipt, "idle");
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          return sendJson(res, 200, { ok: true, member: saved, pane_id: receipt.pane_id, window_id: receipt.window_id ?? null });
        } catch (err) {
          return sendJson(res, err.status ?? 502, { ok: false, error: err.code || "spawn_failed", detail: String(err?.message || err).slice(-300) });
        }
      }

      // Threads & Messages
      if (req.method === "GET" && pathname === "/threads") {
        return sendJson(res, 200, { ok: true, threads: store.listThreads() });
      }
      if (req.method === "POST" && pathname === "/threads") {
        const body = await readJsonBody(req);
        if (body.members !== undefined && body.protocol === undefined) {
          if (!Array.isArray(body.members) || !body.members.length || body.members.some(id => typeof id !== 'string' || !ensureRosterMember(id))) {
            return sendJson(res, 400, { ok: false, error: 'invalid_participant' });
          }
          if (body.id && (store.getThread(body.id) || body.id === 'general' || String(body.id).startsWith('run:'))) {
            return sendJson(res, 409, { ok: false, error: 'thread_exists' });
          }
          const thread = store.ensureThread({ id: body.id, title: body.title, kind: 'chat', created_by: 'human' });
          const participants = Object.fromEntries(body.members.map(id => [id, 'member']));
          const group = protocol.override(thread.id, { revision: 0, participants });
          return sendJson(res, 200, { ok: true, thread: { ...thread, members: Object.keys(participants) }, protocol: group, started_members: [] });
        }
        if (body.protocol !== undefined) {
          const actor = body.created_by || route("escalation");
          if (!isCurator(actor)) throw collaborationError("protocol_forbidden", 403);
          const protocolThread = protocol.create(body, actor);
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          return sendJson(res, 200, { ok: true, thread: store.getThread(protocolThread.thread_id), protocol: protocolThread });
        }
        return sendJson(res, 200, { ok: true, thread: store.ensureThread(body) });
      }
      const thrReadMatch = pathname.match(/^\/threads\/([^/]+)\/read$/);
      if (req.method === "POST" && thrReadMatch) {
        const id = decodeURIComponent(thrReadMatch[1]);
        let body = {};
        try { body = (await readJsonBody(req)) ?? {}; } catch { body = {}; }
        if (body.member_id !== undefined && (typeof body.member_id !== 'string' || !body.member_id.trim())) {
          return sendJson(res, 400, { ok: false, error: 'invalid_member_id' });
        }
        if (body.upto_rowid === undefined || body.upto_rowid === null
          || !Number.isSafeInteger(Number(body.upto_rowid)) || Number(body.upto_rowid) < 1) {
          return sendJson(res, 400, { ok: false, error: body.upto_rowid === undefined || body.upto_rowid === null ? 'read_tail_required' : 'invalid_read_tail' });
        }
        if (id !== 'general' && !store.getThread(id)) return sendJson(res, 404, { ok: false, error: 'thread_not_found' });
        try {
          const cursor = store.markThreadRead({ thread_id: id, member_id: body.member_id ?? 'human', upto_rowid: body.upto_rowid });
          return sendJson(res, 200, { ok: true, cursor });
        } catch (error) {
          const message = String(error?.message || error);
          return sendJson(res, 400, { ok: false, error: message === 'invalid_read_tail' || message === 'read_tail_required' ? message : 'invalid_cursor' });
        }
      }
      const groupMatch = pathname.match(/^\/threads\/([^/]+)(?:\/(members)(?:\/([^/]+))?)?$/);
      if (groupMatch && !groupMatch[2] && req.method === 'PATCH') {
        const id = decodeURIComponent(groupMatch[1]);
        const body = await readJsonBody(req);
        const thread = store.getThread(id);
        if (!thread && id !== 'general') return sendJson(res, 404, { ok: false, error: 'thread_not_found' });
        if (body?.title === undefined && body?.pinned_target_id === undefined) {
          return sendJson(res, 400, { ok: false, error: 'empty_thread_patch' });
        }
        if (body.title !== undefined && (id === 'general' || typeof body.title !== 'string' || !body.title.trim())) {
          return sendJson(res, 400, { ok: false, error: 'invalid_title' });
        }
        let pin = thread?.pinned_target_id ?? null;
        if (body.pinned_target_id !== undefined) {
          pin = body.pinned_target_id === '' ? null : body.pinned_target_id;
          if (pin !== null && (typeof pin !== 'string' || !ensureRosterMember(pin) || !store.groupRoute(id).roster.includes(pin))) {
            return sendJson(res, 400, { ok: false, error: 'invalid_participant' });
          }
        }
        const current = thread ?? store.ensureThread({ id, title: '团队协作频道', created_by: 'human' });
        return sendJson(res, 200, { ok: true, thread: store.updateThread(id, body.title?.trim() ?? current.title, pin) });
      }
      if (groupMatch && (req.method === 'DELETE' || (req.method === 'POST' && groupMatch[2]))) {
        const id = decodeURIComponent(groupMatch[1]);
        const row = protocol.get(id);
        // The native panel projects pre-protocol chats as revision zero on first invite.
        const legacy = !row && req.method === 'POST' && id !== 'general' && !id.startsWith('run:') && store.getThread(id);
        if (row ? JSON.parse(row.definition_json).id !== 'chat' || row.state !== 'active'
          : !legacy || legacy.run_id || !['team', 'chat', 'discussion'].includes(legacy.kind)) {
          return sendJson(res, 404, { ok: false, error: 'chat_not_found' });
        }
        const body = await readJsonBody(req);
        const participants = JSON.parse(row?.participants_json ?? '{}');
        const members = !groupMatch[2] ? Object.keys(participants) : groupMatch[3] ? [decodeURIComponent(groupMatch[3])] : body?.members;
        if (!Array.isArray(members) || members.some(mid => typeof mid !== 'string' || !ensureRosterMember(mid))) {
          return sendJson(res, 400, { ok: false, error: 'invalid_participant' });
        }
        const removed = [];
        if (req.method === 'DELETE') {
          for (const mid of members) if (Object.hasOwn(participants, mid)) { removed.push(mid); delete participants[mid]; }
        } else {
          for (const mid of members) if (!Object.hasOwn(participants, mid)) participants[mid] = 'member';
        }
        const group = protocol.override(id, { revision: body?.revision ?? row?.revision ?? 0, participants,
          moderator: row?.moderator && Object.hasOwn(participants, row.moderator) ? row.moderator : null, ...(!groupMatch[2] ? { state: 'aborted' } : {}) });
        return sendJson(res, 200, { ok: true, thread: { ...store.getThread(id), members: Object.keys(participants) },
          protocol: group, removed_members: removed, started_members: [], stopped_members: [] });
      }
      const clearMatch = pathname.match(/^\/threads\/([^/]+)\/clear$/);
      if (req.method === "POST" && clearMatch) {
        const id = decodeURIComponent(clearMatch[1]);
        let body = {};
        try { body = (await readJsonBody(req)) ?? {}; } catch { body = {}; }
        if (id !== 'general' && !store.getThread(id)) return sendJson(res, 404, { ok: false, error: 'thread_not_found' });
        try {
          const cleared = store.clearThreadForHuman({ thread_id: id, tail_rowid: body?.tail_rowid, viewer: body?.viewer ?? 'human' });
          try {
            store.recordAudit({ actor: requestPrincipal(), action: 'thread.cleared', target: id, decision: 'cleared',
              rule: 'human_visibility_watermark', detail: `tail_rowid=${cleared.cleared_rowid} cleared_messages=${cleared.cleared_messages} advanced=${cleared.advanced}` });
          } catch {}
          return sendJson(res, 200, { ok: true, ...cleared, unread_count: store.unreadCount(id, 'human') });
        } catch (error) {
          return sendJson(res, error.status || 400, { ok: false, error: error.code || error.message });
        }
      }
      const overrideMatch = pathname.match(/^\/threads\/([^/]+)\/human_override$/);
      if (req.method === "POST" && overrideMatch) {
        const body = await readJsonBody(req);
        if (!isCurator(body.actor_id || route("escalation"))) throw collaborationError("protocol_forbidden", 403);
        const threadId = decodeURIComponent(overrideMatch[1]);
        if (threadId === 'general') throw collaborationError('protocol_forbidden', 403);
        const overridden = protocol.override(threadId, body);
        try {
          store.recordAudit({ actor: body.actor_id || "human", action: "protocol.human_override",
            target: overridden.thread_id, decision: "allowed", rule: "human_override",
            detail: `${overridden.state} rev=${overridden.revision}` });
        } catch {}
        setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        return sendJson(res, 200, { ok: true, protocol: overridden });
      }
      const protocolMatch = pathname.match(/^\/threads\/([^/]+)\/protocol$/);
      if (req.method === "GET" && protocolMatch) {
        const row = protocol.get(decodeURIComponent(protocolMatch[1]));
        if (!row) throw collaborationError("protocol_thread_not_found", 404);
        return sendJson(res, 200, { ok: true, protocol: protocol.describe(row) });
      }
      const thrMsgMatch = pathname.match(/^\/threads\/([^/]+)\/messages$/);
      if (req.method === "GET" && thrMsgMatch) {
        const id = decodeURIComponent(thrMsgMatch[1]);
        const around = url.searchParams.get("around_rowid");
        if (around !== null && (!/^\d+$/.test(around) || Number(around) < 1)) {
          return sendJson(res, 400, { ok: false, error: 'invalid_cursor' });
        }
        const viewer = requestPrincipal();
        const messages = around === null
          ? store.listThreadMessages(id, 100, viewer)
          : store.listThreadMessagesAround(id, Number(around), 50, viewer);
        return sendJson(res, 200, { ok: true, messages, pinned_target_id: store.getThread(id)?.pinned_target_id ?? null, default_target_id: store.groupRoute(id).target });
      }
      const inboxMatch = pathname.match(/^\/inbox\/([^/]+)$/);
      if (req.method === "GET" && inboxMatch) {
        const includeAcked = url.searchParams.get("all") === "1";
        const member = decodeURIComponent(inboxMatch[1]);
        requireCurrentMember(member);
        const pkg = url.searchParams.get("seen") === "1"
          ? collaboration.inbox(member, { include_acked: includeAcked })
          : store.packageInbox(member, { include_acked: includeAcked });
        return sendJson(res, 200, inboxPayload(member, pkg));
      }
      if (req.method === "GET" && pathname === "/inbox-page") {
        try {
          return sendJson(res, 200, { ok: true, messages: daemonInboxPage(store.db, url.searchParams) });
        } catch (error) {
          return sendJson(res, error.status || 500, { ok: false, error: error.message });
        }
      }
      if (req.method === "POST" && pathname === "/inbox-reply") {
        try {
          const result = replyToInbox(store, (await readJsonBody(req)) ?? {}, reviewRoute());
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          return sendJson(res, 200, { ok: true, ...result });
        } catch (error) {
          return sendJson(res, error.status || 400, { ok: false, error: error.message });
        }
      }
      if (req.method === "GET" && pathname === "/messages/pending") {
        const memberId = String(url.searchParams.get("member_id") ?? url.searchParams.get("member") ?? "").trim();
        if (!memberId) return sendJson(res, 400, { ok: false, error: "member_id_required" });
        const rawLimit = url.searchParams.get("limit");
        if (rawLimit !== null && (!/^\d+$/.test(rawLimit) || Number(rawLimit) < 1)) {
          return sendJson(res, 400, { ok: false, error: "invalid_pagination" });
        }
        const statuses = url.searchParams.getAll("status").flatMap((value) => value.split(",")).map((s) => s.trim().toLowerCase()).filter(Boolean);
        try {
          const page = store.pendingMemberView(memberId, {
            statuses: statuses.length ? statuses : null,
            limit: rawLimit === null ? 30 : Math.min(Number(rawLimit), 100),
            cursor: url.searchParams.get("cursor"),
          });
          return sendJson(res, 200, page);
        } catch (error) {
          return sendJson(res, error.status || 400, { ok: false, error: error.code || error.message,
            ...(error.current_batch_version !== undefined ? { current_batch_version: error.current_batch_version } : {}) });
        }
      }
      if (req.method === "POST" && pathname === "/messages/pending/resolve") {
        const body = await readJsonBody(req);
        try {
          const result = store.resolveHeldMessages({
            memberId: body?.member_id ?? body?.member,
            action: body?.action,
            batchVersion: body?.batch_version,
            itemIds: body?.item_ids,
            actor: body?.actor_id || requestPrincipal(),
          });
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          return sendJson(res, 200, result);
        } catch (error) {
          return sendJson(res, error.status || 400, { ok: false, error: error.code || error.message,
            ...(error.current_batch_version !== undefined ? { current_batch_version: error.current_batch_version } : {}) });
        }
      }
      if (req.method === "GET" && pathname === "/messages") {
        const rawLimit = url.searchParams.get("limit");
        const beforeId = url.searchParams.get("before_id") ?? url.searchParams.get("before");
        if ((rawLimit !== null && (!/^\d+$/.test(rawLimit) || Number(rawLimit) < 1)) || beforeId === "") {
          return sendJson(res, 400, { ok: false, error: "invalid_pagination" });
        }
        const limit = rawLimit === null ? 50 : Math.min(Number(rawLimit), 200);
        const page = store.listMessagePage({ limit, beforeId, viewer: requestPrincipal() });
        if (!page) return sendJson(res, 404, { ok: false, error: "message_cursor_not_found" });
        return sendJson(res, 200, { ok: true, ...page });
      }
      if (req.method === 'POST' && (pathname === '/messages' || thrMsgMatch)) {
        const body = await readJsonBody(req);
        if (thrMsgMatch) {
          body.thread_id = decodeURIComponent(thrMsgMatch[1]);
          if (!store.getThread(body.thread_id)) return sendJson(res, 404, { ok: false, error: 'thread_not_found' });
          body.to_id ??= body.to ?? 'all';
          if (!['human', 'all'].includes(body.to_id)) collaboration.checkThread(body.thread_id, body.to_id);
        }
        if (body.attachments !== undefined && (!Array.isArray(body.attachments) || body.attachments.some(file => typeof file !== 'string' || !file.trim()))) {
          return sendJson(res, 400, { ok: false, error: 'invalid_attachments' });
        }
        body.to_id ??= body.to;
        body.from_id ??= body.from ?? 'human';
        if (body.from_id === 'human') body.to_id ??= 'all';
        if (body.reply_to && !body.thread_id) body.thread_id = store.getMessage(body.reply_to)?.thread_id;
        let message;
        let joint_review;
        if (ephemeral) message = sendEphemeral(body);
        else if (body.kind === "ask") {
          message = collaboration.ask(body.from_id, { to: body.to_id, question: body.body, thread_id: body.thread_id }).message;
        } else {
          const context = await liveSenderContext(body.from_id);
          if (body.joint) ({ message, joint_review } = store.sendJointMessage(body, context));
          else message = store.sendMessage(body, context);
        }
        setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
        return sendJson(res, 200, { ok: true, message, ...(joint_review ? { joint_review } : {}) });
      }
      const jointListMatch = pathname.match(/^\/threads\/([^/]+)\/joint-reviews$/);
      if (req.method === 'GET' && jointListMatch) {
        const id = decodeURIComponent(jointListMatch[1]);
        return sendJson(res, 200, { ok: true, reviews: store.listJointReviews(id) });
      }
      const jointRespondMatch = pathname.match(/^\/messages\/([^/]+)\/joint\/respond$/);
      if (req.method === 'POST' && jointRespondMatch) {
        const id = decodeURIComponent(jointRespondMatch[1]);
        let body = {};
        try { body = (await readJsonBody(req)) ?? {}; } catch { body = {}; }
        try {
          if (scopedMember && scopedMember !== body.member_id) throw collaborationError("joint_review_forbidden", 403);
          const outcome = store.respondJointReview(id, body);
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          return sendJson(res, 200, { ok: true, ...outcome });
        } catch (error) {
          return sendJson(res, error.status || 400, { ok: false, error: error.code || error.message });
        }
      }
      const jointEnqueueMatch = pathname.match(/^\/messages\/([^/]+)\/joint\/enqueue$/);
      if (req.method === 'POST' && jointEnqueueMatch) {
        const id = decodeURIComponent(jointEnqueueMatch[1]);
        let body = {};
        try { body = (await readJsonBody(req)) ?? {}; } catch { body = {}; }
        try {
          if (scopedMember && scopedMember !== body.member_id) throw collaborationError("joint_enqueue_forbidden", 403);
          const outcome = store.enqueueJointReview(id, body);
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          return sendJson(res, 200, { ok: true, ...outcome });
        } catch (error) {
          return sendJson(res, error.status || 400, {
            ok: false, error: error.code || error.message,
            ...(error.waiting_on ? { waiting_on: error.waiting_on } : {}),
            ...(error.dissent ? { dissent: error.dissent } : {}),
          });
        }
      }
      const revokeMatch = pathname.match(/^\/messages\/([^/]+)\/revoke$/);
      if (req.method === 'POST' && revokeMatch) {
        const id = decodeURIComponent(revokeMatch[1]);
        let body = {};
        try { body = (await readJsonBody(req)) ?? {}; } catch { body = {}; }
        const actor = body?.actor_id || body?.actor || 'human';
        if (!['human', 'user'].includes(String(actor))) return sendJson(res, 403, { ok: false, error: 'revoke_forbidden' });
        const message = store.getMessage(id);
        if (!message) return sendJson(res, 404, { ok: false, error: 'message_not_found' });
        if (!['human', 'user'].includes(message.from_id)) return sendJson(res, 403, { ok: false, error: 'revoke_forbidden' });
        const recordedResult = (current) => {
          try { return JSON.parse(current?.revoke_json || 'null'); } catch { return null; }
        };
        if (message.revoked_at) {
          const inFlight = revocationsInFlight.get(id);
          if (inFlight) {
            const done = await inFlight;
            return sendJson(res, 200, { ok: true, idempotent: true, message: done.message, result: done.result });
          }
          const recorded = recordedResult(message);
          const pending = (recorded?.outcomes || []).filter((entry) => entry.outcome === 'stop_pending')
            .map((entry) => entry.member_id);
          if (pending.length) {
            // A claim survived a daemon restart without its interrupt loop; report
            // truthfully instead of repeating cancels against a turn we cannot bind.
            for (const member of pending) {
              store.recordRevocationOutcome(id, { member_id: member, outcome: 'stop_failed', detail: 'interrupted' });
            }
            const saved = store.getMessage(id);
            return sendJson(res, 200, { ok: true, idempotent: true, message: saved, result: recordedResult(saved) });
          }
          return sendJson(res, 200, { ok: true, idempotent: true, message, result: recorded });
        }
        const inflightMembers = [...inflightDeliveries.values()]
          .filter((handle) => handle.item.item_id === id)
          .map((handle) => handle.item.member_id);
        const claim = store.beginRevocation(id, { actor: String(actor), ts: new Date(nowFn()).toISOString(), inFlight: inflightMembers });
        if (!claim.claimed) {
          const inFlight = revocationsInFlight.get(id);
          if (inFlight) {
            const done = await inFlight;
            return sendJson(res, 200, { ok: true, idempotent: true, message: done.message, result: done.result });
          }
          return sendJson(res, 200, { ok: true, idempotent: true, message: claim.message, result: recordedResult(claim.message) });
        }
        const run = (async () => {
          if (claim.pending.length) {
            // Snapshot the in-flight handles before any await: a handle removes
            // itself when it settles, and a later member in this loop may still
            // need to observe its real result.
            const pendingInflight = new Map();
            for (const memberId of claim.pending) {
              const handle = inflightDeliveries.get(`${id}:${memberId}`);
              if (handle) pendingInflight.set(memberId, handle);
            }
            const failedInflight = new Set();
            for (const [memberId, handle] of pendingInflight) {
              const delivered = await handle.promise;
              const ok = Boolean(delivered?.ok);
              store.settleInflightDelivery(id, memberId, { delivered: ok, ts: new Date(nowFn()).toISOString() });
              if (!ok) {
                failedInflight.add(memberId);
                store.recordRevocationOutcome(id, { member_id: memberId, outcome: 'revoked', detail: 'delivery_failed' });
              }
            }
            const listed = await listPanes();
            const panes = listed?.ok && Array.isArray(listed.result?.panes)
              ? uniquePaneIds(listed.result.panes) : null;
            for (const memberId of claim.pending) {
              if (failedInflight.has(memberId)) continue;
              const active = ledger.active(memberId);
              let entry;
              if (!active) {
                entry = { member_id: memberId, outcome: 'completed', detail: 'turn_ended' };
              } else {
                const result = await interruptMemberTurn(memberId, active, claim.message, panes);
                entry = result.ok
                  ? { member_id: memberId, outcome: 'stop_requested', via: result.via }
                  : { member_id: memberId, outcome: result.outcome, detail: result.detail };
              }
              store.recordRevocationOutcome(id, entry);
            }
          }
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          const saved = store.getMessage(id);
          return { message: saved, result: recordedResult(saved) };
        })();
        revocationsInFlight.set(id, run);
        try {
          const done = await run;
          return sendJson(res, 200, { ok: true, message: done.message, result: done.result });
        } finally {
          if (revocationsInFlight.get(id) === run) revocationsInFlight.delete(id);
        }
      }
      const cardSubmitMatch = pathname.match(/^\/messages\/([^/]+)\/card\/submit$/);
      if (req.method === 'POST' && cardSubmitMatch) {
        const messageId = decodeURIComponent(cardSubmitMatch[1]);
        let body;
        try {
          body = await readJsonBody(req);
        } catch {
          return sendJson(res, 400, { ok: false, error: 'invalid_request' });
        }
        const responder = requestPrincipal();
        try {
          const outcome = ephemeral
            ? (() => { throw collaborationError('ephemeral_chat_only', 409); })()
            : store.submitCard({ messageId, responder, response: body?.response ?? body });
          setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          return sendJson(res, 200, { ok: true, ...outcome });
        } catch (error) {
          if (!error?.code) throw error;
          const failure = { ok: false, error: error.code };
          for (const key of ['field', 'detail', 'card_state']) {
            if (error[key] !== undefined) failure[key] = error[key];
          }
          return sendJson(res, Number(error.status) || 400, failure);
        }
      }
      const cardCloseMatch = pathname.match(/^\/messages\/([^/]+)\/card\/close$/);
      if (req.method === 'POST' && cardCloseMatch) {
        const messageId = decodeURIComponent(cardCloseMatch[1]);
        let body = {};
        try { body = (await readJsonBody(req)) ?? {}; } catch { body = {}; }
        const actor = requestPrincipal();
        try {
          const message = store.getMessage(messageId);
          if (!message?.card) return sendJson(res, 404, { ok: false, error: 'card_not_found' });
          if (message.from_id !== actor && !isCurator(actor)) {
            return sendJson(res, 403, { ok: false, error: 'card_not_closable' });
          }
          const outcome = store.closeCard({ messageId, actor, reason: body?.reason ?? '' });
          return sendJson(res, 200, { ok: true, ...outcome });
        } catch (error) {
          if (!error?.code) throw error;
          const failure = { ok: false, error: error.code };
          if (error.card_state !== undefined) failure.card_state = error.card_state;
          return sendJson(res, Number(error.status) || 400, failure);
        }
      }
      if (req.method === 'POST' && pathname === '/messages/ack-thread') {
        const body = await readJsonBody(req);
        if (!body?.actor_id || !body.thread_id) return sendJson(res, 400, { ok: false, error: 'actor_and_thread_required' });
        return sendJson(res, 200, { ok: true, ...store.ackThread(body.thread_id, body.actor_id) });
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
        const messageId = decodeURIComponent(ackMatch[1]);
        requireCurrentMember(store.getMessage(messageId)?.to_id ?? body.actor_id);
        const message = store.ackMessage(messageId, body.actor_id || body.by || null);
        return sendJson(res, 200, { ok: true, message });
      }
      const repMatch = pathname.match(/^\/messages\/([^/]+)\/replies$/);
      if (req.method === "GET" && repMatch) {
        return sendJson(res, 200, { ok: true, replies: store.listRepliesTo(decodeURIComponent(repMatch[1]), requestPrincipal()) });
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
        const actor = body.actor_id || route("curation");
        if (!isCurator(actor)) throw memoryForbidden("memory_skeleton_init", actor);
        const out = initSkeleton(absBus, body.project_name || path.basename(absRoot));
        try {
          store.recordAudit({ actor, action: "memory_skeleton_init", target: out.path, decision: "allowed", rule: "memory_skeleton" });
        } catch {}
        return sendJson(res, 200, { ok: true, ...out });
      }
      if (req.method === "PUT" && pathname === "/memory/skeleton") {
        const body = await readJsonBody(req);
        const actor = body.actor_id || route("curation");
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
        const actor = body.actor_id || route("curation");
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
        return sendJson(res, 200, matchMemories(await readJsonBody(req)));
      }
      const memoryCurateMatch = pathname.match(/^\/memories\/([^/]+)\/curate$/);
      if (req.method === "POST" && memoryCurateMatch) {
        const body = await readJsonBody(req);
        const actor = body.actor_id || route("curation");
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
        const actor = body.actor_id || route("curation");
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
        const actor = body.actor_id || route("curation");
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
        return sendJson(res, 200, attachUnreadInboxHint({ ok: true, job }, req.headers["x-orch-member"]));
      }
      const claimMatch = pathname.match(/^\/jobs\/([^/]+)\/claim$/);
      if (req.method === "POST" && claimMatch) {
        const body = await readJsonBody(req);
        requireCurrentMember(body.member_id);
        const job = store.claimJob(decodeURIComponent(claimMatch[1]), body.member_id);
        const enriched = claimMemories(body.member_id, job);
        return sendJson(res, 200, { ok: true, job, ...enriched });
      }
      const jobAckMatch = pathname.match(/^\/jobs\/([^/]+)\/ack$/);
      if (req.method === "POST" && jobAckMatch) {
        const body = await readJsonBody(req);
        requireCurrentMember(body.member_id);
        const job = store.ackJob(decodeURIComponent(jobAckMatch[1]), body.member_id, body.assigned_at);
        return sendJson(res, 200, { ok: true, job });
      }
      const compMatch = pathname.match(/^\/jobs\/([^/]+)\/complete$/);
      if (req.method === "POST" && compMatch) {
        const body = await readJsonBody(req);
        const jobId = decodeURIComponent(compMatch[1]);
        const touchedJob = store.getJob(jobId);
        if (touchedJob?.assigned_to && memberQuota.get(touchedJob.assigned_to)) requireCurrentMember(touchedJob.assigned_to);
        const resObj = await completeJobWithPreflight(touchedJob?.id ?? jobId, body, body.member_id || body.actor || null);
        notifyJobCompletion(resObj.job);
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
        return sendJson(res, 200, attachUnreadInboxHint({ ok: true, job }, req.headers["x-orch-member"]));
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
        let nextApproverModel = null;
        if (body && typeof body === "object" && Object.hasOwn(body, "approver_model") && body.approver_model != null) {
          if (typeof body.approver_model !== "string" || !body.approver_model.trim() || body.approver_model.trim().length > 200) {
            throw approvalError("invalid_approver_model");
          }
          nextApproverModel = body.approver_model.trim();
        }
        const prev = approver.getConfig();
        const targetMode = nextMode || prev.mode;
        let approverModelApply = null;
        if (nextApproverModel) {
          const beforeModel = approverModelProjection("hot");
          if (beforeModel.env_override) {
            return sendJson(res, 409, { ok: false, error: "approver_model_env_override", approver_model: beforeModel });
          }
          try {
            writeApproverModelFile(approverCfgPath, nextApproverModel);
          } catch (err) {
            return sendJson(res, 400, { ok: false, error: "approver_config_write_failed", detail: String(err?.message || err) });
          }
          approver.reloadConfig();
          const applied = approver.config.model === nextApproverModel;
          const afterModel = approverModelProjection(applied ? "hot" : "next_start");
          approverModelApply = { applied, apply_timing: applied ? "hot" : "next_start",
            effective_model: afterModel.effective_model, previous_model: beforeModel.effective_model };
          if (beforeModel.configured_model !== nextApproverModel) {
            auditApprovalDecision({ actor: "human:approval-config", action: "approver_model_change", target: "approver.json",
              decision: nextApproverModel, rule: `prev=${beforeModel.configured_model ?? "none"}`, layer: "L0-config" });
            emitDaemonEvent("approval.approver_model_changed", "config", "approval", {
              prev_model: beforeModel.configured_model, model: nextApproverModel,
              applied, apply_timing: approverModelApply.apply_timing, source: afterModel.source,
            });
          }
        }
        if (nextMode || policyPatch) {
          try {
            persistApprovalConfig(absBus, nextMode, policyPatch, (file, team, mode) =>
              writeFileAtomicMode(file, JSON.stringify(team, null, 2) + "\n", mode));
          } catch (err) {
            return sendJson(res, 400, { ok: false, error: "team_write_failed", detail: String(err?.message || err) });
          }
          if (nextMode) hotMode = true;
          if (policyPatch) hotApprovalPolicy = { ...hotApprovalPolicy, ...policyPatch };
          approver.setConfig({
            ...(nextMode ? { mode: targetMode } : {}),
            ...(policyPatch ? { policy: { ...prev.policy, ...policyPatch } } : {}),
          });
        }
        const modeChanged = targetMode !== prev.mode;
        if (modeChanged || policyPatch) {
          auditApprovalDecision({
            actor: "human:approval-config",
            action: modeChanged ? "approval_mode_change" : "approval_policy_change",
            target: "team.json",
            decision: modeChanged ? targetMode : "updated",
            rule: modeChanged ? `prev=${prev.mode}` : Object.keys(policyPatch).join(","),
            layer: "L0-config",
          });
          emitDaemonEvent("approval.mode_changed", "config", "approval", {
            prev_mode: prev.mode,
            mode: targetMode,
            policy_updated: Boolean(policyPatch),
          });
        }
        return sendJson(res, 200, { ...approvalConfigPayload(), prev_mode: prev.mode,
          ...(approverModelApply ? { prev_approver_model: approverModelApply.previous_model, approver_model_apply: approverModelApply,
            applied: approverModelApply.applied ? "hot" : "next_start" } : {}) });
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
          const delivery = acpDeliveryView(row);
          return {
            ...base,
            cleanup_targets,
            hard_deny: Number(row.hard_deny) === 1,
            suggested_rule,
            delivery,
            delivered: Boolean(delivery?.delivered),
            delivery_error: delivery?.error ?? null,
            recovery_actions: delivery?.recovery_actions ?? [],
          };
        });
        return sendJson(res, 200, { ok: true, approvals: rows, permission_issues: acpPermissionIssues(latestPaneById) });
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
          is_pm: (body.member_id || member?.id) === reviewRoute(),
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
      const aprDismissMatch = pathname.match(/^\/approvals\/([^/]+)\/dismiss$/);
      if (req.method === "POST" && aprDismissMatch) {
        if (scopedMember || url.searchParams.has("member") || authHeader !== `Bearer ${token}` || requestPrincipal() !== "human") {
          throw memberOperationError("member_action_forbidden", 403);
        }
        const id = decodeURIComponent(aprDismissMatch[1]);
        const body = await readJsonBody(req);
        const before = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(id);
        if (!before) return sendJson(res, 404, { ok: false, error: "approval_not_found" });
        const key = acpKeyFromFingerprint(before.fingerprint);
        const state = acpApprovalBindings.get(id) || (key && acpPermissions.get(key));
        const row = dismissAcpApprovalRow(id, { actor: "human", trigger: "manual", manual: true,
          reason: typeof body?.reason === "string" ? body.reason.trim().slice(0, 240) : "manual_dismiss" });
        if (!row) throw memberOperationError("approval_dismiss_failed", 500);
        if (state) {
          acpPermissions.delete(state.key);
          acpApprovalBindings.delete(id);
          const result = await rpcSessions?.command(state.memberId, "permission", {
            id: state.sessionId, permission_id: state.permissionId, decision: "cancel", status: "cancelled",
          }).catch(() => null);
          if (result?.session) projectSessionPane(state.memberId, result.session);
        }
        return sendJson(res, 200, { ok: true, approval: row, dismissed: true });
      }
      const aprRecoverMatch = pathname.match(/^\/approvals\/([^/]+)\/(recover|retry|retry-delivery)$/);
      if (req.method === "POST" && aprRecoverMatch) {
        const body = await readJsonBody(req);
        const outcome = await recoverAcpApproval(decodeURIComponent(aprRecoverMatch[1]), body);
        return sendJson(res, outcome.status, outcome.body);
      }
      const aprDecideMatch = pathname.match(/^\/approvals\/([^/]+)\/decide$/);
      if (req.method === "POST" && aprDecideMatch) {
        const body = await readJsonBody(req);
        const aid = decodeURIComponent(aprDecideMatch[1]);
        const rowBefore = store.db.prepare("SELECT * FROM approvals WHERE id = ?").get(aid);
        if (!rowBefore) return sendJson(res, 404, { ok: false, error: "approval_not_found" });
        const requestedStatus = body.status || "allowed";
        const status = requestedStatus === "cancelled" ? "dismissed" : String(requestedStatus);
        if (!["allowed", "denied", "dismissed"].includes(status)) {
          return sendJson(res, 400, { ok: false, error: "invalid_approval_status" });
        }
        if (rowBefore.status !== "pending") {
          if (rowBefore.status !== status) {
            return sendJson(res, 409, { ok: false, error: "approval_already_decided", approval: rowBefore });
          }
          const delivery = rowBefore.source === "acp" ? await resolveAcpApproval(rowBefore.id, rowBefore.status) : acpDeliveryView(rowBefore);
          auditApprovalDecision({
            actor: `human:${body.decided_by || "human"}`,
            action: "approval_decide_retry",
            target: rowBefore.member_id || "",
            member_id: rowBefore.member_id,
            pane_id: rowBefore.pane_id,
            kind: rowBefore.kind,
            command: rowBefore.command,
            target_path: rowBefore.target_path,
            decision: rowBefore.status,
            rule: rowBefore.redline_id || "",
            layer: "L0-human",
            risk: rowBefore.risk || "",
            source: rowBefore.source || "",
            detail: body.reason || "idempotent_retry",
            meta: cleanupAuditMeta(parseCleanupTargets(rowBefore.cleanup_json)),
          });
          return sendJson(res, 200, {
            ok: true,
            approval: rowBefore,
            retried: true,
            delivered: Boolean(delivery?.delivered),
            delivery,
            delivery_error: delivery?.error ?? null,
            recovery_actions: delivery?.recovery_actions ?? [],
          });
        }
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
          status,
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
        if (row?.status === "allowed") resetDenyStreak(row.member_id);
        let delivery = null;
        if (row && row.source === "acp") {
          delivery = await resolveAcpApproval(row.id, row.status);
        } else if (row) {
          delivery = acpDeliveryView(row);
        }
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
          ...(delivery ? {
            delivered: Boolean(delivery.delivered),
            delivery,
            delivery_error: delivery.error ?? null,
            recovery_actions: delivery.recovery_actions ?? [],
          } : {}),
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
        const headerAck = req.headers["x-orch-delivery-ack"];
        if (headerAck) {
          requireCurrentMember(memberId);
          store.confirmPendingDelivery(Array.isArray(headerAck) ? headerAck[0] : headerAck, memberId);
        }
        if (id === undefined) {
          res.writeHead(202);
          return res.end();
        }
        const MCP_TOOLS = [
          ...CONFIG_TOOLS,
          ...COLLABORATION_TOOLS,
          { name: "team_members", description: "List all team members, roles, live states, worktrees, and current jobs.", inputSchema: { type: "object", properties: {} } },
          { name: "team_send", description: "Send a message to another team member. Optionally pass ack_delivery_id with reply_to for an atomic idempotent direct reply.", inputSchema: { type: "object", required: ["to", "body"], properties: { to: { type: "string" }, body: { type: "string" }, thread_id: { type: "string" }, kind: { type: "string" }, reply_to: { type: "string" }, ack_delivery_id: { type: "string" }, attachments: { type: "array", items: { type: "string" } } } } },
          { name: "job_enqueue", description: "Enqueue a new DAG job into the Task Pool.", inputSchema: { type: "object", required: ["run_id", "title"], properties: { id: { type: "string" }, run_id: { type: "string" }, title: { type: "string" }, role: { type: "string" }, priority: { type: "number" }, depends_on: { type: "array", items: { type: "string" } }, brief_path: { type: "string" }, report_path: { type: "string" }, max_rework: { type: "number" } } } },
          { name: "job_list", description: "List jobs in the Task Pool.", inputSchema: { type: "object", properties: { run_id: { type: "string" } } } },
          { name: "job_claim", description: "Claim a queued job (queued -> running).", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, member_id: { type: "string" } } } },
          { name: "job_ack", description: "Acknowledge an assigned job. Pass assigned_at from the assignment to bind the ACK to its lease.", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, member_id: { type: "string" }, assigned_at: { type: "string" } } } },
          { name: "job_complete", description: "Legacy job completion. Use submit_turn_artifact for a pending turn obligation.", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, status: { type: "string" }, summary: { type: "string" }, report_path: { type: "string" }, enqueue_merge: { type: "boolean" }, diff_stat: { type: "string" } } } },
          { name: "job_rework", description: "Send a job back to queued for rework.", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, reason: { type: "string" }, brief_path: { type: "string" } } } },
          { name: "job_update", description: "Edit a queued job (only state=queued; otherwise 409).", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, title: { type: "string" }, role: { type: "string" }, priority: { type: "number" }, depends_on: { type: "array", items: { type: "string" } }, brief_path: { type: "string" }, report_path: { type: "string" }, summary: { type: "string" } } } },
          { name: "job_delete", description: "Delete a queued job (only state=queued; otherwise 409).", inputSchema: { type: "object", required: ["job_id"], properties: { job_id: { type: "string" }, reason: { type: "string" } } } },
          { name: "merge_queue_list", description: "List worktree branches queued for merge.", inputSchema: { type: "object", properties: { run_id: { type: "string" } } } },
          { name: "merge_enqueue", description: "Preflight + enqueue a job's worktree branch into the serial Merge Queue, then wake the worker.", inputSchema: { type: "object", properties: { job_id: { type: "string" }, run_id: { type: "string" }, member_id: { type: "string" }, repo_root: { type: "string" }, branch: { type: "string" }, worktree: { type: "string" }, source_sha: { type: "string" }, base_branch: { type: "string" }, diff_stat: { type: "string" }, verify_cmd: { type: "string" }, priority: { type: "number" } } } },
          { name: "merge_retry", description: "Requeue a conflict/failed merge item (optionally with a new source_sha) and wake the worker.", inputSchema: { type: "object", required: ["merge_id"], properties: { merge_id: { type: "number" }, source_sha: { type: "string" } } } },
          { name: "memory_skeleton_read", description: "Read MEMORY.md skeleton (path/exists/content/line_count/byte_length/updated_at).", inputSchema: { type: "object", properties: {} } },
          { name: "memory_skeleton_update", description: "Curator-only: overwrite MEMORY.md (UTF-8 no BOM, <=80 lines / 6KB, no secrets).", inputSchema: { type: "object", required: ["content"], properties: { content: { type: "string" }, actor_id: { type: "string" } } } },
          { name: "memory_propose", description: "Propose a candidate memory (never auto-active).", inputSchema: { type: "object", required: ["title", "rule"], properties: { title: { type: "string" }, rule: { type: "string" }, scope: { type: "string" }, role: { type: "string" }, triggers: { type: "array", items: { type: "string" } }, rationale: { type: "string" }, source_run: { type: "string" }, source_job: { type: "string" }, proposed_by: { type: "string" } } } },
          MEMORY_MATCH_TOOL,
          { name: "memory_list", description: "List memories by status/role/scope/query; includes queue stats.", inputSchema: { type: "object", properties: { status: { type: "string" }, role: { type: "string" }, scope: { type: "string" }, q: { type: "string" }, stale_days: { type: "number" }, limit: { type: "number" } } } },
          { name: "memory_curate", description: "Curator-only: approve/update/supersede/reject a candidate memory.", inputSchema: { type: "object", required: ["memory_id", "action"], properties: { memory_id: { type: "string" }, action: { type: "string" }, patch: { type: "object" }, replacement_id: { type: "string" }, replacement: { type: "object" }, reason: { type: "string" }, actor_id: { type: "string" } } } },
          { name: "run_distill", description: "Curator-only: mark a run distilled (unblock gc); optional auto_gc.", inputSchema: { type: "object", required: ["run_id"], properties: { run_id: { type: "string" }, auto_gc: { type: "boolean" }, actor_id: { type: "string" } } } },
          { name: "bus_gc", description: "Curator-only: run bus GC (dry_run defaults to true).", inputSchema: { type: "object", properties: { dry_run: { type: "boolean" }, policy: { type: "object" }, actor_id: { type: "string" } } } },
        ];
        let deliveryToken = null;
        let deliveryPlan = null;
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
          requireCurrentMember(memberId);
          const tn = params?.name;
          const ta = params?.arguments || {};
          const ackFromArg = typeof ta.ack_delivery_token === "string" ? ta.ack_delivery_token.trim() : "";
          if (ackFromArg) {
            store.confirmPendingDelivery(ackFromArg, memberId);
            delete ta.ack_delivery_token;
          }
          let deliveryToken = null;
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
          if (tn === "config_show") resultObj = queryConfig("show", ta.cli);
          else if (tn === "config_validate") resultObj = queryConfig("validate");
          else if (tn === "team_members") resultObj = { ok: true, members: store.listMembers().map((member) => ({ ...memberQuota.view(member), rpc: store.headless.has(member.id) })) };
          else if (tn === "team_send") {
            try {
              const sent = collaboration.send(memberId, ta, await liveSenderContext(memberId));
              resultObj = sent?.deliveryReply
                ? { ok: true, message: sent.message, replayed: Boolean(sent.replayed) }
                : { ok: true, message: sent };
              setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
            } catch (error) {
              resultObj = { ok: false, error: error?.code || error.message };
            }
          } else if (tn === "team_inbox") {
            if (ta.message_id !== undefined && ta.message_id !== null && ta.message_id !== "") {
              resultObj = readOnlyInboxPayload(memberId, ta);
            } else {
              const pkg = collaboration.inbox(memberId, ta);
              resultObj = inboxPayload(memberId, pkg, {
                advanceCursor: true,
                onDeliveryPlan: (plan) => { deliveryToken = store.registerPendingDelivery(plan); },
              });
            }
          } else if (tn === "team_card_send" || tn === "team_card_submit" || tn === "team_card_close") {
            try {
              const outcome = tn === "team_card_send"
                ? { ok: true, message: collaboration.sendCard(memberId, ta, await liveSenderContext(memberId)) }
                : tn === "team_card_submit"
                  ? collaboration.submitCard(memberId, ta)
                  : collaboration.closeCard(memberId, ta);
              resultObj = outcome;
              if (tn !== "team_card_send") setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
            } catch (error) {
              if (!error?.code) throw error;
              const failure = { ok: false, error: error.code };
              for (const key of ['field', 'detail', 'card_state']) {
                if (error[key] !== undefined) failure[key] = error[key];
              }
              resultObj = failure;
            }
          } else if (tn === "joint_review_respond") {
            try {
              resultObj = { ok: true, ...store.respondJointReview(ta.message_id, {
                member_id: memberId, decision: ta.decision, note: ta.body ?? null,
              }) };
              setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
            } catch (error) {
              if (!error?.code) throw error;
              resultObj = { ok: false, error: error.code };
            }
          } else if (tn === "joint_review_enqueue") {
            try {
              resultObj = { ok: true, ...store.enqueueJointReview(ta.message_id, {
                member_id: memberId, title: ta.title ?? null, role: ta.role || 'dev',
                priority: ta.priority, brief_path: ta.brief_path ?? null, report_path: ta.report_path ?? null,
              }) };
              setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
            } catch (error) {
              if (!error?.code) throw error;
              resultObj = { ok: false, error: error.code, ...(error.waiting_on ? { waiting_on: error.waiting_on } : {}),
                ...(error.dissent ? { dissent: error.dissent } : {}) };
            }
          } else if (tn === "team_ask" || COMPOUND_ACTIONS.includes(tn)) {
            try {
              const outcome = tn === "team_ask"
                ? { ...collaboration.ask(memberId, ta), ...collaboration.pending(memberId, ledger.active(memberId)?.thread_id) }
                : await collaboration.act(memberId, tn, ta);
              resultObj = { ok: true, ...outcome };
              setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
            } catch (error) {
              if (!error?.code) throw error;
              resultObj = { ok: false, error: error.code, ...collaboration.pending(memberId, ledger.active(memberId)?.thread_id) };
            }
          } else if (tn === "job_enqueue") {
            resultObj = { ok: true, job: store.enqueueJob(ta) };
            setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
          } else if (tn === "job_list") {
            resultObj = { ok: true, jobs: store.listJobs(ta.run_id || null) };
          } else if (tn === "job_claim") {
            const claimer = ta.member_id || memberId;
            const claimedJob = store.claimJob(ta.job_id, claimer);
            const enriched = claimMemories(claimer, claimedJob);
            resultObj = { ok: true, job: claimedJob, ...enriched };
          } else if (tn === "job_ack") {
            try {
              requireCurrentMember(ta.member_id || memberId);
              resultObj = { ok: true, job: store.ackJob(ta.job_id, ta.member_id || memberId, ta.assigned_at) };
            } catch (err) {
              if (!err?.code) throw err;
              const errBody = { ok: false, error: err.code };
              if (err.state) errBody.state = err.state;
              return sendJson(res, 200, { jsonrpc: "2.0", id, result: { content: [{ type: "text", text: JSON.stringify(errBody) }], isError: true } });
            }
          } else if (tn === "job_complete") {
            let comp;
            try {
              collaboration.legacyJobAction(memberId, ta.job_id);
              comp = await completeJobWithPreflight(ta.job_id, ta, memberId);
            } catch (err) {
              if (!err?.code) throw err;
              const errBody = { ok: false, error: err.code };
              for (const key of ["state", "field", "files", "file_count"]) {
                if (err?.[key] !== undefined) errBody[key] = err[key];
              }
              return sendJson(res, 200, { jsonrpc: "2.0", id, result: { content: [{ type: "text", text: JSON.stringify(errBody) }], isError: true } });
            }
            notifyJobCompletion(comp.job, memberId);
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
            try {
              collaboration.legacyJobAction(memberId, ta.job_id);
              const reworkedJob = store.reworkJob(ta.job_id, { reason: ta.reason || "", brief_path: ta.brief_path || null });
              const captured = captureReworkMemory(reworkedJob, ta.reason || "", ta.auto_memory);
              setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
              resultObj = { ok: true, job: reworkedJob, ...captured };
            } catch (error) {
              if (!error?.code) throw error;
              resultObj = { ok: false, error: error.code, ...collaboration.pending(memberId, ledger.active(memberId)?.thread_id) };
            }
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
          } else if (tn === "memory_match") {
            resultObj = matchMemories(ta);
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
          // CTX snapshots are for the native client only, never part of model input.
          if (deliveryToken) {
            res.setHeader("X-Orch-Delivery-Token", deliveryToken);
            if (resultObj && typeof resultObj === "object" && !Array.isArray(resultObj)) resultObj.delivery_ack_token = deliveryToken;
          }
          if (unreadHintTools.has(tn)) resultObj = attachUnreadInboxHint(resultObj, memberId);
          const text = JSON.stringify(resultObj, (key, value) =>
            key === 'sender_ctx_tokens' || key === 'sender_ctx_limit' ? undefined : value, 2);
          return sendJson(res, 200, { jsonrpc: "2.0", id, result: { content: [{ type: "text", text }], isError: resultObj?.ok === false } });
        }
        return sendJson(res, 200, { jsonrpc: "2.0", id, error: { code: -32601, message: `Method not found: ${method}` } });
      }

      return sendJson(res, 404, { ok: false, error: `not_found:${pathname}` });
    } catch (err) {
      const status = Number(err?.status) || 400;
      const body = { ok: false, error: err?.code || String(err?.message || err) };
      for (const key of ["state", "field", "pattern", "line_count", "byte_length", "max_lines", "max_bytes", "limit", "action", "files", "file_count", "merge_skipped", "detail", "card_state"]) {
        if (err?.[key] !== undefined) body[key] = err[key];
      }
      return sendJson(res, status, body);
    }
  };

  const server = mount ? null : http.createServer(handleRequest);
  if (server) await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, host, resolve);
  });

  const addr = server?.address() ?? new URL(mount.url);
  const baseUrl = mount?.url ?? `http://${host}:${addr.port}`;
  const meta = {
    pid: process.pid,
    url: baseUrl,
    port: Number(addr.port),
    host: mount ? addr.hostname : host,
    mounted: Boolean(mount),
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
  writeFileAtomicMode(daemonMetaPath(absBus), JSON.stringify(meta, null, 2));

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
  if (wslRuntime && !mount) {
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
    Boolean(ipc || pebrelSubscribeFn) || (!injectedRuntime && (wslRuntime || (path.isAbsolute(bridgeCli) && fs.existsSync(bridgeCli))));
  if (enablePebrel && attention.bridge && bridgeCliReady) {
    try {
      attention.bridge.start();
    } catch {}
  }

  // Keep the 30s full safety scan. Check the SQLite due work every 5s so an
  // assigned job can be nudged during its normal lease even without pane events.
  let fallbackTicks = 0;
  const fallbackTimer = setInterval(() => {
    fallbackTicks += 1;
    const fullScan = fallbackTicks % 6 === 0;
    try {
      if (fullScan) pruneClosedWakes(store);
      const activeTurns = store.db.prepare("SELECT 1 FROM turns WHERE ended_at IS NULL LIMIT 1").get();
      const activeProtocols = store.db.prepare("SELECT 1 FROM thread_protocols WHERE paused = 0 LIMIT 1").get();
      if (fullScan || activeTurns || activeProtocols || store.db.prepare("SELECT 1 FROM notice_routes WHERE state = 'pending' LIMIT 1").get() || jointDeliveryDue(store.db, nowFn()) || dueWakes(null, 1).length) {
        reconcile({ scanPanes: enablePebrel }).catch(() => {});
      }
    } catch (err) {
      console.warn(`[orch-daemon] delivery sweep failed: ${err?.message || err}`);
    }
  }, 5000);
  fallbackTimer.unref();
  const rpcTimer = rpcSessions && setInterval(() => {
    if (!reconciling && (store.headless.size || guard.restarting.size)) {
      void reconcile({ scanPanes: true }).catch(() => {});
    }
  }, 250);
  rpcTimer?.unref?.();

  // Unattended / escalation timeout sweeper (10s + immediate first pass for restarts).
  let sweepTimer = null;
  const sweepIntervalMs = 10_000;
  const sweepTick = () => {
    sweepApprovals().catch(() => {});
  };
  sweepTick();
  sweepTimer = setInterval(sweepTick, sweepIntervalMs);
  sweepTimer.unref();

  const keepaliveTick = createKeepaliveTick({
    keepalive,
    store,
    memberQuota,
    isKeepaliveTarget,
    listPanes,
    sessionCacheState,
    sendTurn,
    nowFn,
    onSent: (id, count, max_count, sessionId) => {
      keepalive.refresh.set(id, { sessionId: String(sessionId), at: nowFn() });
      activity.record("keepalive", "keepalive_sent", id,
        `${id} 已发送缓存保活 ${count}/${max_count}`, { detail: { count, max_count } });
    },
  });


  let keepaliveTimer = null;
  let keepaliveRunning = false;
  function scheduleKeepalive() {
    if (stopping) return;
    keepaliveTimer = setTimeout(async () => {
      keepaliveRunning = true;
      try {
        configureKeepalive(effectiveOrchConfig(loadOrchConfig(absBus), configOverrides).keepalive);
        if (!keepalive.enabled) keepalive.counts.clear();
        await keepaliveTick();
      } catch {} finally {
        keepaliveRunning = false;
        scheduleKeepalive();
      }
    }, Math.min(keepalive.intervalMs, 30_000));
    keepaliveTimer.unref();
  }
  if (!ephemeral) scheduleKeepalive();

  const unreadHintTools = new Set(["team_send", "job_complete", "job_rework", "submit_turn_artifact",
    "approve_review", "request_rework", "reply_ask", "team_card_send", "team_card_submit", "team_card_close"]);
  function attachUnreadInboxHint(payload, memberId) {
    if (payload?.ok !== true || typeof memberId !== "string" || !store.getMember(memberId)) return payload;
    const count = store.unreadInboxCount(memberId);
    return count > 0 ? { ...payload, unread_inbox_count: count,
      unread_hint: `收件箱有 ${count} 条新消息，请适时调用 team_inbox` } : payload;
  }

  async function stop() {
    stopping = true;
    rpcSessions?.watcher?.abort();
    shuttingDown = true;
    clearInterval(fallbackTimer);
    if (rpcTimer) clearInterval(rpcTimer);
    clearInterval(recoveryTimer);
    clearInterval(memberQuotaTimer);
    await memberQuota.stop();
    for (const member of store.listMembers()) dismissMemberAcpApprovals(member.id, "team_stopped");
    if (sweepTimer) clearInterval(sweepTimer);
    if (keepaliveTimer) clearTimeout(keepaliveTimer);
    if (hubTimer) clearInterval(hubTimer);
    await Promise.allSettled(residentRecoveryInFlight.values());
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
    unsubNotices();
    contextResets.clear();
    memoryHitCache.clear();
    try {
      attention.bridge?.stop();
    } catch {}
    for (const c of sseClients) {
      try {
        c.end();
      } catch {}
    }
    sseClients.clear();
    if (server) await new Promise((r) => server.close(r));
    if (reconciling || reconcileQueued) await new Promise((resolve) => reconcileIdleWaiters.push(resolve));
    if (ephemeral) for (const member of store.listMembers()) store.removeMember(member.id);
    unmountPanes?.();
    store.close();
    if (readDaemonMeta(absBus)?.token === token) fs.rmSync(daemonMetaPath(absBus), { force: true });
  }

  // P22-4b startup recovery (spec §5.4 / E6): reset rows that were mid-flight
  // when the daemon died, scrub leftover `_merge` slot state, then wake the
  // worker for every repo that still has runnable items.
  let mergeRecovery = { requeued: 0, cleaned_slots: [] };
  try {
    store.failIncompleteMergeItems();
    mergeRecovery = await recoverStaleMergeItems(store, { policy: mergePolicy(), log: mergeLog });
  } catch (e) {
    mergeLog({ level: "warn", msg: "merge_recovery_failed", error: String(e?.message || e) });
  }
  try {
    drainMergeQueue();
  } catch (e) {
    mergeLog({ level: "warn", msg: "merge_startup_kick_failed", error: String(e?.message || e) });
  }

  if (mount) setImmediate(() => reconcile({ scanPanes: enablePebrel }).catch(() => {}));
  return {
    server,
    handleRequest,
    updateEphemeralPanes: ephemeral && (body => updateEphemeralPanes(store, readTeamJson(), body, listPanes, team => {
      writeFileAtomicMode(path.join(absBus, 'team.json'), JSON.stringify(team, null, 2) + '\n');
      contextRoster = team.members;
      memberManagement.changed();
    })),
    store,
    approver,
    meta,
    reconcile,
    stop,
    memberQuota,
    rpcSessions,
    startupHoldGate,
    recovery: engine,
    scripts: scriptSupervisor,
    recoveryTick,
    keepaliveTick,
    sessionCacheState,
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
  const policy = { ...input };
  for (const key of ["escalation_timeout_sec", "max_consecutive_denies_per_job"]) {
    if (policy[key] !== undefined) policy[key] = Number(policy[key]);
  }
  const errors = approvalPolicyErrors(policy);
  if (errors.length) throw approvalError("invalid_approval_policy", errors[0].path.replace(/^approval_policy\./, ""));
  return normalizeApprovalPolicy(policy);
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

  const daemonCmd = [process.execPath, "--disable-warning=ExperimentalWarning", SCRIPT_PATH, "--root", root, "--bus", bus];
  if (args.port != null) daemonCmd.push("--port", String(args.port));
  if (targetGroup) daemonCmd.push("--group", targetGroup);
  if (args["approval-mode"] != null) daemonCmd.push("--approval-mode", String(args["approval-mode"]));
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
        bus_dir: bus,
        focused_back: Boolean(!args["no-focus-back"] && callerPane),
      },
      null,
      2,
    ),
  );
}

if (isMain(import.meta.url)) {
  const nodeErr = localWslNodeError() || nodeVersionError();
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

  startDaemon({
    busDir: bus,
    projectRoot: root,
    port,
    enablePebrel,
    hubUrl,
    hubToken,
    hubProjectId,
    group,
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
