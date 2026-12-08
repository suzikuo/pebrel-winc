import { esc, icon } from "./dom.js";

const MERGE_STATUS_LABEL = {
  queued: "排队中",
  pending: "排队中",
  waiting_clean_main: "待主仓干净",
  rebasing: "变基中",
  verifying: "门禁验证",
  merging: "快进合入",
  merged: "已合入",
  conflict: "冲突",
  failed: "失败",
  cancelled: "已取消",
};

const RETRYABLE = new Set(["conflict", "failed", "cancelled"]);
const CANCELLABLE = new Set(["queued", "pending", "rebasing", "verifying", "merging", "waiting_clean_main"]);

function statusBadge(status) {
  const s = String(status || "").toLowerCase();
  const cls = s === "merged" ? "badge-job" : ["conflict", "failed", "cancelled"].includes(s) ? "badge-warn" : "";
  return `<span class="badge ${cls}">${esc(MERGE_STATUS_LABEL[s] || s || "未知")}</span>`;
}

function repoName(root) {
  const parts = String(root || "").split(/[\\/]+/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : "";
}

function conflictsOf(row) {
  try {
    const list = JSON.parse(row.conflict_files_json || "[]");
    return Array.isArray(list) ? list.map(String) : [];
  } catch {
    return [];
  }
}

export function mergeCount(snap) {
  return Array.isArray(snap?.merge_queue) ? snap.merge_queue.length : 0;
}

function mergeRow(m, busy) {
  const conflicts = conflictsOf(m);
  const attempt = Number(m.attempt_count || 0);
  const working = busy === String(m.id);
  const actions = [];
  if (!working && RETRYABLE.has(m.status)) {
    actions.push(`<button type="button" class="btn btn-ghost btn-xs" data-action="merge-retry" data-id="${esc(m.id)}">重试</button>`);
  }
  if (!working && CANCELLABLE.has(m.status)) {
    actions.push(`<button type="button" class="btn btn-ghost btn-xs" data-action="merge-cancel" data-id="${esc(m.id)}">取消</button>`);
  }
  return `
    <div class="merge-row" data-state="${esc(m.status || "")}">
      <div class="merge-row-head">
        <span class="merge-title"><code>#${esc(m.id)}</code> ${esc(m.branch || "(no branch)")}</span>
        ${statusBadge(m.status)}
      </div>
      <div class="merge-row-meta">
        <span>${icon("folder")}${esc(repoName(m.repo_root) || "-")}</span>
        <span>${icon("grid")}job:${esc(m.job_id)}</span>
        <span>${icon("users")}${esc(m.member_id)}</span>
        ${attempt > 0 ? `<span>第 ${attempt} 次尝试</span>` : ""}
        ${m.diff_stat ? `<span>${esc(m.diff_stat)}</span>` : ""}
      </div>
      ${
        conflicts.length
          ? `<div class="merge-conflicts">${icon("alert")}冲突文件：${conflicts.map((f) => `<code>${esc(f)}</code>`).join(" ")}</div>`
          : ""
      }
      ${m.verify_output ? `<details class="merge-verify"><summary>门禁输出</summary><pre>${esc(m.verify_output)}</pre></details>` : ""}
      ${actions.length || working ? `<div class="merge-actions">${actions.join("")}${working ? `<span class="muted small">处理中…</span>` : ""}</div>` : ""}
    </div>`;
}

export function renderMergeInner({ snap = null, offline = false, busy = "" } = {}) {
  if (!snap) {
    return offline
      ? `<div class="empty-inline">${icon("alert")}合并队列不可用（daemon 离线）</div>`
      : `<div class="skeleton" style="height:140px"></div>`;
  }
  const items = Array.isArray(snap.merge_queue) ? snap.merge_queue : [];
  if (!items.length) {
    return `<div class="empty-inline">${icon("list")}暂无合并请求。成员 job_complete 会自动入队，或用 <code>orch merge-enqueue --job &lt;id&gt;</code>。</div>`;
  }
  return `<div class="merge-list">${items.map((m) => mergeRow(m, busy)).join("")}</div>`;
}

export function mergePanel(d) {
  return `
    <section class="panel glass" aria-labelledby="merge-title">
      <header class="panel-head">
        <h2 id="merge-title">${icon("merge")}合并队列</h2>
        <span class="muted small">串行 rebase → 门禁 → ff-only · SSE 实时刷新</span>
      </header>
      <div id="merge-inner">${renderMergeInner({
        snap: d.snapshot,
        offline: d.offline === true,
        busy: d.mergeBusy || "",
      })}</div>
    </section>`;
}
