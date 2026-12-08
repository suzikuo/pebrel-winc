const ESC_MAP = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };

export function esc(value) {
  if (value == null) return "";
  return String(value).replace(/[&<>"']/g, (ch) => ESC_MAP[ch]);
}

const ICONS = {
  plus: '<path d="M12 5v14M5 12h14"/>',
  play: '<path d="M8 5.5v13l11-6.5z"/>',
  stop: '<rect x="6" y="6" width="12" height="12" rx="2"/>',
  trash: '<path d="M4 7h16M9 7V5h6v2M6 7l1 13h10l1-13M10 11v6M14 11v6"/>',
  x: '<path d="M6 6l12 12M18 6L6 18"/>',
  refresh: '<path d="M20 11a8 8 0 1 0-2.3 6.7"/><path d="M20 5v6h-6"/>',
  users: '<circle cx="9" cy="8" r="3.2"/><path d="M3.5 19c.6-3.4 2.8-5 5.5-5s4.9 1.6 5.5 5"/><circle cx="17" cy="9" r="2.4"/><path d="M15.5 13.6c2.6.2 4.4 1.7 5 5.4"/>',
  list: '<path d="M8 6h13M8 12h13M8 18h13M3.5 6h.01M3.5 12h.01M3.5 18h.01"/>',
  message: '<path d="M4 5h16v11H8l-4 4z"/>',
  file: '<path d="M6 3h8l4 4v14H6z"/><path d="M14 3v5h5"/>',
  send: '<path d="M20 4L4 11l6 2 2 6z"/>',
  link: '<path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1"/><path d="M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/>',
  folder: '<path d="M3 6h6l2 2h10v11H3z"/>',
  check: '<path d="M4.5 12.5l5 5L20 6.5"/>',
  ban: '<circle cx="12" cy="12" r="8.5"/><path d="M6 6l12 12"/>',
  eyeoff: '<path d="M3 3l18 18"/><path d="M10.6 6.2A9.7 9.7 0 0 1 12 6c5 0 8.5 4.3 9.5 6-.5.8-1.5 2.1-2.8 3.3M6.2 6.9C4.3 8.2 3 10.2 2.5 12c1 1.7 4.5 6 9.5 6 1.2 0 2.3-.2 3.2-.7"/>',
  alert: '<path d="M12 4l9 16H3z"/><path d="M12 10v4M12 17h.01"/>',
  lock: '<rect x="4.5" y="10" width="15" height="10" rx="2"/><path d="M8 10V7a4 4 0 1 1 8 0v3"/>',
  chevronLeft: '<path d="M14 6l-6 6 6 6"/>',
  external: '<path d="M14 4h6v6M20 4l-9 9M18 14v6H4V6h6"/>',
  zap: '<path d="M13 3L5 14h5l-1 7 8-11h-5z"/>',
  grid: '<rect x="3.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="13.5" width="7" height="7" rx="1.5"/>',
  bell: '<path d="M12 3.2a5 5 0 0 0-5 5v3.2l-1.6 3.1a1 1 0 0 0 .9 1.5h11.4a1 1 0 0 0 .9-1.5L17 11.4V8.2a5 5 0 0 0-5-5z"/><path d="M9.6 19.4a2.4 2.4 0 0 0 4.8 0"/>',
  qr: '<rect x="4" y="4" width="6" height="6" rx="1.2"/><rect x="14" y="4" width="6" height="6" rx="1.2"/><rect x="4" y="14" width="6" height="6" rx="1.2"/><path d="M14 14h2v2h-2zM18 14h2M14 18h2M18 18h2v2h-2"/>',
  copy: '<rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V6a2 2 0 0 1 2-2h8"/>',
  search: '<circle cx="11" cy="11" r="6.5"/><path d="M16 16l4.5 4.5"/>',
  merge: '<circle cx="6" cy="18" r="2.2"/><circle cx="6" cy="6" r="2.2"/><circle cx="18" cy="12" r="2.2"/><path d="M6 8.2v7.6M8.2 18H13a5 5 0 0 0 2.8-4.6"/>',
  terminal: '<rect x="3.5" y="4.5" width="17" height="15" rx="2"/><path d="M7 9.5l3 2.5-3 2.5M12.5 15h4.5"/>',
  brain: '<path d="M9 4.5a3 3 0 0 0-3 3 3 3 0 0 0-1.5 5.3A3 3 0 0 0 6 18a3 3 0 0 0 6 1.2V5.9A3 3 0 0 0 9 4.5z"/><path d="M15 4.5a3 3 0 0 1 3 3 3 3 0 0 1 1.5 5.3A3 3 0 0 1 18 18a3 3 0 0 1-6 1.2"/>',
  layers: '<path d="M12 3.5l8.5 4.5L12 12.5 3.5 8z"/><path d="M3.5 12l8.5 4.5 8.5-4.5M3.5 16l8.5 4.5 8.5-4.5"/>',
};

export function icon(name, cls = "") {
  const body = ICONS[name];
  if (!body) return "";
  return `<svg class="icon${cls ? ` ${cls}` : ""}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${body}</svg>`;
}

export function fmtTime(iso) {
  if (!iso) return "—";
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return "—";
  const diffSec = Math.max(0, (Date.now() - t) / 1000);
  if (diffSec < 45) return "刚刚";
  if (diffSec < 3600) return `${Math.round(diffSec / 60)} 分钟前`;
  if (diffSec < 86400) return `${Math.round(diffSec / 3600)} 小时前`;
  if (diffSec < 86400 * 7) return `${Math.round(diffSec / 86400)} 天前`;
  return new Date(t).toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" });
}

export function fmtFullTime(iso) {
  if (!iso) return "";
  const t = Date.parse(iso);
  return Number.isNaN(t) ? "" : new Date(t).toLocaleString("zh-CN", { hour12: false });
}

export function fmtBytes(n) {
  const v = Number(n);
  if (!Number.isFinite(v) || v <= 0) return "0 B";
  if (v < 1024) return `${v} B`;
  if (v < 1024 * 1024) return `${(v / 1024).toFixed(1)} KB`;
  return `${(v / 1024 / 1024).toFixed(1)} MB`;
}

export function fmtNum(n) {
  return Number.isFinite(Number(n)) ? String(Number(n)) : "0";
}

export function encodePathPart(value) {
  return encodeURIComponent(String(value ?? ""));
}

export function isWslProject(project) {
  if (!project) return false;
  return Boolean(project.wsl_distro || project.wsl?.distro || project.env === "wsl" || project.runtime === "wsl");
}

export function wslBadge(project) {
  if (!isWslProject(project)) return "";
  const distro = project.wsl_distro || project.wsl?.distro || "";
  const label = distro ? `WSL · ${distro}` : "WSL";
  const title = distro ? `WSL 原生团队 · 发行版 ${distro}` : "WSL 原生团队";
  return `<span class="badge badge-wsl" title="${esc(title)}">${icon("terminal")}${esc(label)}</span>`;
}

export function safeJsonParse(raw) {
  if (raw == null || raw === "") return null;
  try {
    return JSON.parse(raw);
  } catch {
    return null;
  }
}

export const JOB_STATE = {
  queued: { label: "排队", cls: "st-queued" },
  assigned: { label: "待签收", cls: "st-assigned" },
  running: { label: "运行中", cls: "st-running" },
  done: { label: "完成", cls: "st-done" },
  failed: { label: "失败", cls: "st-failed" },
  review: { label: "待评审", cls: "st-review" },
  cancelled: { label: "已取消", cls: "st-cancelled" },
};

export const PROJECT_STATE = {
  running: { label: "运行中", cls: "ps-running" },
  idle: { label: "空闲", cls: "ps-idle" },
  daemon_only: { label: "仅守护", cls: "ps-idle" },
  offline: { label: "离线", cls: "ps-offline" },
  error: { label: "异常", cls: "ps-error" },
};

export const RISK = {
  low: { label: "低危", cls: "risk-low" },
  medium: { label: "中危", cls: "risk-medium" },
  high: { label: "高危", cls: "risk-high" },
  critical: { label: "严重", cls: "risk-critical" },
};
