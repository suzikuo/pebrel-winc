#!/usr/bin/env node
// Pebrel Multi-Agent Task & Collaboration Board (zero-dependency Node ESM TUI)
// Groups multi-agent work by Task (.agent-bus/<task-id>/manifest.json, status.json,
// round*/brief/report files, and `agents/<task-id>/<worker>` tabs) with division
// of labor, coordinator/worker live status, terminal output preview, and focus jump.

import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import { executeHumanApprovalAction, readPendingApprovals } from "./approvals-store.mjs";
import { dispatchInboxToTarget, listIntakeTargets } from "./inbox-intake.mjs";

const ESC = "\x1b";
const ANSI = {
  reset: `${ESC}[0m`,
  bold: `${ESC}[1m`,
  dim: `${ESC}[2m`,
  red: `${ESC}[31m`,
  green: `${ESC}[32m`,
  yellow: `${ESC}[33m`,
  blue: `${ESC}[34m`,
  magenta: `${ESC}[35m`,
  cyan: `${ESC}[36m`,
  white: `${ESC}[37m`,
  gray: `${ESC}[90m`,
  brightRed: `${ESC}[91m`,
  brightGreen: `${ESC}[92m`,
  brightYellow: `${ESC}[93m`,
  brightCyan: `${ESC}[96m`,
  black: `${ESC}[30m`,
  bgCyan: `${ESC}[46m`,
  bgRed: `${ESC}[41m`,
  bgYellow: `${ESC}[43m`,
  bgSelect: `${ESC}[48;5;237m`,
  altScreenOn: `${ESC}[?1049h`,
  altScreenOff: `${ESC}[?1049l`,
  cursorHide: `${ESC}[?25l`,
  cursorShow: `${ESC}[?25h`,
  clearHome: `${ESC}[2J${ESC}[H`,
};

const SPINNER_FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const GROUP_MODES = ["roles", "pool", "approvals", "tasks", "projects", "all"];
const GROUP_LABELS = {
  roles: "Team Roles (团队角色)",
  pool: "Task Pool (任务池)",
  approvals: "Pending Approvals (待审批)",
  tasks: "Combined (综合视图)",
  projects: "Projects (按项目)",
  all: "All Agents",
};
export const DETAIL_MODES = ["output", "brief", "report", "events", "audit"];
export const DETAIL_LABELS = {
  output: "1:Live/Plan",
  brief: "2:Brief",
  report: "3:Report",
  events: "4:Events",
  audit: "5:Audit",
};

const STATE_PRIORITY = {
  attention: 0,
  blocked: 0,
  failed: 1,
  waiting_input: 2,
  running: 3,
  active: 3,
  dispatched: 4,
  queued: 5,
  finished: 6,
  reported: 6,
  done: 6,
  verified: 7,
  idle: 8,
};

// ---------------------------------------------------------------------------
// Sanitization & CJK-aware display width helpers
// ---------------------------------------------------------------------------

const ANSI_ESCAPE_RE =
  // eslint-disable-next-line no-control-regex
  /\x1b(?:\][^\x07\x1b]*(?:\x07|\x1b\\)|\[[0-?]*[ -/]*[@-~]|[@-Z\\-_])/g;
// eslint-disable-next-line no-control-regex
const CONTROL_CHAR_RE = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g;

export function stripUnsafeAnsi(text) {
  if (typeof text !== "string") return "";
  return text.replace(ANSI_ESCAPE_RE, "").replace(CONTROL_CHAR_RE, "");
}

function isCombiningCodePoint(cp) {
  return (
    (cp >= 0x0300 && cp <= 0x036f) ||
    (cp >= 0x1ab0 && cp <= 0x1aff) ||
    (cp >= 0x1dc0 && cp <= 0x1dff) ||
    (cp >= 0x20d0 && cp <= 0x20ff) ||
    (cp >= 0xfe00 && cp <= 0xfe0f) ||
    (cp >= 0xfe20 && cp <= 0xfe2f) ||
    cp === 0x200d
  );
}

function isFullwidthCodePoint(cp) {
  if (cp < 0x1100) return false;
  return (
    cp <= 0x115f ||
    cp === 0x2329 ||
    cp === 0x232a ||
    (cp >= 0x2e80 && cp <= 0x3247 && cp !== 0x303f) ||
    (cp >= 0x3250 && cp <= 0x4dbf) ||
    (cp >= 0x4e00 && cp <= 0xa4c6) ||
    (cp >= 0xa960 && cp <= 0xa97c) ||
    (cp >= 0xac00 && cp <= 0xd7a3) ||
    (cp >= 0xf900 && cp <= 0xfaff) ||
    (cp >= 0xfe10 && cp <= 0xfe19) ||
    (cp >= 0xfe30 && cp <= 0xfe6b) ||
    (cp >= 0xff01 && cp <= 0xff60) ||
    (cp >= 0xffe0 && cp <= 0xffe6) ||
    (cp >= 0x1f300 && cp <= 0x1faff) ||
    (cp >= 0x20000 && cp <= 0x3fffd)
  );
}

export function charWidth(cp) {
  if (cp === 0 || isCombiningCodePoint(cp)) return 0;
  return isFullwidthCodePoint(cp) ? 2 : 1;
}

export function displayWidth(str) {
  let width = 0;
  for (const ch of str) {
    width += charWidth(ch.codePointAt(0));
  }
  return width;
}

export function truncateWidth(str, maxWidth) {
  const clean = stripUnsafeAnsi(String(str ?? "")).replace(/\r?\n/g, " ");
  if (maxWidth <= 0) return "";
  if (displayWidth(clean) <= maxWidth) return clean;
  if (maxWidth === 1) return "…";
  let width = 0;
  let out = "";
  for (const ch of clean) {
    const w = charWidth(ch.codePointAt(0));
    if (width + w > maxWidth - 1) break;
    out += ch;
    width += w;
  }
  return `${out}…`;
}

export function padWidth(str, targetWidth) {
  const truncated = truncateWidth(str, targetWidth);
  const pad = Math.max(0, targetWidth - displayWidth(truncated));
  return truncated + " ".repeat(pad);
}

export function wrapWidth(str, maxWidth) {
  const clean = stripUnsafeAnsi(String(str ?? ""));
  if (maxWidth <= 1) return [truncateWidth(clean, maxWidth)];
  const result = [];
  for (const rawLine of clean.split(/\r?\n/)) {
    const line = rawLine.replace(/\t/g, "  ");
    if (displayWidth(line) <= maxWidth) {
      result.push(line);
      continue;
    }
    let current = "";
    let width = 0;
    for (const ch of line) {
      const w = charWidth(ch.codePointAt(0));
      if (width + w > maxWidth) {
        result.push(current);
        current = ch;
        width = w;
      } else {
        current += ch;
        width += w;
      }
    }
    if (current.length > 0) result.push(current);
  }
  return result;
}

export function formatDuration(ms) {
  if (!Number.isFinite(ms) || ms < 0) return "0s";
  const totalSecs = Math.floor(ms / 1000);
  if (totalSecs < 60) return `${totalSecs}s`;
  const mins = Math.floor(totalSecs / 60);
  const secs = totalSecs % 60;
  if (mins < 60) return `${mins}m${String(secs).padStart(2, "0")}s`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return `${hours}h${String(remMins).padStart(2, "0")}m`;
}

function formatClock(date = new Date()) {
  return [date.getHours(), date.getMinutes(), date.getSeconds()]
    .map((n) => String(n).padStart(2, "0"))
    .join(":");
}

// ---------------------------------------------------------------------------
// Audit log parsing & detail-mode key handling (preauth.mjs audit.log)
// ---------------------------------------------------------------------------

function unescapeAuditField(value) {
  // preauth.mjs escapes `\`, `"`, and newlines; collapse the escaped newlines to spaces.
  return String(value ?? "").replace(/\\(["\\nrt])/g, (_m, ch) =>
    ch === "n" || ch === "r" || ch === "t" ? " " : ch,
  );
}

export function parseAuditLogLine(line) {
  const text = stripUnsafeAnsi(String(line ?? "")).trim();
  if (!text) return { parsed: false, raw: "" };
  const isoMatch = /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})/.exec(text);
  const paneMatch = /\|\s*pane=([^|]*?)\s*\|/.exec(text);
  if (!isoMatch || !paneMatch) return { parsed: false, raw: text };
  const genMatch = /\|\s*gen=([^|]*?)\s*\|/.exec(text);
  const policyMatch = /\|\s*policy=([^|]*?)\s*\|/.exec(text);
  const promptMatch = /\|\s*prompt="((?:[^"\\]|\\.)*)"/.exec(text);
  const ruleMatch = /\|\s*rule="((?:[^"\\]|\\.)*)"/.exec(text);
  return {
    parsed: true,
    raw: text,
    timestamp: isoMatch[1],
    timeText: isoMatch[1].slice(11, 19),
    pane: paneMatch[1].trim(),
    gen: genMatch ? genMatch[1].trim() : "",
    policy: policyMatch ? policyMatch[1].trim() : "",
    prompt: promptMatch ? unescapeAuditField(promptMatch[1]).trim() : "",
    rule: ruleMatch ? unescapeAuditField(ruleMatch[1]).trim() : "",
  };
}

export function formatAuditEntryLine(entry) {
  if (!entry || typeof entry !== "object") return "";
  if (!entry.parsed) return entry.raw || "";
  const parts = [];
  if (entry.timeText) parts.push(entry.timeText);
  if (entry.pane) parts.push(`p:${entry.pane}`);
  if (entry.policy) parts.push(`[${entry.policy}]`);
  if (entry.prompt) parts.push(entry.prompt);
  else if (entry.rule) parts.push(entry.rule);
  return parts.join(" ").trim();
}

export function collectAuditEntries(auditLines) {
  const lines = Array.isArray(auditLines) ? auditLines : [];
  return lines.map((line) => parseAuditLogLine(line));
}

export function applyDetailKey(key, currentMode) {
  const name = key && typeof key === "object" ? key.name : undefined;
  const str =
    typeof key === "string"
      ? key
      : key && typeof key === "object" && typeof key.str === "string"
        ? key.str
        : "";
  if (name === "tab" || str === "v" || str === "V") {
    const idx = DETAIL_MODES.indexOf(currentMode);
    const base = idx >= 0 ? idx : 0;
    return DETAIL_MODES[(base + 1) % DETAIL_MODES.length];
  }
  if (str === "a" || str === "A") return "audit";
  if (str.length === 1 && str >= "1" && str <= "5") {
    return DETAIL_MODES[Number(str) - 1] || currentMode;
  }
  return null;
}

function normalizePath(p) {
  if (!p) return "";
  const resolved = path.resolve(String(p)).replace(/[\\/]+$/, "");
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

function projectNameFromPath(p) {
  if (!p) return "(unknown)";
  const cleaned = String(p).replace(/[\\/]+$/, "");
  return path.basename(cleaned) || cleaned;
}

function style(code, text, color) {
  return color ? `${code}${text}${ANSI.reset}` : text;
}

// ---------------------------------------------------------------------------
// Terminal output cleaning
// ---------------------------------------------------------------------------

const DECORATIVE_ONLY_RE = /^[\s─━═\-_=~·•│┃┌┐└┘├┤┬┴┼╭╮╰╯]+$/;
const CHROME_FOOTER_RE =
  /(?:credits\s*\||Ctx\s+[▓░█▒]|Shift\+Tab|查看快捷键|输入消息或|MCP\s*服务器|ctrl\+c\s+to\s+exit|Press\s+\?\s+for\s+shortcuts|↑\/↓\s+Navigate|^\s*>\s*$)/i;
const ACTIVE_STATUS_RE =
  /(?:[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]|正在生成|Thinking|Working|Running|Waiting|Approve|Allow|Confirm|Error|Failed|PASS|FAIL)/i;

export function cleanTerminalLines(rawText) {
  if (typeof rawText !== "string" || rawText.length === 0) return [];
  const cleaned = stripUnsafeAnsi(rawText).replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  const rawLines = cleaned.split("\n").map((line) => line.replace(/\t/g, "  ").trimEnd());
  while (rawLines.length > 0 && rawLines[rawLines.length - 1].trim() === "") rawLines.pop();
  while (rawLines.length > 0 && rawLines[0].trim() === "") rawLines.shift();
  const collapsed = [];
  let prevBlank = false;
  let prevDecorative = false;
  for (const line of rawLines) {
    const trimmed = line.trim();
    const isBlank = trimmed === "";
    const isDecorative = !isBlank && DECORATIVE_ONLY_RE.test(trimmed);
    if (isBlank && prevBlank) continue;
    if (isDecorative && prevDecorative) continue;
    collapsed.push(isDecorative ? "─".repeat(Math.min(48, trimmed.length)) : line);
    prevBlank = isBlank;
    prevDecorative = isDecorative;
  }
  return collapsed;
}

const NOISE_ACTIVITY_RE =
  /^(?:[>❯]?\s*\d+\.\s*(?:Yes|No|Allow|Deny|Cancel)\b|↑\/↓\s*Navigate|shift\+tab|└\s*提示|●\s*Skill command|Gemini\s+\d|Ctx\s+[▓░█▒])/i;

const LIVE_CHROME_RE =
  /(?:按\s*Shift\+Tab|Shift\+Tab\s*(?:to\s*)?switch|\d+\s*个\s*MCP\s*服务器|^[>❯]\s*(?:输入消息|Type a message|Ask anything)|@path\/to\/file|spent\s+[\d.]+\s+credits|bal\s+\d+\s+credits|act-\d{8}-\d+|^\.?\d+\s*\|\s*spent\b|Gemini\s+\d.*Ctx|Ctx\s+[▓░█▒]|Cache\s+\d+%|^\s*↑\/↓\s*Navigate|^\s*\.\.\.\s*\+\d+\s*lines\s*\(Ctrl\+O)/i;

export function filterLiveOutputLines(lines) {
  if (!Array.isArray(lines) || lines.length === 0) return [];
  const out = [];
  let prevBlank = false;
  for (const line of lines) {
    const trimmed = String(line || "").trim();
    if (!trimmed) {
      if (!prevBlank && out.length > 0) {
        out.push("");
        prevBlank = true;
      }
      continue;
    }
    if (DECORATIVE_ONLY_RE.test(trimmed)) continue;
    if (CHROME_FOOTER_RE.test(trimmed) || LIVE_CHROME_RE.test(trimmed)) continue;
    // Also skip wrapped tail of Qoder credit statusbar (e.g. "-307 10000, act-20261201-170 998")
    if (/^-\d{2,4}\s+\d+,\s*act-\d+/i.test(trimmed)) continue;
    // Skip username@host | ../worktree | model statusbar line
    if (/^[^\s@]+@[^\s|]+\s*\|\s*\.\.?[\\/]/i.test(trimmed)) continue;
    out.push(line);
    prevBlank = false;
  }
  while (out.length > 0 && out[out.length - 1].trim() === "") out.pop();
  return out;
}

export function extractLatestActivityLine(lines) {
  let fallback = "";
  for (let i = lines.length - 1; i >= 0; i -= 1) {
    const trimmed = lines[i].trim();
    if (!trimmed || DECORATIVE_ONLY_RE.test(trimmed)) continue;
    if (CHROME_FOOTER_RE.test(trimmed) || NOISE_ACTIVITY_RE.test(trimmed)) {
      continue;
    }
    if (ACTIVE_STATUS_RE.test(trimmed)) return trimmed;
    if (!fallback) fallback = trimmed;
    if (lines.length - 1 - i <= 20) return trimmed;
  }
  return fallback;
}

// ---------------------------------------------------------------------------
// Snapshot normalization
// ---------------------------------------------------------------------------

export function shortTaskSlug(taskId) {
  if (!taskId) return "";
  return String(taskId)
    .trim()
    .replace(/^\d{8}(?:-\d+)?-/, "");
}

export function isBoardPane(pane, tabLabel = "") {
  const label = String(tabLabel || "").trim();
  const title = String(pane?.title || "").trim();
  if (/^(?:agent|[^/\s]+)\/(?:board|approver|审批员)\b/i.test(label)) return true;
  if (/^agent-(?:board|approver)(?::|$)/i.test(title)) return true;
  return false;
}

export function parseAgentsTabConvention(tabLabel) {
  const raw = String(tabLabel || "").trim();
  if (!raw) return { taskId: null, workerName: null, isLead: false, style: null };

  // Matches: agents/<task-id>/<worker-name>
  const multi = /^agents\/([^/]+)\/(.+)$/i.exec(raw);
  if (multi) {
    return { taskId: multi[1].trim(), workerName: multi[2].trim(), isLead: false, style: "legacy-multi" };
  }
  // Matches: agent/<worker-name>
  const single = /^agent\/(.+)$/i.exec(raw);
  if (single) {
    return { taskId: null, workerName: single[1].trim(), isLead: false, style: "legacy-single" };
  }
  // Matches new concise convention: [★ ]<slug>/<role> (2 segments, not a filesystem path)
  const isLead = raw.startsWith("★");
  const stripped = raw.replace(/^★\s*/, "");
  const shortMatch = /^([A-Za-z0-9][A-Za-z0-9._-]{0,31})\/([^/]+)$/.exec(stripped);
  if (shortMatch) {
    const slug = shortMatch[1].trim();
    const role = shortMatch[2].trim();
    if (role.toLowerCase() !== "board") {
      return { taskId: slug, workerName: role, isLead, style: "short" };
    }
  }
  return { taskId: null, workerName: null, isLead: false, style: null };
}

export function extractPanesFromSnapshot(snapshot, options = {}) {
  const { windowFilter = null, selfPaneId = null, includeAll = false } = options;
  if (!snapshot || !Array.isArray(snapshot.windows)) return [];

  const entries = [];
  for (const win of snapshot.windows) {
    if (windowFilter != null && win.id !== windowFilter) continue;
    const tabs = Array.isArray(win.tabs) ? win.tabs : [];
    for (const tab of tabs) {
      const panes = Array.isArray(tab.panes) ? tab.panes : [];
      for (const pane of panes) {
        const isSelf = selfPaneId != null && String(pane.id) === String(selfPaneId);
        const tabLabel = typeof tab.label === "string" ? tab.label.trim() : "";
        const isBoard = isBoardPane(pane, tabLabel);
        const tabConv = parseAgentsTabConvention(tabLabel);
        const isAgentTab =
          pane.agent != null ||
          tabConv.style === "legacy-multi" ||
          tabConv.style === "legacy-single";

        if (!includeAll) {
          if (isSelf || isBoard) continue;
          if (!isAgentTab) continue;
        }

        const agent = pane.agent
          ? {
              kind: pane.agent.kind ?? "agent",
              displayName: pane.agent.display_name ?? pane.agent.kind ?? "Agent",
              sessionId: pane.agent.session_id ?? null,
              stateSource: pane.agent.state_source ?? null,
              stateRule: pane.agent.state_rule ?? null,
              attentionKind: pane.agent.attention_kind ?? null,
              hookSeen: Boolean(pane.agent.hook_seen),
              agentId: pane.agent.agent_id ?? null,
              generation: pane.agent.generation ?? null,
              name: pane.agent.name ?? null,
              worktree: pane.agent.worktree ?? null,
            }
          : null;

        const paneTitle = typeof pane.title === "string" ? pane.title.trim() : "";
        const meaningfulLabel = tabLabel && tabLabel.toLowerCase() !== "shell" ? tabLabel : "";
        const meaningfulTitle = paneTitle && paneTitle.toLowerCase() !== "shell" ? paneTitle : "";
        const displayTitle =
          agent?.name ||
          meaningfulLabel ||
          meaningfulTitle ||
          agent?.displayName ||
          `pane-${pane.id}`;

        entries.push({
          key: `${win.id}:${pane.id}`,
          windowId: win.id,
          windowFocused: Boolean(win.focused),
          tabIndex: tab.index,
          tabLabel,
          tabTaskId: tabConv.taskId,
          tabWorkerName: tabConv.workerName,
          tabConvStyle: tabConv.style,
          tabIsLead: tabConv.isLead,
          tabActive: Boolean(tab.active),
          tabBell: Boolean(tab.bell),
          paneId: pane.id,
          paneActive: Boolean(pane.active),
          title: paneTitle,
          displayTitle,
          cwd: pane.cwd ?? "",
          projectRoot: agent?.worktree?.repo_root || pane.cwd || "",
          branch: agent?.worktree?.branch || pane.branch || "",
          runningProgram: pane.running_program ?? null,
          taskState: pane.task_state ?? "idle",
          stateChangeSeq: pane.state_change_seq ?? 0,
          agent,
          isSelf,
          isAgentTab,
          isManaged: Boolean(agent?.agentId),
        });
      }
    }
  }

  entries.sort((a, b) => {
    const pa = STATE_PRIORITY[a.taskState] ?? 9;
    const pb = STATE_PRIORITY[b.taskState] ?? 9;
    if (pa !== pb) return pa - pb;
    if (a.windowId !== b.windowId) return a.windowId - b.windowId;
    if (a.tabIndex !== b.tabIndex) return a.tabIndex - b.tabIndex;
    return a.paneId - b.paneId;
  });

  return entries;
}

// ---------------------------------------------------------------------------
// .agent-bus Task Scanner (manifest.json + status.json + rounds + sub-workers)
// ---------------------------------------------------------------------------

function readSmallTextFile(filePath, maxBytes = 64 * 1024) {
  try {
    const stat = fs.statSync(filePath);
    if (!stat.isFile()) return null;
    const fd = fs.openSync(filePath, "r");
    try {
      const length = Math.min(stat.size, maxBytes);
      const buf = Buffer.alloc(length);
      fs.readSync(fd, buf, 0, length, 0);
      return {
        path: filePath,
        text: buf.toString("utf8"),
        mtimeMs: stat.mtimeMs,
        truncated: stat.size > maxBytes,
      };
    } finally {
      fs.closeSync(fd);
    }
  } catch {
    return null;
  }
}

function readJsonSafe(filePath) {
  const file = readSmallTextFile(filePath, 64 * 1024);
  if (!file) return { data: null, mtimeMs: 0 };
  try {
    const parsed = JSON.parse(file.text);
    if (parsed && typeof parsed === "object") {
      return { data: parsed, mtimeMs: file.mtimeMs };
    }
  } catch {
    // Tolerate concurrent partial writes
  }
  return { data: null, mtimeMs: file.mtimeMs };
}

function extractMarkdownHeadline(text) {
  if (!text) return "";
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    return trimmed.replace(/^#+\s*/, "");
  }
  return "";
}

function resolveMaybeRelative(baseDir, fileRef) {
  if (!fileRef) return null;
  return path.isAbsolute(fileRef) ? fileRef : path.join(baseDir, fileRef);
}

function inferRoundItems(taskDir, fileNames) {
  // Detect round1-brief.md / round1-<agent>.md / round1.done pattern
  const roundMap = new Map();
  for (const name of fileNames) {
    const briefMatch = /^(round\d+)-brief\.md$/i.exec(name);
    if (briefMatch) {
      const id = briefMatch[1].toLowerCase();
      if (!roundMap.has(id)) roundMap.set(id, { id, briefFile: null, reportFile: null, doneFile: null, workerTag: null });
      roundMap.get(id).briefFile = path.join(taskDir, name);
      continue;
    }
    const doneMatch = /^(round\d+)\.done$/i.exec(name);
    if (doneMatch) {
      const id = doneMatch[1].toLowerCase();
      if (!roundMap.has(id)) roundMap.set(id, { id, briefFile: null, reportFile: null, doneFile: null, workerTag: null });
      roundMap.get(id).doneFile = path.join(taskDir, name);
      continue;
    }
    const reportMatch = /^(round\d+)-([a-z0-9_-]+)\.md$/i.exec(name);
    if (reportMatch && reportMatch[2].toLowerCase() !== "brief") {
      const id = reportMatch[1].toLowerCase();
      if (!roundMap.has(id)) roundMap.set(id, { id, briefFile: null, reportFile: null, doneFile: null, workerTag: null });
      roundMap.get(id).reportFile = path.join(taskDir, name);
      roundMap.get(id).workerTag = reportMatch[2];
    }
  }

  return Array.from(roundMap.values())
    .sort((a, b) => Number(a.id.replace(/\D/g, "")) - Number(b.id.replace(/\D/g, "")))
    .map((r) => {
      const brief = r.briefFile ? readSmallTextFile(r.briefFile) : null;
      const report = r.reportFile ? readSmallTextFile(r.reportFile) : null;
      const done = r.doneFile ? readSmallTextFile(r.doneFile) : null;
      const state = done ? "done" : report ? "reported" : brief ? "running" : "queued";
      const num = r.id.replace(/\D/g, "");
      return {
        id: r.id,
        itemKind: "round",
        name: r.workerTag ? `R${num} (${r.workerTag})` : `R${num}`,
        role: `Round ${num}`,
        task: extractMarkdownHeadline(brief?.text) || `${r.id} review`,
        kind: r.workerTag || null,
        windowId: null,
        paneId: null,
        branch: null,
        worktree: null,
        dependsOn: [],
        state,
        phase: done ? "completed" : report ? "report-written" : "in-progress",
        hasBrief: Boolean(brief),
        hasReport: Boolean(report),
        briefText: brief?.text ?? "",
        reportText: report?.text ?? "",
        updatedMs: Math.max(brief?.mtimeMs ?? 0, report?.mtimeMs ?? 0, done?.mtimeMs ?? 0),
      };
    });
}

function readDoneSentinel(filePath) {
  const file = readSmallTextFile(filePath, 1024);
  if (!file) return null;
  const firstLine = (file.text.split(/\r?\n/)[0] || "").trim();
  if (!firstLine) return null;
  if (/:FAILED\b/i.test(firstLine)) return { state: "failed", mtimeMs: file.mtimeMs };
  if (/:DONE\b/i.test(firstLine) || firstLine.length > 0) return { state: "done", mtimeMs: file.mtimeMs };
  return null;
}

export function scanSingleTaskDir(busDir, taskId) {
  const taskDir = path.join(busDir, taskId);
  let entries;
  try {
    entries = fs.readdirSync(taskDir, { withFileTypes: true });
  } catch {
    return null;
  }

  const fileNames = entries.filter((e) => e.isFile()).map((e) => e.name);
  const subDirs = entries.filter((e) => e.isDirectory()).map((e) => e.name);

  const manifestRes = readJsonSafe(path.join(taskDir, "manifest.json"));
  const statusRes = readJsonSafe(path.join(taskDir, "status.json"));
  const rootBrief = readSmallTextFile(path.join(taskDir, "brief.md"));
  const rootReport = readSmallTextFile(path.join(taskDir, "report.md"));
  const rootDone = readDoneSentinel(path.join(taskDir, "done"));
  const auditFile = readSmallTextFile(path.join(taskDir, "audit.log"), 64 * 1024);
  const auditLines = auditFile
    ? auditFile.text
        .split(/\r?\n/)
        .filter((line) => line.trim() !== "")
    : [];

  const manifest = manifestRes.data;
  const legacyStatus = statusRes.data;
  const inferredRounds = inferRoundItems(taskDir, fileNames);

  // Build worker items from manifest.workers[], OR subdirectories with brief/report/status, OR legacyStatus, OR inferred rounds
  const workers = [];
  let updatedMs = Math.max(
    manifestRes.mtimeMs,
    statusRes.mtimeMs,
    rootBrief?.mtimeMs ?? 0,
    rootReport?.mtimeMs ?? 0,
  );

  if (manifest && Array.isArray(manifest.workers) && manifest.workers.length > 0) {
    for (let i = 0; i < manifest.workers.length; i += 1) {
      const w = manifest.workers[i];
      if (!w || typeof w !== "object") continue;
      const wId = w.id || w.name || `worker-${i + 1}`;
      const briefPath =
        resolveMaybeRelative(taskDir, w.brief) ||
        path.join(taskDir, wId, "brief.md");
      const reportPath =
        resolveMaybeRelative(taskDir, w.report) ||
        path.join(taskDir, wId, "report.md");
      const wStatus = readJsonSafe(path.join(taskDir, wId, "status.json")).data;
      const wDone = readDoneSentinel(path.join(taskDir, wId, "done")) || (manifest.workers.length === 1 ? rootDone : null);
      const briefFile = readSmallTextFile(briefPath) || (manifest.workers.length === 1 ? rootBrief : null);
      const reportFile = readSmallTextFile(reportPath) || (manifest.workers.length === 1 ? rootReport : null);

      const wUpdated = Math.max(
        w.updated_at ? Date.parse(w.updated_at) || 0 : 0,
        wStatus?.updated_at ? Date.parse(wStatus.updated_at) || 0 : 0,
        wDone?.mtimeMs ?? 0,
        briefFile?.mtimeMs ?? 0,
        reportFile?.mtimeMs ?? 0,
      );
      updatedMs = Math.max(updatedMs, wUpdated);

      const wState =
        wDone?.state ||
        wStatus?.state ||
        w.state ||
        (reportFile ? "reported" : briefFile ? "dispatched" : "queued");

      workers.push({
        id: wId,
        itemKind: "worker",
        name: w.name || wId,
        role: w.role || "Worker",
        roleTag: w.role_tag || null,
        currentJob: w.current_job || null,
        task: w.task || extractMarkdownHeadline(briefFile?.text) || "",
        kind: w.kind || w.cli || wStatus?.kind || null,
        model: w.model || wStatus?.model || null,
        effort: w.effort || w.reasoning_effort || w.thinking || wStatus?.effort || null,
        windowId: typeof w.window_id === "number" ? w.window_id : typeof wStatus?.window_id === "number" ? wStatus.window_id : null,
        paneId: typeof w.pane_id === "number" ? w.pane_id : typeof wStatus?.pane_id === "number" ? wStatus.pane_id : null,
        branch: w.branch || wStatus?.branch || null,
        worktree: w.worktree || wStatus?.worktree || null,
        dependsOn: Array.isArray(w.depends_on) ? w.depends_on : [],
        state: wState,
        phase: wStatus?.phase || w.phase || null,
        hasBrief: Boolean(briefFile),
        hasReport: Boolean(reportFile),
        briefText: briefFile?.text ?? "",
        reportText: reportFile?.text ?? "",
        updatedMs: wUpdated,
      });
    }
  } else if (subDirs.length > 0) {
    for (const sub of subDirs) {
      const subDir = path.join(taskDir, sub);
      const subStatus = readJsonSafe(path.join(subDir, "status.json"));
      const subBrief = readSmallTextFile(path.join(subDir, "brief.md"));
      const subReport = readSmallTextFile(path.join(subDir, "report.md"));
      const subDone = readDoneSentinel(path.join(subDir, "done"));
      if (!subStatus.data && !subBrief && !subReport && !subDone) continue;
      const wUpdated = Math.max(subStatus.mtimeMs, subDone?.mtimeMs ?? 0, subBrief?.mtimeMs ?? 0, subReport?.mtimeMs ?? 0);
      updatedMs = Math.max(updatedMs, wUpdated);
      workers.push({
        id: sub,
        itemKind: "worker",
        name: subStatus.data?.worker || sub,
        role: subStatus.data?.role || sub,
        task: subStatus.data?.title || extractMarkdownHeadline(subBrief?.text) || "",
        kind: subStatus.data?.kind || subStatus.data?.cli || null,
        model: subStatus.data?.model || null,
        windowId: typeof subStatus.data?.window_id === "number" ? subStatus.data.window_id : null,
        paneId: typeof subStatus.data?.pane_id === "number" ? subStatus.data.pane_id : null,
        branch: subStatus.data?.branch || null,
        worktree: subStatus.data?.worktree || null,
        dependsOn: Array.isArray(subStatus.data?.depends_on) ? subStatus.data.depends_on : [],
        state: subDone?.state || subStatus.data?.state || (subReport ? "reported" : subBrief ? "dispatched" : "queued"),
        phase: subStatus.data?.phase || null,
        hasBrief: Boolean(subBrief),
        hasReport: Boolean(subReport),
        briefText: subBrief?.text ?? "",
        reportText: subReport?.text ?? "",
        updatedMs: wUpdated,
      });
    }
  } else if (legacyStatus || rootBrief || rootReport) {
    workers.push({
      id: legacyStatus?.worker || "worker",
      itemKind: "worker",
      name: legacyStatus?.worker || "worker",
      role: legacyStatus?.role || "Worker",
      task: legacyStatus?.title || extractMarkdownHeadline(rootBrief?.text) || taskId,
      kind: legacyStatus?.kind || legacyStatus?.cli || null,
      model: legacyStatus?.model || null,
      windowId: typeof legacyStatus?.window_id === "number" ? legacyStatus.window_id : null,
      paneId: typeof legacyStatus?.pane_id === "number" ? legacyStatus.pane_id : null,
      branch: legacyStatus?.branch || null,
      worktree: legacyStatus?.worktree || null,
      dependsOn: [],
      state: rootDone?.state || legacyStatus?.state || (rootReport ? "reported" : rootBrief ? "dispatched" : "unknown"),
      phase: legacyStatus?.phase || null,
      hasBrief: Boolean(rootBrief),
      hasReport: Boolean(rootReport),
      briefText: rootBrief?.text ?? "",
      reportText: rootReport?.text ?? "",
      updatedMs,
    });
  }

  // Append inferred rounds if any (great for iterative multi-round reviews like round1/round2/round3!)
  const rounds = [];
  if (manifest && Array.isArray(manifest.rounds) && manifest.rounds.length > 0) {
    for (const r of manifest.rounds) {
      if (!r || typeof r !== "object") continue;
      rounds.push({
        id: r.id || r.label || "round",
        itemKind: "round",
        name: r.label || r.id || "Round",
        role: r.role || "Round",
        task: r.summary || r.task || "",
        kind: r.kind || null,
        windowId: typeof r.window_id === "number" ? r.window_id : null,
        paneId: typeof r.pane_id === "number" ? r.pane_id : null,
        branch: null,
        worktree: null,
        dependsOn: [],
        state: r.status || r.state || "queued",
        phase: r.phase || null,
        hasBrief: Boolean(r.brief),
        hasReport: Boolean(r.report),
        briefText: r.brief ? readSmallTextFile(resolveMaybeRelative(taskDir, r.brief))?.text ?? "" : "",
        reportText: r.report ? readSmallTextFile(resolveMaybeRelative(taskDir, r.report))?.text ?? "" : "",
        updatedMs: updatedMs,
      });
    }
  } else if (inferredRounds.length > 0) {
    for (const r of inferredRounds) {
      updatedMs = Math.max(updatedMs, r.updatedMs);
      rounds.push(r);
    }
  }

  // Parse optional Task-Pool jobs[] from manifest.json ("任务池 + 自动补位")
  const jobs = [];
  if (manifest && Array.isArray(manifest.jobs) && manifest.jobs.length > 0) {
    const rawJobStates = new Map();
    for (let i = 0; i < manifest.jobs.length; i += 1) {
      const j = manifest.jobs[i];
      if (!j || typeof j !== "object") continue;
      const jId = String(j.id || `job-${i + 1}`);
      const donePath = resolveMaybeRelative(taskDir, j.done) || path.join(taskDir, "jobs", jId, "done");
      const jDone = readDoneSentinel(donePath);
      rawJobStates.set(jId, jDone?.state || j.state || "queued");
    }
    for (let i = 0; i < manifest.jobs.length; i += 1) {
      const j = manifest.jobs[i];
      if (!j || typeof j !== "object") continue;
      const jId = String(j.id || `job-${i + 1}`);
      const briefPath = resolveMaybeRelative(taskDir, j.brief) || path.join(taskDir, "jobs", jId, "brief.md");
      const reportPath = resolveMaybeRelative(taskDir, j.report) || path.join(taskDir, "jobs", jId, "report.md");
      const donePath = resolveMaybeRelative(taskDir, j.done) || path.join(taskDir, "jobs", jId, "done");
      const jDone = readDoneSentinel(donePath);
      const briefFile = readSmallTextFile(briefPath);
      const reportFile = readSmallTextFile(reportPath);
      const deps = Array.isArray(j.depends_on) ? j.depends_on : [];
      const baseState = jDone?.state || j.state || "queued";
      const waitingDep =
        baseState === "queued" &&
        deps.length > 0 &&
        deps.some((d) => !["done", "finished", "verified"].includes(String(rawJobStates.get(d) || "queued")));
      const jUpdated = Math.max(
        j.completed_at ? Date.parse(j.completed_at) || 0 : 0,
        j.assigned_at ? Date.parse(j.assigned_at) || 0 : 0,
        jDone?.mtimeMs ?? 0,
        briefFile?.mtimeMs ?? 0,
        reportFile?.mtimeMs ?? 0,
      );
      updatedMs = Math.max(updatedMs, jUpdated);
      jobs.push({
        id: jId,
        itemKind: "job",
        name: jId,
        role: j.role || "dev",
        priority: Number.isFinite(Number(j.priority)) ? Number(j.priority) : 100,
        task: j.title || extractMarkdownHeadline(briefFile?.text) || jId,
        assignedTo: j.assigned_to || null,
        assignedPane: typeof j.assigned_pane === "number" ? j.assigned_pane : null,
        windowId: null,
        paneId: typeof j.assigned_pane === "number" ? j.assigned_pane : null,
        dependsOn: deps,
        state: waitingDep ? "waiting_dep" : baseState,
        hasBrief: Boolean(briefFile),
        hasReport: Boolean(reportFile),
        briefText: briefFile?.text ?? "",
        reportText: reportFile?.text ?? "",
        updatedMs: jUpdated,
      });
    }
  }

  if (!manifest && !legacyStatus && !rootBrief && !rootReport && workers.length === 0 && rounds.length === 0 && jobs.length === 0) {
    return null;
  }

  const approver =
    manifest?.approver && typeof manifest.approver === "object"
      ? {
          id: "approver",
          itemKind: "approver",
          name: manifest.approver.name || "Approver",
          role: manifest.approver.role || "审批员",
          kind: manifest.approver.kind || manifest.approver.cli || null,
          model: manifest.approver.model || null,
          effort: manifest.approver.effort || null,
          task: manifest.approver.task || "自动审批与任务池调度",
          windowId: typeof manifest.approver.window_id === "number" ? manifest.approver.window_id : null,
          paneId: typeof manifest.approver.pane_id === "number" ? manifest.approver.pane_id : null,
        }
      : null;

  const coordinator =
    manifest?.coordinator && typeof manifest.coordinator === "object"
      ? {
          id: "coordinator",
          itemKind: "coordinator",
          name: manifest.coordinator.name || "Coordinator",
          role: manifest.coordinator.role || "主控/调度",
          task: manifest.coordinator.task || manifest.goal || "任务分解、协同与验收",
          kind: manifest.coordinator.kind || manifest.coordinator.cli || null,
          model: manifest.coordinator.model || null,
          effort: manifest.coordinator.effort || null,
          windowId: typeof manifest.coordinator.window_id === "number" ? manifest.coordinator.window_id : null,
          paneId: typeof manifest.coordinator.pane_id === "number" ? manifest.coordinator.pane_id : null,
          branch: manifest.coordinator.branch || null,
          worktree: null,
          dependsOn: [],
          state: manifest.coordinator.state || "running",
          phase: manifest.coordinator.phase || "coordinating",
          hasBrief: Boolean(rootBrief),
          hasReport: Boolean(rootReport),
          briefText: rootBrief?.text ?? "",
          reportText: rootReport?.text ?? "",
          updatedMs,
        }
      : null;

  const projectRoot = manifest?.project || path.dirname(busDir);
  const firstHeadline =
    manifest?.title ||
    legacyStatus?.title ||
    extractMarkdownHeadline(rootBrief?.text) ||
    (rounds.length > 0 ? rounds[rounds.length - 1].task : "") ||
    taskId;

  if (manifest?.updated_at) {
    updatedMs = Math.max(updatedMs, Date.parse(manifest.updated_at) || 0);
  }

  return {
    taskId: manifest?.task_id || legacyStatus?.task_id || taskId,
    dir: taskDir,
    busDir,
    projectRoot,
    projectName: projectNameFromPath(projectRoot),
    title: firstHeadline,
    goal: manifest?.goal || "",
    declaredState: manifest?.state || legacyStatus?.state || null,
    mode: manifest?.mode || (jobs.length > 0 ? "pool" : "direct"),
    coordinator,
    approver,
    workers,
    jobs,
    rounds,
    hasRootBrief: Boolean(rootBrief),
    hasRootReport: Boolean(rootReport),
    rootBriefText: rootBrief?.text ?? "",
    pendingApprovals: readPendingApprovals(taskDir),
    rootReportText: rootReport?.text ?? "",
    auditLines,
    hasAudit: auditLines.length > 0,
    updatedMs,
    source: manifest ? "manifest" : legacyStatus ? "status" : rounds.length > 0 ? "rounds" : "mailbox",
  };
}

export function scanTeamRosters(busDirs) {
  const seen = new Set();
  const teams = [];
  for (const rawDir of busDirs || []) {
    if (!rawDir) continue;
    const resolved = path.resolve(rawDir);
    const norm = normalizePath(resolved);
    if (seen.has(norm)) continue;
    seen.add(norm);
    const teamJson = readJsonSafe(path.join(resolved, "team.json")).data;
    if (!teamJson || !Array.isArray(teamJson.members)) continue;
    const projectRoot = teamJson.project || path.dirname(resolved);
    teams.push({
      busDir: resolved,
      projectRoot,
      projectName: projectNameFromPath(projectRoot),
      teamName: teamJson.team_name || projectNameFromPath(projectRoot),
      members: teamJson.members,
      updatedAt: teamJson.updated_at || null,
    });
  }
  return teams;
}

export function scanAgentBusDirs(busDirs) {
  const seenDirs = new Set();
  const tasks = [];
  for (const rawDir of busDirs) {
    if (!rawDir) continue;
    const resolved = path.resolve(rawDir);
    const norm = normalizePath(resolved);
    if (seenDirs.has(norm)) continue;
    seenDirs.add(norm);

    let dirEntries;
    try {
      dirEntries = fs.readdirSync(resolved, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const dirent of dirEntries) {
      if (!dirent.isDirectory()) continue;
      const task = scanSingleTaskDir(resolved, dirent.name);
      if (task) tasks.push(task);
    }
  }
  tasks.sort((a, b) => (b.updatedMs || 0) - (a.updatedMs || 0));
  return tasks;
}

// ---------------------------------------------------------------------------
// Correlate Tasks + Live Pebrel Panes into Grouped Collaboration Model
// ---------------------------------------------------------------------------

function matchPaneForMember(member, panes, usedKeys) {
  if (!member) return null;
  // 1. Exact pane_id (+ optional window_id)
  if (member.paneId != null) {
    const exact = panes.find(
      (p) =>
        p.paneId === member.paneId &&
        (member.windowId == null || p.windowId === member.windowId),
    );
    if (exact) return exact;
  }
  // 2. Name / worker label match
  const targetNames = new Set(
    [member.name, member.id]
      .filter(Boolean)
      .map((s) => String(s).toLowerCase()),
  );
  for (const p of panes) {
    const pNames = [p.agent?.name, p.tabWorkerName, p.tabLabel, p.displayTitle]
      .filter(Boolean)
      .map((s) => String(s).toLowerCase());
    if (pNames.some((n) => targetNames.has(n))) {
      return p;
    }
  }
  // 3. Worktree path match
  if (member.worktree) {
    const wt = normalizePath(member.worktree);
    const byWt = panes.find((p) => p.cwd && normalizePath(p.cwd) === wt);
    if (byWt) return byWt;
  }
  // 4. For inferred rounds (e.g. round2-agy.md), match kind inside same project
  if (member.itemKind === "round" && member.kind && !usedKeys) {
    return null;
  }
  return null;
}

function deriveTaskEffectiveState(task) {
  const states = [];
  if (task.coordinator) states.push(task.coordinator.effectiveState);
  for (const w of task.workers) states.push(w.effectiveState);
  if (Array.isArray(task.jobs) && task.jobs.length > 0) {
    for (const j of task.jobs) states.push(j.effectiveState);
  } else if (task.workers.length === 0) {
    for (const r of task.rounds) states.push(r.effectiveState);
  }
  if (states.some((s) => s === "attention" || s === "blocked")) return "attention";
  if (states.some((s) => s === "failed")) return "failed";
  if (states.some((s) => s === "waiting_input")) return "waiting_input";
  if (states.some((s) => s === "running" || s === "active")) return "running";
  const jobStates = Array.isArray(task.jobs) && task.jobs.length > 0 ? task.jobs.map((j) => j.effectiveState) : null;
  if (jobStates && jobStates.every((s) => ["done", "finished", "reported", "verified"].includes(s))) {
    return "done";
  }
  if (!jobStates && states.length > 0 && states.every((s) => ["done", "finished", "reported", "verified"].includes(s))) {
    return "done";
  }
  if (states.some((s) => s === "dispatched")) return "dispatched";
  return task.declaredState || "idle";
}

export function buildTaskGroups(busTasks, panes, options = {}) {
  const { taskFilter = null, projectFilter = null } = options;
  const projectFilterNorm = projectFilter ? normalizePath(projectFilter) : null;

  const taskMap = new Map();
  const claimedPaneKeys = new Set();

  // 1. Seed from discovered .agent-bus tasks
  for (const rawTask of busTasks) {
    if (taskFilter && rawTask.taskId.toLowerCase() !== taskFilter.toLowerCase()) continue;
    if (projectFilterNorm) {
      const tp = normalizePath(rawTask.projectRoot);
      if (tp !== projectFilterNorm && !tp.startsWith(projectFilterNorm + path.sep)) continue;
    }

    const bindMember = (member) => {
      const pane = matchPaneForMember(member, panes, claimedPaneKeys);
      if (pane) claimedPaneKeys.add(pane.key);
      const effectiveState = pane ? pane.taskState : member.state || "idle";
      return {
        ...member,
        pane: pane || null,
        paneKey: pane ? pane.key : null,
        effectiveState,
        effectiveKind: pane?.agent?.kind || member.kind || pane?.runningProgram || null,
        effectiveBranch: pane?.branch || member.branch || null,
        effectiveCwd: pane?.cwd || member.worktree || rawTask.projectRoot || "",
      };
    };

    const coordinator = rawTask.coordinator ? bindMember(rawTask.coordinator) : null;
    const workers = rawTask.workers.map(bindMember);
    const workerById = new Map(workers.map((w) => [String(w.id), w]));
    const jobs = (rawTask.jobs || []).map((j) => {
      const assignedWorker = j.assignedTo ? workerById.get(String(j.assignedTo)) : null;
      const pane =
        assignedWorker?.pane ||
        (j.assignedPane != null ? panes.find((p) => p.paneId === j.assignedPane) || null : null);
      return {
        ...j,
        pane: j.state === "running" ? pane : null,
        paneKey: j.state === "running" && pane ? pane.key : null,
        effectiveState: j.state || "queued",
        effectiveKind: assignedWorker?.effectiveKind || pane?.agent?.kind || null,
        model: assignedWorker?.model || null,
        effectiveBranch: assignedWorker?.effectiveBranch || null,
        effectiveCwd: assignedWorker?.effectiveCwd || rawTask.projectRoot || "",
      };
    });
    const rounds = rawTask.rounds.map((r) => ({
      ...r,
      pane: null,
      paneKey: null,
      effectiveState: r.state || "queued",
      effectiveKind: r.kind || null,
      effectiveBranch: null,
      effectiveCwd: rawTask.projectRoot || "",
    }));

    // For round-based tasks without explicit coordinator/workers, attach live panes from
    // the same project whose tab/name mentions the round workerTag or taskId
    if (!coordinator && workers.length === 0 && rounds.length > 0) {
      const taskProjectNorm = normalizePath(rawTask.projectRoot);
      const roundKinds = new Set(rounds.map((r) => r.kind?.toLowerCase()).filter(Boolean));
      for (const pane of panes) {
        if (claimedPaneKeys.has(pane.key)) continue;
        const paneCwdNorm = normalizePath(pane.projectRoot || pane.cwd);
        if (paneCwdNorm !== taskProjectNorm) continue;
        const nameLower = `${pane.displayTitle} ${pane.tabLabel} ${pane.agent?.kind || ""}`.toLowerCase();
        const matchesKind =
          Array.from(roundKinds).some((rk) => nameLower.includes(rk)) ||
          pane.title.includes(rawTask.taskId) ||
          pane.tabTaskId === rawTask.taskId;
        if (matchesKind) {
          claimedPaneKeys.add(pane.key);
          workers.push({
            id: `pane-${pane.paneId}`,
            itemKind: "worker",
            name: pane.displayTitle,
            role: "协作成员",
            task: pane.title && pane.title !== "shell" ? pane.title : "同项目活跃 Agent",
            kind: pane.agent?.kind || pane.runningProgram || null,
            windowId: pane.windowId,
            paneId: pane.paneId,
            branch: pane.branch || null,
            worktree: null,
            dependsOn: [],
            state: pane.taskState,
            phase: null,
            hasBrief: rawTask.hasRootBrief,
            hasReport: rawTask.hasRootReport,
            briefText: rawTask.rootBriefText,
            reportText: rawTask.rootReportText,
            updatedMs: rawTask.updatedMs,
            pane,
            paneKey: pane.key,
            effectiveState: pane.taskState,
            effectiveKind: pane.agent?.kind || pane.runningProgram || null,
            effectiveBranch: pane.branch || null,
            effectiveCwd: pane.cwd || "",
          });
        }
      }
    }

    const group = {
      ...rawTask,
      coordinator,
      workers,
      jobs,
      rounds,
      effectiveState: "idle",
      doneCount: 0,
      totalCount: 0,
    };
    const progressUnits = jobs.length > 0 ? jobs : workers.length > 0 ? workers : rounds;
    group.totalCount = progressUnits.length;
    group.doneCount = progressUnits.filter((u) =>
      ["done", "finished", "reported", "verified"].includes(u.effectiveState),
    ).length;
    group.effectiveState = deriveTaskEffectiveState(group);
    taskMap.set(group.taskId, group);
  }

  // 2. Also create/attach tasks inferred from tab naming (`agents/<task>/<worker>` or `<slug>/<role>`)
  const shortSlugCounts = new Map();
  for (const pane of panes) {
    if (pane.tabConvStyle === "short" && pane.tabTaskId) {
      const k = `${normalizePath(pane.projectRoot || pane.cwd)}::${pane.tabTaskId.toLowerCase()}`;
      shortSlugCounts.set(k, (shortSlugCounts.get(k) || 0) + 1);
    }
  }

  for (const pane of panes) {
    if (!pane.tabTaskId) continue;
    if (projectFilterNorm) {
      const pp = normalizePath(pane.projectRoot || pane.cwd);
      if (pp !== projectFilterNorm && !pp.startsWith(projectFilterNorm + path.sep)) continue;
    }

    // Resolve against existing bus task by exact taskId OR short slug match
    let matchedGroup = taskMap.get(pane.tabTaskId) || null;
    if (!matchedGroup) {
      const targetLower = pane.tabTaskId.toLowerCase();
      for (const existing of taskMap.values()) {
        if (
          existing.taskId.toLowerCase() === targetLower ||
          shortTaskSlug(existing.taskId).toLowerCase() === targetLower
        ) {
          matchedGroup = existing;
          break;
        }
      }
    }

    // For short `<slug>/<role>` tabs without a bus task, only auto-create a task group
    // when >= 2 panes share `<slug>` in the same project (or explicit `--task <slug>` matches)
    if (!matchedGroup && pane.tabConvStyle === "short") {
      const k = `${normalizePath(pane.projectRoot || pane.cwd)}::${pane.tabTaskId.toLowerCase()}`;
      const sharedCount = shortSlugCounts.get(k) || 0;
      const matchesFilter =
        taskFilter &&
        (pane.tabTaskId.toLowerCase() === taskFilter.toLowerCase() ||
          shortTaskSlug(taskFilter).toLowerCase() === pane.tabTaskId.toLowerCase());
      if (sharedCount < 2 && !matchesFilter) continue;
    }

    if (taskFilter) {
      const filterLower = taskFilter.toLowerCase();
      const filterShort = shortTaskSlug(taskFilter).toLowerCase();
      const resolvedId = (matchedGroup?.taskId || pane.tabTaskId).toLowerCase();
      if (resolvedId !== filterLower && shortTaskSlug(resolvedId) !== filterShort) continue;
    }

    let group = matchedGroup;
    if (!group) {
      group = {
        taskId: pane.tabTaskId,
        dir: null,
        busDir: null,
        projectRoot: pane.projectRoot || pane.cwd || "",
        projectName: projectNameFromPath(pane.projectRoot || pane.cwd),
        title: pane.tabTaskId,
        goal: "从 Tab 短前缀 <slug>/<role> 自动分组",
        declaredState: null,
        coordinator: null,
        workers: [],
        rounds: [],
        hasRootBrief: false,
        hasRootReport: false,
        rootBriefText: "",
        rootReportText: "",
        auditLines: [],
        hasAudit: false,
        updatedMs: Date.now(),
        source: "tabs",
        effectiveState: "idle",
        doneCount: 0,
        totalCount: 0,
      };
      taskMap.set(group.taskId, group);
    }

    if (!claimedPaneKeys.has(pane.key)) {
      claimedPaneKeys.add(pane.key);
      const memberObj = {
        id: pane.tabWorkerName || `pane-${pane.paneId}`,
        itemKind: pane.tabIsLead ? "coordinator" : "worker",
        name: pane.agent?.name || pane.tabWorkerName || pane.displayTitle,
        role: pane.tabIsLead ? "主控/调度" : pane.tabWorkerName || "Worker",
        task: pane.title && pane.title !== "shell" ? pane.title : "",
        kind: pane.agent?.kind || pane.runningProgram || null,
        windowId: pane.windowId,
        paneId: pane.paneId,
        branch: pane.branch || null,
        worktree: pane.agent?.worktree?.path || null,
        dependsOn: [],
        state: pane.taskState,
        phase: null,
        hasBrief: false,
        hasReport: false,
        briefText: "",
        reportText: "",
        updatedMs: Date.now(),
        pane,
        paneKey: pane.key,
        effectiveState: pane.taskState,
        effectiveKind: pane.agent?.kind || pane.runningProgram || null,
        effectiveBranch: pane.branch || null,
        effectiveCwd: pane.cwd || "",
      };
      if (pane.tabIsLead && !group.coordinator) {
        group.coordinator = memberObj;
      } else {
        group.workers.push(memberObj);
      }
      group.totalCount = group.workers.length;
      group.doneCount = group.workers.filter((u) =>
        ["done", "finished", "reported", "verified"].includes(u.effectiveState),
      ).length;
      group.effectiveState = deriveTaskEffectiveState(group);
    }
  }

  const tasks = Array.from(taskMap.values()).sort((a, b) => {
    const pa = STATE_PRIORITY[a.effectiveState] ?? 9;
    const pb = STATE_PRIORITY[b.effectiveState] ?? 9;
    if (pa !== pb) return pa - pb;
    return (b.updatedMs || 0) - (a.updatedMs || 0);
  });

  // 3. Remaining panes = solo / ungrouped agents (NOT mixed into tasks by default!)
  const ungroupedPanes = panes.filter((p) => {
    if (claimedPaneKeys.has(p.key)) return false;
    if (projectFilterNorm) {
      const pp = normalizePath(p.projectRoot || p.cwd);
      if (pp !== projectFilterNorm && !pp.startsWith(projectFilterNorm + path.sep)) return false;
    }
    return true;
  });

  // 4. Project groups (for `projects` view mode)
  const projectMap = new Map();
  for (const p of panes) {
    const root = p.projectRoot || p.cwd || "(unknown)";
    const key = normalizePath(root) || "(unknown)";
    if (projectFilterNorm && key !== projectFilterNorm && !key.startsWith(projectFilterNorm + path.sep)) {
      continue;
    }
    if (!projectMap.has(key)) {
      projectMap.set(key, {
        projectKey: key,
        projectRoot: root,
        projectName: projectNameFromPath(root),
        panes: [],
      });
    }
    projectMap.get(key).panes.push(p);
  }
  const projectGroups = Array.from(projectMap.values()).sort((a, b) =>
    a.projectName.localeCompare(b.projectName),
  );

  return { tasks, ungroupedPanes, projectGroups };
}

export function getApprovalActionButtons(ap) {
  const btns = [
    { id: "allow", label: "放行" },
    { id: "deny", label: "拒绝" },
  ];
  if (ap?.truncated || String(ap?.provider || "").toLowerCase() === "pi") {
    btns.push({ id: "expand", label: "展开" });
  }
  btns.push({ id: "focus", label: "切屏" });
  btns.push({ id: "dismiss", label: "忽略" });
  return btns;
}

export function defaultApprovalBtnIndex(ap) {
  return String(ap?.risk || "").toLowerCase() === "high" ? 1 : 0;
}

export function collectAllPendingApprovals(model, entries = []) {
  const byPane = new Map();
  const paneById = new Map();
  for (const e of entries || []) {
    if (e && e.paneId != null) paneById.set(Number(e.paneId), e);
  }
  for (const task of model?.tasks || []) {
    for (const item of task.pendingApprovals || []) {
      if (!item || item.pane_id == null) continue;
      const pid = Number(item.pane_id);
      const prev = byPane.get(pid);
      if (!prev || String(item.updated_at || "") >= String(prev.updated_at || "")) {
        byPane.set(pid, {
          ...item,
          task_id: item.task_id || task.taskId,
          task_dir: item.task_dir || task.dir,
          _pane: paneById.get(pid) || null,
        });
      }
    }
  }
  return [...byPane.values()].sort((a, b) =>
    String(a.created_at || "").localeCompare(String(b.created_at || "")),
  );
}

export function buildJobDependencyRows(jobs, { groupKey, task, flat }) {
  const list = Array.isArray(jobs) ? jobs : [];
  if (list.length === 0) return [];
  const jobById = new Map(list.map((j) => [String(j.id), j]));
  const idxById = new Map(list.map((j, i) => [String(j.id), i]));

  // Compute DAG depth safely with cycle guard
  const depthMemo = new Map();
  const computeDepth = (id, stack = new Set()) => {
    if (depthMemo.has(id)) return depthMemo.get(id);
    if (stack.has(id)) return 0;
    const j = jobById.get(id);
    if (!j) return 0;
    stack.add(id);
    const deps = (j.dependsOn || []).map(String).filter((d) => jobById.has(d));
    let maxD = 0;
    for (const d of deps) {
      maxD = Math.max(maxD, computeDepth(d, stack) + 1);
    }
    stack.delete(id);
    depthMemo.set(id, maxD);
    return maxD;
  };
  for (const j of list) computeDepth(String(j.id));

  // Choose single primary parent per job (prefer unfinished / deepest dep) to keep DAG deduplicated
  const childrenByParent = new Map();
  const extraDepsById = new Map();
  const roots = [];
  for (const j of list) {
    const id = String(j.id);
    const validDeps = (j.dependsOn || []).map(String).filter((d) => jobById.has(d) && d !== id);
    if (validDeps.length === 0) {
      roots.push(j);
      extraDepsById.set(id, []);
    } else {
      const sortedDeps = [...validDeps].sort((a, b) => {
        const ja = jobById.get(a);
        const jb = jobById.get(b);
        const aDone = ["done", "finished", "verified"].includes(ja?.effectiveState) ? 1 : 0;
        const bDone = ["done", "finished", "verified"].includes(jb?.effectiveState) ? 1 : 0;
        if (aDone !== bDone) return aDone - bDone; // unfinished parent first
        const da = depthMemo.get(a) || 0;
        const db = depthMemo.get(b) || 0;
        if (da !== db) return db - da; // deepest parent first
        return (idxById.get(a) || 0) - (idxById.get(b) || 0);
      });
      const primary = sortedDeps[0];
      extraDepsById.set(id, sortedDeps.slice(1));
      if (!childrenByParent.has(primary)) childrenByParent.set(primary, []);
      childrenByParent.get(primary).push(j);
    }
  }

  const visited = new Set();
  const rows = [];
  const visit = (job, depth, ancestorContinues, isLastChild) => {
    const id = String(job.id);
    if (visited.has(id)) return;
    visited.add(id);

    // Compact 2-col tree prefix capped at depth 3 for narrow-screen readability
    let treePrefix = "";
    if (depth > 0) {
      const capped = Math.min(depth, 3);
      for (let d = 1; d < capped; d += 1) {
        treePrefix += ancestorContinues[d - 1] ? "│ " : "  ";
      }
      treePrefix += depth > 3 ? "↳ " : isLastChild ? "└─" : "├─";
    }

    rows.push({
      rowId: `${groupKey}:j:${job.id}`,
      rowType: "task-job",
      flat,
      task,
      member: job,
      pane: job.pane,
      isLast: isLastChild,
      treeDepth: depth,
      treePrefix,
      extraDeps: extraDepsById.get(id) || [],
    });

    const kids = childrenByParent.get(id) || [];
    kids.forEach((kid, idx) => {
      const last = idx === kids.length - 1;
      const nextAnc = depth === 0 ? ancestorContinues : [...ancestorContinues, !isLastChild];
      visit(kid, depth + 1, nextAnc, last);
    });
  };

  roots.forEach((r, idx) => visit(r, 0, [], idx === roots.length - 1));
  // Fallback for any disconnected cycle nodes
  for (const j of list) {
    if (!visited.has(String(j.id))) visit(j, 0, [], true);
  }
  return rows;
}

// Build flattened navigable rows for the left tree panel
export function buildNavRows(model, state) {
  const rows = [];
  const collapsed = state.collapsedGroups || new Set();

  if (state.groupMode === "approvals") {
    const pending = collectAllPendingApprovals(model, state.entries);
    pending.forEach((item, idx) => {
      rows.push({
        rowId: `approval:${item.pane_id}:${item.fingerprint || idx}`,
        rowType: "pending-approval",
        approval: item,
        approvalIndex: idx,
        approvalTotal: pending.length,
        pane: item._pane || (item.pane_id != null ? { paneId: Number(item.pane_id), windowId: item.window_id ?? 1, displayTitle: item.role || item.worker || `pane ${item.pane_id}` } : null),
      });
    });
    return rows;
  }

  if (state.groupMode === "roles" || state.groupMode === "pool" || state.groupMode === "tasks") {
    const showMembers = state.groupMode === "roles" || state.groupMode === "tasks";
    const showJobs = state.groupMode === "pool" || state.groupMode === "tasks";
    const flatSingleTask = (state.groupMode === "roles" || state.groupMode === "pool") && model.tasks.length === 1;
    for (const task of model.tasks) {
      const groupKey = `task:${task.taskId}`;
      const isCollapsed = flatSingleTask ? false : collapsed.has(groupKey);
      if (!flatSingleTask) {
        rows.push({
          rowId: groupKey,
          rowType: "task-header",
          groupKey,
          isCollapsed,
          task,
        });
      }
      if (!isCollapsed) {
        const hasJobs = showJobs && Array.isArray(task.jobs) && task.jobs.length > 0;
        const hasRounds = showJobs && task.rounds.length > 0;
        if (showMembers && task.coordinator) {
          rows.push({
            rowId: `${groupKey}:coord`,
            rowType: "task-member",
            flat: flatSingleTask,
            task,
            member: task.coordinator,
            pane: task.coordinator.pane,
            isLast: !task.approver && task.workers.length === 0 && !hasJobs && !hasRounds,
          });
        }
        if (showMembers && task.approver) {
          rows.push({
            rowId: `${groupKey}:approver`,
            rowType: "task-member",
            flat: flatSingleTask,
            task,
            member: task.approver,
            pane: task.approver.pane,
            isLast: task.workers.length === 0 && !hasJobs && !hasRounds,
          });
        }
        if (showMembers) {
          task.workers.forEach((w, idx) => {
            rows.push({
              rowId: `${groupKey}:w:${w.id}`,
              rowType: "task-member",
              flat: flatSingleTask,
              task,
              member: w,
              pane: w.pane,
              indexInTask: idx + 1,
              isLast: idx === task.workers.length - 1 && !hasJobs && !hasRounds,
            });
          });
        }
        if (showJobs) {
          const useDepTree = state.groupMode === "pool" && (state.poolLayout || "tree") === "tree";
          if (useDepTree) {
            rows.push(...buildJobDependencyRows(task.jobs || [], { groupKey, task, flat: flatSingleTask }));
          } else {
            (task.jobs || []).forEach((j, idx) => {
              rows.push({
                rowId: `${groupKey}:j:${j.id}`,
                rowType: "task-job",
                flat: flatSingleTask,
                task,
                member: j,
                pane: j.pane,
                isLast: idx === task.jobs.length - 1 && !hasRounds,
                treeDepth: 0,
                treePrefix: "",
                extraDeps: [],
              });
            });
          }
          task.rounds.forEach((r, idx) => {
            rows.push({
              rowId: `${groupKey}:r:${r.id}`,
              rowType: "task-round",
              task,
              member: r,
              pane: null,
              isLast: idx === task.rounds.length - 1,
            });
          });
        }
      }
    }

    if (state.showUngrouped && model.ungroupedPanes.length > 0) {
      const soloKey = "group:ungrouped";
      const isCollapsed = collapsed.has(soloKey);
      rows.push({
        rowId: soloKey,
        rowType: "solo-header",
        groupKey: soloKey,
        isCollapsed,
        count: model.ungroupedPanes.length,
      });
      if (!isCollapsed) {
        model.ungroupedPanes.forEach((pane, idx) => {
          rows.push({
            rowId: `pane:${pane.key}`,
            rowType: "pane",
            pane,
            isLast: idx === model.ungroupedPanes.length - 1,
          });
        });
      }
    }

    const teams = state.teams || [];
    if (!state.taskFilter && teams.length > 0) {
      for (const team of teams) {
        const teamKey = `team:${normalizePath(team.projectRoot)}`;
        const isCollapsed = collapsed.has(teamKey);
        rows.push({
          rowId: teamKey,
          rowType: "team-header",
          groupKey: teamKey,
          isCollapsed,
          team,
        });
        if (!isCollapsed) {
          team.members.forEach((tm, idx) => {
            rows.push({
              rowId: `${teamKey}:m:${tm.id || idx}`,
              rowType: "team-member",
              team,
              teamMember: tm,
              isLast: idx === team.members.length - 1,
            });
          });
        }
      }
    }
  } else if (state.groupMode === "projects") {
    for (const pg of model.projectGroups) {
      const groupKey = `proj:${pg.projectKey}`;
      const isCollapsed = collapsed.has(groupKey);
      rows.push({
        rowId: groupKey,
        rowType: "project-header",
        groupKey,
        isCollapsed,
        project: pg,
      });
      if (!isCollapsed) {
        pg.panes.forEach((pane, idx) => {
          rows.push({
            rowId: `proj:${pg.projectKey}:pane:${pane.key}`,
            rowType: "pane",
            pane,
            project: pg,
            isLast: idx === pg.panes.length - 1,
          });
        });
      }
    }
  } else {
    for (const pane of state.entries || []) {
      rows.push({
        rowId: `all:pane:${pane.key}`,
        rowType: "pane",
        pane,
        isLast: false,
      });
    }
  }

  return rows;
}

// ---------------------------------------------------------------------------
// Badge & Progress Rendering
// ---------------------------------------------------------------------------

function shortKindTag(kind) {
  if (!kind) return "";
  const map = {
    antigravity: "agy",
    qodercli: "qoder",
    qoderclicn: "qoder",
    opencode: "ocode",
    claude: "claude",
    codex: "codex",
  };
  return map[String(kind).toLowerCase()] || String(kind);
}

function shortModelTag(model) {
  if (!model || String(model).toLowerCase() === "default") return "";
  const cleaned = String(model).trim().split("/").pop() || "";
  return cleaned.length > 16 ? `${cleaned.slice(0, 15)}…` : cleaned;
}

function formatCliModelTag(kind, model) {
  const k = shortKindTag(kind);
  const m = shortModelTag(model);
  if (k && m) return `[${k}·${m}]`;
  if (k) return `[${k}]`;
  if (m) return `[${m}]`;
  return "";
}

function stateBadge(rawState, attentionKind, spinnerFrame, color = true) {
  const s = String(rawState || "idle").toLowerCase();
  let glyph = "○";
  let label = s.toUpperCase();
  let tone = ANSI.gray;

  switch (s) {
    case "running":
    case "active":
      glyph = spinnerFrame;
      label = "RUN";
      tone = ANSI.brightCyan;
      break;
    case "attention":
    case "blocked":
      glyph = "▲";
      label =
        attentionKind && attentionKind !== "unknown"
          ? `ATTN:${attentionKind}`
          : "ATTN";
      tone = ANSI.bold + ANSI.brightYellow;
      break;
    case "waiting_input":
      glyph = "◆";
      label = "WAIT";
      tone = ANSI.yellow;
      break;
    case "finished":
    case "done":
    case "reported":
    case "verified":
      glyph = "✓";
      label = s === "verified" ? "VERIFIED" : "DONE";
      tone = ANSI.brightGreen;
      break;
    case "failed":
      glyph = "✗";
      label = "FAIL";
      tone = ANSI.bold + ANSI.brightRed;
      break;
    case "dispatched":
      glyph = "→";
      label = "SENT";
      tone = ANSI.cyan;
      break;
    case "waiting_dep":
      glyph = "⏸";
      label = "DEP";
      tone = ANSI.dim;
      break;
    case "queued":
      glyph = "◌";
      label = "QUEUE";
      tone = ANSI.gray;
      break;
    default:
      glyph = "○";
      label = "IDLE";
      tone = ANSI.gray;
      break;
  }

  const plain = `${glyph} ${label}`;
  return { plain, styled: color ? `${tone}${plain}${ANSI.reset}` : plain };
}

function progressBar(done, total, width = 10) {
  if (!total || total <= 0) return "░".repeat(width);
  const filled = Math.round((Math.min(done, total) / total) * width);
  return "█".repeat(filled) + "░".repeat(Math.max(0, width - filled));
}

// ---------------------------------------------------------------------------
// Full Frame Renderer
// ---------------------------------------------------------------------------

export function renderBoardFrame(state, layout = {}) {
  const cols = Math.max(36, layout.cols || process.stdout.columns || 120);
  const rows = Math.max(16, layout.rows || process.stdout.rows || 34);
  const isNarrow = cols < 84;
  const color = layout.color !== false;
  const now = layout.now ?? Date.now();
  const spinner = SPINNER_FRAMES[(state.spinnerTick || 0) % SPINNER_FRAMES.length];

  const model = state.model || { tasks: [], ungroupedPanes: [], projectGroups: [] };
  const navRows = buildNavRows(model, state);
  const selectedIdx = Math.min(
    Math.max(0, state.selectedIndex || 0),
    Math.max(0, navRows.length - 1),
  );
  const selectedRow = navRows[selectedIdx] || null;

  // Header counts
  const attnTasks = model.tasks.filter((t) => t.effectiveState === "attention").length;
  const runTasks = model.tasks.filter((t) => t.effectiveState === "running").length;
  const doneTasks = model.tasks.filter((t) => t.effectiveState === "done").length;

  const lines = [];
  const totalJobsCount = model.tasks.reduce((n, t) => n + (t.jobs?.length || 0), 0);
  const doneJobsCount = model.tasks.reduce(
    (n, t) => n + (t.jobs || []).filter((j) => ["done", "finished", "verified"].includes(j.effectiveState)).length,
    0,
  );
  const totalMembersCount = model.tasks.reduce(
    (n, t) => n + (t.workers?.length || 0) + (t.coordinator ? 1 : 0) + (t.approver ? 1 : 0),
    0,
  );
  const pendingApprovals = collectAllPendingApprovals(model, state.entries);
  const pendingCount = pendingApprovals.length;
  const pendingByPane = new Map(pendingApprovals.map((ap) => [Number(ap.pane_id), ap]));

  const mkViewTab = (modeKey, label) => {
    const active = state.groupMode === modeKey;
    return active
      ? style(ANSI.bgCyan + ANSI.black + ANSI.bold, ` ${label} `, color)
      : style(ANSI.dim, ` ${label} `, color);
  };
  const poolLayout = state.poolLayout || "tree";
  const poolModeTag = state.groupMode === "pool" ? (poolLayout === "tree" ? "·树" : "·列") : "";
  const rolesTab = mkViewTab("roles", isNarrow ? `角色(${totalMembersCount})` : `团队角色(${totalMembersCount})`);
  const poolTab = mkViewTab("pool", isNarrow ? `任务池(${doneJobsCount}/${totalJobsCount}${poolModeTag})` : `任务池(${doneJobsCount}/${totalJobsCount}${poolModeTag})`);
  const approvalTab =
    pendingCount > 0
      ? style(ANSI.bgRed + ANSI.white + ANSI.bold, ` ⚠待审(${pendingCount}) `, color)
      : state.groupMode === "approvals"
        ? style(ANSI.bgCyan + ANSI.black + ANSI.bold, ` 待审(0) `, color)
        : style(ANSI.dim, isNarrow ? ` 待审 ` : ` 待审批(0) `, color);
  const otherTab =
    state.groupMode !== "roles" && state.groupMode !== "pool" && state.groupMode !== "approvals"
      ? ` ${mkViewTab(state.groupMode, state.groupMode)}`
      : "";

  const clockStr = `${formatClock(new Date(now))} `;
  if (!isNarrow) {
    const titleLeft = ` PEBREL TASK BOARD`;
    const scopeTag = state.taskFilter ? ` · ${state.taskFilter}` : state.projectFilter ? ` · ${projectNameFromPath(state.projectFilter)}` : "";
    const rightMeta = `rev:${state.revision ?? "-"}  ${clockStr}`;
    const mid = truncateWidth(scopeTag, Math.max(4, cols - displayWidth(titleLeft) - displayWidth(rightMeta) - 2));
    const gap = Math.max(1, cols - displayWidth(titleLeft) - displayWidth(mid) - displayWidth(rightMeta));
    lines.push(
      style(ANSI.bold + ANSI.brightCyan, titleLeft, color) +
        style(ANSI.dim, mid, color) +
        " ".repeat(gap) +
        style(ANSI.dim, rightMeta, color),
    );
  }

  // Unified compact top tab bar (in narrow mode, merges clock on right & eliminates extra header line)
  const rawTabsPlain = ` 角色(${totalMembersCount})  任务池(${doneJobsCount}/${totalJobsCount})  ${pendingCount > 0 ? `⚠待审(${pendingCount})` : "待审"} `;
  const tabBarLine = state.errorBanner
    ? style(ANSI.brightRed, truncateWidth(` ! ${state.errorBanner}`, cols), color)
    : state.flashMessage
      ? style(ANSI.brightGreen, truncateWidth(` ✓ ${state.flashMessage}`, cols), color)
      : isNarrow
        ? ` ${rolesTab} ${poolTab} ${approvalTab}${otherTab}` +
          " ".repeat(Math.max(1, cols - displayWidth(rawTabsPlain) - displayWidth(clockStr) - 4)) +
          style(ANSI.dim, clockStr, color)
        : ` ${rolesTab} ${poolTab} ${approvalTab}${otherTab}`;
  lines.push(tabBarLine);
  if (!isNarrow) lines.push(style(ANSI.gray, "─".repeat(cols), color));

  const selectedPending =
    selectedRow?.rowType === "pending-approval"
      ? selectedRow.approval
      : selectedRow?.pane?.paneId != null
        ? pendingByPane.get(Number(selectedRow.pane.paneId)) || null
        : selectedRow?.member?.assignedPane != null
          ? pendingByPane.get(Number(selectedRow.member.assignedPane)) || null
          : null;

  const detailCollapsed = Boolean(state.detailCollapsed) && !state.intakeModal?.open && state.groupMode !== "approvals";
  const footerText = state.intakeModal?.open
    ? isNarrow
      ? " Tab换人  Enter发送  Ctrl+U清  Esc取消 · 可拖入文件"
      : " [Tab] 切换接收人  [Enter] 直投发送 (0 CEO Token)  [Ctrl+U] 清空  [Esc] 取消  · 可拖拽/粘贴文件路径"
    : state.groupMode === "approvals"
      ? isNarrow
        ? " ←→切页  ↑↓选项  Tab选按钮  Enter确认  Esc返"
        : " [←/→] 切页  [↑/↓] 切换待审  [Tab] 选按钮(放行/拒绝/切屏)  [Enter] 确认执行  [Esc] 返回"
      : selectedPending
        ? isNarrow
          ? " ⚠待审: →进待审页  Enter切屏  Space收详  Esc×2退"
          : " ⚠ 当前成员待审批: [→] 进待审页(无字母操作)  [Enter] 切屏  [Space] 收起/展开详情  [Esc×2] 退出"
        : isNarrow
          ? state.groupMode === "pool"
            ? ` ←→切页 ↑↓选 Shift+Tab${poolLayout === "tree" ? "列" : "树"} Space${detailCollapsed ? "展" : "收"} Esc×2退`
            : ` ←→切页  ↑↓选  Enter切屏  Space${detailCollapsed ? "展" : "收"}  Tab详  Esc×2退`
          : state.groupMode === "pool"
            ? ` [←/→] 切页  [↑/↓] 选择  [Shift+Tab] ${poolLayout === "tree" ? "切列表" : "切依赖树"}  [Space] ${detailCollapsed ? "展开" : "收起"}详情  [Tab] 详情页  [Esc×2] 退出`
            : ` [←/→] 切页  [↑/↓] 选择  [Enter] 切屏  [Space] ${detailCollapsed ? "展开" : "收起"}详情  [Tab] 详情页  [i] 提需求  [Esc×2] 退出`;
  const footerLines = [
    style(ANSI.gray, "─".repeat(cols), color),
    style(selectedPending || (pendingCount > 0 && state.groupMode !== "approvals") ? ANSI.brightYellow : ANSI.dim, truncateWidth(footerText, cols), color),
  ];

  const bodyHeight = Math.max(8, rows - lines.length - footerLines.length);

  // ---- Left Panel: Task / Division-of-Labor Tree ----
  const renderLeftTree = (width, height) => {
    const out = [];
    const totalJobs = model.tasks.reduce((n, t) => n + (t.jobs?.length || 0), 0);
    const totalMembers = model.tasks.reduce(
      (n, t) => n + (t.workers?.length || 0) + (t.coordinator ? 1 : 0) + (t.approver ? 1 : 0),
      0,
    );
    const hideListTitle = isNarrow && (state.groupMode === "roles" || state.groupMode === "pool" || state.groupMode === "approvals");
    if (!hideListTitle) {
      const headerTitle =
        state.groupMode === "approvals"
          ? ` ⚠ 待审批队列 (${pendingCount})`
          : state.groupMode === "roles"
            ? ` 团队角色 (${totalMembers})`
            : state.groupMode === "pool"
              ? ` 任务池 (${totalJobs})`
              : state.groupMode === "tasks"
                ? ` 综合视图 (${model.tasks.length})`
                : state.groupMode === "projects"
                  ? ` 按项目 (${model.projectGroups.length})`
                  : ` 全部成员 (${(state.entries || []).length})`;
      out.push(style(ANSI.bold, padWidth(headerTitle, width), color));
    }

    const listHeight = Math.max(3, height - out.length);

    if (navRows.length === 0) {
      if (state.groupMode === "approvals") {
        out.push(style(ANSI.brightGreen, padWidth(" ✓ 当前无待审批项（全部由审批员自动放行或已处理）", width), color));
      } else if (state.groupMode === "tasks") {
        out.push(style(ANSI.dim, padWidth(" (No collaborative tasks found in .agent-bus)", width), color));
        out.push(
          style(
            ANSI.dim,
            padWidth(" Press [u] to show solo agents, or [g] for Projects view.", width),
            color,
          ),
        );
        out.push(
          style(
            ANSI.dim,
            padWidth(" Tip: coordinator creates .agent-bus/<task-id>/manifest.json", width),
            color,
          ),
        );
      } else {
        out.push(style(ANSI.dim, padWidth(" (No active agent panes)", width), color));
      }
      while (out.length < height) out.push(" ".repeat(width));
      return out.slice(0, height);
    }

    const cardMode = detailCollapsed && (state.groupMode === "roles" || state.groupMode === "pool");
    const itemsPerPage = cardMode ? Math.max(1, Math.floor(listHeight / 2)) : listHeight;
    const startIdx = Math.max(
      0,
      Math.min(
        selectedIdx - Math.floor(itemsPerPage / 2),
        Math.max(0, navRows.length - itemsPerPage),
      ),
    );
    const visible = navRows.slice(startIdx, startIdx + itemsPerPage);

    for (let i = 0; i < visible.length; i += 1) {
      const idx = startIdx + i;
      const row = visible[i];
      const isSel = idx === selectedIdx;
      const bg = isSel && color ? ANSI.bgSelect : "";
      const ptr = isSel ? "▸" : " ";

      if (row.rowType === "pending-approval") {
        const ap = row.approval;
        const risk = String(ap.risk || "medium").toLowerCase();
        const riskTag = risk === "high" ? "[高]" : risk === "low" ? "[低]" : "[中]";
        const riskAnsi = risk === "high" ? ANSI.brightRed + ANSI.bold : risk === "low" ? ANSI.brightGreen : ANSI.brightYellow;
        const waitMs = ap.created_at ? Math.max(0, now - (Date.parse(ap.created_at) || now)) : 0;
        const waitTag = waitMs >= 1000 ? formatDuration(waitMs) : "0s";
        const rightPlain = truncateWidth(` p:${ap.pane_id} ${waitTag}`, Math.max(9, Math.floor(width * 0.34)));
        const idxPrefix = `${ptr}${row.approvalIndex + 1}.`;
        const bodyBudget = Math.max(4, width - displayWidth(idxPrefix) - displayWidth(riskTag) - 2 - displayWidth(rightPlain));
        const labelText = `${ap.role || ap.worker} · ${ap.summary_zh || ap.subject}`;
        out.push(
          bg +
            style(ANSI.bold + ANSI.brightYellow, idxPrefix, color) +
            " " +
            style(riskAnsi, riskTag, color) +
            " " +
            style(isSel ? ANSI.bold + ANSI.white : ANSI.white, padWidth(labelText, bodyBudget), color) +
            style(ANSI.dim, rightPlain, color) +
            (bg ? ANSI.reset : ""),
        );
      } else if (row.rowType === "task-header") {
        const t = row.task;
        const caret = row.isCollapsed ? "▸" : "▾";
        const badge = stateBadge(t.effectiveState, null, spinner, color);
        const prog = t.totalCount > 0 ? `[${t.doneCount}/${t.totalCount}]` : "";
        const rightPlain = truncateWidth(
          ` ${prog} (${t.projectName})`,
          Math.max(8, Math.floor(width * 0.4)),
        );
        const prefix = `${ptr}${caret} `;
        const usedBadge = Math.max(8, displayWidth(badge.plain) + 1);
        const titleBudget = Math.max(
          4,
          width - displayWidth(prefix) - usedBadge - displayWidth(rightPlain),
        );
        const titleText = padWidth(`${t.taskId} · ${t.title}`, titleBudget);
        out.push(
          bg +
            style(ANSI.bold + ANSI.brightCyan, prefix, color) +
            badge.styled +
            " ".repeat(usedBadge - displayWidth(badge.plain)) +
            style(ANSI.bold + ANSI.white, titleText, color) +
            style(ANSI.dim, rightPlain, color) +
            (bg ? ANSI.reset : ""),
        );
      } else if (row.rowType === "task-member") {
        const m = row.member;
        const pane = row.pane;
        const isCoord = m.itemKind === "coordinator";
        const memberPaneId = pane?.paneId ?? m.paneId ?? null;
        const memberPending = memberPaneId != null ? pendingByPane.get(Number(memberPaneId)) : null;
        const badge = memberPending
          ? { plain: "⚠待审", styled: style(ANSI.bgRed + ANSI.white + ANSI.bold, "⚠待审", color) }
          : stateBadge(m.effectiveState, pane?.agent?.attentionKind, spinner, color);
        const paneTag = pane ? `p:${pane.paneId}` : "off";
        const isNarrowTree = width < 68;
        const sinceMs = pane && state.stateSince?.get(pane.key) ? Date.now() - state.stateSince.get(pane.key) : null;
        const durTag = sinceMs != null && sinceMs >= 1000 ? formatDuration(sinceMs) : "";
        const kindTag = isNarrowTree ? "" : formatCliModelTag(m.effectiveKind, m.model);
        const rightPlain = truncateWidth(
          ` ${durTag} ${kindTag} ${paneTag}`.replace(/\s+/g, " "),
          Math.max(8, Math.floor(width * (isNarrowTree ? 0.28 : 0.42))),
        );
        const prefix = row.flat ? `${ptr} ` : `${ptr}  ${isCoord ? "★ " : row.isLast ? "└─ " : "├─ "}`;
        const usedBadge = Math.max(8, displayWidth(badge.plain) + 1);
        const baseLabel = isNarrowTree
          ? m.role || m.name
          : m.role && m.role !== m.name
            ? `${m.role}: ${m.name}`
            : m.name;
        const labelStr = m.currentJob ? `${baseLabel} → ${m.currentJob}` : baseLabel;
        const nameBudget = Math.max(
          4,
          width - displayWidth(prefix) - usedBadge - displayWidth(rightPlain),
        );
        const nameAnsi = memberPending
          ? ANSI.brightRed + ANSI.bold
          : isSel
            ? ANSI.bold + ANSI.white
            : ANSI.white;
        out.push(
          bg +
            style(memberPending ? ANSI.brightRed : isCoord ? ANSI.brightYellow : ANSI.gray, prefix, color) +
            badge.styled +
            " ".repeat(Math.max(1, usedBadge - displayWidth(badge.plain))) +
            style(nameAnsi, padWidth(labelStr, nameBudget), color) +
            style(memberPending ? ANSI.brightYellow : ANSI.dim, rightPlain, color) +
            (bg ? ANSI.reset : ""),
        );
        if (cardMode) {
          const cliPart = m.effectiveKind || m.kind || pane?.agent?.kind || "cli";
          const rawModel = String(m.model || "default");
          const shortModel = rawModel.includes("/") ? rawModel.split("/").pop() : rawModel;
          const effortPart = m.effort ? `(${m.effort})` : "";
          const dutyPart = m.currentJob
            ? `当前:${m.currentJob}`
            : m.task
              ? m.task
              : m.itemKind === "coordinator"
                ? "CEO/宏观调度"
                : m.itemKind === "approver"
                  ? "自动审批/派单"
                  : String(m.role || "").includes("产品") || String(m.role || "").includes("产研")
                    ? "需求拆解/调度/验收"
                    : String(m.role || "").includes("测试") || String(m.id || "").startsWith("qa")
                      ? "独立测试/回归验证"
                      : "代码实现/审查";
          const subText = memberPending
            ? `    ⚠ 待审: ${memberPending.summary_zh || memberPending.subject}`
            : `    ${cliPart} · ${shortModel}${effortPart} · ${dutyPart}`;
          out.push(
            bg +
              style(memberPending ? ANSI.brightYellow : ANSI.dim, padWidth(subText, width), color) +
              (bg ? ANSI.reset : ""),
          );
        }
      } else if (row.rowType === "task-job") {
        const j = row.member;
        const jobPending =
          j.effectiveState === "running" && j.assignedPane != null
            ? pendingByPane.get(Number(j.assignedPane))
            : null;
        const badge = jobPending
          ? { plain: "⚠待审", styled: style(ANSI.bgRed + ANSI.white + ANSI.bold, "⚠待审", color) }
          : stateBadge(j.effectiveState, null, spinner, color);
        const flags = `[${j.hasBrief ? "B" : "-"}${j.hasReport ? "R" : "-"}]`;
        const ownerTag = j.assignedTo
          ? `→${j.assignedTo}`
          : j.dependsOn?.length
            ? `←${j.dependsOn.length}依`
            : `待领:${j.role}`;
        const rightPlain = truncateWidth(` ${ownerTag} ${flags}`, Math.max(10, Math.floor(width * 0.36)));
        const treeIndent = row.treePrefix ? `${row.treePrefix} ` : "";
        const prefix = row.flat ? `${ptr} ${treeIndent}` : `${ptr}  ${row.isLast ? "└─ " : "├─ "}`;
        const usedBadge = Math.max(8, displayWidth(badge.plain) + 1);
        const extraTag = Array.isArray(row.extraDeps) && row.extraDeps.length > 0 ? ` (+${row.extraDeps.join(",")})` : "";
        const titleText = `${j.id}: ${j.task}${!cardMode ? extraTag : ""}`;
        const nameBudget = Math.max(4, width - displayWidth(prefix) - usedBadge - displayWidth(rightPlain));
        out.push(
          bg +
            style(jobPending ? ANSI.brightRed : ANSI.cyan, prefix, color) +
            badge.styled +
            " ".repeat(Math.max(1, usedBadge - displayWidth(badge.plain))) +
            style(jobPending ? ANSI.brightRed + ANSI.bold : isSel ? ANSI.bold + ANSI.white : ANSI.white, padWidth(titleText, nameBudget), color) +
            style(ANSI.dim, rightPlain, color) +
            (bg ? ANSI.reset : ""),
        );
        if (cardMode) {
          const prio = Number.isFinite(Number(j.priority)) ? `P${j.priority}` : "P100";
          const who = j.assignedTo
            ? `已领:${j.assignedTo}${j.assignedPane != null ? `(p:${j.assignedPane})` : ""}`
            : `待领(${j.role || "dev"}工种)`;
          const depStr =
            Array.isArray(row.extraDeps) && row.extraDeps.length > 0
              ? `另依:${row.extraDeps.join(",")}`
              : Array.isArray(j.dependsOn) && j.dependsOn.length > 0
                ? (row.treeDepth > 0 ? `共${j.dependsOn.length}项依赖` : `依赖:${j.dependsOn.join(",")}`)
                : "无依赖";
          const docStr = j.hasReport ? "报告就绪" : j.hasBrief ? "任务单就绪" : "待写brief";
          const subPad = " ".repeat(Math.min(10, 4 + (row.treeDepth || 0) * 2));
          const subText = jobPending
            ? `${subPad}⚠ 待审: ${jobPending.summary_zh || jobPending.subject}`
            : `${subPad}${who} · ${prio} · ${depStr} · ${docStr}`;
          out.push(
            bg +
              style(jobPending ? ANSI.brightYellow : ANSI.dim, padWidth(subText, width), color) +
              (bg ? ANSI.reset : ""),
          );
        }
      } else if (row.rowType === "task-round") {
        const r = row.member;
        const branchGlyph = row.isLast ? "└─ " : "├─ ";
        const badge = stateBadge(r.effectiveState, null, spinner, color);
        const flags = `[${r.hasBrief ? "B" : "-"}${r.hasReport ? "R" : "-"}]`;
        const prefix = `${ptr}  ${branchGlyph}`;
        const usedBadge = Math.max(8, displayWidth(badge.plain) + 1);
        const rightPlain = ` ${flags}`;
        const nameBudget = Math.max(
          4,
          width - displayWidth(prefix) - usedBadge - displayWidth(rightPlain),
        );
        out.push(
          bg +
            style(ANSI.gray, prefix, color) +
            badge.styled +
            " ".repeat(usedBadge - displayWidth(badge.plain)) +
            style(ANSI.white, padWidth(`${r.name} · ${r.task}`, nameBudget), color) +
            style(ANSI.dim, rightPlain, color) +
            (bg ? ANSI.reset : ""),
        );
      } else if (row.rowType === "team-header") {
        const caret = row.isCollapsed ? "▸" : "▾";
        const tm = row.team;
        out.push(
          bg +
            style(
              ANSI.bold + ANSI.magenta,
              padWidth(`${ptr}${caret} TEAM: ${tm.teamName} (${tm.members.length}) · ${tm.projectName}`, width),
              color,
            ) +
            (bg ? ANSI.reset : ""),
        );
      } else if (row.rowType === "team-member") {
        const tm = row.teamMember;
        const branchGlyph = tm.is_coordinator ? "★ " : tm.is_approver ? "🛡 " : row.isLast ? "└─ " : "├─ ";
        const prefix = `${ptr}  ${branchGlyph}`;
        const tag = formatCliModelTag(tm.cli, tm.model);
        const rightPlain = truncateWidth(
          ` ${tag} ${tm.isolation === "worktree" ? "wt" : "ro"}`.trimEnd(),
          Math.max(10, Math.floor(width * 0.48)),
        );
        const nameBudget = Math.max(4, width - displayWidth(prefix) - displayWidth(rightPlain));
        out.push(
          bg +
            style(tm.is_coordinator ? ANSI.brightYellow : ANSI.gray, prefix, color) +
            style(isSel ? ANSI.bold + ANSI.white : ANSI.white, padWidth(`${tm.role} (${tm.id})`, nameBudget), color) +
            style(ANSI.dim, rightPlain, color) +
            (bg ? ANSI.reset : ""),
        );
      } else if (row.rowType === "solo-header") {
        const caret = row.isCollapsed ? "▸" : "▾";
        out.push(
          bg +
            style(
              ANSI.bold + ANSI.dim,
              padWidth(`${ptr}${caret} UNGROUPED / SOLO AGENTS (${row.count})`, width),
              color,
            ) +
            (bg ? ANSI.reset : ""),
        );
      } else if (row.rowType === "project-header") {
        const caret = row.isCollapsed ? "▸" : "▾";
        const pg = row.project;
        out.push(
          bg +
            style(
              ANSI.bold + ANSI.brightCyan,
              padWidth(`${ptr}${caret} ${pg.projectName} (${pg.panes.length})  ${pg.projectRoot}`, width),
              color,
            ) +
            (bg ? ANSI.reset : ""),
        );
      } else if (row.rowType === "pane") {
        const p = row.pane;
        const indent = state.groupMode === "all" ? "" : row.isLast ? "  └─ " : "  ├─ ";
        const badge = stateBadge(p.taskState, p.agent?.attentionKind, spinner, color);
        const since = state.stateSince?.get(p.key) ?? now;
        const kindTag = shortKindTag(p.agent?.kind || p.runningProgram || "shell");
        const rightPlain = truncateWidth(
          ` [${kindTag}] p:${p.paneId} ${formatDuration(now - since)}`,
          Math.max(10, Math.floor(width * 0.42)),
        );
        const prefix = `${ptr}${indent}`;
        const usedBadge = Math.max(8, displayWidth(badge.plain) + 1);
        const nameBudget = Math.max(
          4,
          width - displayWidth(prefix) - usedBadge - displayWidth(rightPlain),
        );
        out.push(
          bg +
            style(ANSI.gray, prefix, color) +
            badge.styled +
            " ".repeat(usedBadge - displayWidth(badge.plain)) +
            style(isSel ? ANSI.bold + ANSI.white : ANSI.white, padWidth(p.displayTitle, nameBudget), color) +
            style(ANSI.dim, rightPlain, color) +
            (bg ? ANSI.reset : ""),
        );
      }
    }

    while (out.length < height) out.push(" ".repeat(width));
    return out.slice(0, height);
  };

  // ---- Right Panel: Task Collaboration Overview OR Member Live Detail ----
  const renderDetailPanel = (width, height) => {
    const out = [];
    const activeMode = state.detailMode || "output";

    // Detail tab strip — always keep the active tab visible even on narrow widths
    const tabItems = DETAIL_MODES.map((m) => ({
      isActive: m === activeMode,
      plain: m === activeMode ? `[${DETAIL_LABELS[m]}]` : ` ${DETAIL_LABELS[m]} `,
    }));
    const tabWidths = tabItems.map((it) => displayWidth(it.plain));
    const activeTabIndex = Math.max(0, DETAIL_MODES.indexOf(activeMode));
    const stripWidth = (start, end) => {
      let w = 0;
      for (let i = start; i <= end; i += 1) w += tabWidths[i] + (i > start ? 1 : 0);
      return w;
    };
    let tabStart = 0;
    let tabEnd = tabItems.length - 1;
    while (tabStart < activeTabIndex && stripWidth(tabStart, tabEnd) > width) tabStart += 1;
    while (tabEnd > activeTabIndex && stripWidth(tabStart, tabEnd) > width) tabEnd -= 1;
    const tabsParts = [];
    for (let i = tabStart; i <= tabEnd; i += 1) {
      const it = tabItems[i];
      tabsParts.push(
        it.isActive
          ? style(ANSI.bold + ANSI.brightCyan, it.plain, color)
          : style(ANSI.dim, it.plain, color),
      );
    }
    out.push(tabsParts.join(" "));

    if (!selectedRow) {
      out.push(style(ANSI.dim, padWidth(" Select a task or agent on the left.", width), color));
      while (out.length < height) out.push(" ".repeat(width));
      return out.slice(0, height);
    }

    // Case -1: Direct Client-to-Agent Requirement & Drag/Drop Path Intake Modal (0 PowerShell / 0 CEO Token)
    if (state.intakeModal?.open) {
      const m = state.intakeModal;
      const targets = m.targets || [];
      const curTarget = targets[m.targetIndex || 0] || null;
      out.length = 0;
      out.push(
        style(
          ANSI.bgCyan + ANSI.black + ANSI.bold,
          padWidth(" 📨 直投需求 / 拖入文件 (0 CEO Token · 不读剪贴板)", width),
          color,
        ),
      );
      if (targets.length > 0) {
        const pills = targets.map((t, idx) => {
          const active = idx === (m.targetIndex || 0);
          const lbl = `${t.label}(p:${t.paneId})`;
          return active
            ? style(ANSI.bgYellow + ANSI.black + ANSI.bold, ` ${lbl} `, color)
            : style(ANSI.dim, ` ${lbl} `, color);
        });
        out.push(` 投给[Tab]: ${pills.join(" ")}`);
      } else {
        out.push(style(ANSI.brightRed, padWidth(" ⚠ 未找到在线可投递成员", width), color));
      }
      out.push(style(ANSI.gray, "─".repeat(width), color));
      out.push(style(ANSI.dim, padWidth(" 📎 支持直接从资源管理器拖拽文件/截图到此窗口，或手动粘贴绝对路径", width), color));
      out.push(style(ANSI.dim, padWidth("    提交时自动归档至 inbox/ 并连同需求直发给上方选定成员", width), color));
      out.push(style(ANSI.gray, "─".repeat(width), color));
      out.push(
        style(
          ANSI.white + ANSI.bold,
          padWidth(` 发送给 ${curTarget ? curTarget.label : "?"}（Enter 发送，Tab 换人，Esc 取消）:`, width),
          color,
        ),
      );

      const inputContent = `${m.text || ""}█`;
      const maxW = Math.max(10, width - 4);
      let rem = inputContent;
      let first = true;
      while (rem.length > 0 && out.length < height - 1) {
        let chunk = "";
        for (const ch of rem) {
          if (displayWidth(chunk + ch) > maxW) break;
          chunk += ch;
        }
        if (!chunk) break;
        out.push(style(ANSI.brightYellow, padWidth(`${first ? " > " : "   "}${chunk}`, width), color));
        rem = rem.slice(chunk.length);
        first = false;
      }

      while (out.length < height) out.push(" ".repeat(width));
      return out.slice(0, height);
    }

    // Case 0: Selected a Pending Approval -> Clean, Spacious IME-Free Human Approval Card
    if (selectedRow.rowType === "pending-approval") {
      const ap = selectedRow.approval;
      // Clean action bar with generous spacing & breathing room (no redundant titles/hints)
      out.length = 0;
      const btns = getApprovalActionButtons(ap);
      const rawIdx = state.approvalBtnIdx != null ? Number(state.approvalBtnIdx) : defaultApprovalBtnIndex(ap);
      const activeBtnIdx = Math.max(0, Math.min(btns.length - 1, rawIdx));
      const actBar =
        " " +
        btns
          .map((b, idx) => {
            const active = idx === activeBtnIdx;
            if (active) {
              const bgAnsi =
                b.id === "allow"
                  ? ANSI.bgCyan + ANSI.black + ANSI.bold
                  : b.id === "deny"
                    ? ANSI.bgRed + ANSI.white + ANSI.bold
                    : ANSI.bgYellow + ANSI.black + ANSI.bold;
              return style(bgAnsi, ` ▶ ${b.label} `, color);
            }
            const fgAnsi = b.id === "allow" ? ANSI.green : b.id === "deny" ? ANSI.red : ANSI.dim;
            return style(fgAnsi, ` ${b.label} `, color);
          })
          .join("  ");
      out.push(actBar);
      out.push(" ".repeat(width)); // Breathing room below action bar

      const cardLines = [];
      // Smart word/delimiter-aware wrapper so identifiers like Set-Location aren't sliced mid-word
      const wrapText = (prefix, text, maxW) => {
        const clean = String(text || "").replace(/\r/g, "");
        const rawLines = clean.split("\n");
        const outLines = [];
        for (let li = 0; li < rawLines.length; li += 1) {
          let s = (li === 0 ? prefix : "  ") + rawLines[li];
          while (displayWidth(s) > maxW && maxW > 10) {
            let cutIdx = 0;
            let lastBreakIdx = -1;
            let w = 0;
            for (let ci = 0; ci < s.length; ci += 1) {
              const ch = s[ci];
              const cw = displayWidth(ch);
              if (w + cw > maxW) break;
              w += cw;
              cutIdx = ci + 1;
              if (ci > 4 && (ch === " " || ch === ";" || ch === "|" || ch === ",")) {
                lastBreakIdx = ci + 1;
              }
            }
            if (cutIdx <= 0) break;
            const splitAt = lastBreakIdx > Math.floor(cutIdx * 0.45) ? lastBreakIdx : cutIdx;
            outLines.push(s.slice(0, splitAt).trimEnd());
            s = "  " + s.slice(splitAt).trimStart();
          }
          outLines.push(s);
        }
        return outLines;
      };

      const contentW = Math.max(12, width - 2);
      const cleanSummary = String(ap.summary_zh || "(无摘要)").replace(/[（(]可按\s*o\s*展开[）)]/g, "").trim();
      for (const l of wrapText("摘要: ", cleanSummary, contentW)) {
        cardLines.push(style(ANSI.brightYellow + ANSI.bold, padWidth(` ${l}`, width), color));
      }
      cardLines.push(" ".repeat(width)); // Breathing room between summary and command block

      const kindLabel = ap.kind === "file-write" ? "写入文件" : ap.kind === "file-read" ? "读取文件" : ap.kind === "folder-trust" ? "信任目录" : "命令";
      const toolMeta = [ap.tool || null, ap.truncated ? "已截断 · 可选「展开」" : null].filter(Boolean).join(" · ");
      cardLines.push(
        style(
          ap.truncated ? ANSI.brightRed + ANSI.bold : ANSI.cyan + ANSI.bold,
          padWidth(` ${kindLabel}${toolMeta ? ` (${toolMeta})` : ""}:`, width),
          color,
        ),
      );
      for (const l of wrapText("  ", ap.subject || "(unknown)", contentW)) {
        cardLines.push(style(ANSI.white, padWidth(` ${l}`, width), color));
      }

      // Only show filtered raw excerpt when prompt could not be parsed (unknown)
      if (ap.kind === "unknown" && Array.isArray(ap.excerpt) && ap.excerpt.length > 0) {
        cardLines.push(" ".repeat(width));
        cardLines.push(style(ANSI.dim, padWidth(" 终端片段:", width), color));
        for (const ex of ap.excerpt.slice(-6)) {
          cardLines.push(style(ANSI.dim, padWidth(`  ${truncateWidth(String(ex), contentW - 2)}`, width), color));
        }
      }

      const bodyH = Math.max(1, height - out.length);
      const maxScroll = Math.max(0, cardLines.length - bodyH);
      const scroll = Math.min(state.detailScroll || 0, maxScroll);
      const slice = cardLines.slice(scroll, scroll + bodyH);
      out.push(...slice);
      while (out.length < height) out.push(" ".repeat(width));
      return out.slice(0, height);
    }

    // Case 1: Selected a Task Header -> Show Division-of-Labor Overview / Root Brief / Root Report
    if (selectedRow.rowType === "task-header") {
      const t = selectedRow.task;
      const badge = stateBadge(t.effectiveState, null, spinner, color);
      const progText = t.totalCount > 0 ? ` ${progressBar(t.doneCount, t.totalCount, 10)} ${t.doneCount}/${t.totalCount}` : "";
      const headBudget = Math.max(
        4,
        width - 2 - displayWidth(badge.plain) - displayWidth(progText),
      );
      out.push(
        ` ${badge.styled} ` +
          style(ANSI.bold, truncateWidth(t.title, headBudget), color) +
          style(ANSI.cyan, truncateWidth(progText, Math.max(0, width - 2 - displayWidth(badge.plain) - 4)), color),
      );
      out.push(
        style(
          ANSI.dim,
          padWidth(` task:${t.taskId} · project:${t.projectName} · src:${t.source}`, width),
          color,
        ),
      );
      if (t.goal) {
        out.push(style(ANSI.white, padWidth(` Goal: ${t.goal}`, width), color));
      }
      out.push(style(ANSI.gray, "─".repeat(width), color));

      const contentHeight = Math.max(2, height - out.length);
      let body = [];

      if (activeMode === "output") {
        // Division-of-labor matrix!
        if (t.coordinator) {
          const cb = stateBadge(t.coordinator.effectiveState, t.coordinator.pane?.agent?.attentionKind, spinner, color);
          body.push(style(ANSI.bold + ANSI.brightYellow, padWidth(" COORDINATOR (主控)", width), color));
          const coordLine = `  ★ ${t.coordinator.name} (${t.coordinator.role}) ${t.coordinator.pane ? `p:${t.coordinator.pane.paneId}` : "offline"} — ${t.coordinator.task}`;
          body.push(` ${cb.styled} ${truncateWidth(coordLine, Math.max(6, width - displayWidth(cb.plain) - 2))}`);
          body.push("");
        }

        if (t.approver) {
          const apTag = formatCliModelTag(t.approver.kind, t.approver.model);
          const auditCount = Array.isArray(t.auditLines) ? t.auditLines.length : 0;
          body.push(
            style(
              ANSI.dim,
              padWidth(
                `  🛡 审批员: ${t.approver.name} ${apTag} ${t.approver.paneId != null ? `p:${t.approver.paneId}` : ""} · audit:${auditCount}`.trimEnd(),
                width,
              ),
              color,
            ),
          );
          body.push("");
        }

        if (t.workers.length > 0) {
          const poolLabel = t.jobs?.length > 0 ? ` WORKER POOL (${t.workers.length})` : ` DIVISION OF LABOR / WORKERS (${t.workers.length})`;
          body.push(style(ANSI.bold + ANSI.brightCyan, padWidth(poolLabel, width), color));
          for (const w of t.workers) {
            const wb = stateBadge(w.effectiveState, w.pane?.agent?.attentionKind, spinner, color);
            const dep = w.dependsOn?.length ? ` ← after:${w.dependsOn.join(",")}` : "";
            const br = w.effectiveBranch ? ` ⎇ ${w.effectiveBranch}` : "";
            const cm = formatCliModelTag(w.effectiveKind, w.model);
            const jobNote = w.currentJob ? ` → job:${w.currentJob}` : "";
            const files = `[${w.hasBrief ? "B✓" : "B-"} ${w.hasReport ? "R✓" : "R-"}]`;
            const mainText = `${w.role} (${w.name}) ${cm}${jobNote} ${files}${br}${dep}`.replace(/\s+/g, " ");
            body.push(
              ` ${wb.styled} ` +
                style(ANSI.bold, truncateWidth(mainText, Math.max(6, width - displayWidth(wb.plain) - 2)), color),
            );
            const liveLines = w.paneKey ? state.outputs?.get(w.paneKey) : null;
            const liveTip = liveLines ? extractLatestActivityLine(liveLines) : "";
            const desc = liveTip || w.task || (w.phase ? `phase: ${w.phase}` : "");
            if (desc) {
              body.push(style(ANSI.dim, padWidth(`     ${desc}`, width), color));
            }
          }
          body.push("");
        }

        if (Array.isArray(t.jobs) && t.jobs.length > 0) {
          const doneJobs = t.jobs.filter((j) => ["done", "finished", "verified"].includes(j.effectiveState)).length;
          body.push(
            style(ANSI.bold + ANSI.brightMagenta, padWidth(` TASK POOL / JOBS (${doneJobs}/${t.jobs.length})`, width), color),
          );
          for (const j of t.jobs) {
            const jb = stateBadge(j.effectiveState, null, spinner, color);
            const dep = j.dependsOn?.length ? ` ← ${j.dependsOn.join(",")}` : "";
            const who = j.assignedTo ? ` → ${j.assignedTo}` : "";
            const files = `[${j.hasBrief ? "B✓" : "B-"} ${j.hasReport ? "R✓" : "R-"}]`;
            const line = `${j.id} [${j.role}] ${j.task}${who}${dep} ${files}`.replace(/\s+/g, " ");
            body.push(` ${jb.styled} ${truncateWidth(line, Math.max(6, width - displayWidth(jb.plain) - 2))}`);
          }
          body.push("");
        }

        if (t.rounds.length > 0) {
          body.push(style(ANSI.bold + ANSI.brightCyan, padWidth(` COLLABORATION ROUNDS (${t.rounds.length})`, width), color));
          for (const r of t.rounds) {
            const rb = stateBadge(r.effectiveState, null, spinner, color);
            const desc = `${r.name}: ${r.task}`;
            body.push(` ${rb.styled} ${truncateWidth(desc, Math.max(6, width - displayWidth(rb.plain) - 2))}`);
          }
        }
      } else if (activeMode === "brief") {
        const text =
          t.rootBriefText ||
          t.rounds[t.rounds.length - 1]?.briefText ||
          t.workers.find((w) => w.hasBrief)?.briefText ||
          "";
        body = text
          ? wrapWidth(text, width - 1).slice(0, contentHeight).map((l) => ` ${l}`)
          : [style(ANSI.dim, padWidth(" (No brief.md found for this task)", width), color)];
      } else if (activeMode === "report") {
        const text =
          t.rootReportText ||
          t.rounds[t.rounds.length - 1]?.reportText ||
          t.workers.find((w) => w.hasReport)?.reportText ||
          "";
        body = text
          ? wrapWidth(text, width - 1).slice(0, contentHeight).map((l) => ` ${l}`)
          : [style(ANSI.dim, padWidth(" (No report.md written yet for this task)", width), color)];
      } else if (activeMode === "events") {
        const events = state.events || [];
        body = events.length
          ? events.slice(-contentHeight).reverse().map((ev) => padWidth(` ${ev}`, width))
          : [style(ANSI.dim, padWidth(" (No state transitions recorded yet)", width), color)];
      } else if (activeMode === "audit") {
        const entries = collectAuditEntries(t.auditLines);
        if (entries.length === 0) {
          body = [style(ANSI.dim, padWidth(" (No audit.log entries recorded for this task)", width), color)];
        } else {
          body.push(style(ANSI.dim, padWidth(` Audit: ${entries.length} entries (newest first)`, width), color));
          for (const e of entries.slice().reverse()) {
            body.push(padWidth(` ${formatAuditEntryLine(e)}`, width));
          }
        }
      }

      const scroll = Math.max(0, Math.min(state.detailScroll || 0, Math.max(0, body.length - contentHeight)));
      for (const l of body.slice(scroll, scroll + contentHeight)) out.push(l);
      while (out.length < height) out.push(" ".repeat(width));
      return out.slice(0, height);
    }

    // Case 2: Selected a Project Header -> Show Project Overview
    if (selectedRow.rowType === "project-header") {
      const pg = selectedRow.project;
      out.push(style(ANSI.bold + ANSI.brightCyan, padWidth(` PROJECT: ${pg.projectName} (${pg.panes.length} agents)`, width), color));
      out.push(style(ANSI.dim, padWidth(` ${pg.projectRoot}`, width), color));
      out.push(style(ANSI.gray, "─".repeat(width), color));
      const contentHeight = Math.max(2, height - out.length);
      const body = [];
      for (const p of pg.panes) {
        const pb = stateBadge(p.taskState, p.agent?.attentionKind, spinner, color);
        const info = `${p.displayTitle} [${shortKindTag(p.agent?.kind || p.runningProgram || "shell")}] p:${p.paneId}${p.branch ? ` ⎇ ${p.branch}` : ""}`;
        body.push(` ${pb.styled} ${truncateWidth(info, Math.max(6, width - displayWidth(pb.plain) - 2))}`);
        const liveLines = state.outputs?.get(p.key);
        const tip = liveLines ? extractLatestActivityLine(liveLines) : "";
        if (tip) body.push(style(ANSI.dim, padWidth(`     ${tip}`, width), color));
      }
      const scroll = Math.max(0, Math.min(state.detailScroll || 0, Math.max(0, body.length - contentHeight)));
      for (const l of body.slice(scroll, scroll + contentHeight)) out.push(l);
      while (out.length < height) out.push(" ".repeat(width));
      return out.slice(0, height);
    }

    // Case 2b: Selected a Team Header or Team Member -> Show Project Team Roster
    if (selectedRow.rowType === "team-header") {
      const tm = selectedRow.team;
      out.push(style(ANSI.bold + ANSI.magenta, padWidth(` TEAM ROSTER: ${tm.teamName} (${tm.members.length})`, width), color));
      out.push(style(ANSI.dim, padWidth(` project:${tm.projectName} · ${tm.projectRoot}/.agent-bus/team.json`, width), color));
      out.push(style(ANSI.gray, "─".repeat(width), color));
      const contentHeight = Math.max(2, height - out.length);
      const body = [];
      for (const m of tm.members) {
        const star = m.is_coordinator ? "★" : "•";
        const line = ` ${star} ${m.role} (${m.id})  ${formatCliModelTag(m.cli, m.model)}  iso:${m.isolation || "worktree"}  L:${m.approve || "mailbox"}`;
        body.push(style(m.is_coordinator ? ANSI.brightYellow : ANSI.white, padWidth(line, width), color));
        if (m.persona) {
          body.push(style(ANSI.dim, padWidth(`     ${m.persona}`, width), color));
        }
      }
      const scroll = Math.max(0, Math.min(state.detailScroll || 0, Math.max(0, body.length - contentHeight)));
      for (const l of body.slice(scroll, scroll + contentHeight)) out.push(l);
      while (out.length < height) out.push(" ".repeat(width));
      return out.slice(0, height);
    }

    if (selectedRow.rowType === "team-member") {
      const m = selectedRow.teamMember;
      out.push(style(ANSI.bold + ANSI.magenta, padWidth(` ROLE: ${m.role} (${m.id})${m.is_coordinator ? " ★ 主控" : ""}`, width), color));
      out.push(style(ANSI.dim, padWidth(` cli:${m.cli} · model:${m.model || "default"}${m.mode ? ` · mode:${m.mode}` : ""}${m.effort ? ` · effort:${m.effort}` : ""}`, width), color));
      out.push(style(ANSI.cyan, padWidth(` isolation:${m.isolation || "worktree"} · approve:${m.approve || "mailbox"} · team:${selectedRow.team.teamName}`, width), color));
      out.push(style(ANSI.gray, "─".repeat(width), color));
      const contentHeight = Math.max(2, height - out.length);
      const body = [];
      if (m.persona) {
        body.push(style(ANSI.bold, padWidth(" PERSONA / 职责", width), color));
        for (const l of wrapWidth(m.persona, width - 2)) body.push(`  ${l}`);
        body.push("");
      }
      if (Array.isArray(m.fallbacks) && m.fallbacks.length > 0) {
        body.push(style(ANSI.bold, padWidth(" FALLBACKS (故障接力)", width), color));
        m.fallbacks.forEach((fb, idx) => {
          body.push(style(ANSI.dim, padWidth(`  ${idx + 1}. ${fb.cli} · ${fb.model || "default"}${fb.mode ? ` (${fb.mode})` : ""}`, width), color));
        });
      }
      const scroll = Math.max(0, Math.min(state.detailScroll || 0, Math.max(0, body.length - contentHeight)));
      for (const l of body.slice(scroll, scroll + contentHeight)) out.push(l);
      while (out.length < height) out.push(" ".repeat(width));
      return out.slice(0, height);
    }

    // Case 3: Selected a Member, Job, Round, or Live Pane
    const pane = selectedRow.pane || null;
    const member = selectedRow.member || null;
    const isJobRow = selectedRow.rowType === "task-job";
    const rawState = isJobRow
      ? member?.effectiveState || "queued"
      : pane
        ? pane.taskState
        : member?.effectiveState || "idle";
    const badge = stateBadge(rawState, pane?.agent?.attentionKind, spinner, color);
    const durStr = pane ? formatDuration(now - (state.stateSince?.get(pane.key) ?? now)) : "";
    const paneTag = pane ? `p:${pane.paneId}` : "";

    let headerLine = "";
    if (isJobRow && member) {
      const who = member.assignedTo ? `→${member.assignedTo}` : "";
      const meta = [who, paneTag, durStr].filter(Boolean).join(" ");
      const mainBudget = Math.max(8, width - 3 - displayWidth(badge.plain) - displayWidth(meta));
      headerLine =
        ` ${badge.styled} ` +
        style(ANSI.bold, truncateWidth(member.id || member.name, mainBudget), color) +
        (meta ? " " + style(ANSI.dim, meta, color) : "");
    } else {
      const titleMain = member
        ? member.role || member.name
        : pane
          ? pane.displayTitle
          : selectedRow.project?.projectName || "Group";
      const modelShort =
        member?.model && String(member.model).toLowerCase() !== "default"
          ? String(member.model).split("/").pop()
          : "";
      const meta = [paneTag, modelShort, durStr].filter(Boolean).join(" · ");
      const mainBudget = Math.max(8, width - 3 - displayWidth(badge.plain) - displayWidth(meta));
      headerLine =
        ` ${badge.styled} ` +
        style(ANSI.bold, truncateWidth(titleMain, mainBudget), color) +
        (meta ? " " + style(ANSI.dim, truncateWidth(meta, Math.max(0, width - 3 - displayWidth(badge.plain) - 4)), color) : "");
    }
    out.push(headerLine);
    out.push(style(ANSI.gray, "─".repeat(width), color));

    const contentHeight = Math.max(2, height - out.length);
    let body = [];

    if (activeMode === "output") {
      if (isJobRow && member) {
        // Structured Job Card (clean, zero TUI noise)
        const taskTitle = member.task || member.name || member.id;
        for (const l of wrapWidth(`目标: ${taskTitle}`, width - 1).slice(0, 2)) {
          body.push(style(ANSI.white, ` ${l}`, color));
        }
        const workerObj =
          member.assignedTo && selectedRow.task?.workers
            ? selectedRow.task.workers.find((w) => w.id === member.assignedTo)
            : null;
        const workerModel = workerObj?.model && workerObj.model !== "default" ? workerObj.model : "";
        const workerBranch = pane?.branch || workerObj?.effectiveBranch || "";
        const execParts = [
          member.assignedTo || "待派发",
          paneTag,
          workerModel,
          workerBranch ? `⎇ ${workerBranch}` : "",
        ].filter(Boolean);
        body.push(style(ANSI.cyan, padWidth(` 工位: ${execParts.join(" · ")}`, width), color));

        const deps = Array.isArray(member.dependsOn) ? member.dependsOn : [];
        if (deps.length > 0) {
          const allJobs = selectedRow.task?.jobs || [];
          const depStr = deps
            .map((d) => {
              const dj = allJobs.find((x) => x.id === d);
              const ok = dj && ["done", "finished", "verified"].includes(dj.effectiveState);
              return `${ok ? "✓" : "⏳"}${d}`;
            })
            .join(" ");
          body.push(style(ANSI.dim, padWidth(` 依赖: ${depStr}`, width), color));
        }
        const artifactStr = `Brief ${member.hasBrief ? "✓" : "—"}  ·  Report ${member.hasReport ? "✓" : "待写入"}`;
        body.push(style(ANSI.dim, padWidth(` 交付: ${artifactStr}`, width), color));

        const remain = contentHeight - body.length;
        if (remain >= 3) {
          body.push(style(ANSI.gray, ` ${"─".repeat(Math.max(4, width - 2))}`, color));
          const liveSlots = remain - 1;
          if (["done", "finished", "verified"].includes(member.effectiveState) && member.hasReport) {
            const summaryLines = wrapWidth(member.reportText, width - 1).slice(0, liveSlots);
            for (const l of summaryLines) body.push(` ${l}`);
          } else if (pane) {
            const raw = state.outputs?.get(pane.key);
            const clean = filterLiveOutputLines(raw);
            if (!raw) {
              body.push(style(ANSI.dim, padWidth(" (等待实时输出...)", width), color));
            } else if (clean.length === 0) {
              body.push(style(ANSI.dim, padWidth(" (执行中，按 Enter 切到该工位查看终端)", width), color));
            } else {
              const wrapped = [];
              for (const line of clean) {
                for (const w of wrapWidth(line, width - 1)) wrapped.push(` ${w}`);
              }
              for (const l of wrapped.slice(-liveSlots)) body.push(l);
            }
          } else {
            body.push(style(ANSI.dim, padWidth(" (排队等待上游依赖或空闲工位)", width), color));
          }
        }
      } else if (pane) {
        // Team Role Live View (denoised)
        if (member?.currentJob || member?.task) {
          const curLine = member.currentJob ? `当前任务: ${member.currentJob}` : `职责: ${member.task}`;
          body.push(style(ANSI.cyan, padWidth(` ${curLine}`, width), color));
        }
        const branch = pane.branch || member?.effectiveBranch;
        if (branch && width >= 44) {
          body.push(style(ANSI.dim, padWidth(` ⎇ ${branch}`, width), color));
        }
        const raw = state.outputs?.get(pane.key);
        const clean = filterLiveOutputLines(raw);
        const liveSlots = Math.max(1, contentHeight - body.length);
        if (!raw) {
          body.push(style(ANSI.dim, padWidth(" (等待终端输出...)", width), color));
        } else if (clean.length === 0) {
          body.push(style(ANSI.dim, padWidth(" (工位空闲待命 — 按 Enter 切屏)", width), color));
        } else {
          const wrapped = [];
          for (const line of clean) {
            for (const w of wrapWidth(line, width - 1)) wrapped.push(` ${w}`);
          }
          for (const l of wrapped.slice(-liveSlots)) body.push(l);
        }
      } else if (member?.hasReport) {
        body = wrapWidth(member.reportText, width - 1).slice(0, contentHeight).map((l) => ` ${l}`);
      } else if (member?.hasBrief) {
        body = wrapWidth(member.briefText, width - 1).slice(0, contentHeight).map((l) => ` ${l}`);
      } else {
        body = [style(ANSI.dim, padWidth(" (未绑定实时终端；按 2/3 查看简报或报告)", width), color)];
      }
    } else if (activeMode === "brief") {
      const text = member?.briefText || selectedRow.task?.rootBriefText || "";
      body = text
        ? wrapWidth(text, width - 1).slice(0, contentHeight).map((l) => ` ${l}`)
        : [style(ANSI.dim, padWidth(" (No brief.md attached to this member)", width), color)];
    } else if (activeMode === "report") {
      const text = member?.reportText || selectedRow.task?.rootReportText || "";
      body = text
        ? wrapWidth(text, width - 1).slice(0, contentHeight).map((l) => ` ${l}`)
        : [style(ANSI.dim, padWidth(" (report.md not written yet)", width), color)];
    } else if (activeMode === "events") {
      const events = state.events || [];
      body = events.length
        ? events.slice(-contentHeight).reverse().map((ev) => padWidth(` ${ev}`, width))
        : [style(ANSI.dim, padWidth(" (No state transitions recorded yet)", width), color)];
    } else if (activeMode === "audit") {
      const auditTask = selectedRow.task || null;
      if (!auditTask) {
        body = [style(ANSI.dim, padWidth(" (No task audit.log associated with this pane)", width), color)];
      } else {
        const entries = collectAuditEntries(auditTask.auditLines);
        const total = entries.length;
        const paneId = pane?.paneId ?? member?.paneId ?? null;
        if (total === 0) {
          body = [style(ANSI.dim, padWidth(" (No audit.log entries recorded for this task)", width), color)];
        } else if (paneId != null) {
          const paneKey = String(paneId);
          const matched = entries.filter((e) => e.parsed && String(e.pane) === paneKey);
          if (matched.length >= 1) {
            body.push(
              style(
                ANSI.dim,
                padWidth(` Audit: ${matched.length} matched pane:${paneKey} (${total} total)`, width),
                color,
              ),
            );
            for (const e of matched.slice().reverse()) {
              body.push(padWidth(` ${formatAuditEntryLine(e)}`, width));
            }
          } else {
            body.push(
              style(
                ANSI.dim,
                padWidth(` Audit: 0 for pane:${paneKey} — showing all ${total} task entries`, width),
                color,
              ),
            );
            for (const e of entries.slice().reverse()) {
              body.push(padWidth(` ${formatAuditEntryLine(e)}`, width));
            }
          }
        } else {
          body.push(
            style(ANSI.dim, padWidth(` Audit: showing all ${total} task entries`, width), color),
          );
          for (const e of entries.slice().reverse()) {
            body.push(padWidth(` ${formatAuditEntryLine(e)}`, width));
          }
        }
      }
    }

    for (const l of body.slice(0, contentHeight)) out.push(l);
    while (out.length < height) out.push(" ".repeat(width));
    return out.slice(0, height);
  };

  if (cols >= 100) {
    if (detailCollapsed) {
      lines.push(...renderLeftTree(cols, bodyHeight));
    } else {
      const leftWidth = Math.max(44, Math.floor(cols * 0.46));
      const rightWidth = Math.max(40, cols - leftWidth - 3);
      const leftPane = renderLeftTree(leftWidth, bodyHeight);
      const rightPane = renderDetailPanel(rightWidth, bodyHeight);
      const sep = style(ANSI.gray, " │ ", color);
      for (let r = 0; r < bodyHeight; r += 1) {
        lines.push(`${leftPane[r]}${sep}${rightPane[r]}`);
      }
    }
  } else if (detailCollapsed) {
    const topHeight = Math.max(4, bodyHeight - 1);
    lines.push(...renderLeftTree(cols, topHeight));
    const collapsedBar = " ▸ 详情已收起 [Space展开] ";
    const fillLen = Math.max(2, cols - 2 - displayWidth(collapsedBar));
    lines.push(
      style(ANSI.gray, "──", color) +
        style(ANSI.dim, collapsedBar, color) +
        style(ANSI.gray, "─".repeat(fillLen), color),
    );
  } else {
    const maxTop = Math.max(5, Math.floor(bodyHeight * 0.42));
    const topHeight = Math.min(maxTop, Math.max(3, navRows.length + (state.groupMode === "approvals" ? 1 : 0)));
    const bottomHeight = Math.max(5, bodyHeight - topHeight - 1);
    lines.push(...renderLeftTree(cols, topHeight));
    // Titled divider line fusing section boundary + active context (reduces visual clutter)
    let divTitle = "";
    if (state.intakeModal?.open) {
      divTitle = " 直投需求 ";
    } else if (selectedRow?.rowType === "pending-approval") {
      const ap = selectedRow.approval;
      const riskZh = ap.risk === "high" ? "高风险" : ap.risk === "low" ? "低风险" : "中风险";
      divTitle = ` ${ap.role || ap.worker} · ${riskZh} · p:${ap.pane_id} `;
    } else if (selectedRow?.member) {
      const mLabel = selectedRow.member.role || selectedRow.member.name || selectedRow.member.id;
      const modeZh = { output: "实时", brief: "任务单", report: "报告", events: "事件", audit: "审计" }[state.detailMode || "output"] || "详情";
      divTitle = ` ${modeZh} · ${truncateWidth(mLabel, Math.max(6, Math.floor(cols * 0.45)))} `;
    }
    if (divTitle) {
      const fillLen = Math.max(2, cols - 2 - displayWidth(divTitle));
      lines.push(
        style(ANSI.gray, "──", color) +
          style(selectedPending ? ANSI.brightRed + ANSI.bold : ANSI.cyan + ANSI.bold, divTitle, color) +
          style(ANSI.gray, "─".repeat(fillLen), color),
      );
    } else {
      lines.push(style(ANSI.gray, "─".repeat(cols), color));
    }
    lines.push(...renderDetailPanel(cols, bottomHeight));
  }

  lines.push(...footerLines);
  return lines.slice(0, rows).join("\n");
}

// ---------------------------------------------------------------------------
// CLI helpers & Bus Auto-Discovery
// ---------------------------------------------------------------------------

function resolvePebrelCli(overrideCli) {
  return overrideCli || process.env.PEBREL_CLI || process.env.NEBULA_CLI || "pebrel";
}

function runPebrelJsonAsync(cli, args, timeoutMs = 4000) {
  return new Promise((resolve) => {
    let stdout = "";
    let stderr = "";
    let settled = false;
    let child;
    try {
      child = spawn(cli, args, { stdio: ["ignore", "pipe", "pipe"], windowsHide: true });
    } catch (error) {
      resolve({ ok: false, error: error.message });
      return;
    }

    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      try { child.kill(); } catch {}
      resolve({ ok: false, error: `timeout after ${timeoutMs}ms` });
    }, timeoutMs);

    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (c) => { stdout += c; });
    child.stderr.on("data", (c) => { stderr += c; });
    child.on("error", (error) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve({ ok: false, error: error.message });
    });
    child.on("close", (code) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try {
        const parsed = JSON.parse(stdout.trim());
        resolve({ ok: Boolean(parsed?.ok), data: parsed, code, stderr: stderr.trim() });
      } catch (error) {
        resolve({ ok: false, code, error: stderr.trim() || error.message || `exit ${code}` });
      }
    });
  });
}

function discoverBusDirs(explicitBuses, projectFilter, entries) {
  if (explicitBuses && explicitBuses.length > 0) {
    return explicitBuses.map((d) => path.resolve(d));
  }
  const candidates = [];
  const addIfExists = (dir) => {
    if (!dir) return;
    const bus = path.join(dir, ".agent-bus");
    try {
      if (fs.existsSync(bus) && fs.statSync(bus).isDirectory()) candidates.push(path.resolve(bus));
    } catch {}
  };

  if (projectFilter) {
    addIfExists(path.resolve(projectFilter));
    return candidates;
  }

  addIfExists(process.cwd());
  try {
    const gitTop = spawnSync("git", ["rev-parse", "--show-toplevel"], {
      encoding: "utf8",
      windowsHide: true,
      timeout: 1500,
    });
    if (gitTop.status === 0 && gitTop.stdout.trim()) {
      addIfExists(gitTop.stdout.trim());
    }
  } catch {}

  // Also check live agent pane cwds so multi-project tasks appear automatically
  for (const e of entries || []) {
    addIfExists(e.projectRoot);
    addIfExists(e.cwd);
  }

  // Deduplicate
  const seen = new Set();
  return candidates.filter((d) => {
    const norm = normalizePath(d);
    if (seen.has(norm)) return false;
    seen.add(norm);
    return true;
  });
}

// ---------------------------------------------------------------------------
// Argument parsing & main loop
// ---------------------------------------------------------------------------

export function parseArgs(argv) {
  const opts = {
    busDirs: [],
    taskFilter: null,
    projectFilter: null,
    windowFilter: null,
    groupMode: "roles",
    showUngrouped: false,
    includeAll: false,
    pollMs: 1500,
    readLines: 60,
    once: false,
    launch: null,
    ratio: 0.36,
    focusBack: true,
    cwd: null,
    cli: null,
    help: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--help" || arg === "-h") opts.help = true;
    else if (arg === "--all") {
      opts.groupMode = "all";
      opts.includeAll = true;
    } else if (arg === "--show-solo") opts.showUngrouped = true;
    else if (arg === "--once") opts.once = true;
    else if (arg === "--no-focus-back") opts.focusBack = false;
    else if (arg === "--launch" && argv[i + 1] && ["dual", "split", "tab"].includes(argv[i + 1])) {
      opts.launch = argv[++i];
    } else if (arg === "--ratio" && argv[i + 1]) {
      const r = Number(argv[++i]);
      if (Number.isFinite(r) && r >= 0.15 && r <= 0.7) opts.ratio = r;
    } else if (arg === "--cwd" && argv[i + 1]) opts.cwd = argv[++i];
    else if (arg === "--bus" && argv[i + 1]) opts.busDirs.push(argv[++i]);
    else if (arg === "--task" && argv[i + 1]) opts.taskFilter = argv[++i];
    else if (arg === "--project" && argv[i + 1]) opts.projectFilter = argv[++i];
    else if (arg === "--view" && argv[i + 1] && GROUP_MODES.includes(argv[i + 1])) {
      opts.groupMode = argv[++i];
    } else if (arg === "--window" && argv[i + 1]) opts.windowFilter = Number(argv[++i]);
    else if (arg === "--poll-ms" && argv[i + 1]) opts.pollMs = Math.max(500, Number(argv[++i]) || 1500);
    else if (arg === "--lines" && argv[i + 1]) opts.readLines = Math.max(10, Math.min(200, Number(argv[++i]) || 60));
    else if (arg === "--cli" && argv[i + 1]) opts.cli = argv[++i];
  }
  return opts;
}

function toForwardSlash(p) {
  return String(p || "").replace(/\\/g, "/");
}

function buildForwardArgs(opts) {
  const args = [];
  for (const b of opts.busDirs) args.push("--bus", toForwardSlash(path.resolve(b)));
  if (opts.taskFilter) args.push("--task", opts.taskFilter);
  if (opts.projectFilter) args.push("--project", toForwardSlash(path.resolve(opts.projectFilter)));
  if (opts.windowFilter != null) args.push("--window", String(opts.windowFilter));
  if (opts.groupMode && opts.groupMode !== "tasks") args.push("--view", opts.groupMode);
  if (opts.showUngrouped) args.push("--show-solo");
  if (opts.pollMs !== 1500) args.push("--poll-ms", String(opts.pollMs));
  if (opts.readLines !== 60) args.push("--lines", String(opts.readLines));
  return args;
}

function quoteShellArg(arg) {
  return /\s/.test(arg) ? `"${arg.replace(/"/g, '\\"')}"` : arg;
}

async function launchBoardInPebrel(opts, cli, selfPaneId) {
  const scriptPath = toForwardSlash(fileURLToPath(import.meta.url));
  const forwardArgs = buildForwardArgs(opts);
  const snapRes = await runPebrelJsonAsync(cli, ["ctl", "snapshot"], 4000);
  if (!snapRes.ok || !snapRes.data?.result) {
    process.stdout.write(`${JSON.stringify({ ok: false, error: snapRes.error || "snapshot failed" })}\n`);
    process.exit(1);
  }
  const snapshot = snapRes.data.result;
  const windows = Array.isArray(snapshot.windows) ? snapshot.windows : [];

  // Locate target window + tab + caller pane
  let targetWin = null;
  let targetTab = null;
  let callerPane = null;
  for (const win of windows) {
    if (opts.windowFilter != null && win.id !== opts.windowFilter) continue;
    for (const tab of win.tabs || []) {
      for (const pane of tab.panes || []) {
        if (selfPaneId != null && String(pane.id) === String(selfPaneId)) {
          targetWin = win;
          targetTab = tab;
          callerPane = pane;
        }
      }
    }
  }
  if (!targetWin) {
    targetWin =
      windows.find((w) => opts.windowFilter != null && w.id === opts.windowFilter) ||
      windows.find((w) => w.focused) ||
      windows[0];
    if (targetWin) {
      targetTab = (targetWin.tabs || []).find((t) => t.active) || targetWin.tabs?.[0] || null;
      callerPane = (targetTab?.panes || []).find((p) => p.active) || targetTab?.panes?.[0] || null;
    }
  }
  if (!targetWin) {
    process.stdout.write(`${JSON.stringify({ ok: false, error: "no active Pebrel window found" })}\n`);
    process.exit(1);
  }

  if (opts.launch === "dual") {
    if (!callerPane || !targetTab) {
      process.stdout.write(`${JSON.stringify({ ok: false, error: "no caller pane found for dual launch" })}\n`);
      process.exit(1);
    }
    const baseArgs = forwardArgs.filter((a, i, arr) => a !== "--view" && arr[i - 1] !== "--view");
    const rolesArgs = [...baseArgs, "--view", "roles"];
    const poolArgs = [...baseArgs, "--view", "pool"];

    const existingBoards = (targetTab.panes || []).filter(
      (p) => p.id !== callerPane.id && isBoardPane(p, targetTab.label),
    );
    if (existingBoards.length >= 2) {
      process.stdout.write(
        `${JSON.stringify({ ok: true, reused: true, mode: "dual", window_id: targetWin.id, panes: existingBoards.map((p) => p.id), tab_index: targetTab.index })}\n`,
      );
      return;
    }

    const rightSplit = await runPebrelJsonAsync(
      cli,
      ["ctl", "split", "--window", String(targetWin.id), "--pane", String(callerPane.id), "--direction", "right"],
      5000,
    );
    const rolesPaneId = rightSplit.data?.result?.action?.pane_id;
    if (!rightSplit.ok || rolesPaneId == null) {
      process.stdout.write(`${JSON.stringify({ ok: false, error: rightSplit.error || "right split failed" })}\n`);
      process.exit(1);
    }
    await runPebrelJsonAsync(
      cli,
      ["pane", "resize", String(rolesPaneId), String(opts.ratio), "--window", String(targetWin.id)],
      3000,
    );

    const downSplit = await runPebrelJsonAsync(
      cli,
      ["ctl", "split", "--window", String(targetWin.id), "--pane", String(rolesPaneId), "--direction", "down"],
      5000,
    );
    const poolPaneId = downSplit.data?.result?.action?.pane_id;
    if (!downSplit.ok || poolPaneId == null) {
      process.stdout.write(`${JSON.stringify({ ok: false, error: downSplit.error || "down split failed" })}\n`);
      process.exit(1);
    }

    const rolesCmd = ["node", quoteShellArg(scriptPath), ...rolesArgs.map(quoteShellArg)].join(" ");
    const poolCmd = ["node", quoteShellArg(scriptPath), ...poolArgs.map(quoteShellArg)].join(" ");
    await runPebrelJsonAsync(cli, ["pane", "send", String(rolesPaneId), rolesCmd, "--window", String(targetWin.id)], 4000);
    await runPebrelJsonAsync(cli, ["pane", "send", String(poolPaneId), poolCmd, "--window", String(targetWin.id)], 4000);

    let focusedBack = false;
    if (opts.focusBack) {
      const focusRes = await runPebrelJsonAsync(
        cli,
        ["ctl", "focus", "--window", String(targetWin.id), "--pane", String(callerPane.id)],
        3000,
      );
      focusedBack = Boolean(focusRes.ok);
    }
    process.stdout.write(
      `${JSON.stringify({
        ok: true,
        reused: false,
        mode: "dual",
        window_id: targetWin.id,
        roles_pane_id: rolesPaneId,
        pool_pane_id: poolPaneId,
        caller_pane_id: callerPane.id,
        ratio: opts.ratio,
        focused_back: focusedBack,
      })}\n`,
    );
    return;
  }

  if (opts.launch === "split") {
    if (!callerPane || !targetTab) {
      process.stdout.write(`${JSON.stringify({ ok: false, error: "no caller pane found for split" })}\n`);
      process.exit(1);
    }
    // Deduplicate: reuse existing board pane in the same coordinator tab
    const existingBoard = (targetTab.panes || []).find(
      (p) => p.id !== callerPane.id && isBoardPane(p, targetTab.label),
    );
    if (existingBoard) {
      process.stdout.write(
        `${JSON.stringify({ ok: true, reused: true, mode: "split", window_id: targetWin.id, pane_id: existingBoard.id, tab_index: targetTab.index })}\n`,
      );
      return;
    }

    const splitRes = await runPebrelJsonAsync(
      cli,
      ["ctl", "split", "--window", String(targetWin.id), "--pane", String(callerPane.id), "--direction", "right"],
      5000,
    );
    if (!splitRes.ok) {
      process.stdout.write(`${JSON.stringify({ ok: false, error: splitRes.error || "split failed" })}\n`);
      process.exit(1);
    }
    const newPaneId = splitRes.data?.result?.action?.pane_id;
    if (newPaneId == null) {
      process.stdout.write(`${JSON.stringify({ ok: false, error: "split returned no pane_id" })}\n`);
      process.exit(1);
    }

    await runPebrelJsonAsync(
      cli,
      ["pane", "resize", String(newPaneId), String(opts.ratio), "--window", String(targetWin.id)],
      3000,
    );

    const cmd = ["node", quoteShellArg(scriptPath), ...forwardArgs.map(quoteShellArg)].join(" ");
    const sendRes = await runPebrelJsonAsync(
      cli,
      ["pane", "send", String(newPaneId), cmd, "--window", String(targetWin.id)],
      4000,
    );

    let focusedBack = false;
    if (opts.focusBack) {
      const focusRes = await runPebrelJsonAsync(
        cli,
        ["ctl", "focus", "--window", String(targetWin.id), "--pane", String(callerPane.id)],
        3000,
      );
      focusedBack = Boolean(focusRes.ok);
    }

    process.stdout.write(
      `${JSON.stringify({
        ok: Boolean(sendRes.ok),
        reused: false,
        mode: "split",
        window_id: targetWin.id,
        pane_id: newPaneId,
        caller_pane_id: callerPane.id,
        ratio: opts.ratio,
        focused_back: focusedBack,
      })}\n`,
    );
    return;
  }

  // Standalone Tab mode (`--launch tab`)
  const targetCwd = opts.cwd || opts.projectFilter || callerPane?.cwd || process.cwd();
  const tabSuffix = opts.groupMode === "roles" ? "团队" : opts.groupMode === "pool" ? "任务池" : "board";
  const tabTitle = opts.taskFilter ? `${shortTaskSlug(opts.taskFilter)}/${tabSuffix}` : `agent/${tabSuffix}`;
  const tabRes = await runPebrelJsonAsync(
    cli,
    [
      "tab",
      "new",
      "--window",
      String(targetWin.id),
      "--cwd",
      targetCwd,
      "--command",
      "node",
      scriptPath,
      ...forwardArgs,
    ],
    6000,
  );
  if (!tabRes.ok) {
    process.stdout.write(`${JSON.stringify({ ok: false, error: tabRes.error || "tab new failed" })}\n`);
    process.exit(1);
  }
  const newPaneId = tabRes.data?.result?.action?.pane_id;
  const tabObj = tabRes.data?.result?.snapshot?.windows
    ?.find((w) => w.id === targetWin.id)
    ?.tabs?.find((t) => (t.panes || []).some((p) => p.id === newPaneId));

  if (tabObj != null) {
    await runPebrelJsonAsync(
      cli,
      ["tab", "rename", String(tabObj.index), tabTitle, "--window", String(targetWin.id)],
      3000,
    );
  }
  process.stdout.write(
    `${JSON.stringify({
      ok: true,
      reused: false,
      mode: "tab",
      window_id: targetWin.id,
      tab_index: tabObj?.index ?? null,
      pane_id: newPaneId ?? null,
      title: tabTitle,
    })}\n`,
  );
}

function printHelp() {
  process.stdout.write(
    [
      "Pebrel Multi-Agent Task & Collaboration Board",
      "",
      "Usage: node agent-board.mjs [options]",
      "",
      "Options:",
      "  --launch <dual|split|tab> Launch dual right panes (top=Team Roles, bottom=Task Pool),",
      "                       single right split (default 36%, auto-dedup), or standalone tab",
      "  --ratio <0.15-0.70>  Right split ratio for --launch split (default: 0.36)",
      "  --no-focus-back      Do not return focus to caller pane after --launch split",
      "  --cwd <dir>          Working directory for --launch tab",
      "  --task <id>          Pin board to a single task ID (strict task focus)",
      "  --project <dir>      Filter tasks and agents to a specific project directory",
      "  --bus <dir>          .agent-bus directory (repeatable; auto-discovered if omitted)",
      "  --view <mode>        Initial view: roles (团队角色) | pool (任务池) | tasks (default) | projects | all",
      "  --show-solo          Show ungrouped/solo agents under Tasks view",
      "  --window <id>        Filter to a specific Pebrel window ID",
      "  --poll-ms <ms>       Pane output preview refresh interval (default: 1500)",
      "  --lines <n>          Lines fetched per pane read (default: 60)",
      "  --once               Render a single frame and exit",
      "  --cli <path>         Override pebrel executable path",
      "  -h, --help           Show this help",
      "",
    ].join("\n"),
  );
}

async function runMain() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    return;
  }

  const cli = resolvePebrelCli(opts.cli);
  const selfPaneId = process.env.PEBREL_PANE_ID || process.env.NEBULA_PANE_ID || null;

  if (opts.launch) {
    await launchBoardInPebrel(opts, cli, selfPaneId);
    return;
  }

  const state = {
    revision: null,
    snapshot: null,
    entries: [],
    busDirs: [],
    busTasks: [],
    model: { tasks: [], ungroupedPanes: [], projectGroups: [] },
    groupMode: opts.groupMode,
    taskFilter: opts.taskFilter,
    projectFilter: opts.projectFilter,
    showUngrouped: opts.showUngrouped,
    collapsedGroups: new Set(),
    selectedIndex: 0,
    selectedRowId: null,
    detailMode: "output",
    detailScroll: 0,
    detailCollapsed: !opts.once,
    poolLayout: "tree",
    includeAll: opts.includeAll,
    outputs: new Map(),
    stateSince: new Map(),
    prevStates: new Map(),
    events: [],
    spinnerTick: 0,
    streamStatus: opts.once ? "snapshot" : "connecting",
    errorBanner: null,
    flashMessage: null,
  };

  function pushEvent(text) {
    state.events.push(`${formatClock()} ${text}`);
    if (state.events.length > 60) state.events.shift();
  }

  let lastBusScanMs = 0;
  function rebuildModel(forceBusScan = false) {
    const now = Date.now();
    if (forceBusScan || now - lastBusScanMs >= 2500 || !state.busTasks) {
      lastBusScanMs = now;
      state.busDirs = discoverBusDirs(opts.busDirs, opts.projectFilter, state.entries);
      state.busTasks = scanAgentBusDirs(state.busDirs);
      state.teams = scanTeamRosters(state.busDirs);
    }
    state.model = buildTaskGroups(state.busTasks, state.entries, {
      taskFilter: state.taskFilter,
      projectFilter: state.projectFilter,
    });

    const navRows = buildNavRows(state.model, state);
    if (state.selectedRowId) {
      const idx = navRows.findIndex((r) => r.rowId === state.selectedRowId);
      if (idx >= 0) {
        state.selectedIndex = idx;
      } else {
        state.selectedIndex = Math.min(state.selectedIndex, Math.max(0, navRows.length - 1));
        state.selectedRowId = navRows[state.selectedIndex]?.rowId ?? null;
      }
    } else if (navRows.length > 0) {
      state.selectedIndex = 0;
      state.selectedRowId = navRows[0].rowId;
    }
  }

  function applySnapshot(snapshot) {
    if (!snapshot) return;
    state.snapshot = snapshot;
    if (typeof snapshot.revision === "number") state.revision = snapshot.revision;

    const now = Date.now();
    const nextEntries = extractPanesFromSnapshot(snapshot, {
      windowFilter: opts.windowFilter,
      selfPaneId,
      includeAll: state.includeAll,
    });

    const liveKeys = new Set();
    for (const entry of nextEntries) {
      liveKeys.add(entry.key);
      const prev = state.prevStates.get(entry.key);
      if (!prev) {
        state.stateSince.set(entry.key, now);
        state.prevStates.set(entry.key, entry.taskState);
      } else if (prev !== entry.taskState) {
        state.stateSince.set(entry.key, now);
        state.prevStates.set(entry.key, entry.taskState);
        pushEvent(`[${entry.displayTitle}] ${prev} → ${entry.taskState}`);
      }
    }

    for (const oldKey of Array.from(state.prevStates.keys())) {
      if (!liveKeys.has(oldKey)) {
        state.prevStates.delete(oldKey);
        state.stateSince.delete(oldKey);
        state.outputs.delete(oldKey);
      }
    }

    state.entries = nextEntries;
    rebuildModel();
  }

  async function fetchSnapshotOnce() {
    const res = await runPebrelJsonAsync(cli, ["ctl", "snapshot"], 4000);
    if (res.ok && res.data?.result) {
      state.errorBanner = null;
      applySnapshot(res.data.result);
      return true;
    }
    state.errorBanner = `pebrel ctl snapshot failed: ${res.error || "unknown error"}`;
    rebuildModel();
    return false;
  }

  let pollingOutputs = false;
  async function pollPaneOutputs(pollOpts = {}) {
    if (pollingOutputs) return;
    pollingOutputs = true;
    try {
      rebuildModel(Boolean(pollOpts.forceBusScan));
      // Skip expensive pane-read subprocesses when viewing non-live detail tabs
      if (!pollOpts.forceRead && state.detailMode !== "output") return;

      const navRows = buildNavRows(state.model, state);
      const selRow = navRows[state.selectedIndex];
      const targets = new Map();
      const addTarget = (p) => {
        if (p && !targets.has(p.key)) targets.set(p.key, p);
      };

      if (selRow?.pane) addTarget(selRow.pane);
      if (!pollOpts.selectedOnly && selRow?.rowType === "task-header") {
        for (const w of selRow.task.workers) {
          if (w.pane && (w.effectiveState === "running" || w.effectiveState === "attention" || !state.outputs.has(w.pane.key))) {
            addTarget(w.pane);
          }
        }
      }

      const maxReads = pollOpts.selectedOnly ? 1 : 3;
      const list = Array.from(targets.values()).slice(0, maxReads);
      await Promise.all(
        list.map(async (entry) => {
          const res = await runPebrelJsonAsync(
            cli,
            [
              "pane",
              "read",
              String(entry.paneId),
              "--window",
              String(entry.windowId),
              "--lines",
              String(opts.readLines),
            ],
            2500,
          );
          if (res.ok && typeof res.data?.result?.text === "string") {
            state.outputs.set(entry.key, cleanTerminalLines(res.data.result.text));
          }
        }),
      );
    } finally {
      pollingOutputs = false;
    }
  }

  if (opts.once) {
    await fetchSnapshotOnce();
    await pollPaneOutputs();
    const frame = renderBoardFrame(state, {
      cols: process.stdout.columns || 120,
      rows: process.stdout.rows || 34,
      color: Boolean(process.stdout.isTTY),
    });
    process.stdout.write(`${frame}\n`);
    return;
  }

  // Interactive TUI mode
  let subscribeChild = null;
  let reconnectTimer = null;
  let pollTimer = null;
  let spinnerTimer = null;
  let flashTimer = null;
  let shuttingDown = false;
  let renderPending = false;

  function setFlash(msg) {
    state.flashMessage = msg;
    if (flashTimer) clearTimeout(flashTimer);
    flashTimer = setTimeout(() => {
      state.flashMessage = null;
      scheduleRender();
    }, 2500);
    scheduleRender();
  }

  let renderTimer = null;
  let lastRenderAt = 0;
  let selectPollTimer = null;

  function renderNow() {
    renderPending = false;
    renderTimer = null;
    if (shuttingDown) return;
    lastRenderAt = Date.now();
    const frame = renderBoardFrame(state, {
      cols: process.stdout.columns || 120,
      rows: process.stdout.rows || 34,
      color: true,
    });
    process.stdout.write(`${ANSI.clearHome}${frame}`);
  }

  function scheduleRender(immediate = false) {
    if (shuttingDown) return;
    if (immediate) {
      if (renderTimer) { clearTimeout(renderTimer); renderTimer = null; }
      renderPending = true;
      setImmediate(renderNow);
      return;
    }
    if (renderPending) return;
    renderPending = true;
    const elapsed = Date.now() - lastRenderAt;
    const wait = elapsed >= 100 ? 0 : 100 - elapsed;
    if (wait === 0) setImmediate(renderNow);
    else renderTimer = setTimeout(renderNow, wait);
  }

  function triggerSelectedPollDebounced() {
    if (selectPollTimer) clearTimeout(selectPollTimer);
    selectPollTimer = setTimeout(() => {
      selectPollTimer = null;
      pollPaneOutputs({ selectedOnly: true }).then(() => scheduleRender());
    }, 150);
  }

  function startSubscribe() {
    if (shuttingDown) return;
    state.streamStatus = "connecting";
    scheduleRender();
    const since = state.revision != null ? String(state.revision) : "0";
    try {
      subscribeChild = spawn(cli, ["ctl", "subscribe", "--since", since], {
        stdio: ["ignore", "pipe", "pipe"],
        windowsHide: true,
      });
    } catch (error) {
      state.streamStatus = "disconnected";
      state.errorBanner = `subscribe spawn failed: ${error.message}`;
      scheduleReconnect();
      return;
    }

    const rl = readline.createInterface({ input: subscribeChild.stdout });
    rl.on("line", (line) => {
      const trimmed = line.trim();
      if (!trimmed) return;
      try {
        const frame = JSON.parse(trimmed);
        if (frame.ok === true && frame.result?.subscribed) {
          state.streamStatus = "live";
          state.errorBanner = null;
          scheduleRender();
        } else if (frame.event === "runtime.snapshot" && frame.data) {
          state.streamStatus = "live";
          state.errorBanner = null;
          applySnapshot(frame.data);
          scheduleRender();
        }
      } catch {}
    });

    subscribeChild.on("close", () => {
      subscribeChild = null;
      if (shuttingDown) return;
      state.streamStatus = "reconnecting";
      scheduleRender();
      scheduleReconnect();
    });

    subscribeChild.on("error", (error) => {
      subscribeChild = null;
      if (shuttingDown) return;
      state.streamStatus = "error";
      state.errorBanner = error.message;
      scheduleRender();
      scheduleReconnect();
    });
  }

  function scheduleReconnect() {
    if (shuttingDown || reconnectTimer) return;
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      fetchSnapshotOnce().then(() => {
        scheduleRender();
        startSubscribe();
      });
    }, 2000);
  }

  function cleanup() {
    if (shuttingDown) return;
    shuttingDown = true;
    if (reconnectTimer) clearTimeout(reconnectTimer);
    if (pollTimer) clearInterval(pollTimer);
    if (spinnerTimer) clearInterval(spinnerTimer);
    if (flashTimer) clearTimeout(flashTimer);
    if (subscribeChild) {
      try { subscribeChild.kill(); } catch {}
    }
    if (process.stdin.isTTY) {
      try { process.stdin.setRawMode(false); } catch {}
      process.stdin.pause();
    }
    process.stdout.write(`${ANSI.cursorShow}${ANSI.altScreenOff}`);
  }

  process.on("SIGINT", () => { cleanup(); process.exit(0); });
  process.on("SIGTERM", () => { cleanup(); process.exit(0); });
  process.on("exit", cleanup);

  const viewTag = opts.groupMode && opts.groupMode !== "tasks" ? `${opts.groupMode}:` : "";
  const oscTitle = opts.taskFilter
    ? `agent-board:${viewTag}${shortTaskSlug(opts.taskFilter)}`
    : `agent-board${viewTag ? `:${opts.groupMode}` : ""}`;
  process.stdout.write(`${ESC}]0;${oscTitle}\x07${ANSI.altScreenOn}${ANSI.cursorHide}${ANSI.clearHome}`);
  if (process.stdin.isTTY) {
    readline.emitKeypressEvents(process.stdin);
    process.stdin.setRawMode(true);
    process.stdin.resume();
    process.stdin.on("keypress", async (str, key) => {
      if (shuttingDown) return;

      // Modal input capture for Direct Client-to-Agent Intake (`i`)
      if (state.intakeModal?.open) {
        if (key?.name === "escape" || (key?.ctrl && key.name === "c")) {
          state.intakeModal = null;
          setFlash("已取消直投需求");
          return;
        }
        if (key?.name === "tab") {
          const n = (state.intakeModal.targets || []).length;
          if (n > 0) {
            state.intakeModal.targetIndex = ((state.intakeModal.targetIndex || 0) + (key.shift ? n - 1 : 1)) % n;
            const t = state.intakeModal.targets[state.intakeModal.targetIndex];
            setFlash(`切换接收人: ${t.label} (pane ${t.paneId})`);
          }
          return;
        }
        if (key?.ctrl && key.name === "u") {
          state.intakeModal.text = "";
          scheduleRender(true);
          return;
        }
        if (key?.name === "return") {
          const targets = state.intakeModal.targets || [];
          const chosen = targets[state.intakeModal.targetIndex || 0] || null;
          const res = dispatchInboxToTarget({
            task: state.intakeModal.task,
            target: chosen,
            text: state.intakeModal.text,
          });
          if (res.ok) {
            state.intakeModal = null;
          }
          setFlash(res.message || (res.ok ? "已发送" : "发送失败"));
          return;
        }
        if (key?.name === "backspace") {
          const chars = Array.from(state.intakeModal.text || "");
          chars.pop();
          state.intakeModal.text = chars.join("");
          scheduleRender(true);
          return;
        }
        if (str && !key?.ctrl && !key?.meta && str !== "\r" && str !== "\n" && str !== "\t") {
          state.intakeModal.text = `${state.intakeModal.text || ""}${str}`;
          scheduleRender(true);
          return;
        }
        return;
      }

      if (key?.ctrl && key.name === "c") {
        cleanup();
        process.exit(0);
      }

      if (key?.name !== "escape") {
        state.lastEscExitAt = 0;
      }

      const navRows = buildNavRows(state.model, state);
      const curRow = navRows[state.selectedIndex];

      if (key?.name === "up" || str === "k") {
        if (navRows.length > 0) {
          state.selectedIndex = (state.selectedIndex - 1 + navRows.length) % navRows.length;
          state.selectedRowId = navRows[state.selectedIndex].rowId;
          state.detailScroll = 0;
          state.approvalBtnIdx = null;
          scheduleRender(true);
          triggerSelectedPollDebounced();
        }
        return;
      }
      if (key?.name === "down" || str === "j") {
        if (navRows.length > 0) {
          state.selectedIndex = (state.selectedIndex + 1) % navRows.length;
          state.selectedRowId = navRows[state.selectedIndex].rowId;
          state.detailScroll = 0;
          state.approvalBtnIdx = null;
          scheduleRender(true);
          triggerSelectedPollDebounced();
        }
        return;
      }
      if (key?.name === "pageup" || str === "[") {
        state.detailScroll = Math.max(0, (state.detailScroll || 0) - 6);
        scheduleRender(true);
        return;
      }
      if (key?.name === "pagedown" || str === "]") {
        state.detailScroll = (state.detailScroll || 0) + 6;
        scheduleRender(true);
        return;
      }
      if (key?.name === "left" || key?.name === "right") {
        // Unified left/right primary view tab switching: roles <-> pool <-> approvals
        const primaryTabs = ["roles", "pool", "approvals"];
        const curPos = primaryTabs.indexOf(state.groupMode);
        const delta = key.name === "right" ? 1 : -1;
        const nextPos = curPos >= 0 ? (curPos + delta + primaryTabs.length) % primaryTabs.length : 0;
        if (state.groupMode !== "approvals" && primaryTabs[nextPos] === "approvals") {
          state.prevGroupMode = state.groupMode;
        }
        state.groupMode = primaryTabs[nextPos];
        state.selectedIndex = 0;
        state.selectedRowId = null;
        state.detailScroll = 0;
        state.approvalBtnIdx = null;
        if (state.groupMode === "approvals") {
          await pollPaneOutputs({ forceBusScan: true, forceRead: false });
        }
        rebuildModel();
        scheduleRender(true);
        return;
      }
      if (str === " ") {
        const gKey = curRow?.groupKey;
        if (gKey) {
          if (state.collapsedGroups.has(gKey)) state.collapsedGroups.delete(gKey);
          else state.collapsedGroups.add(gKey);
          scheduleRender();
        } else {
          state.detailCollapsed = !state.detailCollapsed;
          setFlash(state.detailCollapsed ? "已收起详情区（按 Space 展开）" : "已展开详情区");
        }
        return;
      }
      if (key?.name === "tab" && key?.shift && state.groupMode === "pool") {
        state.poolLayout = (state.poolLayout || "tree") === "tree" ? "list" : "tree";
        state.selectedIndex = 0;
        state.selectedRowId = null;
        setFlash(state.poolLayout === "tree" ? "任务池视图: 嵌套依赖树" : "任务池视图: 平铺列表");
        return;
      }
      if (key?.name === "tab" && state.groupMode === "approvals" && curRow?.rowType === "pending-approval") {
        const btns = getApprovalActionButtons(curRow.approval);
        const curBtn = state.approvalBtnIdx != null ? Number(state.approvalBtnIdx) : defaultApprovalBtnIndex(curRow.approval);
        state.approvalBtnIdx = (curBtn + (key.shift ? btns.length - 1 : 1)) % btns.length;
        scheduleRender(true);
        return;
      }
      const nextDetailMode = applyDetailKey({ name: key?.name, str }, state.detailMode);
      if (nextDetailMode) {
        state.detailCollapsed = false;
        state.detailMode = nextDetailMode;
        state.detailScroll = 0;
        scheduleRender(true);
        return;
      }
      if (str === "i" || str === "I") {
        const activeTask = curRow?.task || state.model?.tasks?.[0] || null;
        if (!activeTask?.dir) {
          setFlash("未找到活跃任务目录，无法打开直投需求");
          return;
        }
        const targets = listIntakeTargets(activeTask);
        // Default to currently highlighted worker if it's in targets, otherwise PM (index 0)
        let defaultIdx = 0;
        if (curRow?.pane?.paneId != null) {
          const foundIdx = targets.findIndex((t) => Number(t.paneId) === Number(curRow.pane.paneId));
          if (foundIdx >= 0) defaultIdx = foundIdx;
        }
        state.intakeModal = {
          open: true,
          task: activeTask,
          targets,
          targetIndex: defaultIdx,
          text: "",
        };
        const curT = targets[defaultIdx];
        setFlash(curT ? `直投给 ${curT.label}（Tab 换人，可拖入文件，Enter 发送）` : "已打开直投输入框");
        return;
      }
      if (str === "x" || str === "X" || str === "!") {
        if (state.groupMode !== "approvals") {
          state.prevGroupMode = state.groupMode;
          state.groupMode = "approvals";
          state.selectedIndex = 0;
          state.selectedRowId = null;
          state.detailScroll = 0;
          await pollPaneOutputs({ forceBusScan: true, forceRead: false });
          rebuildModel();
          const cnt = collectAllPendingApprovals(state.model, state.entries).length;
          setFlash(cnt > 0 ? `进入待审批控制台 (${cnt} 项待处理)` : "当前无待审批项");
        } else {
          state.groupMode = state.prevGroupMode || "roles";
          state.selectedIndex = 0;
          state.selectedRowId = null;
          rebuildModel();
          setFlash(`返回: ${GROUP_LABELS[state.groupMode]}`);
        }
        return;
      }
      if (key?.name === "escape") {
        if (state.groupMode === "approvals") {
          state.lastEscExitAt = 0;
          state.groupMode = state.prevGroupMode || "roles";
          state.selectedIndex = 0;
          state.selectedRowId = null;
          rebuildModel();
          setFlash(`返回: ${GROUP_LABELS[state.groupMode]}`);
          return;
        }
        const nowMs = Date.now();
        if (state.lastEscExitAt && nowMs - state.lastEscExitAt <= 1500) {
          cleanup();
          process.exit(0);
        }
        state.lastEscExitAt = nowMs;
        setFlash("再按一次 Esc 退出看板");
        return;
      }
      const activePendingApproval = (() => {
        if (curRow?.rowType === "pending-approval") return curRow.approval;
        const pid = curRow?.pane?.paneId ?? curRow?.member?.paneId ?? curRow?.member?.assignedPane ?? null;
        if (pid == null) return null;
        return collectAllPendingApprovals(state.model, state.entries).find((a) => Number(a.pane_id) === Number(pid)) || null;
      })();
      if (activePendingApproval) {
        const apAction =
          str === "y" || str === "Y"
            ? "allow"
            : str === "n" || str === "N"
              ? "deny"
              : str === "o" || str === "O"
                ? "expand"
                : str === "d" || str === "D"
                  ? "dismiss"
                  : null;
        if (apAction) {
          const res = executeHumanApprovalAction(activePendingApproval, apAction);
          await pollPaneOutputs({ forceBusScan: true, forceRead: false });
          rebuildModel();
          const remaining = collectAllPendingApprovals(state.model, state.entries).length;
          if (state.groupMode === "approvals") {
            if (remaining === 0 && apAction !== "expand") {
              state.groupMode = state.prevGroupMode || "roles";
              state.selectedIndex = 0;
              state.selectedRowId = null;
              rebuildModel();
            } else {
              state.selectedIndex = Math.min(state.selectedIndex, Math.max(0, remaining - 1));
            }
          }
          setFlash(res.message || (res.ok ? "操作完成" : "操作失败"));
          return;
        }
      }
      if (str === "t" || str === "T") {
        state.groupMode = "roles";
        state.selectedIndex = 0;
        state.selectedRowId = null;
        rebuildModel();
        setFlash(`View: ${GROUP_LABELS.roles}`);
        return;
      }
      if (str === "p" || str === "P") {
        state.groupMode = "pool";
        state.selectedIndex = 0;
        state.selectedRowId = null;
        rebuildModel();
        setFlash(`View: ${GROUP_LABELS.pool}`);
        return;
      }
      if (str === "g" || str === "G") {
        const curIdx = GROUP_MODES.indexOf(state.groupMode);
        state.groupMode = GROUP_MODES[(curIdx + 1) % GROUP_MODES.length];
        state.selectedIndex = 0;
        state.selectedRowId = null;
        rebuildModel();
        setFlash(`View: ${GROUP_LABELS[state.groupMode]}`);
        return;
      }
      if (str === "u" || str === "U") {
        state.showUngrouped = !state.showUngrouped;
        rebuildModel();
        setFlash(state.showUngrouped ? "Showing solo/ungrouped agents" : "Hiding solo/ungrouped agents");
        return;
      }
      if (key?.name === "return" && state.groupMode === "approvals" && curRow?.rowType === "pending-approval") {
        const btns = getApprovalActionButtons(curRow.approval);
        const idx = state.approvalBtnIdx != null ? Number(state.approvalBtnIdx) : defaultApprovalBtnIndex(curRow.approval);
        const chosenBtn = btns[Math.max(0, Math.min(btns.length - 1, idx))] || btns[0];
        if (chosenBtn.id === "focus") {
          const pane = curRow.pane;
          if (pane) {
            const res = await runPebrelJsonAsync(
              cli,
              ["ctl", "focus", "--window", String(pane.windowId), "--pane", String(pane.paneId)],
              3000,
            );
            setFlash(res.ok ? `已跳转到 ${pane.displayTitle} (pane ${pane.paneId})` : `跳转失败: ${res.error || "unknown"}`);
          }
          return;
        }
        const res = executeHumanApprovalAction(curRow.approval, chosenBtn.id);
        await pollPaneOutputs({ forceBusScan: true, forceRead: false });
        rebuildModel();
        state.approvalBtnIdx = null;
        const remaining = collectAllPendingApprovals(state.model, state.entries).length;
        if (remaining === 0 && chosenBtn.id !== "expand") {
          state.groupMode = state.prevGroupMode || "roles";
          state.selectedIndex = 0;
          state.selectedRowId = null;
          rebuildModel();
        } else {
          state.selectedIndex = Math.min(state.selectedIndex, Math.max(0, remaining - 1));
        }
        setFlash(res.message || (res.ok ? "操作完成" : "操作失败"));
        return;
      }
      if (key?.name === "return" || str === "f" || str === "F") {
        const pane = curRow?.pane;
        if (pane) {
          const res = await runPebrelJsonAsync(
            cli,
            ["ctl", "focus", "--window", String(pane.windowId), "--pane", String(pane.paneId)],
            3000,
          );
          setFlash(res.ok ? `Focused ${pane.displayTitle} (pane ${pane.paneId})` : `Focus failed: ${res.error || "unknown"}`);
        } else if (curRow?.groupKey) {
          // Enter on a group header folds/unfolds it
          if (state.collapsedGroups.has(curRow.groupKey)) state.collapsedGroups.delete(curRow.groupKey);
          else state.collapsedGroups.add(curRow.groupKey);
          scheduleRender();
        }
        return;
      }
      if (str === "r" || str === "R") {
        await fetchSnapshotOnce();
        await pollPaneOutputs({ forceBusScan: true, forceRead: true });
        setFlash("Refreshed tasks, panes, and outputs");
      }
    });
  }

  process.stdout.on("resize", scheduleRender);

  await fetchSnapshotOnce();
  await pollPaneOutputs();
  renderNow();
  startSubscribe();

  pollTimer = setInterval(async () => {
    await pollPaneOutputs();
    scheduleRender();
  }, opts.pollMs);

  spinnerTimer = setInterval(() => {
    const hasRunning =
      state.entries.some((e) => e.taskState === "running") ||
      state.model.tasks.some((t) => t.effectiveState === "running");
    if (hasRunning) {
      state.spinnerTick = (state.spinnerTick + 1) % SPINNER_FRAMES.length;
      scheduleRender();
    }
  }, 140);
}

const isMain =
  process.argv[1] &&
  path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isMain) {
  runMain().catch((error) => {
    process.stderr.write(`agent-board error: ${error?.stack || error}\n`);
    process.exit(1);
  });
}
