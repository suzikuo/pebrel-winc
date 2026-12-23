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
import { guestLoginArgv } from "./wsl-env.mjs";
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

export const WSL_HOST_TIMINGS = Object.freeze({
  healthTimeoutMs: 500,
  retireTimeoutMs: 3000,
  startTimeoutMs: 3000,
  pollMs: 50,
  staleGraceMs: 1000,
});
export const WSL_HOST_MAX_HOLD_MS =
  WSL_HOST_TIMINGS.healthTimeoutMs +
  WSL_HOST_TIMINGS.retireTimeoutMs +
  WSL_HOST_TIMINGS.startTimeoutMs;
export const WSL_HOST_LOCK_STALE_MS =
  WSL_HOST_MAX_HOLD_MS + WSL_HOST_TIMINGS.staleGraceMs;

const CLOCK_SKEW_MS = 1000;
const SLEEP_BUFFER = new Int32Array(new SharedArrayBuffer(4));

function sleepSync(ms) {
  Atomics.wait(SLEEP_BUFFER, 0, 0, Math.max(1, ms));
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

export function inspectLock(lockPath, now = Date.now()) {
  let stat;
  try {
    stat = fs.lstatSync(lockPath, { bigint: true });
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
  const metaPath = isDir ? path.join(lockPath, "owner.json") : lockPath;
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
    a.mtimeMs === b.mtimeMs,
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

function withLockGuard(lockPath, options, fn) {
  const now = options.now ?? (() => Date.now());
  const isPidAlive = options.isPidAlive ?? defaultIsPidAlive;
  const guardStaleMs = options.guardStaleMs ?? WSL_HOST_TIMINGS.staleGraceMs;
  const guardWaitMs = options.guardWaitMs ?? Math.max(1000, guardStaleMs);
  const guardPath = `${lockPath}.guard`;
  const deadline = Date.now() + guardWaitMs;
  while (true) {
    const payload = { pid: process.pid, started_at: now(), token: randomBytes(8).toString("hex") };
    const stage = writeStageFile(guardPath, payload);
    let acquired = false;
    try {
      try {
        fs.linkSync(stage.stagePath, guardPath);
        acquired = true;
      } catch (error) {
        if (error?.code !== "EEXIST" && error?.code !== "EISDIR") throw error;
      }
    } finally {
      try { fs.unlinkSync(stage.stagePath); } catch {}
    }
    if (acquired) {
      try {
        return { ok: true, value: fn() };
      } finally {
        const current = inspectLock(guardPath, now());
        if (current && current.dev === stage.dev && current.ino === stage.ino && current.token === payload.token) {
          removeLockEntry(guardPath, current);
        }
      }
    }
    const currentNow = now();
    const current = inspectLock(guardPath, currentNow);
    if (current && lockReclaimReason(current, currentNow, guardStaleMs, isPidAlive)) {
      removeLockEntry(guardPath, current);
      continue;
    }
    if (Date.now() >= deadline) return { ok: false };
    sleepSync(2);
  }
}

export function tryAcquireStartLock(lockPath, options = {}) {
  const now = options.now ?? (() => Date.now());
  const staleMs = options.staleMs ?? WSL_HOST_LOCK_STALE_MS;
  const isPidAlive = options.isPidAlive ?? defaultIsPidAlive;
  const hasExpected = options.expectedSnapshot !== undefined;
  const expectedSnapshot = options.expectedSnapshot;
  const payload = { pid: process.pid, started_at: now(), token: randomBytes(12).toString("hex") };
  const stage = writeStageFile(lockPath, payload);
  let outcome;
  try {
    outcome = withLockGuard(lockPath, options, () => {
      const currentNow = now();
      const current = inspectLock(lockPath, currentNow);
      let reclaimReason = null;
      if (current) {
        if (hasExpected && !sameLock(current, expectedSnapshot)) return null;
        reclaimReason = lockReclaimReason(current, currentNow, staleMs, isPidAlive);
        if (!reclaimReason) return null;
        removeLockEntry(lockPath, current);
      }
      try {
        fs.linkSync(stage.stagePath, lockPath);
      } catch (error) {
        if (error?.code === "EEXIST" || error?.code === "EISDIR") return null;
        throw error;
      }
      return {
        lockPath,
        pid: payload.pid,
        startedAt: payload.started_at,
        token: payload.token,
        dev: stage.dev,
        ino: stage.ino,
        reclaimed: Boolean(current),
        reclaimReason,
      };
    });
  } finally {
    try { fs.unlinkSync(stage.stagePath); } catch {}
  }
  if (!outcome.ok || !outcome.value) return null;
  const acquired = outcome.value;
  let released = false;
  return {
    ...acquired,
    release() {
      if (released) return false;
      const result = withLockGuard(lockPath, options, () => {
        const current = inspectLock(lockPath, now());
        if (!current || current.dev !== acquired.dev || current.ino !== acquired.ino || current.token !== acquired.token) {
          return false;
        }
        removeLockEntry(lockPath, current);
        return true;
      });
      if (!result.ok) throw new Error("wsl_host_lock_release_timeout");
      released = true;
      return result.value;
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

async function readHost(metadata, { timeoutMs = WSL_HOST_TIMINGS.healthTimeoutMs } = {}) {
  try {
    const record = JSON.parse(fs.readFileSync(metadata, "utf8"));
    if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(record.url)) return null;
    const health = await fetch(`${record.url}/host`, {
      headers: { Authorization: `Bearer ${record.token}` }, signal: AbortSignal.timeout(Math.max(1, timeoutMs)),
    });
    if (!health.ok) return null;
    const live = await health.json();
    if (!live.ok || !Number.isSafeInteger(live.pid) || live.pid <= 1 || live.pid !== record.pid) return null;
    return { record, current: compatible(record) && compatible(live) };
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

export async function ensureHost(key, claimsDir, options = {}) {
  if (!/^[a-f0-9]{16}$/.test(key)) throw new Error("invalid_wsl_host_key");
  const dir = options.dir ?? path.join(os.homedir(), ".cache", "pebrel-orch", "hosts", key);
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const metadata = path.join(dir, "host.json");
  const lockPath = path.join(dir, "start.lock");
  const healthTimeoutMs = options.healthTimeoutMs ?? WSL_HOST_TIMINGS.healthTimeoutMs;
  const retireTimeoutMs = options.retireTimeoutMs ?? WSL_HOST_TIMINGS.retireTimeoutMs;
  const startTimeoutMs = options.startTimeoutMs ?? WSL_HOST_TIMINGS.startTimeoutMs;
  const pollMs = options.pollMs ?? WSL_HOST_TIMINGS.pollMs;
  const read = options.readHost ?? ((timeoutMs) => readHost(metadata, { timeoutMs }));
  const retire = options.retireHost ?? ((pid) => retireHost(pid, metadata, { timeoutMs: retireTimeoutMs, pollMs }));
  const spawnHost = options.spawnHost ?? (() => spawn(
    process.execPath,
    [fileURLToPath(import.meta.url), "serve", metadata, claimsDir],
    { detached: true, stdio: "ignore" },
  ));
  const maxHoldMs = healthTimeoutMs + retireTimeoutMs + startTimeoutMs;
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
    guardStaleMs: options.guardStaleMs,
    guardWaitMs: options.guardWaitMs,
  });
  try {
    // Re-check under the lock so concurrent callers never spawn duplicate hosts.
    const existing = await read(healthTimeoutMs);
    if (existing?.current) return existing.record;
    if (existing) {
      await retire(existing.record.pid);
      fs.rmSync(metadata, { force: true });
    }
    const child = spawnHost();
    let spawnError = null;
    let childExited = false;
    child.on("error", (error) => { spawnError = error; });
    child.on("exit", () => { childExited = true; });
    child.unref?.();
    if (!child.pid && spawnError) throw new Error("wsl_host_start_failed", { cause: spawnError });
    const deadline = Date.now() + startTimeoutMs;
    while (Date.now() < deadline) {
      if (spawnError) throw new Error("wsl_host_start_failed", { cause: spawnError });
      const remaining = Math.max(1, deadline - Date.now());
      const started = await read(Math.min(healthTimeoutMs, remaining));
      if (started?.current && started.record.pid === child.pid) return started.record;
      if (childExited) throw new Error("wsl_host_start_failed");
      const pause = Math.min(pollMs, Math.max(0, deadline - Date.now()));
      if (pause > 0) await delay(pause);
    }
    throw new Error("wsl_host_start_failed");
  } finally {
    lock.release();
  }
}

if (isMain(import.meta.url)) {
  const [command, arg, ...args] = process.argv.slice(2);
  try {
    if (command === "ensure") {
      console.log(`ORCH_WSL_HOST=${JSON.stringify(await ensureHost(arg, args[0]))}`);
    } else if (command === "serve") {
      const host = await startWslHost({ claimsDir: args[0], runtimeHostDir: path.join(path.dirname(arg), "pi-runtime") });
      const temp = `${arg}.${process.pid}`;
      fs.writeFileSync(temp, JSON.stringify(host.meta), { mode: 0o600 });
      fs.renameSync(temp, arg);
      for (const signal of ["SIGINT", "SIGTERM"]) process.once(signal, async () => {
        await host.stop();
        process.exit(0);
      });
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
