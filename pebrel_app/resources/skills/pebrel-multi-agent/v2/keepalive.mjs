import { uniquePaneIds } from "./pebrel-agent-session.mjs";

// One keepalive sweep. A pane's current session must have qualifying TTL
// activity before a keepalive can be sent; identity, activity and TTL are
// supplied by the daemon's authoritative runtime and cache policy.
export function createKeepaliveTick({
  keepalive,
  store,
  memberQuota,
  isKeepaliveTarget,
  listPanes,
  sessionCacheState,
  sendToPane,
  nowFn,
}) {
  return async function keepaliveTick() {
    if (!keepalive.enabled) return { ok: true, sent: 0, skipped: true, running_jobs: 0 };
    const running = store.listJobs().filter((job) => job.state === "running");
    if (running.length === 0) {
      keepalive.counts.clear();
      return { ok: true, sent: 0, skipped: false, running_jobs: 0 };
    }
    const jobIds = running.map((job) => job.id);
    const targets = new Set();
    let sent = 0;
    for (const member of store.listMembers()) {
      if (memberQuota.frozen(member.id)) continue;
      if (!isKeepaliveTarget(member)) {
        keepalive.counts.delete(member.id);
        continue;
      }
      targets.add(member.id);
      const previous = keepalive.counts.get(member.id) || 0;
      if (previous >= keepalive.maxCount) continue;

      // Refresh the actual target pane immediately before sending. Only a
      // trusted session with recorded activity in that same generation can
      // qualify; member-level activity and the keepalive itself prove nothing.
      const paneResult = await listPanes();
      if (!paneResult?.ok) continue;
      const pane = uniquePaneIds(paneResult.result?.panes || []).get(Number(member.pane_id));
      if (!pane || pane.ambiguous || pane.exited || pane.agent?.session_id == null
          || (pane.member_id != null && String(pane.member_id) !== String(member.id))) continue;
      const current = store.getMember(member.id);
      if (!current || Number(current.pane_id) !== Number(member.pane_id) || !isKeepaliveTarget(current)) continue;
      const cache = sessionCacheState(current, pane);
      if (!cache.enabled || cache.expired) continue;

      const count = previous + 1;
      const text =
        `[状态同步/缓存保活 ${count}/${keepalive.maxCount}] 当前仍有 ${running.length} 个任务执行中 ` +
        `(${jobIds.slice(0, 3).join(", ")}${running.length > 3 ? "…" : ""})，无需操作，回复 OK 即可。`;
      let result;
      try {
        result = await sendToPane(member.pane_id, member.window_id ?? null, text);
      } catch {
        result = { ok: false };
      }
      if (!result || result.ok === false) continue; // pane send failure: don't count, don't crash
      keepalive.counts.set(member.id, count);
      sent += 1;
      const timestamp = new Date(nowFn()).toISOString();
      try {
        store.db.prepare("UPDATE members SET last_active_at=?, updated_at=? WHERE id=?")
          .run(timestamp, timestamp, member.id);
      } catch {}
      try {
        store.recordAudit({
          actor: "scheduler:keepalive",
          action: "cache_keepalive",
          target: member.id,
          decision: "sent",
          rule: `count=${count}/${keepalive.maxCount}`,
          detail: `jobs=${jobIds.join(",")}`,
        });
      } catch {}
    }
    for (const id of [...keepalive.counts.keys()]) {
      if (!targets.has(id)) keepalive.counts.delete(id);
    }
    return { ok: true, sent, skipped: false, running_jobs: running.length };
  };
}
