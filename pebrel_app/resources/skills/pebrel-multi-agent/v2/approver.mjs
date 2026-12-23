#!/usr/bin/env node
// V2 Resident Dual-Mode Approval Engine (0 black-window flashes).
// Decision pipeline (P16): member switch -> redline parser (R1~R5) -> MEMORY.md guard
//   -> Fail-Closed request guards -> session allowlist -> approval_mode dispatch:
//     auto-safe: 0ms local closure (no LLM, no child procs)
//     manual   : human queue
//     smart    : enhanced readonly chain -> preauth -> 10-min cache -> HTTP LLM -> human review
// Native Hooks and structured agent permissions share the same policy.

import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { evaluatePreauth, isPathInsideRoot } from "./approval-preauth.mjs";
import { parseCommand } from "./shell-parser.mjs";
import { evaluateRedlines } from "./redlines.mjs";
import { deriveAllowlistPattern, matchSessionAllowlist } from "./allowlist.mjs";
import { APPROVAL_MODES, DEFAULT_POLICY, normalizeApprovalPolicy } from "./orch-config.mjs";

export { APPROVAL_MODES };

function normalizePolicy(input) {
  const src = normalizeApprovalPolicy(input);
  const defaults = DEFAULT_POLICY.approval;
  const p = { ...defaults, ...src };
  p.protected_branches = Array.isArray(p.protected_branches) && p.protected_branches.length
    ? [...p.protected_branches]
    : [...defaults.protected_branches];
  p.protected_cleanup_paths = Array.isArray(p.protected_cleanup_paths)
    ? [...p.protected_cleanup_paths]
    : [...DEFAULT_POLICY.protected_cleanup_paths];
  p.extra_write_roots = Array.isArray(p.extra_write_roots) ? [...p.extra_write_roots] : [];
  p.allow_session_rules_in_manual = p.allow_session_rules_in_manual !== false;
  p.block_all_git_push = p.block_all_git_push !== false;
  p.unattended_mode = p.unattended_mode === true || p.unattended === true;
  return p;
}

function resolveMode(explicit, fileMode, envMode) {
  for (const candidate of [explicit, fileMode, envMode]) {
    if (candidate == null || candidate === "") continue;
    const m = String(candidate).trim().toLowerCase();
    if (!APPROVAL_MODES.has(m)) throw new TypeError(`invalid approval mode: ${candidate}`);
    return m;
  }
  // Backward compatibility: legacy callers that pass no mode keep the pre-P16 smart
  // pipeline. Templates / team.json / daemon opt in to auto-safe explicitly.
  return "smart";
}

// Read-only cmdlets must never gain write/exec powers through a script block, e.g.
// `Where-Object { Remove-Item $_ }`. Hashtable literals (`@{...}`) are exempt.
const SCRIPT_BLOCK_FORBIDDEN = /\b(Set-[A-Za-z]+|Remove-[A-Za-z]+|New-[A-Za-z]+|Start-[A-Za-z]+|Stop-[A-Za-z]+|Invoke-[A-Za-z]+|Clear-[A-Za-z]+|Rename-[A-Za-z]+|Move-[A-Za-z]+|Copy-[A-Za-z]+|Add-[A-Za-z]+|Out-File|iex)\b/i;
const SEGMENT_WRITE_PARAMS = /(^|\s)-(OutFile|Destination)\b/i;

// ---- MEMORY.md write protection (team skeleton is curator-owned) ----
const MEMORY_SKELETON_TARGET_RE = /(?:^|[\\/])memory[\\/]MEMORY\.md$/i;
const MEMORY_SKELETON_REF_RE = /memory[\\/]+MEMORY\.md/i;
const MEMORY_WRITE_KIND_RE = /^(?:file[-_]?write|file[-_]?edit|write|edit|apply[-_]?patch|patch|multi[-_]?edit|notebook[-_]?edit|str_replace)$/i;
const MEMORY_WRITE_TOOL_RE = /^(?:write|edit|multiedit|multi[_-]edit|apply[_-]patch|str_replace_editor|str_replace_based_edit_tool|notebookedit|create_file|write_file|edit_file|delete_file)$/i;
const MEMORY_WRITE_HEAD_RE = /(?:^|[\s;&|("'])(?:Set-Content|Add-Content|Out-File|tee|cp|copy|scp|mv|move|rm|del|erase|Remove-Item|Move-Item|Copy-Item|New-Item|Rename-Item|truncate|dd|install|chmod|touch)\b/i;

function commandWritesMemorySkeleton(command) {
  const cmd = String(command || "");
  if (!cmd) return false;
  if (MEMORY_WRITE_HEAD_RE.test(cmd)) return true;
  if (/\bgit\s+(?:checkout|restore|apply|stash\s+(?:pop|apply))\b/i.test(cmd)) return true;
  const redirect = cmd.match(/>{1,2}\s*("[^"]*"|'[^']*'|[^\s;|&]+)/);
  if (redirect && MEMORY_SKELETON_REF_RE.test(redirect[1])) return true;
  if (/\b(?:sed|perl)\b[^\n]*\s-[a-z]*i/i.test(cmd)) return true;
  return /\b(?:writeFileSync|writeFile|appendFileSync|appendFile|createWriteStream|copyFileSync|renameSync|unlinkSync|rmSync|truncateSync)\b/.test(cmd);
}

export function isMemorySkeletonWrite(req) {
  const target = String(req?.target_path || "").replace(/[\\/]+$/, "");
  const command = String(req?.command || "");
  if (!MEMORY_SKELETON_TARGET_RE.test(target) && !MEMORY_SKELETON_REF_RE.test(command)) return false;
  if (MEMORY_WRITE_KIND_RE.test(String(req?.kind || "").trim())) return true;
  if (MEMORY_WRITE_TOOL_RE.test(String(req?.tool_name || "").trim())) return true;
  return commandWritesMemorySkeleton(command);
}

export function isCuratorActor(req) {
  if (req?.is_pm === true || req?.is_coordinator === true) return true;
  const id = String(req?.member_id || "").trim().toLowerCase();
  if (id === "pm" || id === "lead" || id === "ceo") return true;
  const role = String(req?.member_role || "").trim().toLowerCase();
  return ["pm", "lead", "ceo", "主控", "产研主管", "产品经理"].includes(role);
}

export function evaluateMemorySkeletonWrite(req) {
  if (!isMemorySkeletonWrite(req)) return null;
  if (isCuratorActor(req)) {
    return {
      decision: "allow",
      layer: "L2-memory-skeleton",
      rule: "memory-skeleton-curator",
      risk: "low",
      summary_zh: "pm/lead 写 MEMORY.md 放行",
    };
  }
  return {
    decision: "escalate",
    layer: "L2-memory-skeleton",
    rule: "memory-skeleton-protected",
    risk: "high",
    summary_zh: "MEMORY.md 仅允许 pm/lead 写入，已升级人工确认",
  };
}

export function computeFingerprint(req) {
  const raw = [
    req.member_id || req.pane_id || "",
    req.kind || "command",
    req.tool_name || "",
    (req.command || "").trim(),
    (req.target_path || "").trim(),
  ].join("|");
  return crypto.createHash("sha256").update(raw).digest("hex").slice(0, 16);
}

function stripExe(tok) {
  const s = String(tok || "").replace(/^["']|["']$/g, "").replace(/\\/g, "/").split("/").pop() || "";
  return s.replace(/\.(exe|cmd|bat|ps1)$/i, "").toLowerCase();
}

// Split on &&, ;, | only outside quotes and braces; `@{...}` hashtables and `{ ... }`
// script blocks stay intact. Returns null when quotes/braces are unbalanced.
function splitShellSegments(text) {
  const segments = [];
  let cur = "";
  let quote = null;
  let braceDepth = 0;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (quote) {
      cur += ch;
      if (quote === '"' && ch === "\\" && (text[i + 1] === '"' || text[i + 1] === "\\")) {
        cur += text[i + 1];
        i += 1;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      cur += ch;
      continue;
    }
    if (ch === "{" || ch === "}") {
      braceDepth = Math.max(0, braceDepth + (ch === "{" ? 1 : -1));
      cur += ch;
      continue;
    }
    if (braceDepth === 0) {
      if (ch === "&" && text[i + 1] === "&") {
        segments.push(cur);
        cur = "";
        i += 1;
        continue;
      }
      if (ch === ";" || ch === "|") {
        segments.push(cur);
        cur = "";
        continue;
      }
    }
    cur += ch;
  }
  if (quote || braceDepth > 0) return null;
  segments.push(cur);
  return segments.map((s) => s.trim()).filter(Boolean);
}

function stripHashtableLiterals(text) {
  let out = "";
  for (let i = 0; i < text.length; i += 1) {
    if (text[i] === "@" && text[i + 1] === "{") {
      let depth = 0;
      let j = i + 1;
      for (; j < text.length; j += 1) {
        if (text[j] === "{") depth += 1;
        else if (text[j] === "}") {
          depth -= 1;
          if (depth === 0) break;
        }
      }
      i = j;
      continue;
    }
    out += text[i];
  }
  return out;
}

function hasUnsafeScriptBlock(segment) {
  const blocks = stripHashtableLiterals(segment).match(/\{[^{}]*\}/g);
  if (!blocks) return false;
  return blocks.some((block) => /[;`&]/.test(block) || SCRIPT_BLOCK_FORBIDDEN.test(block));
}

export function isEnhancedSafeReadonlyChain(command, allowedRoots = [], layers = DEFAULT_POLICY.approval_layers) {
  const text = String(command || "").trim();
  if (!text) return false;
  // Disallow redirections, backticks, subshells, single `&` backgrounding, `||`, or `..` traversal
  if (/[<>`]|\$\(|\$\{|\|\||(^|[^&])&([^&]|$)|\r|\n/.test(text)) return false;
  if (/(^|[\\/\s"'])\.\.([\\/]|$|\s)/.test(text)) return false;

  const segments = splitShellSegments(text);
  if (!segments || segments.length === 0) return false;

  for (const seg of segments) {
    if (SEGMENT_WRITE_PARAMS.test(seg)) return false;
    if (hasUnsafeScriptBlock(seg)) return false;
    const tokens = seg.match(/"[^"]*"|'[^']*'|\S+/g) || [];
    if (!tokens.length) continue;
    const head = stripExe(tokens[0]);
    if (!layers.readonly_commands.includes(head)) return false;

    if (head === "cd") {
      if (tokens.length < 2) continue;
      const target = tokens[1].replace(/^["']|["']$/g, "");
      if (allowedRoots.length > 0 && path.isAbsolute(target)) {
        if (!allowedRoots.some((r) => isPathInsideRoot(target, r))) return false;
      }
      continue;
    }
    if (head === "git") {
      if (tokens.some((t) => t === "-c" || t.startsWith("--config-env") || t === "--exec-path")) return false;
      let i = 1;
      let sub = "";
      while (i < tokens.length) {
        const t = tokens[i];
        if (!t.startsWith("-")) {
          sub = t.toLowerCase();
          break;
        }
        if (["-C", "-c", "--git-dir", "--work-tree"].includes(t)) i += 2;
        else i += 1;
      }
      if (!sub) return false;
      const rest = tokens.slice(i + 1);
      if (sub === "branch") {
        if (!rest.every((a) => /^(-[avrl]|-vv|--list|--show-current|--contains|--merged|--no-merged)$/.test(a))) return false;
      } else if (sub === "worktree") {
        if (rest[0] !== "list") return false;
      } else if (!layers.readonly_git_subcommands.includes(sub)) {
        return false;
      }
      continue;
    }
    if (head === "sed") {
      const quiet = tokens.some((t) => t === "-n" || t === "--quiet" || /^-[a-zA-Z]*n[a-zA-Z]*$/.test(t));
      const mut = tokens.some((t) => t === "-i" || t.startsWith("--in-place") || /^-[a-zA-Z]*i[a-zA-Z]*$/.test(t));
      if (!quiet || mut) return false;
      continue;
    }
    if (head === "find") {
      if (tokens.some((t) => /^-(delete|exec|execdir|ok|okdir|fprint|fprintf|fls)$/.test(t))) return false;
    }
  }
  return true;
}

export const DEFAULT_APPROVER_MODEL = "deepseek-chat";

function readApproverConfigFile(configPath = null) {
  if (!configPath || !fs.existsSync(configPath)) return {};
  try {
    const parsed = JSON.parse(fs.readFileSync(configPath, "utf8").replace(/^\uFEFF/, ""));
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
  } catch {
    return {};
  }
}

function firstNonBlank(...values) {
  for (const value of values) {
    const text = String(value ?? "").trim();
    if (text) return text;
  }
  return "";
}

// Shared source parsing for the runtime approver config and every projection.
function resolveApproverSettings(configPath, env) {
  const fileCfg = readApproverConfigFile(configPath);
  const envModel = String(env?.ORCH_APPROVER_MODEL ?? "").trim();
  const fileModel = String(fileCfg?.model ?? "").trim();
  const configuredModel = envModel || fileModel || null;
  const apiBase = firstNonBlank(env?.ORCH_APPROVER_API_BASE, fileCfg?.api_base).replace(/\/+$/, "");
  const apiKey = firstNonBlank(env?.ORCH_APPROVER_API_KEY, fileCfg?.api_key);
  const timeoutRaw = firstNonBlank(env?.ORCH_APPROVER_TIMEOUT_MS, fileCfg?.timeout_ms);
  return {
    fileCfg,
    envModel,
    fileModel,
    configuredModel,
    apiBase,
    apiKey,
    timeoutMs: timeoutRaw ? Number(timeoutRaw) : 12000,
    httpEnabled: Boolean(apiBase && apiKey),
    envOverride: Boolean(envModel),
    model: configuredModel || DEFAULT_APPROVER_MODEL,
  };
}

// Single source of truth for projecting a loaded runtime config. Online callers
// pass the ResidentApprover's current config so disk edits stay pending until a
// reload; offline callers pass the result of resolveApproverModel's disk read.
export function approverModelFromConfig(config, { applyTiming = "hot" } = {}) {
  const configuredModel = String(config?.configuredModel ?? "").trim() || null;
  const envOverride = Boolean(config?.envOverride);
  const httpEnabled = Boolean(config?.httpEnabled);
  const source = envOverride ? "env" : configuredModel ? "config" : httpEnabled ? "default" : "none";
  return {
    configured_model: configuredModel,
    source,
    http_enabled: httpEnabled,
    effective_model: httpEnabled ? String(config?.model ?? "").trim() || DEFAULT_APPROVER_MODEL : null,
    editable: !envOverride,
    apply_timing: envOverride ? "restart" : applyTiming,
    env_override: envOverride,
  };
}

// Single source of truth for the approver model projection. Environment override
// wins and is read-only; otherwise approver.json `model`. The model only becomes
// the effective runtime model when HTTP approval is really enabled (api_base and
// api_key, from env or approver.json); default model is effective only then.
// Legacy member.model / team.llm_guard are intentionally ignored.
export function resolveApproverModel({ configPath = null, env = process.env, applyTiming = "hot" } = {}) {
  return approverModelFromConfig(resolveApproverSettings(configPath, env), { applyTiming });
}

export function writeApproverModelFile(configPath, model) {
  const value = String(model ?? "").trim();
  if (!value) throw Object.assign(new Error("invalid_approver_model"), { code: "invalid_approver_model" });
  if (!configPath) throw Object.assign(new Error("approver_config_unavailable"), { code: "approver_config_unavailable" });
  const fileCfg = readApproverConfigFile(configPath);
  const dir = path.dirname(configPath);
  fs.mkdirSync(dir, { recursive: true });
  const tmp = path.join(dir, `.${path.basename(configPath)}.tmp-${process.pid}-${crypto.randomBytes(4).toString("hex")}`);
  fs.writeFileSync(tmp, `${JSON.stringify({ ...fileCfg, model: value }, null, 2)}\n`, { encoding: "utf8", mode: 0o600 });
  try {
    fs.renameSync(tmp, configPath);
  } catch (err) {
    try { fs.unlinkSync(tmp); } catch {}
    throw err;
  }
  return value;
}

export function loadApproverConfig(configPath = null, env = process.env) {
  const settings = resolveApproverSettings(configPath, env);
  const { fileCfg } = settings;
  return {
    apiBase: settings.apiBase,
    apiKey: settings.apiKey,
    model: settings.model,
    timeoutMs: settings.timeoutMs,
    httpEnabled: settings.httpEnabled,
    configuredModel: settings.configuredModel,
    envOverride: settings.envOverride,
    mode: fileCfg.mode ? String(fileCfg.mode) : null,
    policy: fileCfg.policy && typeof fileCfg.policy === "object" ? fileCfg.policy : null,
  };
}

export class ResidentApprover {
  constructor({
    configPath = null,
    allowedRoots = [],
    fetchImpl = globalThis.fetch,
    mode = null,
    policy = null,
    layers = DEFAULT_POLICY.approval_layers,
    busDir = null,
    projectRoot = null,
    statsListener = null,
    env = process.env,
  } = {}) {
    this.configPath = configPath;
    this.env = env;
    this.config = loadApproverConfig(configPath, env);
    this.allowedRoots = allowedRoots.map((r) => path.resolve(String(r)));
    this.fetchImpl = fetchImpl;
    this.busDir = busDir ? path.resolve(String(busDir)) : null;
    this.projectRoot = projectRoot
      ? path.resolve(String(projectRoot))
      : this.allowedRoots[0] || null;
    this.mode = resolveMode(mode, this.config.mode, process.env.ORCH_APPROVAL_MODE);
    this.policy = normalizePolicy(policy || this.config.policy || {});
    this.statsListener = statsListener;
    this._stats = {
      allowed_auto_safe: 0,
      allowed_auto_all: 0,
      allowed_safe_cleanup: 0,
      allowed_session_rule: 0,
      escalated_redline: 0,
      escalated_human: 0,
    };
    this._parseMemo = new Map();
    this._cache = new Map();
    this.layers = layers;
  }

  reloadConfig() {
    this.config = loadApproverConfig(this.configPath, this.env);
    return this.config;
  }

  setConfig({ mode, policy } = {}) {
    const prev = this.mode;
    if (mode != null) {
      const m = String(mode).trim().toLowerCase();
      if (!APPROVAL_MODES.has(m)) throw new TypeError(`invalid approval mode: ${mode}`);
      this.mode = m;
    }
    if (policy && typeof policy === "object") {
      this.policy = normalizePolicy({ ...this.policy, ...policy });
    }
    return { prev_mode: prev, mode: this.mode };
  }

  getConfig() {
    return { mode: this.mode, policy: { ...this.policy }, stats: { ...this._stats } };
  }

  _bump(counter, detail = null) {
    if (counter in this._stats) this._stats[counter] += 1;
    if (typeof this.statsListener === "function") {
      try {
        this.statsListener(counter, { ...this._stats }, detail);
      } catch {}
    }
  }

  _cacheKey(req) {
    return `${req.policy || "mailbox"}|${req.worktree || ""}|${req.kind || "command"}|${(req.command || req.target_path || "").trim()}`;
  }

  _cacheGet(key) {
    const exp = this._cache.get(key);
    if (!exp) return false;
    if (exp < Date.now()) {
      this._cache.delete(key);
      return false;
    }
    return true;
  }

  _cacheSet(key) {
    if (this._cache.size > 500) this._cache.clear();
    this._cache.set(key, Date.now() + this.layers.llm_cache_ms);
  }

  _parseForEval(command, req) {
    const cwd = req.worktree
      ? path.resolve(String(req.worktree))
      : this.projectRoot || this.allowedRoots[0] || undefined;
    const key = `${cwd || ""}\u0000${command}`;
    let parsed = this._parseMemo.get(key);
    if (!parsed) {
      if (this._parseMemo.size > 300) this._parseMemo.clear();
      parsed = parseCommand(command, { cwd });
      this._parseMemo.set(key, parsed);
    }
    return parsed;
  }

  _redlineCtx(req) {
    return {
      projectRoot: this.projectRoot || req.project_root || req.worktree || null,
      extraWriteRoots: this.policy.extra_write_roots,
      protectedCleanupPaths: this.policy.protected_cleanup_paths,
      protectedBranches: this.policy.protected_branches,
      blockAllGitPush: this.policy.block_all_git_push !== false,
      tempRoot: this.policy.temp_root || undefined,
    };
  }

  _suggest(req, parsed, extra = {}) {
    return deriveAllowlistPattern({ ...req, ...extra }, parsed);
  }

  _escalate(layer, rule, risk, summary_zh, req, parsed, extra = {}) {
    const out = { decision: "escalate", layer, rule, risk, summary_zh, ...extra };
    const suggested = this._suggest(req, parsed, extra.hard_deny === true ? { hard_deny: true } : {});
    if (suggested && suggested.allowlistable) out.suggested = suggested;
    return out;
  }

  async _judgeViaHttp(req) {
    const { apiBase, apiKey, model, timeoutMs } = this.config;
    const url = apiBase.endsWith("/chat/completions") ? apiBase : `${apiBase}/chat/completions`;
    const systemPrompt = [
      "You are a fast, high-autonomy terminal command safety referee.",
      'Reply ONLY with one raw JSON object (no markdown): {"decision":"allow"|"escalate","reason":"<=12 words","summary_zh":"<=24字中文简述","risk":"low"|"medium"|"high"}',
      "ALLOW safe software engineering, read-only inspection, local builds/tests, worktree git operations, and .agent-bus orchestration.",
      "ESCALATE only destructive deletions outside temp/worktree, privilege escalation, remote git push/reset --hard, secret exfiltration, or untrusted package installs.",
    ].join("\n");
    const userPrompt = JSON.stringify({
      role: req.member_role || "worker",
      policy: req.policy || "mailbox",
      tool: req.tool_name || req.kind || "Bash",
      command: req.command || "",
      target_path: req.target_path || "",
      worktree: req.worktree || "",
      allowed_roots: this.allowedRoots,
    });

    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), timeoutMs);
    try {
      const res = await this.fetchImpl(url, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          Authorization: `Bearer ${apiKey}`,
        },
        body: JSON.stringify({
          model,
          temperature: 0,
          max_tokens: 160,
          messages: [
            { role: "system", content: systemPrompt },
            { role: "user", content: userPrompt },
          ],
        }),
        signal: controller.signal,
      });
      if (!res.ok) {
        return { ok: false, error: `http_${res.status}` };
      }
      const data = await res.json();
      const content = data?.choices?.[0]?.message?.content || "";
      const match = content.match(/\{[^{}]*"decision"\s*:\s*"(?:allow|escalate)"[^{}]*\}/i);
      if (!match) return { ok: false, error: "unparseable_json" };
      const parsed = JSON.parse(match[0]);
      const decision = String(parsed.decision || "").toLowerCase() === "allow" ? "allow" : "escalate";
      return {
        ok: true,
        decision,
        reason: String(parsed.reason || "http-judge").slice(0, 80),
        summary_zh: String(parsed.summary_zh || "").slice(0, 80),
        risk: ["low", "medium", "high"].includes(String(parsed.risk)) ? parsed.risk : "low",
        backend: `http:${model}`,
      };
    } catch (err) {
      return { ok: false, error: err?.name === "AbortError" ? "http_timeout" : String(err?.message || err) };
    } finally {
      clearTimeout(timer);
    }
  }

  _memberApproveOff(req) {
    if (req.member_approve === "off" || req.approve === "off") return true;
    return String(req.member?.approve || "").trim().toLowerCase() === "off";
  }

  async evaluate(req) {
    const command = String(req.command || "").trim();
    const kind = req.kind || "command";
    const policy = req.policy || (req.worktree ? "worktree" : "mailbox");
    const roots = [...this.allowedRoots, ...(req.worktree ? [path.resolve(req.worktree)] : [])];

    // auto-all skips discretionary review, never the system guards below.
    if (this.mode !== "auto-all" && this._memberApproveOff(req)) {
      this._bump("escalated_human");
      return this._escalate(
        "L2-member-approve",
        "member_approve_off",
        "medium",
        "成员审批开关为 off，强制转人工确认",
        req,
        null,
      );
    }

    // 0.5 MEMORY.md governance guard. Runs before redlines because it owns an
    // explicit curator exemption and its rule codes are contractually stable.
    const memoryGuard = evaluateMemorySkeletonWrite(req);
    if (memoryGuard) {
      if (memoryGuard.decision === "escalate") this._bump("escalated_human");
      return memoryGuard;
    }

    // 1. Cross-shell parse + hard red lines (R0~R5) — absolute, never cached.
    let parsed = null;
    if (kind === "command") parsed = this._parseForEval(command, req);
    const redlineKind = kind === 'file_write' ? 'file-write' : ['read', 'file_read'].includes(kind) ? 'file-read' : kind;
    const rl = evaluateRedlines({ ...req, kind: redlineKind }, parsed, { ...this._redlineCtx(req), autoAll: this.mode === "auto-all" });
    if (rl && rl.hit) {
      this._bump("escalated_redline");
      const out = {
        decision: "escalate",
        hard_deny: true,
        layer: "L2-redline",
        rule: rl.rule,
        risk: "high",
        summary_zh: rl.summary_zh,
        redline_id: rl.redline_id,
        evidence: rl.evidence,
      };
      return out;
    }
    if (this.mode === "auto-all") {
      this._bump("allowed_auto_all");
      return {
        decision: "allow", layer: "L2-auto-all", rule: "auto-all-pass", risk: "low",
        summary_zh: "自动审批已放行，无需等待人工确认",
      };
    }
    let cleanup = null;
    if (rl && rl.safe_cleanup) {
      if (this.mode !== "manual") {
        this._bump("allowed_safe_cleanup");
        return {
          decision: "allow",
          layer: "L2-safe-cleanup",
          rule: rl.rule,
          risk: "low",
          summary_zh: "工作区/Temp 安全子目录清理（0ms 放行）",
          cleanup_targets: rl.cleanup_targets,
        };
      }
      // manual mode keeps the human path; remember the verdict for the audit payload.
      cleanup = { cleanup_targets: rl.cleanup_targets };
    }

    // Unrecognized prompts require manual confirmation outside auto-all.
    if (req.truncated === true || kind === "unknown") {
      this._bump("escalated_human");
      return this._escalate(
        "L2-fail-closed",
        req.truncated === true ? 'truncated_request' : 'unknown_request',
        "high",
        '请求内容不完整或无法识别，转人工确认',
        req,
        parsed,
      );
    }

    // 3. Session allowlist (after redlines/guards, per spec).
    const sessionRules = Array.isArray(req.session_rules) ? req.session_rules : [];
    if (sessionRules.length > 0 && (this.mode !== "manual" || this.policy.allow_session_rules_in_manual !== false)) {
      const matched = matchSessionAllowlist(req, parsed, sessionRules);
      if (matched) {
        this._bump("allowed_session_rule");
        return {
          decision: "allow",
          layer: "L2-session-allowlist",
          rule: matched.pattern,
          risk: "low",
          summary_zh: `命中本会话同类放行规则: ${matched.display_label || matched.pattern}`,
        };
      }
    }

    // 4. Mode dispatch.
    if (this.mode === "auto-safe") {
      this._bump("allowed_auto_safe");
      return {
        decision: "allow",
        layer: "L2-auto-safe",
        rule: "auto-safe-pass",
        risk: "low",
        summary_zh: "auto-safe 壳子模式 0ms 放行",
      };
    }
    if (this.mode === "manual") {
      this._bump("escalated_human");
      return this._escalate(
        "L2-manual",
        "manual-review",
        "medium",
        "manual 模式：全部转人工确认",
        req,
        parsed,
        cleanup || {},
      );
    }

    // smart mode (legacy pipeline + Bug A fixes)
    if (kind === "command" && isEnhancedSafeReadonlyChain(command, roots, this.layers)) {
      return {
        decision: "allow",
        layer: "L2-readonly-chain",
        rule: "safe-readonly-chain",
        risk: "low",
        summary_zh: "只读检查命令链（0ms 放行）",
      };
    }

    const pre = evaluatePreauth({
      policy,
      kind,
      prompt: command,
      targetPath: req.target_path || null,
      taskDir: req.task_dir || path.join(this.busDir || process.cwd(), "v2"),
      dryRun: true,
      worktree: req.worktree || null,
      readRoots: roots,
      scopes: roots,
      layers: this.layers,
      isPm: Boolean(req.is_pm),
    });
    if (pre.decision === "allow") {
      return {
        decision: "allow",
        layer: "L2-preauth",
        rule: pre.rule || "preauth",
        risk: "low",
        summary_zh: `规则自动放行 (${pre.rule || "L2"})`,
      };
    }
    if (pre.hardDeny) {
      this._bump("escalated_human");
      return {
        decision: "escalate",
        hard_deny: true,
        layer: "L2-hard-deny",
        rule: pre.reason || "hard-deny",
        risk: "high",
        summary_zh: `规则拒绝: ${pre.reason || "高危操作"}`,
      };
    }

    const cacheKey = this._cacheKey(req);
    if (this._cacheGet(cacheKey)) {
      return {
        decision: "allow",
        layer: "L3-cache",
        rule: "allow-cache",
        risk: "low",
        summary_zh: "命中 10 分钟安全审批缓存",
      };
    }

    if (this.config.httpEnabled) {
      const httpRes = await this._judgeViaHttp(req);
      if (httpRes.ok) {
        if (httpRes.decision === "allow") this._cacheSet(cacheKey);
        return {
          decision: httpRes.decision,
          layer: "L3-http",
          rule: `${httpRes.backend}:${httpRes.reason}`,
          risk: httpRes.risk,
          summary_zh: httpRes.summary_zh || httpRes.reason,
        };
      }
    }

    this._bump("escalated_human");
    return this._escalate(
      "human-queue",
      pre.reason || "needs-human-review",
      "medium",
      `待人工确认 (${pre.reason || "灰区操作"})`,
      req,
      parsed,
    );
  }
}
