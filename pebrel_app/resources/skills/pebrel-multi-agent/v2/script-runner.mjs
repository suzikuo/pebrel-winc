#!/usr/bin/env node
// P26-3 companion script supervisor (.agent-bus/scripts).
// Zero external dependencies and zero daemon coupling: the supervisor receives
// its store, event sink and process primitives through the constructor so it can
// be unit tested with fakes and wired into orch-daemon later (Wave 2).
// Fail-closed path fencing: every spawned entry is name-checked, lstat-checked
// (no symlinks) and realpath-fenced inside <busDir>/scripts.

import fs from "node:fs";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import { getTemplate } from "./script-templates.mjs";

export const EVENT_PREFIX = "@@ORCH_EVENT@@";
export const SCRIPT_ID_RE = /^[a-z0-9][a-z0-9_-]{0,39}$/;
export const ENTRY_EXTS = Object.freeze([".mjs", ".js", ".ps1", ".sh"]);
export const DEFAULT_BACKOFF_SEC = Object.freeze([5, 15, 30, 60]);
export const STABLE_WINDOW_MS = 60_000;
export const LOG_FILE_MAX_BYTES = 2 * 1024 * 1024;
export const LOG_MAX_ROTATIONS = 2;
export const RING_MAX_LINES = 500;
export const RING_MAX_BYTES = 128 * 1024;
export const TRIGGER_WINDOW_MS = 60 * 60 * 1000;
export const DEFAULT_MANIFEST_SCHEMA = 1;
export const FORBIDDEN_ENV_KEYS = Object.freeze(["PATH", "COMSPEC", "NODE_OPTIONS", "LD_PRELOAD"]);
const FORBIDDEN_ENV_SET = new Set(FORBIDDEN_ENV_KEYS);
const MAX_LINE_CHARS = 16 * 1024;
const RUNTIMES = new Set(["auto", "node", "powershell", "bash"]);
const MODES = new Set(["daemon", "interval"]);
const RESTART_POLICIES = new Set(["never", "on-failure", "always"]);

// Aligned with db.mjs AUDIT_SECRET_MASKS; dynamic tokens are appended per call.
const SECRET_MASKS = [
  [/Bearer\s+[A-Za-z0-9._-]{20,}/g, "Bearer [REDACTED]"],
  [/\b(?:sk-[A-Za-z0-9]{20,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16})\b/g, "[REDACTED]"],
  [/-----BEGIN [A-Z ]+ PRIVATE KEY-----/g, "[REDACTED]"],
];

function scriptError(code, { status = 400, ...extra } = {}) {
  return Object.assign(new Error(code), { code, status }, extra);
}

function isWin(platform) {
  return platform === "win32";
}

function normPath(value) {
  return String(value).replace(/\\/g, "/");
}

function isWithin(parent, child) {
  const base = normPath(path.resolve(parent)).replace(/\/+$/, "").toLowerCase();
  const target = normPath(path.resolve(child)).toLowerCase();
  return target === base || target.startsWith(base + "/");
}

function intInRange(value, min, max, fallback) {
  if (value === undefined || value === null || value === "") return fallback;
  const num = Number(value);
  if (!Number.isFinite(num)) return fallback;
  const int = Math.trunc(num);
  return int >= min && int <= max ? int : fallback;
}

function asBoolean(value, fallback) {
  return typeof value === "boolean" ? value : fallback;
}

// ---------------- secret redaction (db.mjs parity + dynamic tokens) ----------------

export function redactLine(line, secrets = []) {
  let out = String(line ?? "");
  for (const [re, replacement] of SECRET_MASKS) out = out.replace(re, replacement);
  for (const secret of secrets) {
    const value = typeof secret === "string" ? secret.trim() : "";
    if (value.length < 8) continue;
    if (out.includes(value)) out = out.split(value).join("[REDACTED]");
  }
  return out;
}

// ---------------- @@ORCH_EVENT@@ line protocol ----------------

export function parseOrchEventLine(line) {
  const raw = String(line ?? "");
  const idx = raw.indexOf(EVENT_PREFIX);
  if (idx < 0) return null;
  const jsonText = raw.slice(idx + EVENT_PREFIX.length).trim();
  if (!jsonText) return { ok: false, error: "empty_payload" };
  let payload;
  try {
    payload = JSON.parse(jsonText);
  } catch {
    return { ok: false, error: "invalid_json" };
  }
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) {
    return { ok: false, error: "payload_not_object" };
  }
  if (payload.type !== undefined && payload.type !== "trigger") {
    return { ok: false, error: "unsupported_type" };
  }
  return { ok: true, payload };
}

// ---------------- interpreter resolution (spec §4.2) ----------------

function defaultExists(target) {
  try {
    return fs.existsSync(target);
  } catch {
    return false;
  }
}

function pathDirs(env, platform) {
  const raw = env.PATH ?? env.Path ?? env.path ?? "";
  const delim = isWin(platform) ? ";" : ":";
  return String(raw)
    .split(delim)
    .map((dir) => dir.replace(/^"|"$/g, "").trim())
    .filter(Boolean);
}

function isSystem32Bash(target) {
  return /[\\/]windows[\\/]system32[\\/]bash(\.exe)?$/i.test(String(target));
}

function which(name, { platform, env, exists }) {
  const exts = isWin(platform)
    ? name.toLowerCase().endsWith(".exe")
      ? [""]
      : ["", ".exe"]
    : [""];
  for (const dir of pathDirs(env, platform)) {
    for (const ext of exts) {
      const candidate = path.join(dir, name + ext);
      if (exists(candidate)) return candidate;
    }
  }
  return null;
}

function runtimeForExt(ext) {
  if (ext === ".mjs" || ext === ".js") return "node";
  if (ext === ".ps1") return "powershell";
  if (ext === ".sh") return "bash";
  return null;
}

export function resolveInterpreter(entry, runtime = "auto", options = {}) {
  const platform = options.platform || process.platform;
  const env = options.env || process.env;
  const exists = typeof options.existsFn === "function" ? options.existsFn : defaultExists;
  const ext = path.extname(String(entry)).toLowerCase();
  const kind = runtime && runtime !== "auto" ? runtime : runtimeForExt(ext);
  if (!kind) throw scriptError("unsupported_entry", { entry });
  if (runtime !== "auto" && runtimeForExt(ext) && runtime !== runtimeForExt(ext)) {
    throw scriptError("runtime_mismatch", { entry, runtime, expected: runtimeForExt(ext) });
  }

  if (kind === "node") {
    return {
      kind,
      exe: process.execPath,
      prefixArgs: ["--disable-warning=ExperimentalWarning"],
    };
  }

  if (kind === "powershell") {
    const pwsh = which("pwsh", { platform, env, exists });
    if (pwsh) {
      const prefixArgs = isWin(platform)
        ? ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]
        : ["-NoProfile", "-NonInteractive", "-File"];
      return { kind, exe: pwsh, prefixArgs };
    }
    if (isWin(platform)) {
      const powershell = which("powershell", { platform, env, exists });
      if (powershell) {
        return {
          kind,
          exe: powershell,
          prefixArgs: ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"],
        };
      }
    }
    throw scriptError("powershell_not_found", { entry });
  }

  if (kind === "bash") {
    if (isWin(platform)) {
      const candidates = [];
      for (const base of [env.ProgramFiles, env["ProgramFiles(x86)"], env.LOCALAPPDATA && path.join(env.LOCALAPPDATA, "Programs")]) {
        if (base) candidates.push(path.join(base, "Git", "bin", "bash.exe"));
      }
      for (const candidate of candidates) {
        if (exists(candidate) && !isSystem32Bash(candidate)) {
          return { kind, exe: candidate, prefixArgs: [] };
        }
      }
      for (const dir of pathDirs(env, platform)) {
        const candidate = path.join(dir, "bash.exe");
        if (exists(candidate) && !isSystem32Bash(candidate)) {
          return { kind, exe: candidate, prefixArgs: [] };
        }
      }
      throw scriptError("bash_not_found", { entry });
    }
    for (const candidate of ["/bin/bash", "/bin/sh"]) {
      if (exists(candidate)) return { kind, exe: candidate, prefixArgs: [] };
    }
    const bash = which("bash", { platform, env, exists });
    if (bash) return { kind, exe: bash, prefixArgs: [] };
    throw scriptError("bash_not_found", { entry });
  }

  throw scriptError("unsupported_runtime", { runtime });
}

// ---------------- log ring buffer ----------------

export class LogRingBuffer {
  constructor({ maxLines = RING_MAX_LINES, maxBytes = RING_MAX_BYTES } = {}) {
    this.maxLines = Math.max(1, Number(maxLines) || RING_MAX_LINES);
    this.maxBytes = Math.max(1, Number(maxBytes) || RING_MAX_BYTES);
    this.lines = [];
    this.bytes = 0;
    this.seq = 0;
  }

  push(stream, text, ts) {
    const entry = { seq: ++this.seq, ts, stream, text: String(text ?? "") };
    entry.bytes = Buffer.byteLength(entry.text, "utf8") + 40;
    this.lines.push(entry);
    this.bytes += entry.bytes;
    while (this.lines.length > 1 && (this.lines.length > this.maxLines || this.bytes > this.maxBytes)) {
      const dropped = this.lines.shift();
      this.bytes -= dropped.bytes;
    }
    return entry;
  }

  get lastSeq() {
    return this.seq;
  }

  tail({ lines = 200, sinceSeq = 0 } = {}) {
    const limit = Math.max(1, Math.min(2000, Number(lines) || 200));
    const since = Number(sinceSeq) || 0;
    const filtered = since > 0 ? this.lines.filter((line) => line.seq > since) : this.lines;
    return filtered.slice(-limit).map(({ seq, ts, stream, text }) => ({ seq, ts, stream, text }));
  }
}

function createLineSplitter(onLine) {
  let buffer = "";
  const emit = (line) => {
    let text = line;
    if (text.endsWith("\r")) text = text.slice(0, -1);
    if (text.length > MAX_LINE_CHARS) text = `${text.slice(0, MAX_LINE_CHARS)}…[truncated]`;
    onLine(text);
  };
  return {
    push(chunk) {
      buffer += Buffer.isBuffer(chunk) ? chunk.toString("utf8") : String(chunk);
      let idx;
      while ((idx = buffer.indexOf("\n")) >= 0) {
        emit(buffer.slice(0, idx));
        buffer = buffer.slice(idx + 1);
      }
      if (buffer.length > 64 * 1024) {
        emit(buffer);
        buffer = "";
      }
    },
    flush() {
      if (buffer) {
        const pending = buffer;
        buffer = "";
        emit(pending);
      }
    },
  };
}

function atomicWriteFile(target, content, mode = 0o644) {
  const dir = path.dirname(target);
  fs.mkdirSync(dir, { recursive: true });
  const tmp = path.join(dir, `.${path.basename(target)}.${process.pid}.${Math.random().toString(36).slice(2, 8)}.tmp`);
  try {
    fs.writeFileSync(tmp, content, { mode });
    try {
      fs.chmodSync(tmp, mode);
    } catch {
      /* chmod is a no-op on some platforms */
    }
    fs.renameSync(tmp, target);
  } catch (err) {
    try {
      fs.rmSync(tmp, { force: true });
    } catch {
      /* best effort */
    }
    throw err;
  }
}

function nowIso(ms) {
  return new Date(ms).toISOString();
}

// ---------------- default process primitives ----------------

async function defaultKillTree(pid, { force = false, platform = process.platform } = {}) {
  const target = Number(pid);
  if (!Number.isFinite(target) || target <= 0) return;
  if (isWin(platform)) {
    const args = ["/PID", String(Math.trunc(target)), "/T"];
    if (force) args.push("/F");
    spawnSync("taskkill", args, { windowsHide: true, stdio: "ignore" });
    return;
  }
  const signal = force ? "SIGKILL" : "SIGTERM";
  try {
    process.kill(-target, signal);
    return;
  } catch {
    /* fall through to direct kill */
  }
  try {
    process.kill(target, signal);
  } catch {
    /* already gone */
  }
}

function defaultIsPidAlive(pid) {
  const target = Number(pid);
  if (!Number.isFinite(target) || target <= 0) return false;
  try {
    process.kill(target, 0);
    return true;
  } catch (err) {
    return err && err.code === "EPERM";
  }
}

async function defaultReadCmdlines(pids, platform = process.platform) {
  const out = new Map();
  const list = [...new Set(pids.map((pid) => Number(pid)).filter((pid) => Number.isFinite(pid) && pid > 0))];
  if (!list.length) return out;
  if (isWin(platform)) {
    const filter = list.map((pid) => `ProcessId=${Math.trunc(pid)}`).join(" or ");
    const cmd = `Get-CimInstance Win32_Process -Filter "${filter}" | Select-Object ProcessId,CommandLine | ConvertTo-Json -Compress`;
    const res = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", cmd], {
      windowsHide: true,
      encoding: "utf8",
      timeout: 15000,
    });
    const text = String(res.stdout || "").trim();
    if (text) {
      try {
        const parsed = JSON.parse(text);
        for (const row of Array.isArray(parsed) ? parsed : [parsed]) {
          if (row && row.ProcessId != null) out.set(Number(row.ProcessId), String(row.CommandLine || ""));
        }
      } catch {
        /* malformed powershell output */
      }
    }
    return out;
  }
  if (platform === "linux") {
    for (const pid of list) {
      try {
        out.set(pid, fs.readFileSync(`/proc/${pid}/cmdline`, "utf8").replace(/\0/g, " ").trim());
      } catch {
        /* process vanished */
      }
    }
    return out;
  }
  const res = spawnSync("ps", ["-o", "pid=,command=", "-p", list.join(",")], { encoding: "utf8", timeout: 10000 });
  for (const line of String(res.stdout || "").split("\n")) {
    const match = /^\s*(\d+)\s+(.*)$/.exec(line);
    if (match) out.set(Number(match[1]), match[2]);
  }
  return out;
}

// ---------------- ScriptSupervisor ----------------

export class ScriptSupervisor {
  constructor({
    busDir,
    store,
    daemonUrl = "",
    daemonToken = "",
    pebrelCli = "",
    onEvent = null,
    logger = null,
    now = Date.now,
    spawnFn = spawn,
    setTimer = (fn, ms) => {
      const handle = setTimeout(fn, ms);
      if (handle && typeof handle.unref === "function") handle.unref();
      return handle;
    },
    clearTimer = (handle) => {
      if (handle) clearTimeout(handle);
    },
    killTreeFn = defaultKillTree,
    isPidAliveFn = defaultIsPidAlive,
    readCmdlinesFn = null,
    platform = process.platform,
    runtime = process.env.WSL_DISTRO_NAME ? "wsl" : "local",
    maxConcurrent = 8,
    maxScripts = 32,
    logFileMaxBytes = LOG_FILE_MAX_BYTES,
    logRingMaxLines = RING_MAX_LINES,
    logRingMaxBytes = RING_MAX_BYTES,
    stableWindowMs = STABLE_WINDOW_MS,
  } = {}) {
    if (!busDir) throw scriptError("bus_dir_required");
    if (!store) throw scriptError("store_required");
    this.busDir = path.resolve(busDir);
    this.store = store;
    this.daemonUrl = daemonUrl || "";
    this.daemonToken = daemonToken || "";
    this.pebrelCli = pebrelCli || "";
    this.onEvent = typeof onEvent === "function" ? onEvent : null;
    this.logger = logger || { info() {}, warn() {}, error() {} };
    this._now = typeof now === "function" ? now : Date.now;
    this.spawnFn = spawnFn;
    this.setTimer = setTimer;
    this.clearTimer = clearTimer;
    this.killTreeFn = killTreeFn;
    this.isPidAliveFn = isPidAliveFn;
    this.platform = platform;
    this.readCmdlinesFn = typeof readCmdlinesFn === "function" ? readCmdlinesFn : (pids) => defaultReadCmdlines(pids, this.platform);
    this.runtime = runtime === "wsl" ? "wsl" : "local";
    this.maxConcurrent = Math.max(1, intInRange(maxConcurrent, 1, 64, 8));
    this.maxScripts = Math.max(1, intInRange(maxScripts, 1, 256, 32));
    this.logFileMaxBytes = Math.max(4096, Number(logFileMaxBytes) || LOG_FILE_MAX_BYTES);
    this.logRingMaxLines = Math.max(1, Number(logRingMaxLines) || RING_MAX_LINES);
    this.logRingMaxBytes = Math.max(1024, Number(logRingMaxBytes) || RING_MAX_BYTES);
    this.stableWindowMs = Math.max(1000, Number(stableWindowMs) || STABLE_WINDOW_MS);

    this._procs = new Map(); // script_id -> runtime record
    this._rings = new Map(); // script_id -> LogRingBuffer
    this._triggerWindows = new Map(); // script_id -> number[]
    this._lastTrigger = new Map(); // script_id -> ms
    this._intervalTimers = new Map(); // script_id -> timer handle
    this._restartTimers = new Map(); // script_id -> timer handle
    this._initialized = false;
  }

  // ---------------- paths ----------------

  get scriptsDir() {
    return path.join(this.busDir, "scripts");
  }

  get projectRoot() {
    return path.dirname(this.busDir);
  }

  get logsDir() {
    return path.join(this.busDir, "v2", "script-logs");
  }

  get manifestPath() {
    return path.join(this.scriptsDir, "scripts.json");
  }

  logPathFor(id) {
    return path.join(this.logsDir, `${id}.log`);
  }

  _iso(ms = this._now()) {
    return nowIso(ms);
  }

  _ensureDirs() {
    fs.mkdirSync(this.scriptsDir, { recursive: true });
    fs.mkdirSync(this.logsDir, { recursive: true });
  }

  _ring(id) {
    let ring = this._rings.get(id);
    if (!ring) {
      ring = new LogRingBuffer({ maxLines: this.logRingMaxLines, maxBytes: this.logRingMaxBytes });
      this._rings.set(id, ring);
    }
    return ring;
  }

  // ---------------- manifest I/O ----------------

  _readManifestFile() {
    let text;
    try {
      text = fs.readFileSync(this.manifestPath, "utf8");
    } catch (err) {
      if (err && err.code === "ENOENT") {
        return { schema_version: DEFAULT_MANIFEST_SCHEMA, updated_at: this._iso(), scripts: [] };
      }
      throw scriptError("manifest_read_failed", { cause: String(err && err.message) });
    }
    let parsed;
    try {
      parsed = JSON.parse(text);
    } catch {
      throw scriptError("manifest_parse_error");
    }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) throw scriptError("manifest_parse_error");
    return parsed;
  }

  _syncManifest() {
    const scripts = this.store.listScripts().map((row) => ({
      id: row.id,
      name: row.name,
      description: row.description,
      entry: row.entry,
      runtime: row.runtime,
      mode: row.mode,
      args: row.args || [],
      env: row.env || {},
      enabled: Boolean(row.enabled),
      auto_start: Boolean(row.auto_start),
      interval_sec: row.interval_sec,
      timeout_sec: row.timeout_sec,
      restart_policy: row.restart_policy,
      backoff_sec: row.backoff_sec || [...DEFAULT_BACKOFF_SEC],
      cooldown_sec: row.cooldown_sec,
      max_restarts: row.max_restarts,
      max_triggers: row.max_triggers,
      template_id: row.template_id ?? null,
    }));
    const body = { schema_version: DEFAULT_MANIFEST_SCHEMA, updated_at: this._iso(), scripts };
    atomicWriteFile(this.manifestPath, `${JSON.stringify(body, null, 2)}\n`, 0o644);
    return body;
  }

  // ---------------- validation ----------------

  _validateEntryName(entry) {
    if (typeof entry !== "string" || !entry.trim()) throw scriptError("invalid_entry", { reason: "empty" });
    const name = entry.trim();
    if (name !== entry) throw scriptError("invalid_entry", { reason: "whitespace" });
    if (name.length > 128) throw scriptError("invalid_entry", { reason: "too_long" });
    if (name.includes("\0")) throw scriptError("invalid_entry", { reason: "nul_byte" });
    if (/[\\/]/.test(name)) throw scriptError("invalid_entry", { reason: "separator" });
    if (/^[A-Za-z]:/.test(name)) throw scriptError("invalid_entry", { reason: "drive_prefix" });
    if (name === "." || name === ".." || name.includes("..")) throw scriptError("invalid_entry", { reason: "traversal" });
    const ext = path.extname(name).toLowerCase();
    if (!ENTRY_EXTS.includes(ext)) throw scriptError("invalid_entry", { reason: "extension" });
    return name;
  }

  _checkEntryOnDisk(entry) {
    const name = this._validateEntryName(entry);
    const absEntry = path.join(this.scriptsDir, name);
    let st;
    try {
      st = fs.lstatSync(absEntry);
    } catch {
      throw scriptError("entry_missing", { entry: name });
    }
    if (st.isSymbolicLink()) throw scriptError("invalid_entry", { entry: name, reason: "symlink" });
    if (!st.isFile()) throw scriptError("invalid_entry", { entry: name, reason: "not_file" });
    let realScripts;
    let realEntry;
    try {
      realScripts = fs.realpathSync.native(this.scriptsDir);
      realEntry = fs.realpathSync.native(absEntry);
    } catch (err) {
      throw scriptError("path_escape", { entry: name, cause: String(err && err.message) });
    }
    if (!isWithin(realScripts, realEntry)) throw scriptError("path_escape", { entry: name });
    return { name, absEntry, realEntry };
  }

  _normalizeScript(raw = {}) {
    const id = String(raw.id ?? "").trim();
    if (!SCRIPT_ID_RE.test(id)) throw scriptError("invalid_id", { id });
    const entry = this._validateEntryName(String(raw.entry ?? "").trim());
    const runtime = String(raw.runtime ?? "auto");
    if (!RUNTIMES.has(runtime)) throw scriptError("invalid_runtime", { runtime });
    const mode = String(raw.mode ?? "daemon");
    if (!MODES.has(mode)) throw scriptError("invalid_mode", { mode });

    const args = raw.args === undefined ? [] : raw.args;
    if (!Array.isArray(args) || args.length > 32) throw scriptError("invalid_args");
    for (const arg of args) {
      if (typeof arg !== "string" || arg.length > 512) throw scriptError("invalid_args");
    }

    const env = raw.env === undefined ? {} : raw.env;
    if (!env || typeof env !== "object" || Array.isArray(env)) throw scriptError("invalid_env");
    const envKeys = Object.keys(env);
    if (envKeys.length > 32) throw scriptError("invalid_env", { reason: "too_many" });
    for (const key of envKeys) {
      if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)) throw scriptError("invalid_env", { reason: "key", key });
      if (FORBIDDEN_ENV_SET.has(key.toUpperCase())) throw scriptError("forbidden_env", { key });
      if (key.toUpperCase().startsWith("ORCH_")) throw scriptError("forbidden_env", { key });
      if (typeof env[key] !== "string") throw scriptError("invalid_env", { reason: "value", key });
    }

    const intervalSec = intInRange(raw.interval_sec, 10, 86400, 60);
    if (raw.interval_sec !== undefined && intervalSec !== Number(raw.interval_sec)) {
      if (mode === "interval") throw scriptError("out_of_range", { field: "interval_sec" });
    }
    let timeoutSec = intInRange(raw.timeout_sec, 5, 3600, 0);
    if (raw.timeout_sec !== undefined && raw.timeout_sec !== 0 && timeoutSec !== Number(raw.timeout_sec)) {
      throw scriptError("out_of_range", { field: "timeout_sec" });
    }
    if (mode === "daemon") {
      if (raw.timeout_sec !== undefined && Number(raw.timeout_sec) !== 0) {
        throw scriptError("invalid_timeout", { reason: "daemon_requires_zero" });
      }
      timeoutSec = 0;
    } else if (!timeoutSec) {
      timeoutSec = 30;
    }

    const backoffRaw = raw.backoff_sec === undefined ? [...DEFAULT_BACKOFF_SEC] : raw.backoff_sec;
    if (!Array.isArray(backoffRaw) || !backoffRaw.length || backoffRaw.length > 8) {
      throw scriptError("invalid_backoff");
    }
    const backoff = backoffRaw.map((sec) => {
      const value = Number(sec);
      if (!Number.isFinite(value) || value < 1 || value > 3600) throw scriptError("invalid_backoff");
      return Math.trunc(value);
    });

    const restartPolicy = String(raw.restart_policy ?? "on-failure");
    if (!RESTART_POLICIES.has(restartPolicy)) throw scriptError("invalid_restart_policy");

    return {
      id,
      name: String(raw.name ?? id).slice(0, 200),
      description: String(raw.description ?? "").slice(0, 2000),
      entry,
      runtime,
      mode,
      args: args.map((arg) => String(arg)),
      env: { ...env },
      enabled: asBoolean(raw.enabled, true),
      auto_start: asBoolean(raw.auto_start, false),
      interval_sec: intervalSec,
      timeout_sec: timeoutSec,
      restart_policy: restartPolicy,
      backoff_sec: backoff,
      cooldown_sec: intInRange(raw.cooldown_sec, 0, 86400, 15),
      max_restarts: intInRange(raw.max_restarts, 0, 20, 5),
      max_triggers: intInRange(raw.max_triggers, 0, 1000, 20),
      template_id: raw.template_id ? String(raw.template_id) : null,
    };
  }

  validateManifest(manifest, { checkFiles = true } = {}) {
    const errors = [];
    const scripts = [];
    const ids = new Set();
    const root = manifest && typeof manifest === "object" && !Array.isArray(manifest) ? manifest : null;
    if (!root) return { ok: false, errors: [{ code: "manifest_invalid", message: "manifest must be an object" }], scripts: [] };
    if (Number(root.schema_version) !== DEFAULT_MANIFEST_SCHEMA) {
      errors.push({ code: "manifest_schema", message: `schema_version must be ${DEFAULT_MANIFEST_SCHEMA}` });
    }
    const list = Array.isArray(root.scripts) ? root.scripts : null;
    if (!list) {
      errors.push({ code: "manifest_invalid", message: "scripts must be an array" });
      return { ok: false, errors, scripts: [] };
    }
    if (list.length > this.maxScripts) {
      errors.push({ code: "too_many_scripts", message: `at most ${this.maxScripts} scripts` });
      return { ok: false, errors, scripts: [] };
    }
    list.forEach((item, index) => {
      try {
        const normalized = this._normalizeScript(item || {});
        if (ids.has(normalized.id)) throw scriptError("duplicate_id", { id: normalized.id });
        if (checkFiles) this._checkEntryOnDisk(normalized.entry);
        ids.add(normalized.id);
        scripts.push(normalized);
      } catch (err) {
        errors.push({
          index,
          id: item && item.id,
          code: (err && err.code) || "invalid_script",
          message: String((err && err.message) || err),
        });
      }
    });
    return { ok: errors.length === 0, errors, scripts };
  }

  // ---------------- log plumbing ----------------

  _secretsFor(script) {
    const secrets = [this.daemonToken];
    const env = (script && script.env) || {};
    for (const [key, value] of Object.entries(env)) {
      if (typeof value === "string" && /token|secret|key|pass/i.test(key)) secrets.push(value);
    }
    return secrets.filter((value) => typeof value === "string" && value.trim());
  }

  _appendLog(script, stream, text) {
    const id = script && script.id;
    if (!id) return;
    const clean = redactLine(String(text ?? ""), this._secretsFor(script));
    const ts = this._iso();
    this._ring(id).push(stream, clean, ts);
    try {
      const file = this.logPathFor(id);
      this._rotateLogFile(file);
      fs.appendFileSync(file, `[${ts}] [${stream}] ${clean}\n`, { mode: 0o644 });
    } catch (err) {
      this.logger.warn?.(`script log write failed (${id}): ${err && err.message}`);
    }
  }

  _rotateLogFile(file) {
    let size = 0;
    try {
      size = fs.statSync(file).size;
    } catch {
      return;
    }
    if (size < this.logFileMaxBytes) return;
    try {
      fs.rmSync(`${file}.${LOG_MAX_ROTATIONS}`, { force: true });
    } catch {
      /* best effort */
    }
    for (let idx = LOG_MAX_ROTATIONS - 1; idx >= 1; idx -= 1) {
      try {
        fs.renameSync(`${file}.${idx}`, `${file}.${idx + 1}`);
      } catch {
        /* missing rotation slot */
      }
    }
    try {
      fs.renameSync(file, `${file}.1`);
    } catch {
      /* concurrent rotation */
    }
  }

  // ---------------- events ----------------

  async _emit(type, payload = {}) {
    const evt = { type, at: this._iso(), ...payload };
    try {
      if (this.onEvent) await this.onEvent(evt);
    } catch (err) {
      this.logger.warn?.(`script event sink failed: ${err && err.message}`);
    }
    return evt;
  }

  // ---------------- lifecycle ----------------

  async init() {
    this._ensureDirs();
    const loaded = [];
    const errors = [];
    let manifest;
    try {
      manifest = this._readManifestFile();
    } catch (err) {
      manifest = { schema_version: DEFAULT_MANIFEST_SCHEMA, scripts: [] };
      errors.push({ code: err.code || "manifest_error", message: err.message });
    }
    const checked = this.validateManifest(manifest);
    if (checked.errors.length) errors.push(...checked.errors);
    for (const script of checked.scripts) {
      this.store.upsertScript(script);
      loaded.push(script.id);
    }
    let orphans = { reaped: 0, stale: 0, checked: 0 };
    try {
      orphans = await this.reconcileOrphans();
    } catch (err) {
      errors.push({ code: "reconcile_failed", message: String(err && err.message) });
    }
    const started = [];
    for (const script of this.store.listScripts()) {
      if (!script.enabled || !script.auto_start || script.circuit_open) continue;
      try {
        await this.start(script.id);
        started.push(script.id);
      } catch (err) {
        errors.push({ id: script.id, code: err.code || "start_failed", message: String(err && err.message) });
      }
    }
    this._initialized = true;
    return { loaded, started, errors, orphans };
  }

  async reload() {
    this._ensureDirs();
    let manifest;
    try {
      manifest = this._readManifestFile();
    } catch (err) {
      return { added: 0, removed: 0, updated: 0, errors: [{ code: err.code || "manifest_error", message: err.message }] };
    }
    const checked = this.validateManifest(manifest);
    const declaredIds = new Set(
      (Array.isArray(manifest.scripts) ? manifest.scripts : [])
        .map((item) => String((item && item.id) || "").trim())
        .filter(Boolean),
    );
    const diskIds = new Set(checked.scripts.map((script) => script.id));
    const existingIds = new Set(this.store.listScripts().map((script) => script.id));
    let added = 0;
    let updated = 0;
    for (const script of checked.scripts) {
      if (!existingIds.has(script.id)) added += 1;
      else updated += 1;
      this.store.upsertScript(script);
    }
    let removed = 0;
    for (const id of existingIds) {
      // Only remove rows whose id is absent from the manifest entirely; an
      // invalid manifest entry keeps its DB row and surfaces in `errors`.
      if (declaredIds.has(id)) continue;
      if (diskIds.has(id)) continue;
      try {
        await this.stop(id, { graceMs: 1000 });
      } catch {
        /* best effort */
      }
      this.store.deleteScript(id);
      this._rings.delete(id);
      this._triggerWindows.delete(id);
      this._lastTrigger.delete(id);
      removed += 1;
    }
    await this._emit("script.reloaded", { added, removed, updated, errors: checked.errors.length });
    return { added, removed, updated, errors: checked.errors };
  }

  _pickTemplateEntry(template) {
    if (!template) return "";
    if (template.entries && template.entries[isWin(this.platform) ? "win32" : "posix"]) {
      return template.entries[isWin(this.platform) ? "win32" : "posix"];
    }
    return template.default_entry;
  }

  _writeScriptFile(entry, source) {
    this._validateEntryName(entry);
    const target = path.join(this.scriptsDir, entry);
    try {
      if (fs.lstatSync(target).isSymbolicLink()) throw scriptError("invalid_entry", { entry, reason: "symlink" });
    } catch (err) {
      if (err && err.code !== "ENOENT") throw err;
    }
    atomicWriteFile(target, String(source ?? ""), 0o644);
    return target;
  }

  async create(input = {}) {
    this._ensureDirs();
    const template = input.template_id ? getTemplate(String(input.template_id)) : null;
    if (input.template_id && !template) throw scriptError("template_not_found", { template_id: input.template_id });
    const merged = { ...(template ? template.defaults || {} : {}), ...input };
    if (template) {
      merged.entry = merged.entry || this._pickTemplateEntry(template);
      merged.runtime = merged.runtime || template.runtime;
      merged.mode = merged.mode || template.mode;
      merged.name = merged.name || template.name;
      merged.description = merged.description || template.description;
      merged.template_id = template.id;
    }
    if (!merged.id || !String(merged.id).trim()) throw scriptError("script_id_required");
    const id = String(merged.id).trim();
    if (this.store.getScript(id)) throw scriptError("script_id_taken", { status: 409, id });
    if (this.store.listScripts().length >= this.maxScripts) {
      throw scriptError("too_many_scripts", { status: 409, max: this.maxScripts });
    }
    const normalized = this._normalizeScript({ ...merged, id });
    if (template && template.files) {
      for (const [filename, source] of Object.entries(template.files)) {
        this._validateEntryName(filename);
        this._writeScriptFile(filename, source);
      }
    }
    if (typeof input.source === "string") {
      this._writeScriptFile(normalized.entry, input.source);
    }
    this._checkEntryOnDisk(normalized.entry);
    const row = this.store.upsertScript({ ...normalized, status: "stopped" });
    this._syncManifest();
    await this._emit("script.created", {
      script_id: row.id,
      entry: row.entry,
      mode: row.mode,
      template_id: row.template_id,
    });
    return row;
  }

  async update(id, patch = {}) {
    const existing = this.store.getScript(id);
    if (!existing) throw scriptError("script_not_found", { status: 404, id });
    const merged = {
      id: existing.id,
      name: existing.name,
      description: existing.description,
      entry: existing.entry,
      runtime: existing.runtime,
      mode: existing.mode,
      args: existing.args,
      env: existing.env,
      enabled: existing.enabled,
      auto_start: existing.auto_start,
      interval_sec: existing.interval_sec,
      timeout_sec: existing.timeout_sec,
      restart_policy: existing.restart_policy,
      backoff_sec: existing.backoff_sec,
      cooldown_sec: existing.cooldown_sec,
      max_restarts: existing.max_restarts,
      max_triggers: existing.max_triggers,
      template_id: existing.template_id,
      ...patch,
      id: existing.id,
    };
    const normalized = this._normalizeScript(merged);
    if (typeof patch.source === "string") {
      this._writeScriptFile(normalized.entry, patch.source);
    }
    this._checkEntryOnDisk(normalized.entry);
    const row = this.store.upsertScript(normalized);
    this._syncManifest();
    const running = this._isRunning(id);
    const restartRequested = Boolean(patch.restart_if_running);
    const shapeChanged =
      existing.mode !== row.mode ||
      existing.entry !== row.entry ||
      existing.runtime !== row.runtime ||
      JSON.stringify(existing.args || []) !== JSON.stringify(row.args || []) ||
      JSON.stringify(existing.env || {}) !== JSON.stringify(row.env || {});
    if (running && (shapeChanged || restartRequested)) {
      await this.restart(id);
    }
    await this._emit("script.updated", { script_id: row.id, restart: running && (shapeChanged || restartRequested) });
    return this.store.getScript(id);
  }

  async remove(id, { deleteFile = true } = {}) {
    const script = this.store.getScript(id);
    if (!script) throw scriptError("script_not_found", { status: 404, id });
    if (this._isRunning(id)) await this.stop(id, { graceMs: 3000 });
    this._cancelTimers(id);
    this.store.deleteScript(id);
    this._procs.delete(id);
    this._rings.delete(id);
    this._triggerWindows.delete(id);
    this._lastTrigger.delete(id);
    if (deleteFile) {
      try {
        const name = this._validateEntryName(script.entry);
        fs.rmSync(path.join(this.scriptsDir, name), { force: true });
      } catch (err) {
        if (!err || err.code !== "invalid_entry") this.logger.warn?.(`script file delete failed: ${err && err.message}`);
      }
    }
    this._syncManifest();
    await this._emit("script.deleted", { script_id: id, delete_file: Boolean(deleteFile) });
    return { deleted: true, id };
  }

  _isRunning(id) {
    const rec = this._procs.get(id);
    return Boolean(rec && !rec.exited);
  }

  _activeCount() {
    let count = 0;
    for (const rec of this._procs.values()) if (!rec.exited) count += 1;
    return count;
  }

  _buildEnv(script, runId) {
    const env = { ...process.env, ...(script.env || {}) };
    env.ORCH_BUS = this.busDir;
    env.ORCH_BUS_DIR = this.busDir;
    env.ORCH_PROJECT_ROOT = this.projectRoot;
    env.ORCH_DAEMON_URL = this.daemonUrl;
    if (this.daemonToken) env.ORCH_DAEMON_TOKEN = this.daemonToken;
    env.ORCH_SCRIPT_ID = script.id;
    env.ORCH_SCRIPT_RUN_ID = runId;
    env.ORCH_SCRIPT_LOG = this.logPathFor(script.id);
    env.ORCH_RUNTIME = this.runtime;
    if (this.pebrelCli) env.PEBREL_CLI = this.pebrelCli;
    if (process.env.PEBREL_PANE_ID) env.PEBREL_PANE_ID = process.env.PEBREL_PANE_ID;
    return env;
  }

  async _spawnRun(script) {
    const { absEntry, realEntry } = this._checkEntryOnDisk(script.entry);
    const interpreter = resolveInterpreter(realEntry, script.runtime, {
      platform: this.platform,
      env: process.env,
    });
    const entryArg = isWin(this.platform) && interpreter.kind === "bash" ? normPath(absEntry) : absEntry;
    const argv = [...interpreter.prefixArgs, entryArg, ...(script.args || [])];
    const startedMs = this._now();
    const run = this.store.insertScriptRun({
      script_id: script.id,
      status: "running",
      exe_hint: script.entry,
      started_at: nowIso(startedMs),
      trigger_count: 0,
    });
    const opts = {
      cwd: this.projectRoot,
      env: this._buildEnv(script, run.id),
      stdio: ["ignore", "pipe", "pipe"],
      shell: false,
      windowsHide: true,
      detached: !isWin(this.platform),
    };
    let child;
    try {
      child = this.spawnFn(interpreter.exe, argv, opts);
    } catch (err) {
      this.store.updateScriptRun(run.id, {
        status: "crashed",
        stopped_at: nowIso(this._now()),
        error: `spawn_failed: ${err && err.message}`,
      });
      this.store.upsertScript({ id: script.id, status: "error", last_error: `spawn_failed: ${err && err.message}` });
      throw scriptError("spawn_failed", { script_id: script.id, cause: String(err && err.message) });
    }

    const rec = {
      scriptId: script.id,
      runId: run.id,
      pid: child.pid ?? null,
      child,
      mode: script.mode,
      startedMs,
      stopping: false,
      timedOut: false,
      exited: false,
      splitters: {},
      timeoutTimer: null,
      exitWaiters: new Set(),
    };
    this._procs.set(script.id, rec);
    this.store.updateScriptRun(run.id, { pid: rec.pid });
    this.store.upsertScript({
      id: script.id,
      status: "running",
      pid: rec.pid,
      current_run_id: run.id,
      last_started_at: nowIso(startedMs),
      last_error: "",
      circuit_open: false,
    });
    this._appendLog(script, "system", `started pid=${rec.pid ?? "null"} exe=${interpreter.exe} entry=${script.entry}`);

    const stdout = createLineSplitter((line) => this._onStdout(script, rec, line));
    const stderr = createLineSplitter((line) => this._appendLog(script, "stderr", line));
    rec.splitters = { stdout, stderr };
    if (child.stdout && typeof child.stdout.on === "function") {
      child.stdout.on("data", (chunk) => stdout.push(chunk));
      child.stderr.on("data", (chunk) => stderr.push(chunk));
    }
    child.once("exit", (code, signal) => {
      stdout.flush();
      stderr.flush();
      void this._finalizeExit(rec, { code, signal, error: null });
    });
    child.once("error", (err) => {
      stdout.flush();
      stderr.flush();
      void this._finalizeExit(rec, { code: null, signal: null, error: err });
    });

    if (script.mode === "interval" && script.timeout_sec > 0) {
      rec.timeoutTimer = this.setTimer(() => {
        if (rec.exited) return;
        rec.timedOut = true;
        this._appendLog(script, "system", `timeout after ${script.timeout_sec}s, killing process tree`);
        void this._emit("script.timed_out", { script_id: script.id, run_id: run.id, timeout_sec: script.timeout_sec });
        void this.killTreeFn(rec.pid, { force: true, platform: this.platform });
      }, script.timeout_sec * 1000);
    }

    await this._emit("script.started", {
      script_id: script.id,
      run_id: run.id,
      pid: rec.pid,
      mode: script.mode,
      exe: interpreter.exe,
    });
    return this.store.getScriptRun(run.id);
  }

  _onStdout(script, rec, line) {
    const parsed = parseOrchEventLine(line);
    if (!parsed) {
      this._appendLog(script, "stdout", line);
      return;
    }
    if (!parsed.ok) {
      this._appendLog(script, "system", `ignored @@ORCH_EVENT@@ line: ${parsed.error}`);
      return;
    }
    this._appendLog(script, "stdout", line);
    void this.trigger(script.id, parsed.payload, { source: "stdout" });
  }

  async start(id) {
    const script = this.store.getScript(id);
    if (!script) throw scriptError("script_not_found", { status: 404, id });
    if (!script.enabled) throw scriptError("script_disabled", { status: 409, id });
    if (script.circuit_open) throw scriptError("circuit_open", { status: 409, id });
    const current = this._procs.get(id);
    if (current && !current.exited) {
      return { run: this.store.getScriptRun(current.runId), already_running: true };
    }
    if (this._activeCount() >= this.maxConcurrent) {
      throw scriptError("max_concurrent", { status: 429, max: this.maxConcurrent });
    }
    const run = await this._spawnRun(script);
    if (script.mode === "interval") this._scheduleInterval(id);
    return { run, already_running: false };
  }

  _scheduleInterval(id) {
    const script = this.store.getScript(id);
    if (!script || !script.enabled || script.circuit_open) return;
    const existing = this._intervalTimers.get(id);
    if (existing) this.clearTimer(existing);
    const handle = this.setTimer(() => this._runIntervalCycle(id), script.interval_sec * 1000);
    this._intervalTimers.set(id, handle);
  }

  async _runIntervalCycle(id) {
    const script = this.store.getScript(id);
    if (!script || !script.enabled || script.circuit_open) return;
    const rec = this._procs.get(id);
    if (rec && !rec.exited) {
      this._appendLog(script, "system", "skipped_overlap: previous run still active");
      await this._emit("script.skipped_overlap", { script_id: id, run_id: rec.runId });
    } else {
      try {
        await this._spawnRun(script);
      } catch (err) {
        this._appendLog(script, "system", `cycle_spawn_failed: ${err && err.message}`);
        await this._emit("script.error", { script_id: id, phase: "interval_spawn", error: String(err && err.message) });
      }
    }
    this._scheduleInterval(id);
  }

  _cancelTimers(id) {
    const rec = this._procs.get(id);
    if (rec && rec.timeoutTimer) {
      this.clearTimer(rec.timeoutTimer);
      rec.timeoutTimer = null;
    }
    if (this._intervalTimers.get(id)) {
      this.clearTimer(this._intervalTimers.get(id));
      this._intervalTimers.delete(id);
    }
    if (this._restartTimers.get(id)) {
      this.clearTimer(this._restartTimers.get(id));
      this._restartTimers.delete(id);
    }
  }

  _waitForExit(rec, ms) {
    if (rec.exited) return Promise.resolve(true);
    return new Promise((resolve) => {
      let done = false;
      const finish = (value) => {
        if (done) return;
        done = true;
        rec.exitWaiters.delete(finish);
        if (timer) this.clearTimer(timer);
        resolve(value);
      };
      const timer = this.setTimer(() => finish(false), ms);
      rec.exitWaiters.add(finish);
    });
  }

  async _terminate(rec, { graceMs = 3000 } = {}) {
    if (!rec || rec.exited) return true;
    try {
      await this.killTreeFn(rec.pid, { force: false, platform: this.platform });
    } catch (err) {
      this.logger.warn?.(`graceful kill failed (${rec.scriptId}): ${err && err.message}`);
    }
    let exited = await this._waitForExit(rec, graceMs);
    if (!exited) {
      try {
        await this.killTreeFn(rec.pid, { force: true, platform: this.platform });
      } catch (err) {
        this.logger.warn?.(`forced kill failed (${rec.scriptId}): ${err && err.message}`);
      }
      exited = await this._waitForExit(rec, 1000);
    }
    return exited;
  }

  async stop(id, { graceMs = 3000 } = {}) {
    const script = this.store.getScript(id);
    if (!script) throw scriptError("script_not_found", { status: 404, id });
    this._cancelTimers(id);
    const rec = this._procs.get(id);
    if (!rec || rec.exited) {
      this._procs.delete(id);
      this.store.upsertScript({
        id,
        status: "stopped",
        pid: null,
        current_run_id: null,
        last_stopped_at: nowIso(this._now()),
      });
      return { stopped: false, script_id: id };
    }
    rec.stopping = true;
    await this._terminate(rec, { graceMs });
    this.store.upsertScript({
      id,
      status: "stopped",
      pid: null,
      current_run_id: null,
      last_stopped_at: nowIso(this._now()),
    });
    await this._emit("script.stopped", { script_id: id, run_id: rec.runId });
    return { stopped: true, script_id: id, run_id: rec.runId };
  }

  async restart(id) {
    await this.stop(id, { graceMs: 3000 });
    return this.start(id);
  }

  async stopAll({ graceMs = 3000 } = {}) {
    const ids = new Set([...this._procs.keys(), ...this._intervalTimers.keys(), ...this._restartTimers.keys()]);
    const results = await Promise.all(
      [...ids].map((id) =>
        this.stop(id, { graceMs }).catch((err) => ({ stopped: false, script_id: id, error: String(err && err.message) })),
      ),
    );
    return { stopped: results.filter((row) => row.stopped).length, results };
  }

  async reset(id, { startNow = false } = {}) {
    const script = this.store.getScript(id);
    if (!script) throw scriptError("script_not_found", { status: 404, id });
    if (this._isRunning(id)) await this.stop(id, { graceMs: 3000 });
    this._cancelTimers(id);
    this._procs.delete(id);
    this._triggerWindows.delete(id);
    this._lastTrigger.delete(id);
    this.store.upsertScript({
      id,
      circuit_open: false,
      consecutive_failures: 0,
      status: "stopped",
      pid: null,
      current_run_id: null,
      last_error: "",
    });
    await this._emit("script.reset", { script_id: id, start_now: Boolean(startNow) });
    if (startNow) return this.start(id);
    return { reset: true, script_id: id };
  }

  // ---------------- trigger protocol ----------------

  _windowCount(id, now = this._now()) {
    const list = (this._triggerWindows.get(id) || []).filter((ts) => now - ts < TRIGGER_WINDOW_MS);
    if (list.length) this._triggerWindows.set(id, list);
    else this._triggerWindows.delete(id);
    return list.length;
  }

  async trigger(id, payload = {}, { source = "api" } = {}) {
    const script = this.store.getScript(id);
    if (!script) throw scriptError("script_not_found", { status: 404, id });
    const now = this._now();
    this._appendLog(script, "system", `trigger[${source}] severity=${payload.severity || "info"}`);

    if (script.circuit_open) {
      this._appendLog(script, "system", "trigger_suppressed: circuit_open");
      return { suppressed: "circuit_open", script_id: id };
    }

    const lastMs = Math.max(
      this._lastTrigger.get(id) || 0,
      script.last_trigger_at ? Date.parse(script.last_trigger_at) || 0 : 0,
    );
    const cooldownMs = Math.max(0, Number(script.cooldown_sec) || 0) * 1000;
    if (lastMs && now - lastMs < cooldownMs) {
      this._appendLog(script, "system", "cooldown_suppressed");
      await this._emit("script.trigger_suppressed", {
        script_id: id,
        reason: "cooldown",
        cooldown_sec: script.cooldown_sec,
        source,
      });
      return { suppressed: "cooldown", script_id: id, cooldown_sec: script.cooldown_sec };
    }

    const window = (this._triggerWindows.get(id) || []).filter((ts) => now - ts < TRIGGER_WINDOW_MS);
    const maxTriggers = Number(script.max_triggers) || 0;
    if (maxTriggers > 0 && window.length >= maxTriggers) {
      this._appendLog(script, "system", `max_triggers ${maxTriggers}/h exceeded, opening circuit`);
      this.store.upsertScript({ id, circuit_open: true, status: "circuit_open", last_error: "max_triggers_exceeded" });
      this._cancelTimers(id);
      const rec = this._procs.get(id);
      if (rec && !rec.exited) {
        rec.stopping = true;
        void this._terminate(rec, { graceMs: 3000 });
      }
      await this._emit("script.circuit_open", {
        script_id: id,
        reason: "max_triggers_exceeded",
        triggers_last_hour: window.length,
        max_triggers: maxTriggers,
      });
      return { suppressed: "max_triggers", script_id: id, max_triggers: maxTriggers };
    }

    window.push(now);
    this._triggerWindows.set(id, window);
    this._lastTrigger.set(id, now);
    const bumped = this.store.bumpScriptTrigger(id);
    const rec = this._procs.get(id);
    let runTriggerCount = 0;
    if (rec && !rec.exited) {
      runTriggerCount = Number(rec.triggerCount || 0) + 1;
      rec.triggerCount = runTriggerCount;
      this.store.updateScriptRun(rec.runId, { trigger_count: runTriggerCount });
    }
    const summary = redactLine(String(payload.summary ?? "").slice(0, 500), this._secretsFor(script));
    await this._emit("script.triggered", {
      script_id: id,
      run_id: rec && !rec.exited ? rec.runId : null,
      severity: ["info", "warn", "critical", "error"].includes(payload.severity) ? payload.severity : "info",
      summary,
      notify_pm: payload.notify_pm === true,
      meta: payload.meta && typeof payload.meta === "object" ? payload.meta : {},
      trigger_count: bumped ? bumped.trigger_count : window.length,
      triggers_last_hour: this._windowCount(id, now),
      source,
    });
    return {
      triggered: true,
      script_id: id,
      trigger_count: bumped ? bumped.trigger_count : window.length,
      triggers_last_hour: this._windowCount(id, now),
    };
  }

  // ---------------- exit / restart policy ----------------

  async _finalizeExit(rec, { code, signal, error }) {
    if (rec.exited) return;
    rec.exited = true;
    const scriptId = rec.scriptId;
    const now = this._now();
    if (rec.timeoutTimer) this.clearTimer(rec.timeoutTimer);
    for (const waiter of [...rec.exitWaiters]) waiter(true);
    rec.exitWaiters.clear();
    if (this._procs.get(scriptId) === rec) this._procs.delete(scriptId);

    const timedOut = Boolean(rec.timedOut);
    const ok = !timedOut && !error && code === 0;
    const runStatus = rec.stopping ? "stopped" : timedOut ? "timed_out" : ok ? "exited" : "crashed";
    const errorText = error ? String(error.message || error) : timedOut ? "timeout" : "";
    this.store.updateScriptRun(rec.runId, {
      status: runStatus,
      exit_code: code ?? null,
      signal: signal ?? null,
      stopped_at: nowIso(now),
      error: errorText,
    });
    const script = this.store.getScript(scriptId);
    if (!script) return;
    this._appendLog(script, "system", `exited code=${code ?? "null"} signal=${signal ?? "null"} status=${runStatus}`);
    await this._emit("script.exited", {
      script_id: scriptId,
      run_id: rec.runId,
      code: code ?? null,
      signal: signal ?? null,
      status: runStatus,
      timed_out: timedOut,
    });
    if (rec.stopping) return;

    if (script.mode === "interval") {
      const failures = ok ? 0 : Number(script.consecutive_failures || 0) + 1;
      this.store.upsertScript({
        id: scriptId,
        status: script.circuit_open ? "circuit_open" : "running",
        pid: null,
        current_run_id: null,
        consecutive_failures: failures,
        last_exit_code: code ?? null,
        last_error: errorText,
        last_stopped_at: nowIso(now),
      });
      return;
    }

    const stable = now - rec.startedMs >= this.stableWindowMs;
    let failures = stable ? 0 : Number(script.consecutive_failures || 0);
    if (!ok) failures += 1;
    else failures = 0;

    const policy = script.restart_policy || "on-failure";
    const wantsRestart = ok ? policy === "always" : policy !== "never";
    const maxRestarts = Math.max(0, Number(script.max_restarts) || 0);
    if (wantsRestart && failures > maxRestarts && !ok) {
      this.store.upsertScript({
        id: scriptId,
        status: "circuit_open",
        pid: null,
        current_run_id: null,
        consecutive_failures: failures,
        circuit_open: true,
        last_exit_code: code ?? null,
        last_error: errorText || "max_restarts_exceeded",
        last_stopped_at: nowIso(now),
      });
      this._appendLog(script, "system", `max_restarts ${maxRestarts} exceeded, opening circuit`);
      await this._emit("script.circuit_open", {
        script_id: scriptId,
        reason: "max_restarts_exceeded",
        consecutive_failures: failures,
        max_restarts: maxRestarts,
      });
      return;
    }

    if (!wantsRestart) {
      this.store.upsertScript({
        id: scriptId,
        status: ok ? "stopped" : "error",
        pid: null,
        current_run_id: null,
        consecutive_failures: failures,
        last_exit_code: code ?? null,
        last_error: errorText,
        last_stopped_at: nowIso(now),
      });
      if (!ok) await this._emit("script.error", { script_id: scriptId, error: errorText || `exit_${code}` });
      return;
    }

    const backoff = Array.isArray(script.backoff_sec) && script.backoff_sec.length ? script.backoff_sec : DEFAULT_BACKOFF_SEC;
    const index = Math.min(Math.max(0, failures - 1), backoff.length - 1);
    const delaySec = Math.max(1, Number(backoff[index]) || DEFAULT_BACKOFF_SEC[0]);
    this.store.upsertScript({
      id: scriptId,
      status: "backoff",
      pid: null,
      current_run_id: null,
      consecutive_failures: failures,
      last_exit_code: code ?? null,
      last_error: errorText,
      last_stopped_at: nowIso(now),
    });
    this._appendLog(script, "system", `restart scheduled in ${delaySec}s (failure ${failures})`);
    await this._emit("script.backoff", {
      script_id: scriptId,
      delay_sec: delaySec,
      failures,
      policy,
      next_restart_at: nowIso(now + delaySec * 1000),
    });
    const handle = this.setTimer(() => {
      if (this._restartTimers.get(scriptId) === handle) this._restartTimers.delete(scriptId);
      void this._restartFromBackoff(scriptId);
    }, delaySec * 1000);
    this._restartTimers.set(scriptId, handle);
  }

  async _restartFromBackoff(id) {
    try {
      await this.start(id);
    } catch (err) {
      this.logger.warn?.(`restart failed (${id}): ${err && err.message}`);
      const script = this.store.getScript(id);
      if (!script) return;
      if (err.code === "circuit_open" || err.code === "script_disabled") return;
      const failures = Number(script.consecutive_failures || 0) + 1;
      const maxRestarts = Math.max(0, Number(script.max_restarts) || 0);
      if (failures > maxRestarts) {
        this.store.upsertScript({ id, status: "circuit_open", circuit_open: true, consecutive_failures: failures });
        await this._emit("script.circuit_open", { script_id: id, reason: "restart_failed", consecutive_failures: failures });
        return;
      }
      const backoff = Array.isArray(script.backoff_sec) && script.backoff_sec.length ? script.backoff_sec : DEFAULT_BACKOFF_SEC;
      const delaySec = Math.max(1, Number(backoff[Math.min(failures - 1, backoff.length - 1)]) || 5);
      this.store.upsertScript({ id, status: "backoff", consecutive_failures: failures });
        const handle = this.setTimer(() => {
        if (this._restartTimers.get(id) === handle) this._restartTimers.delete(id);
        void this._restartFromBackoff(id);
      }, delaySec * 1000);
      this._restartTimers.set(id, handle);
      await this._emit("script.backoff", { script_id: id, delay_sec: delaySec, failures, policy: script.restart_policy });
    }
  }

  // ---------------- orphan reconciliation ----------------

  async reconcileOrphans() {
    const running = this.store.listRunningScriptRuns();
    const summary = { checked: running.length, reaped: 0, stale: 0, details: [] };
    if (!running.length) return summary;
    const candidates = [];
    for (const run of running) {
      const pid = Number(run.pid);
      if (!Number.isFinite(pid) || pid <= 0) {
        this.store.updateScriptRun(run.id, { status: "stale_exit", stopped_at: nowIso(this._now()), error: "pid_missing" });
        summary.stale += 1;
        summary.details.push({ run_id: run.id, script_id: run.script_id, action: "stale_exit", reason: "pid_missing" });
        continue;
      }
      if (!this.isPidAliveFn(pid)) {
        this.store.updateScriptRun(run.id, { status: "stale_exit", stopped_at: nowIso(this._now()), error: "process_not_alive" });
        summary.stale += 1;
        summary.details.push({ run_id: run.id, script_id: run.script_id, pid, action: "stale_exit", reason: "process_not_alive" });
        continue;
      }
      const script = this.store.getScript(run.script_id);
      if (!script || !script.entry) {
        this.store.updateScriptRun(run.id, { status: "stale_exit", stopped_at: nowIso(this._now()), error: "script_unknown" });
        summary.stale += 1;
        summary.details.push({ run_id: run.id, script_id: run.script_id, pid, action: "stale_exit", reason: "script_unknown" });
        continue;
      }
      candidates.push({ run, pid, script });
    }
    if (!candidates.length) return summary;

    let cmdlines;
    try {
      cmdlines = await this.readCmdlinesFn(candidates.map((row) => row.pid));
    } catch (err) {
      this.logger.warn?.(`orphan cmdline probe failed: ${err && err.message}`);
      cmdlines = new Map();
    }
    const list = cmdlines instanceof Map ? cmdlines : new Map(Object.entries(cmdlines || {}));
    const matches = (cmdline, script) => {
      const text = normPath(cmdline || "");
      if (!text) return false;
      return text.includes(normPath(script.entry)) || text.includes(normPath(path.join(this.scriptsDir, script.entry)));
    };
    for (const { run, pid, script } of candidates) {
      const cmdline = list.get(pid) ?? list.get(String(pid)) ?? "";
      if (!matches(cmdline, script)) {
        this.store.updateScriptRun(run.id, { status: "stale_exit", stopped_at: nowIso(this._now()), error: "cmdline_mismatch" });
        summary.stale += 1;
        summary.details.push({ run_id: run.id, script_id: run.script_id, pid, action: "stale_exit", reason: "cmdline_mismatch" });
        continue;
      }
      try {
        await this.killTreeFn(pid, { force: true, platform: this.platform });
      } catch (err) {
        this.logger.warn?.(`orphan kill failed (pid=${pid}): ${err && err.message}`);
      }
      this.store.updateScriptRun(run.id, {
        status: "orphaned_reaped",
        stopped_at: nowIso(this._now()),
        error: "orphaned_reaped",
      });
      const row = this.store.getScript(script.id);
      if (row && row.current_run_id === run.id) {
        this.store.upsertScript({ id: script.id, status: "stopped", pid: null, current_run_id: null });
      }
      summary.reaped += 1;
      summary.details.push({ run_id: run.id, script_id: run.script_id, pid, action: "orphaned_reaped" });
      await this._emit("script.orphaned_reaped", { script_id: run.script_id, run_id: run.id, pid });
    }
    return summary;
  }

  // ---------------- query ----------------

  getLogs(id, { lines = 200, sinceSeq = 0 } = {}) {
    const script = this.store.getScript(id);
    if (!script) throw scriptError("script_not_found", { status: 404, id });
    const ring = this._ring(id);
    return {
      script_id: id,
      last_seq: ring.lastSeq,
      lines: ring.tail({ lines, sinceSeq }),
    };
  }

  _decorate(script) {
    const rec = this._procs.get(script.id);
    const live = Boolean(rec && !rec.exited);
    return {
      ...script,
      running: live,
      live_pid: live ? rec.pid : null,
      live_run_id: live ? rec.runId : null,
      uptime_ms: live ? Math.max(0, this._now() - rec.startedMs) : 0,
      last_log_seq: this._ring(script.id).lastSeq,
      triggers_last_hour: this._windowCount(script.id),
    };
  }

  get(id) {
    const script = this.store.getScript(id);
    return script ? this._decorate(script) : null;
  }

  list() {
    return this.store.listScripts().map((script) => this._decorate(script));
  }
}
