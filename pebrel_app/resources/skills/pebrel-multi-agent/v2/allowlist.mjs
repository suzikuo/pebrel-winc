#!/usr/bin/env node
// P16-2 session allowlist: pattern derivation + session-rule matching.
// Zero external dependencies, no SQLite access, and deliberately NO static
// import of v2/shell-parser.mjs (built in parallel by P16-1). Parsed output is
// accepted from the caller but the core analysis is self-contained so it works
// before the parser lands (parsed may be null => single-statement degradation).

import path from "node:path";

// Heads that are generic interpreters / deleters / network / privilege entries:
// they must never be generalized into a "same-kind" session rule.
export const NON_GENERALIZABLE_HEADS = new Set([
  "rm", "del", "erase", "rd", "rmdir", "remove-item", "ri",
  "bash", "sh", "zsh", "dash", "cmd", "powershell", "pwsh", "wsl",
  "sudo", "su", "doas", "runas", "gsudo",
  "eval", "exec", "iex", "invoke-expression", "start-process",
  "curl", "wget", "iwr", "irm", "invoke-webrequest", "invoke-restmethod",
  "ssh", "scp", "sftp", "rsync", "nc", "ncat", "socat",
  "dd", "mkfs", "diskpart", "chmod", "chown", "kill", "taskkill", "stop-process",
  "reg", "sc", "systemctl", "schtasks", "crontab",
]);

const GIT_FORBIDDEN_SUBS = new Set(["push", "reset", "clean", "rebase", "filter-branch", "filter-repo"]);
const GIT_READONLY_SUBS = new Set([
  "log", "show", "diff", "status", "rev-parse", "branch", "ls-files",
  "cat-file", "describe", "blame", "shortlog", "show-ref",
]);
const PM_HEADS = new Set(["npm", "pnpm", "yarn", "bun"]);
const NPX_HEADS = new Set(["npx", "pnpx", "bunx"]);
const PY_HEADS = new Set(["python", "python3", "py"]);
const SINGLE_RESPONSIBILITY = new Set([
  "pytest", "vitest", "jest", "mocha", "tsc", "eslint", "prettier", "biome",
  "ruff", "mypy", "rustfmt", "rustc", "rg", "fd", "make", "cmake", "ninja", "just",
]);
const PS_SAFE_VERBS = new Set([
  "get", "select", "where", "sort", "measure", "format", "test", "resolve", "convertto", "convertfrom",
]);
const PS_SAFE_FULL = new Set(["out-string"]);
const CD_HEADS = new Set(["cd", "set-location", "sl", "pushd"]);

// Pipeline stages allowed to appear when collapsing a "pure read-only pipeline".
const READONLY_PIPE_HEADS = new Set([
  "cat", "head", "tail", "sed", "awk", "grep", "egrep", "fgrep", "rg",
  "sort", "uniq", "wc", "cut", "tr", "less", "more", "ls", "dir", "echo", "type",
  "get-content", "select-string", "select-object", "where-object", "sort-object",
  "measure-object", "format-table", "format-list", "out-string", "write-output",
]);

const FILE_WRITE_MAX_DEPTH = 2;

function disabled(reason, kind = "command") {
  return { allowlistable: false, kind, pattern: null, display_label: null, reason_if_disabled: reason };
}

function toPosix(p) {
  return String(p ?? "").replace(/\\/g, "/");
}

function baseName(token) {
  let t = String(token ?? "").trim();
  t = t.replace(/^["']+|["']+$/g, "");
  t = t.replace(/\\/g, "/");
  const base = t.split("/").pop() || t;
  return base;
}

function stripExtension(base) {
  return base.replace(/\.(exe|cmd|bat|ps1|com)$/i, "");
}

function normalizeHead(token) {
  return stripExtension(baseName(token)).toLowerCase();
}

function tokenize(raw) {
  const s = String(raw ?? "");
  const tokens = [];
  let cur = "";
  let started = false;
  let quote = null;
  for (let i = 0; i < s.length; i += 1) {
    const ch = s[i];
    if (quote) {
      if (ch === quote) {
        quote = null;
      } else if (ch === "\\" && quote === '"' && i + 1 < s.length) {
        cur += s[i + 1];
        i += 1;
        started = true;
      } else {
        cur += ch;
        started = true;
      }
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      started = true;
    } else if (ch === "\\" && i + 1 < s.length) {
      cur += s[i + 1];
      i += 1;
      started = true;
    } else if (/\s/.test(ch)) {
      if (started || cur) {
        tokens.push(cur);
        cur = "";
        started = false;
      }
    } else {
      cur += ch;
      started = true;
    }
  }
  if (started || cur) tokens.push(cur);
  return tokens;
}

function isRedirect(token) {
  const t = String(token ?? "");
  return /^\d*>>?/.test(t) || t.startsWith("&>");
}

function firstExecArg(list) {
  for (const a of list) {
    const s = String(a ?? "");
    if (!s) continue;
    if (s.startsWith("-")) continue;
    if (isRedirect(s)) continue;
    return s;
  }
  return null;
}

// Split on top-level statement separators while tracking quotes; also reports
// whether command substitution/backticks are present anywhere.
function splitSegments(raw) {
  const s = String(raw ?? "");
  const segments = [];
  let cur = "";
  let quote = null;
  let hasSubst = false;
  for (let i = 0; i < s.length; i += 1) {
    const ch = s[i];
    if (quote) {
      if (ch === quote) {
        quote = null;
        cur += ch;
      } else if (ch === "\\" && quote === '"' && i + 1 < s.length) {
        cur += ch + s[i + 1];
        i += 1;
      } else {
        if (quote === '"' && ch === "$" && s[i + 1] === "(") hasSubst = true;
        if (quote === '"' && ch === "`") hasSubst = true;
        cur += ch;
      }
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      cur += ch;
      continue;
    }
    if (ch === "`") {
      hasSubst = true;
      cur += ch;
      continue;
    }
    if (ch === "$" && s[i + 1] === "(") {
      hasSubst = true;
      cur += ch;
      continue;
    }
    if (ch === "\n" || ch === ";") {
      segments.push(cur);
      cur = "";
      continue;
    }
    if (ch === "&" && s[i + 1] === "&") {
      segments.push(cur);
      cur = "";
      i += 1;
      continue;
    }
    if (ch === "|" && s[i + 1] === "|") {
      segments.push(cur);
      cur = "";
      i += 1;
      continue;
    }
    cur += ch;
  }
  segments.push(cur);
  return { segments: segments.map((x) => x.trim()).filter(Boolean), hasSubst };
}

function splitPipes(raw) {
  const s = String(raw ?? "");
  const stages = [];
  let cur = "";
  let quote = null;
  for (let i = 0; i < s.length; i += 1) {
    const ch = s[i];
    if (quote) {
      if (ch === quote) quote = null;
      else if (ch === "\\" && quote === '"' && i + 1 < s.length) {
        cur += ch + s[i + 1];
        i += 1;
        continue;
      }
      cur += ch;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      cur += ch;
      continue;
    }
    if (ch === "|" && s[i + 1] === "|") {
      cur += ch + s[i + 1];
      i += 1;
      continue;
    }
    if (ch === "|") {
      stages.push(cur);
      cur = "";
      continue;
    }
    cur += ch;
  }
  stages.push(cur);
  return stages.map((x) => x.trim()).filter(Boolean);
}

function normalizeForCompare(p) {
  const resolved = path.resolve(String(p ?? ""));
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

function isInsideRoot(root, target) {
  const r = normalizeForCompare(root);
  const t = normalizeForCompare(target);
  const rel = path.relative(r, t);
  if (!rel) return true;
  return !rel.startsWith("..") && !path.isAbsolute(rel);
}

function cdInScope(dirToken, projectRoot) {
  if (!projectRoot) return false;
  const raw = String(dirToken ?? "");
  if (!raw) return false;
  const resolved = path.isAbsolute(raw) ? path.resolve(raw) : path.resolve(String(projectRoot), raw);
  return isInsideRoot(projectRoot, resolved);
}

function isReadonlyPipeStage(tokens) {
  if (tokens.length === 0) return false;
  const nh = normalizeHead(tokens[0]);
  if (NON_GENERALIZABLE_HEADS.has(nh)) return false;
  if (nh === "git") {
    const sub = firstExecArg(tokens.slice(1));
    return Boolean(sub) && GIT_READONLY_SUBS.has(String(sub).toLowerCase());
  }
  return READONLY_PIPE_HEADS.has(nh);
}

function isSensitivePath(target) {
  const s = toPosix(target).toLowerCase();
  for (const dir of ["/.ssh/", "/.aws/", "/.gnupg/", "/.kube/", "/.docker/"]) {
    if (s.includes(dir)) return true;
  }
  for (const name of ["/.npmrc", "/.pypirc", "/.netrc", "/.git-credentials", "hub-token", "id_rsa", "id_ed25519", "daemon.json", "/etc/shadow"]) {
    if (s.includes(name)) return true;
  }
  if (/\.(pem|key|p12|pfx)$/.test(s)) return true;
  if (/\/\.env(\.|$)/.test(s) && !/\.env\.(example|sample|template)$/.test(s)) return true;
  return false;
}

function mkCommand(patternTokens) {
  if (!Array.isArray(patternTokens) || patternTokens.length === 0) {
    return disabled("insufficient_arity", "command");
  }
  if (patternTokens.some((t) => t == null || String(t).trim() === "")) {
    return disabled("insufficient_arity", "command");
  }
  const pattern = "cmd:" + patternTokens.map((t) => String(t).toLowerCase()).join(" ");
  const display_label = patternTokens.join(" ") + " *";
  return { allowlistable: true, kind: "command", pattern, display_label, reason_if_disabled: null };
}

function pickExecArgIndex(args, token) {
  return args.indexOf(token);
}

function deriveCommandTokens(tokens) {
  const headToken = tokens[0];
  const nh = normalizeHead(headToken);
  if (!nh) return disabled("unverified_command", "command");
  if (NON_GENERALIZABLE_HEADS.has(nh)) return disabled("generic_shell_or_sensitive_tool", "command");

  const displayHead = stripExtension(baseName(headToken));
  const args = tokens.slice(1);

  const psMatch = /^([a-z]+)-([a-z0-9]+)$/.exec(nh);
  if (psMatch) {
    if (PS_SAFE_VERBS.has(psMatch[1]) || PS_SAFE_FULL.has(nh)) return mkCommand([displayHead]);
    return disabled("generic_shell_or_sensitive_tool", "command");
  }

  if (nh === "cargo") {
    let i = 0;
    while (i < args.length) {
      const a = String(args[i]);
      if (a.startsWith("+")) { i += 1; continue; }
      if (a === "--manifest-path") { i += 2; continue; }
      if (/^--manifest-path=/.test(a)) { i += 1; continue; }
      if (a.startsWith("-") || isRedirect(a)) { i += 1; continue; }
      break;
    }
    const sub = args[i];
    if (!sub) return disabled("insufficient_arity", "command");
    return mkCommand([displayHead, sub]);
  }

  if (nh === "git") {
    let i = 0;
    while (i < args.length) {
      const a = String(args[i]);
      if (a === "-C" || a === "--git-dir" || a === "--work-tree") { i += 2; continue; }
      if (/^--(git-dir|work-tree)=/.test(a)) { i += 1; continue; }
      if (a.startsWith("-") || isRedirect(a)) { i += 1; continue; }
      break;
    }
    const sub = args[i];
    if (!sub) return disabled("insufficient_arity", "command");
    if (GIT_FORBIDDEN_SUBS.has(String(sub).toLowerCase())) return disabled("dangerous_subcommand", "command");
    return mkCommand([displayHead, sub]);
  }

  if (PM_HEADS.has(nh)) {
    const sub = firstExecArg(args);
    if (!sub) return disabled("insufficient_arity", "command");
    if (String(sub).toLowerCase() === "run") {
      const ri = pickExecArgIndex(args, sub);
      const script = firstExecArg(args.slice(ri + 1));
      if (!script) return disabled("insufficient_arity", "command");
      return mkCommand([displayHead, "run", script]);
    }
    return mkCommand([displayHead, sub]);
  }

  if (NPX_HEADS.has(nh)) {
    const bin = firstExecArg(args);
    if (!bin) return disabled("insufficient_arity", "command");
    return mkCommand([displayHead, bin]);
  }

  if (nh === "node") {
    if (args.some((a) => /^(-e|--eval|-p|--print)$/.test(String(a)))) {
      return disabled("generic_shell_or_sensitive_tool", "command");
    }
    if (args[0] === "--test" || args[0] === "--check") return mkCommand([displayHead, args[0]]);
    const script = firstExecArg(args);
    if (!script) return disabled("insufficient_arity", "command");
    const base = stripExtension(baseName(script)).toLowerCase();
    if (base === "orch.mjs" || base === "team.mjs") {
      const si = pickExecArgIndex(args, script);
      const sub = firstExecArg(args.slice(si + 1));
      return sub ? mkCommand([displayHead, script, sub]) : mkCommand([displayHead, script]);
    }
    return mkCommand([displayHead, script]);
  }

  if (PY_HEADS.has(nh)) {
    const a0 = args[0] != null ? String(args[0]) : "";
    if (a0 === "-c") return disabled("generic_shell_or_sensitive_tool", "command");
    if (a0 === "-m") {
      const mod = args[1] != null ? String(args[1]) : "";
      if (!mod || mod.startsWith("-")) return disabled("insufficient_arity", "command");
      return mkCommand(["python", "-m", mod]);
    }
    const script = firstExecArg(args);
    if (!script) return disabled("insufficient_arity", "command");
    return mkCommand(["python", script]);
  }

  if (nh === "pebrel") {
    const group = firstExecArg(args);
    if (!group) return disabled("insufficient_arity", "command");
    const gi = pickExecArgIndex(args, group);
    const sub = firstExecArg(args.slice(gi + 1));
    if (!sub) return disabled("insufficient_arity", "command");
    return mkCommand([displayHead, group, sub]);
  }

  if (nh === "docker") {
    const sub = firstExecArg(args);
    if (!sub) return disabled("insufficient_arity", "command");
    const s = String(sub).toLowerCase();
    if (s === "compose") {
      const ci = pickExecArgIndex(args, sub);
      const subsub = firstExecArg(args.slice(ci + 1));
      if (!subsub) return disabled("insufficient_arity", "command");
      return mkCommand([displayHead, sub, subsub]);
    }
    if (s === "exec" || s === "run") return disabled("generic_shell_or_sensitive_tool", "command");
    return mkCommand([displayHead, sub]);
  }

  if (nh === "kubectl") {
    const sub = firstExecArg(args);
    if (!sub) return disabled("insufficient_arity", "command");
    if (String(sub).toLowerCase() === "exec") return disabled("generic_shell_or_sensitive_tool", "command");
    return mkCommand([displayHead, sub]);
  }

  if (nh === "gh" || nh === "go") {
    const sub = firstExecArg(args);
    if (!sub) return disabled("insufficient_arity", "command");
    return mkCommand([displayHead, sub]);
  }

  if (SINGLE_RESPONSIBILITY.has(nh)) return mkCommand([displayHead]);

  // Unknown in-project executable: require an explicit 2-token (head + first
  // subcommand) and otherwise refuse, to avoid over-broad generalization.
  const sub = firstExecArg(args);
  if (!sub) return disabled("insufficient_arity", "command");
  return mkCommand([displayHead, sub]);
}

function deriveSegment(rawSegment) {
  const stages = splitPipes(rawSegment);
  if (stages.length > 1) {
    for (const stage of stages) {
      if (!isReadonlyPipeStage(tokenize(stage))) return disabled("compound_command_not_generalizable", "command");
    }
  }
  const tokens = tokenize(stages[0] || "");
  if (tokens.length === 0) return disabled("unverified_command", "command");
  return deriveCommandTokens(tokens);
}

function deriveFileWrite(req) {
  const target = String(req.target_path ?? "").trim();
  if (!target) return disabled("unverified_command", "file-write");
  const root = req.project_root || req.worktree;
  if (!root) return disabled("outside_project_root", "file-write");
  const absTarget = path.isAbsolute(target) ? path.resolve(target) : path.resolve(String(root), target);
  const parent = path.dirname(absTarget);
  if (!isInsideRoot(root, absTarget) || !isInsideRoot(root, parent)) {
    return disabled("outside_project_root", "file-write");
  }
  const rel = path.relative(path.resolve(String(root)), parent);
  const comps = rel.split(/[\\/]/).filter((c) => c && c !== ".");
  const dirAbs = comps.length > 0 ? path.join(String(root), ...comps.slice(0, FILE_WRITE_MAX_DEPTH)) : path.resolve(String(root));
  const normDir = toPosix(dirAbs).replace(/\/+$/, "") || toPosix(dirAbs);
  const pattern = `file-write:${normDir}/**`;
  const relDisplay = toPosix(path.relative(path.resolve(String(root)), dirAbs)) || ".";
  return {
    allowlistable: true,
    kind: "file-write",
    pattern,
    display_label: `write ${relDisplay}/**`,
    reason_if_disabled: null,
  };
}

function deriveFileRead(req) {
  const target = String(req.target_path ?? "").trim();
  if (!target) return disabled("unverified_command", "file-read");
  const root = req.project_root || req.worktree || process.cwd();
  const absTarget = path.isAbsolute(target) ? path.resolve(target) : path.resolve(String(root), target);
  if (isSensitivePath(absTarget)) return disabled("sensitive_path", "file-read");
  const parent = path.dirname(absTarget);
  const normDir = toPosix(parent).replace(/\/+$/, "") || toPosix(parent);
  const pattern = `file-read:${normDir}/**`;
  const relDisplay = toPosix(path.relative(path.resolve(String(root)), parent)) || normDir;
  return {
    allowlistable: true,
    kind: "file-read",
    pattern,
    display_label: `read ${relDisplay}/**`,
    reason_if_disabled: null,
  };
}

function deriveFolderTrust(req) {
  const target = String(req.target_path ?? "").trim();
  if (!target) return disabled("unverified_command", "folder-trust");
  const abs = path.isAbsolute(target) ? path.resolve(target) : path.resolve(process.cwd(), target);
  const norm = toPosix(abs).replace(/\/+$/, "") || toPosix(abs);
  return {
    allowlistable: true,
    kind: "folder-trust",
    pattern: `folder-trust:${norm}`,
    display_label: `trust ${norm}`,
    reason_if_disabled: null,
  };
}

// Analyze a request into stripped execution segments. Compound requests keep
// multiple segments (the matcher needs them to verify every segment). cd <in-scope>
// prefixes are stripped so `cd proj && cargo test` degrades to a single command.
function analyzeSegments(req, parsed) {
  const command = String(req.command ?? "");
  if (parsed && parsed.ok === false) return { ok: false, reason: "unverified_command", segments: [], hasSubst: false };
  const { segments, hasSubst } = splitSegments(command);
  if (segments.length === 0) return { ok: false, reason: "unverified_command", segments: [], hasSubst };
  let i = 0;
  while (i < segments.length) {
    const toks = tokenize(segments[i]);
    if (toks.length === 0) { i += 1; continue; }
    const nh = normalizeHead(toks[0]);
    if (CD_HEADS.has(nh)) {
      const dirArg = toks.slice(1).find((t) => !String(t).startsWith("-"));
      if (dirArg && cdInScope(dirArg, req.project_root || req.worktree)) { i += 1; continue; }
    }
    break;
  }
  const kept = segments.slice(i);
  if (kept.length === 0) return { ok: false, reason: "unverified_command", segments: [], hasSubst };
  return { ok: true, reason: null, segments: kept, hasSubst };
}

export function deriveAllowlistPattern(req, parsed = null) {
  const input = req || {};
  const kind = input.kind || "command";
  if (input.hard_deny === true) return disabled("hard_redline_cannot_allowlist", kind);
  if (input.truncated === true || input.kind === "unknown" || (parsed && parsed.ok === false)) {
    return disabled("unverified_command", kind);
  }

  if (kind === "file-write") return deriveFileWrite(input);
  if (kind === "file-read") return deriveFileRead(input);
  if (kind === "folder-trust") return deriveFolderTrust(input);
  if (kind !== "command") return disabled("unsupported_kind", kind);

  const analysis = analyzeSegments(input, parsed);
  if (!analysis.ok) return disabled(analysis.reason, "command");
  if (analysis.hasSubst) return disabled("compound_command_not_generalizable", "command");
  if (analysis.segments.length > 1) return disabled("compound_command_not_generalizable", "command");
  return deriveSegment(analysis.segments[0]);
}

function isScopeOk(scope, memberId) {
  const s = String(scope ?? "project");
  if (s === "project") return true;
  return s === `member:${memberId}`;
}

// Match against already-loaded session rules. Every remaining execution segment
// must hit an authorized rule (same or several), so `cargo test && evil_cmd`
// can never ride a `cargo test` rule. Returns the first matched rule row or null.
export function matchSessionAllowlist(req, parsed = null, rules = []) {
  const input = req || {};
  if (!Array.isArray(rules) || rules.length === 0) return null;
  if (input.hard_deny === true) return null;
  if (input.truncated === true || input.kind === "unknown") return null;
  if ((input.kind || "command") !== "command") return null;

  const analysis = analyzeSegments(input, parsed);
  if (!analysis.ok || analysis.hasSubst) return null;

  let firstMatched = null;
  for (const segment of analysis.segments) {
    const cand = deriveSegment(segment);
    if (!cand.allowlistable) return null;
    const rule = rules.find(
      (r) => r && String(r.kind) === cand.kind && String(r.pattern) === cand.pattern && isScopeOk(r.scope, input.member_id),
    );
    if (!rule) return null;
    if (!firstMatched) firstMatched = rule;
  }
  return firstMatched;
}
