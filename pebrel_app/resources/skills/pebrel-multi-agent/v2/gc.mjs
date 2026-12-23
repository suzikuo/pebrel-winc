#!/usr/bin/env node
// V2 GC engine for .agent-bus slimming (Wave 1-B).
// Fail-closed by construction: every deletion target is planned first, then
// re-validated (absolute .agent-bus root + realpath fence + hard whitelist)
// before the execute phase; dry-run performs zero writes.
// Zero external dependencies — node:fs / node:path / node:zlib only.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import zlib from "node:zlib";
import { execFile } from "node:child_process";
import { computeWorktreeLayout, reclaimWorktree } from "./worktree.mjs";

const ACTIVE_JOB_STATES = new Set(["queued", "assigned", "running", "review"]);
const ACTIVE_MERGE_STATUSES = new Set(["queued", "pending", "rebasing", "verifying", "merging", "waiting_clean_main"]);
const RESERVED_TOP_DIRS = new Set(["v2", "memory", ".build-locks", "archive", "scripts", "attachments"]);
// Only rotated script-log backups (.log.1 / .log.2) may ever be pruned; active *.log never is.
const SCRIPT_LOG_BACKUP_RE = /\.log\.[12]$/i;
// Hosted clipboard image layout created by `chat_files.rs::hosted_file_name`.
// Ordinary user files placed under `.agent-bus/attachments/` (e.g. notes.txt)
// never match and are never planned or deleted by GC.
const HOSTED_ATTACHMENT_RE = /^paste-[0-9a-f]{16}\.(?:png|jpe?g|webp|gif|bmp)$/i;
const DRAFT_REFS_FILE = ".draft-refs.json";
const ATTACHMENTS_LOCK_PREFIX = ".attachments.lock";
const ATTACHMENTS_LOCK_GEN_RE = /^\.attachments\.lock\.g\.([1-9][0-9]*)(\.rel)?$/;
const DRAFT_REFS_MAX_BYTES = 4 * 1024 * 1024;
const ATTACHMENTS_LOCK_TIMEOUT_MS = 5_000;
const SLEEP_BUFFER = new Int32Array(new SharedArrayBuffer(4));

export const DEFAULT_POLICY = Object.freeze({
  keep_runs: 8,
  min_age_hours: 24,
  include_v1: true,
  archive: false,
  prune_db: true,
  vacuum: false,
  force_undistilled: false,
  offline: false,
  prune_archive_days: null,
  log_max_bytes: 262_144,
  log_min_age_days: 7,
  archive_max_log_bytes: 65_536,
  attachments_min_age_hours: 24,
});

function gcError(code, extra = {}) {
  return Object.assign(new Error(code), { code, status: 400 }, extra);
}

function isWindows() {
  return process.platform === "win32";
}

function normForCompare(target) {
  const resolved = path.resolve(String(target));
  return isWindows() ? resolved.toLowerCase() : resolved;
}

function relPosix(baseDir, target) {
  return path.relative(baseDir, target).replace(/\\/g, "/");
}

function mtimeMsOf(target) {
  try {
    return fs.statSync(target).mtimeMs;
  } catch {
    return null;
  }
}

function fileSizeOf(target) {
  try {
    return fs.statSync(target).size;
  } catch {
    return 0;
  }
}

// ---------------- Fail-closed path guards (spec §4.2) ----------------

// Guard 1: validate the ORIGINAL busDir string before any resolve/deletion.
export function inspectBusDir(rawBusDir) {
  const raw = String(rawBusDir ?? "");
  if (!raw.trim()) throw gcError("bus_dir_required");
  if (!path.isAbsolute(raw)) throw gcError("bus_dir_not_absolute", { bus_dir: raw });

  let lst;
  try {
    lst = fs.lstatSync(raw);
  } catch {
    throw gcError("bus_dir_not_found", { bus_dir: raw });
  }
  if (lst.isSymbolicLink()) throw gcError("bus_dir_is_symlink", { bus_dir: raw });
  if (!lst.isDirectory()) throw gcError("bus_dir_not_directory", { bus_dir: raw });

  const trimmed = raw.replace(/[\\/]+$/, "");
  const base = path.basename(trimmed);
  if (base.toLowerCase() !== ".agent-bus") throw gcError("bus_dir_bad_basename", { basename: base });

  const resolved = path.resolve(trimmed);
  const root = path.parse(resolved).root;
  if (normForCompare(resolved) === normForCompare(root)) throw gcError("bus_dir_is_drive_root", { bus_dir: resolved });
  if (normForCompare(path.dirname(resolved)) === normForCompare(root)) {
    throw gcError("bus_dir_too_shallow", { bus_dir: resolved });
  }

  return { raw, resolved, realBusDir: fs.realpathSync.native(raw) };
}

// Guard 2: a target must strictly live below the real bus dir (no symlink/.. escape).
export function assertContained(realBusDir, target) {
  let realTarget;
  try {
    realTarget = fs.realpathSync.native(target);
  } catch {
    throw gcError("target_missing", { target: String(target) });
  }
  const busPrefix = normForCompare(realBusDir);
  const prefix = busPrefix.endsWith(path.sep) ? busPrefix : `${busPrefix}${path.sep}`;
  if (!normForCompare(realTarget).startsWith(prefix)) {
    throw gcError("target_outside_bus", { target: String(target) });
  }
  return realTarget;
}

// Guard 3: hard whitelist — never deletable, at any depth.
export function isWhitelistedRel(relPath) {
  const rel = String(relPath).replace(/\\/g, "/").toLowerCase().replace(/^\.\//, "");
  if (!rel || rel === ".") return true;
  if (rel === "team.json") return true;
  if (rel === "memory" || rel.startsWith("memory/")) return true;
  if (rel === "v2/state.sqlite" || rel.startsWith("v2/state.sqlite-")) return true;
  if (rel === "v2/daemon.json" || rel === "v2/approver.json") return true;
  if (rel === "v2/archive" || rel.startsWith("v2/archive/")) return true;
  if (rel === "v2" || rel === "v2/runs" || rel === "v2/mcp-configs" || rel === ".build-locks") return true;
  // The hosted-attachment directory itself is never a deletion target; only
  // the orphan files inside it are planned by the attachment GC section.
  if (rel === "attachments") return true;
  if (/(^|\/)incident-[^/]*\.md$/.test(rel)) return true;
  // Companion scripts + scripts.json are source-of-truth: never prunable.
  if (rel === "scripts" || rel.startsWith("scripts/")) return true;
  // Script logs: keep the active *.log (and the dir itself); only rotated backups are prunable.
  if (rel === "v2/script-logs" || rel.startsWith("v2/script-logs/")) return !SCRIPT_LOG_BACKUP_RE.test(rel);
  return false;
}

function resolveDeletable(bus, target, { allowArchive = false } = {}) {
  const real = assertContained(bus.realBusDir, target);
  const rel = relPosix(bus.realBusDir, real);
  if (isWhitelistedRel(rel)) {
    const archiveException = allowArchive && /^v2\/archive\//i.test(rel);
    if (!archiveException) throw gcError("target_whitelisted", { target: rel });
  }
  return { real, rel };
}

// ---------------- Filesystem helpers ----------------

function collectRunFiles(dir) {
  const files = [];
  const walk = (current) => {
    let entries;
    try {
      entries = fs.readdirSync(current, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      if (entry.isSymbolicLink()) continue;
      const full = path.join(current, entry.name);
      if (entry.isDirectory()) {
        walk(full);
        continue;
      }
      if (!entry.isFile()) continue;
      if (/^INCIDENT-.*\.md$/i.test(entry.name)) continue;
      files.push(full);
    }
  };
  walk(dir);
  return files;
}

function dirSizeAndIncident(dir) {
  let bytes = 0;
  let hasIncident = false;
  const walk = (current) => {
    let entries;
    try {
      entries = fs.readdirSync(current, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      const full = path.join(current, entry.name);
      if (/^INCIDENT-.*\.md$/i.test(entry.name)) hasIncident = true;
      if (entry.isSymbolicLink()) continue;
      if (entry.isDirectory()) {
        walk(full);
      } else if (entry.isFile()) {
        bytes += fileSizeOf(full);
      }
    }
  };
  walk(dir);
  return { bytes, hasIncident };
}

function pruneEmptyTree(root, keepRoot = false) {
  let entries;
  try {
    entries = fs.readdirSync(root, { withFileTypes: true });
  } catch {
    return;
  }
  for (const entry of entries) {
    if (entry.isSymbolicLink() || !entry.isDirectory()) continue;
    const sub = path.join(root, entry.name);
    pruneEmptyTree(sub, false);
  }
  if (keepRoot) return;
  try {
    if (fs.readdirSync(root).length === 0) fs.rmdirSync(root);
  } catch {}
}

function isPidDead(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return false;
  } catch (err) {
    return err && err.code === "ESRCH";
  }
}

function readLockPid(file) {
  let text = "";
  try {
    const stat = fs.statSync(file);
    if (!stat.isFile() || stat.size > 8192) return null;
    text = fs.readFileSync(file, "utf8");
  } catch {
    return null;
  }
  const quoted = text.match(/"pid"\s*:\s*(\d+)/);
  if (quoted) return Number(quoted[1]);
  const bare = text.match(/^\s*(\d+)\s*$/m);
  if (bare) return Number(bare[1]);
  return null;
}

function sanitizeRunId(runId) {
  return String(runId || "run").replace(/[^\w.@-]/g, "_").slice(0, 120) || "run";
}

// ---------------- Policy ----------------

function normalizePolicy(raw = {}) {
  const input = raw && typeof raw === "object" ? raw : {};
  const pick = (snake, camel, fallback) => {
    if (input[snake] !== undefined) return input[snake];
    if (camel && input[camel] !== undefined) return input[camel];
    return fallback;
  };
  const num = (value, fallback, min = 0) => {
    const parsed = Number(value);
    return Number.isFinite(parsed) ? Math.max(min, Math.floor(parsed)) : fallback;
  };
  const bool = (value, fallback) => (value === undefined ? fallback : Boolean(value));
  const archiveDays = pick("prune_archive_days", "pruneArchiveDays", null);
  return {
    keep_runs: num(pick("keep_runs", "keepRuns", DEFAULT_POLICY.keep_runs), DEFAULT_POLICY.keep_runs),
    min_age_hours: num(pick("min_age_hours", "minAgeHours", DEFAULT_POLICY.min_age_hours), DEFAULT_POLICY.min_age_hours),
    include_v1: bool(pick("include_v1", "includeV1", DEFAULT_POLICY.include_v1), DEFAULT_POLICY.include_v1),
    archive: bool(pick("archive", "archive", DEFAULT_POLICY.archive), DEFAULT_POLICY.archive),
    prune_db: bool(pick("prune_db", "pruneDb", DEFAULT_POLICY.prune_db), DEFAULT_POLICY.prune_db),
    vacuum: bool(pick("vacuum", "vacuum", DEFAULT_POLICY.vacuum), DEFAULT_POLICY.vacuum),
    force_undistilled: bool(
      pick("force_undistilled", "forceUndistilled", DEFAULT_POLICY.force_undistilled),
      DEFAULT_POLICY.force_undistilled,
    ),
    offline: bool(pick("offline", "offline", false), false),
    prune_archive_days: archiveDays == null || archiveDays === "" ? null : num(archiveDays, 0, 0),
    log_max_bytes: num(pick("log_max_bytes", "logMaxBytes", DEFAULT_POLICY.log_max_bytes), DEFAULT_POLICY.log_max_bytes),
    log_min_age_days: num(pick("log_min_age_days", "logMinAgeDays", DEFAULT_POLICY.log_min_age_days), DEFAULT_POLICY.log_min_age_days),
    archive_max_log_bytes: num(
      pick("archive_max_log_bytes", "archiveMaxLogBytes", DEFAULT_POLICY.archive_max_log_bytes),
      DEFAULT_POLICY.archive_max_log_bytes,
    ),
    attachments_min_age_hours: num(
      pick("attachments_min_age_hours", "attachmentsMinAgeHours", DEFAULT_POLICY.attachments_min_age_hours),
      DEFAULT_POLICY.attachments_min_age_hours,
    ),
  };
}

// ---------------- Store adapters (dependency injection) ----------------

function readRuns(store) {
  if (!store || typeof store.listRuns !== "function") return [];
  try {
    const rows = store.listRuns(1000);
    return Array.isArray(rows) ? rows.filter((row) => row && row.id) : [];
  } catch {
    return [];
  }
}

function hasOpenJobs(store, runId) {
  if (!store || typeof store.listJobs !== "function") return false;
  try {
    const jobs = store.listJobs(runId);
    if (!Array.isArray(jobs)) return false;
    return jobs.some((job) => ACTIVE_JOB_STATES.has(String(job?.state || "")));
  } catch {
    return false;
  }
}

function readMemberIds(store) {
  if (!store || typeof store.listMembers !== "function") return null;
  try {
    const members = store.listMembers();
    if (!Array.isArray(members)) return null;
    return new Set(members.map((member) => String(member?.id ?? "")).filter(Boolean));
  } catch {
    return null;
  }
}

// Attachment references come from the store's attachment-only entry point. A
// missing reader returns null so the attachment GC section fails closed and
// never deletes a file whose reference status cannot be verified.
function readAttachmentPaths(store) {
  if (!store || typeof store.listAttachmentPaths !== "function") return null;
  try {
    const rows = store.listAttachmentPaths();
    return Array.isArray(rows) ? rows.map((item) => String(item ?? "")) : null;
  } catch {
    return null;
  }
}

function isManagedAttachmentName(name) {
  return HOSTED_ATTACHMENT_RE.test(String(name ?? ""));
}

function sleepSync(ms) {
  Atomics.wait(SLEEP_BUFFER, 0, 0, ms);
}

function currentHostName() {
  try {
    return String(os.hostname() || "").toLowerCase();
  } catch {
    return "";
  }
}

function isPidDefinitivelyDead(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return false;
  } catch (err) {
    return err?.code === "ESRCH";
  }
}

function lockGenPath(dir, gen) {
  return path.join(dir, `${ATTACHMENTS_LOCK_PREFIX}.g.${gen}`);
}

function lockRelPath(dir, gen) {
  return path.join(dir, `${ATTACHMENTS_LOCK_PREFIX}.g.${gen}.rel`);
}

function listAttachmentLockGenerations(dir) {
  let maxGen = 0n;
  let maxSeen = 0n;
  const released = new Set();
  const entries = [];
  let names = [];
  try {
    names = fs.readdirSync(dir);
  } catch {
    return null;
  }
  for (const name of names) {
    const match = ATTACHMENTS_LOCK_GEN_RE.exec(name);
    if (!match) continue;
    const gen = BigInt(match[1]);
    if (gen > maxSeen) maxSeen = gen;
    if (match[2]) {
      released.add(gen);
    } else if (gen > maxGen) {
      maxGen = gen;
    }
    entries.push({ name, gen, isRel: Boolean(match[2]) });
  }
  return { maxGen, maxSeen, released, entries };
}

function isLockGenerationReclaimable(dir, gen) {
  let parsed;
  try {
    const text = fs.readFileSync(lockGenPath(dir, gen), "utf8").replace(/^\uFEFF/, "");
    parsed = JSON.parse(text);
  } catch {
    // Missing, empty (writer mid-publish), or corrupt payload: never reclaim.
    return false;
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return false;
  const host = currentHostName();
  if (!host || typeof parsed.host !== "string" || parsed.host.toLowerCase() !== host) {
    return false;
  }
  if (typeof parsed.platform !== "string" || parsed.platform !== process.platform) {
    return false;
  }
  const pid = parsed.pid;
  if (!Number.isInteger(pid) || pid <= 0) return false;
  // Never reclaim solely by age: a slow live holder remains protected until it
  // releases or its process definitively exits on this same host + platform.
  return isPidDefinitivelyDead(pid);
}

function gcOldAttachmentLockGenerations(dir, state, myGen) {
  const keepFrom = myGen > 1n ? myGen - 1n : 0n;
  for (const entry of state.entries) {
    if (entry.gen >= keepFrom) continue;
    try {
      fs.unlinkSync(path.join(dir, entry.name));
    } catch {}
  }
}

// Generation-fenced cross-process lock shared with `chat_files_lease.rs`.
// Publishes complete, fsynced JSON owner metadata into immutable
// `.attachments.lock.g.<N>` files via stage file + atomic hardlink (EEXIST),
// and releases via `.attachments.lock.g.<N>.rel` markers. Zero create-then-write
// window, zero check-then-unlink on active lock paths, and zero age-based
// eviction of slow live holders.
// Returns `{ acquired: true, value }` or `{ acquired: false }` so callers fail closed.
export function withAttachmentsLock(
  busDir,
  fn,
  { timeoutMs = ATTACHMENTS_LOCK_TIMEOUT_MS, beforePublish = null, afterCreate = null } = {},
) {
  const dir = path.join(busDir, "attachments");
  try {
    fs.mkdirSync(dir, { recursive: true });
  } catch {
    return { acquired: false };
  }
  const token = `${process.pid}-${Date.now()}-${Math.random().toString(16).slice(2)}`;
  const host = currentHostName();
  const deadline = Date.now() + timeoutMs;
  let backoffMs = 2;
  let myGen = 0n;
  while (myGen === 0n) {
    const state = listAttachmentLockGenerations(dir);
    if (!state) return { acquired: false };
    let canAttempt = true;
    if (state.maxGen > 0n && !state.released.has(state.maxGen)) {
      if (state.maxGen < state.maxSeen) {
        canAttempt = false;
      } else {
        canAttempt = isLockGenerationReclaimable(dir, state.maxGen);
      }
    }
    if (canAttempt) {
      const nextGen = state.maxSeen + 1n;
      const genPath = lockGenPath(dir, nextGen);
      const stagePath = path.join(dir, `${ATTACHMENTS_LOCK_PREFIX}.stage.${token}`);
      const payload = JSON.stringify({
        pid: process.pid,
        host,
        platform: process.platform,
        token,
        created_at: Date.now(),
        gen: String(nextGen),
      });
      let stageCreated = false;
      let published = false;
      try {
        const fd = fs.openSync(stagePath, "wx");
        stageCreated = true;
        try {
          fs.writeFileSync(fd, payload);
          fs.fsyncSync(fd);
        } finally {
          fs.closeSync(fd);
        }
        if (typeof beforePublish === "function") beforePublish(nextGen, stagePath);
        fs.linkSync(stagePath, genPath);
        published = true;
      } catch (err) {
        if (err?.code !== "EEXIST") return { acquired: false };
      } finally {
        if (stageCreated) {
          try {
            fs.unlinkSync(stagePath);
          } catch {}
        }
      }
      if (published) {
        if (typeof afterCreate === "function") afterCreate(nextGen);
        const after = listAttachmentLockGenerations(dir);
        if (after && after.maxGen === nextGen && after.maxSeen === nextGen) {
          gcOldAttachmentLockGenerations(dir, after, nextGen);
          myGen = nextGen;
          break;
        }
        // A newer generation appeared concurrently; yield without releasing or
        // touching any other generation file.
      }
    }
    if (Date.now() >= deadline) return { acquired: false };
    sleepSync(backoffMs);
    backoffMs = Math.min(backoffMs * 2, 25);
  }
  try {
    return { acquired: true, value: fn() };
  } finally {
    try {
      const before = listAttachmentLockGenerations(dir);
      if (before && before.maxGen === myGen && before.maxSeen === myGen) {
        const fd = fs.openSync(lockRelPath(dir, myGen), "wx");
        fs.closeSync(fd);
      }
    } catch {}
  }
}

// Active & stashed draft lease sidecar written by the desktop app under
// `<bus>/attachments/.draft-refs.json`. Format:
// `{ holders: { "<id>": { updated_at: <epoch_ms>, files: ["paste-....png"] } } }`
// Missing file means no active draft leases; corrupt/unreadable file returns
// null so GC fails closed and deletes nothing.
function readDraftAttachmentNames(bus, now, minAgeHours) {
  const file = path.join(bus.resolved, "attachments", DRAFT_REFS_FILE);
  let lst;
  try {
    lst = fs.lstatSync(file);
  } catch (err) {
    if (err?.code === "ENOENT") return new Set();
    return null;
  }
  if (!lst.isFile() || lst.isSymbolicLink() || lst.size > DRAFT_REFS_MAX_BYTES) {
    return null;
  }
  let parsed;
  try {
    parsed = JSON.parse(fs.readFileSync(file, "utf8").replace(/^\uFEFF/, ""));
  } catch {
    return null;
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
  const holders = parsed.holders;
  if (holders === undefined || holders === null) return new Set();
  if (typeof holders !== "object" || Array.isArray(holders)) return null;
  const ttlMs = minAgeHours > 0 ? minAgeHours * 3_600_000 : 60_000;
  const cutoff = now - ttlMs;
  const names = new Set();
  for (const holder of Object.values(holders)) {
    if (!holder || typeof holder !== "object" || Array.isArray(holder)) return null;
    const updatedAt = Number(holder.updated_at);
    if (!Number.isFinite(updatedAt) || updatedAt < cutoff) continue;
    if (!Array.isArray(holder.files)) continue;
    for (const raw of holder.files) {
      const norm = String(raw ?? "").trim().replace(/\\/g, "/");
      if (!norm) continue;
      if (!norm.includes("/")) {
        if (isManagedAttachmentName(norm)) names.add(norm.toLowerCase());
        continue;
      }
      const base = norm.split("/").pop();
      const dir = norm.slice(0, norm.lastIndexOf("/"));
      const dirBase = dir.split("/").pop().toLowerCase();
      if (
        base &&
        isManagedAttachmentName(base) &&
        (dirBase === "attachments" || norm.toLowerCase().includes(".agent-bus/attachments/"))
      ) {
        names.add(base.toLowerCase());
      }
    }
  }
  return names;
}

// Any stored attachment string that points into an `attachments/` directory
// protects that basename, whether it was saved project-relative
// (`.agent-bus/attachments/x.png`), bare (`attachments/x.png`) or absolute.
// Legacy `%TEMP%/pebrel-chat-*` paths never match and are never touched.
function attachmentRefNames(rawPaths) {
  const names = new Set();
  for (const raw of Array.isArray(rawPaths) ? rawPaths : []) {
    const norm = String(raw ?? "").trim().replace(/\\/g, "/");
    if (!norm) continue;
    const base = norm.split("/").pop();
    if (!base) continue;
    const dir = norm.includes("/") ? norm.slice(0, norm.lastIndexOf("/")) : "";
    const dirBase = dir.split("/").pop().toLowerCase();
    if (dirBase === "attachments" || norm.toLowerCase().includes(".agent-bus/attachments/")) {
      names.add(base.toLowerCase());
    }
  }
  return names;
}

// ---------------- Archive ----------------

function buildArchive(run, jobs) {
  return {
    version: 1,
    archived_at: new Date().toISOString(),
    run: {
      id: run.id,
      title: run.title ?? "",
      state: run.state ?? "",
      distilled_at: run.distilled_at ?? null,
    },
    jobs: (Array.isArray(jobs) ? jobs : []).map((job) => ({
      id: job?.id ?? "",
      title: job?.title ?? "",
      state: job?.state ?? "",
      summary: job?.summary ?? "",
    })),
    files: [],
  };
}

function addArchiveFiles(payload, runDir, files, maxLogBytes) {
  for (const file of files) {
    const name = path.basename(file).toLowerCase();
    if (!/\.(md|log)$/.test(name)) continue;
    let stat;
    try {
      stat = fs.statSync(file);
    } catch {
      continue;
    }
    if (name.endsWith(".log") && stat.size > maxLogBytes) continue;
    let content;
    try {
      content = fs.readFileSync(file, "utf8");
    } catch {
      continue;
    }
    payload.files.push({ name: relPosix(runDir, file), size: stat.size, content });
  }
  return payload;
}

function writeArchiveFile(bus, run, payload) {
  const archiveDir = path.join(bus.resolved, "v2", "archive");
  fs.mkdirSync(archiveDir, { recursive: true });
  const safeId = sanitizeRunId(run.id);
  const outFile = path.join(archiveDir, `${safeId}.json.gz`);
  // Fail-closed: the archive file itself must stay inside the bus.
  assertContained(bus.realBusDir, archiveDir);
  fs.writeFileSync(outFile, zlib.gzipSync(Buffer.from(JSON.stringify(payload), "utf8")));
  return outFile;
}

// ---------------- Engine ----------------

export function runGc({ busDir, store = null, policy = {}, dryRun = true } = {}) {
  const bus = inspectBusDir(busDir);
  const opts = normalizePolicy(policy);
  const dry = Boolean(dryRun);
  if (!dry && opts.offline !== true) throw gcError("gc_requires_offline");

  const now = Date.now();
  const activeCutoff = now - opts.min_age_hours * 3_600_000;
  const logCutoff = now - opts.log_min_age_days * 86_400_000;

  const result = {
    ok: true,
    dry_run: dry,
    bus_dir: bus.resolved,
    policy: {
      keep_runs: opts.keep_runs,
      min_age_hours: opts.min_age_hours,
      include_v1: opts.include_v1,
      archive: opts.archive,
      prune_db: opts.prune_db,
      vacuum: opts.vacuum,
      force_undistilled: opts.force_undistilled,
      offline: opts.offline,
      prune_archive_days: opts.prune_archive_days,
      attachments_min_age_hours: opts.attachments_min_age_hours,
    },
    runs: {
      protected_active: [],
      kept: [],
      skipped_undistilled: [],
      pruned: [],
      trimmed_logs: [],
    },
    v1_dirs_removed: [],
    orphan_configs_removed: [],
    stale_locks_removed: [],
    script_logs_pruned: [],
    db_pruned: { events: 0, audit_log: 0, messages: 0, memories: 0, wal_checkpointed: false },
    archived: [],
    archive_pruned: [],
    attachments: {
      kept_referenced: [],
      kept_recent: [],
      removed: [],
      skipped_busy: [],
      skipped_reason: null,
      reclaimed_bytes: 0,
    },
    reclaimed_bytes: 0,
  };

  // Phase 1 — plan (no writes).
  const plan = {
    files: [], // { path, rel, size, allowArchive? }
    attachmentFiles: [], // { path, rel, name, size }
    dirs: [], // V1 trees
    runDirs: [], // run dirs to clean up after their files are gone
    archiveWrites: [], // { run, runDir, files }
    size: 0,
  };

  const runs = readRuns(store);
  const runRoot = path.join(bus.resolved, "v2", "runs");

  let runEntries = [];
  try {
    runEntries = fs.readdirSync(runRoot, { withFileTypes: true });
  } catch {
    runEntries = [];
  }
  const runDirs = new Map();
  for (const entry of runEntries) {
    if (!entry.isDirectory() || entry.isSymbolicLink()) continue;
    runDirs.set(entry.name, path.join(runRoot, entry.name));
  }

  const known = [];
  for (const run of runs) {
    const dir = runDirs.get(String(run.id));
    if (!dir) continue; // unknown/orphan dirs are never touched (fail-closed)
    known.push({ run, dir });
  }

  const isProtected = ({ run, dir }) => {
    if (String(run.state || "").toLowerCase() === "running") return true;
    if (hasOpenJobs(store, run.id)) return true;
    const mtime = mtimeMsOf(dir);
    return mtime != null && mtime > activeCutoff;
  };

  const protectedRuns = [];
  const completed = [];
  for (const item of known) {
    if (isProtected(item)) protectedRuns.push(item);
    else completed.push(item);
  }
  completed.sort(
    (a, b) =>
      String(b.run.updated_at || "").localeCompare(String(a.run.updated_at || "")) ||
      String(a.run.id).localeCompare(String(b.run.id)),
  );

  const planTrimLogs = (item) => {
    for (const file of collectRunFiles(item.dir)) {
      if (!/\.log$/i.test(file)) continue;
      let stat;
      try {
        stat = fs.statSync(file);
      } catch {
        continue;
      }
      if (stat.size > opts.log_max_bytes && stat.mtimeMs < logCutoff) {
        plan.files.push({ path: file, rel: relPosix(bus.resolved, file), size: stat.size });
        result.runs.trimmed_logs.push({ path: relPosix(bus.resolved, file), bytes: stat.size });
      }
    }
  };

  const planPruneRun = (item) => {
    const files = collectRunFiles(item.dir);
    if (opts.archive) plan.archiveWrites.push({ run: item.run, runDir: item.dir, files });
    for (const file of files) {
      plan.files.push({ path: file, rel: relPosix(bus.resolved, file), size: fileSizeOf(file) });
    }
    plan.runDirs.push({ path: item.dir });
    result.runs.pruned.push(item.run.id);
  };

  completed.forEach((item, index) => {
    if (index < opts.keep_runs) {
      result.runs.kept.push(item.run.id);
      planTrimLogs(item);
    } else if (item.run.distilled_at) {
      planPruneRun(item);
    } else if (opts.force_undistilled) {
      planPruneRun(item);
    } else {
      result.runs.skipped_undistilled.push(item.run.id);
    }
  });

  // V1 legacy dirs.
  if (opts.include_v1) {
    let topEntries = [];
    try {
      topEntries = fs.readdirSync(bus.resolved, { withFileTypes: true });
    } catch {
      topEntries = [];
    }
    for (const entry of topEntries) {
      if (!entry.isDirectory() || entry.isSymbolicLink()) continue;
      const name = entry.name;
      const lower = name.toLowerCase();
      if (RESERVED_TOP_DIRS.has(lower) || lower.startsWith(".")) continue;
      const full = path.join(bus.resolved, name);
      const mtime = mtimeMsOf(full);
      if (mtime == null || mtime > activeCutoff) continue;

      const manifestPath = path.join(full, "manifest.json");
      const donePath = path.join(full, "done");
      let eligible = false;
      if (fs.existsSync(manifestPath)) {
        try {
          const manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
          if (String(manifest?.state || "").toLowerCase() === "running") continue;
          eligible = true;
        } catch {
          continue; // unreadable/unparsable manifest: fail-closed skip
        }
      }
      if (!eligible && fs.existsSync(donePath)) eligible = true;
      if (!eligible && /^\d{8}-/.test(name)) eligible = true;
      if (!eligible) continue;

      const { bytes, hasIncident } = dirSizeAndIncident(full);
      if (hasIncident) continue; // incident docs are never deleted, even inside V1 leftovers
      plan.dirs.push({ path: full, rel: relPosix(bus.resolved, full), size: bytes });
      result.v1_dirs_removed.push(relPosix(bus.resolved, full));
    }
  }

  // Orphan mcp-configs (only when the roster is known and non-empty).
  const memberIds = readMemberIds(store);
  if (memberIds && memberIds.size > 0) {
    const configDir = path.join(bus.resolved, "v2", "mcp-configs");
    let entries = [];
    try {
      entries = fs.readdirSync(configDir, { withFileTypes: true });
    } catch {
      entries = [];
    }
    for (const entry of entries) {
      if (!entry.isFile() || entry.isSymbolicLink() || !/\.json$/i.test(entry.name)) continue;
      const memberId = entry.name.replace(/\.json$/i, "");
      if (memberIds.has(memberId)) continue;
      const full = path.join(configDir, entry.name);
      plan.files.push({ path: full, rel: relPosix(bus.resolved, full), size: fileSizeOf(full) });
      result.orphan_configs_removed.push(relPosix(bus.resolved, full));
    }
  }

  // Dead .build-locks.
  const lockDir = path.join(bus.resolved, ".build-locks");
  let lockEntries = [];
  try {
    lockEntries = fs.readdirSync(lockDir, { withFileTypes: true });
  } catch {
    lockEntries = [];
  }
  for (const entry of lockEntries) {
    if (!entry.isFile() || entry.isSymbolicLink() || !/\.lock$/i.test(entry.name)) continue;
    const full = path.join(lockDir, entry.name);
    const pid = readLockPid(full);
    if (pid == null || !isPidDead(pid)) continue;
    plan.files.push({ path: full, rel: relPosix(bus.resolved, full), size: fileSizeOf(full) });
    result.stale_locks_removed.push(relPosix(bus.resolved, full));
  }

  // Rotated script-log backups only (v2/script-logs/*.log.1|2). Active *.log is never planned.
  const scriptLogDir = path.join(bus.resolved, "v2", "script-logs");
  let scriptLogEntries = [];
  try {
    scriptLogEntries = fs.readdirSync(scriptLogDir, { withFileTypes: true });
  } catch {
    scriptLogEntries = [];
  }
  for (const entry of scriptLogEntries) {
    if (!entry.isFile() || entry.isSymbolicLink() || !SCRIPT_LOG_BACKUP_RE.test(entry.name)) continue;
    const full = path.join(scriptLogDir, entry.name);
    const mtime = mtimeMsOf(full);
    if (mtime == null || mtime > logCutoff) continue;
    plan.files.push({ path: full, rel: relPosix(bus.resolved, full), size: fileSizeOf(full) });
    result.script_logs_pruned.push(relPosix(bus.resolved, full));
  }

  // Hosted chat attachments (.agent-bus/attachments/paste-<16hex>.<ext>).
  // References come from stored messages and the app's `.draft-refs.json`
  // lease sidecar (protecting live & recoverable stashed drafts even past the
  // mtime window and on same-content reuse). Ordinary user files and dotfiles
  // are never planned or deleted.
  const attachmentCutoff = now - opts.attachments_min_age_hours * 3_600_000;
  const attachmentRefsRaw = readAttachmentPaths(store);
  const draftRefs = readDraftAttachmentNames(bus, now, opts.attachments_min_age_hours);
  if (attachmentRefsRaw == null) {
    result.attachments.skipped_reason = "references_unavailable";
  } else if (draftRefs == null) {
    result.attachments.skipped_reason = "draft_refs_unavailable";
  } else {
    const attachmentsDir = path.join(bus.resolved, "attachments");
    let entries = [];
    try {
      entries = fs.readdirSync(attachmentsDir, { withFileTypes: true });
    } catch {
      entries = [];
    }
    const refs = attachmentRefNames(attachmentRefsRaw);
    for (const entry of entries) {
      if (!entry.isFile() || entry.isSymbolicLink()) continue;
      if (entry.name.startsWith(".")) continue;
      if (!isManagedAttachmentName(entry.name)) continue;
      const full = path.join(attachmentsDir, entry.name);
      const rel = relPosix(bus.resolved, full);
      const stat = (() => {
        try {
          return fs.statSync(full);
        } catch {
          return null;
        }
      })();
      if (!stat) continue;
      const lower = entry.name.toLowerCase();
      if (refs.has(lower)) {
        result.attachments.kept_referenced.push(rel);
        continue;
      }
      if (draftRefs.has(lower) || stat.mtimeMs > attachmentCutoff) {
        result.attachments.kept_recent.push(rel);
        continue;
      }
      plan.attachmentFiles.push({ path: full, rel, name: entry.name, size: stat.size });
      result.attachments.removed.push(rel);
    }
  }

  // Optional archive retention.
  if (opts.prune_archive_days != null) {
    const archiveDir = path.join(bus.resolved, "v2", "archive");
    let entries = [];
    try {
      entries = fs.readdirSync(archiveDir, { withFileTypes: true });
    } catch {
      entries = [];
    }
    const archiveCutoff = now - opts.prune_archive_days * 86_400_000;
    for (const entry of entries) {
      if (!entry.isFile() || entry.isSymbolicLink() || !/\.json\.gz$/i.test(entry.name)) continue;
      const full = path.join(archiveDir, entry.name);
      const mtime = mtimeMsOf(full);
      if (mtime == null || mtime > archiveCutoff) continue;
      plan.files.push({ path: full, rel: relPosix(bus.resolved, full), size: fileSizeOf(full), allowArchive: true });
      result.archive_pruned.push(relPosix(bus.resolved, full));
    }
  }

  // Phase 2 — fail-closed verification of every planned target (no writes yet).
  for (const item of plan.files) {
    const verified = resolveDeletable(bus, item.path, { allowArchive: Boolean(item.allowArchive) });
    item.real = verified.real;
  }
  for (const item of plan.runDirs) {
    const verified = resolveDeletable(bus, item.path);
    item.realDir = verified.real;
  }
  for (const item of plan.dirs) {
    const verified = resolveDeletable(bus, item.path);
    item.real = verified.real;
  }
  for (const item of plan.attachmentFiles) {
    try {
      const verified = resolveDeletable(bus, item.path);
      item.real = verified.real;
    } catch {
      // Concurrently removed or no longer contained: never delete.
      item.skip = true;
      result.attachments.removed = result.attachments.removed.filter((rel) => rel !== item.rel);
    }
  }

  result.reclaimed_bytes = plan.files.reduce((sum, item) => sum + item.size, 0) +
    plan.dirs.reduce((sum, item) => sum + item.size, 0) +
    plan.attachmentFiles.filter((item) => !item.skip).reduce((sum, item) => sum + item.size, 0);

  // Phase 3 — execute (skipped entirely for dry-run).
  if (!dry) {
    for (const item of plan.archiveWrites) {
      const payload = buildArchive(item.run, store && typeof store.listJobs === "function" ? store.listJobs(item.run.id) : []);
      addArchiveFiles(payload, item.runDir, item.files, opts.archive_max_log_bytes);
      const outFile = writeArchiveFile(bus, item.run, payload);
      result.archived.push({
        run_id: item.run.id,
        path: relPosix(bus.resolved, outFile),
        bytes: fileSizeOf(outFile),
        files: payload.files.length,
      });
    }

    for (const item of plan.files) {
      try {
        fs.unlinkSync(item.real);
      } catch (err) {
        if (err?.code !== "ENOENT") throw err;
      }
    }

    for (const item of plan.runDirs) {
      pruneEmptyTree(item.realDir, false);
      try {
        if (fs.readdirSync(item.realDir).length === 0) fs.rmdirSync(item.realDir);
      } catch {}
    }

    for (const item of plan.dirs) {
      fs.rmSync(item.real, { recursive: true, force: true });
    }

    // Attachment deletions serialize per candidate with `chat_files_lease.rs`
    // via generation-fenced `.attachments.lock.g.<N>`: inside the lock we
    // re-enforce the managed name boundary, re-stat mtime, re-read stored
    // message references and re-read `.draft-refs.json` right before unlinking.
    for (const item of plan.attachmentFiles) {
      if (item.skip) continue;
      const keep = (list) => {
        result.attachments.removed = result.attachments.removed.filter((rel) => rel !== item.rel);
        list.push(item.rel);
        result.reclaimed_bytes = Math.max(0, result.reclaimed_bytes - item.size);
      };
      const locked = withAttachmentsLock(bus.resolved, () => {
        if (!isManagedAttachmentName(item.name) || !isManagedAttachmentName(path.basename(item.real))) {
          return "unmanaged";
        }
        const finalRefsRaw = readAttachmentPaths(store);
        const finalRefs = finalRefsRaw == null ? null : attachmentRefNames(finalRefsRaw);
        const lower = item.name.toLowerCase();
        if (!finalRefs || finalRefs.has(lower)) {
          return "referenced";
        }
        const finalDraftRefs = readDraftAttachmentNames(bus, Date.now(), opts.attachments_min_age_hours);
        if (!finalDraftRefs) {
          return "busy";
        }
        let fresh = false;
        try {
          fresh = fs.statSync(item.real).mtimeMs > attachmentCutoff;
        } catch {
          return "busy";
        }
        if (finalDraftRefs.has(lower) || fresh) {
          return "recent";
        }
        try {
          fs.unlinkSync(item.real);
          result.attachments.reclaimed_bytes += item.size;
          return "removed";
        } catch {
          return "busy";
        }
      });
      const outcome = locked.acquired ? locked.value : "busy";
      if (outcome === "unmanaged") {
        result.attachments.removed = result.attachments.removed.filter((rel) => rel !== item.rel);
        result.reclaimed_bytes = Math.max(0, result.reclaimed_bytes - item.size);
      } else if (outcome === "referenced") {
        keep(result.attachments.kept_referenced);
      } else if (outcome === "recent") {
        keep(result.attachments.kept_recent);
      } else if (outcome === "busy") {
        keep(result.attachments.skipped_busy);
      }
    }
  }

  // Database pruning (delegated to the injected store; includes WAL checkpoint).
  if (opts.prune_db && store && typeof store.pruneHistory === "function") {
    if (!dry) {
      const pruned = store.pruneHistory({}) || {};
      result.db_pruned = {
        events: Number(pruned.events) || 0,
        audit_log: Number(pruned.audit_log) || 0,
        messages: Number(pruned.messages) || 0,
        memories: Number(pruned.memories) || 0,
        wal_checkpointed: Boolean(pruned.wal_checkpointed),
      };
    }
  }

  if (!dry && opts.vacuum) {
    try {
      if (store && typeof store.vacuum === "function") store.vacuum();
      else if (store?.db && typeof store.db.exec === "function") store.db.exec("VACUUM");
    } catch {}
  }

  if (!dry && store && typeof store.recordAudit === "function") {
    try {
      store.recordAudit({
        actor: "gc",
        action: "gc_run",
        target: bus.resolved,
        decision: "allowed",
        rule: "gc",
        detail: JSON.stringify({
          pruned_runs: result.runs.pruned,
          v1_dirs: result.v1_dirs_removed,
          reclaimed_bytes: result.reclaimed_bytes,
        }),
      });
    } catch {}
  }

  result.runs.protected_active = protectedRuns.map((item) => String(item.run.id)).sort();
  result.runs.kept.sort();
  result.runs.skipped_undistilled.sort();
  result.runs.pruned.sort();
  result.runs.trimmed_logs.sort((a, b) => a.path.localeCompare(b.path));
  result.v1_dirs_removed.sort();
  result.orphan_configs_removed.sort();
  result.stale_locks_removed.sort();
  result.script_logs_pruned.sort();
  result.archive_pruned.sort();
  result.attachments.kept_referenced.sort();
  result.attachments.kept_recent.sort();
  result.attachments.removed.sort();
  result.attachments.skipped_busy.sort();
  return result;
}

// ---------------- P22: orphan worktree / branch pruning (§7.2) ----------------
// Only clean, fully-merged, unreferenced orphan slots are removed. Dirty or
// unmerged slots are reported and left untouched; v2/archive is never touched.

function runGit(cwd, args) {
  return new Promise((resolve) => {
    execFile(
      "git",
      ["-C", cwd, ...args],
      { windowsHide: true, timeout: 60_000, maxBuffer: 8 * 1024 * 1024 },
      (err, stdout, stderr) =>
        resolve({
          code: err ? (Number.isInteger(err.code) ? err.code : 1) : 0,
          stdout: stdout || "",
          stderr: stderr || "",
        }),
    );
  });
}

function safeList(fn) {
  try {
    const value = fn();
    return Array.isArray(value) ? value : [];
  } catch {
    return [];
  }
}

function readTeamPolicy(busDir) {
  try {
    const team = JSON.parse(fs.readFileSync(path.join(busDir, "team.json"), "utf8").replace(/^\uFEFF/, ""));
    return team && typeof team === "object" ? team : null;
  } catch {
    return null;
  }
}

export async function pruneOrphanWorktrees({ busDir, store = null, dryRun = true, log } = {}) {
  const dry = Boolean(dryRun);
  const result = {
    ok: true,
    dry_run: dry,
    repos: [],
    worktrees: { scanned: 0, removed: [], preserved: [], skipped: [] },
    branches_removed: [],
  };
  if (!store) return result;

  const members = safeList(() => store.listMembers());
  const jobs = safeList(() => store.listJobs());
  const merges = safeList(() => store.listMergeItems());
  const team = readTeamPolicy(path.resolve(busDir));
  const policy = team?.worktree_policy || {};

  const roots = new Set();
  for (const row of [...members, ...jobs, ...merges]) {
    if (row?.repo_root) roots.add(path.resolve(String(row.repo_root)));
  }
  for (const root of safeList(() => team?.roots)) {
    if (typeof root === "string" && root) roots.add(path.resolve(root));
  }

  const memberRef = (repoRoot, branch, wt) =>
    members.some(
      (m) =>
        (wt && m?.worktree && normForCompare(m.worktree) === normForCompare(wt)) ||
        (m?.repo_root && normForCompare(m.repo_root) === normForCompare(repoRoot) && m?.branch && m.branch === branch),
    );
  const jobRef = (branch, wt) =>
    jobs.some(
      (j) =>
        ACTIVE_JOB_STATES.has(String(j?.state || "")) &&
        ((j?.branch && j.branch === branch) || (wt && j?.worktree && normForCompare(j.worktree) === normForCompare(wt))),
    );
  const mergeRef = (branch, wt) =>
    merges.some(
      (r) =>
        ACTIVE_MERGE_STATUSES.has(String(r?.status || "")) &&
        ((r?.branch && r.branch === branch) || (wt && r?.worktree && normForCompare(r.worktree) === normForCompare(wt))),
    );

  for (const root of roots) {
    let stat;
    try {
      stat = fs.statSync(root);
    } catch {
      continue;
    }
    if (!stat.isDirectory()) continue;
    const toplevel = await runGit(root, ["rev-parse", "--show-toplevel"]);
    if (toplevel.code !== 0) continue;
    const repoRoot = path.resolve(toplevel.stdout.trim().split(/\r?\n/).filter(Boolean).pop() || root);
    const repoEntry = { repo_root: repoRoot, worktrees: { removed: [], preserved: [], skipped: [] }, branches_removed: [] };
    result.repos.push(repoEntry);

    // Real worktree inventory lets us skip `_merge` and detached slots.
    const wtOut = await runGit(repoRoot, ["worktree", "list", "--porcelain"]);
    const registered = new Map(); // worktree path -> branch (or "")
    let cur = null;
    for (const line of wtOut.stdout.split(/\r?\n/)) {
      if (!line.trim()) {
        if (cur) registered.set(cur.path, cur.branch || "");
        cur = null;
        continue;
      }
      if (line.startsWith("worktree ")) cur = { path: path.resolve(line.slice(9)), branch: "" };
      else if (cur && line.startsWith("branch ")) cur.branch = line.slice(7).replace(/^refs\/heads\//, "");
    }
    if (cur) registered.set(cur.path, cur.branch || "");

    const container = computeWorktreeLayout({ repoRoot, slotId: "_merge", policy }).container;
    let entries = [];
    try {
      entries = fs.readdirSync(container, { withFileTypes: true });
    } catch {
      entries = [];
    }
    for (const entry of entries) {
      if (!entry.isDirectory() || entry.isSymbolicLink()) continue;
      if (entry.name === "_merge" || entry.name === ".cargo") continue;
      const wt = path.join(container, entry.name);
      const branch = registered.get(path.resolve(wt)) || "";
      result.worktrees.scanned += 1;
      const reasons = [];
      if (!registered.has(path.resolve(wt))) reasons.push("not_a_worktree");
      if (!branch) reasons.push("detached");
      if (branch && memberRef(repoRoot, branch, wt)) reasons.push("active_member");
      if (branch && jobRef(branch, wt)) reasons.push("active_job");
      if (branch && mergeRef(branch, wt)) reasons.push("in_merge_queue");
      if (!reasons.length) {
        const status = await runGit(wt, ["status", "--porcelain"]);
        if (status.code !== 0 || status.stdout.trim()) reasons.push("dirty");
        const merged = await runGit(repoRoot, ["merge-base", "--is-ancestor", branch, "HEAD"]);
        if (merged.code !== 0) reasons.push("unmerged");
      }
      const record = { repo_root: repoRoot, worktree: wt, branch };
      if (reasons.length) {
        record.reasons = reasons;
        repoEntry.worktrees.skipped.push(record);
        result.worktrees.skipped.push(record);
        continue;
      }
      if (dry) {
        record.action = "would_remove";
        repoEntry.worktrees.removed.push(record);
        result.worktrees.removed.push(record);
        continue;
      }
      const res = await reclaimWorktree({
        repoRoot,
        worktreePath: wt,
        branch,
        busDir,
        mode: "safe",
        log,
      });
      if (res.removed) {
        repoEntry.worktrees.removed.push(record);
        result.worktrees.removed.push(record);
      } else {
        const keep = { ...record, reason: res.reason || "preserved", patch_backup: res.patch_backup || null };
        repoEntry.worktrees.preserved.push(keep);
        result.worktrees.preserved.push(keep);
      }
    }

    // Stale merged `pebrel/*` branches not checked out anywhere and unreferenced.
    const checkedOut = new Set(
      [...registered.values()].filter(Boolean),
    );
    const refs = await runGit(repoRoot, ["for-each-ref", "--format=%(refname:short)", "refs/heads/pebrel/"]);
    for (const branch of refs.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean)) {
      if (checkedOut.has(branch)) continue;
      if (memberRef(repoRoot, branch, "")) continue;
      if (jobRef(branch, "")) continue;
      if (mergeRef(branch, "")) continue;
      const merged = await runGit(repoRoot, ["merge-base", "--is-ancestor", branch, "HEAD"]);
      if (merged.code !== 0) continue;
      if (dry) {
        repoEntry.branches_removed.push({ repo_root: repoRoot, branch, action: "would_remove" });
        result.branches_removed.push({ repo_root: repoRoot, branch, action: "would_remove" });
        continue;
      }
      const del = await runGit(repoRoot, ["branch", "-d", branch]);
      if (del.code === 0) {
        repoEntry.branches_removed.push({ repo_root: repoRoot, branch });
        result.branches_removed.push({ repo_root: repoRoot, branch });
      }
    }
  }
  return result;
}
