#!/usr/bin/env node
// Tests for MCP daemon restart self-healing (stdio config + connection-level retry).
// Run: node --disable-warning=ExperimentalWarning --test v2/test-mcp-autoreload.mjs

import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import net from "node:net";
import http from "node:http";
import path from "node:path";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

import { writeMcpConfigFile } from "./orch.mjs";
import { buildCliArgv } from "./team.mjs";
import { assertFixtureEndpoint, useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

const __dirname = path.dirname(fileURLToPath(import.meta.url));

function makeTempDir(prefix = "orch-mcp-autoreload-") {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function closedPort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.once("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
  });
}

function writeMeta(busDir, { url, token }) {
  assertFixtureEndpoint(url);
  orchFixture.assertPath(path.join(busDir, "v2", "daemon.json"));
  fs.mkdirSync(path.join(busDir, "v2"), { recursive: true });
  fs.writeFileSync(
    path.join(busDir, "v2", "daemon.json"),
    JSON.stringify({ pid: 424242, url, port: Number(new URL(url).port), host: "127.0.0.1", token, bus_dir: busDir }),
  );
}

function startMcp(busDir) {
  orchFixture.assertPath(busDir);
  const child = spawn(process.execPath, ["--disable-warning=ExperimentalWarning", path.join(__dirname, "orch-mcp.mjs"), "--bus", busDir, "--member", "tester"], {
    stdio: ["pipe", "pipe", "pipe"],
    env: orchFixture.childEnv(),
    windowsHide: true,
  });
  const pending = new Map();
  let buf = "";
  child.stdout.setEncoding("utf8");
  child.stdout.on("data", (chunk) => {
    buf += chunk;
    let idx;
    while ((idx = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, idx).trim();
      buf = buf.slice(idx + 1);
      if (!line) continue;
      let msg;
      try {
        msg = JSON.parse(line);
      } catch {
        continue;
      }
      const waiter = pending.get(msg.id);
      if (waiter) {
        pending.delete(msg.id);
        waiter(msg);
      }
    }
  });
  const request = (payload, timeoutMs = 8000) =>
    new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(payload.id);
        reject(new Error(`MCP response timeout for id ${payload.id}`));
      }, timeoutMs);
      pending.set(payload.id, (msg) => {
        clearTimeout(timer);
        resolve(msg);
      });
      child.stdin.write(`${JSON.stringify(payload)}\n`);
    });
  return { child, request };
}

test("1. worker launch mounts the stdio bridge (no hardcoded port)", () => {
  const dir = makeTempDir();
  try {
    const busDir = path.join(dir, ".agent-bus");
    writeMeta(busDir, { url: "http://127.0.0.1:12345", token: "t" });
    const cfgPath = writeMcpConfigFile(busDir, "dev", { transport: "stdio" });
    const argv = buildCliArgv({ id: "dev", cli: "qodercli" }, { mcpConfig: cfgPath, prompt: "start" });
    assert.deepEqual(argv.slice(-4), ["--mcp-config", cfgPath, "-i", "start"]);
    const cfg = JSON.parse(fs.readFileSync(cfgPath, "utf8"));
    const entry = cfg.mcpServers["pebrel-orch"];
    assert.equal(entry.command, process.execPath);
    assert.ok(entry.args.includes(path.join(__dirname, "orch-mcp.mjs")));
    assert.ok(entry.args.includes("--bus") && entry.args.includes(busDir));
    assert.ok(entry.args.includes("--member") && entry.args.includes("dev"));
    assert.equal(entry.url, undefined);
    assert.doesNotMatch(JSON.stringify(cfg), /127\.0\.0\.1:\d+/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("2. orch-mcp self-heals ECONNREFUSED by re-reading daemon.json (new port+token), business 409 does not retry", async () => {
  const dir = makeTempDir();
  const busDir = path.join(dir, ".agent-bus");
  const NEW_TOKEN = "token-after-restart";
  const calls = { total: 0, members: 0, ack: 0 };

  const server = http.createServer((req, res) => {
    calls.total += 1;
    const send = (status, obj) => {
      res.writeHead(status, { "Content-Type": "application/json" });
      res.end(JSON.stringify(obj));
    };
    if (req.headers.authorization !== `Bearer ${NEW_TOKEN}`) return send(401, { ok: false, error: "unauthorized" });
    if (req.method === "GET" && req.url === "/members") {
      calls.members += 1;
      return send(200, { ok: true, members: [{ id: "pm", role: "产研主管" }, { id: "dev", role: "研发" }] });
    }
    if (req.method === "POST" && /^\/jobs\/[^/]+\/ack$/.test(req.url || "")) {
      calls.ack += 1;
      return send(409, { ok: false, error: "job_not_assigned", state: "queued" });
    }
    return send(404, { ok: false, error: "not_found" });
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const goodPort = server.address().port;
  const deadPort = await closedPort();

  const mcp = startMcp(busDir);
  try {
    // Stale meta: old port + old token (simulates daemon restart).
    writeMeta(busDir, { url: `http://127.0.0.1:${deadPort}`, token: "stale-token" });

    const init = await mcp.request({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} });
    assert.equal(init.result.serverInfo.name, "pebrel-orch-mcp");

    const pendingMembers = mcp.request({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "team_members", arguments: {} } });
    // Flip daemon.json to the live daemon before the 150ms retry window closes.
    await new Promise((r) => setTimeout(r, 30));
    writeMeta(busDir, { url: `http://127.0.0.1:${goodPort}`, token: NEW_TOKEN });

    const membersRes = await pendingMembers;
    assert.equal(membersRes.result.isError, false);
    const members = JSON.parse(membersRes.result.content[0].text);
    assert.equal(members.ok, true);
    assert.deepEqual(members.members.map((m) => m.id), ["pm", "dev"]);
    assert.ok(calls.members >= 1);

    // Business error: 409 must surface as-is and be attempted exactly once.
    const before = calls.ack;
    const ackRes = await mcp.request({
      jsonrpc: "2.0",
      id: 3,
      method: "tools/call",
      params: { name: "job_ack", arguments: { job_id: "no-such-job" } },
    });
    assert.equal(ackRes.result.isError, true);
    const body = JSON.parse(ackRes.result.content[0].text);
    assert.equal(body.ok, false);
    assert.equal(body.error, "job_not_assigned");
    assert.equal(body.state, "queued");
    assert.equal(calls.ack - before, 1);
  } finally {
    if (mcp.child.exitCode == null && mcp.child.signalCode == null) {
      const exited = new Promise(resolve => mcp.child.once("exit", resolve));
      mcp.child.kill();
      await exited;
    }
    await new Promise((r) => server.close(r));
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
