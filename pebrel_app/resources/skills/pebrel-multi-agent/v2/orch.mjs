#!/usr/bin/env node
// V2 Unified CLI Client (`orch.mjs`) — fallback for CLIs without dynamic MCP mounting + operator commands.
// All mutations go through `orch-daemon` HTTP API (single source of truth in SQLite WAL).

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { isMain } from "../scripts/is-main.mjs";
import { readDaemonMeta } from "./orch-daemon.mjs";
import { readSkeleton } from "./memory.mjs";
import { getDefaultCliValue } from "../scripts/cli-catalog.mjs";
import { queryOrchConfig } from "./orch-config.mjs";
import { validateTeam } from "./orch-hub.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

function parseArgs(argv) {
  const pos = [];
  const opts = {};
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (!a.startsWith("--")) {
      pos.push(a);
      continue;
    }
    const eq = a.indexOf("=");
    if (eq > 0) {
      opts[a.slice(2, eq)] = a.slice(eq + 1);
    } else {
      const next = argv[i + 1];
      if (next !== undefined && !next.startsWith("--")) {
        opts[a.slice(2)] = next;
        i += 1;
      } else {
        opts[a.slice(2)] = true;
      }
    }
  }
  return { pos, opts };
}

// ---------------- `orch hub` helpers (zero-dependency gateway control) ----------------

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

function hubRegistryPath(opts) {
  return path.resolve(String(opts.registry || process.env.ORCH_REGISTRY || path.join(os.homedir(), ".pebrel-orch", "registry.json")));
}

function readHubJson(registryPath) {
  const p = path.join(path.dirname(registryPath), "hub.json");
  try {
    return JSON.parse(fs.readFileSync(p, "utf8"));
  } catch {
    return null;
  }
}

function pidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

async function hubRequest(baseUrl, method, apiPath, body = null, timeoutMs = 3000) {
  const init = { method, signal: AbortSignal.timeout(timeoutMs) };
  if (body != null) {
    init.headers = { "Content-Type": "application/json" };
    init.body = JSON.stringify(body);
  }
  const res = await fetch(`${String(baseUrl).replace(/\/+$/, "")}${apiPath}`, init);
  const text = await res.text();
  let data = null;
  try {
    data = text ? JSON.parse(text) : {};
  } catch {
    data = { ok: false, error: text.slice(0, 300) };
  }
  if (!res.ok || data?.ok === false) throw new Error(data?.error || `HTTP ${res.status}`);
  return data;
}

function openBrowser(url) {
  try {
    if (process.platform === "win32") {
      spawn("cmd", ["/c", "start", "", url], { detached: true, stdio: "ignore", windowsHide: true }).unref();
    } else if (process.platform === "darwin") {
      spawn("open", [url], { detached: true, stdio: "ignore" }).unref();
    } else {
      spawn("xdg-open", [url], { detached: true, stdio: "ignore" }).unref();
    }
    return true;
  } catch {
    return false;
  }
}

function killPidTree(pid) {
  if (process.platform === "win32") {
    try {
      spawn("taskkill", ["/PID", String(pid), "/T", "/F"], { windowsHide: true, stdio: "ignore" });
    } catch {}
    return;
  }
  try {
    process.kill(pid, "SIGTERM");
  } catch {}
}

async function hubStart(opts) {
  const registryPath = hubRegistryPath(opts);
  const dir = path.dirname(registryPath);
  fs.mkdirSync(dir, { recursive: true });
  const host = String(opts.host || "127.0.0.1");
  const port = opts.port != null ? Number(opts.port) : 4318;
  const hubScript = path.join(__dirname, "orch-hub.mjs");
  const hubArgs = ["--disable-warning=ExperimentalWarning", hubScript, "--port", String(port), "--host", host, "--registry", registryPath];
  if (opts["legacy-daemons"]) hubArgs.push("--legacy-daemons");

  if (opts.foreground) {
    const code = await new Promise((resolve) => {
      const child = spawn(
        process.execPath,
        hubArgs,
        { stdio: "inherit", windowsHide: true },
      );
      child.on("error", () => resolve(1));
      child.on("exit", (c) => resolve(c ?? 0));
    });
    return { ok: code === 0, foreground: true, exit_code: code };
  }

  const logPath = path.join(dir, "hub.log");
  const selfUrl = `http://${host}:${port}`;

  const metaExisting = readHubJson(registryPath);
  if (metaExisting?.url && pidAlive(metaExisting.pid)) {
    try {
      await hubRequest(metaExisting.url, "GET", "/api/health", null, 1500);
      return {
        ok: true,
        already_running: true,
        url: metaExisting.url,
        port: metaExisting.port,
        pid: metaExisting.pid,
        registry: registryPath,
      };
    } catch {}
  }
  try {
    await hubRequest(selfUrl, "GET", "/api/health", null, 1500);
    const adopted = readHubJson(registryPath);
    return {
      ok: true,
      already_running: true,
      adopted: true,
      url: adopted?.url || selfUrl,
      port: adopted?.port ?? port,
      pid: adopted?.pid ?? null,
      registry: registryPath,
    };
  } catch {}

  const fd = fs.openSync(logPath, "a");
  const child = spawn(
    process.execPath,
    hubArgs,
    { detached: true, stdio: ["ignore", fd, fd], windowsHide: true, cwd: process.cwd() },
  );
  child.unref();
  fs.closeSync(fd);

  const deadline = Date.now() + 10_000;
  let meta = null;
  while (Date.now() < deadline) {
    await sleep(120);
    const candidate = readHubJson(registryPath);
    if (candidate?.pid === child.pid && pidAlive(child.pid)) {
      meta = candidate;
      break;
    }
    if (child.exitCode != null) break;
  }
  if (!meta) {
    let logTail = "";
    try {
      logTail = fs.readFileSync(logPath, "utf8").split("\n").slice(-15).join("\n");
    } catch {}
    killPidTree(child.pid);
    return { ok: false, error: "hub_start_timeout", log: logTail };
  }
  if (!opts["no-open"]) openBrowser(meta.url);
  return { ok: true, already_running: false, url: meta.url, port: meta.port, pid: meta.pid, registry: registryPath, log: logPath, background: true };
}

async function hubStatus(opts) {
  const registryPath = hubRegistryPath(opts);
  const meta = readHubJson(registryPath);
  if (!meta?.url || !pidAlive(meta.pid)) {
    return { ok: true, running: false, registry: registryPath };
  }
  let health = null;
  let running = false;
  try {
    health = await hubRequest(meta.url, "GET", "/api/health", null, 2000);
    running = true;
  } catch {}
  return { ok: true, running, url: meta.url, port: meta.port, pid: meta.pid, registry: registryPath, health };
}

async function hubStop(opts) {
  const registryPath = hubRegistryPath(opts);
  const meta = readHubJson(registryPath);
  if (!meta?.url || !pidAlive(meta.pid)) {
    return { ok: true, stopped: false, reason: "not_running" };
  }
  let reachable = false;
  try {
    await hubRequest(meta.url, "POST", "/api/admin/shutdown", null, 3000);
    reachable = true;
  } catch {}
  const deadline = Date.now() + 6000;
  while (Date.now() < deadline) {
    if (!pidAlive(meta.pid)) return { ok: true, stopped: true };
    await sleep(200);
  }
  if (!reachable) {
    // Never force-kill a PID we could not prove is the hub (guards against PID reuse).
    return { ok: true, stopped: false, reason: "not_reachable", pid: meta.pid };
  }
  // A detached Pi Runtime Host can be a child in the Windows process tree.
  // Stop the control process alone so active agents survive a forced restart.
  try { process.kill(meta.pid, "SIGTERM"); } catch (error) {
    if (error.code !== "ESRCH") throw error;
  }
  return { ok: true, stopped: true, forced: true };
}

async function hubPair(opts) {
  const registryPath = hubRegistryPath(opts);
  const meta = readHubJson(registryPath);
  if (!meta?.url) throw new Error("hub is not running (missing hub.json)");
  const body = opts["base-url"] === undefined ? null : { base_url: opts["base-url"] };
  const loopback = { "0.0.0.0": "127.0.0.1", "::": "[::1]" }[meta.host];
  const url = loopback ? `http://${loopback}:${meta.port}` : meta.url;
  return hubRequest(url, "POST", "/api/auth/pair", body, 3000);
}

async function hubOpen(opts) {
  const registryPath = hubRegistryPath(opts);
  const meta = readHubJson(registryPath);
  if (!meta?.url) throw new Error("hub is not running (missing hub.json)");
  return { ok: openBrowser(meta.url), opened: meta.url };
}

async function hubCommand(sub, opts) {
  switch (sub) {
    case "start":
      return hubStart(opts);
    case "status":
      return hubStatus(opts);
    case "stop":
      return hubStop(opts);
    case "pair":
      return hubPair(opts);
    case "open":
      return hubOpen(opts);
    default:
      throw new Error(`unknown hub command: ${sub}`);
  }
}

async function api(busDir, method, apiPath, body = null, { allowInvalid = false } = {}) {
  const meta = readDaemonMeta(busDir);
  if (!meta?.url || !meta?.token) {
    throw new Error(`orch-daemon not running (missing ${path.join(busDir, "v2", "daemon.json")})`);
  }
  const init = {
    method,
    headers: { Authorization: `Bearer ${meta.token}`, "Content-Type": "application/json" },
  };
  if (body != null) init.body = JSON.stringify(body);
  const res = await fetch(`${meta.url}${apiPath}`, init);
  const data = await res.json();
  if (!res.ok || (!allowInvalid && data?.ok === false)) {
    const err = new Error(data?.error || `HTTP ${res.status}`);
    err.status = res.status;
    err.code = data?.error;
    err.data = data;
    throw err;
  }
  return data;
}

async function daemonHealth(meta) {
  if (!meta?.url) return { healthy: false, error: "daemon_meta_missing" };
  try {
    const res = await fetch(`${meta.url}/health`, { signal: AbortSignal.timeout(2000) });
    const data = await res.json();
    return { healthy: res.ok && data?.ok !== false, url: meta.url, pid: data?.pid ?? null, seq: data?.seq ?? null };
  } catch (err) {
    return { healthy: false, url: meta.url, error: String(err?.message || err) };
  }
}

function flagOn(value) {
  if (value === undefined || value === null || value === false) return false;
  const text = String(value).trim().toLowerCase();
  return !["false", "0", "no", "off"].includes(text);
}

function csvList(value) {
  if (value === undefined || value === true) return undefined;
  return String(value)
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

function actorOf(opts) {
  const member = String(opts.member || process.env.ORCH_MEMBER_ID || "").trim();
  return member || undefined;
}

function memoryHealth(busDir, snap) {
  const stats = snap && typeof snap.memory_stats === "object" && snap.memory_stats ? snap.memory_stats : null;
  const absBus = path.resolve(busDir);
  let exists = stats ? Boolean(stats.skeleton_exists) : false;
  let lines = stats ? Number(stats.skeleton_lines) || 0 : 0;
  if (!stats) {
    try {
      const sk = readSkeleton(absBus);
      exists = Boolean(sk.exists);
      lines = Number(sk.line_count) || 0;
    } catch {}
  }
  const memory = {
    skeleton_path: path.join(absBus, "memory", "MEMORY.md"),
    skeleton_exists: exists,
    skeleton_lines: lines,
    max_lines: 80,
    active: Number(stats?.active) || 0,
    candidate: Number(stats?.candidate) || 0,
    active_count: Number(stats?.active) || 0,
    candidate_count: Number(stats?.candidate) || 0,
  };
  if (!exists) {
    memory.hint = "尚未初始化，可由 PM 蒸馏后运行 orch memory init 或 memory_skeleton_update 创建。";
  }
  return memory;
}


const JOB_GROUPS = [
  { key: "running", label: "执行中", states: ["assigned", "running"] },
  { key: "pending", label: "待处理", states: ["queued", "backlog"] },
  { key: "done", label: "已完成", states: ["done", "failed", "cancelled", "review"] },
];

export function formatJobList(jobs, { state = null, runId = null } = {}) {
  const wanted = state ? String(state) : null;
  const namedGroup = wanted ? JOB_GROUPS.find((g) => g.key === wanted) : null;
  const filtered = (Array.isArray(jobs) ? jobs : []).filter((j) => {
    if (!wanted) return true;
    return namedGroup ? namedGroup.states.includes(j.state) : j.state === wanted;
  });
  const lines = [`任务列表${runId ? `（Run: ${runId}）` : ""}${wanted ? ` · 筛选: ${wanted}` : ""}`];
  for (const g of JOB_GROUPS) {
    const items = filtered.filter((j) => g.states.includes(j.state));
    lines.push(`${g.label} (${items.length})`);
    if (items.length === 0) {
      lines.push("  无");
      continue;
    }
    for (const j of items) {
      const who = j.assigned_to ? ` @${j.assigned_to}` : "";
      lines.push(`  - ${j.id} [${j.state}]${who} P${j.priority} ${j.title}`);
    }
  }
  return lines.join("\n");
}

export function summarizeSnapshot(snap, { recent = 3 } = {}) {
  const s = snap || {};
  const runs = Array.isArray(s.runs) ? s.runs : [];
  const members = Array.isArray(s.members) ? s.members : [];
  const jobs = Array.isArray(s.jobs) ? s.jobs : [];
  const approvals = Array.isArray(s.pending_approvals) ? s.pending_approvals : [];
  const messages = Array.isArray(s.recent_messages) ? s.recent_messages : [];

  const counts = {};
  for (const j of jobs) counts[j.state] = (counts[j.state] || 0) + 1;
  const stateOrder = ["running", "assigned", "queued", "backlog", "review", "done", "failed", "cancelled"];
  const countLine = stateOrder.filter((k) => counts[k]).map((k) => `${k} ${counts[k]}`).join("，") || "无";

  const activeRuns = runs.filter((r) => r.state === "running");
  const busy = members.filter((m) => m.state && m.state !== "idle").length;
  const assigned = jobs.filter((j) => j.state === "assigned");
  const recentCount = Math.max(0, Math.min(Number(recent) || 0, messages.length));
  const recentMsgs = messages.slice(-recentCount);

  const lines = ["=== orch 快照摘要 ==="];
  lines.push(`Run: 活跃 ${activeRuns.length} / 共 ${runs.length}`);
  for (const r of runs.slice(0, 5)) lines.push(`  - ${r.id} [${r.state}] ${r.title || ""} (${r.updated_at || "-"})`);
  if (runs.length === 0) lines.push("  无");
  lines.push(`成员: ${members.length}（忙 ${busy} / 闲 ${members.length - busy}）`);
  lines.push(`任务池: 共 ${jobs.length}（${countLine}）`);
  const mem = s.memory_stats && typeof s.memory_stats === "object" ? s.memory_stats : null;
  if (!mem || !mem.skeleton_exists) {
    lines.push("记忆库: MEMORY.md 未初始化");
  } else {
    const candidates = Number(mem.candidate) || 0;
    lines.push(
      `记忆库: MEMORY.md (${Number(mem.skeleton_lines) || 0}/80行) · active ${Number(mem.active) || 0} / candidate ${candidates}${candidates > 0 ? "（待 PM 蒸馏）" : ""}`,
    );
  }
  lines.push(`待签收: ${assigned.length ? assigned.map((j) => `${j.id}@${j.assigned_to || "?"}`).join("，") : "无"}`);
  lines.push(`待审批: ${approvals.length}`);
  lines.push(`最近消息 (${recentCount}):`);
  if (recentCount === 0) lines.push("  无");
  for (const m of recentMsgs) {
    const body = String(m.body || "").replace(/\s+/g, " ").slice(0, 80);
    lines.push(`  - [${m.from_id || "?"}→${m.to_id || "?"}] ${body}`);
  }

  let suggestion;
  if (assigned.length) suggestion = `有 ${assigned.length} 个待签收任务：调用 team_inbox 签收。`;
  else if (approvals.length) suggestion = `有 ${approvals.length} 条待审批：处理审批队列。`;
  else if (activeRuns.length) suggestion = "有运行中的 Run：继续调度或等待完工。";
  else suggestion = "暂无活跃任务：可运行 orch job-list 查看任务池。";
  lines.push(`建议下一步: ${suggestion}`);
  return lines.join("\n");
}

async function whoamiCommand(busDir, opts) {
  const mid = String(opts.member || process.env.ORCH_MEMBER_ID || "").trim();
  const meta = readDaemonMeta(busDir);
  const health = await daemonHealth(meta);
  let snap;
  try {
    snap = await api(busDir, "GET", "/snapshot");
  } catch (err) {
    return {
      ok: true,
      bus_dir: path.resolve(busDir),
      daemon: health,
      identity: mid || null,
      memory: memoryHealth(busDir, null),
      error: `无法读取 snapshot：${String(err?.message || err)}`,
      next: "orch-daemon 不可用：检查 v2/daemon.json 或启动 daemon 后重试。",
    };
  }
  if (!mid) {
    return {
      ok: true,
      bus_dir: path.resolve(busDir),
      daemon: health,
      identity: null,
      memory: memoryHealth(busDir, snap),
      candidates: snap.members.map((m) => ({ id: m.id, role: m.role, model: m.model, pane_id: m.pane_id, state: m.state })),
      next: "未指定身份：用 --member <id> 或设置 ORCH_MEMBER_ID 后重试。",
    };
  }
  const member = snap.members.find((m) => m.id === mid) || null;
  let unread = 0;
  try {
    const inbox = await api(busDir, "GET", `/inbox/${encodeURIComponent(mid)}`);
    unread = Array.isArray(inbox.messages) ? inbox.messages.length : 0;
  } catch {}
  return {
    ok: true,
    bus_dir: path.resolve(busDir),
    daemon: health,
    member,
    memory: memoryHealth(busDir, snap),
    last_run_id: member?.last_run_id ?? null,
    unread_messages: unread,
    ...(member ? {} : { hint: "该成员不在团队中：检查 --member 取值或 team.json。" }),
    next: member?.current_job_id
      ? `继续当前任务 ${member.current_job_id}；完成后调用 job_complete。`
      : unread > 0
        ? `有 ${unread} 条未读消息：调用 team_inbox 处理。`
        : "空闲：运行 orch job-list 查看可领取任务。",
  };
}

async function statusCommand(busDir) {
  const meta = readDaemonMeta(busDir);
  const health = await daemonHealth(meta);
  const snap = await api(busDir, "GET", "/snapshot");
  const counts = {};
  for (const j of snap.jobs) counts[j.state] = (counts[j.state] || 0) + 1;
  return {
    ok: true,
    bus_dir: path.resolve(busDir),
    daemon: health,
    runs: snap.runs.slice(0, 5).map((r) => ({ id: r.id, title: r.title, state: r.state, updated_at: r.updated_at })),
    jobs: { total: snap.jobs.length, counts },
    pending_approvals: snap.pending_approvals.length,
  };
}

async function jobListCommand(busDir, opts) {
  const runId = opts.run ? String(opts.run) : null;
  const snap = await api(busDir, "GET", `/snapshot${runId ? `?run_id=${encodeURIComponent(runId)}` : ""}`);
  return formatJobList(snap.jobs, { state: opts.state ? String(opts.state) : null, runId });
}

function formatMemoryShow(data, busDir) {
  const lines = [`MEMORY.md: ${data?.path || path.join(path.resolve(busDir), "memory", "MEMORY.md")}`];
  if (!data?.exists) {
    lines.push("状态: 未初始化（运行 orch memory init 创建标准 4 段模板）");
    return lines.join("\n");
  }
  lines.push(`行数: ${data.line_count}/${data.max_lines ?? 80} · 字节: ${data.byte_length}/${data.max_bytes ?? 6144}`);
  lines.push("---");
  lines.push(String(data.content ?? "").replace(/\r\n/g, "\n").replace(/\n$/, ""));
  return lines.join("\n");
}

async function memoryCommand(sub, busDir, opts) {
  switch (sub) {
    case "init": {
      const body = {};
      const actor = actorOf(opts);
      if (actor) body.actor_id = actor;
      if (opts.name !== undefined) body.project_name = String(opts.name);
      return api(busDir, "POST", "/memory/skeleton/init", body);
    }
    case "show":
      return formatMemoryShow(await api(busDir, "GET", "/memory/skeleton"), busDir);
    case "list": {
      const params = new URLSearchParams();
      for (const [flag, param] of [
        ["status", "status"],
        ["role", "role"],
        ["scope", "scope"],
        ["q", "q"],
        ["stale-days", "stale_days"],
        ["limit", "limit"],
      ]) {
        if (opts[flag] !== undefined && opts[flag] !== true) params.set(param, String(opts[flag]));
      }
      const qs = params.toString();
      return api(busDir, "GET", `/memories${qs ? `?${qs}` : ""}`);
    }
    case "propose": {
      if (!opts.title || !opts.rule) throw new Error("memory propose requires --title and --rule");
      const from = String(opts.from || opts.member || process.env.ORCH_MEMBER_ID || "").trim() || undefined;
      const body = { title: String(opts.title), rule: String(opts.rule) };
      if (opts.scope !== undefined) body.scope = String(opts.scope);
      if (opts.role !== undefined) body.role = String(opts.role);
      const triggers = csvList(opts.triggers);
      if (triggers) body.triggers = triggers;
      if (opts.rationale !== undefined) body.rationale = String(opts.rationale);
      if (opts.run !== undefined) body.source_run = String(opts.run);
      if (opts.job !== undefined) body.source_job = String(opts.job);
      if (from) {
        body.actor_id = from;
        body.proposed_by = from;
      }
      return api(busDir, "POST", "/memories", body);
    }
    case "curate": {
      if (!opts.id || !opts.action) throw new Error("memory curate requires --id and --action");
      const body = { action: String(opts.action) };
      const patch = {};
      if (opts.title !== undefined) patch.title = String(opts.title);
      if (opts.rule !== undefined) patch.rule = String(opts.rule);
      if (opts.scope !== undefined) patch.scope = String(opts.scope);
      if (opts.role !== undefined) patch.role = String(opts.role);
      const triggers = csvList(opts.triggers);
      if (triggers) patch.triggers = triggers;
      if (Object.keys(patch).length > 0) body.patch = patch;
      if (opts["replace-with"] !== undefined) body.replacement_id = String(opts["replace-with"]);
      if (opts.reason !== undefined) body.reason = String(opts.reason);
      const actor = actorOf(opts);
      if (actor) body.actor_id = actor;
      return api(busDir, "POST", `/memories/${encodeURIComponent(opts.id)}/curate`, body);
    }
    case "match": {
      const body = {};
      if (opts.role !== undefined) body.role = String(opts.role);
      if (opts.title !== undefined) body.title = String(opts.title);
      if (opts.brief !== undefined) body.brief_path = String(opts.brief);
      if (opts.q !== undefined) body.query = String(opts.q);
      if (opts.limit !== undefined) body.limit = Number(opts.limit);
      return api(busDir, "POST", "/memories/match", body);
    }
    case "extract": {
      if (!opts.run) throw new Error("memory extract requires --run <run_id>");
      const body = { run_id: String(opts.run) };
      const actor = actorOf(opts);
      if (actor) body.actor_id = actor;
      return api(busDir, "POST", "/memories/extract", body);
    }
    default:
      throw new Error(`unknown memory command: ${sub || "(none)"} (init|show|list|propose|curate|match|extract)`);
  }
}

async function runDistillCommand(busDir, opts) {
  if (!opts.id) throw new Error("run-distill requires --id <run_id>");
  const body = { auto_gc: flagOn(opts.gc) };
  const actor = actorOf(opts);
  if (actor) body.actor_id = actor;
  return api(busDir, "POST", `/runs/${encodeURIComponent(opts.id)}/distill`, body);
}

function gcPolicyFromOpts(opts) {
  const policy = {};
  if (opts["keep-runs"] !== undefined && opts["keep-runs"] !== true) policy.keep_runs = Number(opts["keep-runs"]);
  if (opts["min-age-hours"] !== undefined && opts["min-age-hours"] !== true) {
    policy.min_age_hours = Number(opts["min-age-hours"]);
  }
  if (flagOn(opts.archive)) policy.archive = true;
  if (flagOn(opts["no-v1"])) policy.include_v1 = false;
  if (flagOn(opts["prune-db"])) policy.prune_db = true;
  if (flagOn(opts.vacuum)) policy.vacuum = true;
  if (flagOn(opts["force-undistilled"])) policy.force_undistilled = true;
  if (flagOn(opts["prune-worktrees"])) policy.prune_worktrees = true;
  return policy;
}

async function mergeListCommand(busDir, opts) {
  const q = opts.run ? `?run_id=${encodeURIComponent(String(opts.run))}` : "";
  return api(busDir, "GET", `/merge-queue${q}`);
}

async function worktreeStatusCommand(busDir) {
  const snap = await api(busDir, "GET", "/snapshot");
  const byBranch = new Map();
  for (const mq of snap.merge_queue || []) byBranch.set(String(mq.branch || ""), mq);
  const items = [];
  for (const m of snap.members || []) {
    if (!m.worktree) continue;
    const exists = fs.existsSync(m.worktree);
    let dirtyFiles = null;
    if (exists) {
      const r = spawnSync("git", ["-C", String(m.worktree), "status", "--porcelain"], {
        encoding: "utf8",
        windowsHide: true,
        timeout: 30_000,
      });
      if (r.status === 0) dirtyFiles = r.stdout.split(/\r?\n/).filter(Boolean).length;
    }
    const mq = byBranch.get(String(m.branch || ""));
    let conflicts = 0;
    if (mq) {
      try {
        conflicts = JSON.parse(mq.conflict_files_json || "[]").length;
      } catch {}
    }
    items.push({
      member_id: m.id,
      repo_root: m.repo_root || null,
      worktree: m.worktree,
      branch: m.branch || null,
      state: m.state,
      current_job: m.current_job_id || null,
      exists,
      dirty_files: dirtyFiles,
      merge: mq ? { id: mq.id, status: mq.status, attempt: mq.attempt_count ?? 0, conflicts } : null,
    });
  }
  return { ok: true, items };
}

async function gcCommand(busDir, opts) {
  const dryRun = flagOn(opts["dry-run"]);
  const policy = gcPolicyFromOpts(opts);

  if (opts.offline) {
    const meta = readDaemonMeta(busDir);
    if (meta) {
      const health = await daemonHealth(meta);
      if (health.healthy || (Number.isInteger(meta.pid) && pidAlive(meta.pid))) {
        throw Object.assign(
          new Error("daemon_running: stop orch-daemon before using --offline gc (fail-closed single-writer rule)"),
          { code: "daemon_running", status: 409 },
        );
      }
    }
    const { OrchStore } = await import("./db.mjs");
    const { runGc, pruneOrphanWorktrees } = await import("./gc.mjs");
    const absBus = path.resolve(busDir);
    const store = new OrchStore(path.join(absBus, "v2", "state.sqlite"));
    try {
      const out = runGc({ busDir: absBus, store, policy: { ...policy, offline: true }, dryRun });
      if (policy.prune_worktrees) {
        out.worktrees = await pruneOrphanWorktrees({ busDir: absBus, store, dryRun });
      }
      return out;
    } finally {
      store.close();
    }
  }

  const body = { dry_run: dryRun, policy };
  const actor = actorOf(opts);
  if (actor) body.actor_id = actor;
  return api(busDir, "POST", "/gc", body);
}


export function writeMcpConfigFile(busDir, memberId, { transport = "http", registration, sessionKey = null } = {}) {
  const absBus = path.resolve(busDir);
  const cfgDir = path.join(absBus, "v2", "mcp-configs");
  fs.mkdirSync(cfgDir, { recursive: true });
  const fileBase = sessionKey ? `${memberId}-${sessionKey.slice(0, 12)}` : memberId;
  const cfgPath = path.join(cfgDir, `${fileBase}.json`);
  const meta = readDaemonMeta(absBus);

  // Prefer Streamable HTTP MCP directly against orch-daemon (0 child node.exe processes, 0 Windows conhost black windows!)
  let serverEntry;
  if (transport === "http" && meta?.url && meta?.token) {
    serverEntry = {
      type: "http",
      url: `${meta.url}/mcp?member=${encodeURIComponent(memberId)}`,
      headers: {
        Authorization: `Bearer ${meta.token}`,
      },
    };
  } else {
    const mcpScript = path.join(__dirname, "orch-mcp.mjs");
    serverEntry = {
      command: process.execPath,
      args: ["--disable-warning=ExperimentalWarning", mcpScript, "--bus", absBus, "--member", memberId],
      env: {
        ORCH_BUS_DIR: absBus,
        ORCH_MEMBER_ID: memberId,
        ...(sessionKey ? { ORCH_MEMBER_SESSION_KEY: sessionKey } : {}),
      },
    };
  }

  if (registration === "extension") {
    const extension = path.join(cfgDir, `${fileBase}.mjs`);
    const name = `pebrel-orch-${String(memberId).replace(/[^a-z0-9_-]/gi, "-")}`;
    const server = { ...serverEntry, exposure: "direct" };
    fs.writeFileSync(extension, `export default (api) => api.registerMcpServer(${JSON.stringify(name)}, ${JSON.stringify(server)});\n`, "utf8");
    return extension;
  }
  const payload = {
    mcpServers: {
      "pebrel-orch": serverEntry,
    },
  };
  fs.writeFileSync(cfgPath, JSON.stringify(payload, null, 2), "utf8");
  return cfgPath;
}

function humanApprovalConfig(cfg) {
  const mode = cfg.mode || cfg.approval_mode || "auto-safe";
  const policy = cfg.policy || cfg.approval_policy || {};
  const esc = cfg.escalation || {};
  const timeout = esc.effective_sec ?? esc.timeout_sec ?? policy.escalation_timeout_sec ?? 0;
  const unattended = esc.unattended_mode ?? policy.unattended_mode ?? policy.unattended ?? false;
  return [
    `mode: ${mode}${cfg.mode_source ? ` (source: ${cfg.mode_source})` : ""}`,
    `unattended: ${unattended === true ? "on" : "off"}`,
    `timeout: ${Number(timeout) || 0}s (action: ${esc.timeout_action || "deny"})`,
    `max_consecutive_denies_per_job: ${policy.max_consecutive_denies_per_job ?? 3}`,
    `allow_session_rules_in_manual: ${policy.allow_session_rules_in_manual === true}`,
    `block_all_git_push: ${policy.block_all_git_push === true}`,
    ...(cfg.daemon_offline ? ["daemon: offline (team.json view)"] : []),
  ].join("\n");
}

async function approvalCommand(sub, value, busDir, opts) {
  switch (sub) {
    case "mode": {
      const body = {};
      const rawMode = value && !String(value).startsWith("-") ? String(value).trim().toLowerCase() : null;
      if (rawMode) {
        if (!["auto-safe", "auto-all", "smart", "manual"].includes(rawMode)) {
          throw new Error(`invalid approval mode: ${rawMode} (auto-safe|auto-all|smart|manual)`);
        }
        body.mode = rawMode;
      }
      const policy = {};
      if (opts.unattended !== undefined) policy.unattended_mode = flagOn(opts.unattended);
      if (opts.timeout !== undefined) {
        const sec = Number(opts.timeout);
        if (!Number.isInteger(sec) || sec < 0 || sec > 86400) throw new Error("--timeout must be an integer in 0..86400");
        policy.escalation_timeout_sec = sec;
      }
      if (opts["max-consecutive-denies"] !== undefined) {
        const n = Number(opts["max-consecutive-denies"]);
        if (!Number.isInteger(n) || n < 1 || n > 10) throw new Error("--max-consecutive-denies must be an integer in 1..10");
        policy.max_consecutive_denies_per_job = n;
      }
      if (Object.keys(policy).length) body.policy = policy;
      if (opts["pane-action"] !== undefined) {
        const action = String(opts["pane-action"]).toLowerCase();
        if (!["close", "park"].includes(action)) throw new Error("--pane-action must be close|park");
        body.approver_pane_action = action;
      }
      if (!body.mode && !body.policy) {
        const cfg = await api(busDir, "GET", "/approval/config");
        return opts.json ? cfg : humanApprovalConfig(cfg);
      }
      const out = await api(busDir, "PUT", "/approval/config", body);
      return opts.json ? out : humanApprovalConfig(out);
    }
    case "config":
    case undefined: {
      const cfg = await api(busDir, "GET", "/approval/config");
      return opts.json ? cfg : humanApprovalConfig(cfg);
    }
    case "allowlist": {
      const action = value || "list";
      if (action === "list") return api(busDir, "GET", "/approval/allowlist");
      if (action === "revoke") {
        if (!opts.id) throw new Error("approval allowlist revoke requires --id <alw_id>");
        return api(busDir, "DELETE", `/approval/allowlist/${encodeURIComponent(opts.id)}`);
      }
      if (action === "clear") return api(busDir, "DELETE", "/approval/allowlist");
      throw new Error(`unknown approval allowlist action: ${action} (list|revoke|clear)`);
    }
    default:
      throw new Error(`unknown approval command: ${sub} (mode|allowlist|config)`);
  }
}

async function recoveryCommand(busDir, sub, opts) {
  switch (sub) {
    case "status": {
      const cfg = await api(busDir, "GET", "/recovery/config");
      const state = await api(busDir, "GET", "/recovery/state?state=all");
      const events = await api(busDir, "GET", "/recovery/events?limit=10");
      return { ...cfg, states: state.states, summary: state.summary, events: events.events };
    }
    case "toggle": {
      if (opts.on !== true && opts.off !== true) throw new Error("recovery toggle 需要 --on 或 --off");
      const body = { enabled: opts.off !== true };
      if (opts.member) return api(busDir, "POST", `/recovery/members/${encodeURIComponent(String(opts.member))}/toggle`, body);
      return api(busDir, "PUT", "/recovery/config", body);
    }
    case "reset": {
      const body = { all: opts.all === true };
      if (opts.job) body.job_id = String(opts.job);
      if (opts.member) body.member_id = String(opts.member);
      if (opts["resume-now"]) body.resume_now = true;
      if (!body.all && !body.job_id && !body.member_id) {
        throw new Error("recovery reset 需要 --job <id>、--member <id> 或 --all");
      }
      return api(busDir, "POST", "/recovery/reset", body);
    }
    default:
      throw new Error(`unknown recovery command: ${sub} (status|toggle|reset)`);
  }
}

async function scriptCommand(busDir, sub, opts) {
  const id = opts.id != null ? String(opts.id) : "";
  const encId = () => {
    if (!id) throw new Error(`script ${sub} 需要 --id <script_id>`);
    return encodeURIComponent(id);
  };
  switch (sub) {
    case "list":
      return api(busDir, "GET", "/scripts");
    case "templates":
      return api(busDir, "GET", "/scripts/templates");
    case "add": {
      const templateId = opts.template ? String(opts.template) : "";
      if (!templateId && !opts.source) throw new Error("script add 需要 --template <tpl_id> 或 --source <file>");
      const body = { id: id || templateId || undefined, start_now: opts.start === true };
      if (templateId) body.template_id = templateId;
      if (opts.name) body.name = String(opts.name);
      if (opts.source) body.source = fs.readFileSync(path.resolve(String(opts.source)), "utf8");
      if (opts.entry) body.entry = String(opts.entry);
      if (opts.mode) body.mode = String(opts.mode);
      if (opts.interval != null) body.interval_sec = Number(opts.interval);
      return api(busDir, "POST", "/scripts", body);
    }
    case "show":
      return api(busDir, "GET", `/scripts/${encId()}?include_source=1`);
    case "start":
      return api(busDir, "POST", `/scripts/${encId()}/start`, {});
    case "stop":
      return api(busDir, "POST", `/scripts/${encId()}/stop`, {});
    case "restart":
      return api(busDir, "POST", `/scripts/${encId()}/restart`, {});
    case "reset":
      return api(busDir, "POST", `/scripts/${encId()}/reset`, { start_now: opts.start === true });
    case "trigger":
      if (!opts.summary) throw new Error("script trigger 需要 --summary <text>");
      return api(busDir, "POST", `/scripts/${encId()}/trigger`, {
        summary: String(opts.summary),
        severity: opts.severity ? String(opts.severity) : "warn",
        notify_pm: flagOn(opts.notify),
      });
    case "logs":
      return api(
        busDir,
        "GET",
        `/scripts/${encId()}/logs?lines=${Number(opts.lines) || 100}&since_seq=${Number(opts["since-seq"]) || 0}`,
      );
    case "rm":
      return api(busDir, "DELETE", `/scripts/${encId()}${flagOn(opts["delete-file"]) ? "?delete_file=1" : ""}`);
    case "reload":
      return api(busDir, "POST", "/scripts/reload", {});
    default:
      throw new Error(`unknown script command: ${sub} (list|templates|add|show|start|stop|restart|reset|trigger|logs|rm|reload)`);
  }
}

async function main() {
  const { pos, opts } = parseArgs(process.argv.slice(2));
  const cmd = pos[0] || "help";
  const busDir = path.resolve(String(opts.bus || process.env.ORCH_BUS_DIR || path.join(process.cwd(), ".agent-bus")));

  if (cmd === "help" || opts.help) {
    console.log(`orch v2 CLI
Commands:
  whoami [--member <id>]     (identity + daemon health + unread + memory skeleton health; lists candidates when no identity)
  status                     (daemon health + recent runs + job counts + pending approvals)
  job-list [--state <s>] [--run <id>]   (human-readable grouped jobs: 执行中/待处理/已完成)
  snapshot [--run <id>] [--summary]     (--summary prints concise text instead of JSON)
  memory init [--name <project>] [--member <id>]        (create MEMORY.md 4-section template, never overwrites)
  memory show                                           (print MEMORY.md content + line/byte budget)
  memory list [--status s] [--role r] [--scope s] [--q text] [--stale-days n] [--limit n]
  memory propose --title <t> --rule <r> [--scope s] [--role r] [--triggers a,b] [--rationale <text>] [--run <id>] [--job <id>] [--from <member>]
  memory curate --id <mem_id> --action approve|update|supersede|reject [--member pm] [--title t] [--rule r] [--triggers a,b] [--replace-with <id>] [--reason <text>]
  memory match [--role <r>] [--title <t>] [--brief <path>] [--q <text>]   (dry-run Top3 match, never bumps hits)
  memory extract --run <run_id> [--member pm]           (extract ## Memory Candidates from run reports)
  run-distill --id <run_id> [--member pm] [--gc]        (mark run distilled to unblock GC)
  gc [--dry-run] [--keep-runs 8] [--min-age-hours 24] [--archive] [--no-v1] [--prune-db] [--vacuum] [--force-undistilled] [--prune-worktrees] [--offline]
  member-add --id <id> --role <role> [--cli qodercli] [--model dfmodel] [--pane <n>] [--window <n>] [--worktree <dir>] [--branch <br>] [--persona <text>] [--coordinator]
  member-remove --id <id>    (removes member, requeues jobs, safe-reclaims its worktree, notifies PM)
  merge-list [--run <run_id>]                 (merge queue rows: repo/branch/status/attempt/conflicts)
  merge-enqueue --job <job_id>                (preflight + enqueue a worktree branch for merge)
  merge-retry --id <mq_id>                    (re-queue a conflict/failed row after fixing)
  merge-cancel --id <mq_id> [--note <text>]   (cancel a queued/running merge item)
  worktree-status                             (members' worktree/branch/dirty/merge-queue view)
  send --from <id> --to <id> --body <text> [--thread general] [--kind chat] [--reply-to <msg_id>]
  inbox --member <id> [--all]
  thread-create --file <json>                  (create a thread from a protocol and roster)
  thread-show --id <thread_id>
  thread-override --id <thread_id> --file <json> (apply a revision-bound human override)
  ack --id <msg_id> [--member <id>]
  run-create --id <id> --title <title> [--goal <text>] [--root <dir>]
  job-add --run <run_id> --id <job_id> --title <title> [--role dev] [--priority 50] [--depends a,b] [--brief <path>] [--report <path>]
  job-complete --id <job_id> [--status done] [--summary <text>] [--report <path>] [--merge]
  job-rework --id <job_id> [--reason <text>]
  job-ack    --id <job_id> [--member <id>] [--assigned-at <timestamp>]
  job-edit   --id <job_id> [--title <t>] [--role <r>] [--priority <n>] [--depends a,b] [--brief <path>] [--report <path>] [--summary <text>]   (queued only)
  job-delete --id <job_id> [--reason <text>]   (queued only)
  approve --id <apr_id> [--decision allowed|denied|dismissed] [--similar] [--scope project|member] [--reason <text>]
  approval mode [auto-safe|auto-all|smart|manual] [--pane-action close|park] [--unattended on|off] [--timeout <sec>] [--max-consecutive-denies <n>] [--json]
  approval allowlist [list | revoke --id <alw_id> | clear]
  config show|validate [--cli <name>] [--offline]  (effective orchestration settings or validation errors)
  approval config [--json]   (print the daemon's effective approval configuration)
  switch-agent --member <id> [--cli <cli>] [--model <model>] | --fallback-index <n>
  retry-quota --member <id>
  mcp-config --member <id>   (writes --mcp-config JSON file for qodercli/claude)
  hub start [--port 4318] [--host 127.0.0.1] [--registry <path>] [--foreground] [--no-open] [--legacy-daemons]
  hub status [--registry <path>]
  hub stop   [--registry <path>]
  hub pair   [--registry <path>] [--base-url <url>] [--qr]   (prints pairing code + pair_url; --qr also renders ASCII QR on stderr)
  hub open   [--registry <path>]
  recovery status                       (self-healing policy, breaker states, recent events)
  recovery toggle --on|--off [--member <id>]   (toggle recovery globally or per member)
  recovery reset [--job <id>] [--member <id>] [--all]   (clear breakers; --resume-now to re-evaluate)
  script list | templates               (managed companion scripts)
  script add --template <tpl_id> [--id <script_id>] [--start]   (create from built-in template)
  script add --id <script_id> --source <file> [--start]         (create from a source file)
  script show|start|stop|restart|reset|trigger|logs|rm --id <id>   (trigger needs --summary; logs takes --lines)
  script reload                         (rescan scripts.json manifest)`);
    return;
  }

  let out;
  switch (cmd) {
    case "config": {
      const action = pos[1] || "show";
      if (!["show", "validate"].includes(action)) throw new Error("expected config show|validate");
      const meta = readDaemonMeta(busDir);
      if (!opts.offline && meta && await daemonHealth(meta)) {
        const query = opts.cli ? `?cli=${encodeURIComponent(opts.cli)}` : "";
        out = await api(busDir, "GET", `/config/${action}${query}`, null, { allowInvalid: true });
      } else {
        out = queryOrchConfig(busDir, action, { cli: opts.cli, validateTeam });
      }
      if (!out.ok) process.exitCode = 1;
      break;
    }
    case "hub":
      out = await hubCommand(pos[1] || "status", opts);
      if (pos[1] === "pair" && opts.qr && out && typeof out.qr_ascii === "string") {
        process.stderr.write(`${out.qr_ascii}\n`);
      }
      break;
    case "mcp-config": {
      const mid = String(opts.member || "agent");
      const cfgPath = writeMcpConfigFile(busDir, mid);
      out = { ok: true, member: mid, mcp_config: cfgPath };
      break;
    }
    case "snapshot":
      out = opts.summary
        ? summarizeSnapshot(await api(busDir, "GET", `/snapshot${opts.run ? `?run_id=${encodeURIComponent(opts.run)}` : ""}`))
        : await api(busDir, "GET", `/snapshot${opts.run ? `?run_id=${encodeURIComponent(opts.run)}` : ""}`);
      break;
    case "whoami":
      out = await whoamiCommand(busDir, opts);
      break;
    case "status":
      out = await statusCommand(busDir);
      break;
    case "job-list":
      out = await jobListCommand(busDir, opts);
      break;
    case "memory":
      out = await memoryCommand(pos[1] || "show", busDir, opts);
      break;
    case "run-distill":
      out = await runDistillCommand(busDir, opts);
      break;
    case "gc":
      out = await gcCommand(busDir, opts);
      break;
    case "switch-agent":
    case "retry-quota": {
      const member = opts.member;
      if (typeof member !== "string" || !member) throw new Error("--member is required");
      const fallback = opts["fallback-index"];
      const body = cmd === "switch-agent" ? { cli: opts.cli, model: opts.model,
        ...(fallback == null ? {} : { fallback_index: /^\d+$/.test(String(fallback)) ? Number(fallback) : -1 }) } : {};
      out = await api(busDir, "POST", `/members/${encodeURIComponent(member)}/${cmd}`, body);
      break;
    }
    case "member-add":
      out = await api(busDir, "POST", "/members", {
        id: opts.id,
        role: opts.role || opts.id,
        cli: opts.cli || getDefaultCliValue("member_cli"),
        model: opts.model || "default",
        mode: opts.mode || null,
        effort: opts.effort || null,
        pane_id: opts.pane != null ? Number(opts.pane) : null,
        window_id: opts.window != null ? Number(opts.window) : null,
        pebrel_generation: opts["pebrel-generation"],
        pebrel_process_id: opts["pebrel-process-id"] == null ? undefined : Number(opts["pebrel-process-id"]),
        worktree: opts.worktree || null,
        branch: opts.branch || null,
        persona: opts.persona || "",
        is_coordinator: Boolean(opts.coordinator || opts.id === "lead"),
      });
      break;
    case "member-remove":
      out = await api(busDir, "DELETE", `/members/${encodeURIComponent(opts.id)}`);
      break;
    case "merge-list":
      out = await mergeListCommand(busDir, opts);
      break;
    case "merge-enqueue":
      if (!opts.job) throw new Error("merge-enqueue requires --job <job_id>");
      out = await api(busDir, "POST", "/merge-queue", { job_id: String(opts.job) });
      break;
    case "merge-retry":
      if (!opts.id) throw new Error("merge-retry requires --id <mq_id>");
      out = await api(busDir, "POST", `/merge-queue/${encodeURIComponent(String(opts.id))}/retry`, {});
      break;
    case "merge-cancel":
      if (!opts.id) throw new Error("merge-cancel requires --id <mq_id>");
      out = await api(
        busDir,
        "POST",
        `/merge-queue/${encodeURIComponent(String(opts.id))}/cancel`,
        opts.note !== undefined ? { note: String(opts.note) } : {},
      );
      break;
    case "worktree-status":
      out = await worktreeStatusCommand(busDir);
      break;
    case "send":
      out = await api(busDir, "POST", "/messages", {
        from_id: opts.from || process.env.ORCH_MEMBER_ID || "lead",
        to_id: opts.to,
        body: opts.body,
        thread_id: opts.thread || "general",
        kind: opts.kind || (opts["reply-to"] ? "reply" : "chat"),
        reply_to: opts["reply-to"] || null,
      });
      break;
    case "thread-create":
    case "thread-show":
    case "thread-override": {
      if (cmd !== "thread-create" && !opts.id) throw new Error(`${cmd} requires --id <thread_id>`);
      const endpoint = cmd === "thread-create" ? "/threads" : `/threads/${encodeURIComponent(opts.id)}/${cmd === "thread-show" ? "protocol" : "human_override"}`;
      if (cmd === "thread-show") out = await api(busDir, "GET", endpoint);
      else {
        if (!opts.file) throw new Error(`${cmd} requires --file <json>`);
        const document = JSON.parse(fs.readFileSync(path.resolve(opts.file), "utf8").replace(/^\uFEFF/, ""));
        out = await api(busDir, "POST", endpoint, document);
      }
      break;
    }
    case "inbox":
      out = await api(
        busDir,
        "GET",
        `/inbox/${encodeURIComponent(opts.member || process.env.ORCH_MEMBER_ID || "lead")}?seen=1${opts.all ? "&all=1" : ""}`,
      );
      break;
    case "ack":
      out = await api(busDir, "POST", `/messages/${encodeURIComponent(opts.id)}/ack`, {
        actor_id: opts.member || process.env.ORCH_MEMBER_ID || null,
      });
      break;
    case "run-create":
      out = await api(busDir, "POST", "/runs", {
        id: opts.id,
        title: opts.title || opts.id,
        goal: opts.goal || "",
        project_root: opts.root || path.dirname(busDir),
      });
      break;
    case "job-add":
      out = await api(busDir, "POST", "/jobs", {
        id: opts.id,
        run_id: opts.run,
        title: opts.title || opts.id,
        role: opts.role || "dev",
        priority: opts.priority != null ? Number(opts.priority) : 50,
        depends_on: opts.depends ? String(opts.depends).split(",").map((s) => s.trim()).filter(Boolean) : [],
        brief_path: opts.brief || null,
        report_path: opts.report || null,
      });
      break;
    case "job-complete":
      out = await api(busDir, "POST", `/jobs/${encodeURIComponent(opts.id)}/complete`, {
        status: opts.status || "done",
        summary: opts.summary || "",
        report_path: opts.report || null,
        enqueue_merge: Boolean(opts.merge),
      });
      break;
    case "job-rework":
      out = await api(busDir, "POST", `/jobs/${encodeURIComponent(opts.id)}/rework`, {
        reason: opts.reason || "",
        brief_path: opts.brief || null,
      });
      break;
    case "job-ack":
      out = await api(busDir, "POST", `/jobs/${encodeURIComponent(opts.id)}/ack`, {
        member_id: opts.member || process.env.ORCH_MEMBER_ID || "agent",
        assigned_at: opts["assigned-at"],
      });
      break;
    case "job-edit": {
      const body = {};
      if (opts.title !== undefined) body.title = String(opts.title);
      if (opts.role !== undefined) body.role = String(opts.role);
      if (opts.priority !== undefined) body.priority = Number(opts.priority);
      if (opts.depends !== undefined) {
        body.depends_on = String(opts.depends)
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean);
      }
      if (opts.brief !== undefined) body.brief_path = opts.brief === "" ? null : String(opts.brief);
      if (opts.report !== undefined) body.report_path = opts.report === "" ? null : String(opts.report);
      if (opts.summary !== undefined) body.summary = String(opts.summary);
      out = await api(busDir, "PATCH", `/jobs/${encodeURIComponent(opts.id)}`, body);
      break;
    }
    case "job-delete":
      out = await api(
        busDir,
        "DELETE",
        `/jobs/${encodeURIComponent(opts.id)}`,
        opts.reason !== undefined ? { reason: String(opts.reason) } : {},
      );
      break;
    case "approval":
      out = await approvalCommand(pos[1], pos[2], busDir, opts);
      break;
    case "recovery":
      out = await recoveryCommand(busDir, pos[1] || "status", opts);
      break;
    case "script":
      out = await scriptCommand(busDir, pos[1] || "list", opts);
      break;
    case "approve":
      out = await api(busDir, "POST", `/approvals/${encodeURIComponent(opts.id)}/decide`, {
        status: opts.decision || "allowed",
        decided_by: "human-cli",
        reason: opts.reason || "",
        ...(flagOn(opts.similar) ? { allow_similar: true } : {}),
        ...(opts.scope ? { scope: String(opts.scope) } : {}),
      });
      break;
    default:
      throw new Error(`unknown command: ${cmd}`);
  }
  console.log(typeof out === "string" ? out : JSON.stringify(out, null, 2));
}

if (isMain(import.meta.url)) {
  main().catch((err) => {
    const body = { ok: false, error: String(err?.message || err) };
    if (err?.status != null) body.status = err.status;
    if (err?.data?.state) body.state = err.data.state;
    console.log(JSON.stringify(body, null, 2));
    process.exit(1);
  });
}
