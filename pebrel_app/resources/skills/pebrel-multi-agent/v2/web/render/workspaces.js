import { esc, icon, fmtTime } from "./dom.js";

function workspaceRoots(ws) {
  return (Array.isArray(ws?.roots) ? ws.roots : []).filter((root) => typeof root === "string" && root.trim());
}

function resolvedProjects(ws, projects) {
  const ids = new Set();
  if (ws?.id) ids.add(ws.id);
  const info = ws?._resolve;
  if (info?.project_id) ids.add(info.project_id);
  for (const match of Array.isArray(info?.matches) ? info.matches : []) {
    if (match?.project_id) ids.add(match.project_id);
  }
  return (Array.isArray(projects) ? projects : []).filter((project) => ids.has(project.id));
}

function matchesFilter(ws, filter, projects) {
  const q = String(filter?.q || "").trim().toLowerCase();
  if (q) {
    const hay = [ws?.name, ws?.id, ws?.group, ws?.bus, ...workspaceRoots(ws)]
      .filter((part) => typeof part === "string" && part)
      .join(" ")
      .toLowerCase();
    if (!hay.includes(q)) return false;
  }
  const status = filter?.status || "all";
  if (status === "all") return true;
  const states = resolvedProjects(ws, projects).map((project) => project.state || (project.daemon?.online ? "running" : "offline"));
  if (status === "running") return states.includes("running");
  if (status === "idle") return states.includes("idle") || states.includes("daemon_only");
  if (status === "offline") return states.includes("offline") || states.includes("error");
  return true;
}

function resolveHint(ws) {
  const info = ws?._resolve;
  if (!info) return "";
  const matches = Array.isArray(info.matches) ? info.matches : [];
  const hit = matches.find((m) => m && m.project_id === ws.id) || matches[0];
  if (!hit) {
    return `<div class="ws-resolve ws-resolve-miss small">${icon("link")}resolve 未命中（可稍后刷新）</div>`;
  }
  const matched = hit.matched_root ? `<code>${esc(hit.matched_root)}</code>` : "group 兜底命中";
  return `<div class="ws-resolve small">${icon("link")}resolve 命中 ${matched}${hit.name ? ` · ${esc(hit.name)}` : ""}</div>`;
}

function renderWorkspaceCard(ws) {
  const roots = workspaceRoots(ws);
  const name = ws.name || ws.id;
  return `
    <article class="workspace-card glass" data-workspace-id="${esc(ws.id)}">
      <header class="ws-head">
        <div class="ws-title">
          <h3 title="${esc(name)}">${esc(name)}</h3>
          <span class="tag tag-soft">${icon("folder")}${esc(ws.id)}</span>
        </div>
        <div class="card-tags">
          ${ws.group ? `<span class="tag tag-project">${esc(ws.group)}</span>` : ""}
          <span class="badge badge-multi">${icon("grid")}多仓 · ${roots.length}</span>
        </div>
      </header>
      <pre class="roots-code" title="roots">${roots.map(esc).join("\n") || "（无 roots）"}</pre>
      ${resolveHint(ws)}
      <footer class="ws-foot">
        <span class="muted small" title="${esc(ws.bus || "")}">bus · ${esc(ws.bus || "—")}</span>
        <div class="card-actions">
          <span class="muted small">${ws.updated_at ? `更新于 ${fmtTime(ws.updated_at)}` : ""}</span>
          <button type="button" class="btn btn-sm btn-ghost" data-action="workspace-edit" data-id="${esc(ws.id)}">${icon("list")}编辑</button>
        </div>
      </footer>
    </article>`;
}

export function renderWorkspacesSection({ items = [], loaded = false, error = "", filter = { q: "", status: "all" }, projects = [] } = {}) {
  const all = Array.isArray(items) ? items : [];
  const list = all.filter((ws) => matchesFilter(ws, filter, projects));
  const filtering = String(filter?.q || "").trim() !== "" || (filter?.status || "all") !== "all";
  const toolbar = `
    <div class="workspace-toolbar">
      <span class="muted small">${filtering ? `${list.length} / ${all.length} 个工作区` : `${all.length} 个工作区`} · cwd 位于任一 root 下时按最长前缀解析</span>
      <div class="section-actions">
        <button type="button" class="btn btn-sm btn-ghost" data-action="refresh-workspaces">${icon("refresh")}刷新</button>
      </div>
    </div>`;

  let body;
  if (error && all.length === 0) {
    body = `
      <div class="panel glass error-panel">
        <div class="error-icon">${icon("alert")}</div>
        <div>
          <h3>无法加载工作区</h3>
          <p class="muted">${esc(error)}</p>
        </div>
        <button type="button" class="btn btn-primary" data-action="refresh-workspaces">${icon("refresh")}重试</button>
      </div>`;
  } else if (!loaded && all.length === 0) {
    body = `<div class="boot-skeleton"><div class="skeleton card-skeleton"></div><div class="skeleton card-skeleton"></div></div>`;
  } else if (all.length === 0) {
    body = `
      <div class="panel glass empty-panel">
        <div class="empty-icon">${icon("grid")}</div>
        <h3>暂无工作区</h3>
        <p class="muted">把一个团队的多个源码仓库根目录收进同一个虚拟工作区，成员会在第一个 root 下工作。</p>
        <button type="button" class="btn btn-primary" data-action="workspace-create">${icon("plus")}创建第一个工作区</button>
      </div>`;
  } else if (list.length === 0) {
    body = `
      <div class="panel glass empty-panel compact">
        <div class="empty-icon">${icon("search")}</div>
        <h3>没有匹配的工作区</h3>
        <p class="muted">换个关键词，或把状态筛选切回「全部状态」。</p>
      </div>`;
  } else {
    const warn = error
      ? `<div class="form-error">${icon("alert")}刷新失败：${esc(error)}</div>`
      : "";
    body = `${warn}<div class="workspace-grid">${list.map(renderWorkspaceCard).join("")}</div>`;
  }

  return `${toolbar}${body}`;
}
