import { randomUUID } from "node:crypto";

// The team's existing event journal owns activity retention and ordering.
const DURABLE_LIMIT = 2000;
const KIND = "team.activity";

export const TEAM_ACTIVITY_INDEXES = `
CREATE INDEX IF NOT EXISTS idx_team_activity_id ON events(entity_id) WHERE kind = 'team.activity';
CREATE INDEX IF NOT EXISTS idx_team_activity_seq ON events(seq) WHERE kind = 'team.activity';
CREATE INDEX IF NOT EXISTS idx_team_activity_active ON events(json_extract(payload_json, '$.alert_key'))
  WHERE kind = 'team.activity' AND json_extract(payload_json, '$.active') = 1;
`;

export function activityLimit(value) {
  const limit = Number(value ?? 50);
  return Number.isSafeInteger(limit) && limit > 0 ? Math.min(limit, 200) : 50;
}

export async function mergeProjectActivity(projects, readProjectOverview, requestedLimit) {
  const limit = activityLimit(requestedLimit);
  const views = await Promise.all(projects.map(project => readProjectOverview(project, "activity", `?limit=${limit}`)));
  const activity_events = views.flatMap(view => view.activity_events ?? [])
    .sort((a, b) => b.ts.localeCompare(a.ts) || b.seq - a.seq || a.project_id.localeCompare(b.project_id))
    .slice(0, limit);
  return { ok: true, activity_events, active_alerts: views.reduce((sum, view) => sum + (view.active_alerts ?? 0), 0) };
}

export function readTeamActivity(db, projectId, limit = 50) {
  const activity_events = db.prepare(`SELECT seq, created_at, payload_json FROM events
    WHERE kind = 'team.activity' ORDER BY COALESCE(json_extract(payload_json, '$.ts'), created_at) DESC, seq DESC LIMIT ?`).all(activityLimit(limit))
    .map(row => {
      const { alert_key, ...payload } = JSON.parse(row.payload_json);
      return { ...payload, seq: row.seq, ts: payload.ts ?? row.created_at, project_id: projectId };
    });
  const active_alerts = db.prepare(`SELECT COUNT(*) AS count FROM events
    WHERE kind = 'team.activity' AND json_extract(payload_json, '$.active') = 1`).get().count;
  return { activity_events, active_alerts };
}

export function createTeamActivity(store, projectId) {
  const db = store.db;
  const existing = db.prepare("SELECT 1 FROM events WHERE kind = 'team.activity' AND entity_id = ?");
  const resolve = db.prepare(`UPDATE events SET payload_json = json_set(payload_json, '$.active', json('false'))
    WHERE kind = 'team.activity' AND json_extract(payload_json, '$.alert_key') = ?
      AND json_extract(payload_json, '$.active') = 1`);
  const prune = db.prepare(`DELETE FROM events WHERE kind = 'team.activity'
    AND seq <= (SELECT seq FROM events WHERE kind = 'team.activity' ORDER BY seq DESC LIMIT 1 OFFSET ?)`);
  const observed = new Map();

  function record(category, kind, memberId, summary, {
    severity = "info", alertKey = null, id = null, ts = null, detail = {}
  } = {}) {
    const eventId = id ?? randomUUID();
    if (id && existing.get(id)) return;
    store.withTx(emit => {
      if (alertKey) resolve.run(alertKey);
      emit(KIND, "team_activity", eventId, { id: eventId, member_id: memberId ?? null, category,
        kind, severity, active: Boolean(alertKey), summary, detail,
        ...(ts ? { ts } : {}), ...(alertKey ? { alert_key: alertKey } : {}) });
      prune.run(DURABLE_LIMIT);
    });
  }

  function onEvent(event) {
    const payload = event.payload;
    const memberId = event.entity_id;
    switch (event.kind) {
      case "member.quota_paused":
        record("alert", "quota_paused", memberId, `${memberId} 等待额度或限流恢复`, {
          severity: "warning", alertKey: `quota:${memberId}`,
          detail: { reason: payload.quota_reason ?? "provider_quota", resume_at: payload.resume_at },
        });
        break;
      case "member.agent_ready":
        resolve.run(`quota:${memberId}`);
        break;
      case "approval.pending":
        record("alert", "approval_blocked", payload.member_id, `${payload.member_id ?? "团队"} 等待权限审批`, {
          severity: "warning", alertKey: `approval:${payload.id}`, detail: { approval_id: payload.id },
        });
        break;
      case "approval.decided":
        if (payload.source !== "acp" || payload.status === "dismissed") resolve.run(`approval:${payload.id}`);
        break;
      case "member.next_start_agent_applied":
        record("agent", "agent_changed", memberId, `${memberId} 已应用 Agent 配置`, {
          detail: { cli: payload.agent?.cli, model: payload.agent?.model, channel: payload.agent?.channel },
        });
        break;
      case "turn.ended":
        resolve.run(`recovery:${payload.member_id}`);
        break;
      case "recovery.scheduled":
      case "recovery.circuit_open":
        if (payload.member_id) record("alert", "recovery_blocked", payload.member_id,
          `${payload.member_id} 触发卡顿恢复`, { severity: "warning", alertKey: `recovery:${payload.member_id}`,
            detail: { job_id: payload.job_id, reason: payload.reason } });
        break;
      case "recovery.resident_restarted":
        record("alert", "process_restarted", memberId, `${memberId} 的进程已自动重启`);
        resolve.run(`exit:${memberId}`);
        break;
    }
  }

  // Sessions expose a small, ordered ring of notable provider events. This
  // cursor avoids any database work for unchanged runtime observations.
  function observeProvider(memberId, pane) {
    if (!pane?.rpc_session || !pane.activity_notices?.length) return;
    const last = observed.get(memberId);
    let seq = last?.session === pane.rpc_session ? last.seq : 0;
    for (const notice of pane.activity_notices) {
      if (notice.seq <= seq) continue;
      const id = `${pane.rpc_session}:${notice.seq}`;
      const ts = new Date(notice.at).toISOString();
      if (notice.kind === "cache_miss") {
        record("cache", "cache_miss", memberId, `${memberId} 可能发生缓存失效`, {
          id, ts, severity: "warning", detail: notice.detail,
        });
      } else if (notice.kind === "compact") {
        record("reset_compact", "compact", memberId, `${memberId} 已压缩会话上下文`, {
          id, ts, detail: notice.detail,
        });
      }
      seq = notice.seq;
    }
    observed.set(memberId, { session: pane.rpc_session, seq });
  }

  return { record, onEvent, observeProvider, clear: key => resolve.run(key),
    read: limit => readTeamActivity(db, projectId, limit) };
}
