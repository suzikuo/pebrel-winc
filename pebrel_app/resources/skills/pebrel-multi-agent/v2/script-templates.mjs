// P26-3 built-in companion script templates.
// Each template is a single self-contained file with zero external dependencies,
// consumed by GET /scripts/templates and POST /scripts {template_id}.
// Sources are String.raw so backslashes survive verbatim; they intentionally
// contain no template-literal interpolation, no backticks and no real secrets.

const RATE_LIMIT_WATCH_SOURCE = String.raw`#!/usr/bin/env node
// 429 rate-limit watcher (P26 companion script template).
// Subscribes to the daemon SSE stream and prints @@ORCH_EVENT@@ when
// recovery.detected(rule_id=R3_RATE_LIMIT) reaches the threshold in a window.

const baseUrl = (process.env.ORCH_DAEMON_URL || "http://127.0.0.1:4319").replace(/\/+$/, "");
const token = process.env.ORCH_DAEMON_TOKEN || "";
const argv = process.argv.slice(2);
const maxRuntimeMs = Number(process.env.ORCH_SCRIPT_MAX_RUNTIME_MS || 0);

function argValue(name, fallback) {
  const idx = argv.indexOf(name);
  return idx >= 0 && argv[idx + 1] !== undefined ? argv[idx + 1] : fallback;
}

const threshold = Math.max(1, Number(argValue("--threshold", "3")) || 3);
const windowSec = Math.max(10, Number(argValue("--window-sec", "600")) || 600);
const hits = [];
let stopping = false;

function emit(payload) {
  process.stdout.write("@@ORCH_EVENT@@ " + JSON.stringify(payload) + "\n");
}

function prune(now) {
  while (hits.length && now - hits[0] > windowSec * 1000) hits.shift();
}

function isRateLimitEvent(evt) {
  const kind = evt.kind || evt.type || evt.event;
  if (kind !== "recovery.detected") return false;
  const data = evt.payload || evt.data || evt;
  const rule = data.rule_id || (data.event && data.event.rule_id) || "";
  return rule === "R3_RATE_LIMIT";
}

function handleFrame(frame) {
  const dataLines = frame
    .split("\n")
    .map((line) => line.replace(/\r$/, ""))
    .filter((line) => line.startsWith("data:"));
  if (!dataLines.length) return;
  let evt;
  try {
    evt = JSON.parse(dataLines.map((line) => line.slice(5).trim()).join("\n"));
  } catch {
    return;
  }
  if (!isRateLimitEvent(evt)) return;
  const now = Date.now();
  hits.push(now);
  prune(now);
  if (hits.length < threshold) return;
  const count = hits.length;
  hits.length = 0;
  emit({
    type: "trigger",
    severity: "warn",
    summary:
      "最近 " + windowSec + "s 内检测到 " + count + " 次 429 限流（阈值 " + threshold + "），建议切换模型或降低并发",
    notify_pm: true,
    meta: { count: count, threshold: threshold, window_sec: windowSec, rule_id: "R3_RATE_LIMIT" },
  });
  process.stderr.write("[rate-limit-watch] alerted count=" + count + "\n");
}

async function connect() {
  const headers = { Accept: "text/event-stream" };
  if (token) headers.Authorization = "Bearer " + token;
  const res = await fetch(baseUrl + "/events", { headers });
  if (!res.ok || !res.body) throw new Error("events_http_" + res.status);
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  for (;;) {
    if (stopping) return;
    const chunk = await reader.read();
    if (chunk.done) return;
    buffer += decoder.decode(chunk.value, { stream: true });
    let sep;
    while ((sep = buffer.indexOf("\n\n")) >= 0) {
      const frame = buffer.slice(0, sep);
      buffer = buffer.slice(sep + 2);
      handleFrame(frame);
    }
  }
}

async function main() {
  process.on("SIGTERM", () => {
    stopping = true;
    process.exit(0);
  });
  process.on("SIGINT", () => {
    stopping = true;
    process.exit(0);
  });
  if (maxRuntimeMs > 0) {
    setTimeout(() => {
      stopping = true;
      process.exit(0);
    }, maxRuntimeMs);
  }
  let backoffMs = 1000;
  while (!stopping) {
    try {
      await connect();
      backoffMs = 1000;
    } catch (err) {
      const reason = err && err.message ? err.message : String(err);
      process.stderr.write("[rate-limit-watch] reconnect in " + backoffMs + "ms: " + reason + "\n");
      await new Promise((resolve) => setTimeout(resolve, backoffMs));
      backoffMs = Math.min(backoffMs * 2, 30000);
    }
  }
}

main().catch((err) => {
  process.stderr.write("[rate-limit-watch] fatal: " + ((err && err.stack) || err) + "\n");
  process.exit(1);
});
`;

const LONG_JOB_HEARTBEAT_SOURCE = String.raw`#!/usr/bin/env node
// Long-job heartbeat (P26 companion script template, interval mode).
// Finds running jobs older than --stall-minutes and emits one @@ORCH_EVENT@@
// reminder (with optional pane excerpt) for the PM.

const baseUrl = (process.env.ORCH_DAEMON_URL || "http://127.0.0.1:4319").replace(/\/+$/, "");
const token = process.env.ORCH_DAEMON_TOKEN || "";
const argv = process.argv.slice(2);
const stallMinutes = Math.max(1, Number(argv[argv.indexOf("--stall-minutes") + 1]) || 25);
const maxRuntimeMs = Number(process.env.ORCH_SCRIPT_MAX_RUNTIME_MS || 0);

if (maxRuntimeMs > 0) {
  setTimeout(() => {
    process.stderr.write("[long-job-heartbeat] max runtime reached\n");
    process.exit(0);
  }, maxRuntimeMs);
}

async function apiGet(pathname) {
  const headers = {};
  if (token) headers.Authorization = "Bearer " + token;
  const res = await fetch(baseUrl + pathname, { headers, signal: AbortSignal.timeout(10000) });
  if (!res.ok) throw new Error(pathname + " http_" + res.status);
  return res.json();
}

function jobAgeMs(job) {
  const stamp = job.started_at || job.assigned_at || job.updated_at || job.created_at || "";
  const parsed = Date.parse(stamp);
  return Number.isFinite(parsed) ? Date.now() - parsed : 0;
}

function excerptOf(member) {
  const raw = (member && (member.pane_excerpt || member.last_output || member.summary)) || "";
  return String(raw).replace(/\s+/g, " ").slice(0, 200);
}

async function main() {
  const jobsPayload = await apiGet("/jobs");
  const jobs = Array.isArray(jobsPayload) ? jobsPayload : jobsPayload.jobs || [];
  const running = jobs.filter((job) => (job.state || job.status) === "running");
  const stallMs = stallMinutes * 60 * 1000;
  const longJobs = running.filter((job) => jobAgeMs(job) > stallMs).slice(0, 5);
  if (!longJobs.length) {
    process.stdout.write("[long-job-heartbeat] no long running jobs\n");
    process.exit(0);
  }
  let members = [];
  try {
    const membersPayload = await apiGet("/members");
    members = Array.isArray(membersPayload) ? membersPayload : membersPayload.members || [];
  } catch (err) {
    process.stderr.write("[long-job-heartbeat] members unavailable: " + ((err && err.message) || err) + "\n");
  }
  const meta = longJobs.map((job) => {
    const member = members.find((row) => row.id === job.member_id || row.current_job_id === job.id) || {};
    return {
      job_id: job.id,
      title: job.title || "",
      member_id: job.member_id || member.id || "",
      running_minutes: Math.round(jobAgeMs(job) / 60000),
      pane_excerpt: excerptOf(member),
    };
  });
  const names = meta.map((row) => (row.job_id || "?") + "(" + row.running_minutes + "min)").join(", ");
  process.stdout.write("@@ORCH_EVENT@@ " + JSON.stringify({
    type: "trigger",
    severity: "warn",
    summary: "长任务提醒: " + meta.length + " 个任务运行超过 " + stallMinutes + " 分钟: " + names,
    notify_pm: true,
    meta: { stall_minutes: stallMinutes, jobs: meta },
  }) + "\n");
  process.exit(0);
}

main().catch((err) => {
  process.stderr.write("[long-job-heartbeat] failed: " + ((err && err.stack) || err) + "\n");
  process.exit(0);
});
`;

const SHELL_PROBE_PS1_SOURCE = String.raw`# shell-probe (P26 companion script template, Windows PowerShell).
# Checks workspace disk free space and an optional HTTP endpoint.
# Emits @@ORCH_EVENT@@ only when a probe fails; always exits 0.
$ErrorActionPreference = "Continue"
$projectRoot = $env:ORCH_PROJECT_ROOT
if (-not $projectRoot) { $projectRoot = (Get-Location).Path }
$minFreeGb = 5
if ($env:MIN_FREE_GB) { $minFreeGb = [double]$env:MIN_FREE_GB }
$probeUrl = $env:PROBE_URL
$problems = @()

try {
  $qualifier = Split-Path -Qualifier $projectRoot
  $driveName = $qualifier.TrimEnd(":")
  $freeGb = (Get-PSDrive -Name $driveName).Free / 1GB
  Write-Output ("[shell-probe] drive={0} free_gb={1:N1}" -f $driveName, $freeGb)
  if ($freeGb -lt $minFreeGb) {
    $problems += ("磁盘余量不足: {0:N1}GB < {1}GB" -f $freeGb, $minFreeGb)
  }
} catch {
  $problems += ("磁盘探测失败: " + $_.Exception.Message)
}

if ($probeUrl) {
  try {
    $response = Invoke-WebRequest -Uri $probeUrl -TimeoutSec 5 -UseBasicParsing
    Write-Output ("[shell-probe] http status=" + $response.StatusCode)
    if ($response.StatusCode -ge 500) {
      $problems += ("HTTP " + $response.StatusCode + " " + $probeUrl)
    }
  } catch {
    $problems += ("HTTP 探测失败: " + $probeUrl + " " + $_.Exception.Message)
  }
}

if ($problems.Count -gt 0) {
  $payload = @{
    type = "trigger"
    severity = "warn"
    summary = ("shell-probe 告警: " + ($problems -join "; "))
    notify_pm = $true
    meta = @{ problems = $problems }
  }
  Write-Output ("@@ORCH_EVENT@@ " + ($payload | ConvertTo-Json -Compress -Depth 4))
}
exit 0
`;

const SHELL_PROBE_SH_SOURCE = String.raw`#!/usr/bin/env bash
# shell-probe (P26 companion script template, POSIX / WSL bash).
# Checks workspace disk free space and an optional HTTP endpoint.
# Emits @@ORCH_EVENT@@ only when a probe fails; always exits 0.

project_root="$ORCH_PROJECT_ROOT"
[ -n "$project_root" ] || project_root="$(pwd)"
min_free_gb="$MIN_FREE_GB"
[ -n "$min_free_gb" ] || min_free_gb=5
probe_url="$PROBE_URL"
[ -n "$probe_url" ] || probe_url=""
problems=""

free_kb=$(df -Pk "$project_root" 2>/dev/null | awk 'NR==2 {print $4}')
if [ -n "$free_kb" ]; then
  free_gb=$((free_kb / 1024 / 1024))
  echo "[shell-probe] free_gb=$free_gb"
  if [ "$free_gb" -lt "$min_free_gb" ]; then
    problems="$problems 磁盘余量不足: $free_gb GB < $min_free_gb GB;"
  fi
else
  problems="$problems 磁盘探测失败;"
fi

if [ -n "$probe_url" ]; then
  http_code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 "$probe_url" 2>/dev/null)
  [ -n "$http_code" ] || http_code=000
  echo "[shell-probe] http_code=$http_code"
  if [ "$http_code" = "000" ] || [ "$http_code" -ge 500 ]; then
    problems="$problems HTTP 探测失败($http_code): $probe_url;"
  fi
fi

if [ -n "$problems" ]; then
  printf '%s\n' "@@ORCH_EVENT@@ {\"type\":\"trigger\",\"severity\":\"warn\",\"summary\":\"shell-probe 告警$problems\",\"notify_pm\":true}" 
fi
exit 0
`;

const BASE_DEFAULTS = Object.freeze({
  enabled: true,
  auto_start: false,
  backoff_sec: [5, 15, 30, 60],
});

export const TEMPLATES = Object.freeze([
  {
    id: "rate-limit-watch",
    name: "429 / 限流自定义监控",
    description: "订阅 daemon SSE，统计滑动窗口内 R3_RATE_LIMIT 事件次数，达到阈值时提醒 PM 切换模型或降低并发。",
    default_entry: "rate-limit-watch.mjs",
    runtime: "node",
    mode: "daemon",
    defaults: {
      ...BASE_DEFAULTS,
      mode: "daemon",
      runtime: "node",
      interval_sec: 60,
      timeout_sec: 0,
      restart_policy: "on-failure",
      cooldown_sec: 60,
      max_restarts: 5,
      max_triggers: 20,
      args: ["--threshold", "3", "--window-sec", "600"],
      env: {},
    },
    files: {
      "rate-limit-watch.mjs": RATE_LIMIT_WATCH_SOURCE,
    },
  },
  {
    id: "long-job-heartbeat",
    name: "长任务超时心跳提醒",
    description: "每 5 分钟轮询 /jobs，发现运行超过 25 分钟的任务时向 PM 发送进度提醒（含成员窗格摘要节选）。",
    default_entry: "long-job-heartbeat.mjs",
    runtime: "node",
    mode: "interval",
    defaults: {
      ...BASE_DEFAULTS,
      mode: "interval",
      runtime: "node",
      interval_sec: 300,
      timeout_sec: 60,
      restart_policy: "never",
      cooldown_sec: 300,
      max_restarts: 0,
      max_triggers: 12,
      args: ["--stall-minutes", "25"],
      env: {},
    },
    files: {
      "long-job-heartbeat.mjs": LONG_JOB_HEARTBEAT_SOURCE,
    },
  },
  {
    id: "shell-probe",
    name: "自定义 Shell 探针",
    description: "每 2 分钟检查工作区磁盘余量与可选 HTTP 端点健康度，失败时打印 @@ORCH_EVENT@@ 告警；可直接改成任意构建/服务探测命令。",
    default_entry: "shell-probe.ps1",
    entries: { win32: "shell-probe.ps1", posix: "shell-probe.sh" },
    runtime: "auto",
    mode: "interval",
    defaults: {
      ...BASE_DEFAULTS,
      mode: "interval",
      runtime: "auto",
      interval_sec: 120,
      timeout_sec: 30,
      restart_policy: "never",
      cooldown_sec: 600,
      max_restarts: 0,
      max_triggers: 24,
      args: [],
      env: { MIN_FREE_GB: "5" },
    },
    files: {
      "shell-probe.ps1": SHELL_PROBE_PS1_SOURCE,
      "shell-probe.sh": SHELL_PROBE_SH_SOURCE,
    },
  },
]);

export function getTemplate(id) {
  const wanted = String(id ?? "");
  return TEMPLATES.find((template) => template.id === wanted) || null;
}
