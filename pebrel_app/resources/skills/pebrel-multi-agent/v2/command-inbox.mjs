import { createHash } from "node:crypto";
import fs from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";

const RECENT_MS = 7 * 24 * 60 * 60 * 1000;
const require = createRequire(import.meta.url);

function invalidRequest() {
  throw Object.assign(new Error("invalid_inbox_request"), { status: 400 });
}

function validKey(key) {
  return typeof key === "string" && key.length > 0 && key.length <= 256;
}

function validTime(time) {
  return typeof time === "string" && /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/.test(time) && Number.isFinite(Date.parse(time));
}

export function inboxQuery(params) {
  const member = params.get("member") ?? "lead";
  const limit = params.get("limit") ?? "30";
  const unread = params.get("unread") ?? "0";
  if (!validKey(member) || !/^\d{1,3}$/.test(limit) || Number(limit) < 1 || Number(limit) > 100 || !["0", "1"].includes(unread)) {
    invalidRequest();
  }
  const group = params.get("group");
  const online = params.get("online") ?? "0";
  if ((group !== null && !validKey(group)) || !["0", "1"].includes(online)) invalidRequest();
  return { member, unread: unread === "1", limit: Number(limit), group, online: online === "1" };
}

export function readInboxPage(db, { member, unread, limit, beforeTime, beforeId, inclusive = false, recentSince }) {
  const filters = ["to_id = ?"];
  const args = [member];
  if (unread) filters.push("status IN ('queued', 'delivered')");
  if (beforeId !== undefined) {
    filters.push(`(created_at, id) ${inclusive ? "<=" : "<"} (?, ?)`);
    args.push(beforeTime, beforeId);
  }
  if (recentSince) {
    filters.push("EXISTS (SELECT 1 FROM messages WHERE created_at >= ?)");
    args.push(recentSince);
  }
  const hasContext = db.prepare('PRAGMA table_info(messages)').all().some(column => column.name === 'sender_ctx_limit');
  const context = hasContext ? 'sender_ctx_tokens, sender_ctx_limit' : 'NULL AS sender_ctx_tokens, NULL AS sender_ctx_limit';
  return db.prepare(`SELECT id, thread_id, from_id, to_id, kind, body, status, created_at, acked_at, reply_to, ${context}
    FROM messages WHERE ${filters.join(" AND ")} ORDER BY created_at DESC, id DESC LIMIT ?`).all(...args, limit + 1);
}

export function daemonInboxPage(db, params) {
  const query = inboxQuery(params);
  const beforeTime = params.get("before_time") ?? undefined;
  const beforeId = params.get("before_id") ?? undefined;
  if ((beforeTime !== undefined || beforeId !== undefined) && (!validTime(beforeTime) || !validKey(beforeId))) {
    invalidRequest();
  }
  return readInboxPage(db, { ...query, beforeTime, beforeId, inclusive: params.get("inclusive") === "1" });
}

function readOfflineInbox(project, query) {
  const file = path.join(project.bus, "v2", "state.sqlite");
  if (!fs.statSync(file, { throwIfNoEntry: false })?.isFile()) return [];
  const { DatabaseSync } = require("node:sqlite");
  const db = new DatabaseSync(file, { readOnly: true });
  try {
    return readInboxPage(db, query);
  } finally {
    db.close();
  }
}

function parseCursor(raw, query) {
  if (raw === null) return null;
  if (raw.length > 2000 || !/^[\w-]+$/.test(raw)) invalidRequest();
  let cursor;
  try { cursor = JSON.parse(Buffer.from(raw, "base64url")); } catch { invalidRequest(); }
  if (!cursor || !validTime(cursor.t) || !validKey(cursor.id) || !validKey(cursor.p)
      || cursor.member !== query.member || cursor.unread !== query.unread || cursor.group !== query.group
      || cursor.online !== query.online) invalidRequest();
  return cursor;
}

function compareDescending(left, right) {
  return left < right ? 1 : left > right ? -1 : 0;
}

export async function collectInbox(params, projects, findDaemonEntry, daemonFetch) {
  const query = inboxQuery(params);
  const cursor = parseCursor(params.get("cursor"), query);
  const since = new Date(Date.now() - RECENT_MS).toISOString();
  const pages = await Promise.all(projects.map(async (project) => {
    const entry = findDaemonEntry(project.id);
    const online = entry?.status === "online";
    if ((query.online && !online) || (query.group !== null && project.group !== query.group)) return { messages: [] };
    const bounds = cursor ? { beforeTime: cursor.t, beforeId: cursor.id, inclusive: project.id < cursor.p } : {};
    let rows;
    if (online) {
      const request = new URLSearchParams({ member: query.member, unread: query.unread ? "1" : "0", limit: query.limit });
      if (cursor) {
        request.set("before_time", bounds.beforeTime);
        request.set("before_id", bounds.beforeId);
        if (bounds.inclusive) request.set("inclusive", "1");
      }
      try {
        rows = (await daemonFetch(project, `/inbox-page?${request}`, { timeout: 2200 })).messages;
      } catch { /* An older or disconnected daemon can still have a readable local store. */ }
    }
    try {
      rows ??= readOfflineInbox(project, { ...query, ...bounds,
        recentSince: online || entry?.last_seen_at >= since ? null : since });
      return { messages: rows.map((row) => ({ ...row, project_id: project.id,
        project_name: project.name, group: project.group ?? null,
        unread: row.status === "queued" || row.status === "delivered" })) };
    } catch {
      return { unavailable: project.id, messages: [] };
    }
  }));
  const messages = pages.flatMap((page) => page.messages).sort((a, b) =>
    compareDescending(a.created_at, b.created_at) || compareDescending(a.id, b.id) || compareDescending(a.project_id, b.project_id));
  const has_more = messages.length > query.limit;
  messages.length = Math.min(messages.length, query.limit);
  const last = messages.at(-1);
  const next_cursor = has_more ? Buffer.from(JSON.stringify({ t: last.created_at, id: last.id,
    p: last.project_id, member: query.member, unread: query.unread, group: query.group, online: query.online })).toString("base64url") : null;
  return { ok: true, messages, has_more, next_cursor, unavailable_projects: pages.flatMap((page) => page.unavailable ?? []) };
}

export async function handleInboxRequest({ method, pathname, params, req, res, projects,
  findProject, findDaemonEntry, daemonFetch, sendJson, readJsonBody }) {
  if (pathname === "/api/inbox" && method === "GET") {
    const data = await collectInbox(params, projects, findDaemonEntry, daemonFetch);
    sendJson(res, 200, data);
    return;
  }
  const type = req.headers["content-type"]?.split(";", 1)[0].trim().toLowerCase();
  if (type !== "application/json") return sendJson(res, 415, { ok: false, error: "expected_json" });
  const body = await readJsonBody(req);
  if (!validKey(body?.project_id)) invalidRequest();
  const project = findProject(body.project_id);
  if (!project) return sendJson(res, 404, { ok: false, error: "not_found" });
  try {
    const data = await daemonFetch(project, "/inbox-reply", { method: "POST", body });
    return sendJson(res, 200, data);
  } catch (error) {
    return sendJson(res, error.status || 502, error.upstream || { ok: false, error: error.code || error.message });
  }
}

export function replyToInbox(store, { message_id, body } = {}, reviewer = null) {
  if (!validKey(message_id) || typeof body !== "string" || !body.trim() || body.length > 16_000) invalidRequest();
  const original = store.getMessage(message_id);
  if (original?.to_id !== "lead") throw Object.assign(new Error("message_not_found"), { status: 404 });
  const text = body.trim();
  const id = `msg_${createHash("sha256").update(JSON.stringify([message_id, text])).digest("hex")}`;
  return store.replyAndAckInbox(original, text, id, original.kind === "ask" ? original.from_id : reviewer || original.from_id);
}
