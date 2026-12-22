import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import fs from "node:fs";
import { createServer } from "node:http";
import { createServer as createTcpServer } from "node:net";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { assertFixtureEndpoint, useOrchTestFixture } from "./orch-test-fixture.mjs";
import { resolveRuntimeEndpoint } from "./pebrel-runtime-client.mjs";

const run = promisify(execFile);
const registrySentinel = "protected registry sentinel\n";
const productionShape = "http://127.0.0.1:4318";
const inheritedToken = "inherited-hub-test-token";

function fakeDiscovery(home, hubUrl) {
  const dir = path.join(home, ".pebrel-orch");
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, "hub.json"), JSON.stringify({ url: hubUrl }));
  fs.writeFileSync(path.join(dir, "hub-token"), inheritedToken);
  const registry = path.join(dir, "registry.json");
  fs.writeFileSync(registry, registrySentinel);
  return registry;
}

async function listen(t, server) {
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  t.after(() => new Promise(resolve => server.close(resolve)));
  return `http://127.0.0.1:${server.address().port}`;
}

const mode = process.env.TEST_ORCH_ISOLATION_WORKER;
if (!mode) {
  test("inherited discovery is inert and workers release resources after success, failure and retry", async t => {
    const parent = fs.mkdtempSync(path.join(os.tmpdir(), "orch-isolation-probe-"));
    t.after(() => fs.rmSync(parent, { recursive: true, force: true, maxRetries: 6 }));
    let hubRequests = 0;
    let runtimeConnections = 0;
    const trapHub = createServer((_req, res) => {
      hubRequests++;
      res.end('{"ok":true}');
    });
    const trapRuntime = createTcpServer(socket => {
      runtimeConnections++;
      socket.destroy();
    });
    const decoy = await listen(t, trapHub);
    await listen(t, trapRuntime);
    const home = path.join(parent, "inherited-home");
    const registry = fakeDiscovery(home, decoy);
    const runtimePortFile = path.join(home, "runtime.port");
    const runtimeEndpoint = `${trapRuntime.address().port} ${"1".repeat(32)}`;
    fs.writeFileSync(runtimePortFile, runtimeEndpoint);
    const marker = path.join(parent, "worker.json");

    for (const [phase, url] of [["success", decoy], ["failure", productionShape], ["retry", decoy]]) {
      const child = run(process.execPath, ["--disable-warning=ExperimentalWarning", fileURLToPath(import.meta.url)], {
        timeout: 12000,
        env: {
          ...process.env, HOME: home, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home,
          ORCH_HUB_URL: url, ORCH_HUB_TOKEN: inheritedToken, ORCH_PROJECT_ID: "wrong-project",
          ORCH_HUB_DISCOVERY: "1", ORCH_REGISTRY: registry, ORCH_HUB_DIR: path.dirname(registry),
          PEBREL_ORCH_HUB_DIR: path.dirname(registry), PEBREL_RUNTIME_ENDPOINT: runtimeEndpoint,
          PEBREL_RUNTIME_PORT_FILE: runtimePortFile, PEBREL_CONFIG_DIR: home,
          TEST_ORCH_ISOLATION_WORKER: phase, TEST_ORCH_ISOLATION_MARKER: marker,
        },
      });
      if (phase === "failure") {
        await assert.rejects(child, error => error.code === 1 && error.stdout.includes("intentional fixture worker failure"));
      } else {
        await child;
      }
      const result = JSON.parse(fs.readFileSync(marker, "utf8"));
      assert.equal(fs.existsSync(result.root), false, `${phase} worker directory survived`);
      for (const endpoint of result.endpoints) {
        const url = assertFixtureEndpoint(endpoint);
        await assert.rejects(fetch(new URL("health", url), { signal: AbortSignal.timeout(1000) }),
          error => error.cause?.code === "ECONNREFUSED");
      }
      fs.rmSync(marker);
      assert.equal(fs.readFileSync(registry, "utf8"), registrySentinel);
      assert.deepEqual(fs.readdirSync(path.dirname(registry)).sort(), ["hub-token", "hub.json", "registry.json"]);
      assert.equal(fs.readFileSync(runtimePortFile, "utf8"), runtimeEndpoint);
    }
    assert.equal(hubRequests, 0);
    assert.equal(runtimeConnections, 0);
  });
} else {
  const inheritedUrl = process.env.ORCH_HUB_URL;
  const inheritedHome = os.homedir();
  const fixture = useOrchTestFixture();

  test("fixture enforces isolation before startup and owns its live services", async () => {
    const sentinel = fakeDiscovery(fixture.home, inheritedUrl);
    const projectRoot = fs.mkdtempSync(path.join(os.tmpdir(), "project-"));
    const busDir = path.join(projectRoot, ".agent-bus");
    const registryPath = path.join(projectRoot, "registry.json");

    assert.equal(os.homedir(), fixture.home);
    assert.equal(process.env.USERPROFILE, fixture.home);
    assert.equal(await resolveRuntimeEndpoint(), null);
    assert.equal(await resolveRuntimeEndpoint(fixture.childEnv()), null);
    for (const key of ["ORCH_HUB_URL", "ORCH_HUB_TOKEN", "ORCH_PROJECT_ID"]) {
      assert.equal(process.env[key], undefined);
      assert.equal(fixture.childEnv()[key], undefined);
    }
    for (const url of [productionShape, "http://127.0.0.2:4388", "http://127.0.0.1", "https://127.0.0.1:4388"]) {
      assert.throws(() => assertFixtureEndpoint(url), /fixture loopback endpoint/);
    }
    await assert.rejects(fixture.hub({ registryPath, port: 4318 }), /random loopback port/);
    await assert.rejects(fixture.hub({ registryPath: sentinel }), /default HOME registry/);
    await assert.rejects(fixture.hub({ registryPath: path.join(inheritedHome, ".pebrel-orch", "registry.json") }), /outside orchestration fixture/);
    await assert.rejects(fixture.standalone({ projectRoot, hubUrl: inheritedUrl }), /fixture sets hubUrl/);

    process.env.ORCH_HUB_URL = inheritedUrl;
    try {
      await assert.rejects(fixture.standalone({ projectRoot }), /unexpected orchestration environment/);
      await assert.rejects(fixture.hub({ registryPath }), /unexpected orchestration environment/);
      assert.equal(fixture.childEnv().ORCH_HUB_URL, undefined);
    } finally {
      delete process.env.ORCH_HUB_URL;
    }
    assert.equal(fs.existsSync(busDir), false);
    assert.equal(fs.existsSync(registryPath), false);

    fs.writeFileSync(registryPath, JSON.stringify({ daemons: [{ url: productionShape }] }));
    await assert.rejects(fixture.hub({ registryPath }), /fixture loopback endpoint/);
    assert.equal(fs.existsSync(path.join(projectRoot, "hub-token")), false);
    fs.rmSync(registryPath);

    const link = path.join(projectRoot, "linked-home");
    fs.symlinkSync(inheritedHome, link, process.platform === "win32" ? "junction" : "dir");
    await assert.rejects(fixture.hub({ registryPath: path.join(link, ".pebrel-orch", "registry.json") }), /linked path/);

    const standalone = await fixture.standalone({ projectRoot });
    const standaloneUrl = standalone.meta.url;
    await standalone.stop();
    assert.equal(fs.readFileSync(sentinel, "utf8"), registrySentinel);

    fs.writeFileSync(registryPath, JSON.stringify({
      projects: [{ id: "isolation", root: projectRoot, bus: busDir, name: "Isolation", group: "isolation-fixture" }],
      daemons: [],
    }));
    const hub = await fixture.hub({ registryPath, unified: false });
    assert.ok(hub.hubToken && hub.hubToken !== inheritedToken);
    assert.throws(() => fixture.connectedDaemon({ ...hub }, "isolation", { projectRoot }), /running Hub from this fixture/);
    assert.throws(() => fixture.connectedDaemon(hub, "wrong-project", { projectRoot }), /explicit group/);
    const daemon = await fixture.connectedDaemon(hub, "isolation", { projectRoot });
    for (let attempt = 0; attempt < 100 && !hub.registry.daemons.length; attempt++) await delay(20);
    assert.deepEqual(hub.registry.projects.map(project => project.group), ["isolation-fixture"]);
    assert.deepEqual(hub.registry.daemons.map(item => [item.project_id, item.url]), [["isolation", daemon.meta.url]]);
    assert.equal(fs.readFileSync(sentinel, "utf8"), registrySentinel);
    fs.writeFileSync(process.env.TEST_ORCH_ISOLATION_MARKER, JSON.stringify({
      root: fixture.root, endpoints: [standaloneUrl, hub.meta.url, daemon.meta.url],
    }));
    // Keep both services running so the parent's checks cover cleanup of live handles.
    if (mode === "failure") assert.fail("intentional fixture worker failure");
  });
}
