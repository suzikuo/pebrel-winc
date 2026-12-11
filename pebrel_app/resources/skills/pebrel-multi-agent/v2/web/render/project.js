import { esc, icon, fmtTime, fmtFullTime, fmtBytes, fmtNum, isWslProject } from "./dom.js";
import { renderHero } from "./run.js";
import { renderMembers } from "./members.js";
import { renderMarkdown } from "./markdown.js";
import { renderJobs } from "./jobs.js";
import { approvalItem } from "./overview.js";
import { cleanTerminalText } from "../terminal-text.mjs";
import { watchersPanel, watcherCounts } from "./watchers.js";
import { mergePanel, mergeCount } from "./merge.js";
import { renderMemoryInner } from "./memory.js";
import { renderDag } from "./dag.js";
import { renderProtocolPanel } from "./protocol.js";

function mtimeLabel(value) {
  if (value == null) return "—";
  let d = new Date(value);
  if (typeof value === "number" && value > 0 && value < 1e12) d = new Date(value * 1000);
  return Number.isNaN(d.getTime()) ? "—" : fmtTime(d.toISOString());
}

const DEGRADATION_TEXT = {
  roster_unavailable: "本地 team.json 不可读，编制列表不可用",
  roster_invalid: "本地 team.json 格式异常，已显示可解析部分",
  history_missing: "暂无历史数据库，任务与 Run 历史为空",
  history_locked: "历史数据库被占用，任务与 Run 历史暂不可读",
  history_unavailable: "历史数据库不可用，任务与 Run 历史暂不可读",
  history_invalid: "历史数据库损坏，任务与 Run 历史暂不可读",
  history_schema: "历史数据库版本不兼容，任务与 Run 历史暂不可读",
  daemon_unreachable: "daemon 无响应，当前显示本地快照",
};

export function renderOfflineBanner(d) {
  const wsl = isWslProject(d?.project);
  const local = d?.snapshot && (d.snapshot.source === "local" || d.snapshot.daemon_offline === true);
  const degradation = Array.isArray(d?.snapshotDegradation)
    ? d.snapshotDegradation
    : Array.isArray(d?.snapshot?.degradation)
    ? d.snapshot.degradation
    : [];
  const items = degradation.map((entry) => {
    const key = typeof entry === "string" ? entry : entry?.code || entry?.kind || "";
    return DEGRADATION_TEXT[key] || (typeof entry === "string" ? entry : entry?.message || key);
  }).filter(Boolean);
  return `
    <div class="offline-banner glass" role="status">
      <span class="offline-icon">${icon("alert")}</span>
      <div class="offline-text">
        <b>${d.offline ? (local ? "daemon 未运行 · 本地快照" : "daemon 当前离线") : "项目数据读取失败"}</b>
        <span class="muted">${
          d.offline
            ? local
              ? "已加载本地团队编制、任务池与 Run 历史；绑定、上班与实时审批需启动团队后可用。离线可直接开除非受保护成员。"
              : "成员与任务数据可能已过期；请启动团队或重试读取。"
            : esc(d.snapshotError)
        }</span>
        ${
          items.length
            ? `<span class="muted offline-degraded">读取降级：${items.map((item) => esc(item)).join("；")}</span>`
            : ""
        }
        ${wsl && d.offline ? `<span class="muted offline-wsl">检测到 WSL 团队守护离线，请确认发行版已启动且 localhostForwarding / mirrored 网络正常。</span>` : ""}
      </div>
      <button type="button" class="btn btn-sm btn-ghost" data-action="retry-snapshot">${icon("refresh")}重试</button>
    </div>`;
}

const APPROVAL_MODE_META = [
  ["auto-safe", "自动安全", "非红线命令自动放行（推荐）"],
  ["smart", "智能审批", "审批员窗格判定，无法判定时转人工"],
  ["manual", "手动审批", "所有审批请求都需人工处理"],
];
const APPROVAL_MODE_LABEL = Object.fromEntries(APPROVAL_MODE_META.map(([key, label]) => [key, label]));

const ENGINE_STATE_META = {
  online: ["引擎运行中", "ok"],
  not_started: ["引擎未启动", "warn"],
  unavailable: ["引擎不可用", "warn"],
};
const CONPTY_STATE_META = {
  open: ["兜底窗格已开启", "ok"],
  opening: ["兜底窗格开启中…", "pending"],
  closing: ["兜底窗格关闭中…", "pending"],
  closed: ["兜底窗格未开启", ""],
  failed: ["兜底窗格操作失败", "warn"],
  unavailable: ["ConPTY 不可用", "warn"],
};

function renderConptyControl(cfg, locked) {
  if (!cfg) return "";
  const conpty = cfg.conpty || {};
  const mode = String(cfg.mode || cfg.approval_mode || "");
  const state = String(conpty.state || "unavailable");
  const hasPaneState = conpty.pane_id != null || ["open", "opening", "closing", "failed"].includes(state);
  // The fallback pane only matters in smart mode or while a pane already exists.
  if (mode !== "smart" && !hasPaneState) return "";
  const [stateText, stateKind] = CONPTY_STATE_META[state] || [state, ""];
  const busy = state === "opening" || state === "closing";
  const enabled = state !== "open";
  const capabilityOk = enabled ? conpty.can_open !== false : conpty.can_close !== false;
  const disabled = locked || busy || !capabilityOk || conpty.runtime_available === false;
  const label = busy
    ? state === "opening"
      ? "正在开启…"
      : "正在关闭…"
    : enabled
    ? "开启兜底窗格"
    : "关闭兜底窗格";
  const reason = conpty.error
    ? String(conpty.error)
    : conpty.runtime_available === false
    ? "当前 Runtime 不支持 ConPTY 操作"
    : capabilityOk
    ? ""
    : "当前状态下不可操作";
  return `<div class="conpty-control">
      <span class="mode-chip ${stateKind}">${esc(stateText)}${
        conpty.pane_id != null ? ` · Pane #${fmtNum(conpty.pane_id)}` : ""
      }</span>
      ${conpty.required === true ? `<span class="mode-chip">智能审批需要兜底窗格</span>` : ""}
      <button type="button" class="btn btn-sm btn-ghost" data-action="approval-conpty" data-enabled="${enabled}"
        title="${esc(reason || (enabled ? "为智能审批开启 ConPTY 兜底窗格" : "关闭 ConPTY 兜底窗格并清理旧绑定"))}"${disabled ? " disabled" : ""}>
        ${esc(label)}</button>
      ${reason ? `<span class="mode-note warn">${icon("alert")}${esc(reason)}</span>` : ""}
    </div>`;
}

export function renderApprovalModeBar(d) {
  const cfg = d?.approvalConfig;
  const loading = Boolean(d?.approvalConfigLoading && !cfg);
  const error = String(d?.approvalConfigError || "");
  const mode = cfg ? String(cfg.mode || cfg.approval_mode || "") : "";
  const offline = cfg ? cfg.daemon_offline === true || cfg.approval_engine?.state === "not_started" : Boolean(error);
  const locked = loading || offline ? " disabled" : "";
  const escalation = cfg?.escalation || {};
  const modeButtons = APPROVAL_MODE_META.map(
    ([key, label, hint]) => `
      <button type="button" class="mode-btn${mode === key ? " active" : ""}" data-action="approval-mode" data-mode="${key}"
        title="${esc(hint)}" aria-pressed="${mode === key}"${locked}>${esc(label)}</button>`
  ).join("");
  const chips = [];
  const engine = cfg?.approval_engine;
  if (engine) {
    const [engineText, engineKind] = ENGINE_STATE_META[engine.state] || [`引擎状态：${engine.state || "未知"}`, ""];
    chips.push(`<span class="mode-chip ${engineKind}">${esc(engineText)}</span>`);
  }
  const timeoutSec = Number(escalation.effective_sec ?? escalation.timeout_sec);
  if (Number.isFinite(timeoutSec) && timeoutSec > 0) chips.push(`<span class="mode-chip">超时 ${fmtNum(timeoutSec)}s 自动拒绝</span>`);
  if (escalation.unattended_mode === true) chips.push(`<span class="mode-chip warn">夜间无人值守：红线即时拒绝</span>`);
  let note = "";
  if (error) {
    note = `<span class="mode-note warn">${icon("alert")}读取审批配置失败：${esc(error)}<button type="button" class="btn btn-ghost btn-xs" data-action="refresh-approval-config">重试</button></span>`;
  } else if (loading) {
    note = `<span class="mode-note">正在读取审批配置…</span>`;
  } else if (offline) {
    note = `<span class="mode-note">${icon("alert")}daemon 离线，审批引擎未启动；模式修改将在启动后生效（可在「团队配置」中保存）。</span>`;
  } else if (!mode) {
    note = `<span class="mode-note">审批模式未知</span>`;
  }
  return `
    <section class="approval-mode-bar glass" aria-label="审批模式">
      <div class="mode-bar-main">
        <span class="mode-bar-title">${icon("lock")}审批模式</span>
        <div class="seg-ctrl mode-seg" role="group" aria-label="切换审批模式">${modeButtons}</div>
        ${mode ? `<span class="muted small">当前：${esc(APPROVAL_MODE_LABEL[mode] || mode)}</span>` : ""}
        ${chips.join("")}
      </div>
      ${renderConptyControl(cfg, Boolean(locked))}
      ${note}
    </section>`;
}

const ACK_LABELS = {
  acked: { text: "✓ 已签收", cls: "ok" },
  delivered: { text: "⏳ 待签收", cls: "pending" },
  queued: { text: "• 排队", cls: "queued" },
};

function threadLabel(threadId) {
  const id = String(threadId || "general");
  return id === "general" ? "#general" : `#${id.replace(/^run:/, "")}`;
}

export function renderChannelList(snapshot, activeThread = "all") {
  const threads = Array.isArray(snapshot?.threads) ? snapshot.threads : [];
  const counts = new Map();
  for (const msg of Array.isArray(snapshot?.recent_messages) ? snapshot.recent_messages : []) {
    const key = String(msg.thread_id || "general");
    counts.set(key, (counts.get(key) || 0) + 1);
  }
  const ids = ["all", "general", ...threads.map((t) => t?.id).filter((id) => id && id !== "general")];
  const unique = [...new Set(ids)];
  return unique
    .map((id) => {
      const label = id === "all" ? "全部频道" : threadLabel(id);
      const count = id === "all" ? [...counts.values()].reduce((a, b) => a + b, 0) : counts.get(id) || 0;
      return `<button type="button" class="channel-item${id === activeThread ? " active" : ""}" data-action="msg-thread" data-thread="${esc(
        id
      )}" title="${esc(label)}">
        <span class="channel-name">${icon("message")}${esc(label)}</span>
        <span class="channel-count">${fmtNum(count)}</span>
      </button>`;
    })
    .join("");
}

export function renderChannelMobile(snapshot, activeThread = "all") {
  const threads = Array.isArray(snapshot?.threads) ? snapshot.threads : [];
  const ids = ["all", "general", ...threads.map((t) => t?.id).filter((id) => id && id !== "general")];
  const unique = [...new Set(ids)];
  return `<select data-role="msg-thread" aria-label="切换消息频道">${unique
    .map((id) => {
      const label = id === "all" ? "全部频道" : threadLabel(id);
      return `<option value="${esc(id)}"${id === activeThread ? " selected" : ""}>${esc(label)}</option>`;
    })
    .join("")}</select>`;
}

export function renderMessages(snapshot, opts = {}) {
  if (!snapshot) return `<div class="skeleton" style="height:120px"></div>`;
  const thread = opts.thread || "all";
  const messages = [...(snapshot.recent_messages || [])]
    .filter((m) => thread === "all" || String(m.thread_id || "general") === thread)
    .sort((a, b) => String(a.created_at).localeCompare(String(b.created_at)));
  const pendingMsgs = (snapshot.recent_messages || []).filter((m) => m && m.status && m.status !== "acked");
  const pendingBar = pendingMsgs.length
    ? `<div class="msg-pending-bar" style="display:flex;align-items:center;justify-content:space-between;gap:8px;padding:8px 12px;margin-bottom:10px;border-radius:8px;background:rgba(245,158,11,0.12);border:1px solid rgba(245,158,11,0.35);">
        <span class="small"><b>待签收唤醒 (${pendingMsgs.length})</b>：${pendingMsgs
          .slice(0, 3)
          .map((m) => `${esc(m.from_id)}→${esc(m.to_id)}`)
          .join("、")}${pendingMsgs.length > 3 ? "…" : ""}</span>
        <button type="button" class="btn btn-ghost btn-xs" data-action="ack-all-messages">一键清空待签收</button>
      </div>`
    : "";
  if (messages.length === 0) {
    return `${pendingBar}<div class="empty-inline">${icon("message")}当前频道暂无消息。用下方输入框向团队成员发消息。</div>`;
  }
  return (
    pendingBar +
    messages
      .slice(-120)
      .map((m) => {
        const ack = ACK_LABELS[m.status] || { text: m.status || "", cls: "pending" };
        const human = m.from_id === "human";
        return `
        <article class="msg${human ? " msg-human" : ""}" data-id="${esc(m.id)}" data-status="${esc(m.status || "")}">
          <header class="msg-head">
            <span class="msg-from">${esc(m.from_id)}</span>
            <span class="msg-arrow" aria-hidden="true">→</span>
            <span class="msg-to">${esc(m.to_id)}</span>
            ${m.kind && m.kind !== "chat" ? `<span class="badge badge-kind">${esc(m.kind)}</span>` : ""}
            <span class="msg-thread" title="thread">${esc(threadLabel(m.thread_id))}</span>
            <span class="msg-ack ${ack.cls}" title="ACK 状态：${esc(m.status || "unknown")}">${esc(ack.text)}</span>
            <time class="msg-time" datetime="${esc(m.created_at || "")}" title="${esc(fmtFullTime(m.created_at))}">${fmtTime(
          m.created_at
        )}</time>
          </header>
          <div class="msg-body">${esc(m.body || "")}</div>
        </article>`;
      })
      .join("")
  );
}

export function renderThreadOptions(snapshot, selected = "") {
  const threads = Array.isArray(snapshot?.threads) ? snapshot.threads : [];
  const ids = ["general", ...threads.map((t) => t.id).filter((id) => id && id !== "general")];
  const unique = [...new Set(ids)];
  return unique
    .map((id) => `<option value="${esc(id)}"${id === selected ? " selected" : ""}>${esc(id)}</option>`)
    .join("");
}

export function renderMemberOptions(snapshot) {
  const members = Array.isArray(snapshot?.members) ? snapshot.members : [];
  const ids = members.map((m) => m.id);
  if (!ids.includes("pm")) ids.unshift("pm");
  if (ids.length === 0) ids.push("lead");
  const selected = ids.includes("pm") ? "pm" : ids[0];
  return [...new Set(ids)]
    .map((id) => `<option value="${esc(id)}"${id === selected ? " selected" : ""}>${esc(id)}</option>`)
    .join("");
}

function composeForm(snapshot, thread = "") {
  const disabled = snapshot ? "" : " disabled";
  const selected = thread && thread !== "all" ? thread : "";
  return `
    <form id="compose-form" class="compose" autocomplete="off"${snapshot ? " data-ready" : ""}>
      <div class="compose-row">
        <label class="field field-inline">
          <span>频道</span>
          <select name="thread_id"${disabled}>
            ${snapshot ? renderThreadOptions(snapshot, selected) : '<option value="general">general</option>'}
          </select>
        </label>
        <label class="field field-inline">
          <span>收件人</span>
          <select name="to_id"${disabled}>
            ${snapshot ? renderMemberOptions(snapshot) : '<option value="pm">pm</option>'}
          </select>
        </label>
      </div>
      <textarea name="body" rows="2" placeholder="输入消息，Enter 发送，Shift+Enter 换行" required${disabled}></textarea>
      <div class="compose-actions">
        <span class="muted small">以 human 身份发送 · 消息带 ACK 追踪</span>
        <button class="btn btn-primary btn-sm" type="submit"${disabled}>${icon("send")}发送</button>
      </div>
    </form>`;
}

const MODE_OPTIONS = [
  ["", "未设置"],
  ["auto", "auto"],
  ["plan", "plan"],
  ["readonly", "readonly"],
];
const EFFORT_OPTIONS = [
  ["", "未设置"],
  ["low", "low"],
  ["medium", "medium"],
  ["high", "high"],
];
const APPROVE_OPTIONS = [
  ["", "未设置"],
  ["off", "off"],
  ["mailbox", "mailbox"],
  ["worktree", "worktree"],
];

function selectField(name, value, options, dataPath = "") {
  const current = value == null ? "" : String(value);
  return `<select name="${name}"${dataPath ? ` data-path="${esc(dataPath)}"` : ""}>${options
    .map(([val, label]) => `<option value="${esc(val)}"${current === val ? " selected" : ""}>${esc(label)}</option>`)
    .join("")}</select>`;
}

export function renderTeamRow(member = {}, origId = "", index = 0) {
  const m = member || {};
  const path = (field) => `members[${index}].${field}`;
  return `
    <div class="team-row" data-orig-id="${esc(origId)}" data-index="${index}">
      <div class="team-row-head">
        <span class="team-row-label">成员</span>
        <input class="input" name="id" data-path="${path("id")}" value="${esc(m.id || "")}" placeholder="id（字母数字_-）" autocomplete="off" required>
        <button type="button" class="btn btn-ghost icon-btn danger-text" data-action="team-remove" title="移除成员" aria-label="移除成员">${icon("trash")}</button>
      </div>
      <div class="team-grid">
        <label class="field"><span>角色</span><input class="input" name="role" data-path="${path("role")}" value="${esc(m.role || "")}" autocomplete="off"></label>
        <label class="field"><span>CLI</span><input class="input" name="cli" data-path="${path("cli")}" value="${esc(m.cli || "")}" autocomplete="off"></label>
        <label class="field"><span>模型</span><input class="input" name="model" data-path="${path("model")}" value="${esc(m.model || "")}" placeholder="default" autocomplete="off"></label>
        <label class="field"><span>Pane ID</span><input class="input" name="pane_id" data-path="${path("pane_id")}" type="number" min="0" step="1" value="${m.pane_id == null ? "" : esc(m.pane_id)}" placeholder="null"></label>
        <label class="field"><span>mode</span>${selectField("mode", m.mode, MODE_OPTIONS, path("mode"))}</label>
        <label class="field"><span>effort</span>${selectField("effort", m.effort, EFFORT_OPTIONS, path("effort"))}</label>
        <label class="field"><span>approve</span>${selectField("approve", m.approve, APPROVE_OPTIONS, path("approve"))}</label>
        <label class="field span2"><span>persona</span><textarea name="persona" data-path="${path("persona")}" rows="2" placeholder="职责描述">${esc(m.persona || "")}</textarea></label>
        <label class="check"><input type="checkbox" name="is_coordinator" data-path="${path("is_coordinator")}"${m.is_coordinator ? " checked" : ""}> 协调员</label>
        <label class="check"><input type="checkbox" name="is_approver" data-path="${path("is_approver")}"${m.is_approver ? " checked" : ""}> 审批员</label>
      </div>
    </div>`;
}

export function renderTeamErrorList(errors) {
  if (!Array.isArray(errors) || errors.length === 0) return "";
  return `<ul class="form-error error-list">${errors
    .map((e) => `<li><code>${esc(e.path || "?")}</code> ${esc(e.message || "")}</li>`)
    .join("")}</ul>`;
}

function approvalPolicyFields(team) {
  const policy = team?.approval_policy && typeof team.approval_policy === "object" ? team.approval_policy : {};
  const mode = String(team?.approval_mode || "auto-safe");
  const listText = (key) => (Array.isArray(policy[key]) ? policy[key].join(", ") : "");
  const rootsText = Array.isArray(policy.extra_write_roots) ? policy.extra_write_roots.join("\n") : "";
  const numText = (key) => (Number.isFinite(Number(policy[key])) && policy[key] !== null && policy[key] !== "" ? String(policy[key]) : "");
  const check = (key, label) => `
    <label class="check"><input type="checkbox" name="${key}" data-path="approval_policy.${key}"${
    policy[key] === true ? " checked" : ""
  }> ${esc(label)}</label>`;
  return `
    <fieldset class="team-approval">
      <legend>${icon("lock")}审批模式与策略</legend>
      <div class="team-approval-grid">
        <label class="field"><span>审批模式</span>
          <select name="approval_mode" data-path="approval_mode">${APPROVAL_MODE_META.map(
            ([key, label, hint]) => `<option value="${key}"${mode === key ? " selected" : ""} title="${esc(hint)}">${esc(label)}</option>`
          ).join("")}</select>
        </label>
        <div class="field"><span>超时处置</span><div class="readonly-pill" title="红线与超时始终拒绝，无法改为放行">deny（不可改为放行）</div></div>
        <label class="field span2"><span>升级超时（秒，0 或留空=关闭自动拒绝）</span>
          <input class="input" name="escalation_timeout_sec" data-path="approval_policy.escalation_timeout_sec" type="number" min="0" max="86400" step="1" value="${esc(
            numText("escalation_timeout_sec")
          )}" placeholder="180">
        </label>
        <label class="field"><span>连续拒绝熔断（1–10）</span>
          <input class="input" name="max_consecutive_denies_per_job" data-path="approval_policy.max_consecutive_denies_per_job" type="number" min="1" max="10" step="1" value="${esc(
            numText("max_consecutive_denies_per_job")
          )}" placeholder="3">
        </label>
        <label class="field"><span>受保护分支（逗号分隔，仅支持末尾 *）</span>
          <input class="input" name="protected_branches" data-path="approval_policy.protected_branches" value="${esc(
            listText("protected_branches")
          )}" placeholder="main, release/*">
        </label>
        <label class="field"><span>受保护清理路径（逗号分隔，相对路径）</span>
          <input class="input" name="protected_cleanup_paths" data-path="approval_policy.protected_cleanup_paths" value="${esc(
            listText("protected_cleanup_paths")
          )}" placeholder=".agent-bus, src">
        </label>
        <label class="field span2"><span>额外可写根目录（换行分隔，绝对路径）</span>
          <textarea name="extra_write_roots" data-path="approval_policy.extra_write_roots" rows="2" placeholder="C:/Users/me/work&#10;D:/scratch">${esc(
            rootsText
          )}</textarea>
        </label>
        ${check("block_all_git_push", "禁止所有 git push（含受保护分支外）")}
        ${check("allow_session_rules_in_manual", "手动模式也沿用本会话放行规则")}
        ${check("optional_http_review", "允许可选 HTTP 复审")}
        ${check("unattended_mode", "夜间无人值守（红线即时拒绝）")}
      </div>
      <p class="muted small">保存时由 Hub 校验字段；在线 daemon 会热生效，离线则在下次启动生效。</p>
    </fieldset>`;
}

export function renderTeamEditor(team, errors = [], { loading = false, saving = false, error = "" } = {}) {
  if (loading) return `<div class="skeleton" style="height:200px"></div>`;
  if (error) {
    return `<div class="form-error">${icon("alert")}读取团队失败：${esc(error)}</div>`;
  }
  if (!team) return `<div class="empty-inline">暂无团队数据</div>`;
  const members = Array.isArray(team.members) ? team.members : [];
  return `
    <div class="team-editor">
      <div class="team-fields">
        <label class="field"><span>团队名称</span><input class="input" id="team-name" data-path="team_name" value="${esc(team.team_name || "")}" placeholder="缺省用目录名"></label>
        <label class="field"><span>分组</span>
          <span class="field-inline-action">
            <input class="input" id="team-group" data-path="group" value="${esc(team.group || "")}" placeholder="留空自动探测当前 Tab 分组">
            <button type="button" class="btn btn-ghost btn-xs" data-action="save-group" title="立即保存分组（PATCH /api/projects/:id，不改动成员）">保存分组</button>
          </span>
        </label>
        <label class="field"><span>LLM Guard</span><input class="input" id="team-llm-guard" data-path="llm_guard" value="${esc(team.llm_guard || "")}" placeholder="可选"></label>
      </div>
      ${approvalPolicyFields(team)}
      <div id="team-rows" class="team-rows">
        ${members.map((m, i) => renderTeamRow(m, m.id, i)).join("")}
      </div>
      <div id="team-errors">${renderTeamErrorList(errors)}</div>
      <div class="team-actions">
        <button type="button" class="btn btn-ghost btn-sm" data-action="team-add">${icon("plus")}添加成员</button>
        <button type="button" class="btn btn-primary btn-sm" data-action="team-save"${saving ? " disabled" : ""}>${saving ? "保存中…" : "保存团队"}</button>
      </div>
      <p class="muted small">保存前由 Hub 校验结构；错误会按 <code>path</code> 在此展示。</p>
    </div>`;
}

export function renderReportTree(d, query = "") {
  if (d.reportsLoading || d.reports == null) return `<div class="skeleton" style="height:120px"></div>`;
  if (d.reportsError) {
    return `<div class="form-error">${icon("alert")}读取报告失败：${esc(d.reportsError)}</div>`;
  }
  const runs = Array.isArray(d.reports.runs) ? d.reports.runs : [];
  if (runs.length === 0) {
    return `<div class="empty-inline">${icon("file")}暂无报告。任务完成后由团队写入 <code>runs/&lt;run_id&gt;/*.md</code>。</div>`;
  }
  const q = String(query || "").trim().toLowerCase();
  const filtered = runs
    .map((run) => ({
      ...run,
      reports: (Array.isArray(run.reports) ? run.reports : []).filter((r) => !q || String(r.name || "").toLowerCase().includes(q)),
    }))
    .filter((run) => run.reports.length > 0);
  if (filtered.length === 0) {
    return `<div class="empty-inline">${icon("search")}没有匹配「${esc(query)}」的报告。</div>`;
  }
  const selected = d.reportInline;
  return filtered
    .map(
      (run) => `
      <details class="report-run" open>
        <summary class="report-run-id">${icon("folder")}<code>${esc(run.run_id)}</code><span class="muted small">${
        run.reports.length
      } 份</span></summary>
        <div class="report-items">
          ${run.reports
            .map(
              (r) => `
            <button type="button" class="report-item${
              selected && selected.run_id === run.run_id && selected.name === r.name ? " active" : ""
            }" data-action="open-report" data-run="${esc(run.run_id)}" data-name="${esc(r.name)}">
              <span class="report-name">${icon("file")}${esc(r.name)}</span>
              <span class="report-meta">${fmtBytes(r.size)} · ${mtimeLabel(r.mtime)}</span>
            </button>`
            )
            .join("")}
        </div>
      </details>`
    )
    .join("");
}

export function renderReportReader(report) {
  if (!report) {
    return `<div class="report-reader-empty">${icon("file")}<p>从左侧选择一份报告，在此直接阅读 Markdown 全文。</p></div>`;
  }
  const body = report.loading
    ? `<div class="skeleton" style="height:240px"></div>`
    : report.error
    ? `<div class="form-error">${icon("alert")}${esc(report.error)}</div>`
    : `<div class="markdown">${renderMarkdown(report.markdown || "")}</div>`;
  return `
    <header class="report-reader-head">
      <div class="report-reader-title">
        <span class="muted small">${icon("folder")}${esc(report.run_id || "")}</span>
        <h3>${icon("file")}${esc(report.name || "报告")}</h3>
      </div>
      <div class="report-reader-actions">
        <button type="button" class="btn btn-ghost btn-sm" data-action="copy-report"${report.loading || report.error ? " disabled" : ""}>${icon("copy")}复制 Markdown</button>
        <button type="button" class="btn btn-ghost btn-sm" data-action="report-full"${report.loading || report.error ? " disabled" : ""}>${icon("external")}新窗口全屏</button>
      </div>
    </header>
    <div class="report-reader-body">${body}</div>`;
}

export function renderReportsPanel(d) {
  return `
    <div class="reports-layout">
      <aside class="reports-tree" aria-label="报告文件树">
        <div class="reports-toolbar">
          <label class="overview-search reports-search">
            ${icon("search")}
            <input type="search" data-role="report-search" placeholder="搜索文件名…" value="${esc(d.reportQuery || "")}" autocomplete="off">
          </label>
        </div>
        <div id="reports-tree-inner" class="reports-tree-inner">${renderReportTree(d, d.reportQuery)}</div>
      </aside>
      <div id="report-reader" class="report-reader">${renderReportReader(d.reportInline)}</div>
    </div>`;
}

export function renderReportDrawer(report) {
  if (!report) return "";
  const body = report.loading
    ? `<div class="skeleton" style="height:240px"></div>`
    : report.error
    ? `<div class="form-error">${icon("alert")}${esc(report.error)}</div>`
    : `<div class="markdown">${renderMarkdown(report.markdown || "")}</div>`;
  return `
    <div class="drawer-backdrop" data-action="close-report"></div>
    <aside class="drawer glass" role="dialog" aria-modal="true" aria-label="报告预览">
      <header class="drawer-head">
        <div class="drawer-title">
          <span class="muted small">${icon("folder")}${esc(report.run_id || "")}</span>
          <h2>${icon("file")}${esc(report.name || "报告")}</h2>
        </div>
        <button type="button" class="btn btn-ghost icon-btn" data-action="close-report" aria-label="关闭报告">${icon("x")}</button>
      </header>
      <div class="drawer-body">${body}</div>
    </aside>`;
}

export function renderTerminalStatus(term) {
  if (term.loading) return "正在连接…";
  if (term.error) return term.hasSnapshot ? "连接中断 · 正在重试" : "终端读取失败 · 正在重试";
  if (term.exited) return "进程已退出";
  return `已连接 · ${term.task_state || "idle"}`;
}

export function renderConversationBody(term) {
  if (term.loading) return `<div class="skeleton" style="height:180px"></div>`;
  if (term.error && !term.hasSnapshot) {
    return `<div class="form-error">${icon("alert")}${esc(term.error)}</div>`;
  }
  const blocks = term.blocks || [];
  if (term.view === "raw" || blocks.length === 0) {
    const lines = term.lines || cleanTerminalText(term.raw_text).split("\n");
    if (lines.length === 1 && !lines[0]) return `<div class="empty-inline">终端暂无输出</div>`;
    return `<pre id="term-screen" class="term-screen">${lines.map((line, i) =>
      `<span data-key="${(term.lineOffset || 0) + i}">${esc(line)}</span>`
    ).join("")}</pre>`;
  }
  const counts = new Map();
  return `<div id="conv-list" class="conv-list">${blocks
    .map((b) => {
      const start = b.text.split("\n", 1)[0];
      const base = JSON.stringify([b.role, start]);
      const occurrence = counts.get(base) || 0;
      counts.set(base, occurrence + 1);
      const key = `data-key="${esc(`${base}:${occurrence}`)}"`;
      if (b.role === "user") {
        return `<div ${key} class="conv-bubble conv-user"><div class="conv-bubble-body">${esc(b.text)}</div></div>`;
      }
      if (b.role === "thinking") {
        return `<details ${key} class="conv-fold conv-thinking"><summary>💭 ${esc(b.title || "思考过程")}</summary><pre>${esc(b.text)}</pre></details>`;
      }
      if (b.role === "tool") {
        return `<details ${key} class="conv-fold conv-tool"><summary>⚡ ${esc(b.title || "工具调用")}</summary><pre>${esc(b.text)}</pre></details>`;
      }
      return `<div ${key} class="conv-bubble conv-assistant"><div class="markdown">${renderMarkdown(b.text)}</div></div>`;
    })
    .join("")}</div>`;
}

export function renderPromptCard(prompt) {
  if (!prompt || !Array.isArray(prompt.options) || prompt.options.length === 0) return "";
  return `
    <div class="prompt-card">
      <div class="prompt-card-q">${icon("alert")}<span>${esc(prompt.question || "需要你确认")}</span></div>
      <div class="prompt-card-opts">
        ${prompt.options
          .map(
            (o) => `
          <button type="button" class="btn ${o.selected ? "btn-primary" : "btn-ghost"} btn-sm prompt-opt-btn"
            data-action="term-key" data-key="${esc(o.key)}">
            <span class="prompt-opt-key">${esc(o.key)}</span>
            <span>${esc(o.label)}</span>
          </button>`
          )
          .join("")}
      </div>
    </div>`;
}

export function renderTerminalDrawer(term) {
  if (!term) return "";
  const view = term.view || "raw";
  return `
    <div class="drawer-backdrop" data-action="close-drawer"></div>
    <aside class="drawer drawer-term glass" role="dialog" aria-modal="true" aria-label="成员会话与终端">
      <header class="drawer-head">
        <div class="drawer-title">
          <span class="muted small">Pane #${esc(term.pane_id)} · <span id="term-state" role="status">${esc(renderTerminalStatus(term))}</span></span>
          <h2>${icon("users")}${esc(term.member_id)}${term.role ? ` <span class="muted small">(${esc(term.role)})</span>` : ""}</h2>
        </div>
        <div class="drawer-actions">
          <div class="seg-ctrl" role="group" aria-label="视图切换">
            <button type="button" class="seg-btn ${view === "chat" ? "active" : ""}" data-action="term-view" data-view="chat" aria-pressed="${view === "chat"}">对话</button>
            <button type="button" class="seg-btn ${view === "raw" ? "active" : ""}" data-action="term-view" data-view="raw" aria-pressed="${view === "raw"}">终端</button>
          </div>
          <button type="button" class="btn btn-ghost btn-sm" id="term-retry" data-action="refresh-terminal" hidden>重试</button>
          <button type="button" class="btn btn-ghost btn-sm" data-action="focus" data-pane="${esc(term.pane_id)}" title="切换 Pebrel 桌面窗口焦点到此 Pane">Pebrel ↗</button>
          <button type="button" class="btn btn-ghost icon-btn" data-action="close-drawer" aria-label="关闭">${icon("x")}</button>
        </div>
      </header>
      <div id="term-body" class="drawer-body drawer-body-term" tabindex="0" aria-label="终端输出">${renderConversationBody(term)}</div>
      <div id="term-prompt-slot">${renderPromptCard(term.prompt)}</div>
      <div id="term-keys-drawer" class="term-keys ${term.showKeys ? "" : "hidden"}" aria-label="终端特殊按键">
        <button type="button" class="btn btn-primary btn-xs" data-action="term-key" data-key="enter">⏎ Enter</button>
        <button type="button" class="btn btn-ghost btn-xs" data-action="term-key" data-key="escape">Esc</button>
        <button type="button" class="btn btn-ghost btn-xs" data-action="term-key" data-key="tab">Tab</button>
        <button type="button" class="btn btn-ghost btn-xs" data-action="term-key" data-key="up">↑</button>
        <button type="button" class="btn btn-ghost btn-xs" data-action="term-key" data-key="down">↓</button>
        <button type="button" class="btn btn-danger btn-xs" data-action="term-key" data-key="c" data-ctrl="1">Ctrl+C</button>
      </div>
      <div id="term-feedback" class="term-feedback muted small" role="status" hidden></div>
      <form id="term-send-form" class="drawer-foot drawer-foot-chat" autocomplete="off">
        <button type="button" class="btn btn-ghost icon-btn" data-action="toggle-term-keys" title="展开/收起特殊按键 (Esc / Tab / Ctrl+C / 方向键)">⌨</button>
        <textarea name="body" rows="1" placeholder="直接输入回复或指令（Enter 发送，Shift+Enter 换行）…" required></textarea>
        <button type="submit" class="btn btn-primary btn-sm">发送</button>
      </form>
    </aside>`;
}

function memberNote(d) {
  return d.snapshot
    ? renderMembers(d.snapshot.members || [], d.id, d.approvalConfig, { offline: d.offline === true })
    : d.offline
    ? `<div class="empty-inline">${icon("alert")}成员数据不可用（daemon 离线）</div>`
    : renderMembers(null);
}

function overviewPanel(d) {
  return `
    <section class="panel glass" aria-labelledby="members-title">
      <header class="panel-head">
        <h2 id="members-title">${icon("users")}团队成员</h2>
        <span class="muted small">点击成员卡片打开终端</span>
      </header>
      <div id="members-inner" class="members-grid">${memberNote(d)}</div>
    </section>`;
}

export function renderProjectApprovals(d) {
  const approvals = d.approvals ?? d.snapshot?.pending_approvals;
  if (approvals?.length) return approvals.map((a) => approvalItem({ ...a, project_id: d.id }, { compact: true })).join("");
  if (d.offline) return `<div class="empty-inline">审批不可用（daemon 离线）</div>`;
  if (d.approvalsError) return `<div class="form-error">${esc(d.approvalsError)} <button type="button" class="btn btn-ghost btn-xs" data-action="refresh-approvals">重试</button></div>`;
  return approvals ? `<div class="empty-inline">暂无待审批事项</div>` : `<div class="skeleton" style="height:72px"></div>`;
}

function approvalsPanel(d) {
  return `
    <section class="panel glass project-approvals" aria-labelledby="approvals-title">
      <header class="panel-head"><h2 id="approvals-title">${icon("alert")}项目待审批</h2></header>
      <div id="project-approvals-inner">${renderProjectApprovals(d)}</div>
      <div id="approval-mode-slot">${renderApprovalModeBar(d)}</div>
    </section>`;
}

function jobsPanel(d) {
  const view = d.jobsView === "dag" ? "dag" : "list";
  const segBtn = (key, label) =>
    `<button type="button" class="seg-btn${view === key ? " active" : ""}" data-action="jobs-view" data-view="${key}" aria-pressed="${
      view === key
    }">${label}</button>`;
  return `
    <section class="panel glass" aria-labelledby="jobs-title">
      <header class="panel-head jobs-head">
        <h2 id="jobs-title">${icon("list")}任务池</h2>
        <div class="jobs-toolbar">
          <div class="seg-ctrl jobs-view-seg" role="tablist" aria-label="任务池视图">
            ${segBtn("list", "列表")}
            ${segBtn("dag", "DAG")}
          </div>
          <button type="button" class="btn btn-primary btn-sm" data-action="job-new">${icon("plus")}新建任务</button>
        </div>
      </header>
      <div id="jobs-inner">${
        d.snapshot
          ? view === "dag"
            ? renderDag(d.snapshot, {
                docs: d.docIndex,
                protocols: d.snapshot.protocols,
                runId: d.dagRunId,
                selectedId: d.dagSelectedId,
              })
            : renderJobs(d.snapshot, { editId: d.jobEditId, openHistoryRuns: d.openHistoryRuns, docs: d.docIndex })
          : d.offline
          ? `<div class="empty-inline">${icon("alert")}任务池不可用（daemon 离线）</div>`
          : renderJobs(null)
      }</div>
    </section>`;
}

function protocolPanel(d) {
  return `<div id="protocol-inner">${renderProtocolPanel(d)}</div>`;
}

function messagesPanel(d) {
  const snap = d.snapshot;
  const thread = d.msgThread || "all";
  return `
    <div class="messages-layout">
      <aside class="channels" aria-label="消息频道">
        <div class="channels-head">${icon("message")}频道</div>
        <div id="channels-inner" class="channels-inner">${snap ? renderChannelList(snap, thread) : ""}</div>
      </aside>
      <section class="panel glass messages-main" aria-labelledby="messages-title">
        <header class="panel-head">
          <h2 id="messages-title">${icon("message")}消息</h2>
        </header>
        <div class="messages-mobile-channel" id="msg-mobile-slot">${
          snap ? renderChannelMobile(snap, thread) : ""
        }</div>
        <div id="messages-inner" class="msg-stream">${
          snap
            ? renderMessages(snap, { thread })
            : d.offline
            ? `<div class="empty-inline">${icon("alert")}消息不可用（daemon 离线）</div>`
            : renderMessages(null)
        }</div>
        ${composeForm(snap, thread)}
      </section>
    </div>`;
}

export function renderTeamDirtyBar(d) {
  if (!d?.teamDirty) return "";
  return `
    <div class="team-dirty-bar" role="status">
      <span class="team-dirty-text">${icon("alert")}有未保存更改 · 保存后才会同步 daemon</span>
      <div class="team-dirty-actions">
        <button type="button" class="btn btn-ghost btn-xs" data-action="team-discard">放弃</button>
        <button type="button" class="btn btn-primary btn-xs" data-action="team-save">保存并同步 daemon</button>
      </div>
    </div>`;
}

function teamPanel(d) {
  return `
    <section class="panel glass" aria-labelledby="team-title">
      <header class="panel-head">
        <h2 id="team-title">${icon("users")}团队配置</h2>
        <span class="muted small">保存前由 Hub 校验 · 错误会定位到字段</span>
      </header>
      <div id="team-dirty-slot">${renderTeamDirtyBar(d)}</div>
      <div id="team-inner">${renderTeamEditor(d.team, d.teamErrors, {
        loading: d.teamLoading,
        saving: d.teamSaving,
        error: d.teamError,
      })}</div>
    </section>`;
}

function reportsPanel(d) {
  return `
    <section class="panel glass reports-panel" aria-labelledby="reports-title">
      <header class="panel-head">
        <h2 id="reports-title">${icon("file")}报告库</h2>
        <span class="muted small">桌面左树右读 · 小窗/手机点击滑出抽屉</span>
      </header>
      ${renderReportsPanel(d)}
    </section>`;
}

function reportCount(d) {
  return (Array.isArray(d.reports?.runs) ? d.reports.runs : []).reduce(
    (sum, run) => sum + (Array.isArray(run.reports) ? run.reports.length : 0),
    0
  );
}

function memoryPanel(d) {
  return `
    <div class="memory-panel">
      <div id="memory-inner">${renderMemoryInner(d)}</div>
    </div>`;
}

export function renderDetailPage(d) {
  const active = ["overview", "jobs", "protocol", "messages", "approvals", "team", "reports", "watchers", "merge", "memory"].includes(d.tab)
    ? d.tab
    : "overview";
  const snap = d.snapshot;
  const jobCount = Array.isArray(snap?.jobs) ? snap.jobs.length : 0;
  const protocolCount = Array.isArray(snap?.protocols) ? snap.protocols.length : 0;
  const msgCount = Array.isArray(snap?.recent_messages) ? snap.recent_messages.length : 0;
  const teamCount = Array.isArray(d.team?.members)
    ? d.team.members.length
    : Array.isArray(snap?.members)
    ? snap.members.length
    : 0;
  const candidates = Number(snap?.memory_stats?.candidate || 0);
  const watchers = watcherCounts(snap);
  const watcherDot = `<span class="tab-alert-dot" id="tab-watchers-dot"${watchers.tripped > 0 ? "" : " hidden"} aria-label="有熔断待处理"></span>`;
  const tabBtn = (key, label, count, extra = "") => `
    <button type="button" class="workbench-tab${active === key ? " active" : ""}${
    key === "memory" && candidates > 0 ? " has-alert" : ""
  }" role="tab"
      id="tab-${key}" aria-selected="${active === key}" aria-controls="panel-${key}"
      data-action="detail-tab" data-tab="${key}"${extra}>
      ${label}<span class="tab-count" id="tab-count-${key}">${fmtNum(count)}</span>
    </button>`;
  const panel = (key, html) => `
    <section class="tab-panel" id="panel-${key}" data-tab-panel="${key}" role="tabpanel"
      aria-labelledby="tab-${key}"${active === key ? "" : " hidden"}>${html}</section>`;
  return `
    <div class="detail">
      ${renderHero(d)}
      <div id="offline-slot">${d.offline || d.snapshotError ? renderOfflineBanner(d) : ""}</div>
      <nav class="workbench-tabs" role="tablist" aria-label="项目工作台">
        ${tabBtn("overview", "成员", Array.isArray(snap?.members) ? snap.members.length : 0)}
        ${tabBtn("jobs", "任务池", jobCount)}
        ${tabBtn("protocol", `${icon("layers")}协议`, protocolCount)}
        ${tabBtn("messages", "消息", msgCount)}
        ${tabBtn("approvals", "审批", (d.approvals ?? snap?.pending_approvals)?.length || 0)}
        ${tabBtn("team", "团队配置", teamCount)}
        ${tabBtn("reports", "报告库", reportCount(d))}
        ${tabBtn("merge", "合并队列", mergeCount(snap))}
        ${tabBtn("watchers", `脚本与自愈${watcherDot}`, watchers.running)}
        ${tabBtn("memory", `${icon("brain")}记忆`, candidates)}
      </nav>
      <div id="workbench-panels">
        ${panel("overview", overviewPanel(d))}
        ${panel("jobs", jobsPanel(d))}
        ${panel("protocol", protocolPanel(d))}
        ${panel("messages", messagesPanel(d))}
        ${panel("approvals", approvalsPanel(d))}
        ${panel("team", teamPanel(d))}
        ${panel("reports", reportsPanel(d))}
        ${panel("merge", mergePanel(d))}
        ${panel("watchers", watchersPanel(d))}
        ${panel("memory", memoryPanel(d))}
      </div>
    </div>`;
}
