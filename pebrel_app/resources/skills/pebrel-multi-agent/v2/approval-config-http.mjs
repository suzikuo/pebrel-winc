import fs from "node:fs";
import path from "node:path";
import { APPROVAL_MODES, approvalPolicyErrors, effectiveOrchConfig, loadOrchConfig, normalizeApprovalPolicy } from "./orch-config.mjs";
import { conptyPayload, APPROVER_PANE_ACTIONS } from "./approver-conpty.mjs";

// Both writers merge against the latest roster. Only a missing file means an empty team.
export function persistApprovalConfig(bus, mode, policy, writeAtomic) {
  const file = path.join(bus, "team.json");
  let team = {};
  try {
    team = JSON.parse(fs.readFileSync(file, "utf8").replace(/^\uFEFF/, ""));
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
  }
  if (!team || typeof team !== "object" || Array.isArray(team)) throw new Error("invalid_team_json");
  if (mode) team.approval_mode = mode;
  if (policy) team.approval_policy = { ...normalizeApprovalPolicy(team.approval_policy), ...policy };
  writeAtomic(file, team, 0o644);
}

export function offlineApprovalConfig(bus, unavailable = false) {
  const disk = loadOrchConfig(bus);
  const { mode, mode_source: source, approval: policy } = effectiveOrchConfig(disk, {}, {});
  return {
    ok: true,
    mode,
    approval_mode: mode,
    mode_source: source,
    policy,
    approval_policy: policy,
    config: { mode, policy },
    escalation: {
      unattended_mode: policy.unattended_mode === true,
      timeout_sec: policy.escalation_timeout_sec,
      timeout_action: "deny",
    },
    approval_engine: { state: unavailable ? "unavailable" : "not_started", mode },
    conpty: conptyPayload(mode),
    conpty_pane_id: null,
    daemon_offline: true,
    source,
  };
}

export function onlineApprovalConfig(config) {
  const mode = config.mode || config.approval_mode;
  return {
    approval_engine: { state: "online", mode },
    conpty: conptyPayload(mode),
    ...config,
    daemon_offline: false,
  };
}

export function approvalUpdate(body, lifecycleOnly) {
  if (lifecycleOnly) {
    return typeof body?.enabled === "boolean" ? { request: { enabled: body.enabled } } : { error: "invalid_approver_conpty_enabled" };
  }
  const rawMode = body?.mode ?? body?.approval_mode ?? null;
  const mode = rawMode == null ? null : String(rawMode).trim().toLowerCase();
  if (mode !== null && !APPROVAL_MODES.has(mode)) return { error: "invalid_approval_mode" };

  const hasPolicy = body?.policy !== undefined || body?.approval_policy !== undefined;
  const rawPolicy = body.policy ?? body.approval_policy;
  if (hasPolicy && (!rawPolicy || typeof rawPolicy !== "object" || Array.isArray(rawPolicy))) return { error: "invalid_approval_policy" };
  const policy = hasPolicy ? normalizeApprovalPolicy(rawPolicy) : null;
  if (policy) {
    const errors = approvalPolicyErrors(policy);
    if (errors.length) return { error: "invalid_approval_policy", errors };
  }
  const action = body?.approver_pane_action ?? null;
  if (action !== null && !APPROVER_PANE_ACTIONS.has(action)) return { error: "invalid_approver_pane_action" };
  if (!mode && !policy && !action) return { error: "nothing_to_update" };
  return {
    mode,
    policy,
    request: {
      ...(mode ? { mode } : {}),
      ...(policy ? { policy } : {}),
      ...(action ? { approver_pane_action: action } : {}),
    },
  };
}
