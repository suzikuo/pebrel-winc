#!/usr/bin/env node
// Zero-dependency loader for references/cli-catalog.json.
// Keeps CLI flags, permission modes, model aliases and Windows quirks in ONE place.
// Scripts import this module; SKILL.md documents the same catalog.

import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
export const CATALOG_PATH = path.resolve(SCRIPT_DIR, "..", "references", "cli-catalog.json");

let cache = null;

export function normalizeCliName(rawCli) {
  const c = String(rawCli || "").trim().toLowerCase();
  if (c === "qoder") return "qodercli";
  if (c === "qoderclicn") return "qodercli";
  if (c === "antigravity") return "agy";
  return c;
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
  const name = normalizeCliName(rawCli);
  const catalog = loadCatalog();
  for (const [key, entry] of Object.entries(catalog.clis || {})) {
    if (key === name || (entry.aliases || []).map(normalizeCliName).includes(name)) return entry;
  }
  return null;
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
  const catalog = loadCatalog();
  return catalog.defaults?.guard_spec || "qodercli:dfmodel:low";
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
  if (!entry) return null;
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

function parseLiveModels(cli, text) {
  const models = [];
  for (const line of String(text || "").split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    if (/^provider\s+model/i.test(trimmed)) continue;
    if (/^MODEL$/i.test(trimmed)) continue;
    if (/^Fetching available models/i.test(trimmed)) continue;
    if (cli === "pi") {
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
    } else if (cli === "agy") {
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
  if (!entry) return { ok: false, cli, error: `unknown cli: ${rawCli}` };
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

  const found = parseLiveModels(cli, text);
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

export function validateCatalog() {
  const catalog = loadCatalog({ fresh: true });
  const errors = [];
  const warnings = [];
  if (catalog.schema_version !== 1) errors.push(`schema_version must be 1, got ${catalog.schema_version}`);
  const clis = catalog.clis || {};
  const seenAliases = new Map();
  for (const [key, entry] of Object.entries(clis)) {
    for (const alias of entry.aliases || []) {
      const a = normalizeCliName(alias);
      if (clis[a] && a !== key) errors.push(`${key}: alias '${alias}' collides with another cli key (${a})`);
      if (seenAliases.has(a) && seenAliases.get(a) !== key) {
        errors.push(`${key}: alias '${alias}' duplicated by ${seenAliases.get(a)}`);
      } else {
        seenAliases.set(a, key);
      }
    }
    if (!entry.models?.items?.length) errors.push(`${key}: models.items is empty`);
    if (!entry.flags?.model && entry.guard?.supported) warnings.push(`${key}: flags.model missing`);
    if (!entry.permissions?.flag && !entry.permissions?.modes) warnings.push(`${key}: permissions missing`);
    if (entry.guard?.supported) {
      if (!entry.guard.print_flag) errors.push(`${key}: guard.print_flag missing`);
      if (entry.guard.default_spec && !entry.guard.default_spec.startsWith(`${key}:`)) {
        warnings.push(`${key}: guard.default_spec starts with another cli (${entry.guard.default_spec})`);
      }
    }
    const ids = entry.models.items.map((m) => String(m.id).toLowerCase());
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
      : Object.keys(loadCatalog({ fresh: true }).clis || {});
    const results = names.map((n) => refreshCliModels(n));
    console.log(JSON.stringify({ ok: results.every((r) => r.ok), results }, null, 2));
    process.exit(results.every((r) => r.ok) ? 0 : 1);
  }

  console.error("Usage: node cli-catalog.mjs [show|validate|refresh] [--cli <name>]");
  process.exit(2);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
