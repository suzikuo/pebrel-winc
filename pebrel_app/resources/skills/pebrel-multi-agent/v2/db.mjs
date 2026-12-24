#!/usr/bin/env node
// V2 Event-Sourced SQLite (WAL) State Store for Pebrel Multi-Agent Orchestration.
// Zero external dependencies — uses Node 22+/24+ built-in `node:sqlite`.
// Decouples:
//   1. Team & Messaging (members, threads, messages with queued->delivered->acked)
//   2. Task Pool & Merge Queue (runs, jobs DAG, merge_queue)
//   3. Approvals & Audit (approvals from Hook or ACP, audit_log, events stream)

import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { createRequire } from "node:module";
import { getDefaultCliValue } from "../scripts/cli-catalog.mjs";
import { DELIVERY_SCHEMA, dispatchMessage, allowedAckDeliveryIds } from "./delivery.mjs";
import { jointReviewCanRespond, jointReviewView, jointSubmittedMembers, listJointReviews, openJointMessageReview } from "./joint-review-store.mjs";
import { mentionTargets, revokeQueuedSideReceipts, sideMentionIds } from "./mentions.mjs";
import { TERMINAL_RUN_STATES, ensureNoticeSchema } from "./notice-routing.mjs";
import { TURN_SCHEMA } from "./turn-ledger.mjs";
import { PROTOCOL_SCHEMA } from "./protocol-engine.mjs";
import { MEMBER_QUOTA_SCHEMA } from "./member-quota.mjs";
import {
  CARD_RESULT_REDACTED_BODY,
  CardError,
  buildCardResult,
  canSeeCardResponse,
  decorateCardState,
  formatCardResultBody,
  formatCardSummary,
  resultMessageId,
  validateCardResponse,
} from "./cards.mjs";
import { readJobs, readRuns } from "./orch-history.mjs";
import {
  MAX_SKELETON_LINES,
  buildFtsQuery,
  detectSecrets,
  matchTriggers,
  memoryRoleMatches,
  normalizeRole,
  readSkeleton,
  tokenizeForSearch,
  tokenizeForSearchList,
} from "./memory.mjs";

export function nowIso() {
  return new Date().toISOString();
}

export function newId(prefix = "id") {
  return `${prefix}_${Date.now().toString(36)}_${crypto.randomBytes(3).toString("hex")}`;
}

function safeJsonParse(raw, fallback) {
  if (raw == null || raw === "") return fallback;
  try {
    return JSON.parse(raw);
  } catch {
    return fallback;
  }
}

function jobEditError(code, { status = 400, field, state } = {}) {
  const err = Object.assign(new Error(code), { code, status });
  if (field) err.field = field;
  if (state) err.state = state;
  return err;
}

const JOB_PATCH_FIELDS = ["title", "role", "priority", "depends_on", "brief_path", "report_path", "summary"];

const DEFAULT_JOB_LEASE_MS = 30_000;

const CANDIDATE_QUEUE_LIMIT = 50;

// P22-2 merge queue state machine.
const MERGE_ACTIVE_STATUSES = Object.freeze([
  "queued",
  "rebasing",
  "verifying",
  "merging",
  "waiting_clean_main",
]);
const MERGE_STATUSES = new Set([
  "queued",
  "pending",
  "waiting_clean_main",
  "rebasing",
  "verifying",
  "merging",
  "merged",
  "conflict",
  "failed",
  "cancelled",
]);
const MERGE_PATCH_FIELDS = new Set([
  "status",
  "source_sha",
  "base_sha",
  "merged_sha",
  "verify_cmd",
  "verify_output",
  "conflict_files_json",
  "conflict_summary",
  "note",
  "priority",
  "diff_stat",
  "started_at",
  "completed_at",
  "branch",
  "worktree",
  "repo_root",
  "base_branch",
]);

function cpLength(value) {
  return Array.from(String(value ?? "")).length;
}

function memoryError(code, { status = 400, ...extra } = {}) {
  return Object.assign(new Error(code), { code, status }, extra);
}

function dbError(code, { status = 400, ...extra } = {}) {
  return Object.assign(new Error(code), { code, status }, extra);
}

// ---------------- audit.jsonl mirror (NDJSON, redacted) ----------------

// Kept in sync with the pattern names in memory.mjs#detectSecrets so masked
// output matches the secret detector exactly (detectSecrets only reports a hit,
// not positions, so the same shapes are re-applied here to redact).
const AUDIT_SECRET_MASKS = [
  [/Bearer\s+[A-Za-z0-9._-]{20,}/g, "Bearer [REDACTED]"],
  [/\b(?:sk-[A-Za-z0-9]{20,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16})\b/g, "[REDACTED]"],
  [/-----BEGIN [A-Z ]+ PRIVATE KEY-----/g, "[REDACTED]"],
];

function maskAuditSecrets(line) {
  let out = String(line);
  for (const [re, replacement] of AUDIT_SECRET_MASKS) out = out.replace(re, replacement);
  return out;
}

// Append one audit decision to `<busDir>/audit.jsonl`. Best-effort: any write
// failure only degrades to stderr and must never block approval decisions.
export function appendAuditMirror(busDir, entry, { maxBytes = 10 * 1024 * 1024, fsImpl = fs, auditFileMirror = true } = {}) {
  try {
    const e = entry || {};
    if (auditFileMirror === false || e.audit_file_mirror === false) return false;
    if (!busDir) return false;
    const row = {
      ts: e.ts || nowIso(),
      session_id: e.session_id ?? "",
      mode: e.mode ?? "",
      source: e.source ?? "",
      member_id: e.member_id ?? "",
      pane_id: e.pane_id ?? null,
      kind: e.kind ?? "",
      command: e.command ?? "",
      target_path: e.target_path ?? "",
      decision: e.decision ?? "",
      layer: e.layer ?? "",
      rule: e.rule ?? "",
      risk: e.risk ?? "",
      latency_ms: e.latency_ms ?? null,
      verified: e.verified ?? null,
    };
    let line = JSON.stringify(row);
    if (detectSecrets(line)) line = maskAuditSecrets(line);
    line += "\n";
    const dir = String(busDir);
    fsImpl.mkdirSync(dir, { recursive: true });
    const file = path.join(dir, "audit.jsonl");
    let currentSize = 0;
    try {
      currentSize = Number(fsImpl.statSync(file).size) || 0;
    } catch {
      currentSize = 0;
    }
    if (currentSize > maxBytes) {
      const f1 = path.join(dir, "audit.jsonl.1");
      const f2 = path.join(dir, "audit.jsonl.2");
      const f3 = path.join(dir, "audit.jsonl.3");
      try { fsImpl.rmSync(f3, { force: true }); } catch {}
      try { fsImpl.renameSync(f2, f3); } catch {}
      try { fsImpl.renameSync(f1, f2); } catch {}
      try { fsImpl.renameSync(file, f1); } catch {}
    }
    fsImpl.appendFileSync(file, line, { encoding: "utf8" });
    return true;
  } catch (err) {
    try {
      process.stderr.write(`[audit-mirror] ${err && err.message ? err.message : err}\n`);
    } catch {}
    return false;
  }
}

// External-content FTS5 index. Kept out of SCHEMA_SQL so a SQLite build without
// FTS5 can degrade to in-memory token matching instead of failing to open.
const MEMORY_FTS_SQL = `
CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
  title,
  rule,
  triggers_json,
  search_tokens,
  content='memories',
  content_rowid='rowid',
  tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER IF NOT EXISTS trg_memories_ai AFTER INSERT ON memories BEGIN
  INSERT INTO memories_fts(rowid, title, rule, triggers_json, search_tokens)
  VALUES (new.rowid, new.title, new.rule, new.triggers_json, new.search_tokens);
END;

CREATE TRIGGER IF NOT EXISTS trg_memories_ad AFTER DELETE ON memories BEGIN
  INSERT INTO memories_fts(memories_fts, rowid, title, rule, triggers_json, search_tokens)
  VALUES ('delete', old.rowid, old.title, old.rule, old.triggers_json, old.search_tokens);
END;

CREATE TRIGGER IF NOT EXISTS trg_memories_au AFTER UPDATE OF title, rule, triggers_json, search_tokens ON memories BEGIN
  INSERT INTO memories_fts(memories_fts, rowid, title, rule, triggers_json, search_tokens)
  VALUES ('delete', old.rowid, old.title, old.rule, old.triggers_json, old.search_tokens);
  INSERT INTO memories_fts(rowid, title, rule, triggers_json, search_tokens)
  VALUES (new.rowid, new.title, new.rule, new.triggers_json, new.search_tokens);
END;
`;

const SCHEMA_SQL = `
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  kind TEXT NOT NULL,
  entity_type TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_team_activity_id ON events(entity_id) WHERE kind = 'team.activity';
CREATE INDEX IF NOT EXISTS idx_team_activity_seq ON events(seq) WHERE kind = 'team.activity';
CREATE INDEX IF NOT EXISTS idx_team_activity_active ON events(json_extract(payload_json, '$.alert_key'))
  WHERE kind = 'team.activity' AND json_extract(payload_json, '$.active') = 1;

CREATE TABLE IF NOT EXISTS notice_cursors (
  name TEXT PRIMARY KEY,
  seq INTEGER NOT NULL DEFAULT 0,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS members (
  id TEXT PRIMARY KEY,
  role TEXT NOT NULL,
  cli TEXT NOT NULL,
  model TEXT NOT NULL DEFAULT 'default',
  mode TEXT,
  effort TEXT,
  pane_id INTEGER,
  window_id INTEGER,
  worktree TEXT,
  branch TEXT,
  state TEXT NOT NULL DEFAULT 'idle',
  current_job_id TEXT,
  persona TEXT DEFAULT '',
  is_coordinator INTEGER NOT NULL DEFAULT 0,
  last_run_id TEXT,
  last_active_at TEXT,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS resident_recovery (
  member_id TEXT PRIMARY KEY REFERENCES members(id) ON DELETE CASCADE,
  loss_id TEXT,
  reason TEXT,
  lost_at INTEGER,
  pane_id INTEGER,
  window_id INTEGER,
  attempts_json TEXT NOT NULL DEFAULT '[]',
  circuit_open INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS threads (
  id TEXT PRIMARY KEY,
  title TEXT NOT NULL,
  kind TEXT NOT NULL DEFAULT 'team',
  run_id TEXT,
  created_by TEXT NOT NULL DEFAULT 'lead',
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS messages (
  id TEXT PRIMARY KEY,
  thread_id TEXT NOT NULL,
  from_id TEXT NOT NULL,
  to_id TEXT NOT NULL,
  kind TEXT NOT NULL DEFAULT 'chat',
  body TEXT NOT NULL,
  attachments_json TEXT NOT NULL DEFAULT '[]',
  reply_to TEXT,
  status TEXT NOT NULL DEFAULT 'queued',
  retry_count INTEGER NOT NULL DEFAULT 0,
  actionable INTEGER NOT NULL DEFAULT 1,
  delivered_at TEXT,
  acked_at TEXT,
  created_at TEXT NOT NULL,
  revoked_at TEXT,
  revoke_json TEXT,
  FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_messages_to_status ON messages(to_id, status, created_at);
CREATE INDEX IF NOT EXISTS idx_messages_thread ON messages(thread_id, created_at);
CREATE INDEX IF NOT EXISTS idx_messages_reply_to ON messages(reply_to);
CREATE INDEX IF NOT EXISTS idx_messages_created_id ON messages(created_at, id);

-- Personal read position per channel. last_rowid is the highest messages.rowid
-- the member has read in that thread; unread counts compare against it so
-- refresh, pagination and reconnect keep one counting rule. No foreign key:
-- cursors may exist for the implicit general channel before any row is created.
CREATE TABLE IF NOT EXISTS thread_read_cursors (
  thread_id TEXT NOT NULL,
  member_id TEXT NOT NULL,
  last_rowid INTEGER NOT NULL DEFAULT 0,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (thread_id, member_id)
);
CREATE TABLE IF NOT EXISTS joint_reviews (
  message_id TEXT PRIMARY KEY,
  thread_id TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  reviewers_json TEXT NOT NULL DEFAULT '[]',
  state TEXT NOT NULL DEFAULT 'awaiting_review',
  approvals_json TEXT NOT NULL DEFAULT '{}',
  dissent_json TEXT NOT NULL DEFAULT '[]',
  revision INTEGER NOT NULL DEFAULT 1,
  job_id TEXT,
  run_id TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_joint_reviews_thread ON joint_reviews(thread_id, created_at);

CREATE TABLE IF NOT EXISTS runs (
  id TEXT PRIMARY KEY,
  title TEXT NOT NULL,
  goal TEXT NOT NULL DEFAULT '',
  project_root TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'running',
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS jobs (
  id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL,
  title TEXT NOT NULL,
  role TEXT NOT NULL DEFAULT 'dev',
  priority INTEGER NOT NULL DEFAULT 50,
  depends_on_json TEXT NOT NULL DEFAULT '[]',
  brief_path TEXT,
  report_path TEXT,
  state TEXT NOT NULL DEFAULT 'queued',
  assigned_to TEXT,
  assigned_at TEXT,
  lease_expires_at TEXT,
  rework_count INTEGER NOT NULL DEFAULT 0,
  max_rework INTEGER NOT NULL DEFAULT 2,
  summary TEXT DEFAULT '',
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  completed_at TEXT,
  FOREIGN KEY (run_id) REFERENCES runs(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_jobs_run_state ON jobs(run_id, state, priority DESC);

CREATE TABLE IF NOT EXISTS merge_queue (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  run_id TEXT NOT NULL,
  job_id TEXT NOT NULL,
  member_id TEXT NOT NULL,
  branch TEXT NOT NULL,
  worktree TEXT NOT NULL,
  base_branch TEXT NOT NULL DEFAULT 'HEAD',
  diff_stat TEXT DEFAULT '',
  status TEXT NOT NULL DEFAULT 'pending',
  note TEXT DEFAULT '',
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_merge_run_status ON merge_queue(run_id, status);

CREATE TABLE IF NOT EXISTS approvals (
  id TEXT PRIMARY KEY,
  pane_id INTEGER,
  window_id INTEGER,
  member_id TEXT,
  source TEXT NOT NULL DEFAULT 'hook',
  kind TEXT NOT NULL DEFAULT 'command',
  tool_name TEXT DEFAULT 'Bash',
  command TEXT DEFAULT '',
  target_path TEXT DEFAULT '',
  summary_zh TEXT DEFAULT '',
  risk TEXT NOT NULL DEFAULT 'medium',
  fingerprint TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  decided_by TEXT,
  reason TEXT DEFAULT '',
  created_at TEXT NOT NULL,
  decided_at TEXT,
  escalated_at TEXT,
  timeout_sec INTEGER,
  suggestion_zh TEXT DEFAULT '',
  redline_id TEXT DEFAULT '',
  hard_deny INTEGER NOT NULL DEFAULT 0,
  cleanup_json TEXT DEFAULT '[]'
);
CREATE INDEX IF NOT EXISTS idx_approvals_status ON approvals(status, created_at);
CREATE INDEX IF NOT EXISTS idx_approvals_fp ON approvals(fingerprint, status);

CREATE TABLE IF NOT EXISTS session_allowlist (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  pattern TEXT NOT NULL,
  display_label TEXT NOT NULL,
  scope TEXT NOT NULL DEFAULT 'project',
  created_by TEXT NOT NULL DEFAULT 'human',
  source_approval_id TEXT,
  sample_command TEXT NOT NULL DEFAULT '',
  hit_count INTEGER NOT NULL DEFAULT 0,
  last_hit_at TEXT,
  created_at TEXT NOT NULL,
  UNIQUE(session_id, kind, pattern, scope)
);
CREATE INDEX IF NOT EXISTS idx_session_allowlist_sess ON session_allowlist(session_id, kind, pattern);

CREATE TABLE IF NOT EXISTS audit_log (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  actor TEXT NOT NULL,
  action TEXT NOT NULL,
  target TEXT NOT NULL DEFAULT '',
  decision TEXT NOT NULL,
  rule TEXT NOT NULL DEFAULT '',
  detail TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL,
  mode TEXT DEFAULT '',
  layer TEXT DEFAULT '',
  risk TEXT DEFAULT '',
  latency_ms INTEGER,
  meta_json TEXT DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS memories (
  id TEXT PRIMARY KEY,
  scope TEXT NOT NULL DEFAULT 'project',
  role TEXT NOT NULL DEFAULT '*',
  triggers_json TEXT NOT NULL DEFAULT '[]',
  title TEXT NOT NULL,
  rule TEXT NOT NULL,
  rationale TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'candidate',
  superseded_by TEXT,
  hits INTEGER NOT NULL DEFAULT 0,
  last_hit_at TEXT,
  source_run TEXT,
  source_job TEXT,
  proposed_by TEXT NOT NULL DEFAULT 'system',
  curated_by TEXT,
  curated_at TEXT,
  fingerprint TEXT NOT NULL,
  search_tokens TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_memories_status_role ON memories(status, role, hits DESC);
CREATE INDEX IF NOT EXISTS idx_memories_fingerprint ON memories(fingerprint, status);
CREATE INDEX IF NOT EXISTS idx_memories_source_run ON memories(source_run);

-- 1. 原生自愈事件审计表（时序只追加，pruneHistory 按 30 天 / 保留 >=1000 行裁剪）
CREATE TABLE IF NOT EXISTS recovery_events (
  id TEXT PRIMARY KEY,                      -- rec_<ts36>_<rand>
  job_id TEXT NOT NULL,
  run_id TEXT,
  member_id TEXT NOT NULL,
  pane_id INTEGER,
  category TEXT NOT NULL,                   -- normal_handoff | unrecoverable | output_truncated | context_overflow | transient_error | unknown_early_stop | system
  rule_id TEXT NOT NULL,                    -- R1_BALANCE_QUOTA | R2_OUTPUT_LIMIT | R3_RATE_LIMIT | ...
  action TEXT NOT NULL,                     -- ignore | scheduled | injected | circuit_open | reset | requeued
  attempt INTEGER NOT NULL DEFAULT 0,
  max_attempts INTEGER NOT NULL DEFAULT 3,
  backoff_sec INTEGER NOT NULL DEFAULT 0,
  tail_hash TEXT NOT NULL DEFAULT '',
  tail_snippet TEXT NOT NULL DEFAULT '',    -- 脱敏后 <=600 chars
  detail TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_recovery_events_created ON recovery_events(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_recovery_events_job ON recovery_events(job_id, member_id, created_at DESC);

-- 2. 原生自愈状态与熔断表（每 (job_id, member_id) 唯一，daemon 重启后保持熔断记忆）
CREATE TABLE IF NOT EXISTS recovery_state (
  job_id TEXT NOT NULL,
  member_id TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'normal',     -- normal | cooldown | circuit_open
  attempts INTEGER NOT NULL DEFAULT 0,
  consecutive_same_tail INTEGER NOT NULL DEFAULT 0,
  last_tail_hash TEXT NOT NULL DEFAULT '',
  last_category TEXT NOT NULL DEFAULT '',
  last_rule_id TEXT NOT NULL DEFAULT '',
  cooldown_until TEXT,
  tripped_at TEXT,
  tripped_reason TEXT NOT NULL DEFAULT '',
  reset_at TEXT,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (job_id, member_id)
);
CREATE INDEX IF NOT EXISTS idx_recovery_state_state ON recovery_state(state, updated_at DESC);

-- 3. 伴生脚本注册表（与 .agent-bus/scripts/scripts.json 双向同步 + 实时状态）
CREATE TABLE IF NOT EXISTS scripts (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  entry TEXT NOT NULL,                      -- 相对 .agent-bus/scripts/ 的文件名
  runtime TEXT NOT NULL DEFAULT 'auto',     -- auto | node | powershell | bash
  mode TEXT NOT NULL DEFAULT 'daemon',      -- daemon | interval
  args_json TEXT NOT NULL DEFAULT '[]',
  env_json TEXT NOT NULL DEFAULT '{}',
  enabled INTEGER NOT NULL DEFAULT 1,
  auto_start INTEGER NOT NULL DEFAULT 0,
  interval_sec INTEGER NOT NULL DEFAULT 60,
  timeout_sec INTEGER NOT NULL DEFAULT 0,
  restart_policy TEXT NOT NULL DEFAULT 'on-failure', -- never | on-failure | always
  backoff_json TEXT NOT NULL DEFAULT '[5,15,30,60]',
  cooldown_sec INTEGER NOT NULL DEFAULT 15,
  max_restarts INTEGER NOT NULL DEFAULT 5,
  max_triggers INTEGER NOT NULL DEFAULT 20,
  template_id TEXT,
  status TEXT NOT NULL DEFAULT 'stopped',   -- stopped | starting | running | backoff | circuit_open | error
  pid INTEGER,
  current_run_id TEXT,
  trigger_count INTEGER NOT NULL DEFAULT 0,
  consecutive_failures INTEGER NOT NULL DEFAULT 0,
  circuit_open INTEGER NOT NULL DEFAULT 0,
  last_exit_code INTEGER,
  last_error TEXT NOT NULL DEFAULT '',
  last_started_at TEXT,
  last_stopped_at TEXT,
  last_trigger_at TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

-- 4. 伴生脚本运行历史表（用于 PID 存活追踪、孤儿清理与退出码审计）
CREATE TABLE IF NOT EXISTS script_runs (
  id TEXT PRIMARY KEY,                      -- srun_<ts36>_<rand>
  script_id TEXT NOT NULL,
  pid INTEGER,
  pgid INTEGER,
  exe_hint TEXT NOT NULL DEFAULT '',        -- 用于启动孤儿清理的 cmdline 校验
  status TEXT NOT NULL DEFAULT 'running',   -- running | exited | stopped | timed_out | crashed | orphaned_reaped | stale_exit
  trigger_count INTEGER NOT NULL DEFAULT 0,
  exit_code INTEGER,
  signal TEXT,
  error TEXT NOT NULL DEFAULT '',
  started_at TEXT NOT NULL,
  stopped_at TEXT,
  FOREIGN KEY (script_id) REFERENCES scripts(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_script_runs_script ON script_runs(script_id, started_at DESC);
CREATE INDEX IF NOT EXISTS idx_script_runs_status ON script_runs(status);
`;

export function messageRecipients(message) {
  if (!message) return [];
  const side = Object.entries(safeJsonParse(message.receipts_json, {})).filter(([member]) => member !== message.to_id).map(([member, state]) => ({ member, state }));
  if (message.to_id === 'all' || ['human', 'user', 'system'].includes(message.to_id)) return side;
  return [{ member: message.to_id, state: message.status }, ...side];
}

export class OrchStore {
  constructor(dbPath, { leaseTtlMs = Number(process.env.ORCH_JOB_LEASE_MS) || DEFAULT_JOB_LEASE_MS, nowFn = Date.now } = {}) {
    this.dbPath = dbPath;
    this.leaseTtlMs = Math.max(1, Math.floor(Number(leaseTtlMs) || DEFAULT_JOB_LEASE_MS));
    this._now = typeof nowFn === "function" ? nowFn : Date.now;
    if (dbPath !== ":memory:") {
      fs.mkdirSync(path.dirname(path.resolve(dbPath)), { recursive: true });
    }
    // Load SQLite after the CLI has reported any unsupported runtime.
    const { DatabaseSync } = createRequire(import.meta.url)("node:sqlite");
    this.db = new DatabaseSync(dbPath);
    this.db.exec(SCHEMA_SQL);
    // Safe idempotent migrations for existing V2 SQLite DBs
    const messageCols = new Set(this.db.prepare('PRAGMA table_info(messages)').all().map(c => c.name));
    for (const name of ['sender_ctx_tokens', 'sender_ctx_limit']) {
      if (!messageCols.has(name)) this.db.exec(`ALTER TABLE messages ADD COLUMN ${name} INTEGER`);
    }
    if (!this.db.prepare('PRAGMA table_info(threads)').all().some(c => c.name === 'pinned_target_id')) {
      this.db.exec('ALTER TABLE threads ADD COLUMN pinned_target_id TEXT');
    }
    if (!messageCols.has('receipts_json')) {
      this.db.exec('ALTER TABLE messages ADD COLUMN receipts_json TEXT');
    }
    if (!messageCols.has('card_json')) {
      this.db.exec('ALTER TABLE messages ADD COLUMN card_json TEXT');
    }
    if (!messageCols.has('card_result_json')) {
      this.db.exec('ALTER TABLE messages ADD COLUMN card_result_json TEXT');
    }
    this.db.exec(`CREATE TABLE IF NOT EXISTS card_states (
      message_id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      closed_at TEXT,
      closed_by TEXT,
      close_reason TEXT,
      answered_by TEXT,
      answered_at TEXT,
      response_json TEXT,
      result_message_id TEXT,
      updated_at TEXT NOT NULL
    );`);
    if (!messageCols.has('actionable')) {
      this.db.exec('ALTER TABLE messages ADD COLUMN actionable INTEGER NOT NULL DEFAULT 1');
    }
    if (!messageCols.has('revoked_at')) {
      this.db.exec('ALTER TABLE messages ADD COLUMN revoked_at TEXT');
    }
    if (!messageCols.has('revoke_json')) {
      this.db.exec('ALTER TABLE messages ADD COLUMN revoke_json TEXT');
    }
    const approvalCols = this.db.prepare("PRAGMA table_info(approvals)").all();
    if (!approvalCols.some(column => column.name === "delivery_state")) {
      this.db.exec("ALTER TABLE approvals ADD COLUMN delivery_state TEXT");
    }
    this.db.exec(`CREATE INDEX IF NOT EXISTS idx_acp_approval_archive ON approvals(substr(fingerprint, 18))
      WHERE source = 'acp' AND delivery_state IN ('dismissed', 'converged')`);
    const memberCols = new Set(this.db.prepare("PRAGMA table_info(members)").all().map((c) => c.name));
    if (!memberCols.has('channel')) this.db.exec('ALTER TABLE members ADD COLUMN channel TEXT');
    if (!memberCols.has("last_run_id")) this.db.exec("ALTER TABLE members ADD COLUMN last_run_id TEXT");
    if (!memberCols.has("pebrel_process_id")) this.db.exec("ALTER TABLE members ADD COLUMN pebrel_process_id INTEGER");
    if (!memberCols.has("pebrel_generation")) this.db.exec("ALTER TABLE members ADD COLUMN pebrel_generation TEXT");
    if (!memberCols.has("last_active_at")) this.db.exec("ALTER TABLE members ADD COLUMN last_active_at TEXT");
    const jobCols = new Set(this.db.prepare("PRAGMA table_info(jobs)").all().map((c) => c.name));
    if (!jobCols.has("assigned_at")) this.db.exec("ALTER TABLE jobs ADD COLUMN assigned_at TEXT");
    if (!jobCols.has("lease_expires_at")) this.db.exec("ALTER TABLE jobs ADD COLUMN lease_expires_at TEXT");
    this.headless = new Set();
    this.db.exec(TURN_SCHEMA);
    const columns = this.db.prepare('PRAGMA table_info(turns)').all();
    // The SQLite driver cannot drop NOT NULL in place on older runtimes.
    if (columns.some(c => c.name === 'pane_id' && c.notnull)) {
      const ddl = this.db.prepare("SELECT sql FROM sqlite_master WHERE name = 'turns'").get().sql;
      this.db.exec('PRAGMA foreign_keys = OFF');
      try {
        this.db.exec(`BEGIN IMMEDIATE;
          ${ddl.replace(/\bturns\b/, 'turns_migration').replace(/pane_id INTEGER NOT NULL/i, 'pane_id INTEGER')};
          INSERT INTO turns_migration SELECT * FROM turns;
          DROP TABLE turns;
          ALTER TABLE turns_migration RENAME TO turns;
          ${TURN_SCHEMA}
          COMMIT;`);
      } finally {
        if (this.db.isTransaction) this.db.exec('ROLLBACK');
        this.db.exec('PRAGMA foreign_keys = ON');
      }
    }
    for (const name of ['input_tokens', 'output_tokens', 'cache_read_tokens', 'cache_write_tokens']) {
      if (!columns.some(c => c.name === name)) this.db.exec(`ALTER TABLE turns ADD COLUMN ${name} INTEGER`);
    }
    this.db.exec(`CREATE TABLE IF NOT EXISTS inbox_memory_injections (
      member_id TEXT NOT NULL,
      session_id TEXT NOT NULL,
      source TEXT NOT NULL DEFAULT '',
      line_count INTEGER NOT NULL DEFAULT 0,
      content_hash TEXT NOT NULL DEFAULT '',
      injected_at INTEGER NOT NULL,
      PRIMARY KEY (member_id, session_id)
    );
    CREATE TABLE IF NOT EXISTS thread_delivery_cursors (
      member_id TEXT NOT NULL,
      thread_id TEXT NOT NULL,
      confirmed_session_id TEXT NOT NULL,
      last_created_at TEXT NOT NULL,
      last_rowid INTEGER NOT NULL,
      ahead_json TEXT NOT NULL DEFAULT '[]',
      partial_message_id TEXT,
      partial_offset INTEGER NOT NULL DEFAULT 0,
      updated_at TEXT NOT NULL,
      PRIMARY KEY (member_id, thread_id, confirmed_session_id)
    );
    CREATE TABLE IF NOT EXISTS pending_deliveries (
      token TEXT PRIMARY KEY,
      member_id TEXT NOT NULL,
      thread_id TEXT NOT NULL,
      confirmed_session_id TEXT NOT NULL,
      plan_json TEXT NOT NULL,
      created_at TEXT NOT NULL,
      expires_at INTEGER NOT NULL
    );`);
    const cursorCols = new Set(this.db.prepare("PRAGMA table_info(thread_delivery_cursors)").all().map((c) => c.name));
    if (!cursorCols.has("ahead_json")) this.db.exec("ALTER TABLE thread_delivery_cursors ADD COLUMN ahead_json TEXT NOT NULL DEFAULT '[]'");
    if (!cursorCols.has("partial_message_id")) this.db.exec("ALTER TABLE thread_delivery_cursors ADD COLUMN partial_message_id TEXT");
    if (!cursorCols.has("partial_offset")) this.db.exec("ALTER TABLE thread_delivery_cursors ADD COLUMN partial_offset INTEGER NOT NULL DEFAULT 0");
    this.db.exec(PROTOCOL_SCHEMA);
    this.db.exec(MEMBER_QUOTA_SCHEMA);
    this.db.exec(`BEGIN IMMEDIATE; ${DELIVERY_SCHEMA} COMMIT;`);
    const cutpointCols = new Set(this.db.prepare("PRAGMA table_info(delivery_cutpoint)").all().map((c) => c.name));
    if (!cutpointCols.has("consumed_at")) this.db.exec("ALTER TABLE delivery_cutpoint ADD COLUMN consumed_at TEXT");
    this.db.exec(`CREATE TABLE IF NOT EXISTS thread_visibility_watermarks (
      thread_id TEXT NOT NULL,
      viewer TEXT NOT NULL,
      cleared_rowid INTEGER NOT NULL DEFAULT 0,
      cleared_at TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      PRIMARY KEY (thread_id, viewer)
    );`);
    const auditCols = new Set(this.db.prepare("PRAGMA table_info(audit_log)").all().map((c) => c.name));
    if (!auditCols.has("mode")) this.db.exec("ALTER TABLE audit_log ADD COLUMN mode TEXT DEFAULT ''");
    if (!auditCols.has("layer")) this.db.exec("ALTER TABLE audit_log ADD COLUMN layer TEXT DEFAULT ''");
    if (!auditCols.has("risk")) this.db.exec("ALTER TABLE audit_log ADD COLUMN risk TEXT DEFAULT ''");
    if (!auditCols.has("latency_ms")) this.db.exec("ALTER TABLE audit_log ADD COLUMN latency_ms INTEGER");
    if (!auditCols.has("meta_json")) this.db.exec("ALTER TABLE audit_log ADD COLUMN meta_json TEXT DEFAULT '{}'");
    const aprCols = new Set(this.db.prepare("PRAGMA table_info(approvals)").all().map((c) => c.name));
    if (!aprCols.has("escalated_at")) this.db.exec("ALTER TABLE approvals ADD COLUMN escalated_at TEXT");
    if (!aprCols.has("timeout_sec")) this.db.exec("ALTER TABLE approvals ADD COLUMN timeout_sec INTEGER");
    if (!aprCols.has("suggestion_zh")) this.db.exec("ALTER TABLE approvals ADD COLUMN suggestion_zh TEXT DEFAULT ''");
    if (!aprCols.has("redline_id")) this.db.exec("ALTER TABLE approvals ADD COLUMN redline_id TEXT DEFAULT ''");
    if (!aprCols.has("hard_deny")) this.db.exec("ALTER TABLE approvals ADD COLUMN hard_deny INTEGER NOT NULL DEFAULT 0");
    if (!aprCols.has("cleanup_json")) this.db.exec("ALTER TABLE approvals ADD COLUMN cleanup_json TEXT DEFAULT '[]'");
    // P22-2: idempotent merge_queue / jobs / members migration (existing 12 cols kept).
    const mergeCols = new Set(this.db.prepare("PRAGMA table_info(merge_queue)").all().map((c) => c.name));
    const mergeAdds = [
      ["repo_root", "TEXT NOT NULL DEFAULT ''"],
      ["source_sha", "TEXT NOT NULL DEFAULT ''"],
      ["base_sha", "TEXT NOT NULL DEFAULT ''"],
      ["merged_sha", "TEXT NOT NULL DEFAULT ''"],
      ["priority", "INTEGER NOT NULL DEFAULT 50"],
      ["verify_cmd", "TEXT NOT NULL DEFAULT ''"],
      ["verify_output", "TEXT NOT NULL DEFAULT ''"],
      ["conflict_files_json", "TEXT NOT NULL DEFAULT '[]'"],
      ["conflict_summary", "TEXT NOT NULL DEFAULT ''"],
      ["attempt_count", "INTEGER NOT NULL DEFAULT 0"],
      ["started_at", "TEXT"],
      ["completed_at", "TEXT"],
    ];
    for (const [name, ddl] of mergeAdds) {
      if (!mergeCols.has(name)) this.db.exec(`ALTER TABLE merge_queue ADD COLUMN ${name} ${ddl}`);
    }
    if (!jobCols.has("repo_root")) this.db.exec("ALTER TABLE jobs ADD COLUMN repo_root TEXT");
    if (!jobCols.has("branch")) this.db.exec("ALTER TABLE jobs ADD COLUMN branch TEXT");
    if (!jobCols.has("base_sha")) this.db.exec("ALTER TABLE jobs ADD COLUMN base_sha TEXT");
    if (!memberCols.has("repo_root")) this.db.exec("ALTER TABLE members ADD COLUMN repo_root TEXT");
    this.db.exec(
      "CREATE INDEX IF NOT EXISTS idx_merge_repo_status ON merge_queue(repo_root, status, priority DESC, id ASC)",
    );
    // One-time idempotent backfill so pending rows always carry a timeout baseline.
    this.db.exec("UPDATE approvals SET escalated_at = created_at WHERE escalated_at IS NULL");
    this._ftsEnabled = true;
    try {
      this._ensureMemoryFts();
    } catch {
      this._ftsEnabled = false;
    }
    this._listeners = new Set();
    // Seed durable notice cursors before reconciliation emits run.finished so
    // restarts replay offline completions without flooding on ancient history.
    ensureNoticeSchema(this.db);
    this.reconcileRunStates();
  }

  // Create the external-content FTS5 index, migrating legacy DBs whose index
  // still uses the old `triggers_text` column (FTS5 virtual tables cannot be
  // ALTERed, so they must be dropped and rebuilt from the content table).
  _ensureMemoryFts() {
    const hadTable = !!this.db
      .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?")
      .get("memories_fts");
    let needsRebuild = false;
    if (hadTable) {
      const cols = new Set(this.db.prepare("PRAGMA table_info(memories_fts)").all().map((c) => c.name));
      if (!cols.has("triggers_json") || cols.has("triggers_text")) {
        this.db.exec(`
          DROP TRIGGER IF EXISTS trg_memories_ai;
          DROP TRIGGER IF EXISTS trg_memories_ad;
          DROP TRIGGER IF EXISTS trg_memories_au;
          DROP TABLE IF EXISTS memories_fts;
        `);
        needsRebuild = true;
      }
    }
    this.db.exec(MEMORY_FTS_SQL);
    if (needsRebuild) {
      this.db.exec("INSERT INTO memories_fts(memories_fts) VALUES('rebuild')");
    } else if (!hadTable) {
      // A fresh index over an existing content table (for example, a prior run
      // crashed between DROP and CREATE): backfill so MATCH never misses rows.
      const { n } = this.db.prepare("SELECT count(*) AS n FROM memories").get();
      if (Number(n) > 0) this.db.exec("INSERT INTO memories_fts(memories_fts) VALUES('rebuild')");
    }
  }

  _nowIso(ms = null) {
    return new Date(ms == null ? this._now() : ms).toISOString();
  }

  close() {
    this.db.close();
  }

  onEvent(fn) {
    this._listeners.add(fn);
    return () => this._listeners.delete(fn);
  }

  withTx(fn, onRollback = null) {
    this.db.exec("BEGIN IMMEDIATE");
    const pendingEvents = [];
    const emit = (kind, entityType, entityId, payload) => {
      const ts = nowIso();
      const stmt = this.db.prepare(
        "INSERT INTO events (kind, entity_type, entity_id, payload_json, created_at) VALUES (?, ?, ?, ?, ?)",
      );
      const res = stmt.run(kind, entityType, String(entityId), JSON.stringify(payload ?? {}), ts);
      pendingEvents.push({
        seq: Number(res.lastInsertRowid),
        kind,
        entity_type: entityType,
        entity_id: String(entityId),
        payload: payload ?? {},
        created_at: ts,
      });
    };
    try {
      const result = fn(emit);
      this.db.exec("COMMIT");
      for (const ev of pendingEvents) {
        for (const fnListener of this._listeners) {
          try {
            fnListener(ev);
          } catch {}
        }
      }
      return { result, events: pendingEvents };
    } catch (err) {
      try {
        this.db.exec("ROLLBACK");
        onRollback?.();
      } catch {}
      throw err;
    }
  }

  // ---------------- Events ----------------

  listEventsSince(sinceSeq = 0, limit = 200) {
    const rows = this.db
      .prepare("SELECT * FROM events WHERE seq > ? ORDER BY seq ASC LIMIT ?")
      .all(Number(sinceSeq) || 0, Math.min(1000, Math.max(1, Number(limit) || 200)));
    return rows.map((r) => ({
      seq: Number(r.seq),
      kind: r.kind,
      entity_type: r.entity_type,
      entity_id: r.entity_id,
      payload: safeJsonParse(r.payload_json, {}),
      created_at: r.created_at,
    }));
  }

  latestSeq() {
    const row = this.db.prepare("SELECT MAX(seq) AS s FROM events").get();
    return Number(row?.s || 0);
  }

  // Durable progress marker for event-driven notices. Callers persist the seq
  // only after a notice is safely enqueued, so a failed write is replayed.
  getNoticeCursor(name = "notices") {
    const row = this.db.prepare("SELECT seq FROM notice_cursors WHERE name = ?").get(String(name));
    return row ? Number(row.seq) : null;
  }

  setNoticeCursor(seq, name = "notices") {
    this.db
      .prepare("INSERT INTO notice_cursors (name, seq, updated_at) VALUES (?, ?, ?) ON CONFLICT(name) DO UPDATE SET seq = excluded.seq, updated_at = excluded.updated_at")
      .run(String(name), Number(seq) || 0, nowIso());
    return Number(seq) || 0;
  }

  // ---------------- Domain 1: Team & Members ----------------

  upsertMember(member, { residentLoss = null, verifiedPane = false, afterSave = null } = {}) {
    const id = String(member.id || "").trim();
    if (!id) throw new Error("member.id is required");
    const ts = nowIso();
    let binding;
    return this.withTx((emit) => {
      const existing = this.getMember(id);
      const previousState = existing?.state === "offline" && member.pane_id != null ? "idle" : existing?.state;
      const next = {
        id,
        role: member.role ?? existing?.role ?? id,
        cli: member.cli ?? existing?.cli ?? getDefaultCliValue("member_cli"),
        model: member.model ?? existing?.model ?? "default",
        channel: member.channel ?? existing?.channel ?? null,
        mode: member.mode !== undefined ? member.mode : (existing?.mode ?? null),
        effort: member.effort !== undefined ? member.effort : (existing?.effort ?? null),
        pane_id: member.pane_id !== undefined ? (member.pane_id == null ? null : Number(member.pane_id)) : (existing?.pane_id ?? null),
        window_id: member.window_id !== undefined ? (member.window_id == null ? null : Number(member.window_id)) : (existing?.window_id ?? null),
        worktree: member.worktree !== undefined ? member.worktree : (existing?.worktree ?? null),
        branch: member.branch !== undefined ? member.branch : (existing?.branch ?? null),
        state: member.state ?? previousState ?? "idle",
        current_job_id: member.current_job_id !== undefined ? member.current_job_id : (existing?.current_job_id ?? null),
        persona: member.persona ?? existing?.persona ?? "",
        is_coordinator: member.is_coordinator !== undefined ? (member.is_coordinator ? 1 : 0) : (existing?.is_coordinator ? 1 : 0),
        updated_at: ts,
      };
      binding = member.pane_id == null ? null : this.paneOwnership?.authorize(this, next,
        member.pebrel_generation ? member : null);
      this.db
        .prepare(
          `INSERT INTO members (id, role, cli, model, channel, mode, effort, pane_id, window_id, worktree, branch, state, current_job_id, persona, is_coordinator, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
           ON CONFLICT(id) DO UPDATE SET
             role=excluded.role, cli=excluded.cli, model=excluded.model, channel=excluded.channel, mode=excluded.mode,
             effort=excluded.effort, pane_id=excluded.pane_id, window_id=excluded.window_id,
             worktree=excluded.worktree, branch=excluded.branch, state=excluded.state,
             current_job_id=excluded.current_job_id, persona=excluded.persona,
             is_coordinator=excluded.is_coordinator, updated_at=excluded.updated_at`,
        )
        .run(
          next.id, next.role, next.cli, next.model, next.channel, next.mode, next.effort,
          next.pane_id, next.window_id, next.worktree, next.branch,
          next.state, next.current_job_id, next.persona, next.is_coordinator, next.updated_at,
        );
      const moved = member.pane_id != null && (next.pane_id !== existing?.pane_id || next.window_id !== existing?.window_id);
      if (member.pane_id === null || moved || binding || verifiedPane) {
        const instance = binding ?? (verifiedPane ? member : null);
        this.db.prepare("UPDATE members SET pebrel_process_id = ?, pebrel_generation = ? WHERE id = ?")
          .run(instance?.pebrel_process_id ?? null, instance?.pebrel_generation ?? null, id);
      }
      if (residentLoss) {
        this.db.prepare(`INSERT INTO resident_recovery (member_id, loss_id, reason, lost_at, pane_id, window_id)
          VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(member_id) DO UPDATE SET
            loss_id = excluded.loss_id, reason = excluded.reason, lost_at = excluded.lost_at,
            pane_id = excluded.pane_id, window_id = excluded.window_id`)
          .run(id, newId("loss"), residentLoss.reason, this._now(), residentLoss.pane_id, residentLoss.window_id);
      } else if (next.pane_id != null && next.state !== "offline") {
        this.cancelResidentRecovery(id);
      }
      const saved = this.getMember(id);
      afterSave?.(emit, saved);
      emit("member.updated", "member", id, saved);
      return saved;
    }, () => {
      if (binding?.acquired) this.paneOwnership.release(this, binding);
    }).result;
  }

  getMember(id) {
    const row = this.db.prepare("SELECT * FROM members WHERE id = ?").get(String(id));
    return row ? { ...row, is_coordinator: Boolean(row.is_coordinator) } : null;
  }

  getMemberByPane(paneId) {
    const row = this.db.prepare("SELECT * FROM members WHERE pane_id = ?").get(Number(paneId));
    return row ? { ...row, is_coordinator: Boolean(row.is_coordinator) } : null;
  }

  listMembers() {
    return this.db
      .prepare("SELECT * FROM members ORDER BY is_coordinator DESC, id ASC")
      .all()
      .map((r) => ({ ...r, is_coordinator: Boolean(r.is_coordinator) }));
  }

  listResidentLosses() {
    return this.db.prepare("SELECT * FROM resident_recovery WHERE loss_id IS NOT NULL").all().map((row) => ({
      ...row,
      attempts: safeJsonParse(row.attempts_json, []),
    }));
  }

  hasResidentLoss(memberId, lossId) {
    return Boolean(this.db.prepare("SELECT 1 FROM resident_recovery WHERE member_id = ? AND loss_id = ?").get(memberId, lossId));
  }

  saveResidentAttempt(memberId, lossId, attempts, circuitOpen = false) {
    return this.db.prepare(`UPDATE resident_recovery SET attempts_json = ?, circuit_open = ?
      WHERE member_id = ? AND loss_id = ?`).run(JSON.stringify(attempts), Number(circuitOpen), memberId, lossId).changes > 0;
  }

  cancelResidentRecovery(memberId = null) {
    this.db.prepare(`UPDATE resident_recovery SET loss_id = NULL, reason = NULL, lost_at = NULL, pane_id = NULL, window_id = NULL
      WHERE loss_id IS NOT NULL AND member_id = COALESCE(?, member_id)`).run(memberId);
  }

  removeMember(id, { requeueRunningJobs = true } = {}) {
    const mid = String(id || "").trim();
    if (!mid) throw new Error("member id is required");
    const ts = nowIso();
    return this.withTx((emit) => {
      const existing = this.getMember(mid);
      if (!existing) return { removed: false, member: null, requeued_jobs: [] };
      const requeued = [];
      if (requeueRunningJobs) {
        const running = this.db
          .prepare("SELECT id FROM jobs WHERE assigned_to = ? AND state IN ('assigned','running')")
          .all(mid);
        for (const r of running) {
          this.db
            .prepare("UPDATE jobs SET state = 'queued', assigned_to = NULL, assigned_at = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ?")
            .run(ts, r.id);
          requeued.push(r.id);
          emit("job.requeued", "job", r.id, { job_id: r.id, reason: `member_removed:${mid}` });
        }
      }
      this.db.prepare("DELETE FROM members WHERE id = ?").run(mid);
      emit("member.removed", "member", mid, { member: existing, requeued_jobs: requeued });
      return { removed: true, member: existing, requeued_jobs: requeued };
    }).result;
  }

  // Take one member offline without deleting the row: its pane binding is
  // cleared and its running jobs go back to the queue (never rework_count++).
  // The roster lives in team.json, so a later restart can bring the seat back.
  stopMember(id) {
    const mid = String(id || "").trim();
    if (!mid) throw new Error("member id is required");
    const ts = nowIso();
    return this.withTx((emit) => {
      const existing = this.getMember(mid);
      if (!existing) return { stopped: false, member: null, requeued_jobs: [] };
      this.cancelResidentRecovery(mid);
      const running = this.db
        .prepare("SELECT id FROM jobs WHERE assigned_to = ? AND state IN ('assigned','running')")
        .all(mid);
      const alreadyOffline =
        String(existing.state || "").toLowerCase() === "offline" &&
        existing.pane_id == null &&
        !existing.current_job_id &&
        running.length === 0;
      if (alreadyOffline) return { stopped: false, member: existing, requeued_jobs: [] };
      const requeued = [];
      for (const r of running) {
        this.db
          .prepare("UPDATE jobs SET state = 'queued', assigned_to = NULL, assigned_at = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ?")
          .run(ts, r.id);
        requeued.push(r.id);
        emit("job.requeued", "job", r.id, { job_id: r.id, reason: `member_stopped:${mid}` });
      }
      this.db
        .prepare("UPDATE members SET state = 'offline', pane_id = NULL, window_id = NULL, pebrel_process_id = NULL, pebrel_generation = NULL, current_job_id = NULL, updated_at = ? WHERE id = ?")
        .run(ts, mid);
      const saved = this.getMember(mid);
      emit("member.updated", "member", mid, saved);
      return { stopped: true, member: saved, requeued_jobs: requeued };
    }).result;
  }

  // ---------------- Domain 1: Threads & Reliable Messages ----------------

  ensureThread({ id, title, kind = "team", run_id = null, created_by = "lead" }) {
    const existing = id ? this.getThread(id) : null;
    return existing ?? this.withTx((emit) => this._ensureThread(emit, { id, title, kind, run_id, created_by })).result;
  }

  _ensureThread(emit, { id, title, kind = "team", run_id = null, created_by }) {
    const tid = id || newId("thr");
    const existing = this.getThread(tid);
    if (existing) return existing;
    this.db.prepare("INSERT INTO threads (id, title, kind, run_id, created_by, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)")
      .run(tid, title || tid, kind, run_id, created_by, this._nowIso(), this._nowIso());
    const saved = this.getThread(tid);
    emit("thread.created", "thread", tid, saved);
    return saved;
  }

  getThread(id) {
    return this.db.prepare("SELECT * FROM threads WHERE id = ?").get(String(id)) || null;
  }

  groupRoster() {
    const members = this.db.prepare("SELECT id, pane_id, state FROM members WHERE id <> 'approver' ORDER BY rowid").all();
    const online = new Set(members.filter(m => m.state !== 'offline' && (m.pane_id != null || this.headless.has(m.id))).map(m => m.id));
    return { members, online };
  }

  groupRoute(threadId, { members, online } = this.groupRoster()) {
    const group = this.db.prepare(`SELECT t.pinned_target_id, p.participants_json, p.moderator FROM threads t
      LEFT JOIN thread_protocols p ON p.thread_id = t.id AND p.state NOT IN ('aborted','archived') WHERE t.id = ?`).get(threadId);
    const roster = threadId === 'general' ? members.map(m => m.id) : Object.keys(JSON.parse(group?.participants_json ?? '{}'));
    const eligible = roster.filter(id => online.has(id));
    const last = this.db.prepare(`SELECT from_id FROM messages WHERE thread_id = ?
      AND from_id IN (SELECT value FROM json_each(?)) AND from_id NOT IN ('human','user','system')
      ORDER BY created_at DESC, rowid DESC LIMIT 1`).get(threadId, JSON.stringify(eligible));
    const target = [group?.pinned_target_id, last?.from_id, group?.moderator, 'lead', 'pm'].find(id => eligible.includes(id)) ?? eligible[0] ?? null;
    return { roster, eligible, target };
  }

  updateThread(id, title, pin) {
    return this.withTx(emit => {
      this.db.prepare('UPDATE threads SET title = ?, pinned_target_id = ?, updated_at = ? WHERE id = ?')
        .run(title, pin, this._nowIso(), id);
      const thread = { ...this.getThread(id), default_target_id: this.groupRoute(id).target };
      emit('thread.updated', 'thread', id, thread);
      return thread;
    }).result;
  }

  // Unread is per (channel, member): messages newer than that member's read
  // cursor where the member is a recipient and the sender is someone else.
  // Self-sent messages never count, and a cursor only advances, so repeated
  // syncs, pagination and reconnect cannot inflate or lose the count.
  _isHumanViewer(viewer) {
    return viewer === 'human' || viewer === 'user';
  }

  threadVisibilityWatermark(threadId, viewer = 'human') {
    const actor = this._isHumanViewer(viewer) ? 'human' : String(viewer || '');
    return Number(this.db.prepare('SELECT cleared_rowid FROM thread_visibility_watermarks WHERE thread_id = ? AND viewer = ?')
      .get(String(threadId), actor)?.cleared_rowid ?? 0);
  }

  unreadCount(threadId, memberId = 'human') {
    const member = String(memberId || 'human');
    const thread = String(threadId);
    const watermark = this._isHumanViewer(member) ? this.threadVisibilityWatermark(thread, 'human') : 0;
    const row = this.db.prepare(`SELECT count(*) AS n FROM messages m
      LEFT JOIN json_each(m.receipts_json) r ON r.key = ?
      LEFT JOIN thread_read_cursors c ON c.thread_id = m.thread_id AND c.member_id = ?
      WHERE m.thread_id = ?
        AND m.rowid > COALESCE(c.last_rowid, 0)
        AND m.rowid > ?
        AND m.from_id <> ? AND m.from_id <> 'system'
        AND m.kind IN ('chat','reply')
        AND (m.to_id = ? OR m.to_id = 'all' OR r.key IS NOT NULL)`)
      .get(member, member, thread, watermark, member, member);
    return Number(row?.n ?? 0);
  }

  threadReadCursor(threadId, memberId = 'human') {
    return this.db.prepare('SELECT * FROM thread_read_cursors WHERE thread_id = ? AND member_id = ?')
      .get(String(threadId), String(memberId || 'human')) || null;
  }

  // Advance one member's read position in a channel. The client must pin the
  // rendered tail's rowid; it must name a message in this channel or nothing
  // advances. The cursor never moves backwards and never defaults to the latest
  // row, so a message arriving while the request is in flight stays unread.
  markThreadRead({ thread_id, member_id = 'human', upto_rowid = null } = {}) {
    const threadId = String(thread_id ?? '').trim();
    const member = String(member_id ?? '').trim();
    if (!threadId) throw new Error('thread_id is required');
    if (!member) throw new Error('member_id is required');
    if (upto_rowid === null || upto_rowid === undefined) throw new Error('read_tail_required');
    const target = Number(upto_rowid);
    if (!Number.isSafeInteger(target) || target < 1) throw new Error('invalid_read_tail');
    if (!this.db.prepare('SELECT 1 AS ok FROM messages WHERE thread_id = ? AND rowid = ?').get(threadId, target)) {
      throw new Error('invalid_read_tail');
    }
    return this.withTx((emit) => {
      const existing = Number(this.threadReadCursor(threadId, member)?.last_rowid ?? 0);
      const last_rowid = Math.max(existing, target);
      const ts = this._nowIso();
      this.db.prepare(`INSERT INTO thread_read_cursors (thread_id, member_id, last_rowid, updated_at)
        VALUES (?, ?, ?, ?) ON CONFLICT(thread_id, member_id) DO UPDATE SET last_rowid = excluded.last_rowid, updated_at = excluded.updated_at`)
        .run(threadId, member, last_rowid, ts);
      const cursor = { thread_id: threadId, member_id: member, last_rowid, updated_at: ts };
      if (last_rowid !== existing) emit('thread.read', 'thread', threadId, cursor);
      return { ...cursor, unread_count: this.unreadCount(threadId, member) };
    }).result;
  }

  listThreads(limit = 50, memberId = 'human') {
    const roster = this.groupRoster();
    const member = String(memberId || 'human');
    const human = this._isHumanViewer(member);
    const visibleClause = human
      ? `AND m.rowid > COALESCE((SELECT w.cleared_rowid FROM thread_visibility_watermarks w
          WHERE w.thread_id = t.id AND w.viewer = 'human'), 0)`
      : '';
    const latest = this.db.prepare(`SELECT * FROM messages WHERE thread_id = ?
      ${human ? `AND rowid > COALESCE((SELECT w.cleared_rowid FROM thread_visibility_watermarks w
        WHERE w.thread_id = messages.thread_id AND w.viewer = 'human'), 0)` : ''}
      ORDER BY created_at DESC, rowid DESC LIMIT 1`);
    return this.db.prepare(`SELECT t.*, t.updated_at AS last_activity_at,
      COALESCE((SELECT count(*) FROM messages m
        LEFT JOIN json_each(m.receipts_json) r ON r.key = ?
        LEFT JOIN thread_read_cursors c ON c.thread_id = m.thread_id AND c.member_id = ?
        WHERE m.thread_id = t.id AND m.rowid > COALESCE(c.last_rowid, 0) ${visibleClause}
          AND m.from_id <> ? AND m.from_id <> 'system'
          AND m.kind IN ('chat','reply')
          AND (m.to_id = ? OR m.to_id = 'all' OR r.key IS NOT NULL)), 0) AS unread_count,
      (SELECT m.id FROM messages m
        LEFT JOIN json_each(m.receipts_json) r ON r.key = ?
        LEFT JOIN thread_read_cursors c ON c.thread_id = m.thread_id AND c.member_id = ?
        WHERE m.thread_id = t.id AND m.rowid > COALESCE(c.last_rowid, 0) ${visibleClause}
          AND m.from_id <> ? AND m.from_id <> 'system'
          AND m.kind IN ('chat','reply')
          AND (m.to_id = ? OR m.to_id = 'all' OR r.key IS NOT NULL)
        ORDER BY m.rowid ASC LIMIT 1) AS first_unread_id,
      (SELECT MIN(m.rowid) FROM messages m
        LEFT JOIN json_each(m.receipts_json) r ON r.key = ?
        LEFT JOIN thread_read_cursors c ON c.thread_id = m.thread_id AND c.member_id = ?
        WHERE m.thread_id = t.id AND m.rowid > COALESCE(c.last_rowid, 0) ${visibleClause}
          AND m.from_id <> ? AND m.from_id <> 'system'
          AND m.kind IN ('chat','reply')
          AND (m.to_id = ? OR m.to_id = 'all' OR r.key IS NOT NULL)) AS first_unread_rowid,
      p.participants_json FROM threads t LEFT JOIN thread_protocols p ON p.thread_id=t.id
      WHERE COALESCE(p.state,'') NOT IN ('aborted','archived') ORDER BY t.updated_at DESC LIMIT ?`)
      .all(...Array(12).fill(member), limit)
      .map(({ participants_json, ...thread }) => {
        const last = latest.get(thread.id);
        const last_message_preview = last
          ? Array.from(String(this._messageView(last, member).body ?? "")).slice(0, 80).join("")
          : "";
        return {
          ...thread, last_message_preview,
          ...(human ? { cleared_rowid: this.threadVisibilityWatermark(thread.id, 'human') } : {}),
          default_target_id: this.groupRoute(thread.id, roster).target,
          members: Object.keys(safeJsonParse(participants_json || '{}', {})),
        };
      });
  }

  sendMessage(input, senderContext, recipients) {
    return this._sendChatMessage(input, senderContext, recipients, false).message;
  }

  sendJointMessage(input, senderContext) {
    return this._sendChatMessage(input, senderContext, undefined, true);
  }

  _sendChatMessage({ thread_id = "general", from_id, to_id, kind = "chat", body, attachments = [], reply_to = null, actionable, joint_owner }, senderContext, recipients, joint) {
    if (!from_id || !to_id) throw new Error("from_id and to_id are required");
    if (!Array.isArray(attachments) || attachments.some(file => typeof file !== 'string' || !file.trim())) throw new Error('invalid_attachments');
    if (attachments.length && !String(body ?? '').trim()) body = '[附件]';
    if (!body || !String(body).trim()) throw new Error("message body is required");
    const ts = this._nowIso();
    const requiresAction = actionable === undefined ? kind !== "system" : actionable !== false;
    return this.withTx((emit) => {
      const message = this._insertMessage(emit, {
        msgId: newId("msg"), thread_id, from_id, to_id, kind, body, attachments, reply_to, ts, recipients,
        actionable: requiresAction ? 1 : 0,
      }, senderContext);
      const joint_review = joint ? openJointMessageReview(this, emit, message, joint_owner, messageRecipients(message)) : null;
      return { message, joint_review };
    }).result;
  }

  // Durable dedupe for system notices: the message id is derived from the key,
  // so re-submitting the same event (or replaying it after a restart) cannot
  // enqueue a second wake. An existing row is returned with sent=false.
  sendCard({ thread_id = "general", from_id, card, ts = null }, senderContext) {
    if (!from_id) throw new CardError("invalid_card", 400, { field: "from_id" });
    const msgId = newId("msg");
    const createdAt = ts || this._nowIso();
    return this.withTx((emit) => {
      this._insertMessage(emit, {
        msgId, thread_id, from_id, to_id: "all", kind: "card", body: formatCardSummary(card),
        attachments: [], reply_to: null, ts: createdAt, card_json: JSON.stringify(card),
      }, senderContext);
      this.db.prepare(`INSERT INTO card_states (message_id, thread_id, updated_at) VALUES (?, ?, ?)
        ON CONFLICT(message_id) DO UPDATE SET updated_at = excluded.updated_at`)
        .run(msgId, thread_id, createdAt);
      emit("card.created", "message", msgId, { message_id: msgId, thread_id, title: card.title });
      return this.getMessage(msgId, from_id);
    }).result;
  }

  submitCard({ messageId, responder, response, nowMs = null }) {
    const id = String(messageId || "").trim();
    const actor = String(responder || "").trim();
    const now = nowMs == null ? this._now() : nowMs;
    const answeredAt = this._nowIso(now);
    return this.withTx((emit) => {
      const raw = this.db.prepare("SELECT * FROM messages WHERE id = ?").get(id);
      const def = raw?.card_json ? safeJsonParse(raw.card_json, null) : null;
      if (!raw || !def) throw new CardError("card_not_found", 404);
      const stateQuery = () => this.db.prepare("SELECT * FROM card_states WHERE message_id = ?").get(id);
      this.db.prepare(`INSERT OR IGNORE INTO card_states (message_id, thread_id, updated_at) VALUES (?, ?, ?)`)
        .run(id, raw.thread_id, answeredAt);
      const state = stateQuery();
      const publicState = (viewer, row = state) => decorateCardState(def, raw, row, viewer, now);
      if (!actor) throw new CardError("responder_not_allowed", 403, { card_state: publicState(null) });
      if (state.answered_at) {
        if (state.answered_by === actor) {
          const stored = state.response_json ? safeJsonParse(state.response_json, { answers: [] }) : { answers: [] };
          return {
            card_state: publicState(actor), response: stored, idempotent: true,
            message: this.getMessage(id, actor),
            result_message: state.result_message_id ? this.getMessage(state.result_message_id, actor) : null,
          };
        }
        throw new CardError("card_already_answered", 409, { card_state: publicState(actor) });
      }
      if (state.closed_at) throw new CardError("card_closed", 409, { card_state: publicState(actor) });
      if (def.expires_at && Date.parse(def.expires_at) <= now) {
        throw new CardError("card_expired", 410, { card_state: publicState(actor) });
      }
      if (!Array.isArray(def.responders) || !def.responders.includes(actor)
          || !this.cardResponderEligibleInThread(raw, actor)) {
        throw new CardError("responder_not_allowed", 403, { card_state: publicState(actor) });
      }
      const normalized = validateCardResponse(def, response);
      const resultId = resultMessageId(id, (value) => crypto.createHash("sha256").update(value).digest("hex"));
      const existingResult = state.result_message_id ? this.getMessage(state.result_message_id, actor) : null;
      const storedResult = existingResult ?? this.getMessage(resultId, actor);
      const storedResultId = storedResult?.id ?? resultId;
      const changed = this.db.prepare(`UPDATE card_states SET answered_by = ?, answered_at = ?, response_json = ?,
        result_message_id = ?, updated_at = ? WHERE message_id = ? AND answered_at IS NULL AND closed_at IS NULL`)
        .run(actor, answeredAt, JSON.stringify(normalized), storedResultId, answeredAt, id);
      if (!changed.changes) {
        const latest = stateQuery();
        if (latest?.answered_by === actor) {
          const stored = latest.response_json ? safeJsonParse(latest.response_json, { answers: [] }) : { answers: [] };
          return {
            card_state: publicState(actor, latest), response: stored, idempotent: true,
            message: this.getMessage(id, actor),
            result_message: latest.result_message_id ? this.getMessage(latest.result_message_id, actor) : null,
          };
        }
        throw new CardError(latest?.answered_at ? "card_already_answered" : "card_closed", 409,
          { card_state: publicState(actor, latest) });
      }
      if (!storedResult) {
        this._insertMessage(emit, {
          msgId: resultId, thread_id: raw.thread_id, from_id: actor, to_id: raw.from_id, kind: "reply",
          body: formatCardResultBody(def, normalized), attachments: [], reply_to: id, ts: answeredAt,
          card_result_json: JSON.stringify(buildCardResult(def, {
            cardId: id, threadId: raw.thread_id, responder: actor, submittedAt: answeredAt, response: normalized,
          })),
        });
      }
      const latest = stateQuery();
      emit("card.answered", "message", id, {
        message_id: id, thread_id: raw.thread_id, answered_by: actor, answered_at: answeredAt, idempotent: false,
      });
      return {
        card_state: publicState(actor, latest), response: normalized, idempotent: false,
        message: this.getMessage(id, actor),
        result_message: latest?.result_message_id ? this.getMessage(latest.result_message_id, actor) : null,
      };
    }).result;
  }

  closeCard({ messageId, actor, reason = "" }) {
    const id = String(messageId || "").trim();
    const closedAt = this._nowIso();
    return this.withTx((emit) => {
      const raw = this.db.prepare("SELECT * FROM messages WHERE id = ?").get(id);
      const def = raw?.card_json ? safeJsonParse(raw.card_json, null) : null;
      if (!raw || !def) throw new CardError("card_not_found", 404);
      this.db.prepare(`INSERT OR IGNORE INTO card_states (message_id, thread_id, updated_at) VALUES (?, ?, ?)`)
        .run(id, raw.thread_id, closedAt);
      const stateQuery = () => this.db.prepare("SELECT * FROM card_states WHERE message_id = ?").get(id);
      const state = stateQuery();
      if (state.answered_at || state.closed_at) {
        return { card_state: decorateCardState(def, raw, state, actor, this._now()), idempotent: true };
      }
      const cleanReason = String(reason ?? "").trim().slice(0, 200) || "closed";
      this.db.prepare(`UPDATE card_states SET closed_at = ?, closed_by = ?, close_reason = ?, updated_at = ? WHERE message_id = ?`)
        .run(closedAt, String(actor || "human"), cleanReason, closedAt, id);
      const latest = stateQuery();
      emit("card.closed", "message", id, { message_id: id, thread_id: raw.thread_id, closed_by: actor, reason: cleanReason });
      return { card_state: decorateCardState(def, raw, latest, actor, this._now()), idempotent: false };
    }).result;
  }

  sendNotice({ dedupe_key, thread_id = "general", from_id, to_id, kind = "chat", body, attachments = [], reply_to = null, actionable = true }) {
    const key = String(dedupe_key || "").trim();
    if (!key) throw new Error("dedupe_key is required");
    if (!from_id || !to_id) throw new Error("from_id and to_id are required");
    if (!body || !String(body).trim()) throw new Error("message body is required");
    const msgId = `msg_notice_${crypto.createHash("sha256").update(key).digest("hex").slice(0, 24)}`;
    const ts = this._nowIso();
    return this.withTx((emit) => {
      const existing = this.getMessage(msgId);
      if (existing) return { message: existing, sent: false };
      return { message: this._insertMessage(emit, {
        msgId, thread_id, from_id, to_id, kind, body, attachments, reply_to, ts,
        actionable: actionable === false ? 0 : 1,
      }), sent: true };
    }).result;
  }

  _insertMessage(emit, { msgId, thread_id, from_id, to_id, kind, body, attachments = [], reply_to = null, ts, recipients, actionable = 1, card_json = null, card_result_json = null }, senderContext) {
    if (!this.getThread(thread_id)) {
      this.db
        .prepare("INSERT INTO threads (id, title, kind, run_id, created_by, created_at, updated_at) VALUES (?, ?, 'team', NULL, ?, ?, ?)")
        .run(thread_id, thread_id === "general" ? "团队协作频道" : thread_id, from_id, ts, ts);
    } else {
      this.db.prepare("UPDATE threads SET updated_at = ? WHERE id = ?").run(ts, thread_id);
    }
    if (!recipients && to_id === 'all' && ['human', 'user'].includes(from_id) && ['chat', 'reply'].includes(kind)) {
      const group = this.groupRoster();
      const { roster, eligible, target } = this.groupRoute(thread_id, group);
      const known = group.members.map(member => member.id);
      const { broadcast, ids } = mentionTargets(body, known);
      const mentions = new Set(ids);
      recipients = roster.filter(id => mentions.has(id) && id !== 'approver');
      if (broadcast) recipients = eligible;
      else if (target && !group.members.some(m => mentions.has(m.id))) to_id = target;
    } else if (!recipients && ['chat', 'reply'].includes(kind) && !['human', 'user', 'system'].includes(from_id) && this.getMember(from_id)) {
      const known = this.groupRoster().members.map(member => member.id), protocol = this.db.prepare("SELECT participants_json FROM thread_protocols WHERE thread_id = ? AND state NOT IN ('aborted','archived')").get(thread_id);
      if (!(recipients = sideMentionIds(body, known, protocol ? Object.keys(JSON.parse(protocol.participants_json || "{}")) : known, from_id, to_id)).length) recipients = undefined;
    }
    const ctx = ['human', 'user', 'system'].includes(from_id) ? null : senderContext ?? this.senderContext?.(from_id);
    this.db
      .prepare(
        `INSERT INTO messages (id, thread_id, from_id, to_id, kind, body, attachments_json, reply_to, status, retry_count, actionable, created_at,
          sender_ctx_tokens, sender_ctx_limit, card_json, card_result_json) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'queued', 0, ?, ?, ?, ?, ?, ?)`,
      )
      .run(msgId, thread_id, String(from_id), String(to_id), kind, String(body), JSON.stringify(attachments || []), reply_to, actionable === 0 ? 0 : 1, ts,
        ctx?.last_input_tokens ?? null, ctx?.context_limit_tokens ?? null, card_json, card_result_json);
    if ((to_id === 'all' && recipients) || recipients?.length) {
      this.db.prepare('UPDATE messages SET receipts_json = ? WHERE id = ?')
        .run(JSON.stringify(Object.fromEntries(recipients.map(id => [id, 'queued']))), msgId);
    }
    if (reply_to) {
      const original = this.getMessage(reply_to);
      if (original?.thread_id === thread_id && (original.to_id === from_id || original.to_id === 'all')) this._ackMessage(emit, reply_to, from_id, ts);
    }
    const saved = this.getMessage(msgId);
    emit("message.queued", "message", msgId, saved);
    return saved;
  }

  getMessage(id, viewer = null) {
    const r = this.db.prepare("SELECT * FROM messages WHERE id = ?").get(String(id));
    return r ? this._messageView(r, viewer) : null;
  }

  _messageView(row, viewer = null) {
    if (!row) return null;
    const view = { ...row, attachments: safeJsonParse(row.attachments_json, []) };
    if (row.card_json) {
      const card = safeJsonParse(row.card_json, null);
      if (card) {
        view.card = card;
        view.card_state = this.cardStateFor(row, card, viewer);
      }
    }
    if (row.card_result_json) {
      if (this._cardResultHidden(row, viewer)) {
        view.body = CARD_RESULT_REDACTED_BODY;
        view.card_result_hidden = true;
        delete view.card_result_json;
        delete view.card_result;
      } else {
        const result = safeJsonParse(row.card_result_json, null);
        if (result) view.card_result = result;
      }
    }
    return view;
  }

  cardStateFor(messageRow, cardDef = null, viewer = null) {
    const def = cardDef ?? safeJsonParse(messageRow?.card_json, null);
    if (!def) return null;
    const state = this.db.prepare("SELECT * FROM card_states WHERE message_id = ?").get(String(messageRow.id));
    return decorateCardState(def, messageRow, state, viewer, this._now());
  }

  // Result replies carry the same visibility rule as their parent card. The
  // check runs at read time so every list/snapshot/inbox/context path agrees.
  _cardResultVisibility(row, viewer) {
    if (!row?.card_result_json) return null;
    const parent = row.reply_to
      ? this.db.prepare("SELECT * FROM messages WHERE id = ?").get(String(row.reply_to))
      : null;
    const def = parent?.card_json ? safeJsonParse(parent.card_json, null) : null;
    if (!parent || !def) return { hidden: true };
    const state = this.db.prepare("SELECT * FROM card_states WHERE message_id = ?").get(String(parent.id));
    return { hidden: !canSeeCardResponse(def, parent, state, viewer) };
  }

  _cardResultHidden(row, viewer) {
    return Boolean(this._cardResultVisibility(row, viewer)?.hidden);
  }

  // A member responder must still belong to the card's thread (and exist in
  // the roster) at submit time; protocol rosters can change after creation.
  cardResponderEligibleInThread(row, actor) {
    if (actor === "human") return true;
    return Boolean(this.getMember(actor)) && this.threadVisibleToMember(actor, row.thread_id);
  }

  unreadInboxCount(memberId) {
    return this.listInbox(memberId, { currentJointOnly: true, countOnly: true });
  }

  listInbox(memberId, { statuses = ["queued", "delivered"], limit = 50, thread_id = null, currentJointOnly = false, countOnly = false } = {}) {
    const placeholders = statuses.map(() => "?").join(", ");
    const query = this.db
      .prepare(
        `SELECT ${countOnly ? "COUNT(*) AS count" : "m.*, COALESCE(r.value, m.status) AS inbox_status"} FROM messages m
         LEFT JOIN json_each(m.receipts_json) r ON r.key = ?
         WHERE (m.to_id = ? OR (r.key IS NOT NULL AND r.key <> m.to_id AND (m.to_id <> 'all' OR m.acked_at IS NULL OR r.value = 'acked')))
         AND COALESCE(r.value, m.status) IN (${placeholders})
         ${currentJointOnly ? `AND (
           NOT EXISTS (SELECT 1 FROM joint_reviews j WHERE j.message_id = m.id)
           OR EXISTS (SELECT 1 FROM joint_review_turn j WHERE j.message_id = m.id AND j.member_id = r.key)
         )` : ""}
         ${thread_id ? "AND thread_id = ?" : ""} ${countOnly ? "" : "ORDER BY created_at ASC, m.id ASC LIMIT ?"}`,
      );
    const args = [String(memberId), String(memberId), ...statuses, ...(thread_id ? [thread_id] : [])];
    if (countOnly) return query.get(...args).count;
    const rows = query.all(...args, limit);
    return rows.map(({ inbox_status, ...r }) => ({ ...this._messageView(r, memberId), status: inbox_status }));
  }

  skipOldBroadcasts(now, starts = new Map()) {
    const cutoff = new Date(now - 30 * 60_000).toISOString();
    const rows = this.db.prepare(`SELECT m.id, m.created_at, r.key FROM messages m, json_each(m.receipts_json) r
      WHERE r.value IN ('queued','delivered') AND r.key <> m.to_id
        AND NOT EXISTS (SELECT 1 FROM joint_reviews j WHERE j.message_id = m.id)`).all();
    const skip = this.db.prepare(`UPDATE messages SET receipts_json = json_patch(receipts_json, json_object(?, 'skipped')) WHERE id = ?`);
    for (const row of rows) {
      if (row.created_at < cutoff || Date.parse(row.created_at) < starts.get(row.key)) skip.run(row.key, row.id);
    }
  }

  // ---------------- Pending backlog holds (restart/stop cutpoint) ----------------

  persistStopCutpoint({ reason = "stop_team", ts = null } = {}) {
    const at = ts || this._nowIso();
    const maxRowid = Number(this.db.prepare("SELECT COALESCE(MAX(rowid), 0) AS m FROM messages").get().m);
    return this.withTx((emit) => {
      const existing = this.db.prepare("SELECT * FROM delivery_cutpoint WHERE id = 1").get();
      const rowid = Math.max(Number(existing?.cutpoint_rowid ?? 0), maxRowid);
      if (existing) {
        // A stop-team cutpoint is pending until the very next startup gate consumes it.
        this.db.prepare("UPDATE delivery_cutpoint SET cutpoint_rowid = ?, reason = ?, updated_at = ?, consumed_at = NULL WHERE id = 1").run(rowid, reason, at);
      } else {
        this.db.prepare("INSERT INTO delivery_cutpoint (id, cutpoint_rowid, reason, created_at, updated_at, consumed_at) VALUES (1, ?, ?, ?, ?, NULL)").run(rowid, reason, at, at);
      }
      const saved = { cutpoint_rowid: rowid, previous_rowid: Number(existing?.cutpoint_rowid ?? 0), reason, updated_at: at };
      emit("delivery.cutpoint", "project", "delivery_cutpoint", saved);
      return saved;
    }).result;
  }

  isMessageHeld(messageId, memberId) {
    return Boolean(this.db.prepare("SELECT 1 AS held FROM delivery_holds WHERE message_id = ? AND member_id = ? AND state = 'held'")
      .get(String(messageId), String(memberId)));
  }

  heldCount(memberId) {
    return Number(this.db.prepare("SELECT COUNT(*) AS n FROM delivery_holds WHERE member_id = ? AND state = 'held'")
      .get(String(memberId))?.n ?? 0);
  }

  heldBatchVersion(memberId) {
    return Number(this.db.prepare("SELECT batch_version FROM delivery_hold_state WHERE member_id = ?")
      .get(String(memberId))?.batch_version ?? 0);
  }

  heldSummary() {
    const rows = this.db.prepare(`SELECT h.member_id, COUNT(*) AS held_total,
        COALESCE((SELECT s.batch_version FROM delivery_hold_state s WHERE s.member_id = h.member_id), MAX(h.batch_version)) AS batch_version
      FROM delivery_holds h WHERE h.state = 'held' GROUP BY h.member_id ORDER BY h.member_id ASC`).all();
    return {
      total: rows.reduce((sum, row) => sum + Number(row.held_total || 0), 0),
      members: rows.map((row) => ({ member_id: row.member_id, held_total: Number(row.held_total), batch_version: Number(row.batch_version) })),
    };
  }

  // Runs before the first reconcile of a daemon start: a pending stop-team
  // cutpoint serves only this startup, otherwise every independent cold start
  // samples a fresh fallback cutpoint at the current tail. Then hold only
  // never-attempted ordinary chats inside that cutpoint per recipient. Already
  // attempted/started/delivered or previously resolved items are never re-held,
  // so ordinary reconnects keep existing holds/batches untouched.
  applyStartupDeliveryGate({ skipMembers = [], now = null } = {}) {
    const ts = now || this._nowIso();
    const skip = new Set((skipMembers || []).map(String));
    return this.withTx((emit) => {
      const existing = this.db.prepare("SELECT * FROM delivery_cutpoint WHERE id = 1").get();
      const pendingStop = Boolean(existing && existing.reason === "stop_team" && !existing.consumed_at);
      let cutpoint;
      let reason;
      let created = false;
      if (pendingStop) {
        cutpoint = Number(existing.cutpoint_rowid);
        reason = "stop_team";
      } else {
        cutpoint = Number(this.db.prepare("SELECT COALESCE(MAX(rowid), 0) AS m FROM messages").get().m);
        reason = "cold_start";
      }
      const previousRowid = Number(existing?.cutpoint_rowid ?? 0);
      if (existing) {
        this.db.prepare("UPDATE delivery_cutpoint SET cutpoint_rowid = ?, reason = ?, updated_at = ?, consumed_at = ? WHERE id = 1")
          .run(cutpoint, reason, ts, ts);
      } else {
        created = true;
        this.db.prepare("INSERT INTO delivery_cutpoint (id, cutpoint_rowid, reason, created_at, updated_at, consumed_at) VALUES (1, ?, ?, ?, ?, ?)")
          .run(cutpoint, reason, ts, ts, ts);
      }
      if (created || previousRowid !== cutpoint || existing?.reason !== reason || existing?.consumed_at == null) {
        emit("delivery.cutpoint", "project", "delivery_cutpoint", {
          cutpoint_rowid: cutpoint, previous_rowid: previousRowid, reason, updated_at: ts, consumed: true,
        });
      }
      const members = new Set(this.db.prepare("SELECT id FROM members").all().map((row) => row.id));
      const priorHistory = (messageId, memberId) => {
        if (this.db.prepare("SELECT 1 FROM delivery_holds WHERE message_id = ? AND member_id = ?").get(messageId, memberId)) return true;
        if (this.db.prepare(`SELECT 1 FROM delivery_wakes WHERE kind = 'message' AND member_id = ? AND item_id IN (?, ?)`)
          .get(memberId, messageId, `${messageId}:${memberId}`)) return true;
        return Boolean(this.db.prepare(`SELECT 1 FROM turn_wake_messages tw JOIN turns t ON t.turn_epoch = tw.turn_epoch
          WHERE tw.message_id = ? AND t.member_id = ?`).get(messageId, memberId));
      };
      const candidates = new Map();
      const addCandidate = (memberId, item) => {
        if (!members.has(memberId) || skip.has(memberId) || priorHistory(item.message_id, memberId)) return;
        const list = candidates.get(memberId) ?? [];
        list.push(item);
        candidates.set(memberId, list);
      };
      const systemSenders = `m.from_id NOT IN ('system','scheduler','approver')
        AND m.from_id NOT LIKE 'daemon:%' AND m.from_id NOT LIKE 'approver:%' AND m.from_id NOT LIKE 'script:%'`;
      const directRows = this.db.prepare(`SELECT m.id, m.thread_id, m.to_id FROM messages m
        WHERE m.rowid <= ? AND m.to_id <> 'all' AND m.actionable = 1
          AND m.kind IN ('chat','reply','steer') AND m.revoked_at IS NULL
          AND m.card_json IS NULL AND m.card_result_json IS NULL AND ${systemSenders}
          AND m.status = 'queued' AND m.acked_at IS NULL AND m.delivered_at IS NULL AND m.retry_count = 0
          AND NOT EXISTS (SELECT 1 FROM joint_reviews j WHERE j.message_id = m.id)
          AND NOT EXISTS (SELECT 1 FROM obligations o WHERE o.kind = 'ask' AND o.subject_id = m.id)
        ORDER BY m.rowid ASC`).all(cutpoint);
      for (const row of directRows) addCandidate(row.to_id, { message_id: row.id, thread_id: row.thread_id, broadcast: false });
      const broadcastRows = this.db.prepare(`SELECT m.id, m.thread_id, m.to_id, m.receipts_json FROM messages m
        WHERE m.rowid <= ? AND m.actionable = 1
          AND m.kind IN ('chat','reply','steer') AND m.revoked_at IS NULL AND m.receipts_json IS NOT NULL
          AND m.card_json IS NULL AND m.card_result_json IS NULL AND ${systemSenders}
          AND NOT EXISTS (SELECT 1 FROM joint_reviews j WHERE j.message_id = m.id)
          AND NOT EXISTS (SELECT 1 FROM obligations o WHERE o.kind = 'ask' AND o.subject_id = m.id)
        ORDER BY m.rowid ASC`).all(cutpoint);
      for (const row of broadcastRows) {
        const receipts = safeJsonParse(row.receipts_json, {});
        for (const [memberId, state] of Object.entries(receipts)) {
          if (state === "queued" && memberId !== row.to_id) addCandidate(memberId, { message_id: row.id, thread_id: row.thread_id, broadcast: true });
        }
      }
      const directHold = this.db.prepare("UPDATE messages SET status = 'held' WHERE id = ? AND status = 'queued' AND revoked_at IS NULL");
      const insertHold = this.db.prepare(`INSERT OR IGNORE INTO delivery_holds
        (message_id, member_id, thread_id, batch_version, state, source, cutpoint_rowid, created_at)
        VALUES (?, ?, ?, ?, 'held', ?, ?, ?)`);
      const retagHeld = this.db.prepare("UPDATE delivery_holds SET batch_version = ? WHERE member_id = ? AND state = 'held'");
      const bumpState = this.db.prepare(`INSERT INTO delivery_hold_state (member_id, batch_version, updated_at) VALUES (?, ?, ?)
        ON CONFLICT(member_id) DO UPDATE SET batch_version = excluded.batch_version, updated_at = excluded.updated_at`);
      const summary = [];
      for (const [memberId, items] of candidates) {
        const current = Number(this.db.prepare("SELECT batch_version FROM delivery_hold_state WHERE member_id = ?").get(memberId)?.batch_version ?? 0);
        const nextVersion = current + 1;
        let added = 0;
        for (const item of items) {
          if (item.broadcast) {
            const message = this.db.prepare("SELECT receipts_json FROM messages WHERE id = ?").get(item.message_id);
            const receipts = safeJsonParse(message?.receipts_json, {});
            if (receipts[memberId] !== "queued") continue;
            receipts[memberId] = "held";
            this.db.prepare("UPDATE messages SET receipts_json = ? WHERE id = ?").run(JSON.stringify(receipts), item.message_id);
          } else if (!directHold.run(item.message_id).changes) {
            continue;
          }
          if (insertHold.run(item.message_id, memberId, item.thread_id, nextVersion, reason, cutpoint, ts).changes) added += 1;
        }
        if (!added) continue;
        retagHeld.run(nextVersion, memberId);
        bumpState.run(memberId, nextVersion, ts);
        const heldTotal = this.heldCount(memberId);
        summary.push({ member_id: memberId, added, held_total: heldTotal, batch_version: nextVersion });
        emit("pending.held", "member", memberId, { member_id: memberId, added, held_total: heldTotal, batch_version: nextVersion, reason, cutpoint_rowid: cutpoint });
      }
      return { created, cutpoint_rowid: cutpoint, reason, members: summary, total_added: summary.reduce((sum, item) => sum + item.added, 0) };
    }).result;
  }

  resolveHeldMessages({ member_id, memberId = member_id, action, batch_version = null, batchVersion = batch_version, item_ids = null, itemIds = item_ids, actor = "human" } = {}) {
    const member = String(memberId ?? member_id ?? "").trim();
    if (!member) throw Object.assign(new Error("member_id_required"), { code: "member_id_required", status: 400 });
    if (!this.getMember(member)) throw Object.assign(new Error("member_not_found"), { code: "member_not_found", status: 404 });
    const act = String(action || "").trim().toLowerCase();
    if (!["resume", "skip"].includes(act)) throw Object.assign(new Error("invalid_action"), { code: "invalid_action", status: 400 });
    const ids = Array.isArray(itemIds) ? [...new Set(itemIds.map(String).filter(Boolean))] : null;
    if (itemIds !== null && itemIds !== undefined && (!Array.isArray(itemIds) || !ids.length)) {
      throw Object.assign(new Error("invalid_item_ids"), { code: "invalid_item_ids", status: 400 });
    }
    const version = batchVersion == null ? null : Number(batchVersion);
    if (batchVersion != null && (!Number.isSafeInteger(version) || version < 0)) {
      throw Object.assign(new Error("invalid_batch_version"), { code: "invalid_batch_version", status: 400 });
    }
    if ((!ids || !ids.length) && version == null) throw Object.assign(new Error("selector_required"), { code: "selector_required", status: 400 });
    if (ids && ids.length > 500) throw Object.assign(new Error("too_many_items"), { code: "too_many_items", status: 400 });
    const tx = this.withTx((emit) => {
      const currentVersion = this.heldBatchVersion(member);
      if (version != null && version !== currentVersion) {
        throw Object.assign(new Error("stale_batch_version"), { code: "stale_batch_version", status: 409, current_batch_version: currentVersion });
      }
      const rows = ids && ids.length
        ? this.db.prepare(`SELECT * FROM delivery_holds WHERE member_id = ? AND state = 'held' AND message_id IN (${ids.map(() => "?").join(",")}) ORDER BY message_id ASC`).all(member, ...ids)
        : this.db.prepare("SELECT * FROM delivery_holds WHERE member_id = ? AND state = 'held' AND batch_version = ? ORDER BY message_id ASC").all(member, version);
      const ts = this._nowIso();
      const nextStatus = act === "resume" ? "queued" : "skipped";
      const nextHoldState = act === "resume" ? "resumed" : "skipped";
      const resolveStmt = this.db.prepare("UPDATE delivery_holds SET state = ?, resolved_at = ?, resolved_by = ? WHERE message_id = ? AND member_id = ? AND state = 'held'");
      const changed = [];
      for (const hold of rows) {
        const message = this.db.prepare("SELECT * FROM messages WHERE id = ?").get(hold.message_id);
        if (!message) continue;
        if (message.to_id === "all") {
          const receipts = safeJsonParse(message.receipts_json, {});
          if (receipts[member] !== "held") continue;
          receipts[member] = nextStatus;
          this.db.prepare("UPDATE messages SET receipts_json = ? WHERE id = ?").run(JSON.stringify(receipts), message.id);
        } else if (message.to_id === member) {
          if (!this.db.prepare("UPDATE messages SET status = ? WHERE id = ? AND status = 'held'").run(nextStatus, message.id).changes) continue;
        } else {
          continue;
        }
        if (!resolveStmt.run(nextHoldState, ts, String(actor || "human"), message.id, member).changes) continue;
        changed.push({ message_id: message.id, thread_id: message.thread_id, from_id: message.from_id, kind: message.kind,
          broadcast: message.to_id === "all", previous_status: "held", status: nextStatus, batch_version: Number(hold.batch_version) });
      }
      const heldTotal = this.heldCount(member);
      const result = { ok: true, member_id: member, action: act, batch_version: currentVersion, processed: changed.length,
        changed, held_total: heldTotal, idempotent: changed.length === 0, ...(changed.length ? { resolved_at: ts } : {}) };
      emit("pending.resolved", "member", member, { member_id: member, action: act, batch_version: currentVersion,
        processed: changed.length, changed: changed.map((item) => item.message_id), held_total: heldTotal });
      return result;
    });
    const result = tx.result;
    try {
      this.recordAudit({ actor: String(actor || "human"), action: act === "resume" ? "pending_messages_resumed" : "pending_messages_skipped",
        target: member, decision: act, rule: ids?.length ? "item_ids" : "batch_version",
        detail: `processed=${result.processed} held_total=${result.held_total} batch_version=${result.batch_version}`,
        meta: { member_id: member, action: act, batch_version: result.batch_version, processed: result.processed,
          message_ids: result.changed.map((item) => item.message_id), idempotent: result.idempotent } });
    } catch {}
    return result;
  }

  pendingMemberView(memberId, { statuses = null, limit = 30, cursor = null } = {}) {
    const member = String(memberId || "").trim();
    if (!this.getMember(member)) throw Object.assign(new Error("member_not_found"), { code: "member_not_found", status: 404 });
    const allowed = ["held", "queued", "delivered", "seen"];
    const statusList = Array.isArray(statuses) && statuses.length ? statuses.map((s) => String(s).toLowerCase()) : allowed.slice();
    if (statusList.some((s) => !allowed.includes(s))) throw Object.assign(new Error("invalid_status"), { code: "invalid_status", status: 400 });
    const size = Math.max(1, Math.min(100, Number(limit) || 30));
    let cursorData = null;
    if (cursor) {
      try { cursorData = JSON.parse(Buffer.from(String(cursor), "base64url").toString("utf8")); } catch { cursorData = null; }
      if (!cursorData || ![0, 1].includes(cursorData.g) || !Number.isSafeInteger(cursorData.r) || cursorData.r < 1) {
        throw Object.assign(new Error("invalid_cursor"), { code: "invalid_cursor", status: 400 });
      }
    }
    const batchVersion = this.heldBatchVersion(member);
    const heldTotal = this.heldCount(member);
    const params = [member, member, member, ...statusList];
    const cursorClause = cursorData ? "WHERE held_rank < ? OR (held_rank = ? AND seq < ?)" : "";
    if (cursorData) params.push(cursorData.g, cursorData.g, cursorData.r);
    params.push(size + 1);
    const rows = this.db.prepare(`SELECT * FROM (
        SELECT m.rowid AS seq, m.*, COALESCE(r.value, m.status) AS inbox_status,
               h.batch_version AS held_batch_version,
               CASE WHEN COALESCE(r.value, m.status) = 'held' THEN 1 ELSE 0 END AS held_rank
          FROM messages m
          LEFT JOIN json_each(m.receipts_json) r ON r.key = ?
          LEFT JOIN delivery_holds h ON h.message_id = m.id AND h.member_id = ? AND h.state = 'held'
         WHERE (m.to_id = ? OR r.key IS NOT NULL)
           AND m.revoked_at IS NULL
           AND COALESCE(r.value, m.status) IN (${statusList.map(() => "?").join(",")})
      ) ranked ${cursorClause}
      ORDER BY held_rank DESC, seq DESC LIMIT ?`).all(...params);
    const hasMore = rows.length > size;
    if (hasMore) rows.pop();
    const titleStmt = this.db.prepare("SELECT title FROM threads WHERE id = ?");
    const threads = new Map();
    const messages = rows.map((row) => {
      if (!threads.has(row.thread_id)) threads.set(row.thread_id, titleStmt.get(row.thread_id)?.title ?? null);
      const view = this._messageView(row, member);
      const body = String(view.body ?? "");
      return { id: row.id, rowid: Number(row.seq), thread_id: row.thread_id, thread_title: threads.get(row.thread_id),
        from_id: row.from_id, to_id: row.to_id, kind: row.kind, created_at: row.created_at, reply_to: row.reply_to,
        attachments: view.attachments, summary: Array.from(body.replace(/\s+/g, " ").trim()).slice(0, 160).join(""), body,
        status: row.inbox_status, held: row.inbox_status === "held",
        batch_version: row.inbox_status === "held" ? Number(row.held_batch_version ?? batchVersion) : null };
    });
    const last = rows.at(-1);
    const nextCursor = hasMore && last ? Buffer.from(JSON.stringify({ g: Number(last.held_rank), r: Number(last.seq) })).toString("base64url") : null;
    const obligations = this.db.prepare(`SELECT id, thread_id, kind, subject_id, generation, state, actions_json, escalation_target, failed_turns, created_at, result_json
      FROM obligations WHERE member_id = ? AND state IN ('open','escalated') ORDER BY created_at ASC`).all(member).map((row) => {
      const { actions_json, result_json, ...rest } = row;
      return { ...rest, actions: safeJsonParse(actions_json, []), result: safeJsonParse(result_json, null) };
    });
    const turn = this.db.prepare(`SELECT turn_epoch, thread_id, pane_id, session_id, start_seq, running_seq, started_at
      FROM turns WHERE member_id = ? AND ended_at IS NULL ORDER BY turn_epoch DESC LIMIT 1`).get(member);
    return { ok: true, member_id: member, generated_at: this._nowIso(), batch_version: batchVersion, held_total: heldTotal,
      statuses: statusList, messages, page: { limit: size, has_more: hasMore, next_cursor: nextCursor },
      obligations, current_turn: turn ? { ...turn } : null };
  }

  // ---------------- Human-visible clear watermark (project + thread) ----------------

  clearThreadForHuman({ thread_id, tail_rowid = null, viewer = "human", ts = null } = {}) {
    const threadId = String(thread_id ?? "").trim();
    if (!threadId) throw Object.assign(new Error("thread_id_required"), { code: "thread_id_required", status: 400 });
    const actorViewer = this._isHumanViewer(viewer) ? "human" : null;
    if (!actorViewer) throw Object.assign(new Error("invalid_viewer"), { code: "invalid_viewer", status: 400 });
    if (tail_rowid === null || tail_rowid === undefined) throw Object.assign(new Error("clear_tail_required"), { code: "clear_tail_required", status: 400 });
    const tail = Number(tail_rowid);
    if (!Number.isSafeInteger(tail) || tail < 0) throw Object.assign(new Error("invalid_clear_tail"), { code: "invalid_clear_tail", status: 400 });
    if (tail > 0 && !this.db.prepare("SELECT 1 AS ok FROM messages WHERE thread_id = ? AND rowid = ?").get(threadId, tail)) {
      throw Object.assign(new Error("invalid_clear_tail"), { code: "invalid_clear_tail", status: 400 });
    }
    const at = ts || this._nowIso();
    return this.withTx((emit) => {
      const existing = this.db.prepare("SELECT * FROM thread_visibility_watermarks WHERE thread_id = ? AND viewer = ?").get(threadId, actorViewer);
      const previous = Number(existing?.cleared_rowid ?? 0);
      const next = Math.max(previous, tail);
      const advanced = next > previous;
      if (existing) {
        this.db.prepare("UPDATE thread_visibility_watermarks SET cleared_rowid = ?, cleared_at = CASE WHEN ? THEN ? ELSE cleared_at END, updated_at = ? WHERE thread_id = ? AND viewer = ?")
          .run(next, advanced ? 1 : 0, at, at, threadId, actorViewer);
      } else {
        this.db.prepare("INSERT INTO thread_visibility_watermarks (thread_id, viewer, cleared_rowid, cleared_at, updated_at) VALUES (?, ?, ?, ?, ?)")
          .run(threadId, actorViewer, next, at, at);
      }
      const clearedMessages = advanced
        ? Number(this.db.prepare("SELECT COUNT(*) AS n FROM messages WHERE thread_id = ? AND rowid > ? AND rowid <= ?").get(threadId, previous, next)?.n ?? 0)
        : 0;
      let cursorRowid = Number(this.threadReadCursor(threadId, actorViewer)?.last_rowid ?? 0);
      if (next > cursorRowid) {
        cursorRowid = next;
        this.db.prepare(`INSERT INTO thread_read_cursors (thread_id, member_id, last_rowid, updated_at) VALUES (?, ?, ?, ?)
          ON CONFLICT(thread_id, member_id) DO UPDATE SET last_rowid = excluded.last_rowid, updated_at = excluded.updated_at`)
          .run(threadId, actorViewer, cursorRowid, at);
        emit("thread.read", "thread", threadId, { thread_id: threadId, member_id: actorViewer, last_rowid: cursorRowid, updated_at: at });
      }
      const saved = { thread_id: threadId, viewer: actorViewer, cleared_rowid: next, previous_rowid: previous, advanced,
        cleared_messages: clearedMessages, cleared_at: existing?.cleared_at && !advanced ? existing.cleared_at : at,
        updated_at: at, read_cursor_rowid: cursorRowid };
      emit("thread.cleared", "thread", threadId, saved);
      return saved;
    }).result;
  }

  threadVisibleToMember(memberId, threadId) {
    if (!memberId || !threadId || !this.getMember(memberId)) return false;
    const protocol = this.db.prepare("SELECT participants_json, state FROM thread_protocols WHERE thread_id = ?").get(String(threadId));
    if (protocol) {
      if (["aborted", "archived"].includes(String(protocol.state || ""))) return false;
      return Object.hasOwn(safeJsonParse(protocol.participants_json, {}), String(memberId));
    }
    return threadId === "general" || Boolean(this.getThread(threadId));
  }

  messageVisibleToMember(memberId, message) {
    return Boolean(message) && this.threadVisibleToMember(memberId, message.thread_id);
  }

  deliveryCursor(memberId, threadId, sessionId) {
    if (!memberId || !threadId || !sessionId) return null;
    return this.db.prepare(`SELECT * FROM thread_delivery_cursors
      WHERE member_id = ? AND thread_id = ? AND confirmed_session_id = ?`)
      .get(String(memberId), String(threadId), String(sessionId)) || null;
  }

  // A delivery only becomes eligible for cursor commit when the caller/host
  // presents the one-time token that was carried by the delivered response.
  registerPendingDelivery(plan, ttlMs = 24 * 60 * 60 * 1000) {
    if (!plan?.member || !plan?.thread || !plan?.session) return null;
    if (!(plan.delivered_ids?.length) && !plan.partial) return null;
    const token = crypto.randomBytes(18).toString("base64url");
    const nowMs = this._now();
    this.withTx(() => {
      this.db.prepare("DELETE FROM pending_deliveries WHERE expires_at <= ?").run(nowMs);
      this.db.prepare(`DELETE FROM pending_deliveries
        WHERE member_id = ? AND thread_id = ? AND confirmed_session_id = ?`)
        .run(String(plan.member), String(plan.thread), String(plan.session));
      this.db.prepare(`INSERT INTO pending_deliveries
        (token, member_id, thread_id, confirmed_session_id, plan_json, created_at, expires_at)
        VALUES (?, ?, ?, ?, ?, ?, ?)`)
        .run(token, String(plan.member), String(plan.thread), String(plan.session),
          JSON.stringify(plan), this._nowIso(), nowMs + Math.max(1, Number(ttlMs) || 0));
    });
    return token;
  }

  confirmPendingDelivery(token, memberId = null) {
    const key = String(token || "").trim();
    if (!key) return false;
    const row = this.db.prepare("SELECT * FROM pending_deliveries WHERE token = ?").get(key);
    if (!row) return false;
    if (memberId && String(memberId) !== String(row.member_id)) return false;
    if (Number(row.expires_at) <= this._now()) {
      this.db.prepare("DELETE FROM pending_deliveries WHERE token = ?").run(key);
      return false;
    }
    const plan = safeJsonParse(row.plan_json, null);
    if (!plan) {
      this.db.prepare("DELETE FROM pending_deliveries WHERE token = ?").run(key);
      return false;
    }
    this.commitThreadDelivery(plan);
    this.db.prepare("DELETE FROM pending_deliveries WHERE token = ?").run(key);
    return true;
  }
  prepareThreadContext(member, session, thread, triggers = []) {
    if (!thread || !this.threadVisibleToMember(member, thread)) return null;
    const triggerIds = [...new Set((triggers || []).map((m) => m?.id).filter(Boolean).map(String))];
    const ids = JSON.stringify(triggerIds);
    const cursor = this.deliveryCursor(member, thread, session);
    const ahead = new Set(safeJsonParse(cursor?.ahead_json, []).map(String));
    const aheadJson = JSON.stringify([...ahead]);
    const startAt = cursor?.last_created_at || "";
    const startSeq = Number(cursor?.last_rowid) || 0;
    const maxCount = cursor ? 15 : 8;
    const budgetLimit = cursor ? 4096 : 2048;
    let partial = cursor?.partial_message_id
      ? { id: String(cursor.partial_message_id), offset: Math.max(0, Number(cursor.partial_offset) || 0) }
      : null;
    const where = `thread_id = ? AND kind IN ('chat','reply')
      AND (created_at > ? OR (created_at = ? AND rowid > ?))
      AND id NOT IN (SELECT value FROM json_each(?))
      AND id NOT IN (SELECT value FROM json_each(?))`;
    const total = Number(this.db.prepare(`SELECT COUNT(*) AS c FROM messages WHERE ${where}`)
      .get(thread, startAt, startAt, startSeq, ids, aheadJson)?.c || 0);
    const rows = [];
    if (partial) {
      const first = this.db.prepare(`SELECT id, from_id, kind, body, created_at, reply_to, card_result_json, rowid AS seq
        FROM messages WHERE id = ? AND ${where}`)
        .get(partial.id, thread, startAt, startAt, startSeq, ids, aheadJson);
      if (first) {
        const firstBody = this._cardResultHidden(first, member) ? CARD_RESULT_REDACTED_BODY : String(first.body ?? "");
        const length = Array.from(firstBody).length;
        if (partial.offset >= length) {
          partial = null;
        } else {
          rows.push(first);
          if (maxCount > 1) {
            rows.push(...this.db.prepare(`SELECT id, from_id, kind, body, created_at, reply_to, card_result_json
              FROM messages WHERE thread_id = ? AND kind IN ('chat','reply')
                AND (created_at > ? OR (created_at = ? AND rowid > ?))
                AND id NOT IN (SELECT value FROM json_each(?))
                AND id NOT IN (SELECT value FROM json_each(?))
              ORDER BY created_at ASC, rowid ASC LIMIT ?`)
              .all(thread, first.created_at, first.created_at, first.seq, ids, aheadJson, maxCount - 1));
          }
        }
      } else {
        partial = null;
      }
    }
    if (!partial) {
      rows.push(...this.db.prepare(`SELECT id, from_id, kind, body, created_at, reply_to, card_result_json FROM messages WHERE ${where}
        ORDER BY created_at ASC, rowid ASC LIMIT ?`)
        .all(thread, startAt, startAt, startSeq, ids, aheadJson, maxCount));
    }
    const messages = [];
    const completedIds = [];
    let budget = budgetLimit - Buffer.byteLength(JSON.stringify({ thread_id: thread, messages: [], omitted_count: total }));
    let partialPlan = null;
    for (const row of rows) {
      const startOffset = partial && row.id === partial.id ? partial.offset : 0;
      const bodyText = this._cardResultHidden(row, member) ? CARD_RESULT_REDACTED_BODY : String(row.body ?? "");
      const chars = Array.from(bodyText);
      const remaining = Math.max(0, chars.length - startOffset);
      const sepCost = messages.length > 0 ? 1 : 0;
      const fullRow = { id: row.id, from_id: row.from_id, kind: row.kind, body: bodyText, created_at: row.created_at };
      const fullCost = Buffer.byteLength(JSON.stringify(fullRow)) + sepCost;
      if (startOffset === 0 && remaining === chars.length && fullCost <= budget) {
        messages.push(fullRow);
        completedIds.push(row.id);
        budget -= fullCost;
        partial = null;
        continue;
      }
      // Medium rows that no longer fit beside earlier messages are left intact
      // for the next call's fresh budget; only a row that cannot fit even on
      // its own (or an already-partial continuation) is split into chunks.
      if (startOffset === 0 && messages.length > 0) break;
      const makeRow = (chunkLen, truncated) => {
        const out = { id: row.id, from_id: row.from_id, kind: row.kind,
          body: chars.slice(startOffset, startOffset + chunkLen).join(""), created_at: row.created_at };
        if (startOffset > 0 || truncated) {
          out.offset = startOffset;
          out.truncated = truncated;
          if (truncated) out.next_offset = startOffset + chunkLen;
          out.total_chars = chars.length;
        }
        return out;
      };
      if (remaining <= 0) {
        if (startOffset === 0 && fullCost <= budget) {
          messages.push(fullRow);
          completedIds.push(row.id);
          budget -= fullCost;
        } else {
          messages.push(makeRow(0, false));
          completedIds.push(row.id);
        }
        partial = null;
        continue;
      }
      const costOf = (len) => {
        const truncated = len < remaining;
        return Buffer.byteLength(JSON.stringify(makeRow(len, truncated))) + sepCost;
      };
      let lo = 1;
      let hi = remaining;
      let maxLen = 0;
      while (lo <= hi) {
        const mid = Math.floor((lo + hi) / 2);
        if (costOf(mid) <= budget) {
          maxLen = mid;
          lo = mid + 1;
        } else {
          hi = mid - 1;
        }
      }
      if (maxLen === 0) break;
      const truncated = maxLen < remaining;
      const outRow = makeRow(maxLen, truncated);
      messages.push(outRow);
      budget -= costOf(maxLen);
      if (truncated) {
        partialPlan = { id: row.id, offset: startOffset + maxLen };
        partial = partialPlan;
        break;
      }
      completedIds.push(row.id);
      partial = null;
    }
    const context = { thread_id: thread, messages, omitted_count: Math.max(0, total - completedIds.length) };
    const plan = {
      member: String(member),
      thread: String(thread),
      session: session ? String(session) : null,
      delivered_ids: [...new Set([...triggerIds, ...completedIds])],
      partial: partialPlan,
    };
    return { context, plan };
  }

  commitThreadDelivery(plan) {
    if (!plan?.member || !plan?.thread || !plan?.session) return null;
    const member = String(plan.member);
    const thread = String(plan.thread);
    const session = String(plan.session);
    return this.withTx(() => {
      const current = this.deliveryCursor(member, thread, session);
      const prevAhead = new Set(safeJsonParse(current?.ahead_json, []).map(String));
      const workingAhead = new Set(prevAhead);
      const delivered = new Set((plan.delivered_ids || []).map(String));
      const currentPartial = current?.partial_message_id
        ? { id: String(current.partial_message_id), offset: Math.max(0, Number(current.partial_offset) || 0) }
        : null;
      let nextPartial = plan.partial
        ? { id: String(plan.partial.id), offset: Math.max(0, Number(plan.partial.offset) || 0) }
        : null;
      if (!nextPartial && currentPartial && !delivered.has(currentPartial.id)) nextPartial = currentPartial;
      const blockingId = nextPartial?.id || null;
      let lastAt = current?.last_created_at || "";
      let lastSeq = Number(current?.last_rowid) || 0;
      let advanced = false;
      const consumed = new Set();
      for (;;) {
        const batch = this.db.prepare(`SELECT id, created_at, rowid AS seq FROM messages
          WHERE thread_id = ? AND kind IN ('chat','reply')
            AND (created_at > ? OR (created_at = ? AND rowid > ?))
          ORDER BY created_at ASC, rowid ASC LIMIT 500`).all(thread, lastAt, lastAt, lastSeq);
        if (!batch.length) break;
        let stopped = false;
        for (const row of batch) {
          if (blockingId && row.id === blockingId) {
            stopped = true;
            break;
          }
          if (!delivered.has(row.id) && !workingAhead.has(row.id)) {
            stopped = true;
            break;
          }
          lastAt = row.created_at;
          lastSeq = Number(row.seq) || 0;
          advanced = true;
          consumed.add(row.id);
          workingAhead.delete(row.id);
        }
        if (stopped || batch.length < 500) break;
      }
      const isAfter = (row) => row.created_at > lastAt || (row.created_at === lastAt && Number(row.seq) > lastSeq);
      const nextAhead = [];
      const seenAhead = new Set();
      const posStmt = this.db.prepare(`SELECT id, created_at, rowid AS seq FROM messages
        WHERE id = ? AND thread_id = ? AND kind IN ('chat','reply')`);
      for (const id of [...workingAhead, ...delivered]) {
        if (consumed.has(id) || seenAhead.has(id)) continue;
        const row = posStmt.get(String(id), thread);
        if (!row || !isAfter(row)) continue;
        seenAhead.add(id);
        nextAhead.push(id);
      }
      const nextAheadJson = JSON.stringify(nextAhead);
      const prevAheadJson = JSON.stringify([...prevAhead]);
      const nextPartialId = nextPartial?.id || null;
      const nextPartialOffset = nextPartial?.offset || 0;
      const curLastAt = current?.last_created_at || "";
      const curLastSeq = Number(current?.last_rowid) || 0;
      const curPartialId = current?.partial_message_id || null;
      const curPartialOffset = Number(current?.partial_offset) || 0;
      const changed = !current
        || curLastAt !== lastAt
        || curLastSeq !== lastSeq
        || prevAheadJson !== nextAheadJson
        || curPartialId !== nextPartialId
        || curPartialOffset !== nextPartialOffset;
      if (!changed) return current;
      if (!current && !advanced && nextAhead.length === 0 && !nextPartial) return null;
      this.db.prepare(`INSERT INTO thread_delivery_cursors
        (member_id, thread_id, confirmed_session_id, last_created_at, last_rowid, ahead_json, partial_message_id, partial_offset, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(member_id, thread_id, confirmed_session_id) DO UPDATE SET
          last_created_at = excluded.last_created_at, last_rowid = excluded.last_rowid,
          ahead_json = excluded.ahead_json, partial_message_id = excluded.partial_message_id,
          partial_offset = excluded.partial_offset, updated_at = excluded.updated_at`)
        .run(member, thread, session, lastAt, lastSeq, nextAheadJson, nextPartialId, nextPartialOffset, this._nowIso());
      return this.deliveryCursor(member, thread, session);
    }).result;
  }

  threadContext(member, session, thread, triggers = [], { commit = false } = {}) {
    const prepared = this.prepareThreadContext(member, session, thread, triggers);
    if (!prepared) return null;
    if (commit && session) this.commitThreadDelivery(prepared.plan);
    return prepared.context;
  }

  readMessageForMember(memberId, messageId, { offset = 0, maxChars = 2000 } = {}) {
    const message = this.getMessage(messageId, memberId);
    if (!message) return { ok: false, error: "message_not_found" };
    if (!this.messageVisibleToMember(memberId, message)) return { ok: false, error: "message_not_visible" };
    const chars = Array.from(String(message.body ?? ""));
    const start = Math.max(0, Math.min(chars.length, Number.isSafeInteger(offset) ? offset : 0));
    const limit = Math.max(1, Math.min(Number(maxChars) || 2000, 8000));
    const end = Math.min(chars.length, start + limit);
    const truncated = end < chars.length;
    return {
      ok: true,
      read_only: true,
      message: {
        id: message.id, thread_id: message.thread_id, from_id: message.from_id, to_id: message.to_id,
        kind: message.kind, body: chars.slice(start, end).join(""), attachments: message.attachments,
        reply_to: message.reply_to, created_at: message.created_at,
      },
      truncated,
      offset: start,
      next_offset: truncated ? end : null,
      next_cursor: truncated ? String(end) : null,
      has_more: truncated,
      total_chars: chars.length,
    };
  }

  listThreadMessages(threadId, limit = 100, viewer = null) {
    const id = String(threadId);
    const visible = this._isHumanViewer(viewer)
      ? "AND rowid > ?" : "";
    const params = this._isHumanViewer(viewer)
      ? [id, this.threadVisibilityWatermark(id, "human"), limit] : [id, limit];
    return this.db
      .prepare(`SELECT rowid AS seq, * FROM messages WHERE thread_id = ? ${visible} ORDER BY created_at DESC, rowid DESC LIMIT ?`)
      .all(...params)
      .reverse()
      .map((r) => this._messageView(r, viewer));
  }

  // One page starting at the first unread message. This reaches positions
  // older than the default newest-message page (reminder jumps).
  listThreadMessagesAround(threadId, aroundRowid, limit = 50, viewer = null) {
    const anchor = Number(aroundRowid);
    if (!Number.isSafeInteger(anchor) || anchor < 1) return [];
    const id = String(threadId);
    const size = Math.max(1, Math.min(Number(limit) || 50, 200));
    const visible = this._isHumanViewer(viewer) ? `AND rowid > ?` : "";
    const params = this._isHumanViewer(viewer)
      ? [id, anchor, this.threadVisibilityWatermark(id, "human"), size] : [id, anchor, size];
    return this.db
      .prepare(`SELECT rowid AS seq, * FROM messages WHERE thread_id = ? AND rowid >= ? ${visible} ORDER BY rowid ASC LIMIT ?`)
      .all(...params)
      .map((r) => this._messageView(r, viewer));
  }

  listRecentMessages(limit = 50, viewer = null) {
    return this.listMessagePage({ limit, viewer }).messages;
  }

  listMessagePage({ limit = 50, beforeId = null, viewer = null } = {}) {
    const cursor = beforeId === null
      ? null
      : this.db.prepare("SELECT created_at, id FROM messages WHERE id = ?").get(beforeId);
    if (beforeId !== null && !cursor) return null;
    const clauses = [];
    const params = [];
    if (cursor) {
      clauses.push("(created_at, id) < (?, ?)");
      params.push(cursor.created_at, cursor.id);
    }
    if (this._isHumanViewer(viewer)) {
      clauses.push(`rowid > COALESCE((SELECT w.cleared_rowid FROM thread_visibility_watermarks w
        WHERE w.thread_id = messages.thread_id AND w.viewer = 'human'), 0)`);
    }
    const filter = clauses.length ? `WHERE ${clauses.join(" AND ")}` : "";
    const rows = this.db
      .prepare(`SELECT rowid AS seq, * FROM messages ${filter} ORDER BY created_at DESC, id DESC LIMIT ?`)
      .all(...params, limit + 1);
    const has_more = rows.length > limit;
    if (has_more) rows.pop();
    const messages = rows.reverse().map((row) => this._messageView(row, viewer));
    return { messages, has_more, next_before_id: has_more ? messages[0]?.id ?? null : null };
  }

  listRepliesTo(msgId, viewer = null) {
    const original = this.db.prepare("SELECT thread_id FROM messages WHERE id = ?").get(String(msgId));
    const watermark = this._isHumanViewer(viewer) && original
      ? this.threadVisibilityWatermark(original.thread_id, "human") : 0;
    return this.db
      .prepare("SELECT * FROM messages WHERE reply_to = ? AND rowid > ? ORDER BY created_at ASC")
      .all(String(msgId), watermark)
      .map((r) => this._messageView(r, viewer));
  }

  markMessageDelivered(msgId) {
    return this._recordMessageDelivery(msgId, "queued", "message.delivered");
  }

  bumpMessageRetry(msgId) {
    return this._recordMessageDelivery(msgId, "delivered", "message.retried");
  }

  _recordMessageDelivery(msgId, expectedStatus, event) {
    const ts = this._nowIso();
    return this.withTx((emit) => {
      const { changes } = this.db.prepare(`
        UPDATE messages SET status = 'delivered', delivered_at = ?, retry_count = retry_count + 1
         WHERE id = ? AND status = ? AND acked_at IS NULL
      `).run(ts, String(msgId), expectedStatus);
      const saved = this.getMessage(msgId);
      if (changes) emit(event, "message", msgId, saved);
      return saved;
    }).result;
  }

  ackMessage(msgId, actorId = null) {
    const ts = this._nowIso();
    return this.withTx((emit) => this._ackMessage(emit, msgId, actorId, ts)).result;
  }

  directReplyAndAck({ memberId, replyTo, ackDeliveryId, to, body, attachments = [], kind = "reply", threadId = null }, senderContext = null) {
    if (!memberId || !this.getMember(memberId)) throw Object.assign(new Error("member_not_found"), { code: "member_not_found" });
    const ackId = String(ackDeliveryId || "").trim();
    if (!ackId) throw Object.assign(new Error("ack_delivery_id_required"), { code: "ack_delivery_id_required" });
    const original = this.getMessage(replyTo);
    if (!original) throw Object.assign(new Error("reply_target_not_found"), { code: "reply_target_not_found" });
    if (threadId && String(threadId) !== original.thread_id) {
      throw Object.assign(new Error("ack_thread_mismatch"), { code: "ack_thread_mismatch" });
    }
    if (!this.messageVisibleToMember(memberId, original)) {
      throw Object.assign(new Error("reply_target_not_visible"), { code: "reply_target_not_visible" });
    }
    const sender = String(original.from_id || "");
    if (!["human", "user"].includes(sender) && !this.getMember(sender)) {
      throw Object.assign(new Error("reply_sender_invalid"), { code: "reply_sender_invalid" });
    }
    if (String(to || sender) !== sender) {
      throw Object.assign(new Error("ack_recipient_mismatch"), { code: "ack_recipient_mismatch" });
    }
    let eligible = original.to_id === memberId && original.status !== "held";
    if (!eligible && original.receipts_json) {
      const receipts = safeJsonParse(original.receipts_json, null);
      eligible = Boolean(receipts && Object.hasOwn(receipts, memberId) && original.to_id !== memberId && !["skipped", "held"].includes(receipts[memberId]));
    }
    if (!eligible) throw Object.assign(new Error("not_recipient"), { code: "not_recipient", status: 403 });
    const allowed = allowedAckDeliveryIds(memberId, original);
    if (!allowed.has(ackId)) throw Object.assign(new Error("invalid_ack_delivery_id"), { code: "invalid_ack_delivery_id", status: 403 });
    if (!Array.isArray(attachments) || attachments.some(file => typeof file !== 'string' || !file.trim())) {
      throw Object.assign(new Error("invalid_attachments"), { code: "invalid_attachments" });
    }
    if (!body || !String(body).trim()) throw Object.assign(new Error("message body is required"), { code: "message body is required" });
    const ts = this._nowIso();
    return this.withTx((emit) => {
      const existing = this.db.prepare(`SELECT * FROM delivery_replies WHERE member_id = ? AND message_id = ?`)
        .get(String(memberId), String(original.id));
      if (existing) {
        return { message: this.getMessage(existing.reply_message_id), replayed: true, acknowledged: this.getMessage(original.id) };
      }
      const msgId = newId("msg");
      const message = this._insertMessage(emit, {
        msgId, thread_id: original.thread_id, from_id: memberId, to_id: sender,
        kind, body: String(body), attachments, reply_to: original.id, ts,
      }, senderContext);
      const acknowledged = this._ackMessage(emit, original.id, memberId, ts);
      this.db.prepare(`INSERT INTO delivery_replies
        (member_id, message_id, ack_delivery_id, reply_message_id, created_at) VALUES (?, ?, ?, ?, ?)`)
        .run(String(memberId), String(original.id), ackId, msgId, ts);
      return { message, replayed: false, acknowledged };
    }).result;
  }

  ackThread(threadId, actorId) {
    if (!actorId || !threadId) throw new Error('thread and actor required');
    return this.withTx(emit => {
      const messages = this.listInbox(actorId, { thread_id: threadId, statuses: ['queued', 'delivered', 'seen'], limit: -1 });
      const ts = this._nowIso();
      for (const m of messages) this._ackMessage(emit, m.id, actorId, ts);
      return { acked_count: messages.length };
    }).result;
  }

  _ackMessage(emit, msgId, actorId, ts) {
    const original = this.getMessage(msgId);
    if (original?.receipts_json && (original.to_id === 'all' || (actorId && actorId !== original.to_id && Object.hasOwn(safeJsonParse(original.receipts_json, {}), actorId)))) {
      const receipts = JSON.parse(original.receipts_json);
      if (!Object.hasOwn(receipts, actorId) || ['acked', 'skipped', 'held'].includes(receipts[actorId])) return original;
      receipts[actorId] = 'acked';
      const done = original.to_id === 'all' && Object.values(receipts).every(s => ['acked', 'skipped'].includes(s));
      this.db.prepare(`UPDATE messages SET receipts_json = ?, status = CASE WHEN ? THEN 'acked' ELSE status END,
        acked_at = CASE WHEN ? THEN ? ELSE acked_at END WHERE id = ?`).run(JSON.stringify(receipts), +done, +done, ts, msgId);
      const saved = this.getMessage(msgId, actorId);
      emit('message.acked', 'message', msgId, { ...this.getMessage(msgId), acked_by: actorId });
      return saved;
    }
    const { changes } = this.db
      .prepare("UPDATE messages SET status = 'acked', acked_at = ? WHERE id = ? AND acked_at IS NULL AND status <> 'held'")
      .run(ts, String(msgId));
    const saved = this.getMessage(msgId, actorId);
    if (changes) emit("message.acked", "message", msgId, { ...this.getMessage(msgId), acked_by: actorId });
    return saved;
  }

  replyAndAckInbox(original, body, msgId, recipient = original.from_id) {
    const ts = this._nowIso();
    return this.withTx((emit) => {
      const message = this.getMessage(msgId) ?? this._insertMessage(emit, {
        msgId, thread_id: original.thread_id, from_id: original.to_id, to_id: recipient,
        kind: "reply", body, reply_to: original.id, ts,
      });
      const acknowledged = this._ackMessage(emit, original.id, original.to_id, ts);
      if (original.kind === "ask") {
        const fulfilled = this.db.prepare(`UPDATE obligations SET state = 'fulfilled'
          WHERE kind = 'ask' AND subject_id = ? AND state IN ('open','escalated') RETURNING id`).all(original.id);
        for (const row of fulfilled) emit("obligation.fulfilled", "obligation", row.id, { verb: "human_reply" });
      }
      return { message, acknowledged };
    }).result;
  }

  ackAllMessages({ to_id = null, actor_id = "human" } = {}) {
    const ts = nowIso();
    return this.withTx((emit) => {
      const info = to_id
        ? this.db
            .prepare("UPDATE messages SET status = 'acked', acked_at = ? WHERE status NOT IN ('acked','held') AND to_id = ?")
            .run(ts, String(to_id))
        : this.db
            .prepare("UPDATE messages SET status = 'acked', acked_at = ? WHERE status NOT IN ('acked','held')")
            .run(ts);
      const acked_count = Number(info.changes || 0);
      if (acked_count > 0) {
        emit("messages.acked_all", "message", to_id || "*", { to_id: to_id || null, acked_count, acked_by: actor_id });
      }
      return { acked_count };
    }).result;
  }

  /// Atomically claims the human's recall of one own message. Queued/skipped
  /// recipients leave the delivery queue in the same transaction; already
  /// delivered recipients are recorded as `stop_pending` so only the request
  /// that won this claim performs interrupts (a concurrent repeat never sends a
  /// second cancel). Returns the pending recipient ids for the caller to run.
  beginRevocation(msgId, { actor = 'human', ts = this._nowIso(), inFlight = [] } = {}) {
    return this.withTx((emit) => {
      const original = this.getMessage(msgId);
      if (!original) throw new Error('message_not_found');
      if (original.revoked_at) {
        const recorded = safeJsonParse(original.revoke_json, { outcomes: [] });
        return {
          message: original,
          claimed: false,
          pending: (recorded.outcomes || []).filter((entry) => entry.outcome === 'stop_pending')
            .map((entry) => entry.member_id),
        };
      }
      const inflight = new Set((inFlight || []).map(String));
      const review = this.getJointReview(msgId);
      const jointEnqueued = Boolean(review?.job_id);
      if (review && !jointEnqueued && review.state !== 'cancelled') {
        // Not yet enqueued: recall cancels the collaboration record with the message.
        this.db.prepare("UPDATE joint_reviews SET state = 'cancelled', revision = revision + 1, updated_at = ? WHERE message_id = ?")
          .run(ts, msgId);
      }
      const outcomes = [];
      const pending = [];
      if (jointEnqueued) {
        // A committed enqueue already produced its single task-pool job: keep the
        // delivery receipts as recorded and report the committed state.
        for (const { member } of messageRecipients(original)) {
          outcomes.push({ member_id: member, outcome: 'completed', detail: 'already_enqueued' });
        }
        this.db.prepare('UPDATE messages SET revoked_at = ?, revoke_json = ? WHERE id = ?')
          .run(ts, JSON.stringify({ actor, outcomes }), msgId);
      } else if (original.to_id === 'all' && original.receipts_json) {
        const receipts = safeJsonParse(original.receipts_json, {});
        const members = Object.keys(receipts);
        let allWithdrawn = members.length > 0;
        const submitted = review ? jointSubmittedMembers(this.db, msgId) : null;
        for (const member of members) {
          const undispatched = submitted && !submitted.has(member) && receipts[member] !== 'delivered';
          if (undispatched || ['queued', 'skipped', 'held'].includes(receipts[member])) {
            // Tombstone the receipt immediately so the queue view drops it; an
            // in-flight RPC settles the real state once its result returns.
            receipts[member] = 'revoked';
            if (inflight.has(member)) {
              allWithdrawn = false;
              outcomes.push({ member_id: member, outcome: 'stop_pending', detail: 'delivery_in_flight' });
              pending.push(member);
            } else {
              outcomes.push({ member_id: member, outcome: 'revoked' });
            }
          } else {
            allWithdrawn = false;
            outcomes.push({ member_id: member, outcome: 'stop_pending' });
            pending.push(member);
          }
        }
        this.db.prepare('UPDATE messages SET receipts_json = ?, status = ?, revoked_at = ?, revoke_json = ? WHERE id = ?')
          .run(JSON.stringify(receipts), allWithdrawn ? 'revoked' : original.status, ts,
            JSON.stringify({ actor, outcomes }), msgId);
      } else {
        const recipients = messageRecipients(original);
        if (['queued', 'skipped', 'held'].includes(original.status) || recipients.length === 0) {
          for (const { member } of recipients) {
            if (inflight.has(member)) {
              outcomes.push({ member_id: member, outcome: 'stop_pending', detail: 'delivery_in_flight' });
              pending.push(member);
            } else {
              outcomes.push({ member_id: member, outcome: 'revoked' });
            }
          }
          if (original.receipts_json && original.to_id !== 'all') this.db.prepare('UPDATE messages SET receipts_json = ? WHERE id = ?').run(JSON.stringify(revokeQueuedSideReceipts(safeJsonParse(original.receipts_json, {}), original.to_id)), msgId);
          this.db.prepare('UPDATE messages SET status = ?, revoked_at = ?, revoke_json = ? WHERE id = ?')
            .run('revoked', ts, JSON.stringify({ actor, outcomes }), msgId);
        } else {
          for (const { member } of recipients) {
            outcomes.push({ member_id: member, outcome: 'stop_pending' });
            pending.push(member);
          }
          if (original.receipts_json && original.to_id !== 'all') this.db.prepare('UPDATE messages SET receipts_json = ? WHERE id = ?').run(JSON.stringify(revokeQueuedSideReceipts(safeJsonParse(original.receipts_json, {}), original.to_id)), msgId);
          this.db.prepare('UPDATE messages SET revoked_at = ?, revoke_json = ? WHERE id = ?')
            .run(ts, JSON.stringify({ actor, outcomes }), msgId);
        }
      }
      try {
        this.db.prepare("DELETE FROM delivery_wakes WHERE kind = 'message' AND (item_id = ? OR item_id LIKE ?)")
          .run(msgId, `${msgId}:%`);
      } catch {}
      this.db.prepare("UPDATE obligations SET state = 'cancelled' WHERE subject_id = ? AND state IN ('open','escalated')")
        .run(msgId);
      this.db.prepare("UPDATE delivery_holds SET state = 'revoked', resolved_at = ?, resolved_by = ? WHERE message_id = ? AND state = 'held'")
        .run(ts, actor, msgId);
      const saved = this.getMessage(msgId);
      emit('message.revoked', 'message', msgId, saved);
      return { message: saved, claimed: true, pending };
    }).result;
  }

  /// Records one recipient's eventual interrupt outcome after the atomic claim.
  recordRevocationOutcome(msgId, entry) {
    return this.withTx((emit) => {
      const original = this.getMessage(msgId);
      if (!original?.revoked_at) return original;
      const recorded = safeJsonParse(original.revoke_json, { actor: 'human', outcomes: [] });
      const outcomes = Array.isArray(recorded.outcomes) ? recorded.outcomes.slice() : [];
      const index = outcomes.findIndex((item) => item.member_id === entry.member_id);
      if (index >= 0) outcomes[index] = entry; else outcomes.push(entry);
      return this._writeRevokeJson(emit, msgId, {
        ...recorded, actor: recorded.actor || 'human', outcomes,
      });
    }).result;
  }

  settleInflightDelivery(msgId, memberId, { delivered, ts = this._nowIso() } = {}) {
    const message = this.getMessage(msgId);
    if (!message) return null;
    const receipts = message.receipts_json ? safeJsonParse(message.receipts_json, {}) : null, side = Boolean(receipts && memberId !== message.to_id && Object.hasOwn(receipts, memberId));
    if (message.to_id === 'all' && receipts) {
      if (delivered) receipts[memberId] = 'delivered';
      const anyDelivered = Object.values(receipts).some((state) => ['delivered', 'seen', 'acked'].includes(state));
      const allWithdrawn = Object.values(receipts).every((state) => ['revoked', 'skipped'].includes(state));
      const status = anyDelivered ? 'delivered' : allWithdrawn ? 'revoked' : message.status;
      this.db.prepare(`UPDATE messages SET receipts_json = ?, status = ?,
        delivered_at = CASE WHEN ? THEN COALESCE(delivered_at, ?) ELSE delivered_at END WHERE id = ?`)
        .run(JSON.stringify(receipts), status, delivered ? 1 : 0, ts, String(msgId));
    } else if (side) {
      receipts[memberId] = delivered ? 'delivered' : 'revoked';
      this.db.prepare('UPDATE messages SET receipts_json = ? WHERE id = ?').run(JSON.stringify(receipts), String(msgId));
    } else {
      this.db.prepare(`UPDATE messages SET status = ?,
        delivered_at = CASE WHEN ? THEN COALESCE(delivered_at, ?) ELSE delivered_at END WHERE id = ?`)
        .run(delivered ? 'delivered' : 'revoked', delivered ? 1 : 0, ts, String(msgId));
    }
    return this.getMessage(msgId);
  }

  _writeRevokeJson(emit, msgId, payload) {
    this.db.prepare('UPDATE messages SET revoke_json = ? WHERE id = ?')
      .run(JSON.stringify(payload), String(msgId));
    const saved = this.getMessage(msgId);
    emit('message.revoked', 'message', msgId, saved);
    return saved;
  }

  // ---------------- Joint review of multi-recipient chat messages ----------------

  getJointReview(messageId) {
    const row = this.db.prepare('SELECT * FROM joint_reviews WHERE message_id = ?').get(String(messageId));
    if (!row) return null;
    const { reviewers_json, approvals_json, dissent_json, ...rest } = row;
    return {
      ...rest,
      reviewers: safeJsonParse(reviewers_json, []),
      approvals: safeJsonParse(approvals_json, {}),
      dissent: safeJsonParse(dissent_json, []),
    };
  }

  jointReviewView(row) {
    return jointReviewView(this.db, row);
  }

  listJointReviews(threadId = null) {
    return listJointReviews(this, threadId);
  }

  _openJointEnqueueObligation(emit, review, tsMs = this._now()) {
    const existing = this.db.prepare(`SELECT * FROM obligations
      WHERE kind = 'joint_enqueue' AND subject_id = ? AND generation = ? AND member_id = ?`)
      .get(String(review.message_id), String(review.message_id), String(review.owner_id));
    if (existing) {
      if (existing.state !== 'open') {
        this.db.prepare(`UPDATE obligations SET state = 'open', failed_turns = 0, turn_epoch = NULL, result_json = NULL
          WHERE id = ?`).run(existing.id);
        const row = this.db.prepare('SELECT * FROM obligations WHERE id = ?').get(existing.id);
        emit('obligation.opened', 'obligation', row.id, row);
        return row;
      }
      return existing;
    }
    const id = crypto.randomUUID();
    this.db.prepare(`INSERT INTO obligations
      (id, thread_id, member_id, kind, subject_id, generation, actions_json, created_at)
      VALUES (?, ?, ?, 'joint_enqueue', ?, ?, '["joint_review_enqueue"]', ?)`)
      .run(id, String(review.thread_id), String(review.owner_id), String(review.message_id), String(review.message_id), tsMs);
    const row = this.db.prepare('SELECT * FROM obligations WHERE id = ?').get(id);
    emit('obligation.opened', 'obligation', id, row);
    return row;
  }

  _cancelJointEnqueueObligation(emit, review) {
    const rows = this.db.prepare(`UPDATE obligations SET state = 'cancelled'
      WHERE kind = 'joint_enqueue' AND subject_id = ? AND member_id = ? AND state IN ('open','escalated') RETURNING id`)
      .all(String(review.message_id), String(review.owner_id));
    for (const row of rows) emit('obligation.cancelled', 'obligation', row.id, { joint_review: review.message_id });
  }

  _fulfillJointEnqueueObligation(emit, messageId, result) {
    const rows = this.db.prepare(`UPDATE obligations SET state = 'fulfilled', result_json = ?
      WHERE kind = 'joint_enqueue' AND subject_id = ? AND state IN ('open','escalated') RETURNING id`)
      .all(JSON.stringify({ verb: 'joint_review_enqueue', result }), String(messageId));
    for (const row of rows) emit('obligation.fulfilled', 'obligation', row.id, { verb: 'joint_review_enqueue' });
  }

  /// One durable group receipt per source message: retries and concurrent
  /// enqueue calls reuse the deterministic message id and never post twice.
  _ensureJointConclusion(emit, review, job, ts) {
    const msgId = `msg_notice_${crypto.createHash('sha256').update(`joint-enqueued:${review.message_id}`).digest('hex').slice(0, 24)}`;
    const existing = this.getMessage(msgId);
    if (existing) return existing;
    const reviewers = (review.reviewers || []).join('、') || '无';
    const body = `【联合处理】已入池任务 ${job.id}「${job.title}」，Run ${job.run_id}；负责人 ${review.owner_id}，审查者 ${reviewers}，源消息 ${review.message_id}。`;
    return this._insertMessage(emit, {
      msgId, thread_id: review.thread_id, from_id: review.owner_id, to_id: 'human',
      kind: 'reply', body, reply_to: review.message_id, ts,
    });
  }

  /// Records one participant's confirmation or objection. Only the owner and
  /// listed reviewers may respond; after enqueue the committed state wins and
  /// the call reports it idempotently.
  respondJointReview(messageId, { member_id, decision, note = null } = {}) {
    return this.withTx((emit) => {
      const row = this.getJointReview(messageId);
      if (!row) throw Object.assign(new Error('joint_review_not_found'), { status: 404, code: 'joint_review_not_found' });
      const required = [row.owner_id, ...row.reviewers];
      if (!required.includes(member_id)) throw Object.assign(new Error('joint_review_forbidden'), { status: 403, code: 'joint_review_forbidden' });
      if (row.job_id) return { review: this.jointReviewView(row), idempotent: true, committed: true };
      if (row.state === 'cancelled') return { review: this.jointReviewView(row), idempotent: true, cancelled: true };
      const verdict = decision === 'approve' ? 'approved' : decision === 'request_changes' ? 'changes_requested' : null;
      if (!verdict) throw Object.assign(new Error('invalid_joint_decision'), { status: 400, code: 'invalid_joint_decision' });
      const view = this.jointReviewView(row);
      if (Object.hasOwn(row.approvals, member_id) && row.approvals[member_id] === verdict) return { review: view, idempotent: true };
      if (!Object.hasOwn(row.approvals, member_id) && !jointReviewCanRespond(view, member_id)) {
        throw Object.assign(new Error('joint_review_not_current'), { status: 409, code: 'joint_review_not_current' });
      }
      const approvals = { ...row.approvals, [member_id]: verdict };
      const dissent = new Set(row.dissent);
      if (verdict === 'approved') dissent.delete(member_id); else dissent.add(member_id);
      const next = { ...row, approvals, dissent: [...dissent] };
      const state = this.jointReviewView(next).state;
      const ts = this._nowIso();
      this.db.prepare(`UPDATE joint_reviews SET approvals_json = ?, dissent_json = ?, state = ?, revision = revision + 1, updated_at = ? WHERE message_id = ?`)
        .run(JSON.stringify(approvals), JSON.stringify([...dissent]), state, ts, String(messageId));
      const saved = this.jointReviewView(this.getJointReview(messageId));
      emit('joint_review.updated', 'joint_review', messageId, saved);
      if (saved.state === 'ready') this._openJointEnqueueObligation(emit, saved, this._now());
      else if (!saved.job_id) this._cancelJointEnqueueObligation(emit, saved);
      return { review: saved };
    }).result;
  }

  /// The designated owner enqueues exactly one task-pool job after every
  /// participant approved. A repeat, retry or concurrent call returns the same
  /// job because the message id keys both the record and the job.
  enqueueJointReview(messageId, { member_id, title = null, role = 'dev', priority = 50, brief_path = null, report_path = null } = {}) {
    const ts = this._nowIso();
    return this.withTx((emit) => {
      const row = this.getJointReview(messageId);
      if (!row) throw Object.assign(new Error('joint_review_not_found'), { status: 404, code: 'joint_review_not_found' });
      if (member_id !== row.owner_id) throw Object.assign(new Error('joint_enqueue_forbidden'), { status: 403, code: 'joint_enqueue_forbidden' });
      const view = this.jointReviewView(row);
      if (row.job_id) {
        const existingJob = this.getJob(row.job_id);
        this._fulfillJointEnqueueObligation(emit, messageId, { review: view, job: existingJob });
        if (existingJob) this._ensureJointConclusion(emit, row, existingJob, ts);
        return { review: view, job: existingJob, idempotent: true };
      }
      if (view.state === 'cancelled') throw Object.assign(new Error('joint_review_cancelled'), { status: 409, code: 'joint_review_cancelled' });
      if (view.state !== 'ready') {
        throw Object.assign(new Error('joint_waiting'), {
          status: 409, code: 'joint_waiting', waiting_on: view.waiting_on, dissent: view.dissent,
        });
      }
      const message = this.getMessage(messageId);
      const fallbackTitle = String(message?.body || '').replace(/^(@[^\s@]+\s+)+/, '').trim()
        .split('\n')[0].slice(0, 80) || '联合处理';
      const jobTitle = (title && String(title).trim()) || fallbackTitle;
      const runId = `chat-${messageId}`;
      const jobId = `job_joint_${messageId}`;
      if (!this.getRun(runId)) {
        this.db.prepare("INSERT INTO runs (id, title, goal, project_root, state, created_at, updated_at) VALUES (?, ?, '', '', 'running', ?, ?)")
          .run(runId, jobTitle, ts, ts);
      }
      this.db.prepare(`INSERT INTO jobs (id, run_id, title, role, priority, depends_on_json, brief_path, report_path, state, max_rework, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, '[]', ?, ?, 'queued', 2, ?, ?)`)
        .run(jobId, runId, jobTitle, String(role || 'dev'), Number(priority) || 50, brief_path, report_path, ts, ts);
      this.db.prepare("UPDATE joint_reviews SET job_id = ?, run_id = ?, state = 'enqueued', revision = revision + 1, updated_at = ? WHERE message_id = ?")
        .run(jobId, runId, ts, String(messageId));
      const job = this.getJob(jobId);
      emit('job.queued', 'job', jobId, job);
      const saved = this.jointReviewView(this.getJointReview(messageId));
      emit('joint_review.enqueued', 'joint_review', messageId, saved);
      this._fulfillJointEnqueueObligation(emit, messageId, { review: saved, job });
      this._ensureJointConclusion(emit, row, job, ts);
      return { review: saved, job, idempotent: false };
    }).result;
  }

  // ---------------- Domain 2: Task Pool (Runs, Jobs DAG, Merge Queue) ----------------

  createRun({ id, title, goal = "", project_root }) {
    const rid = id || newId("run");
    const ts = nowIso();
    return this.withTx((emit) => {
      this.db
        .prepare(
          `INSERT INTO runs (id, title, goal, project_root, state, created_at, updated_at)
           VALUES (?, ?, ?, ?, 'running', ?, ?)
           ON CONFLICT(id) DO UPDATE SET title=excluded.title, goal=excluded.goal, updated_at=excluded.updated_at`,
        )
        .run(rid, title || rid, goal, String(project_root || process.cwd()), ts, ts);
      const saved = this.getRun(rid);
      emit("run.upserted", "run", rid, saved);
      return saved;
    }).result;
  }

  getRun(id) {
    return this.db.prepare("SELECT * FROM runs WHERE id = ?").get(String(id)) || null;
  }

  listRuns(limit = 50) {
    return readRuns(this.db, limit);
  }

  archiveRun(runId) {
    const rid = String(runId || "");
    const run = this.getRun(rid);
    if (!run) return { ok: false, error: "run_not_found" };
    const active = this.db
      .prepare("SELECT COUNT(*) as c FROM jobs WHERE run_id = ? AND state IN ('running','assigned')")
      .get(rid)?.c;
    if (Number(active || 0) > 0) {
      return { ok: false, error: "run_has_active_jobs" };
    }
    const ts = nowIso();
    return this.withTx((emit) => {
      this.db.prepare("UPDATE runs SET state = 'archived', updated_at = ? WHERE id = ?").run(ts, rid);
      const saved = this.getRun(rid);
      emit("run.archived", "run", rid, saved);
      return { ok: true, run: saved };
    }).result;
  }

  unarchiveRun(runId) {
    const rid = String(runId || "");
    const run = this.getRun(rid);
    if (!run) return { ok: false, error: "run_not_found" };
    const ts = nowIso();
    return this.withTx((emit) => {
      this.db.prepare("UPDATE runs SET state = 'done', updated_at = ? WHERE id = ? AND state = 'archived'").run(ts, rid);
      const saved = this.getRun(rid);
      emit("run.unarchived", "run", rid, saved);
      return { ok: true, run: saved };
    }).result;
  }

  archiveCompletedRuns() {
    const ts = nowIso();
    return this.withTx((emit) => {
      const candidates = this.db
        .prepare(
          `SELECT r.id FROM runs r
           WHERE r.state != 'archived'
             AND NOT EXISTS (
               SELECT 1 FROM jobs j WHERE j.run_id = r.id AND j.state IN ('running','assigned','queued')
             )`,
        )
        .all()
        .map((r) => r.id);
      for (const rid of candidates) {
        this.db.prepare("UPDATE runs SET state = 'archived', updated_at = ? WHERE id = ?").run(ts, rid);
      }
      if (candidates.length > 0) {
        emit("runs.archived", "run", "*", { archived_runs: candidates, count: candidates.length });
      }
      return { ok: true, archived_runs: candidates, count: candidates.length };
    }).result;
  }

  enqueueJob({
    id,
    run_id,
    title,
    role = "dev",
    priority = 50,
    depends_on = [],
    brief_path = null,
    report_path = null,
    max_rework = 2,
  }) {
    if (!run_id) throw new Error("run_id is required");
    const jid = id || newId("job");
    const ts = nowIso();
    return this.withTx((emit) => {
      if (!this.getRun(run_id)) {
        this.db
          .prepare("INSERT INTO runs (id, title, goal, project_root, state, created_at, updated_at) VALUES (?, ?, '', '', 'running', ?, ?)")
          .run(run_id, run_id, ts, ts);
      }
      this.db
        .prepare(
          `INSERT INTO jobs (id, run_id, title, role, priority, depends_on_json, brief_path, report_path, state, max_rework, created_at, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?, ?)`,
        )
        .run(jid, run_id, title || jid, role, Number(priority) || 50, JSON.stringify(depends_on || []), brief_path, report_path, Number(max_rework) || 2, ts, ts);
      const saved = this.getJob(jid);
      emit("job.queued", "job", jid, saved);
      return saved;
    }).result;
  }

  getJob(id) {
    const r = this.db.prepare("SELECT * FROM jobs WHERE id = ?").get(String(id));
    return r ? { ...r, depends_on: safeJsonParse(r.depends_on_json, []) } : null;
  }

  listJobs(runId = null) {
    return readJobs(this.db, runId);
  }

  selectDispatchableJobs(runId = null) {
    const jobs = this.listJobs(runId);
    const stateById = new Map(jobs.map((j) => [j.id, j.state]));
    return jobs.filter((j) => {
      if (j.state !== "queued") return false;
      return (j.depends_on || []).every((dep) => stateById.get(dep) === "done");
    });
  }

  assertMemberDispatchable(memberId) {
    if (this.db.prepare("SELECT 1 FROM member_quota WHERE member_id = ? AND phase <> 'active'").get(String(memberId))) {
      throw jobEditError("member_delivery_paused", { status: 409 });
    }
  }

  claimJob(jobId, memberId) {
    this.assertMemberDispatchable(memberId);
    const ts = nowIso();
    return this.withTx((emit) => {
      const job = this.getJob(jobId);
      if (!job) throw new Error(`job not found: ${jobId}`);
      if (job.state !== "queued") throw new Error(`job ${jobId} is ${job.state}, not queued`);
      const member = this.getMember(memberId);
      if (!member) throw new Error(`member not found: ${memberId}`);
      this.db
        .prepare("UPDATE jobs SET state = 'running', assigned_to = ?, updated_at = ? WHERE id = ?")
        .run(memberId, ts, jobId);
      this.db
        .prepare("UPDATE members SET state = 'running', current_job_id = ?, last_run_id = ?, last_active_at = ?, updated_at = ? WHERE id = ?")
        .run(jobId, job.run_id, ts, ts, memberId);
      const updatedJob = this.getJob(jobId);
      emit("job.claimed", "job", jobId, { job: updatedJob, member_id: memberId });
      return updatedJob;
    }).result;
  }

  assignJob(jobId, memberId, { dispatchBody = null } = {}) {
    this.assertMemberDispatchable(memberId);
    const nowMs = this._now();
    const ts = this._nowIso(nowMs);
    const leaseExpiresAt = this._nowIso(nowMs + this.leaseTtlMs);
    return this.withTx((emit) => {
      const job = this.getJob(jobId);
      if (!job) throw new Error(`job not found: ${jobId}`);
      if (job.state !== "queued") throw new Error(`job ${jobId} is ${job.state}, not queued`);
      const member = this.getMember(memberId);
      if (!member) throw new Error(`member not found: ${memberId}`);
      this.db
        .prepare("UPDATE jobs SET state = 'assigned', assigned_to = ?, assigned_at = ?, lease_expires_at = ?, updated_at = ? WHERE id = ?")
        .run(memberId, ts, leaseExpiresAt, ts, jobId);
      this.db
        .prepare("UPDATE members SET state = 'running', current_job_id = ?, last_run_id = ?, last_active_at = ?, updated_at = ? WHERE id = ?")
        .run(jobId, job.run_id, ts, ts, memberId);
      const updatedJob = this.getJob(jobId);
      emit("job.assigned", "job", jobId, updatedJob);
      if (dispatchBody) {
        const message = dispatchMessage(job, memberId, dispatchBody, ts);
        if (!this.getMessage(message.msgId)) this._insertMessage(emit, message);
      }
      return updatedJob;
    }).result;
  }

  // Refresh only the activity clock (cache-guard); never touches last_run_id.
  touchMemberActivity(memberId, ts = nowIso()) {
    const id = String(memberId || "").trim();
    if (!id) throw new Error("member id is required");
    this.db
      .prepare("UPDATE members SET last_active_at = ?, updated_at = ? WHERE id = ?")
      .run(ts, ts, id);
    return this.getMember(id);
  }

  // First team_inbox call per trusted runtime session returns true exactly once,
  // even for concurrent readers (INSERT OR IGNORE is atomic).
  markInboxMemoryInjected(memberId, sessionId, { source = "", lineCount = 0, contentHash = "" } = {}) {
    const member = String(memberId || "").trim();
    const session = String(sessionId || "").trim();
    if (!member || !session) return false;
    const res = this.db.prepare(`INSERT OR IGNORE INTO inbox_memory_injections
      (member_id, session_id, source, line_count, content_hash, injected_at)
      VALUES (?, ?, ?, ?, ?, ?)`)
      .run(member, session, String(source || ""), Number.isSafeInteger(lineCount) ? lineCount : 0, String(contentHash || ""), this._now());
    return res.changes > 0;
  }

  inboxMemoryInjected(memberId, sessionId) {
    return Boolean(this.db.prepare("SELECT 1 FROM inbox_memory_injections WHERE member_id = ? AND session_id = ?")
      .get(String(memberId || ""), String(sessionId || "")));
  }

  // Latest activity recorded for one agent session (session_id changes on
  // /new or Pi RPC new_session, so this is the trusted cache generation clock).
  sessionActivity(memberId, sessionId) {
    const row = this.db.prepare(`SELECT MAX(COALESCE(ended_at, started_at)) AS at FROM turns
      WHERE member_id = ? AND session_id = ?`).get(String(memberId || ""), String(sessionId || ""));
    return Number.isFinite(row?.at) ? row.at : null;
  }

  ackJob(jobId, memberId, assignedAt = null) {
    this.assertMemberDispatchable(memberId);
    const nowMs = this._now();
    const ts = this._nowIso(nowMs);
    return this.withTx((emit) => {
      const job = this.getJob(jobId);
      if (!job) throw jobEditError("job_not_found", { status: 404 });
      if (job.assigned_to !== String(memberId) || !["assigned", "running"].includes(job.state)) {
        throw jobEditError("job_not_assigned", { status: 409, state: job.state });
      }
      if (assignedAt != null && job.assigned_at !== assignedAt) {
        throw jobEditError("lease_expired", { status: 409, state: job.state });
      }
      if (job.state === "running" && job.assigned_at) return job;
      if (job.state !== "assigned") throw jobEditError("job_not_assigned", { status: 409, state: job.state });
      if (job.lease_expires_at && Date.parse(job.lease_expires_at) < nowMs) {
        throw jobEditError("lease_expired", { status: 409, state: "assigned" });
      }
      this.db
        .prepare("UPDATE jobs SET state = 'running', lease_expires_at = NULL, updated_at = ? WHERE id = ?")
        .run(ts, jobId);
      this.db
        .prepare("UPDATE members SET state = 'running', current_job_id = ?, last_run_id = ?, last_active_at = ?, updated_at = ? WHERE id = ?")
        .run(jobId, job.run_id, ts, ts, memberId);
      const updatedJob = this.getJob(jobId);
      emit("job.acknowledged", "job", jobId, updatedJob);
      return updatedJob;
    }).result;
  }

  expireLeases(now = this._now()) {
    const nowMs = Number(now) || this._now();
    const cutoff = this._nowIso(nowMs);
    const ts = cutoff;
    return this.withTx((emit) => {
      const expired = this.db
        .prepare(`SELECT * FROM jobs WHERE state = 'assigned' AND lease_expires_at IS NOT NULL AND lease_expires_at < ?
          AND NOT EXISTS (SELECT 1 FROM member_quota WHERE member_id = jobs.assigned_to AND phase <> 'active')
          ORDER BY priority DESC, created_at ASC`)
        .all(cutoff);
      const requeued = [];
      for (const row of expired) {
        this.db
          .prepare("UPDATE jobs SET state = 'queued', assigned_to = NULL, assigned_at = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ?")
          .run(ts, row.id);
        if (row.assigned_to) {
          this.db
            .prepare("UPDATE members SET state = 'idle', current_job_id = NULL, updated_at = ? WHERE id = ? AND current_job_id = ?")
            .run(ts, row.assigned_to, row.id);
        }
        const job = this.getJob(row.id);
        requeued.push(job);
        emit("job.lease_expired", "job", row.id, job);
      }
      return requeued;
    }).result;
  }

  packageInbox(memberId, { statuses = ["queued", "delivered"], include_acked = false, mark_seen = false, thread_id = null } = {}) {
    const mid = String(memberId);
    const assigned = this.db
      .prepare("SELECT id, assigned_at FROM jobs WHERE state = 'assigned' AND assigned_to = ?")
      .all(mid);
    for (const row of assigned) {
      if (thread_id && thread_id !== `run:${this.getJob(row.id)?.run_id}`) continue;
      try {
        this.ackJob(row.id, mid, row.assigned_at);
      } catch {
        // expired between read and ack: leave for expireLeases
      }
    }
    const jobs = this.db
      .prepare(
        `SELECT * FROM jobs
         WHERE assigned_to = ? AND state IN ('assigned','running')
         ORDER BY CASE state WHEN 'assigned' THEN 0 ELSE 1 END, priority DESC, created_at ASC`,
      )
      .all(mid)
      .map((r) => ({ ...r, depends_on: safeJsonParse(r.depends_on_json, []) }));
    const inboxStatuses = include_acked ? ["queued", "delivered", "seen", "acked"] : statuses;
    const read = () => this.listInbox(mid, { statuses: inboxStatuses, thread_id, currentJointOnly: true });
    const messages = mark_seen ? this.withTx((emit) => read().map((message) => {
      if (message.to_id === 'all' || (message.to_id !== mid && message.receipts_json && Object.hasOwn(safeJsonParse(message.receipts_json, {}), mid))) {
        const receipts = JSON.parse(message.receipts_json);
        if (!['queued', 'delivered'].includes(receipts[mid])) return message;
        receipts[mid] = 'seen';
        const allSeen = message.to_id === 'all' && Object.values(receipts).every(s => ['seen', 'acked', 'skipped'].includes(s));
        this.db.prepare(`UPDATE messages SET receipts_json = ?, status = CASE WHEN ? THEN 'seen' ELSE status END WHERE id = ?`)
          .run(JSON.stringify(receipts), Number(allSeen), message.id);
        return { ...message, receipts_json: JSON.stringify(receipts), status: 'seen' };
      }
      const saved = this.db.prepare("UPDATE messages SET status = 'seen' WHERE id = ? AND status IN ('queued','delivered')")
        .run(message.id);
      if (!saved.changes) return message;
      const seen = { ...message, status: "seen" };
      emit("message.seen", "message", message.id, this.getMessage(message.id) ?? seen);
      return seen;
    })).result : read();
    return { jobs: thread_id ? jobs.filter((job) => thread_id === `run:${job.run_id}`) : jobs, messages };
  }

  _runCompletionState(runId) {
    const rows = this.db.prepare("SELECT state FROM jobs WHERE run_id = ?").all(String(runId));
    if (rows.length === 0) return null;
    // `review` is a live acceptance gate: the run is not finished until the
    // last job is approved (or otherwise terminal).
    if (rows.some((r) => ["queued", "assigned", "running", "review"].includes(r.state))) return null;
    return rows.some((r) => r.state === "failed") ? "failed" : "done";
  }

  // Idempotent: corrects legacy run states. Runs left in `running` although all
  // their jobs are terminal are closed; runs a previous build closed while a
  // job still awaited review (or new queued work arrived) are reopened.
  reconcileRunStates() {
    const ts = nowIso();
    return this.withTx((emit) => {
      let fixed = 0;
      const running = this.db.prepare("SELECT id FROM runs WHERE state = 'running'").all();
      for (const row of running) {
        const state = this._runCompletionState(row.id);
        if (!state) continue;
        const res = this.db
          .prepare("UPDATE runs SET state = ?, completion_round = completion_round + 1, updated_at = ? WHERE id = ? AND state = 'running'")
          .run(state, ts, row.id);
        if (res.changes > 0) {
          fixed += 1;
          emit("run.finished", "run", row.id, this.getRun(row.id));
        }
      }
      const closed = this.db.prepare("SELECT id FROM runs WHERE state IN ('done', 'failed')").all();
      for (const row of closed) {
        if (this._runCompletionState(row.id) !== null) continue;
        const res = this.db
          .prepare("UPDATE runs SET state = 'running', distilled_at = NULL, updated_at = ? WHERE id = ? AND state IN ('done', 'failed')")
          .run(ts, row.id);
        if (res.changes > 0) fixed += 1;
      }
      return fixed;
    }).result;
  }

  completeJob(jobId, options = {}) {
    return this.withTx((emit) => this._completeJob(emit, jobId, options)).result;
  }

  _completeJob(emit, jobId, { status = "done", summary = "", report_path = null, actor = null } = {}) {
    if (!["done", "failed", "review", "cancelled"].includes(status)) {
      throw new Error(`invalid completion status: ${status}`);
    }
    const ts = this._nowIso();
    const job = this.getJob(jobId);
    if (!job) throw new Error(`job not found: ${jobId}`);
    const nextReport = report_path || job.report_path;
    const completedAt = status === "done" || status === "failed" ? ts : null;
    this.db
      .prepare("UPDATE jobs SET state = ?, summary = ?, report_path = ?, updated_at = ?, completed_at = ?, lease_expires_at = NULL WHERE id = ?")
      .run(status, summary || "", nextReport, ts, completedAt, jobId);

    const runState = this._runCompletionState(job.run_id);
    if (runState) {
      const res = this.db
        .prepare("UPDATE runs SET state = ?, completion_round = completion_round + 1, updated_at = ? WHERE id = ? AND state = 'running'")
        .run(runState, ts, job.run_id);
      if (res.changes > 0) emit("run.finished", "run", job.run_id, this.getRun(job.run_id));
    }

    if (job.assigned_to) {
      const m = this.getMember(job.assigned_to);
      if (m && m.current_job_id === jobId) {
        this.db
          .prepare("UPDATE members SET state = 'idle', current_job_id = NULL, last_active_at = ?, updated_at = ? WHERE id = ?")
          .run(ts, ts, m.id);
      }
    }
    const updatedJob = this.getJob(jobId);
    emit(`job.${status}`, "job", jobId, { job: updatedJob, merge: null, actor: actor || updatedJob.assigned_to || null });
    return { job: updatedJob, merge: null };
  }

  reworkJob(jobId, options = {}) {
    return this.withTx((emit) => this._reworkJob(emit, jobId, options)).result;
  }

  _reworkJob(emit, jobId, { reason = "", brief_path = null } = {}) {
    const ts = nowIso();
    const job = this.getJob(jobId);
    if (!job) throw new Error(`job not found: ${jobId}`);
    if (job.rework_count >= job.max_rework) {
      throw new Error(`job ${jobId} exceeded max_rework (${job.max_rework}); escalate to coordinator`);
    }
    this.db
      .prepare(
        "UPDATE jobs SET state = 'queued', assigned_to = NULL, assigned_at = NULL, lease_expires_at = NULL, rework_count = rework_count + 1, summary = ?, brief_path = ?, updated_at = ?, completed_at = NULL WHERE id = ?",
      )
      .run(reason || job.summary, brief_path || job.brief_path, ts, jobId);
    // Reopening is part of the same transaction: a reworked job means the run
    // has live work again, even when it was already reported done/failed.
    // Archived runs keep their archived state.
    const reopened = this.db
      .prepare("UPDATE runs SET state = 'running', distilled_at = NULL, updated_at = ? WHERE id = ? AND state IN ('done', 'failed')")
      .run(ts, job.run_id);
    if (reopened.changes > 0) emit("run.reopened", "run", job.run_id, this.getRun(job.run_id));
    if (job.assigned_to) {
      this.db
        .prepare("UPDATE members SET state = 'idle', current_job_id = NULL, updated_at = ? WHERE id = ? AND current_job_id = ?")
        .run(ts, job.assigned_to, jobId);
    }
    const updated = this.getJob(jobId);
    emit("job.reworked", "job", jobId, updated);
    return updated;
  }

  // Queued-only edits: running/done/failed/review/cancelled rows are history-read-only (409).
  updateQueuedJob(id, patch) {
    const jobId = String(id == null ? "" : id).trim();
    const input = patch && typeof patch === "object" && !Array.isArray(patch) ? patch : {};
    const ts = nowIso();
    return this.withTx((emit) => {
      const job = jobId ? this.getJob(jobId) : null;
      if (!job) throw jobEditError("job_not_found", { status: 404 });
      if (job.state !== "queued") throw jobEditError("job_not_editable", { status: 409, state: job.state });

      const present = JOB_PATCH_FIELDS.filter((f) => Object.prototype.hasOwnProperty.call(input, f));
      if (present.length === 0) throw jobEditError("empty_patch");

      const next = {};
      for (const field of present) {
        const value = input[field];
        if (field === "title" || field === "role") {
          if (typeof value !== "string" || !value.trim()) throw jobEditError("invalid_patch", { field });
          next[field] = value.trim();
        } else if (field === "priority") {
          const n = typeof value === "number" ? value : typeof value === "string" && value.trim() ? Number(value) : NaN;
          if (!Number.isFinite(n)) throw jobEditError("invalid_patch", { field });
          next.priority = n;
        } else if (field === "depends_on") {
          if (!Array.isArray(value) || value.some((v) => typeof v !== "string")) {
            throw jobEditError("invalid_patch", { field });
          }
          const deps = [];
          for (const raw of value) {
            const dep = raw.trim();
            if (!dep) continue;
            if (dep === jobId) throw jobEditError("invalid_patch", { field });
            if (!deps.includes(dep)) deps.push(dep);
          }
          next.depends_on = deps;
        } else if (value !== null && typeof value !== "string") {
          throw jobEditError("invalid_patch", { field });
        } else if (field === "summary") {
          next.summary = value == null ? "" : value;
        } else {
          next[field] = value == null || value.trim() === "" ? null : value;
        }
      }

      const columns = [];
      const values = [];
      for (const [field, value] of Object.entries(next)) {
        if (field === "depends_on") {
          columns.push("depends_on_json = ?");
          values.push(JSON.stringify(value));
        } else {
          columns.push(`${field} = ?`);
          values.push(value);
        }
      }
      columns.push("updated_at = ?");
      values.push(ts, jobId);
      this.db.prepare(`UPDATE jobs SET ${columns.join(", ")} WHERE id = ?`).run(...values);

      const updated = this.getJob(jobId);
      emit("job.updated", "job", jobId, updated);
      return updated;
    }).result;
  }

  deleteQueuedJob(id) {
    const jobId = String(id == null ? "" : id).trim();
    return this.withTx((emit) => {
      const job = jobId ? this.getJob(jobId) : null;
      if (!job) throw jobEditError("job_not_found", { status: 404 });
      if (job.state !== "queued") throw jobEditError("job_not_editable", { status: 409, state: job.state });
      this.db.prepare("DELETE FROM jobs WHERE id = ?").run(jobId);
      emit("job.deleted", "job", jobId, job);
      return job;
    }).result;
  }

  listMergeQueue(runId = null) {
    return runId
      ? this.db.prepare("SELECT * FROM merge_queue WHERE run_id = ? ORDER BY id ASC").all(String(runId))
      : this.db.prepare("SELECT * FROM merge_queue ORDER BY id ASC").all();
  }

  _normalizeMergeRow(row) {
    if (!row) return row;
    return { ...row, conflict_files: safeJsonParse(row.conflict_files_json, []) };
  }

  enqueueMergeItem(options = {}) {
    return this.withTx((emit) => this._enqueueMergeItem(emit, options)).result;
  }

  _enqueueMergeItem(emit, {
    run_id,
    job_id,
    member_id,
    repo_root = "",
    branch = "",
    worktree = "",
    base_branch = "HEAD",
    source_sha = "",
    base_sha = "",
    diff_stat = "",
    verify_cmd = "",
    priority = 50,
  } = {}) {
    const rid = String(run_id ?? "").trim();
    const jid = String(job_id ?? "").trim();
    if (!rid) throw jobEditError("run_id_required", { field: "run_id" });
    if (!jid) throw jobEditError("job_id_required", { field: "job_id" });
    if (!member_id) throw jobEditError("member_id_required", { field: "member_id" });
    const repo = String(repo_root ?? "").trim();
    if (!repo) throw jobEditError("merge_repo_required", { field: "repo_root" });
    if (!/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/i.test(source_sha)) {
      throw jobEditError("merge_commit_required", { field: "source_sha" });
    }
    const prio = Number.isFinite(Number(priority)) ? Math.floor(Number(priority)) : 50;
    const ts = nowIso();
    const placeholders = MERGE_ACTIVE_STATUSES.map(() => "?").join(",");
    const existing = this.db
      .prepare(
        `SELECT * FROM merge_queue WHERE repo_root = ? AND job_id = ?
           AND status IN (${placeholders}) ORDER BY id ASC LIMIT 1`,
      )
      .get(repo, jid, ...MERGE_ACTIVE_STATUSES);
    if (existing) {
      if (existing.source_sha !== source_sha) {
        throw jobEditError("merge_already_queued_with_different_commit", { status: 409 });
      }
      return this._normalizeMergeRow(existing);
    }
    const r = this.db
      .prepare(
        `INSERT INTO merge_queue
           (run_id, job_id, member_id, repo_root, branch, worktree, base_branch,
            source_sha, base_sha, diff_stat, verify_cmd, priority, conflict_files_json,
            status, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '[]', 'queued', ?, ?)`,
      )
      .run(
        rid,
        jid,
        String(member_id),
        repo,
        String(branch ?? ""),
        String(worktree ?? ""),
        String(base_branch || "HEAD"),
        String(source_sha ?? ""),
        String(base_sha ?? ""),
        String(diff_stat ?? ""),
        String(verify_cmd ?? ""),
        prio,
        ts,
        ts,
      );
    const row = this.db.prepare("SELECT * FROM merge_queue WHERE id = ?").get(r.lastInsertRowid);
    emit("merge.queued", "merge", row.id, row);
    return this._normalizeMergeRow(row);
  }
  claimNextMergeItem(repoRoot = null) {
    const repo = repoRoot == null ? null : String(repoRoot);
    const ts = nowIso();
    return this.withTx((emit) => {
      const row =
        repo == null
          ? this.db
              .prepare("SELECT * FROM merge_queue WHERE status = 'queued' ORDER BY priority DESC, id ASC LIMIT 1")
              .get()
          : this.db
              .prepare(
                "SELECT * FROM merge_queue WHERE repo_root = ? AND status = 'queued' ORDER BY priority DESC, id ASC LIMIT 1",
              )
              .get(repo);
      if (!row) return null;
      const upd = this.db
        .prepare(
          "UPDATE merge_queue SET status = 'rebasing', started_at = ?, attempt_count = attempt_count + 1, updated_at = ? WHERE id = ? AND status = 'queued'",
        )
        .run(ts, ts, row.id);
      if (upd.changes === 0) return null;
      const claimed = this.db.prepare("SELECT * FROM merge_queue WHERE id = ?").get(row.id);
      emit("merge.rebasing", "merge", claimed.id, claimed);
      return this._normalizeMergeRow(claimed);
    }).result;
  }

  updateMergeItem(id, patch = {}) {
    const mid = Number(id);
    if (!Number.isInteger(mid)) throw jobEditError("merge_id_invalid", { status: 400, field: "id" });
    const incoming = patch && typeof patch === "object" ? patch : {};
    const sets = [];
    const binds = [];
    for (const [key, value] of Object.entries(incoming)) {
      if (key === "conflict_files") {
        sets.push("conflict_files_json = ?");
        binds.push(JSON.stringify(Array.isArray(value) ? value : []));
        continue;
      }
      if (key === "error") {
        sets.push("note = ?");
        binds.push(value == null ? "" : String(value));
        continue;
      }
      if (!MERGE_PATCH_FIELDS.has(key)) continue;
      if (key === "status" && !MERGE_STATUSES.has(String(value))) {
        throw jobEditError("invalid_merge_status", { status: 400, field: "status" });
      }
      if (key === "conflict_files_json") {
        sets.push("conflict_files_json = ?");
        binds.push(typeof value === "string" ? value : JSON.stringify(value ?? []));
        continue;
      }
      sets.push(`${key} = ?`);
      binds.push(value === undefined ? null : value);
    }
    if (sets.length === 0) {
      return this._normalizeMergeRow(this.db.prepare("SELECT * FROM merge_queue WHERE id = ?").get(mid));
    }
    sets.push("updated_at = ?");
    binds.push(nowIso(), mid);
    return this.withTx((emit) => {
      this.db.prepare(`UPDATE merge_queue SET ${sets.join(", ")} WHERE id = ?`).run(...binds);
      const row = this.db.prepare("SELECT * FROM merge_queue WHERE id = ?").get(mid);
      if (row) emit(incoming.status ? `merge.${row.status}` : "merge.updated", "merge", row.id, row);
      return this._normalizeMergeRow(row);
    }).result;
  }

  retryMergeItem(id, { source_sha } = {}) {
    const patch = {
      status: "queued",
      completed_at: null,
      verify_output: "",
      conflict_summary: "",
      conflict_files: [],
    };
    if (source_sha != null) patch.source_sha = String(source_sha);
    return this.updateMergeItem(id, patch);
  }

  cancelMergeItem(id, note = "") {
    return this.updateMergeItem(id, {
      status: "cancelled",
      note: note == null ? "" : String(note),
      completed_at: nowIso(),
    });
  }

  listMergeItems({ repoRoot = null, status = null } = {}) {
    const where = [];
    const binds = [];
    if (repoRoot != null) {
      where.push("repo_root = ?");
      binds.push(String(repoRoot));
    }
    if (status != null) {
      const statuses = (Array.isArray(status) ? status : [status]).map(String);
      if (statuses.length) {
        where.push(`status IN (${statuses.map(() => "?").join(",")})`);
        binds.push(...statuses);
      }
    }
    const sql = `SELECT * FROM merge_queue${where.length ? ` WHERE ${where.join(" AND ")}` : ""} ORDER BY priority DESC, id ASC`;
    return this.db.prepare(sql).all(...binds).map((r) => this._normalizeMergeRow(r));
  }

  failIncompleteMergeItems() {
    const ts = nowIso();
    return this.withTx((emit) => {
      const rows = this.db.prepare(`SELECT id FROM merge_queue WHERE status = 'pending'
        OR (status IN ('queued','waiting_clean_main','rebasing','verifying','merging')
          AND (repo_root = '' OR source_sha = ''))`).all();
      const fail = this.db.prepare(`UPDATE merge_queue SET status = 'failed', note = ?,
        updated_at = ?, completed_at = ? WHERE id = ? RETURNING *`);
      for (const { id } of rows) {
        const row = fail.get("merge_requires_reenqueue_with_reviewed_commit", ts, ts, id);
        emit("merge.failed", "merge", id, row);
      }
      return rows.length;
    }).result;
  }

  requeueStaleMergeItems() {
    const ts = nowIso();
    return this.withTx((emit) => {
      const stale = this.db
        .prepare("SELECT * FROM merge_queue WHERE status IN ('rebasing','verifying','merging') ORDER BY id ASC")
        .all();
      if (stale.length === 0) return 0;
      this.db
        .prepare(
          "UPDATE merge_queue SET status = 'queued', started_at = NULL, updated_at = ? WHERE status IN ('rebasing','verifying','merging')",
        )
        .run(ts);
      for (const row of stale) {
        const fresh = this.db.prepare("SELECT * FROM merge_queue WHERE id = ?").get(row.id);
        emit("merge.queued", "merge", row.id, fresh);
      }
      return stale.length;
    }).result;
  }

  // ---------------- Domain 3: Approvals & Audit ----------------

  upsertPendingApproval(item) {
    const fp = String(item.fingerprint || newId("fp"));
    const ts = nowIso();
    return this.withTx((emit) => {
      const existing = this.db.prepare("SELECT * FROM approvals WHERE fingerprint = ? AND status = 'pending'").get(fp);
      if (existing) return existing;
      const aid = item.id || newId("apr");
      const escalatedAt = item.escalated_at != null ? String(item.escalated_at) : ts;
      const timeoutSec = item.timeout_sec != null && Number.isFinite(Number(item.timeout_sec)) ? Math.floor(Number(item.timeout_sec)) : null;
      this.db
        .prepare(
          `INSERT INTO approvals (id, pane_id, window_id, member_id, source, kind, tool_name, command, target_path, summary_zh, risk, fingerprint, status, created_at, escalated_at, timeout_sec, suggestion_zh, redline_id, hard_deny, cleanup_json)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?, ?, ?, ?, ?, ?, ?)`,
        )
        .run(
          aid,
          item.pane_id != null ? Number(item.pane_id) : null,
          item.window_id != null ? Number(item.window_id) : null,
          item.member_id || null,
          item.source || "hook",
          item.kind || "command",
          item.tool_name || "Bash",
          item.command || "",
          item.target_path || "",
          item.summary_zh || "",
          item.risk || "medium",
          fp,
          ts,
          escalatedAt,
          timeoutSec,
          item.suggestion_zh || "",
          item.redline_id || "",
          item.hard_deny ? 1 : 0,
          JSON.stringify(Array.isArray(item.cleanup_targets) ? item.cleanup_targets : []),
        );
      const saved = this.db.prepare("SELECT * FROM approvals WHERE id = ?").get(aid);
      emit("approval.pending", "approval", aid, saved);
      return saved;
    }).result;
  }

  decideApproval(id, { status, decided_by = "human", reason = "" }) {
    if (!["allowed", "denied", "dismissed"].includes(status)) throw new Error(`invalid approval status: ${status}`);
    const ts = nowIso();
    return this.withTx((emit) => {
      this.db
        .prepare("UPDATE approvals SET status = ?, decided_by = ?, reason = ?, decided_at = ? WHERE id = ?")
        .run(status, decided_by, reason, ts, String(id));
      const row = this.db.prepare("SELECT * FROM approvals WHERE id = ?").get(String(id));
      if (row) {
        this.db
          .prepare("INSERT INTO audit_log (actor, action, target, decision, rule, detail, created_at) VALUES (?, 'approval', ?, ?, ?, ?, ?)")
          .run(decided_by, row.member_id || `pane:${row.pane_id}`, status, reason || decided_by, row.command || row.target_path || "", ts);
        emit("approval.decided", "approval", id, row);
      }
      return row;
    }).result;
  }

  listApprovals(status = "pending") {
    if (status === "all") {
      return this.db.prepare("SELECT * FROM approvals ORDER BY created_at DESC LIMIT 100").all();
    }
    return this.db.prepare("SELECT * FROM approvals WHERE status = ? ORDER BY created_at ASC").all(status);
  }

  // Conditional decision: only the first caller that flips a pending row wins,
  // guaranteeing manual vs. timeout never double-write (decided_by races).
  decideApprovalIfPending(id, { status, decided_by = "human", reason = "" } = {}) {
    if (!["allowed", "denied", "dismissed"].includes(status)) {
      throw new Error(`invalid approval status: ${status}`);
    }
    const ts = nowIso();
    return this.withTx((emit) => {
      const res = this.db
        .prepare("UPDATE approvals SET status = ?, decided_by = ?, reason = ?, decided_at = ? WHERE id = ? AND status = 'pending'")
        .run(status, decided_by, reason, ts, String(id));
      if (Number(res.changes) === 1) {
        const row = this.db.prepare("SELECT * FROM approvals WHERE id = ?").get(String(id));
        emit("approval.decided", "approval", id, row);
        return { ok: true, row };
      }
      return { ok: false, row: null };
    }).result;
  }

  // ---------------- Domain 3b: Session allowlist ----------------

  listSessionAllowlist(sessionId) {
    return this.db
      .prepare("SELECT * FROM session_allowlist WHERE session_id = ? ORDER BY created_at ASC, id ASC")
      .all(String(sessionId));
  }

  insertAllowlistRule(rule = {}) {
    const sessionId = String(rule.session_id ?? "").trim();
    const kind = String(rule.kind ?? "").trim();
    const pattern = String(rule.pattern ?? "").trim();
    if (!sessionId) throw new Error("rule.session_id is required");
    if (!kind) throw new Error("rule.kind is required");
    if (!pattern) throw new Error("rule.pattern is required");
    const scope = String(rule.scope ?? "project").trim() || "project";
    const ts = nowIso();
    const id = rule.id || newId("alw");
    return this.withTx((emit) => {
      this.db
        .prepare(
          `INSERT OR IGNORE INTO session_allowlist
             (id, session_id, kind, pattern, display_label, scope, created_by, source_approval_id, sample_command, hit_count, last_hit_at, created_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, NULL, ?)`,
        )
        .run(
          id,
          sessionId,
          kind,
          pattern,
          String(rule.display_label ?? pattern),
          scope,
          String(rule.created_by ?? "human"),
          rule.source_approval_id != null ? String(rule.source_approval_id) : null,
          String(rule.sample_command ?? ""),
          ts,
        );
      const row = this.db
        .prepare("SELECT * FROM session_allowlist WHERE session_id = ? AND kind = ? AND pattern = ? AND scope = ?")
        .get(sessionId, kind, pattern, scope);
      emit("approval.allowlist_updated", "allowlist", row ? row.id : id, { action: "insert", rule: row });
      return row;
    }).result;
  }

  removeAllowlistRule(id) {
    const rid = String(id ?? "").trim();
    if (!rid) return { removed: false, id: rid };
    return this.withTx((emit) => {
      const res = this.db.prepare("DELETE FROM session_allowlist WHERE id = ?").run(rid);
      const removed = Number(res.changes) > 0;
      if (removed) emit("approval.allowlist_updated", "allowlist", rid, { action: "revoke", id: rid });
      return { removed, id: rid };
    }).result;
  }

  clearSessionAllowlist(sessionId) {
    return this.withTx((emit) => {
      const res = this.db.prepare("DELETE FROM session_allowlist WHERE session_id = ?").run(String(sessionId));
      const cleared = Number(res.changes) || 0;
      emit("approval.allowlist_updated", "allowlist", String(sessionId), { action: "clear", cleared });
      return { cleared };
    }).result;
  }

  bumpAllowlistHit(id) {
    const rid = String(id ?? "").trim();
    const ts = nowIso();
    return this.withTx(() => {
      this.db.prepare("UPDATE session_allowlist SET hit_count = hit_count + 1, last_hit_at = ? WHERE id = ?").run(ts, rid);
      return this.db.prepare("SELECT * FROM session_allowlist WHERE id = ?").get(rid) || null;
    }).result;
  }

  resetAllowlistExcept(sessionId) {
    return this.withTx(() => {
      const res = this.db.prepare("DELETE FROM session_allowlist WHERE session_id != ?").run(String(sessionId));
      return { cleared: Number(res.changes) || 0 };
    }).result;
  }

  recordAudit({ actor, action, target = "", decision, rule = "", detail = "", mode = "", layer = "", risk = "", latency_ms = null, meta = null, meta_json = null }) {
    const ts = nowIso();
    const metaJson = meta_json != null ? String(meta_json) : meta != null ? JSON.stringify(meta) : "{}";
    const latency = latency_ms != null && Number.isFinite(Number(latency_ms)) ? Math.floor(Number(latency_ms)) : null;
    return this.withTx((emit) => {
      const r = this.db
        .prepare(
          `INSERT INTO audit_log (actor, action, target, decision, rule, detail, created_at, mode, layer, risk, latency_ms, meta_json)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        )
        .run(actor, action, target, decision, rule, detail, ts, mode || "", layer || "", risk || "", latency, metaJson);
      const row = this.db.prepare("SELECT * FROM audit_log WHERE id = ?").get(r.lastInsertRowid);
      emit("audit.recorded", "audit", row.id, row);
      return row;
    }).result;
  }

  listAudit(limit = 80) {
    return this.db.prepare("SELECT * FROM audit_log ORDER BY id DESC LIMIT ?").all(limit).reverse();
  }

  // ---------------- Domain 4: Memory bank ----------------

  _mapMemory(row) {
    if (!row) return null;
    return { ...row, triggers: safeJsonParse(row.triggers_json, []) };
  }

  _normalizeMemoryRole(role) {
    const raw = String(role == null ? "*" : role).trim();
    if (!raw || raw === "*") return "*";
    const normalized = raw
      .split(",")
      .map((part) => normalizeRole(part.trim()))
      .filter(Boolean)
      .join(",");
    return normalized || "*";
  }

  _memoryFingerprint({ scope, role, title, rule }) {
    const norm = (value) => String(value ?? "").trim().toLowerCase().replace(/\s+/g, " ");
    return crypto
      .createHash("sha256")
      .update([norm(scope), norm(role), norm(title), norm(rule)].join("|"))
      .digest("hex")
      .slice(0, 24);
  }

  _prepareMemoryFields(input = {}, { defaultStatus = "candidate", actor = "system" } = {}) {
    const scope = String(input.scope ?? "project").trim() || "project";
    const role = this._normalizeMemoryRole(input.role);
    const triggers = Array.isArray(input.triggers)
      ? input.triggers.map((t) => String(t).trim()).filter(Boolean)
      : [];
    const title = String(input.title ?? "").trim();
    const rule = String(input.rule ?? "").trim();
    const rationale = String(input.rationale ?? "").trim();

    if (!title) throw memoryError("memory_title_required", { field: "title" });
    if (cpLength(title) > 60) throw memoryError("memory_title_too_long", { field: "title", limit: 60 });
    if (!rule) throw memoryError("memory_rule_required", { field: "rule" });
    if (cpLength(rule) > 240) throw memoryError("memory_rule_too_long", { field: "rule", limit: 240 });
    if (cpLength(rationale) > 240) throw memoryError("memory_rationale_too_long", { field: "rationale", limit: 240 });
    if (triggers.length > 8) throw memoryError("memory_triggers_limit_exceeded", { field: "triggers", limit: 8 });

    const status = ["candidate", "active"].includes(input.status) ? input.status : defaultStatus;
    return {
      scope,
      role,
      triggers,
      title,
      rule,
      rationale,
      status,
      fingerprint: this._memoryFingerprint({ scope, role, title, rule }),
      search_tokens: tokenizeForSearch([title, rule, ...triggers].join(" ")),
      source_run: input.source_run ? String(input.source_run) : null,
      source_job: input.source_job ? String(input.source_job) : null,
      proposed_by: String(input.proposed_by || actor || "system"),
      curated_by: input.curated_by ? String(input.curated_by) : null,
      curated_at: input.curated_at ? String(input.curated_at) : null,
    };
  }

  _assertMemoryNoSecrets(fields, secrets = []) {
    const hit = detectSecrets(
      [fields.title, fields.rule, fields.rationale, ...fields.triggers].join("\n"),
      Array.isArray(secrets) ? secrets : [],
    );
    if (hit) throw memoryError("secret_detected", { pattern: hit });
  }

  _insertMemoryRow(fields, ts, id = null) {
    const memoryId = id || newId("mem");
    this.db
      .prepare(
        `INSERT INTO memories (
           id, scope, role, triggers_json, title, rule, rationale, status,
           superseded_by, hits, last_hit_at, source_run, source_job, proposed_by,
           curated_by, curated_at, fingerprint, search_tokens, created_at, updated_at
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, 0, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        memoryId,
        fields.scope,
        fields.role,
        JSON.stringify(fields.triggers || []),
        fields.title,
        fields.rule,
        fields.rationale || "",
        fields.status || "candidate",
        fields.source_run,
        fields.source_job,
        fields.proposed_by || "system",
        fields.curated_by || null,
        fields.curated_at || null,
        fields.fingerprint,
        fields.search_tokens || "",
        ts,
        ts,
      );
    return memoryId;
  }

  _findMemoryConflicts(fields) {
    const mine = new Set(String(fields.search_tokens || "").split(/\s+/).filter(Boolean));
    if (mine.size === 0) return [];
    const rows = this.db
      .prepare("SELECT id, title, search_tokens FROM memories WHERE status = 'active' AND scope = ? LIMIT 200")
      .all(fields.scope);
    const scored = [];
    for (const row of rows) {
      let overlap = 0;
      for (const token of new Set(String(row.search_tokens || "").split(/\s+/).filter(Boolean))) {
        if (mine.has(token)) overlap += 1;
      }
      if (overlap > 0) scored.push({ id: row.id, title: row.title, score: overlap });
    }
    scored.sort((a, b) => b.score - a.score || String(a.id).localeCompare(String(b.id)));
    return scored.slice(0, 3);
  }

  createMemory(input = {}, { secrets = [], actor = input?.proposed_by || "system" } = {}) {
    const fields = this._prepareMemoryFields(input, { defaultStatus: "candidate", actor });
    this._assertMemoryNoSecrets(fields, secrets);
    return this.withTx((emit) => {
      const existing = this.db
        .prepare(
          "SELECT * FROM memories WHERE fingerprint = ? AND status IN ('active','candidate') ORDER BY created_at ASC LIMIT 1",
        )
        .get(fields.fingerprint);
      if (existing) {
        return { memory: this._mapMemory(existing), deduplicated: true, potential_conflicts: [] };
      }
      if (fields.status === "candidate") {
        const count = Number(this.db.prepare("SELECT COUNT(*) AS c FROM memories WHERE status = 'candidate'").get()?.c || 0);
        if (count >= CANDIDATE_QUEUE_LIMIT) {
          throw memoryError("candidate_queue_full", { status: 429, limit: CANDIDATE_QUEUE_LIMIT });
        }
      }
      const conflicts = this._findMemoryConflicts(fields);
      const ts = nowIso();
      const memoryId = this._insertMemoryRow(fields, ts, input.id);
      const saved = this.getMemory(memoryId);
      emit("memory.created", "memory", memoryId, saved);
      return { memory: saved, deduplicated: false, potential_conflicts: conflicts };
    }).result;
  }

  listMemories({ status = null, role = null, scope = null, q = null, stale_days = null, limit = 50 } = {}) {
    const where = [];
    const params = [];
    if (status && status !== "all") {
      where.push("status = ?");
      params.push(String(status));
    }
    if (scope) {
      where.push("scope = ?");
      params.push(String(scope));
    }
    if (role) {
      const normalized = normalizeRole(role);
      if (normalized) {
        where.push("(role = '*' OR instr(',' || replace(role, ' ', '') || ',', ?) > 0)");
        params.push(`,${normalized},`);
      }
    }
    if (q) {
      const ftsQuery = buildFtsQuery(q);
      if (ftsQuery && this._ftsEnabled) {
        where.push("rowid IN (SELECT rowid FROM memories_fts WHERE memories_fts MATCH ?)");
        params.push(ftsQuery);
      } else {
        const tokens = tokenizeForSearchList(q).slice(0, 8);
        if (tokens.length > 0) {
          where.push(`(${tokens.map(() => "search_tokens LIKE ?").join(" OR ")})`);
          for (const token of tokens) params.push(`%${token}%`);
        }
      }
    }
    if (stale_days != null) {
      const days = Math.max(0, Number(stale_days) || 0);
      const cutoff = new Date(Date.now() - days * 86_400_000).toISOString();
      where.push("status = 'active' AND ((last_hit_at IS NULL AND created_at < ?) OR (last_hit_at IS NOT NULL AND last_hit_at < ?))");
      params.push(cutoff, cutoff);
    }
    const sql = `SELECT * FROM memories ${where.length ? `WHERE ${where.join(" AND ")}` : ""} ORDER BY updated_at DESC, id ASC LIMIT ?`;
    params.push(Math.min(500, Math.max(1, Number(limit) || 50)));
    return this.db.prepare(sql).all(...params).map((row) => this._mapMemory(row));
  }

  getMemory(id) {
    const row = this.db.prepare("SELECT * FROM memories WHERE id = ?").get(String(id));
    return this._mapMemory(row);
  }

  matchMemories({ role = "", queryText = "", filePaths = [], commands = [], limit = 3 } = {}) {
    const normalizedRole = normalizeRole(role || "");
    const rows = this.db.prepare("SELECT rowid AS _rowid, * FROM memories WHERE status = 'active'").all();
    const candidates = rows.map((row) => this._mapMemory(row)).filter((m) => memoryRoleMatches(m.role, normalizedRole));
    if (candidates.length === 0) return [];

    const paths = (Array.isArray(filePaths) ? filePaths : []).map((p) => String(p || "").trim()).filter(Boolean);
    const cmds = (Array.isArray(commands) ? commands : []).map((c) => String(c || "")).filter(Boolean);
    const text = [String(queryText || ""), ...cmds].filter(Boolean).join("\n");
    const queryTokens = new Set(tokenizeForSearchList(text));

    const ftsRaw = new Map();
    if (this._ftsEnabled && text) {
      const ftsQuery = buildFtsQuery(text);
      if (ftsQuery) {
        try {
          const matched = this.db
            .prepare(
              "SELECT rowid AS rid, -bm25(memories_fts, 2.0, 1.5, 1.5, 1.0) AS s FROM memories_fts WHERE memories_fts MATCH ?",
            )
            .all(ftsQuery);
          for (const row of matched) ftsRaw.set(Number(row.rid), Number(row.s) || 0);
        } catch {
          ftsRaw.clear();
        }
      }
    }

    const results = [];
    for (const memory of candidates) {
      const rid = Number(memory._rowid);
      const { pathMatches, keywordMatches } = matchTriggers(
        { filePaths: paths, text, commands: cmds },
        memory.triggers,
      );

      let ftsScore = 0;
      if (this._ftsEnabled) {
        if (ftsRaw.has(rid)) {
          const raw = ftsRaw.get(rid);
          // bm25 is idf-clamped to ~1e-6 when a term is everywhere (tiny corpora),
          // so fall back to deterministic token overlap in that degenerate range.
          if (raw > 0.05) {
            ftsScore = 6.0 * (raw / (raw + 4.0));
          } else {
            const memoryTokens = new Set(String(memory.search_tokens || "").split(/\s+/).filter(Boolean));
            let overlap = 0;
            for (const token of queryTokens) if (memoryTokens.has(token)) overlap += 1;
            ftsScore = 6.0 * (overlap / (overlap + 4.0));
          }
        }
      } else if (text) {
        const memoryTokens = new Set(String(memory.search_tokens || "").split(/\s+/).filter(Boolean));
        let overlap = 0;
        for (const token of queryTokens) if (memoryTokens.has(token)) overlap += 1;
        ftsScore = 6.0 * (overlap / (overlap + 4.0));
      }

      const pathScore = Math.min(10, pathMatches.length * 5);
      const keywordScore = Math.min(9, keywordMatches.length * 3);
      const roleAffinity = String(memory.role || "*").trim() === "*" ? 0 : 1.5;
      const hitsPrior = Math.min(0.8, Math.log1p(Number(memory.hits) || 0) * 0.2);
      const score = pathScore + keywordScore + ftsScore + roleAffinity + hitsPrior;
      if (score < 2.5) continue;

      const matched_by = [...pathMatches, ...keywordMatches];
      if (ftsScore > 0) matched_by.push("fts");
      if (roleAffinity > 0) matched_by.push(`role:${normalizedRole}`);

      const { _rowid, ...clean } = memory;
      results.push({ ...clean, score: Math.round(score * 100) / 100, matched_by });
    }

    results.sort(
      (a, b) =>
        b.score - a.score ||
        String(b.updated_at).localeCompare(String(a.updated_at)) ||
        String(a.id).localeCompare(String(b.id)),
    );
    return results.slice(0, Math.max(1, Math.min(10, Number(limit) || 3)));
  }

  recordMemoryHits(ids = []) {
    const list = [...new Set((Array.isArray(ids) ? ids : [ids]).map((id) => String(id)).filter(Boolean))];
    if (list.length === 0) return 0;
    const ts = nowIso();
    return this.withTx(() => {
      let changed = 0;
      for (const id of list) {
        const res = this.db.prepare("UPDATE memories SET hits = hits + 1, last_hit_at = ? WHERE id = ?").run(ts, id);
        changed += Number(res.changes || 0);
      }
      return changed;
    }).result;
  }

  _applyMemoryPatch(id, patch, ts, { secrets = [], curated_by = null } = {}) {
    const current = this.getMemory(id);
    if (!current) throw memoryError("memory_not_found", { status: 404 });
    const input = patch && typeof patch === "object" && !Array.isArray(patch) ? patch : {};
    if (Object.keys(input).length === 0) return current;
    const merged = {
      scope: input.scope !== undefined ? input.scope : current.scope,
      role: input.role !== undefined ? input.role : current.role,
      triggers: input.triggers !== undefined ? input.triggers : current.triggers,
      title: input.title !== undefined ? input.title : current.title,
      rule: input.rule !== undefined ? input.rule : current.rule,
      rationale: input.rationale !== undefined ? input.rationale : current.rationale,
      status: current.status,
      source_run: current.source_run,
      source_job: current.source_job,
      proposed_by: current.proposed_by,
    };
    const fields = this._prepareMemoryFields(merged, { defaultStatus: current.status, actor: current.proposed_by });
    this._assertMemoryNoSecrets(fields, secrets);
    this.db
      .prepare(
        `UPDATE memories SET scope = ?, role = ?, triggers_json = ?, title = ?, rule = ?, rationale = ?,
           fingerprint = ?, search_tokens = ?, curated_by = ?, curated_at = ?, updated_at = ?
         WHERE id = ?`,
      )
      .run(
        fields.scope,
        fields.role,
        JSON.stringify(fields.triggers),
        fields.title,
        fields.rule,
        fields.rationale,
        fields.fingerprint,
        fields.search_tokens,
        curated_by ?? current.curated_by ?? null,
        ts,
        ts,
        id,
      );
    return this.getMemory(id);
  }

  _auditMemoryCurate(actor, memory, action, reason, ts, replacement = null) {
    this.db
      .prepare(
        "INSERT INTO audit_log (actor, action, target, decision, rule, detail, created_at) VALUES (?, 'memory_curate', ?, ?, ?, ?, ?)",
      )
      .run(
        actor,
        memory.id,
        action,
        "memory_curate",
        JSON.stringify({ reason: reason || "", status: memory.status, replacement_id: replacement?.id || null }),
        ts,
      );
  }

  curateMemory(memoryId, { action, actor_id = "pm", patch = null, replacement_id = null, replacement = null, reason = "", secrets = [] } = {}) {
    const id = String(memoryId || "").trim();
    if (!id) throw memoryError("memory_id_required");
    const act = String(action || "").trim().toLowerCase();
    if (!["approve", "update", "supersede", "reject"].includes(act)) {
      throw memoryError("invalid_curate_action", { action: act });
    }
    const actor = String(actor_id || "pm").trim() || "pm";
    const extraSecrets = Array.isArray(secrets) ? secrets : [];

    return this.withTx((emit) => {
      const target = this.getMemory(id);
      if (!target) throw memoryError("memory_not_found", { status: 404 });
      const ts = nowIso();
      let updated = null;
      let replaced = null;

      if (act === "approve") {
        if (target.status !== "candidate") throw memoryError("memory_status_invalid", { status: 409, state: target.status });
        if (patch) this._applyMemoryPatch(id, patch, ts, { secrets: extraSecrets, curated_by: actor });
        this.db
          .prepare("UPDATE memories SET status = 'active', curated_by = ?, curated_at = ?, updated_at = ? WHERE id = ?")
          .run(actor, ts, ts, id);
        updated = this.getMemory(id);
      } else if (act === "update") {
        if (!["active", "candidate"].includes(target.status)) {
          throw memoryError("memory_status_invalid", { status: 409, state: target.status });
        }
        updated = this._applyMemoryPatch(id, patch, ts, { secrets: extraSecrets, curated_by: actor });
      } else if (act === "reject") {
        if (!["candidate", "active"].includes(target.status)) {
          throw memoryError("memory_status_invalid", { status: 409, state: target.status });
        }
        this.db
          .prepare("UPDATE memories SET status = 'rejected', curated_by = ?, curated_at = ?, updated_at = ? WHERE id = ?")
          .run(actor, ts, ts, id);
        updated = this.getMemory(id);
      } else {
        if (!["active", "candidate"].includes(target.status)) {
          throw memoryError("memory_status_invalid", { status: 409, state: target.status });
        }
        if (replacement_id) {
          const replacementId = String(replacement_id);
          if (replacementId === id) throw memoryError("invalid_replacement");
          const existing = this.getMemory(replacementId);
          if (!existing) throw memoryError("memory_not_found", { status: 404, field: "replacement_id" });
          if (!["candidate", "active"].includes(existing.status)) {
            throw memoryError("memory_status_invalid", { status: 409, state: existing.status });
          }
          if (patch) this._applyMemoryPatch(replacementId, patch, ts, { secrets: extraSecrets, curated_by: actor });
          this.db
            .prepare("UPDATE memories SET status = 'active', superseded_by = NULL, curated_by = ?, curated_at = ?, updated_at = ? WHERE id = ?")
            .run(actor, ts, ts, replacementId);
          replaced = this.getMemory(replacementId);
        } else if (replacement && typeof replacement === "object") {
          const fields = this._prepareMemoryFields(
            { ...replacement, status: "active", proposed_by: replacement.proposed_by || actor },
            { defaultStatus: "active", actor },
          );
          this._assertMemoryNoSecrets(fields, extraSecrets);
          const newMemoryId = this._insertMemoryRow(
            { ...fields, curated_by: actor, curated_at: ts },
            ts,
            replacement.id,
          );
          replaced = this.getMemory(newMemoryId);
        } else {
          throw memoryError("replacement_required");
        }
        this.db
          .prepare("UPDATE memories SET status = 'superseded', superseded_by = ?, curated_by = ?, curated_at = ?, updated_at = ? WHERE id = ?")
          .run(replaced.id, actor, ts, ts, id);
        updated = this.getMemory(id);
      }

      this._auditMemoryCurate(actor, updated || target, act, reason, ts, replaced);
      emit("memory.curated", "memory", id, { action: act, memory: updated, replacement: replaced });
      return { memory: updated, replacement: replaced };
    }).result;
  }

  // First effective distillation of a terminal run emits run.distilled once per round.
  markRunDistilled(runId) {
    const id = String(runId || "").trim();
    if (!id) throw memoryError("run_id_required");
    return this.withTx((emit) => {
      const run = this.getRun(id);
      if (!run) throw memoryError("run_not_found", { status: 404 });
      if (!TERMINAL_RUN_STATES.has(String(run.state || ""))) throw memoryError("run_not_terminal", { status: 409 });
      if (run.distilled_at) return run;
      const ts = nowIso();
      this.db.prepare("UPDATE runs SET distilled_at = ?, updated_at = ? WHERE id = ? AND distilled_at IS NULL").run(ts, ts, id);
      const saved = this.getRun(id);
      emit("run.distilled", "run", id, saved);
      return saved;
    }).result;
  }

  // ---------------- P26: Recovery engine (native self-heal) ----------------

  insertRecoveryEvent(evt = {}) {
    const id = String(evt.id || newId("rec"));
    const row = {
      id,
      job_id: String(evt.job_id ?? evt.jobId ?? ""),
      run_id: evt.run_id ?? evt.runId ?? null,
      member_id: String(evt.member_id ?? evt.memberId ?? ""),
      pane_id: evt.pane_id == null && evt.paneId == null ? null : Number(evt.pane_id ?? evt.paneId),
      category: String(evt.category ?? "system"),
      rule_id: String(evt.rule_id ?? evt.ruleId ?? ""),
      action: String(evt.action ?? "ignore"),
      attempt: Number(evt.attempt ?? 0) || 0,
      max_attempts: Number(evt.max_attempts ?? evt.maxAttempts ?? 3) || 3,
      backoff_sec: Number(evt.backoff_sec ?? evt.backoffSec ?? 0) || 0,
      tail_hash: String(evt.tail_hash ?? evt.tailHash ?? ""),
      tail_snippet: String(evt.tail_snippet ?? evt.tailSnippet ?? "").slice(0, 600),
      detail: String(evt.detail ?? ""),
      created_at: evt.created_at ?? evt.createdAt ?? nowIso(),
    };
    this.db
      .prepare(
        `INSERT INTO recovery_events
           (id, job_id, run_id, member_id, pane_id, category, rule_id, action, attempt, max_attempts,
            backoff_sec, tail_hash, tail_snippet, detail, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        row.id, row.job_id, row.run_id, row.member_id, row.pane_id, row.category, row.rule_id, row.action,
        row.attempt, row.max_attempts, row.backoff_sec, row.tail_hash, row.tail_snippet, row.detail, row.created_at,
      );
    return { ...this.db.prepare("SELECT * FROM recovery_events WHERE id = ?").get(id) };
  }

  listRecoveryEvents({ limit = 50, jobId, memberId, category } = {}) {
    const clauses = [];
    const params = [];
    if (jobId != null && String(jobId).trim()) {
      clauses.push("job_id = ?");
      params.push(String(jobId));
    }
    if (memberId != null && String(memberId).trim()) {
      clauses.push("member_id = ?");
      params.push(String(memberId));
    }
    if (category != null && String(category).trim()) {
      clauses.push("category = ?");
      params.push(String(category));
    }
    const where = clauses.length ? `WHERE ${clauses.join(" AND ")}` : "";
    const lim = Math.min(1000, Math.max(1, Number(limit) || 50));
    const rows = this.db
      .prepare(`SELECT * FROM recovery_events ${where} ORDER BY created_at DESC, id DESC LIMIT ?`)
      .all(...params, lim);
    return rows.map((r) => ({ ...r }));
  }

  getRecoveryState(jobId, memberId) {
    const row = this.db
      .prepare("SELECT * FROM recovery_state WHERE job_id = ? AND member_id = ?")
      .get(String(jobId), String(memberId));
    return row ? { ...row } : null;
  }

  upsertRecoveryState(patch = {}) {
    const jobId = String(patch.job_id ?? patch.jobId ?? "").trim();
    const memberId = String(patch.member_id ?? patch.memberId ?? "").trim();
    if (!jobId || !memberId) throw dbError("recovery_target_required");
    const existing = this.getRecoveryState(jobId, memberId);
    const pick = (camel, snake, fallback) => {
      const value = patch[snake] !== undefined ? patch[snake] : patch[camel];
      if (value !== undefined) return value;
      return existing ? existing[snake] : fallback;
    };
    const ts = nowIso();
    const next = {
      job_id: jobId,
      member_id: memberId,
      state: String(pick("state", "state", "normal")),
      attempts: Number(pick("attempts", "attempts", 0)) || 0,
      consecutive_same_tail: Number(pick("consecutiveSameTail", "consecutive_same_tail", 0)) || 0,
      last_tail_hash: String(pick("lastTailHash", "last_tail_hash", "")),
      last_category: String(pick("lastCategory", "last_category", "")),
      last_rule_id: String(pick("lastRuleId", "last_rule_id", "")),
      cooldown_until: pick("cooldownUntil", "cooldown_until", null) ?? null,
      tripped_at: pick("trippedAt", "tripped_at", null) ?? null,
      tripped_reason: String(pick("trippedReason", "tripped_reason", "")),
      reset_at: pick("resetAt", "reset_at", null) ?? null,
      updated_at: ts,
    };
    this.db
      .prepare(
        `INSERT INTO recovery_state
           (job_id, member_id, state, attempts, consecutive_same_tail, last_tail_hash, last_category,
            last_rule_id, cooldown_until, tripped_at, tripped_reason, reset_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(job_id, member_id) DO UPDATE SET
           state=excluded.state, attempts=excluded.attempts,
           consecutive_same_tail=excluded.consecutive_same_tail, last_tail_hash=excluded.last_tail_hash,
           last_category=excluded.last_category, last_rule_id=excluded.last_rule_id,
           cooldown_until=excluded.cooldown_until, tripped_at=excluded.tripped_at,
           tripped_reason=excluded.tripped_reason, reset_at=excluded.reset_at, updated_at=excluded.updated_at`,
      )
      .run(
        next.job_id, next.member_id, next.state, next.attempts, next.consecutive_same_tail,
        next.last_tail_hash, next.last_category, next.last_rule_id, next.cooldown_until,
        next.tripped_at, next.tripped_reason, next.reset_at, next.updated_at,
      );
    return this.getRecoveryState(jobId, memberId);
  }

  listRecoveryState({ state } = {}) {
    const st = String(state ?? "").trim();
    const rows =
      !st || st === "all"
        ? this.db.prepare("SELECT * FROM recovery_state ORDER BY updated_at DESC").all()
        : this.db.prepare("SELECT * FROM recovery_state WHERE state = ? ORDER BY updated_at DESC").all(st);
    return rows.map((r) => ({ ...r }));
  }

  resetRecoveryState({ jobId, memberId, all = false, resumeNow = false } = {}) {
    // `resumeNow` is a daemon-level re-queue hint; the data layer only resets the breaker.
    const ts = nowIso();
    const clauses = [];
    const params = [];
    if (!all) {
      if (jobId != null && String(jobId).trim()) {
        clauses.push("job_id = ?");
        params.push(String(jobId));
      }
      if (memberId != null && String(memberId).trim()) {
        clauses.push("member_id = ?");
        params.push(String(memberId));
      }
      if (clauses.length === 0) throw dbError("reset_target_required");
    }
    const where = clauses.length ? ` WHERE ${clauses.join(" AND ")}` : "";
    const sql = `UPDATE recovery_state
       SET state = 'normal', attempts = 0, consecutive_same_tail = 0, reset_at = ?, updated_at = ?${where}`;
    return Number(this.db.prepare(sql).run(ts, ts, ...params).changes || 0);
  }

  clearRecoveryForJob(jobId) {
    const id = String(jobId ?? "").trim();
    if (!id) return 0;
    return Number(this.db.prepare("DELETE FROM recovery_state WHERE job_id = ?").run(id).changes || 0);
  }

  getRecoverySummary({ enabled = true } = {}) {
    const counts = this.db.prepare("SELECT state, COUNT(*) AS c FROM recovery_state GROUP BY state").all();
    let circuit_open_count = 0;
    let active_cooldown_count = 0;
    for (const row of counts) {
      if (row.state === "circuit_open") circuit_open_count = Number(row.c) || 0;
      else if (row.state === "cooldown") active_cooldown_count = Number(row.c) || 0;
    }
    const since = new Date(Date.now() - 86_400_000).toISOString();
    const recent = this.db
      .prepare("SELECT COUNT(*) AS c FROM recovery_events WHERE created_at >= ?")
      .get(since);
    const tripped = this.db
      .prepare(
        `SELECT job_id, member_id, last_category AS category, last_rule_id AS rule_id,
                tripped_reason, tripped_at
           FROM recovery_state WHERE state = 'circuit_open'
          ORDER BY tripped_at DESC LIMIT 10`,
      )
      .all()
      .map((r) => ({ ...r }));
    return {
      enabled: Boolean(enabled),
      circuit_open_count,
      active_cooldown_count,
      recent_24h_count: Number(recent?.c || 0),
      tripped,
    };
  }

  // ---------------- P26: Companion scripts (.agent-bus/scripts) ----------------

  upsertScript(script = {}) {
    const id = String(script.id ?? "").trim();
    if (!id) throw dbError("script_id_required");
    const existing = this.getScript(id);
    const str = (value, fallback) => (value === undefined ? fallback : String(value));
    const intOr = (value, fallback) => {
      if (value === undefined) return fallback;
      const num = Number(value);
      return Number.isFinite(num) ? Math.trunc(num) : fallback;
    };
    const boolInt = (value, fallback) => (value === undefined ? fallback : value ? 1 : 0);
    const nullable = (value, fallback) => (value === undefined ? fallback : value);
    const json = (value, fallback) => {
      if (value === undefined) return JSON.stringify(fallback);
      return typeof value === "string" ? value : JSON.stringify(value ?? fallback);
    };
    const ts = nowIso();
    const next = {
      id,
      name: str(script.name, existing?.name ?? id),
      description: str(script.description, existing?.description ?? ""),
      entry: str(script.entry, existing?.entry ?? ""),
      runtime: str(script.runtime, existing?.runtime ?? "auto"),
      mode: str(script.mode, existing?.mode ?? "daemon"),
      args_json: json(script.args !== undefined ? script.args : existing?.args, []),
      env_json: json(script.env !== undefined ? script.env : existing?.env, {}),
      enabled: boolInt(script.enabled, existing ? (existing.enabled ? 1 : 0) : 1),
      auto_start: boolInt(script.auto_start ?? script.autoStart, existing ? (existing.auto_start ? 1 : 0) : 0),
      interval_sec: intOr(script.interval_sec ?? script.intervalSec, existing?.interval_sec ?? 60),
      timeout_sec: intOr(script.timeout_sec ?? script.timeoutSec, existing?.timeout_sec ?? 0),
      restart_policy: str(script.restart_policy ?? script.restartPolicy, existing?.restart_policy ?? "on-failure"),
      backoff_json: json(script.backoff_sec ?? script.backoffSec ?? existing?.backoff_sec, [5, 15, 30, 60]),
      cooldown_sec: intOr(script.cooldown_sec ?? script.cooldownSec, existing?.cooldown_sec ?? 15),
      max_restarts: intOr(script.max_restarts ?? script.maxRestarts, existing?.max_restarts ?? 5),
      max_triggers: intOr(script.max_triggers ?? script.maxTriggers, existing?.max_triggers ?? 20),
      template_id: nullable(script.template_id ?? script.templateId, existing?.template_id ?? null),
      status: str(script.status, existing?.status ?? "stopped"),
      pid: nullable(script.pid, existing?.pid ?? null),
      current_run_id: nullable(script.current_run_id ?? script.currentRunId, existing?.current_run_id ?? null),
      trigger_count: intOr(script.trigger_count ?? script.triggerCount, existing?.trigger_count ?? 0),
      consecutive_failures: intOr(script.consecutive_failures ?? script.consecutiveFailures, existing?.consecutive_failures ?? 0),
      circuit_open: boolInt(script.circuit_open ?? script.circuitOpen, existing ? (existing.circuit_open ? 1 : 0) : 0),
      last_exit_code: nullable(script.last_exit_code ?? script.lastExitCode, existing?.last_exit_code ?? null),
      last_error: str(script.last_error ?? script.lastError, existing?.last_error ?? ""),
      last_started_at: nullable(script.last_started_at ?? script.lastStartedAt, existing?.last_started_at ?? null),
      last_stopped_at: nullable(script.last_stopped_at ?? script.lastStoppedAt, existing?.last_stopped_at ?? null),
      last_trigger_at: nullable(script.last_trigger_at ?? script.lastTriggerAt, existing?.last_trigger_at ?? null),
      created_at: existing?.created_at ?? str(script.created_at ?? script.createdAt, ts),
      updated_at: ts,
    };
    this.db
      .prepare(
        `INSERT INTO scripts
           (id, name, description, entry, runtime, mode, args_json, env_json, enabled, auto_start,
            interval_sec, timeout_sec, restart_policy, backoff_json, cooldown_sec, max_restarts,
            max_triggers, template_id, status, pid, current_run_id, trigger_count, consecutive_failures,
            circuit_open, last_exit_code, last_error, last_started_at, last_stopped_at, last_trigger_at,
            created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
           name=excluded.name, description=excluded.description, entry=excluded.entry,
           runtime=excluded.runtime, mode=excluded.mode, args_json=excluded.args_json,
           env_json=excluded.env_json, enabled=excluded.enabled, auto_start=excluded.auto_start,
           interval_sec=excluded.interval_sec, timeout_sec=excluded.timeout_sec,
           restart_policy=excluded.restart_policy, backoff_json=excluded.backoff_json,
           cooldown_sec=excluded.cooldown_sec, max_restarts=excluded.max_restarts,
           max_triggers=excluded.max_triggers, template_id=excluded.template_id,
           status=excluded.status, pid=excluded.pid, current_run_id=excluded.current_run_id,
           trigger_count=excluded.trigger_count, consecutive_failures=excluded.consecutive_failures,
           circuit_open=excluded.circuit_open, last_exit_code=excluded.last_exit_code,
           last_error=excluded.last_error, last_started_at=excluded.last_started_at,
           last_stopped_at=excluded.last_stopped_at, last_trigger_at=excluded.last_trigger_at,
           updated_at=excluded.updated_at`,
      )
      .run(
        next.id, next.name, next.description, next.entry, next.runtime, next.mode, next.args_json,
        next.env_json, next.enabled, next.auto_start, next.interval_sec, next.timeout_sec,
        next.restart_policy, next.backoff_json, next.cooldown_sec, next.max_restarts, next.max_triggers,
        next.template_id, next.status, next.pid, next.current_run_id, next.trigger_count,
        next.consecutive_failures, next.circuit_open, next.last_exit_code, next.last_error,
        next.last_started_at, next.last_stopped_at, next.last_trigger_at, next.created_at, next.updated_at,
      );
    return this.getScript(id);
  }

  _mapScriptRow(row) {
    return {
      ...row,
      args: safeJsonParse(row.args_json, []),
      env: safeJsonParse(row.env_json, {}),
      backoff_sec: safeJsonParse(row.backoff_json, [5, 15, 30, 60]),
      enabled: Boolean(row.enabled),
      auto_start: Boolean(row.auto_start),
      circuit_open: Boolean(row.circuit_open),
    };
  }

  getScript(id) {
    const row = this.db.prepare("SELECT * FROM scripts WHERE id = ?").get(String(id));
    return row ? this._mapScriptRow(row) : null;
  }

  listScripts() {
    return this.db
      .prepare("SELECT * FROM scripts ORDER BY created_at ASC, id ASC")
      .all()
      .map((row) => this._mapScriptRow(row));
  }

  deleteScript(id) {
    const sid = String(id ?? "").trim();
    if (!sid) return false;
    return Number(this.db.prepare("DELETE FROM scripts WHERE id = ?").run(sid).changes || 0) > 0;
  }

  bumpScriptTrigger(id) {
    const sid = String(id ?? "").trim();
    const ts = nowIso();
    const res = this.db
      .prepare("UPDATE scripts SET trigger_count = trigger_count + 1, last_trigger_at = ?, updated_at = ? WHERE id = ?")
      .run(ts, ts, sid);
    return Number(res.changes || 0) > 0 ? this.getScript(sid) : null;
  }

  insertScriptRun(run = {}) {
    const id = String(run.id || newId("srun"));
    const row = {
      id,
      script_id: String(run.script_id ?? run.scriptId ?? ""),
      pid: run.pid == null ? null : Number(run.pid),
      pgid: run.pgid == null ? null : Number(run.pgid),
      exe_hint: String(run.exe_hint ?? run.exeHint ?? ""),
      status: String(run.status ?? "running"),
      trigger_count: Number(run.trigger_count ?? run.triggerCount ?? 0) || 0,
      exit_code: run.exit_code ?? run.exitCode ?? null,
      signal: run.signal ?? null,
      error: String(run.error ?? ""),
      started_at: run.started_at ?? run.startedAt ?? nowIso(),
      stopped_at: run.stopped_at ?? run.stoppedAt ?? null,
    };
    this.db
      .prepare(
        `INSERT INTO script_runs
           (id, script_id, pid, pgid, exe_hint, status, trigger_count, exit_code, signal, error,
            started_at, stopped_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        row.id, row.script_id, row.pid, row.pgid, row.exe_hint, row.status, row.trigger_count,
        row.exit_code, row.signal, row.error, row.started_at, row.stopped_at,
      );
    return this.getScriptRun(id);
  }

  getScriptRun(id) {
    const row = this.db.prepare("SELECT * FROM script_runs WHERE id = ?").get(String(id));
    return row ? { ...row } : null;
  }

  updateScriptRun(id, patch = {}) {
    const rid = String(id ?? "").trim();
    const aliases = {
      exeHint: "exe_hint",
      triggerCount: "trigger_count",
      exitCode: "exit_code",
      startedAt: "started_at",
      stoppedAt: "stopped_at",
    };
    const allowed = new Set([
      "pid", "pgid", "exe_hint", "status", "trigger_count", "exit_code", "signal", "error",
      "started_at", "stopped_at",
    ]);
    const sets = [];
    const params = [];
    for (const [key, value] of Object.entries(patch)) {
      const col = aliases[key] || key;
      if (!allowed.has(col)) continue;
      sets.push(`${col} = ?`);
      params.push(value === undefined ? null : value);
    }
    if (sets.length === 0) return this.getScriptRun(rid);
    this.db.prepare(`UPDATE script_runs SET ${sets.join(", ")} WHERE id = ?`).run(...params, rid);
    return this.getScriptRun(rid);
  }

  listScriptRuns(scriptId, { limit = 20 } = {}) {
    const lim = Math.min(200, Math.max(1, Number(limit) || 20));
    return this.db
      .prepare("SELECT * FROM script_runs WHERE script_id = ? ORDER BY started_at DESC, id DESC LIMIT ?")
      .all(String(scriptId), lim)
      .map((r) => ({ ...r }));
  }

  listRunningScriptRuns() {
    return this.db
      .prepare("SELECT * FROM script_runs WHERE status = 'running' ORDER BY started_at ASC")
      .all()
      .map((r) => ({ ...r }));
  }

  listStaleScriptRuns(olderThanDays = 1) {
    const days = Number.isFinite(Number(olderThanDays)) ? Math.max(0, Number(olderThanDays)) : 1;
    const cutoff = new Date(Date.now() - days * 86_400_000).toISOString();
    return this.db
      .prepare("SELECT * FROM script_runs WHERE status = 'running' AND started_at < ? ORDER BY started_at ASC")
      .all(cutoff)
      .map((r) => ({ ...r }));
  }

  getScriptsSummary() {
    const rows = this.db.prepare("SELECT * FROM scripts ORDER BY created_at ASC, id ASC").all();
    let running = 0;
    let circuit_open = 0;
    let stopped = 0;
    const items = rows.map((row) => {
      if (row.status === "running") running += 1;
      if (row.circuit_open) circuit_open += 1;
      if (row.status === "stopped") stopped += 1;
      return {
        id: row.id,
        name: row.name,
        entry: row.entry,
        mode: row.mode,
        status: row.status,
        circuit_open: Boolean(row.circuit_open),
        enabled: Boolean(row.enabled),
        trigger_count: Number(row.trigger_count) || 0,
        pid: row.pid ?? null,
        last_error: row.last_error || "",
      };
    });
    return { total: rows.length, running, circuit_open, stopped, items };
  }

  pruneHistory(options = {}) {
    const read = (key, fallback) => {
      const raw = options[key] ?? options[key.replace(/[A-Z]/g, (ch) => `_${ch.toLowerCase()}`)];
      const num = Number(raw);
      return Number.isFinite(num) && num >= 0 ? Math.floor(num) : fallback;
    };
    const eventDays = read("eventDays", 30);
    const eventMinRows = read("eventMinRows", 5000);
    const auditDays = read("auditDays", 30);
    const auditMinRows = read("auditMinRows", 2000);
    const messageDays = read("messageDays", 30);
    const messageMinRows = read("messageMinRows", 1000);
    const memoryDays = read("memoryDays", 90);
    const recoveryEventDays = read("recoveryEventDays", 30);
    const recoveryEventMinRows = read("recoveryEventMinRows", 1000);
    const scriptRunDays = read("scriptRunDays", 30);
    const scriptRunMinRows = read("scriptRunMinRows", 500);
    const cutoff = (days) => new Date(Date.now() - days * 86_400_000).toISOString();

    const pruned = this.withTx(() => {
      const del = (sql, params) => Number(this.db.prepare(sql).run(...params).changes || 0);
      const events = del(
        "DELETE FROM events WHERE kind <> 'team.activity' AND created_at < ? AND seq NOT IN (SELECT seq FROM events WHERE kind <> 'team.activity' ORDER BY seq DESC LIMIT ?)",
        [cutoff(eventDays), eventMinRows],
      );
      const audit_log = del(
        "DELETE FROM audit_log WHERE created_at < ? AND id NOT IN (SELECT id FROM audit_log ORDER BY id DESC LIMIT ?)",
        [cutoff(auditDays), auditMinRows],
      );
      const messages = del(
        `DELETE FROM messages WHERE status = 'acked' AND created_at < ?
           AND id NOT IN (SELECT id FROM messages WHERE status = 'acked' ORDER BY created_at DESC LIMIT ?)
           AND NOT EXISTS (SELECT 1 FROM joint_reviews j
             WHERE j.message_id = messages.id AND j.state IN ('awaiting_review', 'changes_requested', 'ready'))`,
        [cutoff(messageDays), messageMinRows],
      );
      const memories = del("DELETE FROM memories WHERE status IN ('rejected','superseded') AND updated_at < ?", [
        cutoff(memoryDays),
      ]);
      const recovery_events = del(
        `DELETE FROM recovery_events WHERE created_at < ?
           AND id NOT IN (SELECT id FROM recovery_events ORDER BY created_at DESC LIMIT ?)`,
        [cutoff(recoveryEventDays), recoveryEventMinRows],
      );
      const script_runs = del(
        `DELETE FROM script_runs WHERE status != 'running' AND COALESCE(stopped_at, started_at) < ?
           AND id NOT IN (SELECT id FROM script_runs ORDER BY COALESCE(stopped_at, started_at) DESC LIMIT ?)`,
        [cutoff(scriptRunDays), scriptRunMinRows],
      );
      return { events, audit_log, messages, memories, recovery_events, script_runs };
    }).result;

    let wal_checkpointed = false;
    try {
      this.db.prepare("PRAGMA wal_checkpoint(TRUNCATE)").get();
      wal_checkpointed = true;
    } catch {
      wal_checkpointed = false;
    }
    try {
      this.db.prepare("PRAGMA optimize").get();
    } catch {}
    return { ...pruned, wal_checkpointed };
  }

  // Attachment GC entry: every attachment string referenced by a stored
  // message (including revoked messages, whose files stay readable). This is
  // the single read-only reference source for `gc.mjs`; no attachment file is
  // ever collected without consulting it.
  listAttachmentPaths() {
    const rows = this.db
      .prepare("SELECT attachments_json FROM messages WHERE attachments_json IS NOT NULL AND attachments_json != '[]'")
      .all();
    const paths = [];
    for (const row of rows) {
      const list = safeJsonParse(row.attachments_json, []);
      if (!Array.isArray(list)) continue;
      for (const item of list) {
        if (typeof item === "string" && item.trim()) paths.push(item.trim());
      }
    }
    return paths;
  }

  memoryStats() {
    const counts = { active: 0, candidate: 0, superseded: 0, rejected: 0 };
    let total_hits = 0;
    for (const row of this.db
      .prepare("SELECT status, COUNT(*) AS c, COALESCE(SUM(hits), 0) AS h FROM memories GROUP BY status")
      .all()) {
      if (Object.prototype.hasOwnProperty.call(counts, row.status)) counts[row.status] = Number(row.c) || 0;
      total_hits += Number(row.h) || 0;
    }
    let skeleton_exists = false;
    let skeleton_lines = 0;
    if (this.dbPath && this.dbPath !== ":memory:") {
      const busDir = path.dirname(path.dirname(path.resolve(this.dbPath)));
      const skeleton = readSkeleton(busDir);
      skeleton_exists = skeleton.exists;
      skeleton_lines = skeleton.line_count;
    }
    return {
      skeleton_exists,
      skeleton_lines,
      max_lines: MAX_SKELETON_LINES,
      ...counts,
      total_hits,
    };
  }

  snapshot(runId = null, viewer = "human") {
    return {
      seq: this.latestSeq(),
      members: this.listMembers(),
      threads: this.listThreads(30, viewer),
      recent_messages: this.listRecentMessages(40, viewer),
      pending_held: this.heldSummary(),
      runs: this.listRuns(50),
      jobs: this.listJobs(runId),
      merge_queue: this.listMergeQueue(runId),
      pending_approvals: this.listApprovals("pending"),
      recent_audit: this.listAudit(40),
      memory_stats: this.memoryStats(),
      recovery_summary: this.getRecoverySummary(),
      scripts_summary: this.getScriptsSummary(),
    };
  }
}
