#!/usr/bin/env node
// Multi-project Orch Hub gateway (`orch-hub.mjs`).
// Responsibilities:
//   1. Project registry (`~/.pebrel-orch/registry.json`, 0600, atomic writes)
//   2. Multi-project aggregation: ProjectSummary / global approvals / reports
//   3. Single-project reverse proxy to its `orch-daemon` (token auto-injected)
//   4. Auth: loopback pass-through, hub-token Bearer, pairing-code -> HttpOnly cookie
//   5. Aggregated SSE stream (per-daemon upstream `/events` subscriptions)
//   6. Daemon self-registration endpoints (register / heartbeat / unregister)
//
// Zero dependencies. Run: `node --disable-warning=ExperimentalWarning v2/orch-hub.mjs --port 4318`

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import crypto from "node:crypto";
import { execFile, spawn, spawnSync } from "node:child_process";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";
import { isMain } from "../scripts/is-main.mjs";
import { qrSvg, qrAscii } from "./qr.mjs";
import { linuxToWslUnc, LOGIN_WRAP_SCRIPT, localWslNodeError, probeWslNode } from "./wsl-env.mjs";
import {
  loadNotifications,
  saveNotifications,
  normalizeChannelList,
  publicChannelList,
  deliver as deliverNotification,
} from "./notifier.mjs";
import { normalizePathForMatch, parseWslUncPath, pathSignature, wslPathKey } from "./project-paths.mjs";
import { dismissFromRoster, dismissedRosterIds, localOverview, memberProtection, readRoster } from "./local-overview.mjs";
import { samePaneBinding, snapshotPaneInfo } from "./runtime-pane-binding.mjs";
import { PROJECT_MOUNT_PREFIX, ProjectMounts, mountedJson, routeMountedProject } from "./project-mounts.mjs";
import { lastJsonObject, parseCliArgs } from './control-plane-cli.mjs';
import { durableRegistry, ephemeralTeams } from './ephemeral-teams.mjs';
import { WslHosts } from "./wsl-host-client.mjs";
import { handleProjectInit, listTeamTemplates } from "./project-init.mjs";
import { handleInboxRequest } from "./command-inbox.mjs";
import { validateRecoveryPolicy } from "./recovery-engine.mjs";
import { reclaimWorktree } from "./worktree.mjs";
import { activityLimit } from "./team-activity.mjs";
import { applyMemberSettings, memberSettings } from "./member-settings.mjs";
import { channelInfo, getCli, getDefaultCliValue, getTuiCommand, usesAdapterHost, isMemberEffort, isMemberMode, normalizeCliName } from "../scripts/cli-catalog.mjs";
import { APPROVAL_MODES, DEFAULT_POLICY, approvalPolicyErrors, effectiveOrchConfig, loadOrchConfig, normalizeApprovalPolicy } from "./orch-config.mjs";
import { approvalUpdate, offlineApprovalConfig, onlineApprovalConfig, persistApprovalConfig } from "./approval-config-http.mjs";
import { buildNextStartAgent, normalizeRosterPendingAgents, pendingAgentOf, stageNextStartAgentOnTeam, applyPendingAgent, nextStartAgentProjection } from "./member-agent-pending.mjs";
import { resolveApproverModel, writeApproverModelFile } from "./approver.mjs";

export { APPROVAL_MODES, normalizeApprovalPolicy };
export { normalizePathForMatch, wslPathKey } from "./project-paths.mjs";

const SCRIPT_PATH = fileURLToPath(import.meta.url);
const SCRIPT_DIR = path.dirname(SCRIPT_PATH);
const HUB_VERSION = "2.3.0";

export function resolveTeamSpawnScriptPath({ wsl = false, env = process.env } = {}) {
  return wsl
    ? env.ORCH_WSL_TEAM_SCRIPT || ".agents/skills/pebrel-multi-agent/v2/team.mjs"
    : env.ORCH_TEAM_SPAWN_SCRIPT || path.join(SCRIPT_DIR, "team.mjs");
}

export function hasWslDaemonSpawnEndpoint(daemonUrl) {
  return Boolean(daemonUrl);
}

const COOKIE_NAME = "pebrel_hub_session";
const SESSION_TTL_MS = 7 * 24 * 60 * 60_000;
const PAIR_TTL_MS = 120_000;
const PAIR_MAX_CODES = 5;
const PROXY_TIMEOUT_MS = 3000;
const APPROVAL_WRITE_TIMEOUT_MS = 40_000;
// Session maintenance (large-context /compact or /new) can outlive the 3s proxy budget;
// align with the Rust HubClient WRITE_TIMEOUT (90s).
export const PROXY_SESSION_MAINTENANCE_TIMEOUT_MS = 90_000;
// Graceful script stop/restart eats the 3s grace on Windows; script writes get a wider budget.
const PROXY_SCRIPT_WRITE_TIMEOUT_MS = Math.min(60000, Math.max(3000, Number(process.env.ORCH_PROXY_SCRIPT_WRITE_TIMEOUT_MS) || 15000));

export function proxyTimeoutMs(method, rest) {
  if (method === "POST" && /^members\/[^/]+\/reset-session$/.test(rest)) return PROXY_SESSION_MAINTENANCE_TIMEOUT_MS;
  if (/^scripts(\/.*)?$/.test(rest) && !["GET", "HEAD"].includes(method)) return PROXY_SCRIPT_WRITE_TIMEOUT_MS;
  return PROXY_TIMEOUT_MS;
}
const SUMMARY_TTL_MS = 3000;
const HEARTBEAT_STALE_MS = 30_000;

const LOCAL_ADDRS = new Set(["127.0.0.1", "::1", "::ffff:127.0.0.1"]);
export function defaultRegistryPath() {
  return path.join(os.homedir(), ".pebrel-orch", "registry.json");
}

export function nowIso() {
  return new Date().toISOString();
}

function clampPollMs(value, fallback) {
  const n = Number(value);
  return Number.isFinite(n) && n > 0 ? n : fallback;
}

const loggedHubErrors = new WeakSet();
const SENSITIVE_LOG_KEY = /[\w-]*(?:token|secret|password|passwd|credential|api[_-]?key|authorization|cookie)[\w-]*/i;

export function formatHubErrorReason(error) {
  const code = error?.code != null && error.code !== "" ? String(error.code) : "";
  const message = error?.message != null ? String(error.message) : (typeof error === "string" ? error : "");
  if (code && message && message !== code) return `${code}: ${message}`;
  return code || message || "unknown_error";
}

function redactHubLogText(value, maxChars = 400) {
  const text = String(value ?? "").replace(/\s+/g, " ").trim()
    .replace(/("?[\w-]*(?:token|secret|password|passwd|credential|api[_-]?key|authorization|cookie)[\w-]*"?)\s*[:=]\s*("[^"]*"|'[^']*'|(?:bearer\s+)?[^\s,;}\]]+)/gi, "$1=[REDACTED]")
    .replace(/\bbearer\s+[^\s,;"']+/gi, "Bearer [REDACTED]");
  return text.slice(0, Math.max(0, maxChars));
}

// Single-line, redacted stderr diagnostics. Never serialize headers, env,
// daemon.json or raw upstream bodies; only code/message and safe field errors.
export function logHubError(event, projectId, error, extra = undefined) {
  if (error && (typeof error === "object" || typeof error === "function")) {
    if (loggedHubErrors.has(error)) return false;
    loggedHubErrors.add(error);
  }
  const messageCode = typeof error?.message === "string" && /^[a-z0-9_:-]{2,80}$/i.test(error.message.trim())
    ? error.message.trim() : null;
  const rawCode = error?.code ?? messageCode ?? (error?.status ? `http_${error.status}` : "hub_error");
  const record = {
    ts: nowIso(),
    event: redactHubLogText(event, 64),
    project_id: projectId == null ? "" : String(projectId).slice(0, 120),
    code: redactHubLogText(rawCode, 80),
    message: redactHubLogText(error?.message || (typeof error === "string" ? error : "unknown_error"), 400),
  };
  const rawErrors = error?.errors ?? error?.upstream?.errors;
  if (Array.isArray(rawErrors) && rawErrors.length) {
    const summary = rawErrors.map((item) => {
      if (typeof item === "string") return item;
      if (item && typeof item === "object") {
        return [item.path, item.code, item.message ?? item.error]
          .filter((part) => part != null && part !== "").map(String).join(": ");
      }
      return String(item);
    }).join("; ");
    record.errors = redactHubLogText(summary, 500);
  }
  if (extra && typeof extra === "object") {
    for (const [key, value] of Object.entries(extra)) {
      if (SENSITIVE_LOG_KEY.test(key) || value == null || typeof value === "object") continue;
      record[key] = typeof value === "number" || typeof value === "boolean" ? value : redactHubLogText(value, 120);
    }
  }
  process.stderr.write(`${JSON.stringify(record)}\n`);
  return true;
}

function sendJson(res, status, obj, headers = {}) {
  const body = JSON.stringify(obj);
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": Buffer.byteLength(body),
    "Cache-Control": "no-store",
    ...headers,
  });
  res.end(body);
}

function readRawBody(req, maxBytes = 4 * 1024 * 1024) {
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
    req.on("end", () => resolve(Buffer.concat(chunks)));
    req.on("error", reject);
  });
}

async function readJsonBody(req, maxBytes) {
  const raw = await readRawBody(req, maxBytes);
  const text = raw.toString("utf8").trim();
  if (!text) return {};
  return JSON.parse(text);
}

function writeJsonAtomic(filePath, obj, mode = 0o600) {
  const dir = path.dirname(filePath);
  fs.mkdirSync(dir, { recursive: true });
  const tmp = path.join(dir, `.${path.basename(filePath)}.tmp-${process.pid}-${crypto.randomBytes(4).toString("hex")}`);
  fs.writeFileSync(tmp, `${JSON.stringify(obj, null, 2)}\n`, { mode });
  fs.renameSync(tmp, filePath);
}

function readJsonSafe(filePath, fallback = null) {
  try {
    return JSON.parse(fs.readFileSync(filePath, "utf8").replace(/^\uFEFF/, ""));
  } catch {
    return fallback;
  }
}

function readDaemonMeta(busDir) {
  return readJsonSafe(path.join(path.resolve(busDir), "v2", "daemon.json"), null);
}

function slugify(raw) {
  const s = String(raw || "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
  return s || "project";
}

// ---------------- path normalization & multi-root matching (v28) ----------------
// Pure helpers so unit tests can pin the Windows/WSL rules without a Hub.

function signatureContains(parent, child) {
  if (!parent || !child) return false;
  // Windows and WSL/POSIX namespaces never cross (§3.5).
  if (parent.kind === "win" || child.kind === "win") {
    if (parent.kind !== child.kind) return false;
  } else if (parent.wslDistro && child.wslDistro && parent.wslDistro !== child.wslDistro) {
    // Two explicit WSL distros must match exactly (already lowercased).
    return false;
  }
  const p = parent.canonical;
  const c = child.canonical;
  if (!p) return false;
  if (p === "/") return c.startsWith("/");
  if (p.endsWith("/")) return c === p.slice(0, -1) || c.startsWith(p);
  return c === p || c.startsWith(`${p}/`);
}

// Strips a worktree sibling segment (`<repo>-worktrees/<w>` or `<repo>-wt/<w>`)
// back to the main checkout prefix. Works for both win and WSL paths.
export function stripWorktreeSuffix(raw) {
  const m = /^(.*)-worktrees[\\/][^\\/]+/i.exec(String(raw ?? ""));
  if (m?.[1]) return m[1];
  const m2 = /^(.*)-wt[\\/][^\\/]+/i.exec(String(raw ?? ""));
  return m2?.[1] || null;
}

// matchRoots with one level of worktree sibling reverse lookup.
export function matchRootsWithWorktrees(cwd, roots) {
  const direct = matchRoots(cwd, roots);
  if (direct) return direct;
  const parent = stripWorktreeSuffix(cwd);
  return parent ? matchRoots(parent, roots) : null;
}

// Returns the most specific matching root (original string) or null.
export function matchRoots(cwd, roots) {
  const child = pathSignature(cwd);
  if (!child) return null;
  let best = null;
  let bestLen = -1;
  for (const raw of Array.isArray(roots) ? roots : []) {
    if (typeof raw !== "string" || !raw.trim()) continue;
    const parent = pathSignature(raw);
    if (!parent || !signatureContains(parent, child)) continue;
    if (parent.canonical.length > bestLen) {
      best = raw;
      bestLen = parent.canonical.length;
    }
  }
  return best;
}

export function projectRoots(project) {
  const roots = Array.isArray(project?.roots)
    ? project.roots.filter((r) => typeof r === "string" && r.trim()).map((r) => r.trim())
    : [];
  if (roots.length) return roots;
  return typeof project?.root === "string" && project.root ? [project.root] : [];
}

// The first source-repo root: daemon cwd / team.mjs --root target.
export function projectWorkRoot(project) {
  const roots = projectRoots(project);
  return roots[0] || "";
}

function isLocalFsPath(raw) {
  const s = String(raw ?? "").trim();
  if (!s || parseWslUncPath(s)) return false;
  if (!path.isAbsolute(s)) return false;
  if (process.platform === "win32" && /^[\\/](?!\\)/.test(s)) return false;
  return true;
}

function resolveInputPath(raw) {
  if (typeof raw !== "string") return null;
  const s = raw.trim();
  if (!s) return null;
  if (parseWslUncPath(s)) return s;
  if (/^[\\/]/.test(s)) return s; // POSIX guest or drive-relative form
  if (!path.isAbsolute(s)) return null;
  return path.resolve(s);
}

// ---------------- team.json validation (§2.3) ----------------

const MEMBER_ID_RE = /^[a-zA-Z0-9_-]{1,32}$/;
const APPROVES = new Set([null, "off", "mailbox", "worktree"]);
const BRANCH_STRATEGIES = new Set(["per-job", "per-member"]);
const DIRTY_MAIN_ACTIONS = new Set(["block", "warn"]);
const NODE_DEPS_STRATEGIES = new Set(["auto", "pnpm-offline", "junction", "install", "none"]);
const CONFLICT_POLICIES = new Set(["rework-dev", "escalate-pm"]);

function approvalModeOf(team) {
  const mode = String(team?.approval_mode ?? "").trim().toLowerCase();
  return APPROVAL_MODES.has(mode) ? mode : DEFAULT_POLICY.approval_mode;
}

// Launch flags shared by the local and WSL daemon spawn paths (P16-5 §2.1).
export function approvalLaunchArgs(team, busDir) {
  if (busDir) {
    const { mode, approval: policy } = effectiveOrchConfig(loadOrchConfig(busDir));
    return { mode, policy, args: [] };
  }
  const mode = approvalModeOf(team);
  const policy = normalizeApprovalPolicy(team?.approval_policy);
  const args = ["--approval-mode", mode];
  if (policy.escalation_timeout_sec !== undefined) {
    args.push("--escalation-timeout-sec", String(policy.escalation_timeout_sec));
  }
  if (policy.unattended_mode === true) args.push("--unattended");
  return { mode, policy, args };
}

// Subset comparison: only keys the operator actually wrote in team.json count as
// a user-visible change; daemon defaults never trigger a PUT on every team save.
function approvalConfigChanged(desiredMode, desiredPolicy, current) {
  if (desiredMode && String(current?.mode || "") !== desiredMode) return true;
  for (const [key, value] of Object.entries(desiredPolicy || {})) {
    const left = JSON.stringify(value);
    const right = JSON.stringify(current?.policy?.[key]);
    if (left !== right) return true;
  }
  return false;
}

function isPlainObject(v) {
  return v !== null && typeof v === "object" && !Array.isArray(v);
}

function isNullableInt(v) {
  return v === null || v === undefined || (Number.isInteger(v) && v >= 0);
}

// P22-3: worktree_policy is optional; only present keys are type/enum checked so
// older team.json files keep validating unchanged.
function worktreePolicyErrors(policy) {
  const errors = [];
  const at = "worktree_policy";
  if (!isPlainObject(policy)) return [{ path: at, message: "must be a JSON object when present" }];
  for (const key of ["enabled", "shared_cargo_target", "auto_merge"]) {
    if (policy[key] !== undefined && typeof policy[key] !== "boolean") {
      errors.push({ path: `${at}.${key}`, message: "must be a boolean when present" });
    }
  }
  for (const key of ["container_suffix", "branch_prefix", "base_branch"]) {
    if (policy[key] !== undefined && (typeof policy[key] !== "string" || !policy[key].trim())) {
      errors.push({ path: `${at}.${key}`, message: "must be a non-empty string when present" });
    }
  }
  if (policy.branch_strategy !== undefined && !BRANCH_STRATEGIES.has(policy.branch_strategy)) {
    errors.push({ path: `${at}.branch_strategy`, message: "must be one of per-job,per-member" });
  }
  if (policy.dirty_main_action !== undefined && !DIRTY_MAIN_ACTIONS.has(policy.dirty_main_action)) {
    errors.push({ path: `${at}.dirty_main_action`, message: "must be one of block,warn" });
  }
  if (policy.node_deps_strategy !== undefined && !NODE_DEPS_STRATEGIES.has(policy.node_deps_strategy)) {
    errors.push({ path: `${at}.node_deps_strategy`, message: "must be one of auto,pnpm-offline,junction,install,none" });
  }
  if (policy.conflict_policy !== undefined && !CONFLICT_POLICIES.has(policy.conflict_policy)) {
    errors.push({ path: `${at}.conflict_policy`, message: "must be one of rework-dev,escalate-pm" });
  }
  if (
    policy.cargo_target_dir !== undefined &&
    policy.cargo_target_dir !== null &&
    (typeof policy.cargo_target_dir !== "string" || !policy.cargo_target_dir.trim())
  ) {
    errors.push({ path: `${at}.cargo_target_dir`, message: "must be null or a non-empty string when present" });
  }
  if (policy.verify_commands !== undefined) {
    if (!isPlainObject(policy.verify_commands)) {
      errors.push({ path: `${at}.verify_commands`, message: "must be an object when present" });
    } else {
      for (const [k, v] of Object.entries(policy.verify_commands)) {
        if (v !== null && (typeof v !== "string" || !v.trim())) {
          errors.push({ path: `${at}.verify_commands.${k}`, message: "must be null or a non-empty string" });
        }
      }
    }
  }
  if (policy.verify_timeout_sec !== undefined && (!Number.isInteger(policy.verify_timeout_sec) || policy.verify_timeout_sec <= 0)) {
    errors.push({ path: `${at}.verify_timeout_sec`, message: "must be a positive integer when present" });
  }
  if (policy.extra_write_roots !== undefined) {
    if (!Array.isArray(policy.extra_write_roots) || policy.extra_write_roots.some((r) => typeof r !== "string" || !r.trim())) {
      errors.push({ path: `${at}.extra_write_roots`, message: "must be an array of non-empty strings when present" });
    }
  }
  return errors;
}

export function validateTeam(team) {
  const errors = [];
  if (!isPlainObject(team)) {
    errors.push({ path: "$", message: "team must be a JSON object" });
    return errors;
  }
  if (team.team_name !== undefined && (typeof team.team_name !== "string" || !team.team_name.trim())) {
    errors.push({ path: "team_name", message: "must be a non-empty string when present" });
  }
  if (team.roots !== undefined) {
    if (!Array.isArray(team.roots) || team.roots.length < 1 || team.roots.length > 16) {
      errors.push({ path: "roots", message: "must be an array of 1..16 non-empty strings" });
    } else if (team.roots.some((r) => typeof r !== "string" || !r.trim())) {
      errors.push({ path: "roots", message: "each root must be a non-empty string" });
    }
  }
  if (team.approval_mode !== undefined) {
    const mode = typeof team.approval_mode === "string" ? team.approval_mode.trim().toLowerCase() : "";
    if (!APPROVAL_MODES.has(mode)) {
      errors.push({ path: "approval_mode", message: "must be one of auto-safe,auto-all,smart,manual" });
    }
  }
  if (team.approval_policy !== undefined) {
    errors.push(...approvalPolicyErrors(team.approval_policy));
  }
  if (team.worktree_policy !== undefined) {
    errors.push(...worktreePolicyErrors(team.worktree_policy));
  }
  if (team.recovery_policy !== undefined) {
    const checked = validateRecoveryPolicy(team.recovery_policy);
    if (!checked.ok) errors.push({ path: "recovery_policy", message: checked.error });
  }
  if (!Array.isArray(team.members) || team.members.length === 0) {
    errors.push({ path: "members", message: "must be a non-empty array" });
    return errors;
  }
  const seen = new Set();
  team.members.forEach((m, i) => {
    const at = `members[${i}]`;
    if (!isPlainObject(m)) {
      errors.push({ path: at, message: "must be an object" });
      return;
    }
    if (typeof m.id !== "string" || !MEMBER_ID_RE.test(m.id)) {
      errors.push({ path: `${at}.id`, message: "required, /^[a-zA-Z0-9_-]{1,32}$/" });
    } else if (seen.has(m.id)) {
      errors.push({ path: `${at}.id`, message: `duplicate member id: ${m.id}` });
    } else {
      seen.add(m.id);
    }
    for (const key of ["role", "cli"]) {
      if (typeof m[key] !== "string" || !m[key].trim()) {
        errors.push({ path: `${at}.${key}`, message: "must be a non-empty string" });
      }
    }
    if (m.model !== undefined && (typeof m.model !== "string" || !m.model.trim())) {
      errors.push({ path: `${at}.model`, message: "must be a non-empty string when present" });
    }
    if (!isMemberMode(m.cli, m.mode)) {
      errors.push({ path: `${at}.mode`, message: "must be a permission mode supported by the member CLI" });
    }
    if (!isMemberEffort(m.cli, m.effort)) {
      errors.push({ path: `${at}.effort`, message: "must be an effort level supported by the member CLI" });
    }
    for (const key of ["pane_id", "window_id"]) {
      if (!isNullableInt(m[key])) {
        errors.push({ path: `${at}.${key}`, message: "must be null or an integer >= 0" });
      }
    }
    if (m.channel !== undefined && !channelInfo(m.cli).supported_channels.includes(m.channel)) {
      errors.push({ path: `${at}.channel`, message: 'unsupported_channel' });
    }
    for (const key of ["is_coordinator", "is_approver"]) {
      if (m[key] !== undefined && typeof m[key] !== "boolean") {
        errors.push({ path: `${at}.${key}`, message: "must be a boolean when present" });
      }
    }
    if (m.approve !== undefined && !APPROVES.has(m.approve)) {
      errors.push({ path: `${at}.approve`, message: "must be one of null,off,mailbox,worktree" });
    }
    if (m.isolation !== undefined && typeof m.isolation !== "string") {
      errors.push({ path: `${at}.isolation`, message: "must be a string when present" });
    }
    if (m.repo_root !== undefined && (typeof m.repo_root !== "string" || !m.repo_root.trim())) {
      errors.push({ path: `${at}.repo_root`, message: "must be a non-empty string when present" });
    }
    if (m.cache_ttl_ms != null && (!Number.isSafeInteger(m.cache_ttl_ms) || m.cache_ttl_ms < 0 || m.cache_ttl_ms > 2147483647)) {
      errors.push({ path: `${at}.cache_ttl_ms`, message: "must be an integer in 0..2147483647 or null" });
    }
    if (m.keepalive_enabled != null && typeof m.keepalive_enabled !== "boolean") {
      errors.push({ path: `${at}.keepalive_enabled`, message: "must be a boolean or null" });
    }
  });
  return errors;
}

function defaultTeam({ root, name, group, roots = null }) {
  const team = {
    team_name: name,
    project: root,
    group,
    members: [
      {
        id: "lead",
        role: "CEO",
        cli: getDefaultCliValue("member_cli"),
        model: "default",
        mode: "auto",
        effort: "high",
        pane_id: null,
        window_id: null,
        worktree: null,
        branch: null,
        persona: "协调员：负责任务拆解与协调",
        is_coordinator: true,
        is_approver: false,
        isolation: "none",
        approve: "mailbox",
      },
    ],
    updated_at: nowIso(),
  };
  if (Array.isArray(roots) && roots.length) team.roots = [...roots];
  return team;
}

function readTeamFile(busDir) {
  const teamPath = path.join(path.resolve(busDir), "team.json");
  const team = readJsonSafe(teamPath, null);
  const errors = team ? validateTeam(team) : [{ path: "$", message: "team.json not found or unreadable" }];
  return { team, path: teamPath, valid: errors.length === 0, errors };
}

// ---------------- child process helpers ----------------

function getPebrelCli() {
  const explicit = process.env.PEBREL_CLI || process.env.NEBULA_CLI;
  if (explicit) return explicit;
  // Prefer the absolute GUI-subsystem `pebrel.exe`. PATH may put a
  // console-subsystem shim first (`pebrel.com`, `pebrel.cmd`); spawned from a
  // console-less daemon those allocate a fresh conhost/Windows Terminal window
  // (the periodic black flash) and can even stall on the hand-off.
  if (process.platform === "win32") {
    for (const dir of String(process.env.PATH || "").split(path.delimiter)) {
      if (!dir) continue;
      const candidate = path.join(dir, "pebrel.exe");
      try {
        if (fs.statSync(candidate).isFile()) return candidate;
      } catch {}
    }
  }
  return "pebrel";
}

// ---- Pebrel activity probing (Fix 1 group resolution / Fix 3 coordinator pane) ----

function snapshotActiveTab(window) {
  const tabs = Array.isArray(window?.tabs) ? window.tabs : [];
  if (tabs.length === 0) return null;
  return tabs.find((t) => t?.active === true) || tabs.find((t) => String(t?.tab_id) === String(window?.active_tab)) || null;
}

function snapshotGroupName(snap) {
  const windows = snap?.result?.windows;
  if (!Array.isArray(windows)) return null;
  for (const w of windows) {
    const tab = snapshotActiveTab(w);
    if (!tab || tab.group_id == null) continue;
    const groups = Array.isArray(w?.tab_groups) ? w.tab_groups : [];
    const g = groups.find((x) => String(x?.id) === String(tab.group_id));
    const name = String(g?.name ?? "").trim();
    if (name) return name;
  }
  return null;
}

function resolveProjectGroup({ providedGroup, root, name, runCli = runPebrelJson }) {
  const explicit = String(providedGroup ?? "").trim();
  if (explicit) return explicit;
  try {
    const snap = runCli(["ctl", "snapshot"], 4000);
    const probed = snapshotGroupName(snap);
    if (probed) return probed;
  } catch {}
  return String(name ?? "").trim() || path.basename(String(root || "")) || "project";
}

function detectActiveAgentPane({ runCli, paneId = null, windowId = null }) {
  let snapshot;
  try { snapshot = runCli(["ctl", "snapshot"], 4000); } catch {}
  return snapshotPaneInfo(snapshot, { paneId, windowId });
}

export function coordinatorCwdMatches(pane, project, team, existingMembers = []) {
  if (pane.ssh_destination || typeof pane.cwd !== "string" || !/^(?:[a-z]:[\\/]|\/|\\\\)/i.test(pane.cwd)) return false;
  let cwd = pane.cwd;
  if (pane.wsl_distro && cwd.startsWith("/") && !parseWslUncPath(cwd)) {
    try { cwd = linuxToWslUnc(cwd, pane.wsl_distro); } catch { return false; }
  }
  const roots = [...projectRoots(project), ...[...(team.members || []), ...existingMembers].map((member) => member?.worktree)];
  return Boolean(matchRoots(cwd, roots));
}

function parseTerminalConversation(rawText) {
  const allLines = String(rawText ?? "")
    // Strip OSC, other control strings, CSI and simple ESC sequences.
    .replace(/(?:\x1b\]|\x9d)[^\x07\x1b\x9c]*(?:\x07|\x1b\\|\x9c|$)/g, "")
    .replace(/(?:\x1b[P^_X]|[\x90\x98\x9e\x9f])[^\x1b\x9c]*(?:\x1b\\|\x9c|$)/g, "")
    .replace(/(?:\x1b\[|\x9b)[0-?]*[ -/]*[@-~]|\x1b[ -/]*[@-Z\\-_]/g, "")
    .replace(/\r\n?/g, "\n")
    .replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/g, "").split("\n");

  let end = allLines.length;
  while (end > 0) {
    const l = allLines[end - 1].trim();
    if (
      !l ||
      /^[─━═\-]{12,}$/.test(l) ||
      /^自动模式|^默认模式|^接受编辑|^YOLO|^按\s*\?\s*查看快捷键/.test(l) ||
      /MCP 服务器.*skill|credits.*used\s+\d+%|bal\s+\d+\s+credits/i.test(l) ||
      /^>\s*(输入消息或|Type a message|$)/.test(l)
    ) {
      end--;
    } else {
      break;
    }
  }
  const lines = allLines.slice(0, end);

  let prompt = null;
  const tailStart = Math.max(0, lines.length - 18);
  const tailLines = lines.slice(tailStart);
  const choiceItems = [];
  let firstChoiceIdx = -1;
  for (let i = 0; i < tailLines.length; i++) {
    const m = tailLines[i].match(/^\s*(?:[❯›▶*>]\s*)?(\d)[\.\)\]:：]\s+(.+)$/);
    if (m && Number(m[1]) >= 1 && Number(m[1]) <= 9) {
      if (firstChoiceIdx === -1) firstChoiceIdx = i;
      choiceItems.push({
        key: m[1],
        label: m[2].trim().slice(0, 120),
        selected: /^\s*[❯›▶*>]/.test(tailLines[i]),
      });
    }
  }
  const hasPermissionHint = tailLines.some((l) =>
    /(允许|拒绝|确认|批准|跳过|总是允许|allow|deny|approve|reject|confirm|select|choose|请选择|是否继续)/i.test(l)
  );
  if (choiceItems.length >= 2 && (hasPermissionHint || choiceItems.some((c) => c.selected))) {
    const qLines = tailLines.slice(Math.max(0, firstChoiceIdx - 4), firstChoiceIdx).map((s) => s.trim()).filter(Boolean);
    prompt = {
      kind: "choice",
      question: qLines.join("\n") || "Agent 正在等待你的选择",
      options: choiceItems.slice(0, 6),
    };
  } else {
    const lastNonEmpty = [...tailLines].reverse().find((l) => l.trim());
    if (lastNonEmpty && /(\[y\/n\]|\(y\/n\)|\[Y\/n\]|\[y\/N\]|是否继续.*[\?？]|proceed\?)/i.test(lastNonEmpty)) {
      prompt = {
        kind: "confirm",
        question: lastNonEmpty.trim(),
        options: [
          { key: "y", label: "允许 / 是 (y)" },
          { key: "n", label: "拒绝 / 否 (n)" },
        ],
      };
    }
  }

  const blocks = [];
  let cur = null;
  const pushCur = () => {
    if (!cur) return;
    const text = cur.lines.join("\n").trim();
    if (text) blocks.push({ role: cur.role, title: cur.title || "", text });
    cur = null;
  };

  for (const line of lines) {
    const trimmed = line.trim();
    if (/^[─━═]{16,}$/.test(trimmed)) continue;

    if (/^(?:❯|›|>)\s+\S/.test(trimmed) && !/^>\s*(输入消息|Type a message)/.test(trimmed)) {
      pushCur();
      cur = { role: "user", lines: [trimmed.replace(/^(?:❯|›|>)\s+/, "")] };
      continue;
    }
    if (/^(?:Thinking|思考中)\b/i.test(trimmed)) {
      pushCur();
      cur = { role: "thinking", title: "思考过程", lines: [] };
      continue;
    }
    if (cur?.role === "thinking" && /^\s*│/.test(line)) {
      cur.lines.push(line.replace(/^\s*│\s?/, ""));
      continue;
    }
    const toolMatch = trimmed.match(/^[▪●•◆]\s+(Read|Write|Edit|Bash|Grep|Glob|LS|Search|mcp_call|Run|Shell)\b(.*)$/);
    if (toolMatch) {
      pushCur();
      cur = { role: "tool", title: `${toolMatch[1]}${toolMatch[2].slice(0, 80)}`, lines: [trimmed.slice(1).trim()] };
      continue;
    }
    if (cur?.role === "tool" && /^\s*[└├│]/.test(line)) {
      cur.lines.push(trimmed);
      continue;
    }
    if (/^[▪●•◆]\s+/.test(trimmed)) {
      pushCur();
      cur = { role: "assistant", lines: [trimmed.replace(/^[▪●•◆]\s+/, "")] };
      continue;
    }
    if (!cur) {
      if (!trimmed) continue;
      cur = { role: "assistant", lines: [line] };
    } else if (cur.role === "thinking" || cur.role === "tool") {
      pushCur();
      if (trimmed) cur = { role: "assistant", lines: [line] };
    } else {
      cur.lines.push(line);
    }
  }
  pushCur();

  return { blocks: blocks.slice(-40), prompt };
}

function runPebrelJson(args, timeoutMs = 12_000) {
  const r = spawnSync(getPebrelCli(), args, { encoding: "utf8", windowsHide: true, timeout: timeoutMs });
  if (r.error || r.status !== 0) {
    return { ok: false, error: r.error?.message || (r.stderr || r.stdout || `exit ${r.status}`).trim().slice(0, 200) };
  }
  try {
    return JSON.parse(r.stdout);
  } catch (e) {
    return { ok: false, error: `parse:${e.message}` };
  }
}

const execFileAsync = promisify(execFile);

async function runTerminalCli(args, timeout) {
  try {
    const { stdout } = await execFileAsync(getPebrelCli(), args, { timeout, windowsHide: true, maxBuffer: 8 * 1024 * 1024 });
    return JSON.parse(stdout);
  } catch (err) {
    return { ok: false, error: String(err.stderr?.trim() || err.code || "terminal_cli_failed").slice(0, 200) };
  }
}

function killTree(pid, force) {
  if (!Number.isInteger(pid) || pid <= 0) return;
  if (process.platform === "win32") {
    const args = ["/PID", String(pid), "/T"];
    if (force) args.push("/F");
    try {
      spawnSync("taskkill", args, { windowsHide: true, stdio: "ignore" });
    } catch {}
    return;
  }
  try {
    process.kill(pid, force ? "SIGKILL" : "SIGTERM");
  } catch {}
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

function lanIPv4() {
  const candidates = [];
  for (const iface of Object.values(os.networkInterfaces())) {
    for (const a of iface || []) {
      if (a && a.family === "IPv4" && !a.internal) candidates.push(a.address);
    }
  }
  const pref = candidates.find((ip) => /^192\.168\.|^10\.|^172\.(1[6-9]|2\d|3[01])\./.test(ip));
  return pref || candidates[0] || "127.0.0.1";
}

function isLocalRequest(req, url) {
  if (!LOCAL_ADDRS.has(String(req.socket?.remoteAddress || ""))) return false;
  if (!["localhost", "127.0.0.1", "[::1]", "[::ffff:7f00:1]"].includes(url.hostname)) return false;
  // A reverse proxy or cloudflared can reach the Hub through a loopback socket.
  const proxyHeaders = ["forwarded", "x-forwarded-for", "x-forwarded-host", "x-forwarded-proto", "x-real-ip", "cf-connecting-ip", "cf-visitor", "cf-ray"];
  return !proxyHeaders.some((header) => Object.hasOwn(req.headers, header));
}

function normalizePairBaseUrl(value) {
  if (typeof value !== "string") return null;
  const text = value.trim();
  if (!/^https?:\/\/[^/]/i.test(text) || /[\s\\?#]/.test(text)) return null;
  try {
    const url = new URL(text);
    if (url.username || url.password) return null;
    const base = url.href.replace(/\/+$/, "");
    // Leave space for the pairing code within the QR encoder's byte limit.
    return Buffer.byteLength(base) <= 2300 ? base : null;
  } catch {
    return null;
  }
}

function parseCookies(req) {
  const out = {};
  for (const part of String(req.headers.cookie || "").split(";")) {
    const eq = part.indexOf("=");
    if (eq < 0) continue;
    out[part.slice(0, eq).trim()] = part.slice(eq + 1).trim();
  }
  return out;
}

function jobsCounts(jobs) {
  const out = { total: jobs.length, queued: 0, assigned: 0, running: 0, done: 0, failed: 0, review: 0, todo: 0 };
  for (const j of jobs) {
    if (Object.hasOwn(out, j.state) && j.state !== "total" && j.state !== "todo") out[j.state] += 1;
    if (j.state === "queued" && (j.run_id === "backlog-roadmap" || j.role === "backlog")) out.todo += 1;
  }
  return out;
}

function maxIso(values) {
  let best = null;
  for (const v of values) {
    if (!v) continue;
    if (!best || String(v) > best) best = String(v);
  }
  return best;
}

// ---------------- Hub ----------------

export async function startHub({
  host = "127.0.0.1",
  port = 4318,
  registryPath,
  quiet = false,
  notifyFetch = globalThis.fetch,
  pebrelRunner = null,
  unified = true,
  wslHosts: injectedWslHosts = null,
  projectOptions = {},
} = {}) {
  const registryFile = path.resolve(registryPath || defaultRegistryPath());
  const registryDir = path.dirname(registryFile);
  const claimsDir = path.join(registryDir, "pane-owners");
  const mounts = new ProjectMounts({ claimsDir });
  const wslHosts = injectedWslHosts ?? new WslHosts({ registryFile, claimsDir, script: path.join(SCRIPT_DIR, "wsl-host.mjs") });
  fs.mkdirSync(registryDir, { recursive: true });
  const notify = notifyFetch || globalThis.fetch;
  const runCli = typeof pebrelRunner === "function" ? pebrelRunner : runPebrelJson;
  const runPaneCli = typeof pebrelRunner === "function" ? pebrelRunner : runTerminalCli;

  const tokenPath = path.join(registryDir, "hub-token");
  if (!fs.existsSync(tokenPath)) {
    fs.writeFileSync(tokenPath, crypto.randomBytes(24).toString("hex"), { mode: 0o600 });
  }
  const hubToken = fs.readFileSync(tokenPath, "utf8").trim();

  const hubJsonPath = path.join(registryDir, "hub.json");
  const daemonScript = path.join(SCRIPT_DIR, "orch-daemon.mjs");

  let registry = readJsonSafe(registryFile, null);
  if (!isPlainObject(registry) || !Array.isArray(registry.projects)) {
    registry = { version: 1, projects: [], daemons: [] };
  }
  registry.version = registry.version || 1;
  registry.projects = registry.projects || [];
  registry.daemons = registry.daemons || [];
  registry.ignored_roots = Array.isArray(registry.ignored_roots) ? registry.ignored_roots : [];
  for (const d of registry.daemons) d.status = "offline"; // stale until a heartbeat arrives
  sanitizeProjects();
  saveRegistry();

  function saveRegistry() {
    writeJsonAtomic(registryFile, durableRegistry(registry), 0o600);
  }

  function pairingAddresses() {
    return {
      public_url: normalizePairBaseUrl(registry.public_url),
      lan_url: `http://${lanIPv4()}:${hubMeta?.port || port}`,
    };
  }

  // Repair legacy display names/groups that collided across projects.
  function sanitizeProjects() {
    for (const p of registry.projects) {
      if (!p || typeof p.root !== "string") continue;
      const roots = Array.isArray(p.roots)
        ? p.roots.filter((r) => typeof r === "string" && r.trim()).map((r) => r.trim())
        : [];
      p.roots = roots.length ? roots.slice(0, 16) : [p.root];
      const base = path.basename(p.root) || "project";
      if (p.group === "pebrel_group") p.group = base;
      if (p.name === "完整研发团队") p.name = base;
      if (!p.name) p.name = base;
    }
  }

  const log = (...a) => {
    if (!quiet) console.log(...a);
  };

  // ---- in-memory auth state ----
  const sessions = new Map(); // sessionToken -> expiresAtMs
  const pairCodes = new Map(); // code -> expiresAtMs
  const exchangeFailures = new Map(); // ip -> [ts]

  function pruneSessions() {
    const now = Date.now();
    for (const [t, exp] of sessions) if (exp <= now) sessions.delete(t);
  }

  function isAuthed(req) {
    const auth = String(req.headers.authorization || "");
    if (auth === `Bearer ${hubToken}`) return true;
    const sid = parseCookies(req)[COOKIE_NAME];
    if (!sid) return false;
    const exp = sessions.get(sid);
    if (!exp || exp <= Date.now()) {
      sessions.delete(sid);
      return false;
    }
    return true;
  }

  function issueSession(req, res) {
    pruneSessions();
    const sid = crypto.randomBytes(32).toString("hex");
    const expiresAt = Date.now() + SESSION_TTL_MS;
    sessions.set(sid, expiresAt);
    const cookie = `${COOKIE_NAME}=${sid}; HttpOnly; SameSite=Lax; Path=/; Max-Age=${Math.floor(SESSION_TTL_MS / 1000)}`;
    return { cookie, expires_at: new Date(expiresAt).toISOString() };
  }

  function rateLimited(ip) {
    const now = Date.now();
    const arr = (exchangeFailures.get(ip) || []).filter((t) => now - t < 60_000);
    exchangeFailures.set(ip, arr);
    return arr.length >= 5;
  }

  function recordFailure(ip) {
    const arr = exchangeFailures.get(ip) || [];
    arr.push(Date.now());
    exchangeFailures.set(ip, arr);
  }

  // ---- SSE clients ----
  const sseClients = new Set();
  function sseWrite(res, event, data) {
    try {
      res.write(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
    } catch {}
  }
  function broadcast(event, data) {
    for (const c of sseClients) sseWrite(c, event, data);
  }

  function publishDaemonEvent(project, event, alsoNamed = false) {
    const data = { project_id: project.id, project_name: project.name, ...event };
    broadcast("daemon", data);
    if (alsoNamed) broadcast(event.kind, data);
  }

  // ---- IM webhook notification engine (§3) ----
  const notifiedApprovals = new Map(); // projectId:approvalId -> ts
  const notifiedRuns = new Set(); // projectId:runId
  const notifiedWatchers = new Map(); // projectId:kind:key -> ts
  const runChecks = new Map(); // projectId:runId -> { retry }
  const APPROVAL_NOTIFY_TTL_MS = 10 * 60_000;
  const WATCHER_NOTIFY_TTL_MS = 5 * 60_000;

  async function dispatchNotification(event, project, content) {
    const data = loadNotifications(registryDir);
    const channels = (data.channels || []).filter(
      (c) => c && c.enabled !== false && Array.isArray(c.events) && c.events.includes(event),
    );
    if (channels.length === 0) return;
    const payload = {
      event,
      title: content.title,
      detail: content.detail,
      project: { id: project?.id || "", name: project?.name || "" },
    };
    await Promise.all(
      channels.map(async (ch) => {
        try {
          const r = await deliverNotification(ch, payload, { notifyFetch: notify });
          if (!r.ok) console.warn(`[orch-hub] notify ${event} -> ${ch.id} (${ch.type}) failed: ${r.error}`);
        } catch (e) {
          console.warn(`[orch-hub] notify ${event} -> ${ch.id} error: ${e?.message || e}`);
        }
      }),
    );
  }

  function fireNotification(event, project, content) {
    dispatchNotification(event, project, content).catch((e) =>
      console.warn(`[orch-hub] notify ${event} dispatch error: ${e?.message || e}`),
    );
  }

  function maybeNotifyApproval(project, approval) {
    if (!approval || !approval.id) return;
    const key = `${project.id}:${approval.id}`;
    const now = Date.now();
    for (const [k, ts] of notifiedApprovals) if (now - ts > APPROVAL_NOTIFY_TTL_MS) notifiedApprovals.delete(k);
    if (notifiedApprovals.has(key)) return;
    notifiedApprovals.set(key, now);
    const cmd = approval.command || approval.target_path || approval.kind || "unknown";
    const risk = approval.risk || "medium";
    const summary = approval.summary_zh ? ` · ${approval.summary_zh}` : "";
    const content = {
      title: `【待审批】${project.name}`,
      detail: `成员 ${approval.member_id || "unknown"} 请求执行：${cmd}（风险 ${risk}）${summary}`,
    };
    fireNotification("approval.pending", project, content);
    return content;
  }

  function maybeNotifyWatcher(project, kind, payload = {}) {
    const key = `${project.id}:${kind}:${payload.script_id || payload.job_id || payload.member_id || "all"}`;
    const now = Date.now();
    for (const [k, ts] of notifiedWatchers) if (now - ts > WATCHER_NOTIFY_TTL_MS) notifiedWatchers.delete(k);
    if (notifiedWatchers.has(key)) return;
    notifiedWatchers.set(key, now);
    const residentCircuit = kind === "recovery.circuit_open" && payload.rule_id === "resident_auto_restart";
    const detail = residentCircuit
      ? `常驻成员 ${payload.member_id} 在 10 分钟内已重试 ${payload.attempts} 次，暂停至 ${payload.retry_at}`
      : kind === "script.circuit_open"
        ? `脚本 ${payload.script_id || "?"} 熔断：${payload.reason || "circuit_open"}（${payload.triggers_last_hour ?? "?"} 次/时）`
        : `Job ${payload.job_id || "?"} / 成员 ${payload.member_id || "?"} 熔断：${payload.tripped_reason || payload.rule_id || "unknown"}`;
    fireNotification(kind, project, {
      title: kind === "script.circuit_open" ? `【脚本熔断】${project.name}` : `【自愈熔断】${project.name}`,
      detail,
    });
  }

  function maybeCheckRunCompleted(project, runId) {
    if (!runId) return;
    const key = `${project.id}:${runId}`;
    if (notifiedRuns.has(key)) return;
    const activeCheck = runChecks.get(key);
    if (activeCheck) {
      activeCheck.retry = true;
      return;
    }
    const check = { retry: false };
    runChecks.set(key, check);
    (async () => {
      try {
        do {
          check.retry = false;
          let snapshot;
          try {
            snapshot = await daemonFetch(project, `/snapshot?run_id=${encodeURIComponent(runId)}`, { timeout: 3000 });
          } catch {
            continue;
          }
          const jobs = Array.isArray(snapshot.jobs) ? snapshot.jobs : [];
          const terminal = new Set(["done", "failed", "cancelled"]);
          if (!jobs.length || !jobs.every((job) => terminal.has(job.state))) continue;
          notifiedRuns.add(key);
          const done = jobs.filter((job) => job.state === "done").length;
          const failed = jobs.filter((job) => job.state === "failed").length;
          const content = {
            title: `【Run 完成】${project.name}`,
            detail: `Run ${runId} 全部任务结束：成功 ${done} / 失败 ${failed} / 共 ${jobs.length}`,
          };
          publishDaemonEvent(project, {
            seq: null,
            kind: "run.completed",
            entity_type: "run",
            entity_id: runId,
            payload: {
              ...content,
              run_id: runId,
              done,
              failed,
              cancelled: jobs.length - done - failed,
              total: jobs.length,
            },
            created_at: nowIso(),
          }, true);
          fireNotification("run.completed", project, content);
          return;
        } while (check.retry);
      } finally {
        runChecks.delete(key);
      }
    })().catch(() => {});
  }

  // ---- upstream daemon subscriptions ----
  const upstreams = new Map(); // projectId -> { abort, retryTimer }
  const lastDaemonStatus = new Map(); // projectId -> "online"|"offline"

  function upstreamAlive(project) {
    const d = registry.daemons.find((x) => x.project_id === project.id);
    if (d?.status !== "online") return false;
    const meta = daemonMetaFor(project);
    return Boolean(meta?.url && meta?.token);
  }

  function ensureUpstream(project) {
    const existing = upstreams.get(project.id);
    if (existing) return;
    const meta = daemonMetaFor(project);
    if (!meta?.url || !meta?.token) return;
    const state = { abort: null, retry: null, stopped: false, unsubscribe: null, since: 0 };
    upstreams.set(project.id, state);
    const mounted = mounts.get(project.id);
    if (mounted) {
      state.unsubscribe = mounted.store.onEvent((event) => handleProjectEvent(project, event));
      return;
    }

    const loop = async () => {
      while (!state.stopped) {
        const currentMeta = daemonMetaFor(project);
        if (!currentMeta?.url || !currentMeta?.token) break;
        const ac = new AbortController();
        state.abort = ac;
        try {
          const r = await fetch(`${currentMeta.url}/events?since=${state.since}`, {
            headers: { Authorization: `Bearer ${currentMeta.token}` },
            signal: ac.signal,
          });
          if (!r.ok || !r.body) throw new Error(`upstream_http_${r.status}`);
          const reader = r.body.getReader();
          const dec = new TextDecoder();
          let buf = "";
          for (;;) {
            const { value, done } = await reader.read();
            if (done) break;
            buf += dec.decode(value, { stream: true });
            let idx;
            while ((idx = buf.indexOf("\n\n")) >= 0) {
              const frame = buf.slice(0, idx);
              buf = buf.slice(idx + 2);
              const event = handleUpstreamFrame(project, frame);
              if (Number.isSafeInteger(event?.seq)) state.since = event.seq;
            }
          }
        } catch {
          // reconnect unless stopped
        }
        if (state.stopped || !upstreamAlive(project)) break;
        await sleep(2000);
      }
      if (upstreams.get(project.id) === state) upstreams.delete(project.id);
    };
    loop().catch(() => {});
  }

  function handleUpstreamFrame(project, frame) {
    let eventName = "message";
    const dataLines = [];
    for (const line of frame.split("\n")) {
      if (line.startsWith("event:")) eventName = line.slice(6).trim();
      else if (line.startsWith("data:")) dataLines.push(line.slice(5).trimStart());
    }
    if (dataLines.length === 0) return;
    let ev;
    try {
      ev = JSON.parse(dataLines.join("\n"));
    } catch {
      return;
    }
    handleProjectEvent(project, ev, eventName);
    return ev;
  }

  function handleProjectEvent(project, ev, eventName = "message") {
    const kind = String(ev.kind || eventName || "message");
    if (kind === "approval.mode_changed") {
      summaryCache.delete(project.id);
      scheduleProjectsPush();
    }
    const approvalNotice = kind === "approval.pending" ? maybeNotifyApproval(project, ev.payload) : null;
    publishDaemonEvent(project, {
      seq: ev.seq,
      kind,
      entity_type: ev.entity_type,
      entity_id: ev.entity_id,
      payload: approvalNotice
        ? { ...ev.payload, ...approvalNotice }
        : ev.payload ?? {},
      created_at: ev.created_at,
    }, Boolean(approvalNotice));
    if (kind.startsWith("approval.")) scheduleApprovalsPush();
    if (kind === "job.done" || kind === "job.failed" || kind === "job.cancelled") {
      maybeCheckRunCompleted(project, ev.payload?.job?.run_id);
    } else if (kind === "recovery.circuit_open" || kind === "script.circuit_open") {
      maybeNotifyWatcher(project, kind, ev.payload || {});
    }
  }

  function dropUpstream(projectId) {
    const st = upstreams.get(projectId);
    if (!st) return;
    st.stopped = true;
    st.unsubscribe?.();
    try {
      st.abort?.abort();
    } catch {}
    upstreams.delete(projectId);
  }

  // ---- debounced broadcasts ----
  let approvalsTimer = null;
  function scheduleApprovalsPush() {
    if (approvalsTimer) return;
    approvalsTimer = setTimeout(async () => {
      approvalsTimer = null;
      try {
        const approvals = await collectApprovals("pending");
        broadcast("approvals", { approvals });
      } catch {}
    }, 250);
  }

  let projectsTimer = null;
  function scheduleProjectsPush() {
    if (projectsTimer) return;
    projectsTimer = setTimeout(async () => {
      projectsTimer = null;
      try {
        const projects = await listSummaries();
        broadcast("projects", { projects });
      } catch {}
    }, 60);
  }

  // ---- daemon HTTP helpers ----
  async function daemonFetch(project, apiPath, { method = "GET", body = null, timeout = PROXY_TIMEOUT_MS } = {}) {
    const mounted = mounts.get(project.id);
    if (mounted) {
      const { status, data } = await mountedJson(mounted, apiPath, { method, body });
      if (status >= 400 || data?.ok === false) {
        throw Object.assign(new Error(data?.error || `project_http_${status}`), { upstream: data, status });
      }
      return data;
    }
    const meta = daemonMetaFor(project);
    if (!meta?.url || !meta?.token) throw Object.assign(new Error("daemon_unreachable"), { code: "daemon_unreachable" });
    const init = {
      method,
      headers: { Authorization: `Bearer ${meta.token}` },
      signal: AbortSignal.timeout(timeout),
    };
    if (body != null) {
      init.headers["Content-Type"] = "application/json";
      init.body = JSON.stringify(body);
    }
    const res = await fetch(`${meta.url}${apiPath}`, init);
    const text = await res.text();
    let data = null;
    try {
      data = text ? JSON.parse(text) : {};
    } catch {
      data = { ok: false, error: text.slice(0, 300) };
    }
    if (!res.ok || data?.ok === false) {
      throw Object.assign(new Error(data?.error || `upstream_http_${res.status}`), { upstream: data, status: res.status });
    }
    return data;
  }

  function daemonHealthUrl(project) {
    const meta = daemonMetaFor(project);
    return meta?.url ? `${meta.url}/health` : null;
  }

  // ---- registry helpers ----
  function findProject(id) {
    return registry.projects.find((p) => p.id === String(id)) || null;
  }

  function findDaemonEntry(projectId) {
    return registry.daemons.find((d) => d.project_id === projectId) || null;
  }

  function normPath(p) {
    return path.resolve(String(p)).replace(/\\/g, "/").toLowerCase();
  }

  function projectRuntime(project) {
    return project?.runtime === "wsl" ? "wsl" : "local";
  }

  function isWslProject(project) {
    return projectRuntime(project) === "wsl";
  }

  // Path equality across Windows and WSL spellings (§3.5): WSL paths compare via
  // `wslPathKey` (distro lowercased, guest case preserved), Windows via normPath.
  function samePathKey(a, b) {
    const ka = wslPathKey(a);
    const kb = wslPathKey(b);
    if (ka || kb) return Boolean(ka) && Boolean(kb) && ka === kb;
    return normPath(a) === normPath(b);
  }

  function uniqueProjectId(base, root, equal = samePathKey) {
    let id = base;
    let n = 2;
    for (;;) {
      const clash = registry.projects.find((p) => p.id === id);
      if (!clash || equal(clash.root, root)) return id;
      id = `${base}-${n}`;
      n += 1;
    }
  }

  // ---------------- WSL federation: RuntimeAdapter + DrvFs beacons (§3) ----------------
  const WSL_BEACON_STALE_MS = clampPollMs(process.env.ORCH_WSL_BEACON_STALE_MS, 45_000);
  const WSL_BEACON_POLL_MS = clampPollMs(process.env.ORCH_WSL_BEACON_POLL_MS, 5_000);

  function wslBeaconDir() {
    return path.join(registryDir, "wsl-daemons");
  }

  function readWslBeacon(file) {
    try {
      const raw = JSON.parse(fs.readFileSync(file, "utf8"));
      if (!raw || raw.schema_version !== 1 || raw.runtime !== "wsl") return null;
      if (!raw.distro || !raw.linux_root || !raw.url) return null;
      return raw;
    } catch {
      return null;
    }
  }

  function listWslBeacons() {
    const dir = wslBeaconDir();
    let names = [];
    try {
      names = fs.readdirSync(dir).filter((n) => n.endsWith(".json"));
    } catch {
      return [];
    }
    const out = [];
    for (const name of names) {
      const b = readWslBeacon(path.join(dir, name));
      if (b) out.push({ ...b, file: path.join(dir, name) });
    }
    return out;
  }

  function beaconMatchesProject(beacon, project) {
    if (!beacon || !project || project.runtime !== "wsl") return false;
    const pd = String(project.wsl?.distro || "").toLowerCase();
    if (pd && String(beacon.distro || "").toLowerCase() !== pd) return false;
    const prevRoot = String(beacon.linux_root || "").replace(/\/+$/, "") || "/";
    const pl = String(project.wsl?.linux_root || project.root || "");
    if (pl.startsWith("/")) return pl.replace(/\/+$/, "") === prevRoot;
    const beaconUnc = beacon.unc_root || (() => {
      try { return linuxToWslUnc(prevRoot, beacon.distro); } catch { return null; }
    })();
    const pk = wslPathKey(pl);
    return Boolean(pk) && Boolean(beaconUnc) && pk === wslPathKey(beaconUnc);
  }

  function findBeaconForProject(project) {
    return listWslBeacons().find((b) => beaconMatchesProject(b, project)) || null;
  }

  // Spec §3.4: WSL daemon metadata is owned by the registry/beacon, never read via
  // `path.resolve("/home/...")`. Local projects keep the on-disk daemon.json path.
  function daemonMetaFor(project) {
    if (!project) return null;
    const mounted = mounts.get(project.id);
    if (mounted) return mounted.meta;
    if (!isWslProject(project)) {
      const meta = readDaemonMeta(project.bus);
      return meta?.mounted ? null : meta;
    }
    const entry = findDaemonEntry(project.id);
    if (project.control_plane === "mounted" && entry?.status !== "online") return null;
    if (entry?.url && entry?.token) {
      return { pid: entry.pid ?? null, url: entry.url, port: entry.port ?? null, token: entry.token, runtime: "wsl" };
    }
    const b = findBeaconForProject(project);
    if (b?.url && b?.token) {
      return { pid: b.pid ?? null, url: b.url, port: b.port ?? null, token: b.token, runtime: "wsl" };
    }
    return null;
  }

  function isLoopbackUrl(raw) {
    try {
      const u = new URL(String(raw));
      return LOCAL_ADDRS.has(u.hostname) || u.hostname === "localhost";
    } catch {
      return false;
    }
  }

  async function probeBeaconHealth(beacon) {
    const candidates = [];
    if (beacon.url) candidates.push(String(beacon.url).replace(/\/+$/, ""));
    if (beacon.wsl_ip && beacon.port) candidates.push(`http://${beacon.wsl_ip}:${beacon.port}`);
    for (const base of candidates) {
      if (!isLoopbackUrl(base) && !(beacon.wsl_ip && base.includes(beacon.wsl_ip))) continue;
      try {
        const headers = beacon.token ? { Authorization: `Bearer ${beacon.token}` } : {};
        const r = await fetch(`${base}/health`, { headers, signal: AbortSignal.timeout(1500) });
        if (r.ok) return base;
      } catch {}
    }
    return null;
  }

  function ensureWslProjectFromBeacon(beacon) {
    const distro = String(beacon.distro || "");
    const linuxRoot = String(beacon.linux_root || "").replace(/\/+$/, "") || "/";
    let uncRoot = beacon.unc_root;
    if (!uncRoot) {
      try { uncRoot = linuxToWslUnc(linuxRoot, distro); } catch { uncRoot = null; }
    }
    if (!uncRoot) return null;
    if (isTombstoned(uncRoot)) return null; // ignored_roots tombstone wins (§3.2)
    let project =
      registry.projects.find((p) => isWslProject(p) && beaconMatchesProject(beacon, p)) ||
      registry.projects.find((p) => samePathKey(p.root, uncRoot)) ||
      null;
    if (project) return project;
    const name = String(beacon.name || path.posix.basename(linuxRoot) || "wsl-project");
    const group = String(beacon.group || name);
    const linuxBus = String(beacon.linux_bus || `${linuxRoot}/.agent-bus`);
    let uncBus = beacon.unc_bus;
    if (!uncBus) {
      try { uncBus = linuxToWslUnc(linuxBus, distro); } catch { uncBus = null; }
    }
    const id = uniqueProjectId(slugify(name), uncRoot);
    project = {
      id,
      name,
      runtime: "wsl",
      wsl: {
        distro,
        user: beacon.user || null,
        linux_root: linuxRoot,
        linux_bus: linuxBus,
        unc_root: uncRoot,
        unc_bus: uncBus,
      },
      root: uncRoot,
      roots: [uncRoot],
      bus: uncBus || uncRoot,
      group,
      added_at: nowIso(),
    };
    registry.projects.push(project);
    saveRegistry();
    scheduleProjectsPush();
    return project;
  }

  function removeWslBeaconFile(beacon) {
    if (!beacon?.file) return;
    try { fs.unlinkSync(beacon.file); } catch {}
  }

  // 9P cold discovery (§3.5 #4): register an offline WSL project only with proof —
  // a live-shaped beacon or a readable `<unc_root>/.agent-bus/team.json`. Never wakes wsl.exe.
  async function discoverWslProjectByUnc(uncInput) {
    const parsed = parseWslUncPath(uncInput);
    if (!parsed) return null;
    const uncRoot = linuxToWslUnc(parsed.guest, parsed.distro);
    if (isTombstoned(uncRoot)) return null;
    const existing = registry.projects.find((p) => isWslProject(p) && samePathKey(p.root, uncRoot));
    if (existing) return existing;
    const probeProject = {
      runtime: "wsl",
      root: uncRoot,
      wsl: { distro: parsed.distro, linux_root: parsed.guest },
    };
    const beacon = listWslBeacons().find((b) => beaconMatchesProject(b, probeProject)) || null;
    let hasTeam = false;
    try {
      hasTeam = fs.existsSync(path.join(uncRoot, ".agent-bus", "team.json"));
    } catch {}
    if (!beacon && !hasTeam) return null;
    const guest = parsed.guest.replace(/\/+$/, "") || "/";
    const name = path.posix.basename(guest) || "wsl-project";
    const linuxBus = `${guest === "/" ? "" : guest}/.agent-bus`;
    let uncBus = null;
    try { uncBus = linuxToWslUnc(linuxBus, parsed.distro); } catch {}
    const id = uniqueProjectId(slugify(name), uncRoot);
    const project = {
      id,
      name,
      runtime: "wsl",
      wsl: {
        distro: parsed.distro,
        user: null,
        linux_root: guest,
        linux_bus: linuxBus,
        unc_root: uncRoot,
        unc_bus: uncBus,
      },
      root: uncRoot,
      roots: [uncRoot],
      bus: uncBus || uncRoot,
      group: name,
      added_at: nowIso(),
    };
    registry.projects.push(project);
    saveRegistry();
    scheduleProjectsPush();
    return project;
  }

  // Beacon sweep: promote fresh+reachable beacons online, demote the rest offline.
  async function scanWslDaemons() {
    const beacons = listWslBeacons();
    const now = Date.now();
    const liveProjectIds = new Set();
    for (const b of beacons) {
      const hb = Date.parse(b.heartbeat_at || b.started_at || 0);
      const fresh = Number.isFinite(hb) && now - hb <= WSL_BEACON_STALE_MS;
      const project = fresh
        ? ensureWslProjectFromBeacon(b)
        : registry.projects.find((p) => isWslProject(p) && beaconMatchesProject(b, p));
      if (!project || !fresh || project.control_plane === "mounted") continue;
      const url = await probeBeaconHealth(b);
      if (!url || project.control_plane === "mounted") continue;
      liveProjectIds.add(project.id);
      const prev = findDaemonEntry(project.id);
      const wasOffline = !prev || prev.status !== "online";
      upsertDaemonEntry({
        project_id: project.id,
        runtime: "wsl",
        distro: b.distro,
        pid: b.pid ?? null,
        url,
        port: b.port ?? null,
        token: b.token || prev?.token || null,
        started_at: b.started_at || prev?.started_at || null,
        last_seen_at: nowIso(),
        status: "online",
      });
      if (wasOffline) {
        summaryCache.delete(project.id);
        scheduleProjectsPush();
      }
    }
    for (const d of [...registry.daemons]) {
      if (d.runtime !== "wsl") continue;
      const project = findProject(d.project_id);
      if (!project || liveProjectIds.has(project.id)) continue;
      // Mounted projects share a WSL host and never publish daemon beacons.
      if (project.control_plane === "mounted") {
        const live = await probeBeaconHealth({ url: d.url, token: d.token });
        if (findDaemonEntry(project.id) !== d) continue; // remounted during probe
        if (live) {
          liveProjectIds.add(project.id);
          if (d.status !== "online") summaryCache.delete(project.id);
          upsertDaemonEntry({ project_id: project.id, status: "online", last_seen_at: nowIso(), offline_reason: undefined });
        } else if (d.status === "online") {
          markDaemonOffline(project, "health_check_failed");
        }
        continue;
      }
      if (d.status === "online") markDaemonOffline(project, "beacon_stale_or_unreachable");
    }
  }

  function addProject({ root, name, group, pebrel_group }) {
    if (typeof root !== "string" || !root.trim()) {
      const e = new Error("root is required");
      e.status = 400;
      throw e;
    }
    if (!path.isAbsolute(root)) {
      const e = new Error("root must be an absolute path");
      e.status = 400;
      throw e;
    }
    const absRoot = path.resolve(root);
    let stat;
    try {
      stat = fs.statSync(absRoot);
    } catch {
      stat = null;
    }
    if (!stat || !stat.isDirectory()) {
      const e = new Error(`root is not an existing directory: ${absRoot}`);
      e.status = 400;
      throw e;
    }

    const wslParsed = parseWslUncPath(absRoot);
    const existing = registry.projects.find((p) =>
      wslParsed ? samePathKey(p.root, absRoot) : normPath(p.root) === normPath(absRoot),
    );
    // An explicit add clears any tombstone left by a previous manual removal.
    const tombIdx = registry.ignored_roots.findIndex((p) => normPath(p) === normPath(absRoot));
    if (tombIdx >= 0) {
      registry.ignored_roots.splice(tombIdx, 1);
      saveRegistry();
    }
    if (existing) return { project: existing, team_initialized: false, created: false };

    const bus = path.join(absRoot, ".agent-bus");
    const teamPath = path.join(bus, "team.json");
    const fallbackName = path.basename(absRoot) || "project";
    const teamExisted = fs.existsSync(teamPath);
    const existingTeam = teamExisted ? readJsonSafe(teamPath, null) : null;
    const projectName = fallbackName;
    const explicitGroup = String(group ?? "").trim() || String(pebrel_group ?? "").trim();
    const projectGroup = resolveProjectGroup({
      providedGroup: explicitGroup || existingTeam?.group,
      root: absRoot,
      name: projectName,
      runCli,
    });
    let teamInitialized = false;
    // WSL team.json lives inside the distro, so its roots are guest-side paths.
    const teamRootValue = wslParsed ? wslParsed.guest || "/" : absRoot;
    if (!teamExisted) {
      writeJsonAtomic(teamPath, defaultTeam({ root: teamRootValue, name: fallbackName, group: projectGroup }), 0o644);
      teamInitialized = true;
    } else if (isPlainObject(existingTeam) && String(existingTeam.group || "") !== projectGroup) {
      writeJsonAtomic(teamPath, { ...existingTeam, group: projectGroup, updated_at: nowIso() }, 0o644);
    }
    const id = uniqueProjectId(slugify(path.basename(absRoot)), absRoot);
    const teamRoots =
      existingTeam && Array.isArray(existingTeam.roots)
        ? existingTeam.roots.filter((r) => typeof r === "string" && r.trim()).map((r) => r.trim()).slice(0, 16)
        : [];
    const project = {
      id,
      name: projectName,
      root: absRoot,
      bus,
      group: projectGroup,
      roots: teamRoots.length ? teamRoots : [absRoot],
      added_at: nowIso(),
    };
    if (wslParsed) {
      const guest = (wslParsed.guest || "/").replace(/\/+$/, "") || "/";
      project.runtime = "wsl";
      project.wsl = {
        distro: wslParsed.distro,
        user: null,
        linux_root: guest,
        linux_bus: `${guest === "/" ? "" : guest}/.agent-bus`,
        unc_root: absRoot,
        unc_bus: bus,
      };
    }
    if (existingTeam && typeof existingTeam.team_name === "string" && existingTeam.team_name.trim()) {
      project.team_name = existingTeam.team_name.trim();
    }
    registry.projects.push(project);
    saveRegistry();
    scheduleProjectsPush();
    return { project, team_initialized: teamInitialized, created: true };
  }

  function removeProject(id) {
    const idx = registry.projects.findIndex((p) => p.id === id);
    if (idx < 0) return null;
    const [project] = registry.projects.splice(idx, 1);
    // Tombstone so auto-discovery never silently re-adds a manually removed project.
    const key = normPath(project.root);
    if (!project.ephemeral && !registry.ignored_roots.some((p) => normPath(p) === key)) {
      registry.ignored_roots.push(key);
    }
    registry.daemons = registry.daemons.filter((d) => d.project_id !== id);
    summaryCache.delete(id);
    dropUpstream(id);
    saveRegistry();
    scheduleProjectsPush();
    return project;
  }

  // ---- virtual multi-repo workspaces (v28) ----
  function workspacesRootDir() {
    return path.join(registryDir, "workspaces");
  }

  function listWorkspaceEntries() {
    return registry.projects.filter((p) => p && p.kind === "workspace");
  }

  function workspaceView(project) {
    return {
      id: project.id,
      name: project.name,
      root: project.root,
      bus: project.bus,
      roots: projectRoots(project),
      group: project.group || "",
      created_at: project.added_at || null,
      updated_at: project.updated_at || project.added_at || null,
    };
  }

  function validateWorkspaceRootsInput(raw) {
    if (!Array.isArray(raw) || raw.length < 1 || raw.length > 16) {
      return { ok: false, code: "invalid_roots", message: "roots must be an array of 1..16 non-empty strings" };
    }
    const roots = [];
    const seen = new Set();
    for (const item of raw) {
      if (typeof item !== "string" || !item.trim()) {
        return { ok: false, code: "invalid_roots", message: "each root must be a non-empty string" };
      }
      const root = item.trim();
      if (!parseWslUncPath(root) && !path.isAbsolute(root) && !root.startsWith("~")) {
        return { ok: false, code: "invalid_roots", message: `root must be an absolute path: ${root}` };
      }
      const key = normalizePathForMatch(root);
      if (seen.has(key)) continue;
      seen.add(key);
      roots.push(root);
    }
    return { ok: true, roots };
  }

  function workspaceError(code, message) {
    const e = new Error(message || code);
    e.status = 400;
    e.code = code;
    return e;
  }

  function createWorkspace(rawBody) {
    const body = isPlainObject(rawBody) ? rawBody : {};
    const name = typeof body.name === "string" ? body.name.trim() : "";
    if (!name) throw workspaceError("invalid_name", "name is required");
    const checked = validateWorkspaceRootsInput(body.roots);
    if (!checked.ok) throw workspaceError(checked.code, checked.message);
    const baseId = slugify(name);
    let id = baseId;
    for (let n = 2; registry.projects.some((p) => p.id === id); n += 1) id = `${baseId}-${n}`;
    const dir = path.join(workspacesRootDir(), id);
    fs.mkdirSync(path.join(dir, ".agent-bus"), { recursive: true });
    const group = String(body.group ?? "").trim() || name;
    writeJsonAtomic(
      path.join(dir, ".agent-bus", "team.json"),
      defaultTeam({ root: dir, name, group, roots: checked.roots }),
      0o644,
    );
    const project = {
      id,
      kind: "workspace",
      name,
      root: dir,
      bus: path.join(dir, ".agent-bus"),
      group,
      roots: checked.roots,
      added_at: nowIso(),
      updated_at: nowIso(),
    };
    registry.projects.push(project);
    saveRegistry();
    scheduleProjectsPush();
    return project;
  }

  function updateWorkspace(id, rawBody) {
    const project = registry.projects.find((p) => p.id === String(id) && p.kind === "workspace") || null;
    if (!project) return null;
    const body = isPlainObject(rawBody) ? rawBody : {};
    if (!("name" in body) && !("group" in body) && !("roots" in body)) {
      throw workspaceError("invalid_request", "provide name, group and/or roots");
    }
    let nextName = null;
    let nextGroup = null;
    let nextRoots = null;
    if ("name" in body) {
      nextName = typeof body.name === "string" ? body.name.trim() : "";
      if (!nextName) throw workspaceError("invalid_name", "name must be a non-empty string");
    }
    if ("group" in body) {
      nextGroup = typeof body.group === "string" ? body.group.trim() : "";
      if (!nextGroup) throw workspaceError("invalid_group", "group must be a non-empty string");
    }
    if ("roots" in body) {
      const checked = validateWorkspaceRootsInput(body.roots);
      if (!checked.ok) throw workspaceError(checked.code, checked.message);
      nextRoots = checked.roots;
    }
    const changed = [];
    if (nextName != null) {
      project.name = nextName;
      changed.push("name");
    }
    if (nextGroup != null) {
      project.group = nextGroup;
      changed.push("group");
    }
    if (nextRoots != null) {
      project.roots = nextRoots;
      changed.push("roots");
    }
    project.updated_at = nowIso();
    const teamPath = path.join(project.bus, "team.json");
    const onDisk = readJsonSafe(teamPath, null);
    const base = isPlainObject(onDisk)
      ? onDisk
      : defaultTeam({ root: project.root, name: project.name, group: project.group, roots: projectRoots(project) });
    const nextTeam = { ...base, updated_at: nowIso() };
    if (nextName != null) nextTeam.team_name = nextName;
    if (nextGroup != null) nextTeam.group = nextGroup;
    if (nextRoots != null) nextTeam.roots = nextRoots;
    writeJsonAtomic(teamPath, nextTeam, 0o644);
    saveRegistry();
    summaryCache.delete(project.id);
    scheduleProjectsPush();
    return { project, changed };
  }

  // ---- on-demand discovery (follow the active pane's cwd; no background scan) ----
  function isTombstoned(root) {
    const key = normPath(root);
    return registry.ignored_roots.some((p) => normPath(p) === key);
  }

  // Level 1: every project whose roots[] (fallback [root]) contains the cwd.
  // Worktree siblings (`<repo>-worktrees/<w>`, `<repo>-wt/<w>`) reverse-match the main
  // checkout for both Windows and WSL paths (spec §3.5 #3).
  function matchesForCwd(cwd) {
    const out = [];
    for (const p of registry.projects) {
      const matchedRoot = matchRootsWithWorktrees(cwd, projectRoots(p));
      if (!matchedRoot) continue;
      out.push({ project_id: p.id, name: p.name, root: p.root, matched_root: matchedRoot });
    }
    out.sort((a, b) => {
      const la = normalizePathForMatch(a.matched_root).length;
      const lb = normalizePathForMatch(b.matched_root).length;
      if (la !== lb) return lb - la; // most specific root first
      return String(a.name).localeCompare(String(b.name));
    });
    return out;
  }

  // Level 2: group fallback (case-insensitive), only when no path matched.
  function matchesForGroup(group) {
    const wanted = String(group ?? "").trim().toLowerCase();
    if (!wanted) return [];
    return registry.projects
      .filter((p) => String(p.group ?? "").trim().toLowerCase() === wanted)
      .map((p) => ({ project_id: p.id, name: p.name, root: p.root, matched_root: null }))
      .sort((a, b) => String(a.name).localeCompare(String(b.name)));
  }

  async function probeDiscoveredDaemon(project) {
    const meta = daemonMetaFor(project);
    if (!meta?.url || !meta?.token) return;
    try {
      const res = await fetch(`${String(meta.url).replace(/\/+$/, "")}/health`, {
        headers: { Authorization: `Bearer ${meta.token}` },
        signal: AbortSignal.timeout(1500),
      });
      if (res.ok) {
        upsertDaemonEntry({
          project_id: project.id,
          pid: meta.pid ?? null,
          url: meta.url,
          port: meta.port ?? null,
          last_seen_at: nowIso(),
          status: "online",
        });
        ensureUpstream(project);
        summaryCache.delete(project.id);
        scheduleProjectsPush();
      }
    } catch {}
  }

  // Legacy marker discovery: nearest `.agent-bus` above the cwd (incl. worktree siblings).
  async function discoverProjectByRoot(start) {
    if (!isLocalFsPath(start)) return null;
    const resolvedStart = path.resolve(String(start));
    const candidates = [];
    const seen = new Set();
    const pushCandidate = (dir) => {
      const key = normPath(dir);
      if (seen.has(key)) return;
      seen.add(key);
      candidates.push(dir);
    };
    let dir = resolvedStart;
    for (let depth = 0; depth <= 6; depth += 1) {
      pushCandidate(dir);
      const parent = path.dirname(dir);
      if (parent === dir) break;
      dir = parent;
    }
    const worktree = resolvedStart.match(/^(.*)-worktrees[\\/][^\\/]+/i);
    if (worktree?.[1]) pushCandidate(path.resolve(worktree[1]));

    const markerDirs = candidates.filter((cand) => {
      const bus = path.join(cand, ".agent-bus");
      return (
        fs.existsSync(path.join(bus, "v2", "daemon.json")) ||
        fs.existsSync(path.join(bus, "team.json"))
      );
    });
    if (markerDirs.length === 0) return null;
    // Deepest (longest) match wins: the nearest marker dir above the pane cwd.
    markerDirs.sort((a, b) => b.length - a.length);
    const found = markerDirs[0];
    if (isTombstoned(found)) return null;

    let project = registry.projects.find((p) => normPath(p.root) === normPath(found)) || null;
    if (!project) project = addProject({ root: found }).project;
    await probeDiscoveredDaemon(project);
    return project;
  }

  async function resolveProject(rawBody) {
    const body = isPlainObject(rawBody) ? rawBody : {};
    const input = resolveInputPath(body.root);
    if (!input) {
      const e = new Error("root must be an absolute path");
      e.status = 400;
      throw e;
    }
    let matches = matchesForCwd(input);
    if (matches.length === 0) {
      // Worktree siblings map back to the main checkout for registered projects.
      // No isLocalFsPath gate: WSL worktrees reverse-lookup exactly like Windows.
      const wtParent = stripWorktreeSuffix(input);
      if (wtParent) matches = matchesForCwd(wtParent);
    }
    if (matches.length === 0) {
      const project = await discoverProjectByRoot(input);
      if (project) {
        matches = [
          { project_id: project.id, name: project.name, root: project.root, matched_root: projectWorkRoot(project) },
        ];
      }
    }
    if (matches.length === 0 && parseWslUncPath(input)) {
      // WSL cold discovery: register as offline only when a beacon or 9P team.json
      // proves the project exists. Never wake an offline distro via wsl.exe.
      const wslProject = await discoverWslProjectByUnc(input);
      if (wslProject) {
        matches = [
          { project_id: wslProject.id, name: wslProject.name, root: wslProject.root, matched_root: projectWorkRoot(wslProject) },
        ];
      }
    }
    if (matches.length === 0) matches = matchesForGroup(body.group);
    const first = matches[0] || null;
    return {
      project_id: first?.project_id ?? null,
      root: first?.root ?? null,
      registered: matches.length > 0,
      matches,
    };
  }

  // A failed RPC with a live or unknown process is ambiguous. Roster writes
  // require definitive offline evidence, while reads can degrade immediately.
  function offlineDaemonConfirmed(project) {
    if (mounts.get(project.id) || daemonTransitions.has(project.id)) return false;
    const entry = findDaemonEntry(project.id);
    if (isWslProject(project) && (entry?.url || findBeaconForProject(project))) return false;
    if (!project.bus) return false;
    let meta;
    try {
      meta = JSON.parse(fs.readFileSync(path.join(project.bus, "v2", "daemon.json"), "utf8"));
    } catch (error) {
      if (error.code !== "ENOENT") return false;
      return entry?.status !== "online" && !entry?.url;
    }
    if (isWslProject(project) || !Number.isSafeInteger(meta?.pid) || meta.pid <= 0) return false;
    try { process.kill(meta.pid, 0); } catch (error) { return error.code === "ESRCH"; }
    return false;
  }

  async function readProjectOverview(project, view = "snapshot", search = "") {
    const meta = daemonMetaFor(project);
    let daemonResponded = false;
    if (meta?.url && meta.token) {
      try {
        const data = await daemonFetch(project, `/${view}${search}`, { timeout: 2500 });
        if (Array.isArray(data.activity_events)) data.activity_events = data.activity_events.map(event => ({ ...event, project_id: project.id }));
        return { ...data, source: "daemon", daemon_offline: false, daemon_status: "online", degraded: false, degradation: [] };
      } catch (error) { daemonResponded = Boolean(error.status); }
    }
    return localOverview(project, {
      view, runId: new URLSearchParams(search).get("run_id"),
      activityLimit: new URLSearchParams(search).get("limit"),
      daemonStatus: !daemonResponded && offlineDaemonConfirmed(project) ? "offline" : "unreachable",
    });
  }

  // ---- summaries ----
  const summaryCache = new Map(); // projectId -> { at, value }

  const ephemeral = ephemeralTeams({ registry, mounts, mount: mountLocalProject, writeJson: writeJsonAtomic,
    summary: buildSummary, forget: removeProject, invalidate(id) {
      summaryCache.delete(id);
      scheduleProjectsPush();
    } });
  async function buildSummary(project, { force = false } = {}) {
    if (!force) {
      const c = summaryCache.get(project.id);
      if (c && Date.now() - c.at < SUMMARY_TTL_MS) return c.value;
    }
    const entry = findDaemonEntry(project.id);
    const snap = await readProjectOverview(project);
    const { team } = readRoster(project.bus);
    const online = snap.daemon_status === "online";
    const snapshotFailed = snap.daemon_status === "unreachable";
    const members = snap.members || [];
    const jobs = snap.jobs || [];
    const pending = snap.pending_approvals || [];

    let liveApproval = snap?.approval_config;
    if (snap && !liveApproval) {
      try { liveApproval = await daemonFetch(project, "/approval/config", { timeout: 1500 }); } catch {}
    }
    const approval = liveApproval ? onlineApprovalConfig(liveApproval) : offlineApprovalConfig(project.bus, Boolean(entry));

    const counts = jobsCounts(jobs);
    // The daemon is the team lifecycle. Member and job activity are separate.
    const state = online ? "running" : entry?.status === "degraded" || snapshotFailed ? "degraded" : !entry ? "idle" : "offline";

    const lastActivity = maxIso([
      ...members.map((m) => m.updated_at),
      ...jobs.map((j) => j.updated_at),
      ...pending.map((a) => a.created_at),
      ...((snap?.recent_messages || []).map((m) => m.created_at)),
      team?.updated_at,
    ]);

    const watcherAlerts = Number(snap?.recovery_summary?.circuit_open_count || 0) + Number(snap?.scripts_summary?.circuit_open || 0);
    const summary = {
      ...(project.ephemeral && { ephemeral: true }),
      id: project.id,
      project_id: project.id,
      project_name: project.name,
      name: project.name,
      root: project.root,
      roots: projectRoots(project),
      bus: project.bus,
      group: project.group,
      runtime: projectRuntime(project),
      wsl_distro: isWslProject(project) ? project.wsl?.distro ?? null : null,
      state,
      source: snap.source,
      daemon_offline: snap.daemon_offline,
      daemon_status: snap.daemon_status,
      degraded: snap.degraded,
      degradation: snap.degradation,
      memory: snap.memory_stats || null,
      daemon: entry
        ? {
            pid: entry.pid ?? null,
            url: entry.url || null,
            port: entry.port ?? null,
            online,
            error: entry.offline_reason ?? null,
            started_at: entry.started_at || null,
            last_seen_at: entry.last_seen_at || null,
          }
        : null,
      member_bindings: members.map(({ pane_id, worktree }) => ({ pane_id, worktree })),
      members_total: members.length,
      members_active: members.filter((m) => String(m.state || "").toLowerCase() === "running").length,
      members_online: members.filter(
        (m) => (m?.pane_id != null || m?.rpc) && String(m.state || "").toLowerCase() !== "offline",
      ).length,
      jobs: counts,
      pending_approvals: pending.length,
      unread_count: (snap.threads ?? []).reduce((sum, thread) => {
        const count = Number(thread?.unread_count || 0);
        return sum + (Number.isSafeInteger(count) && count > 0 ? count : 0);
      }, 0),
      approval_mode: approval.mode,
      approval_escalation: approval.escalation,
      approval_engine: approval.approval_engine,
      approver_model: approval.approver_model || null,
      pending_held: snap.pending_held || { total: 0, members: [] },
      last_activity_at: lastActivity,
      watcher_alerts: watcherAlerts,
      alert_count: watcherAlerts + counts.failed + Number(snapshotFailed),
      running_jobs: jobs.filter((job) => job.state === "running").map(({ id, title, updated_at, historical }) => ({
        id, title, ...(historical ? { state: "running", historical, updated_at } : {}),
      })),
      permission_issues: Array.isArray(snap.permission_issues) ? snap.permission_issues : [],
      waiting_permissions: Array.isArray(snap.waiting_permissions) ? snap.waiting_permissions.length : 0,
    };
    summaryCache.set(project.id, { at: Date.now(), value: summary });
    return summary;
  }

  async function listSummaries() {
    return Promise.all(registry.projects.map((p) => buildSummary(p).catch(() => ({
      ...(p.ephemeral && { ephemeral: true }),
      id: p.id,
      name: p.name,
      project_id: p.id,
      project_name: p.name,
      root: p.root,
      roots: projectRoots(p),
      bus: p.bus,
      group: p.group,
      runtime: projectRuntime(p),
      wsl_distro: isWslProject(p) ? p.wsl?.distro ?? null : null,
      state: "error",
      daemon: null,
      memory: null,
      members_total: 0,
      members_active: 0,
      jobs: jobsCounts([]),
      members_online: 0,
      alert_count: 1,
      running_jobs: [],
      pending_approvals: 0,
      unread_count: 0,
      permission_issues: [],
      waiting_permissions: 0,
      approval_mode: "auto-safe",
      approval_engine: { state: "unavailable", mode: "auto-safe" },
      approval_escalation: { unattended_mode: false, timeout_sec: 0, timeout_action: "deny" },
      last_activity_at: null,
    }))));
  }

  // ---- approvals ----
  async function collectApprovals(status = "pending") {
    const onlineDaemons = registry.daemons.filter((d) => d.status === "online");
    const perProject = await Promise.all(
      onlineDaemons.map(async (d) => {
        const project = findProject(d.project_id);
        if (!project) return [];
        try {
          const data = await daemonFetch(project, `/approvals?status=${encodeURIComponent(status)}`, { timeout: 2000 });
          if (!data.approvals?.length) return [];
          const summary = await buildSummary(project).catch(() => null);
          return data.approvals.map(({ token: _token, cleanup_targets: rawCleanup, ...a }) => {
            // Bound what a (compromised) daemon can push through the shared hub:
            // strings only, <=512 chars each, at most 32 entries.
            const cleanup = Array.isArray(rawCleanup)
              ? rawCleanup
                  .filter((t) => typeof t === "string")
                  .slice(0, 32)
                  .map((t) => t.slice(0, 512))
              : [];
            return {
              ...a,
              project_id: project.id,
              project_name: project.name,
              group: project.group ?? null,
              jobs: summary?.jobs ?? jobsCounts([]),
              alert_count: summary?.alert_count ?? 1,
              ...(cleanup.length > 0 ? { cleanup_targets: cleanup } : {}),
              hard_deny: Boolean(a.hard_deny),
              suggested_rule: a.suggested_rule ?? null,
            };
          });
        } catch {
          return [];
        }
      }),
    );
    return perProject.flat();
  }

  // ---- daemon lifecycle ----
  function mergeWslenv(current) {
    const want = ["PEBREL_CLI/p", "PEBREL_RUNTIME_ENDPOINT", "PEBREL_RUNTIME_PORT_FILE/p", "PEBREL_ORCH_HUB_DIR/p"];
    const set = new Set(String(current || "").split(":").filter(Boolean));
    for (const w of want) if (!set.has(w)) set.add(w);
    return [...set].join(":");
  }

  async function startWslProjectDaemon(project) {
    const existingMeta = daemonMetaFor(project);
    if (existingMeta?.url) {
      try {
        const r = await fetch(`${existingMeta.url}/health`, { signal: AbortSignal.timeout(1500) });
        if (r.ok) {
          upsertDaemonEntry({
            project_id: project.id,
            runtime: "wsl",
            distro: project.wsl?.distro,
            pid: existingMeta.pid ?? null,
            url: existingMeta.url,
            port: existingMeta.port ?? null,
            token: existingMeta.token,
            last_seen_at: nowIso(),
            status: "online",
          });
          summaryCache.delete(project.id);
          return { pid: existingMeta.pid, url: existingMeta.url, port: existingMeta.port, already_running: true, runtime: "wsl" };
        }
      } catch {}
    }
    const distro = String(project.wsl?.distro || "");
    if (!distro) {
      const e = new Error("wsl_distro_missing");
      e.status = 400;
      throw e;
    }
    const linuxRoot = String(project.wsl?.linux_root || "");
    const linuxBus = String(project.wsl?.linux_bus || `${linuxRoot}/.agent-bus`);
    const team = readJsonSafe(path.join(project.bus, "team.json"), null);
    const approval = approvalLaunchArgs(team, project.bus);
    const groupName = String(project.group || project.name || path.posix.basename(linuxRoot) || "");
    const user = project.wsl?.user ? String(project.wsl.user) : undefined;
    const node = await probeWslNode({ distro, user });
    if (!node.ok) throw Object.assign(new Error(node.code), { status: 502, nodePreflight: node });
    const daemonPath = "$HOME/.agents/skills/pebrel-multi-agent/v2/orch-daemon.mjs";
    const script = `nohup "$1" --disable-warning=ExperimentalWarning "${daemonPath}" "\${@:2}" </dev/null >/dev/null 2>&1 &`;
    const selfHost = hubMeta?.host === "0.0.0.0" || hubMeta?.host === "::" ? "127.0.0.1" : (hubMeta?.host || host);
    const inner = [
      "--root", linuxRoot, "--bus", linuxBus, "--port", "0",
      ...approval.args,
      "--group", groupName,
      "--hub", `http://${selfHost}:${hubMeta?.port || port}`,
      "--hub-token", hubToken, "--hub-project", project.id,
    ];
    const args = ["-d", distro];
    if (user) args.push("-u", user);
    args.push("--cd", linuxRoot, "--exec", "bash", "-lc", script, "_", node.path, ...inner);
    try {
      await execFileAsync("wsl.exe", args, {
        windowsHide: true,
        timeout: 8000,
        env: { ...process.env, WSLENV: mergeWslenv(process.env.WSLENV) },
      });
    } catch (err) {
      const e = new Error(`wsl_launch_failed:${String(err?.message || err)}`);
      e.code = err?.code || "wsl_launch_failed";
      e.status = 502;
      throw e;
    }
    const deadline = Date.now() + 15_000;
    while (Date.now() < deadline) {
      const m = daemonMetaFor(project);
      if (m?.url) {
        try {
          const r = await fetch(`${m.url}/health`, { signal: AbortSignal.timeout(1000) });
          if (r.ok) {
            upsertDaemonEntry({
              project_id: project.id,
              runtime: "wsl",
              distro,
              pid: m.pid ?? null,
              url: m.url,
              port: m.port ?? null,
              token: m.token,
              last_seen_at: nowIso(),
              status: "online",
            });
            summaryCache.delete(project.id);
            return { pid: m.pid, url: m.url, port: m.port, already_running: false, runtime: "wsl" };
          }
        } catch {}
      }
      await sleep(200);
    }
    const e = new Error("wsl_daemon_start_timeout");
    e.status = 502;
    throw e;
  }

  async function mountLocalProject(project, acceptLegacy = false) {
    const alreadyRunning = Boolean(mounts.get(project.id));
    const legacy = daemonMetaFor(project);
    if (!alreadyRunning && legacy?.url) {
      const live = await fetch(`${legacy.url}/health`, { signal: AbortSignal.timeout(1000) }).catch(() => null);
      if (live?.ok) {
        if (!acceptLegacy) throw Object.assign(new Error("stop_legacy_daemon_before_mount"), { status: 409 });
        await probeDiscoveredDaemon(project);
        return { pid: legacy.pid, url: legacy.url, port: legacy.port, already_running: true };
      }
    }
    const loopbackHost = hubMeta.host === "0.0.0.0" || hubMeta.host === "::" ? "127.0.0.1" : hubMeta.host;
    project.control_plane = "mounted";
    saveRegistry();
    try {
      const context = await mounts.mount(project.id, {
        bus: project.bus,
        root: projectWorkRoot(project) || project.root,
        runtimeHostDir: project.ephemeral ? null : path.join(registryDir, "pi-runtime"),
        origin: `http://${loopbackHost}:${hubMeta.port}`,
        options: { group: project.group, ...projectOptions },
      });
      const { pid, url, port, started_at } = context.meta;
      upsertDaemonEntry({ project_id: project.id, pid, url, port, started_at,
        status: "online", last_seen_at: nowIso(), offline_reason: null });
      ensureUpstream(project);
      summaryCache.delete(project.id);
      scheduleProjectsPush();
      return { pid, url, port, already_running: alreadyRunning, mounted: true };
    } catch (error) {
      const reason = formatHubErrorReason(error);
      logHubError("mount_local_failed", project.id, error);
      upsertDaemonEntry({ project_id: project.id, pid: null, url: null, port: null, status: "degraded",
        offline_reason: reason });
      summaryCache.delete(project.id);
      scheduleProjectsPush();
      throw error;
    }
  }

  async function mountWslProject(project) {
    const legacy = project.control_plane !== "mounted" && daemonMetaFor(project);
    if (legacy?.url) {
      const live = await fetch(`${legacy.url}/health`, { signal: AbortSignal.timeout(1000) }).catch(() => null);
      if (live?.ok) throw Object.assign(new Error("stop_legacy_daemon_before_mount"), { status: 409 });
    }
    project.control_plane = "mounted";
    saveRegistry();
    try {
      const result = await wslHosts.mount(project);
      const { pid, url, port, token, started_at, already_running } = result;
      if (findDaemonEntry(project.id)?.url !== url) dropUpstream(project.id);
      upsertDaemonEntry({ project_id: project.id, pid, url, port, token, started_at,
        runtime: "wsl", distro: project.wsl.distro, status: "online", last_seen_at: nowIso(), offline_reason: null });
      summaryCache.delete(project.id);
      return { pid, url, port, already_running, mounted: true, runtime: "wsl" };
    } catch (error) {
      logHubError("mount_wsl_failed", project.id, error);
      upsertDaemonEntry({ project_id: project.id, status: "degraded", offline_reason: formatHubErrorReason(error) });
      summaryCache.delete(project.id);
      throw error;
    }
  }

  async function startProjectDaemon(project, { explicitMount = false } = {}) {
    if (isWslProject(project)) return unified ? mountWslProject(project) : startWslProjectDaemon(project);
    if (unified) return mountLocalProject(project, !explicitMount && project.control_plane !== "mounted");
    const existingMeta = readDaemonMeta(project.bus);
    if (existingMeta?.url) {
      try {
        const r = await fetch(`${existingMeta.url}/health`, { signal: AbortSignal.timeout(1500) });
        if (r.ok) {
          upsertDaemonEntry({
            project_id: project.id,
            pid: existingMeta.pid,
            url: existingMeta.url,
            port: existingMeta.port,
            last_seen_at: nowIso(),
            status: "online",
          });
          summaryCache.delete(project.id);
          return { pid: existingMeta.pid, url: existingMeta.url, port: existingMeta.port, already_running: true };
        }
      } catch {}
    }

    fs.mkdirSync(path.join(project.bus, "v2"), { recursive: true });
    const team = readJsonSafe(path.join(project.bus, "team.json"), null);
    const approval = approvalLaunchArgs(team, project.bus);
    const workRoot = projectWorkRoot(project) || project.root;
    const groupName = String(project.group || path.basename(project.root) || "");
    const loopbackHost = hubMeta.host === "0.0.0.0" || hubMeta.host === "::" ? "127.0.0.1" : hubMeta.host;
    const selfUrl = `http://${loopbackHost}:${hubMeta.port}`;
    const child = spawn(
      process.execPath,
      [
        "--disable-warning=ExperimentalWarning",
        daemonScript,
        "--root", workRoot,
        "--bus", project.bus,
        "--port", "0",
        "--hub", selfUrl,
        "--hub-token", hubToken,
        "--hub-project", project.id,
        ...approval.args,
        "--group", groupName,
      ],
      {
        cwd: workRoot,
        detached: process.platform !== "win32",
        stdio: "ignore",
        windowsHide: true,
      },
    );
    child.on("error", (error) => {
      logHubError("start_failed", project.id, error);
    });
    child.on("exit", (code, signal) => {
      if (code !== 0 && !["SIGTERM", "SIGINT"].includes(String(signal || ""))) {
        logHubError("child_exit_error", project.id, {
          code: code == null ? `signal_${signal}` : `exit_${code}`,
          message: `daemon child exited code=${code} signal=${signal || "none"}`,
        }, { exit_code: code });
      }
    });
    child.unref();

    const deadline = Date.now() + 10_000;
    while (Date.now() < deadline) {
      const meta = readDaemonMeta(project.bus);
      if (meta?.url && meta?.pid) {
        try {
          const r = await fetch(`${meta.url}/health`, { signal: AbortSignal.timeout(1000) });
          if (r.ok) {
            upsertDaemonEntry({
              project_id: project.id,
              pid: meta.pid,
              url: meta.url,
              port: meta.port,
              last_seen_at: nowIso(),
              status: "online",
            });
            return { pid: meta.pid, url: meta.url, port: meta.port, already_running: false };
          }
        } catch {}
      }
      await sleep(150);
    }
    const e = new Error("daemon_start_timeout");
    e.status = 502;
    throw e;
  }

  function teamScriptPath() {
    return resolveTeamSpawnScriptPath();
  }

  function wslTeamScript() {
    return resolveTeamSpawnScriptPath({ wsl: true });
  }

  // WSL spawn path (§3.4): online -> daemon-owned `/members/:id/spawn` (the daemon
  // owns ConPTY + roster), offline -> v2/team.mjs inside the distro so a socket-dead
  // daemon never blocks the operator from bringing a seat back.
  async function spawnWslMemberTab(project, m, group) {
    const item = { id: m.id, pane_id: null, window_id: null };
    const distro = String(project.wsl?.distro || "");
    if (!distro) {
      item.error = "wsl_distro_missing";
      return item;
    }
    const team = readJsonSafe(path.join(project.bus, "team.json"), null);
    const guestRoot = String(project.wsl?.linux_root || "");
    const guestRoots = Array.isArray(team?.roots)
      ? team.roots.filter((r) => typeof r === "string" && r.startsWith("/")).map((r) => r.replace(/\/+$/, ""))
      : [];
    const workRoot = guestRoots[0] || guestRoot;
    const user = project.wsl?.user ? String(project.wsl.user) : undefined;
    const node = await probeWslNode({ distro, user });
    if (!node.ok) return { ...item, error: node.code, node_preflight: node };
    const script = LOGIN_WRAP_SCRIPT.replace('exec "$@"', [
      'case "$2" in /*) team_script=$2 ;; *) team_script="$HOME/$2" ;; esac',
      'exec "$1" --disable-warning=ExperimentalWarning "$team_script" "${@:3}"',
    ].join("\n"));
    const inner = [
      node.path, wslTeamScript(),
      "spawn",
      "--root", guestRoot,
      ...(project.wsl?.linux_bus ? ["--bus", String(project.wsl.linux_bus)] : []),
      "--cwd", workRoot,
      "--role", String(m.id),
      "--group", String(group || ""),
    ];
    const args = ["-d", distro];
    if (user) args.push("-u", user);
    args.push("--cd", workRoot, "--exec", "bash", "-lc", script, "_", ...inner);
    try {
      const { stdout } = await execFileAsync("wsl.exe", args, {
        windowsHide: true,
        timeout: 90_000,
        env: { ...process.env, WSLENV: mergeWslenv(process.env.WSLENV) },
      });
      const json = lastJsonObject(stdout);
      if (!json || json.ok !== true || json.pane_id == null) {
        throw new Error(stdout.trim().slice(-300) || "team_spawn_failed");
      }
      item.pane_id = Number(json.pane_id);
      item.window_id = json.window_id != null ? Number(json.window_id) : null;
      item.tab_label = json.tab_label;
      item.ready = json.ready;
      item.worktree = json.worktree ?? null;
      item.branch = json.branch ?? null;
      item.repo_root = json.repo_root ?? null;
      item.isolation = json.isolation ?? null;
    } catch (err) {
      item.error = String(err?.stderr?.trim() || err?.stdout?.trim() || err?.message || err).slice(-300);
    }
    return item;
  }

  async function spawnMemberTab(project, m, group) {
    const desired = applyPendingAgent(m);
    if (project.control_plane === "mounted" && usesAdapterHost(desired.cli, desired)) {
      return { id: m.id, pane_id: null, window_id: null, adapter_host: true };
    }
    if (isWslProject(project)) {
      if (hasWslDaemonSpawnEndpoint(daemonMetaFor(project)?.url)) {
        try {
          const data = await daemonFetch(project, `/members/${encodeURIComponent(String(m.id))}/spawn`, {
            method: "POST",
            body: { group: String(group || "") },
            timeout: 95_000,
          });
          return {
            id: m.id,
            pane_id: data.pane_id == null ? null : Number(data.pane_id),
            adapter_host: data.pane_id == null && Boolean(data.member),
            window_id: data.window_id != null ? Number(data.window_id) : null,
            member: data.member ?? null,
            worktree: data.member?.worktree ?? null,
            branch: data.member?.branch ?? null,
            repo_root: data.member?.repo_root ?? null,
          };
        } catch (err) {
          if (err?.status === 404) {
            return { id: m.id, pane_id: null, window_id: null, error: "member_not_found" };
          }
          // fall through to the in-distro spawn
        }
      }
      return spawnWslMemberTab(project, m, group);
    }
    const item = { id: m.id, pane_id: null, window_id: null };
    const workRoot = projectWorkRoot(project) || project.root;
    try {
      const args = [
        "--disable-warning=ExperimentalWarning",
        teamScriptPath(),
        "spawn",
        // --root must be the project dir holding .agent-bus/team.json (= project.bus);
        // --cwd is the first source-repo root the member actually works in.
        "--root", String(project.root),
        "--cwd", String(workRoot),
        "--role", String(m.id),
        "--group", String(group || ""),
      ];
      const { stdout } = await execFileAsync(process.execPath, args, {
        cwd: workRoot,
        windowsHide: true,
        timeout: 90_000,
      });
      const json = lastJsonObject(stdout);
      if (!json || json.ok !== true || json.pane_id == null) {
        throw new Error(stdout.trim().slice(-300) || "team_spawn_failed");
      }
      item.pane_id = Number(json.pane_id);
      item.window_id = json.window_id != null ? Number(json.window_id) : null;
      item.pebrel_process_id = json.pebrel_process_id;
      item.pebrel_generation = json.pebrel_generation;
      item.tab_label = json.tab_label;
      item.ready = json.ready;
      item.worktree = json.worktree ?? null;
      item.branch = json.branch ?? null;
      item.repo_root = json.repo_root ?? null;
      item.isolation = json.isolation ?? null;
    } catch (err) {
      item.error = String(err?.message || err).slice(-300);
    }
    return item;
  }

  async function bindMember(project, m, item, { isCoordinator = null, reuse = false } = {}) {
    const desired = reuse ? (item.live_member || m) : applyPendingAgent(m);
    try {
      const body = {
        id: m.id,
        role: m.role,
        cli: desired.cli ?? m.cli,
        model: desired.model || "default",
        mode: desired.mode ?? null,
        effort: desired.effort ?? null,
        launch_kind: reuse ? "reuse" : "fresh",
        adapter_host: item.adapter_host === true,
        pane_id: item.pane_id,
        window_id: item.window_id,
        pebrel_process_id: item.pebrel_process_id,
        pebrel_generation: item.pebrel_generation,
        // Prefer the dynamically assigned slot reported by team.mjs over the
        // static team.json values, so members.branch/repo_root track reality.
        worktree: item.worktree ?? m.worktree ?? null,
        branch: item.branch ?? m.branch ?? null,
        repo_root: item.repo_root ?? m.repo_root ?? null,
        persona: m.persona || "",
        // A freshly bound pane is alive again; clear a prior `offline` marker.
        state: item.pane_id != null ? (item.current_job_id ? "running" : "idle") : undefined,
        is_coordinator: isCoordinator == null ? Boolean(m.is_coordinator) : Boolean(isCoordinator),
      };
      const data = await daemonFetch(project, "/members", { method: "POST", body, timeout: item.adapter_host ? 90000 : 3000 });
      return data?.member || null;
    } catch (err) {
      item.status = err.status;
      item.error = item.error || `members_sync:${String(err?.message || err).slice(0, 120)}`;
      return null;
    }
  }

  const teamControls = new Map();
  const daemonTransitions = new Set();
  const memberMutations = new Map();
  const paneBinds = new Set();

  async function mutateMember(project, memberId, run) {
    const control = teamControls.get(project.id);
    if (control || daemonTransitions.has(project.id)) {
      return { status: 409, body: { ok: false, error: control ? `team_${control.action}_in_progress` : "team_transition_in_progress" } };
    }
    let members = memberMutations.get(project.id);
    if (!members) memberMutations.set(project.id, (members = new Map()));
    const previous = members.get(memberId);
    const task = Promise.resolve(previous).catch(() => {}).then(run);
    members.set(memberId, task);
    try { return await task; } finally {
      if (members.get(memberId) === task) members.delete(memberId);
      if (members.size === 0) memberMutations.delete(project.id);
    }
  }
  // Retain panes whose binding or closure failed so an operator can retry safely.
  const pendingTeamPanes = new Map();

  function isTeamCoordinator(member) {
    return Boolean(member?.is_coordinator) || member?.id === "lead" || /^(?:ceo|主控)$/i.test(String(member?.role || ""));
  }

  function rememberTeamPanes(projectId, panes) {
    if (panes.size) pendingTeamPanes.set(projectId, panes);
    else pendingTeamPanes.delete(projectId);
  }

  async function launchMembers(project, team, { spawnCoordinator, coordinatorPaneId, allowImplicitCoordinator, existingMembers }) {
    const members = Array.isArray(team?.members) ? team.members : [];
    const results = [];
    const group = String(project.group || project.name || path.basename(project.root) || "").trim();
    const existingById = new Map(existingMembers.map((m) => [m.id, m]));
    const pending = pendingTeamPanes.get(project.id) || new Map();
    const pendingById = new Map([...pending.values()].map((m) => [m.id, m]));
    const coordinator = { bound: false, pane_id: null, spawned: false };

    function locateSeatPane(record) {
      if (record?.pane_id == null) return null;
      const live = detectActiveAgentPane({ runCli, paneId: record.pane_id, windowId: record.window_id });
      return samePaneBinding(record, live) ? live : null;
    }

    async function launchSeat(member, isCoordinator = false) {
      const registered = existingById.get(member.id);
      if (registered?.rpc && memberRecordIsOnline(registered)) return { item: registered, bound: true, spawned: false };
      const registeredPane = locateSeatPane(registered);
      if (registeredPane && memberRecordIsOnline(registered)) {
        pending.delete(registered.pane_id);
        return { item: { id: member.id, ...registeredPane }, bound: true, spawned: false };
      }

      const retained = pendingById.get(member.id);
      const retainedPane = retained?.pane_id === registered?.pane_id ? registeredPane : locateSeatPane(retained);
      if (retained && !retainedPane) pending.delete(retained.pane_id);
      const desiredMember = applyPendingAgent(member);
      const headless = project.control_plane === 'mounted' && usesAdapterHost(desiredMember.cli, desiredMember);
      // A still-reusable real pane keeps its live binding: a staged CLI whose
      // channel is adapter-hosted must not preempt reuse on this start.
      const pane = retainedPane || registeredPane || null;
      const candidate = retainedPane ? retained : registered;
      if (pane && isCoordinator && !spawnCoordinator && !coordinatorCwdMatches(pane, project, team, existingMembers)) {
        return { item: { id: member.id, pane_id: null, skipped: "coordinator_pane_cwd_mismatch" }, bound: false, spawned: false };
      }
      let item;
      let spawned = false;
      if (pane) {
        // Reused panes keep the real live Agent config from the daemon/roster.
        const liveMember = registered || member;
        item = { ...candidate, ...pane, id: member.id, error: undefined, current_job_id: registered?.current_job_id,
          live_member: { cli: liveMember.cli, model: liveMember.model, mode: liveMember.mode ?? null, effort: liveMember.effort ?? null } };
      } else {
        if (isCoordinator && !spawnCoordinator && !headless) {
          if (!allowImplicitCoordinator && coordinatorPaneId == null) {
            const item = { id: member.id, pane_id: null, window_id: null, skipped: "coordinator_not_requested" };
            return { item, bound: false, spawned: false };
          }
          const envPane = Number(process.env.ORCH_COORDINATOR_PANE);
          const hint = coordinatorPaneId ?? (Number.isSafeInteger(envPane) && envPane > 0 ? envPane : null);
          const found = detectActiveAgentPane({ runCli, paneId: hint });
          if (found.error || !coordinatorCwdMatches(found, project, team, existingMembers)) {
            const skipped = found.error ? `coordinator_${found.error}` : "coordinator_pane_cwd_mismatch";
            return { item: { id: member.id, pane_id: null, skipped }, bound: false, spawned: false };
          }
          const result = await bindVerifiedPane(project, member.id, found, { checkCwd: true });
          return {
            item: { id: member.id, pane_id: result.body.ok ? found.pane_id : null, ...(result.body.ok
              ? { window_id: found.window_id } : { skipped: result.body.error }) },
            bound: result.body.ok, spawned: false,
          };
        } else {
          item = await spawnMemberTab(project, member, group);
          spawned = item.pane_id != null || item.adapter_host === true;
        }
      }
      const saved = item.member || ((item.pane_id != null || item.adapter_host) &&
        await bindMember(project, member, item, { isCoordinator, reuse: Boolean(pane) }));
      if (saved) pending.delete(item.pane_id);
      else if (item.pane_id != null && item.status !== 409) pending.set(item.pane_id, { ...item, is_coordinator: isCoordinator });
      rememberTeamPanes(project.id, pending);
      return { item, bound: Boolean(saved), spawned };
    }

    const lead = members.find(isTeamCoordinator);
    if (lead) {
      const { item, bound, spawned } = await launchSeat(lead, true);
      coordinator.bound = bound;
      coordinator.spawned = spawned;
      coordinator.pane_id = item.pane_id;
      results.push(item);
    }

    for (const m of members) {
      if (isTeamCoordinator(m) || isApproverId(m, m.id)) continue;
      if (m.on_leave === true) {
        results.push({ id: m.id, pane_id: null, window_id: null, skipped: "on_leave" });
        continue;
      }
      const { item } = await launchSeat(m);
      results.push(item);
    }
    rememberTeamPanes(project.id, pending);
    return { members: results, coordinator };
  }

  async function bindVerifiedPane(project, memberId, pane, { checkCwd = false } = {}) {
    const { pane_id, window_id, pebrel_process_id, pebrel_generation } = pane;
    const key = `${pebrel_process_id}:${pebrel_generation}:${pane_id}`;
    const conflict = { status: 409, body: { ok: false, error: "pane_already_bound" } };
    if (paneBinds.has(key)) return conflict;
    paneBinds.add(key);
    try {
      const foreign = registry.projects.filter((other) => other.id !== project.id && daemonMetaFor(other) &&
        (project.control_plane !== "mounted" || other.control_plane !== "mounted"));
      const membersByProject = await Promise.all(foreign.map((other) => daemonFetch(other, "/members", { timeout: 1000 }).catch(() => null)));
      if (membersByProject.some((data) => data?.members?.some((member) => member.pane_id === pane_id &&
          (!member.pebrel_generation || (member.pebrel_generation === pebrel_generation && member.pebrel_process_id === pebrel_process_id))))) {
        return conflict;
      }
      const data = await daemonFetch(project, `/members/${encodeURIComponent(memberId)}/bind`, {
        method: "POST", body: { pane_id, window_id, pebrel_process_id, pebrel_generation,
          ...(checkCwd ? { cwd: pane.cwd } : {}) }, timeout: 5000,
      });
      return { status: 200, body: { ...data, pane_id, window_id } };
    } catch (error) {
      if (error.upstream && [404, 409, 503].includes(error.status)) return { status: error.status, body: error.upstream };
      return { status: 503, body: { ok: false, error: "daemon_unavailable", retryable: true } };
    } finally { paneBinds.delete(key); }
  }

  async function bindMemberToPane(project, memberId, { paneId, windowId }) {
    const pane = detectActiveAgentPane({ runCli, paneId, windowId });
    if (pane.error) return { status: pane.status, body: { ok: false, error: pane.error } };
    return bindVerifiedPane(project, memberId, pane);
  }

  // ---- single-member restart (P59) ----
  // Per-project in-flight guard so a double click cannot spawn two tabs for one seat.
  const memberRestartsInFlight = new Map(); // projectId -> Set(memberId)

  function memberRecordIsOnline(rec) {
    if (!rec || (rec.pane_id == null && !rec.rpc)) return false;
    return String(rec.state || "").toLowerCase() !== "offline";
  }

  function isApproverId(member, memberId) {
    return memberId === "approver" || member?.is_approver === true;
  }

  async function restartMember(project, memberId) {
    const team = readJsonSafe(path.join(project.bus, "team.json"), null);
    const teamMembers = Array.isArray(team?.members) ? team.members : [];
    const teamMember = teamMembers.find((m) => m && m.id === memberId) || null;
    let daemonMember = null;
    try {
      const data = await daemonFetch(project, "/members", { timeout: 2500 });
      daemonMember = (data.members || []).find((m) => m && m.id === memberId) || null;
    } catch {}
    if (!teamMember && !daemonMember) {
      return { status: 404, body: { ok: false, error: "member_not_found" } };
    }

    // Idempotent: a member whose pane is still bound is already online.
    const live = daemonMember || teamMember;
    if (memberRecordIsOnline(live)) {
      return { status: 200, body: { ok: true, restarted: false, skipped: "online", member: live } };
    }

    const teamControl = teamControls.get(project.id);
    if (teamControl) {
      return { status: 409, body: { ok: false, error: `team_${teamControl.action}_in_progress` } };
    }
    let inflight = memberRestartsInFlight.get(project.id);
    if (!inflight) {
      inflight = new Set();
      memberRestartsInFlight.set(project.id, inflight);
    }
    if (inflight.has(memberId)) {
      return { status: 409, body: { ok: false, error: "restart_in_progress" } };
    }
    inflight.add(memberId);
    try {
      if (isApproverId(teamMember, memberId)) {
        return { status: 409, body: { ok: false, error: "approval_engine_has_no_pane" } };
      }

      if (daemonMember) await setResidentLifecycle(project, { member_id: memberId });
      const target =
        teamMember ||
        {
          id: memberId,
          role: daemonMember?.role || memberId,
          cli: daemonMember?.cli || getDefaultCliValue("member_cli"),
          model: daemonMember?.model || "default",
          persona: daemonMember?.persona || "",
          is_coordinator: Boolean(daemonMember?.is_coordinator),
        };
      // Clear stale delivered notifications so restarting a member does not auto-send old inbox wakes.
      try {
        const inbox = await daemonFetch(project, `/inbox/${encodeURIComponent(memberId)}`, { timeout: 2500 });
        for (const msg of Array.isArray(inbox?.messages) ? inbox.messages : []) {
          if (msg?.id && msg.status === "delivered") {
            await daemonFetch(project, `/messages/${encodeURIComponent(msg.id)}/ack`, {
              method: "POST",
              body: { by: memberId },
              timeout: 2000,
            }).catch(() => {});
          }
        }
      } catch {}
      // Bringing a member on leave back to work clears on_leave in team.json.
      if (teamMember?.on_leave === true) {
        mutateProjectTeam(project, (doc) => {
          const hit = (doc.members || []).find((m) => m && m.id === memberId);
          if (hit) delete hit.on_leave;
        });
      }
      const group = String(project.group || team?.group || project.name || path.basename(project.root) || "").trim();
      const item = await spawnMemberTab(project, target, group);
      if (item.pane_id == null && !item.adapter_host) {
        return {
          status: 502,
          body: { ok: false, error: "restart_failed", detail: String(item.error || "spawn_failed").slice(0, 300) },
        };
      }
      const saved = item.member || await bindMember(project, target, item, { reuse: false });
      if (!saved && item.adapter_host) return { status: 502, body: { ok: false, error: item.error || 'adapter_start_failed' } };
      const member = saved || { ...target, pane_id: item.pane_id, window_id: item.window_id, state: "idle" };
      return {
        status: 200,
        body: { ok: true, restarted: true, skipped: false, member, pane_id: item.pane_id },
      };
    } finally {
      inflight.delete(memberId);
      if (inflight.size === 0) memberRestartsInFlight.delete(project.id);
    }
  }

  // ---- single-member stop (P15) ----
  // The roster stays in team.json; only the daemon's runtime row changes
  // (pane cleared, jobs requeued, state offline), so restart can bring it back.
  const memberStopsInFlight = new Map(); // projectId -> Set(memberId)

  function mutateProjectTeam(project, mutator) {
    const teamPath = path.join(project.bus, "team.json");
    const doc = readJsonSafe(teamPath, null);
    if (!doc || !Array.isArray(doc.members)) return null;
    mutator(doc);
    doc.updated_at = new Date().toISOString();
    writeJsonAtomic(teamPath, doc);
    return doc;
  }

  async function closeStoppedMemberPane(paneId, windowId, cli) {
    const exit = getTuiCommand(cli, "exit");
    if (exit) {
      try {
        const sendArgs = ["pane", "send", String(paneId), exit];
        if (windowId != null) sendArgs.push("--window", String(windowId));
        runCli(sendArgs, 3000);
      } catch {}
      await sleep(500);
    }
    const keyArgs = ["ctl", "send-key", "--pane", String(paneId), "--key", "c", "--control"];
    if (windowId != null) keyArgs.push("--window", String(windowId));
    for (let i = 0; i < 2; i += 1) {
      try {
        const kr = runCli(keyArgs, 3000);
        if (/does not exist/i.test(String(kr?.error || ""))) return { closed: true };
      } catch {}
      await sleep(250);
    }
    // 2. Force-close pane so busy interactive CLIs (qoder/agy) never block off-duty/dismiss.
    const forceArgs = ["pane", "close", String(paneId), "--force"];
    if (windowId != null) forceArgs.push("--window", String(windowId));
    let r = null;
    try {
      r = runCli(forceArgs, 6000);
    } catch (err) {
      r = { ok: false, error: String(err?.message || err) };
    }
    if (r?.ok) return { closed: true };
    const firstErr = String(r?.error || "");
    if (/does not exist/i.test(firstErr)) return { closed: true };
    if (/unexpected argument|unknown|unrecognized/i.test(firstErr)) {
      const plainArgs = ["pane", "close", String(paneId)];
      if (windowId != null) plainArgs.push("--window", String(windowId));
      try {
        r = runCli(plainArgs, 6000);
      } catch (err) {
        r = { ok: false, error: String(err?.message || err) };
      }
      if (r?.ok) return { closed: true };
      if (/does not exist/i.test(String(r?.error || ""))) return { closed: true };
    }
    return { closed: false, error: String(r?.error || "pane_close_failed").slice(0, 200) };
  }

  async function stopMember(project, memberId, switching = false) {
    const team = readJsonSafe(path.join(project.bus, "team.json"), null);
    const teamMembers = Array.isArray(team?.members) ? team.members : [];
    const teamMember = teamMembers.find((m) => m && m.id === memberId) || null;
    let daemonMember = null;
    try {
      const data = await daemonFetch(project, "/members", { timeout: 2500 });
      daemonMember = (data.members || []).find((m) => m && m.id === memberId) || null;
    } catch {}
    if (!teamMember && !daemonMember) {
      return { status: 404, body: { ok: false, error: "member_not_found" } };
    }
    const live = daemonMember || teamMember;
    if (!switching && !live?.rpc && (live?.is_coordinator === true || memberId === 'lead')) {
      return { status: 409, body: { ok: false, error: "coordinator_protected" } };
    }
    if (isApproverId(teamMember, memberId) || isApproverId(daemonMember, memberId)) {
      return { status: 409, body: { ok: false, error: "approver_protected" } };
    }
    const teamControl = teamControls.get(project.id);
    if (teamControl) {
      return { status: 409, body: { ok: false, error: `team_${teamControl.action}_in_progress` } };
    }
    let inflight = memberStopsInFlight.get(project.id);
    if (!inflight) {
      inflight = new Set();
      memberStopsInFlight.set(project.id, inflight);
    }
    if (inflight.has(memberId)) {
      return { status: 409, body: { ok: false, error: "stop_in_progress" } };
    }
    inflight.add(memberId);
    try {
      let data;
      try {
        data = await daemonFetch(project, `/members/${encodeURIComponent(memberId)}/stop`, {
          method: 'POST', body: { switch_channel: switching },
          timeout: 10_000,
        });
      } catch (err) {
        if (err?.status === 409 && err?.upstream) {
          return { status: 409, body: err.upstream };
        }
        if (err?.status === 404) {
          return { status: 404, body: { ok: false, error: "member_not_found" } };
        }
        if (err?.code === "daemon_unreachable") {
          return { status: 502, body: { ok: false, error: "daemon_unreachable" } };
        }
        return {
          status: 502,
          body: {
            ok: false,
            error: "stop_failed",
            detail: String(err?.message || err).slice(0, 300),
          },
        };
      }
      if (data?.stopped === false) {
        return {
          status: 200,
          body: { ok: true, stopped: false, skipped: "offline", member: data.member, requeued_jobs: [] },
        };
      }
      const previous = data?.previous_binding ?? daemonMember;
      const paneId = Number(previous?.pane_id);
      const windowId = Number(previous?.window_id);
      let paneClosed = null;
      let warning = null;
      if (Number.isInteger(paneId) && paneId > 0) {
        const closed = await closeStoppedMemberPane(
          paneId,
          Number.isInteger(windowId) && windowId > 0 ? windowId : null,
          live?.cli,
        );
        paneClosed = closed.closed;
        // The runtime transition already succeeded; a stuck pane is a warning,
        // never a reason to report the stop as failed.
        if (!closed.closed) warning = `pane_close_failed: ${closed.error || "unknown"}`;
      }
      return {
        status: 200,
        body: {
          ok: true,
          stopped: data?.stopped !== false,
          skipped: false,
          member: data?.member ?? null,
          requeued_jobs: Array.isArray(data?.requeued_jobs) ? data.requeued_jobs : [],
          pane_closed: paneClosed,
          ...(warning ? { warning } : {}),
        },
      };
    } finally {
      inflight.delete(memberId);
      if (inflight.size === 0) memberStopsInFlight.delete(project.id);
    }
  }

  // ---- single-member leave ("放假": stop + persist on_leave: true in team.json) ----
  async function leaveMember(project, memberId) {
    const stopRes = await stopMember(project, memberId);
    if (stopRes.status >= 400) return stopRes;
    mutateProjectTeam(project, (doc) => {
      const hit = (doc.members || []).find((m) => m && m.id === memberId);
      if (hit) hit.on_leave = true;
    });
    return {
      status: 200,
      body: { ...stopRes.body, on_leave: true },
    };
  }

  // ---- single-member dismiss ----
  async function dismissMember(project, memberId) {
    const unavailable = { status: 503, body: { ok: false, error: "daemon_unavailable", retryable: true } };
    const notFound = { status: 404, body: { ok: false, error: "member_not_found" } };
    const busy = memberRestartsInFlight.get(project.id)?.has(memberId) || memberStopsInFlight.get(project.id)?.has(memberId);
    if (busy) return { status: 409, body: { ok: false, error: "member_control_in_progress" } };
    const rosterMember = (team) => team?.members.find((member) => member?.id === memberId);
    const protectedError = (team, live) => memberProtection(memberId, rosterMember(team), live);
    const conflict = (error) => ({ status: 409, body: { ok: false, error } });
    const success = (daemon_offline, data = {}) => ({
      status: 200, body: {
        ok: true, dismissed: true, member_id: memberId, daemon_offline,
        requeued_jobs: data.requeued_jobs || [], pane_closed: data.pane_closed ?? null,
        ...(data.warning ? { warning: data.warning } : {}),
      },
    });

    const { team } = readRoster(project.bus);
    const protectedSeat = protectedError(team);
    if (protectedSeat) return conflict(protectedSeat);
    let members;
    try {
      ({ members } = await daemonFetch(project, "/members", { timeout: 2500 }));
      if (!Array.isArray(members)) return unavailable;
    } catch (error) {
      if (error.status || !offlineDaemonConfirmed(project)) return unavailable;
      const current = readRoster(project.bus).team;
      if (!current) return { status: 503, body: { ok: false, error: "roster_unavailable", retryable: true } };
      const protection = protectedError(current);
      if (protection) return conflict(protection);
      if (!rosterMember(current)) return notFound;
      writeJsonAtomic(path.join(project.bus, "team.json"), dismissFromRoster(current, memberId), 0o644);
      publishDaemonEvent(project, {
        seq: null, kind: "member.removed", entity_type: "member", entity_id: memberId,
        payload: { member_id: memberId, source: "local", daemon_offline: true }, created_at: nowIso(),
      }, true);
      return success(true);
    }
    const live = members.find((member) => member.id === memberId);
    const protection = protectedError(team, live);
    if (protection) return conflict(protection);
    try {
      const removed = await daemonFetch(project, `/members/${encodeURIComponent(memberId)}/dismiss`, {
        method: "POST", timeout: 15_000,
      });
      return success(false, removed);
    } catch (error) {
      if (error.status === 404 && error.upstream?.error === "member_not_found") {
        const current = readRoster(project.bus).team;
        return (live || rosterMember(team)) && !rosterMember(current) ? success(false) : notFound;
      }
      if (error.status === 409 && error.upstream) return { status: 409, body: error.upstream };
      return unavailable;
    }
  }

  // Cross-OS PID safety (§3.4): a Linux PID is meaningless to process.kill on
  // Windows, so WSL daemons are stopped via /admin/shutdown, then a guarded
  // `kill -TERM` executed inside the distro that re-checks /proc/<pid>/cmdline.
  function wslGuestCommand(project, script, ...positional) {
    const distro = String(project?.wsl?.distro || "");
    if (!distro) return null;
    const args = ["-d", distro];
    if (project.wsl?.user) args.push("-u", String(project.wsl.user));
    args.push("--exec", "sh", "-c", script, "_", ...positional.map(String));
    return args;
  }

  function wslProcessAlive(project, pid) {
    const args = wslGuestCommand(project, 'kill -0 "$1" 2>/dev/null && echo alive || echo dead', pid);
    if (!args) return false;
    try {
      const r = spawnSync("wsl.exe", args, { encoding: "utf8", windowsHide: true, timeout: 5000 });
      return String(r.stdout || "").includes("alive");
    } catch {
      return false;
    }
  }

  function wslTerminatePid(project, pid) {
    const args = wslGuestCommand(
      project,
      'grep -q orch-daemon.mjs "/proc/$1/cmdline" 2>/dev/null && kill -TERM "$1" 2>/dev/null; exit 0',
      pid,
    );
    if (!args) return;
    try {
      spawnSync("wsl.exe", args, { stdio: "ignore", windowsHide: true, timeout: 5000 });
    } catch {}
  }

  async function stopWslProjectDaemon(project) {
    const meta = daemonMetaFor(project);
    const entry = findDaemonEntry(project.id);
    const pid = meta?.pid || entry?.pid || null;
    let shutdownAccepted = false;
    if (meta?.url) {
      try {
        await daemonFetch(project, "/admin/shutdown", { method: "POST", timeout: 3000 });
        shutdownAccepted = true;
      } catch {}
    }
    if (!pid && !shutdownAccepted) return { stopped: false, reason: "no_daemon_pid", runtime: "wsl" };
    let alive = Boolean(pid);
    if (pid) {
      const deadline = Date.now() + 5000;
      while (Date.now() < deadline) {
        await sleep(200);
        if (!wslProcessAlive(project, pid)) {
          alive = false;
          break;
        }
      }
      if (alive) {
        wslTerminatePid(project, pid);
        await sleep(200);
        if (wslProcessAlive(project, pid)) {
          return { stopped: false, reason: "daemon_still_running", runtime: "wsl" };
        }
      }
    }
    removeWslBeaconFile(findBeaconForProject(project));
    registry.daemons = registry.daemons.filter((d) => d.project_id !== project.id);
    saveRegistry();
    dropUpstream(project.id);
    summaryCache.delete(project.id);
    scheduleProjectsPush();
    return { stopped: true, runtime: "wsl" };
  }

  const WSL_HOST_TOLERATED_STOP_ERRORS = new Set([
    "wsl_host_unreachable",
    "wsl_host_start_timeout",
  ]);

  function wslHostStopErrorCode(error) {
    if (typeof error?.code === "string" && WSL_HOST_TOLERATED_STOP_ERRORS.has(error.code)) {
      return error.code;
    }
    if (typeof error?.message === "string" && WSL_HOST_TOLERATED_STOP_ERRORS.has(error.message)) {
      return error.message;
    }
    if (typeof error?.code === "number" && error.code !== 0) {
      const last = String(error?.stderr ?? "").trim().split(/\r?\n/).at(-1)?.trim();
      if (last && WSL_HOST_TOLERATED_STOP_ERRORS.has(last)) return last;
    }
    return null;
  }

  async function stopProjectDaemon(project, { allowWslHostFailure = false } = {}) {
    if (mounts.get(project.id) || project.control_plane === "mounted") {
      dropUpstream(project.id);
      if (isWslProject(project)) {
        try {
          await wslHosts.unmount(project);
        } catch (error) {
          const reason = wslHostStopErrorCode(error);
          logHubError("stop_failed", project.id, error, { degraded: Boolean(allowWslHostFailure && reason) });
          if (!allowWslHostFailure || !reason) throw error;
          if (findDaemonEntry(project.id)) {
            upsertDaemonEntry({
              project_id: project.id,
              status: "degraded",
              offline_reason: reason,
            });
          }
          summaryCache.delete(project.id);
          scheduleProjectsPush();
          return { stopped: false, mounted: true, runtime: "wsl", degraded: true, reason };
        }
      } else {
        await mounts.unmount(project.id);
      }
      delete project.control_plane;
      registry.daemons = registry.daemons.filter((entry) => entry.project_id !== project.id);
      saveRegistry();
      summaryCache.delete(project.id);
      scheduleProjectsPush();
      return { stopped: true, mounted: true };
    }
    if (isWslProject(project)) return stopWslProjectDaemon(project);
    const meta = readDaemonMeta(project.bus);
    const entry = findDaemonEntry(project.id);
    const pid = meta?.pid || entry?.pid;
    if (!pid) {
      if (entry) {
        registry.daemons = registry.daemons.filter((d) => d.project_id !== project.id);
        saveRegistry();
        dropUpstream(project.id);
        scheduleProjectsPush();
      }
      return { stopped: false, reason: "no_daemon_pid" };
    }
    // Graceful first: ask the daemon to shut down over HTTP, which flushes
    // companion scripts and the SQLite WAL before exiting 0. Do NOT follow with
    // SIGTERM on Windows: process.kill(pid, "SIGTERM") maps to TerminateProcess
    // there and would hard-kill the daemon mid-shutdown (exit 1, scripts left
    // running). Only force-kill after the graceful window elapses.
    try {
      await daemonFetch(project, "/admin/shutdown", { method: "POST", timeout: 3000 });
    } catch {}
    if (process.platform !== "win32") {
      try {
        process.kill(pid, "SIGTERM");
      } catch {}
    }
    const deadline = Date.now() + 8000;
    let alive = true;
    while (Date.now() < deadline) {
      await sleep(200);
      try {
        process.kill(pid, 0);
      } catch {
        alive = false;
        break;
      }
    }
    if (alive) {
      killTree(pid, true);
      const url = daemonHealthUrl(project);
      const response = url ? await fetch(url, { signal: AbortSignal.timeout(1500) }).catch(() => null) : null;
      if (response?.ok) return { stopped: false, reason: "daemon_still_running" };
    }
    registry.daemons = registry.daemons.filter((d) => d.project_id !== project.id);
    saveRegistry();
    dropUpstream(project.id);
    summaryCache.delete(project.id);
    scheduleProjectsPush();
    return { stopped: true };
  }

  async function setResidentLifecycle(project, body) {
    try {
      await daemonFetch(project, "/recovery/resident/lifecycle", { method: "PUT", body, timeout: 100_000 });
    } catch (err) {
      if (err?.status !== 404) throw err;
      // Older federated daemons have no resident recovery to coordinate.
    }
  }

  async function startTeam(project, body, { local }) {
    if (typeof body.group === "string" && body.group.trim()) {
      project.group = body.group.trim();
      const teamPath = path.join(project.bus, "team.json");
      const onDisk = readJsonSafe(teamPath, null);
      if (isPlainObject(onDisk)) {
        writeJsonAtomic(teamPath, { ...onDisk, group: project.group, updated_at: nowIso() }, 0o644);
      }
      saveRegistry();
    }
    const daemon = await startProjectDaemon(project);
    await setResidentLifecycle(project, { paused: true });
    try {
      // Reload bindings after any in-flight recovery has settled.
      const { members: existingMembers } = await daemonFetch(project, "/members", { timeout: 2500 });
      if (!Array.isArray(existingMembers)) {
        throw Object.assign(new Error("team_members_unavailable"), { status: 502 });
      }
      const paneId = Number(body.coordinator_pane_id);
      const coordinatorPaneId = Number.isInteger(paneId) && paneId > 0 ? paneId : null;
      const { team } = readTeamFile(project.bus);
      const launched = await launchMembers(project, team, {
        spawnCoordinator: body.spawn_coordinator === true || (!local && coordinatorPaneId == null && body.spawn_coordinator !== false),
        coordinatorPaneId,
        allowImplicitCoordinator: local,
        existingMembers,
      });
      return { ok: true, daemon, ...launched };
    } finally {
      await setResidentLifecycle(project, { paused: false });
    }
  }

  async function stopTeam(project) {
    const pending = pendingTeamPanes.get(project.id) || new Map();
    const { offline } = await collectDisbandMembers(project);
    if (offline) {
      if (findDaemonEntry(project.id)?.status === "online" || pending.size) {
        throw Object.assign(new Error("team_members_unavailable"), { status: 502 });
      }
      return { ok: true, stopped: false };
    }
    // Stop recording crashes before closing panes. An in-flight recovery must settle before the roster is read.
    await setResidentLifecycle(project, { paused: true, cancel: true });
    const { members } = await daemonFetch(project, "/members", { timeout: 2500 });
    if (!Array.isArray(members)) throw Object.assign(new Error("team_members_unavailable"), { status: 502 });
    const bound = [...members, ...pending.values()].filter((m) => m.pane_id != null);
    const protectedPanes = new Set(bound.filter(isTeamCoordinator).map((m) => m.pane_id));
    const targets = new Map(bound.filter((m) => !protectedPanes.has(m.pane_id)).map((m) => [m.pane_id, m]));
    const closed = [];
    const errors = [];
    await Promise.all([...targets].map(async ([paneId, member]) => {
      const outcome = await closeStoppedMemberPane(paneId, member.window_id, member.cli);
      if (outcome.closed) {
        closed.push(paneId);
        pending.delete(paneId);
      } else {
        errors.push({ pane_id: paneId, error: outcome.error });
        pending.set(paneId, member);
      }
    }));
    rememberTeamPanes(project.id, pending);

    // Clear bindings and requeue work only for panes that have been released.
    // SQLite updates must complete before shutdown, even on a partial close.
    const released = await daemonFetch(project, "/members/stop-team", {
      method: "POST",
      body: { closed_pane_ids: [...closed, ...protectedPanes] },
      timeout: 10_000,
    });
    const panes = { closed, errors, remaining: released.remaining };
    if (errors.length || released.remaining.length) {
      return { ok: false, stopped: false, partial: true, error: "team_pane_close_incomplete", panes };
    }
    const daemon = await stopProjectDaemon(project);
    if (!daemon.stopped && daemon.reason === "daemon_still_running") {
      return { ok: false, stopped: false, partial: true, error: "daemon_stop_failed", panes };
    }
    pendingTeamPanes.delete(project.id);
    return { ok: true, stopped: daemon.stopped, panes, requeued_jobs: released.requeued_jobs };
  }

  async function controlTeam(project, action, body, request) {
    const current = teamControls.get(project.id);
    if (current) {
      if (current.action === action) return current.promise;
      throw Object.assign(new Error(`team_${current.action}_in_progress`), { status: 409 });
    }
    if (daemonTransitions.has(project.id) || memberRestartsInFlight.has(project.id) || memberStopsInFlight.has(project.id) || memberMutations.has(project.id)) {
      throw Object.assign(new Error("team_member_control_in_progress"), { status: 409 });
    }
    const promise = Promise.resolve().then(() => action === "start" ? startTeam(project, body, request) : stopTeam(project));
    teamControls.set(project.id, { action, promise });
    try {
      const result = await promise;
      if (result?.ok === false) {
        const memberErrors = Array.isArray(result.members)
          ? result.members.map((item) => item?.error).filter(Boolean)
          : Array.isArray(result.panes?.errors) ? result.panes.errors.map((item) => item?.error).filter(Boolean) : [];
        logHubError(action === "start" ? "start_failed" : "stop_failed", project.id,
          Object.assign(new Error(String(result.error || `team_${action}_failed`)), {
            code: String(result.error || `team_${action}_failed`), errors: memberErrors,
          }));
      }
      return result;
    } catch (error) {
      logHubError(action === "start" ? "start_failed" : "stop_failed", project.id, error);
      throw error;
    } finally {
      teamControls.delete(project.id);
      summaryCache.delete(project.id);
      scheduleProjectsPush();
    }
  }

  // ---- disband orchestration: archive -> stop daemon -> reclaim panes -> drop registry ----
  function archiveTeamOnDisband(project) {
    const teamPath = path.join(project.bus, "team.json");
    if (!fs.existsSync(teamPath)) return { status: "skipped", reason: "team_json_missing" };
    try {
      const ts = nowIso().replace(/[-:]/g, "").replace(/\.\d+Z$/, "Z");
      const dest = path.join(registryDir, "archive", `${project.id}-${ts}.json`);
      fs.mkdirSync(path.dirname(dest), { recursive: true });
      fs.copyFileSync(teamPath, dest);
      return { status: "done", path: dest };
    } catch (err) {
      return { status: "error", error: String(err?.message || err).slice(0, 300) };
    }
  }

  // §3.4 disband: WSL teams archive the LIVE roster from GET /team (the 9P view can
  // be stale), falling back to the on-disk copy only when the daemon is unreachable.
  async function archiveWslTeamOnDisband(project) {
    let team = null;
    try {
      const data = await daemonFetch(project, "/team", { timeout: 5000 });
      if (data?.team && typeof data.team === "object") team = data.team;
    } catch {}
    if (!team) return archiveTeamOnDisband(project);
    try {
      const ts = nowIso().replace(/[-:]/g, "").replace(/\.\d+Z$/, "Z");
      const dest = path.join(registryDir, "archive", `${project.id}-${ts}.json`);
      fs.mkdirSync(path.dirname(dest), { recursive: true });
      fs.writeFileSync(dest, JSON.stringify(team, null, 2), { mode: 0o600 });
      return { status: "done", path: dest, source: "daemon" };
    } catch (err) {
      return { status: "error", error: String(err?.message || err).slice(0, 300) };
    }
  }

  // A Windows `fs.rmSync` over 9P is slow and can follow reparse points, so the WSL
  // bus is removed by a guarded in-distro script that re-checks lstat + realpath.
  function deleteWslProjectBus(project) {
    const linuxBus = String(project.wsl?.linux_bus || "");
    const distro = String(project.wsl?.distro || "");
    const refuse = (reason) => ({ status: "skipped", reason, path: linuxBus });
    if (!linuxBus.startsWith("/") || !distro) return refuse("unsafe_path");
    if (linuxBus.replace(/\/+$/, "").endsWith("/") || linuxBus.includes("..")) return refuse("unsafe_path");
    const script = [
      'const fs = require("fs"), p = require("path");',
      "const t = process.argv[1];",
      'if (p.basename(t) !== ".agent-bus" || p.dirname(t) === "/") { console.log(JSON.stringify({ status: "skipped", reason: "bad_location" })); process.exit(0); }',
      "let st; try { st = fs.lstatSync(t); } catch (e) {",
      '  if (e.code === "ENOENT") { console.log(JSON.stringify({ status: "done", missing: true })); process.exit(0); }',
      '  console.log(JSON.stringify({ status: "error", error: String(e.message) })); process.exit(0);',
      "}",
      'if (st.isSymbolicLink()) { console.log(JSON.stringify({ status: "skipped", reason: "symlink" })); process.exit(0); }',
      "const real = fs.realpathSync(t);",
      'if (real !== t) { console.log(JSON.stringify({ status: "skipped", reason: "realpath_mismatch" })); process.exit(0); }',
      'try { fs.rmSync(t, { recursive: true, force: true }); console.log(JSON.stringify({ status: "done", path: t })); }',
      'catch (e) { console.log(JSON.stringify({ status: "error", error: String(e.message) })); }',
    ].join("\n");
    const args = ["-d", distro];
    if (project.wsl?.user) args.push("-u", String(project.wsl.user));
    args.push("--exec", "node", "--disable-warning=ExperimentalWarning", "-e", script, linuxBus);
    try {
      const r = spawnSync("wsl.exe", args, { encoding: "utf8", windowsHide: true, timeout: 15000 });
      const line = String(r.stdout || "").trim().split("\n").filter(Boolean).pop();
      const parsed = line ? JSON.parse(line) : null;
      return parsed ? { ...parsed, path: parsed.path || linuxBus } : { status: "error", path: linuxBus, error: "no_output" };
    } catch (err) {
      return { status: "error", path: linuxBus, error: String(err?.message || err).slice(0, 300) };
    }
  }

  // Coordinator/lead panes stay alive: they are the user's own session, not worker tabs.
  function isDisbandPaneProtected(member) {
    if (!member) return true;
    if (member.is_coordinator) return true;
    const id = String(member.id || "");
    if (id === "lead" || id === "pm") return true;
    return /^(?:ceo|主控)$/i.test(String(member.role || ""));
  }

  async function collectDisbandMembers(project) {
    const meta = daemonMetaFor(project);
    if (!meta?.url || !meta?.token) return { members: [], offline: true };
    try {
      const data = await daemonFetch(project, "/members");
      return { members: Array.isArray(data?.members) ? data.members : [], offline: false };
    } catch {
      return { members: [], offline: true };
    }
  }

  async function closeDisbandPanes(targets) {
    const closed = [];
    const alreadyClosed = [];
    const errors = [];
    if (targets.length === 0) return { closed, alreadyClosed, errors };
    for (const t of targets) {
      const args = ["ctl", "send-key", "--pane", String(t.pane_id), "--key", "c", "--control"];
      if (t.window_id != null) args.push("--window", String(t.window_id));
      try {
        runCli(args, 4000);
      } catch {}
    }
    await sleep(700);
    for (const t of targets) {
      const args = ["pane", "close", String(t.pane_id)];
      if (t.window_id != null) args.push("--window", String(t.window_id));
      let r = null;
      try {
        r = runCli(args, 6000);
      } catch (err) {
        r = { ok: false, error: String(err?.message || err) };
      }
      if (r?.ok) {
        closed.push(t.pane_id);
        continue;
      }
      const err = String(r?.error || "pane_close_failed");
      if (/does not exist/i.test(err)) alreadyClosed.push(t.pane_id);
      else errors.push({ pane_id: t.pane_id, error: err.slice(0, 200) });
    }
    await sleep(900);
    return { closed, alreadyClosed, errors };
  }

  function normalizeDisbandCleanup(value) {
    const raw = value == null || value === "" ? "safe" : String(value).trim().toLowerCase();
    return ["safe", "force", "keep"].includes(raw) ? raw : null;
  }

  // §7.2 disband: archive -> stop daemon -> close panes -> reclaim -> remove registry.
  // Runs after panes are released; safe mode keeps dirty/unmerged slots and archives a patch.
  async function reclaimDisbandWorktrees(project, members, mode) {
    const out = { mode, removed: [], preserved: [], backups: [], errors: [], daemon_offline: false };
    const withWorktree = (Array.isArray(members) ? members : []).filter((m) => m && m.worktree);
    if (mode === "keep") {
      for (const m of withWorktree) {
        out.preserved.push({
          member_id: String(m.id || ""),
          worktree: String(m.worktree),
          branch: m.branch || null,
          reason: "mode_keep",
        });
      }
      return out;
    }
    if (isWslProject(project)) {
      for (const m of withWorktree) {
        out.preserved.push({
          member_id: String(m.id || ""),
          worktree: String(m.worktree),
          branch: m.branch || null,
          reason: "wsl_unsupported",
        });
      }
      return out;
    }
    const fallbackRoot = projectWorkRoot(project) || project.root || "";
    for (const m of withWorktree) {
      const memberId = String(m.id || "");
      const worktree = String(m.worktree);
      const repoRoot = String(m.repo_root || fallbackRoot || "");
      const branch = String(m.branch || "");
      if (!repoRoot) {
        out.errors.push({ member_id: memberId, worktree, error: "repo_root_missing" });
        continue;
      }
      let res = null;
      let lastError = "";
      for (let attempt = 0; attempt < 3; attempt += 1) {
        try {
          res = await reclaimWorktree({
            repoRoot,
            worktreePath: worktree,
            branch,
            busDir: project.bus,
            mode: mode === "force" ? "archive-and-force" : "safe",
          });
        } catch (err) {
          res = null;
          lastError = String(err?.message || err);
        }
        const busy =
          res &&
          res.removed === false &&
          res.reason === "worktree_remove_failed" &&
          /EBUSY|busy|being used|permission denied/i.test(String(res.stderr || ""));
        if (!busy) break;
        await sleep(300 * (attempt + 1));
      }
      if (!res) {
        out.errors.push({ member_id: memberId, worktree, error: (lastError || "reclaim_failed").slice(0, 200) });
        continue;
      }
      if (res.removed) {
        out.removed.push({
          member_id: memberId,
          worktree,
          branch,
          patch_backup: res.patch_backup || null,
          bundle_backup: res.bundle_backup || null,
        });
      } else {
        out.preserved.push({
          member_id: memberId,
          worktree,
          branch,
          reason: res.reason || "preserved",
          dirty_files: Array.isArray(res.dirty_files) ? res.dirty_files.length : 0,
          unmerged_commits: res.unmerged_commits || 0,
          patch_backup: res.patch_backup || null,
          bundle_backup: res.bundle_backup || null,
        });
      }
      if (res.patch_backup || res.bundle_backup) {
        out.backups.push({ member_id: memberId, patch: res.patch_backup || null, bundle: res.bundle_backup || null });
      }
    }
    return out;
  }

  function deleteProjectBus(project) {
    // Validate the raw registry value BEFORE resolving: path.resolve(".agent-bus")
    // silently becomes <cwd>/.agent-bus, which is how a relative bus could delete
    // a shared directory. Any raw value that is not already the canonical
    // absolute spelling (relative, `..`, trailing separator, alternate
    // separators) is refused instead of normalized.
    const raw = String(project.bus || "");
    const refuse = (detail) => ({ status: "skipped", reason: "unsafe_path", detail, path: raw });
    if (!raw || !path.isAbsolute(raw)) return refuse("relative_path");
    const bus = path.resolve(raw);
    if (bus !== raw) return refuse("unnormalized_path");
    const root = path.parse(bus).root;
    const safeName = path.basename(bus).toLowerCase() === ".agent-bus";
    if (!safeName || bus === root || path.dirname(bus) === root) return refuse("bad_location");
    try {
      if (fs.lstatSync(bus).isSymbolicLink()) return refuse("symlink");
      const real = fs.realpathSync.native(bus);
      const samePath = process.platform === "win32"
        ? real.toLowerCase() === bus.toLowerCase()
        : real === bus;
      if (!samePath || !isSafeBusPath(real)) return refuse("realpath_mismatch");
    } catch (err) {
      // A missing target is a no-op delete; unreadable targets are refused.
      if (err?.code !== "ENOENT") return refuse("unreadable");
    }
    try {
      fs.rmSync(bus, { recursive: true, force: true });
      return { status: "done", path: bus };
    } catch (err) {
      return { status: "error", path: bus, error: String(err?.message || err).slice(0, 300) };
    }
  }

  function isSafeBusPath(p) {
    const root = path.parse(p).root;
    return path.basename(p).toLowerCase() === ".agent-bus" && p !== root && path.dirname(p) !== root;
  }

  async function disbandProjectById(rawId, body) {
    const id = String(rawId || "");
    const confirm = typeof body?.confirm === "string" ? body.confirm : "";
    if (!id || confirm !== id) {
      return { status: 400, payload: { ok: false, error: "confirm_required" } };
    }
    const project = findProject(id);
    if (!project) {
      return { status: 200, payload: { ok: true, project_id: id, disbanded: false, already: true, steps: {} } };
    }

    if (project.ephemeral) return { status: 200, payload: await ephemeral.request('DELETE', id) };
    const closePanes = body.close_panes !== false;
    const archiveTeam = body.archive_team !== false;
    const force = body.force === true;
    const originPaneId = Number(body.origin_pane_id);
    const cleanupWorktrees = normalizeDisbandCleanup(body.cleanup_worktrees);
    if (!cleanupWorktrees) {
      return { status: 400, payload: { ok: false, error: "invalid_cleanup_mode" } };
    }
    const steps = {};

    // Preflight: member pane inventory must be captured while the daemon is still alive.
    const collected = await collectDisbandMembers(project);
    const skipped = [];
    const targets = [];
    const seen = new Set();
    for (const m of collected.members) {
      const paneId = Number(m?.pane_id);
      if (!Number.isInteger(paneId) || paneId <= 0) continue;
      if (Number.isInteger(originPaneId) && originPaneId > 0 && paneId === originPaneId) {
        skipped.push({ pane_id: paneId, member_id: String(m.id || ""), reason: "origin" });
        continue;
      }
      if (isDisbandPaneProtected(m)) {
        skipped.push({ pane_id: paneId, member_id: String(m.id || ""), reason: "coordinator" });
        continue;
      }
      if (seen.has(paneId)) continue;
      seen.add(paneId);
      const win = m.window_id != null && Number.isInteger(Number(m.window_id)) ? Number(m.window_id) : null;
      targets.push({ pane_id: paneId, window_id: win, member_id: String(m.id || "") });
    }

    if (archiveTeam) {
      steps.archive = isWslProject(project)
        ? await archiveWslTeamOnDisband(project)
        : archiveTeamOnDisband(project);
    } else {
      steps.archive = { status: "skipped", reason: "disabled" };
    }

    const stopRes = await stopProjectDaemon(project, { allowWslHostFailure: true });
    steps.daemon = {
      status: stopRes?.degraded ? "degraded" : "done",
      stopped: Boolean(stopRes?.stopped),
    };
    if (stopRes?.reason) steps.daemon.reason = stopRes.reason;

    let paneResult = { closed: [], alreadyClosed: [], errors: [] };
    if (!closePanes) {
      steps.panes = { status: "skipped", reason: "disabled", skipped };
    } else {
      paneResult = await closeDisbandPanes(targets);
      steps.panes = {
        status: paneResult.errors.length ? "partial" : "done",
        closed: paneResult.closed,
        already_closed: paneResult.alreadyClosed,
        errors: paneResult.errors,
        skipped,
      };
    }

    // Fail-closed: keep the registry entry so the operator can retry unless force is set.
    if (closePanes && paneResult.errors.length > 0 && !force) {
      return {
        status: 502,
        payload: {
          ok: false,
          partial: true,
          project_id: id,
          error: "pane_close_failed",
          closeErrors: paneResult.errors,
          steps,
        },
      };
    }

    // Keep project, mounted flag, and any existing daemon entry until WSL unmount is confirmed.
    if (steps.daemon.status === "degraded" && !force) {
      return {
        status: 502,
        payload: {
          ok: false,
          partial: true,
          retryable: true,
          project_id: id,
          error: steps.daemon.reason || "daemon_stop_unconfirmed",
          steps,
        },
      };
    }

    steps.worktrees = await reclaimDisbandWorktrees(project, collected.members, cleanupWorktrees);
    steps.worktrees.daemon_offline = collected.offline === true;

    removeProject(id);
    steps.registry = { status: "done" };

    if (body.delete_bus === true) {
      // Never delete the bus out from under fresh worktree backups or an unconfirmed WSL mount.
      steps.delete_bus = steps.worktrees.backups.length
        ? { status: "skipped", reason: "worktree_backups_present", path: project.bus }
        : steps.daemon.status === "degraded"
          ? { status: "skipped", reason: "daemon_stop_unconfirmed", path: project.bus }
          : isWslProject(project)
            ? deleteWslProjectBus(project)
            : deleteProjectBus(project);
    }

    const warnings = [];
    if (steps.archive.status === "error") warnings.push(`archive_failed: ${steps.archive.error}`);
    if (steps.daemon.status === "degraded") warnings.push(`daemon_stop_failed: ${steps.daemon.reason}`);
    if (steps.worktrees.preserved.length) warnings.push(`worktrees_preserved: ${steps.worktrees.preserved.length}`);
    if (steps.worktrees.errors.length) warnings.push(`worktree_reclaim_failed: ${steps.worktrees.errors.length}`);
    if (steps.delete_bus?.status === "skipped") warnings.push(`delete_bus_skipped: ${steps.delete_bus.reason}`);
    if (steps.delete_bus?.status === "error") warnings.push(`delete_bus_failed: ${steps.delete_bus.error}`);

    const payload = {
      ok: true,
      project_id: id,
      disbanded: true,
      steps,
      orphan_risk: Boolean((closePanes && collected.offline) || steps.daemon.status === "degraded"),
    };
    if (warnings.length) payload.warnings = warnings;
    return { status: 200, payload };
  }

  function upsertDaemonEntry(entry) {
    const idx = registry.daemons.findIndex((d) => d.project_id === entry.project_id);
    const prevStatus = idx >= 0 ? registry.daemons[idx].status : null;
    if (idx >= 0) registry.daemons[idx] = { ...registry.daemons[idx], ...entry };
    else registry.daemons.push({ ...entry });
    saveRegistry();
    const project = findProject(entry.project_id);
    if (project) {
      if (entry.status === "online") ensureUpstream(project);
      else dropUpstream(project.id);
    }
    if (prevStatus !== entry.status) scheduleProjectsPush();
  }

  function markDaemonOffline(project, reason) {
    const entry = findDaemonEntry(project.id);
    if (!entry || entry.status === "offline") return;
    entry.status = "offline";
    entry.last_seen_at = entry.last_seen_at || nowIso();
    entry.offline_reason = reason;
    saveRegistry();
    dropUpstream(project.id);
    summaryCache.delete(project.id);
    scheduleProjectsPush();
    publishDaemonOffline(project, entry, reason, { notify: true });
  }

  function publishDaemonOffline(project, entry, reason, { notify = false } = {}) {
    const content = {
      title: `【Daemon 离线】${project.name}`,
      detail: `守护进程已离线（${reason}），面板数据可能过期。`,
    };
    publishDaemonEvent(project, {
      seq: null,
      kind: "daemon.offline",
      entity_type: "daemon",
      entity_id: project.id,
      payload: { ...content, reason, last_seen_at: entry.last_seen_at || null },
      created_at: nowIso(),
    }, true);
    if (notify) fireNotification("daemon.offline", project, content);
  }

  // ---- health checker: 15s /health probe (auto-refresh last_seen_at & auto-recover) ----
  const healthTimer = setInterval(async () => {
    for (const d of registry.daemons) {
      const project = findProject(d.project_id);
      if (!project) continue;
      const url = daemonHealthUrl(project);
      let ok = false;
      if (url) {
        try {
          const r = await fetch(url, { signal: AbortSignal.timeout(2500) });
          ok = r.ok;
        } catch {}
      }
      if (ok) {
        const wasOffline = d.status !== "online";
        d.last_seen_at = nowIso();
        if (wasOffline) {
          d.status = "online";
          delete d.offline_reason;
          saveRegistry();
          ensureUpstream(project);
          summaryCache.delete(project.id);
          scheduleProjectsPush();
          broadcast("daemon", {
            project_id: project.id,
            seq: null,
            kind: "daemon.online",
            entity_type: "daemon",
            entity_id: project.id,
            payload: { recovered: true },
            created_at: nowIso(),
          });
        }
      } else if (unified && isWslProject(project) && project.control_plane === "mounted") {
        await mountWslProject(project).catch(() => {});
      } else if (d.status === "online") {
        markDaemonOffline(project, "health_check_failed");
      }
    }
  }, 15_000);
  healthTimer.unref();

  const sseHeartbeat = setInterval(() => {
    for (const c of sseClients) {
      try {
        c.write(": ping\n\n");
      } catch {
        sseClients.delete(c);
      }
    }
  }, 15_000);
  sseHeartbeat.unref();

  // ---- DrvFs beacon watcher (mechanism A, §3.2) ----
  // fs.watch gives near-instant discovery; the 5s poll covers editors/9P that
  // drop rename events. Both paths converge on the same idempotent scan.
  let wslWatcher = null;
  let wslScanTimer = null;
  let wslScanQueued = false;
  const queueWslScan = () => {
    if (wslScanQueued) return;
    wslScanQueued = true;
    const t = setTimeout(() => {
      wslScanQueued = false;
      scanWslDaemons().catch(() => {});
    }, 150);
    t.unref();
  };
  try {
    fs.mkdirSync(wslBeaconDir(), { recursive: true, mode: 0o700 });
    wslWatcher = fs.watch(wslBeaconDir(), { persistent: false }, () => queueWslScan());
    wslWatcher.on("error", () => {});
  } catch {
    wslWatcher = null;
  }
  wslScanTimer = setInterval(() => {
    scanWslDaemons().catch(() => {});
  }, WSL_BEACON_POLL_MS);
  wslScanTimer.unref();
  scanWslDaemons().catch(() => {});

  // ---- reports ----
  function listReports(project) {
    if (!project.bus) return [];
    const runsDir = path.join(project.bus, "v2", "runs");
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
      const reports = entries
        .map((e) => {
          const p = path.join(dir, e.name);
          const st = fs.statSync(p);
          return { name: e.name, size: st.size, mtime: st.mtime.toISOString(), path: p };
        })
        .sort((a, b) => (a.mtime < b.mtime ? 1 : -1));
      if (reports.length === 0) continue; // cleaned/pruned run dirs carry no reports
      runs.push({ run_id: runId, reports });
    }
    return runs;
  }

  function listArchivedRuns(project) {
    if (!project.bus) return [];
    const archiveDir = path.join(project.bus, "v2", "archive");
    let entries = [];
    try {
      entries = fs.readdirSync(archiveDir, { withFileTypes: true }).filter((e) => e.isFile() && /\.json\.gz$/i.test(e.name));
    } catch {
      return [];
    }
    return entries
      .map((e) => {
        const p = path.join(archiveDir, e.name);
        const st = fs.statSync(p);
        return {
          run_id: e.name.replace(/\.json\.gz$/i, ""),
          name: e.name,
          size: st.size,
          mtime: st.mtime.toISOString(),
          path: p,
        };
      })
      .sort((a, b) => (a.mtime < b.mtime ? 1 : -1));
  }

  function readReport(project, runId, name) {
    if (!project.bus) return null;
    if (!/^[^/\\]+$/.test(runId) || runId === "." || runId === "..") return null;
    if (!/^[^/\\]+\.md$/i.test(name) || name === "." || name === "..") return null;
    const p = path.join(project.bus, "v2", "runs", runId, name);
    const base = path.resolve(project.bus, "v2", "runs", runId) + path.sep;
    const resolved = path.resolve(p);
    if (!resolved.startsWith(base)) return null;
    if (!fs.existsSync(resolved) || !fs.statSync(resolved).isFile()) return null;
    return fs.readFileSync(resolved, "utf8");
  }

  // Best-effort guest-side spelling for a 9P fallback read (§3.3 reports contract:
  // every report carries linux_path + optional unc_path even when the daemon is down).
  function uncToGuestPath(project, uncPath) {
    const root = String(project.root || "").replace(/[\\/]+$/, "");
    const raw = String(uncPath || "");
    if (!root || !raw) return null;
    if (raw.length <= root.length || raw.slice(0, root.length).toLowerCase() !== root.toLowerCase()) return null;
    if (!/[\\/]/.test(raw[root.length])) return null;
    const rest = raw.slice(root.length + 1).replace(/\\/g, "/");
    const linuxRoot = String(project.wsl?.linux_root || "").replace(/\/+$/, "");
    if (!linuxRoot && !rest) return null;
    return rest ? `${linuxRoot}/${rest}` : linuxRoot || "/";
  }

  function decorateWslReportEntry(project, entry) {
    const guest = entry.linux_path || uncToGuestPath(project, entry.path);
    const unc = entry.unc_path || (() => {
      try { return guest ? linuxToWslUnc(guest, project.wsl?.distro) : null; } catch { return null; }
    })();
    const out = { ...entry };
    if (guest) out.linux_path = guest;
    else delete out.linux_path;
    if (unc) out.unc_path = unc;
    return out;
  }

  function listWslReportsFrom9p(project) {
    let runs;
    try {
      runs = listReports(project);
    } catch {
      return [];
    }
    for (const run of runs) {
      run.reports = run.reports.map((rep) => decorateWslReportEntry(project, rep));
      const first = run.reports[0];
      if (first?.linux_path) {
        run.linux_path = first.linux_path.replace(/\/[^/]+$/, "");
        try { run.unc_path = linuxToWslUnc(run.linux_path, project.wsl?.distro); } catch {}
      }
    }
    return runs;
  }

  // ---- team sync to daemon ----
  // Hot-applies approval_mode/approval_policy edits (§2.2). Only PUTs when the
  // operator actually changed something; daemon defaults never count as drift.
  async function syncApprovalConfig(project, team, { force = false } = {}) {
    const mode = team?.approval_mode ? approvalModeOf(team) : null;
    const policy = normalizeApprovalPolicy(team?.approval_policy);
    if (!mode && !Object.keys(policy).length) return "unchanged";
    let current;
    try {
      current = await daemonFetch(project, "/approval/config", { timeout: 3000 });
    } catch {
      return "next_start";
    }
    if (!force && !approvalConfigChanged(mode, policy, current)) return "unchanged";
    try {
      await daemonFetch(project, "/approval/config", {
        method: "PUT",
        body: { mode, policy },
        timeout: APPROVAL_WRITE_TIMEOUT_MS,
      });
      summaryCache.delete(project.id);
      return "hot";
    } catch {
      return "error";
    }
  }

  async function syncTeamToDaemon(project, team) {
    const members = Array.isArray(team?.members) ? team.members : [];
    let ok = true;
    try {
      const current = await daemonFetch(project, "/members", { timeout: 3000 });
      const wanted = new Set(members.map((m) => m.id));
      for (const m of members) {
        const body = {
          id: m.id,
          roster_sync: true,
          role: m.role,
          cli: m.cli,
          model: m.model || "default",
          mode: m.mode ?? null,
          effort: m.effort ?? null,
          worktree: m.worktree ?? null,
          branch: m.branch ?? null,
          persona: m.persona || "",
          is_coordinator: Boolean(m.is_coordinator),
        };
        if (m.pane_id != null) body.pane_id = Number(m.pane_id);
        if (m.window_id != null) body.window_id = Number(m.window_id);
        await daemonFetch(project, "/members", { method: "POST", body, timeout: 3000 });
      }
      for (const existing of current.members || []) {
        if (!wanted.has(existing.id)) {
          await daemonFetch(project, `/members/${encodeURIComponent(existing.id)}`, { method: "DELETE", timeout: 3000 });
        }
      }
    } catch {
      ok = false;
    }
    const approval = await syncApprovalConfig(project, team);
    return { ok, approval };
  }

  // ---- HTTP server ----
  let hubMeta = null;

  const server = http.createServer(async (req, res) => {
    let url;
    try {
      url = new URL(req.url || "/", `http://${req.headers.host || "127.0.0.1"}`);
    } catch {
      return sendJson(res, 400, { ok: false, error: "invalid_request" });
    }
    const pathname = url.pathname;
    const method = req.method || "GET";
    const local = isLocalRequest(req, url);

    try {
      if (pathname.startsWith(PROJECT_MOUNT_PREFIX)) return await routeMountedProject(req, res, url, mounts);
      // ---- public endpoints ----
      if (method === "GET" && pathname === "/api/health") {
        return sendJson(res, 200, {
          ok: true,
          pid: process.pid,
          version: HUB_VERSION,
          projects: registry.projects.length,
          daemons_online: registry.daemons.filter((d) => d.status === "online").length,
        });
      }
      if (method === "GET" && pathname === "/api/auth/status") {
        const authed = local || isAuthed(req);
        return sendJson(res, 200, { ok: true, remote: !local, authed, auth_required: !local && !authed });
      }
      if (method === "POST" && pathname === "/api/auth/exchange") {
        const ip = String(req.socket?.remoteAddress || "unknown");
        if (rateLimited(ip)) return sendJson(res, 429, { ok: false, error: "too_many_attempts" });
        let body = {};
        try {
          body = await readJsonBody(req);
        } catch {
          recordFailure(ip);
          return sendJson(res, 400, { ok: false, error: "invalid_request" });
        }
        let valid = false;
        if (typeof body.token === "string" && body.token === hubToken) valid = true;
        if (!valid && typeof body.code === "string") {
          const exp = pairCodes.get(body.code);
          pairCodes.delete(body.code); // one-time
          if (exp && exp > Date.now()) valid = true;
        }
        if (!valid) {
          recordFailure(ip);
          return sendJson(res, 401, { ok: false, error: "invalid_code" });
        }
        const session = issueSession(req, res);
        return sendJson(res, 200, { ok: true, expires_at: session.expires_at }, { "Set-Cookie": session.cookie });
      }
      if (method === "POST" && (pathname === "/api/auth/pair" || pathname === "/api/pair")) {
        if (!local) return sendJson(res, 401, { ok: false, error: "unauthorized" });
        let body;
        try {
          body = await readJsonBody(req);
        } catch {
          return sendJson(res, 400, { ok: false, error: "invalid_request" });
        }
        if (!isPlainObject(body)) return sendJson(res, 400, { ok: false, error: "invalid_request" });
        const addresses = pairingAddresses();
        const baseUrl = Object.hasOwn(body, "base_url")
          ? normalizePairBaseUrl(body.base_url)
          : addresses.public_url || addresses.lan_url;
        if (!baseUrl) return sendJson(res, 400, { ok: false, error: "invalid_base_url" });
        const now = Date.now();
        for (const [c, exp] of pairCodes) if (exp <= now) pairCodes.delete(c);
        while (pairCodes.size >= PAIR_MAX_CODES) {
          const oldest = pairCodes.keys().next().value;
          pairCodes.delete(oldest);
        }
        const code = crypto.randomBytes(4).toString("hex").toUpperCase();
        const expiresAt = now + PAIR_TTL_MS;
        pairCodes.set(code, expiresAt);
        const pairUrl = `${baseUrl}/?pair=${code}`;
        return sendJson(res, 200, {
          ok: true,
          code,
          base_url: baseUrl,
          pair_url: pairUrl,
          addresses,
          expires_at: new Date(expiresAt).toISOString(),
          qr_svg: qrSvg(pairUrl),
          qr_ascii: qrAscii(pairUrl),
        });
      }

      // ---- daemon self-registration (hub-token header, §3/§4.7) ----
      if (pathname.startsWith("/api/daemons/")) {
        if (String(req.headers["x-orch-hub-token"] || "") !== hubToken) {
          return sendJson(res, 401, { ok: false, error: "unauthorized" });
        }
        if (method === "POST" && pathname === "/api/daemons/register") {
          let body;
          try {
            body = await readJsonBody(req);
          } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }
          if (!body.root) return sendJson(res, 400, { ok: false, error: "root_required" });
          let project = body.project_id ? findProject(body.project_id) : null;
          if (!project) {
            try {
              const added = addProject({ root: body.root, name: body.name, group: body.group });
              project = added.project;
            } catch (e) {
              return sendJson(res, e.status || 400, { ok: false, error: e.message });
            }
          }
          upsertDaemonEntry({
            project_id: project.id,
            pid: body.pid ?? null,
            url: body.url || null,
            port: body.port ?? null,
            last_seen_at: nowIso(),
            status: "online",
          });
          summaryCache.delete(project.id);
          return sendJson(res, 200, { ok: true, project_id: project.id });
        }
        if (method === "POST" && pathname === "/api/daemons/heartbeat") {
          let body;
          try {
            body = await readJsonBody(req);
          } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }
          let entry = null;
          if (body.pid != null) entry = registry.daemons.find((d) => d.pid === body.pid) || null;
          if (!entry && body.url) entry = registry.daemons.find((d) => d.url === body.url) || null;
          if (!entry && body.project_id) entry = registry.daemons.find((d) => d.project_id === body.project_id) || null;
          if (!entry) {
            if (!body.project_id) return sendJson(res, 404, { ok: false, error: "not_registered" });
            const project = findProject(body.project_id);
            if (!project) return sendJson(res, 404, { ok: false, error: "not_registered" });
            entry = { project_id: project.id, pid: body.pid ?? null, url: body.url || null, port: body.port ?? null };
            registry.daemons.push(entry);
          }
          entry.last_seen_at = nowIso();
          entry.url = body.url || entry.url;
          if (body.pid != null) entry.pid = body.pid;
          if (body.port != null) entry.port = body.port;
          const wasOffline = entry.status !== "online";
          entry.status = "online";
          delete entry.offline_reason;
          saveRegistry();
          const project = findProject(entry.project_id);
          if (project) {
            if (wasOffline) {
              summaryCache.delete(project.id);
              ensureUpstream(project);
              scheduleProjectsPush();
            } else {
              ensureUpstream(project);
            }
          }
          return sendJson(res, 200, { ok: true });
        }
        if (method === "POST" && pathname === "/api/daemons/unregister") {
          let body = {};
          try {
            body = await readJsonBody(req);
          } catch {}
          const projectId = body.project_id || (body.pid != null ? registry.daemons.find((d) => d.pid === body.pid)?.project_id : null)
            || (body.url ? registry.daemons.find((d) => d.url === body.url)?.project_id : null);
          const project = projectId ? findProject(projectId) : null;
          const entry = project ? findDaemonEntry(project.id) : null;
          registry.daemons = registry.daemons.filter((d) => {
            if (body.pid != null && d.pid === body.pid) return false;
            if (body.url && d.url === body.url) return false;
            if (projectId && d.project_id === projectId) return false;
            return true;
          });
          saveRegistry();
          if (projectId) {
            dropUpstream(projectId);
            summaryCache.delete(projectId);
            scheduleProjectsPush();
          }
          if (entry?.status === "online") publishDaemonOffline(project, entry, "unregistered");
          return sendJson(res, 200, { ok: true });
        }
        return sendJson(res, 404, { ok: false, error: "not_found" });
      }

      // ---- generic auth gate for /api/* ----
      if (pathname.startsWith("/api/")) {
        if (!local && !isAuthed(req)) return sendJson(res, 401, { ok: false, error: "unauthorized" });
      }

      const temporary = pathname.match(/^\/api\/ephemeral-teams(?:\/([^/]+)(\/panes)?)?\/?$/);
      if (temporary) {
        try {
          const body = method === 'POST' ? await readJsonBody(req) : null;
          return sendJson(res, 200, await ephemeral.request(method, temporary[1], temporary[2], body));
        } catch (error) {
          return sendJson(res, error.status || 400, { ok: false, error: error.message });
        }
      }
      // ---- on-demand project discovery (follows the active pane cwd) ----
      if (method === "POST" && pathname === "/api/projects/resolve") {
        let body;
        try {
          body = await readJsonBody(req);
        } catch {
          return sendJson(res, 400, { ok: false, error: "invalid_request" });
        }
        try {
          const resolved = await resolveProject(body);
          return sendJson(res, 200, { ok: true, ...resolved });
        } catch (e) {
          return sendJson(res, e.status || 400, { ok: false, error: String(e.message || e) });
        }
      }

      // ---- virtual multi-repo workspaces (v28) ----
      if (pathname === "/api/workspaces") {
        if (method === "GET") {
          return sendJson(res, 200, { ok: true, workspaces: listWorkspaceEntries().map(workspaceView) });
        }
        if (method === "POST") {
          let body;
          try {
            body = await readJsonBody(req);
          } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }
          try {
            const project = createWorkspace(body);
            return sendJson(res, 200, { ok: true, workspace: workspaceView(project) });
          } catch (e) {
            return sendJson(res, e.status || 400, {
              ok: false,
              error: e.code || "invalid_request",
              message: String(e.message || e),
            });
          }
        }
        return sendJson(res, 405, { ok: false, error: "method_not_allowed" });
      }
      const workspaceMatch = pathname.match(/^\/api\/workspaces\/([^/]+)$/);
      if (workspaceMatch) {
        const workspaceId = decodeURIComponent(workspaceMatch[1]);
        if (method === "GET") {
          const found = registry.projects.find((p) => p.id === workspaceId && p.kind === "workspace") || null;
          if (!found) return sendJson(res, 404, { ok: false, error: "workspace_not_found" });
          return sendJson(res, 200, { ok: true, workspace: workspaceView(found) });
        }
        if (method === "PATCH") {
          let body;
          try {
            body = await readJsonBody(req);
          } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }
          try {
            const result = updateWorkspace(workspaceId, body);
            if (!result) return sendJson(res, 404, { ok: false, error: "workspace_not_found" });
            return sendJson(res, 200, { ok: true, workspace: workspaceView(result.project), changed: result.changed });
          } catch (e) {
            return sendJson(res, e.status || 400, {
              ok: false,
              error: e.code || "invalid_request",
              message: String(e.message || e),
            });
          }
        }
        return sendJson(res, 405, { ok: false, error: "method_not_allowed" });
      }

      if (pathname === "/api/settings/remote") {
        if (method === "GET") return sendJson(res, 200, { ok: true, ...pairingAddresses() });
        if (method !== "PUT") return sendJson(res, 405, { ok: false, error: "method_not_allowed" });
        let body;
        try {
          body = await readJsonBody(req);
        } catch {
          return sendJson(res, 400, { ok: false, error: "invalid_request" });
        }
        const value = body?.public_url;
        const clear = value === null || (typeof value === "string" && value.trim() === "");
        const publicUrl = clear ? null : normalizePairBaseUrl(value);
        if (!clear && !publicUrl) return sendJson(res, 400, { ok: false, error: "invalid_public_url" });
        const next = { ...registry, public_url: publicUrl };
        writeJsonAtomic(registryFile, durableRegistry(next), 0o600);
        registry.public_url = publicUrl;
        return sendJson(res, 200, { ok: true, ...pairingAddresses() });
      }

      // ---- notifications (IM webhooks, §3.2) ----
      if (pathname === "/api/notifications") {
        if (method === "GET") {
          const data = loadNotifications(registryDir);
          return sendJson(res, 200, {
            ok: true,
            updated_at: data.updated_at,
            channels: publicChannelList(data.channels),
          });
        }
        if (method === "PUT") {
          let body;
          try {
            body = await readJsonBody(req);
          } catch {
            return sendJson(res, 400, {
              ok: false,
              error: "invalid_notifications",
              errors: [{ path: "$", message: "invalid JSON body" }],
            });
          }
          const existing = loadNotifications(registryDir).channels;
          const normalized = normalizeChannelList(body, existing);
          if (!normalized.ok) {
            return sendJson(res, 400, { ok: false, error: "invalid_notifications", errors: normalized.errors });
          }
          const saved = saveNotifications(registryDir, normalized.channels);
          return sendJson(res, 200, {
            ok: true,
            updated_at: saved.updated_at,
            channels: publicChannelList(saved.channels),
          });
        }
        return sendJson(res, 405, { ok: false, error: "method_not_allowed" });
      }
      if (method === "POST" && pathname === "/api/notifications/test") {
        let body = {};
        try {
          body = await readJsonBody(req);
        } catch {
          return sendJson(res, 400, { ok: false, error: "invalid_request" });
        }
        const data = loadNotifications(registryDir);
        let targets = (data.channels || []).filter((c) => c && c.enabled !== false);
        if (body && body.channel_id != null) {
          targets = (data.channels || []).filter((c) => c.id === String(body.channel_id));
          if (targets.length === 0) return sendJson(res, 404, { ok: false, error: "channel_not_found" });
        }
        const payload = {
          event: "test",
          title: "【测试推送】Pebrel Orch",
          detail: "通道配置正常，这是一条测试消息。",
          project: { id: "", name: "pebrel-orch" },
        };
        const results = await Promise.all(
          targets.map(async (ch) => {
            const r = await deliverNotification(ch, payload, { notifyFetch: notify });
            return { id: ch.id, name: ch.name, type: ch.type, ok: r.ok, status: r.status, ms: r.ms, error: r.error };
          }),
        );
        return sendJson(res, 200, { ok: true, results });
      }

      // ---- admin ----
      if (method === "POST" && pathname === "/api/admin/shutdown") {
        if (!local) return sendJson(res, 401, { ok: false, error: "unauthorized" });
        sendJson(res, 200, { ok: true });
        setImmediate(() => shutdown("admin"));
        return;
      }
      if (method === "POST" && pathname === "/api/auth/revoke-all") {
        const n = sessions.size;
        sessions.clear();
        return sendJson(res, 200, { ok: true, revoked: n });
      }

      if ((method === "GET" && pathname === "/api/inbox") || (method === "POST" && pathname === "/api/inbox/reply")) {
        return await handleInboxRequest({ method, pathname, params: url.searchParams, req, res,
          projects: registry.projects, findProject, findDaemonEntry, daemonFetch, sendJson, readJsonBody });
      }

      // ---- global approvals ----
      if (method === "GET" && pathname === "/api/approvals") {
        const status = url.searchParams.get("status") || "pending";
        const approvals = await collectApprovals(status);
        return sendJson(res, 200, { ok: true, approvals });
      }
      const decideAllMatch = pathname.match(/^\/api\/approvals\/([^/]+)\/([^/]+)\/decide$/);
      if (method === "POST" && decideAllMatch) {
        const project = findProject(decodeURIComponent(decideAllMatch[1]));
        if (!project) return sendJson(res, 404, { ok: false, error: "not_found" });
        let body;
        try {
          body = await readJsonBody(req);
        } catch {
          return sendJson(res, 400, { ok: false, error: "invalid_request" });
        }
        const approvalId = decodeURIComponent(decideAllMatch[2]);
        try {
          const data = await daemonFetch(project, `/approvals/${encodeURIComponent(approvalId)}/decide`, {
            method: "POST",
            body: {
              status: body.status || body.decision || "allowed",
              reason: body.reason || "",
              decided_by: body.decided_by || "hub",
              allow_similar: body.allow_similar === true || body.similar === true,
              ...(body.scope ? { scope: body.scope } : {}),
            },
          });
          scheduleApprovalsPush();
          return sendJson(res, 200, {
            ok: true,
            approval: data.approval,
            verified: data.verified ?? null,
            ...(data.delivered !== undefined ? { delivered: data.delivered } : {}),
            ...(data.delivery ? { delivery: data.delivery } : {}),
            ...(data.delivery_error !== undefined ? { delivery_error: data.delivery_error } : {}),
            ...(data.recovery_actions ? { recovery_actions: data.recovery_actions } : {}),
            ...(data.retried !== undefined ? { retried: data.retried } : {}),
            ...(data.rule ? { rule: data.rule } : {}),
            ...(data.cascaded_ids ? { cascaded_ids: data.cascaded_ids } : {}),
          });
        } catch (e) {
          if (e.code === "daemon_unreachable") return sendJson(res, 502, { ok: false, error: "daemon_unreachable" });
          return sendJson(res, e.status || 502, e.upstream || { ok: false, error: String(e.message || e) });
        }
      }
      const recoverAllMatch = pathname.match(/^\/api\/approvals\/([^/]+)\/([^/]+)\/(recover|retry|retry-delivery)$/);
      if (method === "POST" && recoverAllMatch) {
        const project = findProject(decodeURIComponent(recoverAllMatch[1]));
        if (!project) return sendJson(res, 404, { ok: false, error: "not_found" });
        let body = {};
        try {
          body = await readJsonBody(req);
        } catch {
          return sendJson(res, 400, { ok: false, error: "invalid_request" });
        }
        const approvalId = decodeURIComponent(recoverAllMatch[2]);
        try {
          const data = await daemonFetch(project, `/approvals/${encodeURIComponent(approvalId)}/recover`, {
            method: "POST",
            body: {
              ...(body.status ? { status: body.status } : {}),
              ...(body.reason ? { reason: body.reason } : {}),
              decided_by: body.decided_by || "hub:recovery",
            },
          });
          scheduleApprovalsPush();
          return sendJson(res, 200, data);
        } catch (e) {
          if (e.code === "daemon_unreachable") return sendJson(res, 502, { ok: false, error: "daemon_unreachable" });
          return sendJson(res, e.status || 502, e.upstream || { ok: false, error: String(e.message || e) });
        }
      }

      // Alias: teams id === project id (contract keeps both spellings).
      const teamsDisbandMatch = pathname.match(/^\/api\/teams\/([^/]+)\/disband\/?$/);
      if (method === "POST" && teamsDisbandMatch) {
        let body;
        try {
          body = await readJsonBody(req);
        } catch {
          return sendJson(res, 400, { ok: false, error: "invalid_request" });
        }
        const out = await disbandProjectById(decodeURIComponent(teamsDisbandMatch[1]), isPlainObject(body) ? body : {});
        return sendJson(res, out.status, out.payload);
      }

      // ---- projects ----
      if (method === "GET" && pathname === "/api/templates") {
        return sendJson(res, 200, listTeamTemplates());
      }
      if (method === "POST" && pathname === "/api/projects/init") {
        // The Hub trusts loopback. Require JSON so a browser form on another origin cannot submit here.
        const type = req.headers["content-type"]?.split(";", 1)[0].trim().toLowerCase();
        if (type !== "application/json") {
          return sendJson(res, 415, { ok: false, error: "expected_json" });
        }
        const body = await readJsonBody(req).catch(() => null);
        const result = handleProjectInit(body, {
          registry, saveRegistry, samePathKey, uniqueProjectId, slugify, validateTeam,
        });
        if (!result.ok) {
          logHubError("config_invalid", result.payload?.project_id || body?.id || "", Object.assign(
            new Error(String(result.payload?.error || "project_init_invalid")), {
              code: String(result.payload?.error || "project_init_invalid"), errors: result.payload?.errors,
            }), { status: result.status });
          return sendJson(res, result.status, result.payload);
        }
        const { project, created, team_initialized, startOptions } = result;
        scheduleProjectsPush();
        let start;
        if (startOptions) {
          try {
            start = await controlTeam(project, "start", startOptions, { local });
            if (!start.coordinator?.bound || start.members.some((member) => member.error)) {
              start = { ...start, ok: false, partial: true, error: "team_start_partial" };
            }
          } catch (e) {
            logHubError("start_failed", project.id, e);
            start = { ok: false, error: String(e.message || e), node_preflight: e.nodePreflight };
          }
        }
        return sendJson(res, team_initialized ? 201 : 200, {
          ok: true, project: await buildSummary(project, { force: true }), created, team_initialized, start,
        });
      }
      if (method === "GET" && pathname === "/api/activity") {
        const limit = activityLimit(url.searchParams.get("limit"));
        const projects = await Promise.all(registry.projects.map(project =>
          readProjectOverview(project, "activity", `?limit=${limit}`)));
        const activity_events = projects.flatMap(project => project.activity_events ?? [])
          .sort((a, b) => b.ts.localeCompare(a.ts) || b.seq - a.seq || a.project_id.localeCompare(b.project_id))
          .slice(0, limit);
        return sendJson(res, 200, { ok: true, activity_events,
          active_alerts: projects.reduce((sum, project) => sum + (project.active_alerts ?? 0), 0) });
      }
      if (method === "GET" && pathname === "/api/projects") {
        return sendJson(res, 200, { ok: true, projects: await listSummaries() });
      }
      if (method === "POST" && pathname === "/api/projects") {
        let body;
        try {
          body = await readJsonBody(req);
        } catch {
          return sendJson(res, 400, { ok: false, error: "invalid_request" });
        }
        try {
          const { project, team_initialized } = addProject({
            root: body.root,
            name: body.name,
            group: body.group,
            pebrel_group: body.pebrel_group,
          });
          return sendJson(res, 200, { ok: true, project: await buildSummary(project, { force: true }), team_initialized });
        } catch (e) {
          logHubError(e.status === 400 ? "config_invalid" : "project_add_failed", "", e, { status: e.status || 400 });
          return sendJson(res, e.status || 400, { ok: false, error: String(e.message || e) });
        }
      }

      const projectMatch = pathname.match(/^\/api\/projects\/([^/]+)(?:\/(.*))?$/);
      if (projectMatch) {
        // Local project routes act as the signed-in human user; overwrite any
        // client-supplied identity so card responses are bound server-side.
        req.headers["x-orch-principal"] = "human";
        delete req.headers["x-orch-member"];
        delete req.headers["x-orch-member-session"];
        const rest = projectMatch[2] || "";
        const project = findProject(decodeURIComponent(projectMatch[1]));
        if (project?.ephemeral && (rest.startsWith('panes/') || (method !== 'GET' &&
            !/^(?:messages(?:\/.*)?|threads\/[^/]+\/(?:messages|read)|focus\/[^/]+|disband)\/?$/.test(rest)))) {
          return sendJson(res, 409, { ok: false, error: 'ephemeral_chat_only' });
        }
        if (!project) {
          // Disband is idempotent: a repeat call reports already:true instead of 404.
          if (method === "POST" && /^disband\/?$/.test(rest)) {
            let body;
            try {
              body = await readJsonBody(req);
            } catch {
              return sendJson(res, 400, { ok: false, error: "invalid_request" });
            }
            const out = await disbandProjectById(decodeURIComponent(projectMatch[1]), isPlainObject(body) ? body : {});
            return sendJson(res, out.status, out.payload);
          }
          // Member restart has its own error vocabulary (contract P59).
          if (method === "POST" && /^members\/[^/]+\/restart\/?$/.test(rest)) {
            return sendJson(res, 404, { ok: false, error: "project_not_found" });
          }
          // Member bind shares the restart vocabulary (project_not_found first).
          if (method === "POST" && /^members\/[^/]+\/bind\/?$/.test(rest)) {
            return sendJson(res, 404, { ok: false, error: "project_not_found" });
          }
          // Member stop mirrors bind/restart here.
          if (method === "POST" && /^members\/[^/]+\/stop\/?$/.test(rest)) {
            return sendJson(res, 404, { ok: false, error: "project_not_found" });
          }
          return sendJson(res, 404, { ok: false, error: "not_found" });
        }

        if (method === "POST" && /^disband\/?$/.test(rest)) {
          let body;
          try {
            body = await readJsonBody(req);
          } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }
          const out = await disbandProjectById(project.id, isPlainObject(body) ? body : {});
          return sendJson(res, out.status, out.payload);
        }

        if (method === "POST" && /^(mount|unmount)$/.test(rest)) {
          if (!local) return sendJson(res, 403, { ok: false, error: "local_only" });
          if (memberMutations.has(project.id) || teamControls.has(project.id) || daemonTransitions.has(project.id)) {
            return sendJson(res, 409, { ok: false, error: "team_transition_in_progress" });
          }
          daemonTransitions.add(project.id);
          try {
            const daemon = rest === "mount" ? await startProjectDaemon(project, { explicitMount: true }) : await stopProjectDaemon(project);
            return sendJson(res, 200, { ok: true, daemon });
          } catch (error) {
            logHubError(rest === "mount" ? "start_failed" : "stop_failed", project.id, error);
            return sendJson(res, error.status ?? 502, { ok: false, error: error.code ?? error.message });
          } finally { daemonTransitions.delete(project.id); }
        }
        if (!rest) {
          if (method === "GET") {
            const summary = await buildSummary(project, { force: true });
            return sendJson(res, 200, { ok: true, project: summary, daemon: summary.daemon });
          }
          if (method === "DELETE") {
            if (project.control_plane === "mounted") await stopProjectDaemon(project);
            const removed = removeProject(project.id);
            return sendJson(res, 200, { ok: true, project: removed });
          }
          if (method === "PATCH") {
            let body;
            try {
              body = await readJsonBody(req);
            } catch {
              return sendJson(res, 400, { ok: false, error: "invalid_request" });
            }
            if (!isPlainObject(body) || (!("group" in body) && !("name" in body))) {
              return sendJson(res, 400, { ok: false, error: "invalid_request" });
            }
            const changed = [];
            let nextGroup = null;
            let nextName = null;
            if ("group" in body) {
              nextGroup = typeof body.group === "string" ? body.group.trim() : "";
              if (!nextGroup) return sendJson(res, 400, { ok: false, error: "invalid_group" });
            }
            if ("name" in body) {
              nextName = typeof body.name === "string" ? body.name.trim() : "";
              if (!nextName) return sendJson(res, 400, { ok: false, error: "invalid_name" });
            }
            if (nextGroup != null) {
              project.group = nextGroup;
              changed.push("group");
            }
            if (nextName != null) {
              project.name = nextName;
              changed.push("name");
            }
            saveRegistry();
            const teamPath = path.join(project.bus, "team.json");
            const onDisk = readJsonSafe(teamPath, null);
            if (isPlainObject(onDisk)) {
              if (nextGroup != null) onDisk.group = nextGroup;
              if (nextName != null) onDisk.team_name = nextName;
              writeJsonAtomic(teamPath, { ...onDisk, updated_at: nowIso() }, 0o644);
            }
            summaryCache.delete(project.id);
            scheduleProjectsPush();
            return sendJson(res, 200, {
              ok: true,
              project: await buildSummary(project, { force: true }),
              changed,
            });
          }
          return sendJson(res, 404, { ok: false, error: "not_found" });
        }

        if (method === "POST" && (rest === "start" || rest === "stop")) {
          try {
            const body = await readJsonBody(req).catch(() => null);
            if (!isPlainObject(body)) return sendJson(res, 400, { ok: false, error: "invalid_request" });
            const result = await controlTeam(project, rest, body, { local });
            return sendJson(res, result.ok ? 200 : 502, result);
          } catch (e) {
            return sendJson(res, e.status || 502, {
              ok: false, error: String(e.message || e),
              ...(e.nodePreflight ? { node_preflight: e.nodePreflight } : {}),
            });
          }
        }
        const focusMatch = rest.match(/^focus\/([^/]+)$/);
        const paneRoute = rest.match(/^panes\/([^/]+)\/(conversation|read|key|send)$/);
        const windowId = url.searchParams.get("window");
        if ((paneRoute || focusMatch) && windowId !== null && !/^\d+$/.test(windowId)) {
          return sendJson(res, 400, { ok: false, error: "invalid_window_id" });
        }
        const windowArgs = windowId === null ? [] : ["--window", windowId];
        if (method === "POST" && focusMatch) {
          const paneId = decodeURIComponent(focusMatch[1]);
          if (!/^\d+$/.test(paneId)) return sendJson(res, 400, { ok: false, error: "invalid_pane_id" });
          const r = await runPaneCli(["ctl", "focus", "--pane", paneId, ...windowArgs], 5000);
          if (!r?.ok) return sendJson(res, 502, { ok: false, error: r?.error || "focus_failed" });
          return sendJson(res, 200, { ok: true, pane_id: Number(paneId) });
        }
        const paneConvMatch = rest.match(/^panes\/([^/]+)\/conversation$/);
        if (method === "GET" && paneConvMatch) {
          const paneId = decodeURIComponent(paneConvMatch[1]);
          if (!/^\d+$/.test(paneId)) return sendJson(res, 400, { ok: false, error: "invalid_pane_id" });
          const rawLines = Number(url.searchParams.get("lines") || 240);
          const lines = Math.min(Math.max(Number.isFinite(rawLines) ? Math.floor(rawLines) : 240, 20), 1000);
          const r = await runPaneCli(["pane", "read", paneId, "--lines", String(lines), ...windowArgs], 5000);
          if (!r?.ok) return sendJson(res, 502, { ok: false, error: r?.error || "pane_read_failed" });
          const payload = r.result || {};
          const rawText = typeof payload.text === "string" ? payload.text : "";
          const parsed = parseTerminalConversation(rawText);
          return sendJson(res, 200, {
            ok: true,
            pane_id: Number(paneId),
            task_state: payload.task_state || "unknown",
            exited: !!payload.exited,
            blocks: parsed.blocks,
            prompt: parsed.prompt,
            raw_text: rawText,
            updated_at: new Date().toISOString(),
          });
        }
        const paneReadMatch = rest.match(/^panes\/([^/]+)\/read$/);
        if (method === "GET" && paneReadMatch) {
          const paneId = decodeURIComponent(paneReadMatch[1]);
          if (!/^\d+$/.test(paneId)) return sendJson(res, 400, { ok: false, error: "invalid_pane_id" });
          const rawLines = Number(url.searchParams.get("lines") || 120);
          const lines = Math.min(Math.max(Number.isFinite(rawLines) ? Math.floor(rawLines) : 120, 10), 1000);
          const r = await runPaneCli(["pane", "read", paneId, "--lines", String(lines), ...windowArgs], 5000);
          if (!r?.ok) return sendJson(res, 502, { ok: false, error: r?.error || "pane_read_failed" });
          const payload = r.result || {};
          return sendJson(res, 200, {
            ok: true,
            pane_id: Number(paneId),
            text: typeof payload.text === "string" ? payload.text : "",
            task_state: payload.task_state || "unknown",
            exited: !!payload.exited,
            returned_lines: payload.returned_lines || 0,
            updated_at: new Date().toISOString(),
          });
        }
        const paneKeyMatch = rest.match(/^panes\/([^/]+)\/key$/);
        if (method === "POST" && paneKeyMatch) {
          const paneId = decodeURIComponent(paneKeyMatch[1]);
          if (!/^\d+$/.test(paneId)) return sendJson(res, 400, { ok: false, error: "invalid_pane_id" });
          let body;
          try { body = await readJsonBody(req); } catch { return sendJson(res, 400, { ok: false, error: "invalid_request" }); }
          const key = String(body?.key || "").trim().toLowerCase();
          const ALLOWED_KEYS = new Set(["enter", "escape", "tab", "backspace", "up", "down", "left", "right", "y", "n", "c", "a", "d"]);
          if (ALLOWED_KEYS.has(key)) {
            const args = ["ctl", "send-key", "--pane", paneId, "--key", key, ...windowArgs];
            if (body?.control) args.push("--control");
            if (body?.shift) args.push("--shift");
            const r = await runPaneCli(args, 5000);
            if (!r?.ok) return sendJson(res, 502, { ok: false, error: r?.error || "send_key_failed" });
            return sendJson(res, 200, { ok: true, pane_id: Number(paneId), key });
          }
          if (/^[0-9]$/.test(key)) {
            const r = await runPaneCli(["pane", "send", paneId, ...windowArgs, "--", key], 5000);
            if (!r?.ok) return sendJson(res, 502, { ok: false, error: r?.error || "send_digit_failed" });
            return sendJson(res, 200, { ok: true, pane_id: Number(paneId), key });
          }
          return sendJson(res, 400, { ok: false, error: "unsupported_key" });
        }
        const paneSendMatch = rest.match(/^panes\/([^/]+)\/send$/);
        if (method === "POST" && paneSendMatch) {
          const paneId = decodeURIComponent(paneSendMatch[1]);
          if (!/^\d+$/.test(paneId)) return sendJson(res, 400, { ok: false, error: "invalid_pane_id" });
          let body;
          try { body = await readJsonBody(req); } catch { return sendJson(res, 400, { ok: false, error: "invalid_request" }); }
          const text = typeof body?.text === "string" ? body.text : "";
          if (!text.trim()) return sendJson(res, 400, { ok: false, error: "empty_text" });
          const r = await runPaneCli(["pane", "send", paneId, ...windowArgs, "--", text], 5000);
          if (!r?.ok) return sendJson(res, 502, { ok: false, error: r?.error || "pane_send_failed" });
          return sendJson(res, 200, { ok: true, pane_id: Number(paneId) });
        }

        if (rest === "team") {
          const wslProj = isWslProject(project);
          const wslOnline = wslProj && Boolean(daemonMetaFor(project)?.url);
          const wslOffline = () =>
            sendJson(res, 503, { ok: false, error: "wsl_daemon_offline_9p_unavailable" });
          if (method === "GET") {
            if (wslOnline) {
              try {
                const data = await daemonFetch(project, "/team", { timeout: 5000 });
                return sendJson(res, 200, {
                  ok: true,
                  team: data.team ?? null,
                  path: data.path ?? null,
                  valid: data.valid !== false,
                  errors: Array.isArray(data.errors) ? data.errors : [],
                  source: "daemon",
                });
              } catch {}
            }
            if (wslProj && !project.bus) return wslOffline();
            const t = readTeamFile(project.bus);
            return sendJson(res, 200, {
              ok: true,
              team: t.team,
              path: t.path,
              valid: t.valid,
              errors: t.errors,
              ...(wslProj ? { source: wslOnline ? "9p_fallback" : "9p" } : {}),
            });
          }
          if (method === "PUT") {
            let body;
            try {
              body = await readJsonBody(req);
            } catch {
              return sendJson(res, 400, { ok: false, error: "invalid_request" });
            }
            const team = body && isPlainObject(body.team) ? body.team : body;
            const errors = validateTeam(team);
            if (errors.length > 0) {
              logHubError("config_invalid", project.id, Object.assign(new Error("invalid_team_json"), {
                code: "invalid_team_json", errors,
              }), { status: 400 });
              return sendJson(res, 400, { ok: false, error: "invalid_team_json", errors });
            }
            const previous = readRoster(project.bus).team;
            const next = { ...team, dismissed_member_ids: dismissedRosterIds({ ...team, dismissed_member_ids: dismissedRosterIds(previous) }), updated_at: nowIso() };
            normalizeRosterPendingAgents(next, previous);
            const persistProjectTeam = () => {
              if (next.team_name) project.team_name = String(next.team_name);
              if (next.group) project.group = String(next.group);
              saveRegistry();
              summaryCache.delete(project.id);
              scheduleProjectsPush();
            };
            if (wslProj && wslOnline) {
              try {
                const data = await daemonFetch(project, "/team", { method: "PUT", body: next, timeout: 6000 });
                const approvalApplied = await syncApprovalConfig(project, next);
                persistProjectTeam();
                return sendJson(res, 200, {
                  ok: true,
                  team: data.team ?? next,
                  applied_to_daemon: true,
                  approval_applied: approvalApplied,
                  source: "daemon",
                });
              } catch (err) {
                if (err?.status === 400) {
                  return sendJson(res, 400, err.upstream || { ok: false, error: "invalid_team_json", errors: [] });
                }
                // Daemon went away mid-request: fall through to the 9P write.
              }
            }
            if (wslProj) {
              if (!project.bus) return wslOffline();
              try {
                writeJsonAtomic(path.join(project.bus, "team.json"), next, 0o644);
              } catch {
                return wslOffline();
              }
              persistProjectTeam();
              return sendJson(res, 200, {
                ok: true,
                team: next,
                applied_to_daemon: false,
                approval_applied: "next_start",
                source: "9p",
              });
            }
            writeJsonAtomic(path.join(project.bus, "team.json"), next, 0o644);
            const entry = findDaemonEntry(project.id);
            const synced = entry?.status === "online" ? await syncTeamToDaemon(project, next) : { ok: false, approval: "next_start" };
            persistProjectTeam();
            return sendJson(res, 200, {
              ok: true,
              team: next,
              applied_to_daemon: synced.ok,
              approval_applied: synced.approval,
            });
          }
        }

        if (method === "GET" && rest === "reports") {
          if (isWslProject(project)) {
            if (daemonMetaFor(project)?.url) {
              try {
                const data = await daemonFetch(project, "/reports", { timeout: 8000 });
                return sendJson(res, 200, {
                  ok: true,
                  runs: Array.isArray(data.runs) ? data.runs : [],
                  archived_runs: listArchivedRuns(project),
                  source: "daemon",
                });
              } catch {}
            }
            if (!project.bus) return sendJson(res, 200, { ok: true, runs: [], archived_runs: [], degraded: true, source: "9p" });
            return sendJson(res, 200, {
              ok: true,
              runs: listWslReportsFrom9p(project),
              archived_runs: listArchivedRuns(project),
              source: "9p",
            });
          }
          return sendJson(res, 200, { ok: true, runs: listReports(project), archived_runs: listArchivedRuns(project) });
        }
        const reportMatch = rest.match(/^reports\/([^/]+)\/([^/]+)$/);
        if (method === "GET" && reportMatch) {
          const runId = decodeURIComponent(reportMatch[1]);
          const name = decodeURIComponent(reportMatch[2]);
          if (isWslProject(project) && daemonMetaFor(project)?.url) {
            try {
              const data = await daemonFetch(project, `/reports/${encodeURIComponent(runId)}/${encodeURIComponent(name)}`, { timeout: 8000 });
              return sendJson(res, 200, { ...data, run_id: runId, name });
            } catch (err) {
              if (err?.status === 404) return sendJson(res, 404, { ok: false, error: "not_found" });
            }
          }
          const markdown = readReport(project, runId, name);
          if (markdown == null) return sendJson(res, 404, { ok: false, error: "not_found" });
          if (isWslProject(project)) {
            const entry = decorateWslReportEntry(project, { name, path: path.join(project.bus, "v2", "runs", runId, name) });
            return sendJson(res, 200, { ok: true, run_id: runId, name, markdown, ...entry, source: "9p" });
          }
          return sendJson(res, 200, { ok: true, run_id: runId, name, markdown });
        }

        const memberPatch = method === "PATCH" && rest.match(/^members\/([^/]+)$/);
        if (memberPatch) {
          const id = decodeURIComponent(memberPatch[1]);
          const body = await readJsonBody(req).catch(() => null);
          if (!isPlainObject(body) || Object.keys(body).length === 0) return sendJson(res, 400, { ok: false, error: "invalid_request" });
          try {
            const result = await mutateMember(project, id, async () => {
              const meta = daemonMetaFor(project);
              if (meta?.url && meta?.token) {
                try {
                  const saved = await daemonFetch(project, `/members/${encodeURIComponent(id)}`, {
                    method, body, timeout: 80_000,
                  });
                  return { status: 200, body: saved };
                } catch (error) {
                  if (error.upstream || !offlineDaemonConfirmed(project)) throw error;
                }
              }
              if (!project.bus) {
                return { status: 503, body: { ok: false,
                  error: isWslProject(project) ? "wsl_daemon_offline_9p_unavailable" : "daemon_offline_team_unavailable" } };
              }
              const { team } = readTeamFile(project.bus);
              const seed = team?.members?.find(entry => entry?.id === id);
              if (!seed) return { status: 404, body: { ok: false, error: "member_not_found" } };
              if (id === "approver" || seed.is_approver === true) {
                return { status: 409, body: { ok: false, error: "approver_protected" } };
              }
              const { settings, agent } = memberSettings(seed, seed, body);
              applyMemberSettings(seed, settings, agent);
              writeJsonAtomic(path.join(project.bus, "team.json"), { ...team, updated_at: nowIso() }, 0o644);
              const overview = localOverview(project, { view: "members" });
              return { status: 200, body: { ok: true,
                member: overview.members?.find(member => member.id === id) ?? null, restarted: false } };
            });
            return sendJson(res, result.status, result.body);
          } catch (err) {
            return sendJson(res, err.status ?? 502, err.upstream ?? { ok: false, error: err.code || err.message });
          } finally {
            summaryCache.delete(project.id);
            scheduleProjectsPush();
          }
        }
        const channelRoute = method === "POST" && rest.match(/^members\/([^/]+)\/channel$/);
        if (channelRoute) {
          const id = decodeURIComponent(channelRoute[1]);
          const body = await readJsonBody(req).catch(() => null);
          try {
            const result = await mutateMember(project, id, async () => {
              const seed = readTeamFile(project.bus).team?.members?.find(member => member.id === id);
              if (!seed) return { status: 404, body: { ok: false, error: "member_not_found" } };
              if (!channelInfo(seed.cli).supported_channels.includes(body?.channel)) {
                return { status: 400, body: { ok: false, error: "unsupported_channel" } };
              }
              const live = (await daemonFetch(project, "/members")).members.find(member => member.id === id);
              const restart = body.restart === true && memberRecordIsOnline(live);
              if (restart) {
                const stopped = await stopMember(project, id, true);
                if (!stopped.body.ok) return stopped;
              }
              const saved = await daemonFetch(project, `/members/${encodeURIComponent(id)}/channel`, { method, body });
              if (!restart) return { status: 200, body: saved };
              const started = await restartMember(project, id);
              if (started.body.ok) started.body.member = { ...started.body.member, ...channelInfo(seed.cli, body) };
              return started;
            });
            return sendJson(res, result.status, result.body);
          } catch (err) {
            return sendJson(res, err.status ?? 502, err.upstream ?? { ok: false, error: err.message });
          } finally {
            summaryCache.delete(project.id);
            scheduleProjectsPush();
          }
        }
        const nextStartAgentMatch = method === "POST" && rest.match(/^members\/([^/]+)\/next-start-agent$/);
        if (nextStartAgentMatch) {
          const memberId = decodeURIComponent(nextStartAgentMatch[1]);
          if (!MEMBER_ID_RE.test(memberId)) return sendJson(res, 400, { ok: false, error: "invalid_member_id" });
          let body;
          try {
            body = await readJsonBody(req);
          } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }
          if (!isPlainObject(body)) return sendJson(res, 400, { ok: false, error: "invalid_request" });
          const meta = daemonMetaFor(project);
          if (meta?.url && meta?.token) {
            try {
              const data = await daemonFetch(project, `/members/${encodeURIComponent(memberId)}/next-start-agent`, {
                method: "POST", body, timeout: 3000,
              });
              summaryCache.delete(project.id);
              scheduleProjectsPush();
              return sendJson(res, 200, data);
            } catch (err) {
              if (err?.upstream) return sendJson(res, err.status || 400, err.upstream);
            }
          }
          if (!project.bus) return sendJson(res, 503, { ok: false, error: "daemon_offline_team_unavailable" });
          const teamPath = path.join(project.bus, "team.json");
          const team = readJsonSafe(teamPath, null);
          if (!team || !Array.isArray(team.members)) return sendJson(res, 404, { ok: false, error: "team_not_found" });
          const member = team.members.find((entry) => entry?.id === memberId);
          if (!member) return sendJson(res, 404, { ok: false, error: "member_not_found" });
          const built = buildNextStartAgent(member, body);
          if (!built.ok) return sendJson(res, 400, { ok: false, error: built.error, detail: built.detail });
          if (!getCli(normalizeCliName(built.desired.cli))) return sendJson(res, 400, { ok: false, error: "invalid_agent_config", detail: "unknown cli" });
          const candidate = { ...team, members: team.members.map((entry) => entry?.id === memberId ? { ...entry, ...built.desired } : entry) };
          const errors = validateTeam(candidate);
          if (errors.length) {
            logHubError("config_invalid", project.id, Object.assign(new Error("invalid_agent_config"), {
              code: "invalid_agent_config", errors,
            }), { status: 400 });
            return sendJson(res, 400, { ok: false, error: "invalid_agent_config", errors });
          }
          const staged = stageNextStartAgentOnTeam(team, memberId, body, { now: nowIso() });
          if (!staged.ok) return sendJson(res, staged.error === "member_not_found" ? 404 : 400, { ok: false, error: staged.error });
          writeJsonAtomic(teamPath, { ...team, updated_at: nowIso() }, 0o644);
          summaryCache.delete(project.id);
          scheduleProjectsPush();
          return sendJson(res, 200, { ok: true, ...nextStartAgentProjection(staged.member, null) });
        }
        const groupMutation = method === 'POST' && (rest === 'threads' || /^threads\/[^/]+\/members$/.test(rest));
        const groupRemoval = method === 'DELETE' && /^threads\/[^/]+(?:\/members(?:\/[^/]+)?)?$/.test(rest);
        if (groupMutation || groupRemoval) {
          const body = await readJsonBody(req).catch(() => null);
          if (!body) return sendJson(res, 400, { ok: false, error: 'invalid_request' });
          try {
            const data = await daemonFetch(project, `/${rest}`, { method, body });
            const ids = groupRemoval ? data.removed_members?.filter(id => Array.isArray(body.stop_members) && body.stop_members.includes(id))
              : body.auto_start !== false && Array.isArray(body.members) ? body.members : [];
            const changed = [];
            for (const id of new Set(ids)) {
              const result = await mutateMember(project, id, () => groupRemoval ? stopMember(project, id) : restartMember(project, id));
              if (result.body.ok && (groupRemoval ? result.body.stopped !== false : result.body.restarted)) changed.push(id);
              if (!result.body.ok) (data.member_errors ??= []).push({ id, error: result.body.error });
            }
            data[groupRemoval ? 'stopped_members' : 'started_members'] = changed;
            return sendJson(res, 200, data);
          } catch (err) { return sendJson(res, err.status ?? 502, err.upstream ?? { ok: false, error: err.message }); }
        }
        const memberBindMatch = rest.match(/^members\/([^/]+)\/bind$/);
        if (method === "POST" && memberBindMatch) {
          const memberId = decodeURIComponent(memberBindMatch[1]);
          if (!MEMBER_ID_RE.test(memberId)) return sendJson(res, 400, { ok: false, error: "invalid_member_id" });
          let body;
          try {
            body = await readJsonBody(req);
          } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }
          if (!isPlainObject(body)) return sendJson(res, 400, { ok: false, error: "invalid_request" });
          const paneId = body.pane_id == null ? null : Number(body.pane_id);
          if (paneId != null && (!Number.isSafeInteger(paneId) || paneId <= 0 || !["number", "string"].includes(typeof body.pane_id))) {
            return sendJson(res, 400, { ok: false, error: "invalid_pane_id" });
          }
          const windowId = body.window_id == null ? null : Number(body.window_id);
          if (windowId != null && (!Number.isSafeInteger(windowId) || windowId <= 0 || !["number", "string"].includes(typeof body.window_id))) {
            return sendJson(res, 400, { ok: false, error: "invalid_window_id" });
          }
          const result = await mutateMember(project, memberId, () => bindMemberToPane(project, memberId, { paneId, windowId }));
          summaryCache.delete(project.id);
          scheduleProjectsPush();
          return sendJson(res, result.status, result.body);
        }

        const memberAgentAction = rest.match(/^members\/([^/]+)\/(retry-quota|switch-agent)$/);
        if (method === "POST" && memberAgentAction) {
          if (!local || !/^application\/json\b/i.test(req.headers["content-type"] ?? "")) {
            return sendJson(res, 403, { ok: false, error: "member_action_forbidden" });
          }
          const memberId = decodeURIComponent(memberAgentAction[1]);
          if (!MEMBER_ID_RE.test(memberId)) return sendJson(res, 400, { ok: false, error: "invalid_member_id" });
          let body;
          try { body = await readJsonBody(req, 8192); } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }
          try {
            const result = await daemonFetch(project, `/members/${encodeURIComponent(memberId)}/${memberAgentAction[2]}`, {
              method, body, timeout: 80_000,
            });
            return sendJson(res, 200, result);
          } catch (err) {
            return sendJson(res, err.status ?? 503, err.upstream ?? { ok: false, error: "member_runtime_unavailable" });
          } finally {
            summaryCache.delete(project.id);
            scheduleProjectsPush();
          }
        }

        // ---- single-member restart (must run before the daemon proxy whitelist) ----
        const memberRestartMatch = rest.match(/^members\/([^/]+)\/restart$/);
        if (method === "POST" && memberRestartMatch) {
          const memberId = decodeURIComponent(memberRestartMatch[1]);
          if (!MEMBER_ID_RE.test(memberId)) return sendJson(res, 400, { ok: false, error: "invalid_member_id" });
          try {
            await readRawBody(req, 8192); // optional `{}` body; drain it so keep-alive stays sane
          } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }
          const result = await restartMember(project, memberId);
          summaryCache.delete(project.id);
          scheduleProjectsPush();
          return sendJson(res, result.status, result.body);
        }

        // ---- single-member stop ("下班") ----
        const memberStopMatch = rest.match(/^members\/([^/]+)\/stop$/);
        if (method === "POST" && memberStopMatch) {
          const memberId = decodeURIComponent(memberStopMatch[1]);
          if (!MEMBER_ID_RE.test(memberId)) {
            return sendJson(res, 400, { ok: false, error: "invalid_member_id" });
          }
          try {
            await readRawBody(req, 8192);
          } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }
          const result = await stopMember(project, memberId);
          summaryCache.delete(project.id);
          scheduleProjectsPush();
          return sendJson(res, result.status, result.body);
        }

        // ---- single-member leave ("放假") ----
        const memberLeaveMatch = rest.match(/^members\/([^/]+)\/leave$/);
        if (method === "POST" && memberLeaveMatch) {
          const memberId = decodeURIComponent(memberLeaveMatch[1]);
          if (!MEMBER_ID_RE.test(memberId)) {
            return sendJson(res, 400, { ok: false, error: "invalid_member_id" });
          }
          try {
            await readRawBody(req, 8192);
          } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }
          const result = await leaveMember(project, memberId);
          summaryCache.delete(project.id);
          scheduleProjectsPush();
          return sendJson(res, result.status, result.body);
        }

        // ---- single-member dismiss ("开除") ----
        const memberDismissMatch = rest.match(/^members\/([^/]+)\/dismiss$/);
        const memberDeleteMatch = method === "DELETE" ? rest.match(/^members\/([^/]+)$/) : null;
        if ((method === "POST" && memberDismissMatch) || memberDeleteMatch) {
          const memberId = decodeURIComponent((memberDismissMatch || memberDeleteMatch)[1]);
          if (!MEMBER_ID_RE.test(memberId)) {
            return sendJson(res, 400, { ok: false, error: "invalid_member_id" });
          }
          if (method === "POST") {
            try {
              await readRawBody(req, 8192);
            } catch {
              return sendJson(res, 400, { ok: false, error: "invalid_request" });
            }
          }
          const result = await mutateMember(project, memberId, () => dismissMember(project, memberId));
          summaryCache.delete(project.id);
          scheduleProjectsPush();
          return sendJson(res, result.status, result.body);
        }

        if (rest === "approval/config") {
          const meta = daemonMetaFor(project);
          const configured = Boolean(meta?.url && meta?.token);
          const offline = () => offlineApprovalConfig(project.bus || path.join(project.root, ".agent-bus"), configured || Boolean(findDaemonEntry(project.id)));
          if (method === "GET") {
            if (!project.bus && !configured) return sendJson(res, 503, { ok: false, error: "daemon_offline_team_unavailable" });
            if (configured) {
              try {
                return sendJson(res, 200, onlineApprovalConfig(await daemonFetch(project, "/approval/config")));
              } catch {}
            }
            return sendJson(res, 200, offline());
          }
          if (method !== "PUT") return sendJson(res, 405, { ok: false, error: "method_not_allowed" });
          let body;
          try {
            body = await readJsonBody(req);
          } catch {
            return sendJson(res, 400, { ok: false, error: "invalid_request" });
          }

          const { request, mode, policy, approver_model: approverModel, error, errors } = approvalUpdate(body);
          if (error) {
            logHubError("config_invalid", project.id, Object.assign(new Error(String(error)), {
              code: String(error), errors,
            }), { status: 400 });
            return sendJson(res, 400, { ok: false, error, ...(errors ? { errors } : {}) });
          }
          if (configured) {
            try {
              const data = await daemonFetch(project, `/${rest}`, {
                method: "PUT",
                body: request,
                timeout: APPROVAL_WRITE_TIMEOUT_MS,
              });
              summaryCache.delete(project.id);
              scheduleProjectsPush();
              return sendJson(res, 200, { ...onlineApprovalConfig(data), applied: "hot" });
            } catch (err) {
              if (err?.upstream) return sendJson(res, err.status, { ...err.upstream, daemon_offline: false });
              const live = await fetch(`${meta.url}/health`, { signal: AbortSignal.timeout(800) }).catch(() => null);
              if (live?.ok) return sendJson(res, 504, { ok: false, error: "approval_update_unconfirmed" });
            }
          }
          if (!mode && !policy && !approverModel) return sendJson(res, 503, { ...offline(), ok: false, error: "daemon_offline" });
          if (!project.bus) return sendJson(res, 503, { ok: false, error: "daemon_offline_team_unavailable" });
          let approverModelApply = null;
          if (approverModel) {
            const configPath = path.join(project.bus, "v2", "approver.json");
            const beforeModel = resolveApproverModel({ configPath, env: process.env, applyTiming: "next_start" });
            if (beforeModel.env_override) {
              return sendJson(res, 409, { ok: false, error: "approver_model_env_override", approver_model: beforeModel });
            }
            try {
              writeApproverModelFile(configPath, approverModel);
            } catch (err) {
              logHubError("config_invalid", project.id, err, { reason: "approver_config_write_failed" });
              return sendJson(res, 400, { ok: false, error: "approver_config_write_failed", detail: String(err?.message || err) });
            }
            const afterModel = resolveApproverModel({ configPath, env: process.env, applyTiming: "next_start" });
            approverModelApply = { applied: false, apply_timing: "next_start", effective_model: afterModel.effective_model, previous_model: beforeModel.effective_model };
          }
          if (mode || policy) {
            try {
              persistApprovalConfig(project.bus, mode, policy, writeJsonAtomic);
            } catch (err) {
              logHubError("config_invalid", project.id, err, { reason: "team_write_failed" });
              return sendJson(res, 400, { ok: false, error: "team_write_failed", detail: err.message });
            }
          }
          summaryCache.delete(project.id);
          scheduleProjectsPush();
          return sendJson(res, 200, { ...offline(), applied: "next_start",
            ...(approverModelApply ? { prev_approver_model: approverModelApply.previous_model, approver_model_apply: approverModelApply } : {}) });
        }
        if (/^approval\/allowlist(\/.*)?$/.test(rest)) {
          const meta = daemonMetaFor(project);
          let alive = false;
          if (meta?.url) {
            try {
              const r = await fetch(`${meta.url}/health`, { signal: AbortSignal.timeout(800) });
              alive = r.ok;
            } catch {}
          }
          if (!meta?.url || !meta?.token || !alive) {
            return sendJson(res, 503, { ok: false, error: "daemon_offline" });
          }
          // Online: fall through to the generic whitelisted proxy below.
        }

        if (method === "GET" && ["snapshot", "members", "jobs", "runs", "activity"].includes(rest)) {
          return sendJson(res, 200, await readProjectOverview(project, rest, url.search));
        }

        if (method === "POST" && /^approvals\/[^/]+\/dismiss$/.test(rest)) {
          try {
            const body = await readJsonBody(req);
            const result = await daemonFetch(project, `/${rest}`, { method, body });
            return sendJson(res, 200, result);
          } catch (err) {
            return sendJson(res, err.status ?? 502, err.upstream ?? { ok: false, error: err.code || err.message });
          } finally {
            summaryCache.delete(project.id);
            scheduleProjectsPush();
          }
        }

        // ---- single-project proxy (whitelisted daemon API surface) ----
        if (/^(snapshot|members|threads|inbox|messages|runs|jobs|merge-queue|approval|approvals|hook|reconcile|mcp|memory|memories|gc|recovery|scripts|agent-sessions)(\/.*)?$/.test(rest)) {
          const mounted = mounts.get(project.id);
          if (mounted) {
            req.headers.authorization = `Bearer ${mounted.meta.token}`;
            return await mounted.handleRequest(req, res, `/${rest}${url.search}`);
          }
          const meta = daemonMetaFor(project);
          if (!meta?.url || !meta?.token) return sendJson(res, 502, { ok: false, error: "daemon_unreachable" });
          const rawBody = ["GET", "HEAD"].includes(method) ? null : await readRawBody(req);
          const upstreamUrl = `${meta.url}/${rest}${url.search || ""}`;
          let upstream;
          try {
            upstream = await fetch(upstreamUrl, {
              method,
              headers: {
                Authorization: `Bearer ${meta.token}`,
                "X-Orch-Principal": "human",
                ...(rawBody && rawBody.length > 0 ? { "Content-Type": req.headers["content-type"] || "application/json" } : {}),
              },
              body: rawBody && rawBody.length > 0 ? rawBody : undefined,
              signal: AbortSignal.timeout(proxyTimeoutMs(method, rest)),
            });
          } catch {
            return sendJson(res, 502, { ok: false, error: "daemon_unreachable" });
          }
          const buf = Buffer.from(await upstream.arrayBuffer());
          const ctype = String(upstream.headers.get("content-type") || "");
          res.writeHead(upstream.status, {
            "Content-Type": ctype || "application/json; charset=utf-8",
            "Content-Length": buf.length,
          });
          return res.end(buf);
        }

        return sendJson(res, 404, { ok: false, error: "not_found" });
      }

      // ---- aggregated SSE ----
      if (method === "GET" && pathname === "/api/events") {
        res.writeHead(200, {
          "Content-Type": "text/event-stream; charset=utf-8",
          "Cache-Control": "no-cache, no-transform",
          Connection: "keep-alive",
          "X-Accel-Buffering": "no",
        });
        res.write(": connected\n\n");
        sseClients.add(res);
        req.on("close", () => sseClients.delete(res));
        const projects = await listSummaries();
        // Daemon tokens are hub-internal proxy credentials; never broadcast them.
        const publicDaemons = registry.daemons.map(({ token, ...rest }) => rest);
        sseWrite(res, "hello", { projects, daemons: publicDaemons });
        return;
      }

      return sendJson(res, 404, { ok: false, error: `not_found:${pathname}` });
    } catch (err) {
      const id = pathname.match(/^\/api\/(?:projects|teams)\/([^/]+)/)?.[1] || "";
      logHubError("request_failed", id, err, { status: err?.status ?? 400 });
      return sendJson(res, 400, { ok: false, error: String(err?.message || err) });
    }
  });

  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, host, resolve);
  });

  const addr = server.address();
  const actualPort = typeof addr === "object" && addr ? addr.port : port;
  hubMeta = {
    pid: process.pid,
    url: `http://${host}:${actualPort}`,
    host,
    port: actualPort,
    registry: registryFile,
    started_at: nowIso(),
  };
  writeJsonAtomic(hubJsonPath, hubMeta, 0o600);
  log(`[orch-hub] listening on ${hubMeta.url} (pid=${hubMeta.pid}, registry=${registryFile})`);

  if (unified) await Promise.allSettled(registry.projects
    .filter((project) => project.control_plane === "mounted")
    .map((project) => startProjectDaemon(project)));

  // Reconnect upstream subscriptions for daemons already marked online after a hub restart.
  for (const d of registry.daemons) {
    if (d.status !== "online") continue;
    const project = findProject(d.project_id);
    if (project) ensureUpstream(project);
  }

  let stopped = false;
  async function shutdown(reason = "manual") {
    if (stopped) return;
    stopped = true;
    log(`[orch-hub] shutting down (${reason})`);
    clearInterval(healthTimer);
    clearInterval(sseHeartbeat);
    if (wslScanTimer) clearInterval(wslScanTimer);
    if (wslWatcher) {
      try { wslWatcher.close(); } catch {}
    }
    if (approvalsTimer) clearTimeout(approvalsTimer);
    await ephemeral.stop();
    if (projectsTimer) clearTimeout(projectsTimer);
    for (const id of [...upstreams.keys()]) dropUpstream(id);
    for (const c of sseClients) {
      try {
        c.end();
      } catch {}
    }
    sseClients.clear();
    await mounts.stop();
    await new Promise((r) => server.close(r));
    try {
      fs.unlinkSync(hubJsonPath);
    } catch {}
  }

  return {
    server,
    meta: hubMeta,
    registry,
    hubToken,
    stop: shutdown,
    buildSummary,
    listSummaries,
  };
}

// ---------------- CLI entry ----------------

if (isMain(import.meta.url)) {
  const nodeErr = localWslNodeError();
  if (nodeErr) {
    console.error(JSON.stringify(nodeErr));
    process.exit(1);
  }
  const args = parseCliArgs(process.argv.slice(2));
  const host = String(args.host || "127.0.0.1");
  const port = args.port != null ? Number(args.port) : 4318;
  const registryPath = path.resolve(String(args.registry || defaultRegistryPath()));
  startHub({ host, port, registryPath, unified: !args["legacy-daemons"] })
    .then((hub) => {
      for (const sig of ["SIGINT", "SIGTERM"]) {
        process.on(sig, async () => {
          await hub.stop(sig);
          process.exit(0);
        });
      }
    })
    .catch((err) => {
      console.error(`[orch-hub] fatal: ${err?.message || err}`);
      process.exit(1);
    });
}
