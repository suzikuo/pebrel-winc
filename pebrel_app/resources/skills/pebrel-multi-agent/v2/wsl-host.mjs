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

async function readHost(metadata) {
  try {
    const record = JSON.parse(fs.readFileSync(metadata, "utf8"));
    if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(record.url)) return null;
    const health = await fetch(`${record.url}/host`, {
      headers: { Authorization: `Bearer ${record.token}` }, signal: AbortSignal.timeout(500),
    });
    if (!health.ok) return null;
    const live = await health.json();
    if (!live.ok || !Number.isSafeInteger(live.pid) || live.pid <= 1 || live.pid !== record.pid) return null;
    return { record, current: compatible(record) && compatible(live) };
  } catch { return null; }
}

// Legacy hosts already drain mounted projects on SIGTERM. Bind the PID to this exact host slot.
async function retireHost(pid, metadata) {
  const command = `/proc/${pid}/cmdline`;
  const args = fs.readFileSync(command, "utf8").split("\0");
  if (path.basename(args[1] ?? "") !== "wsl-host.mjs" || args[2] !== "serve" || args[3] !== metadata) {
    throw new Error("wsl_host_identity_mismatch");
  }
  process.kill(pid, "SIGTERM");
  for (let i = 0; i < 60; i++) {
    await delay(50);
    try {
      if (!fs.readFileSync(command).length) return;
    } catch (error) {
      if (error.code === "ENOENT" || error.code === "ESRCH") return;
      throw error;
    }
  }
  throw new Error("wsl_host_stop_timeout");
}

async function ensureHost(key, claimsDir) {
  if (!/^[a-f0-9]{16}$/.test(key)) throw new Error("invalid_wsl_host_key");
  const dir = path.join(os.homedir(), ".cache", "pebrel-orch", "hosts", key);
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const metadata = path.join(dir, "host.json");
  const lock = path.join(dir, "start.lock");
  for (let attempt = 0; attempt < 60; attempt++) {
    try {
      fs.mkdirSync(lock);
      try {
        const existing = await readHost(metadata);
        if (existing?.current) return existing.record;
        if (existing) {
          await retireHost(existing.record.pid, metadata);
          fs.rmSync(metadata, { force: true });
        }
        const child = spawn(process.execPath, [fileURLToPath(import.meta.url), "serve", metadata, claimsDir], {
          detached: true, stdio: "ignore",
        });
        child.on("error", () => {});
        child.unref();
        for (let i = 0; i < 60; i++) {
          const started = await readHost(metadata);
          if (started?.current && started.record.pid === child.pid) return started.record;
          await delay(50);
        }
        throw new Error("wsl_host_start_failed");
      } finally { fs.rmdirSync(lock); }
    } catch (error) { if (error.code !== "EEXIST") throw error; }
    await delay(50);
  }
  throw new Error("wsl_host_start_timeout");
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
