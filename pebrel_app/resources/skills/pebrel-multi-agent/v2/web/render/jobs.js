import { esc, icon, fmtTime, fmtNum, JOB_STATE } from "./dom.js";

const STATE_ORDER = ["running", "queued", "review", "failed", "done", "cancelled"];
const ACTIVE_STATES = new Set(["assigned", "running"]);
const HISTORY_STATES = new Set(["done", "failed", "cancelled", "review"]);

function priorityOf(job) {
  return Number.isFinite(Number(job.priority)) ? Number(job.priority) : 0;
}

function backlogSort(a, b) {
  const pa = priorityOf(a);
  const pb = priorityOf(b);
  if (pa !== pb) return pb - pa;
  return String(a.created_at || "").localeCompare(String(b.created_at || ""));
}

export function activeSort(a, b) {
  const ra = a.state === "assigned" ? 0 : 1;
  const rb = b.state === "assigned" ? 0 : 1;
  if (ra !== rb) return ra - rb;
  const ta = Date.parse(a.assigned_at || a.updated_at || a.created_at) || 0;
  const tb = Date.parse(b.assigned_at || b.updated_at || b.created_at) || 0;
  if (ta !== tb) return tb - ta;
  return backlogSort(a, b);
}

function lastTouched(job) {
  return Date.parse(job.updated_at || job.completed_at || job.created_at) || 0;
}

function referencedRunId(summary, runIds) {
  if (!summary) return null;
  const text = String(summary);
  const sorted = [...runIds].filter(Boolean).sort((a, b) => b.length - a.length);
  for (const id of sorted) {
    const pattern = String(id).replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    if (new RegExp(`(?:^|[^\\w-])${pattern}(?=$|[^\\w-])`).test(text)) return id;
  }
  return null;
}

/* ---------- brief / report direct read ---------- */

export function parseDocPath(raw) {
  if (!raw) return null;
  const norm = String(raw).replace(/\\/g, "/");
  const m = norm.match(/(?:^|\/)\.agent-bus\/v2\/runs\/([^/]+)\/([^/]+)$/);
  if (!m) return null;
  const runId = m[1];
  const name = m[2];
  if (!runId || !name || runId === "." || runId === ".." || name === "." || name === "..") return null;
  if (!/\.md$/i.test(name)) return null;
  return { run_id: runId, name };
}

function docPill(kind, doc, docs) {
  if (docs && !docs.has(`${doc.run_id}/${doc.name}`)) return "";
  const label = kind === "brief" ? "📄 Brief" : "📊 Report";
  return `<button type="button" class="job-doc ${kind}" data-action="job-doc" data-run="${esc(doc.run_id)}" data-name="${esc(
    doc.name
  )}" title="在 Markdown 阅读器中打开 ${esc(doc.name)}">${label}</button>`;
}

function jobDocs(job, docs) {
  const pills = [];
  const brief = parseDocPath(job.brief_path);
  if (brief) pills.push(docPill("brief", brief, docs));
  const report = parseDocPath(job.report_path);
  if (report) pills.push(docPill("report", report, docs));
  return pills.filter(Boolean).join("");
}

/* ---------- dependency chips ---------- */

function depChip(depId, byId) {
  const depJob = byId.get(depId);
  const state = depJob?.state;
  const mark = state === "done" ? "✓" : depJob ? "⏳" : "⚠";
  const cls = state === "done" ? "ok" : depJob ? "pending" : "missing";
  const title = depJob ? `依赖 ${depId}：${JOB_STATE[state]?.label || state}` : `依赖 ${depId} 不在当前任务池（⚠ 缺失）`;
  return `<button type="button" class="dep ${cls}" data-action="job-dep-chip" data-dep="${esc(depId)}" title="${esc(
    title
  )}">${mark} ${esc(depId)}</button>`;
}

function jobDepChips(job, byId) {
  const deps = Array.isArray(job.depends_on) ? job.depends_on : [];
  if (deps.length === 0) return `<span class="dep none">${icon("zap")}无 · 可并行</span>`;
  return `<span class="dep-list">${deps.map((dep) => depChip(dep, byId)).join("")}</span>`;
}

/* ---------- row / form ---------- */

function jobActions(job) {
  if (job.state !== "queued") return "";
  const id = esc(job.id);
  return `
    <div class="job-actions">
      <button type="button" class="btn btn-ghost btn-xs" data-action="job-edit-open" data-id="${id}">编辑</button>
      <button type="button" class="btn btn-ghost btn-xs danger-text" data-action="job-delete" data-id="${id}">删除</button>
      ${job.role === "backlog" ? `<button type="button" class="btn btn-primary btn-xs" data-action="job-activate" data-id="${id}">交 PM 激活</button>` : ""}
    </div>`;
}

function jobEditForm(job) {
  return `
    <form class="job-edit-form" data-job-id="${esc(job.id)}" autocomplete="off">
      <label class="field field-title"><span>标题</span><input class="input" name="title" value="${esc(job.title || "")}" required></label>
      <label class="field"><span>角色</span><input class="input" name="role" value="${esc(job.role || "")}" placeholder="如 fe / be / qa / backlog"></label>
      <label class="field"><span>优先级</span><input class="input" name="priority" type="number" step="1" value="${job.priority == null ? "" : esc(job.priority)}"></label>
      <label class="field field-summary"><span>补充说明</span><textarea name="summary" rows="2" placeholder="留空即清除说明">${esc(job.summary || "")}</textarea></label>
      <div class="job-edit-actions">
        <span class="muted small job-edit-hint">Cmd/Ctrl+Enter 保存 · Esc 取消</span>
        <button type="button" class="btn btn-ghost btn-xs" data-action="job-edit-cancel" data-id="${esc(job.id)}">取消</button>
        <button type="button" class="btn btn-primary btn-xs" data-action="job-edit-save" data-id="${esc(job.id)}">保存</button>
      </div>
    </form>`;
}

function jobRow(job, byId, opts = {}) {
  const st = JOB_STATE[job.state] || { label: job.state || "未知", cls: "st-idle" };
  const rework = Number(job.rework_count || 0);
  const editing = opts.editId != null && opts.editId === job.id;
  const isBacklog = job.role === "backlog";
  const transferred = opts.transferredRunId || null;
  const assignedLabel = job.state === "assigned" ? (job.assigned_to ? `待签收 · ${job.assigned_to}` : "待签收") : null;
  const showRun = opts.zone !== "history" && job.run_id;
  const docs = jobDocs(job, opts.docs);
  return `
    <div class="job-row${isBacklog ? " job-backlog" : ""}${transferred ? " job-transferred" : ""}" data-state="${esc(
    job.state || ""
  )}" data-role="${esc(job.role || "")}" data-id="${esc(job.id)}">
      <span class="job-state ${st.cls}">${esc(st.label)}</span>
      <div class="job-body">
        <div class="job-title-line">
          <span class="job-title" title="${esc(job.title || "")}">${esc(job.title || job.id)}</span>
          <code class="job-id">${esc(job.id)}</code>
          ${isBacklog ? `<span class="badge badge-backlog">backlog</span>` : ""}
          ${job.historical ? `<span class="badge badge-historical" title="来自本地历史数据库，daemon 未运行">历史</span>` : ""}
          ${transferred ? `<span class="badge badge-transferred" title="summary 引用了当前快照中已存在的运行">已转入 <code>${esc(transferred)}</code></span>` : ""}
        </div>
        <div class="job-meta">
          ${
            assignedLabel
              ? `<span class="assigned-to">${icon("bell")}${esc(assignedLabel)}</span>`
              : `<span>${icon("users")}${job.assigned_to ? esc(job.assigned_to) : "未分配"}</span>`
          }
          ${job.role ? `<span class="job-role">${icon("grid")}${esc(job.role)}</span>` : ""}
          <span>${icon("zap")}P${fmtNum(job.priority)}</span>
          ${showRun ? `<span>${icon("folder")}run ${esc(job.run_id)}</span>` : ""}
          ${rework > 0 ? `<span class="warn">返工 ${rework}/${fmtNum(job.max_rework)}</span>` : ""}
          ${job.completed_at ? `<span>${fmtTime(job.completed_at)}</span>` : ""}
        </div>
        <div class="job-foot">
          <div class="job-deps"><span class="dep-label">前置依赖:</span>${jobDepChips(job, byId)}</div>
          ${docs ? `<div class="job-docs">${docs}</div>` : ""}
        </div>
        ${job.summary ? `<div class="job-summary" title="${esc(job.summary)}">${esc(job.summary)}</div>` : ""}
      </div>
      ${editing ? jobEditForm(job) : jobActions(job)}
    </div>`;
}

/* ---------- zones ---------- */

function runProgress(jobs) {
  const counts = { queued: 0, running: 0, done: 0, failed: 0, review: 0, cancelled: 0 };
  for (const j of jobs) counts[j.state] = (counts[j.state] || 0) + 1;
  const total = jobs.length;
  const pct = total ? Math.round((counts.done / total) * 100) : 0;
  const segs = ["done", "running", "review", "failed", "queued", "cancelled"]
    .filter((k) => counts[k] > 0)
    .map((k) => `<span class="seg ${JOB_STATE[k]?.cls || "st-idle"}" style="width:${(counts[k] / total) * 100}%"></span>`)
    .join("");
  return { counts, total, pct, segs };
}

function zoneSection(cls, title, count, body, extra = "") {
  return `
    <section class="job-zone ${cls}" data-key="${cls}">
      <header class="zone-head">
        <h3>${title}</h3>
        <span class="zone-count">${fmtNum(count)}</span>
        ${extra}
      </header>
      ${body}
    </section>`;
}

function historyGroup(runId, runJobs, run, byId, opts, openRuns) {
  const prog = runProgress(runJobs);
  const sorted = [...runJobs].sort((a, b) => {
    const rank = STATE_ORDER.indexOf(a.state) - STATE_ORDER.indexOf(b.state);
    return rank !== 0 ? rank : String(a.created_at || "").localeCompare(String(b.created_at || ""));
  });
  const open = openRuns.has(runId);
  return `
    <details class="run-group history-group" data-run="${esc(runId)}"${open ? " open" : ""}>
      <summary class="run-head">
        <span class="run-title">
          <span class="run-dot" aria-hidden="true"></span>
          <code>${esc(runId)}</code>
          <span class="muted small">${esc(run && run.title && run.title !== runId ? run.title : "")}</span>
        </span>
        <span class="run-progress">
          <span class="muted small">${fmtNum(prog.counts.done)}/${fmtNum(prog.total)} · ${prog.pct}%</span>
          <span class="progress-track slim">${prog.segs}</span>
        </span>
      </summary>
      <div class="job-list">${sorted.map((j) => jobRow(j, byId, { ...opts, zone: "history" })).join("")}</div>
    </details>`;
}

/* ---------- main renderer ---------- */

export function renderJobs(snapshot, opts = {}) {
  if (!snapshot) return `<div class="skeleton" style="height:160px"></div>`;
  const allJobs = Array.isArray(snapshot.jobs) ? snapshot.jobs : [];
  const runs = Array.isArray(snapshot.runs) ? snapshot.runs : [];
  const archivedRunIds = new Set(runs.filter((r) => r && r.state === "archived").map((r) => r.id));
  const showArchived = Boolean(opts.showArchived);
  const archivedJobsCount = allJobs.filter((j) => archivedRunIds.has(j.run_id)).length;
  const jobs = showArchived ? allJobs : allJobs.filter((j) => !archivedRunIds.has(j.run_id));
  const archivableRuns = runs.filter(
    (r) =>
      r &&
      r.state !== "archived" &&
      !allJobs.some((j) => j.run_id === r.id && ["running", "assigned", "queued"].includes(j.state))
  );
  const toolbar =
    archivableRuns.length > 0 || archivedJobsCount > 0
      ? `<div class="jobs-archive-bar" style="display:flex;align-items:center;justify-content:flex-end;gap:8px;margin-bottom:10px;">
          ${
            archivableRuns.length > 0
              ? `<button type="button" class="btn btn-ghost btn-xs" data-action="archive-completed-runs">归档已完成 (${archivableRuns.length} 个 Run)</button>`
              : ""
          }
          ${
            archivedJobsCount > 0
              ? `<button type="button" class="btn btn-ghost btn-xs" data-action="toggle-archived-jobs">${
                  showArchived ? "隐藏已归档" : `显示已归档 (${archivedJobsCount})`
                }</button>`
              : ""
          }
        </div>`
      : "";
  if (jobs.length === 0) {
    return `${toolbar}<div class="empty-inline">${icon("list")}${
      archivedJobsCount > 0 ? "当前活跃任务池已清空，可开启新一轮任务（历史已归档）。" : "任务池为空。可点右上角「+ 新建任务」，或通过 MCP <code>job_enqueue</code> 创建。"
    }</div>`;
  }
  const byId = new Map(jobs.map((j) => [j.id, j]));
  const runById = new Map(runs.filter((r) => r && r.id).map((r) => [r.id, r]));
  const runIds = [...runById.keys()];
  const openRuns = opts.openHistoryRuns instanceof Set ? opts.openHistoryRuns : new Set();

  const active = jobs.filter((j) => ACTIVE_STATES.has(j.state)).sort(activeSort);
  const backlog = jobs.filter((j) => j.state === "queued").sort(backlogSort);
  const history = jobs.filter((j) => HISTORY_STATES.has(j.state));

  const zones = toolbar ? [toolbar] : [];

  if (active.length > 0) {
    const pendingAck = active.filter((j) => j.state === "assigned").length;
    zones.push(
      zoneSection(
        "zone-active",
        `${icon("zap")}执行中`,
        active.length,
        `<div class="job-list">${active.map((j) => jobRow(j, byId, { ...opts, zone: "active" })).join("")}</div>`,
        pendingAck > 0 ? `<span class="badge badge-assigned">${fmtNum(pendingAck)} 待签收</span>` : ""
      )
    );
  }

  if (backlog.length > 0) {
    const cards = backlog
      .map((j) => {
        const transferred = j.role === "backlog" ? referencedRunId(j.summary, runIds) : null;
        return jobRow(j, byId, transferred ? { ...opts, zone: "backlog", transferredRunId: transferred } : { ...opts, zone: "backlog" });
      })
      .join("");
    zones.push(zoneSection("zone-backlog", `${icon("list")}待办池 Backlog`, backlog.length, `<div class="job-list">${cards}</div>`));
  }

  if (history.length > 0) {
    const groups = new Map();
    for (const job of history) {
      const key = job.run_id || "未关联 Run";
      if (!groups.has(key)) groups.set(key, []);
      groups.get(key).push(job);
    }
    const ordered = [...groups.entries()].sort((a, b) => {
      const ta = Math.max(...a[1].map(lastTouched));
      const tb = Math.max(...b[1].map(lastTouched));
      return tb - ta;
    });
    const body = ordered
      .map(([runId, runJobs]) => historyGroup(runId, runJobs, runById.get(runId), byId, opts, openRuns))
      .join("");
    zones.push(zoneSection("zone-history", `${icon("check")}已完成历史`, history.length, body));
  }

  return zones.join("");
}

/* ---------- new job modal ---------- */

export function renderJobModal({ roles = [], runs = [], jobs = [], values = {}, saving = false, error = "" } = {}) {
  const v = {
    title: "",
    role: "backlog",
    priority: 50,
    run_id: "backlog-roadmap",
    summary: "",
    depends_on: [],
    ...values,
  };
  const picked = new Set(Array.isArray(v.depends_on) ? v.depends_on : []);
  const roleOptions = [...new Set([...roles, "backlog"].filter(Boolean))];
  const runOptions = [...new Set(runs.filter(Boolean))];
  const depJobs = jobs
    .filter((j) => j && ["queued", "assigned", "running"].includes(j.state))
    .sort((a, b) => activeSort(a, b) || backlogSort(a, b));
  const depList = depJobs.length
    ? `<div class="job-dep-options">${depJobs
        .map((j) => {
          const st = JOB_STATE[j.state] || { label: j.state || "未知", cls: "st-idle" };
          return `<label class="check job-dep-option">
            <input type="checkbox" name="depends_on" value="${esc(j.id)}"${picked.has(j.id) ? " checked" : ""}>
            <span class="job-dep-option-main"><span class="job-state ${st.cls}">${esc(st.label)}</span><code>${esc(
            j.id
          )}</code><span class="job-dep-option-title">${esc(j.title || "")}</span></span>
          </label>`;
        })
        .join("")}</div>`
    : `<div class="empty-inline small">暂无可选的前置任务（仅有 queued / running 任务可被依赖）。</div>`;
  return `
    <div id="job-modal" class="modal-backdrop" data-job-modal>
      <div class="modal glass job-modal" role="dialog" aria-modal="true" aria-labelledby="job-modal-title">
        <header class="modal-head">
          <h2 id="job-modal-title">${icon("plus")}新建任务</h2>
          <button type="button" class="btn btn-ghost icon-btn" data-action="close-job-modal" aria-label="关闭">${icon("x")}</button>
        </header>
        <form id="job-form" autocomplete="off">
          <label class="field">
            <span>标题（必填）</span>
            <input class="input" name="title" value="${esc(v.title)}" placeholder="一句话描述要完成的工作" required>
          </label>
          <div class="field-row">
            <label class="field">
              <span>角色</span>
              <input class="input" name="role" value="${esc(v.role)}" list="job-role-list" placeholder="团队成员 role 或 backlog">
            </label>
            <label class="field">
              <span>优先级</span>
              <input class="input" name="priority" type="number" step="1" value="${esc(v.priority)}" placeholder="50">
            </label>
          </div>
          <label class="field">
            <span>所属 Run</span>
            <input class="input" name="run_id" value="${esc(v.run_id)}" list="job-run-list" placeholder="backlog-roadmap" required>
          </label>
          <fieldset class="job-dep-picker">
            <legend>前置依赖（可多选）</legend>
            ${depList}
          </fieldset>
          <label class="field">
            <span>摘要（可选）</span>
            <textarea class="input" name="summary" rows="3" placeholder="补充上下文、验收标准或相关文件路径">${esc(v.summary)}</textarea>
          </label>
          <p class="muted small">任务进入待办池后由 daemon 按依赖与优先级调度；当前 daemon 版本可能忽略摘要字段。</p>
          <div id="job-modal-error" class="form-error"${error ? "" : " hidden"}>${esc(error)}</div>
          <footer class="modal-actions">
            <button type="button" class="btn btn-ghost" data-action="close-job-modal">取消</button>
            <button type="submit" class="btn btn-primary"${saving ? " disabled" : ""}>${saving ? "创建中…" : "创建任务"}</button>
          </footer>
          <datalist id="job-role-list">${roleOptions.map((r) => `<option value="${esc(r)}"></option>`).join("")}</datalist>
          <datalist id="job-run-list">${runOptions.map((r) => `<option value="${esc(r)}"></option>`).join("")}</datalist>
        </form>
      </div>
    </div>`;
}
