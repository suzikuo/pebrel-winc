#!/usr/bin/env node
// V2 Thin stdio MCP Server (`orch-mcp.mjs`) — Orca-inspired structured inter-agent communication & task pool tools.
// Zero external dependencies (JSON-RPC 2.0 over newline-delimited JSON on stdin/stdout).
// Reads daemon URL & auth token from `<bus>/v2/daemon.json` automatically (zero hardcoded secrets).

import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import { readDaemonMeta } from "./orch-daemon.mjs";
import { MEMORY_MATCH_TOOL } from "./memory.mjs";
import { CONFIG_TOOLS } from "./orch-config.mjs";
import { COLLABORATION_TOOLS, COMPOUND_ACTIONS } from "./collaboration.mjs";

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (!a.startsWith("--")) continue;
    const next = argv[i + 1];
    if (next !== undefined && !next.startsWith("--")) {
      out[a.slice(2)] = next;
      i += 1;
    } else {
      out[a.slice(2)] = true;
    }
  }
  return out;
}

const CLI_ARGS = parseArgs(process.argv.slice(2));
const BUS_DIR = path.resolve(String(CLI_ARGS.bus || process.env.ORCH_BUS_DIR || path.join(process.cwd(), ".agent-bus")));
const DEFAULT_MEMBER = String(CLI_ARGS.member || process.env.ORCH_MEMBER_ID || "agent");
const MEMBER_SESSION_KEY = process.env.ORCH_MEMBER_SESSION_KEY;

const TRANSIENT_NET_CODES = new Set(["ECONNREFUSED", "ECONNRESET", "ETIMEDOUT", "EPIPE", "UND_ERR_CONNECT_TIMEOUT"]);

function isTransientNetError(err) {
  if (!err || typeof err !== "object") return false;
  if (TRANSIENT_NET_CODES.has(err.code) || TRANSIENT_NET_CODES.has(err.cause?.code)) return true;
  const msg = String(err.message || "");
  return /fetch failed|ECONNREFUSED|ECONNRESET|ETIMEDOUT|socket hang up/i.test(msg);
}

async function callDaemon(method, apiPath, body = null, { allowInvalid = false, retry = true, headers: extraHeaders = null, onHeaders = null } = {}) {
  // Retry once on connection-level failures: the daemon may have restarted with a new
  // port/token, so re-read daemon.json and replay the same request.
  for (let attempt = 0; ; attempt += 1) {
    const meta = readDaemonMeta(BUS_DIR);
    if (!meta?.url || !meta?.token) {
      throw new Error(`orch-daemon not running (missing ${path.join(BUS_DIR, "v2", "daemon.json")})`);
    }
    try {
      const opts = {
        method,
        headers: {
          Authorization: `Bearer ${meta.token}`,
          "Content-Type": "application/json",
          "X-Orch-Member": DEFAULT_MEMBER,
          ...(MEMBER_SESSION_KEY ? { "X-Orch-Member-Session": MEMBER_SESSION_KEY } : {}),
          ...(extraHeaders || {}),
        },
      };
      if (body != null) opts.body = JSON.stringify(body);
      const res = await fetch(`${meta.url}${apiPath}`, opts);
      const data = await res.json();
      if (onHeaders) onHeaders(res.headers);
      if (!res.ok || (!allowInvalid && data?.ok === false)) {
        const err = new Error(data?.error || `HTTP ${res.status}`);
        err.status = res.status;
        err.code = data?.error;
        err.data = data;
        throw err;
      }
      return data;
    } catch (err) {
      if (retry && attempt === 0 && isTransientNetError(err)) {
        await new Promise((r) => setTimeout(r, 150));
        continue;
      }
      throw err;
    }
  }
}

const pendingDeliveryTokens = new WeakMap();
const pendingAcks = [];

async function confirmDelivery(token) {
  if (!token) return "drop";
  try {
    const data = await callDaemon("POST", "/mcp/delivery-confirm", { token, member_id: DEFAULT_MEMBER }, { retry: false, allowInvalid: true });
    return data?.ok === false ? "drop" : "ok";
  } catch (err) {
    if (Number(err?.status) === 404 || err?.code === "delivery_token_not_found") return "drop";
    return "retry";
  }
}

// A host tool call received after a delivered response proves the host
// consumed that response and handed the result to the model. Confirmation is
// never triggered by the stdout write callback itself.
async function flushPendingAcks(method) {
  if (method !== "tools/call" || !pendingAcks.length) return;
  for (const entry of pendingAcks.splice(0)) {
    if (entry.writeDone) {
      await Promise.race([entry.writeDone, new Promise((resolve) => setTimeout(resolve, 2000))]);
    }
    if (entry.writeFailed) continue;
    const status = await confirmDelivery(entry.token);
    if (status === "retry") pendingAcks.push(entry);
  }
}

const TOOLS = [
  MEMORY_MATCH_TOOL,
  ...COLLABORATION_TOOLS,
  {
    name: "team_members",
    description: "List all team members, roles, live states, worktrees, and current jobs.",
    inputSchema: { type: "object", properties: {} },
  },
  {
    name: "team_send",
    description: "Send a message to a member in the current thread.",
    inputSchema: {
      type: "object",
      required: ["to", "body"],
      properties: {
        to: { type: "string", description: "Recipient member id (e.g. pm, dev, qa, lead)" },
        body: { type: "string", description: "Message text" },
        thread_id: { type: "string", description: "Optional thread id (defaults to 'general')" },
        kind: { type: "string", enum: ["chat", "dispatch", "reply", "wake"], description: "Message kind" },
        reply_to: { type: "string", description: "Optional message id being replied to" },
        ack_delivery_id: { type: "string", description: "Optional idempotent direct-reply delivery id from the wake prompt" },
        attachments: { type: "array", items: { type: "string" }, description: "Optional file paths" },
      },
    },
  },
  {
    name: "job_enqueue",
    description: "Enqueue a new DAG job into the Task Pool.",
    inputSchema: {
      type: "object",
      required: ["run_id", "title"],
      properties: {
        id: { type: "string" },
        run_id: { type: "string" },
        title: { type: "string" },
        role: { type: "string", description: "Target role (dev, qa, review, etc.)" },
        priority: { type: "number" },
        depends_on: { type: "array", items: { type: "string" } },
        brief_path: { type: "string" },
        report_path: { type: "string" },
        max_rework: { type: "number" },
      },
    },
  },
  {
    name: "job_list",
    description: "List jobs in the Task Pool (optionally filtered by run_id).",
    inputSchema: {
      type: "object",
      properties: { run_id: { type: "string" } },
    },
  },
  {
    name: "job_claim",
    description: "Claim a queued job for a member (queued -> running).",
    inputSchema: {
      type: "object",
      required: ["job_id"],
      properties: {
        job_id: { type: "string" },
        member_id: { type: "string" },
      },
    },
  },
  {
    name: "job_ack",
    description: "Acknowledge an assigned job. Pass assigned_at from the assignment to bind the ACK to its lease.",
    inputSchema: {
      type: "object",
      required: ["job_id"],
      properties: {
        job_id: { type: "string" },
        member_id: { type: "string" },
        assigned_at: { type: "string" },
      },
    },
  },
  {
    name: "job_complete",
    description: "Mark a job done/failed/review, optionally enqueue its worktree branch to Merge Queue, and notify PM.",
    inputSchema: {
      type: "object",
      required: ["job_id"],
      properties: {
        job_id: { type: "string" },
        status: { type: "string", enum: ["done", "failed", "review", "cancelled"] },
        summary: { type: "string" },
        report_path: { type: "string" },
        enqueue_merge: { type: "boolean" },
        diff_stat: { type: "string" },
      },
    },
  },
  {
    name: "job_rework",
    description: "Send a job back to queued for rework (enforces max_rework cap).",
    inputSchema: {
      type: "object",
      required: ["job_id"],
      properties: {
        job_id: { type: "string" },
        reason: { type: "string" },
        brief_path: { type: "string" },
        auto_memory: { type: "boolean", description: "Capture the rework reason as a candidate memory (default true)" },
      },
    },
  },
  {
    name: "job_update",
    description: "Edit a queued job (only state=queued; running/done/failed/review/cancelled return 409).",
    inputSchema: {
      type: "object",
      required: ["job_id"],
      properties: {
        job_id: { type: "string" },
        title: { type: "string" },
        role: { type: "string" },
        priority: { type: "number" },
        depends_on: { type: "array", items: { type: "string" } },
        brief_path: { type: "string" },
        report_path: { type: "string" },
        summary: { type: "string" },
      },
    },
  },
  {
    name: "job_delete",
    description: "Delete a queued job (only state=queued; running/done/failed/review/cancelled return 409).",
    inputSchema: {
      type: "object",
      required: ["job_id"],
      properties: {
        job_id: { type: "string" },
        reason: { type: "string" },
      },
    },
  },
  {
    name: "merge_queue_list",
    description: "List worktree branches queued for review and merge.",
    inputSchema: {
      type: "object",
      properties: { run_id: { type: "string" } },
    },
  },
  {
    name: "merge_enqueue",
    description: "Preflight (clean worktree, commits ahead) + enqueue a job's branch into the serial Merge Queue.",
    inputSchema: {
      type: "object",
      properties: {
        job_id: { type: "string" },
        run_id: { type: "string" },
        member_id: { type: "string" },
        repo_root: { type: "string" },
        branch: { type: "string" },
        worktree: { type: "string" },
        source_sha: { type: "string" },
        base_branch: { type: "string" },
        diff_stat: { type: "string" },
        verify_cmd: { type: "string" },
        priority: { type: "number" },
      },
    },
  },
  {
    name: "merge_retry",
    description: "Requeue a conflict/failed merge item (optionally with a new source_sha) and wake the worker.",
    inputSchema: {
      type: "object",
      required: ["merge_id"],
      properties: {
        merge_id: { type: "number" },
        source_sha: { type: "string" },
      },
    },
  },
  {
    name: "memory_skeleton_read",
    description: "Read the MEMORY.md skeleton (path/exists/content/line_count/byte_length/updated_at).",
    inputSchema: { type: "object", properties: {} },
  },
  {
    name: "memory_skeleton_update",
    description: "Curator-only (pm/lead): overwrite MEMORY.md as UTF-8 without BOM, <=80 lines / 6KB, no secrets.",
    inputSchema: {
      type: "object",
      required: ["content"],
      properties: {
        content: { type: "string", description: "Full MEMORY.md body" },
        actor_id: { type: "string", description: "Curator acting on the change (defaults to current member)" },
      },
    },
  },
  {
    name: "memory_propose",
    description: "Propose a candidate team memory (always candidate, never auto-active; secrets are rejected).",
    inputSchema: {
      type: "object",
      required: ["title", "rule"],
      properties: {
        title: { type: "string" },
        rule: { type: "string" },
        scope: { type: "string" },
        role: { type: "string" },
        triggers: { type: "array", items: { type: "string" } },
        rationale: { type: "string" },
        source_run: { type: "string" },
        source_job: { type: "string" },
        proposed_by: { type: "string" },
      },
    },
  },
  {
    name: "memory_list",
    description: "List memories by status/role/scope/query; returns { memories, stats } (candidate queue size included).",
    inputSchema: {
      type: "object",
      properties: {
        status: { type: "string", description: "candidate | active | superseded | rejected | all" },
        role: { type: "string" },
        scope: { type: "string" },
        q: { type: "string", description: "FTS query text" },
        stale_days: { type: "number" },
        limit: { type: "number" },
      },
    },
  },
  {
    name: "memory_curate",
    description: "Curator-only (pm/lead): approve/update/supersede/reject a memory. Only curators may activate.",
    inputSchema: {
      type: "object",
      required: ["memory_id", "action"],
      properties: {
        memory_id: { type: "string" },
        action: { type: "string", enum: ["approve", "update", "supersede", "reject"] },
        patch: { type: "object" },
        replacement_id: { type: "string" },
        replacement: { type: "object" },
        reason: { type: "string" },
        actor_id: { type: "string" },
      },
    },
  },
  {
    name: "run_distill",
    description: "Curator-only (pm/lead): mark a run distilled to unblock GC; optional auto_gc runs real GC.",
    inputSchema: {
      type: "object",
      required: ["run_id"],
      properties: {
        run_id: { type: "string" },
        auto_gc: { type: "boolean" },
        actor_id: { type: "string" },
      },
    },
  },
  {
    name: "bus_gc",
    description: "Curator-only (pm/lead): run bus GC. dry_run defaults to true; set dry_run:false to prune.",
    inputSchema: {
      type: "object",
      properties: {
        dry_run: { type: "boolean", description: "Default true; false prunes for real" },
        policy: { type: "object", description: "GC policy overrides (keep_runs, min_age_hours, ...)" },
        actor_id: { type: "string" },
      },
    },
  },
];

async function executeTool(name, args = {}) {
  switch (name) {
    case "config_show":
      const query = args.cli ? `?cli=${encodeURIComponent(args.cli)}` : "";
      return callDaemon("GET", `/config/show${query}`, null, { allowInvalid: true });
    case "config_validate":
      return callDaemon("GET", "/config/validate", null, { allowInvalid: true });
    case "team_members":
      return callDaemon("GET", "/members");
    case "team_inbox": {
      const rpc = await callDaemon("POST", `/mcp?member=${encodeURIComponent(DEFAULT_MEMBER)}`, {
        jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args },
      }, { retry: false });
      const out = JSON.parse(rpc.result.content[0].text);
      const token = out && typeof out === "object" ? out.delivery_ack_token : null;
      if (token && out && typeof out === "object") {
        delete out.delivery_ack_token;
        pendingDeliveryTokens.set(out, token);
      }
      return out;
    }
    case "team_send":
    case "team_ask":
    case "reply_ask":
    case "approve_review":
    case "request_rework":
    case "submit_turn_artifact":
    case "joint_review_respond":
    case "joint_review_enqueue":
    case "team_card_send":
    case "team_card_submit":
    case "team_card_close":
    case "job_complete":
    case "job_rework": {
      const rpc = await callDaemon("POST", `/mcp?member=${encodeURIComponent(DEFAULT_MEMBER)}`, {
        jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args },
      }, { retry: COMPOUND_ACTIONS.includes(name) || name === "team_card_submit" || (name === "team_send" && Boolean(args.ack_delivery_id)) });
      return JSON.parse(rpc.result.content[0].text);
    }
    case "job_enqueue":
      return callDaemon("POST", "/jobs", args);
    case "job_list": {
      const q = args.run_id ? `?run_id=${encodeURIComponent(args.run_id)}` : "";
      return callDaemon("GET", `/jobs${q}`);
    }
    case "job_claim":
      return callDaemon("POST", `/jobs/${encodeURIComponent(args.job_id)}/claim`, {
        member_id: args.member_id || DEFAULT_MEMBER,
      });
    case "job_ack":
      return callDaemon("POST", `/jobs/${encodeURIComponent(args.job_id)}/ack`, {
        member_id: args.member_id || DEFAULT_MEMBER,
        assigned_at: args.assigned_at,
      });
    case "job_update": {
      const patch = {};
      for (const f of ["title", "role", "priority", "depends_on", "brief_path", "report_path", "summary"]) {
        if (Object.prototype.hasOwnProperty.call(args, f)) patch[f] = args[f];
      }
      return callDaemon("PATCH", `/jobs/${encodeURIComponent(args.job_id)}`, patch);
    }
    case "job_delete":
      return callDaemon(
        "DELETE",
        `/jobs/${encodeURIComponent(args.job_id)}`,
        args.reason != null ? { reason: args.reason } : {},
      );
    case "merge_queue_list": {
      const q = args.run_id ? `?run_id=${encodeURIComponent(args.run_id)}` : "";
      return callDaemon("GET", `/merge-queue${q}`);
    }
    case "merge_enqueue":
      return callDaemon("POST", "/merge-queue", args);
    case "merge_retry":
      return callDaemon("POST", `/merge-queue/${encodeURIComponent(args.merge_id)}/retry`, {
        ...(args.source_sha ? { source_sha: args.source_sha } : {}),
      });
    case "memory_skeleton_read":
      return callDaemon("GET", "/memory/skeleton");
    case "memory_skeleton_update":
      return callDaemon("PUT", "/memory/skeleton", {
        content: args.content,
        actor_id: args.actor_id || DEFAULT_MEMBER,
      });
    case "memory_propose":
      return callDaemon("POST", "/memories", {
        ...args,
        actor_id: args.actor_id || DEFAULT_MEMBER,
        proposed_by: args.proposed_by || DEFAULT_MEMBER,
      });
    case "memory_match":
      return callDaemon("POST", "/memories/match", args);
    case "memory_list": {
      const params = new URLSearchParams();
      for (const f of ["status", "role", "scope", "q", "stale_days", "limit"]) {
        if (args[f] !== undefined && args[f] !== null) params.set(f, String(args[f]));
      }
      const q = params.toString();
      return callDaemon("GET", `/memories${q ? `?${q}` : ""}`);
    }
    case "memory_curate":
      return callDaemon("POST", `/memories/${encodeURIComponent(args.memory_id)}/curate`, {
        action: args.action,
        patch: args.patch || null,
        replacement_id: args.replacement_id || null,
        replacement: args.replacement || null,
        reason: args.reason || "",
        actor_id: args.actor_id || DEFAULT_MEMBER,
      });
    case "run_distill":
      return callDaemon("POST", `/runs/${encodeURIComponent(args.run_id)}/distill`, {
        actor_id: args.actor_id || DEFAULT_MEMBER,
        auto_gc: Boolean(args.auto_gc),
      });
    case "bus_gc":
      return callDaemon("POST", "/gc", {
        dry_run: args.dry_run !== false,
        policy: args.policy || args,
        actor_id: args.actor_id || DEFAULT_MEMBER,
      });
    default:
      throw new Error(`unknown tool: ${name}`);
  }
}

function writeResponse(obj, callback = undefined) {
  process.stdout.write(`${JSON.stringify(obj)}\n`, callback);
}

async function handleRequest(msg) {
  if (!msg || typeof msg !== "object") return;
  const { id, method, params } = msg;

  // Notifications have no id
  if (id === undefined) return;

  try {
    await flushPendingAcks(method);
    if (method === "initialize") {
      if (MEMBER_SESSION_KEY) await callDaemon("POST", "/member-session/ready");
      return writeResponse({
        jsonrpc: "2.0",
        id,
        result: {
          protocolVersion: "2024-11-05",
          capabilities: { tools: {} },
          serverInfo: { name: "pebrel-orch-mcp", version: "2.0.0" },
        },
      });
    }
    if (method === "ping") {
      return writeResponse({ jsonrpc: "2.0", id, result: {} });
    }
    if (method === "tools/list") {
      return writeResponse({ jsonrpc: "2.0", id, result: { tools: [...TOOLS, ...CONFIG_TOOLS] } });
    }
    if (method === "tools/call") {
      const toolName = params?.name;
      const toolArgs = params?.arguments || {};
      const out = await executeTool(toolName, toolArgs);
      const token = out && typeof out === "object" ? pendingDeliveryTokens.get(out) : null;
      if (token) pendingDeliveryTokens.delete(out);
      const response = {
        jsonrpc: "2.0",
        id,
        result: {
          content: [{ type: "text", text: JSON.stringify(out, null, 2) }],
          isError: out?.ok === false,
        },
      };
      if (token) {
        let resolveWrite;
        const entry = { token, requestId: id, writeFailed: false, writeDone: new Promise((resolve) => { resolveWrite = resolve; }) };
        pendingAcks.push(entry);
        return writeResponse(response, (err) => {
          if (err) {
            entry.writeFailed = true;
            const idx = pendingAcks.indexOf(entry);
            if (idx >= 0) pendingAcks.splice(idx, 1);
          }
          resolveWrite();
        });
        });
      }
      return writeResponse(response);
    }
    return writeResponse({
      jsonrpc: "2.0",
      id,
      error: { code: -32601, message: `Method not found: ${method}` },
    });
  } catch (err) {
    if (method === "tools/call") {
      const body = { ok: false, error: err?.code || String(err?.message || err) };
      for (const key of ["state", "field", "pattern", "line_count", "byte_length", "max_lines", "max_bytes", "limit", "files", "file_count"]) {
        if (err?.data?.[key] !== undefined) body[key] = err.data[key];
      }
      return writeResponse({
        jsonrpc: "2.0",
        id,
        result: {
          content: [{ type: "text", text: JSON.stringify(body) }],
          isError: true,
        },
      });
    }
    return writeResponse({
      jsonrpc: "2.0",
      id,
      error: { code: -32000, message: String(err?.message || err) },
    });
  }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  try {
    const parsed = JSON.parse(trimmed);
    handleRequest(parsed).catch(() => {});
  } catch {}
});
