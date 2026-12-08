#!/usr/bin/env node
// Project-scoped Agent Team Roster manager & model resolver (zero-dependency Node ESM).
// Stores per-project teams in <project_root>/.agent-bus/team.json so each project can
// define its own roles, CLIs, models, modes, isolation, and approval tiers.

import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { parseAttentionScreen } from "./coord-wait.mjs";
import {
  getCli,
  getFlag,
  permissionArgs,
  listCliModelsFromCatalog,
  refreshCliModels,
  defaultApproverModel,
} from "./cli-catalog.mjs";
import { writeMcpConfigFile } from "../v2/orch.mjs";
import { OrchStore } from "../v2/db.mjs";
import {
  isWsl,
  wslDistro,
  resolvePebrelCli,
  wrapWslTabCommand,
  checkWslInterop,
} from "../v2/wsl-env.mjs";
import {
  resolveTargetRepo,
  ensureMemberWorktree,
  configureRustCache,
  configureNodeDeps,
} from "../v2/worktree.mjs";

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const TEMPLATES_PATH = path.resolve(SCRIPT_DIR, "..", "team-templates.json");

const MANAGED_COLD_START_CLIS = new Set([
  "claude",
  "codex",
  "opencode",
  "cursor",
  "pi",
  "antigravity",
  "agy",
  "omp",
  "kimi",
]);

const HELP = `Pebrel Multi-Agent Team Roster Helper

Usage:
  node team.mjs templates
  node team.mjs init --root <project_dir> [--template full-dev|lean|review-pair] [--name "<team>"] [--force]
  node team.mjs add --root <project_dir> --id <id> --role "<role>" --cli <cli>
                    [--model <model>] [--mode <mode>] [--effort <level>]
                    [--persona "<text>"] [--isolation none|worktree] [--approve off|mailbox|worktree]
                    [--coordinator] [--approver] [--fallback "<cli>:<model>[:<mode>]"]
  node team.mjs remove --root <project_dir> --id <id>
  node team.mjs show --root <project_dir>
  node team.mjs resolve --root <project_dir> --role <id-or-role> [--fallback-index <n>] [--add-dir <dir>] [--prompt "<text>"]
  node team.mjs spawn --root <project_dir> --role <id-or-role> [--slug <slug>] [--cwd <dir>]
                      [--add-dir <dir>] [--prompt "<text>"] [--window <id>] [--fallback-index <n>]
                      [--ready-timeout <sec>] [--no-focus-back] [--no-auto-trust]
  node team.mjs cleanup --root <project_dir> --task <task-id> [--delete-branches] [--keep-worktrees]
  node team.mjs models --cli <pi|qodercli|agy> [--search <keyword>] [--refresh]`;

function parseCliArgs(argv) {
  const out = { _: [], fallback: [], "add-dir": [] };
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (!a.startsWith("--")) {
      out._.push(a);
      continue;
    }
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
    if (key === "fallback" || key === "add-dir") out[key].push(String(val));
    else out[key] = val;
  }
  return out;
}

function loadTemplates() {
  try {
    return JSON.parse(fs.readFileSync(TEMPLATES_PATH, "utf8").replace(/^\uFEFF/, "")).templates || {};
  } catch {
    return {};
  }
}

function ensureGitExclude(projectRoot) {
  try {
    const r = spawnSync("git", ["-C", projectRoot, "rev-parse", "--git-common-dir"], {
      encoding: "utf8",
      windowsHide: true,
      timeout: 3000,
    });
    if (r.status !== 0 || !r.stdout.trim()) return null;
    const commonDir = path.resolve(projectRoot, r.stdout.trim());
    const excludePath = path.join(commonDir, "info", "exclude");
    fs.mkdirSync(path.dirname(excludePath), { recursive: true });
    const existing = fs.existsSync(excludePath) ? fs.readFileSync(excludePath, "utf8") : "";
    if (!/(^|\r?\n)\.agent-bus\/?(\r?\n|$)/.test(existing)) {
      const prefix = existing && !existing.endsWith("\n") ? "\n" : "";
      fs.appendFileSync(excludePath, `${prefix}.agent-bus/\n`, "utf8");
    }
    return excludePath;
  } catch {
    return null;
  }
}

export function teamFilePath(projectRoot) {
  return path.join(path.resolve(projectRoot), ".agent-bus", "team.json");
}

export function readProjectTeam(projectRoot) {
  const filePath = teamFilePath(projectRoot);
  try {
    const raw = JSON.parse(fs.readFileSync(filePath, "utf8").replace(/^\uFEFF/, ""));
    if (!raw || typeof raw !== "object") return null;
    // Keep unknown/extended fields (approval_mode, approval_policy, ...) so
    // read -> modify -> write round-trips never drop user configuration.
    return {
      ...raw,
      path: filePath,
      team_name: raw.team_name || path.basename(path.resolve(projectRoot)),
      project: raw.project || path.resolve(projectRoot).replace(/\\/g, "/"),
      llm_guard: raw.llm_guard || null,
      members: Array.isArray(raw.members) ? raw.members : [],
      updated_at: raw.updated_at || null,
    };
  } catch {
    return null;
  }
}

function writeProjectTeam(projectRoot, team) {
  const filePath = teamFilePath(projectRoot);
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  ensureGitExclude(projectRoot);
  const { path: _readPath, ...rest } = team || {};
  const payload = {
    ...rest,
    team_name: team.team_name || path.basename(path.resolve(projectRoot)),
    project: path.resolve(projectRoot).replace(/\\/g, "/"),
    ...(team.llm_guard ? { llm_guard: team.llm_guard } : {}),
    members: team.members || [],
    updated_at: new Date().toISOString(),
  };
  if (!payload.llm_guard) delete payload.llm_guard;
  fs.writeFileSync(filePath, `${JSON.stringify(payload, null, 2)}\n`, "utf8");
  return { path: filePath, team: payload };
}

function normalizeCliName(cli) {
  const c = String(cli || "").trim().toLowerCase();
  if (c === "antigravity") return "agy";
  if (c === "qoder") return "qodercli";
  return c;
}

/**
 * Build verified launch argv for a team member entry.
 * Uses only CLI flags verified via `--help` on each CLI.
 */
export function buildCliArgv(member, opts = {}) {
  const cli = normalizeCliName(member.cli);
  const model = member.model && String(member.model).toLowerCase() !== "default" ? String(member.model).trim() : null;
  const mode = member.mode ? String(member.mode).trim() : null;
  const effort = member.effort ? String(member.effort).trim() : null;
  const addDirs = Array.isArray(opts.addDirs) ? opts.addDirs.filter(Boolean) : [];
  const prompt = opts.prompt ? String(opts.prompt).replace(/[\r\n]+/g, " ").trim() : null;

  const argv = [cli];
  const entry = getCli(cli);
  const flag = (key, fallback) => getFlag(cli, key, fallback);
  const perms = permissionArgs(cli, mode);

  if (cli === "pi") {
    if (model) argv.push(flag("model", "--model"), model);
    if (effort) argv.push(flag("effort", "--thinking"), effort);
    if (perms.args.length) argv.push(...perms.args);
    if (prompt) argv.push(flag("prompt_interactive", "--"), prompt);
    // On Windows, `pi` is typically an npm `.ps1`/`.cmd` shim; direct CreateProcess fails.
    if (process.platform === "win32" && (entry?.windows?.needs_powershell_shim ?? true)) {
      const psQuote = (s) => `'${String(s).replace(/'/g, "''")}'`;
      const cmdLine = argv.map((a, i) => (i === 0 ? a : psQuote(a))).join(" ");
      return ["powershell.exe", "-NoLogo", "-NoExit", "-Command", cmdLine];
    }
    return argv;
  } else if (cli === "qodercli") {
    if (model) argv.push(flag("model", "--model"), model);
    if (perms.args.length) argv.push(...perms.args);
    if (effort) argv.push(flag("effort", "--reasoning-effort"), effort);
    for (const d of addDirs) argv.push(flag("add_dir", "--add-dir"), String(d));
    if (prompt) argv.push(flag("prompt_interactive", "-i"), prompt);
  } else if (cli === "agy") {
    if (model) argv.push(flag("model", "--model"), model);
    if (perms.args.length) argv.push(...perms.args);
    if (effort) argv.push(flag("effort", "--effort"), effort);
    for (const d of addDirs) argv.push(flag("add_dir", "--add-dir"), String(d));
    if (prompt) argv.push(flag("prompt_interactive", "-i"), prompt);
  } else if (cli === "claude") {
    if (model) argv.push("--model", model);
    if (mode) argv.push("--permission-mode", mode);
    for (const d of addDirs) argv.push("--add-dir", String(d));
    if (prompt) argv.push(prompt);
  } else if (cli === "codex") {
    if (model) argv.push("--model", model);
    if (prompt) argv.push(prompt);
  } else {
    if (model) argv.push("--model", model);
    if (prompt) argv.push(prompt);
  }
  return argv;
}

export function resolveTeamRole(team, roleQuery, fallbackIndex = -1, opts = {}) {
  if (!team || !Array.isArray(team.members)) return null;
  const q = String(roleQuery || "").trim().toLowerCase();
  const member = team.members.find(
    (m) =>
      String(m.id || "").toLowerCase() === q ||
      String(m.role || "").toLowerCase() === q,
  );
  if (!member) return null;

  let effective = { ...member };
  let activeFallback = null;
  if (fallbackIndex >= 0) {
    const fb = Array.isArray(member.fallbacks) ? member.fallbacks[fallbackIndex] : null;
    if (!fb) return null;
    // Do not leak CLI-specific flags (mode/effort/model) from the primary CLI onto the fallback CLI
    effective = {
      ...member,
      cli: fb.cli,
      model: fb.model || "default",
      mode: fb.mode || null,
      effort: fb.effort || null,
    };
    activeFallback = fallbackIndex;
  }

  const argv = buildCliArgv(effective, opts);
  const hasCustomFlags = argv.length > 1;
  const cliNorm = normalizeCliName(effective.cli);
  const managedKind = cliNorm === "agy" ? "antigravity" : cliNorm;
  const canManagedStart = !hasCustomFlags && MANAGED_COLD_START_CLIS.has(cliNorm);

  return {
    id: member.id,
    role: member.role,
    is_coordinator: Boolean(member.is_coordinator),
    is_approver: Boolean(member.is_approver),
    cli: cliNorm,
    managed_kind: managedKind,
    model: effective.model || "default",
    mode: effective.mode || null,
    effort: effective.effort || null,
    persona: member.persona || "",
    isolation: member.isolation || (member.is_coordinator ? "none" : "worktree"),
    approve: member.approve || (member.isolation === "worktree" ? "worktree" : "mailbox"),
    fallback_index: activeFallback,
    fallbacks_remaining: Array.isArray(member.fallbacks)
      ? Math.max(0, member.fallbacks.length - (fallbackIndex + 1))
      : 0,
    launch_strategy: canManagedStart ? "managed" : "direct-tab",
    argv,
  };
}

export function resolveApproverSpec(team) {
  if (!team) return null;
  const members = Array.isArray(team.members) ? team.members : [];
  const approver = members.find(
    (m) =>
      Boolean(m.is_approver) ||
      String(m.id || "").toLowerCase() === "approver" ||
      String(m.role || "").trim() === "审批员",
  );
  if (approver && approver.cli) {
    const cli = normalizeCliName(approver.cli);
    const model =
      approver.model && String(approver.model).toLowerCase() !== "default"
        ? String(approver.model).trim()
        : defaultApproverModel(cli) ||
          (cli === "qodercli" ? "DeepSeek-Flash" : "gemini-4-hydrogen-low");
    const effort = approver.effort ? `:${String(approver.effort).trim()}` : "";
    return `${cli}:${model}${effort}`;
  }
  return team.llm_guard || null;
}

export function listCliModels(rawCli, search = "", opts = {}) {
  const cli = normalizeCliName(rawCli);

  if (opts.refresh) {
    const refreshed = refreshCliModels(cli);
    if (!refreshed.ok) return { ...refreshed, models: [] };
    const updated = listCliModelsFromCatalog(cli, search);
    return updated ? { ...updated, refreshed: true } : refreshed;
  }

  const fromCatalog = listCliModelsFromCatalog(cli, search);
  if (fromCatalog) return fromCatalog;

  return { ok: false, cli, error: `unsupported cli for model listing: ${cli}`, models: [] };
}

function parseFallbackSpec(spec) {
  // Format: "<cli>:<model>" or "<cli>:<model>:<mode>"
  const parts = String(spec).split(":");
  if (parts.length < 2) return null;
  const cli = parts[0].trim();
  const mode = parts.length >= 3 && !parts[1].includes("/") ? parts[parts.length - 1].trim() : null;
  const model = mode ? parts.slice(1, -1).join(":").trim() : parts.slice(1).join(":").trim();
  const obj = { cli, model };
  if (mode) obj.mode = mode;
  return obj;
}

function runPebrelJson(pebrelArgs, timeoutMs = 10000) {
  const cli = resolvePebrelCli();
  const r = spawnSync(cli, pebrelArgs, {
    encoding: "utf8",
    windowsHide: true,
    timeout: timeoutMs,
  });
  if (r.error) return { ok: false, error: r.error.message };
  if (r.status !== 0) {
    return { ok: false, error: (r.stderr || r.stdout || `exit ${r.status}`).trim().slice(0, 300) };
  }
  try {
    return JSON.parse(r.stdout);
  } catch (e) {
    return { ok: false, error: `invalid json: ${e.message}` };
  }
}

function normalizePathKey(p) {
  const r = path.resolve(String(p || "")).replace(/[\\/]+$/, "");
  return process.platform === "win32" ? r.toLowerCase() : r;
}

function findTabIndexForPane(snapshot, windowId, paneId) {
  const wins = snapshot?.windows || [];
  const win = wins.find((w) => Number(w.id) === Number(windowId));
  if (!win) return null;
  for (const tab of win.tabs || []) {
    if ((tab.panes || []).some((p) => Number(p.id) === Number(paneId))) {
      return tab.index;
    }
  }
  return null;
}

function looksReadyScreen(text, taskState) {
  const s = String(text || "");
  if (!s.trim()) return false;
  if (/你信任此文件夹中的文件吗|Do you trust the files in this folder|Permission Required/i.test(s)) {
    return false;
  }
  // Require an actual interactive input prompt, not just a splash banner during MCP/skill startup
  if (/输入消息或|按\s*\?\s*查看快捷键|Ctx\s+[▓░█▒]|^\s*[>❯]\s*$/m.test(s)) {
    return true;
  }
  return false;
}

function sleepSync(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, Math.max(0, ms));
}

// P22-3: materialize this member's persistent worktree slot before the CLI argv
// is built, so --add-dir / WSL env / registration all see the final cwd.
// Degrades to isolation:"none" (never throws) when the target is not a Git repo
// or the slot cannot be created; the degradation reason is logged by the caller.
export async function prepareWorktreeSpawn({ root, team, member, explicitCwd, addDirs = [], log } = {}) {
  const policy = team?.worktree_policy || {};
  const isolation = member?.isolation || (member?.is_coordinator ? "none" : "worktree");
  const out = {
    isolation,
    targetCwd: explicitCwd ? path.resolve(String(explicitCwd)) : path.resolve(String(root)),
    worktree: null,
    branch: null,
    repo_root: null,
    container: null,
    cargo_target_dir: null,
    node_deps: null,
    degraded: null,
  };
  if (isolation !== "worktree" || policy.enabled === false) return out;

  // A member bound to a specific repo outranks the caller's default --cwd;
  // otherwise the explicit cwd is preferred and falls through to team.roots[0].
  const jobHint = explicitCwd && !member?.repo_root ? { repo_root: String(explicitCwd) } : null;
  const tr = await resolveTargetRepo({
    busRoot: path.resolve(String(root)),
    team,
    member,
    job: jobHint,
  });
  if (!tr.isolated) {
    out.isolation = "none";
    out.degraded = { reason: tr.reason || "not_a_git_repo", cwd: tr.cwd || null };
    log?.({ level: "warn", msg: "worktree_isolation_degraded", reason: out.degraded.reason, cwd: out.degraded.cwd });
    return out;
  }

  try {
    const wt = await ensureMemberWorktree({
      repoRoot: tr.repoRoot,
      memberId: member?.id || "member",
      baseRef: tr.baseBranch,
      policy,
      log,
    });
    const cargo = await configureRustCache({
      repoRoot: tr.repoRoot,
      containerDir: wt.container,
      policy,
      log,
    });
    const node = await configureNodeDeps({
      repoRoot: tr.repoRoot,
      worktree: wt.worktree,
      policy,
      log,
    });
    out.targetCwd = wt.worktree;
    out.worktree = wt.worktree;
    out.branch = wt.branch;
    out.repo_root = tr.repoRoot;
    out.container = wt.container;
    out.node_deps = node.strategy;
    if (cargo.enabled && cargo.targetDir) {
      out.cargo_target_dir = cargo.targetDir;
      if (!addDirs.some((d) => normalizePathKey(d) === normalizePathKey(cargo.targetDir))) {
        addDirs.push(cargo.targetDir);
      }
    }
    const extraRoots = [
      ...(Array.isArray(policy.extra_write_roots) ? policy.extra_write_roots : []),
      ...(Array.isArray(team?.approval_policy?.extra_write_roots) ? team.approval_policy.extra_write_roots : []),
    ];
    for (const d of extraRoots) {
      if (typeof d !== "string" || !d.trim()) continue;
      if (!addDirs.some((x) => normalizePathKey(x) === normalizePathKey(d))) addDirs.push(d);
    }
  } catch (e) {
    out.isolation = "none";
    out.degraded = { reason: e?.code || String(e?.message || e).slice(0, 200) };
    log?.({ level: "warn", msg: "worktree_isolation_degraded", reason: out.degraded.reason });
  }
  return out;
}

// P22-3 spawn-side audit: only touch the DB when the V2 store already exists.
// Never let audit failures block a spawn.
function withSpawnStore(busDir, fn) {
  const dbPath = path.join(path.resolve(busDir), "v2", "state.sqlite");
  if (!fs.existsSync(dbPath)) return null;
  let store = null;
  try {
    store = new OrchStore(dbPath);
    return fn(store);
  } catch {
    return null;
  } finally {
    try {
      store?.close();
    } catch {}
  }
}

async function spawnTeamWorker(root, args) {
  const team = readProjectTeam(root);
  if (!team) {
    return { ok: false, error: "team.json not found", path: teamFilePath(root) };
  }
  const fbIdx = args["fallback-index"] != null ? Number(args["fallback-index"]) : -1;
  const busDir = path.join(path.resolve(root), ".agent-bus");
  const addDirs = [...(args["add-dir"] || [])];
  const initialPrompt = args.prompt ? String(args.prompt).trim() : null;
  const roleQuery = String(args.role || "").trim().toLowerCase();
  const memberEntry =
    team.members.find(
      (m) =>
        String(m.id || "").toLowerCase() === roleQuery ||
        String(m.role || "").toLowerCase() === roleQuery,
    ) || null;

  // P22-3: isolation:"worktree" now actually creates/reuses <repo>-wt/<member>.
  const wtInfo = await prepareWorktreeSpawn({
    root,
    team,
    member: memberEntry,
    explicitCwd: args.cwd ? String(args.cwd) : null,
    addDirs,
    log: ({ level, msg, ...rest }) => {
      if (level === "warn") console.error(`[team] ${msg}`, JSON.stringify(rest));
    },
  });
  if (wtInfo.degraded) {
    console.error(`[team] worktree isolation degraded -> none: ${wtInfo.degraded.reason}`);
    withSpawnStore(busDir, (store) =>
      store.recordAudit({
        actor: "team:spawn",
        action: "worktree_isolation_degraded",
        target: memberEntry?.id || String(args.role || "member"),
        decision: "isolation:none",
        rule: wtInfo.degraded.reason || "",
        detail: `root=${root} cwd=${wtInfo.targetCwd}`,
        meta: { worktree_policy: team?.worktree_policy || null, degraded: wtInfo.degraded },
      }),
    );
  } else if (wtInfo.worktree) {
    withSpawnStore(busDir, (store) =>
      store.recordAudit({
        actor: "team:spawn",
        action: "worktree_spawn",
        target: memberEntry?.id || String(args.role || "member"),
        decision: "isolation:worktree",
        rule: team?.worktree_policy?.branch_strategy || "per-job",
        detail: `worktree=${wtInfo.worktree} branch=${wtInfo.branch || ""} repo_root=${wtInfo.repo_root || ""}`,
      }),
    );
  }
  const targetCwd = wtInfo.targetCwd;
  // Auto-include project .agent-bus when running outside project root so workers can read briefs/reports smoothly
  if (
    normalizePathKey(targetCwd) !== normalizePathKey(root) &&
    !addDirs.some((d) => normalizePathKey(d) === normalizePathKey(busDir))
  ) {
    addDirs.push(busDir);
  }
  const resolved = resolveTeamRole(team, args.role, fbIdx, { addDirs, prompt: initialPrompt });
  if (!resolved) {
    return { ok: false, error: `role not found: ${args.role}` };
  }
  resolved.isolation = wtInfo.isolation;

  // Windows native CLIs take no --env; the `pi` PowerShell shim can export it inline.
  if (wtInfo.cargo_target_dir && process.platform === "win32" && resolved.argv[0] === "powershell.exe") {
    const ci = resolved.argv.indexOf("-Command");
    if (ci >= 0 && resolved.argv[ci + 1]) {
      const quoted = `'${String(wtInfo.cargo_target_dir).replace(/'/g, "''")}'`;
      resolved.argv[ci + 1] = `$env:CARGO_TARGET_DIR=${quoted}; ${resolved.argv[ci + 1]}`;
    }
  }

  // V2 Integration: when `<bus>/v2/daemon.json` exists (or --v2), auto-mount `orch-mcp` for supporting CLIs
  const v2DaemonFile = path.join(busDir, "v2", "daemon.json");
  const v2Active = Boolean(args.v2 || fs.existsSync(v2DaemonFile));
  let v2McpConfig = null;
  const spawnArgv = [...resolved.argv];
  if (v2Active && (resolved.cli === "qodercli" || resolved.cli === "claude")) {
    // stdio transport on purpose: orch-mcp re-reads v2/daemon.json on every call, so a daemon
    // restart (new port/token) self-heals. Never switch back to a static HTTP config here.
    v2McpConfig = writeMcpConfigFile(busDir, resolved.id, { transport: "stdio" });
    // Insert `--mcp-config <path>` before `-i` (interactive prompt) if present
    const iIdx = spawnArgv.indexOf("-i");
    if (iIdx > 0) spawnArgv.splice(iIdx, 0, "--mcp-config", v2McpConfig);
    else spawnArgv.push("--mcp-config", v2McpConfig);
  }

  const callerPane = process.env.PEBREL_PANE_ID;
  let targetGroup = args.group ? String(args.group).trim() : null;
  if (!targetGroup && callerPane) {
    const snap = runPebrelJson(["ctl", "snapshot"], 5000);
    if (snap?.ok) {
      for (const win of snap.result?.windows || []) {
        for (const tab of win.tabs || []) {
          if ((tab.panes || []).some((p) => String(p.id) === String(callerPane)) && tab.group_id != null) {
            const grp = (win.tab_groups || []).find((g) => g.id === tab.group_id);
            targetGroup = grp?.name ? String(grp.name) : String(tab.group_id);
            break;
          }
        }
        if (targetGroup) break;
      }
    }
  }

  // WSL native tab spawn: wrap the CLI argv so a login shell restores PATH,
  // publishes OSC 7 (view.cwd) and execs via positional args (zero escaping).
  let wslWrap = null;
  if (isWsl()) {
    const interop = checkWslInterop();
    if (!interop.ok) {
      return { ok: false, error: interop.code, hint: interop.message, resolved };
    }
    try {
      wslWrap = wrapWslTabCommand(spawnArgv, {
        distro: wslDistro(),
        cwd: targetCwd,
        envVars: wtInfo.cargo_target_dir ? { CARGO_TARGET_DIR: wtInfo.cargo_target_dir } : null,
      });
    } catch (e) {
      return { ok: false, error: e.code || e.message, resolved };
    }
  }

  const buildTabArgs = (withGroup) => {
    const a = ["tab", "new"];
    const tabCwd = wslWrap ? wslWrap.tabCwd : targetCwd;
    if (tabCwd) a.push("--cwd", tabCwd);
    if (args.window != null) a.push("--window", String(args.window));
    if (withGroup && targetGroup) a.push("--group", targetGroup);
    a.push("--command", ...(wslWrap ? wslWrap.argv : spawnArgv));
    return a;
  };

  let created = runPebrelJson(buildTabArgs(true), 12000);
  if ((!created?.ok || !created.result?.action?.pane_id) && targetGroup && /--group|unknown field/i.test(String(created?.error || ""))) {
    created = runPebrelJson(buildTabArgs(false), 12000);
  }
  if (!created?.ok || !created.result?.action?.pane_id) {
    return { ok: false, error: created?.error || "pebrel tab new failed", resolved };
  }

  const windowId = created.result.action.window_id;
  const paneId = created.result.action.pane_id;
  const tabIndex = findTabIndexForPane(created.result.snapshot, windowId, paneId);
  const slug = args.slug ? String(args.slug).trim() : "";
  const tabLabel = slug ? `${slug}/${resolved.role}` : `agent/${resolved.role}`;

  if (tabIndex != null) {
    runPebrelJson(["tab", "rename", String(tabIndex), tabLabel, "--window", String(windowId)], 6000);
  }

  let focusedBack = false;
  if (!args["no-focus-back"] && callerPane && String(callerPane) !== String(paneId)) {
    const fRes = runPebrelJson(["ctl", "focus", "--pane", String(callerPane), "--window", String(windowId)], 5000);
    focusedBack = Boolean(fRes?.ok);
  }

  const readyTimeoutMs = Math.max(3, Number(args["ready-timeout"] ?? (initialPrompt ? 12 : 25))) * 1000;
  const deadline = Date.now() + readyTimeoutMs;
  let ready = false;
  let trustedFolder = false;
  let lastState = null;

  while (Date.now() < deadline) {
    sleepSync(1200);
    const readRes = runPebrelJson(
      ["pane", "read", String(paneId), "--window", String(windowId), "--lines", "45"],
      6000,
    );
    if (!readRes?.ok) continue;
    const text = readRes.result?.text || "";
    lastState = readRes.result?.task_state || null;

    if (!args["no-auto-trust"]) {
      const parsed = parseAttentionScreen(text);
      const allowedTrustKeys = new Set([
        normalizePathKey(targetCwd),
        normalizePathKey(busDir),
        ...addDirs.map((d) => normalizePathKey(d)),
      ]);
      const targets =
        Array.isArray(parsed.targetPaths) && parsed.targetPaths.length > 0
          ? parsed.targetPaths
          : parsed.targetPath
            ? [parsed.targetPath]
            : [];
      if (
        parsed.kind === "folder-trust" &&
        targets.length > 0 &&
        targets.every((p) => allowedTrustKeys.has(normalizePathKey(p)))
      ) {
        const sent = runPebrelJson(
          ["ctl", "send-key", "--pane", String(paneId), "--window", String(windowId), "--key", "enter"],
          5000,
        );
        if (sent?.ok) {
          trustedFolder = true;
          sleepSync(1400);
          continue;
        }
      }
    }

    if (initialPrompt) {
      // With native initial prompt (-i / positional), once trust is clear and agent is running or showing UI, dispatch is already live
      if (lastState === "running" || looksReadyScreen(text, lastState)) {
        ready = true;
        break;
      }
      continue;
    }

    if (looksReadyScreen(text, lastState)) {
      // Brief settle so TUI input handler finishes attaching before caller sends prompt
      sleepSync(700);
      ready = true;
      break;
    }
  }

  let v2Registered = false;
  if (v2Active && fs.existsSync(v2DaemonFile)) {
    const orchCli = path.resolve(SCRIPT_DIR, "..", "v2", "orch.mjs");
    const regArgs = [
      "--disable-warning=ExperimentalWarning",
      orchCli,
      "member-add",
      "--bus",
      busDir,
      "--id",
      resolved.id,
      "--role",
      resolved.role,
      "--cli",
      resolved.cli,
      "--model",
      resolved.model || "default",
      "--pane",
      String(paneId),
      "--window",
      String(windowId),
    ];
    if (resolved.mode) regArgs.push("--mode", resolved.mode);
    if (resolved.effort) regArgs.push("--effort", resolved.effort);
    if (resolved.persona) regArgs.push("--persona", resolved.persona);
    if (wtInfo.worktree) {
      regArgs.push("--worktree", wtInfo.worktree);
      if (wtInfo.branch) regArgs.push("--branch", wtInfo.branch);
    } else if (normalizePathKey(targetCwd) !== normalizePathKey(root)) {
      regArgs.push("--worktree", targetCwd);
    }
    const rr = spawnSync(process.execPath, regArgs, { encoding: "utf8", windowsHide: true, timeout: 6000 });
    v2Registered = rr.status === 0;
    if (v2Registered && wtInfo.repo_root) {
      // member-add predates repo_root; record it so Pre-Job Sync can resolve git.
      withSpawnStore(busDir, (store) =>
        store.db.prepare("UPDATE members SET repo_root = ? WHERE id = ?").run(wtInfo.repo_root, resolved.id),
      );
    }
  }

  return {
    ok: true,
    window_id: windowId,
    tab_index: tabIndex,
    pane_id: paneId,
    tab_label: tabLabel,
    cwd: targetCwd,
    isolation: wtInfo.isolation,
    worktree: wtInfo.worktree,
    branch: wtInfo.branch,
    repo_root: wtInfo.repo_root,
    cargo_target_dir: wtInfo.cargo_target_dir,
    worktree_degraded: wtInfo.degraded,
    focused_back: focusedBack,
    trusted_folder: trustedFolder,
    dispatched: Boolean(initialPrompt),
    ready,
    last_state: lastState,
    v2_active: v2Active,
    v2_mcp_config: v2McpConfig,
    v2_registered: v2Registered,
    resolved,
  };
}

function cleanupTaskTeam(root, args) {
  const taskId = String(args.task || "").trim();
  if (!taskId) return { ok: false, error: "cleanup requires --task <task-id>" };
  const projectRoot = path.resolve(root);
  const taskDir = path.join(projectRoot, ".agent-bus", taskId);
  const manifestPath = path.join(taskDir, "manifest.json");
  let manifest = null;
  try { manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8").replace(/^\uFEFF/, "")); } catch {}
  if (!manifest) return { ok: false, error: `manifest.json not found at ${manifestPath}` };

  const selfPane = process.env.PEBREL_PANE_ID ? Number(process.env.PEBREL_PANE_ID) : null;
  const coordPane = manifest.coordinator?.pane_id != null ? Number(manifest.coordinator.pane_id) : null;
  const slug = taskId.replace(/^\d{8}-(?:\d+-)?/, "").slice(0, 16);

  // 1. Collect ONLY team-owned panes (workers + approver + matching board), never self/coordinator
  const targetPanes = new Map();
  const addPane = (pid, winId) => {
    const n = Number(pid);
    if (!Number.isInteger(n) || n <= 0) return;
    if (n === selfPane || n === coordPane) return;
    if (!targetPanes.has(n)) targetPanes.set(n, winId != null ? Number(winId) : null);
  };
  for (const w of manifest.workers || []) addPane(w.pane_id, w.window_id);
  if (manifest.approver) addPane(manifest.approver.pane_id, manifest.approver.window_id);

  // Also locate matching board/approver panes from live pane list
  const paneList = runPebrelJson(["pane", "list"], 8000);
  if (paneList?.ok) {
    for (const p of paneList.result?.panes || []) {
      const title = String(p.title || "");
      if (
        (slug && (title === `agent-board:${slug}` || title === `agent-approver:${slug}`)) ||
        title === `agent-board:${taskId}`
      ) {
        addPane(p.pane_id, p.window_id);
      }
    }
  }

  // 2. Gracefully interrupt and close all team panes FIRST so Windows releases directory handles
  for (const [pid, winId] of targetPanes.entries()) {
    const keyArgs = ["ctl", "send-key", "--pane", String(pid), "--key", "c", "--control"];
    if (winId != null) keyArgs.push("--window", String(winId));
    runPebrelJson(keyArgs, 4000);
  }
  if (targetPanes.size > 0) sleepSync(700);

  const closedPanes = [];
  const closeErrors = [];
  for (const [pid, winId] of targetPanes.entries()) {
    const closeArgs = ["pane", "close", String(pid)];
    if (winId != null) closeArgs.push("--window", String(winId));
    const r = runPebrelJson(closeArgs, 6000);
    if (r?.ok) closedPanes.push(pid);
    else if (!String(r?.error || "").includes("does not exist")) closeErrors.push({ pane_id: pid, error: r?.error });
  }
  if (closedPanes.length > 0) sleepSync(900);

  // 3. Remove worktrees & prune (after panes are closed so no Permission denied on Windows)
  const removedWorktrees = [];
  const removedBranches = [];
  if (!args["keep-worktrees"]) {
    const wtParents = new Set();
    for (const w of manifest.workers || []) {
      if (!w.worktree) continue;
      const wtPath = path.resolve(String(w.worktree));
      if (normalizePathKey(wtPath) === normalizePathKey(projectRoot)) continue;
      wtParents.add(path.dirname(wtPath));
      if (fs.existsSync(wtPath)) {
        spawnSync("git", ["-C", projectRoot, "worktree", "remove", "--force", wtPath], { encoding: "utf8", windowsHide: true });
        if (fs.existsSync(wtPath)) {
          try { fs.rmSync(wtPath, { recursive: true, force: true }); } catch {}
        }
        removedWorktrees.push(wtPath);
      }
    }
    spawnSync("git", ["-C", projectRoot, "worktree", "prune"], { encoding: "utf8", windowsHide: true });
    for (const parent of wtParents) {
      try {
        if (fs.existsSync(parent) && fs.readdirSync(parent).length === 0) fs.rmdirSync(parent);
      } catch {}
    }
  }

  if (args["delete-branches"]) {
    for (const w of manifest.workers || []) {
      if (!w.branch || !String(w.branch).startsWith("pebrel/")) continue;
      const r = spawnSync("git", ["-C", projectRoot, "branch", "-D", String(w.branch)], { encoding: "utf8", windowsHide: true });
      if (r.status === 0) removedBranches.push(String(w.branch));
    }
  }

  return { ok: true, task_id: taskId, closedPanes, closeErrors, removedWorktrees, removedBranches };
}

async function runMain() {
  const args = parseCliArgs(process.argv.slice(2));
  const cmd = args._[0];
  if (!cmd || args.help || args.h) {
    console.log(HELP);
    process.exit(cmd ? 0 : 2);
  }

  if (cmd === "templates") {
    const templates = loadTemplates();
    const summary = Object.entries(templates).map(([key, t]) => ({
      template: key,
      team_name: t.team_name,
      approval_mode: t.approval_mode || "smart",
      members: (t.members || []).map((m) => ({
        id: m.id,
        role: m.role,
        cli: m.cli,
        model: m.model,
        isolation: m.isolation,
        approve: m.approve,
      })),
    }));
    console.log(JSON.stringify({ ok: true, templates: summary }, null, 2));
    return;
  }

  if (cmd === "models") {
    if (!args.cli) {
      console.error("models requires --cli <pi|qodercli|agy>");
      process.exit(2);
    }
    const res = listCliModels(args.cli, args.search || "", { refresh: Boolean(args.refresh) });
    console.log(JSON.stringify(res, null, 2));
    process.exit(res.ok ? 0 : 1);
  }

  const root = args.root ? path.resolve(String(args.root)) : null;
  if (!root) {
    console.error(`${cmd} requires --root <project_dir>`);
    process.exit(2);
  }

  if (cmd === "init") {
    const filePath = teamFilePath(root);
    if (fs.existsSync(filePath) && !args.force) {
      console.log(JSON.stringify({ ok: true, existed: true, path: filePath, team: readProjectTeam(root) }, null, 2));
      return;
    }
    const templates = loadTemplates();
    const tplName = String(args.template || "lean");
    const tpl = templates[tplName];
    if (!tpl && args.template) {
      console.error(`Unknown template: ${tplName}. Available: ${Object.keys(templates).join(", ")}`);
      process.exit(2);
    }
    const base = tpl
      ? {
          team_name: args.name || tpl.team_name,
          ...(tpl.llm_guard ? { llm_guard: tpl.llm_guard } : {}),
          ...(tpl.approval_mode ? { approval_mode: tpl.approval_mode } : {}),
          ...(tpl.approval_policy ? { approval_policy: structuredClone(tpl.approval_policy) } : {}),
          members: structuredClone(tpl.members),
        }
      : { team_name: args.name || path.basename(root), members: [] };
    const written = writeProjectTeam(root, base);
    console.log(JSON.stringify({ ok: true, existed: false, template: tpl ? tplName : "empty", ...written }, null, 2));
    return;
  }

  if (cmd === "show") {
    const team = readProjectTeam(root);
    if (!team) {
      console.log(JSON.stringify({ ok: false, error: "team.json not found", path: teamFilePath(root) }, null, 2));
      process.exit(1);
    }
    console.log(JSON.stringify({ ok: true, team }, null, 2));
    return;
  }

  if (cmd === "add") {
    if (!args.id || !args.role || !args.cli) {
      console.error("add requires --root <dir> --id <id> --role <role> --cli <cli>");
      process.exit(2);
    }
    const existing = readProjectTeam(root) || {
      team_name: args.name || path.basename(root),
      members: [],
    };
    const member = {
      id: String(args.id).trim(),
      role: String(args.role).trim(),
      cli: normalizeCliName(args.cli),
      model: args.model ? String(args.model).trim() : "default",
      ...(args.mode ? { mode: String(args.mode).trim() } : {}),
      ...(args.effort ? { effort: String(args.effort).trim() } : {}),
      ...(args.coordinator ? { is_coordinator: true } : {}),
      ...(args.approver ? { is_approver: true } : {}),
      persona: args.persona ? String(args.persona).trim() : "",
      isolation: args.isolation
        ? String(args.isolation).trim()
        : args.coordinator || args.approver
          ? "none"
          : "worktree",
      approve: args.approve
        ? String(args.approve).trim()
        : args.approver
          ? "off"
          : args.isolation === "none" || args.coordinator
            ? "mailbox"
            : "worktree",
    };
    if (args.approver) {
      const cli = normalizeCliName(args.cli);
      const model = args.model ? String(args.model).trim() : "DeepSeek-Flash";
      const effort = args.effort ? `:${String(args.effort).trim()}` : "";
      existing.llm_guard = `${cli}:${model}${effort}`;
    }
    const fallbacks = args.fallback.map(parseFallbackSpec).filter(Boolean);
    if (fallbacks.length > 0) member.fallbacks = fallbacks;

    const idx = existing.members.findIndex((m) => String(m.id).toLowerCase() === member.id.toLowerCase());
    if (idx >= 0) existing.members[idx] = member;
    else existing.members.push(member);

    const written = writeProjectTeam(root, existing);
    console.log(JSON.stringify({ ok: true, action: idx >= 0 ? "updated" : "added", member, path: written.path }, null, 2));
    return;
  }

  if (cmd === "remove") {
    if (!args.id) {
      console.error("remove requires --root <dir> --id <id>");
      process.exit(2);
    }
    const existing = readProjectTeam(root);
    if (!existing) {
      console.error("team.json not found");
      process.exit(1);
    }
    const before = existing.members.length;
    existing.members = existing.members.filter(
      (m) => String(m.id).toLowerCase() !== String(args.id).toLowerCase(),
    );
    const written = writeProjectTeam(root, existing);
    console.log(JSON.stringify({ ok: true, removed: before - existing.members.length, path: written.path }, null, 2));
    return;
  }

  if (cmd === "resolve") {
    if (!args.role) {
      console.error("resolve requires --root <dir> --role <id-or-role>");
      process.exit(2);
    }
    const team = readProjectTeam(root);
    if (!team) {
      console.log(JSON.stringify({ ok: false, error: "team.json not found", path: teamFilePath(root) }, null, 2));
      process.exit(1);
    }
    const fbIdx = args["fallback-index"] != null ? Number(args["fallback-index"]) : -1;
    const resolved = resolveTeamRole(team, args.role, fbIdx, {
      addDirs: args["add-dir"],
      prompt: args.prompt ? String(args.prompt).trim() : null,
    });
    if (!resolved) {
      console.log(JSON.stringify({ ok: false, error: `role not found: ${args.role}` }, null, 2));
      process.exit(1);
    }
    console.log(JSON.stringify({ ok: true, resolved }, null, 2));
    return;
  }

  if (cmd === "spawn") {
    if (!args.role) {
      console.error("spawn requires --root <dir> --role <id-or-role>");
      process.exit(2);
    }
    const res = await spawnTeamWorker(root, args);
    console.log(JSON.stringify(res, null, 2));
    process.exit(res.ok ? 0 : 1);
  }

  if (cmd === "cleanup") {
    const res = cleanupTaskTeam(root, args);
    console.log(JSON.stringify(res, null, 2));
    process.exit(res.ok ? 0 : 1);
  }

  console.error(`Unknown subcommand: ${cmd}\n\n${HELP}`);
  process.exit(2);
}

const isMain =
  process.argv[1] &&
  path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isMain) {
  await runMain();
}
