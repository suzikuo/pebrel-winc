// Session cache TTL policy: resolves the effective `cache_ttl_ms` for a member
// and classifies the live session cache as hot / expiring / expired.
//
// Override precedence (highest first):
//   1. team.json  members[].cache_ttl_ms                (member)
//   2. cli-catalog.json clis.<cli>.models.items[].cache_ttl_ms (model)
//   3. policy.json session_reset.cache_ttl_by_model["<cli>:<model>" | "<model>"]
//   4. cli-catalog.json clis.<cli>.cache_ttl_ms         (cli)
//   5. policy.json session_reset.cache_ttl_by_cli["<cli>"]
//   6. session_reset.cache_ttl_ms                       (baseline)
// `cache_expiry_lead_ms` is the safety window before expiry (临期).
export const DEFAULT_CACHE_EXPIRY_LEAD_MS = 30_000;

export function positiveInt(value) {
  return Number.isSafeInteger(value) && value > 0 ? value : null;
}

function cliKey(value) {
  return String(value ?? "").trim().toLowerCase();
}

function modelKeys(model) {
  return String(model ?? "").trim().toLowerCase();
}

export function modelCacheOverride(catalog, cli, model) {
  const entry = catalog?.clis?.[cliKey(cli)];
  const wanted = modelKeys(model);
  if (!entry || !wanted || wanted === "default") return null;
  const items = Array.isArray(entry.models?.items) ? entry.models.items : [];
  const item = items.find((candidate) => {
    const names = [candidate.id, candidate.full, ...(candidate.aliases || [])].filter(Boolean).map(modelKeys);
    return names.includes(wanted);
  });
  return positiveInt(item?.cache_ttl_ms);
}

export function resolveCacheTtl({ member = {}, teamMember = null, sessionReset = {}, catalog = null } = {}) {
  if (teamMember?.cache_ttl_ms === 0) return { cache_ttl_ms: null, cache_ttl_source: "disabled" };
  const cli = cliKey(member.cli);
  const model = modelKeys(member.model);
  const byCli = sessionReset.cache_ttl_by_cli && typeof sessionReset.cache_ttl_by_cli === "object"
    ? sessionReset.cache_ttl_by_cli : {};
  const byModel = sessionReset.cache_ttl_by_model && typeof sessionReset.cache_ttl_by_model === "object"
    ? sessionReset.cache_ttl_by_model : {};
  const candidates = [
    [positiveInt(teamMember?.cache_ttl_ms), "member:team.json"],
    [modelCacheOverride(catalog, cli, model), "model:cli-catalog"],
    [positiveInt(byModel[`${cli}:${model}`] ?? byModel[model]), "model:policy.json"],
    [positiveInt(catalog?.clis?.[cli]?.cache_ttl_ms), "cli:cli-catalog"],
    [positiveInt(byCli[cli]), "cli:policy.json"],
    [positiveInt(sessionReset.cache_ttl_ms), "baseline"],
  ];
  for (const [ms, source] of candidates) {
    if (ms != null) return { cache_ttl_ms: ms, cache_ttl_source: source };
  }
  return { cache_ttl_ms: null, cache_ttl_source: "unset" };
}

// `activity_ms` is the last activity inside the *current* agent session. A
// session without any recorded activity is treated as cold and never triggers
// a TTL reset (there is no cache to lose or preserve).
export function classifySessionCache({ ttl_ms, expiry_lead_ms, on_expiry, activity_ms, now }) {
  const ttl = positiveInt(ttl_ms);
  const lead = Math.max(0, Number.isSafeInteger(expiry_lead_ms) ? expiry_lead_ms : DEFAULT_CACHE_EXPIRY_LEAD_MS);
  const clock = Number.isFinite(now) ? now : Date.now();
  const activity = Number.isFinite(activity_ms) ? activity_ms : null;
  if (ttl == null || activity == null) {
    return {
      enabled: false,
      ttl_ms: ttl,
      expiry_lead_ms: lead,
      on_expiry: Boolean(on_expiry),
      age_ms: null,
      remaining_ms: null,
      hot: false,
      expiring: false,
      expired: false,
      reset_due: false,
    };
  }
  const age = Math.max(0, clock - activity);
  const remaining = ttl - age;
  const expired = remaining <= 0;
  const expiring = !expired && remaining <= lead;
  return {
    enabled: true,
    ttl_ms: ttl,
    expiry_lead_ms: lead,
    on_expiry: Boolean(on_expiry),
    age_ms: age,
    remaining_ms: remaining,
    hot: !expired && !expiring,
    expiring,
    expired,
    reset_due: Boolean(on_expiry) && (expired || expiring),
  };
}

export function resolveSessionCache({ member, teamMember, sessionReset, catalog, activity_ms, now }) {
  const { cache_ttl_ms, cache_ttl_source } = resolveCacheTtl({ member, teamMember, sessionReset, catalog });
  const state = classifySessionCache({
    ttl_ms: cache_ttl_ms,
    expiry_lead_ms: sessionReset.cache_expiry_lead_ms,
    on_expiry: sessionReset.on_expiry,
    activity_ms,
    now,
  });
  return { ...state, cache_ttl_source };
}

// Opt-in overnight/long-idle reset for protected lead/coordinator sessions.
// Disabled by default (null): a lead's live conversation is never silently
// cleared by short cache TTLs or thread switches. Only a recorded positive
// activity timestamp idle for at least the configured hours is eligible.
export function isLeadStaleResetDue({ sessionReset = {}, activity_ms, now } = {}) {
  const hours = sessionReset?.lead_stale_reset_hours;
  if (typeof hours !== "number" || !Number.isFinite(hours) || hours <= 0) return false;
  if (typeof activity_ms !== "number" || !Number.isFinite(activity_ms)) return false;
  const clock = Number.isFinite(now) ? now : Date.now();
  return clock - activity_ms >= hours * 3_600_000;
}
