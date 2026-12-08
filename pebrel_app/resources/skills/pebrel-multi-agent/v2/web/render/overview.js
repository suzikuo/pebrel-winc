import { esc, icon, fmtTime, fmtNum, encodePathPart, JOB_STATE, PROJECT_STATE, RISK, wslBadge } from "./dom.js";
import { renderWorkspacesSection } from "./workspaces.js";

export const OVERVIEW_STATUS = [
  { value: "all", label: "全部状态" },
  { value: "running", label: "运行中" },
  { value: "idle", label: "空闲" },
  { value: "offline", label: "离线" },
];

function riskBadge(risk) {
  const r = RISK[risk] || RISK.medium;
  return `<span class="badge ${r.cls}">${r.label}</span>`;
}

function projectTag(approval) {
  return `<span class="tag tag-project">${icon("folder")}${esc(approval.project_name || approval.project_id)}</span>`;
}

function countdownText(deadline) {
  const remain = deadline - Date.now();
  if (remain <= 0) return "将自动拒绝";
  const total = Math.ceil(remain / 1000);
  const mm = String(Math.floor(total / 60)).padStart(2, "0");
  const ss = String(total % 60).padStart(2, "0");
  return `⏱ 剩余 ${mm}:${ss}`;
}

function countdownChip(a) {
  const sec = Number(a.timeout_sec);
  const startMs = Date.parse(a.escalated_at || "");
  if (!(sec > 0) || !Number.isFinite(startMs)) return "";
  const deadline = startMs + sec * 1000;
  const expired = deadline <= Date.now();
  return `<span class="approval-countdown${expired ? " expired" : ""}" data-role="approval-countdown" data-deadline="${deadline}" title="超时后自动拒绝（不可改为放行）">${esc(
    countdownText(deadline)
  )}</span>`;
}

function redlineTag(a) {
  if (a.hard_deny !== true) return "";
  return `<span class="badge risk-critical" title="命中硬红线：不可放行同类，超时将直接拒绝">红线</span>`;
}

function similarActions(a, projectId, approvalId) {
  if (a.hard_deny === true) return "";
  const rule = a.suggested_rule;
  if (!rule?.allowlistable) return "";
  const label = rule.display_label || rule.pattern || "";
  return `
    <select class="allow-scope" data-role="allow-scope" aria-label="放行同类的作用范围" title="放行同类的作用范围">
      <option value="project">项目范围</option>
      <option value="member">成员范围</option>
    </select>
    <button type="button" class="btn btn-sm btn-ghost" data-action="decide-similar" data-project="${projectId}" data-approval="${approvalId}"
      title="本会话放行: ${esc(label)}（仍受 5 条硬红线约束）">${icon("check")}放行同类</button>`;
}

function approvalItem(a, { compact = false } = {}) {
  const title = a.summary_zh || a.command || a.target_path || a.tool_name || "(无描述)";
  const projectId = esc(a.project_id);
  const approvalId = esc(a.id);
  return `
    <article class="approval-item${compact ? " approval-item-compact" : ""}" data-risk="${esc(a.risk || "medium")}">
      <div class="approval-main">
        <div class="approval-title-line">
          ${compact ? "" : projectTag(a)}
          ${riskBadge(a.risk)}
          ${redlineTag(a)}
          ${countdownChip(a)}
          <span class="muted small">${esc(a.member_id || "")}${a.member_id ? " · " : ""}${fmtTime(a.created_at)}</span>
        </div>
        <div class="approval-cmd" title="${esc(a.command || a.target_path || "")}">${esc(title)}</div>
        <div class="approval-meta">${esc(a.tool_name || "")}${a.kind ? ` · ${esc(a.kind)}` : ""}${a.source ? ` · ${esc(a.source)}` : ""}</div>
      </div>
      <div class="approval-actions">
        ${similarActions(a, projectId, approvalId)}
        <button type="button" class="btn btn-sm btn-ok" data-action="decide" data-project="${projectId}" data-approval="${approvalId}" data-status="allowed">${icon("check")}批准</button>
        <button type="button" class="btn btn-sm btn-danger" data-action="decide" data-project="${projectId}" data-approval="${approvalId}" data-status="denied">${icon("ban")}拒绝</button>
        <button type="button" class="btn btn-sm btn-ghost" data-action="decide" data-project="${projectId}" data-approval="${approvalId}" data-status="dismissed">${icon("eyeoff")}忽略</button>
      </div>
    </article>`;
}

export function renderOvernightBanner(projects) {
  const list = Array.isArray(projects) ? projects : [];
  const on = list.filter((p) => p?.approval_escalation?.unattended_mode === true);
  if (on.length === 0) return "";
  const names = on.map((p) => p.name || p.id).filter(Boolean);
  const detail = names.length ? `（${names.slice(0, 3).join("、")}${names.length > 3 ? " 等" : ""}）` : "";
  return `
    <div class="overnight-banner glass" role="status">
      ${icon("alert")}
      <span><b>夜间无人值守：红线即时拒绝</b><span class="muted small">${esc(detail)}非红线命令按项目策略自动处理。</span></span>
    </div>`;
}

export function renderApprovalBar(approvals, { collapsed = false } = {}) {
  const list = Array.isArray(approvals) ? approvals : [];
  if (list.length === 0) return "";
  if (collapsed) {
    const first = list[0];
    const title = first.summary_zh || first.command || first.target_path || first.tool_name || "(无描述)";
    const who = first.project_name || first.project_id || "未知项目";
    return `
      <section class="approval-bar approval-bar-compact glass" aria-label="全局待审批队列">
        <button type="button" class="approval-compact-main" data-action="open-approvals">
          ${icon("alert")}
          <span class="approval-compact-text"><b>${list.length} 条待审批事项</b><span class="muted small"> · ${esc(who)}: ${esc(title)}</span></span>
          <span class="approval-compact-cta">立即处理 →</span>
        </button>
        <button type="button" class="btn btn-sm btn-ghost" data-action="toggle-approval-bar" aria-expanded="false">展开 ▾</button>
      </section>`;
  }
  return `
    <section class="approval-bar glass" aria-label="全局待审批队列">
      <header class="approval-bar-head">
        <h2>${icon("alert")} 全局待审批 <span class="count-badge hot">${list.length}</span></h2>
        <div class="approval-bar-tools">
          <span class="muted small">跨项目聚合 · 一键批准 / 拒绝 / 忽略</span>
          <button type="button" class="btn btn-sm btn-ghost" data-action="toggle-approval-bar" aria-expanded="true">收起 ▴</button>
        </div>
      </header>
      ${list.map((a) => approvalItem(a)).join("")}
    </section>`;
}

function allowlistRow(rule, projectId) {
  const label = rule.display_label || rule.pattern || rule.kind || "未命名规则";
  return `
    <div class="allowlist-row" title="${esc(rule.pattern || "")}">
      <span class="allowlist-label">${esc(label)}</span>
      <span class="allowlist-hits">命中 ${fmtNum(rule.hit_count)} 次</span>
      <time class="allowlist-time" datetime="${esc(rule.created_at || "")}" title="${esc(fmtTime(rule.created_at))}">${fmtTime(
    rule.created_at
  )}</time>
      <button type="button" class="btn btn-ghost btn-xs" data-action="revoke-allowlist" data-project="${esc(projectId)}" data-id="${esc(
    rule.id
  )}">撤销</button>
    </div>`;
}

function allowlistPanel(allowlist) {
  const groups = Array.isArray(allowlist?.groups) ? allowlist.groups : null;
  const loading = allowlist?.loading === true;
  const total = groups ? groups.reduce((sum, g) => sum + (Array.isArray(g.rules) ? g.rules.length : 0), 0) : 0;
  let body;
  if (groups == null) {
    body = loading ? `<div class="empty-inline small">正在读取本会话放行规则…</div>` : "";
  } else if (groups.length === 0) {
    body = `<div class="empty-inline small">暂无可管理放行规则的项目。</div>`;
  } else {
    const multi = groups.length > 1;
    body = groups
      .map((g) => {
        const name = g.project_name || g.project_id || "未知项目";
        const rules = Array.isArray(g.rules) ? g.rules : [];
        let inner;
        if (g.loading) inner = `<div class="empty-inline small">正在读取…</div>`;
        else if (g.offline) inner = `<div class="empty-inline small">daemon 离线，无法管理该项目的放行规则。</div>`;
        else if (g.error) inner = `<div class="empty-inline small">读取失败：${esc(g.error)}</div>`;
        else if (rules.length === 0) inner = `<div class="empty-inline small">暂无已放行规则。</div>`;
        else inner = rules.map((rule) => allowlistRow(rule, g.project_id)).join("");
        return `
          <div class="allowlist-group">
            ${multi ? `<div class="allowlist-group-head"><span class="tag tag-project">${icon("folder")}${esc(name)}</span></div>` : ""}
            ${inner}
          </div>`;
      })
      .join("");
  }
  return `
    <details class="allowlist-panel" data-role="allowlist-panel">
      <summary>
        <span>${icon("lock")}本会话已放行规则（${fmtNum(total)}）</span>
        <span class="muted small">撤销仅影响当前 daemon 会话</span>
      </summary>
      <div class="allowlist-body">${body}</div>
      <div class="allowlist-foot">
        <button type="button" class="btn btn-ghost btn-xs" data-action="refresh-allowlists">${icon("refresh")}重新读取</button>
        <button type="button" class="btn btn-danger btn-xs" data-action="clear-allowlist"${total > 0 ? "" : " disabled"}>全部清空</button>
      </div>
    </details>`;
}

export function renderApprovalsDrawer({ approvals, projects = [], loaded = true, allowlist = null } = {}) {
  const list = Array.isArray(approvals) ? approvals : [];
  const groups = new Map();
  for (const a of list) {
    const key = a.project_id || "";
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(a);
  }
  const blocks = [...groups.entries()]
    .map(([projectId, items]) => {
      const project = (Array.isArray(projects) ? projects : []).find((p) => p.id === projectId);
      const name = items[0]?.project_name || project?.name || projectId || "未知项目";
      return `
        <section class="approval-group" aria-label="${esc(name)} 待审批">
          <header class="approval-group-head">
            <span class="tag tag-project">${icon("folder")}${esc(name)}</span>
            <span class="count-badge">${items.length}</span>
          </header>
          ${items.map((a) => approvalItem(a, { compact: true })).join("")}
        </section>`;
    })
    .join("");
  return `
    <div class="drawer-backdrop" data-action="close-approvals"></div>
    <aside class="drawer approvals-drawer glass" role="dialog" aria-modal="true" aria-label="全局待审批">
      <header class="drawer-head">
        <div class="drawer-title">
          <h2>${icon("bell")} 全局待审批 <span class="count-badge ${list.length ? "hot" : ""}">${list.length}</span></h2>
          <span class="muted small">跨项目聚合 · 批准 / 拒绝 / 忽略 / 放行同类</span>
        </div>
        <div class="drawer-actions">
          <button type="button" class="btn btn-ghost icon-btn" data-action="close-approvals" aria-label="关闭">${icon("x")}</button>
        </div>
      </header>
      <div class="drawer-body approvals-body">
        ${allowlistPanel(allowlist)}
        ${blocks || `<div class="empty-inline">${loaded ? "没有待审批事项，一切顺利。" : "正在加载审批队列…"}</div>`}
      </div>
    </aside>`;
}

function projectState(project) {
  const raw = project.state || (project.daemon?.online ? "running" : "offline");
  return PROJECT_STATE[raw] || { label: raw || "未知", cls: "ps-idle" };
}

function matchesFilter(project, filter) {
  const q = String(filter?.q || "").trim().toLowerCase();
  if (q) {
    const hay = [project.name, project.id, project.group, project.root]
      .filter((part) => typeof part === "string" && part)
      .join(" ")
      .toLowerCase();
    if (!hay.includes(q)) return false;
  }
  const status = filter?.status || "all";
  if (status === "all") return true;
  const raw = project.state || (project.daemon?.online ? "running" : "offline");
  if (status === "running") return raw === "running";
  if (status === "idle") return raw === "idle" || raw === "daemon_only";
  if (status === "offline") return raw === "offline" || raw === "error";
  return true;
}

function runSegments(run) {
  if (!run || run.total <= 0) return "";
  const order = ["done", "running", "review", "failed", "queued", "assigned"];
  return (
    order
      .filter((key) => Number(run[key] || 0) > 0)
      .map(
        (key) =>
          `<span class="seg ${JOB_STATE[key]?.cls || "st-queued"}" style="width:${(Number(run[key]) / run.total) * 100}%"></span>`
      )
      .join("") + (Number(run.other || 0) > 0 ? `<span class="seg st-idle" style="width:${(run.other / run.total) * 100}%"></span>` : "")
  );
}

function runLegend(run) {
  const order = ["queued", "assigned", "running", "done", "failed", "review"];
  return (
    order
      .filter((key) => Number(run?.[key] || 0) > 0)
      .map(
        (key) =>
          `<span class="legend-item ${JOB_STATE[key]?.cls || ""}"><i></i>${JOB_STATE[key]?.label || key} ${fmtNum(run[key])}</span>`
      )
      .join("") || `<span class="legend-item st-idle"><i></i>暂无任务</span>`
  );
}

function renderRunBlock(run) {
  if (!run) {
    return `
      <div class="card-progress is-empty">
        <div class="progress-top">
          <span class="run-name muted">${icon("zap")}暂无活跃 Run</span>
          <span class="muted">—</span>
        </div>
        <div class="progress-track" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow="0" aria-label="活跃 Run 进度"></div>
      </div>`;
  }
  return `
    <div class="card-progress">
      <div class="progress-top">
        <span class="run-name" title="${esc(run.label)}">${icon("zap")}<span class="run-label">${esc(run.title || run.runId)}</span></span>
        <span class="muted">${fmtNum(run.done)}/${fmtNum(run.total)} · ${run.pct}%</span>
      </div>
      <div class="progress-track" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${run.pct}" aria-label="活跃 Run 进度">
        ${runSegments(run)}
      </div>
      <div class="legend">${runLegend(run)}</div>
    </div>`;
}

export function renderProjectCard(project, activeRun = null) {
  const st = projectState(project);
  const jobs = project.jobs || {};
  const live = Number(jobs.running || 0) + Number(jobs.assigned || 0);
  const pending = Number(project.pending_approvals || 0);
  const running = project.state === "running";
  const id = esc(project.id);
  const href = `#/p/${encodePathPart(project.id)}`;
  const daemonPort = project.daemon?.port ? `:${esc(project.daemon.port)}` : "";
  const roots = (Array.isArray(project.roots) ? project.roots : []).filter((root) => typeof root === "string" && root.trim());
  const multiRepo = roots.length > 1;

  return `
    <article class="project-card glass" data-state="${esc(project.state || "unknown")}">
      <header class="card-head">
        <div class="card-title">
          <h3 title="${esc(project.name || project.id)}">${esc(project.name || project.id)}</h3>
          <span class="state-pill ${st.cls}"><span class="dot"></span>${st.label}</span>
        </div>
        <div class="card-tags">
          <span class="tag">${icon("folder")}${esc(project.id)}</span>
          ${project.group ? `<span class="tag tag-soft">${esc(project.group)}</span>` : ""}
          ${multiRepo ? `<span class="badge badge-multi">${icon("grid")}多仓 · ${roots.length}</span>` : ""}
          ${wslBadge(project)}
          ${project.daemon?.online ? `<span class="tag tag-soft">daemon${daemonPort}</span>` : `<span class="tag tag-warn">daemon 离线</span>`}
        </div>
      </header>
      ${multiRepo ? `<pre class="roots-code project-roots" title="多仓 roots">${roots.map(esc).join("\n")}</pre>` : ""}

      <div class="card-stats">
        <div class="stat">
          <span class="stat-value">${fmtNum(project.members_active)}<span class="stat-sub">/${fmtNum(project.members_total)}</span></span>
          <span class="stat-label">${icon("users")}成员活跃</span>
        </div>
        <div class="stat">
          <span class="stat-value ${pending ? "warn" : ""}">${fmtNum(pending)}</span>
          <span class="stat-label">${icon("alert")}待审批</span>
        </div>
        <div class="stat">
          <span class="stat-value ${live ? "live" : ""}">${fmtNum(live)}</span>
          <span class="stat-label">${icon("zap")}活跃任务</span>
        </div>
      </div>

      ${renderRunBlock(activeRun)}

      <footer class="card-foot">
        <span class="muted small">${project.last_activity_at ? `最近活动 ${fmtTime(project.last_activity_at)}` : "暂无活动记录"}</span>
        <div class="card-actions">
          <button type="button" class="btn btn-sm btn-ghost card-more" data-action="card-menu" data-id="${id}" aria-haspopup="menu" aria-expanded="false" title="更多操作" aria-label="更多操作">⋯</button>
          ${
            running
              ? `<button type="button" class="btn btn-sm btn-ghost" data-action="stop-project" data-id="${id}">${icon("stop")}停止</button>`
              : `<button type="button" class="btn btn-sm btn-ghost" data-action="start-project" data-id="${id}">${icon("play")}启动</button>`
          }
          <a class="btn btn-sm btn-primary" href="${href}">${icon("external")}进入</a>
        </div>
      </footer>
    </article>`;
}

export function renderOverviewList({
  projects,
  workspaces = [],
  view = "projects",
  filter = { q: "", status: "all" },
  loaded = false,
  error = "",
  workspacesLoaded = false,
  workspacesError = "",
  activeRuns = {},
} = {}) {
  if (view === "workspaces") {
    return renderWorkspacesSection({
      items: workspaces,
      loaded: workspacesLoaded,
      error: workspacesError,
      filter,
      projects,
    });
  }
  const all = Array.isArray(projects) ? projects : [];
  const list = all.filter((project) => matchesFilter(project, filter));
  let body;
  if (error) {
    body = `
      <div class="panel glass error-panel">
        <div class="error-icon">${icon("alert")}</div>
        <div>
          <h3>无法加载项目列表</h3>
          <p class="muted">${esc(error)}</p>
        </div>
        <button type="button" class="btn btn-primary" data-action="refresh">${icon("refresh")}重试</button>
      </div>`;
  } else if (!loaded && all.length === 0) {
    body = `<div class="boot-skeleton"><div class="skeleton card-skeleton"></div><div class="skeleton card-skeleton"></div><div class="skeleton card-skeleton"></div></div>`;
  } else if (all.length === 0) {
    body = `
      <div class="panel glass empty-panel">
        <div class="empty-icon">${icon("folder")}</div>
        <h3>还没有托管项目</h3>
        <p class="muted">输入任意本地目录的绝对路径，即可把它的 Pebrel 团队纳入 Hub 统一管理。</p>
        <button type="button" class="btn btn-primary" data-action="add-project">${icon("plus")}添加第一个项目</button>
      </div>`;
  } else if (list.length === 0) {
    body = `
      <div class="panel glass empty-panel compact">
        <div class="empty-icon">${icon("list")}</div>
        <h3>没有匹配的项目</h3>
        <p class="muted">换个关键词，或把状态筛选切回「全部状态」。</p>
      </div>`;
  } else {
    body = `<div class="project-grid">${list.map((project) => renderProjectCard(project, activeRuns?.[project.id] || null)).join("")}</div>`;
  }
  return body;
}

export function renderOverview({
  projects,
  approvals,
  error,
  loaded,
  view = "projects",
  workspaces = [],
  workspacesLoaded = false,
  workspacesError = "",
  filter = { q: "", status: "all" },
  activeRuns = {},
  approvalCollapsed = false,
}) {
  const list = Array.isArray(projects) ? projects : [];
  const wsList = Array.isArray(workspaces) ? workspaces : [];
  const showWorkspaces = view === "workspaces";
  const status = filter?.status || "all";
  const q = String(filter?.q || "");

  const statusOptions = OVERVIEW_STATUS.map(
    (opt) => `<option value="${opt.value}"${opt.value === status ? " selected" : ""}>${opt.label}</option>`
  ).join("");

  const toolbar = `
    <div class="overview-toolbar">
      <div class="seg-ctrl" role="tablist" aria-label="总览视图">
        <button type="button" role="tab" class="seg-btn ${showWorkspaces ? "" : "active"}" aria-selected="${!showWorkspaces}" data-action="overview-view" data-view="projects">${icon("grid")}项目 <span class="tab-count" id="tab-count-projects">${list.length}</span></button>
        <button type="button" role="tab" class="seg-btn ${showWorkspaces ? "active" : ""}" aria-selected="${showWorkspaces}" data-action="overview-view" data-view="workspaces">${icon("folder")}工作区 <span class="tab-count" id="tab-count-workspaces">${wsList.length}</span></button>
      </div>
      <div class="overview-tools">
        <label class="overview-search">
          ${icon("search")}
          <input type="search" data-role="overview-search" placeholder="${showWorkspaces ? "搜索工作区 / 分组" : "搜索项目 / ID / 分组"}" value="${esc(q)}" autocomplete="off" spellcheck="false" aria-label="搜索">
        </label>
        <select class="overview-status" data-role="overview-status" aria-label="状态筛选">${statusOptions}</select>
        <button type="button" class="btn btn-sm btn-primary overview-add" data-action="${showWorkspaces ? "workspace-create" : "add-project"}">${icon("plus")}${showWorkspaces ? "新建工作区" : "添加项目"}</button>
      </div>
    </div>`;

  return `
    <div class="overview">
      <div id="overnight-slot">${renderOvernightBanner(list)}</div>
      <div id="approval-slot">${renderApprovalBar(approvals, { collapsed: approvalCollapsed })}</div>
      ${toolbar}
      <section class="overview-section">
        <div id="overview-list">${renderOverviewList({
          projects: list,
          workspaces: wsList,
          view,
          filter,
          loaded,
          error,
          workspacesLoaded,
          workspacesError,
          activeRuns,
        })}</div>
      </section>
    </div>`;
}
