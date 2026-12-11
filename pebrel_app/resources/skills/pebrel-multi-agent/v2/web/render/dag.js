import { esc, icon, fmtNum, fmtTime, JOB_STATE } from "./dom.js";
import { parseDocPath } from "./jobs.js";

const NODE_W = 176;
const NODE_H = 54;
const H_GAP = 58;
const V_GAP = 16;
const PAD = 22;
const STATE_RANK = { running: 0, assigned: 1, review: 2, failed: 3, queued: 4, done: 5, cancelled: 6 };
const ACTIVE_STATES = new Set(["queued", "assigned", "running", "review"]);

function truncate(text, max) {
  const chars = Array.from(String(text || ""));
  return chars.length > max ? `${chars.slice(0, max - 1).join("")}…` : chars.join("");
}

function priorityOf(job) {
  return Number.isFinite(Number(job.priority)) ? Number(job.priority) : 0;
}

function compareJobs(a, b) {
  const ra = STATE_RANK[a.state] ?? 9;
  const rb = STATE_RANK[b.state] ?? 9;
  if (ra !== rb) return ra - rb;
  const pa = priorityOf(a);
  const pb = priorityOf(b);
  if (pa !== pb) return pb - pa;
  return String(a.id || "").localeCompare(String(b.id || ""));
}

function docFor(job, docs) {
  const brief = parseDocPath(job.brief_path);
  const report = parseDocPath(job.report_path);
  const ok = (doc) => doc && (!docs || !(docs instanceof Set) || docs.has(`${doc.run_id}/${doc.name}`));
  if (ok(brief)) return brief;
  if (ok(report)) return report;
  return null;
}

function buildGraph(jobs) {
  const byId = new Map();
  for (const job of jobs) if (job && job.id) byId.set(job.id, job);
  const ids = [...byId.keys()];
  const deps = new Map(ids.map((id) => [id, []]));
  const nexts = new Map(ids.map((id) => [id, []]));
  for (const job of jobs) {
    for (const dep of Array.isArray(job.depends_on) ? job.depends_on : []) {
      if (dep === job.id || !byId.has(dep)) continue;
      deps.get(job.id).push(dep);
      nexts.get(dep).push(job.id);
    }
  }
  const layer = new Map();
  const visiting = new Set();
  const layerOf = (id) => {
    if (layer.has(id)) return layer.get(id);
    if (visiting.has(id)) return 0;
    visiting.add(id);
    let l = 0;
    for (const dep of deps.get(id) || []) l = Math.max(l, layerOf(dep) + 1);
    visiting.delete(id);
    layer.set(id, l);
    return l;
  };
  for (const id of ids) layerOf(id);
  const layers = [];
  for (const id of ids) {
    const l = layer.get(id) || 0;
    (layers[l] || (layers[l] = [])).push(id);
  }
  const compact = layers.filter(Boolean);
  for (const column of compact) column.sort((a, b) => compareJobs(byId.get(a), byId.get(b)));
  return { ids, deps, nexts, layer, layers: compact, byId };
}

export function protocolForRun(protocols, runId) {
  if (!runId || !Array.isArray(protocols)) return null;
  return protocols.find((p) => p && p.run_id === runId) || null;
}

export function protocolGate(protocol) {
  if (!protocol) return null;
  if (protocol.paused) return { text: `协议已暂停（${protocol.state}），等待人工干预`, paused: true };
  if (protocol.current?.terminal) return { text: `协议已到达终态 ${protocol.state}`, terminal: true };
  if (protocol.current?.executor !== "task_pool_dag") {
    return { text: `协议门禁：节点 ${protocol.state} 由成员协作驱动，任务池暂不可分派`, gate: true };
  }
  return null;
}

function allNexts(allJobs) {
  const nexts = new Map();
  for (const job of allJobs) {
    for (const dep of Array.isArray(job.depends_on) ? job.depends_on : []) {
      if (!nexts.has(dep)) nexts.set(dep, []);
      nexts.get(dep).push(job.id);
    }
  }
  return nexts;
}

export function blockingReason(job, byId, protocols) {
  if (!job) return "";
  const st = JOB_STATE[job.state] || { label: job.state || "未知" };
  const gate = protocolGate(protocolForRun(protocols, job.run_id));
  if (job.state === "done") return { text: "已完成，无阻塞", cls: "ok" };
  if (job.state === "cancelled") return { text: "已取消", cls: "muted" };
  if (job.state === "review") return { text: `等待评审${job.assigned_to ? `（${job.assigned_to}）` : ""}`, cls: "review" };
  if (job.state === "running") return { text: `运行中${job.assigned_to ? `，执行成员 ${job.assigned_to}` : ""}`, cls: "ok" };
  if (job.state === "assigned") return { text: `已分派给 ${job.assigned_to || "成员"}，等待签收/开跑`, cls: "assigned" };
  if (job.state === "failed") return { text: "任务失败，需人工处理或重排", cls: "danger" };
  if (job.state === "queued") {
    if (gate) return { text: gate.text, cls: "danger" };
    const pending = (Array.isArray(job.depends_on) ? job.depends_on : []).filter((dep) => {
      const real = byId?.get(dep);
      return !real || real.state !== "done";
    });
    if (pending.length) {
      return {
        text: `等待上游依赖：${pending
          .map((dep) => (byId?.get(dep) ? `${dep}（${JOB_STATE[byId.get(dep).state]?.label || byId.get(dep).state}）` : `${dep}（不在当前过滤范围）`))
          .join("、")}`,
        cls: "warn",
      };
    }
    return { text: `依赖已完成，${st.label}等待调度`, cls: "muted" };
  }
  return { text: st.label || "未知状态", cls: "muted" };
}

function runCounts(jobs) {
  const counts = { total: jobs.length, done: 0, active: 0, failed: 0 };
  for (const job of jobs) {
    if (job.state === "done") counts.done += 1;
    else if (job.state === "failed") counts.failed += 1;
    else if (ACTIVE_STATES.has(job.state)) counts.active += 1;
  }
  return counts;
}

function runList(snapshot, jobs) {
  const runs = Array.isArray(snapshot.runs) ? snapshot.runs : [];
  const byId = new Map();
  for (const run of runs) if (run?.id) byId.set(run.id, run);
  for (const job of jobs) {
    if (job.run_id && !byId.has(job.run_id)) byId.set(job.run_id, { id: job.run_id, title: job.run_id });
  }
  return [...byId.values()].sort((a, b) => String(b.updated_at || "").localeCompare(String(a.updated_at || "")));
}

function runChips(runs, jobs, protocols, runId) {
  if (runs.length === 0) return "";
  const chip = (id, title, extra) => {
    const selected = id === runId;
    return `<button type="button" class="dag-run-chip${selected ? " is-selected" : ""}" data-action="dag-run" data-run="${esc(id)}"
      aria-pressed="${selected}" title="${esc(title)}">${esc(truncate(title, 24))}${extra}</button>`;
  };
  const items = runs.map((run) => {
    const list = jobs.filter((job) => job.run_id === run.id);
    const counts = runCounts(list);
    const protocol = protocolForRun(protocols, run.id);
    const badge = protocol
      ? `<span class="dag-run-proto${protocol.paused ? " is-paused" : ""}">${esc(protocol.state)}${protocol.paused ? " ⏸" : ""}</span>`
      : "";
    return chip(run.id, run.title || run.id, `${badge}<span class="dag-run-count">${counts.done}/${counts.total}</span>`);
  });
  const all = chip("", "全部 Run", `<span class="dag-run-count">${jobs.length}</span>`);
  return `<div class="dag-runs" role="group" aria-label="Run 过滤">${all}${items.join("")}</div>`;
}

function fallbackList(layers, byId, docs, selected) {
  return `
    <div class="dag-fallback">
      ${layers
        .map(
          (ids, depth) => `
        <div class="dag-fb-layer">
          <span class="dag-fb-label">L${depth}</span>
          <div class="dag-fb-rows">
            ${ids
              .map((id) => {
                const job = byId.get(id);
                const st = JOB_STATE[job.state] || { label: job.state || "未知", cls: "st-idle" };
                const doc = docFor(job, docs);
                return `<button type="button" class="dag-fb-row${selected === id ? " is-selected" : ""}" data-action="dag-select" data-id="${esc(id)}"${
                  doc ? ` data-run="${esc(doc.run_id)}" data-name="${esc(doc.name)}"` : ""
                } style="margin-left:${depth * 10}px">
                  <span class="job-state ${st.cls}">${esc(st.label)}</span>
                  <span class="dag-fb-title">${esc(truncate(job.title || id, 26))}</span>
                  <code>${esc(id)}</code>
                </button>`;
              })
              .join("")}
          </div>
        </div>`
        )
        .join("")}
    </div>`;
}

function depChip(id, byId, { external = false } = {}) {
  const job = byId.get(id);
  const st = job ? JOB_STATE[job.state] || { label: job.state || "未知", cls: "st-idle" } : null;
  const cls = ["dag-dep-chip", st?.cls || "st-idle", external ? "is-external" : ""].filter(Boolean).join(" ");
  return `<button type="button" class="${cls}" data-action="dag-select" data-id="${esc(id)}"
    title="${esc(`${id}${st ? ` · ${st.label}` : " · 不在当前过滤范围"}`)}">${esc(truncate(id, 18))}${
    st ? `<span class="dag-dep-state">${esc(st.label)}</span>` : `<span class="dag-dep-state">过滤外</span>`
  }</button>`;
}

function docLinks(job) {
  const brief = parseDocPath(job.brief_path);
  const report = parseDocPath(job.report_path);
  const link = (doc, kind, label) =>
    doc
      ? `<button type="button" class="job-doc ${kind}" data-action="job-doc" data-run="${esc(doc.run_id)}" data-name="${esc(doc.name)}">${icon(
          "file"
        )}${label}</button>`
      : `<span class="muted small">无${label}</span>`;
  return `<div class="dag-detail-docs">${link(brief, "brief", "Brief")}${link(report, "report", "Report")}</div>`;
}

export function renderDagDetail(job, { byId, nexts, protocols, docs, runId } = {}) {
  if (!job) return `<div class="empty-inline">选择任务节点查看阻塞原因、上下游依赖与文档。</div>`;
  const st = JOB_STATE[job.state] || { label: job.state || "未知", cls: "st-idle" };
  const protocol = protocolForRun(protocols, job.run_id);
  const gate = protocolGate(protocol);
  const reason = blockingReason(job, byId, protocols);
  const upstream = Array.isArray(job.depends_on) ? job.depends_on : [];
  const downstream = nexts?.get(job.id) || [];
  const external = (id) => !byId?.has(id) || byId.get(id).run_id !== job.run_id;
  return `
    <article class="dag-detail">
      <header class="dag-detail-head">
        <div>
          <h3>${esc(job.title || job.id)}</h3>
          <div class="dag-detail-meta">
            <code>${esc(job.id)}</code>
            <span class="state-pill ${st.cls}">${esc(st.label)}</span>
            ${job.role ? `<span class="tag">${esc(job.role)}</span>` : ""}
            <span class="muted small">优先级 ${fmtNum(job.priority)}</span>
            ${job.assigned_to ? `<span class="muted small">执行 ${esc(job.assigned_to)}</span>` : ""}
          </div>
        </div>
        <div class="dag-detail-actions">
          <button type="button" class="btn btn-ghost btn-sm" data-action="dag-run" data-run="${esc(job.run_id || "")}">${icon(
            "grid"
          )}回到 Run</button>
          ${
            protocol
              ? `<button type="button" class="btn btn-ghost btn-sm" data-action="dag-protocol" data-thread="${esc(protocol.thread_id)}">${icon(
                  "layers"
                )}协议图</button>`
              : ""
          }
        </div>
      </header>
      <div class="dag-blocking ${reason.cls}" data-role="dag-blocking">
        <b>${job.state === "queued" ? "阻塞原因" : "当前状态"}</b>
        <span>${esc(reason.text)}</span>
        ${gate ? `<span class="badge badge-danger">协议门禁</span>` : ""}
      </div>
      <div class="dag-detail-grid">
        <section><h4>上游依赖${upstream.length ? `（${upstream.length}）` : ""}</h4>
          <div class="dag-dep-list">${upstream.length ? upstream.map((id) => depChip(id, byId || new Map(), { external: external(id) })).join("") : `<span class="muted small">无依赖</span>`}</div>
        </section>
        <section><h4>下游任务${downstream.length ? `（${downstream.length}）` : ""}</h4>
          <div class="dag-dep-list">${downstream.length ? downstream.map((id) => depChip(id, byId || new Map(), { external: external(id) })).join("") : `<span class="muted small">无下游</span>`}</div>
        </section>
      </div>
      <div class="dag-detail-grid">
        <section><h4>Run</h4><div class="muted small"><code>${esc(job.run_id || "—")}</code></div></section>
        <section><h4>文档</h4>${docLinks(job)}</section>
      </div>
      ${protocol ? `<div class="dag-detail-protocol"><span class="muted small">关联协议 <code>${esc(protocol.thread_id)}</code> · 当前节点 <code>${esc(
        protocol.state
      )}</code>${protocol.paused ? " · 已暂停" : ""}</span></div>` : ""}
    </article>`;
}

export function renderDag(snapshot, opts = {}) {
  if (!snapshot) return `<div class="skeleton" style="height:200px"></div>`;
  const allJobs = (Array.isArray(snapshot.jobs) ? snapshot.jobs : []).filter((j) => j && j.id);
  const protocols = Array.isArray(opts.protocols) ? opts.protocols : [];
  const runs = runList(snapshot, allJobs);
  const runId = runs.some((run) => run.id === opts.runId) ? opts.runId : "";
  const jobs = runId ? allJobs.filter((job) => job.run_id === runId) : allJobs;
  const toolbar = runChips(runs, allJobs, protocols, runId);
  if (allJobs.length === 0) {
    return `<div class="dag-root">${toolbar}<div class="empty-inline">${icon("grid")}任务池为空，暂无可绘制的依赖拓扑。</div></div>`;
  }
  if (jobs.length === 0) {
    return `<div class="dag-root">${toolbar}<div class="empty-inline">${icon("grid")}当前 Run 没有任务。
      <button type="button" class="btn btn-ghost btn-xs" data-action="dag-run" data-run="">查看全部 Run</button></div></div>`;
  }
  const docs = opts.docs;
  const { deps, nexts, layers, byId } = buildGraph(jobs);
  const allById = new Map(allJobs.map((job) => [job.id, job]));
  const nextsAll = allNexts(allJobs);
  const selected = opts.selectedId && allById.has(opts.selectedId) ? opts.selectedId : "";
  const maxRows = Math.max(1, ...layers.map((l) => l.length));
  const width = PAD * 2 + layers.length * NODE_W + Math.max(0, layers.length - 1) * H_GAP;
  const height = PAD * 2 + maxRows * NODE_H + Math.max(0, maxRows - 1) * V_GAP;

  const pos = new Map();
  layers.forEach((ids, col) => {
    const offset = ((maxRows - ids.length) * (NODE_H + V_GAP)) / 2;
    ids.forEach((id, row) => {
      pos.set(id, {
        x: PAD + col * (NODE_W + H_GAP),
        y: PAD + offset + row * (NODE_H + V_GAP),
      });
    });
  });

  const nodeDot = { running: "var(--ok)", assigned: "var(--accent)", review: "var(--violet)", failed: "var(--danger)" };

  const edges = [];
  for (const [id, list] of deps) {
    for (const dep of list) {
      const a = pos.get(dep);
      const b = pos.get(id);
      if (!a || !b) continue;
      const x1 = a.x + NODE_W;
      const y1 = a.y + NODE_H / 2;
      const x2 = b.x;
      const y2 = b.y + NODE_H / 2;
      const mid = (x1 + x2) / 2;
      const active = selected && (selected === dep || selected === id) ? " is-active" : "";
      edges.push(
        `<path class="dag-edge${active}" data-from="${esc(dep)}" data-to="${esc(id)}" d="M${x1} ${y1} C${mid} ${y1} ${mid} ${y2} ${x2} ${y2}"/>`
      );
    }
  }

  const nodes = [];
  for (const [id, p] of pos) {
    const job = byId.get(id);
    const st = JOB_STATE[job.state] || { label: job.state || "未知", cls: "st-idle" };
    const doc = docFor(job, docs);
    const title = truncate(job.title || id, 15);
    const sub = `${truncate(id, 12)}${job.role ? ` · ${truncate(job.role, 8)}` : ""}`;
    const reason = blockingReason(job, allById, protocols);
    const tip = `${job.title || id}（${id}）· ${st.label}${job.assigned_to ? ` · ${job.assigned_to}` : ""}${
      job.state === "queued" ? ` · ${reason.text}` : ""
    }`;
    nodes.push(`
      <g class="dag-node ${st.cls}${selected === id ? " is-selected" : ""}" data-id="${esc(id)}" data-state="${esc(job.state || "")}"
        tabindex="0" role="button" aria-label="${esc(tip)}"${selected === id ? ' aria-pressed="true"' : ""}
        data-action="dag-select"${doc ? ` data-run="${esc(doc.run_id)}" data-name="${esc(doc.name)}"` : ""}>
        <title>${esc(tip)}</title>
        <rect class="dag-node-box" x="${p.x}" y="${p.y}" width="${NODE_W}" height="${NODE_H}" rx="8"/>
        <rect class="dag-node-stripe" x="${p.x}" y="${p.y}" width="3" height="${NODE_H}" rx="1.5"/>
        <circle class="dag-node-dot" cx="${p.x + 14}" cy="${p.y + 15}" r="3" style="fill:${
      nodeDot[job.state] || "var(--text-tertiary)"
    }"/>
        <text class="dag-node-title" x="${p.x + 24}" y="${p.y + 19}">${esc(title)}</text>
        <text class="dag-node-sub" x="${p.x + 14}" y="${p.y + 39}">${esc(sub)}</text>
      </g>`);
  }

  const selectedJob = selected ? allById.get(selected) : null;
  const counts = runCounts(jobs);
  const runName = runs.find((run) => run.id === runId)?.title || (runId ? runId : "全部 Run");
  return `
    <div class="dag-root">
      ${toolbar}
      <div class="dag-summary muted small">
        当前视图：${esc(runName)} · 任务 ${fmtNum(counts.total)} · 完成 ${fmtNum(counts.done)} · 活跃 ${fmtNum(counts.active)} · 失败 ${fmtNum(counts.failed)}
        ${runId ? `<button type="button" class="btn btn-ghost btn-xs" data-action="dag-run" data-run="">清除 Run 过滤</button>` : ""}
      </div>
      <div class="dag-wrap">
        <svg class="dag-svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}" role="group" aria-label="任务依赖拓扑（DAG），当前 ${esc(runName)}">
          <g class="dag-edges">${edges.join("")}</g>
          <g class="dag-nodes">${nodes.join("")}</g>
        </svg>
      </div>
      ${fallbackList(layers, byId, docs, selected)}
      ${(opts.detail ?? true) ? `<div id="dag-detail-slot">${renderDagDetail(selectedJob, {
        byId: allById,
        nexts: nextsAll,
        protocols,
        docs,
        runId,
      })}</div>` : ""}
      <p class="muted small dag-hint">点击任务节点查看状态、上下游与阻塞原因 · ↑/↓ 在同层移动，←/→ 跨层 · 悬停高亮上下游链路 · 窄屏自动降级为缩进列表</p>
    </div>`;
}
