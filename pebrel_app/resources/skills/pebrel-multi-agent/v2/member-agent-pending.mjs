import { applyMemberSettings, memberSettingOverrides } from "./member-settings.mjs";
// Staged "next start" Agent configuration for coordinator seats.
// The running member row stays untouched until a fresh launch actually uses the
// staged config; re-binding the same session never migrates it.

export const AGENT_FIELDS = ["cli", "model", "mode", "effort"];

const text = (value) => (value == null ? "" : String(value).trim());
const nullish = (value) => {
  const value2 = text(value);
  return value2 ? value2 : null;
};

export function agentFieldsOf(member) {
  return {
    cli: text(member?.cli) || "default",
    model: text(member?.model) || "default",
    mode: nullish(member?.mode),
    effort: nullish(member?.effort),
  };
}

export function pendingAgentOf(member) {
  const raw = member?.pending_agent;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const cli = text(raw.cli);
  const model = text(raw.model);
  if (!cli && !model) return null;
  return {
    cli: cli || null,
    model: model || "default",
    mode: raw.mode === undefined ? null : nullish(raw.mode),
    effort: raw.effort === undefined ? null : nullish(raw.effort),
    ...(raw.saved_at ? { saved_at: String(raw.saved_at) } : {}),
  };
}

// Effective roster entry for the next launch/spawn (falls back to live fields).
export function applyPendingAgent(member) {
  if (!member || typeof member !== "object") return member;
  const pending = pendingAgentOf(member);
  if (!pending) return member;
  return {
    ...member,
    ...(pending.cli ? { cli: pending.cli } : {}),
    model: pending.model || member.model,
    mode: pending.mode,
    effort: pending.effort,
  };
}

export function isCoordinatorMember(member) {
  return Boolean(member) && (member.is_coordinator === true || member.id === "lead");
}

function normalizedField(member, field) {
  if (field === "cli" || field === "model") return text(member?.[field]) || (field === "model" ? "default" : "");
  return nullish(member?.[field]);
}

// PUT /team must never let a roster save overwrite the live projection of a
// coordinator. Existing coordinator edits are staged as pending_agent instead.
export function normalizeRosterPendingAgents(nextTeam, previousTeam, { now = new Date().toISOString() } = {}) {
  if (!nextTeam || !Array.isArray(nextTeam.members)) return nextTeam;
  const previousById = new Map((Array.isArray(previousTeam?.members) ? previousTeam.members : []).map((m) => [m?.id, m]));
  for (const member of nextTeam.members) {
    if (!member || !isCoordinatorMember(member)) continue;
    const previous = previousById.get(member.id);
    if (!previous) continue;
    const changed = AGENT_FIELDS.some((field) => normalizedField(member, field) !== normalizedField(previous, field));
    if (changed) {
      const pending = {
        cli: text(member.cli),
        model: text(member.model) || "default",
        mode: nullish(member.mode),
        effort: nullish(member.effort),
        saved_at: now,
      };
      for (const field of AGENT_FIELDS) {
        if (Object.hasOwn(previous, field)) member[field] = previous[field];
        else delete member[field];
      }
      member.pending_agent = pending;
    } else if (!pendingAgentOf(member) && pendingAgentOf(previous)) {
      member.pending_agent = previous.pending_agent;
    }
  }
  return nextTeam;
}

function pendingMatchesLaunched(pending, effective, raw = null) {
  if (!pending) return false;
  if (pending.cli && effective.cli !== pending.cli) return false;
  if (pending.model && effective.model !== pending.model) return false;
  // mode/effort explicitly staged as null mean "clear". Only legacy records
  // that never carried those keys treat the fields as unconstrained.
  const source = raw && typeof raw === "object" && !Array.isArray(raw) ? raw : null;
  if (source && Object.hasOwn(source, "mode") && effective.mode !== pending.mode) return false;
  if (source && Object.hasOwn(source, "effort") && effective.effort !== pending.effort) return false;
  return true;
}

// Publish the config a newly created session actually launched with. A matching
// staged value is applied and cleared; a newer staged value written while the
// session was starting stays staged for the following start.
export function applyLaunchedAgent(team, memberId, launched) {
  if (!team || !Array.isArray(team.members)) return null;
  const member = team.members.find((entry) => entry?.id === memberId);
  if (!member) return null;
  const effective = agentFieldsOf(launched ?? member);
  member.cli = effective.cli;
  member.model = effective.model;
  member.mode = effective.mode;
  member.effort = effective.effort;
  const pending = pendingAgentOf(member);
  const applied = Boolean(pending && pendingMatchesLaunched(pending, effective, member.pending_agent));
  if (applied) delete member.pending_agent;
  return { applied, agent: effective, pending_next_start: pendingAgentOf(member) };
}

// Compatibility helper: only promotes the roster live fields when the pending
// config exactly matches the launched session (same-session rebind returns null).
export function commitPendingAgentIfMatches(team, memberId, launched) {
  if (!team || !Array.isArray(team.members)) return null;
  const member = team.members.find((entry) => entry?.id === memberId);
  const pending = pendingAgentOf(member);
  if (!pending) return null;
  const effective = agentFieldsOf(launched ?? member);
  if (!pendingMatchesLaunched(pending, effective, member.pending_agent)) return null;
  const applied = applyLaunchedAgent(team, memberId, effective);
  return { applied: true, agent: applied.agent };
}

export function buildNextStartAgent(member, patch = {}) {
  const input = patch && typeof patch === "object" && !Array.isArray(patch) ? patch : {};
  const cli = text(input.cli);
  const model = text(input.model);
  if (!cli || !model) return { ok: false, error: "invalid_agent_config", detail: "cli and model are required" };
  if (cli.length > 64 || model.length > 200) return { ok: false, error: "invalid_agent_config", detail: "cli or model too long" };
  const base = agentFieldsOf(applyPendingAgent(member));
  const sameCli = cli === base.cli;
  const desired = {
    cli,
    model,
    mode: input.mode !== undefined ? nullish(input.mode) : (sameCli ? base.mode : null),
    effort: input.effort !== undefined ? nullish(input.effort) : (sameCli ? base.effort : null),
  };
  return { ok: true, desired };
}

export function stageNextStartAgentOnTeam(team, memberId, patch, { now = new Date().toISOString() } = {}) {
  if (!team || !Array.isArray(team.members)) return { ok: false, error: "member_not_found" };
  const member = team.members.find((entry) => entry?.id === memberId);
  if (!member) return { ok: false, error: "member_not_found" };
  if (!isCoordinatorMember(member)) return { ok: false, error: "lead_only" };
  const built = buildNextStartAgent(member, patch);
  if (!built.ok) return built;
  try {
    applyMemberSettings(member, memberSettingOverrides(patch), null);
  } catch (error) {
    return { ok: false, error: error.code };
  }
  const live = agentFieldsOf(member);
  const sameAsLive = AGENT_FIELDS.every((field) => normalizedField(built.desired, field) === normalizedField(live, field));
  if (sameAsLive) delete member.pending_agent;
  else member.pending_agent = { ...built.desired, saved_at: now };
  return { ok: true, member, desired: built.desired, pending_next_start: pendingAgentOf(member) };
}

export function nextStartAgentProjection(member, live = null) {
  const pending = pendingAgentOf(member);
  const current = live
    ? { ...agentFieldsOf(live), state: live.state ?? null, pane_id: live.pane_id ?? null, online: live.pane_id != null || live.online === true }
    : { ...agentFieldsOf(member), state: "offline", pane_id: null, online: false };
  return {
    member_id: member?.id ?? live?.id ?? null,
    current_live: current,
    pending_next_start: pending,
    apply_timing: "next_start",
    restart_required: Boolean(pending),
  };
}
