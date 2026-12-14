#!/usr/bin/env node
// V2 Modern SSE-Driven TUI Dashboard (`board.mjs`).
// Pure view client: zero business logic, truecolor card UI, CJK-aware layout, flicker-free rendering.
// Views: [1 协作] [2 任务池] [3 审批] [4 合并]

import path from "node:path";
import os from "node:os";
import http from "node:http";
import fs from "node:fs";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { isMain } from "../scripts/is-main.mjs";
import { readDaemonMeta } from "./orch-daemon.mjs";
import { resolvePebrelCli, isWsl, wslDistro, wrapWslTabCommand } from "./wsl-env.mjs";

const SCRIPT_PATH = fileURLToPath(import.meta.url);

const VIEWS = [
  { id: "team", key: "1", label: "协作" },
  { id: "pool", key: "2", label: "任务池" },
  { id: "approvals", key: "3", label: "审批" },
  { id: "merge", key: "4", label: "合并" },
];

// Modern 24-bit Truecolor palette (Slate / Indigo / Emerald / Cyan / Amber / Rose)
const C = {
  reset: "\x1b[0m",
  bold: "\x1b[1m",
  dim: "\x1b[2m",
  text: "\x1b[38;2;226;232;240m",
  muted: "\x1b[38;2;148;163;184m",
  subtle: "\x1b[38;2;71;85;105m",
  indigo: "\x1b[38;2;129;140;248m",
  cyan: "\x1b[38;2;56;189;248m",
  emerald: "\x1b[38;2;52;211;153m",
  amber: "\x1b[38;2;251;191;36m",
  rose: "\x1b[38;2;251;113;133m",
  bgIndigo: "\x1b[48;2;79;70;229m\x1b[38;2;255;255;255m",
  bgSlate: "\x1b[48;2;30;41;59m\x1b[38;2;203;213;225m",
  bgRose: "\x1b[48;2;190;18;60m\x1b[38;2;255;255;255m",
  bgEmerald: "\x1b[48;2;6;95;70m\x1b[38;2;167;243;208m",
  bgCyan: "\x1b[48;2;14;116;144m\x1b[38;2;207;250;254m",
  bgAmber: "\x1b[48;2;146;64;14m\x1b[38;2;254;243;199m",
  hideCursor: "\x1b[?25l",
  showCursor: "\x1b[?25h",
  home: "\x1b[H",
  clearEol: "\x1b[K",
  clearBelow: "\x1b[J",
};

export function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (!a.startsWith("--")) continue;
    // Support both `--bus <dir>` and `--bus=<dir>`; the equals form used to be
    // dropped silently, making the board fall back to `cwd/.agent-bus`.
    const eq = a.indexOf("=");
    if (eq > 2) {
      out[a.slice(2, eq)] = a.slice(eq + 1);
      continue;
    }
    const next = argv[i + 1];
    if (next !== undefined && !next.startsWith("--")) {
      out[a.slice(2)] = next;
      i += 1;
    } else {
      out[a.slice(2)] = true;
    }
  }
  return out;
}

function stripAnsi(s) {
  return String(s || "").replace(/\x1b\[[0-9;?]*[A-Za-z]/g, "");
}

function charWidth(code) {
  if (
    (code >= 0x1100 && code <= 0x115f) ||
    (code >= 0x2e80 && code <= 0xa4cf) ||
    (code >= 0xac00 && code <= 0xd7a3) ||
    (code >= 0xf900 && code <= 0xfaff) ||
    (code >= 0xfe10 && code <= 0xfe6f) ||
    (code >= 0xff00 && code <= 0xff60) ||
    (code >= 0xffe0 && code <= 0xffe6)
  ) {
    return 2;
  }
  return 1;
}

function visualWidth(s) {
  const plain = stripAnsi(s);
  let w = 0;
  for (const ch of plain) w += charWidth(ch.codePointAt(0) || 0);
  return w;
}

function clipVisual(str, maxW) {
  if (maxW <= 0) return "";
  const plain = String(str || "").replace(/[\r\n\t]+/g, " ");
  let w = 0;
  let out = "";
  for (const ch of plain) {
    const cw = charWidth(ch.codePointAt(0) || 0);
    if (w + cw > maxW) {
      if (maxW >= 2) return out.slice(0, Math.max(0, out.length - 1)) + "…";
      return out;
    }
    out += ch;
    w += cw;
  }
  return out;
}

function padRight(ansiStr, targetW) {
  const w = visualWidth(ansiStr);
  if (w >= targetW) return ansiStr;
  return ansiStr + " ".repeat(targetW - w);
}

function relTime(iso) {
  if (!iso) return "";
  const sec = Math.max(0, Math.floor((Date.now() - Date.parse(iso)) / 1000));
  if (Number.isNaN(sec)) return "";
  if (sec < 60) return `${sec}s`;
  if (sec < 3600) return `${Math.floor(sec / 60)}m`;
  return `${Math.floor(sec / 3600)}h`;
}

function statePill(state) {
  const s = String(state || "").toLowerCase();
  if (["done", "acked", "merged", "allowed"].includes(s)) return `${C.bgEmerald} ✓ ${s.toUpperCase()} ${C.reset}`;
  if (["running", "delivered", "verified"].includes(s)) return `${C.bgCyan} ● ${s.toUpperCase()} ${C.reset}`;
  if (["failed", "denied", "rejected", "conflict", "cancelled"].includes(s)) return `${C.bgRose} ✗ ${s.toUpperCase()} ${C.reset}`;
  if (s === "idle") return `${C.bgSlate} ○ IDLE ${C.reset}`;
  return `${C.bgAmber} ◐ ${s.toUpperCase()} ${C.reset}`;
}

function progressBar(done, total, barWidth = 14) {
  const pct = total > 0 ? Math.round((done / total) * 100) : 0;
  const filled = total > 0 ? Math.round((done / total) * barWidth) : 0;
  const bar = `${C.emerald}${"█".repeat(filled)}${C.subtle}${"░".repeat(Math.max(0, barWidth - filled))}${C.reset}`;
  return `${bar} ${C.bold}${C.text}${pct}%${C.reset}`;
}

// Task-pool grouping: running/assigned -> 执行中, queued/backlog -> 待处理,
// terminal + review states -> 已完成 (collapsed by default in the 全部 view).
const POOL_GROUPS = [
  { id: "running", label: "执行中", states: ["running", "assigned"] },
  { id: "pending", label: "待处理", states: ["queued", "backlog"] },
  { id: "done", label: "已完成", states: ["done", "failed", "cancelled", "review"] },
];

export const POOL_FILTERS = ["all", "running", "pending", "done"];

const POOL_FILTER_LABELS = { all: "全部", running: "执行中", pending: "待处理", done: "已完成" };

// Pure grouping + flattening shared by renderSnapshot and the interactive key loop.
// `visibleJobs` is exactly the render order of selectable cards (cursor maps onto it).
// The 已完成 group is only collapsed in the 全部 view; an explicit filter always
// shows its jobs in full (filtering to 已完成 implies wanting to read it).
export function groupPoolJobs(jobs = [], { filter = "all", doneCollapsed = true } = {}) {
  const groups = POOL_GROUPS.map((def) => ({ id: def.id, label: def.label, states: def.states, jobs: [] }));
  for (const j of jobs) {
    const state = String(j?.state || "").toLowerCase();
    const group = groups.find((g) => g.states.includes(state)) || groups[1];
    group.jobs.push(j);
  }
  const activeFilter = POOL_FILTERS.includes(filter) ? filter : "all";
  const shown = groups.filter((g) => activeFilter === "all" || g.id === activeFilter);
  const rows = [];
  const visibleJobs = [];
  for (const g of shown) {
    const collapsed = g.id === "done" && doneCollapsed && activeFilter === "all";
    rows.push({ type: "header", group: g, collapsed });
    if (collapsed) continue;
    for (const j of g.jobs) {
      rows.push({ type: "job", job: j });
      visibleJobs.push(j);
    }
  }
  return { groups, visibleJobs, rows, filter: activeFilter };
}

function renderCard(contentLines, width, { selected = false, accentColor = C.subtle } = {}) {
  const innerW = Math.max(20, width - 4);
  const border = selected ? C.indigo : accentColor;
  const out = [];
  out.push(`${border}╭${"─".repeat(innerW + 2)}╮${C.reset}`);
  for (const line of contentLines) {
    out.push(`${border}│${C.reset} ${padRight(line, innerW)} ${border}│${C.reset}`);
  }
  out.push(`${border}╰${"─".repeat(innerW + 2)}╯${C.reset}`);
  return out;
}

export function renderSnapshot(snap, { view = "team", cursor = 0, width = 76, live = true, poolFilter = "all", doneCollapsed = true, approvalConfig = null, showHelp = false } = {}) {
  const W = Math.max(46, Math.min(108, Number(width) || 76));
  const lines = [];

  const members = snap.members || [];
  const jobs = snap.jobs || [];
  const approvals = snap.pending_approvals || [];
  const mergeItems = snap.merge_queue || [];
  const doneJobs = jobs.filter((j) => j.state === "done").length;
  const runningJobs = jobs.filter((j) => j.state === "running").length;
  const nowStr = new Date().toTimeString().slice(0, 8);
  const projectTitle = snap.runs?.[0]?.title ? clipVisual(snap.runs[0].title, Math.max(12, W - 36)) : "Pebrel Multi-Agent";

  // 1. Sleek Top Header
  const liveTag = live ? `${C.emerald}● LIVE${C.reset}` : `${C.amber}◌ SYNC${C.reset}`;
  let modeBadge = "";
  if (approvalConfig === "unknown") {
    modeBadge = ` ${C.bgSlate}${C.bold}${C.amber}[UNKNOWN]${C.reset}`;
  } else if (approvalConfig) {
    const mode = String(approvalConfig.mode || approvalConfig.approval_mode || "unknown").toLowerCase();
    const label = mode === "auto-safe" ? "AUTO-SAFE" : mode === "auto-all" ? "AUTO-ALL" : mode === "smart" ? "SMART" : mode === "manual" ? "MANUAL" : "UNKNOWN";
    const bg = mode === "manual" ? C.bgRose : mode === "smart" ? C.bgCyan : mode === "auto-all" ? C.bgAmber : mode === "auto-safe" ? C.bgEmerald : C.bgSlate;
    modeBadge = ` ${bg}${C.bold}[${label}]${C.reset}`;
  }
  const leftHead = `${C.indigo}${C.bold}◆ V2${C.reset} ${C.bold}${C.text}${projectTitle}${C.reset}${modeBadge}`;
  const rightHead = `${liveTag} ${C.muted}#${snap.seq || 0} ${nowStr}${C.reset}`;
  const gap = Math.max(1, W - visualWidth(leftHead) - visualWidth(rightHead));
  lines.push(`${leftHead}${" ".repeat(gap)}${rightHead}`);

  // 2. Segmented Pill Tab Bar
  const tabs = VIEWS.map((v) => {
    let badge = "";
    if (v.id === "approvals" && approvals.length > 0) badge = ` ${approvals.length}`;
    if (v.id === "pool" && jobs.length > 0) badge = ` ${doneJobs}/${jobs.length}`;
    if (v.id === "merge" && mergeItems.length > 0) badge = ` ${mergeItems.length}`;
    const txt = ` ${v.key} ${v.label}${badge} `;
    if (v.id === view) return `${C.bgIndigo}${C.bold}${txt}${C.reset}`;
    if (v.id === "approvals" && approvals.length > 0) return `${C.bgRose}${C.bold}${txt}${C.reset}`;
    return `${C.bgSlate}${txt}${C.reset}`;
  }).join(" ");
  lines.push(tabs);

  // 3. Compact KPI Strip
  const kpi = `${C.muted}成员${C.reset} ${C.bold}${C.text}${members.length}${C.reset}  ${C.muted}进度${C.reset} ${progressBar(doneJobs, jobs.length, 10)} ${C.muted}(${runningJobs}运行/${jobs.length}总)${C.reset}`;
  lines.push(kpi);
  lines.push(`${C.subtle}${"─".repeat(W)}${C.reset}`);

  // 4. Active View Body
  if (view === "team") {
    if (!members.length) {
      lines.push(`${C.muted}  暂无在线成员工位${C.reset}`);
    } else {
      for (const [idx, m] of members.entries()) {
        const sel = idx === cursor;
        const dot = m.state === "running" ? `${C.cyan}●${C.reset}` : `${C.emerald}○${C.reset}`;
        const headL = `${dot} ${C.bold}${C.text}${m.id}${C.reset} ${C.muted}· ${m.role}${C.reset}`;
        const headR = statePill(m.state);
        const innerW = Math.max(20, W - 4);
        const hGap = Math.max(1, innerW - visualWidth(headL) - visualWidth(headR));
        const meta = `${C.muted}${m.cli} · ${m.model}${m.mode ? ` · ${m.mode}` : ""} · pane:${m.pane_id ?? "-"}${m.current_job_id ? ` · ${C.cyan}job:${m.current_job_id}${C.reset}` : ""}${C.reset}`;
        lines.push(...renderCard([`${headL}${" ".repeat(hGap)}${headR}`, clipVisual(stripAnsi(meta), innerW).replace(/^/, C.muted) + C.reset], W, { selected: sel }));
      }
    }

    lines.push(`${C.bold}${C.text}协作消息流${C.reset} ${C.muted}(SQLite ACK)${C.reset}`);
    const msgs = (snap.recent_messages || []).slice(-6);
    if (!msgs.length) {
      lines.push(`${C.muted}  暂无消息记录${C.reset}`);
    } else {
      for (const msg of msgs) {
        const ackTag =
          msg.status === "acked"
            ? `${C.emerald}✓ACK${C.reset}`
            : msg.status === "delivered"
              ? `${C.cyan}→SENT${C.reset}`
              : `${C.amber}◷WAIT${C.reset}`;
        const who = `${C.indigo}${msg.from_id}${C.reset}${C.muted}→${C.reset}${C.text}${msg.to_id}${C.reset}`;
        const age = `${C.muted}${relTime(msg.created_at)}${C.reset}`;
        const bodyBudget = Math.max(12, W - visualWidth(who) - visualWidth(ackTag) - visualWidth(age) - 6);
        const snippet = clipVisual(msg.body, bodyBudget);
        lines.push(` ${ackTag} ${who} ${C.text}${snippet}${C.reset} ${age}`);
      }
    }
  } else if (view === "pool") {
    if (!jobs.length) {
      lines.push(`${C.muted}  任务池为空，等待产研主管通过 MCP job_enqueue 拆解派单…${C.reset}`);
    } else {
      const innerW = Math.max(20, W - 4);
      const pool = groupPoolJobs(jobs, { filter: poolFilter, doneCollapsed });
      let visibleIdx = 0;
      for (const row of pool.rows) {
        if (row.type === "header") {
          const g = row.group;
          const color = g.id === "running" ? C.cyan : g.id === "pending" ? C.amber : C.emerald;
          const suffix = row.collapsed ? ` · 已折叠（z 展开）` : "";
          lines.push(`${color}${C.bold}▸ ${g.label} (${g.jobs.length})${suffix}${C.reset}`);
          continue;
        }
        const j = row.job;
        const sel = visibleIdx === cursor;
        visibleIdx += 1;
        const headL = `${C.bold}${C.text}${j.id}${C.reset} ${C.bgSlate} ${String(j.role || "dev").toUpperCase()} ${C.reset} ${C.muted}P${j.priority}${C.reset}`;
        const headR = statePill(j.state);
        const hGap = Math.max(1, innerW - visualWidth(headL) - visualWidth(headR));
        const subParts = [clipVisual(j.title, Math.max(14, innerW - 20))];
        if (j.assigned_to) subParts.push(`@${j.assigned_to}`);
        if (j.depends_on?.length) subParts.push(`↳ dep:${j.depends_on.join(",")}`);
        if (j.rework_count > 0) subParts.push(`返工:${j.rework_count}/${j.max_rework}`);
        const accent = j.state === "done" ? C.emerald : j.state === "running" ? C.cyan : j.state === "failed" ? C.rose : C.subtle;
        lines.push(...renderCard([`${headL}${" ".repeat(hGap)}${headR}`, `${C.muted}${clipVisual(subParts.join(" · "), innerW)}${C.reset}`], W, { selected: sel, accentColor: accent }));
      }
    }
  } else if (view === "approvals") {
    const timeoutSec =
      Number(approvalConfig?.escalation?.effective_sec ?? approvalConfig?.escalation?.timeout_sec ?? approvalConfig?.policy?.escalation_timeout_sec) || 0;
    if (!approvals.length) {
      lines.push(...renderCard([`${C.emerald}${C.bold}✓ 当前无待人工审批项${C.reset}`, `${C.muted}所有常规/只读操作已由 L1 原生模式与 L2/L3 自动放行${C.reset}`], W, { accentColor: C.emerald }));
    } else {
      const innerW = Math.max(20, W - 4);
      for (const [idx, a] of approvals.entries()) {
        const sel = idx === cursor;
        const riskPill = a.risk === "high" ? `${C.bgRose} HIGH ${C.reset}` : a.risk === "low" ? `${C.bgEmerald} LOW ${C.reset}` : `${C.bgAmber} MED ${C.reset}`;
        let remainTag = "";
        if (timeoutSec > 0) {
          const started = Date.parse(a.escalated_at || a.created_at || "");
          if (Number.isFinite(started)) {
            const remain = Math.round((started + timeoutSec * 1000 - Date.now()) / 1000);
            remainTag = remain <= 0 ? ` ${C.bgRose} 已超时 ${C.reset}` : ` ${C.muted}⏳${remain}s${C.reset}`;
          }
        }
        const head = `${riskPill} ${C.bold}${C.text}${a.member_id || `pane:${a.pane_id}`}${C.reset} ${C.muted}[${a.source}]${C.reset}${remainTag}`;
        const sum = `${C.text}${clipVisual(a.summary_zh || "待确认命令", innerW)}${C.reset}`;
        const cmd = `${C.muted}$ ${clipVisual(a.command || a.target_path || "", innerW - 2)}${C.reset}`;
        const actions = sel
          ? `${C.bgEmerald} Enter 放行 ${C.reset}  ${C.bgCyan} a 放行同类 ${C.reset}  ${C.bgRose} x 拒绝 ${C.reset}  ${C.bgSlate} d 忽略 ${C.reset}`
          : `${C.muted}按 ↑↓ 选中后操作${C.reset}`;
        lines.push(...renderCard([head, sum, cmd, actions], W, { selected: sel, accentColor: a.risk === "high" ? C.rose : C.amber }));
      }
    }
  } else if (view === "merge") {
    if (!mergeItems.length) {
      lines.push(`${C.muted}  暂无待合并 Worktree 分支${C.reset}`);
    } else {
      const innerW = Math.max(20, W - 4);
      for (const [idx, mq] of mergeItems.entries()) {
        const sel = idx === cursor;
        const repo = mq.repo_root ? path.basename(String(mq.repo_root)) : "";
        const headL = `${C.bold}${C.text}#${mq.id} ${mq.branch}${C.reset}`;
        const headR = statePill(mq.status);
        const hGap = Math.max(1, innerW - visualWidth(headL) - visualWidth(headR));
        let conflicts = [];
        try {
          conflicts = JSON.parse(mq.conflict_files_json || "[]");
        } catch {
          conflicts = [];
        }
        const parts = [];
        if (repo) parts.push(repo);
        parts.push(`job:${mq.job_id}`, `@${mq.member_id}`);
        if (Number(mq.attempt_count) > 0) parts.push(`try:${mq.attempt_count}`);
        if (conflicts.length) parts.push(`冲突:${conflicts.length} ${conflicts.slice(0, 2).join(",")}`);
        else parts.push(mq.diff_stat || "clean");
        const sub = `${C.muted}${parts.join(" · ")}${C.reset}`;
        lines.push(...renderCard([`${headL}${" ".repeat(hGap)}${headR}`, clipVisual(stripAnsi(sub), innerW).replace(/^/, C.muted) + C.reset], W, { selected: sel }));
      }
    }
  }

  // 5. Sleek Footer Key Hints
  lines.push(`${C.subtle}${"─".repeat(W)}${C.reset}`);
  const hint =
    view === "team"
      ? "←/→ 1-4 切页 · ↑/↓ 选择 · Enter 切到该成员面板 · r 刷新 · ? 帮助"
      : view === "pool"
        ? `筛选:${POOL_FILTER_LABELS[poolFilter] || "全部"} · f 循环 · z ${doneCollapsed ? "展开" : "折叠"}已完成 · ↑/↓ 选择 · ←/→ 1-4 切页 · r 刷新 · ? 帮助`
        : view === "approvals"
          ? "←/→ 1-4 切页 · ↑/↓ 选择 · Enter 放行 · a 放行同类 · x 拒绝 · d 忽略 · ? 帮助"
          : "←/→ 1-4 切页 · ↑/↓ 选择 · r 刷新 · Ctrl+C 退出 · ? 帮助";
  lines.push(`${C.muted}${clipVisual(hint, W)}${C.reset}`);
  if (showHelp) {
    const help =
      "帮助: 1-4 切页 · ↑↓ 选择 · r 刷新 · ? 收起帮助 · 审批页: Enter 放行 / a 放行并本会话放行同类 / x 拒绝 / d 忽略";
    lines.push(`${C.subtle}${clipVisual(help, W)}${C.reset}`);
  }

  return lines.join("\n");
}

async function fetchSnapshot(meta, runId = null) {
  const q = runId ? `?run_id=${encodeURIComponent(runId)}` : "";
  const res = await fetch(`${meta.url}/snapshot${q}`, {
    headers: { Authorization: `Bearer ${meta.token}` },
  });
  return res.json();
}

async function postJson(meta, apiPath, body) {
  const res = await fetch(`${meta.url}${apiPath}`, {
    method: "POST",
    headers: { Authorization: `Bearer ${meta.token}`, "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  return res.json();
}

async function fetchApprovalConfig(meta) {
  try {
    const res = await fetch(`${meta.url}/approval/config`, {
      headers: { Authorization: `Bearer ${meta.token}` },
    });
    const data = await res.json();
    return data?.ok ? data : null;
  } catch {
    return null;
  }
}

export function expandTildePath(raw) {
  if (typeof raw !== "string") return raw;
  if (raw === "~") return os.homedir();
  if (raw.startsWith("~/") || raw.startsWith("~\\")) return path.join(os.homedir(), raw.slice(2));
  return raw;
}

export function resolveBusDir(args, { cwd = process.cwd(), env = process.env } = {}) {
  const explicit = args?.bus ? String(args.bus) : "";
  const fromEnv = env?.ORCH_BUS_DIR ? String(env.ORCH_BUS_DIR) : "";
  const raw = explicit || fromEnv || path.join(cwd, ".agent-bus");
  return path.resolve(cwd, expandTildePath(raw));
}

function shellToken(token) {
  const s = String(token);
  if (!/[\s"&|<>^()]/.test(s) && s !== "") return s;
  return `"${s.replace(/"/g, '\\"')}"`;
}

function posixToken(token) {
  const s = String(token);
  if (/^[A-Za-z0-9_@%+=:,./-]+$/.test(s)) return s;
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

export function buildLaunchPlan({ args = {}, cwd = process.cwd(), env = process.env, scriptPath = SCRIPT_PATH, nodePath = process.execPath } = {}) {
  const busDir = resolveBusDir(args, { cwd, env });
  const cli = resolvePebrelCli(env);
  const callerPane = env.PEBREL_PANE_ID ? String(env.PEBREL_PANE_ID) : null;
  const mode = args.launch === "split" && callerPane ? "split" : "tab";
  const wsl = isWsl(env);

  const boardCmd = [nodePath, "--disable-warning=ExperimentalWarning", scriptPath, "--bus", busDir];
  if (args.run) boardCmd.push("--run", String(args.run));
  if (args.view) boardCmd.push("--view", String(args.view));

  const focusArgs = callerPane && !args["no-focus-back"] ? ["ctl", "focus", "--pane", callerPane] : null;

  if (mode === "split") {
    const splitArgs = ["ctl", "split", "--pane", callerPane, "--direction", "right"];
    if (args.window != null) splitArgs.push("--window", String(args.window));
    // The split inherits the caller's WSL shell, so send POSIX syntax there
    // (PowerShell's `&` call operator would be a syntax error inside bash/zsh).
    const splitSendLine = wsl
      ? boardCmd.map(posixToken).join(" ")
      : `& ${boardCmd.map(shellToken).join(" ")}`;
    return { mode, busDir, cli, callerPane, boardCmd, splitArgs, splitSendLine, focusArgs };
  }

  const wslWrap = wsl
    ? wrapWslTabCommand(boardCmd, { distro: wslDistro(env), cwd: path.dirname(busDir) })
    : null;
  const tabArgs = ["tab", "new"];
  const tabCwd = wslWrap ? wslWrap.tabCwd : path.dirname(busDir);
  if (tabCwd) tabArgs.push("--cwd", tabCwd);
  if (args.window != null) tabArgs.push("--window", String(args.window));
  tabArgs.push("--command", ...(wslWrap ? wslWrap.argv : boardCmd));
  return { mode, busDir, cli, callerPane, boardCmd, tabArgs, focusArgs };
}

function cliCommand(cli, cliArgs) {
  if (/\.(?:c|m)?js$/i.test(cli)) {
    return { file: process.execPath, args: ["--disable-warning=ExperimentalWarning", cli, ...cliArgs] };
  }
  return { file: cli, args: cliArgs };
}

function runCli(cli, cliArgs, timeout) {
  const { file, args: full } = cliCommand(cli, cliArgs);
  return spawnSync(file, full, { encoding: "utf8", windowsHide: true, timeout });
}

function parseCliResult(r, fallbackError) {
  try {
    return JSON.parse(r.stdout || "{}");
  } catch {
    return { ok: false, error: r.stderr || fallbackError };
  }
}

function launchBoard(args) {
  const plan = buildLaunchPlan({ args });

  if (plan.mode === "split") {
    const r = runCli(plan.cli, plan.splitArgs, 10000);
    const parsed = parseCliResult(r, "split_failed");
    const newPaneId = parsed?.result?.action?.pane_id ?? null;
    const winId = parsed?.result?.action?.window_id ?? args.window ?? null;
    if (parsed?.ok && newPaneId != null) {
      const sendArgs = ["pane", "send", String(newPaneId), plan.splitSendLine];
      if (winId != null) sendArgs.push("--window", String(winId));
      runCli(plan.cli, sendArgs, 6000);
      if (plan.focusArgs) {
        const fArgs = [...plan.focusArgs];
        if (winId != null) fArgs.push("--window", String(winId));
        runCli(plan.cli, fArgs, 5000);
      }
    }
    console.log(JSON.stringify({ ok: Boolean(parsed?.ok && newPaneId != null), mode: "split", window_id: winId, pane_id: newPaneId, focused_back: !args["no-focus-back"] }));
    return;
  }

  const r = runCli(plan.cli, plan.tabArgs, 10000);
  const parsed = parseCliResult(r, "tab_new_failed");
  if (parsed?.ok && plan.focusArgs) {
    runCli(plan.cli, plan.focusArgs, 5000);
  }
  console.log(JSON.stringify({ ok: Boolean(parsed?.ok), mode: "tab", pane_id: parsed?.result?.action?.pane_id ?? null, focused_back: Boolean(plan.focusArgs) }));
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.launch === "split" || args.launch === "tab") {
    launchBoard(args);
    return;
  }
  const busDir = resolveBusDir(args);
  const runId = args.run || null;
  const meta = readDaemonMeta(busDir);
  if (!meta?.url || !meta?.token) {
    console.error(`[board] orch-daemon not running (missing ${path.join(busDir, "v2", "daemon.json")})`);
    process.exit(1);
  }

  let viewIdx = Math.max(0, VIEWS.findIndex((v) => v.id === (args.view || "team")));
  let cursor = 0;
  let live = false;
  let poolFilter = "all";
  let doneCollapsed = true;
  let showHelp = false;
  let snap = await fetchSnapshot(meta, runId);
  let approvalConfig = await fetchApprovalConfig(meta);

  const visibleLen = () => {
    const id = VIEWS[viewIdx].id;
    if (id === "team") return (snap.members || []).length;
    if (id === "pool") return groupPoolJobs(snap.jobs || [], { filter: poolFilter, doneCollapsed }).visibleJobs.length;
    if (id === "approvals") return (snap.pending_approvals || []).length;
    return (snap.merge_queue || []).length;
  };
  const clampCursor = () => {
    cursor = Math.max(0, Math.min(cursor, visibleLen() - 1));
  };

  if (args.once) {
    console.log(renderSnapshot(snap, { view: VIEWS[viewIdx].id, width: process.stdout.columns || 76, live: true, approvalConfig }));
    return;
  }

  const cleanup = () => {
    process.stdout.write(C.showCursor);
  };
  process.on("exit", cleanup);
  process.stdout.write(C.hideCursor + "\x1b[2J");

  const draw = () => {
    clampCursor();
    const view = VIEWS[viewIdx].id;
    const cols = Math.max(48, (process.stdout.columns || 76) - 1);
    const frame = renderSnapshot(snap, { view, cursor, width: cols, live, poolFilter, doneCollapsed, approvalConfig: approvalConfig || "unknown", showHelp })
      .split("\n")
      .map((l) => l + C.clearEol)
      .join("\n");
    process.stdout.write(C.home + frame + C.clearBelow);
  };

  draw();
  process.stdout.on("resize", draw);

  // SSE subscription with auto-reconnect
  let sseReq = null;
  let refreshTimer = null;
  const scheduleRefresh = () => {
    if (refreshTimer) return;
    refreshTimer = setTimeout(() => {
      refreshTimer = null;
      Promise.all([fetchSnapshot(meta, runId), fetchApprovalConfig(meta)])
        .then(([next, cfg]) => {
          snap = next;
          approvalConfig = cfg;
          draw();
        })
        .catch(() => {});
    }, 80);
  };

  const connectSse = () => {
    const sseUrl = new URL(`${meta.url}/events?since=${snap.seq || 0}&token=${encodeURIComponent(meta.token)}`);
    sseReq = http.get(sseUrl, (res) => {
      live = true;
      draw();
      res.setEncoding("utf8");
      res.on("data", scheduleRefresh);
      res.on("end", () => {
        live = false;
        draw();
        setTimeout(connectSse, 1500);
      });
    });
    sseReq.on("error", () => {
      live = false;
      draw();
      setTimeout(connectSse, 2000);
    });
  };
  connectSse();

  const cli = resolvePebrelCli();
  if (process.stdin.isTTY) {
    process.stdin.setRawMode(true);
    process.stdin.resume();
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", async (key) => {
      if (key === "\u0003") {
        if (sseReq) sseReq.destroy();
        cleanup();
        process.exit(0);
      }
      if (key === "\x1b[C") {
        viewIdx = (viewIdx + 1) % VIEWS.length;
        cursor = 0;
      } else if (key === "\x1b[D") {
        viewIdx = (viewIdx - 1 + VIEWS.length) % VIEWS.length;
        cursor = 0;
      } else if (key === "\x1b[A") {
        cursor = Math.max(0, cursor - 1);
      } else if (key === "\x1b[B") {
        cursor = Math.min(Math.max(0, visibleLen() - 1), cursor + 1);
      } else if (["1", "2", "3", "4"].includes(key)) {
        viewIdx = Number(key) - 1;
        cursor = 0;
      } else if (VIEWS[viewIdx].id === "pool" && key === "f") {
        poolFilter = POOL_FILTERS[(POOL_FILTERS.indexOf(poolFilter) + 1) % POOL_FILTERS.length];
        cursor = 0;
      } else if (VIEWS[viewIdx].id === "pool" && key === "z") {
        doneCollapsed = !doneCollapsed;
        cursor = 0;
      } else if (key === "r") {
        snap = await fetchSnapshot(meta, runId);
        approvalConfig = await fetchApprovalConfig(meta);
      } else if (key === "?") {
        showHelp = !showHelp;
      } else if (VIEWS[viewIdx].id === "team" && key === "\r") {
        const m = (snap.members || [])[cursor];
        if (m?.pane_id != null) {
          const fArgs = ["ctl", "focus", "--pane", String(m.pane_id)];
          if (m.window_id != null) fArgs.push("--window", String(m.window_id));
          spawnSync(cli, fArgs, { encoding: "utf8", windowsHide: true, timeout: 5000 });
        }
      } else if (VIEWS[viewIdx].id === "approvals" && (key === "\r" || key === "a" || key === "x" || key === "d")) {
        const item = (snap.pending_approvals || [])[cursor];
        if (item) {
          const st = key === "\r" || key === "a" ? "allowed" : key === "x" ? "denied" : "dismissed";
          await postJson(meta, `/approvals/${encodeURIComponent(item.id)}/decide`, {
            status: st,
            decided_by: "human-board",
            ...(key === "a" ? { allow_similar: true } : {}),
          });
          snap = await fetchSnapshot(meta, runId);
          cursor = Math.max(0, Math.min(cursor, (snap.pending_approvals || []).length - 1));
        }
      }
      draw();
    });
  }
}

if (isMain(import.meta.url)) {
  main().catch((err) => {
    process.stdout.write(C.showCursor);
    console.error(`[board] fatal: ${err?.message || err}`);
    process.exit(1);
  });
}
