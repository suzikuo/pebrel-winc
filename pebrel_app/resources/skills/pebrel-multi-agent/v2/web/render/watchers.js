// P26-5: 「脚本与自愈」Tab 渲染层（纯模板，无副作用）。
// 数据形状：
//   w = {
//     loaded, loading, error, unavailable,
//     policy, summary, states, events, filter, open,
//     scripts, scriptsSummary, dir, templates, templatesOpen, templatesLoading, busy,
//   }
import { esc, icon, fmtTime, fmtFullTime, fmtNum } from "./dom.js";

const CATEGORY_LABELS = {
  unrecoverable: "不可恢复",
  output_truncated: "输出截断",
  context_overflow: "上下文超限",
  transient_error: "暂时性错误",
  unknown_early_stop: "疑似卡死",
  system: "系统",
  unknown: "未知",
};

const ACTION_LABELS = {
  ignore: "检测",
  scheduled: "冷却排程",
  injected: "已注入",
  circuit_open: "熔断",
  reset: "已重置",
};

const ACTION_TONE = {
  circuit_open: "is-danger",
  injected: "is-accent",
  scheduled: "is-warn",
  reset: "is-muted",
  ignore: "is-muted",
};

const SCRIPT_MODE_LABELS = { daemon: "常驻", interval: "定时" };

export function watcherCounts(snap) {
  return {
    running: Number(snap?.scripts_summary?.running || 0),
    tripped:
      Number(snap?.recovery_summary?.circuit_open_count || 0) +
      Number(snap?.scripts_summary?.circuit_open || 0),
  };
}

function fmtDuration(sec) {
  const s = Math.max(0, Math.round(Number(sec) || 0));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  const rest = s % 60;
  if (m < 60) return rest ? `${m}m${rest}s` : `${m}m`;
  const h = Math.floor(m / 60);
  const rm = m % 60;
  return rm ? `${h}h${rm}m` : `${h}h`;
}

function fmtUptime(ms) {
  const s = Math.max(0, Math.round((Number(ms) || 0) / 1000));
  if (!s) return "";
  if (s < 120) return `${s} 秒`;
  return fmtDuration(s);
}

function categoryLabel(category) {
  return CATEGORY_LABELS[String(category || "")] || String(category || "系统");
}

function trippedSummary(w, snap) {
  const recoverySummary = w?.summary || snap?.recovery_summary || null;
  const recoveryList = Array.isArray(recoverySummary?.tripped) ? recoverySummary.tripped : [];
  const recoveryCount = Math.max(recoveryList.length, Number(recoverySummary?.circuit_open_count || 0));
  const scriptList = (Array.isArray(w?.scripts) ? w.scripts : []).filter((s) => s && s.circuit_open);
  const scriptsSummary = w?.scriptsSummary || snap?.scripts_summary || null;
  const scriptCount = Math.max(scriptList.length, Number(scriptsSummary?.circuit_open || 0));
  return { recoveryList, recoveryCount, scriptList, scriptCount, total: recoveryCount + scriptCount };
}

function circuitBanner(w, snap) {
  const t = trippedSummary(w, snap);
  if (!t.total) return "";
  const parts = [];
  for (const row of t.recoveryList.slice(0, 4)) {
    const where = `${row.member_id || "-"} / ${row.job_id || "-"}`;
    const why = [categoryLabel(row.category), row.rule_id].filter(Boolean).join(" ");
    parts.push(`${where}${why ? `（${why}）` : ""}`);
  }
  for (const s of t.scriptList.slice(0, 3)) parts.push(`${s.id}（脚本熔断）`);
  const more = t.total - parts.length;
  return `
    <div class="watcher-banner" role="alert">
      <div class="watcher-banner-text">
        ${icon("alert")}
        <span><strong>${fmtNum(t.total)} 项自愈已熔断：</strong>${esc(parts.join("；"))}${more > 0 ? esc(`；…共 ${t.total} 项`) : ""}</span>
      </div>
      <button type="button" class="btn btn-danger btn-sm" data-action="watcher-reset-all">重置熔断</button>
    </div>`;
}

function switchRow(label, role, checked, disabled, hint) {
  return `
    <label class="switch-inline${disabled ? " is-disabled" : ""}">
      <input type="checkbox" data-role="${role}"${checked ? " checked" : ""}${disabled ? " disabled" : ""}>
      <span class="switch-track" aria-hidden="true"><span class="switch-thumb"></span></span>
      <span class="switch-label">${esc(label)}${hint ? `<span class="muted small">${esc(hint)}</span>` : ""}</span>
    </label>`;
}

function policyLine(policy) {
  if (!policy) return `<div class="muted small">策略未加载</div>`;
  const backoff = Array.isArray(policy.backoff_sec) && policy.backoff_sec.length ? policy.backoff_sec.join(" / ") : "-";
  return `<div class="watcher-policy-line muted small">
    防抖 ${esc(fmtDuration(policy.debounce_sec))} · 每任务上限 ${esc(policy.max_attempts_per_job)} 次 · 退避 ${esc(backoff)}s ·
    ack 后宽限 ${esc(fmtDuration(policy.grace_after_ack_sec))} · 熔断后${policy.on_circuit_open === "requeue" ? "回收重排" : "仅通知"}
  </div>`;
}

function memberCapsules(w, snap) {
  const members = Array.isArray(snap?.members) ? snap.members : [];
  if (!members.length) return `<div class="empty-inline small">暂无成员（自愈会按成员粒度生效）</div>`;
  const disabled = new Set(Array.isArray(w?.policy?.disabled_members) ? w.policy.disabled_members : w?.membersOverride || []);
  const globalOff = w?.policy ? w.policy.enabled === false : false;
  return `<div class="watch-members">${members
    .map((m) => {
      const id = String(m?.id || "");
      if (!id) return "";
      const on = !disabled.has(id) && !globalOff;
      return `<button type="button" class="watch-member-pill${on ? " is-on" : ""}" data-action="watcher-member-toggle" data-member="${esc(
        id
      )}" title="${on ? "点击暂停该成员的自愈" : "点击恢复该成员的自愈"}">
        <span class="watch-member-dot"></span>${esc(m?.role || id)}
      </button>`;
    })
    .join("")}</div>`;
}

function eventRow(w, ev) {
  const id = String(ev?.id || "");
  const expanded = w?.open?.has?.(id) || false;
  const action = String(ev?.action || "ignore");
  const tail = String(ev?.tail_snippet || "");
  const canReset = action === "circuit_open" && (ev?.job_id || ev?.member_id);
  return `
    <div class="watch-event" data-event="${esc(id)}">
      <div class="watch-event-main">
        <span class="watch-event-time" title="${esc(fmtFullTime(ev?.created_at))}">${esc(fmtTime(ev?.created_at))}</span>
        <span class="watch-event-who">${esc(ev?.member_id || "-")}${ev?.job_id ? ` <span class="muted">/</span> ${esc(ev.job_id)}` : ""}</span>
        <span class="watch-cat">${esc(categoryLabel(ev?.category))}</span>
        ${ev?.rule_id ? `<code class="watch-rule">${esc(ev.rule_id)}</code>` : ""}
        <span class="watch-action ${ACTION_TONE[action] || "is-muted"}">${esc(ACTION_LABELS[action] || action)}</span>
        <span class="muted small">尝试 ${esc(ev?.attempt ?? 0)}/${esc(ev?.max_attempts ?? 0)}</span>
        ${tail || canReset || action === "circuit_open" || action === "scheduled" ? `<span class="watch-event-actions">` : ""}
        ${tail ? `<button type="button" class="btn btn-ghost btn-xs" data-action="watcher-event-tail" data-id="${esc(id)}">${expanded ? "收起尾屏" : "展开尾屏"}</button>` : ""}
        ${canReset ? `<button type="button" class="btn btn-ghost btn-xs" data-action="watcher-row-reset" data-job="${esc(ev.job_id || "")}" data-member="${esc(ev.member_id || "")}">重置熔断</button>` : ""}
        ${tail || canReset || action === "circuit_open" || action === "scheduled" ? `</span>` : ""}
      </div>
      ${expanded && tail ? `<pre class="watch-tail">${esc(tail)}</pre>` : ""}
    </div>`;
}

function recoveryCard(w, snap) {
  const policy = w?.policy || null;
  const filter = w?.filter || "all";
  const events = (Array.isArray(w?.events) ? w.events : []).filter((ev) => {
    if (filter === "all") return true;
    return String(ev?.action || "") === filter;
  });
  const enabled = policy ? policy.enabled !== false : true;
  const seg = (key, label) => `
    <button type="button" class="seg-btn${filter === key ? " active" : ""}" data-action="watcher-event-filter" data-filter="${key}">${label}</button>`;
  return `
    <section class="panel glass watcher-card">
      <header class="card-head watcher-head">
        <div class="card-title">
          <h3>原生异常自愈引擎</h3>
          <span class="state-pill ${enabled ? "ps-running" : "ps-offline"}"><span class="dot"></span>${enabled ? "已启用" : "已停用"}</span>
        </div>
        <div class="card-actions">
          ${switchRow("自愈总开关", "recovery-enabled", enabled, w?.loading === true && !policy, "")}
          <button type="button" class="btn btn-ghost btn-sm" data-action="watcher-rules-open"${policy ? "" : " disabled"}>规则设置</button>
        </div>
      </header>
      ${policyLine(policy)}
      <div class="watch-section-title muted small">按成员启停</div>
      ${memberCapsules(w, snap)}
      <div class="watch-section-title row">
        <span class="muted small">最近事件</span>
        <span class="seg-ctrl" role="tablist" aria-label="事件筛选">${seg("all", "全部")}${seg("circuit_open", "熔断")}${seg(
    "injected",
    "已注入"
  )}</span>
      </div>
      <div class="watch-events">
        ${
          w?.loading && !w?.loaded
            ? `<div class="empty-inline small">加载中…</div>`
            : events.length
            ? events.map((ev) => eventRow(w, ev)).join("")
            : `<div class="empty-inline small">暂无自愈记录</div>`
        }
      </div>
    </section>`;
}

function scriptState(script) {
  if (script?.circuit_open) return { label: "已熔断", dot: "is-red" };
  if (script?.running) return { label: "运行中", dot: "is-green" };
  const st = String(script?.status || "stopped");
  if (st === "starting") return { label: "启动中", dot: "is-yellow" };
  if (st === "backoff") return { label: "退避中", dot: "is-yellow" };
  if (st === "error") return { label: "异常", dot: "is-red" };
  return { label: "已停止", dot: "is-gray" };
}

function templateStrip(w) {
  if (!w?.templatesOpen) return "";
  if (w.templatesLoading) return `<div class="template-strip"><div class="empty-inline small">模板加载中…</div></div>`;
  const templates = Array.isArray(w?.templates) ? w.templates : [];
  if (!templates.length) return `<div class="template-strip"><div class="empty-inline small">暂无可用模板</div></div>`;
  return `<div class="template-strip">${templates
    .map(
      (t) => `
      <div class="template-card">
        <div class="template-name">${esc(t.name || t.id)}</div>
        <p class="template-desc muted small">${esc(t.description || "")}</p>
        <button type="button" class="btn btn-ghost btn-sm" data-action="script-from-template" data-template="${esc(t.id)}">使用此模板</button>
      </div>`
    )
    .join("")}</div>`;
}

function scriptRow(w, s) {
  const st = scriptState(s);
  const busy = String(w?.busy || "");
  const id = String(s?.id || "");
  const running = Boolean(s?.running);
  const circuit = Boolean(s?.circuit_open);
  const mode = SCRIPT_MODE_LABELS[s?.mode] || s?.mode || "常驻";
  const modeText = s?.mode === "interval" ? `${mode} ${fmtDuration(s?.interval_sec)}` : mode;
  const pid = s?.live_pid ?? s?.pid ?? null;
  const uptime = running ? fmtUptime(s?.uptime_ms) : "";
  const disable = (k) => (busy === `${id}:${k}` ? " disabled" : "");
  return `
    <div class="script-row${running ? " is-running" : ""}" data-script="${esc(id)}">
      <span class="script-dot ${st.dot}" title="${esc(st.label)}"></span>
      <div class="script-main">
        <div class="script-title">
          <strong>${esc(s?.name || id)}</strong>
          <span class="mode-pill">${esc(modeText)}</span>
          ${circuit ? `<span class="watch-action is-danger">熔断</span>` : ""}
          <span class="muted small">${esc(st.label)}</span>
        </div>
        <div class="script-meta muted small">
          <code>${esc(s?.entry || "")}</code>${pid ? ` · PID ${esc(pid)}` : ""} · 触发 ×${esc(fmtNum(s?.trigger_count))}${
    uptime ? ` · 运行 ${esc(uptime)}` : ""
  }${s?.description ? ` · ${esc(s.description)}` : ""}
        </div>
      </div>
      <div class="script-actions">
        ${
          running
            ? `<button type="button" class="btn btn-ghost btn-xs" data-action="script-stop" data-id="${esc(id)}"${disable("stop")}>停止</button>`
            : `<button type="button" class="btn btn-ghost btn-xs" data-action="script-start" data-id="${esc(id)}"${
                circuit ? " disabled" : ""
              }${disable("start")}>启动</button>`
        }
        <button type="button" class="btn btn-ghost btn-xs" data-action="script-restart" data-id="${esc(id)}"${disable("restart")}>重启</button>
        ${circuit ? `<button type="button" class="btn btn-ghost btn-xs" data-action="script-reset" data-id="${esc(id)}"${disable("reset")}>重置熔断</button>` : ""}
        <button type="button" class="btn btn-ghost btn-xs" data-action="script-log-open" data-id="${esc(id)}">日志</button>
        <button type="button" class="btn btn-ghost btn-xs" data-action="script-edit" data-id="${esc(id)}">编辑</button>
        <button type="button" class="btn btn-ghost btn-xs btn-danger-ghost" data-action="script-delete" data-id="${esc(id)}"${disable("delete")}>删除</button>
      </div>
    </div>`;
}

function scriptsCard(w, snap) {
  const scripts = Array.isArray(w?.scripts) ? w.scripts : [];
  const summary = w?.scriptsSummary || snap?.scripts_summary || null;
  const head = summary
    ? `${fmtNum(summary.running)} 运行 / ${fmtNum(summary.total)} 个${summary.circuit_open ? ` · ${fmtNum(summary.circuit_open)} 熔断` : ""}`
    : "";
  return `
    <section class="panel glass watcher-card">
      <header class="card-head watcher-head">
        <div class="card-title"><h3>伴生脚本托管</h3>${head ? `<span class="muted small">${head}</span>` : ""}</div>
        <div class="card-actions">
          <button type="button" class="btn btn-ghost btn-sm" data-action="script-templates-toggle">从模板新建 ▾</button>
          <button type="button" class="btn btn-ghost btn-sm" data-action="script-new">${icon("plus")}新建脚本</button>
          <button type="button" class="btn btn-ghost btn-sm" data-action="script-reload">${icon("refresh")}从磁盘重载</button>
        </div>
      </header>
      ${templateStrip(w)}
      <div class="script-list">
        ${
          w?.loading && !w?.loaded
            ? `<div class="empty-inline small">加载中…</div>`
            : scripts.length
            ? scripts.map((s) => scriptRow(w, s)).join("")
            : `<div class="empty-inline small">暂无脚本</div>`
        }
      </div>
      ${w?.dir ? `<div class="script-dir muted small">脚本目录：<code>${esc(w.dir)}</code></div>` : ""}
    </section>`;
}

export function renderWatchersInner({ w = {}, snap = null, offline = false } = {}) {
  const unavailable = w?.unavailable === true;
  const errorNote =
    offline || unavailable
      ? `<div class="empty-inline small">daemon 离线或版本过旧，自愈与脚本功能暂不可用。</div>`
      : w?.error
      ? `<div class="empty-inline small">${esc(w.error)}</div>`
      : "";
  return `
    <div class="watchers">
      ${circuitBanner(w, snap)}
      ${errorNote}
      ${recoveryCard(w, snap)}
      ${scriptsCard(w, snap)}
    </div>`;
}

export function watchersPanel(d) {
  return `<div id="watchers-inner">${renderWatchersInner({
    w: d?.watchers || {},
    snap: d?.snapshot || null,
    offline: d?.offline === true,
  })}</div>`;
}

// ---------------- 规则设置 modal ----------------

export function extraRuleRow(rule = {}) {
  const r = { id: "", category: "transient_error", pattern: "", prompt: "", backoff_sec: "", ...rule };
  const cat = (key, label) =>
    `<option value="${key}"${r.category === key ? " selected" : ""}>${label}</option>`;
  return `
    <div class="rule-row">
      <input class="input" data-rule-field="id" placeholder="规则 id（如 MY_RULE）" value="${esc(r.id)}" autocomplete="off">
      <select class="input" data-rule-field="category">
        ${cat("transient_error", "暂时性错误")}${cat("unrecoverable", "不可恢复")}${cat("output_truncated", "输出截断")}
      </select>
      <input class="input rule-pattern" data-rule-field="pattern" placeholder="正则（如 /OOM|内存不足/i）" value="${esc(r.pattern)}" autocomplete="off">
      <input class="input" data-rule-field="prompt" placeholder="注入提示词（可选）" value="${esc(r.prompt || "")}" autocomplete="off">
      <input class="input" data-rule-field="backoff_sec" placeholder="退避秒（可选）" value="${esc(r.backoff_sec ?? "")}" inputmode="numeric">
      <button type="button" class="btn btn-ghost icon-btn" data-action="rule-extra-del" aria-label="删除规则">${icon("x")}</button>
    </div>`;
}

export function renderRecoveryRulesModal({ values, error = "", saving = false } = {}) {
  const v = values || {};
  const num = (name, label, hint) => `
    <label class="field">
      <span>${label}${hint ? ` <span class="muted small">${hint}</span>` : ""}</span>
      <input class="input" name="${name}" type="number" value="${esc(v[name] ?? "")}" inputmode="numeric">
    </label>`;
  const extra = Array.isArray(v.extra_rules) ? v.extra_rules : [];
  return `
    <div id="recovery-rules-modal" class="modal-backdrop" data-recovery-rules-modal>
      <div class="modal glass watcher-modal" role="dialog" aria-modal="true" aria-labelledby="recovery-rules-title">
        <header class="modal-head">
          <h2 id="recovery-rules-title">${icon("zap")}自愈规则设置</h2>
          <button type="button" class="btn btn-ghost icon-btn" data-action="watcher-rules-close" aria-label="关闭">${icon("x")}</button>
        </header>
        <form id="recovery-rules-form" autocomplete="off">
          <div class="field-row">
            ${num("debounce_sec", "检测防抖（秒）", "5–60")}
            ${num("grace_after_ack_sec", "ack 后宽限（秒）", "0–600")}
          </div>
          <div class="field-row">
            ${num("unknown_grace_sec", "未知卡死宽限（秒）", "5–3600")}
            ${num("tail_lines", "尾屏行数", "15–50")}
          </div>
          <div class="field-row">
            ${num("max_attempts_per_job", "每任务注入上限", "1–10")}
            <label class="field">
              <span>退避序列（秒，逗号分隔）</span>
              <input class="input" name="backoff" value="${esc(v.backoff || "")}" placeholder="15,30,60">
            </label>
          </div>
          <div class="field-row">
            <label class="field">
              <span>注入提示词</span>
              <input class="input" name="transient_prompt" value="${esc(v.transient_prompt || "")}" placeholder="continue">
            </label>
            <label class="field">
              <span>熔断后动作</span>
              <select class="input" name="on_circuit_open">
                <option value="notify"${v.on_circuit_open !== "requeue" ? " selected" : ""}>仅通知 PM</option>
                <option value="requeue"${v.on_circuit_open === "requeue" ? " selected" : ""}>无损回收重排</option>
              </select>
            </label>
          </div>
          <div class="watch-section-title row">
            <span class="muted small">自定义规则（最多 16 条）</span>
            <button type="button" class="btn btn-ghost btn-sm" data-action="rule-extra-add">${icon("plus")}添加规则</button>
          </div>
          <div class="rule-list" id="rule-list">
            ${extra.map((r) => extraRuleRow(r)).join("")}
            ${extra.length ? "" : `<div class="empty-inline small" id="rule-empty">暂无自定义规则，内置规则始终生效。</div>`}
          </div>
          ${error ? `<p class="form-error">${esc(error)}</p>` : ""}
          <footer class="modal-actions">
            <button type="button" class="btn btn-ghost" data-action="watcher-rules-close">取消</button>
            <button type="submit" class="btn btn-primary"${saving ? " disabled" : ""}>${saving ? "保存中…" : "保存"}</button>
          </footer>
        </form>
      </div>
    </div>`;
}

// ---------------- 脚本编辑器 modal ----------------

const NEW_SCRIPT_SOURCE = `#!/usr/bin/env node
// 伴生脚本示例：输出一行后退出。可用 process.stdout.write("@@ORCH_EVENT@@ " + JSON.stringify({...})) 触发告警。
console.log("hello from companion script");
`;

export const DEFAULT_SCRIPT_SOURCE = NEW_SCRIPT_SOURCE;

export function renderScriptEditorModal({ editor, error = "", saving = false } = {}) {
  const e = editor || {};
  const v = e.values || {};
  const isEdit = e.mode === "edit";
  const modeValue = v.mode || "daemon";
  const source = typeof e.source === "string" ? e.source : "";
  return `
    <div id="script-editor-modal" class="modal-backdrop" data-script-editor-modal>
      <div class="modal glass script-editor-modal" role="dialog" aria-modal="true" aria-labelledby="script-editor-title">
        <header class="modal-head">
          <h2 id="script-editor-title">${icon("file")}${isEdit ? `编辑脚本 · ${esc(e.id || "")}` : "新建伴生脚本"}</h2>
          <button type="button" class="btn btn-ghost icon-btn" data-action="script-editor-close" aria-label="关闭">${icon("x")}</button>
        </header>
        <form id="script-editor-form" autocomplete="off">
          <div class="field-row">
            <label class="field">
              <span>脚本 ID${isEdit ? "（不可修改）" : ""}</span>
              <input class="input" name="id" value="${esc(e.id || "")}"${isEdit ? " disabled" : ""} placeholder="小写字母/数字/-/_">
            </label>
            <label class="field">
              <span>显示名称</span>
              <input class="input" name="name" value="${esc(v.name || "")}" placeholder="用于工作台展示">
            </label>
          </div>
          <div class="field-row">
            <label class="field">
              <span>入口文件</span>
              <input class="input" name="entry" value="${esc(v.entry || "")}" placeholder="watch.mjs / probe.ps1">
            </label>
            <label class="field">
              <span>运行模式</span>
              <select class="input" name="mode" data-role="script-mode">
                <option value="daemon"${modeValue === "daemon" ? " selected" : ""}>常驻进程（daemon）</option>
                <option value="interval"${modeValue === "interval" ? " selected" : ""}>定时触发（interval）</option>
              </select>
            </label>
          </div>
          <div class="field-row">
            <label class="field">
              <span>定时间隔（秒，≥10）</span>
              <input class="input" name="interval_sec" type="number" value="${esc(v.interval_sec ?? 60)}" inputmode="numeric">
            </label>
            <label class="field">
              <span>单次超时（秒，常驻需 0）</span>
              <input class="input" name="timeout_sec" type="number" value="${esc(v.timeout_sec ?? 0)}" inputmode="numeric">
            </label>
          </div>
          <div class="field-row">
            <label class="field">
              <span>重启策略</span>
              <select class="input" name="restart_policy">
                ${["on-failure", "never", "always"]
                  .map(
                    (p) =>
                      `<option value="${p}"${(v.restart_policy || "on-failure") === p ? " selected" : ""}>${
                        p === "on-failure" ? "失败时重启" : p === "always" ? "总是重启" : "从不重启"
                      }</option>`
                  )
                  .join("")}
              </select>
            </label>
            <label class="field">
              <span>重启退避（秒，逗号分隔）</span>
              <input class="input" name="backoff" value="${esc(v.backoff || "5,15,30,60")}" placeholder="5,15,30,60">
            </label>
          </div>
          <div class="field-row">
            <label class="field">
              <span>触发冷却（秒）</span>
              <input class="input" name="cooldown_sec" type="number" value="${esc(v.cooldown_sec ?? 15)}" inputmode="numeric">
            </label>
            <label class="field">
              <span>最大重启次数</span>
              <input class="input" name="max_restarts" type="number" value="${esc(v.max_restarts ?? 5)}" inputmode="numeric">
            </label>
            <label class="field">
              <span>最大触发次数</span>
              <input class="input" name="max_triggers" type="number" value="${esc(v.max_triggers ?? 20)}" inputmode="numeric">
            </label>
          </div>
          <label class="check-inline">
            <input type="checkbox" name="auto_start"${v.auto_start ? " checked" : ""}> 随 daemon 启动自动运行
          </label>
          <label class="field">
            <span>脚本源码（保存在 .agent-bus/scripts/ 下）</span>
            <textarea class="input script-source" name="source" spellcheck="false" rows="16">${esc(source)}</textarea>
          </label>
          ${error ? `<p class="form-error">${esc(error)}</p>` : ""}
          <footer class="modal-actions">
            <button type="button" class="btn btn-ghost" data-action="script-editor-close">取消</button>
            <button type="submit" class="btn btn-primary"${saving ? " disabled" : ""}>${saving ? "保存中…" : "保存"}</button>
          </footer>
        </form>
      </div>
    </div>`;
}

// ---------------- 实时日志抽屉 ----------------

export function renderScriptLogDrawer({ log, script } = {}) {
  if (!log) return "";
  const s = script || log.script || null;
  const st = scriptState(s || {});
  const lines = Array.isArray(log.lines) ? log.lines : [];
  const body = lines.length
    ? lines
        .map((line) => {
          const text = String(line?.text ?? "");
          const isEvent = text.includes("@@ORCH_EVENT@@");
          const cls = `log-line${line?.stream === "stderr" ? " is-stderr" : ""}${isEvent ? " is-event" : ""}${line?.stream === "system" ? " is-system" : ""}`;
          return `<span class="${cls}" data-seq="${esc(line?.seq ?? 0)}">${esc(text)}</span>`;
        })
        .join("")
    : `<span class="log-line is-system">${esc(log.loading ? "加载日志中…" : log.error ? log.error : "暂无日志输出")}</span>`;
  return `
    <div class="drawer-backdrop" data-action="script-log-close"></div>
    <aside class="drawer drawer-script-log glass" role="dialog" aria-modal="true" aria-label="脚本实时日志">
      <header class="drawer-head">
        <div class="drawer-title">
          <span class="muted small">伴生脚本 · <span class="script-dot ${st.dot}"></span> ${esc(st.label)}${
    s?.live_pid ?? s?.pid ? ` · PID ${esc(s.live_pid ?? s.pid)}` : ""
  }</span>
          <h2>${icon("file")}${esc(s?.name || log.id || "脚本日志")}</h2>
        </div>
        <div class="drawer-actions">
          <button type="button" class="btn btn-ghost btn-sm" data-action="script-copy-logs">${icon("copy")}复制</button>
          <button type="button" class="btn btn-ghost icon-btn" data-action="script-log-close" aria-label="关闭">${icon("x")}</button>
        </div>
      </header>
      <div class="script-log-toolbar">
        <span class="muted small">触发 ×${esc(fmtNum(s?.trigger_count))} · 最新 seq ${esc(fmtNum(log.latest_seq))}</span>
        <span class="script-log-actions">
          ${
            s?.running
              ? `<button type="button" class="btn btn-ghost btn-xs" data-action="script-stop" data-id="${esc(log.id)}">停止</button>`
              : `<button type="button" class="btn btn-ghost btn-xs" data-action="script-start" data-id="${esc(log.id)}"${
                  s?.circuit_open ? " disabled" : ""
                }>启动</button>`
          }
          <button type="button" class="btn btn-ghost btn-xs" data-action="script-restart" data-id="${esc(log.id)}">重启</button>
          <button type="button" class="btn btn-ghost btn-xs" data-action="script-reset" data-id="${esc(log.id)}">重置熔断</button>
        </span>
      </div>
      <pre id="script-log-pre" class="script-log-body">${body}</pre>
    </aside>`;
}
