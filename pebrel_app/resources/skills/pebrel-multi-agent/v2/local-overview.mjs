import { contextLimit, configuredContextLimit } from './headless-guard.mjs';
import { resolveCacheTtl } from "./cache-policy.mjs";
import { resolveCollaborationRoute } from "./collaboration.mjs";
import { memberKeepaliveEnabled } from "./keepalive.mjs";
import { effectiveOrchConfig, loadOrchConfig } from "./orch-config.mjs";
import { channelInfo, loadCatalog } from '../scripts/cli-catalog.mjs';
import { pendingAgentOf } from './member-agent-pending.mjs';
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { readTeamActivity } from "./team-activity.mjs";
import { applyMemberSettings, memberSettings } from "./member-settings.mjs";
import { readJobs, readRuns } from "./orch-history.mjs";

export function readRoster(bus) {
  if (!bus) return { team: null, error: "roster_unavailable" };
  try {
    const team = JSON.parse(fs.readFileSync(path.join(bus, "team.json"), "utf8").replace(/^\uFEFF/, ""));
    return Array.isArray(team?.members) ? { team } : { team: null, error: "roster_invalid" };
  } catch (error) {
    return { team: null, error: error instanceof SyntaxError ? "roster_invalid" : "roster_unavailable" };
  }
}

function historyError(error) {
  if (error.code === "ENOENT") return "history_missing";
  if ([5, 6].includes(error.errcode & 255)) return "history_locked";
  if (["EACCES", "EPERM"].includes(error.code) || [3, 8, 14].includes(error.errcode & 255)) return "history_unavailable";
  return "history_invalid";
}

function historyView(db, view, runId, degradation, projectId, activityLimit) {
  const result = {};
  db.exec("BEGIN");
  const queries = {
    activity: () => readTeamActivity(db, projectId, activityLimit),
    runs: () => readRuns(db),
    jobs: () => readJobs(db, runId).map((job) => ({ ...job, historical: true })),
  };
  for (const name of Object.keys(queries)) {
    if (view !== "snapshot" && view !== name) continue;
    try { result[name] = queries[name](); } catch (error) {
      const reason = /no such (table|column)/i.test(error.message) ? "history_schema" : historyError(error);
      if (!degradation.includes(reason)) degradation.push(reason);
    }
  }
  return result;
}

function readHistory(project, view, runId, degradation, activityLimit) {
  const { bus, id } = project;
  if (!bus) {
    degradation.push("history_unavailable");
    return {};
  }
  const file = path.join(bus, "v2", "state.sqlite");
  let db;
  try {
    // SQLite WAL locking requires a local filesystem. The Windows Hub must not
    // try to open a guest database via the WSL share while its host may write it.
    if ((process.platform === "win32" && bus.startsWith("\\\\")) ||
        (process.platform === "linux" && fs.statfsSync(path.dirname(file)).type === 0x01021997)) {
      degradation.push("history_unavailable");
      return {};
    }
    fs.accessSync(file, fs.constants.R_OK);
    const sqlite = process.getBuiltinModule("node:sqlite");
    if (!sqlite) {
      degradation.push("history_unavailable");
      return {};
    }
    const hasJournal = () => ["-wal", "-shm", "-journal"].some((suffix) => fs.statSync(file + suffix, { throwIfNoEntry: false }));
    if (!hasJournal()) {
      // A checkpointed WAL database can acquire empty sidecars even on a
      // read-only open. Check that this immutable view survived any concurrent
      // writer start before using it, and use SQLite locking when a WAL exists.
      const before = fs.statSync(file, { bigint: true });
      const url = pathToFileURL(file);
      url.searchParams.set("immutable", "1");
      db = new sqlite.DatabaseSync(url, { readOnly: true, timeout: 0 });
      const errors = [];
      const data = historyView(db, view, runId, errors, id, activityLimit);
      db.close();
      db = null;
      const after = fs.statSync(file, { bigint: true });
      if (before.ino === after.ino && before.ctimeNs === after.ctimeNs && before.mtimeNs === after.mtimeNs && !hasJournal()) {
        degradation.push(...errors);
        return data;
      }
    }
    db = new sqlite.DatabaseSync(file, { readOnly: true, timeout: 0 });
    return historyView(db, view, runId, degradation, id, activityLimit);
  } catch (error) {
    degradation.push(historyError(error));
    return {};
  } finally {
    db?.close();
  }
}

export function updateOfflineMember(project, id, body, { readTeamFile, writeJsonAtomic, isWsl }) {
  if (!project.bus) {
    return { status: 503, body: { ok: false,
      error: isWsl ? "wsl_daemon_offline_9p_unavailable" : "daemon_offline_team_unavailable" } };
  }
  const { team } = readTeamFile(project.bus);
  const seed = team?.members?.find(entry => entry?.id === id);
  if (!seed) return { status: 404, body: { ok: false, error: "member_not_found" } };
  if (id === "approver" || seed.is_approver === true) {
    return { status: 409, body: { ok: false, error: "approver_protected" } };
  }
  const { settings, agent } = memberSettings(seed, seed, body);
  applyMemberSettings(seed, settings, agent);
  writeJsonAtomic(path.join(project.bus, "team.json"), { ...team, updated_at: new Date().toISOString() }, 0o644);
  const overview = localOverview(project, { view: "members" });
  return { status: 200, body: { ok: true,
    member: overview.members?.find(member => member.id === id) ?? null, restarted: false } };
}

export function localOverview(project, { view = "snapshot", runId = null, daemonStatus, roster, activityLimit } = {}) {
  const snapshot = { ok: true };
  const degradation = [];
  if (daemonStatus === "unreachable") degradation.push("daemon_unreachable");
  if (view === "snapshot" || view === "members") {
    const { team, error } = roster ?? readRoster(project.bus);
    if (error) degradation.push(error);
    let policyLimit;
    try {
      policyLimit = JSON.parse(fs.readFileSync(path.join(project.bus, 'policy.json'), 'utf8').replace(/^\uFEFF/, '')).context_limit_tokens;
    } catch { /* Optional project policy. */ }
    const config = team && project.bus ? effectiveOrchConfig(loadOrchConfig(project.bus)) : null;
    const members = (team?.members || []).filter(member => typeof member?.id === "string");
    const reviewer = resolveCollaborationRoute(members, team, "review");
    snapshot.members = members.map((member) => ({
      ...channelInfo(member.cli, member), last_input_tokens: null, context_limit_tokens: contextLimit(member, null, policyLimit),
      configured_context_limit_tokens: configuredContextLimit(member),
      last_session_active_at: null,
      ...resolveCacheTtl({ member, teamMember: member, sessionReset: config?.session_reset, catalog: loadCatalog() }),
      configured_cache_ttl_ms: member.cache_ttl_ms ?? null,
      auto_ttl_reset: false,
      keepalive_enabled: Boolean(config && memberKeepaliveEnabled(member, member, config.keepalive, reviewer)),
      configured_keepalive_enabled: member.keepalive_enabled ?? null,
      id: member.id, role: member.role, cli: member.cli, model: member.model ?? "default", mode: member.mode ?? null,
      effort: member.effort ?? null, persona: member.persona ?? "", worktree: member.worktree ?? null,
      branch: member.branch ?? null, is_coordinator: member.id === "lead" || member.is_coordinator === true,
      is_approver: member.id === "approver" || member.is_approver === true, on_leave: member.on_leave === true,
      pending_next_start: pendingAgentOf(member),
      pane_id: null, window_id: null, current_job_id: null, state: "offline", updated_at: member.updated_at ?? null,
    }));
  }
  if (view !== "members") {
    const history = readHistory(project, view, runId, degradation, activityLimit);
    if (view === "snapshot" || view === "activity") Object.assign(snapshot, history.activity ?? { activity_events: [], active_alerts: 0 });
    if (view === "snapshot" || view === "runs") snapshot.runs = history.runs ?? [];
    if (view === "snapshot" || view === "jobs") snapshot.jobs = history.jobs ?? [];
  }
  if (view === "snapshot") Object.assign(snapshot, {
    seq: null, recent_messages: [], threads: [], merge_queue: [], pending_approvals: [], recent_audit: [],
  });
  return {
    ...snapshot, source: "local", daemon_offline: daemonStatus === "offline", daemon_status: daemonStatus,
    degraded: degradation.length > 0, degradation,
  };
}

export function dismissFromRoster(team, id) {
  const next = { ...team, members: team.members.filter((member) => member?.id !== id), updated_at: new Date().toISOString() };
  // Keep the intent with the roster in the same atomic write. Only the daemon
  // consumes it, so an offline dismissal leaves the historical DB untouched.
  next.dismissed_member_ids = [...new Set([...dismissedRosterIds(team), id])];
  return next;
}

export function dismissedRosterIds(team) {
  if (!Array.isArray(team?.members) || !Array.isArray(team.dismissed_member_ids)) return [];
  const active = new Set(team.members.map((member) => member?.id));
  return team.dismissed_member_ids.filter((id) => typeof id === "string" && !active.has(id));
}

export function memberProtection(id, ...records) {
  if (id === "lead" || records.some((member) => member?.is_coordinator === true)) return "coordinator_protected";
  if (id === "approver" || records.some((member) => member?.is_approver === true)) return "approver_protected";
  return null;
}
