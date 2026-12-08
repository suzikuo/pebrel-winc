// Zero-dependency IM webhook push engine (`notifier.mjs`).
// Storage: `<registryDir>/notifications.json` (0600, atomic). Senders are pure builders + an
// injectable `notifyFetch` so tests can point channels at a local mock server.

import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";

export const NOTIFICATION_TYPES = ["feishu", "wecom", "telegram", "bark", "generic"];
export const NOTIFICATION_EVENTS = [
  "approval.pending",
  "run.completed",
  "daemon.offline",
  "recovery.circuit_open",
  "script.circuit_open",
];
export const MAX_CHANNELS = 20;
const DEFAULT_TIMEOUT_MS = 5000;

export function notificationsPath(registryDir) {
  return path.join(String(registryDir), "notifications.json");
}

function isPlainObject(v) {
  return v !== null && typeof v === "object" && !Array.isArray(v);
}

function isHttpUrl(value) {
  try {
    const u = new URL(String(value));
    return u.protocol === "http:" || u.protocol === "https:";
  } catch {
    return false;
  }
}

export function loadNotifications(registryDir) {
  let raw = null;
  try {
    raw = JSON.parse(fs.readFileSync(notificationsPath(registryDir), "utf8"));
  } catch {
    raw = null;
  }
  const channels = isPlainObject(raw) && Array.isArray(raw.channels) ? raw.channels : [];
  return {
    version: 1,
    channels,
    updated_at: isPlainObject(raw) && typeof raw.updated_at === "string" ? raw.updated_at : null,
  };
}

function writeAtomic(filePath, obj) {
  const dir = path.dirname(filePath);
  fs.mkdirSync(dir, { recursive: true });
  const tmp = path.join(dir, `.${path.basename(filePath)}.tmp-${process.pid}-${crypto.randomBytes(4).toString("hex")}`);
  fs.writeFileSync(tmp, `${JSON.stringify(obj, null, 2)}\n`, { mode: 0o600 });
  try {
    fs.chmodSync(tmp, 0o600);
  } catch {}
  fs.renameSync(tmp, filePath);
}

export function saveNotifications(registryDir, channels) {
  const data = { version: 1, channels: channels || [], updated_at: new Date().toISOString() };
  writeAtomic(notificationsPath(registryDir), data);
  return data;
}

// Merge secrets from the previously stored channel when the incoming field is absent/empty.
function mergeSecret(raw, old, field) {
  const v = raw[field];
  if (typeof v === "string" && v !== "") return v;
  if (v === undefined || v === null || v === "") {
    if (old && typeof old[field] === "string" && old[field] !== "") return old[field];
  }
  return null;
}

function mergeHeaders(raw, old) {
  const incoming = raw.headers;
  if (incoming === undefined || incoming === null) {
    return isPlainObject(old?.headers) ? { ...old.headers } : {};
  }
  if (!isPlainObject(incoming)) return { __invalid: true };
  const keys = Object.keys(incoming);
  if (keys.length === 0 && isPlainObject(old?.headers)) return { ...old.headers };
  const out = {};
  for (const [k, v] of Object.entries(incoming)) {
    if (typeof v === "string") out[String(k)] = v;
  }
  return out;
}

// Validate + normalize a full PUT body against existing channels (for secret retention).
export function normalizeChannelList(input, existingChannels = []) {
  if (!isPlainObject(input) || !Array.isArray(input.channels)) {
    return { ok: false, errors: [{ path: "channels", message: "must be an array" }] };
  }
  const list = input.channels;
  const errors = [];
  if (list.length > MAX_CHANNELS) errors.push({ path: "channels", message: `at most ${MAX_CHANNELS} channels allowed` });
  const oldById = new Map(
    (existingChannels || []).filter((c) => isPlainObject(c) && c.id != null).map((c) => [String(c.id), c]),
  );
  const seen = new Set();
  const channels = [];

  list.forEach((raw, i) => {
    const at = `channels[${i}]`;
    if (!isPlainObject(raw)) {
      errors.push({ path: at, message: "must be an object" });
      return;
    }
    const type = String(raw.type || "").trim().toLowerCase();
    if (!NOTIFICATION_TYPES.includes(type)) {
      errors.push({ path: `${at}.type`, message: `must be one of ${NOTIFICATION_TYPES.join(",")}` });
    }
    const name = typeof raw.name === "string" ? raw.name.trim() : "";
    if (!name) errors.push({ path: `${at}.name`, message: "must be a non-empty string" });

    let id = raw.id != null && String(raw.id).trim() !== "" ? String(raw.id).trim() : null;
    if (id != null) {
      if (!/^[A-Za-z0-9_-]{1,40}$/.test(id)) {
        errors.push({ path: `${at}.id`, message: "must match /^[A-Za-z0-9_-]{1,40}$/" });
        id = null;
      } else if (seen.has(id)) {
        errors.push({ path: `${at}.id`, message: `duplicate channel id: ${id}` });
      } else {
        seen.add(id);
      }
    }
    const old = id != null ? oldById.get(id) : null;

    const enabled = raw.enabled === undefined ? true : raw.enabled;
    if (typeof enabled !== "boolean") errors.push({ path: `${at}.enabled`, message: "must be a boolean" });

    let events = raw.events === undefined ? [] : raw.events;
    if (!Array.isArray(events)) {
      errors.push({ path: `${at}.events`, message: "must be an array" });
      events = [];
    } else {
      const unknown = [...new Set(events.map(String))].filter((e) => !NOTIFICATION_EVENTS.includes(e));
      if (unknown.length > 0) {
        errors.push({ path: `${at}.events`, message: `unknown events: ${unknown.join(",")}` });
      }
      events = [...new Set(events.map(String).filter((e) => NOTIFICATION_EVENTS.includes(e)))];
    }

    const url = mergeSecret(raw, old, "url");
    const botToken = mergeSecret(raw, old, "bot_token");
    const chatId = mergeSecret(raw, old, "chat_id");
    const headers = mergeHeaders(raw, old);
    if (headers.__invalid) {
      errors.push({ path: `${at}.headers`, message: "must be an object of string values" });
      delete headers.__invalid;
    }

    if (type === "telegram") {
      if (!botToken) errors.push({ path: `${at}.bot_token`, message: "required for telegram" });
      if (!chatId) errors.push({ path: `${at}.chat_id`, message: "required for telegram" });
    } else if (NOTIFICATION_TYPES.includes(type)) {
      if (!url) errors.push({ path: `${at}.url`, message: "required http(s) URL" });
      else if (!isHttpUrl(url)) errors.push({ path: `${at}.url`, message: "must be an http(s) URL" });
    }

    channels.push({
      id,
      name,
      type,
      enabled: enabled !== false,
      url,
      bot_token: botToken,
      chat_id: chatId,
      headers,
      events,
    });
  });

  if (errors.length > 0) return { ok: false, errors };

  const ids = new Set();
  for (const ch of channels) {
    while (ch.id == null || ids.has(ch.id)) ch.id = `ch_${crypto.randomBytes(3).toString("hex")}`;
    ids.add(ch.id);
  }
  return { ok: true, channels };
}

function maskUrl(value) {
  if (!value) return null;
  try {
    const u = new URL(String(value));
    const rest = `${u.pathname}${u.search}`;
    return `${u.origin}${rest.slice(0, 8)}…`;
  } catch {
    return "…";
  }
}

function maskSecret(value) {
  if (!value) return null;
  const s = String(value);
  return s.length <= 4 ? "…" : `${s.slice(0, 4)}…`;
}

export function publicChannel(ch) {
  const headers = isPlainObject(ch.headers) ? ch.headers : {};
  return {
    id: ch.id,
    name: ch.name,
    type: ch.type,
    enabled: ch.enabled !== false,
    events: Array.isArray(ch.events) ? ch.events.slice() : [],
    has_url: Boolean(ch.url),
    url_masked: maskUrl(ch.url),
    has_bot_token: Boolean(ch.bot_token),
    bot_token_masked: ch.bot_token ? maskSecret(ch.bot_token) : null,
    has_chat_id: Boolean(ch.chat_id),
    chat_id_masked: ch.chat_id ? maskSecret(ch.chat_id) : null,
    has_headers: Object.keys(headers).length > 0,
  };
}

export function publicChannelList(channels) {
  return (Array.isArray(channels) ? channels : []).map(publicChannel);
}

export function buildMessage({ title, detail, panel_url }) {
  return `${title}\n${detail}\n面板: ${panel_url}`;
}

// Build the per-type HTTP request. Pure: no I/O.
export function buildDelivery(channel, { event, title, detail, panel_url, project }) {
  const text = buildMessage({ title, detail, panel_url });
  const jsonHeaders = { "Content-Type": "application/json" };
  switch (channel.type) {
    case "feishu":
      return { url: channel.url, headers: jsonHeaders, body: { msg_type: "text", content: { text } } };
    case "wecom":
      return { url: channel.url, headers: jsonHeaders, body: { msgtype: "text", text: { content: text } } };
    case "telegram":
      return {
        url: `https://api.telegram.org/bot${channel.bot_token}/sendMessage`,
        headers: jsonHeaders,
        body: { chat_id: channel.chat_id, text, disable_web_page_preview: true },
      };
    case "bark":
      return {
        url: channel.url,
        headers: jsonHeaders,
        body: { title, body: detail, group: "pebrel-orch", url: panel_url },
      };
    case "generic":
      return {
        url: channel.url,
        headers: { ...jsonHeaders, ...(isPlainObject(channel.headers) ? channel.headers : {}) },
        body: {
          event,
          title,
          text,
          project: { id: project?.id ?? "", name: project?.name ?? "" },
          panel_url,
        },
      };
    default:
      throw new Error(`unsupported channel type: ${channel.type}`);
  }
}

// Send one channel; never throws. Returns { ok, status, ms, error }.
export async function deliver(channel, payload, { notifyFetch = globalThis.fetch, timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
  const started = Date.now();
  try {
    const req = buildDelivery(channel, payload);
    const res = await notifyFetch(req.url, {
      method: "POST",
      headers: req.headers,
      body: JSON.stringify(req.body),
      signal: AbortSignal.timeout(timeoutMs),
    });
    let text = "";
    try {
      text = await res.text();
    } catch {}
    return {
      ok: Boolean(res.ok),
      status: res.status ?? null,
      ms: Date.now() - started,
      error: res.ok ? null : `HTTP ${res.status}${text ? `: ${String(text).slice(0, 120)}` : ""}`,
    };
  } catch (err) {
    const name = err?.name || "";
    const msg = name === "TimeoutError" || name === "AbortError" ? `timeout after ${timeoutMs}ms` : String(err?.message || err);
    return { ok: false, status: null, ms: Date.now() - started, error: msg.slice(0, 200) };
  }
}
