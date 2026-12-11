import {
  renderOverview,
  renderOverviewList,
  renderApprovalBar,
  renderApprovalsDrawer,
  renderOvernightBanner,
} from "./render/overview.js";
import { runProgress } from "./render/active-run.js";
import {
  renderDetailPage,
  renderOfflineBanner,
  renderApprovalModeBar,
  renderProjectApprovals,
  renderMessages,
  renderChannelList,
  renderChannelMobile,
  renderTeamEditor,
  renderTeamErrorList,
  renderTeamDirtyBar,
  renderReportsPanel,
  renderReportTree,
  renderReportReader,
  renderReportDrawer,
  renderTerminalDrawer,
  renderTerminalStatus,
  renderConversationBody,
  renderPromptCard,
  renderTeamRow,
  renderThreadOptions,
  renderMemberOptions,
} from "./render/project.js";
import { renderJobs, renderJobModal } from "./render/jobs.js";
import { renderDag } from "./render/dag.js";
import {
  renderProtocolPanel,
  renderOverrideDrawer,
  resolveSelectedProtocol,
  applyProtocolPatch,
  overrideRequest,
} from "./render/protocol.js";
import { renderMemoryInner } from "./render/memory.js";
import { createCommandPalette } from "./render/cmdk.js";
import {
  renderWatchersInner,
  renderRecoveryRulesModal,
  renderScriptEditorModal,
  renderScriptLogDrawer,
  extraRuleRow,
  DEFAULT_SCRIPT_SOURCE,
  watcherCounts,
} from "./render/watchers.js";
import { renderHero, renderHeroMain, renderActiveRunStrip } from "./render/run.js";
import { renderMembers, renderMemberMenu, memberTitle } from "./render/members.js";
import { renderMergeInner } from "./render/merge.js";
import { confirmDialog, promptDialog, choiceDialog } from "./render/dialog.js";
import { renderSettingsDrawer } from "./render/settings.js";
import { renderMarkdown } from "./render/markdown.js";
import { esc, icon, safeJsonParse, encodePathPart } from "./render/dom.js";
import { patchElement, patchMarkup } from "./render/patch.js";
import { cleanTerminalText, terminalLineOffset } from "./terminal-text.mjs";

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

const state = {
  started: false,
  route: { name: "overview" },
  projects: [],
  approvals: [],
  approvalsLoaded: false,
  approvalsError: "",
  overviewLoaded: false,
  overviewError: null,
  overviewView: "projects",
  overviewFilter: { q: "", status: "all" },
  activeRuns: {},
  approvalsDrawer: false,
  approvalAllowlists: null,
  workspaces: [],
  workspacesLoaded: false,
  workspacesError: null,
  auth: { checked: false, required: false, authed: true, remote: false },
  detail: null,
  settings: null,
};

let cmdk = null;

class ApiError extends Error {
  constructor(message, { status = 0, code = "", data = null } = {}) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
    this.data = data;
  }
}

async function api(path, { method = "GET", body, gate = true, signal } = {}) {
  let res;
  try {
    res = await fetch(path, {
      method,
      signal,
      credentials: "same-origin",
      headers: body !== undefined ? { "Content-Type": "application/json; charset=utf-8" } : undefined,
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
  } catch {
    throw new ApiError("网络错误，请确认 Hub 是否在线", { code: "network_error" });
  }
  let data = null;
  try {
    data = await res.json();
  } catch {
    data = null;
  }
  if (res.status === 401 && gate) {
    state.auth.authed = false;
    showAuthGate("会话已失效或未授权，请重新配对。");
    throw new ApiError("unauthorized", { status: 401, code: data?.error || "unauthorized", data });
  }
  if (!res.ok || (data && data.ok === false)) {
    const code = data?.error || `http_${res.status}`;
    throw new ApiError(code, { status: res.status, code, data });
  }
  return data;
}

function errMessage(err) {
  if (err instanceof ApiError) {
    const list = err.data?.errors;
    if (Array.isArray(list) && list.length) {
      const detail = list.map((e) => `${e.path || "?"} ${e.message || ""}`.trim()).join("；");
      return `${err.data?.error || err.code}：${detail}`;
    }
    return err.data?.error || err.message || err.code;
  }
  return err?.message || String(err);
}

function toast(message, kind = "info") {
  const box = $("#toasts");
  if (!box) return;
  const el = document.createElement("div");
  el.className = `toast toast-${kind}`;
  el.textContent = message;
  box.appendChild(el);
  const life = kind === "error" ? 5600 : 3400;
  setTimeout(() => {
    el.classList.add("out");
    setTimeout(() => el.remove(), 260);
  }, life);
}

function setConn(mode, label) {
  const pill = $("#conn-pill");
  if (!pill) return;
  pill.dataset.state = mode;
  $("#conn-text").textContent = label;
}

function showAuthGate(message = "") {
  const gate = $("#auth-gate");
  if (!gate) return;
  gate.hidden = false;
  const msg = $("#auth-msg");
  if (msg) {
    msg.hidden = !message;
    msg.textContent = message;
  }
}

function hideAuthGate() {
  const gate = $("#auth-gate");
  if (gate) gate.hidden = true;
}

function authFormMessage(message) {
  const msg = $("#auth-msg");
  if (!msg) return;
  msg.hidden = !message;
  msg.textContent = message;
}

async function checkAuthStatus() {
  try {
    const d = await api("/api/auth/status", { gate: false });
    state.auth = { checked: true, required: !!d.auth_required, authed: !!d.authed, remote: !!d.remote };
  } catch {
    state.auth.checked = true;
  }
  if (state.auth.required && !state.auth.authed) {
    showAuthGate("此设备尚未完成配对，请在主机上运行 orch hub pair 获取配对码。");
    return false;
  }
  hideAuthGate();
  return true;
}

async function exchangeCode(code) {
  const value = String(code || "").trim();
  if (!value) {
    authFormMessage("请输入配对码");
    return false;
  }
  authFormMessage("");
  try {
    await api("/api/auth/exchange", { method: "POST", body: { code: value }, gate: false });
    state.auth.authed = true;
    hideAuthGate();
    toast("配对成功，正在载入…", "ok");
    startData(true);
    return true;
  } catch (err) {
    authFormMessage(`配对失败：${errMessage(err)}`);
    return false;
  }
}

async function maybeExchangePair() {
  const url = new URL(location.href);
  const code = url.searchParams.get("pair");
  if (!code) return false;
  try {
    await api("/api/auth/exchange", { method: "POST", body: { code }, gate: false });
    url.searchParams.delete("pair");
    const qs = url.searchParams.toString();
    history.replaceState(null, "", `${url.pathname}${qs ? `?${qs}` : ""}${url.hash}`);
    state.auth.authed = true;
    toast("配对成功", "ok");
    return true;
  } catch (err) {
    toast(`自动配对失败：${errMessage(err)}`, "error");
    return false;
  }
}

function startData(force = false) {
  if (state.started && !force) return;
  state.started = true;
  connectSse(true);
  handleRoute();
}

function currentRoute() {
  const raw = location.hash.replace(/^#/, "");
  if (!raw || raw === "/") return { name: "overview" };
  const m = raw.match(/^\/p\/([^/?#]+)(?:\?([^#]*))?/);
  if (m) {
    let id = m[1];
    try {
      id = decodeURIComponent(id);
    } catch {}
    const params = new URLSearchParams(m[2] || "");
    let tab = params.get("tab") || "overview";
    if (!DETAIL_TABS.includes(tab)) tab = "overview";
    return { name: "detail", id, tab, script: params.get("script") || "" };
  }
  return { name: "overview" };
}

const DETAIL_TABS = ["overview", "jobs", "protocol", "messages", "approvals", "team", "reports", "merge", "watchers", "memory"];
const TAB_LABELS = {
  overview: "概览与成员",
  jobs: "任务池",
  protocol: "协议状态机",
  messages: "消息流",
  team: "团队配置",
  reports: "报告库",
  merge: "合并队列",
  watchers: "脚本与自愈",
  memory: "团队记忆",
};

function normalizeTab(tab) {
  return DETAIL_TABS.includes(tab) ? tab : "overview";
}

async function setDetailTab(tab) {
  const d = state.detail;
  if (!d) return false;
  const next = normalizeTab(tab);
  if (d.tab === "team" && next !== "team" && d.teamDirty) {
    const ok = await guardTeamDirty("切换工作台 Tab");
    if (!ok) return false;
  }
  const nextHash = `#/p/${encodePathPart(d.id)}?tab=${next}`;
  if (state.route.name !== "detail" || state.route.id !== d.id) {
    location.hash = nextHash;
    return true;
  }
  if (state.route.tab !== next) history.replaceState(null, "", nextHash);
  state.route = currentRoute();
  d.tab = next;
  updateNav(state.route);
  paintActiveTab();
  return true;
}

function restoreDetailRoute(prev) {
  if (prev?.name === "detail") {
    const hash = `#/p/${encodePathPart(prev.id)}?tab=${normalizeTab(prev.tab)}`;
    history.replaceState(null, "", hash);
    state.route = currentRoute();
    if (state.detail) state.detail.tab = normalizeTab(state.route.tab);
    updateNav(state.route);
    if (state.route.name === "detail") paintActiveTab();
    const sel = document.getElementById("quick-switch");
    if (sel) sel.value = `p:${prev.id}`;
    return;
  }
  history.replaceState(null, "", "#/");
  state.route = currentRoute();
  updateNav(state.route);
}

function updateNav(route) {
  document.body.dataset.route = route.name;
  const tab = route.name === "detail" ? route.tab || "overview" : "";
  $$("[data-nav]").forEach((el) => {
    const key = el.dataset.nav;
    let active = false;
    if (route.name === "overview") {
      active = (key === "projects" && state.overviewView === "projects") || (key === "workspaces" && state.overviewView === "workspaces");
    } else {
      const wanted = key.replace(/^detail-/, "");
      active = DETAIL_TABS.includes(wanted) && wanted === tab;
      if (key.startsWith("detail-") && route.id && DETAIL_TABS.includes(wanted)) {
        el.href = `#/p/${encodePathPart(route.id)}?tab=${wanted}`;
      }
    }
    el.classList.toggle("active", active);
  });
  paintQuickSwitch(route);
  syncApprovalBadge();
}

function syncApprovalBadge() {
  const count = Array.isArray(state.approvals) ? state.approvals.length : 0;
  const top = document.getElementById("approval-badge");
  if (top) {
    top.textContent = String(count);
    top.hidden = count === 0;
  }
  const bottom = document.getElementById("bottom-approval-badge");
  if (bottom) {
    bottom.textContent = String(count);
    bottom.hidden = count === 0;
  }
}

function paintQuickSwitch(route = state.route) {
  const sel = document.getElementById("quick-switch");
  if (!sel) return;
  const current = route?.name === "detail" ? `p:${route.id}` : "";
  const projects = Array.isArray(state.projects) ? state.projects : [];
  const workspaces = Array.isArray(state.workspaces) ? state.workspaces : [];
  const sig = `${current}|${projects.map((p) => p.id).join(",")}|${workspaces.map((w) => w.id).join(",")}`;
  if (sel.dataset.sig === sig) return;
  sel.dataset.sig = sig;
  const parts = [`<option value="">快速切换项目 / 工作区…</option>`];
  if (projects.length) {
    parts.push(
      `<optgroup label="项目">${projects
        .map(
          (p) =>
            `<option value="p:${esc(p.id)}"${current === `p:${p.id}` ? " selected" : ""}>${esc(p.name || p.id)}${
              p.wsl_distro ? ` · WSL · ${esc(p.wsl_distro)}` : ""
            }</option>`
        )
        .join("")}</optgroup>`
    );
  }
  if (workspaces.length) {
    parts.push(
      `<optgroup label="工作区">${workspaces
        .map((w) => `<option value="w:${esc(w.id)}">${esc(w.name || w.id)}</option>`)
        .join("")}</optgroup>`
    );
  }
  sel.innerHTML = parts.join("");
  sel.disabled = projects.length === 0 && workspaces.length === 0;
}

async function handleRoute() {
  const prev = state.route;
  const next = currentRoute();
  if (state.detail?.teamDirty) {
    const stays =
      next.name === "detail" && next.id === state.detail.id && normalizeTab(next.tab) === "team";
    if (!stays) {
      const ok = await guardTeamDirty("离开团队配置");
      if (!ok) {
        restoreDetailRoute(prev);
        return;
      }
    }
  }
  if (state.settings) closeSettings();
  if (state.approvalsDrawer) closeApprovalsDrawer();
  closeBottomMore();
  closeCardMenu();
  closeScriptLog();
  closeScriptEditor();
  closeRecoveryRules();
  state.route = next;
  updateNav(state.route);
  if (!state.started) return;
  if (state.route.name === "overview") {
    state.detail = null;
    paintDrawer(null);
    window.scrollTo({ top: 0, behavior: "auto" });
    await loadOverview();
    return;
  }
  const same = prev.name === "detail" && prev.id === state.route.id && state.detail?.id === state.route.id;
  if (same) {
    state.detail.tab = normalizeTab(state.route.tab);
    paintActiveTab();
    return;
  }
  window.scrollTo({ top: 0, behavior: "auto" });
  await loadDetail(state.route.id);
}

function paintLocked() {
  $("#view").innerHTML = `
    <div class="panel glass empty-panel">
      <div class="empty-icon">${icon("lock")}</div>
      <h3>需要配对</h3>
      <p class="muted">此设备尚未获得 Hub 访问权限。请在运行 Hub 的主机执行 <code>orch hub pair</code>，然后输入配对码或直接打开配对链接。</p>
      <button type="button" class="btn btn-primary" data-action="open-auth">${icon("lock")}输入配对码</button>
    </div>`;
}

async function loadOverview() {
  if (state.route.name !== "overview") return;
  try {
    const [pRes, aRes, wRes] = await Promise.all([
      api("/api/projects"),
      api("/api/approvals?status=pending"),
      api("/api/workspaces").catch((err) => {
        if (err.status !== 401) state.workspacesError = errMessage(err);
        return null;
      }),
    ]);
    state.projects = Array.isArray(pRes.projects) ? pRes.projects : [];
    state.approvals = Array.isArray(aRes.approvals) ? aRes.approvals : [];
    state.approvalsLoaded = true;
    state.approvalsError = "";
    if (wRes) {
      state.workspaces = Array.isArray(wRes.workspaces) ? wRes.workspaces : [];
      state.workspacesError = null;
    }
    state.overviewError = null;
  } catch (err) {
    if (err.status !== 401) state.overviewError = errMessage(err);
  }
  state.overviewLoaded = true;
  state.workspacesLoaded = true;
  paintOverviewList();
  paintQuickSwitch();
  syncApprovalBadge();
  annotateWorkspaces();
  loadActiveRuns();
}

function paintOverview() {
  if (state.route.name !== "overview") return;
  closeCardMenu();
  $("#view").innerHTML = renderOverview({
    projects: state.projects,
    approvals: state.approvals,
    error: state.overviewError,
    loaded: state.overviewLoaded,
    view: state.overviewView,
    workspaces: state.workspaces,
    workspacesLoaded: state.workspacesLoaded,
    workspacesError: state.workspacesError,
    filter: state.overviewFilter,
    activeRuns: state.activeRuns,
  });
  document.title = "Orch Hub · 控制台";
  updateNav(state.route);
}

// SSE / background refreshes repaint only the dynamic slots so the search box
// (and its caret) is never recreated.
function paintOverviewList() {
  if (state.route.name !== "overview") return;
  const approvalSlot = document.getElementById("approval-slot");
  const listSlot = document.getElementById("overview-list");
  if (!approvalSlot || !listSlot) {
    paintOverview();
    return;
  }
  patchMarkup(document.getElementById("overnight-slot"), renderOvernightBanner(state.projects));
  patchMarkup(approvalSlot, renderApprovalBar(state.approvals));
  patchMarkup(listSlot, renderOverviewList({
    projects: state.projects,
    workspaces: state.workspaces,
    view: state.overviewView,
    filter: state.overviewFilter,
    loaded: state.overviewLoaded,
    error: state.overviewError,
    workspacesLoaded: state.workspacesLoaded,
    workspacesError: state.workspacesError,
    activeRuns: state.activeRuns,
  }));
  if (floatMenu.trigger && !floatMenu.trigger.isConnected) closeFloatMenu();
  const projectsCount = document.getElementById("tab-count-projects");
  if (projectsCount) projectsCount.textContent = String(state.projects.length);
  const workspacesCount = document.getElementById("tab-count-workspaces");
  if (workspacesCount) workspacesCount.textContent = String(state.workspaces.length);
  syncApprovalBadge();
}

let overviewFilterTimer = null;
function scheduleOverviewFilter(delay = 140) {
  clearTimeout(overviewFilterTimer);
  overviewFilterTimer = setTimeout(() => {
    if (state.route.name === "overview") paintOverviewList();
  }, delay);
}

async function mapLimit(items, limit, worker) {
  const queue = [...items];
  const runners = Array.from({ length: Math.min(limit, queue.length) }, async () => {
    while (queue.length) {
      const item = queue.shift();
      await worker(item);
    }
  });
  await Promise.all(runners);
}

const activeRunCache = new Map();
let activeRunSeq = 0;

// Summary rows carry job counts but not per-job run ids, so the active run is
// resolved from each online project's snapshot (3 at a time, cached by activity
// stamp) and painted progressively after the first overview render.
async function loadActiveRuns() {
  if (state.route.name !== "overview") return;
  const seq = ++activeRunSeq;
  const targets = state.projects.filter((p) => p.daemon?.online === true);
  const liveIds = new Set(targets.map((p) => p.id));
  for (const id of Object.keys(state.activeRuns)) {
    if (!liveIds.has(id)) delete state.activeRuns[id];
  }
  let changed = false;
  await mapLimit(targets, 3, async (project) => {
    const stamp = [
      project.last_activity_at || "",
      project.jobs?.total ?? 0,
      project.jobs?.done ?? 0,
      project.jobs?.running ?? 0,
      project.jobs?.assigned ?? 0,
    ].join("|");
    const cached = activeRunCache.get(project.id);
    if (cached && cached.stamp === stamp && Date.now() - cached.at < 45000) {
      if (state.activeRuns[project.id] !== cached.info) {
        state.activeRuns[project.id] = cached.info;
        changed = true;
      }
      return;
    }
    try {
      const snap = await api(`/api/projects/${encodePathPart(project.id)}/snapshot`);
      const info = runProgress(snap);
      activeRunCache.set(project.id, { at: Date.now(), stamp, info });
      if (state.activeRuns[project.id] !== info) {
        state.activeRuns[project.id] = info;
        changed = true;
      }
    } catch {
      activeRunCache.set(project.id, { at: Date.now(), stamp, info: null });
      if (state.activeRuns[project.id] !== null) {
        state.activeRuns[project.id] = null;
        changed = true;
      }
    }
  });
  if (changed && seq === activeRunSeq && state.route.name === "overview") paintOverviewList();
}

function setOverviewView(view) {
  if (view !== "projects" && view !== "workspaces") return;
  const changed = state.overviewView !== view;
  state.overviewView = view;
  if (state.route.name !== "overview") {
    location.hash = "#/";
    return;
  }
  if (changed) paintOverview();
  if (view === "workspaces" && !state.workspacesLoaded) loadWorkspaces();
}

let workspacesSeq = 0;
async function loadWorkspaces({ silent = false } = {}) {
  const seq = ++workspacesSeq;
  if (!silent) {
    state.workspacesLoaded = false;
    if (state.route.name === "overview" && state.overviewView === "workspaces") paintOverview();
  }
  try {
    const res = await api("/api/workspaces");
    if (seq !== workspacesSeq) return;
    state.workspaces = Array.isArray(res.workspaces) ? res.workspaces : [];
    state.workspacesError = null;
  } catch (err) {
    if (seq !== workspacesSeq) return;
    if (err.status !== 401) state.workspacesError = errMessage(err);
  }
  state.workspacesLoaded = true;
  if (state.route.name === "overview") paintOverviewList();
  paintQuickSwitch();
  annotateWorkspaces();
}

let workspaceResolveSeq = 0;
async function annotateWorkspaces() {
  const list = state.workspaces;
  if (!Array.isArray(list) || list.length === 0) return;
  const seq = ++workspaceResolveSeq;
  const results = await Promise.allSettled(
    list.map((ws) => {
      const root = (Array.isArray(ws.roots) ? ws.roots : []).find((item) => typeof item === "string" && item.trim());
      if (!root) return Promise.resolve(null);
      const body = { root: root.trim() };
      if (ws.group) body.group = ws.group;
      return api("/api/projects/resolve", { method: "POST", body });
    }),
  );
  if (seq !== workspaceResolveSeq) return;
  results.forEach((result, index) => {
    if (result.status === "fulfilled" && result.value && state.workspaces[index]) {
      state.workspaces[index]._resolve = result.value;
    }
  });
  if (state.route.name === "overview" && state.overviewView === "workspaces") paintOverviewList();
}

async function loadDetail(id) {
  closeScriptLog({ silent: true });
  closeScriptEditor();
  closeRecoveryRules();
  const d = {
    id,
    tab: normalizeTab(state.route.tab),
    project: null,
    snapshot: null,
    approvals: state.approvalsLoaded ? state.approvals.filter((a) => a.project_id === id) : null,
    approvalsError: state.approvalsError,
    offline: false,
    snapshotError: "",
    team: null,
    teamLoading: true,
    teamSaving: false,
    teamError: "",
    teamErrors: [],
    teamBaseline: null,
    teamDirty: false,
    reports: null,
    reportsLoading: true,
    reportsError: "",
    docIndex: null,
    report: null,
    reportInline: null,
    reportQuery: "",
    msgThread: "all",
    jobEditId: null,
    openHistoryRuns: new Set(),
    jobModal: null,
    spawnCoordinator: false,
    approvalConfig: null,
    approvalConfigLoading: true,
    approvalConfigError: "",
    approvalSwitching: false,
    mergeBusy: "",
    watchers: null,
    watchersDeepLink: state.route.name === "detail" ? state.route.script || "" : "",
    jobsView: "list",
    dagRunId: "",
    dagSelectedId: "",
    protocolThreadId: null,
    protocolNodeId: null,
    protocolError: "",
    protocolOverrideOpen: false,
    protocolOverrideBusy: false,
    protocolOverrideError: "",
    memory: null,
    memoryLoaded: false,
    memoryLoading: false,
    memoryAvailable: null,
    memoryError: "",
    memorySkeleton: null,
    memoryItems: [],
    memoryStats: null,
    memoryStatus: "candidate",
    memoryQuery: "",
    memoryGc: null,
  };
  state.detail = d;
  paintDetail();

  await Promise.allSettled([
    loadDetailProject(d),
    loadDetailSnapshot(d),
    loadDetailTeam(d),
    loadDetailReports(d),
    loadDetailApprovalConfig(d),
  ]);
  if (state.detail !== d) return;
  paintDetail();
  if (normalizeTab(d.tab) === "watchers") ensureWatchersLoaded(d);
  else if (normalizeTab(d.tab) === "memory") ensureMemoryLoaded(d);
}

function paintDetail() {
  const d = state.detail;
  if (!d || state.route.name !== "detail") return;
  $("#view").innerHTML = renderDetailPage(d);
  document.title = d.project ? `${d.project.name || d.project.id} · Orch Hub` : "Orch Hub · 控制台";
  if (d.team && d.teamBaseline == null) d.teamBaseline = teamSignature(d);
  if (d.team) paintTeamDirtyBar(d);
  if (d.team) applyTeamFieldErrors(d);
  if (!state.approvalsDrawer && !d.terminal) {
    if (d.protocolOverrideOpen) {
      if (!document.getElementById("protocol-override-form")) paintProtocolOverride();
    } else paintDrawer(d.report);
  }
}

function patchHero(d) {
  const main = document.getElementById("hero-main");
  if (main) {
    patchElement(main, renderHeroMain(d));
    return;
  }
  const el = document.getElementById("detail-hero");
  if (el) patchElement(el, renderHero(d));
}

function patchActiveRun(d) {
  const el = document.getElementById("hero-run");
  patchElement(el, renderActiveRunStrip(d));
}

function patchTabs(d) {
  const snap = d.snapshot;
  const counts = {
    overview: Array.isArray(snap?.members) ? snap.members.length : 0,
    jobs: Array.isArray(snap?.jobs) ? snap.jobs.length : 0,
    protocol: Array.isArray(snap?.protocols) ? snap.protocols.length : 0,
    messages: Array.isArray(snap?.recent_messages) ? snap.recent_messages.length : 0,
    approvals: (d.approvals ?? snap?.pending_approvals)?.length || 0,
    team: Array.isArray(d.team?.members) ? d.team.members.length : Array.isArray(snap?.members) ? snap.members.length : 0,
    reports: (Array.isArray(d.reports?.runs) ? d.reports.runs : []).reduce(
      (sum, run) => sum + (Array.isArray(run.reports) ? run.reports.length : 0),
      0
    ),
    memory: Number(snap?.memory_stats?.candidate || 0),
  };
  for (const [key, value] of Object.entries(counts)) {
    const el = document.getElementById(`tab-count-${key}`);
    if (el && el.textContent !== String(value)) el.textContent = String(value);
  }
  const memTab = document.getElementById("tab-memory");
  if (memTab) memTab.classList.toggle("has-alert", Number(snap?.memory_stats?.candidate || 0) > 0);
  const mergeCountEl = document.getElementById("tab-count-merge");
  if (mergeCountEl) mergeCountEl.textContent = String(Array.isArray(snap?.merge_queue) ? snap.merge_queue.length : 0);
  const watchers = watcherCounts(snap);
  const watcherCount = document.getElementById("tab-count-watchers");
  if (watcherCount) watcherCount.textContent = String(watchers.running);
  const watcherDot = document.getElementById("tab-watchers-dot");
  if (watcherDot) watcherDot.hidden = watchers.tripped <= 0;
}

function paintActiveTab() {
  const d = state.detail;
  if (!d || state.route.name !== "detail") return;
  const tab = normalizeTab(state.route.tab);
  d.tab = tab;
  $$("#workbench-panels [data-tab-panel]").forEach((el) => {
    el.hidden = el.dataset.tabPanel !== tab;
  });
  $$(".workbench-tabs [data-tab]").forEach((el) => {
    const on = el.dataset.tab === tab;
    el.classList.toggle("active", on);
    el.setAttribute("aria-selected", on ? "true" : "false");
  });
  if (tab === "overview") patchMembers(d);
  else if (tab === "jobs") patchJobs(d);
  else if (tab === "protocol") patchProtocol(d);
  else if (tab === "messages") patchMessages(d);
  else if (tab === "reports") paintReportReader(d);
  else if (tab === "merge") paintMerge(d);
  else if (tab === "approvals") paintProjectApprovals(d);
  else if (tab === "watchers") {
    paintWatchers(d);
    ensureWatchersLoaded(d);
  } else if (tab === "memory") {
    patchMemory(d);
    ensureMemoryLoaded(d);
  }
}

function paintOfflineBanner(d) {
  const slot = document.getElementById("offline-slot");
  if (!slot) return;
  patchMarkup(slot, d.offline || d.snapshotError ? renderOfflineBanner(d) : "");
}

function offlineNote(text) {
  return `<div class="empty-inline">${esc(text)}</div>`;
}

function patchMembers(d) {
  const el = document.getElementById("members-inner");
  if (!el) return;
  patchMarkup(el, d.snapshot
    ? renderMembers(d.snapshot.members || [], d.id, d.approvalConfig, { offline: d.offline === true })
    : d.offline
    ? offlineNote("成员数据不可用（本地编制读取失败）")
    : renderMembers(null));
}

function jobRenderOpts(d, editId = d.jobEditId) {
  return {
    editId,
    openHistoryRuns: d.openHistoryRuns,
    docs: d.docIndex,
    showArchived: Boolean(d.showArchivedJobs),
  };
}

function patchJobs(d, { force = false } = {}) {
  const el = document.getElementById("jobs-inner");
  if (!el) return;
  if (!d.snapshot) {
    patchMarkup(el, d.offline ? offlineNote("任务池不可用（daemon 离线）") : renderJobs(null));
    return;
  }
  if (d.jobsView === "dag") {
    if (d.dagSelectedId && !d.snapshot.jobs?.some((job) => job.id === d.dagSelectedId)) d.dagSelectedId = "";
    patchMarkup(el, renderDag(d.snapshot, {
      docs: d.docIndex,
      protocols: d.snapshot.protocols,
      runId: d.dagRunId,
      selectedId: d.dagSelectedId,
    }));
    return;
  }
  if (d.jobEditId && !d.snapshot.jobs?.some((job) => job.id === d.jobEditId)) {
    d.jobEditId = null;
    toast("该任务已不在任务池，编辑已结束", "warn");
  }
  const editor = !force && el.querySelector(".job-edit-form");
  const focused = editor && editor.contains(document.activeElement) ? document.activeElement : null;
  patchMarkup(el, renderJobs(d.snapshot, jobRenderOpts(d)), { preserve: force ? undefined : ".job-edit-form" });
  if (editor && !editor.isConnected) {
    const replacement = el.querySelector(".job-edit-form");
    if (replacement && replacement.dataset.jobId === editor.dataset.jobId) {
      replacement.replaceWith(editor);
      focused?.focus({ preventScroll: true });
    } else if (d.jobEditId) {
      d.jobEditId = null;
      toast("该任务已不在任务池，编辑已结束", "warn");
    }
  }
}

/* ---------- jobs view: list / native SVG DAG ---------- */

function setJobsView(d, view) {
  if (!d) return;
  d.jobsView = view === "dag" ? "dag" : "list";
  $$(".jobs-view-seg [data-view]").forEach((btn) => {
    const on = btn.dataset.view === d.jobsView;
    btn.classList.toggle("active", on);
    btn.setAttribute("aria-pressed", on ? "true" : "false");
  });
  patchJobs(d, { force: true });
}

function dagRelated(snapshot, id) {
  const jobs = Array.isArray(snapshot?.jobs) ? snapshot.jobs : [];
  const deps = new Map();
  const nexts = new Map();
  for (const job of jobs) {
    if (!job?.id) continue;
    if (!deps.has(job.id)) deps.set(job.id, []);
    if (!nexts.has(job.id)) nexts.set(job.id, []);
  }
  for (const job of jobs) {
    for (const dep of Array.isArray(job.depends_on) ? job.depends_on : []) {
      if (dep === job.id || !deps.has(dep)) continue;
      deps.get(job.id).push(dep);
      nexts.get(dep).push(job.id);
    }
  }
  const related = new Set([id]);
  for (const map of [deps, nexts]) {
    const stack = [id];
    while (stack.length) {
      const cur = stack.pop();
      for (const next of map.get(cur) || []) {
        if (!related.has(next)) {
          related.add(next);
          stack.push(next);
        }
      }
    }
  }
  return related;
}

function highlightDag(id) {
  const svg = document.querySelector(".dag-svg");
  if (!svg) return;
  if (!id) {
    svg.classList.remove("dag-hover");
    svg.querySelectorAll(".is-related").forEach((el) => el.classList.remove("is-related"));
    return;
  }
  const related = dagRelated(state.detail?.snapshot, id);
  svg.classList.add("dag-hover");
  svg.querySelectorAll(".dag-node[data-id]").forEach((el) => el.classList.toggle("is-related", related.has(el.dataset.id)));
  svg
    .querySelectorAll(".dag-edge")
    .forEach((el) => el.classList.toggle("is-related", related.has(el.dataset.from) && related.has(el.dataset.to)));
}

function setDagRun(d, runId) {
  if (!d) return;
  d.dagRunId = runId || "";
  d.dagSelectedId = "";
  d.jobsView = "dag";
  $$(".jobs-view-seg [data-view]").forEach((btn) => {
    const on = btn.dataset.view === "dag";
    btn.classList.toggle("active", on);
    btn.setAttribute("aria-pressed", on ? "true" : "false");
  });
  patchJobs(d, { force: true });
}

function selectDagJob(d, id) {
  if (!d || !id) return;
  d.dagSelectedId = id;
  d.jobsView = "dag";
  patchJobs(d, { force: true });
}

/* ---------- protocol state machine + human override ---------- */

function mergeProtocols(d, protocols) {
  if (!d?.snapshot) return;
  const list = Array.isArray(d.snapshot.protocols) ? d.snapshot.protocols : (d.snapshot.protocols = []);
  for (const protocol of Array.isArray(protocols) ? protocols : [protocols]) {
    if (!protocol?.thread_id) continue;
    const idx = list.findIndex((p) => p.thread_id === protocol.thread_id);
    if (idx >= 0) list[idx] = protocol;
    else list.push(protocol);
  }
}

function patchProtocol(d) {
  const el = document.getElementById("protocol-inner");
  if (!el) return;
  const active = document.activeElement;
  const threadFocus = active?.matches?.('[data-role="protocol-thread"]') && el.contains(active) ? active.value : null;
  applyProtocolPatch(d, {
    active,
    patch: () => patchMarkup(el, renderProtocolPanel(d)),
    focusNode: focusProtocolNode,
  });
  if (threadFocus != null) {
    requestAnimationFrame(() => {
      const select = document.querySelector('#protocol-inner [data-role="protocol-thread"]');
      if (!select || document.activeElement === select) return;
      if (document.activeElement && document.activeElement !== document.body) return;
      if ([...select.options].some((option) => option.value === threadFocus)) select.value = threadFocus;
      select.focus({ preventScroll: true });
    });
  }
}

function focusProtocolNode(name) {
  if (!name) return;
  requestAnimationFrame(() => {
    const node = [...document.querySelectorAll(".protocol-svg .proto-node")].find((el) => el.dataset.state === name);
    node?.focus({ preventScroll: false });
  });
}

async function refreshProtocolData(d) {
  if (!d) return;
  const selected = resolveSelectedProtocol(d);
  d.protocolError = "";
  try {
    const snap = await api(`/api/projects/${encodePathPart(d.id)}/snapshot`);
    if (state.detail !== d) return;
    d.snapshot = snap;
    d.offline = false;
    d.snapshotError = "";
    if (selected) {
      const res = await api(
        `/api/projects/${encodePathPart(d.id)}/threads/${encodeURIComponent(selected.thread_id)}/protocol`
      );
      if (state.detail !== d) return;
      if (res?.protocol) mergeProtocols(d, res.protocol);
    }
  } catch (err) {
    if (state.detail !== d) return;
    if (err.status === 502) d.offline = true;
    else if (err.status !== 401) d.protocolError = errMessage(err);
  }
  patchProtocol(d);
  patchTabs(d);
  paintOfflineBanner(d);
}

function paintProtocolOverride({ focus = false } = {}) {
  const d = state.detail;
  const root = document.getElementById("drawer-root");
  if (!root || !d) return;
  const selected = resolveSelectedProtocol(d);
  if (!d.protocolOverrideOpen || !selected) {
    root.innerHTML = "";
    document.body.classList.remove("drawer-open");
    return;
  }
  root.innerHTML = renderOverrideDrawer(d, selected);
  document.body.classList.add("drawer-open");
  if (focus) requestAnimationFrame(() => root.querySelector('select[name="state"]')?.focus());
}

function openProtocolOverride(d) {
  if (!d) return;
  const selected = resolveSelectedProtocol(d);
  if (!selected) {
    toast("请先选择协议 Thread", "warn");
    return;
  }
  closeFloatMenu();
  d.report = null;
  if (d.terminal) {
    d.terminal = null;
    stopTerminalTimer();
  }
  d.protocolOverrideOpen = true;
  d.protocolOverrideError = "";
  d.protocolOverrideBusy = false;
  paintProtocolOverride({ focus: true });
}

function closeProtocolOverride({ restoreFocus = true } = {}) {
  const d = state.detail;
  if (d) {
    d.protocolOverrideOpen = false;
    d.protocolOverrideError = "";
    d.protocolOverrideBusy = false;
  }
  const root = document.getElementById("drawer-root");
  if (root) root.innerHTML = "";
  document.body.classList.remove("drawer-open");
  if (restoreFocus) {
    requestAnimationFrame(() => document.querySelector('[data-action="protocol-override-open"]')?.focus());
  }
}

function overrideStatus(message, tone = "") {
  const el = document.getElementById("protocol-override-status");
  if (!el) return;
  el.textContent = message || "";
  el.classList.toggle("hidden", !message);
  el.classList.remove("warn", "error", "ok");
  if (tone) el.classList.add(tone);
}

function overrideBusy(d, busy) {
  if (d) d.protocolOverrideBusy = busy;
  const btn = document.querySelector('#protocol-override-form button[type="submit"]');
  if (!btn) return;
  btn.disabled = busy;
  btn.textContent = busy ? "提交中…" : "提交人工干预";
}

function collectOverrideBody(form) {
  const participants = {};
  for (const row of form.querySelectorAll('[data-role="protocol-participant"]')) {
    const member = row.querySelector('[name="participant-member"]').value.trim();
    const role = row.querySelector('[name="participant-role"]').value.trim();
    if (!member && !role) continue;
    if (!member || !role) throw new Error("每个参与者都需要成员 id 与角色");
    if (!/^[\w-]+$/.test(role)) throw new Error(`角色「${role}」只能包含字母、数字、下划线和短横线`);
    if (Object.hasOwn(participants, member)) throw new Error(`参与者 ${member} 重复`);
    participants[member] = role;
  }
  const state = form.querySelector('[name="state"]').value;
  if (!state) throw new Error("请选择目标状态");
  return {
    state,
    participants,
    moderator: form.querySelector('[name="moderator"]').value || null,
    revision: Number(form.dataset.revision),
  };
}

async function submitProtocolOverride(form) {
  const d = state.detail;
  if (!d) return;
  let body;
  try {
    body = collectOverrideBody(form);
  } catch (err) {
    overrideStatus(err.message, "error");
    return;
  }
  const target = overrideRequest(d, form, body);
  if (target.error) {
    overrideStatus(target.error, "error");
    return;
  }
  overrideBusy(d, true);
  overrideStatus("正在提交人工干预…");
  try {
    const res = await api(target.path, { method: "POST", body: target.body });
    if (state.detail !== d) return;
    if (res?.protocol) mergeProtocols(d, res.protocol);
    if (resolveSelectedProtocol(d)?.thread_id === target.threadId) {
      d.protocolThreadId = target.threadId;
      d.protocolNodeId = res?.protocol?.state || d.protocolNodeId;
    }
    overrideBusy(d, false);
    d.protocolOverrideOpen = false;
    closeProtocolOverride({ restoreFocus: false });
    patchProtocol(d);
    patchTabs(d);
    toast(`Thread ${target.threadId} 已切换到 ${res?.protocol?.state || body.state}`, "ok");
    refreshSnapshot(d, { silent: true });
  } catch (err) {
    if (state.detail !== d) return;
    overrideBusy(d, false);
    if (err.status === 409 || err.code === "stale_protocol_revision") {
      let latest = null;
      try {
        const res = await api(target.protocolPath);
        latest = res?.protocol || null;
      } catch {}
      if (state.detail !== d) return;
      if (latest) {
        mergeProtocols(d, latest);
        form.dataset.revision = String(latest.revision);
        patchProtocol(d);
      }
      overrideStatus(
        `并发冲突：Thread ${target.threadId} 的协议已被他人更新（revision ${latest?.revision ?? "?"}）。本地输入已保留，请核对最新状态与参与者后决定是否重新提交。`,
        "warn"
      );
      return;
    }
    if (err.status === 403) {
      overrideStatus("当前会话无权执行人工干预（需要 PM/审批权限）。", "error");
      return;
    }
    if (err.status === 502) {
      d.offline = true;
      overrideStatus("daemon 离线，提交未生效；本地输入已保留，恢复后可重试。", "warn");
      return;
    }
    overrideStatus(`提交失败：${errMessage(err)}`, "error");
  }
}

function addParticipantRow() {
  const rows = document.querySelector('#protocol-override-form .proto-participant-rows');
  if (!rows) return;
  const row = document.createElement("div");
  row.className = "proto-participant-row";
  row.dataset.role = "protocol-participant";
  row.innerHTML = `
    <input class="input" name="participant-member" value="" list="protocol-member-list" placeholder="成员 id" autocomplete="off">
    <input class="input" name="participant-role" value="" placeholder="角色" autocomplete="off">
    <button type="button" class="btn btn-ghost icon-btn danger-text" data-action="protocol-participant-remove" title="移除参与者">${icon("trash")}</button>`;
  rows.append(row);
  row.querySelector('[name="participant-member"]')?.focus();
}

/* ---------- team memory tab (MEMORY.md + memories + gc) ---------- */

let memorySearchTimer = null;

function memoryQueryString(d) {
  const params = new URLSearchParams();
  params.set("limit", "100");
  if (d.memoryQuery) params.set("q", d.memoryQuery);
  params.set("status", d.memoryStatus === "candidate" || d.memoryStatus === "active" ? d.memoryStatus : "all");
  return params.toString();
}

async function loadDetailMemory(d, { silent = false } = {}) {
  if (!d || state.detail !== d) return;
  d.memoryLoading = true;
  d.memoryError = "";
  if (!silent) patchMemory(d);
  const base = `/api/projects/${encodePathPart(d.id)}`;
  const soften = (err) => {
    if (err.status === 404) return null;
    throw err;
  };
  try {
    const [skeleton, list] = await Promise.all([
      api(`${base}/memory/skeleton`).catch(soften),
      api(`${base}/memories?${memoryQueryString(d)}`).catch(soften),
    ]);
    if (state.detail !== d) return;
    if (!skeleton && !list) {
      d.memoryAvailable = false;
    } else {
      d.memoryAvailable = true;
      if (skeleton) d.memorySkeleton = skeleton;
      if (list) {
        d.memoryItems = Array.isArray(list.memories) ? list.memories : [];
        d.memoryStats = list.stats || d.memoryStats;
      }
    }
    d.memoryLoaded = true;
  } catch (err) {
    if (state.detail !== d) return;
    d.memoryError = err.status === 401 ? "" : errMessage(err);
    d.memoryLoaded = true;
  } finally {
    if (state.detail === d) {
      d.memoryLoading = false;
      patchMemory(d);
    }
  }
}

function ensureMemoryLoaded(d, { force = false } = {}) {
  if (!d) return;
  if (force || !d.memoryLoaded) loadDetailMemory(d);
}

function patchMemory(d) {
  const el = document.getElementById("memory-inner");
  if (!el) return;
  const active = document.activeElement;
  const keep = el.contains(active) && active?.matches?.('[data-role="memory-search"]')
    ? { start: active.selectionStart, end: active.selectionEnd }
    : null;
  el.innerHTML = renderMemoryInner(d);
  if (!keep) return;
  const input = el.querySelector('[data-role="memory-search"]');
  if (!input) return;
  input.focus();
  const len = input.value.length;
  input.setSelectionRange(Math.min(keep.start ?? len, len), Math.min(keep.end ?? len, len));
}

async function curateMemory(id, action, btn) {
  const d = state.detail;
  if (!d || !id) return;
  if (btn) btn.disabled = true;
  try {
    await api(`/api/projects/${encodePathPart(d.id)}/memories/${encodePathPart(id)}/curate`, {
      method: "POST",
      body: { action },
    });
    toast(action === "approve" ? "已批准，规则立即生效" : "已拒绝并退出注入集合", "info");
    await loadDetailMemory(d, { silent: true });
    refreshSnapshot(d, { silent: true });
  } catch (err) {
    if (err.status !== 401) toast(`记忆审核失败：${errMessage(err)}`, "error");
  } finally {
    if (btn) btn.disabled = false;
  }
}

async function initMemorySkeleton(d) {
  if (!d) return;
  try {
    await api(`/api/projects/${encodePathPart(d.id)}/memory/skeleton/init`, {
      method: "POST",
      body: { project_name: d.project?.name || d.id },
    });
    toast("已生成 MEMORY.md 标准骨架", "info");
    await loadDetailMemory(d, { silent: true });
  } catch (err) {
    if (err.status !== 401) toast(`初始化失败：${errMessage(err)}`, "error");
  }
}

async function runMemoryGc(dry) {
  const d = state.detail;
  if (!d) return;
  if (!dry) {
    const ok = await confirmDialog({
      title: "执行 orch gc",
      desc: "将按保留策略清理历史 Run、脚本日志与数据库行，真实删除不可恢复。",
      confirmLabel: "执行 GC",
      danger: true,
    });
    if (!ok) return;
  }
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/gc`, {
      method: "POST",
      body: { dry_run: dry === true },
    });
    d.memoryGc = res;
    toast(dry ? "已生成清理预览" : "GC 执行完成", "info");
    patchMemory(d);
    if (!dry) refreshSnapshot(d, { silent: true });
  } catch (err) {
    if (err.status !== 401) toast(`GC 失败：${errMessage(err)}`, "error");
  }
}

function openMemoryFullscreen() {
  const d = state.detail;
  const content = d?.memorySkeleton?.content;
  if (!content) return;
  const win = window.open("", "_blank");
  if (!win) {
    toast("浏览器拦截了新窗口，请允许弹窗后重试", "warn");
    return;
  }
  win.opener = null;
  win.document.write(`<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>MEMORY.md · ${esc(d.project?.name || d.id)}</title>
<style>:root{color-scheme:dark}body{margin:0;background:#171a21;color:#d7dbe3}
pre{max-width:960px;margin:0 auto;padding:28px 22px 80px;white-space:pre-wrap;word-break:break-word;font:14px/1.7 ui-monospace,"Cascadia Code",Consolas,monospace}</style>
</head><body><pre>${esc(content)}</pre></body></html>`);
  win.document.close();
}

function patchMessages(d) {
  const msgEl = document.getElementById("messages-inner");
  if (msgEl) {
    const nearBottom = msgEl.scrollHeight - msgEl.scrollTop - msgEl.clientHeight < 120;
    patchMarkup(msgEl, d.snapshot
      ? renderMessages(d.snapshot, { thread: d.msgThread || "all" })
      : d.offline
      ? offlineNote("消息不可用（daemon 离线）")
      : renderMessages(null));
    if (nearBottom || !msgEl.dataset.touched) {
      msgEl.scrollTop = msgEl.scrollHeight;
      msgEl.dataset.touched = "1";
    }
  }
  patchMarkup(document.getElementById("channels-inner"), d.snapshot ? renderChannelList(d.snapshot, d.msgThread || "all") : "");
  const mobile = document.getElementById("msg-mobile-slot");
  patchMarkup(mobile, d.snapshot ? renderChannelMobile(d.snapshot, d.msgThread || "all") : "");
  const select = mobile?.querySelector("select");
  if (select && select.value !== (d.msgThread || "all")) select.value = d.msgThread || "all";
  refreshComposeOptions(d);
}

function paintSnapshotSections(d) {
  if (state.detail !== d) return;
  patchHero(d);
  patchActiveRun(d);
  patchTabs(d);
  paintOfflineBanner(d);
  const tab = normalizeTab(d.tab || state.route.tab);
  if (tab === "overview") patchMembers(d);
  else if (tab === "jobs") patchJobs(d);
  else if (tab === "protocol") patchProtocol(d);
  else if (tab === "messages") patchMessages(d);
  else if (tab === "approvals") paintProjectApprovals(d);
  else if (tab === "merge") paintMerge(d);
  else if (tab === "watchers") paintWatchers(d);
  refreshComposeOptions(d);
}

function paintMerge(d) {
  if (state.detail !== d) return;
  const el = document.getElementById("merge-inner");
  if (!el) return;
  patchMarkup(el, renderMergeInner({
    snap: d.snapshot,
    offline: d.offline === true,
    busy: d.mergeBusy || "",
  }));
}

async function mergeAction(d, id, action) {
  if (!d || !id) return;
  d.mergeBusy = String(id);
  paintMerge(d);
  try {
    await api(`/api/projects/${encodePathPart(d.id)}/merge-queue/${encodeURIComponent(id)}/${action}`, {
      method: "POST",
      body: action === "cancel" ? { note: "cancelled from web" } : {},
    });
    toast(action === "retry" ? "已重新入队" : "已取消合入", "info");
  } catch (err) {
    toast(`${action === "retry" ? "重试" : "取消失败"}：${errMessage(err)}`, "error");
  } finally {
    d.mergeBusy = "";
    await loadDetailSnapshot(d);
    paintMerge(d);
  }
}

function paintReportReader(d) {
  const dd = d || state.detail;
  const reader = document.getElementById("report-reader");
  if (reader) reader.innerHTML = renderReportReader(dd?.reportInline || null);
  const tree = document.getElementById("reports-tree-inner");
  if (tree && dd) tree.innerHTML = renderReportTree(dd, dd.reportQuery);
}

/* ---------- watchers: 脚本与自愈 ---------- */

const SCRIPT_ERROR_TEXT = {
  script_circuit_open: "脚本已熔断，请先重置熔断",
  script_disabled: "脚本已禁用",
  script_concurrency_limit: "并发已达上限",
  script_spawn_failed: "进程启动失败",
  script_not_found: "脚本不存在",
  script_exists: "脚本 ID 已存在",
  script_limit_reached: "脚本数量已达上限",
  invalid_script: "脚本配置无效",
};

function scriptErrText(err) {
  const code = err?.data?.error || err?.code || "";
  const text = SCRIPT_ERROR_TEXT[code];
  const detail = err?.data?.detail;
  return text ? `${text}${detail ? `（${detail}）` : ""}` : errMessage(err);
}

function watcherState(d) {
  if (!d.watchers) {
    d.watchers = {
      loaded: false,
      loading: false,
      error: "",
      unavailable: false,
      policy: null,
      summary: null,
      membersOverride: [],
      states: [],
      events: [],
      filter: "all",
      open: new Set(),
      scripts: null,
      scriptsSummary: null,
      dir: "",
      templates: null,
      templatesOpen: false,
      templatesLoading: false,
      busy: "",
      deepLinked: false,
    };
  }
  return d.watchers;
}

function paintWatchers(d) {
  if (state.detail !== d) return;
  const el = document.getElementById("watchers-inner");
  if (!el) return;
  patchMarkup(el, renderWatchersInner({ w: d.watchers || {}, snap: d.snapshot || null, offline: d.offline === true }));
  const watchers = watcherCounts(d.snapshot);
  const count = document.getElementById("tab-count-watchers");
  if (count) count.textContent = String(watchers.running);
  const dot = document.getElementById("tab-watchers-dot");
  if (dot) dot.hidden = watchers.tripped <= 0;
}

async function ensureWatchersLoaded(d, { force = false } = {}) {
  const w = watcherState(d);
  if (w.loading) return;
  if (w.loaded && !force) return;
  await loadWatchers(d);
}

async function loadWatchers(d, { silent = true } = {}) {
  const w = watcherState(d);
  if (state.detail !== d || w.loading) return;
  w.loading = true;
  w.error = "";
  if (!silent) paintWatchers(d);
  const base = `/api/projects/${encodePathPart(d.id)}`;
  const [cfg, st, ev, scripts] = await Promise.allSettled([
    api(`${base}/recovery/config`),
    api(`${base}/recovery/state?state=all`),
    api(`${base}/recovery/events?limit=50`),
    api(`${base}/scripts`),
  ]);
  if (state.detail !== d) return;
  w.loading = false;
  let failed = null;
  if (cfg.status === "fulfilled") {
    w.policy = cfg.value?.policy || null;
    w.summary = cfg.value?.summary || null;
    w.membersOverride = Array.isArray(cfg.value?.members_override) ? cfg.value.members_override : [];
  } else {
    failed = failed || cfg.reason;
  }
  if (st.status === "fulfilled") w.states = Array.isArray(st.value?.states) ? st.value.states : [];
  else failed = failed || st.reason;
  if (ev.status === "fulfilled") w.events = Array.isArray(ev.value?.events) ? ev.value.events : [];
  else failed = failed || ev.reason;
  if (scripts.status === "fulfilled") {
    w.scripts = Array.isArray(scripts.value?.scripts) ? scripts.value.scripts : [];
    w.scriptsSummary = scripts.value?.summary || null;
    w.dir = scripts.value?.dir || "";
  } else {
    failed = failed || scripts.reason;
  }
  if (failed) {
    const status = failed?.status;
    if (status === 502 || status === 401) {
      w.unavailable = true;
    } else {
      w.error = `自愈接口不可用：${errMessage(failed)}`;
    }
  } else {
    w.unavailable = false;
    w.loaded = true;
  }
  if (state.detail !== d) return;
  paintWatchers(d);
  maybeOpenDeepLinkLog(d);
  if (failed && !silent && !w.unavailable) toast(`自愈数据加载失败：${errMessage(failed)}`, "error");
}

function maybeOpenDeepLinkLog(d) {
  const w = watcherState(d);
  if (!d.watchersDeepLink || w.deepLinked) return;
  const id = d.watchersDeepLink;
  d.watchersDeepLink = "";
  w.deepLinked = true;
  if (!w.loaded || !Array.isArray(w.scripts)) return;
  if (w.scripts.some((s) => s.id === id)) openScriptLog(d, id);
  else toast(`未找到脚本 ${id}`, "warn");
}

let watchersTimer = null;
function scheduleWatchersRefresh() {
  clearTimeout(watchersTimer);
  watchersTimer = setTimeout(() => {
    const d = state.detail;
    if (!d || state.route.name !== "detail") return;
    if (normalizeTab(d.tab) !== "watchers") return;
    loadWatchers(d, { silent: true });
  }, 200);
}

async function toggleRecoveryEnabled(d, enabled) {
  const w = watcherState(d);
  if (w.busy) return;
  w.busy = "global";
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/recovery/config`, {
      method: "PUT",
      body: { enabled },
    });
    w.policy = res?.policy || w.policy;
    w.busy = "";
    paintWatchers(d);
    toast(enabled ? "自愈已启用" : "自愈已停用", "ok");
    loadWatchers(d);
  } catch (err) {
    w.busy = "";
    paintWatchers(d);
    toast(`切换失败：${errMessage(err)}`, "error");
  }
}

async function toggleRecoveryMember(d, memberId) {
  if (!memberId) return;
  const w = watcherState(d);
  const disabled = new Set(w.policy?.disabled_members || w.membersOverride || []);
  const enabled = disabled.has(memberId);
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/recovery/members/${encodePathPart(memberId)}/toggle`, {
      method: "POST",
      body: { enabled },
    });
    w.membersOverride = Array.isArray(res?.disabled_members) ? res.disabled_members : w.membersOverride;
    if (w.policy) w.policy = { ...w.policy, disabled_members: w.membersOverride };
    paintWatchers(d);
    toast(enabled ? `已恢复 ${memberId} 的自愈` : `已暂停 ${memberId} 的自愈`, "ok");
  } catch (err) {
    toast(`切换失败：${errMessage(err)}`, "error");
  }
}

async function resetAllWatchers(d) {
  const sure = await confirmDialog({
    title: "重置全部熔断",
    desc: "将清除所有自愈熔断状态，并重置处于熔断的伴生脚本。",
    confirmLabel: "重置熔断",
    danger: true,
  });
  if (!sure) return;
  const w = watcherState(d);
  const base = `/api/projects/${encodePathPart(d.id)}`;
  try {
    await api(`${base}/recovery/reset`, { method: "POST", body: { all: true } });
    const circuits = (Array.isArray(w.scripts) ? w.scripts : []).filter((s) => s && s.circuit_open);
    for (const s of circuits) {
      await api(`${base}/scripts/${encodePathPart(s.id)}/reset`, { method: "POST", body: {} }).catch(() => {});
    }
    toast("已重置熔断", "ok");
    loadWatchers(d);
  } catch (err) {
    toast(`重置失败：${errMessage(err)}`, "error");
  }
}

async function resetWatcherRow(d, jobId, memberId) {
  const body = {};
  if (jobId) body.job_id = jobId;
  if (memberId) body.member_id = memberId;
  if (!body.job_id && !body.member_id) return;
  try {
    await api(`/api/projects/${encodePathPart(d.id)}/recovery/reset`, { method: "POST", body });
    toast("已重置该熔断", "ok");
    loadWatchers(d);
  } catch (err) {
    toast(`重置失败：${errMessage(err)}`, "error");
  }
}

function setWatcherFilter(d, filter) {
  watcherState(d).filter = filter;
  paintWatchers(d);
}

function toggleEventTail(d, eventId) {
  const w = watcherState(d);
  if (w.open.has(eventId)) w.open.delete(eventId);
  else w.open.add(eventId);
  paintWatchers(d);
}

/* ---------- 自愈规则 modal ---------- */

function rulesModalMount() {
  return document.getElementById("recovery-rules-mount");
}

function openRecoveryRules(d) {
  const w = watcherState(d);
  if (!w.policy) return;
  const p = w.policy;
  d.rulesModal = {
    values: {
      debounce_sec: p.debounce_sec,
      grace_after_ack_sec: p.grace_after_ack_sec,
      unknown_grace_sec: p.unknown_grace_sec,
      tail_lines: p.tail_lines,
      max_attempts_per_job: p.max_attempts_per_job,
      backoff: (Array.isArray(p.backoff_sec) ? p.backoff_sec : []).join(","),
      transient_prompt: p.transient_prompt || "",
      on_circuit_open: p.on_circuit_open || "notify",
      extra_rules: (Array.isArray(p.extra_rules) ? p.extra_rules : []).map((r) => ({
        id: r.id,
        category: r.category,
        pattern: r.pattern,
        prompt: r.prompt || "",
        backoff_sec: r.backoff_sec ?? "",
      })),
    },
    error: "",
    saving: false,
  };
  let mount = rulesModalMount();
  if (!mount) {
    mount = document.createElement("div");
    mount.id = "recovery-rules-mount";
    mount.addEventListener("click", (e) => {
      if (e.target?.id === "recovery-rules-modal") closeRecoveryRules();
    });
    document.body.appendChild(mount);
  }
  paintRecoveryRulesModal(d);
}

function paintRecoveryRulesModal(d) {
  const mount = rulesModalMount();
  if (!mount || !d?.rulesModal) return;
  mount.innerHTML = renderRecoveryRulesModal({
    values: d.rulesModal.values,
    error: d.rulesModal.error,
    saving: d.rulesModal.saving,
  });
}

function closeRecoveryRules() {
  rulesModalMount()?.remove();
  if (state.detail) state.detail.rulesModal = null;
}

function addExtraRule() {
  const list = document.getElementById("rule-list");
  if (!list) return;
  if (list.querySelectorAll(".rule-row").length >= 16) {
    toast("最多 16 条自定义规则", "warn");
    return;
  }
  document.getElementById("rule-empty")?.remove();
  list.insertAdjacentHTML("beforeend", extraRuleRow());
  list.querySelector('.rule-row:last-child [data-rule-field="id"]')?.focus();
}

function collectExtraRules(form) {
  const rows = [...form.querySelectorAll("#rule-list .rule-row")];
  const out = [];
  rows.forEach((row, idx) => {
    const get = (field) => String(row.querySelector(`[data-rule-field="${CSS.escape(field)}"]`)?.value ?? "").trim();
    const id = get("id");
    const pattern = get("pattern");
    if (!id && !pattern) return;
    const rule = { id, category: get("category") || "transient_error", pattern };
    const prompt = get("prompt");
    if (prompt) rule.prompt = prompt;
    const backoff = get("backoff_sec");
    if (backoff) {
      const n = Number(backoff);
      if (!Number.isInteger(n) || n < 1 || n > 3600) throw new Error(`规则 ${idx + 1} 的退避秒需为 1–3600 的整数`);
      rule.backoff_sec = n;
    }
    try {
      new RegExp(pattern, "i");
    } catch (err) {
      throw new Error(`规则 ${idx + 1} 正则无效：${err.message}`);
    }
    out.push(rule);
  });
  return out;
}

async function submitRecoveryRules(form) {
  const d = state.detail;
  if (!d?.rulesModal) return;
  const m = d.rulesModal;
  const fd = new FormData(form);
  const fail = (message) => {
    m.error = message;
    m.saving = false;
    paintRecoveryRulesModal(d);
  };
  const num = (name) => Number(String(fd.get(name) ?? "").trim());
  const backoff = String(fd.get("backoff") || "")
    .split(",")
    .map((x) => Number(x.trim()))
    .filter((n) => Number.isFinite(n) && n > 0);
  if (!backoff.length) return fail("退避序列至少需要一个正整数");
  let extraRules;
  try {
    extraRules = collectExtraRules(form);
  } catch (err) {
    return fail(err.message);
  }
  const body = {
    debounce_sec: num("debounce_sec"),
    grace_after_ack_sec: num("grace_after_ack_sec"),
    unknown_grace_sec: num("unknown_grace_sec"),
    tail_lines: num("tail_lines"),
    max_attempts_per_job: num("max_attempts_per_job"),
    backoff_sec: backoff,
    transient_prompt: String(fd.get("transient_prompt") || "").trim(),
    on_circuit_open: String(fd.get("on_circuit_open") || "notify"),
    extra_rules: extraRules,
  };
  m.error = "";
  m.saving = true;
  paintRecoveryRulesModal(d);
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/recovery/config`, { method: "PUT", body });
    const w = watcherState(d);
    w.policy = res?.policy || w.policy;
    closeRecoveryRules();
    toast("自愈规则已保存", "ok");
    loadWatchers(d);
  } catch (err) {
    fail(err?.data?.detail ? `保存失败：${err.data.detail}` : `保存失败：${errMessage(err)}`);
  }
}

/* ---------- 脚本编辑器 modal ---------- */

function scriptEditorMount() {
  return document.getElementById("script-editor-mount");
}

function editorValuesFromTemplate(t) {
  const dft = t?.defaults || {};
  return {
    name: t?.name || "",
    entry: t?.default_entry || "",
    mode: dft.mode || t?.mode || "daemon",
    interval_sec: dft.interval_sec ?? 60,
    timeout_sec: dft.timeout_sec ?? 0,
    restart_policy: dft.restart_policy || "on-failure",
    backoff: (Array.isArray(dft.backoff_sec) ? dft.backoff_sec : [5, 15, 30, 60]).join(","),
    cooldown_sec: dft.cooldown_sec ?? 15,
    max_restarts: dft.max_restarts ?? 5,
    max_triggers: dft.max_triggers ?? 20,
    auto_start: dft.auto_start === true,
  };
}

function editorValuesFromScript(s) {
  return {
    name: s?.name || "",
    entry: s?.entry || "",
    mode: s?.mode || "daemon",
    interval_sec: s?.interval_sec ?? 60,
    timeout_sec: s?.timeout_sec ?? 0,
    restart_policy: s?.restart_policy || "on-failure",
    backoff: (Array.isArray(s?.backoff_sec) ? s.backoff_sec : [5, 15, 30, 60]).join(","),
    cooldown_sec: s?.cooldown_sec ?? 15,
    max_restarts: s?.max_restarts ?? 5,
    max_triggers: s?.max_triggers ?? 20,
    auto_start: s?.auto_start === true || s?.auto_start === 1,
  };
}

function openScriptEditor(d, opts = {}) {
  const mode = opts.mode === "edit" ? "edit" : "create";
  const editor = { mode, id: opts.id || "", templateId: opts.template?.id || "", error: "", saving: false };
  if (mode === "edit") {
    editor.values = editorValuesFromScript(opts.script || {});
    editor.source = opts.source ?? "";
  } else if (opts.template) {
    editor.values = editorValuesFromTemplate(opts.template);
    editor.source = opts.template.source || "";
  } else {
    editor.values = editorValuesFromTemplate(null);
    editor.values.name = "";
    editor.values.entry = "";
    editor.source = DEFAULT_SCRIPT_SOURCE;
  }
  d.scriptEditor = editor;
  let mount = scriptEditorMount();
  if (!mount) {
    mount = document.createElement("div");
    mount.id = "script-editor-mount";
    mount.addEventListener("click", (e) => {
      if (e.target?.id === "script-editor-modal") closeScriptEditor();
    });
    document.body.appendChild(mount);
  }
  paintScriptEditor(d);
}

function paintScriptEditor(d) {
  const mount = scriptEditorMount();
  if (!mount || !d?.scriptEditor) return;
  mount.innerHTML = renderScriptEditorModal({
    editor: d.scriptEditor,
    error: d.scriptEditor.error,
    saving: d.scriptEditor.saving,
  });
}

function closeScriptEditor() {
  scriptEditorMount()?.remove();
  if (state.detail) state.detail.scriptEditor = null;
}

async function loadScriptSource(d, id) {
  const res = await api(`/api/projects/${encodePathPart(d.id)}/scripts/${encodePathPart(id)}?include_source=1`);
  return { script: res?.script || null, source: typeof res?.source === "string" ? res.source : "" };
}

async function editScript(d, id) {
  const w = watcherState(d);
  const script = (w.scripts || []).find((s) => s.id === id) || null;
  try {
    const detail = await loadScriptSource(d, id);
    openScriptEditor(d, { mode: "edit", id, script: { ...(script || {}), ...(detail.script || {}) }, source: detail.source });
  } catch (err) {
    toast(`读取脚本失败：${scriptErrText(err)}`, "error");
  }
}

async function submitScriptEditor(form) {
  const d = state.detail;
  if (!d?.scriptEditor) return;
  const e = d.scriptEditor;
  const fd = new FormData(form);
  const fail = (message) => {
    e.error = message;
    e.saving = false;
    paintScriptEditor(d);
  };
  const id = e.mode === "edit" ? e.id : String(fd.get("id") || "").trim();
  const name = String(fd.get("name") || "").trim();
  const entry = String(fd.get("entry") || "").trim();
  const source = String(fd.get("source") ?? "");
  const mode = String(fd.get("mode") || "daemon");
  if (!id) return fail("脚本 ID 必填（小写字母/数字/-/_）");
  if (!entry) return fail("入口文件必填");
  if (!source.trim()) return fail("脚本源码不能为空");
  const backoff = String(fd.get("backoff") || "")
    .split(",")
    .map((x) => Number(x.trim()))
    .filter((n) => Number.isFinite(n) && n > 0);
  if (!backoff.length) return fail("退避序列至少需要一个正整数");
  const body = {
    name,
    entry,
    mode,
    source,
    interval_sec: Number(fd.get("interval_sec") ?? 60),
    timeout_sec: mode === "daemon" ? 0 : Number(fd.get("timeout_sec") ?? 0),
    restart_policy: String(fd.get("restart_policy") || "on-failure"),
    backoff_sec: backoff,
    cooldown_sec: Number(fd.get("cooldown_sec") ?? 15),
    max_restarts: Number(fd.get("max_restarts") ?? 5),
    max_triggers: Number(fd.get("max_triggers") ?? 20),
    auto_start: fd.get("auto_start") != null,
  };
  e.error = "";
  e.saving = true;
  paintScriptEditor(d);
  const base = `/api/projects/${encodePathPart(d.id)}/scripts`;
  try {
    if (e.mode === "edit") {
      body.restart_if_running = true;
      await api(`${base}/${encodePathPart(id)}`, { method: "PATCH", body });
      toast("脚本已更新", "ok");
    } else {
      body.id = id;
      if (e.templateId) body.template_id = e.templateId;
      await api(base, { method: "POST", body });
      toast("脚本已创建", "ok");
    }
    closeScriptEditor();
    loadWatchers(d);
  } catch (err) {
    fail(`保存失败：${scriptErrText(err)}`);
  }
}

/* ---------- 脚本操作 ---------- */

async function scriptAction(d, id, action) {
  if (!id) return;
  const w = watcherState(d);
  if (w.busy) return;
  w.busy = `${id}:${action}`;
  paintWatchers(d);
  const base = `/api/projects/${encodePathPart(d.id)}/scripts/${encodePathPart(id)}`;
  const labels = { start: "启动", stop: "停止", restart: "重启", reset: "重置熔断" };
  try {
    if (action === "start") await api(`${base}/start`, { method: "POST" });
    else if (action === "stop") await api(`${base}/stop`, { method: "POST" });
    else if (action === "restart") await api(`${base}/restart`, { method: "POST" });
    else if (action === "reset") await api(`${base}/reset`, { method: "POST", body: {} });
    w.busy = "";
    toast(`脚本已${labels[action] || "执行"}`, "ok");
    loadWatchers(d);
  } catch (err) {
    w.busy = "";
    paintWatchers(d);
    toast(`${labels[action] || "操作"}失败：${scriptErrText(err)}`, "error");
  }
}

async function deleteScript(d, id) {
  if (!id) return;
  const choice = await choiceDialog({
    title: `删除脚本 ${id}`,
    desc: "仅移除脚本记录，或同时删除 .agent-bus/scripts/ 下的脚本文件。",
    choices: [
      { label: "仅移除记录", value: "keep", kind: "primary" },
      { label: "同时删除脚本文件", value: "file", kind: "danger" },
    ],
    cancelValue: null,
  });
  if (!choice) return;
  try {
    await api(
      `/api/projects/${encodePathPart(d.id)}/scripts/${encodePathPart(id)}${choice === "file" ? "?delete_file=1" : ""}`,
      { method: "DELETE" }
    );
    toast("脚本已删除", "ok");
    closeScriptLog({ silent: true });
    loadWatchers(d);
  } catch (err) {
    toast(`删除失败：${scriptErrText(err)}`, "error");
  }
}

async function reloadScripts(d) {
  const w = watcherState(d);
  if (w.busy) return;
  w.busy = "reload";
  paintWatchers(d);
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/scripts/reload`, { method: "POST", body: {} });
    const errors = Array.isArray(res?.errors) ? res.errors.length : 0;
    toast(`已重载 ${res?.loaded ?? ""} 个脚本${errors ? `，${errors} 个错误` : ""}`, errors ? "warn" : "ok");
    w.busy = "";
    loadWatchers(d);
  } catch (err) {
    w.busy = "";
    paintWatchers(d);
    toast(`重载失败：${scriptErrText(err)}`, "error");
  }
}

async function toggleScriptTemplates(d) {
  const w = watcherState(d);
  w.templatesOpen = !w.templatesOpen;
  paintWatchers(d);
  if (w.templatesOpen && !Array.isArray(w.templates)) {
    w.templatesLoading = true;
    paintWatchers(d);
    try {
      const res = await api(`/api/projects/${encodePathPart(d.id)}/scripts/templates`);
      w.templates = Array.isArray(res?.templates) ? res.templates : [];
    } catch (err) {
      w.templates = [];
      toast(`模板加载失败：${errMessage(err)}`, "warn");
    }
    w.templatesLoading = false;
    paintWatchers(d);
  }
}

function openScriptFromTemplate(d, templateId) {
  const w = watcherState(d);
  const template = (w.templates || []).find((t) => t.id === templateId);
  if (!template) return;
  openScriptEditor(d, { mode: "create", id: templateId, template });
}

/* ---------- 脚本实时日志抽屉 ---------- */

let scriptLogTimer = null;

function paintScriptLogDrawer() {
  const d = state.detail;
  const log = d?.scriptLog;
  const mount = document.getElementById("script-log-mount");
  if (!log) {
    if (scriptLogTimer) {
      clearInterval(scriptLogTimer);
      scriptLogTimer = null;
    }
    mount?.remove();
    if (!state.approvalsDrawer && !state.detail?.report && !state.detail?.terminal) {
      document.body.classList.remove("drawer-open");
    }
    return;
  }
  let root = mount;
  if (!root) {
    root = document.createElement("div");
    root.id = "script-log-mount";
    document.body.appendChild(root);
  }
  const script = log.script || (d.watchers?.scripts || []).find((s) => s.id === log.id) || null;
  root.innerHTML = renderScriptLogDrawer({ log, script });
  document.body.classList.add("drawer-open");
  const pre = document.getElementById("script-log-pre");
  if (pre && log.autoscroll !== false) pre.scrollTop = pre.scrollHeight;
}

async function fetchScriptLog(d, { initial }) {
  const log = d?.scriptLog;
  if (!log) return;
  const base = `/api/projects/${encodePathPart(d.id)}/scripts/${encodePathPart(log.id)}/logs`;
  const url = initial ? `${base}?lines=200` : `${base}?since_seq=${encodeURIComponent(log.latest_seq || 0)}&lines=400`;
  try {
    const res = await api(url);
    if (state.detail !== d || d.scriptLog !== log) return;
    const lines = Array.isArray(res?.lines) ? res.lines : [];
    if (initial) log.lines = lines;
    else if (lines.length) log.lines = log.lines.concat(lines).slice(-2000);
    log.latest_seq = Number(res?.latest_seq ?? log.latest_seq ?? 0);
    log.error = "";
    log.loading = false;
    paintScriptLogDrawer();
  } catch (err) {
    if (state.detail !== d || d.scriptLog !== log) return;
    log.loading = false;
    log.error = err?.status === 502 ? "daemon 离线，日志暂不可用" : `日志读取失败：${errMessage(err)}`;
    paintScriptLogDrawer();
    if (initial) toast(log.error, "error");
  }
}

function openScriptLog(d, id) {
  if (!d || !id) return;
  if (d.report || d.terminal) {
    d.report = null;
    d.terminal = null;
    paintDrawer(null);
  }
  if (state.approvalsDrawer) closeApprovalsDrawer();
  const w = watcherState(d);
  const script = (w.scripts || []).find((s) => s.id === id) || null;
  d.scriptLog = { id, script, lines: [], latest_seq: 0, loading: true, error: "", autoscroll: true };
  paintScriptLogDrawer();
  void fetchScriptLog(d, { initial: true });
  if (scriptLogTimer) clearInterval(scriptLogTimer);
  scriptLogTimer = setInterval(() => {
    const dd = state.detail;
    if (!dd || !dd.scriptLog) {
      clearInterval(scriptLogTimer);
      scriptLogTimer = null;
      return;
    }
    if (state.route.name !== "detail") return;
    void fetchScriptLog(dd, { initial: false });
  }, 1500);
}

function closeScriptLog() {
  if (scriptLogTimer) {
    clearInterval(scriptLogTimer);
    scriptLogTimer = null;
  }
  if (state.detail) state.detail.scriptLog = null;
  document.getElementById("script-log-mount")?.remove();
  if (!state.approvalsDrawer && !state.detail?.report && !state.detail?.terminal) {
    document.body.classList.remove("drawer-open");
  }
}

async function copyScriptLogs() {
  const log = state.detail?.scriptLog;
  if (!log) return;
  const text = (Array.isArray(log.lines) ? log.lines : []).map((line) => String(line?.text ?? "")).join("\n");
  await copyToClipboard(text, "脚本日志");
}



function applyTeamFieldErrors(d) {
  const root = document.getElementById("team-inner");
  if (!root) return;
  $$(".invalid", root).forEach((el) => el.classList.remove("invalid"));
  $$(".field-error", root).forEach((el) => el.remove());
  const errors = Array.isArray(d.teamErrors) ? d.teamErrors : [];
  for (const err of errors) {
    const path = String(err?.path || "");
    if (!path) continue;
    const input = root.querySelector(`[data-path="${CSS.escape(path)}"]`);
    if (!input) continue;
    input.classList.add("invalid");
    const host = input.closest(".field") || input.closest(".check") || input.parentElement;
    if (host && !host.querySelector(".field-error")) {
      const tip = document.createElement("span");
      tip.className = "field-error";
      tip.textContent = String(err.message || "校验失败");
      host.appendChild(tip);
    }
  }
}

function paintTeam(d) {
  const el = document.getElementById("team-inner");
  if (!el) return;
  el.innerHTML = renderTeamEditor(d.team, d.teamErrors, {
    loading: d.teamLoading,
    saving: d.teamSaving,
    error: d.teamError,
  });
  d.teamBaseline = teamSignature(d);
  d.teamDirty = false;
  paintTeamDirtyBar(d);
  applyTeamFieldErrors(d);
  patchTabs(d);
}

function teamSignature(d) {
  if (!d?.team) return "";
  const rows = document.querySelectorAll("#team-rows .team-row");
  if (!rows.length) return JSON.stringify(d.team);
  return JSON.stringify(collectTeam(d));
}

function paintTeamDirtyBar(d) {
  const slot = document.getElementById("team-dirty-slot");
  if (!slot) return;
  slot.innerHTML = renderTeamDirtyBar(d);
}

function markTeamDirty(d) {
  if (!d?.team) return;
  const dirty = teamSignature(d) !== d.teamBaseline;
  if (dirty === d.teamDirty) return;
  d.teamDirty = dirty;
  paintTeamDirtyBar(d);
}

function discardTeam(d) {
  if (!d) return;
  d.teamErrors = [];
  d.teamError = "";
  paintTeam(d);
  toast("已放弃未保存的团队配置更改", "info");
}

async function guardTeamDirty(reason) {
  const d = state.detail;
  if (!d || !d.teamDirty) return true;
  const choice = await choiceDialog({
    title: "有未保存的团队配置",
    desc: `${reason}，是否先保存？`,
    choices: [
      { label: "保存并离开", value: "save", kind: "primary", autofocus: true },
      { label: "放弃更改", value: "discard", kind: "danger" },
      { label: "取消", value: "cancel", kind: "ghost" },
    ],
  });
  if (choice === "save") return saveTeam(null, { quiet: true });
  if (choice === "discard") {
    discardTeam(d);
    return true;
  }
  return false;
}

function paintDrawer(report) {
  const root = document.getElementById("drawer-root");
  if (!root) return;
  stopTerminalTimer();
  root.innerHTML = report ? renderReportDrawer(report) : "";
  document.body.classList.toggle("drawer-open", !!report);
  if (report) {
    root.querySelector('[data-action="close-report"]')?.focus();
  }
}

/* ---------- global approvals drawer ---------- */

async function openApprovalsDrawer() {
  if (!(await guardTeamDirty("打开全局审批抽屉"))) return;
  if (state.settings) closeSettings();
  if (state.detail) {
    state.detail.report = null;
    state.detail.terminal = null;
  }
  stopTerminalTimer();
  closeBottomMore();
  closeCardMenu();
  state.approvalsDrawer = true;
  paintApprovalsDrawer({ focus: true });
  refreshApprovals();
  loadApprovalAllowlists();
}

function closeApprovalsDrawer() {
  if (!state.approvalsDrawer) return;
  state.approvalsDrawer = false;
  const root = document.getElementById("drawer-root");
  if (root) root.innerHTML = "";
  document.body.classList.remove("drawer-open");
}

function paintApprovalsDrawer({ focus = false } = {}) {
  if (!state.approvalsDrawer) return;
  const root = document.getElementById("drawer-root");
  if (!root) return;
  patchMarkup(root, renderApprovalsDrawer({
    approvals: state.approvals,
    projects: state.projects,
    allowlist: state.approvalAllowlists,
  }));
  document.body.classList.add("drawer-open");
  if (focus) root.querySelector('[data-action="close-approvals"]')?.focus();
}

/* ---------- session allowlist panel ---------- */

let allowlistSeq = 0;

function approvalAllowlistTargets() {
  const ids = new Set();
  for (const a of state.approvals) if (a.project_id) ids.add(a.project_id);
  for (const p of state.projects) if (p.daemon?.online === true) ids.add(p.id);
  return [...ids].map((id) => {
    const p = state.projects.find((x) => x.id === id);
    return { project_id: id, project_name: p?.name || id };
  });
}

async function loadApprovalAllowlists() {
  const seq = ++allowlistSeq;
  const groups = approvalAllowlistTargets().map((t) => ({ ...t, loading: true, rules: [], error: "", offline: false }));
  state.approvalAllowlists = { groups, loading: true };
  if (state.approvalsDrawer) paintApprovalsDrawer();
  await Promise.all(
    groups.map(async (g) => {
      try {
        const res = await api(`/api/projects/${encodePathPart(g.project_id)}/approval/allowlist`);
        if (seq !== allowlistSeq) return;
        g.rules = Array.isArray(res.rules) ? res.rules : [];
      } catch (err) {
        if (err.status === 503 || err.code === "daemon_offline") g.offline = true;
        else if (err.status !== 401) g.error = errMessage(err);
      } finally {
        if (seq === allowlistSeq) g.loading = false;
      }
    })
  );
  if (seq !== allowlistSeq) return;
  state.approvalAllowlists = { groups, loading: false };
  if (state.approvalsDrawer) paintApprovalsDrawer();
}

let allowlistTimer = null;
function scheduleAllowlistRefresh() {
  if (!state.approvalsDrawer) return;
  clearTimeout(allowlistTimer);
  allowlistTimer = setTimeout(loadApprovalAllowlists, 500);
}

async function revokeAllowlist(el) {
  const projectId = el?.dataset?.project;
  const ruleId = el?.dataset?.id;
  if (!projectId || !ruleId || el.disabled) return;
  el.disabled = true;
  try {
    await api(`/api/projects/${encodePathPart(projectId)}/approval/allowlist/${encodePathPart(ruleId)}`, { method: "DELETE" });
    toast("已撤销该放行规则", "ok");
    await loadApprovalAllowlists();
  } catch (err) {
    toast(`撤销失败：${errMessage(err)}`, "error");
    el.disabled = false;
  }
}

async function clearAllowlists(el) {
  const groups = Array.isArray(state.approvalAllowlists?.groups) ? state.approvalAllowlists.groups : [];
  const targets = groups.filter((g) => Array.isArray(g.rules) && g.rules.length > 0);
  const total = targets.reduce((sum, g) => sum + g.rules.length, 0);
  if (!total) {
    toast("当前没有可清空的放行规则", "info");
    return;
  }
  const ok = await confirmDialog({
    title: "清空本会话放行规则",
    desc: `将删除 ${targets.length} 个项目的 ${total} 条本会话放行规则；已放行的审批不会回滚。`,
    confirmLabel: "全部清空",
    danger: true,
  });
  if (!ok) return;
  if (el) el.disabled = true;
  try {
    await Promise.all(
      targets.map((g) => api(`/api/projects/${encodePathPart(g.project_id)}/approval/allowlist`, { method: "DELETE" }))
    );
    toast(`已清空 ${total} 条放行规则`, "ok");
  } catch (err) {
    toast(`清空失败：${errMessage(err)}`, "error");
  } finally {
    await loadApprovalAllowlists();
    if (el) el.disabled = false;
  }
}

/* ---------- approval countdown ticker ---------- */

function tickApprovalCountdowns() {
  for (const el of document.querySelectorAll('[data-role="approval-countdown"]')) {
    const deadline = Number(el.dataset.deadline || 0);
    if (!deadline) continue;
    const remain = deadline - Date.now();
    if (remain > 0) {
      const total = Math.ceil(remain / 1000);
      el.textContent = `⏱ 剩余 ${String(Math.floor(total / 60)).padStart(2, "0")}:${String(total % 60).padStart(2, "0")}`;
      el.classList.remove("expired");
    } else {
      el.textContent = "将自动拒绝";
      el.classList.add("expired");
    }
  }
}

let countdownTimer = null;
function startApprovalTicker() {
  if (countdownTimer) return;
  countdownTimer = setInterval(tickApprovalCountdowns, 1000);
}


/* ---------- floating menus (project card / hero / member) ---------- */

let floatMenu = { key: "", trigger: null };

function closeFloatMenu({ restoreFocus = false } = {}) {
  const root = document.getElementById("float-menu-root");
  if (!root) {
    floatMenu = { key: "", trigger: null };
    return;
  }
  const trigger = floatMenu.trigger;
  root.remove();
  floatMenu = { key: "", trigger: null };
  if (trigger?.isConnected) {
    trigger.setAttribute("aria-expanded", "false");
    if (restoreFocus) trigger.focus();
  }
}

function closeCardMenu(opts) {
  closeFloatMenu(opts);
}

function openFloatMenu(trigger, { key = "", label = "更多操作", html = "" } = {}) {
  if (!trigger || !html) return;
  closeFloatMenu();
  const root = document.createElement("div");
  root.id = "float-menu-root";
  root.className = "card-menu-root";
  root.innerHTML = `<div class="menu" role="menu" aria-label="${esc(label)}">${html}</div>`;
  document.body.appendChild(root);
  const menu = root.firstElementChild;
  const rect = trigger.getBoundingClientRect();
  const width = menu.offsetWidth;
  const height = menu.offsetHeight;
  let left = Math.max(8, Math.min(rect.right - width, window.innerWidth - width - 8));
  let top = rect.bottom + 6;
  if (top + height > window.innerHeight - 8) top = Math.max(8, rect.top - height - 6);
  root.style.left = `${Math.round(left)}px`;
  root.style.top = `${Math.round(top)}px`;
  trigger.setAttribute("aria-expanded", "true");
  floatMenu = { key, trigger };
  menu.querySelector(".menu-item:not([disabled])")?.focus();
}

function openCardMenu(trigger) {
  const id = trigger?.dataset.id || "";
  const project = state.projects.find((p) => p.id === id);
  if (!project) return;
  openFloatMenu(trigger, {
    key: `project:${id}`,
    label: `${project.name || project.id} 更多操作`,
    html: `
      <button type="button" class="menu-item danger" role="menuitem" data-action="disband-project" data-id="${esc(project.id)}">${icon("ban")}解散团队</button>
      <button type="button" class="menu-item danger" role="menuitem" data-action="remove-project" data-id="${esc(project.id)}">${icon("trash")}移除托管</button>`,
  });
}

function openHeroMenu(trigger) {
  const d = state.detail;
  if (!d) return;
  const id = esc(d.id);
  openFloatMenu(trigger, {
    key: `hero:${d.id}`,
    label: "项目更多操作",
    html: `
      <button type="button" class="menu-item" role="menuitem" data-action="edit-group" data-id="${id}">${icon("folder")}编辑分组</button>
      <button type="button" class="menu-item danger" role="menuitem" data-action="disband-project" data-id="${id}">${icon("ban")}解散团队</button>
      <button type="button" class="menu-item danger" role="menuitem" data-action="remove-project" data-id="${id}">${icon("trash")}移除托管</button>`,
  });
}

function detailMember(memberId) {
  const members = Array.isArray(state.detail?.snapshot?.members) ? state.detail.snapshot.members : [];
  return members.find((m) => m.id === memberId) || null;
}

function openMemberMenu(trigger, memberId) {
  const d = state.detail;
  if (!d) return;
  const id = memberId || trigger?.dataset.member || "";
  const member = detailMember(id);
  if (!member) return;
  const title = memberTitle(member);
  openFloatMenu(trigger, {
    key: `member:${id}`,
    label: `${title} 操作`,
    html: renderMemberMenu(member, d.id, {
      approvalConfig: d.approvalConfig,
      offline: d.offline === true,
    }),
  });
}

/* ---------- bottom actionsheet ---------- */

function openBottomMore() {
  const sheet = document.getElementById("bottom-more");
  if (!sheet) return;
  sheet.hidden = false;
  sheet.querySelector('.menu-item:not([disabled])')?.focus();
}

function closeBottomMore() {
  const sheet = document.getElementById("bottom-more");
  if (sheet && !sheet.hidden) sheet.hidden = true;
}

function handleDetailTab(el, e) {
  const tab = DETAIL_TABS.includes(el?.dataset.tab) ? el.dataset.tab : "overview";
  closeBottomMore();
  closeCardMenu();
  if (state.approvalsDrawer) closeApprovalsDrawer();
  if (state.settings) closeSettings();
  if (state.detail?.report || state.detail?.terminal) {
    state.detail.report = null;
    state.detail.terminal = null;
    paintDrawer(null);
  }
  closeScriptLog();
  closeScriptEditor();
  closeRecoveryRules();
  const id = state.detail?.id;
  if (!id) {
    location.hash = el?.getAttribute("href") || "#/";
    return;
  }
  e.preventDefault();
  setDetailTab(tab);
}

/* ---------- settings drawer (remote & push) ---------- */

let pairTimer = null;
let settingsUidSeq = 0;

function nextSettingsUid() {
  settingsUidSeq += 1;
  return `uid_${Date.now().toString(36)}_${settingsUidSeq}`;
}

function stopPairTimer() {
  if (pairTimer) {
    clearInterval(pairTimer);
    pairTimer = null;
  }
}

function channelFromServer(raw) {
  const r = raw || {};
  return {
    _uid: nextSettingsUid(),
    id: r.id || "",
    name: r.name || "",
    type: r.type || "feishu",
    enabled: r.enabled !== false,
    events: Array.isArray(r.events) ? r.events.slice() : [],
    has_url: !!r.has_url,
    url_masked: r.url_masked || "",
    has_bot_token: !!r.has_bot_token,
    bot_token_masked: r.bot_token_masked || "",
    has_chat_id: !!r.has_chat_id,
    chat_id_masked: r.chat_id_masked || "",
    has_headers: !!r.has_headers,
    url: "",
    bot_token: "",
    chat_id: "",
    headersText: "",
  };
}

function blankChannel() {
  return {
    _uid: nextSettingsUid(),
    id: "",
    name: "",
    type: "feishu",
    enabled: true,
    events: ["approval.pending"],
    has_url: false,
    url_masked: "",
    has_bot_token: false,
    bot_token_masked: "",
    has_chat_id: false,
    chat_id_masked: "",
    has_headers: false,
    url: "",
    bot_token: "",
    chat_id: "",
    headersText: "",
  };
}

function newSettingsModel() {
  return {
    loading: true,
    error: "",
    channels: [],
    updated_at: "",
    saving: false,
    testing: false,
    testSummary: null,
    testResults: {},
    saveErrors: [],
    remote: { loading: true, saving: false, draft: "", publicUrl: "", lanUrl: "", mode: "lan", error: "" },
    pair: {},
  };
}

async function openSettings() {
  if (state.settings) return;
  if (!(await guardTeamDirty("打开设置抽屉"))) return;
  state.approvalsDrawer = false;
  closeBottomMore();
  closeCardMenu();
  if (state.detail) {
    state.detail.report = null;
    state.detail.terminal = null;
  }
  stopTerminalTimer();
  stopPairTimer();
  state.settings = newSettingsModel();
  paintSettings({ focus: true });
  loadNotifications();
  loadRemoteSettings();
}

function closeSettings() {
  state.settings = null;
  stopPairTimer();
  const root = document.getElementById("drawer-root");
  if (root) root.innerHTML = "";
  document.body.classList.remove("drawer-open");
}

function paintSettings({ focus = false } = {}) {
  const root = document.getElementById("drawer-root");
  if (!root) return;
  const s = state.settings;
  if (!s) {
    root.innerHTML = "";
    document.body.classList.remove("drawer-open");
    stopPairTimer();
    return;
  }
  root.innerHTML = renderSettingsDrawer(s);
  document.body.classList.add("drawer-open");
  if (focus) root.querySelector('[data-action="close-settings"]')?.focus();
  if (s.pair.expiresMs && s.pair.expiresMs > Date.now()) {
    if (!pairTimer) pairTimer = setInterval(tickPairCountdown, 1000);
  } else {
    stopPairTimer();
  }
  tickPairCountdown();
}

function tickPairCountdown() {
  const el = document.getElementById("pair-countdown");
  const s = state.settings;
  if (!s || !s.pair.expiresMs) {
    stopPairTimer();
    return;
  }
  const rem = Math.max(0, Math.floor((s.pair.expiresMs - Date.now()) / 1000));
  if (el) {
    if (rem <= 0) {
      el.textContent = "已过期，请重新生成";
    } else {
      const m = String(Math.floor(rem / 60)).padStart(2, "0");
      const sec = String(rem % 60).padStart(2, "0");
      el.textContent = `剩余 ${m}:${sec}`;
    }
  }
  if (rem <= 0) stopPairTimer();
}

async function loadNotifications() {
  const s = state.settings;
  if (!s) return;
  s.loading = true;
  s.error = "";
  paintSettings();
  try {
    const res = await api("/api/notifications");
    if (state.settings !== s) return;
    s.channels = (Array.isArray(res.channels) ? res.channels : []).map(channelFromServer);
    s.updated_at = res.updated_at || "";
    s.loading = false;
  } catch (err) {
    if (state.settings !== s) return;
    s.loading = false;
    if (err.status !== 401) s.error = errMessage(err);
  }
  if (state.settings === s) paintSettings();
}

function syncChannelsFromDom() {
  const s = state.settings;
  if (!s) return;
  const cards = $$("#settings-channels .ch-card");
  const byUid = new Map(s.channels.map((c) => [c._uid, c]));
  for (const card of cards) {
    const ch = byUid.get(card.dataset.channelId);
    if (!ch) continue;
    const field = (name) => card.querySelector(`[data-ch-field="${name}"]`);
    const nameEl = field("name");
    if (nameEl) ch.name = nameEl.value;
    const typeEl = field("type");
    if (typeEl) ch.type = typeEl.value || ch.type;
    const enabledEl = field("enabled");
    if (enabledEl) ch.enabled = !!enabledEl.checked;
    const urlEl = field("url");
    if (urlEl) ch.url = urlEl.value;
    const btEl = field("bot_token");
    if (btEl) ch.bot_token = btEl.value;
    const chatEl = field("chat_id");
    if (chatEl) ch.chat_id = chatEl.value;
    const headersEl = field("headers");
    if (headersEl) ch.headersText = headersEl.value;
    ch.events = $$('[data-ch-field="event"]', card)
      .filter((i) => i.checked)
      .map((i) => i.value);
  }
}

function parseHeadersText(text) {
  const out = {};
  String(text || "")
    .split(/\r?\n/)
    .forEach((line) => {
      const trimmed = line.trim();
      if (!trimmed) return;
      const idx = trimmed.indexOf(":");
      if (idx <= 0) return;
      const key = trimmed.slice(0, idx).trim();
      const value = trimmed.slice(idx + 1).trim();
      if (key) out[key] = value;
    });
  return out;
}

function buildChannelsPayload() {
  const s = state.settings;
  if (!s) return [];
  return s.channels.map((ch) => {
    const item = { name: String(ch.name || "").trim(), type: ch.type, enabled: !!ch.enabled, events: ch.events.slice() };
    if (ch.id) item.id = ch.id;
    if (ch.type === "telegram") {
      if (ch.bot_token) item.bot_token = ch.bot_token;
      if (ch.chat_id) item.chat_id = ch.chat_id;
    } else if (ch.url) {
      item.url = ch.url;
    }
    if (ch.type === "generic") {
      const headers = parseHeadersText(ch.headersText);
      if (Object.keys(headers).length) item.headers = headers;
    }
    return item;
  });
}

function addChannelDraft() {
  const s = state.settings;
  if (!s || s.loading) return;
  syncChannelsFromDom();
  if (s.channels.length >= 20) {
    toast("最多支持 20 个推送渠道", "warn");
    return;
  }
  s.error = "";
  s.channels.push(blankChannel());
  paintSettings();
  const cards = $$("#settings-channels .ch-card");
  cards[cards.length - 1]?.querySelector('[data-ch-field="name"]')?.focus();
}

function removeChannelDraft(uid) {
  const s = state.settings;
  if (!s || !uid) return;
  syncChannelsFromDom();
  s.channels = s.channels.filter((c) => c._uid !== uid);
  paintSettings();
}

async function saveNotifications(btn) {
  const s = state.settings;
  if (!s || s.saving || s.loading) return;
  syncChannelsFromDom();
  s.saving = true;
  s.saveErrors = [];
  s.testSummary = null;
  if (btn) btn.disabled = true;
  paintSettings();
  try {
    await api("/api/notifications", { method: "PUT", body: { channels: buildChannelsPayload() } });
    if (state.settings !== s) return;
    s.saving = false;
    s.testResults = {};
    toast("推送配置已保存", "ok");
    await loadNotifications();
  } catch (err) {
    if (state.settings !== s) return;
    s.saving = false;
    const list = err.data?.errors;
    s.saveErrors = Array.isArray(list) ? list : [];
    toast(`保存失败：${errMessage(err)}`, "error");
    paintSettings();
  } finally {
    if (btn) btn.disabled = false;
  }
}

async function runNotificationTest(channelId, btn) {
  const s = state.settings;
  if (!s || s.testing || s.loading) return;
  syncChannelsFromDom();
  s.testing = true;
  if (btn) btn.disabled = true;
  paintSettings();
  try {
    const body = channelId ? { channel_id: channelId } : {};
    const res = await api("/api/notifications/test", { method: "POST", body });
    if (state.settings !== s) return;
    const results = Array.isArray(res.results) ? res.results : [];
    for (const r of results) {
      if (r && r.id) s.testResults[r.id] = r;
    }
    const okN = results.filter((r) => r.ok).length;
    s.testSummary = { total: results.length, ok: okN, fail: results.length - okN };
    if (results.length === 0) toast("没有可测试的已启用渠道（请先保存并启用）", "warn");
  } catch (err) {
    if (state.settings !== s) return;
    toast(`测试推送失败：${errMessage(err)}`, "error");
  } finally {
    if (state.settings === s) {
      s.testing = false;
      paintSettings();
    }
    if (btn) btn.disabled = false;
  }
}

function svgToDataUrl(svg) {
  if (typeof svg !== "string") return "";
  const trimmed = svg.trim();
  if (!trimmed.startsWith("<svg")) return "";
  try {
    const bytes = new TextEncoder().encode(trimmed);
    let bin = "";
    for (let i = 0; i < bytes.length; i += 1) bin += String.fromCharCode(bytes[i]);
    return `data:image/svg+xml;base64,${btoa(bin)}`;
  } catch {
    return "";
  }
}

async function loadRemoteSettings() {
  const s = state.settings;
  try {
    const res = await api("/api/settings/remote");
    if (state.settings !== s) return;
    s.remote.publicUrl = res.public_url || "";
    s.remote.draft = s.remote.publicUrl;
    s.remote.lanUrl = res.lan_url || "";
    s.remote.mode = s.remote.publicUrl ? "public" : "lan";
  } catch (err) {
    if (state.settings === s) s.remote.error = errMessage(err);
  } finally {
    if (state.settings === s) {
      syncChannelsFromDom();
      s.remote.loading = false;
      paintSettings();
    }
  }
}

async function saveRemoteSettings() {
  const s = state.settings;
  if (!s || s.remote.loading || s.remote.saving || s.pair.loading) return;
  const remote = s.remote;
  syncChannelsFromDom();
  remote.saving = true;
  remote.error = "";
  paintSettings();
  try {
    const res = await api("/api/settings/remote", { method: "PUT", body: { public_url: remote.draft } });
    if (state.settings !== s) return;
    const publicUrl = res.public_url || "";
    if (publicUrl !== remote.publicUrl) {
      remote.mode = publicUrl ? "public" : "lan";
      s.pair = {};
    }
    remote.publicUrl = publicUrl;
    remote.draft = publicUrl;
    remote.lanUrl = res.lan_url || "";
    toast("公网访问地址已保存", "ok");
  } catch (err) {
    if (state.settings === s) {
      remote.error = err.data?.error === "invalid_public_url" ? "请输入有效的 HTTP 或 HTTPS 地址。" : errMessage(err);
    }
  } finally {
    if (state.settings === s) {
      syncChannelsFromDom();
      remote.saving = false;
      paintSettings();
    }
  }
}

async function generatePair(btn) {
  const s = state.settings;
  if (!s || s.pair.loading || s.remote.loading || s.remote.saving) return;
  const baseUrl = s.remote.mode === "public" ? s.remote.publicUrl : s.remote.lanUrl;
  if (!baseUrl) return;
  syncChannelsFromDom();
  s.pair.loading = true;
  s.pair.error = "";
  s.pair.notLocal = false;
  if (btn) btn.disabled = true;
  paintSettings();
  try {
    const res = await api("/api/auth/pair", { method: "POST", body: { base_url: baseUrl }, gate: false });
    if (state.settings !== s) return;
    const qrDataUrl = svgToDataUrl(res.qr_svg);
    s.pair = {
      loading: false,
      notLocal: false,
      code: res.code || "",
      pairUrl: res.pair_url || "",
      expiresMs: res.expires_at ? Date.parse(res.expires_at) : 0,
      qrDataUrl,
      error: qrDataUrl ? "" : "后端未返回二维码（qr_svg），请确认 Hub 版本。",
    };
  } catch (err) {
    if (state.settings !== s) return;
    const notLocal = err.status === 401;
    s.pair = {
      loading: false,
      notLocal,
      code: "",
      pairUrl: "",
      expiresMs: 0,
      qrDataUrl: "",
      error: notLocal ? "请在运行 Hub 的主机上生成配对码。" : errMessage(err),
    };
  } finally {
    if (state.settings === s) {
      syncChannelsFromDom();
      paintSettings();
    }
    if (btn) btn.disabled = false;
  }
}

async function revokeRemote(btn) {
  const ok = await confirmDialog({
    title: "撤销远程设备",
    desc: "确定撤销所有远程设备的访问权限？已配对的手机/浏览器将需要重新扫码。",
    confirmLabel: "全部撤销",
    danger: true,
  });
  if (!ok) return;
  if (btn) btn.disabled = true;
  try {
    const res = await api("/api/auth/revoke-all", { method: "POST" });
    toast(`已撤销 ${res.revoked ?? 0} 个远程会话`, "ok");
    await checkAuthStatus();
  } catch (err) {
    toast(`撤销失败：${errMessage(err)}`, "error");
  } finally {
    if (btn) btn.disabled = false;
  }
}

async function copyToClipboard(text, label = "内容") {
  const value = String(text || "");
  if (!value) return;
  try {
    await navigator.clipboard.writeText(value);
    toast(`${label}已复制`, "ok");
    return;
  } catch {}
  try {
    const ta = document.createElement("textarea");
    ta.value = value;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    document.execCommand("copy");
    ta.remove();
    toast(`${label}已复制`, "ok");
  } catch {
    toast("复制失败，请手动选择复制", "warn");
  }
}

let termTimer = null;
let terminalRead = null;
function stopTerminalTimer() {
  clearInterval(termTimer);
  termTimer = null;
  terminalRead?.abort();
  terminalRead = null;
}

function paintTerminalDrawer(term, { initial = false, follow = false } = {}) {
  const root = document.getElementById("drawer-root");
  if (!root) return;
  if (!term) {
    stopTerminalTimer();
    root.innerHTML = "";
    document.body.classList.remove("drawer-open");
    return;
  }
  if (initial) {
    root.innerHTML = renderTerminalDrawer(term);
    document.body.classList.add("drawer-open");
  }
  const body = document.getElementById("term-body");
  if (!body) return;
  const atBottom = follow || initial || body.scrollHeight - body.scrollTop - body.clientHeight <= 12;
  const html = renderConversationBody(term);
  if (html !== term.bodyHtml) {
    patchMarkup(body, html);
    term.bodyHtml = html;
  }
  const prompt = renderPromptCard(term.error || term.exited ? null : term.prompt);
  if (prompt !== term.promptHtml) {
    patchMarkup(document.getElementById("term-prompt-slot"), prompt);
    term.promptHtml = prompt;
  }
  const status = document.getElementById("term-state");
  const statusText = renderTerminalStatus(term);
  if (status.textContent !== statusText) status.textContent = statusText;
  status.title = term.error;
  status.classList.toggle("warn", Boolean(term.error));
  document.getElementById("term-retry").hidden = !term.error;
  const writable = !term.loading && !term.error && !term.exited && !term.sending;
  root.querySelectorAll('[data-action="term-key"], #term-send-form button[type="submit"]').forEach((btn) => {
    btn.disabled = !writable;
  });
  const feedback = document.getElementById("term-feedback");
  if (feedback.textContent !== term.feedback) feedback.textContent = term.feedback;
  feedback.hidden = !term.feedback;
  feedback.classList.toggle("warn", Boolean(term.sendError));
  root.querySelectorAll('[data-action="term-view"]').forEach((btn) => {
    const active = btn.dataset.view === term.view;
    btn.classList.toggle("active", active);
    btn.setAttribute("aria-pressed", String(active));
  });
  if (atBottom) body.scrollTop = body.scrollHeight;
}

function terminalPath(d, term, action) {
  const params = new URLSearchParams();
  if (term.window_id != null) params.set("window", term.window_id);
  if (action === "conversation") params.set("lines", "500");
  const query = params.size ? `?${params}` : "";
  return `/api/projects/${encodePathPart(d.id)}/panes/${term.pane_id}/${action}${query}`;
}

async function fetchTerminalOnce(d, term) {
  if (!d || !term || state.detail !== d || d.terminal !== term || terminalRead) return;
  const request = new AbortController();
  terminalRead = request;
  try {
    const signal = AbortSignal.any([request.signal, AbortSignal.timeout(8000)]);
    const res = await api(terminalPath(d, term, "conversation"), { signal });
    if (request.signal.aborted || state.detail !== d || d.terminal !== term) return;
    const lines = cleanTerminalText(res.raw_text).split("\n");
    term.lineOffset += terminalLineOffset(term.lines, lines);
    term.lines = lines;
    term.blocks = Array.isArray(res.blocks) ? res.blocks : [];
    term.prompt = res.prompt || null;
    term.task_state = res.task_state || "idle";
    term.exited = Boolean(res.exited);
    term.hasSnapshot = true;
    term.error = "";
  } catch (err) {
    if (request.signal.aborted || state.detail !== d || d.terminal !== term) return;
    term.error = errMessage(err);
  } finally {
    if (terminalRead === request) terminalRead = null;
  }
  term.loading = false;
  paintTerminalDrawer(term);
}

async function openTerminal(memberId, paneRaw, role) {
  const d = state.detail;
  if (!d) return;
  if (!(await guardTeamDirty("打开成员终端抽屉"))) return;
  if (state.settings) closeSettings();
  if (state.approvalsDrawer) closeApprovalsDrawer();
  closeScriptLog();
  if (paneRaw == null || paneRaw === "") {
    toast("该成员未绑定 Pane，请先启动团队", "warn");
    return;
  }
  const paneId = Number(paneRaw);
  if (!Number.isInteger(paneId) || paneId < 0) return;
  d.report = null;
  stopTerminalTimer();
  const term = {
    member_id: memberId || `pane-${paneId}`,
    role: role || "",
    pane_id: paneId,
    window_id: detailMember(memberId)?.window_id ?? null,
    view: "raw",
    showKeys: false,
    blocks: [],
    lines: [],
    lineOffset: 0,
    prompt: null,
    loading: true,
    error: "",
    feedback: "",
  };
  d.terminal = term;
  paintTerminalDrawer(term, { initial: true });
  termTimer = setInterval(() => {
    if (!document.hidden) fetchTerminalOnce(d, term);
  }, 1500);
  await fetchTerminalOnce(d, term);
}

async function submitTerminalInput(d, term, action, body, onSuccess) {
  if (term.sending || term.loading || term.error || term.exited) return;
  term.sending = true;
  term.feedback = "正在发送…";
  term.sendError = false;
  paintTerminalDrawer(term);
  try {
    await api(terminalPath(d, term, action), { method: "POST", body });
    onSuccess?.();
    term.feedback = action === "key" ? "按键已发送" : "输入已发送";
    setTimeout(() => fetchTerminalOnce(d, term), 250);
  } catch (err) {
    term.feedback = `发送失败：${errMessage(err)}`;
    term.sendError = true;
  } finally {
    term.sending = false;
    if (state.detail === d && d.terminal === term) paintTerminalDrawer(term);
  }
}

async function sendTerminalKey(key, control = false) {
  const d = state.detail;
  if (!d?.terminal || !key) return;
  await submitTerminalInput(d, d.terminal, "key", { key, control });
}

async function sendTerminalMsg(form) {
  const d = state.detail;
  const input = form.querySelector('textarea[name="body"]');
  const text = input?.value || "";
  if (!d?.terminal || !text.trim()) return;
  await submitTerminalInput(d, d.terminal, "send", { text }, () => {
    if (input.value === text) {
      input.value = "";
      input.style.height = "";
    }
  });
}

function refreshComposeOptions(d) {
  const form = document.getElementById("compose-form");
  if (!form || !d.snapshot) return;
  if (!form.hasAttribute("data-ready")) {
    form.setAttribute("data-ready", "");
    for (const control of form.querySelectorAll(":disabled")) control.disabled = false;
  }
  const threadSel = form.querySelector('select[name="thread_id"]');
  if (threadSel) {
    const cur = threadSel.value;
    const synced = d.msgThread && d.msgThread !== "all" ? d.msgThread : cur;
    patchMarkup(threadSel, renderThreadOptions(d.snapshot, synced));
    if (synced && threadSel.value !== synced && [...threadSel.options].some((o) => o.value === synced)) threadSel.value = synced;
  }
  const toSel = form.querySelector('select[name="to_id"]');
  if (toSel) {
    const cur = toSel.value;
    patchMarkup(toSel, renderMemberOptions(d.snapshot));
    if (cur && toSel.value !== cur && [...toSel.options].some((o) => o.value === cur)) toSel.value = cur;
  }
}

async function loadDetailProject(d) {
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}`);
    if (state.detail !== d) return;
    d.project = res.project;
    const online = res.project?.state === "running" || res.project?.daemon?.online === true;
    if (online) d.offline = false;
  } catch (err) {
    if (err.status !== 401 && state.detail === d) d.snapshotError = errMessage(err);
  }
}

async function loadDetailApprovalConfig(d, { silent = true } = {}) {
  if (!d) return;
  try {
    const cfg = await api(`/api/projects/${encodePathPart(d.id)}/approval/config`);
    if (state.detail !== d) return;
    d.approvalConfig = cfg;
    d.approvalConfigError = "";
  } catch (err) {
    if (state.detail !== d) return;
    d.approvalConfigError = err.status === 401 ? "" : errMessage(err);
    if (!silent && err.status !== 401) toast(`读取审批配置失败：${errMessage(err)}`, "warn");
  } finally {
    if (state.detail === d) {
      d.approvalConfigLoading = false;
      patchApprovalModeBar(d);
      patchMembers(d);
    }
  }
}

function patchApprovalModeBar(d) {
  if (!d || state.detail !== d) return;
  const slot = document.getElementById("approval-mode-slot");
  patchMarkup(slot, renderApprovalModeBar(d));
}

let approvalConfigTimer = null;
function scheduleApprovalConfigRefresh() {
  clearTimeout(approvalConfigTimer);
  approvalConfigTimer = setTimeout(() => {
    const d = state.detail;
    if (d && state.route.name === "detail") loadDetailApprovalConfig(d);
  }, 500);
}

async function loadDetailSnapshot(d) {
  try {
    const snap = await api(`/api/projects/${encodePathPart(d.id)}/snapshot`);
    if (state.detail !== d) return;
    d.snapshot = snap;
    d.offline = snap?.source === "local" || snap?.daemon_offline === true;
    d.snapshotSource = snap?.source || "daemon";
    d.snapshotDegradation = Array.isArray(snap?.degradation) ? snap.degradation : [];
    d.snapshotDegraded = snap?.degraded === true;
    d.daemonStatus = snap?.daemon_status || "";
    d.snapshotError = "";
  } catch (err) {
    if (state.detail !== d) return;
    if (err.status === 502) {
      d.offline = true;
    } else if (err.status !== 401) {
      d.snapshotError = errMessage(err);
      toast(`快照加载失败：${errMessage(err)}`, "error");
    }
  }
}

async function loadDetailTeam(d) {
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/team`);
    if (state.detail !== d) return;
    d.team = res.team;
    d.teamErrors = Array.isArray(res.errors) ? res.errors : [];
    d.teamError = "";
  } catch (err) {
    if (err.status !== 401 && state.detail === d) d.teamError = errMessage(err);
  } finally {
    d.teamLoading = false;
  }
}

async function loadDetailReports(d) {
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/reports`);
    if (state.detail !== d) return;
    d.reports = res;
    d.docIndex = reportDocIndex(d);
    d.reportsError = "";
  } catch (err) {
    if (err.status !== 401 && state.detail === d) d.reportsError = errMessage(err);
  } finally {
    d.reportsLoading = false;
  }
}

function reportDocIndex(d) {
  if (!Array.isArray(d?.reports?.runs)) return null;
  const set = new Set();
  for (const run of d.reports.runs) {
    for (const report of Array.isArray(run?.reports) ? run.reports : []) {
      set.add(`${run.run_id}/${report.name}`);
    }
  }
  return set;
}

async function refreshSnapshot(d, { silent = true } = {}) {
  try {
    const snap = await api(`/api/projects/${encodePathPart(d.id)}/snapshot`);
    if (state.detail !== d) return;
    d.snapshot = snap;
    d.offline = snap?.source === "local" || snap?.daemon_offline === true;
    d.snapshotSource = snap?.source || "daemon";
    d.snapshotDegradation = Array.isArray(snap?.degradation) ? snap.degradation : [];
    d.snapshotDegraded = snap?.degraded === true;
    d.daemonStatus = snap?.daemon_status || "";
    d.snapshotError = "";
    paintSnapshotSections(d);
  } catch (err) {
    if (state.detail !== d) return;
    if (err.status === 502) {
      d.offline = true;
      paintSnapshotSections(d);
      if (!silent) toast("daemon 仍离线，请稍后重试", "warn");
    } else if (err.status !== 401) {
      d.snapshotError = errMessage(err);
      paintOfflineBanner(d);
      if (!silent) toast(`刷新失败：${errMessage(err)}`, "error");
    }
  }
}

let snapTimer = null;
function scheduleSnapshotRefresh() {
  if (snapTimer) return;
  snapTimer = setTimeout(() => {
    snapTimer = null;
    const d = state.detail;
    if (d && state.route.name === "detail") refreshSnapshot(d, { silent: true });
  }, 600);
}

function syncDetailProject() {
  const d = state.detail;
  if (!d) return;
  const p = state.projects.find((x) => x.id === d.id);
  if (!p) return;
  d.project = { ...(d.project || {}), ...p };
  const online = p.state === "running" || p.daemon?.online === true;
  d.offline = !online;
  if (state.route.name === "detail") {
    patchHero(d);
    paintOfflineBanner(d);
    if (d.tab === "approvals") paintProjectApprovals(d);
    document.title = `${p.name || p.id} · Orch Hub`;
  }
}

function paintProjectApprovals(d) {
  patchMarkup(document.getElementById("project-approvals-inner"), renderProjectApprovals(d));
}

function syncPendingToDetail() {
  const d = state.detail;
  if (!d || state.route.name !== "detail") return;
  d.approvals = state.approvalsLoaded ? state.approvals.filter((a) => a.project_id === d.id) : null;
  d.approvalsError = state.approvalsError;
  patchTabs(d);
  paintProjectApprovals(d);
}

let es = null;
let esAttempt = 0;
let esTimer = null;

function connectSse(reset = false) {
  if (reset) esAttempt = 0;
  clearTimeout(esTimer);
  if (es) {
    try {
      es.close();
    } catch {}
    es = null;
  }
  if (state.auth.required && !state.auth.authed) {
    setConn("offline", "未鉴权");
    return;
  }
  setConn("connecting", esAttempt === 0 ? "连接中" : "重连中…");
  try {
    es = new EventSource("/api/events");
  } catch {
    scheduleReconnect();
    return;
  }
  es.addEventListener("open", () => {
    esAttempt = 0;
    setConn("online", "实时已连接");
    if (state.detail && state.route.name === "detail") scheduleSnapshotRefresh();
  });
  es.addEventListener("hello", (ev) => onHello(safeJsonParse(ev.data)));
  es.addEventListener("projects", (ev) => onProjectsEvent(safeJsonParse(ev.data)));
  es.addEventListener("daemon", (ev) => onDaemonEvent(safeJsonParse(ev.data)));
  es.addEventListener("approvals", (ev) => onApprovalsEvent(safeJsonParse(ev.data)));
  es.onerror = () => {
    if (es) {
      try {
        es.close();
      } catch {}
      es = null;
    }
    setConn("reconnecting", "重连中…");
    scheduleReconnect();
  };
}

function scheduleReconnect() {
  const base = Math.min(30000, 1000 * 2 ** esAttempt);
  const delay = Math.round(base * (0.75 + Math.random() * 0.5));
  esAttempt = Math.min(esAttempt + 1, 5);
  clearTimeout(esTimer);
  esTimer = setTimeout(() => connectSse(false), delay);
}

function onHello(data) {
  if (!data) return;
  if (Array.isArray(data.projects)) {
    state.projects = data.projects;
    if (state.route.name === "overview") paintOverviewList();
    syncDetailProject();
    paintQuickSwitch();
    syncApprovalBadge();
    scheduleActiveRuns();
  }
  refreshApprovalsSoon();
}

let activeRunsTimer = null;
function scheduleActiveRuns() {
  clearTimeout(activeRunsTimer);
  activeRunsTimer = setTimeout(loadActiveRuns, 700);
}

function onProjectsEvent(data) {
  if (!Array.isArray(data?.projects)) return;
  state.projects = data.projects;
  if (state.route.name === "overview") paintOverviewList();
  syncDetailProject();
  paintQuickSwitch();
  scheduleActiveRuns();
}

function onDaemonEvent(ev) {
  if (!ev) return;
  const d = state.detail;
  if (!d || d.id !== ev.project_id) return;
  const kind = String(ev.kind || "");
  if (kind.startsWith("message.")) {
    upsertMessage(d, ev.payload);
    return;
  }
  if (kind === "member.updated") {
    upsertMember(d, ev.payload);
    return;
  }
  if (kind === "member.removed") {
    removeMember(d, ev.payload?.member?.id || ev.entity_id);
    return;
  }
  if (kind.startsWith("approval.")) {
    scheduleSnapshotRefresh();
    refreshApprovalsSoon();
    if (kind === "approval.mode_changed") scheduleApprovalConfigRefresh();
    if (kind === "approval.conpty_changed") {
      const d = state.detail;
      if (d && ev.payload?.conpty) {
        d.approvalConfig = { ...(d.approvalConfig || {}), conpty: ev.payload.conpty };
        patchApprovalModeBar(d);
        patchMembers(d);
      }
      scheduleApprovalConfigRefresh();
    }
    scheduleAllowlistRefresh();
    return;
  }
  if (kind.startsWith("protocol.") || kind.startsWith("obligation.")) {
    scheduleSnapshotRefresh();
    return;
  }
  if (kind.startsWith("recovery.") || kind.startsWith("script.")) {
    scheduleSnapshotRefresh();
    scheduleWatchersRefresh();
    return;
  }
  if (ev.entity_type === "job" || ev.entity_type === "run" || ev.entity_type === "merge") {
    scheduleSnapshotRefresh();
  }
}

function onApprovalsEvent(data) {
  if (!Array.isArray(data?.approvals)) return;
  state.approvals = data.approvals;
  state.approvalsLoaded = true;
  state.approvalsError = "";
  syncApprovalBadge();
  if (state.route.name === "overview") paintOverviewList();
  if (state.approvalsDrawer) {
    paintApprovalsDrawer();
    scheduleAllowlistRefresh();
  }
  syncPendingToDetail();
}

function upsertMessage(d, msg) {
  if (!msg?.id || !d.snapshot) return;
  const list = d.snapshot.recent_messages || (d.snapshot.recent_messages = []);
  const idx = list.findIndex((m) => m.id === msg.id);
  if (idx >= 0) list[idx] = { ...list[idx], ...msg };
  else list.push(msg);
  list.sort((a, b) => String(a.created_at || "").localeCompare(String(b.created_at || "")));
  if (list.length > 120) list.splice(0, list.length - 120);
  paintSnapshotSections(d);
}

function upsertMember(d, member) {
  if (!d.snapshot || !member?.id) return;
  const list = d.snapshot.members || (d.snapshot.members = []);
  const normalized = { ...member, is_coordinator: member.is_coordinator === true || member.is_coordinator === 1 };
  const idx = list.findIndex((m) => m.id === normalized.id);
  if (idx >= 0) list[idx] = { ...list[idx], ...normalized };
  else list.push(normalized);
  list.sort((a, b) => Number(b.is_coordinator) - Number(a.is_coordinator) || String(a.id).localeCompare(String(b.id)));
  paintSnapshotSections(d);
}

function removeMember(d, id) {
  if (!d.snapshot || !id) return;
  d.snapshot.members = (d.snapshot.members || []).filter((m) => m.id !== id);
  paintSnapshotSections(d);
}

let approvalsTimer = null;
function refreshApprovalsSoon() {
  clearTimeout(approvalsTimer);
  approvalsTimer = setTimeout(refreshApprovals, 400);
}

async function refreshApprovals() {
  try {
    const res = await api("/api/approvals?status=pending");
    state.approvals = Array.isArray(res.approvals) ? res.approvals : [];
    state.approvalsLoaded = true;
    state.approvalsError = "";
    syncApprovalBadge();
    if (state.route.name === "overview") paintOverviewList();
    if (state.approvalsDrawer) paintApprovalsDrawer();
  } catch (err) {
    if (err.status !== 401) state.approvalsError = errMessage(err);
  }
  syncPendingToDetail();
}

function openModal() {
  const modal = $("#add-modal");
  if (!modal) return;
  $("#add-project-form").reset();
  $("#add-error").hidden = true;
  modal.hidden = false;
  setTimeout(() => $('#add-project-form input[name="root"]')?.focus(), 40);
}

function closeModal() {
  const modal = $("#add-modal");
  if (modal) modal.hidden = true;
}

function openWorkspaceModal(id = "") {
  const modal = $("#workspace-modal");
  const form = $("#workspace-form");
  if (!modal || !form) return;
  form.reset();
  const errEl = $("#workspace-error");
  if (errEl) errEl.hidden = true;
  const ws = id ? state.workspaces.find((item) => item.id === id) : null;
  const isEdit = Boolean(ws);
  const field = (name) => form.querySelector(`[name="${name}"]`);
  field("id").value = ws?.id || "";
  field("name").value = ws?.name || "";
  field("group").value = ws?.group || "";
  field("roots").value = (Array.isArray(ws?.roots) ? ws.roots : []).join("\n");
  const title = $("#workspace-title");
  if (title) title.textContent = isEdit ? "编辑工作区" : "新建工作区";
  const submit = form.querySelector('button[type="submit"]');
  if (submit) submit.textContent = isEdit ? "保存" : "创建工作区";
  modal.hidden = false;
  setTimeout(() => form.querySelector('[name="name"]')?.focus(), 40);
}

function closeWorkspaceModal() {
  const modal = $("#workspace-modal");
  if (modal) modal.hidden = true;
}

async function onWorkspaceSubmit(e) {
  e.preventDefault();
  const form = e.target;
  const fd = new FormData(form);
  const id = String(fd.get("id") || "").trim();
  const name = String(fd.get("name") || "").trim();
  const group = String(fd.get("group") || "").trim();
  const roots = String(fd.get("roots") || "")
    .split(/\r?\n/)
    .map((root) => root.trim())
    .filter(Boolean);

  const errEl = $("#workspace-error");
  errEl.hidden = true;
  const fail = (message) => {
    errEl.hidden = false;
    errEl.textContent = message;
  };
  if (!name) return fail("请填写工作区名称");
  if (roots.length === 0) return fail("请至少填写一个仓库根目录（每行一个）");
  if (roots.length > 16) return fail("根目录最多 16 个");
  if (id && !state.workspaces.some((item) => item.id === id)) return fail("工作区不存在，请刷新后重试");

  const payload = { name, roots };
  if (group) payload.group = group;
  const btn = form.querySelector('button[type="submit"]');
  btn.disabled = true;
  try {
    if (id) {
      await api(`/api/workspaces/${encodePathPart(id)}`, { method: "PATCH", body: payload });
      toast(`已更新工作区「${name}」`, "ok");
    } else {
      const res = await api("/api/workspaces", { method: "POST", body: payload });
      toast(`已创建工作区「${res.workspace?.name || name}」`, "ok");
      state.overviewView = "workspaces";
    }
    closeWorkspaceModal();
    if (state.route.name !== "overview") {
      location.hash = "#/";
      return;
    }
    await loadOverview();
  } catch (err) {
    if (err?.code === "workspace_not_found") {
      closeWorkspaceModal();
      toast("工作区已不存在，正在刷新列表", "error");
      await loadWorkspaces({ silent: true });
      return;
    }
    fail(err?.data?.message || errMessage(err));
  } finally {
    btn.disabled = false;
  }
}

async function onAddProject(e) {
  e.preventDefault();
  const form = e.target;
  const fd = new FormData(form);
  const payload = { root: String(fd.get("root") || "").trim() };
  const name = String(fd.get("name") || "").trim();
  const group = String(fd.get("group") || "").trim();
  if (name) payload.name = name;
  if (group) payload.group = group;

  const errEl = $("#add-error");
  errEl.hidden = true;
  if (!payload.root) {
    errEl.hidden = false;
    errEl.textContent = "请填写项目目录的绝对路径";
    return;
  }
  const btn = form.querySelector('button[type="submit"]');
  btn.disabled = true;
  try {
    const res = await api("/api/projects", { method: "POST", body: payload });
    closeModal();
    toast(`已添加项目「${res.project?.name || payload.root}」${res.team_initialized ? "，并初始化团队模板" : ""}`, "ok");
    state.overviewView = "projects";
    if (currentRoute().name !== "overview") location.hash = "#/";
    state.overviewLoaded = false;
    await loadOverview();
  } catch (err) {
    errEl.hidden = false;
    errEl.textContent = errMessage(err);
  } finally {
    btn.disabled = false;
  }
}

async function removeProject(id) {
  if (!id) return;
  if (!(await guardTeamDirty("移除托管项目"))) return;
  const project = state.projects.find((p) => p.id === id);
  const label = project ? `${project.name || project.id}（${id}）` : id;
  const ok = await confirmDialog({
    title: "移除托管",
    desc: `确定从 Hub 移除「${label}」？只会移除托管注册，不会删除项目文件。`,
    confirmLabel: "移除",
    danger: true,
  });
  if (!ok) return;
  try {
    await api(`/api/projects/${encodePathPart(id)}`, { method: "DELETE" });
    toast(`已移除「${label}」`, "ok");
    if (state.detail?.id === id) {
      location.hash = "#/";
    } else {
      await loadOverview();
    }
  } catch (err) {
    toast(`移除失败：${errMessage(err)}`, "error");
  }
}

let disbandTarget = null;

function findProjectForDisband(id) {
  const listed = state.projects.find((p) => p.id === id);
  if (listed) return listed;
  return state.detail?.project?.id === id ? state.detail.project : null;
}

function syncDisbandConfirm() {
  const form = $("#disband-form");
  if (!form || !disbandTarget) return;
  const input = form.querySelector('[name="confirm"]');
  const submit = form.querySelector('button[type="submit"]');
  if (!input || !submit || submit.dataset.busy === "1") return;
  submit.disabled = input.value !== disbandTarget.id;
}

async function openDisbandModal(id) {
  if (!id) return;
  if (!(await guardTeamDirty("解散团队"))) return;
  const project = findProjectForDisband(id);
  disbandTarget = { id, project };
  const modal = $("#disband-modal");
  const form = $("#disband-form");
  if (!modal || !form) return;
  form.reset();
  form.querySelectorAll("input").forEach((el) => {
    el.disabled = false;
  });
  const errEl = $("#disband-error");
  errEl.hidden = true;
  errEl.textContent = "";
  $("#disband-target-id").textContent = id;
  const input = form.querySelector('[name="confirm"]');
  input.value = "";
  input.placeholder = id;
  const hint = $("#disband-hint");
  const total = Number(project?.members_total ?? 0);
  const online = project?.daemon?.online === true;
  hint.hidden = false;
  if (online) {
    hint.textContent =
      total > 0
        ? `团队 daemon 在线：将停止 daemon 并回收 ${total} 个成员 Pane（协调者会保留）。`
        : "团队 daemon 在线：将停止 daemon 并回收成员 Pane（协调者会保留）。";
  } else {
    hint.textContent = "团队 daemon 当前离线：将直接归档团队并从 Hub 移除登记。";
  }
  const steps = $("#disband-steps");
  steps.hidden = true;
  steps.innerHTML = "";
  const submit = form.querySelector('button[type="submit"]');
  submit.dataset.busy = "0";
  submit.textContent = "确认解散";
  submit.disabled = true;
  const cancel = form.querySelector('[data-action="close-disband-modal"]');
  if (cancel) cancel.textContent = "取消";
  modal.hidden = false;
  setTimeout(() => input.focus(), 40);
}

function closeDisbandModal() {
  const modal = $("#disband-modal");
  if (modal) modal.hidden = true;
  disbandTarget = null;
}

function disbandStepRow(name, detail, kind = "") {
  return `<div class="disband-step${kind ? ` is-${kind}` : ""}"><span class="step-name">${name}</span><span class="step-detail">${esc(detail)}</span></div>`;
}

function renderDisbandSteps(res) {
  const box = $("#disband-steps");
  if (!box) return;
  const steps = res?.steps || {};
  const rows = [];
  const archive = steps.archive;
  if (archive) {
    const detail =
      archive.status === "done"
        ? `已归档${archive.path ? ` → ${archive.path}` : ""}`
        : `${archive.status || "unknown"}${archive.reason ? ` · ${archive.reason}` : ""}${archive.error ? ` · ${archive.error}` : ""}`;
    rows.push(disbandStepRow("归档团队", detail, archive.status === "done" ? "ok" : archive.status === "error" ? "error" : "warn"));
  }
  if (steps.daemon) {
    rows.push(
      disbandStepRow(
        "停止 daemon",
        steps.daemon.stopped ? "已停止" : `未运行${steps.daemon.reason ? ` · ${steps.daemon.reason}` : ""}`,
        steps.daemon.stopped ? "ok" : "warn"
      )
    );
  }
  if (steps.panes) {
    const p = steps.panes;
    const closed = Array.isArray(p.closed) ? p.closed : [];
    const already = Array.isArray(p.already_closed) ? p.already_closed : [];
    const skipped = Array.isArray(p.skipped) ? p.skipped : [];
    const errors = Array.isArray(p.errors) ? p.errors : [];
    const bits = [p.status === "skipped" ? "已跳过（close_panes=false）" : `已关闭 ${closed.length} 个`];
    if (already.length) bits.push(`此前已关闭 ${already.length} 个`);
    if (skipped.length) bits.push(`保留 ${skipped.length} 个`);
    if (errors.length) bits.push(`失败 ${errors.length} 个`);
    rows.push(disbandStepRow("回收 Pane", bits.join(" · "), errors.length ? "error" : "ok"));
  }
  if (steps.registry) rows.push(disbandStepRow("Hub 登记", "已移除", "ok"));
  if (steps.delete_bus) {
    const d = steps.delete_bus;
    const detail =
      d.status === "done" ? "已删除 .agent-bus 目录" : `${d.status || "unknown"}${d.reason ? ` · ${d.reason}` : ""}${d.error ? ` · ${d.error}` : ""}`;
    rows.push(disbandStepRow("delete_bus", detail, d.status === "done" ? "ok" : d.status === "error" ? "error" : "warn"));
  }
  const warnings = Array.isArray(res?.warnings) ? res.warnings : [];
  const warnHtml = warnings.length ? `<ul class="disband-warnings">${warnings.map((w) => `<li>${esc(w)}</li>`).join("")}</ul>` : "";
  const orphan = res?.orphan_risk
    ? disbandStepRow("提示", "未取得成员 Pane 清单（daemon 离线），可能有残留 Pane，请检查", "warn")
    : "";
  if (!rows.length) rows.push(disbandStepRow("结果", "该团队已不存在（可能已被解散）", "warn"));
  box.innerHTML = `${rows.join("")}${orphan}${warnHtml}`;
  box.hidden = false;
}

function renderDisbandPartial(data) {
  const errEl = $("#disband-error");
  if (!errEl) return;
  const closeErrors = Array.isArray(data?.closeErrors) ? data.closeErrors : [];
  const items = closeErrors
    .map((e) => `<li><code>Pane ${esc(e.pane_id)}</code> ${esc(e.error || "关闭失败")}</li>`)
    .join("");
  errEl.innerHTML = `部分成员 Pane 关闭失败，<b>注册表已保留，可重试</b>（不会自动 force）。${items ? `<ul class="error-list">${items}</ul>` : ""}`;
  errEl.hidden = false;
  renderDisbandSteps({ steps: data?.steps, warnings: data?.warnings, orphan_risk: data?.orphan_risk });
}

function finishDisbandSuccess(id) {
  const form = $("#disband-form");
  if (form) {
    const submit = form.querySelector('button[type="submit"]');
    if (submit) {
      submit.dataset.busy = "0";
      submit.textContent = "已解散";
      submit.disabled = true;
    }
    form.querySelectorAll("input").forEach((el) => {
      el.disabled = true;
    });
    const cancel = form.querySelector('[data-action="close-disband-modal"]');
    if (cancel) cancel.textContent = "关闭";
  }
  state.projects = state.projects.filter((p) => p.id !== id);
  state.overviewLoaded = false;
  if (state.route.name === "overview") {
    paintOverview();
    loadOverview();
  } else if (state.detail?.id === id) {
    location.hash = "#/";
  } else {
    refreshProjectsState();
  }
}

async function onDisbandSubmit(e) {
  e.preventDefault();
  const form = e.target;
  if (!disbandTarget) return;
  const id = disbandTarget.id;
  const input = form.querySelector('[name="confirm"]');
  const submit = form.querySelector('button[type="submit"]');
  const errEl = $("#disband-error");
  if (!input || !submit) return;
  if (input.value !== id) {
    errEl.hidden = false;
    errEl.textContent = "输入的项目 ID 与目标不一致，无法解散（confirm_required）";
    return;
  }
  errEl.hidden = true;
  errEl.textContent = "";
  submit.dataset.busy = "1";
  submit.disabled = true;
  submit.textContent = "解散中…";
  const deleteBus = form.querySelector('[name="delete_bus"]')?.checked === true;
  const body = { confirm: id, close_panes: true, archive_team: true, force: false, delete_bus: deleteBus };
  try {
    const res = await api(`/api/projects/${encodePathPart(id)}/disband`, { method: "POST", body });
    if (res?.already) {
      renderDisbandSteps({ steps: {} });
      toast("该团队已解散，已从列表移除", "info");
    } else {
      renderDisbandSteps(res);
      toast(`已解散「${id}」`, "ok");
    }
    finishDisbandSuccess(id);
  } catch (err) {
    if (err instanceof ApiError && err.data?.partial) {
      renderDisbandPartial(err.data);
      toast("部分成员 Pane 关闭失败，注册表已保留，可重试", "error");
    } else if (err instanceof ApiError && err.code === "confirm_required") {
      errEl.hidden = false;
      errEl.textContent = "Hub 拒绝：确认的项目 ID 不一致（confirm_required）";
      toast("解散失败：confirm_required", "error");
    } else {
      errEl.hidden = false;
      errEl.textContent = errMessage(err);
      toast(`解散失败：${errMessage(err)}`, "error");
    }
    submit.dataset.busy = "0";
    submit.textContent = "确认解散";
    submit.disabled = input.value !== id;
  }
}

async function controlProject(id, action, btn) {
  if (!id || btn?.disabled) return;
  if (btn) btn.disabled = true;
  const label = action === "start" ? "启动" : "停止";
  const spawn = action === "start" && state.detail?.id === id && state.detail.spawnCoordinator === true;
  try {
    const res = await api(`/api/projects/${encodePathPart(id)}/${action}`, {
      method: "POST",
      body: action === "start" ? { spawn_coordinator: spawn } : undefined,
    });
    if (action === "start") {
      const port = res.daemon?.port ? ` · daemon :${res.daemon.port}` : "";
      const coordinator = res.coordinator;
      const detail = coordinator?.spawned ? " · 已新建 CEO 窗口" : coordinator?.bound ? " · 已绑定 CEO 会话" : "";
      toast(`团队已启动${detail}${port}`, "ok");
      if (coordinator?.bound === false) toast("未绑定 CEO 会话，请确认当前窗口", "warn");
      const failed = (res.members || []).filter((m) => m.error);
      if (failed.length) toast(`部分成员启动失败：${failed.map((m) => `${m.id} (${m.error})`).join("；")}`, "error");
    } else {
      toast("团队已停止", "ok");
    }
    await refreshProjectsState();
    if (state.detail?.id === id) scheduleSnapshotRefresh();
  } catch (err) {
    toast(`${label}失败：${errMessage(err)}`, "error");
  } finally {
    if (btn) btn.disabled = false;
  }
}

async function restartMember(projectId, memberId, btn) {
  if (!projectId || !memberId) return;
  if (btn && (btn.disabled || btn.dataset.busy === "1")) return;
  const d = state.detail;
  const label = "↻ 重启";
  if (d?.offline) {
    toast("daemon 离线，请先启动团队再让成员上班", "warn");
    return;
  }
  if (btn) {
    btn.dataset.busy = "1";
    btn.disabled = true;
    btn.textContent = "重启中…";
  }
  try {
    const res = await api(
      `/api/projects/${encodePathPart(projectId)}/members/${encodePathPart(memberId)}/restart`,
      { method: "POST", body: {} }
    );
    if (res?.skipped || res?.restarted === false) {
      toast(`${memberId} 已在线，无需重启`, "info");
    } else {
      toast(`${memberId} 已重新拉起`, "ok");
    }
    if (d && state.detail === d) await refreshSnapshot(d);
  } catch (err) {
    if (err.status === 409) toast(`${memberId} 正在重启中…`, "warn");
    else if (err.status === 404) toast(`重启失败：项目或成员不存在（${errMessage(err)}）`, "error");
    else if (err.status === 502) toast(`重启失败：daemon 不可用（${errMessage(err)}）`, "error");
    else toast(`重启失败：${errMessage(err)}`, "error");
  } finally {
    if (btn) {
      btn.dataset.busy = "";
      btn.disabled = false;
      btn.textContent = label;
    }
  }
}

async function retryMemberQuota(projectId, memberId, btn) {
  const d = state.detail;
  if (!projectId || !memberId || d?.offline || btn.disabled) return;
  btn.disabled = true;
  btn.textContent = "正在重试…";
  try {
    await api(`/api/projects/${encodePathPart(projectId)}/members/${encodePathPart(memberId)}/retry-quota`, {
      method: "POST", body: {},
    });
    toast(`${memberId} 已恢复`, "ok");
  } catch (err) {
    toast(`配额重试失败（${errMessage(err)}）`, "error");
  } finally {
    btn.disabled = false;
    btn.textContent = "立即重试";
    if (d && state.detail === d) await refreshSnapshot(d);
  }
}

async function stopMember(projectId, memberId, btn) {
  const d = state.detail;
  if (!projectId || !memberId) return;
  if (d?.offline) {
    toast("daemon 离线，请先启动团队再安排下班", "warn");
    return;
  }
  const member = d?.snapshot?.members?.find((m) => m.id === memberId);
  const label = memberTitle(member || { id: memberId });
  const ok = await confirmDialog({
    title: "安排下班",
    desc: `确定让「${label}」临时下班并关闭其窗格？进行中的任务将重新入队，下次启动团队仍会默认拉起。`,
    confirmLabel: "确认下班",
  });
  if (!ok) return;
  if (btn) btn.disabled = true;
  try {
    const res = await api(
      `/api/projects/${encodePathPart(projectId)}/members/${encodePathPart(memberId)}/stop`,
      { method: "POST", body: {} }
    );
    if (res?.stopped === false) {
      const reason = res?.warning || res?.skipped || "成员已下班";
      toast(`${label} 未变动：${reason === "offline" ? "成员已下班" : reason}`, "warn");
    } else {
      const requeued = Array.isArray(res?.requeued_jobs) ? res.requeued_jobs.length : 0;
      const extra = requeued ? ` · 已重新入队 ${requeued} 个任务` : "";
      toast(`${label} 已下班${extra}`, "ok");
    }
    if (res?.warning && res?.stopped !== false) {
      toast(String(res.warning).startsWith("pane_close_failed") ? "成员已下班，但 Pane 关闭失败" : res.warning, "warn");
    }
    if (d && state.detail === d) await refreshSnapshot(d);
  } catch (err) {
    if (err.status === 404 || err.status === 501) {
      toast("当前 daemon 版本尚未支持该操作", "warn");
    } else if (err.status === 409) {
      const code = String(err.code || err.data?.error || "");
      if (code.includes("coordinator")) toast("协调员受保护，不能下班；请改用「停止团队」", "warn");
      else if (code.includes("approver")) toast("审批员受保护，不能下班", "warn");
      else toast(`操作失败：${errMessage(err)}`, "warn");
    } else {
      toast(`安排下班失败：${errMessage(err)}`, "error");
    }
  } finally {
    if (btn) btn.disabled = false;
  }
}

async function leaveMember(projectId, memberId, btn) {
  const d = state.detail;
  if (!projectId || !memberId) return;
  if (d?.offline) {
    toast("daemon 离线，请先启动团队再安排放假", "warn");
    return;
  }
  const member = d?.snapshot?.members?.find((m) => m.id === memberId);
  const label = memberTitle(member || { id: memberId });
  const ok = await confirmDialog({
    title: "安排放假",
    desc: `确定让「${label}」放假？将关闭其窗格并标记 on_leave，下次启动团队不会默认拉起（可随时点「上班」恢复）。`,
    confirmLabel: "确认放假",
  });
  if (!ok) return;
  if (btn) btn.disabled = true;
  try {
    await api(`/api/projects/${encodePathPart(projectId)}/members/${encodePathPart(memberId)}/leave`, {
      method: "POST",
      body: {},
    });
    toast(`${label} 已放假（启动团队将跳过）`, "ok");
    if (d && state.detail === d) await refreshSnapshot(d);
  } catch (err) {
    toast(`安排放假失败：${errMessage(err)}`, "error");
  } finally {
    if (btn) btn.disabled = false;
  }
}

async function dismissMember(projectId, memberId, btn) {
  const d = state.detail;
  if (!projectId || !memberId) return;
  const member = d?.snapshot?.members?.find((m) => m.id === memberId);
  const label = memberTitle(member || { id: memberId });
  const offlineProject = d?.offline === true;
  const ok = await confirmDialog({
    title: "开除成员",
    desc: offlineProject
      ? `确定将「${label}」从本地团队编制（team.json）中永久移除？daemon 当前离线，移除后在下次启动团队时生效。`
      : `确定将「${label}」永久移出团队（从 team.json 删除并关闭窗格）？进行中的任务会重新入队。`,
    confirmLabel: "确认开除",
    danger: true,
  });
  if (!ok) return;
  if (btn) btn.disabled = true;
  try {
    const res = await api(
      `/api/projects/${encodePathPart(projectId)}/members/${encodePathPart(memberId)}/dismiss`,
      { method: "POST", body: {} }
    );
    const requeued = Array.isArray(res?.requeued_jobs) ? res.requeued_jobs.length : 0;
    const suffix = res?.daemon_offline ? "（daemon 离线，已写入本地编制）" : "";
    toast(`${label} 已移出团队${requeued ? ` · 已重入队 ${requeued} 个任务` : ""}${suffix}`, "ok");
    if (res?.warning) toast(String(res.warning), "warn");
    if (d && state.detail === d) {
      await refreshSnapshot(d);
      loadDetailTeam(d);
    }
    refreshProjectsState();
  } catch (err) {
    const code = String(err?.code || err?.data?.error || "");
    const reason = MEMBER_DISMISS_ERROR_TEXT[code];
    if (code === "daemon_unavailable" || code === "roster_unavailable" || err.status === 503) {
      toast(`开除失败：${reason || errMessage(err)}`, "warn");
    } else if (reason) {
      toast(`开除失败：${reason}`, "error");
    } else {
      toast(`开除成员失败：${errMessage(err)}`, "error");
    }
  } finally {
    if (btn) btn.disabled = false;
  }
}

const MEMBER_BIND_ERROR_TEXT = {
  invalid_pane_id: "Pane ID 无效",
  invalid_window_id: "Window ID 无效",
  pane_not_found: "窗格不存在或已关闭",
  pane_unverifiable: "无法通过 Runtime 校验该窗格，请稍后重试",
  pane_window_conflict: "该窗格属于其他窗口，请切换到对应窗口后重试",
  pane_already_bound: "该窗格已绑定其他成员",
  stale_pebrel_instance: "Pebrel 实例已过期，请刷新页面或重启 Pebrel",
  approver_protected: "审批员由内置引擎承担，不能绑定窗格",
  coordinator_protected: "协调员受保护，不能改绑",
  member_control_in_progress: "该成员正在执行其他操作，请稍后重试",
  daemon_unavailable: "daemon 离线，启动团队后可绑定",
};

const MEMBER_DISMISS_ERROR_TEXT = {
  coordinator_protected: "协调员受保护，不能开除",
  approver_protected: "审批引擎受保护，不能开除",
  daemon_unavailable: "无法确认 daemon 是否离线，暂不能开除；请重试",
  roster_unavailable: "本地编制不可读，暂不能开除；请重试",
  member_control_in_progress: "该成员正在执行其他操作，请稍后重试",
};

async function bindMember(projectId, memberId, btn, mode = "current") {
  const d = state.detail;
  if (!projectId || !memberId) return;
  const member = d?.snapshot?.members?.find((m) => m.id === memberId);
  const label = memberTitle(member || { id: memberId });
  if (d?.offline) {
    toast("daemon 离线，请先启动团队再绑定窗格", "warn");
    return;
  }
  let body = {};
  if (mode === "specified") {
    const value = await promptDialog({
      title: "指定窗格绑定",
      desc: `为「${label}」指定 Pebrel 窗格编号（Pane ID）。`,
      label: "Pane ID",
      placeholder: "例如 3",
      confirmLabel: "绑定",
      validate: (v) => {
        if (!v) return "请输入 Pane ID";
        if (!/^\d+$/.test(v) || Number(v) < 1) return "Pane ID 需为正整数";
        return "";
      },
    });
    if (!value) return;
    body = { pane_id: Number(value) };
  }
  if (btn) btn.disabled = true;
  try {
    const res = await api(`/api/projects/${encodePathPart(projectId)}/members/${encodePathPart(memberId)}/bind`, {
      method: "POST",
      body,
    });
    const paneText = res?.pane_id != null ? ` Pane #${res.pane_id}` : "";
    toast(`${label} 已绑定${paneText}`, "ok");
    if (res?.warning) toast(String(res.warning), "warn");
    if (d && state.detail === d) {
      await refreshSnapshot(d);
      loadDetailApprovalConfig(d);
    }
  } catch (err) {
    const code = String(err?.code || err?.data?.error || "");
    const reason = MEMBER_BIND_ERROR_TEXT[code];
    if (code === "daemon_unavailable" || err.status === 404 || err.status === 501) {
      toast(reason || "daemon 或 Hub 版本不支持绑定窗格", "warn");
    } else if (reason) {
      toast(`绑定失败：${reason}`, "error");
    } else {
      toast(`绑定失败：${errMessage(err)}`, "error");
    }
  } finally {
    if (btn) btn.disabled = false;
  }
}

function detailJob(id) {
  const jobs = Array.isArray(state.detail?.snapshot?.jobs) ? state.detail.snapshot.jobs : [];
  return jobs.find((j) => j.id === id) || null;
}

function collectJobEdit(job, form) {
  const value = (name) => form.querySelector(`[name="${name}"]`)?.value ?? "";
  const title = value("title").trim();
  if (!title) {
    toast("标题不能为空", "warn");
    return null;
  }
  const role = value("role").trim();
  if (!role) {
    toast("角色不能为空", "warn");
    return null;
  }
  const priorityRaw = value("priority").trim();
  const summary = value("summary");
  const patch = {};
  if (title !== String(job.title || "").trim()) patch.title = title;
  if (role !== String(job.role || "").trim()) patch.role = role;
  if (priorityRaw !== "") {
    const priority = Number(priorityRaw);
    if (!Number.isFinite(priority)) {
      toast("优先级需为数字", "warn");
      return null;
    }
    if (priority !== Number(job.priority)) patch.priority = priority;
  }
  if (summary !== String(job.summary || "")) patch.summary = summary;
  return patch;
}

function jobApi(id) {
  return `/api/projects/${encodePathPart(state.detail.id)}/jobs/${encodePathPart(id)}`;
}

async function saveJobEdit(btn) {
  const d = state.detail;
  const id = btn?.dataset.id;
  const job = detailJob(id);
  const form = btn?.closest(".job-edit-form");
  if (!d || !job || !form) return;
  const patch = collectJobEdit(job, form);
  if (patch === null) return;
  if (Object.keys(patch).length === 0) {
    d.jobEditId = null;
    paintSnapshotSections(d);
    toast("没有修改", "info");
    return;
  }
  btn.disabled = true;
  try {
    await api(jobApi(id), { method: "PATCH", body: patch });
    d.jobEditId = null;
    toast("任务已更新", "ok");
    await refreshSnapshot(d);
  } catch (err) {
    if (err.status === 409) {
      d.jobEditId = null;
      toast("任务已开始或已完成，不可编辑", "warn");
      await refreshSnapshot(d);
    } else {
      btn.disabled = false;
      toast(`保存失败：${errMessage(err)}`, "error");
    }
  }
}

async function deleteJob(id, btn) {
  const d = state.detail;
  if (!d || !id) return;
  const label = detailJob(id)?.title || id;
  const ok = await confirmDialog({
    title: "删除任务",
    desc: `确定删除任务「${label}」？仅 queued 任务可删除，此操作不可撤销。`,
    confirmLabel: "删除",
    danger: true,
  });
  if (!ok) return;
  if (btn) btn.disabled = true;
  try {
    await api(jobApi(id), { method: "DELETE" });
    if (d.jobEditId === id) d.jobEditId = null;
    toast("任务已删除", "ok");
    await refreshSnapshot(d);
  } catch (err) {
    if (err.status === 409) {
      toast("任务已开始或已完成，不可删除", "warn");
      await refreshSnapshot(d);
    } else {
      if (btn) btn.disabled = false;
      toast(`删除失败：${errMessage(err)}`, "error");
    }
  }
}

async function activateJob(id, btn) {
  const d = state.detail;
  if (!d || !id) return;
  if (btn) btn.disabled = true;
  try {
    await api(jobApi(id), { method: "PATCH", body: { role: "pm" } });
    toast("已交 PM 激活", "ok");
    await refreshSnapshot(d);
  } catch (err) {
    if (err.status === 409) {
      toast("任务已开始或已完成，不可编辑", "warn");
      await refreshSnapshot(d);
    } else {
      if (btn) btn.disabled = false;
      toast(`激活失败：${errMessage(err)}`, "error");
    }
  }
}

function jobModalMount() {
  return document.getElementById("job-modal-mount");
}

function openJobModal() {
  const d = state.detail;
  if (!d) return;
  d.jobModal = { values: {}, error: "", saving: false };
  let mount = jobModalMount();
  if (!mount) {
    mount = document.createElement("div");
    mount.id = "job-modal-mount";
    mount.addEventListener("click", (e) => {
      if (e.target?.id === "job-modal") closeJobModal();
    });
    document.body.appendChild(mount);
  }
  paintJobModal(d);
}

function closeJobModal() {
  const d = state.detail;
  jobModalMount()?.remove();
  if (d) d.jobModal = null;
}

function paintJobModal(d) {
  const mount = jobModalMount();
  if (!mount || !d) return;
  const snap = d.snapshot;
  const roles = (Array.isArray(snap?.members) ? snap.members : [])
    .map((m) => String(m?.role || "").trim())
    .filter(Boolean);
  const runs = (Array.isArray(snap?.runs) ? snap.runs : []).map((r) => r?.id).filter(Boolean);
  const jobs = Array.isArray(snap?.jobs) ? snap.jobs : [];
  const modal = d.jobModal || { values: {}, error: "", saving: false };
  mount.innerHTML = renderJobModal({ roles, runs, jobs, values: modal.values, saving: modal.saving, error: modal.error });
  mount.querySelector('input[name="title"]')?.focus();
}

function collectJobModalForm(form) {
  const fd = new FormData(form);
  const priorityRaw = String(fd.get("priority") ?? "").trim();
  return {
    title: String(fd.get("title") || "").trim(),
    run_id: String(fd.get("run_id") || "").trim(),
    role: String(fd.get("role") || "").trim(),
    priority: priorityRaw === "" ? 50 : Number(priorityRaw),
    summary: String(fd.get("summary") || "").trim(),
    depends_on: [...form.querySelectorAll('input[name="depends_on"]:checked')].map((input) => input.value),
  };
}

async function submitJobModal(form) {
  const d = state.detail;
  if (!d) return;
  const modal = d.jobModal || (d.jobModal = { values: {}, error: "", saving: false });
  const values = collectJobModalForm(form);
  modal.values = values;
  const fail = (message) => {
    modal.error = message;
    modal.saving = false;
    paintJobModal(d);
  };
  if (!values.title) return fail("标题必填");
  if (!values.run_id) return fail("所属 Run 必填");
  if (!Number.isFinite(values.priority)) return fail("优先级需为数字");
  modal.error = "";
  modal.saving = true;
  paintJobModal(d);
  const body = {
    run_id: values.run_id,
    title: values.title,
    role: values.role || "backlog",
    priority: values.priority,
    depends_on: values.depends_on,
  };
  if (values.summary) body.summary = values.summary;
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/jobs`, { method: "POST", body });
    const jobId = res?.job?.id;
    closeJobModal();
    toast(jobId ? `已创建任务 ${jobId}` : "任务已创建", "ok");
    await refreshSnapshot(d);
  } catch (err) {
    if (state.detail === d) fail(`创建失败：${errMessage(err)}`);
  }
}

function scrollToJob(jobId) {
  if (!jobId) return;
  const row = document.querySelector(`#jobs-inner .job-row[data-id="${CSS.escape(jobId)}"]`);
  if (!row) {
    toast(`任务 ${jobId} 不在当前任务池`, "warn");
    return;
  }
  const group = row.closest("details.history-group");
  if (group && !group.open) {
    group.open = true;
    if (state.detail && group.dataset.run) state.detail.openHistoryRuns.add(group.dataset.run);
  }
  row.scrollIntoView({ behavior: "smooth", block: "center" });
  row.classList.remove("job-row-flash");
  void row.offsetWidth;
  row.classList.add("job-row-flash");
  clearTimeout(row._flashTimer);
  row._flashTimer = setTimeout(() => row.classList.remove("job-row-flash"), 1800);
}

async function refreshProjectsState() {
  try {
    const res = await api("/api/projects");
    state.projects = Array.isArray(res.projects) ? res.projects : [];
    if (state.route.name === "overview") paintOverviewList();
    paintQuickSwitch();
    syncApprovalBadge();
    scheduleActiveRuns();
    syncDetailProject();
  } catch {}
}

function removeApprovals(projectId, ids) {
  const set = new Set(ids);
  state.approvals = state.approvals.filter((a) => !(a.project_id === projectId && set.has(a.id)));
  syncApprovalBadge();
  if (state.route.name === "overview") paintOverviewList();
  if (state.approvalsDrawer) paintApprovalsDrawer();
  syncPendingToDetail();
}

async function decideApproval(projectId, approvalId, status, btn) {
  if (!projectId || !approvalId || !status || btn?.disabled) return;
  if (btn) btn.disabled = true;
  const verb = status === "allowed" ? "批准" : status === "denied" ? "拒绝" : "忽略";
  try {
    await api(`/api/approvals/${encodePathPart(projectId)}/${encodePathPart(approvalId)}/decide`, {
      method: "POST",
      body: { status },
    });
    removeApprovals(projectId, [approvalId]);
    toast(`已${verb}`, "ok");
  } catch (err) {
    toast(`${verb}失败：${errMessage(err)}`, "error");
  } finally {
    if (btn) btn.disabled = false;
  }
}

const APPROVAL_MODE_TEXT = { "auto-safe": "自动安全", smart: "智能审批", manual: "手动审批" };
const SIMILAR_ERROR_TEXT = {
  pattern_not_allowlistable: "该审批无法提取可泛化的放行规则",
  allow_similar_requires_allowed: "放行同类必须先批准该审批",
  approval_not_found: "审批已不存在（可能已被处理）",
};

async function decideSimilar(el) {
  const projectId = el?.dataset?.project;
  const approvalId = el?.dataset?.approval;
  if (!projectId || !approvalId || el.disabled) return;
  const scope = el.closest(".approval-item")?.querySelector('[data-role="allow-scope"]')?.value || "project";
  el.disabled = true;
  try {
    const res = await api(`/api/approvals/${encodePathPart(projectId)}/${encodePathPart(approvalId)}/decide`, {
      method: "POST",
      body: { status: "allowed", allow_similar: true, scope },
    });
    const cascaded = Array.isArray(res.cascaded_ids) ? res.cascaded_ids : [];
    removeApprovals(projectId, [approvalId, ...cascaded]);
    if (cascaded.length > 0) toast(`已放行 ${cascaded.length} 条同类待审`, "ok");
    else toast("已批准；当前没有同类待审事项", "ok");
    if (state.approvalsDrawer) scheduleAllowlistRefresh();
  } catch (err) {
    const reason = SIMILAR_ERROR_TEXT[err?.code] || errMessage(err);
    toast(`放行同类失败：${reason}`, "error");
  } finally {
    if (el.isConnected) el.disabled = false;
  }
}

async function switchApprovalMode(el) {
  const d = state.detail;
  if (!d || el?.disabled || d.approvalSwitching) return;
  const mode = el.dataset.mode;
  if (!mode) return;
  const cfg = d.approvalConfig;
  const current = cfg ? String(cfg.mode || cfg.approval_mode || "") : "";
  if (current === mode) return;
  if (cfg?.daemon_offline === true) {
    toast("daemon 离线，模式将在启动后生效；请到「团队配置」保存", "warn");
    return;
  }
  let paneAction = null;
  if (current === "smart" && mode !== "smart") {
    const choice = await choiceDialog({
      title: "离开智能审批模式",
      desc: `切换到「${APPROVAL_MODE_TEXT[mode] || mode}」后，审批员窗格不再承担判定工作。请选择窗格处置方式：`,
      choices: [
        { label: "关闭审批员窗格", value: "close", kind: "primary", autofocus: true },
        { label: "保留窗格待命", value: "park", kind: "ghost" },
        { label: "取消", value: "cancel", kind: "ghost" },
      ],
    });
    if (!choice || choice === "cancel") return;
    paneAction = choice;
  }
  d.approvalSwitching = true;
  el.disabled = true;
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/approval/config`, {
      method: "PUT",
      body: { mode, ...(paneAction ? { approver_pane_action: paneAction } : {}) },
    });
    d.approvalConfig = { ...(d.approvalConfig || {}), ...res };
    d.approvalConfigError = "";
    d.approvalConfigLoading = false;
    if (d.team) {
      d.team.approval_mode = mode;
      if (!d.teamDirty) paintTeam(d);
    }
    patchApprovalModeBar(d);
    const label = APPROVAL_MODE_TEXT[mode] || mode;
    if (res.daemon_offline === true) {
      toast(`已保存「${label}」，daemon 离线，启动后生效`, "warn");
    } else {
      const action = res.approver_pane_result?.action;
      const paneText =
        action === "close"
          ? "审批员窗格已关闭"
          : action === "park"
          ? "审批员窗格已保留待命"
          : action === "kept"
          ? "审批员窗格保持不变"
          : "";
      toast(`已切换到「${label}」${paneText ? ` · ${paneText}` : ""}`, "ok");
    }
    refreshProjectsState();
    scheduleSnapshotRefresh();
  } catch (err) {
    const reason =
      err?.code === "invalid_approval_mode"
        ? "无效的审批模式"
        : err?.code === "invalid_approval_policy"
        ? `审批策略校验失败：${errMessage(err)}`
        : errMessage(err);
    toast(`切换失败：${reason}`, "error");
  } finally {
    d.approvalSwitching = false;
    patchApprovalModeBar(d);
  }
}

const CONPTY_ERROR_TEXT = {
  approver_conpty_mode_unsupported: "当前审批模式不需要兜底窗格；请先切换到智能审批",
  approver_runtime_unavailable: "Runtime 不可用，无法操作 ConPTY 窗格",
  approver_conpty_open_unsupported: "当前 Runtime 不支持开启 ConPTY 窗格",
  approver_conpty_close_unsupported: "当前 Runtime 不支持关闭 ConPTY 窗格",
  approver_conpty_open_failed: "兜底窗格开启失败，可重试",
  approver_conpty_close_failed: "兜底窗格关闭失败，绑定已保留，可重试",
  approver_state_write_failed: "审批状态写入失败，请重试",
  approval_update_unconfirmed: "审批操作结果未确认，请稍后刷新确认",
  daemon_offline: "daemon 离线，启动团队后可操作",
  invalid_approver_conpty_enabled: "无效的 ConPTY 开关参数",
};

async function toggleApprovalConpty(el) {
  const d = state.detail;
  if (!d || el?.disabled || d.approvalConptyBusy) return;
  const enabled = el.dataset.enabled === "true";
  if (d.approvalConfig?.daemon_offline === true) {
    toast("daemon 离线，启动团队后可操作兜底窗格", "warn");
    return;
  }
  d.approvalConptyBusy = true;
  el.disabled = true;
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/approval/conpty`, {
      method: "PUT",
      body: { enabled },
    });
    d.approvalConfig = { ...(d.approvalConfig || {}), ...res };
    d.approvalConfigError = "";
    patchApprovalModeBar(d);
    const stateText = CONPTY_STATE_META_TEXT(res?.conpty?.state) || "";
    toast(enabled ? `已请求开启审批兜底窗格${stateText ? ` · ${stateText}` : ""}` : `已请求关闭审批兜底窗格${stateText ? ` · ${stateText}` : ""}`, "ok");
    scheduleApprovalConfigRefresh();
    scheduleSnapshotRefresh();
    refreshProjectsState();
  } catch (err) {
    const code = String(err?.code || err?.data?.error || "");
    const reason = CONPTY_ERROR_TEXT[code] || errMessage(err);
    toast(`ConPTY ${enabled ? "开启" : "关闭"}失败：${reason}`, code === "daemon_offline" ? "warn" : "error");
    scheduleApprovalConfigRefresh();
  } finally {
    d.approvalConptyBusy = false;
    patchApprovalModeBar(d);
  }
}

function CONPTY_STATE_META_TEXT(state) {
  return (
    {
      open: "窗口已开启",
      opening: "正在开启",
      closing: "正在关闭",
      closed: "窗口已关闭",
      failed: "操作失败",
      unavailable: "不可用",
    }[state] || ""
  );
}

async function focusPane(paneRaw, windowId = null) {
  const d = state.detail;
  if (!d) return;
  if (paneRaw == null || paneRaw === "") {
    toast("该成员未绑定 Pane，请先启动团队", "warn");
    return;
  }
  const paneId = Number(paneRaw);
  if (!Number.isInteger(paneId) || paneId < 0) return;
  try {
    const windowQuery = windowId == null ? "" : `?${new URLSearchParams({ window: windowId })}`;
    await api(`/api/projects/${encodePathPart(d.id)}/focus/${paneId}${windowQuery}`, { method: "POST" });
    toast(`已聚焦 Pane #${paneId}`, "ok");
  } catch (err) {
    toast(`聚焦失败：${errMessage(err)}`, "error");
  }
}

function addTeamRow() {
  const rows = document.getElementById("team-rows");
  if (!rows) return;
  const tmp = document.createElement("div");
  tmp.innerHTML = renderTeamRow(
    { id: "", role: "", cli: "qodercli", model: "default", mode: "auto", effort: "high", approve: "mailbox" },
    ""
  );
  const row = tmp.firstElementChild;
  rows.appendChild(row);
  row.querySelector('input[name="id"]')?.focus();
}

function collectTeam(d) {
  const rows = $$("#team-rows .team-row");
  const base = new Map((d.team?.members || []).map((m) => [m.id, m]));
  const members = rows.map((row) => {
    const get = (name) => row.querySelector(`[name="${name}"]`);
    const val = (name) => (get(name)?.value ?? "").trim();
    const numOrNull = (name) => {
      const v = val(name);
      return v === "" ? null : Number(v);
    };
    const orig = base.get(row.dataset.origId) || {};
    return {
      ...orig,
      id: val("id"),
      role: val("role"),
      cli: val("cli"),
      model: val("model") || "default",
      mode: val("mode") || null,
      effort: val("effort") || null,
      pane_id: numOrNull("pane_id"),
      persona: get("persona")?.value ?? "",
      is_coordinator: !!get("is_coordinator")?.checked,
      is_approver: !!get("is_approver")?.checked,
      approve: val("approve") || null,
    };
  });
  const team = { ...(d.team || {}), members };
  const teamName = (document.getElementById("team-name")?.value || "").trim();
  const group = (document.getElementById("team-group")?.value || "").trim();
  const guard = (document.getElementById("team-llm-guard")?.value || "").trim();
  if (teamName) team.team_name = teamName;
  else delete team.team_name;
  if (group) team.group = group;
  else delete team.group;
  if (guard) team.llm_guard = guard;
  else delete team.llm_guard;

  const modeSelect = document.querySelector('#team-inner select[name="approval_mode"]');
  if (modeSelect) team.approval_mode = modeSelect.value || "auto-safe";
  const origPolicy =
    d.team?.approval_policy && typeof d.team.approval_policy === "object" && !Array.isArray(d.team.approval_policy)
      ? d.team.approval_policy
      : {};
  const policy = { ...origPolicy };
  const field = (name) => document.querySelector(`#team-inner [name="${name}"]`);
  for (const key of ["block_all_git_push", "allow_session_rules_in_manual", "optional_http_review", "unattended_mode"]) {
    const el = field(key);
    if (!el) continue;
    if (el.checked) policy[key] = true;
    else if (key in origPolicy) policy[key] = false;
    else delete policy[key];
  }
  for (const key of ["escalation_timeout_sec", "max_consecutive_denies_per_job"]) {
    const el = field(key);
    if (!el) continue;
    const raw = String(el.value || "").trim();
    if (!raw) {
      delete policy[key];
      continue;
    }
    const num = Number(raw);
    if (Number.isFinite(num)) policy[key] = Math.trunc(num);
  }
  for (const key of ["protected_branches", "protected_cleanup_paths"]) {
    const el = field(key);
    if (!el) continue;
    const list = String(el.value || "")
      .split(",")
      .map((item) => item.trim())
      .filter(Boolean);
    if (list.length) policy[key] = list;
    else delete policy[key];
  }
  const rootsEl = field("extra_write_roots");
  if (rootsEl) {
    const roots = String(rootsEl.value || "")
      .split(/\r?\n/)
      .map((item) => item.trim())
      .filter(Boolean);
    if (roots.length) policy.extra_write_roots = roots;
    else delete policy.extra_write_roots;
  }
  if (Object.keys(policy).length > 0) team.approval_policy = policy;
  else delete team.approval_policy;
  return team;
}

async function saveTeam(btn, { quiet = false } = {}) {
  const d = state.detail;
  if (!d || btn?.disabled) return false;
  const team = collectTeam(d);
  if (team.members.length === 0) {
    toast("至少保留一个成员", "error");
    return false;
  }
  if (btn) btn.disabled = true;
  d.teamSaving = true;
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/team`, { method: "PUT", body: { team } });
    d.team = res.team || team;
    d.teamErrors = [];
    d.teamError = "";
    d.teamSaving = false;
    paintTeam(d);
    if (!quiet) toast(`团队已保存${res.applied_to_daemon ? "，并同步 daemon" : ""}`, "ok");
    scheduleSnapshotRefresh();
    loadDetailApprovalConfig(d);
    refreshProjectsState();
    return true;
  } catch (err) {
    d.teamSaving = false;
    const list = err.data?.errors;
    if (Array.isArray(list) && list.length) {
      d.teamErrors = list;
      const box = document.getElementById("team-errors");
      if (box) {
        box.innerHTML = renderTeamErrorList(list);
        box.scrollIntoView({ block: "nearest", behavior: "smooth" });
      }
    }
    toast(`保存失败：${errMessage(err)}`, "error");
    return false;
  } finally {
    if (btn) btn.disabled = false;
  }
}

async function saveGroup(btn) {
  const d = state.detail;
  if (!d || btn?.disabled) return;
  const group = (document.getElementById("team-group")?.value || "").trim();
  if (!group) {
    toast("分组名称不能为空", "warn");
    return;
  }
  btn.disabled = true;
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}`, { method: "PATCH", body: { group } });
    const project = { ...(d.project || {}), ...(res.project || {}), group };
    d.project = project;
    if (d.team) d.team.group = group;
    if (d.teamBaseline) {
      try {
        const base = JSON.parse(d.teamBaseline);
        if (group) base.group = group;
        else delete base.group;
        d.teamBaseline = JSON.stringify(base);
        markTeamDirty(d);
      } catch {}
    }
    const idx = state.projects.findIndex((p) => p.id === d.id);
    if (idx >= 0) state.projects[idx] = { ...state.projects[idx], ...(res.project || {}), group };
    patchHero(d);
    toast(`分组已保存：${group}`, "ok");
  } catch (err) {
    toast(`保存分组失败：${errMessage(err)}`, "error");
  } finally {
    btn.disabled = false;
  }
}

async function openReport(runId, name, { inline: inlineOpt = null } = {}) {
  const d = state.detail;
  if (!d) return;
  if (!(await guardTeamDirty("打开报告"))) return;
  if (state.settings) closeSettings();
  if (state.approvalsDrawer) closeApprovalsDrawer();
  closeScriptLog();
  const canInline = window.innerWidth > 900 && !!document.getElementById("report-reader");
  const inline = inlineOpt == null ? canInline && normalizeTab(d.tab) === "reports" : inlineOpt === true && canInline;
  const apply = (next) => {
    if (state.detail !== d) return;
    if (inline) {
      d.reportInline = next;
      paintReportReader(d);
    } else {
      d.report = next;
      paintDrawer(d.report);
    }
  };
  apply({ run_id: runId, name, markdown: "", loading: true, error: "" });
  try {
    const res = await api(
      `/api/projects/${encodePathPart(d.id)}/reports/${encodePathPart(runId)}/${encodePathPart(name)}`
    );
    apply({ run_id: runId, name, markdown: res.markdown || "", loading: false, error: "" });
  } catch (err) {
    apply({ run_id: runId, name, loading: false, error: errMessage(err) });
  }
}

function currentReport() {
  const d = state.detail;
  if (!d) return null;
  return d.report || d.reportInline;
}

function openReportFullscreen() {
  const report = currentReport();
  if (!report?.markdown) return;
  const win = window.open("", "_blank");
  if (!win) {
    toast("浏览器拦截了新窗口，请允许弹窗后重试", "warn");
    return;
  }
  const title = `${report.name || "报告"} · ${report.run_id || ""}`.trim();
  win.opener = null;
  win.document.write(`<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>${esc(title)}</title>
<style>
  :root{color-scheme:dark}
  body{margin:0;background:#171a21;color:#d7dbe3;font:15px/1.7 -apple-system,"Segoe UI","PingFang SC","Microsoft YaHei",sans-serif}
  main{max-width:920px;margin:0 auto;padding:32px 24px 80px}
  h1,h2,h3{color:#f2f4f8;line-height:1.3}
  code,pre{font-family:ui-monospace,"Cascadia Code",Consolas,monospace;background:#232733;border-radius:4px}
  code{padding:2px 5px;font-size:.9em}
  pre{padding:14px;overflow:auto}
  pre code{padding:0;background:none}
  a{color:#7fb3ff}
  table{border-collapse:collapse}
  td,th{border:1px solid #333a49;padding:6px 10px}
  blockquote{margin:0;padding:4px 14px;border-left:3px solid #4a5468;color:#a7aeba}
  img{max-width:100%}
</style></head><body><main class="markdown">${renderMarkdown(report.markdown)}</main></body></html>`);
  win.document.close();
}

async function sendCompose(form) {
  const d = state.detail;
  if (!d) return;
  const fd = new FormData(form);
  const body = String(fd.get("body") || "").trim();
  const toId = String(fd.get("to_id") || "");
  const threadId = String(fd.get("thread_id") || "general");
  if (!body) return;
  if (!toId) {
    toast("请选择收件人", "warn");
    return;
  }
  const btn = form.querySelector('button[type="submit"]');
  if (btn) btn.disabled = true;
  try {
    const res = await api(`/api/projects/${encodePathPart(d.id)}/messages`, {
      method: "POST",
      body: { thread_id: threadId, from_id: "human", to_id: toId, kind: "chat", body },
    });
    if (res.message) upsertMessage(d, res.message);
    const ta = form.querySelector('textarea[name="body"]');
    if (ta) {
      ta.value = "";
      ta.focus();
    }
    toast("消息已发送", "ok");
  } catch (err) {
    toast(`发送失败：${errMessage(err)}`, "error");
  } finally {
    if (btn) btn.disabled = false;
  }
}

async function refreshCurrent() {
  if (!(await guardTeamDirty("刷新当前页面"))) return;
  if (!state.started) {
    const ok = await checkAuthStatus();
    if (ok) startData();
    return;
  }
  const r = currentRoute();
  if (r.name === "overview") {
    state.overviewLoaded = false;
    await loadOverview();
  } else {
    await loadDetail(r.id);
  }
  refreshApprovals();
  toast("已刷新", "ok");
}

async function onOpenAuth() {
  if (state.auth.required && !state.auth.authed) {
    showAuthGate();
    return;
  }
  const ok = await checkAuthStatus();
  if (!ok) return;
  toast(state.auth.remote ? "远程会话有效" : "本机直连，无需配对", "ok");
}

async function onDocumentClick(e) {
  const el = e.target.closest("[data-action]");
  if (!el || !["card-menu", "hero-menu", "member-menu"].includes(el.dataset.action)) closeFloatMenu();
  if (!el) return;
  const action = el.dataset.action;
  switch (action) {
    case "card-menu":
      if (floatMenu.trigger === el) closeFloatMenu({ restoreFocus: true });
      else openCardMenu(el);
      break;
    case "hero-menu":
      if (floatMenu.trigger === el) closeFloatMenu({ restoreFocus: true });
      else openHeroMenu(el);
      break;
    case "member-menu":
      if (floatMenu.trigger === el) closeFloatMenu({ restoreFocus: true });
      else openMemberMenu(el);
      break;
    case "edit-group": {
      setDetailTab("team");
      requestAnimationFrame(() => {
        const input = document.getElementById("team-group");
        input?.focus();
        input?.scrollIntoView({ block: "center" });
      });
      break;
    }
    case "member-card": {
      const pane = String(el.dataset.pane || "");
      if (pane === "") {
        const m = detailMember(el.dataset.id);
        toast(
          m?.is_approver || m?.id === "approver"
            ? "内置审批引擎不占用窗格，可在「审批模式」栏查看状态"
            : state.detail?.offline
            ? "daemon 离线，请先启动团队再绑定窗格"
            : "该成员暂无 Pane，可在 ⋯ 菜单中绑定窗格",
          "warn"
        );
        break;
      }
      await openTerminal(el.dataset.id, pane, el.dataset.role);
      break;
    }
    case "member-focus":
      await focusPane(el.dataset.pane, detailMember(el.dataset.member)?.window_id);
      break;
    case "retry-member-quota":
      await retryMemberQuota(el.dataset.project, el.dataset.member, el);
      break;
    case "member-stop":
      await stopMember(el.dataset.project, el.dataset.member, el);
      break;
    case "member-leave":
      await leaveMember(el.dataset.project, el.dataset.member, el);
      break;
    case "member-dismiss":
      await dismissMember(el.dataset.project, el.dataset.member, el);
      break;
    case "ack-all-messages": {
      const d = state.detail;
      if (!d?.id) break;
      el.disabled = true;
      try {
        const res = await api(`/api/projects/${encodePathPart(d.id)}/messages/ack-all`, { method: "POST", body: {} });
        toast(`已清空 ${res?.acked_count ?? 0} 条待签收消息`, "ok");
        await refreshSnapshot(d);
      } catch (err) {
        toast(`清空失败：${errMessage(err)}`, "error");
      } finally {
        el.disabled = false;
      }
      break;
    }
    case "archive-completed-runs": {
      const d = state.detail;
      if (!d?.id) break;
      const ok = await confirmDialog({
        title: "归档已完成任务",
        desc: "将所有已完成的 Run 归档，概览进度将归零以便开启新一轮任务（历史记录可随时点「显示已归档」查看）。",
        confirmLabel: "确认归档",
      });
      if (!ok) break;
      el.disabled = true;
      try {
        const res = await api(`/api/projects/${encodePathPart(d.id)}/runs/archive-completed`, { method: "POST", body: {} });
        toast(`已归档 ${res?.count ?? 0} 个已完成 Run`, "ok");
        await refreshSnapshot(d);
      } catch (err) {
        toast(`归档失败：${errMessage(err)}`, "error");
      } finally {
        el.disabled = false;
      }
      break;
    }
    case "toggle-archived-jobs": {
      const d = state.detail;
      if (!d) break;
      d.showArchivedJobs = !d.showArchivedJobs;
      patchJobs(d, { force: true });
      break;
    }
    case "member-bind":
      await bindMember(el.dataset.project, el.dataset.member, el, el.dataset.mode);
      break;
    case "msg-thread": {
      const d = state.detail;
      if (!d) break;
      d.msgThread = el.dataset.thread || "all";
      patchMessages(d);
      break;
    }
    case "copy-report": {
      const report = currentReport();
      if (report?.markdown) await copyToClipboard(report.markdown, "报告 Markdown");
      break;
    }
    case "report-full":
      openReportFullscreen();
      break;
    case "open-approvals":
      openApprovalsDrawer();
      break;
    case "close-approvals":
      closeApprovalsDrawer();
      break;
    case "refresh-approvals":
      await refreshApprovals();
      break;
    case "bottom-more":
      openBottomMore();
      break;
    case "close-bottom-more":
      closeBottomMore();
      break;
    case "detail-tab":
      handleDetailTab(el, e);
      break;
    case "watcher-rules-open":
      if (state.detail) openRecoveryRules(state.detail);
      break;
    case "merge-retry":
      await mergeAction(state.detail, el.dataset.id, "retry");
      break;
    case "merge-cancel":
      await mergeAction(state.detail, el.dataset.id, "cancel");
      break;
    case "watcher-rules-close":
      closeRecoveryRules();
      break;
    case "rule-extra-add":
      addExtraRule();
      break;
    case "rule-extra-del":
      el.closest(".rule-row")?.remove();
      break;
    case "watcher-member-toggle":
      await toggleRecoveryMember(state.detail, el.dataset.member || "");
      break;
    case "watcher-event-filter":
      if (state.detail) setWatcherFilter(state.detail, el.dataset.filter || "all");
      break;
    case "watcher-event-tail":
      if (state.detail) toggleEventTail(state.detail, el.dataset.id || "");
      break;
    case "watcher-row-reset":
      if (state.detail) await resetWatcherRow(state.detail, el.dataset.job || "", el.dataset.member || "");
      break;
    case "watcher-reset-all":
      if (state.detail) await resetAllWatchers(state.detail);
      break;
    case "script-templates-toggle":
      if (state.detail) await toggleScriptTemplates(state.detail);
      break;
    case "script-from-template":
      if (state.detail) openScriptFromTemplate(state.detail, el.dataset.template || "");
      break;
    case "script-new":
      if (state.detail) openScriptEditor(state.detail, { mode: "create" });
      break;
    case "script-reload":
      if (state.detail) await reloadScripts(state.detail);
      break;
    case "script-start":
    case "script-stop":
    case "script-restart":
    case "script-reset":
      if (state.detail) await scriptAction(state.detail, el.dataset.id || "", action.slice("script-".length));
      break;
    case "script-edit":
      if (state.detail) await editScript(state.detail, el.dataset.id || "");
      break;
    case "script-delete":
      if (state.detail) await deleteScript(state.detail, el.dataset.id || "");
      break;
    case "script-log-open":
      if (state.detail) openScriptLog(state.detail, el.dataset.id || "");
      break;
    case "script-log-close":
      closeScriptLog();
      break;
    case "script-copy-logs":
      await copyScriptLogs();
      break;
    case "script-editor-close":
      closeScriptEditor();
      break;
    case "add-project":
      openModal();
      break;
    case "close-modal":
      closeModal();
      break;
    case "overview-view":
      setOverviewView(el.dataset.view);
      break;
    case "open-workspaces":
      setOverviewView("workspaces");
      break;
    case "refresh-workspaces":
      await loadWorkspaces();
      break;
    case "workspace-create":
      openWorkspaceModal();
      break;
    case "workspace-edit":
      openWorkspaceModal(el.dataset.id || "");
      break;
    case "close-workspace-modal":
      closeWorkspaceModal();
      break;
    case "refresh":
      await refreshCurrent();
      break;
    case "open-auth":
      await onOpenAuth();
      break;
    case "check-auth": {
      const ok = await checkAuthStatus();
      if (ok) {
        hideAuthGate();
        startData(true);
      } else {
        toast("仍未通过鉴权，请确认配对码", "warn");
      }
      break;
    }
    case "retry-connect":
      connectSse(true);
      toast("正在重连…", "info");
      break;
    case "remove-project":
      await removeProject(el.dataset.id);
      break;
    case "disband-project":
      openDisbandModal(el.dataset.id);
      break;
    case "close-disband-modal":
      closeDisbandModal();
      break;
    case "start-project":
      await controlProject(el.dataset.id, "start", el);
      break;
    case "stop-project":
      await controlProject(el.dataset.id, "stop", el);
      break;
    case "decide":
      await decideApproval(el.dataset.project, el.dataset.approval, el.dataset.status, el);
      break;
    case "decide-similar":
      await decideSimilar(el);
      break;
    case "approval-mode":
      await switchApprovalMode(el);
      break;
    case "approval-conpty":
      await toggleApprovalConpty(el);
      break;
    case "refresh-approval-config":
      await loadDetailApprovalConfig(state.detail, { silent: false });
      break;
    case "revoke-allowlist":
      await revokeAllowlist(el);
      break;
    case "clear-allowlist":
      await clearAllowlists(el);
      break;
    case "refresh-allowlists":
      await loadApprovalAllowlists();
      break;
    case "job-edit-open": {
      const d = state.detail;
      if (!d || !el.dataset.id) break;
      d.jobEditId = el.dataset.id;
      patchJobs(d, { force: true });
      const input = document.querySelector(
        `.job-row[data-id="${CSS.escape(d.jobEditId)}"] input[name="title"]`
      );
      input?.focus();
      break;
    }
    case "job-edit-cancel": {
      const d = state.detail;
      if (!d) break;
      d.jobEditId = null;
      patchJobs(d, { force: true });
      break;
    }
    case "job-edit-save":
      await saveJobEdit(el);
      break;
    case "job-new":
      openJobModal();
      break;
    case "close-job-modal":
      closeJobModal();
      break;
    case "job-doc":
      await openReport(el.dataset.run, el.dataset.name, { inline: false });
      break;
    case "job-dep-chip":
      scrollToJob(el.dataset.dep);
      break;
    case "jobs-view":
      if (state.detail) setJobsView(state.detail, el.dataset.view);
      break;
    case "dag-select": {
      const d = state.detail;
      if (!d || !el.dataset.id) break;
      selectDagJob(d, el.dataset.id);
      break;
    }
    case "dag-run": {
      const d = state.detail;
      if (!d) break;
      setDagRun(d, el.dataset.run || "");
      break;
    }
    case "dag-protocol": {
      const d = state.detail;
      if (!d || !el.dataset.thread) break;
      d.protocolThreadId = el.dataset.thread;
      d.protocolNodeId = null;
      await setDetailTab("protocol");
      patchProtocol(d);
      break;
    }
    case "protocol-node": {
      const d = state.detail;
      if (!d || !el.dataset.state) break;
      d.protocolNodeId = el.dataset.state;
      patchProtocol(d);
      focusProtocolNode(el.dataset.state);
      break;
    }
    case "protocol-refresh":
      await refreshProtocolData(state.detail);
      break;
    case "protocol-open-dag": {
      const d = state.detail;
      if (!d) break;
      d.dagRunId = el.dataset.run || "";
      d.dagSelectedId = "";
      await setDetailTab("jobs");
      setJobsView(d, "dag");
      break;
    }
    case "protocol-override-open":
      openProtocolOverride(state.detail);
      break;
    case "protocol-override-close":
      closeProtocolOverride();
      break;
    case "protocol-participant-add":
      addParticipantRow();
      break;
    case "protocol-participant-remove":
      el.closest('[data-role="protocol-participant"]')?.remove();
      break;
    case "dag-open": {
      const d = state.detail;
      if (!d) break;
      if (el.dataset.run && el.dataset.name) {
        await openReport(el.dataset.run, el.dataset.name, { inline: false });
      } else {
        toast("该任务未关联 Brief/Report 文档", "warn");
      }
      break;
    }
    case "memory-status": {
      const d = state.detail;
      if (!d) break;
      d.memoryStatus = el.dataset.status || "candidate";
      patchMemory(d);
      loadDetailMemory(d, { silent: true });
      break;
    }
    case "memory-refresh":
      ensureMemoryLoaded(state.detail, { force: true });
      break;
    case "memory-init":
      await initMemorySkeleton(state.detail);
      break;
    case "memory-curate":
      await curateMemory(el.dataset.id, el.dataset.status, el);
      break;
    case "memory-gc-preview":
      await runMemoryGc(true);
      break;
    case "memory-gc":
      await runMemoryGc(false);
      break;
    case "memory-full":
      openMemoryFullscreen();
      break;
    case "open-cmdk":
      cmdk?.toggle();
      break;
    case "job-delete":
      await deleteJob(el.dataset.id, el);
      break;
    case "job-activate":
      await activateJob(el.dataset.id, el);
      break;
    case "open-terminal":
      await openTerminal(el.dataset.id, el.dataset.pane, el.dataset.role);
      break;
    case "restart-member":
      await restartMember(el.dataset.project, el.dataset.member, el);
      break;
    case "term-view":
      if (state.detail?.terminal && el.dataset.view) {
        state.detail.terminal.view = el.dataset.view;
        paintTerminalDrawer(state.detail.terminal, { follow: true });
      }
      break;
    case "toggle-term-keys":
      if (state.detail?.terminal) {
        state.detail.terminal.showKeys = !state.detail.terminal.showKeys;
        document.getElementById("term-keys-drawer")?.classList.toggle("hidden", !state.detail.terminal.showKeys);
      }
      break;
    case "term-key":
      await sendTerminalKey(el.dataset.key, el.dataset.ctrl === "1");
      break;
    case "refresh-terminal":
      if (state.detail?.terminal) await fetchTerminalOnce(state.detail, state.detail.terminal);
      break;
    case "close-drawer": {
      if (state.detail) {
        state.detail.report = null;
        state.detail.terminal = null;
      }
      paintTerminalDrawer(null);
      break;
    }
    case "focus":
      await focusPane(el.dataset.pane, state.detail?.terminal?.window_id);
      break;
    case "team-add":
      addTeamRow();
      markTeamDirty(state.detail);
      break;
    case "team-remove":
      el.closest(".team-row")?.remove();
      markTeamDirty(state.detail);
      break;
    case "team-discard":
      if (state.detail) discardTeam(state.detail);
      break;
    case "team-save":
      await saveTeam(el);
      break;
    case "save-group":
      await saveGroup(el);
      break;
    case "open-report":
      await openReport(el.dataset.run, el.dataset.name);
      break;
    case "close-report": {
      if (state.detail) state.detail.report = null;
      paintDrawer(null);
      break;
    }
    case "retry-snapshot": {
      const d = state.detail;
      if (d) refreshSnapshot(d, { silent: false });
      break;
    }
    case "reload-detail": {
      const r = currentRoute();
      if (r.name === "detail" && (await guardTeamDirty("重新加载详情"))) loadDetail(r.id);
      break;
    }
    case "scroll-to": {
      document.getElementById(el.dataset.target)?.scrollIntoView({ behavior: "smooth", block: "start" });
      break;
    }
    case "open-settings":
      openSettings();
      break;
    case "close-settings":
      closeSettings();
      break;
    case "gen-pair":
      await generatePair(el);
      break;
    case "revoke-remote":
      await revokeRemote(el);
      break;
    case "copy":
      await copyToClipboard(el.dataset.copy, el.dataset.copyLabel || "内容");
      break;
    case "add-channel":
      addChannelDraft();
      break;
    case "remove-channel":
      removeChannelDraft(el.dataset.uid);
      break;
    case "save-notifications":
      await saveNotifications(el);
      break;
    case "test-notifications":
      await runNotificationTest(null, el);
      break;
    case "test-channel":
      await runNotificationTest(el.dataset.channel, el);
      break;
    default:
      break;
  }
}

function commandItems() {
  const items = [];
  for (const p of Array.isArray(state.projects) ? state.projects : []) {
    items.push({
      group: "项目",
      label: p.name || p.id,
      hint: `${p.id}${p.wsl_distro ? ` · WSL · ${p.wsl_distro}` : ""}`,
      keywords: `${p.id} ${p.group || ""} ${p.wsl_distro || ""}`,
      run: () => {
        location.hash = `#/p/${encodePathPart(p.id)}`;
      },
    });
  }
  for (const w of Array.isArray(state.workspaces) ? state.workspaces : []) {
    items.push({
      group: "工作区",
      label: w.name || w.id,
      hint: w.id,
      keywords: `${w.id} ${w.group || ""}`,
      run: () => {
        state.overviewView = "workspaces";
        state.overviewFilter = { ...state.overviewFilter, q: w.name || w.id };
        if (state.route.name !== "overview") location.hash = "#/";
        else paintOverview();
      },
    });
  }
  const d = state.detail;
  if (d) {
    DETAIL_TABS.forEach((key, index) => {
      items.push({
        group: "工作台",
        label: TAB_LABELS[key] || key,
        hint: `${index + 1}`,
        keywords: key,
        run: () => setDetailTab(key),
      });
    });
    for (const m of Array.isArray(d.snapshot?.members) ? d.snapshot.members : []) {
      if (m?.pane_id == null) continue;
      items.push({
        group: "成员终端",
        label: memberTitle(m) || m.id,
        hint: m.id,
        keywords: `${m.id} ${m.role || ""} 终端 terminal`,
        run: () => openTerminal(m.id, m.pane_id, m.role),
      });
    }
  }
  items.push(
    { group: "操作", label: "刷新当前页", keywords: "refresh 刷新", run: () => refreshCurrent() },
    { group: "操作", label: "打开全局审批", keywords: "approval 审批", run: () => openApprovalsDrawer() },
    { group: "操作", label: "打开设置", keywords: "settings 设置 远程 推送", run: () => openSettings() },
    { group: "操作", label: "返回总览", keywords: "overview 总览 首页", run: () => { location.hash = "#/"; } },
    { group: "操作", label: "添加托管项目", keywords: "add project 添加 项目", run: () => openModal() }
  );
  return items;
}

function bindGlobalEvents() {
  cmdk = createCommandPalette({ getCommands: commandItems });
  document.addEventListener("click", onDocumentClick);
  startApprovalTicker();

  document.addEventListener("input", (e) => {
    if (state.settings && e.target?.matches?.('#settings-remote [name="public_url"]')) {
      state.settings.remote.draft = e.target.value;
      return;
    }
    if (e.target?.closest?.("#team-inner") && state.detail?.team) {
      markTeamDirty(state.detail);
      return;
    }
    if (e.target?.matches?.('[data-role="overview-search"]')) {
      state.overviewFilter.q = e.target.value;
      scheduleOverviewFilter();
      return;
    }
    if (e.target?.matches?.('[data-role="report-search"]')) {
      const d = state.detail;
      if (!d) return;
      d.reportQuery = e.target.value;
      const tree = document.getElementById("reports-tree-inner");
      if (tree) tree.innerHTML = renderReportTree(d, d.reportQuery);
    }
    if (e.target?.matches?.('[data-role="memory-search"]')) {
      const d = state.detail;
      if (!d) return;
      d.memoryQuery = e.target.value;
      clearTimeout(memorySearchTimer);
      memorySearchTimer = setTimeout(() => {
        if (state.detail === d) loadDetailMemory(d, { silent: true });
      }, 220);
    }
  });

  document.addEventListener("contextmenu", (e) => {
    const card = e.target?.closest?.(".member-card[data-member]");
    if (!card || !state.detail) return;
    e.preventDefault();
    openMemberMenu(card, card.dataset.member);
  });

  document.addEventListener("pointerover", (e) => {
    const node = e.target?.closest?.(".dag-node[data-id]");
    if (node) highlightDag(node.dataset.id);
  });

  document.addEventListener("pointerout", (e) => {
    const node = e.target?.closest?.(".dag-node[data-id]");
    if (!node || node.contains(e.relatedTarget)) return;
    highlightDag("");
  });

  document.addEventListener("change", (e) => {
    if (state.settings && e.target?.matches?.("#pair-address")) {
      syncChannelsFromDom();
      state.settings.remote.mode = e.target.value;
      state.settings.pair = {};
      paintSettings();
      document.getElementById("pair-address")?.focus();
      return;
    }
    if (e.target?.closest?.("#team-inner") && state.detail?.team) {
      markTeamDirty(state.detail);
      return;
    }
    if (e.target?.matches?.('[data-role="quick-switch"]')) {
      const value = e.target.value;
      if (!value) return;
      const sep = value.indexOf(":");
      const kind = value.slice(0, sep);
      const id = value.slice(sep + 1);
      if (kind === "p") {
        location.hash = `#/p/${encodePathPart(id)}`;
      } else if (kind === "w") {
        const ws = state.workspaces.find((item) => item.id === id);
        state.overviewView = "workspaces";
        state.overviewFilter = { ...state.overviewFilter, q: ws?.name || id };
        if (state.route.name !== "overview") location.hash = "#/";
        else paintOverview();
      }
      return;
    }
    if (e.target?.matches?.('[data-role="overview-status"]')) {
      state.overviewFilter.status = e.target.value || "all";
      scheduleOverviewFilter(0);
      return;
    }
    if (e.target?.matches?.('[data-role="msg-thread"]')) {
      const d = state.detail;
      if (!d) return;
      d.msgThread = e.target.value || "all";
      patchMessages(d);
      return;
    }
    if (e.target?.matches?.('[data-role="protocol-thread"]')) {
      const d = state.detail;
      if (!d) return;
      d.protocolThreadId = e.target.value || null;
      d.protocolNodeId = null;
      d.protocolError = "";
      patchProtocol(d);
      requestAnimationFrame(() => document.querySelector('[data-role="protocol-thread"]')?.focus());
      return;
    }
    if (e.target?.matches?.('#compose-form select[name="thread_id"]')) {
      const d = state.detail;
      if (!d) return;
      d.msgThread = e.target.value || "all";
      patchMessages(d);
      return;
    }
    if (e.target?.matches?.('[data-role="spawn-coordinator"]')) {
      if (state.detail) state.detail.spawnCoordinator = e.target.checked;
      return;
    }
    if (e.target?.matches?.('[data-role="recovery-enabled"]')) {
      const d = state.detail;
      if (d) toggleRecoveryEnabled(d, e.target.checked);
      return;
    }
    if (!state.settings) return;
    if (e.target?.matches?.('#settings-channels [data-ch-field="type"]')) {
      syncChannelsFromDom();
      paintSettings();
    }
  });

  $("#add-project-form")?.addEventListener("submit", onAddProject);
  $("#workspace-form")?.addEventListener("submit", onWorkspaceSubmit);
  $("#disband-form")?.addEventListener("submit", onDisbandSubmit);
  $("#disband-form")?.addEventListener("input", (e) => {
    if (e.target?.matches?.('[name="confirm"]')) syncDisbandConfirm();
  });
  $("#pair-form")?.addEventListener("submit", (e) => {
    e.preventDefault();
    const btn = e.target.querySelector('button[type="submit"]');
    if (btn) btn.disabled = true;
    exchangeCode(new FormData(e.target).get("code")).finally(() => {
      if (btn) btn.disabled = false;
    });
  });

  document.addEventListener("submit", (e) => {
    // 用 matches 而非 .id 判断：表单内 <input name="id"> 会经 LegacyOverrideBuiltIns 覆盖 form.id
    if (e.target?.matches?.("#settings-remote")) {
      e.preventDefault();
      state.settings.remote.draft = new FormData(e.target).get("public_url") || "";
      saveRemoteSettings();
    } else if (e.target?.matches?.("#compose-form")) {
      e.preventDefault();
      sendCompose(e.target);
    } else if (e.target?.matches?.("#term-send-form")) {
      e.preventDefault();
      sendTerminalMsg(e.target);
    } else if (e.target?.matches?.("#job-form")) {
      e.preventDefault();
      submitJobModal(e.target);
    } else if (e.target?.matches?.("#recovery-rules-form")) {
      e.preventDefault();
      submitRecoveryRules(e.target);
    } else if (e.target?.matches?.("#script-editor-form")) {
      e.preventDefault();
      submitScriptEditor(e.target);
    } else if (e.target?.matches?.("#protocol-override-form")) {
      e.preventDefault();
      submitProtocolOverride(e.target);
    } else if (e.target?.classList?.contains("job-edit-form")) {
      e.preventDefault();
      saveJobEdit(e.target.querySelector('[data-action="job-edit-save"]'));
    }
  });

  document.addEventListener(
    "toggle",
    (e) => {
      const group = e.target;
      if (!group?.classList?.contains?.("history-group")) return;
      const d = state.detail;
      if (!d) return;
      const runId = group.dataset.run;
      if (!runId) return;
      if (group.open) d.openHistoryRuns.add(runId);
      else d.openHistoryRuns.delete(runId);
    },
    true
  );

  document.addEventListener("keydown", (e) => {
    if ((e.metaKey || e.ctrlKey) && !e.altKey && (e.key === "k" || e.key === "K")) {
      e.preventDefault();
      cmdk?.toggle();
      return;
    }
    if (cmdk?.isOpen()) return;
    if (!e.metaKey && !e.ctrlKey && !e.altKey && /^[1-9]$/.test(e.key)) {
      const t = e.target;
      const typing = t && (t.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName));
      if (!typing && state.route.name === "detail" && state.detail) {
        const tab = DETAIL_TABS[Number(e.key) - 1];
        if (tab) {
          e.preventDefault();
          setDetailTab(tab);
          return;
        }
      }
    }
    const graphNode = e.target?.closest?.(".proto-node, .dag-node");
    if (graphNode && ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Enter", " "].includes(e.key)) {
      const isProto = graphNode.classList.contains("proto-node");
      const nodes = [...document.querySelectorAll(isProto ? ".protocol-svg .proto-node" : ".dag-svg .dag-node")];
      if (nodes.length) {
        e.preventDefault();
        if (e.key === "Enter" || e.key === " ") {
          graphNode.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
          return;
        }
        const idx = nodes.indexOf(graphNode);
        const step = e.key === "ArrowUp" || e.key === "ArrowLeft" ? -1 : 1;
        nodes[(idx + step + nodes.length) % nodes.length]?.focus();
        return;
      }
    }
    if ((e.metaKey || e.ctrlKey) && e.key === "Enter" && e.target?.closest?.(".job-edit-form")) {
      e.preventDefault();
      e.target.closest(".job-edit-form").requestSubmit();
      return;
    }
    if (e.key === "Escape") {
      if (state.detail?.protocolOverrideOpen) {
        e.preventDefault();
        closeProtocolOverride();
        return;
      }
      if (e.target?.closest?.(".job-edit-form")) {
        e.preventDefault();
        e.stopPropagation();
        const d = state.detail;
        if (d) {
          d.jobEditId = null;
          patchJobs(d, { force: true });
        }
        return;
      }
      if (document.getElementById("job-modal")) {
        e.preventDefault();
        closeJobModal();
        return;
      }
      if (document.getElementById("script-editor-modal")) {
        e.preventDefault();
        closeScriptEditor();
        return;
      }
      if (document.getElementById("recovery-rules-modal")) {
        e.preventDefault();
        closeRecoveryRules();
        return;
      }
      if (document.getElementById("script-log-mount")) {
        e.preventDefault();
        closeScriptLog();
        return;
      }
      if (floatMenu.trigger) {
        closeFloatMenu({ restoreFocus: true });
        return;
      }
      const sheet = document.getElementById("bottom-more");
      if (sheet && !sheet.hidden) {
        closeBottomMore();
        return;
      }
      if (state.approvalsDrawer) {
        closeApprovalsDrawer();
        return;
      }
      closeModal();
      closeWorkspaceModal();
      closeDisbandModal();
      if (state.settings) {
        closeSettings();
        return;
      }
      if (state.detail?.report || state.detail?.terminal) {
        state.detail.report = null;
        state.detail.terminal = null;
        paintTerminalDrawer(null);
      }
    }
    if (floatMenu.trigger && e.target?.closest?.("#float-menu-root")) {
      const items = $$(".menu-item", document.getElementById("float-menu-root"));
      const idx = items.indexOf(document.activeElement);
      if (e.key === "ArrowDown") {
        e.preventDefault();
        items[(idx + 1) % items.length]?.focus();
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        items[(idx - 1 + items.length) % items.length]?.focus();
        return;
      }
      if (e.key === "Tab") {
        closeFloatMenu();
        return;
      }
    }
    const t = e.target;
    if ((t?.matches?.("#compose-form textarea") || t?.matches?.("#term-send-form textarea")) && e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      t.form?.requestSubmit();
    }
  });

  window.addEventListener("resize", () => closeCardMenu());
  document.addEventListener("scroll", () => closeCardMenu(), true);

  $("#bottom-more")?.addEventListener("click", (e) => {
    if (e.target.id === "bottom-more") closeBottomMore();
  });

  $("#add-modal")?.addEventListener("click", (e) => {
    if (e.target.id === "add-modal") closeModal();
  });

  $("#workspace-modal")?.addEventListener("click", (e) => {
    if (e.target.id === "workspace-modal") closeWorkspaceModal();
  });

  $("#disband-modal")?.addEventListener("click", (e) => {
    if (e.target.id === "disband-modal") closeDisbandModal();
  });

  window.addEventListener("hashchange", () => {
    if (state.started) handleRoute();
    else updateNav(currentRoute());
  });

  window.addEventListener("unhandledrejection", (e) => {
    if (e.reason instanceof ApiError) {
      if (e.reason.status !== 401) toast(errMessage(e.reason), "error");
      e.preventDefault();
    }
  });
}

async function boot() {
  bindGlobalEvents();
  updateNav(currentRoute());
  await maybeExchangePair();
  const ok = await checkAuthStatus();
  if (!ok) {
    paintLocked();
    setConn("offline", "未鉴权");
    return;
  }
  startData();
}

boot();
