#!/usr/bin/env node
// Pre-authorized approval evaluator supporting tiered policies:
//   off (L0)      - always deny
//   mailbox (L1)  - allow file writes inside worker mailbox dir + safe read-only commands
//   worktree (L2) - L1 + file writes inside isolated worker worktree + safe local test/build commands
// Appends every allow to <task-dir>/audit.log. Exportable for zero-spawn use by coord-wait.mjs.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const VALID_POLICIES = new Set(["off", "mailbox", "worktree"]);

// Absolute catastrophic red lines — NEVER bypassed by any model
const HARD_DANGEROUS_COMMAND_CHECKS = [
  { re: /\b(sudo|runas|gsudo)\b|Start-Process\s+-Verb\s+RunAs/i, reason: "privilege escalation" },
  { re: /\b(Format-Volume|diskpart|shutdown|reboot)\b|\brm\s+-[a-z]*r[a-z]*f\b|\bRemove-Item\b[^\n]*-Recurse[^\n]*-Force/i, reason: "catastrophic destructive command" },
  { re: /\bgit\s+(push|reset\s+--hard|clean\s+-[a-z]*f|rebase)\b/i, reason: "remote/history-rewriting git command" },
];

// Soft-caution checks — routed to Layer 3 Approver LLM (grayArea: true) instead of immediate human escalation
const GRAY_CAUTION_COMMAND_CHECKS = [
  { re: /[&<]|`(?![nrt](?:["'`\s]|$))|(\|\|)|(?<!=)>/, reason: "meta-character (redirect/background/backtick/or-chain)" },
  { re: /(^|[\\/\s"'])\.\.([\\/]|$|\s)/, reason: "path traversal (..)" },
  { re: /\b(curl|wget|Invoke-WebRequest|Invoke-RestMethod|ssh|scp|sftp|ftp|telnet|ncat?|git\s+clone|npm\s+(i|install)|pnpm\s+add|yarn\s+add|pip\s+install)\b/i, reason: "network/package operation" },
  { re: /\b(rm|del|erase|rmdir|rd|format(?![-:])|taskkill|kill|Stop-Process|Remove-Item)\b/i, reason: "file/process removal" },
  { re: /\bgit\s+(reset|clean|checkout|restore|commit|merge|cherry-pick)\b/i, reason: "local mutating git command" },
];

const L1_READONLY_CMD_RE =
  /^\s*(?:git\s+(?:status|diff|log|show|rev-parse)\b(?!(?:[^\n]*--output)|(?:[^\n]*\s-o(?:\s|=|$)))|ls\b|dir\b|pwd\b|cat\b|type\b|head\b|tail\b|wc\b|rg\b|grep\b|findstr\b|Select-String\b|Get-Content\b|Get-ChildItem\b|pebrel\s+(?:env|pane\s+list|agent\s+list|ctl\s+snapshot)\b|node\s+["']?[^\s"']*mailbox\.mjs["']?\s+(?:status|check|job-list)\b)/i;

const L2_DEV_CMD_RE =
  /^\s*(?:node\s+["']?[^\s"']*build-lock\.mjs["']?(?:\s+--[^\s]+(?:\s+["']?[^\s"']+["']?)?)*\s+--\s+)?(?:cargo\s+(?:test|check|clippy|fmt|build)\b|npm\s+(?:test|run)\b|pnpm\s+(?:test|run)\b|yarn\s+test\b|pytest\b|python3?\s+-m\s+(?:pytest|unittest)\b|node\s+(?:--test\b|--check\b|(?!"?-e\b)(?!"?--eval\b)(?!"?-p\b)(?!"?--print\b)["']?[^\s"']+\.(?:m?js|cjs)["']?(?:\s|$))|rustfmt\s+--check\b)/i;

// Deterministic read-only chain detection: inspection commands joined by `;` or `|`.
// Mirrors the approver guard policy (read-only multi-statement inspection is safe)
// so these never require a Layer-3 LLM judgment.
const READONLY_CHAIN_HEADS = new Set([
  "git", "ls", "dir", "pwd", "cat", "type", "head", "tail", "wc", "rg", "grep", "findstr",
  "sed", "find", "unzip", "command", "which", "where", "test", "echo", "printf",
  "cut", "tr", "diff", "cmp", "select-string", "get-content", "get-childitem",
  "test-path", "resolve-path", "get-item", "get-location", "select-object", "where-object",
  "sort-object", "measure-object", "format-table", "format-list", "out-string",
]);
const GIT_READONLY_SUBCOMMANDS = new Set([
  "status", "diff", "log", "show", "rev-parse", "ls-tree", "ls-files", "blame", "describe",
  "cat-file", "show-ref", "for-each-ref",
]);
const GIT_BRANCH_LIST_FLAGS = new Set([
  "-v", "-vv", "-a", "-r", "-l", "--list", "--show-current", "--contains", "--merged",
  "--no-merged", "--sort",
]);

function stripExecutable(token) {
  let name = String(token || "").replace(/^["']|["']$/g, "").replace(/\\/g, "/");
  name = name.split("/").pop() || "";
  if (/\.(exe|cmd|bat|ps1)$/i.test(name)) name = name.replace(/\.[^.]+$/, "");
  return name.toLowerCase();
}

function gitSubcommand(tokens) {
  let i = 1;
  while (i < tokens.length) {
    const t = tokens[i];
    if (!t.startsWith("-")) return { sub: t.toLowerCase(), args: tokens.slice(i + 1) };
    if (t === "-C" || t === "-c" || t === "--git-dir" || t === "--work-tree" || t === "--namespace") i += 2;
    else i += 1;
  }
  return { sub: "", args: [] };
}

function isSafeReadonlySegment(segment, policy) {
  const tokens = segment.match(/"[^"]*"|'[^']*'|\S+/g) || [];
  if (tokens.length === 0) return true;
  const head = stripExecutable(tokens[0]);
  if (!head || head.includes("=")) return false;
  if (!READONLY_CHAIN_HEADS.has(head)) return false;

  if (head === "git") {
    if (tokens.some((t) => t === "-c" || t.startsWith("--config-env") || t === "--exec-path")) return false;
    const { sub, args } = gitSubcommand(tokens);
    if (!sub) return false;
    if (args.some((a) => a === "--output" || a.startsWith("--output=") || a === "-o" || /^-o.+/.test(a))) return false;
    if (GIT_READONLY_SUBCOMMANDS.has(sub)) return true;
    if (policy === "worktree" && (sub === "add" || sub === "commit")) return true;
    if (sub === "branch") return args.every((a) => GIT_BRANCH_LIST_FLAGS.has(a));
    return false;
  }
  if (head === "sed") {
    const hasQuiet = tokens.some((t) => t === "-n" || t === "--quiet" || t === "--silent" || /^-[a-zA-Z]*n[a-zA-Z]*$/.test(t));
    const mutates = tokens.some((t) => t === "-i" || t.startsWith("--in-place") || /^-[a-zA-Z]*i[a-zA-Z]*$/.test(t));
    const executes = tokens.some((t) => /\d*e\s/.test(t) || /(^|[\s;])e\s/.test(t));
    const writes = tokens.some((t) => /\d*w\s/.test(t) || /(^|[\s;])w\s/.test(t));
    return hasQuiet && !mutates && !executes && !writes;
  }
  if (head === "find") {
    return !tokens.some((t) => /^-(delete|exec|execdir|ok|okdir|fprint|fprintf|fls)$/.test(t));
  }
  if (head === "unzip") return tokens.includes("-l");
  return true;
}

export function isSafeReadonlyChain(prompt, policy) {
  const text = String(prompt || "");
  if (!text.trim()) return false;
  if (/[<>&`{}]|\$\(|\$\{|\r|\n/.test(text)) return false;
  const segments = text.split(/[;|]/).map((s) => s.trim()).filter(Boolean);
  if (segments.length === 0) return false;
  return segments.every((seg) => isSafeReadonlySegment(seg, policy));
}

function normalizeForCompare(p) {
  const resolved = path.resolve(String(p)).replace(/[\\/]+$/, "");
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

export function isPathInsideRoot(candidatePath, rootPath) {
  const normCand = normalizeForCompare(candidatePath);
  const normRoot = normalizeForCompare(rootPath);
  if (normCand === normRoot) return true;
  const rel = path.relative(normRoot, normCand);
  return Boolean(rel) && !rel.startsWith("..") && !path.isAbsolute(rel);
}

function isInsideAny(candidatePath, roots) {
  return roots.some((root) => isPathInsideRoot(candidatePath, root));
}

function resolveCandidatePath(rawToken, cwd) {
  const token = String(rawToken || "").trim().replace(/^["']|["']$/g, "");
  if (!token) return null;
  if (/^[a-z]+:\/\//i.test(token)) return null;
  if (/^~[\\/]/.test(token)) {
    return path.resolve(os.homedir(), token.slice(2));
  }
  if (/^[A-Za-z]:[\\/]/.test(token)) return path.resolve(token);
  if (token.startsWith("/")) {
    // Handle Git Bash /f/MyProjects/... style paths on Windows
    if (process.platform === "win32" && /^\/([A-Za-z])\/(.*)$/.test(token)) {
      const m = /^\/([A-Za-z])\/(.*)$/.exec(token);
      return path.resolve(`${m[1].toUpperCase()}:\\${m[2]}`);
    }
    return path.resolve(token);
  }
  return path.resolve(cwd, token);
}

function extractPathTokens(text) {
  const pathTokens = new Set();
  for (const m of text.matchAll(/\b[A-Za-z]:[\\/][^\s"'|;<>`]*/g)) pathTokens.add(m[0]);
  for (const m of text.matchAll(/(?:^|[\s"'(])(\/[^\s"'|;<>`]+)/g)) pathTokens.add(m[1]);
  const absTokens = [...pathTokens].map((t) => t.replace(/\\/g, "/"));
  for (const m of text.matchAll(/(?:[A-Za-z0-9_.-]+[\\/])+[A-Za-z0-9_.-]+/g)) {
    const rel = m[0].replace(/\\/g, "/");
    if (absTokens.some((abs) => abs === rel || abs.endsWith(`/${rel}`))) continue;
    pathTokens.add(m[0]);
  }
  return [...pathTokens];
}

export function evaluatePreauth(opts) {
  const taskDir = opts.taskDir ? path.resolve(String(opts.taskDir)) : null;
  if (!taskDir) {
    return { decision: "deny", reason: "missing-task-dir" };
  }

  let policy = String(opts.policy || (opts.enable ? "mailbox" : "off")).toLowerCase();
  if (!VALID_POLICIES.has(policy)) {
    return { decision: "deny", reason: `invalid-policy (${policy})` };
  }
  if (policy === "off") {
    return {
      decision: "deny",
      reason: "preauth-disabled (policy=off; pass --policy mailbox|worktree or --enable)",
    };
  }

  const cwd = path.resolve(String(opts.cwd || process.cwd()));
  const kind = String(opts.kind || "generic").toLowerCase(); // file-write | file-read | folder-trust | command | generic | unknown
  const prompt = String(opts.prompt || "").trim();
  const targetPath = opts.targetPath ? String(opts.targetPath).trim() : null;
  const max = Number(opts.max ?? (policy === "worktree" ? 16 : 8));
  const auditPath = path.join(taskDir, "audit.log");

  if (opts.truncated) {
    return { decision: "deny", reason: "truncated-prompt (full command/path must be visible)" };
  }
  if (kind === "unknown") {
    return { decision: "deny", reason: "unrecognized-prompt (escalate to human)" };
  }
  if (!prompt && !targetPath) {
    return { decision: "deny", reason: "empty-prompt" };
  }

  // Build allowed write roots and read roots
  const scopeList = Array.isArray(opts.scope) ? opts.scope : opts.scope ? [opts.scope] : [];
  const allowRootList = Array.isArray(opts.allowRoots) ? opts.allowRoots : [];
  const worktreeList = Array.isArray(opts.worktrees) ? opts.worktrees : opts.worktree ? [opts.worktree] : [];
  const readRootList = Array.isArray(opts.readRoots) ? opts.readRoots : opts.readRoot ? [opts.readRoot] : [];

  const mailboxRoots = (scopeList.length > 0 ? scopeList : [taskDir]).map((p) => path.resolve(cwd, String(p)));
  const writeRoots = [
    ...mailboxRoots,
    ...allowRootList.map((p) => path.resolve(cwd, String(p))),
    ...(policy === "worktree" ? worktreeList.map((p) => path.resolve(cwd, String(p))) : []),
  ];
  const readRoots = [
    ...writeRoots,
    taskDir,
    ...readRootList.map((p) => path.resolve(cwd, String(p))),
  ];

  // Evaluate based on action kind
  let ruleMatched = "";
  let auditSubject = "";

  if (kind === "file-write") {
    if (!targetPath) {
      return { decision: "deny", reason: "missing-target-path (file write path not visible)" };
    }
    if (/(^|[\\/\s])\.\.([\\/]|$)/.test(targetPath)) {
      return { decision: "deny", reason: "path traversal (..)", targetPath };
    }
    const resolved = resolveCandidatePath(targetPath, cwd);
    if (!resolved) {
      return { decision: "deny", reason: "unresolvable-target-path", targetPath };
    }
    if (!isInsideAny(resolved, writeRoots)) {
      return {
        decision: "deny",
        reason: "out-of-scope write path",
        targetPath,
        resolved,
        writeRoots,
      };
    }
    ruleMatched = `auto:${policy}:file-write`;
    auditSubject = `file-write:${resolved}`;
  } else if (kind === "file-read") {
    if (!targetPath) {
      return { decision: "deny", reason: "missing-target-path (file read path not visible)" };
    }
    if (/(^|[\\/\s])\.\.([\\/]|$)/.test(targetPath)) {
      return { decision: "deny", reason: "path traversal (..)", targetPath };
    }
    const resolved = resolveCandidatePath(targetPath, cwd);
    if (!resolved) {
      return { decision: "deny", reason: "unresolvable-target-path", targetPath };
    }
    if (!isInsideAny(resolved, readRoots)) {
      return {
        decision: "deny",
        reason: "out-of-scope read path",
        targetPath,
        resolved,
        readRoots,
      };
    }
    ruleMatched = `auto:${policy}:file-read`;
    auditSubject = `file-read:${resolved}`;
  } else if (kind === "folder-trust") {
    const rawTargets =
      Array.isArray(opts.targetPaths) && opts.targetPaths.length > 0
        ? opts.targetPaths.map((p) => String(p).trim()).filter(Boolean)
        : targetPath
          ? [targetPath]
          : [];
    if (rawTargets.length === 0) {
      return { decision: "deny", reason: "missing-folder-path (trust target not visible)" };
    }
    const trustRoots = [
      ...worktreeList.map((p) => path.resolve(cwd, String(p))),
      ...allowRootList.map((p) => path.resolve(cwd, String(p))),
      ...readRootList.map((p) => path.resolve(cwd, String(p))),
      taskDir,
    ];
    const resolvedAll = [];
    for (const tp of rawTargets) {
      if (/(^|[\\/\s])\.\.([\\/]|$)/.test(tp)) {
        return { decision: "deny", reason: "path traversal (..)", targetPath: tp };
      }
      const resolved = resolveCandidatePath(tp, cwd);
      if (!resolved) {
        return { decision: "deny", reason: "unresolvable-folder-path", targetPath: tp };
      }
      if (!isInsideAny(resolved, trustRoots)) {
        return {
          decision: "deny",
          reason: "untrusted-folder (only explicit worktree/read-root/task-dir folders may be auto-trusted)",
          targetPath: tp,
          resolved,
          trustRoots,
        };
      }
      resolvedAll.push(resolved);
    }
    ruleMatched = `auto:${policy}:folder-trust`;
    auditSubject = `folder-trust:${resolvedAll.join(",")}`;
  } else {
    // Command or generic prompt text — ALWAYS check catastrophic hard red lines first
    for (const c of HARD_DANGEROUS_COMMAND_CHECKS) {
      if (c.re.test(prompt)) {
        return { decision: "deny", hardDeny: true, grayArea: false, reason: c.reason };
      }
    }

    if (kind === "command") {
      // Deterministic read-only chains bypass soft-caution routing: every segment must
      // be an inspection command (or a worktree-local git commit), and red lines above
      // have already been rejected.
      const safeChain = isSafeReadonlyChain(prompt, policy);
      // Soft-caution checks route to Layer 3 Approver LLM for contextual judgment
      if (!safeChain) {
        for (const c of GRAY_CAUTION_COMMAND_CHECKS) {
        if (c.re.test(prompt)) {
          return {
            decision: "deny",
            hardDeny: false,
            grayArea: true,
            reason: c.reason,
            command: prompt.slice(0, 400),
            auditSubject: `cmd:${prompt}`,
          };
        }
        }
      }
      const cmdRoots = readRoots;
      for (const token of extractPathTokens(prompt)) {
        const resolved = resolveCandidatePath(token, cwd);
        if (resolved && !isInsideAny(resolved, cmdRoots)) {
          return {
            decision: "deny",
            hardDeny: false,
            grayArea: true,
            reason: "out-of-scope path (requires approver judgment)",
            path: token,
            resolved,
            roots: cmdRoots,
            command: prompt.slice(0, 400),
            auditSubject: `cmd:${prompt}`,
          };
        }
      }
      // PowerShell interpolation `$(...)` / `${...}`, semicolon-chained statements, or single pipe `|`
      // (only reached AFTER passing all hard red lines & path-scope checks) -> gray-area eligible for Approver small-model guard,
      // unless every chained segment is deterministic read-only inspection.
      if (!safeChain && /\$\(|\$\{|[;|]/.test(prompt)) {
        return {
          decision: "deny",
          hardDeny: false,
          grayArea: true,
          reason: /\$\(|\$\{/.test(prompt)
            ? "shell-interpolation (gray-area; requires approver model or human)"
            : /;/.test(prompt)
              ? "semicolon-command (gray-area; requires approver model or human)"
              : "pipe-command (gray-area; requires approver model or human)",
          command: prompt.slice(0, 400),
          auditSubject: `cmd:${prompt}`,
        };
      }
      const allowedCmd =
        safeChain ||
        L1_READONLY_CMD_RE.test(prompt) ||
        (policy === "worktree" && L2_DEV_CMD_RE.test(prompt));
      if (!allowedCmd) {
        return {
          decision: "deny",
          hardDeny: false,
          grayArea: true,
          reason: `command-not-in-${policy}-allowlist`,
          command: prompt.slice(0, 240),
          auditSubject: `cmd:${prompt}`,
        };
      }
      ruleMatched = safeChain ? `auto:${policy}:readonly-chain` : `auto:${policy}:command`;
      auditSubject = `cmd:${prompt}`;
    } else {
      // Legacy generic prompt mode (for direct CLI callers)
      if (/\|/.test(prompt)) {
        return { decision: "deny", hardDeny: true, grayArea: false, reason: "meta-character (pipe)" };
      }
      const genericRoots = [...writeRoots, taskDir];
      for (const token of extractPathTokens(prompt)) {
        const resolved = resolveCandidatePath(token, cwd);
        if (resolved && !isInsideAny(resolved, genericRoots)) {
          return { decision: "deny", hardDeny: true, grayArea: false, reason: "out-of-scope path", path: token, resolved, roots: genericRoots };
        }
      }
      ruleMatched = `auto:${policy}:visible-prompt`;
      auditSubject = prompt;
    }
  }

  return recordAuditAllow({
    taskDir,
    policy,
    ruleMatched,
    auditSubject,
    max,
    pane: opts.pane,
    generation: opts.generation,
    dryRun: opts.dryRun,
  });
}

export function recordAuditAllow(opts) {
  const taskDir = path.resolve(String(opts.taskDir));
  const auditPath = path.join(taskDir, "audit.log");
  const policy = String(opts.policy || "mailbox");
  const max = Number(opts.max ?? (policy === "worktree" ? 16 : 8));
  const ruleMatched = String(opts.ruleMatched || "auto:custom");
  const auditSubject = String(opts.auditSubject || "").trim();

  // Cap & repeat-prompt protection
  let auditLines = [];
  try {
    auditLines = fs.readFileSync(auditPath, "utf8").split(/\r?\n/).filter(Boolean);
  } catch {}
  if (auditLines.length >= max) {
    return { decision: "deny", hardDeny: true, grayArea: false, reason: "approval-cap-reached", approvals: auditLines.length, max };
  }

  const paneKey = String(opts.pane ?? "?");
  const esc = (s) => String(s).replace(/\\/g, "\\\\").replace(/"/g, '\\"').replace(/\r?\n/g, "\\n");
  const normalizedSubject = esc(auditSubject);

  // Check last audit entry for the SAME pane to prevent rapid loops / prompt re-appearance (<30s);
  // periodic scheduled status checks (>=30s apart) are allowed cleanly.
  const repeatWindowMs = Number(opts.repeatWindowMs ?? 30_000);
  for (let i = auditLines.length - 1; i >= 0; i -= 1) {
    const line = auditLines[i];
    if (!line.includes(`| pane=${paneKey} |`)) continue;
    const m = line.match(/prompt="((?:[^"\\]|\\.)*)"/);
    if (m && m[1].trim() === normalizedSubject) {
      const tsMatch = /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?)/.exec(line);
      const prevMs = tsMatch ? Date.parse(tsMatch[1]) : NaN;
      const elapsedMs = Number.isFinite(prevMs) ? Date.now() - prevMs : 0;
      if (elapsedMs < repeatWindowMs) {
        return {
          decision: "deny",
          hardDeny: true,
          grayArea: false,
          reason: "repeat-prompt (already approved within 30s on this pane; possible loop or injection)",
        };
      }
    }
    break;
  }

  const auditLine = `${new Date().toISOString()} | pane=${paneKey} | gen=${opts.generation ?? "?"} | policy=${policy} | prompt="${normalizedSubject}" | rule="${esc(ruleMatched)}"`;
  if (!opts.dryRun) {
    fs.mkdirSync(taskDir, { recursive: true });
    fs.appendFileSync(auditPath, `${auditLine}\n`, "utf8");
  }
  return {
    decision: "allow",
    policy,
    rule: ruleMatched,
    approvals: auditLines.length + 1,
    max,
    line: auditLine,
    auditPath,
  };
}

function parseCliArgs(argv) {
  const out = { scope: [], "allow-root": [], worktree: [], "read-root": [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (!a.startsWith("--")) continue;
    const m = a.match(/^--([^=]+)=(.*)$/);
    const key = m ? m[1] : a.slice(2);
    let val = m ? m[2] : true;
    if (!m) {
      const next = argv[i + 1];
      if (next !== undefined && !next.startsWith("--")) {
        val = next;
        i++;
      }
    }
    if (["scope", "allow-root", "worktree", "read-root"].includes(key)) out[key].push(String(val));
    else out[key] = val;
  }
  return out;
}

const isMain =
  process.argv[1] &&
  path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isMain) {
  const args = parseCliArgs(process.argv.slice(2));
  const taskDir = args["task-dir"] ? path.resolve(String(args["task-dir"])) : null;
  if (!taskDir) {
    console.error(
      'Usage: node preauth.mjs --task-dir <dir> [--policy off|mailbox|worktree | --enable] [--kind file-write|command|generic] [--target <path>] [--prompt "<text>"] [--scope <dir>] [--worktree <dir>] [--read-root <dir>]',
    );
    process.exit(2);
  }
  const prompt = args["prompt-file"]
    ? fs.readFileSync(path.resolve(String(args["prompt-file"])), "utf8")
    : String(args.prompt ?? "");
  const result = evaluatePreauth({
    taskDir,
    policy: args.policy,
    enable: Boolean(args.enable),
    kind: args.kind || (args.target ? "file-write" : "generic"),
    targetPath: args.target || null,
    prompt,
    cwd: args.cwd || process.cwd(),
    scope: args.scope,
    allowRoots: args["allow-root"],
    worktrees: args.worktree,
    readRoots: args["read-root"],
    max: args.max != null ? Number(args.max) : undefined,
    pane: args.pane,
    generation: args.generation,
    truncated: Boolean(args.truncated),
    dryRun: Boolean(args["dry-run"]),
  });
  console.log(JSON.stringify(result, null, 2));
  process.exit(result.decision === "allow" ? 0 : 1);
}
