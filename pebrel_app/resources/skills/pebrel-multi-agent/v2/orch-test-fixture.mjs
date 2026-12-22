import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { after } from "node:test";
import { startDaemon } from "./orch-daemon.mjs";
import { startHub } from "./orch-hub.mjs";

const discoveryKeys = [
  /^ORCH_(?:HUB(?:_|$)|DAEMON_|REGISTRY$|PROJECT_|BUS(?:_|$)|MEMBER_|COORDINATOR_|APPROVER_|TEAM_SPAWN_|WSL_(?:HOST|TEAM_SCRIPT)|PI_RPC_CLI$|RUNTIME$)/i,
  /^PEBREL_(?:RUNTIME_|CLI(?:_|$)|CONFIG_DIR$|ORCH_HUB_DIR$|BIN_DIR$|WSL_(?:BIN_DIR|NODE)$|PANE_ID$|RPC_OK$)/i,
  /^(?:NEBULA_(?:CLI|CONFIG_DIR|PANE_REMOTE)|WSLENV)$/i,
];
const host = "127.0.0.1";
const emptyRuntime = () => ({ ok: true, result: { panes: [], windows: [] } });

export function assertFixtureEndpoint(value) {
  const url = new URL(value);
  assert.ok(url.protocol === "http:" && url.hostname === host &&
    Number(url.port) >= 1024 && url.port !== "4318" && !url.username && !url.password &&
    !url.search && !url.hash, "expected a fixture loopback endpoint");
  return url;
}

function within(root, target) {
  const relative = path.relative(root, target);
  return relative !== ".." && !relative.startsWith(`..${path.sep}`) && !path.isAbsolute(relative);
}

// One fixture per node:test worker. Install before the first test creates a project
// or launches a child, so both in-process discovery and inherited env are isolated.
export function useOrchTestFixture() {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "orch-test-")));
  const home = path.join(root, "home");
  const temp = path.join(root, "tmp");
  const discovery = path.join(root, "discovery");
  for (const dir of [home, temp, discovery]) fs.mkdirSync(dir);

  function assertPath(value) {
    assert.ok(typeof value === "string" && path.isAbsolute(value), "expected an absolute fixture path");
    const target = path.resolve(value);
    assert.ok(within(root, target), `path outside orchestration fixture: ${target}`);
    // Check ancestors before their children, including dangling symlinks and junctions.
    let current = root;
    for (const segment of path.relative(root, target).split(path.sep).filter(Boolean)) {
      current = path.join(current, segment);
      const entry = fs.lstatSync(current, { throwIfNoEntry: false });
      assert.ok(!entry?.isSymbolicLink(), `linked path in orchestration fixture: ${current}`);
    }
    return target;
  }

  function isolatedEnv(userDir) {
    const drive = path.parse(userDir).root;
    return {
      HOME: userDir, USERPROFILE: userDir,
      HOMEDRIVE: process.platform === "win32" ? drive.slice(0, 2) : "",
      HOMEPATH: process.platform === "win32" ? userDir.slice(2) : userDir,
      APPDATA: path.join(userDir, "AppData", "Roaming"),
      LOCALAPPDATA: path.join(userDir, "AppData", "Local"),
      XDG_CONFIG_HOME: path.join(userDir, ".config"),
      XDG_DATA_HOME: path.join(userDir, ".local", "share"),
      XDG_CACHE_HOME: path.join(userDir, ".cache"),
      XDG_STATE_HOME: path.join(userDir, ".local", "state"),
      XDG_RUNTIME_DIR: path.join(userDir, ".runtime"),
      TMPDIR: temp, TEMP: temp, TMP: temp,
      ORCH_HUB_DISCOVERY: "0",
      ORCH_HUB_DIR: discovery,
      ORCH_REGISTRY: path.join(discovery, "registry.json"),
      PEBREL_CONFIG_DIR: path.join(userDir, ".config", "pebrel"),
      PEBREL_RUNTIME_PORT_FILE: path.join(discovery, "unused-runtime.port"),
      PEBREL_RUNTIME_ENDPOINT: "disabled",
      PEBREL_CLI: path.join(root, "unavailable-pebrel"),
    };
  }

  const fixedEnv = isolatedEnv(home);
  const managed = key => Object.hasOwn(fixedEnv, key.toUpperCase()) || discoveryKeys.some(pattern => pattern.test(key));
  const savedEnv = Object.fromEntries(Object.entries(process.env).filter(([key]) => managed(key)));
  for (const key of Object.keys(savedEnv)) delete process.env[key];
  Object.assign(process.env, fixedEnv);

  function assertEnvironment() {
    assert.equal(os.homedir(), home);
    for (const [key, value] of Object.entries(fixedEnv)) assert.equal(process.env[key], value, key);
    for (const key of Object.keys(process.env)) {
      assert.ok(!managed(key) || Object.hasOwn(fixedEnv, key.toUpperCase()), `unexpected orchestration environment: ${key}`);
    }
    for (const dir of [home, temp, discovery]) assertPath(dir);
  }

  function childEnv({ home: userDir = home } = {}) {
    const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !managed(key)));
    return { ...env, ...isolatedEnv(assertPath(userDir)) };
  }

  const active = new Set();
  const hubs = new WeakMap();
  const lastHubOrigin = new Map();
  function own(service) {
    const stop = service.stop.bind(service);
    let stopping;
    service.stop = (...args) => stopping ??= stop(...args).finally(() => active.delete(service));
    active.add(service);
    return service;
  }

  after(async () => {
    try {
      const errors = [];
      for (const service of [...active].reverse()) {
        await service.stop().catch(error => errors.push(error));
      }
      if (errors.length) throw new AggregateError(errors, "orchestration fixture cleanup failed");
    } finally {
      // Restore the worker's environment after all in-process services are down.
      for (const key of Object.keys(process.env).filter(managed)) delete process.env[key];
      Object.assign(process.env, savedEnv);
      fs.rmSync(root, { recursive: true, force: true, maxRetries: 6 });
    }
  });

  async function daemon(options, connection) {
    assertEnvironment();
    for (const key of ["hubUrl", "hubToken", "hubProjectId", "hubDir", "hubMetaDir", "pebrelRuntimeClient"]) {
      assert.ok(!Object.hasOwn(options, key), `fixture sets ${key}`);
    }
    assert.ok((options.port ?? 0) === 0 && (options.host ?? host) === host, "daemon must bind a random loopback port");
    const projectRoot = assertPath(options.projectRoot);
    const busDir = assertPath(options.busDir ?? path.join(projectRoot, ".agent-bus"));
    for (const file of ["state.sqlite", "state.sqlite-wal", "state.sqlite-shm", "daemon.json"]) {
      assertPath(path.join(busDir, "v2", file));
    }
    if (options.mount) {
      assert.ok(!connection, "a mounted daemon cannot register separately");
      assertFixtureEndpoint(options.mount.url);
      if (options.mount.runtimeHostDir) assertPath(options.mount.runtimeHostDir);
    }
    const enablePebrel = options.enablePebrel ?? Boolean(options.pebrelListFn);
    const service = own(await startDaemon({
      ...(enablePebrel ? { pebrelListFn: emptyRuntime } : {}),
      ...options, projectRoot, busDir, enablePebrel, host, port: 0,
      hubUrl: null, hubToken: null, hubProjectId: null, hubDir: discovery,
      ...connection,
    }));
    assertFixtureEndpoint(service.meta.url);
    return service;
  }

  async function hub({ registryPath, mockServers = [], ...options }) {
    assertEnvironment();
    assert.ok((options.port ?? 0) === 0 && (options.host ?? host) === host, "Hub must bind a random loopback port");
    const registry = assertPath(registryPath);
    assert.ok(!within(home, registry), "the default HOME registry is reserved for discovery tests");
    for (const entry of ["hub.json", "hub-token", "pane-owners", "wsl-daemons"]) {
      assertPath(path.join(path.dirname(registry), entry));
    }
    if (fs.existsSync(registry)) {
      const seed = JSON.parse(fs.readFileSync(registry, "utf8"));
      for (const project of seed.projects ?? []) {
        assertPath(project.root);
        assertPath(project.bus);
        for (const dir of project.roots ?? []) assertPath(dir);
      }
      for (const entry of seed.daemons ?? []) {
        if (!entry.url) continue;
        const url = assertFixtureEndpoint(entry.url);
        const project = seed.projects?.find(project => project.id === entry.project_id);
        if (project?.control_plane === "mounted" && url.origin === lastHubOrigin.get(registry)) continue;
        assert.ok(mockServers.some(server => {
          const address = server.address();
          return address?.address === host && address.port === Number(url.port);
        }), "seeded daemon must use a running fixture server");
      }
    }
    assert.ok(!options.projectOptions?.pebrelRuntimeClient, "Hub fixture uses a fake Runtime");
    const service = own(await startHub({
      quiet: true, pebrelRunner: emptyRuntime, ...options, registryPath: registry, host, port: 0,
      projectOptions: { enablePebrel: true, pebrelListFn: emptyRuntime, ...options.projectOptions },
    }));
    lastHubOrigin.set(registry, assertFixtureEndpoint(service.meta.url).origin);
    hubs.set(service, { url: service.meta.url, token: service.hubToken });
    return service;
  }

  function connectedDaemon(service, projectId, options) {
    const endpoint = hubs.get(service);
    assert.ok(endpoint && service.server.listening, "expected a running Hub from this fixture");
    assert.equal(service.meta.url, endpoint.url);
    assert.equal(service.hubToken, endpoint.token);
    assertFixtureEndpoint(endpoint.url);
    const project = service.registry.projects.find(entry => entry.id === projectId);
    assert.ok(project?.group, "register the fixture project with an explicit group before starting its daemon");
    assert.equal(assertPath(options.projectRoot), assertPath(project.root));
    // A test may deliberately use a separate bus for a legacy daemon.
    return daemon(options, { hubUrl: endpoint.url, hubToken: endpoint.token, hubProjectId: projectId, group: project.group });
  }

  return { root, home, assertPath, childEnv, standalone: options => daemon(options), hub, connectedDaemon };
}
