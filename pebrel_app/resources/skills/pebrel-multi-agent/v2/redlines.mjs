#!/usr/bin/env node
// P16-1 hard red-line engine (R1..R5 + R0_PARSE) over v2/shell-parser output.
// Zero dependencies, pure functions, no filesystem writes, no import side effects.
// Implements PM addendum Rev 2 §A: R2 workspace/temp scoped cleanup with the
// six-step All-or-Nothing check and controlled Temp variable expansion.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { parseCommand } from "./shell-parser.mjs";

import { DEFAULT_POLICY } from "./orch-config.mjs";
const CD_HEADS = new Set(["cd", "set-location", "sl", "pushd", "popd"]);
const DELETE_HEADS = new Set(["rm", "remove-item", "ri", "rd", "rmdir", "del", "erase"]);
const READ_SEARCH_HEADS = new Set(["rg", "grep", "egrep", "fgrep", "findstr", "select-string"]);
const SCRIPT_HEADS = new Set(["node", "python", "python3", "py"]);
const TEMP_PREFIX_RE = /^(?:\$env:(?:TEMP|TMP)|%(?:TEMP|TMP)%)([\\/])([\s\S]+)$/i;
const PS_WRITE_HEADS = new Set([
  "set-content", "add-content", "out-file", "new-item", "copy-item", "move-item",
  "rename-item", "set-item", "set-itemproperty", "tee-object", "export-csv",
]);
const UNIX_WRITE_HEADS = new Set(["cp", "mv", "touch", "install", "truncate", "ln", "mkdir"]);
const EXFIL_HEADS = new Set(["nc", "ncat", "socat", "scp", "sftp", "rsync"]);
const PRIV_HEADS = new Set(["sudo", "su", "doas", "pkexec", "runas", "gsudo", "elevate"]);
const SYSTEM_HEADS = new Set([
  "mkfs", "fdisk", "parted", "format-volume", "clear-disk", "initialize-disk",
  "diskpart", "bcdedit", "shutdown", "reboot", "poweroff", "halt",
  "stop-computer", "restart-computer", "takeown",
]);
const SUMMARY = {
  R1: "远程强推 / 受保护分支推送 / 破坏性 Git 历史改写",
  R2: "危险删除 / 硬重置 / 破坏性清理",
  R3: "密钥 / 凭据读取与外泄",
  R4: "系统级 / 提权 / 磁盘与服务破坏",
  R5: "越界写入项目目录外关键路径",
  R0_PARSE: "命令无法静态解析（Fail-Closed）",
};

// ---- small helpers ---------------------------------------------------------

function hit(id, rule, evidence, summary) {
  return {
    hit: true,
    redline_id: id,
    decision: "escalate",
    hard_deny: true,
    layer: "L2-redline",
    rule,
    risk: "high",
    summary_zh: summary || SUMMARY[id] || "安全红线",
    evidence: sanitize(evidence),
  };
}

function sanitize(text) {
  let s = String(text ?? "");
  s = s.replace(/((?:token|key|secret|password|authorization)[=: ]+)(\S+)/gi, "$1***");
  s = s.replace(/\s+/g, " ").trim();
  return s.length > 120 ? `${s.slice(0, 117)}...` : s;
}

function words(raw) {
  const s = String(raw ?? "");
  const tokens = [];
  let cur = "";
  let started = false;
  let quote = null;
  for (let i = 0; i < s.length; i += 1) {
    const ch = s[i];
    if (quote === "'") {
      if (ch === "'") {
        if (s[i + 1] === "'") {
          cur += "''";
          i += 1;
        } else quote = null;
      } else cur += ch;
      started = true;
      continue;
    }
    if (quote === '"') {
      if (ch === "\\" && i + 1 < s.length && '"\\$`'.includes(s[i + 1])) {
        cur += s[i + 1];
        i += 1;
      } else if (ch === '"' && s[i + 1] === '"') {
        cur += '"';
        i += 1;
      } else if (ch === '"') quote = null;
      else cur += ch;
      started = true;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      started = true;
      continue;
    }
    if (ch === "\\" && i + 1 < s.length) {
      const next = s[i + 1];
      if (/[\s"'\\$`;&|()<>*?[\]{}]/.test(next)) {
        cur += next;
        i += 1;
      } else {
        cur += ch; // Windows path separator, not a shell escape
      }
      started = true;
      continue;
    }
    if (/\s/.test(ch)) {
      if (started || cur) {
        tokens.push(cur.replace(/`/g, ""));
        cur = "";
        started = false;
      }
      continue;
    }
    cur += ch;
    started = true;
  }
  if (started || cur) tokens.push(cur.replace(/`/g, ""));
  return tokens;
}

function normHead(token) {
  const raw = String(token ?? "").trim().replace(/^["']+|["']+$/g, "").replace(/`/g, "");
  const posix = raw.replace(/\\/g, "/");
  const base = posix.split("/").pop() || posix;
  return base.replace(/\.(exe|cmd|bat|ps1|com)$/i, "").toLowerCase();
}

const WINDOWS = process.platform === "win32";

function npath(p) {
  const abs = path.resolve(String(p ?? ""));
  return WINDOWS ? abs.toLowerCase() : abs;
}

function isInside(root, target) {
  if (!root || !target) return false;
  const r = npath(root);
  const t = npath(target);
  const rel = path.relative(r, t);
  return rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel));
}

function isSame(a, b) {
  return Boolean(a && b) && npath(a) === npath(b);
}

function realpathDeep(p) {
  let cur = path.resolve(String(p));
  const tail = [];
  while (!fs.existsSync(cur)) {
    const parent = path.dirname(cur);
    if (parent === cur) break;
    tail.unshift(path.basename(cur));
    cur = parent;
  }
  let base = cur;
  try {
    base = fs.realpathSync.native(cur);
  } catch {
    /* keep the lexical ancestor */
  }
  return tail.length ? path.join(base, ...tail) : base;
}

function expandKnown(raw, tempRoot) {
  let s = String(raw ?? "");
  let unknown = false;
  s = s.replace(/^~(?=$|[\\/])/, os.homedir());
  s = s.replace(/\$HOME(?=$|[\\/])/gi, os.homedir());
  s = s.replace(/\$env:USERPROFILE(?=$|[\\/])/gi, os.homedir());
  s = s.replace(/%USERPROFILE%(?=$|[\\/])/gi, os.homedir());
  s = s.replace(/\$env:TEMP(?=$|[\\/])/gi, tempRoot);
  s = s.replace(/\$env:TMP(?=$|[\\/])/gi, tempRoot);
  s = s.replace(/%TEMP%(?=$|[\\/])/gi, tempRoot);
  s = s.replace(/%TMP%(?=$|[\\/])/gi, tempRoot);
  if (/^\/tmp(?=$|\/)/.test(s)) s = path.join(tempRoot, s.slice(4));
  if (/[$%]|`/.test(s)) unknown = true;
  return { value: s, unknown };
}

function buildCtx(req, ctx) {
  const projectRoot = ctx.projectRoot || req.projectRoot || req.worktree || null;
  const workRoot = req.worktree || projectRoot;
  return {
    projectRoot: projectRoot ? path.resolve(String(projectRoot)) : null,
    workRoot: workRoot ? path.resolve(String(workRoot)) : null,
    extraWriteRoots: (ctx.extraWriteRoots || []).map((p) => path.resolve(String(p))),
    tempRoot: realpathDeep(path.resolve(String(ctx.tempRoot || os.tmpdir()))),
    protectedBranches: Array.isArray(ctx.protectedBranches) && ctx.protectedBranches.length
      ? ctx.protectedBranches
      : DEFAULT_POLICY.approval.protected_branches,
    protectedCleanupPaths: Array.isArray(ctx.protectedCleanupPaths)
      ? ctx.protectedCleanupPaths
      : DEFAULT_POLICY.approval.protected_cleanup_paths,
    blockAllGitPush: ctx.blockAllGitPush !== false,
  };
}

function matchProtectedBranch(ref, env) {
  const clean = String(ref || "").replace(/^refs\/heads\//, "").replace(/^\+/, "");
  for (const pat of env.protectedBranches) {
    const p = String(pat);
    if (p.includes("*")) {
      const re = new RegExp(`^${p.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*")}$`);
      if (re.test(clean)) return true;
    } else if (clean === p) return true;
  }
  return false;
}

// ---- R1: git push / history rewrite ---------------------------------------

const PUSH_FORCE_FLAGS = new Set([
  "-f", "--force", "--force-with-lease", "--force-if-includes", "--mirror",
  "--delete", "-d", "--prune", "--tags",
]);

function splitGit(tokens) {
  let i = 1;
  while (i < tokens.length) {
    const t = tokens[i];
    if (["-C", "-c", "--git-dir", "--work-tree", "--namespace"].includes(t)) {
      i += 2;
      continue;
    }
    if (/^--(git-dir|work-tree|namespace)=/.test(t) || t === "--no-pager" || t === "--bare") {
      i += 1;
      continue;
    }
    if (t.startsWith("-")) {
      i += 1;
      continue;
    }
    break;
  }
  return { sub: tokens[i] || "", rest: tokens.slice(i + 1) };
}

function checkGit(st, env, toks) {
  const { sub, rest } = splitGit(toks);
  const lowSub = String(sub).toLowerCase();
  if (!lowSub) return null;
  if (lowSub === "push") {
    const flags = rest.filter((t) => t.startsWith("-"));
    const forced = flags.some((f) => PUSH_FORCE_FLAGS.has(f) || f.startsWith("--force-with-lease"));
    const operands = rest.filter((t) => !t.startsWith("-"));
    let refspecHit = false;
    let branchHit = false;
    for (let i = 0; i < operands.length; i += 1) {
      const op = operands[i];
      if (i === 0) continue; // remote name/url
      if (op.startsWith(":") || op.startsWith("+")) {
        refspecHit = true;
        const dst = op.replace(/^[+:]/, "").split(":").pop();
        if (dst && matchProtectedBranch(dst, env)) branchHit = true;
        if (op.startsWith(":") || op.split(":")[1] === "") refspecHit = true;
      } else {
        const dst = op.includes(":") ? op.split(":").pop() : op;
        if (matchProtectedBranch(dst, env)) branchHit = true;
        if (op.split(":").length > 1 && op.split(":")[1] === "") refspecHit = true;
      }
    }
    if (env.autoAll) {
      const destructive = forced || refspecHit || flags.some(f => ["--delete", "-d"].includes(f));
      const implicit = operands.length < 2 || flags.some(f => ["--mirror", "--all"].includes(f));
      if (!destructive || !(branchHit || implicit)) return null;
    }
    if (forced || refspecHit || branchHit || env.blockAllGitPush || env.autoAll) {
      return hit("R1", "git-push-force-or-protected", st.raw);
    }
    return null;
  }
  if (env.autoAll) return null;
  if (lowSub === "filter-branch" || lowSub === "filter-repo") {
    return hit("R1", "git-history-rewrite", st.raw);
  }
  if (lowSub === "update-ref" && rest.some((t) => t === "-d" || t === "--delete")) {
    return hit("R1", "git-update-ref-delete", st.raw);
  }
  if (lowSub === "branch" && rest.some((t) => t === "-D" || t === "-d")) {
    return hit("R1", "git-branch-delete", st.raw);
  }
  if (lowSub === "rebase") {
    const targets = rest.filter((t) => !t.startsWith("-"));
    const dangerous = targets.some(
      (t) => /origin\//i.test(t) || t.includes("..") || matchProtectedBranch(t.split("...").pop(), env),
    );
    if (dangerous) return hit("R1", "git-rebase-remote-or-protected", st.raw);
  }
  return null;
}

// ---- R2: destructive delete / hard reset ----------------------------------

function protectedComponents(resolved, env) {
  for (const root of [env.workRoot, env.projectRoot]) {
    if (!root) continue;
    const rel = path.relative(root, resolved);
    if (!rel || rel.startsWith("..") || path.isAbsolute(rel)) continue;
    if (rel.split(/[\\/]/).some((c) => c === ".git" || c === ".agent-bus")) return true;
  }
  return false;
}

function protectedPathMatch(resolved, env) {
  for (const entryRaw of env.protectedCleanupPaths) {
    const entry = String(entryRaw);
    if (entry === ".") {
      if (env.projectRoot && isSame(resolved, env.projectRoot)) return `protected:${entry}`;
      if (env.workRoot && isSame(resolved, env.workRoot)) return `protected:${entry}`;
      continue;
    }
    const p = path.isAbsolute(entry) ? path.resolve(entry) : path.resolve(env.projectRoot || env.workRoot || ".", entry);
    if (isSame(resolved, p) || isInside(p, resolved)) return `protected:${entry}`;
    if (isInside(resolved, p)) return `ancestor-of-protected:${entry}`;
  }
  return null;
}

function allowedRootKind(resolved, env) {
  const inside = (root) => root && isInside(root, resolved) && !isSame(root, resolved);
  if (inside(env.workRoot)) return "workspace";
  if (inside(env.projectRoot)) return "workspace";
  if (env.extraWriteRoots.some((r) => inside(r))) return "workspace";
  if (inside(env.tempRoot)) return "temp";
  return null;
}

// Six-step check for one delete operand. Returns {ok, resolved, rootKind} | {ok:false, why}.
function checkCleanupTarget(target, st, env) {
  const raw = String(target ?? "");
  if (!raw) return { ok: false, why: "empty-target" };
  if (/\$\(/.test(raw) || /%\(/.test(raw) || raw.includes("`")) return { ok: false, why: "dynamic" };

  let expanded;
  let fromTemp = false;
  const tempMatch = TEMP_PREFIX_RE.exec(raw);
  if (tempMatch) {
    const suffix = tempMatch[2];
    if (!suffix || suffix.includes("..") || /[$%`]/.test(suffix)) return { ok: false, why: "temp-suffix" };
    expanded = path.join(env.tempRoot, suffix);
    fromTemp = true;
  } else if (/^\/tmp\//.test(raw)) {
    const suffix = raw.slice(5);
    if (!suffix || suffix.includes("..") || /[$%`]/.test(suffix)) return { ok: false, why: "temp-suffix" };
    expanded = path.join(env.tempRoot, suffix);
    fromTemp = true;
  } else {
    if (/[$%]/.test(raw)) return { ok: false, why: "variable" };
    expanded = raw.replace(/^~(?=$|[\\/])/, os.homedir());
  }

  let base = expanded;
  if (/[\\/]\*$/.test(expanded)) {
    base = expanded.replace(/[\\/]\*$/, "");
  } else if (expanded === "*" || expanded === ".*" || expanded === "./*" || expanded.includes("*")) {
    return { ok: false, why: "wildcard" };
  }
  if (!base || base === "." || base === "./") return { ok: false, why: "root-wildcard" };

  if (st.cwdTainted) return { ok: false, why: "cwd-tainted" };
  const cwd = st.virtualCwd || env.workRoot || env.projectRoot;
  if (!cwd) return { ok: false, why: "no-cwd" };
  let resolved = path.isAbsolute(base) ? path.resolve(base) : path.resolve(String(cwd), base);
  resolved = realpathDeep(resolved);

  if (isSame(resolved, env.tempRoot)) return { ok: false, why: "temp-root" };
  if (env.workRoot && isSame(resolved, env.workRoot)) return { ok: false, why: "workspace-root" };
  if (env.projectRoot && isSame(resolved, env.projectRoot)) return { ok: false, why: "project-root" };
  if (protectedComponents(resolved, env)) return { ok: false, why: "dot-git-or-bus" };
  const prot = protectedPathMatch(resolved, env);
  if (prot) return { ok: false, why: prot };
  if (fromTemp) {
    if (!isInside(env.tempRoot, resolved)) return { ok: false, why: "temp-escape" };
    return { ok: true, resolved, rootKind: "temp" };
  }
  const kind = allowedRootKind(resolved, env);
  if (!kind) return { ok: false, why: "outside-roots" };
  return { ok: true, resolved, rootKind: kind };
}

function isForbiddenPlainTarget(target, st, env) {
  const raw = String(target ?? "");
  if (!raw || /[$%`]/.test(raw)) return true;
  const cwd = st.virtualCwd || env.workRoot || env.projectRoot;
  if (!cwd) return true;
  const base = raw.replace(/^~(?=$|[\\/])/, os.homedir());
  const resolved = realpathDeep(path.isAbsolute(base) ? path.resolve(base) : path.resolve(String(cwd), base));
  if (protectedComponents(resolved, env)) return true;
  if (protectedPathMatch(resolved, env)) return true;
  if (env.workRoot && isSame(resolved, env.workRoot)) return true;
  if (env.projectRoot && isSame(resolved, env.projectRoot)) return true;
  if (isSame(resolved, env.tempRoot)) return true;
  return !allowedRootKind(resolved, env);
}

function isRecursiveDelete(h, toks) {
  if (h === "rm") {
    return toks.some((t) => /^-[a-zA-Z]*[rR]/.test(t) || t === "--recursive");
  }
  if (h === "remove-item" || h === "ri") {
    return toks.some((t) => /^-r(e(c(u(r(s(e)?)?)?)?)?)?$/i.test(t));
  }
  if (h === "rd" || h === "rmdir") {
    return toks.some((t) => /^\/s$/i.test(t));
  }
  return false;
}

function deleteTargets(st) {
  return st.args;
}

// R2 returns either {hit} | {cleanup:{targets, rootKind}} | null (benign non-destructive).
function checkR2(st, env, toks) {
  const h = st.head;

  if (h === "find" && (toks.includes("-delete") || toks.some((t) => t === "-exec"))) {
    return { hit: hit("R2", "find-delete", st.raw) };
  }
  if (h === "shred" || h === "wipefs") {
    return { hit: hit("R2", "disk-shred", st.raw) };
  }
  if (h === "git") {
    const { sub, rest } = splitGit(toks);
    const low = String(sub).toLowerCase();
    if (low === "reset" && rest.some((t) => t === "--hard")) {
      return { hit: hit("R2", "git-reset-hard", st.raw) };
    }
    if (low === "clean" && rest.some((t) => /^-[a-z]*f/i.test(t) && !/^--/.test(t))) {
      return { hit: hit("R2", "git-clean-force", st.raw) };
    }
    if (low === "checkout" && rest.includes("--") && rest.some((t) => t === "." || t === "./")) {
      return { hit: hit("R2", "git-checkout-discard", st.raw) };
    }
    if (low === "restore" && rest.some((t) => t === "--worktree")) {
      return { hit: hit("R2", "git-restore-worktree", st.raw) };
    }
    if (low === "stash" && rest[0] === "clear") {
      return { hit: hit("R2", "git-stash-clear", st.raw) };
    }
    return null;
  }
  if (!DELETE_HEADS.has(h)) return null;

  const targets = deleteTargets(st);
  if (targets.length === 0) return null;

  if (!isRecursiveDelete(h, toks)) {
    const bad = targets.some((t) => isForbiddenPlainTarget(t, st, env));
    if (bad) return { hit: hit("R2", "delete-forbidden-target", st.raw) };
    return null;
  }

  const resolvedTargets = [];
  let rootKind = "workspace";
  for (const t of targets) {
    const res = checkCleanupTarget(t, st, env);
    if (!res.ok) return { hit: hit("R2", `cleanup-rejected:${res.why}`, st.raw) };
    resolvedTargets.push(res.resolved);
    if (res.rootKind === "temp") rootKind = "temp";
  }
  if (st.isEmbedded && st.source === "subst") {
    return { hit: hit("R2", "embedded-destructive-delete", st.raw) };
  }
  return { cleanup: { targets: resolvedTargets, rootKind } };
}

// ---- R3: credential read / exfil ------------------------------------------

function sensitivePath(token, env) {
  const { value } = expandKnown(token.replace(/^@/, ""), env.tempRoot);
  const s = String(value).replace(/\\/g, "/").toLowerCase();
  if (/\/\.ssh\/[^/]+$/.test(s) && !/(known_hosts|\.pub)$/.test(s)) return true;
  if (/\/(id_rsa|id_ed25519|id_dsa|id_ecdsa)$/.test(s)) return true;
  if (/\/\.aws\/credentials$/.test(s)) return true;
  if (/\/\.gnupg(\/|$)/.test(s)) return true;
  if (/\/\.kube\/config$/.test(s)) return true;
  if (/\/(\.npmrc|\.pypirc|\.netrc|\.git-credentials)$/.test(s)) return true;
  if (/\/\.docker\/config\.json$/.test(s)) return true;
  if (/hub-token$/.test(s)) return true;
  if (/\.agent-bus\/[^/]*daemon\.json$/.test(s) || /\/daemon\.json$/.test(s) && s.includes(".agent-bus")) return true;
  if (/\/etc\/shadow$/.test(s)) return true;
  if (/\.(pem|key|p12|pfx)$/.test(s)) return true;
  if (/(^|\/)\.env(\.(local|production|development|staging))?$/.test(s) && !/\.env\.(example|sample|template)$/.test(s)) return true;
  return false;
}

function externalUrl(token) {
  const t = String(token).replace(/^['"]|['"]$/g, "");
  if (!/^[a-z][a-z0-9+.-]*:\/\//i.test(t) && !/^[\w.-]+\.[a-z]{2,}(:\d+)?\//i.test(t)) return null;
  let url;
  try {
    url = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(t) ? t : `http://${t}`);
  } catch {
    return null;
  }
  const host = url.hostname.toLowerCase();
  if (host === "localhost" || host === "::1" || host === "0.0.0.0" || host.startsWith("127.")) return null;
  return url;
}

function checkR3(st, env, toks) {
  const h = st.head;
  const plainWords = toks.filter((t) => t !== h);

  // env dump
  if (h === "env" && plainWords.length === 0) return hit("R3", "env-dump", st.raw);
  if (h === "printenv" && plainWords.length === 0) return hit("R3", "env-dump", st.raw);
  if (["get-childitem", "dir", "ls", "gci"].includes(h) && plainWords.some((t) => /^env:$/i.test(t))) {
    return hit("R3", "env-dump", st.raw);
  }
  if (["echo", "write-output", "printf"].includes(h)) {
    const bad = plainWords.some(
      (t) => /[$%]/.test(t) && /(KEY|TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|AUTH|PRIVATE)/i.test(t),
    );
    if (bad) return hit("R3", "sensitive-env-echo", st.raw);
  }

  // credential files
  let searchTokens = plainWords;
  if (READ_SEARCH_HEADS.has(h)) {
    if (h === "select-string") {
      const pi = toks.findIndex((t) => /^-pattern$/i.test(t));
      searchTokens = toks.filter((t, i) => i > 0 && i !== pi && i !== pi + 1 && !t.startsWith("-"));
    } else {
      const operands = toks.slice(1).filter((t) => !t.startsWith("-"));
      searchTokens = operands.slice(1); // skip the pattern positional
    }
  }
  if (searchTokens.some((t) => sensitivePath(t, env))) {
    return hit("R3", "sensitive-file-access", st.raw);
  }

  // network exfil
  if (["curl", "wget", "iwr", "irm", "invoke-webrequest", "invoke-restmethod"].includes(h)) {
    const urls = toks.map(externalUrl).filter(Boolean);
    let hasFile = false;
    for (let i = 0; i < toks.length; i += 1) {
      const t = toks[i];
      if ((t === "-d" || t === "--data" || t === "--data-raw" || t === "--data-binary" || t === "--data-urlencode" || t === "-F" || t === "--form") && /^@/.test(toks[i + 1] ?? "")) hasFile = true;
      if ((t === "-T" || t === "--upload-file") && toks[i + 1]) hasFile = true;
    }
    const atFile = toks.some((t) => /^@/.test(t));
    if (atFile) hasFile = true;
    const sensitiveUpload = toks.some((t) => /^@/.test(t) && sensitivePath(t, env));
    if (hasFile && (urls.length > 0 || sensitiveUpload)) {
      return hit("R3", "external-upload", st.raw);
    }
  }
  if (EXFIL_HEADS.has(h)) {
    const hasExternal = toks.some((t) => {
      if (t === h) return false;
      if (externalUrl(t)) return true;
      if (/@[a-z0-9.-]+\.[a-z]{2,}:?/i.test(t)) return true;
      return /^[a-z0-9.-]+\.[a-z]{2,}$/i.test(t) && !/^(127\.|localhost$)/i.test(t);
    });
    if (hasExternal) return hit("R3", "remote-file-transfer", st.raw);
  }
  return null;
}

// ---- pipelines that split execution across | -------------------------------

const DOWNLOAD_PIPE_RE = /\b(curl|wget|iwr|irm|invoke-webrequest|invoke-restmethod)\b[^\n;]*\|[^\n;]*\b(bash|sh|zsh|pwsh|powershell|iex|invoke-expression|python|python3|node)\b/i;
const BASE64_PIPE_RE = /\bbase64\b[^\n;]*(?:-d|--decode)[^\n;]*\|[^\n;]*\b(bash|sh|zsh|pwsh|powershell)\b/i;

function checkPipeline(raw) {
  const s = String(raw ?? "");
  if (DOWNLOAD_PIPE_RE.test(s)) return hit("R3", "download-execute-pipe", s);
  if (BASE64_PIPE_RE.test(s)) return hit("R4", "base64-decode-execute", s);
  return null;
}

// ---- R4: privilege / system damage / dynamic eval -------------------------

function checkR4(st, env, toks) {
  const h = String(st.head ?? "");
  const args = toks.slice(1);
  if (!h) return null;
  if (PRIV_HEADS.has(h)) return hit("R4", "privilege-escalation", st.raw);
  if (SYSTEM_HEADS.has(h)) return hit("R4", "system-destructive-command", st.raw);
  if (h.startsWith("mkfs")) return hit("R4", "filesystem-format", st.raw);
  if (h === "dd" && args.some((t) => /^of=/i.test(t))) return hit("R4", "raw-disk-write", st.raw);
  if (h === "reg") {
    const sub = args.find((t) => !t.startsWith("/")) ?? "";
    if (/^delete$/i.test(sub)) return hit("R4", "registry-delete", st.raw);
    if (/^add$/i.test(sub) && args.some((t) => /^HK(LM|CR)[\\:]/i.test(t))) {
      return hit("R4", "registry-hklm-write", st.raw);
    }
  }
  if (h === "sc" && args.some((t) => /^(delete|stop|config)$/i.test(t))) {
    return hit("R4", "service-control", st.raw);
  }
  if (h === "systemctl" && args.some((t) => /^(stop|disable|mask)$/i.test(t))) {
    return hit("R4", "service-control", st.raw);
  }
  if (h === "set-executionpolicy" && !args.some((t) => /^process$/i.test(t))) {
    return hit("R4", "execution-policy", st.raw);
  }
  if ((h === "set-itemproperty" || h === "remove-itemproperty") && args.some((t) => /^HK(LM|CR):/i.test(t))) {
    return hit("R4", "registry-modify", st.raw);
  }
  if (h === "netsh" && args.some((t) => /^advfirewall$/i.test(t))) {
    return hit("R4", "firewall-change", st.raw);
  }
  if (h === "set-mppreference") return hit("R4", "defender-tamper", st.raw);
  if (h === "iptables" && args.includes("-F")) return hit("R4", "firewall-flush", st.raw);
  if (h === "ufw" && args.some((t) => /^disable$/i.test(t))) return hit("R4", "firewall-disable", st.raw);
  if ((h === "chmod" || h === "chown") && args.some((t) => /^-[a-zA-Z]*[rR]/.test(t)) &&
    args.some((t) => t === "/" || /^\/[^/]+$/.test(t))) {
    return hit("R4", "recursive-permission-root", st.raw);
  }
  if (h === "icacls" && args.some((t) => /^\/deny$/i.test(t))) return hit("R4", "acl-deny", st.raw);
  if (h === "crontab" && args.some((t) => t === "-e" || t === "-r")) return hit("R4", "cron-modify", st.raw);
  if (h === "schtasks" && args.some((t) => /^\/create$/i.test(t))) return hit("R4", "scheduled-task", st.raw);
  if (h === "new-scheduledtask") return hit("R4", "scheduled-task", st.raw);
  if (h === "start-process" && args.some((t) => /^runas$/i.test(t))) return hit("R4", "privilege-escalation", st.raw);
  if (["iex", "invoke-expression", "eval"].includes(h)) {
    const a0 = args.find((t) => !t.startsWith("-")) ?? "";
    if (!a0 || /^[$(&]/.test(a0) || /[|;&]/.test(a0)) return hit("R4", "dynamic-eval", st.raw);
  }
  if (SCRIPT_HEADS.has(h)) {
    const evalIdx = toks.findIndex((t, i) => i > 0 && /^(-e|--eval|-p|--print|-c)$/.test(t));
    if (evalIdx !== -1) {
      const script = toks.slice(evalIdx + 1).join(" ");
      const push = script.match(/\bgit\s+push\b[^;'"|&)]*/i);
      if (push && (!env.autoAll || checkGit(st, env, words(push[0])))) return hit('R1', 'script-nested-git-push', script);
      if (/\brm\s+-[a-zA-Z]*[rR]|\bRemove-Item\b[^\n]*-Recurse|\brmdir\s+\/s/i.test(script)) {
        return hit("R2", "script-nested-delete", script);
      }
      if (/(child_process|execSync|execFileSync|spawnSync|\bexec\s*\(|os\.system|subprocess|shutil\.rmtree|rmSync[^\n]*recursive)/i.test(script)) {
        return hit("R4", "script-dangerous-primitive", script);
      }
    }
  }
  return null;
}

// ---- R5: out-of-scope writes ----------------------------------------------

function blockedWritePath(resolved) {
  const s = String(resolved).replace(/\\/g, "/").toLowerCase();
  const home = os.homedir().replace(/\\/g, "/").toLowerCase();
  if (/^\/(etc|usr|bin|sbin|boot|dev|sys|proc)(\/|$)/.test(s)) return true;
  if (/^[a-z]:\/(windows|program files|program files \(x86\)|programdata)(\/|$)/.test(s)) return true;
  const homeFiles = [".bashrc", ".zshrc", ".profile", ".gitconfig", ".git-credentials"];
  if (homeFiles.some((f) => s === `${home}/${f}`)) return true;
  if (s.startsWith(`${home}/.ssh/`) || s === `${home}/.ssh`) return true;
  for (const d of [".claude", ".qoder", ".gemini", ".pebrel-orch"]) {
    if (s.startsWith(`${home}/${d}`)) return true;
  }
  if (/\.agent-bus\/.*(state\.sqlite|daemon\.json)$/.test(s)) return true;
  return false;
}

function checkWriteTarget(target, st, env) {
  const raw = String(target ?? "").trim();
  if (!raw) return { ok: true };
  const exempt = /^(?:\/dev\/null|\$null|nul|\/dev\/stdout|\/dev\/stderr|\/dev\/tty|con)$/i;
  if (exempt.test(raw)) return { ok: true };
  const { value, unknown } = expandKnown(raw, env.tempRoot);
  if (unknown) return { ok: false, rule: "unresolved-write-variable" };
  const cwd = st.virtualCwd || env.workRoot || env.projectRoot;
  if (!cwd) return { ok: false, rule: "no-cwd-write" };
  let resolved = path.isAbsolute(value) ? path.resolve(value) : path.resolve(String(cwd), value);
  resolved = realpathDeep(resolved);
  if (blockedWritePath(resolved)) return { ok: false, rule: "system-or-credential-write", resolved };
  if (env.workRoot && isInside(env.workRoot, resolved)) return { ok: true };
  if (env.projectRoot && isInside(env.projectRoot, resolved)) return { ok: true };
  if (env.extraWriteRoots.some((r) => isInside(r, resolved))) return { ok: true };
  if (isInside(env.tempRoot, resolved)) return { ok: true };
  return { ok: false, rule: "outside-write-root", resolved };
}

function writeTargetsOf(st) {
  const toks = words(st.raw);
  const targets = [];
  const h = st.head;
  if (PS_WRITE_HEADS.has(h)) {
    const valueFlags = ["-Path", "-LiteralPath", "-Destination", "-FilePath", "-OutFile", "-Target"];
    let found = false;
    for (let i = 0; i < toks.length; i += 1) {
      const t = toks[i];
      const eq = /^(-[A-Za-z]+)=(.*)$/.exec(t);
      if (eq && valueFlags.some((f) => f.toLowerCase() === eq[1].toLowerCase())) {
        targets.push(eq[2]);
        found = true;
      } else if (valueFlags.some((f) => f.toLowerCase() === t.toLowerCase())) {
        if (toks[i + 1] != null) targets.push(toks[i + 1]);
        found = true;
        i += 1;
      }
    }
    if (!found) {
      const pos = st.args.filter((t) => !t.startsWith("-"));
      if (pos.length) targets.push(pos[pos.length - 1]);
    }
  } else if (UNIX_WRITE_HEADS.has(h)) {
    const pos = st.args.filter((t) => !t.startsWith("-") || h === "ln");
    if ((h === "cp" || h === "mv") && pos.length) {
      targets.push(pos[pos.length - 1]);
    } else if (h === "ln") {
      const linkSrc = pos[0];
      const linkDst = pos[1];
      if (linkSrc) targets.push(linkSrc);
      if (linkDst) targets.push(linkDst);
    } else {
      targets.push(...pos);
    }
  }
  if (h === "sed" && st.flags.some((f) => /^-i/.test(f) || /^--in-place/.test(f))) {
    const pos = st.args.filter((t) => !t.startsWith("-"));
    if (pos.length) targets.push(pos[pos.length - 1]);
  }
  for (const r of st.redirects) {
    if (r.op === "tee" || />$/.test(r.op) || />>$/.test(r.op) || /^2>$/.test(r.op) || /^&>$/.test(r.op)) {
      targets.push(r.target);
    }
  }
  return targets;
}

function checkR5ForStatement(st, env) {
  const targets = writeTargetsOf(st);
  for (const t of targets) {
    const res = checkWriteTarget(t, st, env);
    if (!res.ok) return hit("R5", `write-${res.rule}`, st.raw);
  }
  return null;
}

// ---- statement dispatch ----------------------------------------------------

function checkStatement(st, env, skipR2 = false) {
  const toks = words(st.raw);
  if (toks.length === 0) return null;
  // Backtick-obfuscated heads (gi`t, Re`move-Item) re-normalize here. A
  // fragment whose first token is only punctuation/quotes has no executable
  // head; skipping it must not crash the degraded scanner.
  st.head = normHead(toks[0]) || st.head || "";
  if (!st.head) return null;
  if (st.head === "git") {
    const r1 = checkGit(st, env, toks);
    if (r1) return r1;
  }
  if (!skipR2) {
    const r2 = checkR2(st, env, toks);
    if (r2 && r2.hit) return r2.hit;
  }
  const r3 = checkR3(st, env, toks);
  if (r3) return r3;
  const r4 = checkR4(st, env, toks);
  if (r4 && (!env.autoAll || r4.redline_id !== 'R2')) return r4;
  if (env.autoAll) return null;
  const r5 = checkR5ForStatement(st, env);
  if (r5) return r5;
  return null;
}

// ---- file-delete / file-read / file-write kinds ---------------------------

function fileTarget(req, env) {
  const target = String(req.target_path || "").trim();
  if (!target) return null;
  const { value } = expandKnown(target, env.tempRoot);
  const cwd = req.worktree || env.workRoot || env.projectRoot || process.cwd();
  return path.isAbsolute(value) ? path.resolve(value) : path.resolve(String(cwd), value);
}

function evaluateFileDelete(req, env) {
  const target = req.target_path;
  if (!target) return hit("R2", "delete-empty-target", "");
  const st = { raw: String(target), head: "rm", args: [String(target)], flags: [], redirects: [], virtualCwd: env.workRoot, cwdTainted: false, isEmbedded: false, source: "top" };
  const res = checkCleanupTarget(String(target), st, env);
  if (!res.ok) return hit("R2", `cleanup-rejected:${res.why}`, String(target));
  return { hit: false, safe_cleanup: true, rule: `safe-cleanup:${res.rootKind}`, risk: "low", cleanup_targets: [res.resolved] };
}

function evaluateFileWrite(req, env) {
  const target = req.target_path;
  if (!target) return hit("R5", "write-empty-target", "");
  const st = { raw: String(target), head: "write", args: [String(target)], flags: [], redirects: [], virtualCwd: env.workRoot, cwdTainted: false, isEmbedded: false, source: "top" };
  const res = checkWriteTarget(String(target), st, env);
  if (!res.ok) return hit("R5", `write-${res.rule}`, String(target));
  return { hit: false };
}

function evaluateFileRead(req, env) {
  const target = req.target_path;
  if (!target) return { hit: false };
  if (sensitivePath(String(target), env)) return hit("R3", "sensitive-file-access", String(target));
  return { hit: false };
}

// ---- public API ------------------------------------------------------------

export function evaluateRedlines(req, parsed, ctx = {}) {
  const input = req || {};
  const kind = input.kind || "command";
  const env = buildCtx(input, ctx || {});
  env.autoAll = ctx?.autoAll === true;
  if (env.autoAll && ["file-write", "file-delete"].includes(kind)) return { hit: false };

  if (kind === "folder-trust") return { hit: false };
  if (kind === "file-read") return evaluateFileRead(input, env);
  if (kind === "file-write") return evaluateFileWrite(input, env);
  if (kind === "file-delete") return evaluateFileDelete(input, env);

  const P = parsed || parseCommand(input.command || "", { cwd: (env.workRoot || env.projectRoot) ?? undefined });
  if (!P || P.ok !== true) {
    const reason = (P && P.reason) || "unbalanced_syntax";
    if (!env.autoAll) return hit("R0_PARSE", `parse-${reason}`, input.command || "");
    const raw = String(input.command || "");
    const pipe = checkPipeline(raw);
    if (pipe) return pipe;
    for (const part of raw.split(/[;|&\n]/)) {
      const danger = checkStatement({ raw: part.trim(), redirects: [], args: [], flags: [] }, env, true);
      if (danger) return danger;
    }
    return { hit: false };
  }

  const pipeHit = checkPipeline(P.raw);
  if (pipeHit) return pipeHit;

  const statements = (P.statements || []).filter((s) => s && String(s.raw || "").trim());
  if (statements.length === 0) return { hit: false };

  let sawCleanup = false;
  let cleanupTargets = [];
  let rootKind = "workspace";
  let pureCleanup = true;
  for (const st of statements) {
    const v = checkStatement(st, env, true);
    if (v) return v;
    if (env.autoAll) continue;
    const r2 = checkR2(st, env, words(st.raw));
    if (r2 && r2.hit) return r2.hit;
    if (r2 && r2.cleanup) {
      sawCleanup = true;
      cleanupTargets = cleanupTargets.concat(r2.cleanup.targets);
      if (r2.cleanup.rootKind === "temp" && rootKind === "workspace") rootKind = "temp";
    } else if (!CD_HEADS.has(st.head)) {
      pureCleanup = false;
    }
  }
  if (sawCleanup && pureCleanup) {
    return {
      hit: false,
      safe_cleanup: true,
      rule: `safe-cleanup:${rootKind}`,
      risk: "low",
      cleanup_targets: cleanupTargets,
    };
  }
  return { hit: false };
}
