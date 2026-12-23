#!/usr/bin/env node
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import { createHash, randomBytes, timingSafeEqual } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";
import { isMain } from "../scripts/is-main.mjs";
import { hostIdentity } from "./agent-runtime-host.mjs";
import {
  WSL_HOST_ENSURE_TIMEOUT_MS,
  WSL_HOST_LOCK_STALE_MS,
  WSL_HOST_LOCK_WAIT_MS,
  WSL_HOST_MAX_HOLD_MS,
  WSL_HOST_TIMINGS,
  guestLoginArgv,
} from "./wsl-env.mjs";
import { PROJECT_MOUNT_PREFIX, ProjectMounts, routeMountedProject } from "./project-mounts.mjs";

const hash = createHash("sha256").update(hostIdentity.fingerprint);
for (const file of [
  "wsl-host", "wsl-env", "project-mounts", "project-agent-sessions",
  "orch-daemon", "collaboration", "db", "headless-guard",
]) {
  hash.update(fs.readFileSync(new URL(`${file}.mjs`, import.meta.url), "utf8").replace(/\r\n/g, "\n"));
}
const identity = { version: hostIdentity.version, fingerprint: hash.digest("hex") };
const compatible = value => value.version === identity.version && value.fingerprint === identity.fingerprint;

export function launchGuestCli(argv, { cwd, stdio = "inherit" } = {}) {
  if (!Array.isArray(argv) || argv.length === 0 || argv.some((arg) => typeof arg !== "string")) {
    throw new TypeError("guest CLI requires an argv array");
  }
  const [shell, ...args] = guestLoginArgv(argv);
  return spawn(shell, args, { cwd, stdio });
}

function response(res, status, data) {
  res.writeHead(status, { "Content-Type": "application/json", "Cache-Control": "no-store" });
  res.end(JSON.stringify(data));
}

async function readBody(req) {
  let length = 0;
  const chunks = [];
  for await (const chunk of req) {
    length += chunk.length;
    if (length > 32768) throw new Error("request_too_large");
    chunks.push(chunk);
  }
  return JSON.parse(Buffer.concat(chunks));
}

function guestPath(value) {
  if (typeof value !== "string" || !path.posix.isAbsolute(value) || value.startsWith("//")) {
    throw new Error("invalid_guest_path");
  }
  const real = fs.realpathSync(value);
  const { type } = fs.statfsSync(real);
  if (type === 0x01021997 || real === "/mnt" || real.startsWith("/mnt/")) throw new Error("guest_mount_requires_linux_filesystem");
  return real;
}

export async function startWslHost({ token = randomBytes(24).toString("hex"), claimsDir, runtimeHostDir, options = {} } = {}) {
  if (process.platform !== "linux") throw new Error("wsl_host_requires_linux");
  const projects = new ProjectMounts({ claimsDir });
  const expected = Buffer.from(`Bearer ${token}`);
  let origin;
  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url, origin);
      if (url.pathname.startsWith(PROJECT_MOUNT_PREFIX)) return await routeMountedProject(req, res, url, projects);
      const actual = Buffer.from(req.headers.authorization ?? "");
      if (actual.length !== expected.length || !timingSafeEqual(actual, expected)) {
        return response(res, 401, { ok: false, error: "unauthorized" });
      }
      if (req.method === "GET" && url.pathname === "/host") {
        return response(res, 200, { ok: true, ...identity, pid: process.pid, distro: process.env.WSL_DISTRO_NAME ?? null, user: os.userInfo().username });
      }
      if (req.method === "POST" && url.pathname === "/host/mount") {
        const { id, bus, root, group } = await readBody(req);
        if (typeof id !== "string" || !id) throw new Error("invalid_project_id");
        const already_running = Boolean(projects.get(id));
        const context = await projects.mount(id, {
          bus: guestPath(bus), root: guestPath(root), origin, runtimeHostDir, options: { ...options, group },
        });
        return response(res, 200, { ok: true, ...context.meta, already_running });
      }
      if (req.method === "POST" && url.pathname === "/host/unmount") {
        const { id } = await readBody(req);
        return response(res, 200, { ok: true, stopped: await projects.unmount(id) });
      }
      return response(res, 404, { ok: false, error: "not_found" });
    } catch (error) {
      return response(res, error.status ?? 400, { ok: false, error: error.code ?? error.message });
    }
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  origin = `http://127.0.0.1:${server.address().port}`;
  return {
    meta: { url: origin, token, ...identity, pid: process.pid, user: os.userInfo().username },
    async stop() {
      await projects.stop();
      await new Promise((resolve) => server.close(resolve));
    },
  };
}

export {
  WSL_HOST_ENSURE_TIMEOUT_MS,
  WSL_HOST_LOCK_STALE_MS,
  WSL_HOST_LOCK_WAIT_MS,
  WSL_HOST_MAX_HOLD_MS,
  WSL_HOST_TIMINGS,
};

const CLOCK_SKEW_MS = 1000;

function escapeRegex(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function defaultIsPidAlive(pid) {
  if (!Number.isSafeInteger(pid) || pid <= 1) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return error?.code === "EPERM";
  }
}

function parseLockMetadata(raw, now) {
  try {
    const data = JSON.parse(raw);
    if (!data || typeof data !== "object" || Array.isArray(data)) return { valid: false };
    const pid = Number.isSafeInteger(data.pid) && data.pid > 1 ? data.pid : null;
    const startedAt =
      Number.isFinite(data.started_at) && data.started_at > 0 && data.started_at <= now + CLOCK_SKEW_MS
        ? data.started_at
        : null;
    const token = typeof data.token === "string" && data.token ? data.token : null;
    return { valid: true, pid, startedAt, token };
  } catch {
    return { valid: false };
  }
}

function inspectRawEntry(entryPath, now) {
  let stat;
  try {
    stat = fs.lstatSync(entryPath, { bigint: true });
  } catch (error) {
    if (error?.code === "ENOENT") return null;
    throw error;
  }
  const isDir = stat.isDirectory();
  const isSymlink = stat.isSymbolicLink();
  const base = {
    dev: stat.dev,
    ino: stat.ino,
    isDir,
    isSymlink,
    mtimeMs: Number(stat.mtimeMs),
    pid: null,
    startedAt: null,
    token: null,
    valid: false,
  };
  if (isSymlink) return base;
  const metaPath = isDir ? path.join(entryPath, "owner.json") : entryPath;
  try {
    if (isDir) {
      const metaStat = fs.lstatSync(metaPath);
      if (!metaStat.isFile() || metaStat.isSymbolicLink()) return base;
    }
    return { ...base, ...parseLockMetadata(fs.readFileSync(metaPath, "utf8"), now) };
  } catch {
    return base;
  }
}

function listLockGenerations(lockPath) {
  const dir = path.dirname(lockPath);
  const base = escapeRegex(path.basename(lockPath));
  const genRe = new RegExp(`^${base}\\.g\\.([1-9]\\d*)(\\.rel)?$`);
  const entries = new Map();
  const released = new Set();
  let maxGen = 0n;
  let maxSeen = 0n;
  let names;
  try {
    names = fs.readdirSync(dir);
  } catch (error) {
    if (error?.code === "ENOENT") return { entries, released, maxGen, maxSeen };
    throw error;
  }
  for (const name of names) {
    const match = genRe.exec(name);
    if (!match) continue;
    const gen = BigInt(match[1]);
    if (gen > maxSeen) maxSeen = gen;
    if (match[2]) {
      released.add(gen);
    } else {
      entries.set(gen, path.join(dir, name));
      if (gen > maxGen) maxGen = gen;
    }
  }
  return { entries, released, maxGen, maxSeen };
}

function generationPaths(lockPath, gen) {
  return {
    genPath: `${lockPath}.g.${gen}`,
    relPath: `${lockPath}.g.${gen}.rel`,
  };
}

function inspectLockState(lockPath, now) {
  const state = listLockGenerations(lockPath);
  if (state.maxGen > 0n && !state.released.has(state.maxGen)) {
    const genPath = state.entries.get(state.maxGen);
    const snapshot = inspectRawEntry(genPath, now);
    if (!snapshot) return { source: "race", gen: state.maxGen, state, snapshot: null };
    return {
      source: "gen",
      gen: state.maxGen,
      state,
      snapshot: { ...snapshot, gen: String(state.maxGen) },
    };
  }
  const legacy = inspectRawEntry(lockPath, now);
  if (legacy) {
    return { source: "legacy", gen: 0n, state, snapshot: { ...legacy, gen: null } };
  }
  return { source: "none", gen: 0n, state, snapshot: null };
}

export function inspectLock(lockPath, now = Date.now()) {
  for (let i = 0; i < 3; i++) {
    const info = inspectLockState(lockPath, now);
    if (info.source !== "race") return info.snapshot;
  }
  return null;
}

export function lockReclaimReason(snapshot, now, staleMs = WSL_HOST_LOCK_STALE_MS, isPidAlive = defaultIsPidAlive) {
  if (!snapshot) return null;
  if (snapshot.pid !== null && !isPidAlive(snapshot.pid)) return "owner_dead";
  const createdAt = snapshot.startedAt ?? snapshot.mtimeMs;
  if (now - createdAt >= staleMs) return "expired";
  return null;
}

function sameLock(a, b) {
  return Boolean(
    a && b &&
    a.dev === b.dev &&
    a.ino === b.ino &&
    a.isDir === b.isDir &&
    a.isSymlink === b.isSymlink &&
    a.pid === b.pid &&
    a.startedAt === b.startedAt &&
    a.token === b.token &&
    a.mtimeMs === b.mtimeMs &&
    (a.gen ?? null) === (b.gen ?? null),
  );
}

function removeLockEntry(lockPath, snapshot) {
  try {
    if (snapshot.isDir) fs.rmSync(lockPath, { recursive: true, force: true });
    else fs.unlinkSync(lockPath);
  } catch (error) {
    if (error?.code !== "ENOENT") throw error;
  }
}

function gcOldGenerations(lockPath, state, keepGen) {
  const dir = path.dirname(lockPath);
  const base = path.basename(lockPath);
  for (const [gen, filePath] of state.entries) {
    if (gen >= keepGen) continue;
    try { fs.unlinkSync(filePath); } catch {}
  }
  for (const gen of state.released) {
    if (gen >= keepGen) continue;
    try { fs.unlinkSync(path.join(dir, `${base}.g.${gen}.rel`)); } catch {}
  }
}

function writeStageFile(lockPath, payload) {
  const stagePath = `${lockPath}.${process.pid}.${payload.token}.tmp`;
  const fd = fs.openSync(stagePath, "wx", 0o600);
  let stat;
  try {
    fs.writeFileSync(fd, JSON.stringify(payload), "utf8");
    stat = fs.fstatSync(fd, { bigint: true });
  } catch (error) {
    try { fs.closeSync(fd); } catch {}
    try { fs.unlinkSync(stagePath); } catch {}
    throw error;
  }
  fs.closeSync(fd);
  return { stagePath, dev: stat.dev, ino: stat.ino };
}

// Acquire via immutable monotonically numbered generation files (<lock>.g.<N>) published with
// atomic hardlink (EEXIST) and released via per-generation markers (<lock>.g.<N>.rel).
// No guard lock and no check-then-unlink on any active lock path.
export function tryAcquireStartLock(lockPath, options = {}) {
  const now = options.now ?? (() => Date.now());
  const staleMs = options.staleMs ?? WSL_HOST_LOCK_STALE_MS;
  const isPidAlive = options.isPidAlive ?? defaultIsPidAlive;
  const hasExpected = options.expectedSnapshot !== undefined;
  const expectedSnapshot = options.expectedSnapshot;
  const currentNow = now();
  const info = inspectLockState(lockPath, currentNow);
  if (info.source === "race") return null;

  let reclaimReason = null;
  if (info.snapshot) {
    if (hasExpected && !sameLock(info.snapshot, expectedSnapshot)) return null;
    reclaimReason = lockReclaimReason(info.snapshot, currentNow, staleMs, isPidAlive);
    if (!reclaimReason) return null;
  } else if (hasExpected && expectedSnapshot !== null) {
    return null;
  }

  const nextGen = info.state.maxSeen + 1n;
  const { genPath, relPath } = generationPaths(lockPath, nextGen);
  const payload = { pid: process.pid, started_at: currentNow, token: randomBytes(12).toString("hex"), gen: String(nextGen) };
  const stage = writeStageFile(lockPath, payload);
  try {
    try {
      fs.linkSync(stage.stagePath, genPath);
    } catch (error) {
      if (error?.code === "EEXIST" || error?.code === "EISDIR") return null;
      throw error;
    }
  } finally {
    try { fs.unlinkSync(stage.stagePath); } catch {}
  }

  // If a newer generation was published (and possibly GC'd our predecessor) while we stalled
  // before linkSync, yield without touching disk or running GC.
  const after = listLockGenerations(lockPath);
  if (after.maxGen > nextGen || after.maxSeen > nextGen) return null;

  gcOldGenerations(lockPath, after, nextGen);
  if (info.source === "legacy") {
    const stillActive = listLockGenerations(lockPath);
    if (stillActive.maxGen === nextGen && stillActive.maxSeen === nextGen && !stillActive.released.has(nextGen)) {
      const currentLegacy = inspectRawEntry(lockPath, now());
      if (currentLegacy && sameLock({ ...currentLegacy, gen: null }, info.snapshot)) {
        removeLockEntry(lockPath, currentLegacy);
      }
    }
  }

  let released = false;
  return {
    lockPath,
    gen: String(nextGen),
    pid: payload.pid,
    startedAt: payload.started_at,
    token: payload.token,
    dev: stage.dev,
    ino: stage.ino,
    reclaimed: Boolean(info.snapshot),
    reclaimReason,
    release() {
      if (released) return false;
      const before = listLockGenerations(lockPath);
      if (before.maxGen > nextGen || before.maxSeen > nextGen) {
        released = true;
        return false;
      }
      try {
        const fd = fs.openSync(relPath, "wx", 0o600);
        fs.closeSync(fd);
      } catch (error) {
        if (error?.code === "EEXIST") {
          released = true;
          return false;
        }
        throw error;
      }
      released = true;
      const afterRelease = listLockGenerations(lockPath);
      return afterRelease.maxGen === nextGen && afterRelease.maxSeen === nextGen;
    },
  };
}

export async function acquireStartLock(lockPath, options = {}) {
  const pollMs = options.pollMs ?? WSL_HOST_TIMINGS.pollMs;
  const staleMs = options.staleMs ?? WSL_HOST_LOCK_STALE_MS;
  const waitTimeoutMs = options.waitTimeoutMs ?? (staleMs + pollMs * 2);
  const deadline = Date.now() + waitTimeoutMs;
  while (true) {
    const handle = tryAcquireStartLock(lockPath, options);
    if (handle) return handle;
    const remaining = deadline - Date.now();
    if (remaining <= 0) throw new Error("wsl_host_start_timeout");
    await delay(Math.min(pollMs, remaining));
  }
}

function parseBigIntGen(value) {
  if (typeof value === "bigint") return value > 0n ? value : null;
  if (typeof value === "number") return Number.isSafeInteger(value) && value > 0 ? BigInt(value) : null;
  if (typeof value === "string" && /^[1-9]\d*$/.test(value)) return BigInt(value);
  return null;
}

function hostStem(metadata) {
  const base = path.basename(metadata);
  return base.endsWith(".json") ? base.slice(0, -5) : base;
}

function hostGenerationPath(metadata, gen) {
  return path.join(path.dirname(metadata), `${hostStem(metadata)}.g.${gen}.json`);
}

function listHostGenerations(metadata) {
  const dir = path.dirname(metadata);
  const re = new RegExp(`^${escapeRegex(hostStem(metadata))}\\.g\\.([1-9]\\d*)\\.json$`);
  const entries = new Map();
  let maxGen = 0n;
  let names;
  try {
    names = fs.readdirSync(dir);
  } catch (error) {
    if (error?.code === "ENOENT") return { entries, maxGen };
    throw error;
  }
  for (const name of names) {
    const match = re.exec(name);
    if (!match) continue;
    const gen = BigInt(match[1]);
    entries.set(gen, path.join(dir, name));
    if (gen > maxGen) maxGen = gen;
  }
  return { entries, maxGen };
}

function readJsonRecord(filePath) {
  try {
    const data = JSON.parse(fs.readFileSync(filePath, "utf8"));
    return data && typeof data === "object" && !Array.isArray(data) ? data : null;
  } catch {
    return null;
  }
}

function stripHostFence(data) {
  if (!data) return null;
  const { lock_gen, lock_token, ...record } = data;
  return {
    record,
    gen: parseBigIntGen(lock_gen)?.toString() ?? null,
    token: typeof lock_token === "string" && lock_token ? lock_token : null,
  };
}

// Resolve the authoritative host metadata without allowing a lower-generation host.json view to shadow a newer host.g.<N>.json.
export function readHostMetadata(metadata) {
  const gens = listHostGenerations(metadata);
  let top = null;
  const ordered = [...gens.entries.keys()].sort((a, b) => (a > b ? -1 : a < b ? 1 : 0));
  for (const gen of ordered) {
    const raw = readJsonRecord(gens.entries.get(gen));
    if (!raw) continue;
    const parsed = stripHostFence(raw);
    top = {
      ...parsed,
      gen: parsed.gen ?? gen.toString(),
      genBig: parseBigIntGen(parsed.gen) ?? gen,
    };
    break;
  }
  const rawView = readJsonRecord(metadata);
  const view = rawView ? stripHostFence(rawView) : null;
  const viewGen = view ? parseBigIntGen(view.gen) : null;
  if (top) {
    // Reject any host.json view stamped with a strictly older generation (e.g. preempted renameSync).
    if (view && viewGen !== null && viewGen < top.genBig) return top;
    // Honor an unfenced external override (e.g. version/fingerprint edits or legacy writes) or equal/newer view.
    if (view && (viewGen === null || viewGen >= top.genBig)) return view;
    return top;
  }
  return view;
}

function gcOldHostGenerations(metadata, keepGen) {
  const keep = parseBigIntGen(keepGen);
  if (keep === null) return;
  const gens = listHostGenerations(metadata);
  for (const [gen, filePath] of gens.entries) {
    if (gen >= keep) continue;
    try { fs.rmSync(filePath, { force: true }); } catch {}
  }
}

function fileMatchesOwner(filePath, { gen = null, token = null, pid = null } = {}) {
  const data = readJsonRecord(filePath);
  if (!data) return false;
  const fileGen = parseBigIntGen(data.lock_gen);
  const fileToken = typeof data.lock_token === "string" && data.lock_token ? data.lock_token : null;
  if (gen !== null || token !== null) {
    return (
      fileGen !== null &&
      fileGen === parseBigIntGen(gen) &&
      fileToken !== null &&
      fileToken === token &&
      (pid === null || data.pid === pid)
    );
  }
  return fileGen === null && fileToken === null && Number.isSafeInteger(pid) && pid > 1 && data.pid === pid;
}

export function removeMetadataIfOwned(metadata, { gen = null, token = null, pid = null } = {}) {
  if (Number.isSafeInteger(pid) && pid > 1) {
    if (token) {
      try { fs.rmSync(`${metadata}.${pid}.${token}.tmp`, { force: true }); } catch {}
      try { fs.rmSync(`${metadata}.${pid}.${token}.view.tmp`, { force: true }); } catch {}
    } else {
      try { fs.rmSync(`${metadata}.${pid}`, { force: true }); } catch {}
    }
  }
  const hasFence = gen !== null && token !== null;
  if (hasFence) {
    const genPath = hostGenerationPath(metadata, gen);
    if (fileMatchesOwner(genPath, { gen, token, pid })) {
      try { fs.rmSync(genPath, { force: true }); } catch {}
    }
  }
  if (fileMatchesOwner(metadata, { gen: hasFence ? gen : null, token: hasFence ? token : null, pid })) {
    try { fs.rmSync(metadata, { force: true }); } catch {}
  }
}

function writeUniqueTemp(filePath, content) {
  const fd = fs.openSync(filePath, "wx", 0o600);
  try {
    fs.writeFileSync(fd, content, "utf8");
  } finally {
    fs.closeSync(fd);
  }
}

// Publish host metadata into an immutable generation file (host.g.<N>.json) via atomic linkSync
// before updating the host.json compatibility view. Superseded attempts never replace newer records.
export async function publishHostMetadata(
  metadata,
  hostMeta,
  {
    lockPath = null,
    gen = null,
    token = null,
    isStopping = () => false,
    onAfterCanPublish = null,
    onBeforeViewRename = null,
    activeTemps = null,
  } = {},
) {
  const fenced = Boolean(lockPath && gen && token);
  const expectedGenBig = fenced ? parseBigIntGen(gen) : null;
  if (fenced && expectedGenBig === null) {
    return { published: false, reason: "invalid_gen" };
  }
  const canPublish = () => {
    if (isStopping()) return false;
    if (!fenced) return true;
    const current = inspectLock(lockPath);
    return Boolean(current && current.gen === String(expectedGenBig) && current.token === token);
  };
  if (!canPublish()) return { published: false, reason: "superseded" };
  if (onAfterCanPublish) await onAfterCanPublish();

  const track = (filePath) => {
    activeTemps?.add(filePath);
    return filePath;
  };
  const untrackAndRemove = (filePath) => {
    activeTemps?.delete(filePath);
    try { fs.rmSync(filePath, { force: true }); } catch {}
  };

  if (!fenced) {
    const tempPath = track(`${metadata}.${process.pid}`);
    let renamed = false;
    try {
      fs.writeFileSync(tempPath, JSON.stringify(hostMeta), { mode: 0o600 });
      if (isStopping()) return { published: false, reason: "stopping" };
      fs.renameSync(tempPath, metadata);
      renamed = true;
      activeTemps?.delete(tempPath);
      return { published: true, gen: null, token: null };
    } finally {
      if (!renamed) untrackAndRemove(tempPath);
    }
  }

  const genStr = String(expectedGenBig);
  const payload = JSON.stringify({ ...hostMeta, lock_gen: genStr, lock_token: token });
  const genPath = hostGenerationPath(metadata, genStr);
  const stagePath = track(`${metadata}.${process.pid}.${token}.tmp`);
  let genLinked = false;
  try {
    writeUniqueTemp(stagePath, payload);
    try {
      fs.linkSync(stagePath, genPath);
      genLinked = true;
    } catch (error) {
      if (error?.code === "EEXIST" || error?.code === "EISDIR") {
        return { published: false, reason: "gen_exists" };
      }
      throw error;
    }
  } finally {
    untrackAndRemove(stagePath);
  }

  const isAuthoritative = () => canPublish() && listHostGenerations(metadata).maxGen === expectedGenBig;
  if (!isAuthoritative()) {
    if (genLinked && fileMatchesOwner(genPath, { gen: genStr, token, pid: hostMeta.pid })) {
      try { fs.rmSync(genPath, { force: true }); } catch {}
    }
    return { published: false, reason: "superseded_after_gen" };
  }

  const viewTemp = track(`${metadata}.${process.pid}.${token}.view.tmp`);
  let viewRenamed = false;
  try {
    writeUniqueTemp(viewTemp, payload);
    if (onBeforeViewRename) await onBeforeViewRename();
    if (!isAuthoritative()) {
      if (fileMatchesOwner(genPath, { gen: genStr, token, pid: hostMeta.pid })) {
        try { fs.rmSync(genPath, { force: true }); } catch {}
      }
      return { published: false, reason: "superseded_before_view" };
    }
    fs.renameSync(viewTemp, metadata);
    viewRenamed = true;
    activeTemps?.delete(viewTemp);
  } finally {
    if (!viewRenamed) untrackAndRemove(viewTemp);
  }

  // Even if preempted between the final check and renameSync, never unlink host.json here;
  // readHostMetadata ignores lower-gen host.json views and we only remove our own gen file.
  if (!isAuthoritative()) {
    if (fileMatchesOwner(genPath, { gen: genStr, token, pid: hostMeta.pid })) {
      try { fs.rmSync(genPath, { force: true }); } catch {}
    }
    return { published: false, reason: "superseded_after_view" };
  }
  gcOldHostGenerations(metadata, expectedGenBig);
  return { published: true, gen: genStr, token };
}

async function readHost(metadata, { timeoutMs = WSL_HOST_TIMINGS.healthTimeoutMs } = {}) {
  try {
    const entry = readHostMetadata(metadata);
    const record = entry?.record;
    if (!record || !/^http:\/\/127\.0\.0\.1:\d+$/.test(record.url)) return null;
    const health = await fetch(`${record.url}/host`, {
      headers: { Authorization: `Bearer ${record.token}` }, signal: AbortSignal.timeout(Math.max(1, timeoutMs)),
    });
    if (!health.ok) return null;
    const live = await health.json();
    if (!live.ok || !Number.isSafeInteger(live.pid) || live.pid <= 1 || live.pid !== record.pid) return null;
    return {
      record,
      current: compatible(record) && compatible(live),
      owner: { gen: entry.gen, token: entry.token, pid: record.pid },
    };
  } catch { return null; }
}

// Legacy hosts already drain mounted projects on SIGTERM. Bind the PID to this exact host slot.
async function retireHost(pid, metadata, { timeoutMs = WSL_HOST_TIMINGS.retireTimeoutMs, pollMs = WSL_HOST_TIMINGS.pollMs } = {}) {
  const command = `/proc/${pid}/cmdline`;
  const args = fs.readFileSync(command, "utf8").split("\0");
  if (path.basename(args[1] ?? "") !== "wsl-host.mjs" || args[2] !== "serve" || args[3] !== metadata) {
    throw new Error("wsl_host_identity_mismatch");
  }
  process.kill(pid, "SIGTERM");
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const pause = Math.min(pollMs, Math.max(1, deadline - Date.now()));
    await delay(pause);
    try {
      if (!fs.readFileSync(command).length) return;
    } catch (error) {
      if (error.code === "ENOENT" || error.code === "ESRCH") return;
      throw error;
    }
  }
  throw new Error("wsl_host_stop_timeout");
}

async function stopUnreadyChild(
  child,
  {
    hasExited = () => false,
    timeoutMs = WSL_HOST_TIMINGS.cleanupTimeoutMs,
    isPidAlive = defaultIsPidAlive,
  } = {},
) {
  const isChildGone = () => hasExited() || child.exitCode != null || child.signalCode != null;
  if (!child || !child.pid || isChildGone()) return true;
  const waitForExit = async (ms) => {
    if (isChildGone()) return true;
    if (ms <= 0) return isChildGone();
    return await new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer);
        child.off?.("exit", done);
        child.off?.("close", done);
        resolve(true);
      };
      const timer = setTimeout(() => {
        child.off?.("exit", done);
        child.off?.("close", done);
        resolve(isChildGone());
      }, ms);
      child.once?.("exit", done);
      child.once?.("close", done);
      if (isChildGone()) done();
    });
  };
  const sendSignal = (signal) => {
    try {
      if (typeof child.kill === "function") {
        child.kill(signal);
        return "sent";
      }
      if (!isPidAlive(child.pid)) return "gone";
      process.kill(child.pid, signal);
      return "sent";
    } catch (error) {
      return error?.code === "ESRCH" ? "gone" : "failed";
    }
  };
  const budget = Math.max(0, timeoutMs);
  const deadline = Date.now() + budget;
  const sigtermMs = Math.floor(budget / 2);
  if (sendSignal("SIGTERM") === "gone") return true;
  if (await waitForExit(sigtermMs)) return true;
  if (sendSignal("SIGKILL") === "gone") return true;
  return await waitForExit(Math.max(0, deadline - Date.now()));
}

export async function ensureHost(key, claimsDir, options = {}) {
  if (!/^[a-f0-9]{16}$/.test(key)) throw new Error("invalid_wsl_host_key");
  const dir = options.dir ?? path.join(os.homedir(), ".cache", "pebrel-orch", "hosts", key);
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const metadata = path.join(dir, "host.json");
  const lockPath = path.join(dir, "start.lock");
  const healthTimeoutMs = options.healthTimeoutMs ?? WSL_HOST_TIMINGS.healthTimeoutMs;
  const retireTimeoutMs = options.retireTimeoutMs ?? WSL_HOST_TIMINGS.retireTimeoutMs;
  const startTimeoutMs = options.startTimeoutMs ?? WSL_HOST_TIMINGS.startTimeoutMs;
  const cleanupTimeoutMs = options.cleanupTimeoutMs ?? WSL_HOST_TIMINGS.cleanupTimeoutMs;
  const pollMs = options.pollMs ?? WSL_HOST_TIMINGS.pollMs;
  const read = options.readHost ?? ((timeoutMs) => readHost(metadata, { timeoutMs }));
  const retire = options.retireHost ?? ((pid) => retireHost(pid, metadata, { timeoutMs: retireTimeoutMs, pollMs }));
  const spawnHost = options.spawnHost ?? (({ gen, token }) => spawn(
    process.execPath,
    [fileURLToPath(import.meta.url), "serve", metadata, claimsDir, lockPath, gen, token],
    { detached: true, stdio: "ignore" },
  ));
  const maxHoldMs = healthTimeoutMs + retireTimeoutMs + startTimeoutMs + cleanupTimeoutMs;
  const staleMs = options.staleMs ?? (maxHoldMs + WSL_HOST_TIMINGS.staleGraceMs);
  const waitTimeoutMs = options.waitTimeoutMs ?? (staleMs + pollMs * 2);

  // Lock-free fast path: reuse a healthy, fingerprint-compatible host without contending on start.lock.
  const ready = await read(healthTimeoutMs);
  if (ready?.current) return ready.record;

  const lock = await acquireStartLock(lockPath, {
    staleMs,
    pollMs,
    waitTimeoutMs,
    now: options.now,
    isPidAlive: options.isPidAlive,
  });
  let keepLockHeld = false;
  try {
    // Re-check under the lock so concurrent callers never spawn duplicate hosts.
    const existing = await read(healthTimeoutMs);
    if (existing?.current) return existing.record;
    if (existing) {
      await retire(existing.record.pid);
      removeMetadataIfOwned(metadata, existing.owner ?? { pid: existing.record.pid });
    }
    const child = spawnHost({ metadata, claimsDir, lockPath, gen: lock.gen, token: lock.token });
    let spawnError = null;
    let childExited = false;
    let accepted = false;
    child.on("error", (error) => { spawnError = error; });
    child.on("exit", () => { childExited = true; });
    child.unref?.();
    try {
      if (!child.pid && spawnError) throw new Error("wsl_host_start_failed", { cause: spawnError });
      const deadline = Date.now() + startTimeoutMs;
      while (Date.now() < deadline) {
        if (spawnError) throw new Error("wsl_host_start_failed", { cause: spawnError });
        const remaining = Math.max(1, deadline - Date.now());
        const started = await read(Math.min(healthTimeoutMs, remaining));
        if (started?.current && started.record.pid === child.pid) {
          accepted = true;
          return started.record;
        }
        if (childExited) throw new Error("wsl_host_start_failed");
        const pause = Math.min(pollMs, Math.max(0, deadline - Date.now()));
        if (pause > 0) await delay(pause);
      }
      throw new Error("wsl_host_start_failed");
    } finally {
      if (!accepted) {
        // Reap unready child under the lock so it cannot publish host metadata after a retry starts.
        const stopped = await stopUnreadyChild(child, {
          hasExited: () => childExited,
          timeoutMs: cleanupTimeoutMs,
          isPidAlive: options.isPidAlive,
        });
        if (stopped) {
          removeMetadataIfOwned(metadata, { gen: lock.gen, token: lock.token, pid: child.pid });
        } else {
          keepLockHeld = true;
        }
      }
    }
  } finally {
    if (!keepLockHeld) lock.release();
  }
}

if (isMain(import.meta.url)) {
  const [command, arg, ...args] = process.argv.slice(2);
  try {
    if (command === "ensure") {
      console.log(`ORCH_WSL_HOST=${JSON.stringify(await ensureHost(arg, args[0]))}`);
    } else if (command === "serve") {
      const [claimsDir, lockPath, expectedGen, expectedToken] = args;
      let stopping = false;
      const activeTemps = new Set();
      let host = null;
      const stopAndExit = async () => {
        if (stopping) return;
        stopping = true;
        for (const tempFile of activeTemps) {
          try { fs.rmSync(tempFile, { force: true }); } catch {}
        }
        activeTemps.clear();
        if (host) {
          try { await host.stop(); } catch {}
        }
        process.exit(0);
      };
      for (const signal of ["SIGINT", "SIGTERM"]) process.once(signal, stopAndExit);
      const isActiveAttempt = () => {
        if (stopping) return false;
        if (!lockPath || !expectedGen || !expectedToken) return true;
        const current = inspectLock(lockPath);
        return Boolean(current && current.gen === expectedGen && current.token === expectedToken);
      };
      if (!isActiveAttempt()) {
        process.exitCode = 1;
      } else {
        host = await startWslHost({ claimsDir, runtimeHostDir: path.join(path.dirname(arg), "pi-runtime") });
        const result = await publishHostMetadata(arg, host.meta, {
          lockPath,
          gen: expectedGen,
          token: expectedToken,
          isStopping: () => stopping,
          activeTemps,
        });
        if (!result.published) {
          await host.stop();
          process.exitCode = 1;
        }
      }
    } else if (command === "launch") {
      const child = launchGuestCli([arg, ...args]);
      child.on("error", (error) => { console.error(error.message); process.exitCode = 1; });
      child.on("exit", (code) => { process.exitCode = code ?? 1; });
    } else throw new Error("expected ensure, serve, or launch");
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
