import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { validateTeam } from "./orch-hub.mjs";
import { handleProjectInit } from "./project-init.mjs";
import { linuxToWslUnc, wslDistro } from "./wsl-env.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

async function fixture(t, paneId = null) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pebrel-project-init-"));
  const registryPath = path.join(dir, "registry.json");
  const root = path.join(dir, "Sample with spaces");
  const instance = { process_id: 123, instance_generation: "project-init" };
  const pane = { id: paneId, pane_id: paneId, window_id: 1, cwd: root };
  const hub = await orchFixture.hub({ port: 0, quiet: true, registryPath, pebrelRunner: () => ({ ok: true, result: {
    ...instance, windows: paneId == null ? [] : [{ id: 1, tabs: [{ panes: [pane] }] }],
  } }) });
  fs.mkdirSync(root);
  t.after(async () => {
    await hub.stop();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  return { hub, root, registryPath, teamPath: path.join(root, ".agent-bus", "team.json"), instance, pane };
}

async function init(hub, body) {
  const response = await fetch(new URL("/api/projects/init", hub.meta.url), {
    method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
  });
  return [response.status, await response.json()];
}

test("Hub reads live templates and creates a named local team with validated overrides", async (t) => {
  const { hub, root, registryPath, teamPath } = await fixture(t);
  const git = spawnSync("git", ["init", "--quiet", root]);
  assert.equal(git.status, 0, String(git.stderr || git.error));
  fs.writeFileSync(path.join(root, ".gitignore"), "local.txt\n");
  const templates = await (await fetch(new URL("/api/templates", hub.meta.url))).json();
  assert.equal(templates.default_template, "full-dev");
  assert.ok(templates.clis.some((cli) => cli.id === "qodercli" && cli.models.length > 1));
  const lean = templates.templates.find((template) => template.id === "lean");
  assert.ok(lean.members.some((member) => member.id === "helper"));

  const [status, result] = await init(hub, { root, name: "Project API", group: "Ops", template: "lean", members: [
    { id: "helper", cli: "pi", model: "custom/provider-model", effort: "high", mode: "auto", on_leave: true },
  ] });
  assert.equal(status, 201, JSON.stringify(result));
  assert.equal(result.project.runtime, "local");
  assert.equal(result.project.name, "Project API");
  assert.equal(result.project.group, "Ops");
  assert.equal(result.project.members_total, lean.members.length);
  assert.equal(result.start, undefined);
  const team = JSON.parse(fs.readFileSync(teamPath, "utf8"));
  assert.equal(team.approval_mode, "auto-safe");
  assert.equal(team.members.length, lean.members.length);
  assert.deepEqual(Object.fromEntries(["cli", "model", "effort", "mode", "on_leave"].map((key) =>
    [key, team.members.find(({ id }) => id === "helper")[key]])), {
    cli: "pi", model: "custom/provider-model", effort: "high", mode: "auto", on_leave: true,
  });
  assert.equal(fs.readFileSync(path.join(root, ".gitignore"), "utf8"), "local.txt\n");
  assert.match(fs.readFileSync(path.join(root, ".git", "info", "exclude"), "utf8"), /^\.agent-bus\/$/m);
  const registry = JSON.parse(fs.readFileSync(registryPath, "utf8"));
  assert.equal(registry.projects[0].id, result.project.id);
});

test("registering an existing team is idempotent and preserves its roster bytes", async (t) => {
  const { hub, root, teamPath } = await fixture(t);
  const custom = '\ufeff{"team_name":"Existing","group":"Original","members":[{"id":"solo","role":"Lead","cli":"pi"}]}\n';
  fs.mkdirSync(path.dirname(teamPath));
  fs.writeFileSync(teamPath, custom);
  const first = await init(hub, { root, template: "full-dev", group: "Ignore for existing" });
  const second = await init(hub, { root, template: "lean" });
  assert.deepEqual(first.slice(0, 1), [200]);
  assert.deepEqual(second.slice(0, 1), [200]);
  assert.equal(first[1].created, true);
  assert.equal(first[1].team_initialized, false);
  assert.equal(second[1].created, false);
  assert.equal(second[1].project.id, first[1].project.id);
  assert.equal(first[1].project.group, "Original");
  assert.equal(fs.readFileSync(teamPath, "utf8"), custom);
});

test("invalid roots, templates and overrides leave the project untouched", async (t) => {
  const { hub, root, teamPath } = await fixture(t);
  for (const [body, error] of [
    [{ root: "relative/project" }, "invalid_root"],
    [{ root: path.join(root, "missing") }, "invalid_root"],
    [{ root, template: "__proto__" }, "unknown_template"],
    [{ root, start_now: "true" }, "invalid_request"],
    [{ root, coordinator_pane_id: 0 }, "invalid_request"],
    [{ root, members: [{ id: "dev", on_leave: "yes" }] }, "invalid_members"],
    [{ root, members: [{ id: "dev", mode: "bogus" }] }, "invalid_team"],
    [{ root, members: [{ id: "dev", cli: "no-such-cli" }] }, "invalid_members"],
  ]) {
    const [status, result] = await init(hub, body);
    assert.equal(status, 400, JSON.stringify(result));
    assert.equal(result.error, error);
  }
  const wrongType = await fetch(new URL("/api/projects/init", hub.meta.url), {
    method: "POST", headers: { "Content-Type": "text/plain" }, body: JSON.stringify({ root }),
  });
  assert.equal(wrongType.status, 415);
  assert.equal((await wrongType.json()).error, "expected_json");
  assert.equal(fs.existsSync(path.dirname(teamPath)), false);
  fs.mkdirSync(path.dirname(teamPath));
  fs.writeFileSync(teamPath, "broken");
  const [status, result] = await init(hub, { root });
  assert.equal(status, 409);
  assert.equal(result.error, "team_conflict");
  assert.equal(fs.readFileSync(teamPath, "utf8"), "broken");
});

test("WSL UNC roots retain the distro and store a guest-side project path", { skip: !wslDistro() }, async (t) => {
  const { hub, root, teamPath } = await fixture(t);
  const distro = wslDistro();
  const [status, result] = await init(hub, { root: linuxToWslUnc(root, distro) });
  assert.equal(status, 201, JSON.stringify(result));
  assert.equal(result.project.runtime, "wsl");
  assert.equal(result.project.wsl_distro, distro);
  assert.equal(result.project.root, linuxToWslUnc(root, distro));
  assert.equal(JSON.parse(fs.readFileSync(teamPath, "utf8")).project, root);
  const mismatch = await init(hub, { root: linuxToWslUnc(root, distro), wsl_distro: "wrong" });
  assert.equal(mismatch[0], 400);
  assert.equal(mismatch[1].error, "invalid_wsl_distro");
});

test("start_now binds the explicit coordinator after an idempotent init", async (t) => {
  const { hub, root, teamPath, instance, pane } = await fixture(t, 42);
  const [status, project] = await init(hub, { root, group: "project-init-fixture", template: "lean", members: [{ id: "helper", on_leave: true }] });
  assert.equal(status, 201);
  const daemon = await orchFixture.connectedDaemon(hub, project.project.id, { busDir: path.dirname(teamPath), projectRoot: root, port: 0,
    enablePebrel: false,
    pebrelListFn: () => ({ ok: true, result: { ...instance, panes: [pane] } }) });
  try {
    const [status, response] = await init(hub, { root, start_now: true, coordinator_pane_id: 42 });
    assert.equal(status, 200, JSON.stringify(response));
    assert.equal(response.start.ok, true, JSON.stringify(response.start));
    assert.deepEqual(response.start.coordinator, { bound: true, pane_id: 42, spawned: false });
    assert.equal(response.start.members.find(({ id }) => id === "helper").skipped, "on_leave");
    assert.equal(daemon.store.getMember("lead").pane_id, 42);
  } finally {
    await daemon.stop();
  }
});

test("a registry failure rolls back the new roster, bus and Git exclusion", async (t) => {
  const { root, teamPath } = await fixture(t);
  assert.equal(spawnSync("git", ["init", "--quiet", root]).status, 0);
  const exclude = path.join(root, ".git", "info", "exclude");
  const before = fs.readFileSync(exclude);
  const registry = { projects: [], ignored_roots: [root] };
  const result = handleProjectInit({ root }, {
    registry, saveRegistry() { throw new Error("fixture write failure"); }, samePathKey: (a, b) => a === b,
    uniqueProjectId: () => "fixture", slugify: (s) => s, validateTeam,
  });
  assert.equal(result.status, 500);
  assert.deepEqual(registry, { projects: [], ignored_roots: [root] });
  assert.equal(fs.existsSync(path.dirname(teamPath)), false);
  assert.deepEqual(fs.readFileSync(exclude), before);
});
