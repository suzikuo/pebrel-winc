#!/usr/bin/env node
// Autonomous Small-Model Approver Daemon ("审批员") for Pebrel Multi-Agent Orchestration.
// Runs in its own Pebrel tab (or background process), continuously watching all workers
// listed in `.agent-bus/<task-id>/manifest.json` so the Coordinator ("主控") stays
// 100% non-blocking and never has to manually approve routine worker permission prompts.
//
// Security funnel:
//   1. Never touches coordinator pane or unrelated panes outside manifest/explicit targets.
//   2. Layer 2 deterministic rules & hard red lines (`preauth.mjs`, 0ms / 0 tokens).
//   3. Layer 3 smallest-model stateless safety referee (`approver` role from team.json, e.g. qodercli:DeepSeek-Flash)
//      for gray-area commands that passed all hard red lines & path-scope checks.
//   4. Appends every allow to `<task-dir>/audit.log` (live-rendered in Task Board `5:Audit`)
//      and syncs worker `done` sentinels into `manifest.json`.

import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { evaluatePreauth, recordAuditAllow } from "./preauth.mjs";
import { parseAttentionScreen, parseLlmGuardSpec, invokeLlmGuard } from "./coord-wait.mjs";
import { readProjectTeam, resolveApproverSpec } from "./team.mjs";
import { defaultGuardSpec } from "./cli-catalog.mjs";
import {
  computeApprovalFingerprint,
  removePendingApproval,
  summarizeApprovalZh,
  upsertPendingApproval,
} from "./approvals-store.mjs";

const SCRIPT_PATH = fileURLToPath(import.meta.url);

// Cache Layer-3 LLM "allow" judgments for repeated identical commands, so the
// guard CLI is not spawned again for the same inspection/build command.
const LLM_ALLOW_CACHE_TTL_MS = 10 * 60_000;
const LLM_ALLOW_CACHE_MAX = 500;
const llmAllowCache = new Map();

function llmAllowCacheHit(key) {
  const expiresAt = llmAllowCache.get(key);
  if (!expiresAt) return false;
  if (expiresAt < Date.now()) {
    llmAllowCache.delete(key);
    return false;
  }
  return true;
}

function llmAllowCacheSet(key) {
  if (llmAllowCache.size >= LLM_ALLOW_CACHE_MAX) llmAllowCache.clear();
  llmAllowCache.set(key, Date.now() + LLM_ALLOW_CACHE_TTL_MS);
}

const HELP = `Pebrel Autonomous Approver Daemon (审批员)

Usage:
  node approver-daemon.mjs --bus <repo/.agent-bus> [--task <task-id>] [--root <project_root>]
                           [--read-root <dir>]... [--model <cli:model[:effort]>]
                           [--poll-ms 1500] [--max-approvals 64] [--notify-pane <pane_id>]
                           [--launch tab] [--window <id>] [--no-focus-back] [--once]
                           [--watch-only]

Notes:
  - With --launch tab: opens/reuses a dedicated Pebrel tab (<slug>/审批员 or <slug>/任务池守护),
    returns focus to the caller pane, and runs the daemon inside that tab.
  - --watch-only: keep syncing task-pool done sentinels, waking PM, and auto-dispatching jobs,
    but skip all permission scanning/approval (no L2 rules, no L3 guard CLI spawn). Use this when
    the approver is intentionally off but the pool still needs a consumer.
  - Dynamically reloads manifest.json every cycle so newly spawned workers are automatically guarded.`;

function parseCliArgs(argv) {
  const out = { "read-root": [], pane: [] };
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (!a.startsWith("--")) continue;
    const m = a.match(/^--([^=]+)=(.*)$/);
    const key = m ? m[1] : a.slice(2);
    let val = m ? m[2] : true;
    if (!m) {
      const next = argv[i + 1];
      if (next !== undefined && !next.startsWith("--")) {
        val = next;
        i += 1;
      }
    }
    if (key === "read-root" || key === "pane") out[key].push(String(val));
    else out[key] = val;
  }
  return out;
}

function getCli() {
  return process.env.PEBREL_CLI || process.env.NEBULA_CLI || "pebrel";
}

function runPebrelJson(args, timeoutMs = 8000) {
  const r = spawnSync(getCli(), args, {
    encoding: "utf8",
    windowsHide: true,
    timeout: timeoutMs,
  });
  if (r.error) return { ok: false, error: r.error.message };
  if (r.status !== 0) {
    return { ok: false, error: (r.stderr || r.stdout || `exit ${r.status}`).trim().slice(0, 240) };
  }
  try {
    return JSON.parse(r.stdout);
  } catch (e) {
    return { ok: false, error: `parse: ${e.message}` };
  }
}

function readJsonSafe(filePath) {
  try {
    return JSON.parse(fs.readFileSync(filePath, "utf8"));
  } catch {
    return null;
  }
}

function deriveSlug(taskId) {
  if (!taskId) return "agent";
  const stripped = String(taskId).replace(/^\d{8}-(?:\d+-)?/, "");
  return (stripped || taskId).slice(0, 12);
}

function isApproverTab(tab) {
  const label = String(tab?.label || "");
  if (/(?:^|\/)(?:approver|审批员|任务池守护)$/i.test(label)) return true;
  return (tab?.panes || []).some((p) =>
    /^(?:agent-approver|agent-pool-watch)(?::|$)/i.test(String(p.title || "")),
  );
}

function findTabIndexForPane(snapshot, windowId, paneId) {
  const win = (snapshot?.windows || []).find((w) => Number(w.id) === Number(windowId));
  if (!win) return null;
  for (const tab of win.tabs || []) {
    if ((tab.panes || []).some((p) => Number(p.id) === Number(paneId))) return tab.index;
  }
  return null;
}

function launchInTab(args) {
  const busDir = path.resolve(String(args.bus || path.join(args.root || process.cwd(), ".agent-bus")));
  const projectRoot = path.resolve(String(args.root || path.dirname(busDir)));
  const taskId = args.task ? String(args.task) : "";
  const slug = deriveSlug(taskId);
  const watchOnly = Boolean(args["watch-only"] || args["no-approve"]);
  const tabLabel = `${slug}/${watchOnly ? "任务池守护" : "审批员"}`;
  const callerPane = process.env.PEBREL_PANE_ID ? Number(process.env.PEBREL_PANE_ID) : null;

  // Check if an approver tab already exists in the target window
  const snap = runPebrelJson(["ctl", "snapshot"], 8000);
  let targetWindow = args.window != null ? Number(args.window) : null;
  if (snap?.ok) {
    const wins = snap.result?.windows || [];
    const win =
      wins.find((w) => targetWindow != null && Number(w.id) === targetWindow) ||
      wins.find((w) => (w.tabs || []).some((t) => (t.panes || []).some((p) => Number(p.id) === callerPane))) ||
      wins[0];
    if (win) {
      targetWindow = win.id;
      const existing = (win.tabs || []).find((t) => isApproverTab(t) && String(t.label || "") === tabLabel);
      if (existing && existing.panes?.[0]) {
        return {
          ok: true,
          reused: true,
          window_id: win.id,
          tab_index: existing.index,
          pane_id: existing.panes[0].id,
          tab_label: existing.label,
        };
      }
    }
  }

  const childArgs = ["node", SCRIPT_PATH, "--bus", busDir, "--root", projectRoot];
  if (taskId) childArgs.push("--task", taskId);
  if (args.model) childArgs.push("--model", String(args.model));
  if (args["poll-ms"]) childArgs.push("--poll-ms", String(args["poll-ms"]));
  if (args["max-approvals"]) childArgs.push("--max-approvals", String(args["max-approvals"]));
  if (args["notify-pane"]) childArgs.push("--notify-pane", String(args["notify-pane"]));
  else if (callerPane) childArgs.push("--notify-pane", String(callerPane));
  if (watchOnly) childArgs.push("--watch-only");
  for (const rr of args["read-root"] || []) childArgs.push("--read-root", path.resolve(rr));

  const tabNewArgs = ["tab", "new", "--cwd", projectRoot];
  if (targetWindow != null) tabNewArgs.push("--window", String(targetWindow));
  tabNewArgs.push("--command", ...childArgs);

  const created = runPebrelJson(tabNewArgs, 12000);
  if (!created?.ok || !created.result?.action?.pane_id) {
    return { ok: false, error: created?.error || "pebrel tab new failed" };
  }
  const windowId = created.result.action.window_id;
  const paneId = created.result.action.pane_id;
  const tabIndex = findTabIndexForPane(created.result.snapshot, windowId, paneId);
  if (tabIndex != null) {
    runPebrelJson(["tab", "rename", String(tabIndex), tabLabel, "--window", String(windowId)], 6000);
  }
  let focusedBack = false;
  if (!args["no-focus-back"] && callerPane && callerPane !== paneId) {
    const f = runPebrelJson(["ctl", "focus", "--pane", String(callerPane), "--window", String(windowId)], 5000);
    focusedBack = Boolean(f?.ok);
  }
  return {
    ok: true,
    reused: false,
    window_id: windowId,
    tab_index: tabIndex,
    pane_id: paneId,
    tab_label: tabLabel,
    focused_back: focusedBack,
  };
}

function nowTime() {
  return new Date().toTimeString().slice(0, 8);
}

function hashText(s) {
  return crypto.createHash("sha1").update(String(s || "")).digest("hex").slice(0, 12);
}

function readDoneSentinel(donePath) {
  if (!fs.existsSync(donePath)) return null;
  try {
    const st = fs.statSync(donePath);
    if (!st.size) return null;
    const raw = fs.readFileSync(donePath, "utf8").replace(/^\uFEFF/, "").trim();
    const first = raw.split(/\r?\n/)[0].trim();
    const m = first.match(/^([^:]+):([^:]+):(DONE|FAILED)$/);
    if (!m) return null;
    return { task: m[1].trim(), worker: m[2].trim(), status: m[3] };
  } catch {
    return null;
  }
}

function resolveTaskDirs(busDir, specificTask) {
  if (specificTask) {
    const td = path.join(busDir, specificTask);
    return fs.existsSync(td) ? [{ taskId: specificTask, taskDir: td }] : [];
  }
  try {
    return fs
      .readdirSync(busDir, { withFileTypes: true })
      .filter((d) => d.isDirectory())
      .map((d) => ({ taskId: d.name, taskDir: path.join(busDir, d.name) }))
      .filter((x) => fs.existsSync(path.join(x.taskDir, "manifest.json")));
  } catch {
    return [];
  }
}

function isPmOrchestrationCommand(cmd) {
  const s = String(cmd || "").trim();
  if (/^(?:pebrel\s+(?:pane\s+(?:list|read|send)|agent\s+(?:list|read|send)|ctl\s+(?:snapshot|notify-pane|prompt))|node\s+["']?[^\s"']*mailbox\.mjs["']?\s+(?:job-add|job-list|status|check|init|audit))\b/i.test(s)) {
    return true;
  }
  // Multi-statement PowerShell batch of mailbox.mjs / pebrel coordination calls (e.g. $mb = "...mailbox.mjs"; node $mb job-add ...)
  if (/mailbox\.mjs/i.test(s) && /\b(?:job-add|job-list|status|check|init|audit)\b/i.test(s)) {
    const parts = s.split(/[;\r\n]+/).map((p) => p.trim()).filter(Boolean);
    if (
      parts.length > 0 &&
      parts.every(
        (p) =>
          /^\$[A-Za-z_][A-Za-z0-9_]*\s*=\s*["'][^"']+["']$/.test(p) ||
          /^node\s+(?:\$[A-Za-z_][A-Za-z0-9_]*|["']?[^\s"']*mailbox\.mjs["']?)\s+(?:job-add|job-list|status|check|init|audit)\b/i.test(p) ||
          /^pebrel\s+(?:pane\s+(?:list|read|send)|agent\s+(?:list|read|send)|ctl\s+(?:snapshot|notify-pane|prompt))\b/i.test(p) ||
          /^Write-Output\b/i.test(p),
      )
    ) {
      return true;
    }
  }
  return false;
}

const ROLE_ALIASES = {
  dev: ["dev", "研发", "开发", "实现", "impl", "engineer"],
  qa: ["qa", "测试", "test", "验证"],
  pm: ["pm", "产品", "产品经理"],
  review: ["review", "审查", "reviewer"],
  helper: ["helper", "杂工"],
};

export function matchesJobRole(worker, jobRole) {
  const req = String(jobRole || "dev").trim().toLowerCase();
  if (!req || req === "*" || req === "any") return true;
  const id = String(worker?.id || "").trim().toLowerCase();
  const role = String(worker?.role || "").trim().toLowerCase();
  const roleTag = String(worker?.role_tag || "").trim().toLowerCase();
  const caps = Array.isArray(worker?.capabilities)
    ? worker.capabilities.map((c) => String(c).trim().toLowerCase())
    : [];

  if (roleTag === req || caps.includes(req) || id === req || role === req) return true;
  if (id.startsWith(`${req}-`) || id.startsWith(`${req}_`)) return true;

  for (const aliases of Object.values(ROLE_ALIASES)) {
    if (aliases.includes(req)) {
      if (
        aliases.includes(roleTag) ||
        aliases.some((a) => caps.includes(a)) ||
        aliases.some((a) => role.includes(a)) ||
        aliases.some((a) => id === a || id.startsWith(`${a}-`) || id.startsWith(`${a}_`))
      ) {
        return true;
      }
    }
  }
  return false;
}

function resolveMaybeRel(baseDir, p) {
  if (!p) return null;
  const s = String(p).trim();
  if (!s) return null;
  return path.isAbsolute(s) ? s : path.join(baseDir, s);
}

function fileNonEmpty(filePath) {
  try {
    return fs.statSync(filePath).size > 0;
  } catch {
    return false;
  }
}

/**
 * Pure pool assignment selector ("任务池自动补位").
 * Returns [{ worker, job, briefPath, reportPath, donePath }] for ready queued jobs
 * whose dependencies are all `done`, brief.md is non-empty, and a matching idle worker pane is free.
 */
export function selectNextPoolAssignments(manifest, paneById, opts = {}) {
  if (!manifest || !Array.isArray(manifest.jobs) || manifest.jobs.length === 0) return [];
  const taskDir = opts.taskDir || "";
  const coordPaneId = manifest.coordinator?.pane_id != null ? Number(manifest.coordinator.pane_id) : null;
  const requireBrief = opts.requireBrief !== false;

  const jobStateById = new Map();
  for (const j of manifest.jobs) jobStateById.set(String(j.id || ""), String(j.state || "queued"));

  const eligibleJobs = manifest.jobs
    .map((job, idx) => ({ job, idx }))
    .filter(({ job }) => {
      if (!job || typeof job !== "object") return false;
      if (String(job.state || "queued") !== "queued") return false;
      const deps = Array.isArray(job.depends_on) ? job.depends_on : [];
      if (deps.some((d) => !["done", "finished", "verified"].includes(String(jobStateById.get(d) || "queued")))) {
        return false;
      }
      if (requireBrief && taskDir) {
        const bp = resolveMaybeRel(taskDir, job.brief || `jobs/${job.id}/brief.md`);
        if (!bp || !fileNonEmpty(bp)) return false;
      }
      return true;
    })
    .sort((a, b) => {
      const pa = Number.isFinite(Number(a.job.priority)) ? Number(a.job.priority) : 100;
      const pb = Number.isFinite(Number(b.job.priority)) ? Number(b.job.priority) : 100;
      return pa !== pb ? pa - pb : a.idx - b.idx;
    });

  if (eligibleJobs.length === 0) return [];

  const freeWorkers = (manifest.workers || []).filter((w) => {
    if (!w || typeof w !== "object") return false;
    const pid = w.pane_id != null ? Number(w.pane_id) : null;
    if (!pid || pid === coordPaneId) return false;
    if (w.current_job) return false;
    const ws = String(w.state || "idle").toLowerCase();
    if (ws === "running" || ws === "disabled" || ws === "paused") return false;
    const pane = paneById.get(pid);
    if (!pane) return false;
    return pane.task_state === "idle" || pane.task_state === "finished";
  });

  const usedWorkerIds = new Set();
  const assignments = [];
  for (const { job } of eligibleJobs) {
    const worker = freeWorkers.find(
      (w) => !usedWorkerIds.has(String(w.id)) && matchesJobRole(w, job.role || "dev"),
    );
    if (!worker) continue;
    usedWorkerIds.add(String(worker.id));
    const jid = String(job.id);
    assignments.push({
      worker,
      job,
      briefPath: resolveMaybeRel(taskDir, job.brief || `jobs/${jid}/brief.md`),
      reportPath: resolveMaybeRel(taskDir, job.report || `jobs/${jid}/report.md`),
      donePath: resolveMaybeRel(taskDir, job.done || `jobs/${jid}/done`),
    });
  }
  return assignments;
}

function writeJsonAtomic(filePath, obj) {
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  const tmp = `${filePath}.${process.pid}.tmp`;
  fs.writeFileSync(tmp, `${JSON.stringify(obj, null, 2)}\n`, "utf8");
  fs.renameSync(tmp, filePath);
}

function inferWorkerPolicy(worker, team) {
  if (worker.approve) return String(worker.approve).toLowerCase();
  if (worker.worktree) return "worktree";
  const members = team?.members || [];
  const match = members.find(
    (m) =>
      String(m.id || "").toLowerCase() === String(worker.id || "").toLowerCase() ||
      String(m.role || "") === String(worker.role || ""),
  );
  if (match?.approve) return String(match.approve).toLowerCase();
  return "mailbox";
}

function isPmWorker(worker) {
  const id = String(worker.id || "").toLowerCase();
  const role = String(worker.role || "");
  return id === "pm" || role.includes("产品");
}

async function runDaemon(args) {
  const busDir = path.resolve(String(args.bus || path.join(args.root || process.cwd(), ".agent-bus")));
  const projectRoot = path.resolve(String(args.root || path.dirname(busDir)));
  const specificTask = args.task ? String(args.task) : null;
  const pollMs = Math.max(800, Number(args["poll-ms"] ?? 1500));
  const maxApprovals = Math.max(8, Number(args["max-approvals"] ?? 256));
  const extraReadRoots = (args["read-root"] || []).map((p) => path.resolve(p));
  const notifyPane = args["notify-pane"] ? Number(args["notify-pane"]) : null;
  const once = Boolean(args.once);
  const watchOnly = Boolean(args["watch-only"] || args["no-approve"]);

  const team = readProjectTeam(projectRoot);
  const modelSpecRaw = args.model || resolveApproverSpec(team) || defaultGuardSpec();
  const guardSpec = parseLlmGuardSpec(modelSpecRaw);

  // Set terminal title so agent-board / dedup recognizes this pane
  try {
    const titlePrefix = watchOnly ? "agent-pool-watch" : "agent-approver";
    process.stdout.write(`\x1b]0;${titlePrefix}:${deriveSlug(specificTask || path.basename(projectRoot))}\x07`);
  } catch {}

  console.log("================================================================");
  console.log(`  PEBREL APPROVER DAEMON (审批员)`);
  console.log(`  Project : ${projectRoot}`);
  console.log(`  Bus     : ${busDir}`);
  console.log(`  Task    : ${specificTask || "(all tasks in bus)"}`);
  console.log(`  Mode    : ${watchOnly ? "WATCH-ONLY (task pool + PM wake, approvals OFF)" : "APPROVER + TASK POOL"}`);
  console.log(`  Model   : ${guardSpec ? guardSpec.label : "OFF (deterministic L2 only)"}`);
  console.log(`  Notify  : ${notifyPane ? `pane ${notifyPane}` : "none"}`);
  console.log("================================================================");

  const escalatedHashes = new Map(); // paneId -> last escalated screen hash
  const notifiedDone = new Set(); // "taskId:workerId:status"
  const lastApprovedAt = new Map(); // paneId -> timestamp
  let totalApproved = 0;
  let totalEscalated = 0;

  function sendNotify(title, message) {
    if (!notifyPane) return;
    runPebrelJson(
      ["ctl", "notify-pane", "--pane", String(notifyPane), "--title", title, "--message", message],
      5000,
    );
  }

  function readPaneScreen(paneId, windowId, lines = 120) {
    const cmdArgs = ["pane", "read", String(paneId), "--lines", String(lines)];
    if (windowId != null) cmdArgs.push("--window", String(windowId));
    const r = runPebrelJson(cmdArgs, 6000);
    return r?.ok ? r.result?.text ?? null : null;
  }

  function sendApproveEnter(paneId, windowId) {
    const cmdArgs = ["ctl", "send-key", "--pane", String(paneId), "--key", "enter"];
    if (windowId != null) cmdArgs.push("--window", String(windowId));
    const r = runPebrelJson(cmdArgs, 5000);
    return Boolean(r?.ok);
  }

  async function tick() {
    const liveTeam = readProjectTeam(projectRoot) || team;
    const paneRes = runPebrelJson(["pane", "list"], 8000);
    if (!paneRes?.ok) return;
    const panes = paneRes.result?.panes || [];
    const paneById = new Map(panes.map((p) => [Number(p.pane_id), p]));

    const tasks = resolveTaskDirs(busDir, specificTask);
    for (const { taskId, taskDir } of tasks) {
      const manifestPath = path.join(taskDir, "manifest.json");
      const manifest = readJsonSafe(manifestPath);
      if (!manifest || !Array.isArray(manifest.workers)) continue;

      const coordPaneId = manifest.coordinator?.pane_id != null ? Number(manifest.coordinator.pane_id) : null;
      let manifestDirty = false;

      for (const worker of manifest.workers) {
        const wid = String(worker.id || "");
        const paneId = worker.pane_id != null ? Number(worker.pane_id) : null;

        // 1. Sync worker `done` sentinel -> manifest.json state (classic mode, when no jobs[] pool)
        const hasJobPool = Array.isArray(manifest.jobs) && manifest.jobs.length > 0;
        if (!hasJobPool) {
          const donePath = path.join(taskDir, wid, "done");
          const doneInfo = readDoneSentinel(donePath);
          if (doneInfo) {
            const nextState = doneInfo.status === "DONE" ? "done" : "failed";
            if (worker.state !== nextState) {
              worker.state = nextState;
              manifestDirty = true;
              const key = `${taskId}:${wid}:${doneInfo.status}`;
              if (!notifiedDone.has(key)) {
                notifiedDone.add(key);
                console.log(`[${nowTime()}] [SYNC] ${taskId}/${wid} -> ${doneInfo.status}`);
                sendNotify(
                  `Worker ${doneInfo.status}: ${worker.role || wid}`,
                  `${taskId}/${wid} finished with ${doneInfo.status} (pane ${paneId ?? "?"})`,
                );
              }
            }
          }
        }

        if (watchOnly) continue;
        if (!paneId || paneId === coordPaneId) continue;
        const pane = paneById.get(paneId);
        if (!pane) {
          removePendingApproval(taskDir, paneId);
          continue;
        }

        // Clear escalated hash once pane moves back to running/idle.
        // Note: `pi` (and non-hook CLIs) stay in `running` while showing `Permission Required`,
        // so probe their screen tail every cycle when `worker.kind === "pi"` or `!pane.agent?.hook_seen`.
        const isNativeAttn =
          pane.task_state === "attention" ||
          pane.task_state === "waiting_input" ||
          pane.task_state === "waiting-input";
        const needsScreenProbe =
          !isNativeAttn &&
          pane.task_state === "running" &&
          (String(worker.kind || "").toLowerCase() === "pi" || pane.agent?.hook_seen === false);

        if (!isNativeAttn && !needsScreenProbe) {
          if (escalatedHashes.has(paneId)) escalatedHashes.delete(paneId);
          removePendingApproval(taskDir, paneId);
          continue;
        }

        // Brief cooldown after an approval so TUI finishes transitioning
        const prevAt = lastApprovedAt.get(paneId) || 0;
        if (Date.now() - prevAt < 2200) continue;

        const winId = worker.window_id != null ? Number(worker.window_id) : pane.window_id;
        let screen = readPaneScreen(paneId, winId, isNativeAttn ? 120 : 40);
        if (!screen) continue;
        if (needsScreenProbe && !/Permission Required|Requesting permission for:|Run this command\?/i.test(screen)) {
          if (escalatedHashes.has(paneId)) escalatedHashes.delete(paneId);
          removePendingApproval(taskDir, paneId);
          continue;
        }
        let parsed = parseAttentionScreen(screen);
        if (parsed.kind === "unknown" && parsed.reason === "unrecognized-attention-prompt") {
          const deep = readPaneScreen(paneId, winId, 360);
          if (deep) {
            screen = deep;
            parsed = parseAttentionScreen(deep);
          }
        }

        const screenHash = hashText(
          `${parsed.kind}|${parsed.targetPath || parsed.command || ""}|${(parsed.excerpt || []).slice(-4).join("\n")}`,
        );
        if (escalatedHashes.get(paneId) === screenHash) continue;

        const policy = inferWorkerPolicy(worker, liveTeam);
        const pmMode = isPmWorker(worker);
        const workerMailboxDir = path.join(taskDir, wid);
        const scopes = pmMode ? [taskDir] : [workerMailboxDir];
        if (worker.current_job) {
          const activeJob = (manifest.jobs || []).find((j) => String(j.id) === String(worker.current_job));
          const jobDir = activeJob?.done
            ? path.dirname(resolveMaybeRel(taskDir, activeJob.done))
            : path.join(taskDir, "jobs", String(worker.current_job));
          scopes.push(jobDir);
        }
        const worktrees = worker.worktree ? [path.resolve(String(worker.worktree))] : [];
        const parentRoot = path.dirname(projectRoot);
        const readRoots = [projectRoot, ...(parentRoot && parentRoot !== projectRoot ? [parentRoot] : []), ...extraReadRoots, busDir];

        let finalEval;
        // Special PM orchestration allowance: `pebrel pane send/read/list` when PM coordinates workers
        if (
          pmMode &&
          parsed.kind === "command" &&
          parsed.command &&
          isPmOrchestrationCommand(parsed.command) &&
          !/[&<>`]|(\|\|)|\$\(|\$\{/.test(parsed.command)
        ) {
          finalEval = recordAuditAllow({
            taskDir,
            policy,
            ruleMatched: "auto:pm:pebrel-dispatch",
            auditSubject: `cmd:${parsed.command}`,
            max: maxApprovals,
            pane: paneId,
            generation: pane.agent?.generation ?? null,
          });
        } else {
          finalEval = evaluatePreauth({
            taskDir,
            policy,
            kind: parsed.kind,
            targetPath: parsed.targetPath || null,
            targetPaths: parsed.targetPaths || null,
            prompt: parsed.command || "",
            truncated: Boolean(parsed.truncated),
            cwd: pane.cwd || worker.worktree || projectRoot,
            scope: scopes,
            worktrees,
            readRoots,
            max: maxApprovals,
            pane: paneId,
            generation: pane.agent?.generation ?? null,
          });
        }

        // Layer 3: Approver smallest-model referee on gray-area commands
        let llmSummaryZh = null;
        let llmRisk = null;
        if (
          finalEval.decision === "deny" &&
          finalEval.grayArea === true &&
          guardSpec &&
          parsed.kind === "command" &&
          parsed.command
        ) {
          const cacheKey = `${policy}|${worker.worktree || ""}|${parsed.command}`;
          if (llmAllowCacheHit(cacheKey)) {
            finalEval = recordAuditAllow({
              taskDir,
              policy,
              ruleMatched: "approver:cache-hit",
              auditSubject: finalEval.auditSubject || `cmd:${parsed.command}`,
              max: maxApprovals,
              pane: paneId,
              generation: pane.agent?.generation ?? null,
            });
          } else {
            console.log(
              `[${nowTime()}] [JUDGE] pane ${paneId} (${worker.role || wid}) -> ${guardSpec.label} | ${parsed.command.slice(0, 110)}`,
            );
            const guardRes = invokeLlmGuard(guardSpec, {
              policy,
              isPm: pmMode,
              command: parsed.command,
              roots: [...scopes, ...worktrees, ...readRoots, taskDir],
              timeoutSec: 25,
            });
            llmSummaryZh = guardRes.summary_zh || null;
            llmRisk = guardRes.risk || null;
            if (guardRes.decision === "allow") {
              llmAllowCacheSet(cacheKey);
              finalEval = recordAuditAllow({
                taskDir,
                policy,
                ruleMatched: `approver:${guardRes.guard}:${guardRes.reason}`,
                auditSubject: finalEval.auditSubject || `cmd:${parsed.command}`,
                max: maxApprovals,
                pane: paneId,
                generation: pane.agent?.generation ?? null,
              });
            } else {
              finalEval = { ...finalEval, reason: `${finalEval.reason} | ${guardRes.reason}` };
            }
          }
        }

        if (finalEval.decision === "allow") {
          const ok = sendApproveEnter(paneId, winId);
          if (ok) {
            totalApproved += 1;
            lastApprovedAt.set(paneId, Date.now());
            removePendingApproval(taskDir, paneId);
            console.log(
              `[${nowTime()}] [ALLOW #${totalApproved}] pane ${paneId} (${worker.role || wid}) | ${parsed.kind} | ${String(parsed.targetPath || parsed.command || "").slice(0, 100)} | rule=${finalEval.rule}`,
            );
            continue;
          }
        }

        // Escalate once per unique screen hash & publish into shared pending-approvals.json
        totalEscalated += 1;
        escalatedHashes.set(paneId, screenHash);
        const fullSubject = String(parsed.targetPath || parsed.command || "(unknown)");
        const target = fullSubject.slice(0, 140);
        const zhInfo = summarizeApprovalZh({
          kind: parsed.kind,
          tool: parsed.tool,
          subject: fullSubject,
          reason: finalEval.reason,
          truncated: Boolean(parsed.truncated),
          summary_zh: llmSummaryZh,
          risk: llmRisk,
        });
        upsertPendingApproval(taskDir, {
          task_id: taskId,
          window_id: winId,
          pane_id: paneId,
          worker: wid,
          role: worker.role || wid,
          provider: parsed.provider || String(worker.kind || "unknown"),
          kind: parsed.kind,
          tool: parsed.tool || "",
          subject: fullSubject,
          reason: finalEval.reason || "",
          summary_zh: zhInfo.summary_zh,
          risk: zhInfo.risk,
          truncated: Boolean(parsed.truncated),
          fingerprint: computeApprovalFingerprint(parsed),
          excerpt: parsed.excerpt || [],
        });
        console.log(
          `[${nowTime()}] [ESCALATE #${totalEscalated}] pane ${paneId} (${worker.role || wid}) [${zhInfo.risk}] | ${zhInfo.summary_zh} | ${finalEval.reason} | ${target}`,
        );
        sendNotify(
          `审批员上报: ${worker.role || wid} (pane ${paneId})`,
          `${zhInfo.summary_zh} — 在看板按 x 直接处理`,
        );
      }

      // 2. Hybrid Task-Pool ("任务池 + 自动补位"): sync running jobs' done sentinels & auto-dispatch next queued jobs
      if (Array.isArray(manifest.jobs) && manifest.jobs.length > 0) {
        const workerById = new Map((manifest.workers || []).map((w) => [String(w.id || ""), w]));

        // 2a. Sync done sentinels for running jobs -> free their worker slot
        for (const job of manifest.jobs) {
          if (!job || String(job.state || "queued") !== "running") continue;
          const jid = String(job.id || "");
          const donePath = resolveMaybeRel(taskDir, job.done || `jobs/${jid}/done`);
          const reportPath = resolveMaybeRel(taskDir, job.report || `jobs/${jid}/report.md`);
          const doneInfo = donePath ? readDoneSentinel(donePath) : null;
          if (!doneInfo) continue;
          if (doneInfo.status === "DONE" && reportPath && !fileNonEmpty(reportPath)) continue;

          const nextState = doneInfo.status === "DONE" ? "done" : "failed";
          job.state = nextState;
          job.completed_at = new Date().toISOString();
          // Notify PM on every terminal job so it can review/decide; auto-dispatch
          // still handles routine next-step assignment in the same tick.
          job.pm_needs_triage = true;
          const w = job.assigned_to ? workerById.get(String(job.assigned_to)) : null;
          if (w && String(w.current_job || "") === jid) {
            w.current_job = null;
            w.state = "idle";
            if (!Array.isArray(w.completed_jobs)) w.completed_jobs = [];
            if (!w.completed_jobs.includes(jid)) w.completed_jobs.push(jid);
          }
          manifestDirty = true;
          const key = `${taskId}:job:${jid}:${doneInfo.status}`;
          if (!notifiedDone.has(key)) {
            notifiedDone.add(key);
            console.log(`[${nowTime()}] [JOB ${doneInfo.status}] ${taskId}/${jid} (by ${job.assigned_to || "?"})`);
            sendNotify(
              `Job ${doneInfo.status}: ${job.title || jid}`,
              `${taskId}/jobs/${jid} finished ${doneInfo.status} on ${job.assigned_to || "?"}`,
            );
          }
        }

        // 2a-pm. Auto-wake idle PM pane when any job reaches a terminal state or all jobs complete
        const pmWorker = (manifest.workers || []).find((w) => isPmWorker(w) && w.pane_id != null);
        if (pmWorker) {
          const pmPane = paneById.get(Number(pmWorker.pane_id));
          const pmTaskState = String(pmPane?.task_state || "").toLowerCase();
          const pmIdle = pmPane && !pmPane.exited && (pmTaskState === "idle" || pmTaskState === "finished");
          if (pmIdle) {
            const triageJobs = manifest.jobs.filter((j) => j && j.pm_needs_triage === true);
            const allTerminal =
              manifest.jobs.length > 0 &&
              manifest.jobs.every((j) => ["done", "failed"].includes(String(j?.state || "").toLowerCase()));
            const needAllDoneWake = allTerminal && Number(manifest.pm_all_done_notified_count || 0) !== manifest.jobs.length;

            if (triageJobs.length > 0 || needAllDoneWake) {
              const slug = deriveSlug(taskId);
              const pmWin = pmWorker.window_id != null ? Number(pmWorker.window_id) : pmPane.window_id;
              let pmMsg = "";
              if (triageJobs.length > 0) {
                const items = triageJobs.map((j) => {
                  const absRep = String(resolveMaybeRel(taskDir, j.report || `jobs/${j.id}/report.md`)).replace(/\\/g, "/");
                  return `${j.id}(${String(j.state || "").toUpperCase()}, report=${absRep})`;
                });
                pmMsg = `[${slug} · 任务池进展] 有任务到达终态：${items.join("; ")} — 请阅读报告并决策：若为明确缺陷请编写 brief.md 并通过 mailbox.mjs job-add 入队修复（最多2轮）及复测；若为正常完成，请确认后续任务/QA/验收是否已推进。`;
              } else {
                const doneCount = manifest.jobs.filter((j) => j.state === "done").length;
                const failCount = manifest.jobs.filter((j) => j.state === "failed").length;
                pmMsg = `[${slug} · 任务池收口] 全部 ${manifest.jobs.length} 个任务已终态（${doneCount} DONE / ${failCount} FAILED）— 请检查各 report.md，决定是否追加修复/回归任务，或汇总最终验收报告至 ${String(resolveMaybeRel(taskDir, pmWorker.report || "pm/report.md")).replace(/\\/g, "/")}。`;
              }
              const sendArgs = ["pane", "send", String(pmWorker.pane_id), pmMsg];
              if (pmWin != null) sendArgs.push("--window", String(pmWin));
              const sent = runPebrelJson(sendArgs, 8000);
              if (sent?.ok) {
                for (const j of triageJobs) j.pm_needs_triage = false;
                if (needAllDoneWake) manifest.pm_all_done_notified_count = manifest.jobs.length;
                pmWorker.state = "running";
                manifestDirty = true;
                console.log(
                  `[${nowTime()}] [PM WAKE] pane ${pmWorker.pane_id} notified (${triageJobs.length > 0 ? triageJobs.map((j) => j.id).join(",") : "all-done"})`,
                );
              }
            }
          }
        }

        // 2b. Auto-dispatch ready queued jobs to idle matching worker slots
        const assignments = selectNextPoolAssignments(manifest, paneById, { taskDir, requireBrief: true });
        for (const { worker, job, briefPath, reportPath, donePath } of assignments) {
          const jid = String(job.id);
          const pid = Number(worker.pane_id);
          const pane = paneById.get(pid);
          const winId = worker.window_id != null ? Number(worker.window_id) : pane?.window_id;
          const slug = deriveSlug(taskId);
          const absBrief = String(briefPath).replace(/\\/g, "/");
          const absReport = String(reportPath).replace(/\\/g, "/");
          const absDone = String(donePath).replace(/\\/g, "/");

          let dirtyNote = "";
          if (worker.worktree && Array.isArray(worker.completed_jobs) && worker.completed_jobs.length > 0) {
            const gs = spawnSync("git", ["-C", String(worker.worktree), "status", "--porcelain"], {
              encoding: "utf8",
              windowsHide: true,
              timeout: 4000,
            });
            if (gs.status === 0 && (gs.stdout || "").trim()) {
              dirtyNote = " (Note: worktree contains changes from prior job; check git status before editing.)";
            }
          }

          const trigger = `[${slug} · ${jid}] ${job.title || jid} — Read ${absBrief} and execute the task.${dirtyNote} Write report to ${absReport} first, then write ${taskId}:${jid}:DONE to ${absDone} as your very last tool call.`;
          const sendArgs = ["pane", "send", String(pid), trigger];
          if (winId != null) sendArgs.push("--window", String(winId));
          const sent = runPebrelJson(sendArgs, 8000);
          if (sent?.ok) {
            job.state = "running";
            job.assigned_to = worker.id;
            job.assigned_pane = pid;
            job.assigned_at = new Date().toISOString();
            worker.current_job = jid;
            worker.state = "running";
            manifestDirty = true;
            console.log(
              `[${nowTime()}] [POOL DISPATCH] job=${jid} (${job.role || "dev"}) -> worker=${worker.id} (pane ${pid})`,
            );
          } else {
            console.log(
              `[${nowTime()}] [POOL WARN] failed to dispatch job=${jid} to pane ${pid}: ${sent?.error || "unknown"}`,
            );
          }
        }
      }

      if (manifestDirty) {
        manifest.updated_at = new Date().toISOString();
        try {
          writeJsonAtomic(manifestPath, manifest);
        } catch {}
      }
    }
  }

  if (once) {
    await tick();
    return;
  }

  // eslint-disable-next-line no-constant-condition
  while (true) {
    try {
      await tick();
    } catch (err) {
      console.error(`[${nowTime()}] [ERROR] ${err?.message || err}`);
    }
    await new Promise((r) => setTimeout(r, pollMs));
  }
}

function main() {
  const args = parseCliArgs(process.argv.slice(2));
  if (args.help || args.h) {
    console.log(HELP);
    process.exit(0);
  }
  if (args.launch === "tab") {
    const res = launchInTab(args);
    console.log(JSON.stringify(res, null, 2));
    process.exit(res.ok ? 0 : 1);
  }
  runDaemon(args).catch((e) => {
    console.error(e);
    process.exit(1);
  });
}

const isMain =
  process.argv[1] &&
  path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isMain) {
  main();
}
