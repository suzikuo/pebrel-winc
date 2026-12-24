import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { loadCatalog, modelEntries, normalizeCliName, validateCatalog } from "../scripts/cli-catalog.mjs";
import { resolveCacheTtl } from "./cache-policy.mjs";
import { validateRecoveryPolicy } from "./recovery-engine.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
export const DEFAULT_POLICY_PATH = path.join(root, "references", "policy.json");
export const DEFAULT_POLICY = JSON.parse(fs.readFileSync(DEFAULT_POLICY_PATH, "utf8"));
const schema = JSON.parse(fs.readFileSync(path.join(root, "references", "policy.schema.json"), "utf8"));
export const APPROVAL_MODES = new Set(schema.properties.approval_mode.enum);

function object(value) {
  return Boolean(value && typeof value === "object" && !Array.isArray(value));
}

function readConfigFile(file, errors) {
  try {
    const parsed = JSON.parse(fs.readFileSync(file, "utf8").replace(/^\uFEFF/, ""));
    if (object(parsed)) return parsed;
    errors.push({ path: file, message: "must contain a JSON object" });
  } catch (err) {
    if (err.code !== "ENOENT") errors.push({ path: file, message: err.message });
  }
  return {};
}

export function normalizeApprovalPolicy(value) {
  if (!object(value)) return {};
  const { unattended, ...policy } = value;
  if (policy.unattended_mode === undefined && unattended !== undefined) policy.unattended_mode = unattended === true;
  return policy;
}

const systemRoots = new Set([
  "windows", "program files", "program files (x86)", "programdata", "system32", "syswow64",
  "etc", "usr", "bin", "sbin", "boot", "dev", "proc", "sys", "var",
]);

export function approvalPolicyErrors(value, field = "approval_policy") {
  if (value == null) return [];
  if (!object(value)) return [{ path: field, message: "must be a JSON object" }];
  const errors = [];
  const add = (key, message) => errors.push({ path: `${field}.${key}`, message });
  const absolute = (entry) => path.isAbsolute(entry) || path.win32.isAbsolute(entry);
  const fields = schema.$defs.approval.properties;
  const list = (key, valid, message) => {
    const limit = fields[key].maxItems;
    const entries = value[key];
    if (entries === undefined) return;
    if (!Array.isArray(entries) || entries.length > limit) {
      add(key, `must be an array of at most ${limit} strings`);
      return;
    }
    entries.forEach((entry, i) => {
      if (typeof entry !== "string" || !entry.trim() || !valid(entry)) add(`${key}[${i}]`, message);
    });
  };
  list("protected_branches", (entry) => !entry.slice(0, -1).includes("*"), "must be a branch or a prefix ending in '*'");
  list("protected_cleanup_paths", (entry) => !absolute(entry) && !entry.startsWith("~"), "must be a relative path");
  list("extra_write_roots", (entry) => {
    const components = entry.replace(/\\/g, "/").replace(/^[a-z]:\//i, "").split("/").filter(Boolean);
    return absolute(entry) && components.length > 0 && !systemRoots.has(components[0].toLowerCase());
  }, "must be an absolute path outside drive and system roots");
  list("extra_redline_patterns", (entry) => {
    try { return entry.length <= 200 && Boolean(new RegExp(entry)); } catch { return false; }
  }, "must be a valid regex of at most 200 characters");
  for (const [key, { type, minimum, maximum }] of Object.entries(fields)) {
    if (value[key] === undefined) continue;
    if (type === "boolean" && typeof value[key] !== "boolean") add(key, "must be a boolean");
    if (type === "integer" && (!Number.isInteger(value[key]) || value[key] < minimum || value[key] > maximum)) add(key, `must be an integer in ${minimum}..${maximum}`);
  }
  if (value.timeout_action !== undefined && value.timeout_action !== "deny") add("timeout_action", 'must be "deny"');
  return errors;
}

function resolveSection(name, project, team, errors) {
  const defaults = DEFAULT_POLICY[name];
  const resolved = { ...defaults };
  const fields = schema.$defs[schema.properties[name].$ref.split("/").pop()].properties;
  for (const [source, document] of [["policy.json", project], ["team.json", team]]) {
    const section = document[name];
    if (section === undefined) continue;
    if (!object(section)) {
      errors.push({ path: `${source}.${name}`, message: "must be a JSON object" });
      continue;
    }
    for (const [key, item] of Object.entries(section)) {
      const fallback = defaults[key];
      const field = `${source}.${name}.${key}`;
      const definition = fields[key];
      const rule = definition?.$ref ? schema.$defs[definition.$ref.split("/").pop()] : definition;
      let valid = false;
      if (rule?.type === "array") valid = Array.isArray(item) && item.every((entry) => fallback.includes(entry));
      else if (rule?.type === "object") {
        const valueRule = rule.additionalProperties?.$ref
          ? schema.$defs[rule.additionalProperties.$ref.split("/").pop()] : rule.additionalProperties;
        valid = object(item) && Object.entries(item).every(([name, value]) =>
          Boolean(name.trim()) && Number.isSafeInteger(value) && value >= (valueRule?.minimum ?? 1) && value <= (valueRule?.maximum ?? Number.MAX_SAFE_INTEGER));
      }
      else if (rule?.type === "integer") valid = Number.isSafeInteger(item) && item >= rule.minimum && item <= rule.maximum;
      else if (Array.isArray(rule?.type)) {
        valid = (item === null && rule.type.includes("null")) ||
          (rule.type.includes("number") && typeof item === "number" && Number.isFinite(item)
            && (rule.minimum === undefined || item >= rule.minimum)
            && (rule.exclusiveMinimum === undefined || item > rule.exclusiveMinimum)
            && (rule.maximum === undefined || item <= rule.maximum));
      }
      else if (rule?.type === "boolean") valid = typeof item === "boolean";
      else if (rule?.type === "string") valid = typeof item === "string" && new RegExp(rule.pattern).test(item);
      if (valid) resolved[key] = item;
      else errors.push({ path: field, message: Array.isArray(fallback) ? "must contain only bundled allowlist entries" : "invalid or unknown setting" });
    }
  }
  return resolved;
}

export function loadRoleTemplates(errors = []) {
  return readConfigFile(path.join(root, DEFAULT_POLICY.role_templates), errors).templates || {};
}

export function temporaryRosterErrors(members, policy) {
  const errors = [];
  const isTemporary = (member) => String(member?.id || "").toLowerCase().startsWith(policy.id_prefix.toLowerCase());
  const temporary = members.filter(isTemporary);
  if (temporary.length > policy.max_concurrent) {
    errors.push({ path: "temporary_workers.max_concurrent", message: `roster contains ${temporary.length} temporary seats, limit is ${policy.max_concurrent}` });
  }
  if (!policy.same_model_tier) return errors;
  const modelKey = (member) => {
    const cli = normalizeCliName(member?.cli);
    const model = String(member?.model || "default").toLowerCase();
    const item = modelEntries(cli).find((entry) => [entry.id, entry.full, ...(entry.aliases || [])].some((name) => name?.toLowerCase() === model));
    return `${cli}:${item?.tier || item?.id.toLowerCase() || model}`;
  };
  const candidates = (member) => [member, ...(Array.isArray(member?.fallbacks) ? member.fallbacks : [])];
  const approved = new Set(members.filter((member) => !isTemporary(member)).flatMap(candidates).map(modelKey));
  for (const member of temporary) {
    if (candidates(member).some((candidate) => !approved.has(modelKey(candidate)))) {
      errors.push({ path: `members.${member.id}.model`, message: "temporary worker CLI and model tier must match the approved roster" });
    }
  }
  return errors;
}

export function loadOrchConfig(busDir) {
  const bus = path.resolve(busDir);
  const errors = [];
  const teamPath = path.join(bus, "team.json");
  const policyPath = path.join(bus, "policy.json");
  const team = readConfigFile(teamPath, errors);
  const policy = readConfigFile(policyPath, errors);
  if (policy.schema_version !== undefined && policy.schema_version !== DEFAULT_POLICY.schema_version) {
    errors.push({ path: "policy.json.schema_version", message: `must equal ${DEFAULT_POLICY.schema_version}` });
  }
  const approval = { ...DEFAULT_POLICY.approval };
  let approvalMode = DEFAULT_POLICY.approval_mode;
  let modeSource = "default";
  for (const [source, patch, mode] of [["policy.json", policy.approval, policy.approval_mode], ["team.json", team.approval_policy, team.approval_mode]]) {
    const approvalErrors = approvalPolicyErrors(patch, `${source}.${source === "team.json" ? "approval_policy" : "approval"}`);
    errors.push(...approvalErrors);
    if (!approvalErrors.length) Object.assign(approval, normalizeApprovalPolicy(patch));
    if (mode == null || mode === "") continue;
    const normalized = String(mode).trim().toLowerCase();
    if (APPROVAL_MODES.has(normalized)) {
      approvalMode = normalized;
      modeSource = source;
    } else errors.push({ path: `${source}.approval_mode`, message: "must be auto-safe, auto-all, smart, or manual" });
  }
  let recovery = validateRecoveryPolicy().policy;
  for (const [field, patch] of [["policy.json.recovery", policy.recovery], ["team.json.recovery_policy", team.recovery_policy]]) {
    if (patch === undefined) continue;
    const checked = object(patch) ? validateRecoveryPolicy({ ...recovery, ...patch }) : { error: "must be a JSON object" };
    if (checked.ok) recovery = checked.policy;
    else errors.push({ path: field, message: checked.error });
  }
  if (team.members !== undefined && !Array.isArray(team.members)) errors.push({ path: "team.json.members", message: "must be an array" });
  const temporaryWorkers = resolveSection("temporary_workers", policy, team, errors);
  if (Array.isArray(team.members)) errors.push(...temporaryRosterErrors(team.members, temporaryWorkers));
  return {
    errors,
    team,
    contextLimitTokens: Object.hasOwn(policy, "context_limit_tokens") ? policy.context_limit_tokens : undefined,
    sources: { defaults: DEFAULT_POLICY_PATH, policy: policyPath, team: teamPath },
    approval,
    approvalMode,
    modeSource,
    approvalLayers: resolveSection("approval_layers", policy, team, errors),
    sessionReset: resolveSection("session_reset", policy, team, errors),
    keepalive: resolveSection("keepalive", policy, team, errors),
    recovery,
    temporaryWorkers,
  };
}

export function effectiveOrchConfig(config, overrides = {}, env = process.env) {
  const approval = { ...config.approval };
  let mode = config.approvalMode;
  let modeSource = config.modeSource;
  for (const [source, raw] of [["env", env.ORCH_APPROVAL_MODE], ["cli", overrides.approvalMode]]) {
    const candidate = String(raw ?? "").trim();
    if (APPROVAL_MODES.has(candidate)) {
      mode = candidate;
      modeSource = source;
    }
  }
  const envBool = (value) => value == null || value === "" ? undefined : /^(1|true|yes|on)$/i.test(String(value));
  const timeout = (value) => value != null && value !== "" && Number.isFinite(Number(value)) && Number(value) >= 0 ? Math.floor(Number(value)) : undefined;
  const count = (value, backup, min) => value != null && value !== "" && Number.isFinite(Number(value)) ? Math.max(min, Math.floor(Number(value))) : backup;
  approval.unattended_mode = overrides.unattended ?? envBool(env.ORCH_UNATTENDED) ?? approval.unattended_mode;
  approval.escalation_timeout_sec = timeout(overrides.escalationTimeoutSec) ?? timeout(env.ORCH_ESCALATION_TIMEOUT_SEC) ?? approval.escalation_timeout_sec;
  const sessionReset = { ...config.sessionReset, cache_ttl_ms: count(overrides.cacheTtlMs ?? env.ORCH_CACHE_TTL_MS, config.sessionReset.cache_ttl_ms, 1) };
  const catalog = loadCatalog();
  const teamMembers = Array.isArray(config.team?.members) ? config.team.members : [];
  const memberCacheTtl = {};
  for (const member of teamMembers) {
    if (!member?.id) continue;
    const resolved = resolveCacheTtl({ member, teamMember: member, sessionReset, catalog });
    memberCacheTtl[member.id] = { cache_ttl_ms: resolved.cache_ttl_ms, source: resolved.cache_ttl_source };
  }
  return {
    mode,
    mode_source: modeSource,
    approval,
    approval_layers: config.approvalLayers,
    session_reset: sessionReset,
    cache_ttl: {
      baseline_ms: sessionReset.cache_ttl_ms,
      expiry_lead_ms: sessionReset.cache_expiry_lead_ms,
      on_expiry: sessionReset.on_expiry,
      by_cli: sessionReset.cache_ttl_by_cli || {},
      by_model: sessionReset.cache_ttl_by_model || {},
      members: memberCacheTtl,
    },
    keepalive: {
      trigger_window_ms: config.keepalive.trigger_window_ms,
      include_lead: config.keepalive.include_lead,
      enabled: overrides.keepaliveEnabled ?? (env.ORCH_KEEPALIVE == null ? config.keepalive.enabled : !/^(0|off|false|no)$/i.test(String(env.ORCH_KEEPALIVE).trim())),
      interval_ms: count(overrides.keepaliveIntervalMs ?? env.ORCH_KEEPALIVE_INTERVAL_MS, config.keepalive.interval_ms, 1000),
      max_count: count(overrides.keepaliveMaxCount ?? env.ORCH_KEEPALIVE_MAX_COUNT, config.keepalive.max_count, 1),
    },
    recovery: config.recovery,
    temporary_workers: config.temporaryWorkers,
  };
}

export const CONFIG_TOOLS = [
  { name: "config_show", description: "Show effective orchestration policy, CLI capabilities and role templates. Optionally filter to one CLI.", inputSchema: { type: "object", properties: { cli: { type: "string" } } } },
  { name: "config_validate", description: "Validate current policy.json, team.json and CLI catalog; return field errors.", inputSchema: { type: "object", properties: {} } },
];

export function queryOrchConfig(busDir, action, { cli, effective, validateTeam } = {}) {
  const config = loadOrchConfig(busDir);
  const templates = loadRoleTemplates(config.errors);
  const catalog = loadCatalog();
  const result = validateCatalog(catalog);
  const rosterErrors = config.team.members?.length && validateTeam
    ? validateTeam(config.team).filter((error) => !error.path.startsWith("approval_")) : [];
  const errors = [...config.errors, ...rosterErrors, ...result.errors.map((message) => ({ path: "cli-catalog.json", message }))];
  const summary = { ok: errors.length === 0, errors, warnings: result.warnings, sources: config.sources };
  if (action === "validate") return summary;
  const key = normalizeCliName(cli, catalog);
  const match = key && Object.hasOwn(catalog.clis, key) ? [key, catalog.clis[key]] : null;
  if (key && !match) return { ...summary, ok: false, errors: [...errors, { path: "cli", message: `unknown CLI: ${cli}` }] };
  if (!effective) {
    effective = effectiveOrchConfig(config);
    if (effective.approval.unattended_mode && effective.approval.escalation_timeout_sec === 0) {
      effective.approval.escalation_timeout_sec = effective.approval_layers.unattended_timeout_sec;
    }
  }
  return { ...summary, effective, role_templates: templates, catalog: match ? { ...catalog, clis: Object.fromEntries([match]) } : catalog };
}
