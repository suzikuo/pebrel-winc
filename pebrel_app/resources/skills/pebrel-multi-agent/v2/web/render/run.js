import { esc, icon, fmtNum, encodePathPart, JOB_STATE, PROJECT_STATE, wslBadge } from "./dom.js";
import { runProgress } from "./active-run.js";

function statePill(state) {
  const st = PROJECT_STATE[state] || { label: state || "未知", cls: "ps-idle" };
  return `<span class="state-pill ${st.cls}"><span class="dot"></span>${esc(st.label)}</span>`;
}

function heroHref(d) {
  return `#/p/${encodePathPart(d.id || d.project?.id || "")}?tab=jobs`;
}

function runSegments(run) {
  if (!run || run.total <= 0) return "";
  const order = ["done", "running", "review", "failed", "queued", "assigned"];
  const segs = order
    .filter((key) => Number(run[key] || 0) > 0)
    .map(
      (key) =>
        `<span class="seg ${JOB_STATE[key]?.cls || "st-queued"}" style="width:${(Number(run[key]) / run.total) * 100}%"></span>`
    )
    .join("");
  const other = Number(run.other || 0);
  return segs + (other > 0 ? `<span class="seg st-idle" style="width:${(other / run.total) * 100}%"></span>` : "");
}

export function renderActiveRunStrip(d) {
  const run = d.snapshot ? runProgress(d.snapshot) : null;
  if (!run) {
    return `
      <a id="hero-run" class="hero-run is-empty" href="${heroHref(d)}" data-action="detail-tab" data-tab="jobs" title="暂无活跃 Run，点击查看任务池">
        <span class="hero-run-main">
          <span class="run-name muted">${icon("zap")}暂无活跃 Run</span>
          <span class="muted small">点击查看任务池</span>
        </span>
        <span class="progress-track slim" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow="0" aria-label="活跃 Run 进度"></span>
      </a>`;
  }
  const live = Number(run.live || 0);
  const queued = Number(run.queued || 0);
  const failed = Number(run.failed || 0);
  return `
    <a id="hero-run" class="hero-run" href="${heroHref(d)}" data-action="detail-tab" data-tab="jobs" title="点击直达任务池">
      <span class="hero-run-main">
        <span class="run-name">${icon("zap")}<span class="run-label">任务总进度</span>
          <code class="run-id">${fmtNum(run.done)}/${fmtNum(run.total)} · ${run.pct}%</code></span>
        <span class="muted small">完成 ${fmtNum(run.done)} · 进行 ${fmtNum(live)} · 排队 ${fmtNum(queued)} · 失败 ${fmtNum(failed)}</span>
      </span>
      <span class="progress-track slim" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${run.pct}" aria-label="全部任务进度">${runSegments(
        run
      )}</span>
    </a>`;
}

function heroMain(d) {
  const p = d.project;
  const running = p.state === "running";
  const jobs = p.jobs || {};
  const pending = Array.isArray(d.snapshot?.pending_approvals)
    ? d.snapshot.pending_approvals.length
    : Number(p.pending_approvals || 0);
  const roots = (Array.isArray(p.roots) ? p.roots : []).filter((root) => typeof root === "string" && root.trim());
  const id = esc(p.id);
  const root = String(p.root || "");
  return `
    <div id="hero-main">
      <div class="detail-head-main">
        <div class="detail-title">
          <h1 title="${esc(p.name || p.id)}">${esc(p.name || p.id)}</h1>
          <div class="card-tags">
            <span class="tag">${icon("folder")}${id}</span>
            ${p.group ? `<span class="tag tag-soft">${esc(p.group)}</span>` : ""}
            ${
              roots.length > 1
                ? `<span class="badge badge-multi" title="${esc(roots.join("\n"))}">${icon("grid")}多仓 · ${roots.length}</span>`
                : ""
            }
            ${wslBadge(p)}
            ${
              p.daemon?.online
                ? `<span class="tag tag-soft">daemon${p.daemon.port ? ` :${esc(p.daemon.port)}` : ""}</span>`
                : `<span class="tag tag-warn">daemon 离线</span>`
            }
          </div>
        </div>
        <div class="detail-actions">
          <button type="button" class="btn btn-ghost btn-sm" data-action="reload-detail">${icon("refresh")}刷新</button>
          <button type="button" class="btn btn-ghost btn-sm" data-action="hero-menu" aria-haspopup="menu" aria-expanded="false">⋯ 更多</button>
          ${
            running
              ? `<button type="button" class="btn btn-sm btn-ghost" data-action="stop-project" data-id="${id}">${icon("stop")}停止团队</button>`
              : `<label class="check check-inline" title="勾选后为 CEO 新建独立窗口；默认复用当前会话"><input type="checkbox" data-role="spawn-coordinator"${
                  d.spawnCoordinator ? " checked" : ""
                }>独立新建 CEO 窗口</label>
                 <button type="button" class="btn btn-sm btn-primary" data-action="start-project" data-id="${id}">${icon("play")}启动团队</button>`
          }
        </div>
      </div>
      <div class="detail-stats">
        ${statePill(p.state)}
        <span class="ds-item">${icon("users")}成员 <b>${fmtNum(p.members_active)}</b>/${fmtNum(p.members_total)} 活跃</span>
        <span class="ds-item">${icon("list")}任务 <b>${fmtNum(jobs.done)}</b>/${fmtNum(jobs.total)} 完成</span>
        <span class="ds-item ${pending ? "warn" : ""}">${icon("alert")}待审批 <b>${fmtNum(pending)}</b></span>
        ${root ? `<span class="ds-item ds-path" title="${esc(root)}">${icon("folder")}${esc(root)}</span>` : ""}
      </div>
      ${root ? `<details class="hero-path-mobile"><summary>${icon("folder")}项目路径</summary><code>${esc(root)}</code></details>` : ""}
    </div>`;
}

export function renderHeroMain(d) {
  const p = d.project;
  if (!p) return `<div id="hero-main"><div class="skeleton" style="height:96px"></div></div>`;
  return heroMain(d);
}

export function renderHero(d) {
  const p = d.project;
  if (!p) {
    return `<header id="detail-hero" class="detail-head glass head-skeleton"><div class="skeleton" style="height:96px"></div></header>`;
  }
  return `<header id="detail-hero" class="detail-head detail-hero glass">${heroMain(d)}${renderActiveRunStrip(d)}</header>`;
}
