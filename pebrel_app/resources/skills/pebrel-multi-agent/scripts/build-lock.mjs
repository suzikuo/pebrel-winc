#!/usr/bin/env node
// Cross-process Build Concurrency Lock (zero-dependency Node ESM).
// Serializes heavy compile/test commands (cargo test/build, cmake, vite, etc.)
// across parallel worktrees so CPU/RAM/disk never thrash, while letting agents
// read/edit code at 100% full parallelism.
//
// Usage:
//   node build-lock.mjs [--root <repo_root>] [--max 1] [--wait-timeout 600] [--label <name>] -- <cmd> [args...]

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const HELP = `Pebrel Cross-Process Build Lock

Usage:
  node build-lock.mjs [--root <repo_root>] [--max 1] [--wait-timeout 600] [--label <name>] -- <command> [args...]

Options:
  --root <dir>          Project root (stores locks in <root>/.agent-bus/.build-locks; defaults to temp dir)
  --max <n>             Max concurrent heavy build/test commands (default: 1)
  --wait-timeout <sec>  Max seconds to wait for a lock slot (default: 600)
  --label <name>        Optional label recorded in the lock file (e.g. worker name)`;

function parseArgs(argv) {
  const sep = argv.indexOf("--");
  const ownArgv = sep >= 0 ? argv.slice(0, sep) : argv;
  const cmdArgv = sep >= 0 ? argv.slice(sep + 1) : [];
  const opts = {};
  for (let i = 0; i < ownArgv.length; i += 1) {
    const a = ownArgv[i];
    if (!a.startsWith("--")) continue;
    const m = a.match(/^--([^=]+)=(.*)$/);
    const key = m ? m[1] : a.slice(2);
    let val = m ? m[2] : true;
    if (!m) {
      const next = ownArgv[i + 1];
      if (next !== undefined && !next.startsWith("--")) {
        val = next;
        i += 1;
      }
    }
    opts[key] = val;
  }
  return { opts, cmdArgv };
}

function isPidAlive(pid) {
  const n = Number(pid);
  if (!Number.isInteger(n) || n <= 0) return false;
  try {
    process.kill(n, 0);
    return true;
  } catch (e) {
    return e?.code === "EPERM";
  }
}

function sleepSync(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, Math.max(0, ms));
}

function tryAcquireSlot(lockDir, maxSlots, meta) {
  fs.mkdirSync(lockDir, { recursive: true });
  for (let slot = 0; slot < maxSlots; slot += 1) {
    const lockFile = path.join(lockDir, `slot-${slot}.lock`);
    try {
      const fd = fs.openSync(lockFile, "wx");
      try {
        fs.writeFileSync(fd, `${JSON.stringify({ ...meta, slot }, null, 2)}\n`, "utf8");
      } finally {
        fs.closeSync(fd);
      }
      return { acquired: true, slot, lockFile };
    } catch (e) {
      if (e?.code !== "EEXIST") continue;
      // Deadlock self-healing: reclaim lock if owner PID is no longer alive
      try {
        const raw = JSON.parse(fs.readFileSync(lockFile, "utf8"));
        if (raw?.pid && !isPidAlive(raw.pid)) {
          fs.unlinkSync(lockFile);
          slot -= 1; // retry this slot immediately
          continue;
        }
      } catch {
        // Ignore transient read race while another process is writing the lock
      }
    }
  }
  return { acquired: false };
}

function readActiveHolders(lockDir, maxSlots) {
  const holders = [];
  for (let slot = 0; slot < maxSlots; slot += 1) {
    const lockFile = path.join(lockDir, `slot-${slot}.lock`);
    try {
      const raw = JSON.parse(fs.readFileSync(lockFile, "utf8"));
      holders.push(`slot-${slot}: pid=${raw.pid} (${raw.label || raw.cmd || "?"})`);
    } catch {}
  }
  return holders;
}

function runMain() {
  const { opts, cmdArgv } = parseArgs(process.argv.slice(2));
  if (opts.help || opts.h || cmdArgv.length === 0) {
    console.error(HELP);
    process.exit(opts.help || opts.h ? 0 : 2);
  }

  const maxSlots = Math.max(1, Number(opts.max ?? 1));
  const waitTimeoutSec = Math.max(5, Number(opts["wait-timeout"] ?? 600));
  const lockDir = opts.root
    ? path.join(path.resolve(String(opts.root)), ".agent-bus", ".build-locks")
    : path.join(os.tmpdir(), "pebrel-build-locks");

  const meta = {
    pid: process.pid,
    label: opts.label ? String(opts.label) : path.basename(process.cwd()),
    cwd: process.cwd().replace(/\\/g, "/"),
    cmd: cmdArgv.join(" "),
    acquired_at: new Date().toISOString(),
  };

  const deadline = Date.now() + waitTimeoutSec * 1000;
  let acquired = null;
  let announcedWait = false;

  while (Date.now() < deadline) {
    const res = tryAcquireSlot(lockDir, maxSlots, meta);
    if (res.acquired) {
      acquired = res;
      break;
    }
    if (!announcedWait) {
      announcedWait = true;
      const holders = readActiveHolders(lockDir, maxSlots);
      console.error(`[build-lock] Waiting for build slot (max=${maxSlots}; active: ${holders.join(", ") || "busy"})...`);
    }
    sleepSync(1000);
  }

  if (!acquired) {
    console.error(`[build-lock] Timed out after ${waitTimeoutSec}s waiting for a build slot.`);
    process.exit(124);
  }

  let released = false;
  const release = () => {
    if (released) return;
    released = true;
    try { fs.unlinkSync(acquired.lockFile); } catch {}
  };

  process.on("exit", release);
  process.on("SIGINT", () => { release(); process.exit(130); });
  process.on("SIGTERM", () => { release(); process.exit(143); });

  const [cmd, ...args] = cmdArgv;
  const r = spawnSync(cmd, args, {
    stdio: "inherit",
    windowsHide: false,
    shell: process.platform === "win32" && /\.(?:cmd|bat|ps1)$/i.test(cmd),
  });
  release();
  if (r.error) {
    console.error(`[build-lock] Failed to run ${cmd}: ${r.error.message}`);
    process.exit(127);
  }
  process.exit(r.status ?? 1);
}

const isMain =
  process.argv[1] &&
  path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isMain) {
  runMain();
}
