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

function memberChips(member) {
  const chips = [];
  if (member?.is_coordinator) chips.push(`<span class="badge badge-coord">协调员</span>`);
  if (isApprover(member)) chips.push(`<span class="badge badge-approver">审批员</span>`);
  if (member?.on_leave) chips.push(`<span class="badge badge-offline">放假</span>`);
  else if (member?.state === "offline") chips.push(`<span class="badge badge-offline">下班</span>`);
  if (member?.current_job_id) {
    chips.push(`<span class="badge badge-job" title="当前任务">${icon("zap")}${esc(member.current_job_id)}</span>`);
  }
  return chips.join("");
}

export function renderMembers(members, projectId) {
  if (!members) {
    return `<div class="members-skeleton">${'<div class="skeleton" style="height:120px"></div>'.repeat(3)}</div>`;
  }
  if (members.length === 0) {
    return `<div class="empty-inline">${icon("users")}暂无成员。可在「团队配置」中添加成员并保存。</div>`;
  }
  return members.map((member) => renderMemberCard(member, projectId)).join("");
}

export function renderMemberCard(member, projectId) {
  const id = String(member?.id || "");
  const pane = paneOf(member);
  const offline = member?.state === "offline";
  const running = member?.state === "running";
  const restartable = offline && !member?.is_coordinator && !!projectId;
  const title = memberTitle(member);
  return `
    <article class="member-card${pane == null ? " no-pane" : ""}${offline ? " member-offline" : ""}" data-member="${esc(id)}">
      <button type="button" class="member-open" data-action="member-card" data-id="${esc(id)}"
        data-pane="${pane == null ? "" : pane}" data-role="${esc(roleLabel(member))}"
        title="${pane == null ? "该成员暂无 Pane，可尝试重启或绑定窗格" : `点击在网页中实时查看 Pane #${pane}`}">
        <span class="member-top">
          <span class="light ${running ? "on" : ""}" aria-hidden="true"></span>
          <b class="member-id">${esc(title)}</b>
          ${memberChips(member)}
        </span>
        <span class="member-sub">${esc(memberSubtitle(member))}</span>
        <span class="member-meta">${esc(member?.cli || "")}/${esc(member?.model || "")}${
          member?.mode ? ` · ${esc(member.mode)}` : ""
        }${member?.effort ? ` · ${esc(member.effort)}` : ""}</span>
        <span class="member-persona" title="${esc(member?.persona || "")}">${esc(member?.persona || "暂无 persona")}</span>
      </button>
      <button type="button" class="member-more" data-action="member-menu" data-member="${esc(id)}"
        aria-haspopup="menu" aria-expanded="false" title="成员操作" aria-label="${esc(title)} 的操作">⋯</button>
      <footer class="member-foot">
        <span>${pane == null ? "无 Pane" : `Pane #${pane}`}</span>
        <span>${member?.last_active_at ? fmtTime(member.last_active_at) : "未活动"}</span>
        ${
          restartable
            ? `<button type="button" class="member-restart" data-action="restart-member" data-member="${esc(
                id
              )}" data-project="${esc(projectId)}" title="拉起该成员上班">↻ 上班</button>`
            : ""
        }
      </footer>
    </article>`;
}

export function renderMemberMenu(member, projectId) {
  if (!member || !projectId) return "";
  const id = esc(member.id);
  const pane = paneOf(member);
  const offline = member?.state === "offline";
  const items = [];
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
  if (offline && !member?.is_coordinator) {
    items.push(
      `<button type="button" class="menu-item" role="menuitem" data-action="restart-member" data-member="${id}" data-project="${esc(
        projectId
      )}">${icon("refresh")}上班（拉起 / 重启）</button>`
    );
  }
  if (!offline && !member?.is_coordinator && !isApprover(member)) {
    items.push(
      `<button type="button" class="menu-item" role="menuitem" data-action="member-stop" data-member="${id}" data-project="${esc(
        projectId
      )}">${icon("stop")}下班（临时撤下）</button>`
    );
  }
  if (!member?.on_leave && !member?.is_coordinator && !isApprover(member)) {
    items.push(
      `<button type="button" class="menu-item" role="menuitem" data-action="member-leave" data-member="${id}" data-project="${esc(
        projectId
      )}">${icon("clock")}放假（启动团队不拉起）</button>`
    );
  }
  if (!member?.is_coordinator && !isApprover(member)) {
    items.push(
      `<button type="button" class="menu-item danger" role="menuitem" data-action="member-dismiss" data-member="${id}" data-project="${esc(
        projectId
      )}">${icon("trash")}开除（移出团队）</button>`
    );
  }
  if (offline && member?.is_coordinator) {
    items.push(
      `<button type="button" class="menu-item" role="menuitem" data-action="member-bind" data-member="${id}" data-project="${esc(
        projectId
      )}">${icon("link")}绑定当前窗格</button>`
    );
  }
  return items.join("") || `<div class="menu-note muted small">暂无可执行操作</div>`;
}

export { memberTitle, paneOf, isApprover, roleLabel };
