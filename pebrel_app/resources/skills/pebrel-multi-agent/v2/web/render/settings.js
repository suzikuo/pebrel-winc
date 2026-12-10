import { esc, icon } from "./dom.js";

export const CHANNEL_TYPES = [
  { value: "feishu", label: "飞书" },
  { value: "wecom", label: "企业微信" },
  { value: "telegram", label: "Telegram" },
  { value: "bark", label: "Bark" },
  { value: "generic", label: "自定义" },
];

export const EVENT_OPTIONS = [
  { value: "approval.pending", label: "审批待处理" },
  { value: "run.completed", label: "Run 完成" },
  { value: "daemon.offline", label: "Daemon 离线" },
];

function countdownText(expiresMs) {
  if (!expiresMs) return "";
  const rem = Math.max(0, Math.floor((expiresMs - Date.now()) / 1000));
  if (rem <= 0) return "已过期，请重新生成";
  const m = String(Math.floor(rem / 60)).padStart(2, "0");
  const s = String(rem % 60).padStart(2, "0");
  return `剩余 ${m}:${s}`;
}

function pairSection(pair, remote = {}) {
  const p = pair || {};
  const busy = remote.loading || remote.saving || p.loading;
  const hasAddress = remote.mode === "public" ? remote.publicUrl : remote.lanUrl;
  let body;
  if (p.loading) {
    body = `<div class="skeleton" style="height:180px"></div>`;
  } else if (p.notLocal) {
    body = `<div class="settings-note warn">${icon("lock")}<span>请在运行 Hub 的主机上生成配对码。</span></div>`;
  } else if (p.code) {
    const qr = p.qrDataUrl
      ? `<img class="pair-qr" src="${esc(p.qrDataUrl)}" alt="配对二维码" width="200" height="200">`
      : `<div class="pair-qr placeholder">${icon("qr")}<span>二维码不可用</span></div>`;
    body = `
      <div class="pair-card">
        <div class="pair-qr-wrap">${qr}</div>
        <div class="pair-meta">
          <div class="pair-code-label">配对码</div>
          <div class="pair-code">
            <code>${esc(p.code)}</code>
            <button type="button" class="btn btn-ghost icon-btn" data-action="copy" data-copy="${esc(p.code)}" data-copy-label="配对码" title="复制配对码" aria-label="复制配对码">${icon("copy")}</button>
          </div>
          <div class="pair-countdown" id="pair-countdown">${esc(countdownText(p.expiresMs))}</div>
          <div class="pair-url">
            <code>${esc(p.pairUrl || "")}</code>
            <button type="button" class="btn btn-ghost btn-sm" data-action="copy" data-copy="${esc(p.pairUrl || "")}" data-copy-label="配对链接">${icon("copy")}复制链接</button>
          </div>
        </div>
      </div>`;
  } else {
    body = `<p class="muted small">用手机扫描二维码或打开配对链接。配对码一次有效，2 分钟后过期。</p>`;
  }
  const error = p.error && !p.notLocal ? `<div class="form-error">${icon("alert")}${esc(p.error)}</div>` : "";
  return `
    <section class="settings-section" id="settings-pair" aria-labelledby="settings-pair-title">
      <div class="settings-section-head">
        <h3 id="settings-pair-title">${icon("qr")}手机扫码配对</h3>
        <span class="pill">远程访问</span>
      </div>
      <form id="settings-remote" class="field">
        <label class="field">
          <span>公网访问地址（Cloudflare Tunnel / 反向代理）</span>
          <input class="input" name="public_url" type="url" value="${esc(remote.draft || "")}" placeholder="https://hub.example.com" autocomplete="off" spellcheck="false"${busy ? " disabled" : ""}>
        </label>
        <div class="settings-pair-actions">
          <button type="submit" class="btn btn-ghost btn-sm"${busy ? " disabled" : ""}>${remote.saving ? "保存中…" : "保存地址"}</button>
          <span class="muted small">留空并保存可清除地址</span>
        </div>
        ${remote.error ? `<div class="form-error" role="alert">${esc(remote.error)}</div>` : ""}
      </form>
      <label class="field">
        <span>二维码使用的地址</span>
        <select class="input" id="pair-address"${busy || !remote.lanUrl ? " disabled" : ""}>
          <option value="lan"${remote.mode === "public" ? "" : " selected"}>使用局域网</option>
          <option value="public"${remote.mode === "public" ? " selected" : ""}${remote.publicUrl ? "" : " disabled"}>使用公网</option>
        </select>
      </label>
      <div class="settings-pair-actions">
        <button type="button" class="btn btn-primary btn-sm" data-action="gen-pair"${busy || !hasAddress ? " disabled" : ""}>${icon("refresh")}${p.loading ? "生成中…" : "生成配对码"}</button>
        <button type="button" class="btn btn-danger btn-sm" data-action="revoke-remote">${icon("ban")}撤销所有远程设备</button>
      </div>
      ${error}
      ${body}
    </section>`;
}

function typeOptions(cur) {
  return CHANNEL_TYPES.map(
    (t) => `<option value="${t.value}"${t.value === cur ? " selected" : ""}>${t.label}</option>`
  ).join("");
}

function eventChecks(ch) {
  const set = new Set(Array.isArray(ch.events) ? ch.events : []);
  return EVENT_OPTIONS.map(
    (ev) =>
      `<label class="check"><input type="checkbox" data-ch-field="event" value="${ev.value}"${
        set.has(ev.value) ? " checked" : ""
      }> ${ev.label}</label>`
  ).join("");
}

function secretInput(label, field, value, masked, has, hint) {
  const placeholder = has && masked ? masked : hint;
  return `<label class="field"><span>${label}</span><input class="input" data-ch-field="${field}" value="${esc(
    value || ""
  )}" placeholder="${esc(placeholder)}" autocomplete="off" spellcheck="false"></label>`;
}

function urlFields(ch) {
  if (ch.type === "telegram") {
    return (
      secretInput("Bot Token", "bot_token", ch.bot_token, ch.bot_token_masked, ch.has_bot_token, "123456:ABC-DEF…") +
      secretInput("Chat ID", "chat_id", ch.chat_id, ch.chat_id_masked, ch.has_chat_id, "例如 -1001234567890")
    );
  }
  return secretInput("Webhook URL", "url", ch.url, ch.url_masked, ch.has_url, "https://…");
}

function testLine(ch, testResults) {
  const r = ch.id ? testResults[ch.id] : null;
  if (!r) return "";
  const status = r.status != null ? `HTTP ${r.status}` : "无响应";
  const ms = r.ms != null ? ` · ${r.ms} ms` : "";
  const err = r.error ? ` · ${esc(r.error)}` : "";
  return `<div class="ch-test ${r.ok ? "ok" : "err"}">${r.ok ? icon("check") : icon("alert")}<span>${esc(
    status
  )}${ms}${err}</span></div>`;
}

export function renderChannelCard(ch, testResults = {}, { testing = false } = {}) {
  const typeLabel = CHANNEL_TYPES.find((t) => t.value === ch.type)?.label || ch.type;
  const headersField =
    ch.type === "generic"
      ? `<label class="field ch-headers"><span>Headers（每行 <code>Key: Value</code>${
          ch.has_headers ? " · 留空沿用旧值" : ""
        }）</span><textarea class="input" data-ch-field="headers" rows="2" placeholder="${esc(
          ch.has_headers ? "已配置，留空沿用旧值" : "X-Signature: …"
        )}">${esc(ch.headersText || "")}</textarea></label>`
      : "";
  return `
    <article class="ch-card" data-channel-id="${esc(ch._uid)}">
      <header class="ch-head">
        <label class="switch" title="启用该渠道">
          <input type="checkbox" data-ch-field="enabled" aria-label="启用渠道"${ch.enabled ? " checked" : ""}>
          <span class="switch-track" aria-hidden="true"></span>
        </label>
        <input class="input ch-name" data-ch-field="name" value="${esc(ch.name || "")}" placeholder="渠道名称" autocomplete="off">
        <span class="pill ch-type-pill">${esc(typeLabel)}</span>
        <button type="button" class="btn btn-ghost icon-btn danger-text" data-action="remove-channel" data-uid="${esc(
          ch._uid
        )}" title="删除渠道" aria-label="删除渠道">${icon("trash")}</button>
      </header>
      <div class="field-row">
        <label class="field"><span>类型</span><select data-ch-field="type">${typeOptions(ch.type)}</select></label>
        ${urlFields(ch)}
      </div>
      <div class="field"><span class="ch-events-label">触发事件</span><div class="ch-events">${eventChecks(ch)}</div></div>
      ${headersField}
      <div class="ch-foot">
        <button type="button" class="btn btn-ghost btn-sm" data-action="test-channel" data-channel="${esc(
          ch.id || ""
        )}"${!ch.id || testing ? " disabled" : ""}>${icon("send")}测试推送</button>
        ${ch.id ? `<span class="muted small">测试使用已保存的配置</span>` : `<span class="muted small">保存后即可测试</span>`}
      </div>
      ${testLine(ch, testResults)}
    </article>`;
}

export function renderSaveErrors(errors) {
  if (!Array.isArray(errors) || errors.length === 0) return "";
  return `<ul class="form-error error-list">${errors
    .map((e) => `<li><code>${esc(e.path || "?")}</code> ${esc(e.message || "")}</li>`)
    .join("")}</ul>`;
}

function notificationsSection(model) {
  const channels = Array.isArray(model.channels) ? model.channels : [];
  const testResults = model.testResults || {};
  let list;
  if (model.loading) {
    list = `<div class="skeleton" style="height:160px"></div>`;
  } else if (model.error) {
    list = `<div class="form-error">${icon("alert")}读取推送配置失败：${esc(model.error)}</div>`;
  } else if (channels.length === 0) {
    list = `<div class="empty-inline">${icon("bell")}还没有推送渠道，点击「添加渠道」配置飞书 / 企微 / Telegram / Bark / 自定义 Webhook。</div>`;
  } else {
    list = channels.map((ch) => renderChannelCard(ch, testResults, { testing: model.testing })).join("");
  }
  const summary = model.testSummary
    ? `<div class="ch-summary ${model.testSummary.fail ? "warn" : "ok"}">测试完成：${model.testSummary.ok} 成功${
        model.testSummary.fail ? ` / ${model.testSummary.fail} 失败` : ""
      }</div>`
    : "";
  const busy = model.loading || model.testing;
  const canAdd = !model.loading;
  const canSave = !model.loading && !model.error && !model.saving;
  return `
    <section class="settings-section" id="settings-notifications" aria-labelledby="settings-noti-title">
      <div class="settings-section-head">
        <h3 id="settings-noti-title">${icon("bell")}IM 通知</h3>
        <span class="pill">审批 / Run / 离线</span>
      </div>
      <p class="muted small">Hub 会把审批待处理、Run 完成、Daemon 离线事件推送到你的 IM 机器人。密钥字段留空表示沿用已保存的值。</p>
      <div id="settings-channels" class="ch-list">${list}</div>
      ${summary}
      <div id="settings-save-errors">${renderSaveErrors(model.saveErrors)}</div>
      <div class="settings-actions">
        <button type="button" class="btn btn-ghost btn-sm" data-action="add-channel"${
          canAdd ? "" : " disabled"
        }>${icon("plus")}添加渠道</button>
        <div class="settings-actions-right">
          <button type="button" class="btn btn-ghost btn-sm" data-action="test-notifications"${
            busy ? " disabled" : ""
          }>${icon("send")}发送测试推送</button>
          <button type="button" class="btn btn-primary btn-sm" data-action="save-notifications"${
            canSave ? "" : " disabled"
          }>${model.saving ? "保存中…" : "保存"}</button>
        </div>
      </div>
    </section>`;
}

export function renderSettingsDrawer(model) {
  const s = model || {};
  return `
    <div class="drawer-backdrop" data-action="close-settings"></div>
    <aside class="drawer settings-drawer glass" role="dialog" aria-modal="true" aria-label="远程与推送设置">
      <header class="drawer-head">
        <div class="drawer-title">
          <span class="muted small">${icon("bell")}Hub 设置</span>
          <h2>远程 &amp; 推送</h2>
        </div>
        <button type="button" class="btn btn-ghost icon-btn" data-action="close-settings" aria-label="关闭设置">${icon("x")}</button>
      </header>
      <div class="drawer-body settings-body">
        ${pairSection(s.pair, s.remote)}
        ${notificationsSection(s)}
      </div>
    </aside>`;
}
