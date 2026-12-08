import { esc, icon, fmtTime, fmtBytes, fmtNum } from "./dom.js";

const STATUS_META = {
  candidate: { label: "待审核", cls: "mem-candidate" },
  active: { label: "生效中", cls: "mem-active" },
  superseded: { label: "已替代", cls: "mem-archived" },
  rejected: { label: "已拒绝", cls: "mem-archived" },
};

const TABS = [
  { key: "candidate", label: "待审核" },
  { key: "active", label: "生效中" },
  { key: "archived", label: "已淘汰" },
  { key: "all", label: "全部" },
];

function counts(stats, items) {
  if (!stats) {
    const c = { candidate: 0, active: 0, archived: 0, all: 0 };
    for (const m of items || []) {
      c.all += 1;
      if (m.status === "candidate") c.candidate += 1;
      else if (m.status === "active") c.active += 1;
      else c.archived += 1;
    }
    return c;
  }
  const candidate = Number(stats.candidate || 0);
  const active = Number(stats.active || 0);
  const archived = Number(stats.superseded || 0) + Number(stats.rejected || 0);
  return { candidate, active, archived, all: candidate + active + archived };
}

function visibleItems(d) {
  const items = Array.isArray(d.memoryItems) ? d.memoryItems : [];
  const status = d.memoryStatus || "candidate";
  if (status === "all") return items;
  if (status === "archived") {
    return items.filter((m) => m.status === "superseded" || m.status === "rejected");
  }
  return items.filter((m) => m.status === status);
}

function tabsBar(d) {
  const c = counts(d.memoryStats, Array.isArray(d.memoryItems) ? d.memoryItems : []);
  return `
    <div class="memory-tabs" role="tablist" aria-label="经验库状态筛选">
      ${TABS.map(
        (t) =>
          `<button type="button" class="memory-tab${
            (d.memoryStatus || "candidate") === t.key ? " active" : ""
          }" data-action="memory-status" data-status="${t.key}" role="tab" aria-selected="${
            (d.memoryStatus || "candidate") === t.key
          }">${t.label}<span class="memory-tab-count">${fmtNum(c[t.key] || 0)}</span></button>`
      ).join("")}
    </div>`;
}

function memoryRow(m) {
  const meta = STATUS_META[m.status] || { label: m.status || "未知", cls: "mem-archived" };
  const triggers = Array.isArray(m.triggers) ? m.triggers : [];
  const hits = Number(m.hits || 0);
  const canCurate = m.status === "candidate";
  const canReject = m.status === "candidate" || m.status === "active";
  return `
    <article class="memory-row" data-status="${esc(m.status || "")}">
      <div class="memory-row-head">
        <span class="badge ${meta.cls}">${esc(meta.label)}</span>
        <span class="memory-role">${esc(m.role || "*")}</span>
        <h4 class="memory-title" title="${esc(m.title || "")}">${esc(m.title || m.id || "未命名经验")}</h4>
        <span class="memory-hits" title="命中次数">${icon("zap")}${fmtNum(hits)}</span>
      </div>
      ${
        triggers.length
          ? `<div class="memory-triggers">触发词：${triggers.map((t) => `<code>${esc(t)}</code>`).join(" ")}</div>`
          : ""
      }
      <p class="memory-rule">${esc(m.rule || "")}</p>
      <div class="memory-row-foot">
        <span class="muted small">${m.source_run ? `来源 ${esc(m.source_run)}` : ""}${
        m.updated_at ? ` · ${fmtTime(m.updated_at)}` : ""
      }</span>
        ${
          canCurate || canReject
            ? `<div class="memory-row-actions">
                ${canCurate ? `<button type="button" class="btn btn-primary btn-xs" data-action="memory-curate" data-id="${esc(
                m.id
              )}" data-status="approve">${icon("check")}批准</button>` : ""}
                ${canReject ? `<button type="button" class="btn btn-ghost btn-xs danger-text" data-action="memory-curate" data-id="${esc(
                m.id
              )}" data-status="reject">${icon("ban")}拒绝</button>` : ""}
              </div>`
            : ""
        }
      </div>
    </article>`;
}

function skeletonCard(d) {
  const sk = d.memorySkeleton || {};
  const lines = Number(sk.line_count || 0);
  const max = Number(sk.max_lines || 80);
  const pct = max ? Math.min(100, Math.round((lines / max) * 100)) : 0;
  const exists = sk.exists !== false && Boolean(sk.content);
  return `
    <section class="panel glass memory-doc">
      <header class="panel-head">
        <h3>${icon("file")}静态骨架 · MEMORY.md</h3>
        <div class="memory-doc-actions">
          <button type="button" class="btn btn-ghost btn-xs" data-action="memory-refresh">${icon("refresh")}刷新</button>
          ${
            exists
              ? `<button type="button" class="btn btn-ghost btn-xs" data-action="memory-full">${icon("external")}全屏阅读</button>`
              : `<button type="button" class="btn btn-primary btn-xs" data-action="memory-init">${icon("plus")}初始化骨架</button>`
          }
        </div>
      </header>
      <div class="memory-doc-meta">
        <code class="memory-path" title="${esc(sk.path || ".agent-bus/memory/MEMORY.md")}">${esc(
    sk.path || ".agent-bus/memory/MEMORY.md"
  )}</code>
        <span class="muted small">${fmtNum(lines)} / ${fmtNum(max)} 行${
    sk.byte_length ? ` · ${fmtBytes(sk.byte_length)}` : ""
  }</span>
      </div>
      <div class="memory-gauge" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${pct}" aria-label="MEMORY.md 行数水位">
        <span class="memory-gauge-fill${pct >= 90 ? " is-full" : ""}" style="width:${pct}%"></span>
      </div>
      ${
        exists
          ? `<pre class="memory-md">${esc(sk.content)}</pre>`
          : `<div class="empty-inline small">尚未初始化 MEMORY.md。点击「初始化骨架」生成标准四段模板（仓库地图 / 构建门禁 / 硬红线 / 协作约定）。</div>`
      }
    </section>`;
}

function memoriesCard(d) {
  const items = visibleItems(d);
  const loading = d.memoryLoading && !d.memoryLoaded;
  return `
    <section class="panel glass memory-list">
      <header class="panel-head">
        <h3>${icon("brain")}动态经验库 · memories (${fmtNum(items.length)})</h3>
        <input class="input memory-search" type="search" data-role="memory-search" value="${esc(
          d.memoryQuery || ""
        )}" placeholder="搜索标题 / 触发词…" aria-label="搜索经验库">
      </header>
      ${tabsBar(d)}
      <div class="memory-rows">${
        loading
          ? `<div class="skeleton" style="height:120px"></div>`
          : items.length
          ? items.map(memoryRow).join("")
          : `<div class="empty-inline small">${
              d.memoryQuery ? "没有匹配的经验条目。" : "该状态下暂无经验。候选经验会在返工或蒸馏时自动收集。"
            }</div>`
      }</div>
    </section>`;
}

function gcSummary(gc) {
  if (!gc) return "";
  const runs = gc.runs || {};
  const pruned = Array.isArray(runs.pruned) ? runs.pruned.length : 0;
  const trimmed = Array.isArray(runs.trimmed_logs) ? runs.trimmed_logs.length : 0;
  const archived = Array.isArray(gc.archived) ? gc.archived.length : 0;
  const db = gc.db_pruned || {};
  const parts = [
    `${pruned} 个 Run 已${gc.dry_run ? "可清理" : "清理"}`,
    `${archived} 个归档`,
    `${trimmed} 个日志裁剪`,
    `DB 剪枝 ${fmtNum(db.events)} 事件 / ${fmtNum(db.messages)} 消息`,
  ];
  return `<div class="memory-gc-result"><b>${gc.dry_run ? "清理预览" : "清理完成"}</b><span class="muted small">${parts.join(
    " · "
  )}</span></div>`;
}

function maintenanceCard(d) {
  const stats = d.memoryStats || {};
  const c = counts(stats, Array.isArray(d.memoryItems) ? d.memoryItems : []);
  return `
    <section class="panel glass memory-maint">
      <header class="panel-head">
        <h3>${icon("layers")}存储与维护 · orch gc</h3>
        <div class="memory-maint-actions">
          <button type="button" class="btn btn-ghost btn-xs" data-action="memory-gc-preview">${icon("search")}预览清理</button>
          <button type="button" class="btn btn-ghost btn-xs danger-text" data-action="memory-gc">${icon("trash")}执行 GC</button>
        </div>
      </header>
      <p class="muted small">生效 ${fmtNum(c.active)} · 待审 ${fmtNum(c.candidate)} · 已淘汰 ${fmtNum(c.archived)} · 命中合计 ${fmtNum(
    stats.total_hits
  )}。GC 按保留策略清理历史 Run 与数据库行，默认先预览。</p>
      ${gcSummary(d.memoryGc)}
    </section>`;
}

export function renderMemoryInner(d) {
  if (!d) return "";
  if (d.memoryError) {
    return `
      <div class="empty-panel memory-degrade">
        <div class="empty-icon">${icon("alert")}</div>
        <h3>团队记忆暂不可用</h3>
        <p class="muted">${esc(d.memoryError)}</p>
        <button type="button" class="btn btn-ghost btn-sm" data-action="memory-refresh">${icon("refresh")}重试</button>
      </div>`;
  }
  if (d.memoryAvailable === false) {
    return `
      <div class="empty-panel memory-degrade">
        <div class="empty-icon">${icon("brain")}</div>
        <h3>团队记忆功能尚未启用</h3>
        <p class="muted">当前 orch-daemon 未提供记忆接口。升级 daemon 后即可在此查看 MEMORY.md 骨架、审核 candidate 经验并触发 gc。</p>
        <button type="button" class="btn btn-ghost btn-sm" data-action="memory-refresh">${icon("refresh")}重新检测</button>
      </div>`;
  }
  if (!d.memoryLoaded && d.memoryLoading) {
    return `<div class="memory-layout"><div class="skeleton" style="height:220px"></div><div class="skeleton" style="height:220px"></div></div>`;
  }
  return `
    <div class="memory-layout">
      ${skeletonCard(d)}
      ${memoriesCard(d)}
    </div>
    ${maintenanceCard(d)}`;
}
