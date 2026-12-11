import { esc, icon, fmtNum, fmtTime, encodePathPart } from "./dom.js";

const NODE_W = 178;
const NODE_H = 68;
const H_GAP = 78;
const V_GAP = 20;
const PAD = 24;

const ACTION_LABELS = {
  submit_turn_artifact: "提交成果",
  approve_review: "通过评审",
  request_rework: "打回修改",
  submit_plan: "提交计划",
  submit_proposal: "提交提案",
  submit_critique: "提交评审意见",
  submit_synthesis: "提交汇总结论",
  submit_draft: "提交草稿",
  contribute: "发言",
  finish: "结束",
  approve_delivery: "通过交付",
  request_changes: "要求修改",
  dag_drained: "任务池排空",
};

const QUORUM_LABELS = { all: "全员", "any:1": "任一", majority: "多数", dag_drained: "任务池排空" };

const OWNER_LABELS = {
  moderator: "主持人",
  "parallel:participants": "全部参与者",
};

export function actionLabel(action) {
  const value = String(action || "");
  return ACTION_LABELS[value] || value || "—";
}

export function ownerLabel(owner) {
  const value = String(owner || "");
  if (!value) return "—";
  if (OWNER_LABELS[value]) return OWNER_LABELS[value];
  if (value.startsWith("role:")) return `角色 ${value.slice(5)}`;
  return value;
}

function quorumLabel(quorum) {
  return QUORUM_LABELS[quorum] || quorum || "任一";
}

export function protocolThreads(d) {
  const list = Array.isArray(d?.snapshot?.protocols) ? d.snapshot.protocols : [];
  return list.filter((p) => p && p.thread_id);
}

export function resolveSelectedProtocol(d) {
  const list = protocolThreads(d);
  if (list.length === 0) return null;
  return list.find((p) => p.thread_id === d.protocolThreadId) || list[0];
}

// Keeps the panel diff-based even while the Thread <select> has focus, so SSE
// snapshots still update the graph and obligations without stealing the caret.
export function applyProtocolPatch(d, { active = null, patch = () => {}, focusNode = () => {} } = {}) {
  const focusedNode = active?.matches?.(".proto-node") ? active.dataset.state : "";
  const list = protocolThreads(d);
  const selected = resolveSelectedProtocol(d);
  if (selected) {
    d.protocolThreadId = selected.thread_id;
    const known = Object.hasOwn(selected.states || {}, d.protocolNodeId) || (selected.terminals || []).includes(d.protocolNodeId);
    if (d.protocolNodeId && !known) d.protocolNodeId = null;
  } else {
    d.protocolNodeId = null;
  }
  patch();
  if (focusedNode) focusNode(focusedNode);
  if (!list.length) d.protocolThreadId = null;
  return selected;
}

// The override draft is bound to the project/thread/revision captured when the
// drawer opened; later Thread selection changes must never retarget the write.
export function overrideRequest(detail, form, body = {}) {
  const projectId = form?.dataset?.project || "";
  const threadId = form?.dataset?.thread || "";
  if (!projectId || !threadId) return { error: "干预草稿缺少目标项目或 Thread，请重新打开人工干预。" };
  if (detail?.id && projectId !== detail.id) return { error: "项目已切换，请重新打开人工干预。" };
  const rawRevision = form?.dataset?.revision;
  const revision = rawRevision == null || rawRevision === "" ? null : Number(rawRevision);
  const base = `/api/projects/${encodePathPart(projectId)}/threads/${encodeURIComponent(threadId)}`;
  return {
    projectId,
    threadId,
    revision: Number.isFinite(revision) ? revision : null,
    path: `${base}/human_override`,
    protocolPath: `${base}/protocol`,
    body: { ...body, revision: Number.isFinite(revision) ? revision : body?.revision },
  };
}

function stateEntries(protocol) {
  return Object.entries(protocol?.states || {});
}

function terminalNames(protocol) {
  return (Array.isArray(protocol?.terminals) ? protocol.terminals : []).filter((name) => !Object.hasOwn(protocol.states || {}, name));
}

function currentNode(protocol, nodeId) {
  const name = nodeId || protocol?.state;
  if (!name) return null;
  const state = Object.hasOwn(protocol?.states || {}, name) ? protocol.states[name] : null;
  return {
    name,
    state,
    terminal: !state,
    current: name === protocol?.state,
    blocked: name === protocol?.state && protocol?.obligations?.length > 0,
  };
}

export function protocolLayout(protocol) {
  const states = protocol?.states || {};
  const names = Object.keys(states);
  const terminals = terminalNames(protocol);
  const all = [...names, ...terminals];
  const edges = [];
  for (const [from, state] of Object.entries(states)) {
    for (const [action, to] of Object.entries(state?.transitions || {})) {
      edges.push({ from, to, action, back: false });
    }
  }
  const depth = new Map();
  if (protocol?.initial && all.includes(protocol.initial)) depth.set(protocol.initial, 0);
  const queue = [...depth.keys()];
  while (queue.length) {
    const cur = queue.shift();
    for (const edge of edges) {
      if (edge.from !== cur || depth.has(edge.to)) continue;
      depth.set(edge.to, depth.get(cur) + 1);
      queue.push(edge.to);
    }
  }
  const maxStateDepth = Math.max(0, ...names.map((name) => depth.get(name) ?? 0));
  for (const name of all) if (!depth.has(name)) depth.set(name, name && terminals.includes(name) ? 0 : 0);
  for (const name of terminals) {
    const incoming = edges.filter((edge) => edge.to === name);
    const base = incoming.length ? Math.max(...incoming.map((edge) => depth.get(edge.from) ?? 0)) : maxStateDepth;
    depth.set(name, base + 1);
  }
  for (const edge of edges) edge.back = (depth.get(edge.to) ?? 0) <= (depth.get(edge.from) ?? 0);
  const columns = [];
  all.forEach((name, order) => {
    const col = depth.get(name) ?? 0;
    (columns[col] || (columns[col] = [])).push({ name, order });
  });
  const compact = columns.filter(Boolean).map((col) => col.sort((a, b) => a.order - b.order).map((item) => item.name));
  const maxRows = Math.max(1, ...compact.map((col) => col.length));
  const width = PAD * 2 + compact.length * NODE_W + Math.max(0, compact.length - 1) * H_GAP;
  const height = PAD * 2 + maxRows * NODE_H + Math.max(0, maxRows - 1) * V_GAP;
  const pos = new Map();
  compact.forEach((names, col) => {
    const offset = ((maxRows - names.length) * (NODE_H + V_GAP)) / 2;
    names.forEach((name, row) => {
      pos.set(name, { x: PAD + col * (NODE_W + H_GAP), y: PAD + offset + row * (NODE_H + V_GAP), depth: depth.get(name) ?? 0 });
    });
  });
  return { names, terminals, all, edges, depth, columns: compact, pos, width, height };
}

function shortList(list, max = 2) {
  const items = (Array.isArray(list) ? list : []).filter(Boolean);
  if (items.length === 0) return "—";
  return items.length > max ? `${items.slice(0, max).join("、")} +${items.length - max}` : items.join("、");
}

function nodeSubLines(protocol, name, state) {
  const owners = protocol?.owners_by_state?.[name] || [];
  const owner = state ? ownerLabel(state.owner) : "终态";
  const people = owners.length ? shortList(owners, 2) : state?.executor === "task_pool_dag" ? "任务池 DAG" : owner;
  const visits = Number(protocol?.visits?.[name] || 0);
  const blocker = name === protocol?.state && protocol?.obligations?.length ? `阻塞 ${protocol.obligations.length}` : "";
  return { line1: people, line2: `${visits ? `第 ${fmtNum(visits)} 次 · ` : ""}${blocker || (state ? quorumLabel(state.quorum) : "终态")}` };
}

function renderEdgeLabels(edges, pos) {
  return edges
    .map((edge) => {
      const a = pos.get(edge.from);
      const b = pos.get(edge.to);
      if (!a || !b) return "";
      const x = (a.x + NODE_W + b.x) / 2;
      const y = edge.back ? Math.max(a.y, b.y) + NODE_H + 18 : (a.y + b.y) / 2 + NODE_H / 2 - 7;
      return `<text class="proto-edge-label${edge.back ? " is-back" : ""}" x="${x}" y="${y}" text-anchor="middle">${esc(
        actionLabel(edge.action)
      )}</text>`;
    })
    .join("");
}

export function renderProtocolGraph(protocol, { selected } = {}) {
  if (!protocol || !Object.keys(protocol.states || {}).length) {
    return `<div class="empty-inline">${icon("layers")}协议未声明状态，暂无可绘制内容。</div>`;
  }
  const layout = protocolLayout(protocol);
  const { edges, pos, width, height } = layout;
  const edgePaths = edges
    .map((edge) => {
      const a = pos.get(edge.from);
      const b = pos.get(edge.to);
      if (!a || !b) return "";
      const x1 = a.x + NODE_W;
      const y1 = a.y + NODE_H / 2;
      const x2 = b.x;
      const y2 = b.y + NODE_H / 2;
      const sag = edge.back ? Math.min(90, Math.max(36, height - Math.max(y1, y2) - 24)) : 0;
      const path = edge.back
        ? `M${x1} ${y1} C${x1} ${y1 + sag} ${x2} ${y2 + sag} ${x2} ${y2}`
        : `M${x1} ${y1} C${(x1 + x2) / 2} ${y1} ${(x1 + x2) / 2} ${y2} ${x2} ${y2}`;
      return `<path class="proto-edge${edge.back ? " is-back" : ""}" data-from="${esc(edge.from)}" data-to="${esc(edge.to)}" d="${path}" marker-end="url(#${
        edge.back ? "proto-arrow-back" : "proto-arrow"
      })"><title>${esc(`${edge.from} · ${actionLabel(edge.action)} → ${edge.to}${edge.back ? "（回退）" : ""}`)}</title></path>`;
    })
    .join("");

  const nodes = layout.all
    .map((name, index) => {
      const p = pos.get(name);
      const state = protocol.states[name];
      const node = currentNode(protocol, name);
      const cls = [
        "proto-node",
        node.terminal ? "is-terminal" : "",
        node.current ? "is-current" : "",
        node.blocked ? "is-blocked" : "",
        selected === name ? "is-selected" : "",
      ]
        .filter(Boolean)
        .join(" ");
      const sub = nodeSubLines(protocol, name, state);
      const badges = [
        node.current ? "当前" : "",
        node.blocked ? `⛔ 阻塞 ${protocol.obligations.length}` : "",
        node.terminal ? "终态" : "",
      ].filter(Boolean);
      const tip = `${name}${node.current ? "（当前）" : ""}${node.terminal ? "（终态）" : ""} · ${
        state ? ownerLabel(state.owner) : "终态"
      }${node.blocked ? ` · 阻塞义务 ${protocol.obligations.length}` : ""}`;
      return `
        <g class="${cls}" data-action="protocol-node" data-state="${esc(name)}" data-index="${index}" tabindex="0"
          role="button" aria-label="${esc(tip)}"${node.current ? ' aria-current="step"' : ""}>
          <title>${esc(tip)}</title>
          <rect class="proto-node-box" x="${p.x}" y="${p.y}" width="${NODE_W}" height="${NODE_H}" rx="9"/>
          <rect class="proto-node-stripe" x="${p.x}" y="${p.y}" width="4" height="${NODE_H}" rx="2"/>
          <text class="proto-node-title" x="${p.x + 16}" y="${p.y + 21}">${esc(name)}</text>
          ${badges.length ? `<text class="proto-node-badge" x="${p.x + NODE_W - 12}" y="${p.y + 20}" text-anchor="end">${esc(badges.join(" · "))}</text>` : ""}
          <text class="proto-node-sub" x="${p.x + 16}" y="${p.y + 42}">${esc(sub.line1)}</text>
          <text class="proto-node-sub${node.blocked ? " is-blocked" : ""}" x="${p.x + 16}" y="${p.y + 58}">${esc(sub.line2)}</text>
        </g>`;
    })
    .join("");

  return `
    <div class="protocol-graph-wrap">
      <svg class="protocol-svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}" role="group"
        aria-label="协议状态机：当前 ${esc(protocol.state || "未知")}${protocol.paused ? "（已暂停）" : ""}">
        <defs>
          <marker id="proto-arrow" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
            <path class="proto-arrow-head" d="M0 0L8 4L0 8z"/>
          </marker>
          <marker id="proto-arrow-back" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
            <path class="proto-arrow-head is-back" d="M0 0L8 4L0 8z"/>
          </marker>
        </defs>
        <g class="proto-edges">${edgePaths}</g>
        <g class="proto-edge-labels">${renderEdgeLabels(edges, pos)}</g>
        <g class="proto-nodes">${nodes}</g>
      </svg>
    </div>
    ${renderProtocolFallback(protocol, selected)}
    <p class="muted small protocol-hint">←/→/↑/↓ 切换节点 · Enter 查看详情 · 红色 ⛔ 表示阻塞中的 Obligation · 窄屏自动降级为列表</p>`;
}

function renderProtocolFallback(protocol, selected) {
  const layout = protocolLayout(protocol);
  const ordered = [...layout.all].sort((a, b) => (layout.depth.get(a) ?? 0) - (layout.depth.get(b) ?? 0) || a.localeCompare(b));
  return `<div class="protocol-fallback">${ordered
    .map((name) => {
      const state = protocol.states[name];
      const node = currentNode(protocol, name);
      const owner = state ? ownerLabel(state.owner) : "终态";
      const cls = [node.current ? "is-current" : "", node.blocked ? "is-blocked" : "", selected === name ? "is-selected" : ""]
        .filter(Boolean)
        .join(" ");
      return `<button type="button" class="protocol-fb-row ${cls}" data-action="protocol-node" data-state="${esc(name)}">
        <span class="protocol-fb-name">${esc(name)}</span>
        <span class="protocol-fb-owner">${esc(owner)}</span>
        ${node.current ? `<span class="badge badge-current">当前</span>` : ""}
        ${node.blocked ? `<span class="badge badge-blocked">⛔ 阻塞 ${protocol.obligations.length}</span>` : ""}
        ${node.terminal ? `<span class="badge badge-terminal">终态</span>` : ""}
      </button>`;
    })
    .join("")}</div>`;
}

function actionChips(state) {
  const actions = Array.isArray(state?.allowed_actions) ? state.allowed_actions : [];
  const transitions = state?.transitions || {};
  if (actions.length === 0) return `<span class="muted small">该状态无成员动作${state?.executor ? "（由任务池 DAG 驱动）" : ""}</span>`;
  return actions
    .map((action) => {
      const target = transitions[action];
      return `<span class="proto-action" title="${esc(action)}${target ? ` → ${esc(target)}` : ""}">${esc(actionLabel(action))}${
        target ? `<span class="proto-action-target">→ ${esc(target)}</span>` : ""
      }</span>`;
    })
    .join("");
}

function obligationRows(protocol) {
  const obligations = Array.isArray(protocol?.obligations) ? protocol.obligations : [];
  if (obligations.length === 0) return `<div class="muted small">当前节点无待履行义务。</div>`;
  return `<ul class="proto-obligations">${obligations
    .map(
      (row) => `<li class="proto-obligation">
        <span class="proto-obligation-icon" aria-hidden="true">⛔</span>
        <span class="proto-obligation-body">
          <b>${esc(row.member_id)}</b>
          <span class="muted small">责任人在节点 <code>${esc(protocol.state)}</code> 阻塞</span>
          <span class="proto-obligation-actions">${(Array.isArray(row.actions) ? row.actions : []).map((a) => esc(actionLabel(a))).join("、")}</span>
        </span>
        <span class="badge badge-blocked">${esc(row.state === "escalated" ? "已升级" : "待履行")}</span>
      </li>`
    )
    .join("")}</ul>`;
}

function participantChips(protocol) {
  const participants = Object.entries(protocol?.participants || {});
  if (participants.length === 0) return `<span class="muted small">未声明参与者</span>`;
  return participants
    .map(
      ([id, role]) =>
        `<span class="proto-participant${protocol.moderator === id ? " is-moderator" : ""}${protocol.current?.owners?.includes(id) ? " is-owner" : ""}"
          title="${esc(`${id} · 角色 ${role}${protocol.moderator === id ? " · 主持人" : ""}${protocol.current?.owners?.includes(id) ? " · 当前责任人" : ""}`)}">
          <code>${esc(id)}</code><span>${esc(role)}</span>${protocol.moderator === id ? `<span class="badge">主持</span>` : ""}
        </span>`
    )
    .join("");
}

export function renderProtocolNodeInfo(protocol, nodeId) {
  const node = currentNode(protocol, nodeId);
  if (!node) return `<div class="empty-inline">选择一个状态节点查看详情。</div>`;
  const state = node.state;
  const badges = [
    node.current ? `<span class="badge badge-current">当前状态</span>` : "",
    node.blocked ? `<span class="badge badge-blocked">⛔ 阻塞</span>` : "",
    node.terminal ? `<span class="badge badge-terminal">终态</span>` : "",
  ].join("");
  const transitions = Object.entries(state?.transitions || {});
  return `
    <article class="protocol-node-info">
      <header class="protocol-node-head">
        <h3><code>${esc(node.name)}</code>${badges}</h3>
        ${node.current && protocol.paused ? `<span class="badge badge-paused">已暂停 · 等待人工干预</span>` : ""}
      </header>
      <dl class="protocol-facts">
        <div><dt>所有者</dt><dd>${esc(state ? ownerLabel(state.owner) : "终态")}</dd></div>
        <div><dt>责任人</dt><dd>${esc(shortList(protocol.owners_by_state?.[node.name] || []))}</dd></div>
        <div><dt>执行器</dt><dd>${esc(state?.executor === "task_pool_dag" ? "任务池 DAG" : state ? "成员协作" : "—")}</dd></div>
        <div><dt>法定人数</dt><dd>${esc(state ? quorumLabel(state.quorum) : "—")}</dd></div>
        <div><dt>进入次数</dt><dd>${fmtNum(protocol.visits?.[node.name] || 0)}</dd></div>
        <div><dt>限制</dt><dd>${esc(
          state
            ? [state.max_rounds ? `最多 ${state.max_rounds} 轮` : "", state.timeout_ms ? `超时 ${Math.round(state.timeout_ms / 1000)}s` : ""]
                .filter(Boolean)
                .join(" · ") || "—"
            : "—"
        )}</dd></div>
      </dl>
      <div class="protocol-section">
        <h4>可用动作</h4>
        <div class="proto-actions">${state ? actionChips(state) : `<span class="muted small">终态不可再迁移</span>`}</div>
      </div>
      ${
        transitions.length
          ? `<div class="protocol-section"><h4>迁移</h4><div class="proto-transitions">${transitions
              .map(
                ([action, target]) =>
                  `<span class="proto-transition" title="${esc(action)} → ${esc(target)}">${esc(actionLabel(action))} → <code>${esc(target)}</code></span>`
              )
              .join("")}</div></div>`
          : ""
      }
      ${
        node.current
          ? `<div class="protocol-section"><h4>阻塞义务</h4>${obligationRows(protocol)}</div>`
          : ""
      }
      <div class="protocol-section"><h4>参与者</h4><div class="proto-participants">${participantChips(protocol)}</div></div>
      <div class="protocol-section"><h4>终态</h4><div class="proto-terminals">${(protocol.terminals || [])
        .map((name) => `<code class="proto-terminal${name === protocol.state ? " is-current" : ""}">${esc(name)}</code>`)
        .join("")}</div></div>
      <div class="protocol-node-actions">
        <button type="button" class="btn btn-primary btn-sm" data-action="protocol-override-open">${icon("lock")}人工干预</button>
        <button type="button" class="btn btn-ghost btn-sm" data-action="protocol-refresh">${icon("refresh")}刷新状态</button>
      </div>
    </article>`;
}

function threadOptions(d, selectedId) {
  const list = protocolThreads(d);
  return list
    .map((p) => {
      const label = `${p.title || p.thread_id} · ${p.state}${p.paused ? "（暂停）" : ""}${p.run_id ? ` · ${p.run_id}` : ""}`;
      return `<option value="${esc(p.thread_id)}"${p.thread_id === selectedId ? " selected" : ""}>${esc(label)}</option>`;
    })
    .join("");
}

function protocolStatePill(protocol) {
  const cls = protocol.paused ? "warn" : protocol.current?.terminal ? "violet" : "accent";
  return `<span class="badge badge-state badge-${cls}" title="revision ${esc(protocol.revision)}">${esc(protocol.state)}${
    protocol.paused ? " · 已暂停" : ""
  }</span>`;
}

export function renderProtocolPanel(d) {
  const snap = d?.snapshot;
  const list = protocolThreads(d);
  const selected = resolveSelectedProtocol(d);
  const header = `
    <header class="panel-head protocol-head">
      <h2 id="protocol-title">${icon("layers")}协议状态机</h2>
      <div class="protocol-toolbar">
        ${
          list.length
            ? `<label class="field field-inline protocol-thread-pick"><span>Thread</span>
                 <select data-role="protocol-thread" aria-label="选择协议 Thread">${threadOptions(d, selected?.thread_id)}</select></label>`
            : ""
        }
        <button type="button" class="btn btn-ghost btn-sm" data-action="protocol-refresh"${snap ? "" : " disabled"}>${icon("refresh")}刷新</button>
        ${
          selected
            ? `<button type="button" class="btn btn-primary btn-sm" data-action="protocol-override-open">${icon("lock")}人工干预</button>`
            : ""
        }
        ${
          selected?.run_id
            ? `<button type="button" class="btn btn-ghost btn-sm" data-action="protocol-open-dag" data-run="${esc(selected.run_id)}">${icon("grid")}任务 DAG</button>`
            : ""
        }
      </div>
    </header>`;

  let body;
  if (!snap) {
    body = d?.offline
      ? `<div class="empty-inline">${icon("alert")}协议数据不可用（daemon 离线）。恢复后会自动收敛到最新状态。</div>`
      : `<div class="skeleton" style="height:220px"></div>`;
  } else if (d.protocolError) {
    body = `<div class="form-error">${icon("alert")}读取协议失败：${esc(d.protocolError)} <button type="button" class="btn btn-ghost btn-xs" data-action="protocol-refresh">重试</button></div>`;
  } else if (list.length === 0) {
    body = `<div class="empty-inline">${icon("layers")}该项目暂无协议线程。创建协议 Thread 后，这里会实时显示状态机与阻塞义务。</div>`;
  } else if (!selected) {
    body = `<div class="empty-inline">请选择要查看的协议 Thread。</div>`;
  } else {
    body = `
      <div class="protocol-layout">
        <aside class="protocol-side">
          <div class="protocol-thread-card">
            <div class="protocol-thread-title" title="${esc(selected.title || selected.thread_id)}">${esc(selected.title || selected.thread_id)}</div>
            <div class="protocol-thread-meta">
              ${protocolStatePill(selected)}
              <span class="muted small">revision ${fmtNum(selected.revision)}</span>
              ${selected.paused ? `<span class="badge badge-paused">等待人工干预</span>` : ""}
            </div>
            <div class="protocol-thread-sub muted small">
              ${selected.run_id ? `<span>Run <code>${esc(selected.run_id)}</code></span>` : `<span>无关联 Run</span>`}
              <span>上下文 ${esc(selected.context_mode)}</span>
              <span>进入于 ${fmtTime(selected.entered_at ? new Date(Number(selected.entered_at)).toISOString() : "")}</span>
            </div>
          </div>
          <div class="protocol-section">
            <h4>参与者</h4>
            <div class="proto-participants">${participantChips(selected)}</div>
          </div>
          <div class="protocol-section">
            <h4>阻塞义务</h4>
            ${obligationRows(selected)}
          </div>
          <div class="protocol-section protocol-legend">
            <h4>图例</h4>
            <div class="protocol-legend-row"><span class="legend-swatch current"></span>当前节点</div>
            <div class="protocol-legend-row"><span class="legend-swatch blocked">⛔</span>阻塞中的义务（同时以文字标记）</div>
            <div class="protocol-legend-row"><span class="legend-swatch terminal"></span>声明终态</div>
            <div class="protocol-legend-row"><span class="legend-swatch back"></span>回退/回路迁移</div>
          </div>
        </aside>
        <div class="protocol-main">
          <div id="protocol-graph-slot">${renderProtocolGraph(selected, { selected: d.protocolNodeId })}</div>
          <div id="protocol-node-slot">${renderProtocolNodeInfo(selected, d.protocolNodeId)}</div>
        </div>
      </div>`;
  }
  return `<section class="panel glass protocol-panel" aria-labelledby="protocol-title">${header}${body}</section>`;
}

function memberOptions(d) {
  const members = Array.isArray(d?.snapshot?.members) ? d.snapshot.members : [];
  return members.map((m) => `<option value="${esc(m.id)}">${esc(`${m.id}${m.role ? ` · ${m.role}` : ""}`)}</option>`).join("");
}

function participantRows(d, protocol) {
  const rows = Object.entries(protocol?.participants || {});
  return (
    rows
      .map(
        ([id, role]) => `
      <div class="proto-participant-row" data-role="protocol-participant">
        <input class="input" name="participant-member" value="${esc(id)}" list="protocol-member-list" placeholder="成员 id" autocomplete="off">
        <input class="input" name="participant-role" value="${esc(role)}" placeholder="角色" autocomplete="off">
        <button type="button" class="btn btn-ghost icon-btn danger-text" data-action="protocol-participant-remove" title="移除参与者">${icon("trash")}</button>
      </div>`
      )
      .join("") || `<p class="muted small">未声明参与者；至少保留一名与状态所有者匹配的成员。</p>`
  );
}

export function renderOverrideDrawer(d, protocol) {
  if (!protocol) return "";
  const states = stateEntries(protocol);
  const options = [
    ...states.map(([name, state]) => ({ value: name, label: `${name}${state.executor === "task_pool_dag" ? "（执行器）" : ""}` })),
    ...(protocol.terminals || []).map((name) => ({ value: name, label: `${name}（终态）` })),
  ];
  const error = String(d?.protocolOverrideError || "");
  return `
    <div class="drawer-backdrop" data-action="protocol-override-close"></div>
    <aside class="drawer glass protocol-override-drawer" role="dialog" aria-modal="true" aria-labelledby="protocol-override-title">
      <header class="drawer-head">
        <div class="drawer-title">
          <span class="muted small">Thread ${esc(protocol.thread_id)} · revision ${fmtNum(protocol.revision)}</span>
          <h2 id="protocol-override-title">${icon("lock")}人工干预</h2>
        </div>
        <button type="button" class="btn btn-ghost icon-btn" data-action="protocol-override-close" aria-label="关闭">${icon("x")}</button>
      </header>
      <form id="protocol-override-form" class="protocol-override-form" autocomplete="off"
        data-project="${esc(d?.id || "")}" data-thread="${esc(protocol.thread_id)}" data-revision="${esc(protocol.revision)}">
        <div id="protocol-override-status" class="form-status${error ? "" : " hidden"}" role="status">${esc(error)}</div>
        <label class="field"><span>目标状态</span>
          <select name="state">${options
            .map((item) => `<option value="${esc(item.value)}"${item.value === protocol.state ? " selected" : ""}>${esc(item.label)}</option>`)
            .join("")}</select>
        </label>
        <p class="muted small">提交会走现有 <code>human_override</code> 与 revision 校验；只能进入声明中的状态或终态。</p>
        <fieldset class="protocol-override-participants">
          <legend>参与者（成员 → 角色）</legend>
          <div class="proto-participant-rows">${participantRows(d, protocol)}</div>
          <button type="button" class="btn btn-ghost btn-xs" data-action="protocol-participant-add">${icon("plus")}添加参与者</button>
          <datalist id="protocol-member-list">${memberOptions(d)}</datalist>
        </fieldset>
        <label class="field"><span>主持人</span>
          <select name="moderator">
            <option value="">（无）</option>
            ${Object.keys(protocol.participants || {})
              .map((id) => `<option value="${esc(id)}"${protocol.moderator === id ? " selected" : ""}>${esc(id)}</option>`)
              .join("")}
          </select>
        </label>
        <div class="protocol-override-note muted small">
          离线、无权或数据过期时会保留本地输入；遇到并发冲突（409）会刷新最新 revision，请核对后决定是否重提。
        </div>
        <footer class="drawer-foot protocol-override-actions">
          <button type="button" class="btn btn-ghost" data-action="protocol-override-close">取消</button>
          <button type="submit" class="btn btn-primary"${d?.protocolOverrideBusy ? " disabled" : ""}>${d?.protocolOverrideBusy ? "提交中…" : "提交人工干预"}</button>
        </footer>
      </form>
    </aside>`;
}
