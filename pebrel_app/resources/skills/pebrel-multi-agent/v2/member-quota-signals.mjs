import { channelInfo, getCli, normalizeCliName } from "../scripts/cli-catalog.mjs";

const hour = 3_600_000;
const quotaCodes = /^(?:429|rate[-_ ]limit(?:[-_ ](?:error|exceeded|reached))?|(?:insufficient[-_ ])?quota(?:[-_ ](?:exceeded|error))?|usage[-_ ]limit(?:[-_ ](?:exceeded|reached))?|resource_exhausted)$/i;
const quotaText = /\b(?:HTTP(?: status)?[ :]+429|(?:status(?: code)?|error(?: code)?)[ :]+429|too many requests|rate[- ]limit(?:ed| exceeded| reached)?|quota (?:exceeded|exhausted)|insufficient quota|usage limit(?: reached| exceeded)?)\b/i;

export function providerQuota(error) {
  const source = typeof error === "string" ? { message: error } : error;
  if (!source || typeof source !== "object") return null;
  const message = typeof source.message === "string" ? source.message.slice(0, 2048) : "";
  if (![source.status, source.statusCode, source.code, source.type, message].some((value) => quotaCodes.test(String(value ?? "")))
      && !quotaText.test(message)) return null;
  const header = (key) => source.headers?.[key] ?? source.headers?.get?.(key);
  return {
    resetAt: source.resume_at ?? source.reset_at ?? source.resetAt ?? header("x-ratelimit-reset"),
    retryAfter: source.retry_after ?? source.retryAfter ?? header("retry-after"),
    retryAfterMs: source.retry_after_ms ?? source.retryAfterMs,
    message,
  };
}

// Terminal fallback accepts known diagnostic rows from a new viewport on turn settlement.
const terminalDiagnostic = /^\s*[✗✘×●!⚠\uFE0F]*\s*(?:API Error: *(?:(?:HTTP )?429\b.*|(?:rate.limit|quota|usage limit)\b.*)|Error: *(?:HTTP )?429(?:\s*[-:]\s*.*|\s+Too Many Requests.*)?|You(?:'ve| have) (?:hit|reached) your (?:usage |rate )?limit\b.*|(?:Rate limit|Usage limit|Quota) (?:reached|exceeded)(?:[.:!].*)?)\s*$/i;

export function terminalQuotaRows(screen) {
  const rows = [];
  let fence = false;
  for (const row of String(screen ?? "").split(/\r?\n/)) {
    if (/^\s*(?:```|~~~)/.test(row)) fence = !fence;
    else if (!fence && terminalDiagnostic.test(row)) rows.push(row.trim());
  }
  return rows;
}

export function terminalQuota(screen, previous = []) {
  const remaining = new Map();
  for (const row of previous) remaining.set(row, (remaining.get(row) ?? 0) + 1);
  let newest;
  for (const row of terminalQuotaRows(screen)) {
    const count = remaining.get(row) ?? 0;
    if (count) remaining.set(row, count - 1);
    else newest = row;
  }
  return newest ? providerQuota({ code: 429, message: newest }) : null;
}

function numeric(value) {
  return /^(?:\d+(?:\.\d+)?|\.\d+)$/.test(String(value ?? "").trim()) ? Number(value) : NaN;
}

function time(value) {
  const count = numeric(value);
  if (Number.isFinite(count)) return count >= 1e12 ? count : count >= 1e9 ? count * 1000 : NaN;
  return typeof value === "string" ? Date.parse(value) : NaN;
}

export function resumeTime(signal, attempt, now, random = Math.random) {
  const wait = /\b(?:retry(?: after| in)|try again in|resets? in)\s+(\d+(?:\.\d+)?)\s*(ms|seconds?|secs?|s|minutes?|mins?|m|hours?|hrs?|h)\b/i.exec(signal?.message ?? "");
  const waitScale = { ms: 1, s: 1000, m: 60_000, h: hour };
  const writtenDelay = wait ? Number(wait[1]) * waitScale[wait[2].toLowerCase() === "ms" ? "ms" : wait[2][0].toLowerCase()] : NaN;
  const writtenReset = /\b(?:resets?|retry)\s+at\s+(\d{4}-\d{2}-\d{2}T[^\s)]+)/i.exec(signal?.message ?? "");
  const delay = [time(signal?.resetAt) - now, numeric(signal?.retryAfterMs), numeric(signal?.retryAfter) * 1000,
    time(signal?.retryAfter) - now, writtenDelay, time(writtenReset?.[1]) - now].find((value) => Number.isFinite(value) && value >= 0);
  const base = Math.min(7 * 24 * hour, Math.max(1000, delay ?? Math.min(hour, 30_000 * 2 ** Math.min(7, attempt - 1))));
  return Math.round(now + base + Math.max(0, Math.min(1, random())) * Math.min(5000, base / 10));
}

function targetError(code) {
  return Object.assign(new Error(code), { code, status: 400 });
}

export function switchTarget(seed, member, input) {
  let selected;
  if (Object.hasOwn(input, "fallback_index")) {
    if (!Number.isSafeInteger(input.fallback_index) || input.fallback_index < 0 || input.cli != null || input.model != null) {
      throw targetError("invalid_fallback");
    }
    selected = seed.fallbacks?.[input.fallback_index];
    if (!selected) throw targetError("unknown_fallback");
  } else {
    if (typeof input.model !== "string" && typeof input.cli !== "string" && !Object.hasOwn(input, "channel")) throw targetError("missing_switch_target");
    const cli = normalizeCliName(input.cli ?? member.cli);
    const sameCli = cli === normalizeCliName(member.cli);
    const model = input.model ?? (sameCli ? member.model : "default");
    selected = { cli, model, mode: sameCli ? member.mode : seed.mode, effort: sameCli ? member.effort : null };
  }
  const cli = normalizeCliName(selected.cli);
  const entry = getCli(cli);
  if (!entry?.acp && !entry?.mcp?.config_flag && !entry?.mcp?.extension_flag) throw targetError("switch_cli_unavailable");
  const model = selected.model || "default";
  if (typeof model !== "string" || !/^[a-z0-9][\w./:+-]{0,255}$/i.test(model)) throw targetError("invalid_switch_model");
  const configured = [seed, ...(seed.fallbacks ?? [])].some((item) => normalizeCliName(item.cli) === cli && (item.model || "default") === model);
  const catalogued = entry.models?.items?.some((item) => [item.id, ...(item.aliases ?? [])].includes(model));
  if (!configured && model !== "default" && !catalogued) throw targetError("switch_model_unavailable");
  // Read-only seats may only select a fallback that retains the original CLI and mode.
  if (["readonly", "plan"].includes(seed.mode) && (cli !== normalizeCliName(seed.cli) || selected.mode !== seed.mode)) {
    throw targetError("switch_permission_mode_mismatch");
  }
  const mode = selected.mode || null;
  if (mode && /bypass|yolo|dangerously/i.test(mode)) throw targetError("switch_permission_mode_mismatch");
  const sameCli = cli === normalizeCliName(member.cli);
  const supported = channelInfo(cli).supported_channels;
  const channel = Object.hasOwn(input, "channel") ? input.channel
    : selected.channel ?? (sameCli ? channelInfo(cli, { ...seed, channel: member.channel ?? seed.channel }).channel : supported[0]);
  if (!supported.includes(channel)) throw targetError("unsupported_channel");
  return { cli, model, channel, mode, effort: selected.effort || null };
}
