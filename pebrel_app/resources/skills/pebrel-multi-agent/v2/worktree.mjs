#!/usr/bin/env node
// P22-1 — Worktree lifecycle core (multi-repo resolve / slot create / baseline
// sync / Rust+Node cache injection / 3-mode safe reclaim).
// Zero external dependencies; no import-time side effects. Every git call goes
// through `execFile("git", argv[])` (never a shell string).

import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { execFile } from "node:child_process";

const DEFAULT_BRANCH_PREFIX = "pebrel/";
const DEFAULT_CONTAINER_SUFFIX = "-wt";
const WINDOWS_PATH_LIMIT = 180;
const SLOT_RE = /^[a-z0-9_-]{1,24}$/;
const MERGE_SLOT = "_merge";

function isWindows() {
  return process.platform === "win32";
}

// Git refs are files: `refs/heads/pebrel/dev` cannot coexist with `refs/heads/pebrel/dev/job`.
function isRefConflict(stderr) {
  return /cannot lock ref|exists; cannot create/i.test(String(stderr || ""));
}

function wtError(code, extra = {}) {
  return Object.assign(new Error(code), { code, status: 400 }, extra);
}

function toPosix(p) {
  return String(p).replace(/\\/g, "/");
}

function sha8(text) {
  return crypto.createHash("sha256").update(String(text)).digest("hex").slice(0, 8);
}

function samePath(a, b) {
  if (!a || !b) return false;
  const ra = path.resolve(String(a));
  const rb = path.resolve(String(b));
  return isWindows() ? ra.toLowerCase() === rb.toLowerCase() : ra === rb;
}

function tsStamp() {
  return new Date().toISOString().replace(/[:.]/g, "-");
}

function normalizeSlotId(id) {
  let s = String(id ?? "")
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^[-_]+|[-_]+$/g, "");
  if (!s || s === MERGE_SLOT) s = "member";
  return SLOT_RE.test(s) ? s : s.slice(0, 24);
}

function memberBranchSegment(memberId) {
  const s = String(memberId ?? "")
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, "-")
    .replace(/^[-.]+|[-.]+$/g, "");
  return (s || "member").slice(0, 64);
}

function sanitizeJobSlug(jobId) {
  const s = String(jobId ?? "")
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return (s || "job").slice(0, 36);
}

function branchPrefixOf(policy) {
  const raw = policy?.branch_prefix;
  if (!raw) return DEFAULT_BRANCH_PREFIX;
  const trimmed = String(raw);
  return trimmed.endsWith("/") ? trimmed : `${trimmed}/`;
}

// Layout is pure (no fs writes) so callers/tests can pre-compute the slot path.
export function computeWorktreeLayout({ repoRoot, slotId, policy = {} } = {}) {
  if (!repoRoot) throw wtError("repo_root_required");
  const slot = SLOT_RE.test(String(slotId ?? "")) ? String(slotId) : normalizeSlotId(slotId);
  const suffix = policy?.container_suffix || DEFAULT_CONTAINER_SUFFIX;
  const parent = path.dirname(repoRoot);
  const repoName = path.basename(repoRoot);
  let container = path.join(parent, `${repoName}${suffix}`);
  let worktree = path.join(container, slot);
  let degraded = false;
  if (isWindows() && worktree.length > WINDOWS_PATH_LIMIT) {
    container = path.join(parent, ".wt");
    worktree = path.join(container, `${sha8(repoRoot)}-${slot}`);
    degraded = true;
  }
  return { slot, container, worktree, degraded };
}

// ---------------- git plumbing ----------------

function execGit(cwd, args, { timeout = 120_000 } = {}) {
  const argv = cwd ? ["-C", cwd, ...args] : args;
  return new Promise((resolve) => {
    execFile(
      "git",
      argv,
      { windowsHide: true, timeout, maxBuffer: 16 * 1024 * 1024 },
      (err, stdout, stderr) => {
        const code = err ? (Number.isInteger(err.code) ? err.code : 1) : 0;
        resolve({ code, stdout: stdout || "", stderr: stderr || "", error: err || null });
      },
    );
  });
}

async function tryGitToplevel(cand) {
  if (!cand) return null;
  let abs;
  try {
    abs = path.resolve(String(cand));
    if (!fs.statSync(abs).isDirectory()) return null;
  } catch {
    return null;
  }
  const r = await execGit(abs, ["rev-parse", "--show-toplevel"]);
  if (r.code !== 0) return null;
  const top = r.stdout.trim().split(/\r?\n/).filter(Boolean).pop();
  return top ? path.resolve(top) : null;
}

async function detectBaseBranchRef(repoRoot) {
  const sym = await execGit(repoRoot, ["symbolic-ref", "--short", "HEAD"]);
  if (sym.code === 0 && sym.stdout.trim()) return sym.stdout.trim();
  const sha = await execGit(repoRoot, ["rev-parse", "HEAD"]);
  return sha.code === 0 ? sha.stdout.trim() : "HEAD";
}

async function listWorktrees(repoRoot) {
  const r = await execGit(repoRoot, ["worktree", "list", "--porcelain"]);
  if (r.code !== 0) return [];
  const entries = [];
  let cur = null;
  for (const line of r.stdout.split(/\r?\n/)) {
    if (!line.trim()) {
      if (cur?.path) entries.push(cur);
      cur = null;
      continue;
    }
    const sp = line.indexOf(" ");
    const key = sp === -1 ? line : line.slice(0, sp);
    const val = sp === -1 ? "" : line.slice(sp + 1);
    if (key === "worktree") {
      if (cur?.path) entries.push(cur);
      cur = { path: path.resolve(val) };
    } else if (!cur) {
      cur = {};
    } else if (key === "branch") {
      cur.branch = val.replace(/^refs\/heads\//, "");
    } else if (key === "HEAD") {
      cur.head = val;
    } else if (key === "detached") {
      cur.detached = true;
    }
  }
  if (cur?.path) entries.push(cur);
  return entries;
}

async function listDirty(worktree) {
  const r = await execGit(worktree, ["status", "--porcelain"]);
  if (r.code !== 0) return [];
  return r.stdout.split(/\r?\n/).filter(Boolean);
}

async function countUnmerged(repoRoot, baseRef, branch) {
  if (!branch) return 0;
  const exists = await execGit(repoRoot, ["rev-parse", "--verify", "--quiet", branch]);
  if (exists.code !== 0) return 0;
  const r = await execGit(repoRoot, ["rev-list", "--count", `${baseRef}..${branch}`]);
  if (r.code !== 0) return 0;
  const n = Number(r.stdout.trim());
  return Number.isFinite(n) ? n : 0;
}

async function hasNestedJobBranches(repoRoot, anchor) {
  const r = await execGit(repoRoot, ["for-each-ref", "--format=%(refname)", `refs/heads/${anchor}/`]);
  return r.code === 0 && r.stdout.trim().length > 0;
}

// ---------------- public API ----------------

export async function resolveTargetRepo({ busRoot, team, member, job } = {}) {
  const candidates = [];
  if (job?.repo_root) candidates.push(job.repo_root);
  if (member?.repo_root) candidates.push(member.repo_root);
  const firstRoot = Array.isArray(team?.roots) ? team.roots.find((r) => r) : null;
  if (firstRoot) candidates.push(firstRoot);
  if (busRoot) candidates.push(busRoot);

  let degradeCwd = null;
  for (const cand of candidates) {
    const cwd = path.resolve(String(cand));
    if (!degradeCwd) degradeCwd = cwd;
    const repoRoot = await tryGitToplevel(cwd);
    if (!repoRoot) continue;
    let baseBranch = team?.worktree_policy?.base_branch;
    if (!baseBranch || baseBranch === "auto") baseBranch = await detectBaseBranchRef(repoRoot);
    return { repoRoot, baseBranch, isolated: true };
  }
  return {
    repoRoot: null,
    baseBranch: null,
    isolated: false,
    cwd: degradeCwd ?? null,
    reason: "not_a_git_repo",
  };
}

export async function ensureMemberWorktree({ repoRoot, memberId, baseRef, policy = {}, log } = {}) {
  if (!repoRoot) throw wtError("repo_root_required");
  const root = path.resolve(repoRoot);
  const layout = computeWorktreeLayout({ repoRoot: root, slotId: memberId, policy });
  const branch = `${branchPrefixOf(policy)}${memberBranchSegment(memberId)}`;

  if (layout.degraded && isWindows()) {
    await execGit(root, ["config", "--local", "core.longpaths", "true"]);
    log?.({ level: "warn", msg: "worktree_path_degraded", worktree: layout.worktree });
  }
  fs.mkdirSync(layout.container, { recursive: true });

  const ref = baseRef || (await detectBaseBranchRef(root));
  const entries = await listWorktrees(root);
  const existing = entries.find((e) => samePath(e.path, layout.worktree));

  if (existing) {
    if (fs.existsSync(path.join(layout.worktree, ".git"))) {
      return {
        worktree: layout.worktree,
        branch: existing.branch || branch,
        container: layout.container,
        created: false,
        degraded: layout.degraded,
      };
    }
    // Registered in git metadata but the checkout is broken -> prune + rebuild.
    await execGit(root, ["worktree", "prune"]);
    removeIncompleteCheckout(layout.worktree);
  } else if (fs.existsSync(layout.worktree)) {
    // Leftover directory not tracked by git -> clear it before a fresh add.
    await execGit(root, ["worktree", "prune"]);
    removeIncompleteCheckout(layout.worktree);
  }

  const add = await execGit(root, ["worktree", "add", "-B", branch, layout.worktree, ref]);
  if (add.code !== 0) {
    if (isRefConflict(add.stderr)) {
      // A sibling pebrel/<member>/<job> ref already owns the namespace: fall back to detached.
      const det = await execGit(root, ["worktree", "add", "--detach", layout.worktree, ref]);
      if (det.code !== 0) throw wtError("worktree_add_failed", { stderr: det.stderr });
      return {
        worktree: layout.worktree,
        branch: "HEAD",
        container: layout.container,
        created: true,
        degraded: layout.degraded,
        detached: true,
      };
    }
    throw wtError("worktree_add_failed", { stderr: add.stderr });
  }
  return {
    worktree: layout.worktree,
    branch,
    container: layout.container,
    created: true,
    degraded: layout.degraded,
  };
}

function removeIncompleteCheckout(wtPath) {
  if (!fs.existsSync(wtPath)) return;
  unlinkNodeModulesLink(wtPath);
  // A registered-but-broken checkout under a pebrel-controlled container only.
  fs.rmSync(wtPath, { recursive: true, force: true });
}

export async function syncWorktreeToBase({ worktree, repoRoot, baseBranch, job, member, policy = {} } = {}) {
  if (!worktree) throw wtError("worktree_required");
  if (!repoRoot) throw wtError("repo_root_required");
  const wt = path.resolve(worktree);
  const root = path.resolve(repoRoot);

  const dirtyFiles = await listDirty(wt);
  const isRework = Number(job?.rework_count ?? 0) > 0;

  if (isRework) {
    // Rework must keep the original workspace + branch context; never re-baseline.
    const cur = await execGit(wt, ["symbolic-ref", "--short", "HEAD"]);
    return { ok: true, branch: cur.code === 0 ? cur.stdout.trim() : "HEAD", preserved: true };
  }
  if (dirtyFiles.length > 0) {
    return { ok: false, dirty: true, dirtyFiles };
  }

  const baseRef = baseBranch && baseBranch !== "auto" ? baseBranch : await detectBaseBranchRef(root);
  const shaR = await execGit(root, ["rev-parse", baseRef]);
  if (shaR.code !== 0) return { ok: false, reason: "base_ref_not_found", baseBranch: baseRef };
  const baseSha = shaR.stdout.trim();

  const memberSeg = memberBranchSegment(member?.id ?? member?.member_id ?? "member");
  const prefix = branchPrefixOf(policy);
  const slug = sanitizeJobSlug(job?.id ?? "job");
  const strategy = policy?.branch_strategy || "per-job";
  const queueBusy = Boolean(job?.inMergeQueue ?? member?.inMergeQueue ?? false);
  const anchor = `${prefix}${memberSeg}`;
  const nestedBusy = strategy === "per-member" && !queueBusy && (await hasNestedJobBranches(root, anchor));

  let branch;
  if (strategy === "per-member" && !queueBusy && !nestedBusy) {
    branch = anchor;
  } else {
    // per-job, or per-member backing off to per-job while an unmerged queue item exists.
    branch = `${anchor}/${slug}`;
  }

  let co = await execGit(wt, ["checkout", "-B", branch, baseSha]);
  if (co.code !== 0 && isRefConflict(co.stderr)) {
    // Drop the idle anchor branch so the nested per-job namespace can be created.
    await execGit(wt, ["checkout", "--detach", baseSha]);
    await execGit(root, ["branch", "-D", anchor]);
    co = await execGit(wt, ["checkout", "-B", branch, baseSha]);
  }
  if (co.code !== 0) return { ok: false, reason: "checkout_failed", branch, stderr: co.stderr };
  return { ok: true, branch, baseSha, baseBranch: baseRef };
}

export async function configureRustCache({ repoRoot, containerDir, policy = {} } = {}) {
  if (!repoRoot) throw wtError("repo_root_required");
  if (policy?.shared_cargo_target === false) return { enabled: false, reason: "disabled_by_policy" };

  const root = path.resolve(repoRoot);
  if (!fs.existsSync(path.join(root, "Cargo.toml"))) {
    return { enabled: false, reason: "no_cargo_toml" };
  }
  const targetDir = path.resolve(policy?.cargo_target_dir || path.join(root, "target"));
  fs.mkdirSync(targetDir, { recursive: true });

  const cargoDir = path.join(path.resolve(containerDir), ".cargo");
  fs.mkdirSync(cargoDir, { recursive: true });
  const configPath = path.join(cargoDir, "config.toml");
  const content =
    "# Auto-generated by pebrel-multi-agent (P22) for shared Rust build cache.\n" +
    "# Safe to delete once no worktrees remain in this container.\n" +
    "[build]\n" +
    `target-dir = "${toPosix(targetDir)}"\n`;
  fs.writeFileSync(configPath, content);
  return { enabled: true, targetDir, configPath };
}

function sha256File(file) {
  try {
    return crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex");
  } catch {
    return null;
  }
}

function isSymlink(target) {
  try {
    return fs.lstatSync(target).isSymbolicLink();
  } catch {
    return false;
  }
}

export async function configureNodeDeps({ repoRoot, worktree, policy = {} } = {}) {
  if (!repoRoot) throw wtError("repo_root_required");
  const root = path.resolve(repoRoot);
  const wt = worktree ? path.resolve(worktree) : null;
  const pkgPath = path.join(root, "package.json");
  if (!fs.existsSync(pkgPath)) return { strategy: "none", reason: "no_package_json" };

  let pkg;
  try {
    pkg = JSON.parse(fs.readFileSync(pkgPath, "utf8"));
  } catch {
    return { strategy: "none", reason: "invalid_package_json" };
  }
  const deps = { ...(pkg.dependencies || {}), ...(pkg.devDependencies || {}) };
  if (Object.keys(deps).length === 0) return { strategy: "none", reason: "no_dependencies" };

  const hasPnpm = fs.existsSync(path.join(root, "pnpm-lock.yaml"));
  const hasNpm = fs.existsSync(path.join(root, "package-lock.json"));
  const hasYarn = fs.existsSync(path.join(root, "yarn.lock"));
  const mainNodeModules = path.join(root, "node_modules");

  const forced = policy?.node_deps_strategy || "auto";
  let strategy = forced;
  if (forced === "auto") {
    if (hasPnpm) strategy = "pnpm-offline";
    else if ((hasNpm || hasYarn) && fs.existsSync(mainNodeModules)) strategy = "junction";
    else strategy = "install";
  }
  if (strategy === "none") return { strategy: "none" };

  if (strategy === "pnpm-offline") {
    return { strategy: "pnpm-offline", command: ["pnpm", "install", "--offline", "--frozen-lockfile"] };
  }
  if (strategy === "install") return { strategy: "install" };

  // junction / symlink read-share
  if (!wt) return { strategy, reason: "worktree_required" };
  if (!fs.existsSync(mainNodeModules)) return { strategy: "install", reason: "main_node_modules_missing" };

  const lockName = hasPnpm
    ? "pnpm-lock.yaml"
    : hasYarn
      ? "yarn.lock"
      : hasNpm
        ? "package-lock.json"
        : null;
  if (lockName) {
    const mainHash = sha256File(path.join(root, lockName));
    const wtHash = sha256File(path.join(wt, lockName));
    if (mainHash && wtHash && mainHash !== wtHash) {
      return { strategy: "install", reason: "lockfile_mismatch" };
    }
  }

  const wtNodeModules = path.join(wt, "node_modules");
  if (isSymlink(wtNodeModules)) return { strategy: "junction", linked: true, reused: true };
  if (fs.existsSync(wtNodeModules)) {
    // A real directory already present in the worktree: never clobber it.
    return { strategy: "install", reason: "worktree_node_modules_present" };
  }
  fs.symlinkSync(mainNodeModules, wtNodeModules, isWindows() ? "junction" : "dir");
  return { strategy: "junction", linked: true };
}

function unlinkNodeModulesLink(wtPath) {
  const nm = path.join(wtPath, "node_modules");
  if (!isSymlink(nm)) return false;
  try {
    fs.unlinkSync(nm);
    return true;
  } catch {
    return false;
  }
}

function labelFrom(branch, worktreePath) {
  const source = branch || path.basename(worktreePath || "member");
  const seg = source.split("/").filter(Boolean).pop() || "member";
  return seg.replace(/[^a-z0-9._-]+/gi, "-").replace(/^-+|-+$/g, "") || "member";
}

async function writePatch({ worktree, branch, busDir, label, log }) {
  const dir = path.join(busDir, "v2", "archive", "patches");
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, `${label}-${tsStamp()}.patch`);

  const status = await execGit(worktree, ["status", "--porcelain"]);
  const statusLines = status.stdout.split(/\r?\n/).filter(Boolean);
  const untracked = statusLines.filter((l) => l.startsWith("??")).map((l) => l.slice(3));
  const diff = await execGit(worktree, ["diff", "HEAD"]);

  const header = [
    "# pebrel worktree snapshot (P22 archive)",
    `# worktree: ${worktree}`,
    `# branch: ${branch || "(detached)"}`,
    `# generated: ${new Date().toISOString()}`,
    "# untracked files:",
    ...(untracked.length ? untracked.map((f) => `#   ${f}`) : ["#   (none)"]),
    "",
  ].join("\n");
  fs.writeFileSync(file, `${header}\n${diff.stdout}`);
  log?.({ level: "info", msg: "worktree_patch_written", patch_backup: file });
  return file;
}

async function writeBundle({ repoRoot, baseRef, branch, busDir, log }) {
  const dir = path.join(busDir, "v2", "archive", "bundles");
  fs.mkdirSync(dir, { recursive: true });
  const label = branch.replace(/[^a-z0-9._-]+/gi, "-").replace(/^-+|-+$/g, "") || "branch";
  const file = path.join(dir, `${label}-${tsStamp()}.bundle`);

  // A delta range (base..branch) carries the base as a prerequisite and cannot be
  // cloned into an empty repo. Archiving the full branch keeps it standalone-restorable,
  // so `git clone <bundle>` can always recover the commit.
  const create = await execGit(repoRoot, ["bundle", "create", file, branch]);
  if (create.code !== 0) return { ok: false, path: file, error: create.stderr };
  let size = 0;
  try {
    size = fs.statSync(file).size;
  } catch {
    size = 0;
  }
  if (size <= 0) return { ok: false, path: file, error: "empty_bundle" };

  const verify = await execGit(repoRoot, ["bundle", "verify", file]);
  if (verify.code !== 0) return { ok: false, path: file, size, error: verify.stderr };
  log?.({ level: "info", msg: "worktree_bundle_written", bundle_backup: file, size });
  return { ok: true, path: file, size };
}

function cleanupContainer(container, log) {
  let entries;
  try {
    entries = fs.readdirSync(container);
  } catch {
    return;
  }
  // Keep shared containers alive while any sibling slot (member or _merge) remains.
  if (entries.filter((n) => n !== ".cargo").length > 0) return;
  try {
    fs.rmSync(path.join(container, ".cargo"), { recursive: true, force: true });
  } catch {
    /* ignore */
  }
  try {
    fs.rmdirSync(container);
  } catch {
    /* ignore */
  }
  log?.({ level: "info", msg: "worktree_container_removed", container });
}

export async function reclaimWorktree({
  repoRoot,
  worktreePath,
  branch,
  busDir,
  mode = "safe",
  log,
  baseBranch,
  inMergeQueue = false,
} = {}) {
  if (!repoRoot) throw wtError("repo_root_required");
  const root = path.resolve(repoRoot);
  const wt = worktreePath ? path.resolve(worktreePath) : null;
  if (wt && samePath(wt, root)) throw wtError("refuse_reclaim_main_worktree");
  if (mode !== "safe" && mode !== "archive-and-force") throw wtError("invalid_mode", { mode });

  const baseRef =
    baseBranch && baseBranch !== "auto" ? baseBranch : await detectBaseBranchRef(root);
  const exists = wt ? fs.existsSync(wt) : false;
  const dirtyFiles = exists ? await listDirty(wt) : [];
  const unmergedCommits = await countUnmerged(root, baseRef, branch);
  const queued = Boolean(inMergeQueue);
  const dirty = dirtyFiles.length > 0;
  const safeToDelete = !dirty && unmergedCommits === 0 && !queued;

  if (safeToDelete) {
    if (exists) {
      unlinkNodeModulesLink(wt);
      let remove = await execGit(root, ["worktree", "remove", wt]);
      if (remove.code !== 0) {
        // Only ignored build artifacts can block a verified-clean checkout.
        remove = await execGit(root, ["worktree", "remove", "--force", wt]);
      }
      if (remove.code !== 0) {
        return {
          removed: false,
          preserved: false,
          reason: "worktree_remove_failed",
          dirty_files: [],
          unmerged_commits: 0,
          stderr: remove.stderr,
        };
      }
    }
    await execGit(root, ["worktree", "prune"]);
    if (branch && branch.startsWith(DEFAULT_BRANCH_PREFIX)) {
      await execGit(root, ["branch", "-d", branch]);
    }
    if (wt) cleanupContainer(path.dirname(wt), log);
    return {
      removed: true,
      preserved: false,
      dirty_files: [],
      unmerged_commits: 0,
      patch_backup: null,
      bundle_backup: null,
    };
  }

  const reason = dirty ? "dirty_worktree" : unmergedCommits > 0 ? "unmerged_commits" : "in_merge_queue";

  if (mode === "safe") {
    let patch = null;
    if (exists && dirty) {
      patch = await writePatch({ worktree: wt, branch, busDir, label: labelFrom(branch, wt), log });
    }
    return {
      removed: false,
      preserved: true,
      reason,
      dirty_files: dirtyFiles,
      unmerged_commits: unmergedCommits,
      patch_backup: patch,
      bundle_backup: null,
    };
  }

  // archive-and-force: archive first, then force-remove; never lose work.
  let patch = null;
  let bundle = null;
  if (exists && dirty) {
    patch = await writePatch({ worktree: wt, branch, busDir, label: labelFrom(branch, wt), log });
  }
  if (unmergedCommits > 0 && branch) {
    const b = await writeBundle({ repoRoot: root, baseRef, branch, busDir, log });
    if (!b.ok) {
      return {
        removed: false,
        preserved: true,
        reason: "bundle_archive_failed",
        dirty_files: dirtyFiles,
        unmerged_commits: unmergedCommits,
        patch_backup: patch,
        bundle_backup: null,
        error: b.error,
      };
    }
    bundle = b.path;
  }
  if (exists) {
    unlinkNodeModulesLink(wt);
    const remove = await execGit(root, ["worktree", "remove", "--force", wt]);
    if (remove.code !== 0) {
      return {
        removed: false,
        preserved: true,
        reason: "worktree_remove_failed",
        dirty_files: dirtyFiles,
        unmerged_commits: unmergedCommits,
        patch_backup: patch,
        bundle_backup: bundle,
        stderr: remove.stderr,
      };
    }
  }
  await execGit(root, ["worktree", "prune"]);
  if (branch) await execGit(root, ["branch", "-D", branch]);
  if (wt) cleanupContainer(path.dirname(wt), log);
  return {
    removed: true,
    preserved: false,
    reason: "archived_and_forced",
    dirty_files: dirtyFiles,
    unmerged_commits: unmergedCommits,
    patch_backup: patch,
    bundle_backup: bundle,
  };
}
