#!/usr/bin/env node
// Zero-dependency loader for references/cli-catalog.json.
// Keeps CLI flags, permission modes, model aliases and Windows quirks in ONE place.
// Scripts import this module; SKILL.md documents the same catalog.

import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { isMain } from "./is-main.mjs";

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
export const CATALOG_PATH = path.resolve(SCRIPT_DIR, "..", "references", "cli-catalog.json");

let cache = null;
const TUI_COMMAND = /^\/[a-z][a-z0-9_-]*$/i;

function cliKey(rawCli) {
  return String(rawCli || "").trim().toLowerCase();
}

export function normalizeCliName(rawCli, catalog = loadCatalog()) {
  const name = cliKey(rawCli);
  if (Object.hasOwn(catalog.clis, name)) return name;
  return Object.entries(catalog.clis).find(([, entry]) => entry.aliases?.some((alias) => cliKey(alias) === name))?.[0] || name;
}

export function loadCatalog({ fresh = false } = {}) {
  if (!fresh && cache) return cache;
  const text = fs.readFileSync(CATALOG_PATH, "utf8");
  cache = JSON.parse(text);
  return cache;
}

export function saveCatalog(catalog) {
  catalog.verified_at = new Date().toISOString().slice(0, 10);
  cache = catalog;
  fs.writeFileSync(CATALOG_PATH, `${JSON.stringify(catalog, null, 2)}\n`, "utf8");
}

export function getCli(rawCli) {
  const catalog = loadCatalog();
  const name = normalizeCliName(rawCli, catalog);
  return Object.hasOwn(catalog.clis, name) ? catalog.clis[name] : null;
}

export function getTuiCommand(rawCli, action) {
  const command = getCli(rawCli)?.tui?.[action];
  return typeof command === "string" && TUI_COMMAND.test(command) ? command : null;
}

export function getDefaultCliValue(key) {
  return loadCatalog().defaults[key];
}

export function hasNativeHooks(rawCli) {
  return getCli(rawCli)?.hooks?.native === true;
}

export function getAcpConfig(rawCli) {
  const acp = getCli(rawCli)?.acp;
  return acp && typeof acp === "object" && !Array.isArray(acp) ? acp : null;
}

export function hasAcp(rawCli) {
  return Boolean(getAcpConfig(rawCli));
}

// Adapter selection is shared by Hub launch, daemon recovery and CLI switches.
// Pi RPC remains opt-in. An explicit PTY selection wins over catalog defaults.
export function usesAdapterHost(cli, transport) {
  const requested = String(transport ?? "").trim().toLowerCase();
  if (requested && !["rpc", "acp"].includes(requested)) return false;
  return normalizeCliName(cli) === "pi" ? Boolean(requested) : hasAcp(cli);
}

export function isTuiReady(rawCli, text) {
  const tui = { ...loadCatalog().tui_defaults, ...getCli(rawCli)?.tui };
  const screen = String(text || "");
  return Boolean(screen.trim() && tui.ready_pattern && new RegExp(tui.ready_pattern, "m").test(screen)
    && (!tui.blocked_pattern || !new RegExp(tui.blocked_pattern, "i").test(screen)));
}

export function buildMemberArgs(member, { addDirs = [], prompt, mcpConfig, platform = process.platform } = {}) {
  const cli = normalizeCliName(member.cli);
  const entry = getCli(cli);
  const flags = entry?.flags || {};
  const launch = entry?.launch || {};
  const argv = [cli];
  const model = String(member.model || "").trim();
  const effort = String(member.effort || "").trim();
  const mode = String(member.mode || "").trim();
  const effortArgs = effort && flags.effort ? [flags.effort, effort] : [];
  if (model && model.toLowerCase() !== "default") argv.push(flags.model || "--model", model);
  if (launch.effort_before_permissions) argv.push(...effortArgs);
  if (mode && launch.permission_passthrough) argv.push(flags.mode, mode);
  else argv.push(...permissionArgs(cli, mode).args);
  if (!launch.effort_before_permissions) argv.push(...effortArgs);
  if (Array.isArray(addDirs) && flags.add_dir) {
    for (const dir of addDirs.filter(Boolean)) argv.push(flags.add_dir, String(dir));
  }

  argv.push(...workerGuardArgs(cli, member.id));
  const mcpFlag = entry?.mcp?.extension_flag || entry?.mcp?.config_flag;
  if (mcpConfig && mcpFlag) argv.push(mcpFlag, mcpConfig);
  const initial = String(prompt || "").replace(/[\r\n]+/g, " ").trim();
  if (initial) {
    if (flags.prompt_interactive) argv.push(flags.prompt_interactive);
    argv.push(initial);
  }
  return wrapCliLaunch(cli, argv, platform);
}

function workerGuard(rawCli, memberId) {
  return memberId && String(memberId).trim().toLowerCase() !== "lead" ? getCli(rawCli)?.worker_guardrails : null;
}

function agentProfile(guard) {
  const prompt = loadCatalog().worker_guardrails.prompt;
  const tools = JSON.stringify(process.platform === "linux" && process.env.WSL_DISTRO_NAME
    ? guard.wsl_allowed_tools ?? guard.allowed_tools : guard.allowed_tools);
  const suffix = createHash("sha256").update(tools).update(prompt).digest("hex").slice(0, 12);
  const name = `pebrel-worker-${suffix}`;
  return {
    name,
    content: `---\nname: ${name}\ndescription: Pebrel team worker\nmainAgent: true\nsubagent: false\ninheritMcp: true\ntools: ${tools}\n---\n${prompt}\n`,
  };
}

export function prepareWorkerAgent(rawCli, memberId, home = os.homedir()) {
  const guard = workerGuard(rawCli, memberId);
  if (!guard?.agent_flag) return null;
  const { name, content } = agentProfile(guard);
  const dir = path.join(home, ...guard.agent_directory, name);
  const file = path.join(dir, "agent.md");
  fs.mkdirSync(dir, { recursive: true });
  try {
    fs.writeFileSync(file, content, { encoding: "utf8", flag: "wx" });
  } catch (error) {
    if (error.code !== "EEXIST" || fs.readFileSync(file, "utf8") !== content) throw error;
  }
  return file;
}

function workerGuardArgs(cli, memberId) {
  const guard = workerGuard(cli, memberId);
  if (!guard) return [];
  if (guard.agent_flag) return [guard.agent_flag, agentProfile(guard).name];
  const defaults = loadCatalog().worker_guardrails;
  const tools = guard.tools || defaults.tools;
  const args = [];
  if (guard.deny_format === "repeat") {
    for (const tool of tools) args.push(guard.deny_flag, tool);
  } else if (guard.deny_flag) {
    args.push(guard.deny_flag, tools.join(","));
  }
  if (guard.prompt_flag) args.push(guard.prompt_flag, defaults.prompt);
  return args;
}

function wrapCliLaunch(cli, argv, platform = process.platform) {
  if (platform !== "win32" || !getCli(cli)?.windows?.needs_powershell_shim) return argv;
  const quoted = argv.map((arg) => `'${String(arg).replace(/'/g, "''")}'`);
  return ["powershell.exe", "-NoLogo", "-NoExit", "-Command", `& ${quoted.join(" ")}`];
}

export function buildResidentGuardArgs({ cli, model, effort }) {
  const entry = getCli(cli);
  const args = [cli, entry?.flags?.model || "--model", model];
  const effortFlag = entry?.flags?.effort || entry?.guard?.effort_flag;
  if (effort && effortFlag) args.push(effortFlag, effort);
  args.push(...(entry?.launch?.resident_args || []), ...workerGuardArgs(cli, "approver"));
  return wrapCliLaunch(cli, args);
}

export function getFlag(rawCli, key, fallback = null) {
  const entry = getCli(rawCli);
  return entry?.flags?.[key] ?? fallback;
}

export function modelEntries(rawCli) {
  return getCli(rawCli)?.models?.items || [];
}

export function defaultModelFor(rawCli, purpose = "guard") {
  const items = modelEntries(rawCli);
  const hit = items.find((m) => (m.tags || []).includes(purpose));
  return hit?.id || items[0]?.id || "default";
}

export function defaultApproverModel(rawCli) {
  const cli = normalizeCliName(rawCli);
  return loadCatalog().defaults?.approver_model?.[cli] || defaultModelFor(cli, "guard");
}

export function defaultGuardSpec(rawCli = null) {
  if (rawCli) {
    const entry = getCli(rawCli);
    if (entry?.guard?.default_spec) return entry.guard.default_spec;
  }
  return getDefaultCliValue("guard_spec");
}

export function platformKey() {
  if (process.platform !== "linux") return process.platform;
  const wsl =
    Boolean(process.env.WSL_DISTRO_NAME || process.env.WSL_INTEROP) ||
    (() => {
      try {
        return /microsoft/i.test(fs.readFileSync("/proc/version", "utf8"));
      } catch {
        return false;
      }
    })();
  return wsl ? "wsl" : "linux";
}

function findMode(modes, mode) {
  const wanted = String(mode || "").trim().toLowerCase();
  if (!wanted) return null;
  for (const [key, spec] of Object.entries(modes || {})) {
    if (key.toLowerCase() === wanted) return { key, spec };
    if (String(spec.value || "").toLowerCase() === wanted) return { key, spec };
    if ((spec.aliases || []).some((a) => String(a).toLowerCase() === wanted)) return { key, spec };
  }
  if (wanted === "yolo") {
    const yolo = Object.entries(modes || {}).find(([, s]) => s.yolo);
    if (yolo) return { key: yolo[0], spec: yolo[1] };
  }
  return null;
}

export function isMemberMode(rawCli, mode) {
  if (mode == null) return true;
  if (typeof mode !== "string") return false;
  return getDefaultCliValue("member_modes").includes(mode) || Boolean(findMode(getCli(rawCli)?.permissions?.modes, mode));
}

export function isMemberEffort(rawCli, effort) {
  if (effort == null) return true;
  if (typeof effort !== "string") return false;
  return getDefaultCliValue("member_efforts").includes(effort) || Boolean(getCli(rawCli)?.effort_levels?.includes(effort));
}

/**
 * Convert a semantic mode (auto | accept_edits | readonly | yolo | plan | default)
 * into CLI argv, applying platform downgrades from the catalog.
 */
export function permissionArgs(rawCli, mode, opts = {}) {
  const cli = normalizeCliName(rawCli);
  const entry = getCli(cli);
  if (!entry || !mode || String(mode).toLowerCase() === "default") return { args: [] };
  const perms = entry.permissions || {};
  const found = findMode(perms.modes, mode);
  if (!found) {
    const flag = perms.flag || entry.flags?.mode;
    return flag
      ? { args: [flag, String(mode)], warning: `unknown-mode:${mode}` }
      : { args: [], warning: `unknown-mode:${mode}` };
  }
  const { spec } = found;
  if (spec.yolo) {
    if (perms.yolo_flag) return { args: [perms.yolo_flag], yolo: true, mode: found.key };
    if (spec.args) return { args: spec.args.slice(), yolo: true, mode: found.key };
    return { args: [], yolo: true, mode: found.key };
  }
  if (spec.args) return { args: spec.args.slice(), mode: found.key, readonly: Boolean(spec.readonly) };

  const plat = opts.platform || platformKey();
  const platformInfo = perms.platforms?.[plat];
  let value = spec.value;
  let downgraded = null;
  if (platformInfo?.available && value && !platformInfo.available.includes(value)) {
    const fallback = platformInfo.recommended_worktree || platformInfo.available[0];
    downgraded = { from: value, to: fallback, platform: plat };
    value = fallback;
  }
  const flag = perms.flag;
  return flag
    ? { args: [flag, value], mode: found.key, downgraded, readonly: Boolean(spec.readonly) }
    : { args: [], mode: found.key, downgraded };
}

export function listCliModelsFromCatalog(rawCli, search = "") {
  const entry = getCli(rawCli);
  if (!entry?.models) return null;
  const cli = normalizeCliName(rawCli);
  const kw = String(search || "").trim().toLowerCase();
  const models = modelEntries(cli).filter((m) => {
    if (!kw) return true;
    return [m.id, m.full, m.label, m.model, m.provider, ...(m.aliases || [])]
      .filter(Boolean)
      .some((v) => String(v).toLowerCase().includes(kw));
  });
  return {
    ok: true,
    cli,
    source: "catalog",
    checked_at: entry.models?.checked_at || null,
    count: models.length,
    models,
  };
}

function parseLiveModels(format, text) {
  const models = [];
  for (const line of String(text || "").split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    if (/^provider\s+model/i.test(trimmed)) continue;
    if (/^MODEL$/i.test(trimmed)) continue;
    if (/^Fetching available models/i.test(trimmed)) continue;
    if (format === "provider_columns") {
      const parts = trimmed.split(/\s+/);
      if (parts.length >= 2) {
        models.push({
          id: `${parts[0]}/${parts[1]}`,
          provider: parts[0],
          model: parts[1],
          context: parts[2] || null,
          thinking: parts[4] === "yes" ? true : parts[4] === "no" ? false : null,
        });
      }
    } else if (format === "tab_labels") {
      const [id, ...rest] = trimmed.split(/\t+/);
      if (id) models.push({ id: id.trim(), label: rest.join(" ").trim() || undefined });
    } else {
      models.push({ id: trimmed });
    }
  }
  return models;
}

/**
 * Run the CLI's native model listing and merge results into the catalog.
 * Existing curated metadata (aliases/full/cost/tags) is preserved.
 */
export function refreshCliModels(rawCli, { write = true } = {}) {
  const cli = normalizeCliName(rawCli);
  const catalog = loadCatalog({ fresh: true });
  const entry = getCli(cli);
  if (!entry?.models) return { ok: false, cli, error: `unknown cli: ${rawCli}` };
  const cmd = entry.models_cmd;
  if (!Array.isArray(cmd) || !cmd.length) return { ok: false, cli, error: "models_cmd missing" };

  const r = spawnSync(cmd[0], cmd.slice(1), {
    encoding: "utf8",
    windowsHide: true,
    timeout: 30000,
    shell: Boolean(entry.windows?.use_shell_for_spawn),
  });
  const text = `${r.stdout || ""}\n${r.stderr || ""}`;
  if (r.error || r.status !== 0) {
    return { ok: false, cli, error: r.error?.message || `exit ${r.status}`, raw: text.slice(0, 400) };
  }

  const found = parseLiveModels(entry.models_format, text);
  if (!found.length) return { ok: false, cli, error: "no models parsed", raw: text.slice(0, 400) };

  const items = entry.models?.items || [];
  const byId = new Map(items.map((m) => [String(m.id).toLowerCase(), m]));
  const seen = new Set();
  let added = 0;
  for (const m of found) {
    const key = String(m.id).toLowerCase();
    seen.add(key);
    const existing = byId.get(key);
    if (existing) Object.assign(existing, { last_seen: new Date().toISOString().slice(0, 10) });
    else {
      const created = { ...m, discovered: true, last_seen: new Date().toISOString().slice(0, 10) };
      items.push(created);
      byId.set(key, created);
      added += 1;
    }
  }
  for (const m of items) {
    if (!seen.has(String(m.id).toLowerCase())) m.missing_since = new Date().toISOString().slice(0, 10);
    else delete m.missing_since;
  }
  entry.models = {
    ...(entry.models || {}),
    checked_at: new Date().toISOString().slice(0, 10),
    items,
  };
  if (write) saveCatalog(catalog);
  return { ok: true, cli, source: "live", count: found.length, added, checked_at: entry.models.checked_at };
}

export function buildGuardArgs(rawCli, { model, effort, prompt, timeoutSec = 20 } = {}) {
  const cli = normalizeCliName(rawCli);
  const entry = getCli(cli);
  if (!entry) return { ok: false, cli, error: `unsupported-guard-cli (${cli})` };
  const g = entry.guard || {};
  if (!g.supported) return { ok: false, cli, error: `guard-unsupported (${cli})` };

  const args = [];
  if (g.model_flag && model) args.push(g.model_flag, model);
  if (g.effort_flag && effort) args.push(g.effort_flag, effort);
  for (const a of g.extra_args || []) args.push(String(a).replace("{timeoutSec}", String(timeoutSec)));
  args.push(g.print_flag || "-p", prompt);

  return {
    ok: true,
    bin: cli,
    args,
    useShell: Boolean(g.use_shell_on_windows) && process.platform === "win32",
  };
}

export function validateCatalog(catalog = loadCatalog({ fresh: true })) {
  const errors = [];
  const warnings = [];
  if (catalog?.schema_version !== 1) errors.push(`schema_version must be 1, got ${catalog?.schema_version}`);
  if (!catalog || typeof catalog !== "object" || !catalog.clis || typeof catalog.clis !== "object" || Array.isArray(catalog.clis)) {
    return { ok: false, errors: ["clis must be an object"], warnings, clis: [] };
  }
  const clis = catalog.clis;
  const guardDefaults = catalog.worker_guardrails;
  const toolList = (items) => Array.isArray(items) && items.length > 0 && items.every((item) => typeof item === "string" && /^[\w*?-]+$/.test(item));
  if (typeof guardDefaults?.prompt !== "string" || !guardDefaults.prompt.trim()) errors.push("worker_guardrails.prompt must be a non-empty string");
  if (!toolList(guardDefaults?.tools)) errors.push("worker_guardrails.tools must be a tool list");
  const seenAliases = new Map();
  for (const [key, entry] of Object.entries(clis)) {
    if (!entry || typeof entry !== "object" || Array.isArray(entry)) {
      errors.push(`${key}: CLI capability entry must be an object`);
      continue;
    }
    if (entry.aliases !== undefined && (!Array.isArray(entry.aliases) || entry.aliases.some((alias) => typeof alias !== "string" || !alias.trim()))) {
      errors.push(`${key}: aliases must be an array of names`);
      continue;
    }
    for (const alias of entry.aliases || []) {
      const a = cliKey(alias);
      if (clis[a] && a !== key) errors.push(`${key}: alias '${alias}' collides with another cli key (${a})`);
      if (seenAliases.has(a) && seenAliases.get(a) !== key) {
        errors.push(`${key}: alias '${alias}' duplicated by ${seenAliases.get(a)}`);
      } else {
        seenAliases.set(a, key);
      }
    }
    if (!entry.models?.items?.length && (entry.models || entry.models_cmd || entry.guard?.supported)) {
      errors.push(`${key}: models.items is empty`);
    }
    if (entry.cache_ttl_ms !== undefined && (!Number.isSafeInteger(entry.cache_ttl_ms) || entry.cache_ttl_ms < 1)) {
      errors.push(`${key}: cache_ttl_ms must be a positive integer`);
    }
    for (const item of entry.models?.items || []) {
      if (item.cache_ttl_ms !== undefined && (!Number.isSafeInteger(item.cache_ttl_ms) || item.cache_ttl_ms < 1)) {
        errors.push(`${key}: model ${item.id || "?"} cache_ttl_ms must be a positive integer`);
      }
    }
    for (const action of ["clear", "exit"]) {
      const command = entry.tui?.[action];
      if (action === "exit" && command === undefined) continue;
      if (command !== null && (typeof command !== "string" || !TUI_COMMAND.test(command))) {
        errors.push(`${key}: tui.${action} must be a slash command or null`);
      }
    }
    for (const [field, pattern] of Object.entries({ ready_pattern: entry.tui?.ready_pattern, blocked_pattern: entry.tui?.blocked_pattern })) {
      if (pattern === undefined || pattern === null) continue;
      try {
        if (typeof pattern !== "string" || !pattern) throw new TypeError();
        new RegExp(pattern);
      } catch {
        errors.push(`${key}: tui.${field} must be a valid regex`);
      }
    }
    for (const field of ["config_flag", "extension_flag"]) {
      const flag = entry.mcp?.[field];
      if (flag !== undefined && (typeof flag !== "string" || !/^--[\w-]+$/.test(flag))) {
        errors.push(`${key}: mcp.${field} must be a long option`);
      }
    }
    if (entry.mcp?.registration !== undefined && (entry.mcp.registration !== "extension" || !entry.mcp.extension_flag)) {
      errors.push(`${key}: mcp.registration requires an extension flag`);
    }
    if (entry.acp !== undefined) {
      const acp = entry.acp;
      if (!acp || typeof acp !== "object" || Array.isArray(acp) || !Array.isArray(acp.args)
          || acp.args.some((arg) => typeof arg !== "string")
          || (acp.command !== undefined && (typeof acp.command !== "string" || !acp.command.trim()))
          || (acp.transport !== undefined && acp.transport !== "stdio")
          || (acp.protocol_version !== undefined && (!Number.isSafeInteger(acp.protocol_version) || acp.protocol_version < 1))) {
        errors.push(`${key}: acp entry is invalid`);
      }
    }
    const guard = entry.worker_guardrails;
    if (guard?.tools !== undefined && !toolList(guard.tools)) errors.push(`${key}: worker_guardrails.tools must be a tool list`);
    if (guard?.agent_flag !== undefined && (
      typeof guard.agent_flag !== "string" || !/^--[\w-]+$/.test(guard.agent_flag) || !toolList(guard.allowed_tools)
      || guard.allowed_tools.some((tool) => !/^[\w-]+$/.test(tool) || guardDefaults?.tools?.includes(tool))
      || (guard.wsl_allowed_tools !== undefined && (!toolList(guard.wsl_allowed_tools)
        || guard.wsl_allowed_tools.some((tool) => !guard.allowed_tools.includes(tool))))
      || !Array.isArray(guard.agent_directory) || !guard.agent_directory.length
      || guard.agent_directory.some((part) => typeof part !== "string" || !/^\.?[\w-]+$/.test(part))
    )) errors.push(`${key}: worker_guardrails agent flag, directory or tool allowlist is invalid`);
    if (guard?.deny_flag && (!/^--[\w-]+$/.test(guard.deny_flag) || !["repeat", "comma"].includes(guard.deny_format))) {
      errors.push(`${key}: worker_guardrails deny flag/format is invalid`);
    }
    if (guard?.prompt_flag !== undefined && !/^--[\w-]+$/.test(guard.prompt_flag)) {
      errors.push(`${key}: worker_guardrails.prompt_flag must be a long option`);
    }
    if (!entry.flags?.model && entry.guard?.supported) warnings.push(`${key}: flags.model missing`);
    if (entry.models && !entry.permissions?.flag && !entry.permissions?.modes) warnings.push(`${key}: permissions missing`);
    if (entry.guard?.supported) {
      if (!entry.guard.print_flag) errors.push(`${key}: guard.print_flag missing`);
      if (entry.guard.default_spec && !entry.guard.default_spec.startsWith(`${key}:`)) {
        warnings.push(`${key}: guard.default_spec starts with another cli (${entry.guard.default_spec})`);
      }
    }
    const ids = (entry.models?.items || []).map((m) => String(m.id).toLowerCase());
    if (new Set(ids).size !== ids.length) warnings.push(`${key}: duplicate model ids`);
  }
  if (!Array.isArray(catalog.lessons)) warnings.push("lessons array missing");
  return { ok: errors.length === 0, errors, warnings, clis: Object.keys(clis) };
}

function parseArgs(argv) {
  const out = { _: [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (!a.startsWith("--")) {
      out._.push(a);
      continue;
    }
    const m = a.match(/^--([^=]+)=(.*)$/);
    const key = m ? m[1] : a.slice(2);
    out[key] = m ? m[2] : argv[i + 1] && !argv[i + 1].startsWith("--") ? argv[++i] : true;
  }
  return out;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const cmd = args._[0] || "show";

  if (cmd === "show") {
    if (args.cli) {
      const entry = getCli(args.cli);
      if (!entry) {
        console.error(`unknown cli: ${args.cli}`);
        process.exit(1);
      }
      console.log(JSON.stringify(entry, null, 2));
      return;
    }
    const catalog = loadCatalog();
    const summary = Object.fromEntries(
      Object.entries(catalog.clis || {}).map(([k, v]) => [
        k,
        {
          version: v.version,
          models: v.models?.items?.length || 0,
          modes: Object.keys(v.permissions?.modes || {}),
          guard: v.guard?.default_spec || null,
        },
      ]),
    );
    console.log(JSON.stringify({ ok: true, verified_at: catalog.verified_at, clis: summary }, null, 2));
    return;
  }

  if (cmd === "validate") {
    const res = validateCatalog();
    console.log(JSON.stringify(res, null, 2));
    process.exit(res.ok ? 0 : 1);
  }

  if (cmd === "refresh") {
    const names = args.cli
      ? [args.cli]
      : Object.keys(loadCatalog({ fresh: true }).clis || {}).filter((name) => getCli(name)?.models);
    const results = names.map((n) => refreshCliModels(n));
    console.log(JSON.stringify({ ok: results.every((r) => r.ok), results }, null, 2));
    process.exit(results.every((r) => r.ok) ? 0 : 1);
  }

  console.error("Usage: node cli-catalog.mjs [show|validate|refresh] [--cli <name>]");
  process.exit(2);
}

if (isMain(import.meta.url)) {
  main();
}
