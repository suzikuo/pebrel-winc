import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { EventEmitter } from "node:events";
import fs from "node:fs";
import { cp, mkdtemp, mkdir, readFile, rm, symlink, utimes, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";
import {
  WSL_HOST_ENSURE_TIMEOUT_MS,
  WSL_HOST_LOCK_STALE_MS,
  WSL_HOST_LOCK_WAIT_MS,
  WSL_HOST_MAX_HOLD_MS,
  WSL_HOST_TIMINGS,
  acquireStartLock,
  ensureHost,
  inspectLock,
  tryAcquireStartLock,
} from "./wsl-host.mjs";
import { WslHosts } from "./wsl-host-client.mjs";

const orchFixture = useOrchTestFixture();
const KEY = "fedcba9876543210";

async function withTempDir(prefix, fn) {
  const dir = await mkdtemp(path.join(os.tmpdir(), prefix));
  try {
    return await fn(dir);
  } finally {
    await rm(dir, { recursive: true, force: true, maxRetries: 6 });
  }
}

async function createDeadPid() {
  const child = spawn(process.execPath, ["-e", "process.exit(0)"], { stdio: "ignore" });
  const pid = child.pid;
  assert.ok(Number.isSafeInteger(pid) && pid > 1);
  await new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("exit", resolve);
  });
  return pid;
}

function fakeChild(pid) {
  const child = new EventEmitter();
  child.pid = pid;
  child.unref = () => {};
  return child;
}

async function postJson(url, body) {
  const res = await fetch(url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  return { status: res.status, data: await res.json() };
}

test("WSL host lock stale threshold strictly covers longest legitimate startup sequence", () => {
  const { healthTimeoutMs, retireTimeoutMs, startTimeoutMs, staleGraceMs, ensureOverheadMs } = WSL_HOST_TIMINGS;
  assert.equal(WSL_HOST_MAX_HOLD_MS, healthTimeoutMs + retireTimeoutMs + startTimeoutMs);
  assert.ok(WSL_HOST_LOCK_STALE_MS >= WSL_HOST_MAX_HOLD_MS + staleGraceMs);
  assert.ok(WSL_HOST_LOCK_STALE_MS > WSL_HOST_MAX_HOLD_MS);
  assert.equal(WSL_HOST_LOCK_WAIT_MS, WSL_HOST_LOCK_STALE_MS + WSL_HOST_TIMINGS.pollMs * 2);
  assert.ok(WSL_HOST_LOCK_STALE_MS < 9000);
  assert.equal(
    WSL_HOST_ENSURE_TIMEOUT_MS,
    healthTimeoutMs + WSL_HOST_LOCK_WAIT_MS + WSL_HOST_MAX_HOLD_MS + ensureOverheadMs,
  );
  assert.ok(WSL_HOST_ENSURE_TIMEOUT_MS > healthTimeoutMs + WSL_HOST_LOCK_WAIT_MS + WSL_HOST_MAX_HOLD_MS);
});

test("ensureHost uses lock-free fast path and double-checks after acquiring the lock", async () => {
  await withTempDir("orch-wsl-fast-", async (dir) => {
    const lockPath = path.join(dir, "start.lock");
    const readyRecord = { url: "http://127.0.0.1:45678", token: "a".repeat(48), pid: process.pid };
    // Even with a fresh live lock on disk, a healthy matching host bypasses start.lock.
    await writeFile(lockPath, JSON.stringify({ pid: process.pid, started_at: Date.now(), token: "active-holder" }));
    let spawns = 0;
    const reused = await ensureHost(KEY, path.join(dir, "claims"), {
      dir,
      readHost: async () => ({ record: readyRecord, current: true }),
      spawnHost: () => { spawns += 1; return fakeChild(12345); },
    });
    assert.deepEqual(reused, readyRecord);
    assert.equal(spawns, 0);
    assert.equal(inspectLock(lockPath)?.token, "active-holder");

    // Remove lock and test post-lock double-check with two concurrent callers missing fast path.
    await rm(lockPath, { force: true });
    let live = null;
    let reads = 0;
    let startedSpawns = 0;
    const spawnedRecord = { url: "http://127.0.0.1:45679", token: "b".repeat(48), pid: 43210 };
    const call = () => ensureHost(KEY, path.join(dir, "claims"), {
      dir,
      healthTimeoutMs: 40,
      retireTimeoutMs: 80,
      startTimeoutMs: 300,
      pollMs: 10,
      readHost: async () => {
        reads += 1;
        // Let both initial fast-path probes miss before the first caller finishes spawning.
        if (reads <= 2) {
          await delay(25);
          return null;
        }
        return live ? { record: live, current: true } : null;
      },
      spawnHost: () => {
        startedSpawns += 1;
        setTimeout(() => { live = spawnedRecord; }, 60);
        return fakeChild(spawnedRecord.pid);
      },
    });
    const [first, second] = await Promise.all([call(), call()]);
    assert.deepEqual(first, spawnedRecord);
    assert.deepEqual(second, spawnedRecord);
    assert.equal(startedSpawns, 1);
    assert.equal(inspectLock(lockPath), null);
  });
});

test("ensureHost waits through a full legitimate startup without reclaiming the holder lock", async () => {
  await withTempDir("orch-wsl-legit-", async (dir) => {
    const lockPath = path.join(dir, "start.lock");
    const hostRecord = { url: "http://127.0.0.1:45680", token: "c".repeat(48), pid: 54321 };
    const staleRecord = { url: "http://127.0.0.1:45681", token: "d".repeat(48), pid: 54320 };
    const timings = { healthTimeoutMs: 40, retireTimeoutMs: 180, startTimeoutMs: 240, pollMs: 15 };
    const maxHoldMs = timings.healthTimeoutMs + timings.retireTimeoutMs + timings.startTimeoutMs;
    let currentHost = staleRecord;
    let isCurrent = false;
    let spawned = 0;

    const holder = ensureHost(KEY, path.join(dir, "claims"), {
      ...timings,
      dir,
      readHost: async () => ({ record: currentHost, current: isCurrent }),
      retireHost: async () => { await delay(timings.retireTimeoutMs); },
      spawnHost: () => {
        spawned += 1;
        setTimeout(() => {
          currentHost = hostRecord;
          isCurrent = true;
        }, Math.floor(timings.startTimeoutMs * 0.4));
        return fakeChild(hostRecord.pid);
      },
    });
    // Wait until holder has acquired start.lock, then launch waiter.
    for (let i = 0; i < 40 && !inspectLock(lockPath); i++) await delay(5);
    const holderLock = inspectLock(lockPath);
    assert.ok(holderLock, "holder should own start.lock");
    assert.equal(holderLock.pid, process.pid);
    assert.ok(Number.isFinite(holderLock.startedAt));
    assert.ok(holderLock.token);

    let waiterReads = 0;
    const waiter = ensureHost(KEY, path.join(dir, "claims"), {
      ...timings,
      dir,
      readHost: async () => {
        waiterReads += 1;
        // Force waiter past the fast path while holder is still retiring stale host.
        if (waiterReads === 1) return { record: staleRecord, current: false };
        return { record: currentHost, current: isCurrent };
      },
      spawnHost: () => {
        spawned += 1;
        return fakeChild(99999);
      },
    });
    // Ensure waiter waits past the full retire phase without stealing the holder's lock.
    await delay(Math.floor(timings.retireTimeoutMs * 0.9));
    assert.ok(maxHoldMs > timings.retireTimeoutMs);
    assert.equal(inspectLock(lockPath)?.token, holderLock.token);

    const [a, b] = await Promise.all([holder, waiter]);
    assert.deepEqual(a, hostRecord);
    assert.deepEqual(b, hostRecord);
    assert.equal(spawned, 1);
    assert.equal(inspectLock(lockPath), null);
  });
});

test("start.lock records PID/timestamp, reclaims ESRCH and expired locks, and never deletes a newer holder", async () => {
  await withTempDir("orch-wsl-reclaim-", async (dir) => {
    const lockPath = path.join(dir, "start.lock");
    let nowMs = 10_000;
    const clock = () => nowMs;

    // 1. Dead PID (real exited child -> ESRCH) is reclaimed immediately even when brand-new.
    const deadPid = await createDeadPid();
    await writeFile(lockPath, JSON.stringify({ pid: deadPid, started_at: nowMs, token: "dead-owner" }));
    const fromDead = tryAcquireStartLock(lockPath, { now: clock, staleMs: 60_000 });
    assert.ok(fromDead);
    assert.equal(fromDead.reclaimed, true);
    assert.equal(fromDead.reclaimReason, "owner_dead");
    const liveInfo = inspectLock(lockPath, nowMs);
    assert.equal(liveInfo.pid, process.pid);
    assert.equal(liveInfo.startedAt, nowMs);
    assert.equal(liveInfo.token, fromDead.token);

    // 2. Live owner is NOT reclaimed before staleMs, and IS reclaimed at staleMs.
    nowMs += 499;
    assert.equal(tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 }), null);
    nowMs += 1;
    const fromExpired = tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 });
    assert.ok(fromExpired);
    assert.equal(fromExpired.reclaimed, true);
    assert.equal(fromExpired.reclaimReason, "expired");
    assert.notEqual(fromExpired.token, fromDead.token);

    // 3. Delayed release of the superseded lock MUST NOT delete the new holder's lock.
    assert.equal(fromDead.release(), false);
    assert.equal(inspectLock(lockPath, nowMs)?.token, fromExpired.token);
    assert.equal(fromExpired.release(), true);
    assert.equal(fromExpired.release(), false);
    assert.equal(inspectLock(lockPath, nowMs), null);

    // 4. Concurrent reclaimers sharing a stale snapshot: loser MUST NOT delete winner's lock.
    await writeFile(lockPath, JSON.stringify({ pid: deadPid, started_at: nowMs, token: "gen-1" }));
    const staleSnap = inspectLock(lockPath, nowMs);
    const winner = tryAcquireStartLock(lockPath, { now: clock, staleMs: 500, expectedSnapshot: staleSnap });
    assert.ok(winner);
    const loser = tryAcquireStartLock(lockPath, { now: clock, staleMs: 500, expectedSnapshot: staleSnap });
    assert.equal(loser, null);
    assert.equal(inspectLock(lockPath, nowMs)?.token, winner.token);

    // 5. Reclaim racing with normal release + new acquisition: stale reclaimer MUST NOT touch gen-3.
    const gen2Snap = inspectLock(lockPath, nowMs);
    nowMs += 500; // gen-2 appears expired to a paused reclaimer
    assert.equal(winner.release(), true);
    const gen3 = tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 });
    assert.ok(gen3);
    assert.equal(tryAcquireStartLock(lockPath, { now: clock, staleMs: 500, expectedSnapshot: gen2Snap }), null);
    assert.equal(inspectLock(lockPath, nowMs)?.token, gen3.token);
    assert.equal(gen3.release(), true);
  });
});

test("start.lock handles legacy dirs, missing fields, corrupt writes, future timestamps, symlinks, and dead guards", async () => {
  await withTempDir("orch-wsl-legacy-", async (dir) => {
    const lockPath = path.join(dir, "start.lock");
    const guardPath = `${lockPath}.guard`;
    const deadPid = await createDeadPid();
    const staleMs = 500;
    const oldTime = new Date(Date.now() - 2000);
    const freshTime = new Date();

    // Legacy empty directory: held while fresh, reclaimed once expired.
    await mkdir(lockPath);
    await utimes(lockPath, freshTime, freshTime);
    assert.equal(tryAcquireStartLock(lockPath, { staleMs }), null);
    await utimes(lockPath, oldTime, oldTime);
    const fromDir = tryAcquireStartLock(lockPath, { staleMs });
    assert.ok(fromDir && fromDir.reclaimReason === "expired");
    assert.equal(fromDir.release(), true);

    // Legacy directory with owner.json pointing to dead PID: reclaimed immediately.
    await mkdir(lockPath);
    await writeFile(path.join(lockPath, "owner.json"), JSON.stringify({ pid: deadPid }));
    const fromDirDead = tryAcquireStartLock(lockPath, { staleMs: 60_000 });
    assert.ok(fromDirDead && fromDirDead.reclaimReason === "owner_dead");
    assert.equal(fromDirDead.release(), true);

    // Interrupted / truncated JSON write: no throw, waits while fresh, reclaims once expired.
    await writeFile(lockPath, '{"pid": 1234');
    await utimes(lockPath, freshTime, freshTime);
    assert.equal(tryAcquireStartLock(lockPath, { staleMs }), null);
    await utimes(lockPath, oldTime, oldTime);
    const fromCorrupt = tryAcquireStartLock(lockPath, { staleMs });
    assert.ok(fromCorrupt && fromCorrupt.reclaimReason === "expired");
    assert.equal(fromCorrupt.release(), true);

    // Missing started_at with live PID falls back to mtimeMs; dead PID reclaims immediately.
    await writeFile(lockPath, JSON.stringify({ pid: process.pid }));
    await utimes(lockPath, freshTime, freshTime);
    assert.equal(tryAcquireStartLock(lockPath, { staleMs }), null);
    await utimes(lockPath, oldTime, oldTime);
    const fromNoTime = tryAcquireStartLock(lockPath, { staleMs });
    assert.ok(fromNoTime && fromNoTime.reclaimReason === "expired");
    assert.equal(fromNoTime.release(), true);

    await writeFile(lockPath, JSON.stringify({ pid: deadPid }));
    const fromNoTimeDead = tryAcquireStartLock(lockPath, { staleMs: 60_000 });
    assert.ok(fromNoTimeDead && fromNoTimeDead.reclaimReason === "owner_dead");
    assert.equal(fromNoTimeDead.release(), true);

    // Missing PID or invalid PID (0, -1, 1) never signals process groups and falls back to timestamp.
    for (const payload of [
      { started_at: Date.now() },
      { pid: 0, started_at: Date.now() },
      { pid: -1, started_at: Date.now() },
      { pid: 1, started_at: Date.now() },
    ]) {
      await writeFile(lockPath, JSON.stringify(payload));
      assert.equal(tryAcquireStartLock(lockPath, { staleMs }), null);
      await writeFile(lockPath, JSON.stringify({ ...payload, started_at: Date.now() - 2000 }));
      const got = tryAcquireStartLock(lockPath, { staleMs });
      assert.ok(got && got.reclaimReason === "expired");
      assert.equal(got.release(), true);
    }

    // Future started_at cannot wedge the lock forever (falls back to mtimeMs).
    await writeFile(lockPath, JSON.stringify({ pid: process.pid, started_at: Date.now() + 86_400_000 }));
    await utimes(lockPath, oldTime, oldTime);
    const fromFuture = tryAcquireStartLock(lockPath, { staleMs });
    assert.ok(fromFuture && fromFuture.reclaimReason === "expired");
    assert.equal(fromFuture.release(), true);

    // Symlink lock is never followed and target remains intact.
    const target = path.join(dir, "victim.txt");
    await writeFile(target, "keep-me");
    try {
      await symlink(target, lockPath, process.platform === "win32" ? "file" : undefined);
    } catch (error) {
      if (error?.code !== "EPERM") throw error;
    }
    if (fs.lstatSync(lockPath, { throwIfNoEntry: false })?.isSymbolicLink()) {
      await utimes(lockPath, oldTime, oldTime).catch(() => {});
      const fromLink = tryAcquireStartLock(lockPath, { staleMs: 0 });
      assert.ok(fromLink && fromLink.reclaimReason === "expired");
      assert.equal(fromLink.release(), true);
      assert.equal(await readFile(target, "utf8"), "keep-me");
    }

    // Leftover start.lock.guard (even with a live PID) is ignored and never blocks acquisition.
    await writeFile(guardPath, JSON.stringify({ pid: process.pid, started_at: Date.now(), token: "live-guard" }));
    const afterGuard = await acquireStartLock(lockPath, { staleMs: 500, waitTimeoutMs: 500, pollMs: 10 });
    assert.equal(afterGuard.release(), true);
    assert.equal(inspectLock(lockPath), null);
    assert.equal(fs.existsSync(`${lockPath}.g.${afterGuard.gen}.rel`), true);
  });
});

test("generation lock survives adversarial reclaim, stale-release, GC, and legacy cleanup interleavings", async () => {
  await withTempDir("orch-wsl-interleave-", async (dir) => {
    const lockPath = path.join(dir, "start.lock");
    const guardPath = `${lockPath}.guard`;
    const deadPid = await createDeadPid();
    const origLinkSync = fs.linkSync;
    const origOpenSync = fs.openSync;
    const origUnlinkSync = fs.unlinkSync;
    let nowMs = 50_000;
    const clock = () => nowMs;
    const activeGenFile = (handle) => `${lockPath}.g.${handle.gen}`;

    const withHook = (obj, method, wrapper, fn) => {
      const orig = obj[method];
      obj[method] = wrapper(orig);
      try { return fn(); } finally { obj[method] = orig; }
    };

    // 1. Two reclaimers observe the same stale generation lock (no expectedSnapshot);
    //    winner publishes .g.2 before loser executes fs.linkSync -> loser gets null, .g.2 survives.
    await writeFile(`${lockPath}.g.1`, JSON.stringify({ pid: deadPid, started_at: nowMs, token: "dead-gen-1", gen: "1" }));
    let winner = null;
    let intercepted = false;
    const loser = withHook(fs, "linkSync", (orig) => (src, dest) => {
      if (!intercepted && dest === `${lockPath}.g.2`) {
        intercepted = true;
        // Temporarily restore real linkSync so winner can acquire while loser is paused.
        fs.linkSync = orig;
        winner = tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 });
      }
      return orig(src, dest);
    }, () => tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 }));
    assert.equal(intercepted, true);
    assert.ok(winner);
    assert.equal(loser, null);
    assert.equal(fs.existsSync(guardPath), false);
    assert.equal(fs.existsSync(activeGenFile(winner)), true);
    assert.equal(inspectLock(lockPath, nowMs)?.token, winner.token);
    assert.equal(winner.release(), true);
    assert.equal(inspectLock(lockPath, nowMs), null);

    // 2. Two reclaimers observe the same stale legacy start.lock (no expectedSnapshot);
    //    winner publishes the next generation before loser executes fs.linkSync -> winner survives.
    await writeFile(lockPath, JSON.stringify({ pid: deadPid, started_at: nowMs, token: "dead-legacy" }));
    winner = null;
    intercepted = false;
    const loserLegacy = withHook(fs, "linkSync", (orig) => (src, dest) => {
      if (!intercepted && dest.startsWith(`${lockPath}.g.`)) {
        intercepted = true;
        fs.linkSync = orig;
        winner = tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 });
      }
      return orig(src, dest);
    }, () => tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 }));
    assert.equal(intercepted, true);
    assert.ok(winner);
    assert.equal(loserLegacy, null);
    assert.equal(fs.existsSync(activeGenFile(winner)), true);
    assert.equal(inspectLock(lockPath, nowMs)?.token, winner.token);

    // 3. Old holder's release() interleaved with takeover after the pre-check:
    //    openSync for old .rel pauses while clock expires and takeover publishes next gen.
    let takeover = null;
    intercepted = false;
    const oldReleased = withHook(fs, "openSync", (orig) => (target, ...rest) => {
      if (!intercepted && target === `${lockPath}.g.${winner.gen}.rel`) {
        intercepted = true;
        fs.openSync = orig;
        nowMs += 500;
        takeover = tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 });
      }
      return orig(target, ...rest);
    }, () => winner.release());
    assert.equal(intercepted, true);
    assert.ok(takeover);
    assert.equal(oldReleased, false);
    assert.equal(fs.existsSync(activeGenFile(takeover)), true);
    assert.equal(inspectLock(lockPath, nowMs)?.token, takeover.token);
    assert.equal(takeover.release(), true);

    // 4. Late reclaimer wakes after takeover + release + next takeover + GC of the target gen:
    //    post-link maxGen verification rejects it without touching the live lock.
    const staleBase = tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 });
    assert.ok(staleBase);
    nowMs += 500;
    const targetGen = String(BigInt(staleBase.gen) + 1n);
    let mid = null;
    let latest = null;
    intercepted = false;
    const lateReclaimer = withHook(fs, "linkSync", (orig) => (src, dest) => {
      if (!intercepted && dest === `${lockPath}.g.${targetGen}`) {
        intercepted = true;
        fs.linkSync = orig;
        mid = tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 });
        assert.ok(mid);
        assert.equal(mid.release(), true);
        latest = tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 });
        assert.ok(latest);
      }
      return orig(src, dest);
    }, () => tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 }));
    assert.equal(intercepted, true);
    assert.equal(lateReclaimer, null);
    assert.equal(fs.existsSync(activeGenFile(latest)), true);
    assert.equal(inspectLock(lockPath, nowMs)?.token, latest.token);
    assert.equal(latest.release(), true);

    // 5. Legacy start.lock cleanup racing with a new replacement on start.lock and takeover on gen:
    //    unlinking legacy start.lock is skipped when a newer gen exists, leaving latest gen intact.
    await writeFile(lockPath, JSON.stringify({ pid: deadPid, started_at: nowMs, token: "dead-legacy-2" }));
    let afterLegacy = null;
    let unlinkCalled = false;
    const holder = withHook(fs, "linkSync", (orig) => (src, dest) => {
      const result = orig(src, dest);
      if (!afterLegacy && dest.startsWith(`${lockPath}.g.`)) {
        fs.linkSync = orig;
        nowMs += 500;
        afterLegacy = tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 });
      }
      return result;
    }, () => withHook(fs, "unlinkSync", (orig) => (target) => {
      if (target === lockPath) unlinkCalled = true;
      return orig(target);
    }, () => tryAcquireStartLock(lockPath, { now: clock, staleMs: 500 })));
    assert.equal(holder, null);
    assert.ok(afterLegacy);
    assert.equal(unlinkCalled, false);
    assert.equal(fs.existsSync(activeGenFile(afterLegacy)), true);
    assert.equal(inspectLock(lockPath, nowMs)?.token, afterLegacy.token);
    assert.equal(afterLegacy.release(), true);
    assert.equal(fs.linkSync, origLinkSync);
    assert.equal(fs.openSync, origOpenSync);
    assert.equal(fs.unlinkSync, origUnlinkSync);
  });
});

test("ensureHost finishes full wait + retire + start cleanly even when total exceeds staleMs", async () => {
  await withTempDir("orch-wsl-wait-start-", async (dir) => {
    const lockPath = path.join(dir, "start.lock");
    const hostRecord = { url: "http://127.0.0.1:45690", token: "e".repeat(48), pid: 61234 };
    const staleRecord = { url: "http://127.0.0.1:45691", token: "f".repeat(48), pid: 61233 };
    const timings = { healthTimeoutMs: 40, retireTimeoutMs: 180, startTimeoutMs: 200, pollMs: 15 };
    const staleMs = 200;
    // Live owner that stalls past staleMs; subsequent startup still exceeds staleMs in total.
    await writeFile(lockPath, JSON.stringify({ pid: process.pid, started_at: Date.now(), token: "stuck-owner" }));
    let live = staleRecord;
    let current = false;
    const startedAt = Date.now();
    const record = await ensureHost(KEY, path.join(dir, "claims"), {
      ...timings,
      staleMs,
      dir,
      readHost: async () => ({ record: live, current }),
      retireHost: async () => { await delay(timings.retireTimeoutMs); },
      spawnHost: () => {
        setTimeout(() => { live = hostRecord; current = true; }, 120);
        return fakeChild(hostRecord.pid);
      },
    });
    const elapsed = Date.now() - startedAt;
    assert.deepEqual(record, hostRecord);
    assert.ok(elapsed >= staleMs + timings.retireTimeoutMs, `expected >= ${staleMs + timings.retireTimeoutMs}ms, got ${elapsed}ms`);
    assert.equal(inspectLock(lockPath), null);
  });
});

test("multi-process contention on a dead start.lock maintains strict mutual exclusion", async () => {
  await withTempDir("orch-wsl-mp-", async (dir) => {
    const lockPath = path.join(dir, "start.lock");
    const logPath = path.join(dir, "events.jsonl");
    const deadPid = await createDeadPid();
    await writeFile(lockPath, JSON.stringify({ pid: deadPid, started_at: Date.now(), token: "dead-seed" }));
    const workerCode = `
      import fs from "node:fs";
      import { setTimeout as delay } from "node:timers/promises";
      import { acquireStartLock, inspectLock } from ${JSON.stringify(new URL("./wsl-host.mjs", import.meta.url).href)};
      const [lockPath, logPath] = process.argv.slice(1);
      const handle = await acquireStartLock(lockPath, { staleMs: 5000, waitTimeoutMs: 5000, pollMs: 10 });
      fs.appendFileSync(logPath, JSON.stringify({ ev: "enter", pid: process.pid, token: handle.token, ts: Date.now() }) + "\\n");
      await delay(35);
      const current = inspectLock(lockPath);
      if (current?.token !== handle.token) throw new Error("lock_stolen:" + handle.token + ":" + current?.token);
      fs.appendFileSync(logPath, JSON.stringify({ ev: "exit", pid: process.pid, token: handle.token, ts: Date.now() }) + "\\n");
      const released = handle.release();
      if (!released) throw new Error("release_failed:" + handle.token);
    `;
    const runWorker = () => promisify(execFile)(
      process.execPath,
      ["--input-type=module", "-e", workerCode, lockPath, logPath],
      { timeout: 10_000 },
    );
    await Promise.all(Array.from({ length: 6 }, runWorker));
    const events = (await readFile(logPath, "utf8")).trim().split("\n").map((line) => JSON.parse(line));
    assert.equal(events.length, 12);
    let active = 0;
    let maxActive = 0;
    for (const event of events) {
      active += event.ev === "enter" ? 1 : -1;
      maxActive = Math.max(maxActive, active);
    }
    assert.equal(maxActive, 1);
    assert.equal(active, 0);
    assert.equal(inspectLock(lockPath), null);
  });
});

test("wsl-host CLI reclaims dead start.lock and bypasses live lock via fast path", { skip: process.platform !== "linux" }, async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), "orch-wsl-cli-"));
  const hostDir = path.join(home, ".cache", "pebrel-orch", "hosts", KEY);
  const metadata = path.join(hostDir, "host.json");
  const lockPath = path.join(hostDir, "start.lock");
  await mkdir(hostDir, { recursive: true });
  t.after(async () => {
    const record = await readFile(metadata, "utf8").then(JSON.parse).catch(() => null);
    if (record) {
      const args = await readFile(`/proc/${record.pid}/cmdline`, "utf8").then((raw) => raw.split("\0")).catch(() => []);
      if (args[3] === metadata) {
        process.kill(record.pid, "SIGTERM");
        for (let i = 0; i < 60; i++) {
          const alive = await readFile(`/proc/${record.pid}/cmdline`, "utf8").catch(() => "");
          if (!alive) break;
          await delay(50);
        }
      }
    }
    await rm(home, { recursive: true, force: true });
  });
  const skill = path.join(home, "skill");
  const script = path.join(skill, "v2", "wsl-host.mjs");
  await cp(new URL("../", import.meta.url), skill, { recursive: true });
  const deadPid = await createDeadPid();
  await writeFile(lockPath, JSON.stringify({ pid: deadPid, started_at: Date.now(), token: "orphan" }));
  const ensure = async () => {
    const { stdout } = await promisify(execFile)(
      process.execPath,
      [script, "ensure", KEY, path.join(home, "claims")],
      { env: orchFixture.childEnv({ home }), timeout: 9000 },
    );
    return JSON.parse(stdout.trim().split("ORCH_WSL_HOST=").at(-1));
  };
  const first = await ensure();
  assert.equal(inspectLock(lockPath), null);
  // Seed a live lock and verify fast path returns the healthy host untouched.
  await writeFile(lockPath, JSON.stringify({ pid: process.pid, started_at: Date.now(), token: "keep-lock" }));
  const second = await ensure();
  assert.deepEqual(second, first);
  assert.equal(inspectLock(lockPath)?.token, "keep-lock");
});

test("WslHosts returns bounded wsl_host_start_timeout on short timeout, retries cleanly, and completes full stale-lock recovery under default budget", { skip: process.platform !== "linux" }, async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), "orch-wsl-client-"));
  const registryFile = path.join(home, "registry.json");
  const claimsDir = path.join(home, "claims");
  const key = (await import("node:crypto")).createHash("sha256").update(registryFile).digest("hex").slice(0, 16);
  const hostDir = path.join(home, ".cache", "pebrel-orch", "hosts", key);
  const metadata = path.join(hostDir, "host.json");
  const lockPath = path.join(hostDir, "start.lock");
  const skill = path.join(home, "skill");
  const script = path.join(skill, "v2", "wsl-host.mjs");
  const distro = process.env.WSL_DISTRO_NAME || "Ubuntu";
  const projectRoot = path.join(home, "project");
  const projectBus = path.join(projectRoot, ".agent-bus");
  await mkdir(hostDir, { recursive: true });
  await mkdir(projectBus, { recursive: true });
  await writeFile(path.join(projectBus, "team.json"), JSON.stringify({ members: [] }));
  await cp(new URL("../", import.meta.url), skill, { recursive: true });

  t.after(async () => {
    const record = await readFile(metadata, "utf8").then(JSON.parse).catch(() => null);
    if (record) {
      const args = await readFile(`/proc/${record.pid}/cmdline`, "utf8").then((raw) => raw.split("\0")).catch(() => []);
      if (args[3] === metadata) {
        process.kill(record.pid, "SIGTERM");
        for (let i = 0; i < 60; i++) {
          const alive = await readFile(`/proc/${record.pid}/cmdline`, "utf8").catch(() => "");
          if (!alive) break;
          await delay(50);
        }
      }
    }
    await rm(home, { recursive: true, force: true });
  });

  const env = {
    ...orchFixture.childEnv({ home }),
    WSL_DISTRO_NAME: distro,
    PATH: `${path.dirname(process.execPath)}:${process.env.PATH ?? ""}`,
  };
  const project = {
    id: "client-timeout-test",
    group: "client-timeout-test",
    wsl: { distro, linux_root: projectRoot, linux_bus: projectBus },
  };

  // A. When ensureTimeoutMs expires on a live lock, WslHosts returns wsl_host_start_timeout (bounded)
  //    and clears its cached host promise so a subsequent retry succeeds cleanly.
  await writeFile(lockPath, JSON.stringify({ pid: process.pid, started_at: Date.now(), token: "blocking-live" }));
  const shortClient = new WslHosts({ registryFile, claimsDir, script, env, ensureTimeoutMs: 500 });
  await assert.rejects(() => shortClient.unmount(project), { message: "wsl_host_start_timeout" });
  await rm(lockPath, { force: true });
  const retried = await shortClient.unmount(project);
  assert.equal(retried.ok, true);
  assert.equal(inspectLock(lockPath), null);

  // Stop the host spawned by A so B exercises a full stale-lock wait + real startup under the default budget.
  const firstRecord = JSON.parse(await readFile(metadata, "utf8"));
  process.kill(firstRecord.pid, "SIGTERM");
  for (let i = 0; i < 60; i++) {
    const alive = await readFile(`/proc/${firstRecord.pid}/cmdline`, "utf8").catch(() => "");
    if (!alive) break;
    await delay(50);
  }
  await rm(metadata, { force: true });

  // B. Full 7500ms live-lock wait + real spawn completes within default WslHosts ensureTimeoutMs (17000ms).
  await writeFile(lockPath, JSON.stringify({ pid: process.pid, started_at: Date.now(), token: "full-stale-wait" }));
  const defaultClient = new WslHosts({ registryFile, claimsDir, script, env });
  const startedAt = Date.now();
  const recovered = await defaultClient.unmount(project);
  const elapsed = Date.now() - startedAt;
  assert.equal(recovered.ok, true);
  assert.ok(elapsed >= WSL_HOST_LOCK_STALE_MS - 150, `expected >= ${WSL_HOST_LOCK_STALE_MS - 150}ms, got ${elapsed}ms`);
  assert.ok(elapsed < WSL_HOST_ENSURE_TIMEOUT_MS, `expected < ${WSL_HOST_ENSURE_TIMEOUT_MS}ms, got ${elapsed}ms`);
  assert.equal(inspectLock(lockPath), null);
});

test("Hub disband degrades cleanly on WSL host unreachable/timeout, preserves retryability, and leaves other errors untouched", async (t) => {
  const previousPollMs = process.env.ORCH_WSL_BEACON_POLL_MS;
  process.env.ORCH_WSL_BEACON_POLL_MS = "80";
  const dir = await mkdtemp(path.join(os.tmpdir(), "orch-wsl-disband-"));
  const registryPath = path.join(dir, "registry.json");
  let hub;
  const healthyProjects = new Set(["unreachable", "timeout", "retryable", "retryable-recovered", "other-err", "unmount-err"]);
  const mockServer = createServer((req, res) => {
    res.setHeader("Content-Type", "application/json");
    const match = /^\/project\/([^/]+)\/(health|members|team)$/.exec(req.url || "");
    if (match) {
      const [, projectId, route] = match;
      if (route === "health") {
        if (!healthyProjects.has(projectId)) {
          res.statusCode = 503;
          res.end(JSON.stringify({ ok: false }));
          return;
        }
        res.end(JSON.stringify({ ok: true }));
        return;
      }
      if (route === "members") {
        res.end(JSON.stringify({ ok: true, members: [{ id: "worker-1", role: "worker", pane_id: 99, window_id: 1 }] }));
        return;
      }
      if (route === "team") {
        res.end(JSON.stringify({ ok: true, team: { team_name: projectId, members: [] } }));
        return;
      }
    }
    res.statusCode = 404;
    res.end(JSON.stringify({ ok: false, error: "not_found" }));
  });
  await new Promise((resolve) => mockServer.listen(0, "127.0.0.1", resolve));
  const mockUrlFor = (id) => `http://127.0.0.1:${mockServer.address().port}/project/${id}`;

  const makeProject = async (id) => {
    const root = path.join(dir, id);
    const bus = path.join(root, ".agent-bus");
    await mkdir(bus, { recursive: true });
    await writeFile(path.join(bus, "team.json"), JSON.stringify({ team_name: id, members: [] }));
    return {
      id,
      name: id,
      group: id,
      root,
      bus,
      runtime: "wsl",
      control_plane: "mounted",
      wsl: { distro: "MockDistro", linux_root: `/home/mock/${id}`, linux_bus: `/home/mock/${id}/.agent-bus` },
    };
  };

  const projects = await Promise.all([
    makeProject("unreachable"),
    makeProject("timeout"),
    makeProject("retryable"),
    makeProject("retryable-recovered"),
    makeProject("other-err"),
    makeProject("unmount-err"),
    makeProject("no-daemon-entry"),
  ]);
  const daemons = projects
    .filter((p) => p.id !== "no-daemon-entry")
    .map((p) => ({
      project_id: p.id,
      runtime: "wsl",
      status: "online",
      token: "mock-token",
      url: mockUrlFor(p.id),
      pid: 22222,
    }));
  await writeFile(registryPath, JSON.stringify({ version: 1, projects, daemons }));

  const unmountOutcomes = new Map([
    ["unreachable", () => { throw new Error("wsl_host_unreachable"); }],
    ["timeout", () => {
      throw Object.assign(new Error("Command failed: wsl.exe"), { code: 1, stderr: "warn\nwsl_host_start_timeout\n" });
    }],
    ["retryable", () => { healthyProjects.delete("retryable"); throw new Error("wsl_host_unreachable"); }],
    ["retryable-recovered", () => { healthyProjects.delete("retryable-recovered"); throw new Error("wsl_host_unreachable"); }],
    ["other-err", () => { throw new Error("wsl_host_user_conflict"); }],
    ["unmount-err", () => { throw new Error("wsl_host_unreachable"); }],
    ["no-daemon-entry", () => { throw new Error("wsl_host_unreachable"); }],
  ]);
  const unmountCalls = new Map();
  let paneCloseShouldFail = true;

  const fakeWslHosts = {
    async mount(project) {
      return {
        pid: 22222,
        url: mockUrlFor(project.id),
        port: mockServer.address().port,
        token: "mock-token",
        started_at: new Date().toISOString(),
        already_running: true,
      };
    },
    async unmount(project) {
      unmountCalls.set(project.id, (unmountCalls.get(project.id) ?? 0) + 1);
      return unmountOutcomes.get(project.id)?.(project);
    },
  };

  hub = await orchFixture.hub({
    registryPath,
    mockServers: [mockServer],
    wslHosts: fakeWslHosts,
    pebrelRunner: (argv) => {
      if (argv[0] === "pane" && argv[1] === "close" && paneCloseShouldFail) {
        return { ok: false, error: "pane_busy" };
      }
      return { ok: true, result: { panes: [], windows: [] } };
    },
  });
  t.after(async () => {
    if (previousPollMs === undefined) delete process.env.ORCH_WSL_BEACON_POLL_MS;
    else process.env.ORCH_WSL_BEACON_POLL_MS = previousPollMs;
    await hub?.stop();
    mockServer.close();
    mockServer.closeAllConnections();
    await rm(dir, { recursive: true, force: true, maxRetries: 6 });
  });

  const savedRegistry = async () => JSON.parse(await readFile(registryPath, "utf8"));
  const disband = (id, extra = {}) => postJson(`${hub.meta.url}/api/projects/${id}/disband`, {
    confirm: id,
    cleanup_worktrees: "keep",
    ...extra,
  });

  // A. wsl_host_unreachable degrades cleanly, skips delete_bus, sets orphan_risk, clears registry & daemon entry.
  const resA = await disband("unreachable", { close_panes: false, delete_bus: true });
  assert.equal(resA.status, 200);
  assert.equal(resA.data.ok, true);
  assert.equal(resA.data.disbanded, true);
  assert.equal(resA.data.orphan_risk, true);
  assert.deepEqual(resA.data.steps.daemon, { status: "degraded", stopped: false, reason: "wsl_host_unreachable" });
  assert.equal(resA.data.steps.delete_bus.status, "skipped");
  assert.equal(resA.data.steps.delete_bus.reason, "daemon_stop_unconfirmed");
  assert.ok(resA.data.warnings.includes("daemon_stop_failed: wsl_host_unreachable"));
  assert.ok(resA.data.warnings.includes("delete_bus_skipped: daemon_stop_unconfirmed"));
  let reg = await savedRegistry();
  assert.equal(reg.projects.some((p) => p.id === "unreachable"), false);
  assert.equal(reg.daemons.some((d) => d.project_id === "unreachable"), false);
  // Repeat call is idempotent.
  const repeatA = await disband("unreachable", { close_panes: false });
  assert.equal(repeatA.status, 200);
  assert.equal(repeatA.data.already, true);

  // B. execFile-shaped wsl_host_start_timeout degrades cleanly as well.
  const resB = await disband("timeout", { close_panes: false });
  assert.equal(resB.status, 200);
  assert.equal(resB.data.disbanded, true);
  assert.equal(resB.data.orphan_risk, true);
  assert.deepEqual(resB.data.steps.daemon, { status: "degraded", stopped: false, reason: "wsl_host_start_timeout" });
  assert.ok(resB.data.warnings.includes("daemon_stop_failed: wsl_host_start_timeout"));

  // C1. Partial disband (pane_close_failed) preserves control_plane + degraded daemon entry and retries cleanly.
  const resC1 = await disband("retryable", { close_panes: true });
  assert.equal(resC1.status, 502);
  assert.equal(resC1.data.partial, true);
  assert.equal(resC1.data.error, "pane_close_failed");
  assert.deepEqual(resC1.data.steps.daemon, { status: "degraded", stopped: false, reason: "wsl_host_unreachable" });
  reg = await savedRegistry();
  assert.equal(reg.projects.find((p) => p.id === "retryable")?.control_plane, "mounted");
  assert.equal(reg.daemons.find((d) => d.project_id === "retryable")?.status, "degraded");
  assert.equal(reg.daemons.find((d) => d.project_id === "retryable")?.offline_reason, "wsl_host_unreachable");

  // Retrying while daemon is still degraded unmounts cleanly and honestly keeps orphan_risk: true.
  paneCloseShouldFail = false;
  unmountOutcomes.set("retryable", async () => ({ ok: true, stopped: true }));
  const resC2 = await disband("retryable", { close_panes: true });
  assert.equal(resC2.status, 200);
  assert.equal(resC2.data.disbanded, true);
  assert.equal(resC2.data.orphan_risk, true);
  assert.deepEqual(resC2.data.steps.daemon, { status: "done", stopped: true });
  assert.equal(unmountCalls.get("retryable"), 2);
  reg = await savedRegistry();
  assert.equal(reg.projects.some((p) => p.id === "retryable"), false);
  assert.equal(reg.daemons.some((d) => d.project_id === "retryable"), false);

  // C2. Once health probe restores the degraded daemon to online, retry closes panes and clears orphan_risk.
  paneCloseShouldFail = true;
  const resC3 = await disband("retryable-recovered", { close_panes: true });
  assert.equal(resC3.status, 502);
  assert.equal((await savedRegistry()).daemons.find((d) => d.project_id === "retryable-recovered")?.status, "degraded");
  healthyProjects.add("retryable-recovered");
  for (let i = 0; i < 60; i++) {
    const status = hub.registry.daemons.find((d) => d.project_id === "retryable-recovered")?.status;
    if (status === "online") break;
    await delay(25);
  }
  assert.equal(hub.registry.daemons.find((d) => d.project_id === "retryable-recovered")?.status, "online");
  paneCloseShouldFail = false;
  unmountOutcomes.set("retryable-recovered", async () => ({ ok: true, stopped: true }));
  const resC4 = await disband("retryable-recovered", { close_panes: true });
  assert.equal(resC4.status, 200);
  assert.equal(resC4.data.disbanded, true);
  assert.equal(resC4.data.orphan_risk, false);
  assert.deepEqual(resC4.data.steps.daemon, { status: "done", stopped: true });
  assert.deepEqual(resC4.data.steps.panes.closed, [99]);
  assert.equal(unmountCalls.get("retryable-recovered"), 2);
  reg = await savedRegistry();
  assert.equal(reg.projects.some((p) => p.id === "retryable-recovered"), false);
  assert.equal(reg.daemons.some((d) => d.project_id === "retryable-recovered"), false);

  // D. Unrelated errors follow existing failure path and preserve control_plane + daemon entry.
  const resD = await disband("other-err", { close_panes: false });
  assert.equal(resD.status, 400);
  assert.equal(resD.data.ok, false);
  assert.equal(resD.data.error, "wsl_host_user_conflict");
  reg = await savedRegistry();
  assert.equal(reg.projects.find((p) => p.id === "other-err")?.control_plane, "mounted");
  assert.ok(reg.daemons.find((d) => d.project_id === "other-err"));

  // E. Non-disband callers (POST /unmount and DELETE /project) keep strict failure behavior.
  const unmountFail = await postJson(`${hub.meta.url}/api/projects/unmount-err/unmount`, {});
  assert.equal(unmountFail.status, 502);
  assert.equal(unmountFail.data.ok, false);
  assert.equal(unmountFail.data.error, "wsl_host_unreachable");
  reg = await savedRegistry();
  assert.equal(reg.projects.find((p) => p.id === "unmount-err")?.control_plane, "mounted");
  assert.ok(reg.daemons.find((d) => d.project_id === "unmount-err"));

  const deleteFail = await fetch(`${hub.meta.url}/api/projects/unmount-err`, { method: "DELETE" });
  assert.equal(deleteFail.status, 400);
  assert.equal((await deleteFail.json()).error, "wsl_host_unreachable");
  reg = await savedRegistry();
  assert.equal(reg.projects.find((p) => p.id === "unmount-err")?.control_plane, "mounted");

  // Recovery allows explicit unmount to succeed.
  unmountOutcomes.set("unmount-err", async () => ({ ok: true, stopped: true }));
  const unmountOk = await postJson(`${hub.meta.url}/api/projects/unmount-err/unmount`, {});
  assert.equal(unmountOk.status, 200);
  assert.equal(unmountOk.data.daemon.stopped, true);
  reg = await savedRegistry();
  assert.equal(reg.projects.find((p) => p.id === "unmount-err")?.control_plane, undefined);
  assert.equal(reg.daemons.some((d) => d.project_id === "unmount-err"), false);

  // F. Tolerated failure without a pre-existing daemon entry does not invent a fake entry.
  hub.registry.daemons = hub.registry.daemons.filter((d) => d.project_id !== "no-daemon-entry");
  assert.equal(hub.registry.projects.find((p) => p.id === "no-daemon-entry")?.control_plane, "mounted");
  const resF = await disband("no-daemon-entry", { close_panes: true });
  assert.equal(resF.status, 200);
  assert.equal(resF.data.disbanded, true);
  assert.equal(resF.data.orphan_risk, true);
  assert.deepEqual(resF.data.steps.daemon, { status: "degraded", stopped: false, reason: "wsl_host_unreachable" });
  reg = await savedRegistry();
  assert.equal(reg.projects.some((p) => p.id === "no-daemon-entry"), false);
  assert.equal(reg.daemons.some((d) => d.project_id === "no-daemon-entry"), false);
});
