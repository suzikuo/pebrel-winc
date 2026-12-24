import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFile, spawnSync } from "node:child_process";
import { promisify } from "node:util";
import { fileURLToPath, pathToFileURL } from "node:url";
import { buildMemberArgs, getTuiCommand, hasNativeHooks, isTuiReady, loadCatalog, prepareWorkerAgent, validateCatalog } from "../scripts/cli-catalog.mjs";
import { resolveTeamRole } from "./team.mjs";
import { APPROVAL_MODES, effectiveOrchConfig, loadOrchConfig, queryOrchConfig } from "./orch-config.mjs";
import { isEnhancedSafeReadonlyChain, ResidentApprover } from "./approver.mjs";
import { writeMcpConfigFile } from "./orch.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";
import { formatHubErrorReason, logHubError, PROXY_SESSION_MAINTENANCE_TIMEOUT_MS, proxyTimeoutMs } from "./orch-hub.mjs";
import { contextLimit } from "./headless-guard.mjs";
import { localOverview } from "./local-overview.mjs";

const orchFixture = useOrchTestFixture();

const orch = fileURLToPath(new URL("./orch.mjs", import.meta.url));
const repo = fileURLToPath(new URL("../", import.meta.url));

function fixture(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pebrel-config-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true, maxRetries: 6 }));
  return dir;
}

function writeJson(dir, name, data) {
  fs.writeFileSync(path.join(dir, name), JSON.stringify(data));
}

test("a catalog entry alone controls argv, native hooks, TUI recognition and actions", () => {
  const catalog = loadCatalog();
  catalog.clis.example = {
    aliases: ["sample"],
    flags: { model: "--engine", prompt_interactive: "--prompt" },
    mcp: { config_flag: "--servers" },
    hooks: { native: true },
    tui: { clear: "/fresh", exit: "/leave", ready_pattern: "^ready!$" },
    worker_guardrails: { deny_flag: "--omit-tools", deny_format: "comma", tools: ["ask"], prompt_flag: "--instructions" },
  };
  try {
    assert.equal(validateCatalog(catalog).ok, true);
    assert.equal(getTuiCommand(" SAMPLE ", "clear"), "/fresh");
    assert.equal(hasNativeHooks("sample"), true);
    assert.equal(isTuiReady("sample", "ready!"), true);
    assert.equal(isTuiReady("sample", "Permission Required\nready!"), false);
    const argv = buildMemberArgs({ id: "pm", cli: "sample", model: "medium" }, { prompt: "go", mcpConfig: "config.json" });
    assert.deepEqual(argv, ["example", "--engine", "medium", "--omit-tools", "ask", "--instructions", catalog.worker_guardrails.prompt, "--servers", "config.json", "--prompt", "go"]);
    catalog.clis.example.tui.ready_pattern = "[";
    assert.match(validateCatalog(catalog).errors.join("\n"), /example: tui\.ready_pattern/);
  } finally {
    delete catalog.clis.example;
  }
});

test("question restrictions follow the effective CLI and exempt only lead", () => {
  const tool = "AskUserQuestion";
  for (const [cli, flag] of [["qodercli", "--disallowed-tools"], ["pi", "--exclude-tools"], ["claude", "--disallowedTools"]]) {
    const options = { platform: "linux", prompt: "hello" };
    const worker = buildMemberArgs({ id: "pm", is_coordinator: true, cli }, options);
    assert.match(worker[worker.indexOf(flag) + 1], new RegExp(tool));
    assert.match(worker[worker.indexOf("--append-system-prompt") + 1], /team_ask.*workflow owner/);
    assert.equal(worker.at(-1), "hello");
    const lead = buildMemberArgs({ id: "lead", cli }, options);
    assert.ok(!lead.includes(flag) && !lead.includes("--append-system-prompt"));
  }
  const team = { members: [{ id: "dev", cli: "pi", fallbacks: [{ cli: "qoder" }] }] };
  const fallback = resolveTeamRole(team, "dev", 0, { platform: "linux" });
  assert.ok(fallback.argv.includes("--disallowed-tools") && !fallback.argv.includes("--exclude-tools"));
  const wrapped = buildMemberArgs({ id: "dev", cli: "pi" }, { platform: "win32", mcpConfig: "C:\\space here\\mcp.mjs", prompt: "Apple's test" });
  assert.equal(wrapped[0], "powershell.exe");
  assert.match(wrapped.at(-1), /--extension.*space here.*--.*Apple''s test/);
});

test("custom agent profile omits question tools, is reusable and skips lead", (t) => {
  const home = fixture(t);
  const file = prepareWorkerAgent("antigravity", "dev", home);
  assert.equal(prepareWorkerAgent("agy", "dev", home), file);
  assert.equal(prepareWorkerAgent("agy", "lead", home), null);
  const argv = buildMemberArgs({ id: "dev", cli: "agy" });
  assert.deepEqual(argv, ["agy", "--agent", path.basename(path.dirname(file))]);
  const text = fs.readFileSync(file, "utf8");
  const tools = JSON.parse(text.match(/^tools: (.*)$/m)[1]);
  if (process.platform === "linux" && process.env.WSL_DISTRO_NAME) {
    assert.deepEqual(tools, loadCatalog().clis.agy.worker_guardrails.wsl_allowed_tools);
  } else {
    assert.deepEqual(tools, loadCatalog().clis.agy.worker_guardrails.allowed_tools);
  }
  assert.ok(!tools.includes("ask_question"));
  assert.match(text, /team_ask.*workflow owner/);
  assert.deepEqual(buildMemberArgs({ id: "lead", cli: "agy" }), ["agy"]);
});

test("extension registers an instance-scoped MCP bridge without daemon credentials", async (t) => {
  const dir = fixture(t);
  const file = writeMcpConfigFile(dir, "dev", { transport: "stdio", registration: "extension" });
  const register = (await import(pathToFileURL(file))).default;
  register({ registerMcpServer(name, cfg) {
    assert.equal(name, "pebrel-orch-dev");
    assert.equal(cfg.exposure, "direct");
    assert.deepEqual(cfg.args.slice(-4), ["--bus", dir, "--member", "dev"]);
    assert.equal(cfg.headers, undefined);
  } });
});

test("project and legacy team policy layer under environment and launch overrides", (t) => {
  const dir = fixture(t);
  writeJson(dir, "policy.json", {
    schema_version: 1,
    approval_mode: "manual",
    approval: { escalation_timeout_sec: 21 },
    approval_layers: { readonly_commands: ["git"], llm_cache_ms: 4000 },
    session_reset: { cross_run: false, on_expiry: false, cache_ttl_ms: 90 },
    keepalive: { enabled: false, max_count: 7 },
  });
  writeJson(dir, "team.json", { approval_mode: "smart", approval_policy: { unattended: true }, keepalive: { max_count: 4 }, other: "legacy" });
  const config = loadOrchConfig(dir);
  assert.deepEqual(config.errors, []);
  const effective = effectiveOrchConfig(config, { keepaliveEnabled: false, cacheTtlMs: 123 }, { ORCH_KEEPALIVE: "on", ORCH_APPROVAL_MODE: "manual" });
  assert.equal(effective.mode, "manual");
  assert.equal(effective.mode_source, "env");
  assert.equal(effective.approval.unattended_mode, true);
  assert.equal(effective.approval.escalation_timeout_sec, 21);
  assert.equal(effective.keepalive.max_count, 4);
  assert.equal(effective.keepalive.enabled, false);
  assert.equal(effective.session_reset.cache_ttl_ms, 123);
  assert.equal(config.team.other, "legacy");
  assert.equal(isEnhancedSafeReadonlyChain("ls", [], effective.approval_layers), false);
  assert.equal(isEnhancedSafeReadonlyChain("git status", [], effective.approval_layers), true);
  assert.equal(effective.session_reset.cross_run, false);
});

test("invalid strategy reports the field and preserves valid sibling settings", (t) => {
  const dir = fixture(t);
  writeJson(dir, "policy.json", {
    approval: { extra_redline_patterns: ["["] },
    temporary_workers: { max_concurrent: 0 },
    keepalive: { interval_ms: 50, max_count: 7 },
    approval_layers: { readonly_commands: ["unknown-head"] },
  });
  writeJson(dir, "team.json", { members: [{ id: "dev", role: "dev", cli: "qoder", model: "dfmodel" }, { id: "temp-dev-1", role: "dev", cli: "qodercli", model: "DeepSeek-Flash" }] });
  const loaded = loadOrchConfig(dir);
  assert.equal(loaded.keepalive.max_count, 7);
  const checked = queryOrchConfig(dir, "validate");
  assert.equal(checked.ok, false);
  const paths = checked.errors.map((error) => error.path);
  for (const field of ["policy.json.approval.extra_redline_patterns[0]", "policy.json.keepalive.interval_ms", "temporary_workers.max_concurrent", "policy.json.approval_layers.readonly_commands"]) assert.ok(paths.includes(field), field);
  assert.ok(!paths.some((field) => field.endsWith(".model")));
  const cli = spawnSync(process.execPath, [orch, "config", "validate", "--offline", "--bus", dir], { encoding: "utf8", cwd: repo });
  assert.equal(cli.status, 1, cli.stderr);
  assert.deepEqual(JSON.parse(cli.stdout).errors, checked.errors);
});

test("temporary worker model tier check is opt-in via policy.json", (t) => {
  const dir = fixture(t);
  writeJson(dir, "team.json", {
    members: [
      { id: "dev", role: "dev", cli: "pi", model: "group/workbuddy" },
      { id: "temp-dev", role: "dev", cli: "pi", model: "magpie/codex/gpt-6.2-sol" },
    ],
  });
  assert.deepEqual(loadOrchConfig(dir).errors, []);

  writeJson(dir, "policy.json", { temporary_workers: { same_model_tier: true } });
  const strict = loadOrchConfig(dir);
  assert.equal(strict.errors.length, 1);
  assert.equal(strict.errors[0].path, "members.temp-dev.model");
});

test("CLI and MCP see live effective configuration including hot approval updates", async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pebrel-live-config-"));
  let daemon;
  t.after(async () => {
    await daemon?.stop();
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 6 });
  });
  writeJson(dir, "policy.json", { keepalive: { enabled: false, max_count: 7 }, approval_mode: "manual" });
  writeJson(dir, "team.json", { members: [
    { id: "qa", role: "qa", cli: "pi", effort: "max" },
    { id: "designer", role: "designer", cli: "antigravity", mode: "accept-edits" },
  ] });
  daemon = await orchFixture.standalone({ busDir: dir, projectRoot: dir, enablePebrel: false, cacheTtlMs: 1234 });
  const meta = JSON.parse(fs.readFileSync(path.join(dir, "v2", "daemon.json"), "utf8"));
  const headers = { authorization: `Bearer ${meta.token}`, "content-type": "application/json" };
  async function request(endpoint, body = null, method = body ? "POST" : "GET") {
    const response = await fetch(`${meta.url}${endpoint}`, { headers, method, body: body ? JSON.stringify(body) : null });
    assert.equal(response.ok, true);
    return response.json();
  }
  daemon.store.upsertMember({ id: 'lead', role: 'CEO', is_coordinator: true, pane_id: 19 });
  const leadAsk = await request('/hook/pre-tool-use', { pane_id: 19, command: 'echo review' });
  assert.equal(leadAsk.decision, 'ask');
  assert.ok(leadAsk.approval_id);
  await request("/approval/config", { mode: "auto-safe", policy: { audit_file_mirror: false } }, "PUT");
  const call = (name, args) => request("/mcp?member=dev", { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } });
  const direct = await request("/config/show?cli=qoder");
  assert.equal(direct.effective.mode_source, "hot");
  assert.equal(direct.effective.approval.audit_file_mirror, false);
  assert.equal(direct.effective.keepalive.max_count, 7);
  assert.equal(direct.effective.session_reset.cache_ttl_ms, 1234);
  assert.deepEqual(JSON.parse((await call("config_show", { cli: "qoder" })).result.content[0].text), direct);
  const cli = await promisify(execFile)(process.execPath, [orch, "config", "show", "--bus", dir, "--cli", "qoder"],
    { env: orchFixture.childEnv() });
  assert.deepEqual(JSON.parse(cli.stdout), direct);
  assert.equal(JSON.parse((await call("config_validate", {})).result.content[0].text).ok, true);

  // Explicit auto-all hot update & stats check (never default).
  const hotAll = await request("/approval/config", { mode: "auto-all" }, "PUT");
  assert.equal(hotAll.mode, "auto-all");
  const allowed = await request('/hook/pre-tool-use', { pane_id: 19, command: 'rm -rf ../out' });
  assert.equal(allowed.decision, 'allow');
  assert.ok(daemon.store.listAudit(50).some(row => row.actor === 'hook:L2-auto-all' && row.target === 'lead'));
  const saved = JSON.parse(fs.readFileSync(path.join(dir, "team.json"), "utf8"));
  assert.equal(saved.members.length, 2);
  assert.equal(saved.approval_mode, "auto-all");
  assert.equal(saved.approval_policy.audit_file_mirror, false);
  await daemon.stop();
  daemon = await orchFixture.standalone({ busDir: dir, projectRoot: dir, enablePebrel: false });
  const restarted = await (await fetch(`${daemon.meta.url}/approval/config`, {
    headers: { authorization: `Bearer ${daemon.meta.token}` },
  })).json();
  assert.equal(restarted.mode_source, "team.json");
  assert.equal(restarted.mode, "auto-all");
  assert.equal(restarted.policy.audit_file_mirror, false);
  fs.writeFileSync(path.join(dir, "team.json"), "{broken");
  const refused = await fetch(`${daemon.meta.url}/approval/config`, {
    method: "PUT", headers: { authorization: `Bearer ${daemon.meta.token}`, "content-type": "application/json" },
    body: JSON.stringify({ mode: "smart" }),
  });
  assert.equal((await refused.json()).error, "team_write_failed");
  assert.equal(fs.readFileSync(path.join(dir, "team.json"), "utf8"), "{broken");
});

test("auto-all is opt-in and keeps system redlines and memory ownership", async (t) => {
  const dir = fixture(t);
  const defCfg = loadOrchConfig(dir);
  assert.equal(defCfg.approvalMode, "auto-safe");
  assert.deepEqual([...APPROVAL_MODES].sort(), ["auto-all", "auto-safe", "manual", "smart"]);

  writeJson(dir, "policy.json", { schema_version: 1, approval_mode: "auto-all" });
  const loaded = loadOrchConfig(dir);
  assert.deepEqual(loaded.errors, []);
  assert.equal(loaded.approvalMode, "auto-all");

  const approver = new ResidentApprover({ busDir: dir, mode: "auto-all", allowedRoots: [dir] });
  assert.equal((await approver.evaluate({ member_id: 'lead', kind: 'read', target_path: '/home/user/.ssh/id_rsa' })).redline_id, 'R3');
  const redlinePass = await approver.evaluate({
    member_id: "dev",
    kind: "command",
    command: "git push --force origin main",
    worktree: dir,
  });
  assert.equal(redlinePass.decision, "escalate");
  assert.equal(redlinePass.layer, "L2-redline");
  assert.equal(redlinePass.hard_deny, true);

  const memPass = await approver.evaluate({
    member_id: "dev",
    kind: "file_write",
    target_path: path.join(dir, "memory", "MEMORY.md"),
    member_approve: "off",
  });
  assert.equal(memPass.decision, "escalate");
  assert.equal(memPass.rule, "memory-skeleton-protected");
  assert.equal(approver.getConfig().stats.allowed_auto_all, 0);
});

// ---------------- lead_stale_reset_hours config + #12 hub error stderr ----------------

test("lead_stale_reset_hours accepts null and positive numbers up to 720 and rejects invalid values", (t) => {
  const dir = fixture(t);
  for (const valid of [null, 0.5, 8, 12, 720]) {
    writeJson(dir, "policy.json", { session_reset: { lead_stale_reset_hours: valid } });
    const loaded = loadOrchConfig(dir);
    assert.deepEqual(loaded.errors, [], JSON.stringify(valid));
    assert.equal(loaded.sessionReset.lead_stale_reset_hours, valid);
    const shown = queryOrchConfig(dir, "show");
    assert.equal(shown.ok, true);
    assert.equal(shown.effective.session_reset.lead_stale_reset_hours, valid);
    assert.equal(queryOrchConfig(dir, "validate").ok, true);
  }
  for (const invalid of [0, -1, -0.5, "8", 720.5, true, [], {}]) {
    writeJson(dir, "policy.json", { session_reset: { lead_stale_reset_hours: invalid } });
    const loaded = loadOrchConfig(dir);
    assert.ok(loaded.errors.some((error) => error.path === "policy.json.session_reset.lead_stale_reset_hours"),
      `expected rejection for ${JSON.stringify(invalid)}`);
    assert.equal(loaded.sessionReset.lead_stale_reset_hours, null, "invalid value falls back to safe null default");
    assert.equal(queryOrchConfig(dir, "validate").ok, false);
  }
});

function captureStderr(fn) {
  const chunks = [];
  const original = process.stderr.write;
  process.stderr.write = (chunk, encoding, callback) => {
    chunks.push(Buffer.isBuffer(chunk) ? chunk.toString("utf8") : String(chunk));
    if (typeof encoding === "function") encoding();
    else if (typeof callback === "function") callback();
    return true;
  };
  return Promise.resolve().then(fn).finally(() => { process.stderr.write = original; })
    .then(value => ({ value, text: chunks.join("") }));
}

test("logHubError and formatHubErrorReason emit one redacted line with bounded errors summary", async () => {
  const secretToken = "TokLiveSuperSecret98765";
  const secretAuth = "AuthBearerSecret45678";
  const secretCookie = "CookieSessionSecret1122";
  const err = Object.assign(new Error(
    `connect failed Authorization: Bearer ${secretAuth} token=${secretToken} Cookie: ${secretCookie}`,
  ), {
    code: "WSL_HOST_FAILED",
    errors: [{ path: "policy.session_reset", message: `secret=${secretToken}` }, "y".repeat(1200)],
  });
  const captured = await captureStderr(() => {
    logHubError("mount_wsl_failed", "proj-redact", err, { token: secretToken, status: 502 });
    logHubError("mount_wsl_failed", "proj-redact", err); // deduped
  });
  assert.equal(captured.text.endsWith("\n"), true);
  const lines = captured.text.trim().split("\n");
  assert.equal(lines.length, 1);
  const row = JSON.parse(lines[0]);
  assert.equal(new Date(row.ts).toISOString(), row.ts);
  assert.equal(row.event, "mount_wsl_failed");
  assert.equal(row.project_id, "proj-redact");
  assert.equal(row.code, "WSL_HOST_FAILED");
  assert.ok(row.errors.length <= 500);
  for (const secret of [secretToken, secretAuth, secretCookie]) assert.ok(!captured.text.includes(secret), secret);
  assert.equal(formatHubErrorReason({ code: "E_CODE", message: "boom" }), "E_CODE: boom");
  assert.equal(formatHubErrorReason({ code: "boom", message: "boom" }), "boom");
  assert.equal(formatHubErrorReason({ message: "boom" }), "boom");
});

test("mount/local, mount/wsl, stop and config_invalid failures log structured redacted stderr with matching reasons", async (t) => {
  const dir = fixture(t);
  const registryPath = path.join(dir, "registry.json");
  const projects = [];
  const makeProject = (id, extra = {}) => {
    const root = path.join(dir, id);
    const bus = path.join(root, ".agent-bus");
    fs.mkdirSync(bus, { recursive: true });
    writeJson(bus, "team.json", { team_name: id, members: [{ id: "lead", role: "CEO", cli: "pi", pane_id: null }] });
    const project = { id, name: id, root, bus, group: id, roots: [root], ...extra };
    projects.push(project);
    return project;
  };
  const localBroken = makeProject("broken-local");
  writeJson(localBroken.bus, "policy.json", { session_reset: { lead_stale_reset_hours: 0 } });
  const wslBroken = makeProject("broken-wsl", { runtime: "wsl", wsl: { distro: "Mock", linux_root: "/guest" } });
  fs.writeFileSync(registryPath, JSON.stringify({ version: 1, projects, daemons: [] }));

  const secretInDetail = "DetailSecretToken778899";
  const fakeWslHosts = {
    async mount() {
      throw Object.assign(new Error("wsl mount transport failed"), {
        code: "WSL_HOST_FAILED",
        errors: [{ path: "wsl.bus", message: `authorization=${secretInDetail}` }],
      });
    },
    async unmount() {
      throw Object.assign(new Error("wsl unmount transport failed"), { code: "WSL_UNMOUNT_FAILED" });
    },
  };
  const hub = await orchFixture.hub({
    registryPath,
    unified: true,
    wslHosts: fakeWslHosts,
    projectOptions: { enablePebrel: false },
  });
  t.after(async () => { await hub.stop(); });

  const captured = await captureStderr(async () => {
    const post = (id, action, body) => fetch(`${hub.meta.url}/api/projects/${id}/${action}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body ?? {}),
    });
    const localMount = await post("broken-local", "mount");
    const wslMount = await post("broken-wsl", "mount");
    const wslUnmount = await post("broken-wsl", "unmount");
    const invalidTeam = await fetch(`${hub.meta.url}/api/projects/${localBroken.id}/team`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ members: [] }),
    });
    return {
      statuses: [localMount.status, wslMount.status, wslUnmount.status, invalidTeam.status],
      localBody: await localMount.json(),
      wslBody: await wslMount.json(),
    };
  });
  const [localStatus, wslStatus, stopStatus, teamStatus] = captured.value.statuses;
  assert.equal(localStatus, 422);
  assert.equal(wslStatus, 502);
  assert.equal(stopStatus, 502);
  assert.equal(teamStatus, 400);
  assert.equal(captured.value.localBody?.error, "invalid_project_config");
  assert.ok(captured.value.wslBody.error);

  const rows = captured.text.trim().split("\n").filter(Boolean).map((line) => JSON.parse(line));
  for (const row of rows) {
    assert.match(row.ts, /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/);
    assert.equal(typeof row.project_id, "string");
    assert.equal(typeof row.code, "string");
    assert.equal(typeof row.message, "string");
  }
  const find = (event, projectId) => rows.find((row) => row.event === event && row.project_id === projectId);
  const localRow = find("mount_local_failed", "broken-local");
  assert.ok(localRow, captured.text);
  assert.equal(localRow.code, "invalid_project_config");
  assert.match(localRow.message, /lead_stale_reset_hours/);
  const wslRow = find("mount_wsl_failed", "broken-wsl");
  assert.ok(wslRow, captured.text);
  assert.equal(wslRow.code, "WSL_HOST_FAILED");
  assert.ok(wslRow.errors.length <= 500);
  assert.ok(find("stop_failed", "broken-wsl"));
  assert.equal(find("config_invalid", "broken-local")?.code, "invalid_team_json");
  assert.ok(!captured.text.includes(secretInDetail), captured.text);

  // Both mount paths share the exact `${code}: ${message}` offline_reason format.
  const localDaemon = hub.registry.daemons.find((entry) => entry.project_id === "broken-local");
  const wslDaemon = hub.registry.daemons.find((entry) => entry.project_id === "broken-wsl");
  assert.ok(localDaemon.offline_reason.startsWith("invalid_project_config: "));
  assert.equal(wslDaemon.offline_reason, "WSL_HOST_FAILED: wsl mount transport failed");
  assert.equal(formatHubErrorReason({ code: wslRow.code, message: wslRow.message }), wslDaemon.offline_reason);
});

test("cli-catalog validates optional per-CLI compact commands", () => {
  const catalog = loadCatalog();
  assert.equal(getTuiCommand("gemini", "compact"), "/compress");
  for (const cli of ["agy", "claude", "codex", "opencode"]) assert.equal(getTuiCommand(cli, "compact"), "/compact", cli);
  assert.equal(getTuiCommand("qodercli", "compact"), null);
  try {
    for (const value of [undefined, null, "/compact", "/compress"]) {
      catalog.clis.example = { tui: { clear: null } };
      if (value !== undefined) catalog.clis.example.tui.compact = value;
      const checked = validateCatalog(catalog);
      assert.equal(checked.ok, true, JSON.stringify(checked.errors));
    }
    for (const value of ["compact", "/comp act", "/", 42]) {
      catalog.clis.example = { tui: { clear: null, compact: value } };
      assert.match(validateCatalog(catalog).errors.join("\n"), /example: tui\.compact must be a slash command or null/);
    }
  } finally { delete catalog.clis.example; }
});

test("context_limit_tokens is strictly opt-in and clamps the effective window", (t) => {
  const dir = fixture(t);
  const keys = ["ORCH_CONTEXT_LIMIT_TOKENS", "ORCH_CTX_LIMIT_TOKENS"];
  const saved = Object.fromEntries(keys.map(key => [key, process.env[key]]));
  t.after(() => {
    for (const key of keys) {
      if (saved[key] === undefined) delete process.env[key];
      else process.env[key] = saved[key];
    }
  });
  for (const key of keys) delete process.env[key];
  writeJson(dir, "team.json", { members: [{ id: "dev", role: "dev", cli: "pi", model: "magpie/muyuan/gpt-6.2-sol" }] });
  assert.equal(loadOrchConfig(dir).contextLimitTokens, undefined);
  const pi = { cli: "pi", model: "magpie/muyuan/gpt-6.2-sol" };
  const runtime = { context_limit_tokens: 1000000 };
  assert.equal(contextLimit(pi, runtime), 1000000);
  assert.equal(contextLimit({ ...pi, context_limit_tokens: 512000 }, runtime), 512000);
  assert.equal(contextLimit({ ...pi, context_limit_tokens: 2000000 }, runtime), 1000000);
  for (const bad of [0, -1, 1.5, "abc", ""]) {
    assert.equal(contextLimit({ ...pi, context_limit_tokens: bad }, runtime), 1000000, String(bad));
  }
  writeJson(dir, "policy.json", { schema_version: 1 });
  assert.equal(loadOrchConfig(dir).contextLimitTokens, undefined);
  writeJson(dir, "policy.json", { schema_version: 1, context_limit_tokens: 512000 });
  const config = loadOrchConfig(dir);
  assert.equal(config.contextLimitTokens, 512000);
  assert.equal(contextLimit(pi, runtime, config.contextLimitTokens), 512000);
  process.env.ORCH_CTX_LIMIT_TOKENS = "600000";
  assert.equal(contextLimit(pi, runtime), 600000);
  process.env.ORCH_CONTEXT_LIMIT_TOKENS = "420000";
  assert.equal(contextLimit(pi, runtime), 420000);
  process.env.ORCH_CONTEXT_LIMIT_TOKENS = "abc";
  assert.equal(contextLimit(pi, runtime), 600000);
  delete process.env.ORCH_CTX_LIMIT_TOKENS;
  process.env.ORCH_CTX_LIMIT_TOKENS = "0";
  assert.equal(contextLimit(pi, runtime), 1000000);
});

test("local overview exposes the configured soft cap and keeps catalog windows offline", (t) => {
  const dir = fixture(t);
  const keys = ["ORCH_CONTEXT_LIMIT_TOKENS", "ORCH_CTX_LIMIT_TOKENS"];
  const saved = Object.fromEntries(keys.map(key => [key, process.env[key]]));
  t.after(() => {
    for (const key of keys) {
      if (saved[key] === undefined) delete process.env[key];
      else process.env[key] = saved[key];
    }
  });
  for (const key of keys) delete process.env[key];
  const bus = path.join(dir, ".agent-bus");
  fs.mkdirSync(bus, { recursive: true });
  const project = { bus };
  fs.writeFileSync(path.join(bus, "team.json"), JSON.stringify({ members: [
    { id: "lead", cli: "agy", model: "gemini-4-hydrogen-low" },
    { id: "claude-dev", cli: "claude" },
    { id: "capped", cli: "agy", model: "gemini-4-hydrogen-low", context_limit_tokens: 256000 },
    { id: "big", cli: "agy", model: "gemini-4-hydrogen-low", context_limit_tokens: 2000000 },
  ] }));
  const view = () => Object.fromEntries(localOverview(project, { view: "members" }).members.map(member => [member.id, member]));
  let members = view();
  assert.equal(members.lead.context_limit_tokens, 1000000);
  assert.equal(members.lead.configured_context_limit_tokens, null);
  assert.equal(members["claude-dev"].context_limit_tokens, 200000);
  assert.equal(members.capped.context_limit_tokens, 256000);
  assert.equal(members.capped.configured_context_limit_tokens, 256000);
  assert.equal(members.big.context_limit_tokens, 1000000);
  assert.equal(members.big.configured_context_limit_tokens, 2000000);
  fs.writeFileSync(path.join(bus, "policy.json"), JSON.stringify({ context_limit_tokens: 512000 }));
  members = view();
  assert.equal(members.lead.context_limit_tokens, 512000);
  assert.equal(members["claude-dev"].context_limit_tokens, 200000);
  assert.equal(members.big.context_limit_tokens, 1000000);
  assert.equal(members.capped.context_limit_tokens, 256000);
});

test("hub proxy grants session maintenance its own long timeout", () => {
  assert.equal(PROXY_SESSION_MAINTENANCE_TIMEOUT_MS, 90_000);
  assert.equal(proxyTimeoutMs("POST", "members/lead/reset-session"), 90_000);
  assert.equal(proxyTimeoutMs("POST", "members/lead/compact"), 3000);
  assert.equal(proxyTimeoutMs("GET", "members/lead/reset-session"), 3000);
  assert.ok(proxyTimeoutMs("POST", "scripts/run") >= 3000);
});
