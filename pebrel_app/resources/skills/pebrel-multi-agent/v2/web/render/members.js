import { esc, icon, fmtTime } from "./dom.js";

function paneOf(member) {
  const raw = member?.pane_id;
  if (raw == null || raw === "") return null;
  const pane = Number(raw);
  return Number.isInteger(pane) && pane >= 0 ? pane : null;
}

function isApprover(member) {
  return member?.is_approver === true || member?.id === "approver";
}

function roleLabel(member) {
  return String(member?.role || "").trim();
}

function memberTitle(member) {
  return roleLabel(member) || String(member?.id || "成员");
}

function memberSubtitle(member) {
  const id = String(member?.id || "");
  const pane = paneOf(member);
  const paneText = pane == null ? "无 Pane" : `Pane #${pane}`;
  if (!roleLabel(member)) return paneText;
  return `${id} · ${paneText}`;
}

const ENGINE_STATE_LABEL = {
  online: "运行中",
  not_started: "未启动",
  unavailable: "不可用",
};
const APPROVAL_MODE_LABEL = {
  "auto-safe": "自动安全",
  smart: "智能审批",
  manual: "手动审批",
};

export function approvalEngineText(cfg) {
  const engine = cfg?.approval_engine;
  if (!engine) return "内置审批引擎";
  const state = ENGINE_STATE_LABEL[engine.state] || engine.state || "状态未知";
  const mode = APPROVAL_MODE_LABEL[engine.mode || cfg?.mode] || engine.mode || cfg?.mode || "";
  return mode ? `内置审批引擎 · ${mode} · ${state}` : `内置审批引擎 · ${state}`;
}

export function approvalEngineClass(cfg) {
  const state = cfg?.approval_engine?.state;
  if (state === "online") return "badge-ok";
  if (state === "not_started" || state === "unavailable") return "badge-warn";
  return "";
}

function memberChips(member, approvalConfig, quotaPaused) {
  const chips = [];
  if (quotaPaused) {
    const resume = member.resume_at && new Date(member.resume_at);
    const label = resume && Number.isFinite(resume.getTime())
      ? `配额暂停 · 预计 ${resume.toLocaleString()} 重试`
      : "配额暂停";
    chips.push(`<span class="badge badge-offline">${esc(label)}</span>`);
  } else if (member?.state === "switching_agent") {
    chips.push(`<span class="badge badge-offline">正在切换 Agent…</span>`);
  }
  if (member?.is_coordinator) chips.push(`<span class="badge badge-coord">协调员</span>`);
  if (isApprover(member)) {
    // The resident approver is a built-in engine, not a shift seat: pane/online
    // markers do not apply, only the daemon-backed engine state does.
    chips.push(
      `<span class="badge ${approvalEngineClass(approvalConfig)}" title="${esc(
        approvalEngineText(approvalConfig)
      )}">${esc(approvalEngineText(approvalConfig))}</span>`
    );
    return chips.join("");
  }
  if (member?.on_leave) chips.push(`<span class="badge badge-offline">放假</span>`);
  else if (member?.state === "offline") chips.push(`<span class="badge badge-offline">下班</span>`);
  if (member?.current_job_id) {
    chips.push(`<span class="badge badge-job" title="当前任务">${icon("zap")}${esc(member.current_job_id)}</span>`);
  }
  return chips.join("");
}

export function renderMembers(members, projectId, approvalConfig, opts = {}) {
  if (!members) {
    return `<div class="members-skeleton">${'<div class="skeleton" style="height:120px"></div>'.repeat(3)}</div>`;
  }
  if (members.length === 0) {
    return `<div class="empty-inline">${icon("users")}本地编制为空。可在「团队配置」中添加成员并保存。</div>`;
  }
  return members.map((member) => renderMemberCard(member, projectId, approvalConfig, opts)).join("");
}

export function renderMemberCard(member, projectId, approvalConfig, opts = {}) {
  const id = String(member?.id || "");
  const pane = paneOf(member);
  const approver = isApprover(member);
  const offline = member?.state === "offline" && !approver;
  const running = member?.state === "running";
  const projectOffline = opts.offline === true;
  // Spawning a pane needs the online daemon; the offline overview is read-only.
  const restartable = offline && !member?.is_coordinator && !approver && !!projectId;
  const quotaPaused = member?.quota_paused === true || member?.state === "quota_paused";
  const canRetryQuota = quotaPaused && !projectOffline && !!projectId;
  const title = memberTitle(member);
  return `
    <article class="member-card${pane == null ? " no-pane" : ""}${offline ? " member-offline" : ""}" data-member="${esc(id)}">
      <button type="button" class="member-open" data-action="member-card" data-id="${esc(id)}"
        data-pane="${pane == null ? "" : pane}" data-role="${esc(roleLabel(member))}"
        title="${pane == null ? (projectOffline ? "daemon 离线，启动团队后可绑定或拉起窗格" : "该成员暂无 Pane，可尝试重启或绑定窗格") : `点击在网页中实时查看 Pane #${pane}`}">
        <span class="member-top">
          <span class="light ${approver ? "" : running ? "on" : ""}" aria-hidden="true"></span>
          <b class="member-id">${esc(title)}</b>
          ${memberChips(member, approvalConfig, quotaPaused)}
        </span>
        <span class="member-sub">${esc(approver ? (projectId ? "内置审批引擎 · 跟随 daemon 状态" : "内置审批引擎") : memberSubtitle(member))}</span>
        <span class="member-meta">${esc(member?.cli || "")}/${esc(member?.model || "")}${
          member?.mode ? ` · ${esc(member.mode)}` : ""
        }${member?.effort ? ` · ${esc(member.effort)}` : ""}</span>
        <span class="member-persona" title="${esc(member?.persona || "")}">${esc(member?.persona || "暂无 persona")}</span>
        ${member?.agent_action_error ? `<span class="member-sub">Agent 恢复失败（${esc(member.agent_action_error)}）</span>` : ""}
      </button>
      <button type="button" class="member-more" data-action="member-menu" data-member="${esc(id)}"
        aria-haspopup="menu" aria-expanded="false" title="成员操作" aria-label="${esc(title)} 的操作">⋯</button>
      <footer class="member-foot">
        <span>${approver ? "审批引擎" : pane == null ? "无 Pane" : `Pane #${pane}`}</span>
        <span>${
          approver
            ? esc(ENGINE_STATE_LABEL[approvalConfig?.approval_engine?.state] || "未知")
            : member?.last_active_at
            ? fmtTime(member.last_active_at)
            : "未活动"
        }</span>
        ${
          canRetryQuota
            ? `<button type="button" class="member-restart" data-action="retry-member-quota" data-member="${esc(id)}" data-project="${esc(projectId)}">立即重试</button>`
            : restartable ? projectOffline
              ? `<button type="button" class="member-restart" disabled title="daemon 离线，启动团队后可让成员上班">↻ 上班</button>`
              : `<button type="button" class="member-restart" data-action="restart-member" data-member="${esc(
                  id
                )}" data-project="${esc(projectId)}" title="拉起该成员上班">↻ 上班</button>`
            : ""
        }
      </footer>
    </article>`;
}

export function renderMemberMenu(member, projectId, opts = {}) {
  if (!member || !projectId) return "";
  const id = esc(member.id);
  const pane = paneOf(member);
  const offline = member?.state === "offline";
  const projectOffline = opts.offline === true;
  const items = [];
  if (isApprover(member)) {
    return `<div class="menu-note muted small">审批员由内置审批引擎承担，请在「审批模式」栏查看运行状态与 ConPTY 兜底窗格。</div>`;
  }
  if (pane != null) {
    items.push(
      `<button type="button" class="menu-item" role="menuitem" data-action="member-focus" data-pane="${pane}" data-member="${id}">${icon(
        "external"
      )}聚焦 Pebrel 窗格</button>`
    );
    items.push(
      `<button type="button" class="menu-item" role="menuitem" data-action="open-terminal" data-id="${id}" data-pane="${pane}" data-role="${esc(
        roleLabel(member)
      )}">${icon("message")}实时查看对话 / 终端</button>`
    );
  }
  if (projectOffline) {
    items.push(
      `<button type="button" class="menu-item" role="menuitem" disabled title="daemon 离线，启动团队后可绑定">${icon(
        "link"
      )}绑定窗格（需先启动团队）</button>`
    );
  } else {
    items.push(
      `<button type="button" class="menu-item" role="menuitem" data-action="member-bind" data-member="${id}" data-project="${esc(
        projectId
      )}" data-mode="current">${icon("link")}绑定当前窗格</button>`
    );
    items.push(
      `<button type="button" class="menu-item" role="menuitem" data-action="member-bind" data-member="${id}" data-project="${esc(
        projectId
      )}" data-mode="specified">${icon("grid")}指定窗格绑定…</button>`
    );
  }
  if (offline && !member?.is_coordinator) {
    items.push(
      projectOffline
        ? `<button type="button" class="menu-item" role="menuitem" disabled title="daemon 离线，启动团队后可拉起成员">${icon(
            "refresh"
          )}上班（需先启动团队）</button>`
        : `<button type="button" class="menu-item" role="menuitem" data-action="restart-member" data-member="${id}" data-project="${esc(
            projectId
          )}">${icon("refresh")}上班（拉起 / 重启）</button>`
    );
  }
  if (!offline && !member?.is_coordinator) {
    items.push(
      projectOffline
        ? `<button type="button" class="menu-item" role="menuitem" disabled title="daemon 离线，启动团队后可安排下班">${icon(
            "stop"
          )}下班（需先启动团队）</button>`
        : `<button type="button" class="menu-item" role="menuitem" data-action="member-stop" data-member="${id}" data-project="${esc(
            projectId
          )}">${icon("stop")}下班（临时撤下）</button>`
    );
  }
  if (!member?.on_leave && !member?.is_coordinator) {
    items.push(
      projectOffline
        ? `<button type="button" class="menu-item" role="menuitem" disabled title="daemon 离线，启动团队后可安排放假">${icon(
            "clock"
          )}放假（需先启动团队）</button>`
        : `<button type="button" class="menu-item" role="menuitem" data-action="member-leave" data-member="${id}" data-project="${esc(
            projectId
          )}">${icon("clock")}放假（启动团队不拉起）</button>`
    );
  }
  if (!member?.is_coordinator) {
    items.push(
      `<button type="button" class="menu-item danger" role="menuitem" data-action="member-dismiss" data-member="${id}" data-project="${esc(
        projectId
      )}">${icon("trash")}开除（移出团队）</button>`
    );
  }
  return items.join("") || `<div class="menu-note muted small">暂无可执行操作</div>`;
}

export { memberTitle, paneOf, isApprover, roleLabel };
