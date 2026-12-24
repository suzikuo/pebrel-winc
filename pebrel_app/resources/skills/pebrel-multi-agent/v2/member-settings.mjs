import { switchTarget } from "./member-quota-signals.mjs";

const options = {
  context_limit_tokens: value => Number.isSafeInteger(value) && value > 0,
  cache_ttl_ms: value => Number.isSafeInteger(value) && value >= 0 && value <= 2147483647,
  keepalive_enabled: value => typeof value === "boolean",
};

function invalid(code) {
  return Object.assign(new Error(code), { code, status: 400 });
}

export function memberSettingOverrides(input) {
  if (!input || typeof input !== "object" || Array.isArray(input)) throw invalid("invalid_request");
  const settings = {};
  for (const [key, valid] of Object.entries(options)) {
    if (!Object.hasOwn(input, key)) continue;
    const value = input[key];
    if (value !== null && !valid(value)) throw invalid(`invalid_${key}`);
    settings[key] = value;
  }
  return settings;
}

export function memberSettings(seed, member, input) {
  const settings = memberSettingOverrides(input);
  const hasAgent = ["cli", "model", "channel"].some(key => Object.hasOwn(input, key));
  for (const key of ["cli", "model"]) {
    if (Object.hasOwn(input, key) && typeof input[key] !== "string") throw invalid("invalid_request");
  }
  if (!hasAgent && Object.keys(settings).length === 0) throw invalid("invalid_context_limit_tokens");
  return { settings, agent: hasAgent ? switchTarget(seed, member, input) : null };
}

export function applyMemberSettings(seed, settings, agent) {
  if (agent) {
    Object.assign(seed, agent, { rpc: agent.channel === "rpc" });
    delete seed.transport;
  }
  for (const [key, value] of Object.entries(settings)) {
    if (value === null) delete seed[key];
    else seed[key] = value;
  }
}
