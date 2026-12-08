import { esc, icon, fmtNum, JOB_STATE } from "./dom.js";
import { parseDocPath } from "./jobs.js";

const NODE_W = 176;
const NODE_H = 54;
const H_GAP = 58;
const V_GAP = 16;
const PAD = 22;
const STATE_RANK = { running: 0, assigned: 1, review: 2, failed: 3, queued: 4, done: 5, cancelled: 6 };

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

function fallbackList(layers, byId, docs) {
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
                return `<button type="button" class="dag-fb-row" data-action="dag-open" data-id="${esc(id)}"${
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

export function renderDag(snapshot, opts = {}) {
  if (!snapshot) return `<div class="skeleton" style="height:200px"></div>`;
  const jobs = (Array.isArray(snapshot.jobs) ? snapshot.jobs : []).filter((j) => j && j.id);
  if (jobs.length === 0) {
    return `<div class="empty-inline">${icon("grid")}任务池为空，暂无可绘制的依赖拓扑。</div>`;
  }
  const docs = opts.docs;
  const { deps, layers, byId } = buildGraph(jobs);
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
      edges.push(
        `<path class="dag-edge" data-from="${esc(dep)}" data-to="${esc(id)}" d="M${x1} ${y1} C${mid} ${y1} ${mid} ${y2} ${x2} ${y2}"/>`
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
    const tip = `${job.title || id}（${id}）· ${st.label}${job.assigned_to ? ` · ${job.assigned_to}` : ""}`;
    nodes.push(`
      <g class="dag-node ${st.cls}" data-id="${esc(id)}" data-state="${esc(job.state || "")}" tabindex="0" role="button"
        data-action="dag-open"${doc ? ` data-run="${esc(doc.run_id)}" data-name="${esc(doc.name)}"` : ""}>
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

  return `
    <div class="dag-wrap">
      <svg class="dag-svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}" role="group" aria-label="任务依赖拓扑（DAG）">
        <g class="dag-edges">${edges.join("")}</g>
        <g class="dag-nodes">${nodes.join("")}</g>
      </svg>
    </div>
    ${fallbackList(layers, byId, docs)}
    <p class="muted small dag-hint">悬停节点高亮上下游链路 · 点击节点直读 Brief/Report · 窄屏自动降级为缩进列表</p>`;
}
