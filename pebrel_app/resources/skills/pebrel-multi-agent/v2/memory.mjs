#!/usr/bin/env node
// V2 memory layer (pure functions + MEMORY.md file I/O, no SQLite access):
// skeleton validation/atomic write, CJK-bigram tokenizer, trigger matching,
// brief-head signal extraction, report candidate parsing and the <=200-char
// formatter for explicit memory matching and job claims.
// Zero external dependencies — only node: builtins.

import fs from "node:fs";
import path from "node:path";

export const MEMORY_MATCH_TOOL = {
  name: "memory_match",
  description: "Find relevant active team memories on demand without recording hits.",
  inputSchema: { type: "object", properties: {
    role: { type: "string" }, title: { type: "string" }, query: { type: "string" },
    brief_path: { type: "string" }, file_paths: { type: "array", items: { type: "string" } },
    commands: { type: "array", items: { type: "string" } }, limit: { type: "integer", minimum: 1 },
  } },
};

export const MAX_SKELETON_LINES = 80;
export const MAX_SKELETON_BYTES = 6144;
export const MAX_TOKENS = 256;
export const MAX_QUERY_TOKENS = 32;
export const MAX_INJECTION_CHARS = 200;

const FTS_STOPWORDS = new Set(["and", "or", "not", "near"]);

const SECRET_PATTERNS = [
  { name: "bearer_token", re: /Bearer\s+[A-Za-z0-9._-]{20,}/ },
  { name: "api_key", re: /\b(?:sk-[A-Za-z0-9]{20,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16})\b/ },
  { name: "private_key", re: /-----BEGIN [A-Z ]+ PRIVATE KEY-----/ },
];

function cpLen(value) {
  return Array.from(String(value ?? "")).length;
}

function memoryFileError(code, extra = {}) {
  return Object.assign(new Error(code), { code, status: 400 }, extra);
}

function nowIso() {
  return new Date().toISOString();
}

// ---------------- Skeleton (MEMORY.md) ----------------

export function skeletonPath(busDir) {
  return path.join(String(busDir), "memory", "MEMORY.md");
}

export function countSkeletonLines(content) {
  const text = String(content ?? "");
  if (!text) return 0;
  const lines = text.split(/\r?\n/);
  if (lines.length > 1 && lines[lines.length - 1] === "") lines.pop();
  return lines.length;
}

export function detectSecrets(text, extraSecrets = []) {
  const value = String(text ?? "");
  if (!value) return null;
  for (const { name, re } of SECRET_PATTERNS) {
    if (re.test(value)) return name;
  }
  const candidates = Array.isArray(extraSecrets) ? extraSecrets : [];
  for (const raw of candidates) {
    const secret = String(raw ?? "").trim();
    if (secret.length >= 8 && value.includes(secret)) return "daemon_token";
  }
  return null;
}

// MEMORY.md is UTF-8 without BOM (spec §1.1). Strip a leading BOM so the
// validated text and the on-disk bytes are always the same source.
function stripBom(value) {
  return String(value ?? "").replace(/^\uFEFF/, "");
}

export function validateSkeleton(content, { secrets = [] } = {}) {
  const text = stripBom(content);
  const line_count = countSkeletonLines(text);
  if (line_count > MAX_SKELETON_LINES) {
    return { ok: false, error: "skeleton_line_limit_exceeded", line_count, max_lines: MAX_SKELETON_LINES };
  }
  const byte_length = Buffer.byteLength(text, "utf8");
  if (byte_length > MAX_SKELETON_BYTES) {
    return { ok: false, error: "skeleton_byte_limit_exceeded", byte_length, max_bytes: MAX_SKELETON_BYTES };
  }
  const secret = detectSecrets(text, secrets);
  if (secret) return { ok: false, error: "secret_detected", pattern: secret };
  return { ok: true, line_count, byte_length };
}

export function readSkeleton(busDir) {
  const filePath = skeletonPath(busDir);
  let content = null;
  try {
    content = fs.readFileSync(filePath, "utf8");
  } catch {
    content = null;
  }
  const text = content ?? "";
  return {
    path: filePath,
    exists: content != null,
    content: text,
    line_count: countSkeletonLines(text),
    byte_length: Buffer.byteLength(text, "utf8"),
    max_lines: MAX_SKELETON_LINES,
    max_bytes: MAX_SKELETON_BYTES,
  };
}

export function writeSkeletonAtomic(busDir, content, { secrets = [] } = {}) {
  const text = stripBom(content);
  const verdict = validateSkeleton(text, { secrets });
  if (!verdict.ok) {
    const { error, ...details } = verdict;
    throw memoryFileError(error, details);
  }
  const target = skeletonPath(busDir);
  fs.mkdirSync(path.dirname(target), { recursive: true });
  const tmp = `${target}.tmp-${process.pid}-${Date.now().toString(36)}${Math.random().toString(16).slice(2, 8)}`;
  fs.writeFileSync(tmp, text, "utf8");
  fs.renameSync(tmp, target);
  return {
    ok: true,
    path: target,
    line_count: verdict.line_count,
    byte_length: verdict.byte_length,
    updated_at: nowIso(),
  };
}

export function skeletonTemplate(projectName = "project") {
  const name = String(projectName || "project").trim() || "project";
  const stamp = nowIso();
  return [
    "# Project Memory Skeleton",
    `<!-- updated_at: ${stamp} | curated_by: pm | max_lines: ${MAX_SKELETON_LINES} -->`,
    "",
    "## 1. Repo Map",
    `- ${name}: <abs_path> — <核心职责与关键入口路径>`,
    "",
    "## 2. Verified Commands",
    "- Build/Check: `<已实测通过的命令>`",
    "- Unit Test: `<已实测通过的测试命令>`",
    "- Parallel Lock: `node <skill>/scripts/build-lock.mjs --root <repo> -- <heavy_cmd>`",
    "",
    "## 3. Hard Red Lines",
    "- <项目专属不可触碰红线，例如：黑盒测试禁止在项目根 cwd 下运行或触碰共享 .agent-bus>",
    "",
    "## 4. Cross-Cutting Conventions",
    "- <跨所有角色生效的高频约定；具体单模块踩坑勿放此处，写入 SQLite memories 表>",
    "",
  ].join("\n");
}

export function initSkeleton(busDir, projectName = "project") {
  const target = skeletonPath(busDir);
  if (fs.existsSync(target)) {
    const current = readSkeleton(busDir);
    return { ok: true, created: false, path: target, line_count: current.line_count, byte_length: current.byte_length };
  }
  const written = writeSkeletonAtomic(busDir, skeletonTemplate(projectName));
  return { ok: true, created: true, ...written };
}

// ---------------- Tokenizer (ASCII split + CJK bigram) ----------------

export function tokenizeForSearchList(text) {
  const source = String(text ?? "");
  if (!source) return [];
  const spaced = source
    .replace(/\\/g, "/")
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1 $2");
  const lower = spaced.toLowerCase();
  const tokens = [];
  const seen = new Set();
  const push = (token) => {
    const trimmed = token.trim();
    if (!trimmed || seen.has(trimmed)) return;
    seen.add(trimmed);
    tokens.push(trimmed);
  };

  for (const run of lower.match(/[a-z0-9_.\-/]+/g) || []) {
    if (run.length >= 2 && !FTS_STOPWORDS.has(run)) push(run);
    for (const part of run.split(/[-_./]+/)) {
      if (part.length >= 2 && !FTS_STOPWORDS.has(part)) push(part);
    }
  }

  const cjkRe = /[\u4e00-\u9fff]+/g;
  let match;
  while ((match = cjkRe.exec(lower))) {
    const segment = match[0];
    if (segment.length === 1) {
      push(segment);
    } else {
      for (let i = 0; i + 1 < segment.length; i += 1) push(segment.slice(i, i + 2));
    }
  }

  return tokens.slice(0, MAX_TOKENS);
}

export function tokenizeForSearch(text) {
  return tokenizeForSearchList(text).join(" ");
}

export function buildFtsQuery(query) {
  const tokens = tokenizeForSearchList(query)
    .filter((token) => /^[a-z0-9_\u4e00-\u9fff]+$/.test(token))
    .slice(0, MAX_QUERY_TOKENS);
  return tokens.join(" OR ");
}

// ---------------- Roles & triggers ----------------

export function normalizeRole(raw) {
  const value = String(raw == null ? "" : raw).trim();
  if (!value) return "";
  if (/^(dev|dev-.*|be|fe|backend|frontend|研发|主程)$/i.test(value)) return "dev";
  if (/^(qa|test|测试)$/i.test(value)) return "qa";
  if (/^(pm|产研主管|产品经理)$/i.test(value)) return "pm";
  if (/^(architect|架构专家)$/i.test(value)) return "architect";
  if (/^(designer|ui|ui设计师)$/i.test(value)) return "designer";
  return value.toLowerCase();
}

export function memoryRoleMatches(memoryRole, rawRole) {
  const stored = String(memoryRole == null ? "*" : memoryRole).trim();
  if (!stored || stored === "*") return true;
  const parts = stored.split(",").map((s) => s.trim()).filter(Boolean);
  if (parts.includes("*")) return true;
  const target = normalizeRole(rawRole);
  if (!target) return false;
  return parts.map((s) => normalizeRole(s)).includes(target);
}

export function classifyTrigger(trigger) {
  const raw = String(trigger == null ? "" : trigger).trim();
  if (!raw) return { kind: "", value: "" };
  if (/^path:/i.test(raw)) return { kind: "path", value: raw.slice(5).trim() };
  if (/^cmd:/i.test(raw)) return { kind: "cmd", value: raw.slice(4).trim() };
  if (/^kw:/i.test(raw)) return { kind: "kw", value: raw.slice(3).trim() };
  if (raw.includes("/") || raw.includes("\\") || raw.includes("*")) return { kind: "path", value: raw };
  return { kind: "kw", value: raw };
}

function normalizePathForMatch(value) {
  return String(value ?? "").replace(/\\/g, "/").toLowerCase();
}

function globToRegex(glob) {
  let body = "";
  for (const ch of normalizePathForMatch(glob)) {
    if (ch === "*") body += "[^/]*";
    else if (/[.+^${}()|[\]\\?]/.test(ch)) body += `\\${ch}`;
    else body += ch;
  }
  return new RegExp(`(^|/)${body}$`);
}

export function matchPathTrigger(filePath, pattern) {
  const rawPattern = String(pattern ?? "").trim();
  if (!rawPattern) return false;
  const { kind, value } = classifyTrigger(rawPattern);
  const glob = kind === "path" ? value : rawPattern;
  if (!glob) return false;
  const target = normalizePathForMatch(filePath);
  if (!target) return false;
  try {
    return globToRegex(glob).test(target);
  } catch {
    return false;
  }
}

export function matchTriggerGlob(filePath, triggers = []) {
  for (const raw of Array.isArray(triggers) ? triggers : []) {
    const { kind, value } = classifyTrigger(raw);
    if (kind === "path" && value && matchPathTrigger(filePath, value)) return raw;
  }
  return null;
}

export function matchTriggers({ filePaths = [], text = "", commands = [] } = {}, triggers = []) {
  const paths = (Array.isArray(filePaths) ? filePaths : []).map(String).filter(Boolean);
  const commandText = (Array.isArray(commands) ? commands : []).map(String).filter(Boolean).join("\n");
  const haystack = `${String(text || "")}\n${commandText}`;
  const lowered = haystack.toLowerCase();
  const hayTokens = new Set(tokenizeForSearchList(haystack));
  const pathMatches = [];
  const keywordMatches = [];

  for (const raw of Array.isArray(triggers) ? triggers : []) {
    const { kind, value } = classifyTrigger(raw);
    if (!value) continue;
    if (kind === "path") {
      if (paths.some((filePath) => matchPathTrigger(filePath, value))) pathMatches.push(raw);
      continue;
    }
    if (lowered.includes(value.toLowerCase())) {
      keywordMatches.push(raw);
      continue;
    }
    const needleTokens = tokenizeForSearchList(value);
    if (needleTokens.length > 0 && needleTokens.length <= 4 && needleTokens.every((token) => hayTokens.has(token))) {
      keywordMatches.push(raw);
    }
  }
  return { pathMatches, keywordMatches };
}

// ---------------- Brief head signals ----------------

const PATHISH_RE = /(?:[A-Za-z]:[\\/])?(?:[\w.@+-]+[\\/])+[\w.@*+-]+(?:\.[A-Za-z0-9]{1,12})?/g;
const EXTISH_RE = /\b[\w@+-]+\.(?:mjs|cjs|js|ts|tsx|jsx|json|rs|toml|md|sqlite|lock|ya?ml|ps1|txt|log)\b/gi;
const GLOBISH_RE = /\*[\w.*+-]*\.[A-Za-z0-9]{1,12}\b/g;
const COMMAND_RE = /\b(?:cargo|npm|pnpm|yarn|node|npx|git|pebrel|orch|python|pip|dotnet|go|rustc|make|cmake)\b[^\n`]{0,120}/gi;

function normalizeForCompare(target) {
  let resolved = path.resolve(String(target));
  try {
    resolved = fs.realpathSync.native(resolved);
  } catch {
    // Path may not exist yet (or be a bare drive): keep the resolved form.
  }
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

function isWithinRoots(target, roots) {
  if (!Array.isArray(roots) || roots.length === 0) return false;
  const normalized = normalizeForCompare(target);
  return roots.some((root) => {
    const normalizedRoot = normalizeForCompare(root);
    const prefix = normalizedRoot.endsWith(path.sep) ? normalizedRoot : `${normalizedRoot}${path.sep}`;
    return normalized === normalizedRoot || normalized.startsWith(prefix);
  });
}

export function extractPathsFromText(text) {
  const source = String(text ?? "");
  const found = [];
  const seen = new Set();
  const push = (raw) => {
    const value = normalizePathForMatch(raw).trim();
    if (!value || value.length > 200 || seen.has(value)) return;
    if (!(value.includes("/") || value.includes("*") || /\.[a-z0-9]{1,12}$/.test(value))) return;
    seen.add(value);
    found.push(value);
  };

  for (const match of source.matchAll(/`([^`\n]{1,200})`/g)) push(match[1]);
  for (const match of source.matchAll(PATHISH_RE)) push(match[0]);
  for (const match of source.matchAll(EXTISH_RE)) push(match[0]);
  for (const match of source.matchAll(GLOBISH_RE)) push(match[0]);
  return found.slice(0, 40);
}

export function extractCommandsFromText(text) {
  const source = String(text ?? "");
  const found = [];
  const seen = new Set();
  for (const match of source.matchAll(COMMAND_RE)) {
    const value = match[0].trim();
    if (!value || seen.has(value)) continue;
    seen.add(value);
    found.push(value);
  }
  return found.slice(0, 20);
}

export function extractJobContextSignals(job = {}, allowedRoots = []) {
  const title = String(job.title || "");
  const summary = String(job.summary || "");
  const role = normalizeRole(job.role || "");
  const signals = {
    title,
    role,
    summary,
    briefPath: null,
    headings: [],
    filePaths: [],
    commands: [],
    text: `${title}\n${summary}`,
  };

  const briefPath = job.brief_path ? String(job.brief_path) : "";
  if (briefPath && isWithinRoots(briefPath, allowedRoots)) {
    try {
      const fd = fs.openSync(briefPath, "r");
      try {
        const buffer = Buffer.alloc(2048);
        const bytes = fs.readSync(fd, buffer, 0, 2048, 0);
        signals.briefPath = briefPath;
        signals.text += `\n${buffer.subarray(0, bytes).toString("utf8")}`;
      } finally {
        fs.closeSync(fd);
      }
    } catch {
      signals.briefPath = null;
    }
  }

  for (const match of signals.text.matchAll(/^#{1,3}\s+(.+)$/gm)) {
    signals.headings.push(match[1].trim());
  }
  signals.filePaths = extractPathsFromText(signals.text);
  signals.commands = extractCommandsFromText(signals.text);
  return signals;
}

// ---------------- Injection formatting (<= maxChars codepoints) ----------------

function truncateAtBoundary(text, cap) {
  const chars = Array.from(String(text ?? ""));
  if (chars.length <= cap) return chars.join("");
  const hardLimit = Math.max(1, cap - 1);
  const head = chars.slice(0, hardLimit).join("");
  const boundary = head.match(/^[\s\S]*[，。；、,.;:!?！？)\s]/);
  if (boundary && cpLen(boundary[0].trimEnd()) >= Math.ceil(cap * 0.5)) {
    return `${boundary[0].trimEnd()}…`;
  }
  return `${head}…`;
}

export function formatMemoryInjection(items, { maxChars = MAX_INJECTION_CHARS } = {}) {
  const limit = Math.max(0, Math.floor(Number(maxChars) || MAX_INJECTION_CHARS));
  const list = (Array.isArray(items) ? items : []).filter(Boolean).slice(0, 3);
  if (list.length === 0 || limit < 16) return "";
  const header = "[团队经验]";
  const headerChars = cpLen(header);
  if (headerChars >= limit) return "";

  const overheadPerLine = 4; // "\n<digit>. "
  const totalRuleBudget = limit - headerChars - overheadPerLine * list.length;
  const perCap = list.length === 1 ? totalRuleBudget : Math.min(62, Math.floor(totalRuleBudget / list.length));

  let output = header;
  for (let i = 0; i < list.length; i += 1) {
    const remaining = limit - cpLen(output);
    if (remaining < 18) break;
    const prefix = `\n${i + 1}. `;
    const available = remaining - cpLen(prefix);
    if (available < 10) break;
    const rule = String(list[i].rule || "").replace(/\s+/g, " ").trim();
    if (!rule) break;
    output += prefix + truncateAtBoundary(rule, Math.max(4, Math.min(perCap, available)));
  }

  const chars = Array.from(output);
  return chars.length > limit ? chars.slice(0, limit).join("") : output;
}

// ---------------- Report candidate extraction ----------------

export function extractReportCandidates(reportText) {
  const lines = String(reportText ?? "").split(/\r?\n/);
  const found = [];
  let inSection = false;
  for (const line of lines) {
    const heading = line.match(/^(#{1,6})\s+(.*)$/);
    if (heading) {
      const level = heading[1].length;
      const title = heading[2].trim();
      if (level === 2 && /^(Memory Candidates|经验候选)$/i.test(title)) {
        inSection = true;
      } else if (level <= 2) {
        inSection = false;
      }
      continue;
    }
    if (!inSection) continue;
    const item = line.match(/^\s*[-*]\s+\[([^\]]*)\]\s+(.+)$/);
    if (!item) continue;
    const rule = item[2].trim();
    if (!rule) continue;
    const meta = item[1].trim();
    let role = "*";
    let triggers = [];
    const pipe = meta.indexOf("|");
    if (pipe >= 0) {
      role = meta.slice(0, pipe).trim() || "*";
      triggers = meta
        .slice(pipe + 1)
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean)
        .slice(0, 8);
    } else if (meta) {
      role = meta;
    }
    if (role !== "*") {
      role = role
        .split(",")
        .map((s) => normalizeRole(s))
        .filter(Boolean)
        .join(",") || "*";
    }
    found.push({ role, triggers, rule, title: rule.slice(0, 60) });
    if (found.length >= 3) break;
  }
  return found;
}
