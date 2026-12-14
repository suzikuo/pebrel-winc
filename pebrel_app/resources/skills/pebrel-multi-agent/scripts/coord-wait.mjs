#!/usr/bin/env node
// v1.3 coordinator wait: done sentinel polling + pane-list guard + optional
// zero-LLM-context autonomous approval loop (off | mailbox | worktree).
// One process, no background watcher. Exit codes are stable for scripting.

import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { isMain } from "./is-main.mjs";
import { evaluatePreauth, recordAuditAllow } from "../v2/approval-preauth.mjs";
import { buildGuardArgs, defaultGuardSpec, normalizeCliName } from "./cli-catalog.mjs";
import { parseAttentionScreen } from "../v2/attention-screen.mjs";

const HELP = `Usage: node coord-wait.mjs --pane <id> --task <task-id> --worker <name> --done <abs-done>
  [--window <id>] [--report <abs-report>] [--timeout 300] [--guard-ms 5500] [--poll-ms 1200]
  [--start-timeout 25] [--settle-sec 8] [--approve off|mailbox|worktree] [--task-dir <dir>] [--scope <dir>]
  [--worktree <dir>] [--read-root <dir>] [--max-approvals <n>]
  [--llm-guard off|<cli>:<model>[:<effort>]] [--llm-guard-timeout 20]
  [--notify] [--json] [--quiet]

Exit codes:
  0 DONE (report >0B)     3 FAILED            4 malformed done
  5 task/worker mismatch  6 DONE but report missing/0B
 10 pane gone            11 generation drift  12 attention/waiting-input (denied or off)
 13 pane failed          14 never-started (stuck idle after dispatch)
 20 timeout               2 usage/error`;

export { parseAttentionScreen };

export function parseLlmGuardSpec(spec) {
  const raw = String(spec || "").trim();
  if (!raw || raw.toLowerCase() === "off" || raw.toLowerCase() === "none") return null;
  if (raw.toLowerCase() === "auto") {
    return parseLlmGuardSpec(defaultGuardSpec());
  }
  const idx = raw.indexOf(":");
  if (idx <= 0) return null;
  let cli = raw.slice(0, idx).trim().toLowerCase();
  cli = normalizeCliName(cli);
  const rest = raw.slice(idx + 1).trim();
  if (!rest) return null;
  let model = rest;
  let effort = null;
  const lastColon = rest.lastIndexOf(":");
  if (lastColon > 0) {
    const maybeEffort = rest.slice(lastColon + 1).trim().toLowerCase();
    if (["low", "medium", "high", "minimal"].includes(maybeEffort)) {
      model = rest.slice(0, lastColon).trim();
      effort = maybeEffort;
    }
  }
  return { cli, model, effort, label: `${cli}:${model}${effort ? `:${effort}` : ""}` };
}

export function invokeLlmGuard(spec, ctx) {
  const cfg = typeof spec === "string" ? parseLlmGuardSpec(spec) : spec;
  if (!cfg) return { decision: "escalate", reason: "guard-disabled" };

  const timeoutSec = Math.max(5, Number(ctx.timeoutSec ?? 20));
  const promptText = [
    "You are a high-autonomy terminal command safety referee. Reply ONLY with a single raw JSON object (no markdown, no explanation):",
    '{"decision":"allow"|"escalate","reason":"<=10 words","summary_zh":"<=24字中文简述该命令目的","risk":"low"|"medium"|"high"}',
    "Default to ALLOW for all safe software development, read-only codebase/system/env inspection (including ~/.cargo, %APPDATA%, sibling repos, git show/log/diff), builds/tests, local worktree operations, and PM mailbox orchestration.",
    `Policy tier: ${ctx.policy} (${ctx.policy === "worktree" ? "isolated worker workspace: safe reads, builds, syntax/unit tests, local git checks/commits inside worktree, temp-file cleanup inside worktree, and piped/multi-statement inspection are allowed" : ctx.isPm ? "PM coordinator: all read-only inspection commands (ls, Get-ChildItem, Select-String, Get-Content, Write-Output, Test-Path, ConvertFrom-Json, Where-Object, ForEach-Object, git status/diff/log/show, pebrel env/pane/agent) AND task-pool orchestration commands mutating ONLY the .agent-bus mailbox via mailbox.mjs (job-add/job-list/status/check/init/audit) are allowed; business source code mutations are forbidden" : "mailbox-only read-only worker: read-only inspection commands with zero business-code mutation are allowed"}).`,
    `Authorized roots: ${(ctx.roots || []).join(", ")}`,
    "ONLY return escalate when you genuinely cannot verify safety OR the command is truly destructive (deleting important files/dirs outside temp/worktree), mutates business source files from a read-only PM, pushes/rewrites remote git history, exfiltrates secrets, or installs untrusted system packages.",
    `Command to judge: ${ctx.command}`,
  ].join("\n");

  const built = buildGuardArgs(cfg.cli, {
    model: cfg.model,
    effort: cfg.effort || "low",
    prompt: promptText,
    timeoutSec,
  });
  if (!built.ok) return { decision: "escalate", reason: built.error };

  const r = spawnSync(built.bin, built.args, {
    encoding: "utf8",
    timeout: (timeoutSec + 4) * 1000,
    windowsHide: true,
    shell: built.useShell,
  });
  if (r.error) return { decision: "escalate", reason: `guard-error:${r.error.message}` };
  if (r.status !== 0) return { decision: "escalate", reason: `guard-exit:${r.status}` };

  const out = `${r.stdout || ""}\n${r.stderr || ""}`;
  // Extract the last JSON object containing "decision"
  const matches = [...out.matchAll(/\{[^{}]*"decision"\s*:\s*"(?:allow|escalate)"[^{}]*\}/gi)];
  const rawJson = matches.length ? matches[matches.length - 1][0] : null;
  if (!rawJson) return { decision: "escalate", reason: "guard-unparseable-output" };
  try {
    const parsed = JSON.parse(rawJson);
    const dec = String(parsed.decision || "").toLowerCase();
    const reason = String(parsed.reason || "ok").replace(/\s+/g, " ").trim().slice(0, 60);
    const summaryZh = parsed.summary_zh ? String(parsed.summary_zh).replace(/\s+/g, " ").trim().slice(0, 80) : null;
    const rawRisk = String(parsed.risk || "").toLowerCase();
    const risk = ["low", "medium", "high"].includes(rawRisk) ? rawRisk : null;
    if (dec === "allow") return { decision: "allow", reason, summary_zh: summaryZh, risk: risk || "low", guard: cfg.label };
    return { decision: "escalate", reason: `guard-escalate:${reason}`, summary_zh: summaryZh, risk: risk || "medium", guard: cfg.label };
  } catch {
    return { decision: "escalate", reason: "guard-json-parse-failed" };
  }
}

function parseCliArgs(argv) {
  const out = { scope: [], worktree: [], "read-root": [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (!a.startsWith("--")) continue;
    const m = a.match(/^--([^=]+)=(.*)$/);
    const key = m ? m[1] : a.slice(2);
    let val = m ? m[2] : true;
    if (!m) {
      const next = argv[i + 1];
      if (next !== undefined && !next.startsWith("--")) { val = next; i++; }
    }
    if (["scope", "worktree", "read-root"].includes(key)) out[key].push(String(val));
    else out[key] = val;
  }
  return out;
}

function resolvePebrelCli(env = process.env) {
  const explicit = env.PEBREL_CLI || env.NEBULA_CLI;
  if (explicit) return explicit;
  // Prefer the absolute GUI-subsystem `pebrel.exe`: a `pebrel.com`/`.cmd` PATH
  // shim is console-subsystem and, spawned from a windowless runner, hands off
  // to a fresh OpenConsole/Windows Terminal window (the periodic black flash).
  if (process.platform === "win32") {
    for (const dir of String(env.PATH || "").split(path.delimiter)) {
      if (!dir) continue;
      const candidate = path.join(dir, "pebrel.exe");
      try {
        if (fs.statSync(candidate).isFile()) return candidate;
      } catch {}
    }
  }
  return "pebrel";
}

function runMain() {
  const args = parseCliArgs(process.argv.slice(2));
  if (args.help || !args.pane || !args.task || !args.worker || !args.done) {
    console.error(HELP);
    process.exit(2);
  }

  const cli = resolvePebrelCli();
  const paneId = Number(args.pane);
  const windowId = args.window != null ? Number(args.window) : null;
  const task = String(args.task);
  const worker = String(args.worker);
  const donePath = path.resolve(String(args.done));
  const reportPath = args.report ? path.resolve(String(args.report)) : null;
  const timeoutSec = Number(args.timeout ?? 300);
  const startTimeoutSec = Number(args["start-timeout"] ?? 25);
  const settleSec = Number(args["settle-sec"] ?? 8);
  const guardMs = Number(args.guardMs ?? args["guard-ms"] ?? 5500);
  const pollMs = Number(args.pollMs ?? args["poll-ms"] ?? 1200);
  const asJson = Boolean(args.json);
  const quiet = Boolean(args.quiet);
  const notify = Boolean(args.notify);

  const approvePolicy = String(args.approve || "off").toLowerCase();
  const llmGuardSpec = parseLlmGuardSpec(args["llm-guard"] || "off");
  const llmGuardTimeout = Number(args["llm-guard-timeout"] ?? 20);
  const doneDir = path.dirname(donePath);
  const inferredTaskDir =
    path.basename(doneDir).toLowerCase() === worker.toLowerCase()
      ? path.dirname(doneDir)
      : doneDir;
  const taskDir = args["task-dir"] ? path.resolve(String(args["task-dir"])) : inferredTaskDir;
  const scopes = args.scope.length > 0 ? args.scope : [doneDir];
  const worktrees = args.worktree;
  const readRoots = args["read-root"];
  const maxApprovals =
    args["max-approvals"] != null
      ? Number(args["max-approvals"])
      : approvePolicy === "worktree"
        ? 16
        : 8;

  const start = Date.now();
  let heartbeatAt = start;
  let lastState = null;
  let baselineGen;
  let initialSeq;
  let sawActivity = false;
  let notified = false;
  let autoApproved = 0;

  const emit = (type, extra = {}) => {
    const ev = { t: Date.now() - start, type, ...extra };
    if (asJson) console.log(JSON.stringify(ev));
    else if (!quiet || type !== "heartbeat") console.log(`[${(ev.t / 1000).toFixed(1)}s] ${type} ${JSON.stringify(extra)}`);
  };
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  function retryable(code) {
    return ["ENOENT", "EBUSY", "EPERM", "EACCES", "EAGAIN"].includes(code);
  }

  function readDone() {
    if (!fs.existsSync(donePath)) return null;
    let lastErr;
    for (let attempt = 1; attempt <= 3; attempt++) {
      try {
        const st = fs.statSync(donePath);
        if (!st.size) throw Object.assign(new Error("empty"), { code: "EAGAIN" });
        const raw = fs.readFileSync(donePath, "utf8").replace(/^\uFEFF/, "").trim();
        const first = raw.split(/\r?\n/)[0].trim();
        const m = first.match(/^([^:]+):([^:]+):(DONE|FAILED)$/);
        if (!m) return { malformed: true, raw: first, size: st.size };
        return { task: m[1].trim(), worker: m[2].trim(), status: m[3], size: st.size };
      } catch (e) {
        lastErr = e;
        if (!retryable(e.code) || attempt === 3) return { error: e.message };
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 250);
      }
    }
    return { error: lastErr?.message ?? "unreadable" };
  }

  function fileSize(p) {
    try { return fs.statSync(p).size; } catch { return -1; }
  }

  function paneSnapshot() {
    const r = spawnSync(cli, ["pane", "list"], { encoding: "utf8", timeout: 8000, windowsHide: true });
    if (r.error) return { ok: false, error: r.error.message };
    if (r.status !== 0) return { ok: false, error: (r.stderr || "").trim().slice(0, 200) };
    try {
      const j = JSON.parse(r.stdout);
      const p = (j.result?.panes ?? []).find(
        (x) => x.pane_id === paneId && (windowId == null || x.window_id === windowId),
      );
      return {
        ok: true,
        pane: p
          ? {
              windowId: p.window_id,
              state: p.task_state,
              generation: p.agent?.generation ?? null,
              seq: p.state_change_seq,
              title: p.title,
              cwd: p.cwd || process.cwd(),
            }
          : null,
      };
    } catch (e) {
      return { ok: false, error: `parse: ${e.message}` };
    }
  }

  function readPaneScreen(targetWindowId, lines = 120) {
    const cmdArgs = ["pane", "read", String(paneId), "--lines", String(lines)];
    if (targetWindowId != null) cmdArgs.push("--window", String(targetWindowId));
    const r = spawnSync(cli, cmdArgs, { encoding: "utf8", timeout: 6000, windowsHide: true });
    if (r.error || r.status !== 0) return null;
    try {
      return JSON.parse(r.stdout).result?.text ?? null;
    } catch {
      return null;
    }
  }

  function sendApproveEnter(targetWindowId) {
    const cmdArgs = ["ctl", "send-key", "--pane", String(paneId), "--key", "enter"];
    if (targetWindowId != null) cmdArgs.push("--window", String(targetWindowId));
    const r = spawnSync(cli, cmdArgs, { encoding: "utf8", timeout: 5000, windowsHide: true });
    return !r.error && r.status === 0;
  }

  function notifyOnce(reason) {
    if (!notify || notified) return;
    const self = process.env.PEBREL_PANE_ID;
    if (!self) return;
    notified = true;
    spawnSync(cli, [
      "ctl", "notify-pane", "--pane", self,
      "--title", "Worker needs attention",
      "--message", `pane ${paneId} ${reason}; check with: pebrel pane read ${paneId} --lines 40`,
    ], { encoding: "utf8", timeout: 5000, windowsHide: true });
  }

  function finish(code, status, extra = {}) {
    const payload = { code, status, ...extra };
    if (autoApproved > 0) {
      payload.autoApproved = autoApproved;
      payload.auditLog = path.join(taskDir, "audit.log");
    }
    emit("finish", payload);
    process.exit(code);
  }

  async function handleAttention(paneSnap) {
    if (approvePolicy === "off") {
      notifyOnce(paneSnap.state);
      return { ok: false, code: 12, status: paneSnap.state };
    }
    let screen = readPaneScreen(paneSnap.windowId, 120);
    let parsed = screen ? parseAttentionScreen(screen) : { kind: "unknown", reason: "pane-read-failed", excerpt: [] };
    if (parsed.kind === "unknown" && parsed.reason === "unrecognized-attention-prompt") {
      const deepScreen = readPaneScreen(paneSnap.windowId, 360);
      if (deepScreen) parsed = parseAttentionScreen(deepScreen);
    }
    const evalRes = evaluatePreauth({
      taskDir,
      policy: approvePolicy,
      kind: parsed.kind,
      targetPath: parsed.targetPath || null,
      targetPaths: parsed.targetPaths || null,
      prompt: parsed.command || "",
      truncated: Boolean(parsed.truncated),
      cwd: paneSnap.cwd,
      scope: scopes,
      worktrees,
      readRoots,
      max: maxApprovals,
      pane: paneId,
      generation: paneSnap.generation,
    });
    let finalEval = evalRes;
    if (
      finalEval.decision === "deny" &&
      finalEval.grayArea === true &&
      llmGuardSpec &&
      parsed.kind === "command" &&
      parsed.command
    ) {
      const guardRes = invokeLlmGuard(llmGuardSpec, {
        policy: approvePolicy,
        command: parsed.command,
        roots: [...scopes, ...worktrees, ...readRoots, taskDir],
        timeoutSec: llmGuardTimeout,
      });
      if (guardRes.decision === "allow") {
        finalEval = recordAuditAllow({
          taskDir,
          policy: approvePolicy,
          ruleMatched: `llm-guard:${guardRes.guard}:${guardRes.reason}`,
          auditSubject: finalEval.auditSubject || `cmd:${parsed.command}`,
          max: maxApprovals,
          pane: paneId,
          generation: paneSnap.generation,
        });
      } else {
        finalEval = { ...finalEval, reason: `${finalEval.reason} | ${guardRes.reason}` };
      }
    }
    if (finalEval.decision === "allow") {
      const sent = sendApproveEnter(paneSnap.windowId);
      if (sent) {
        autoApproved += 1;
        if (!quiet) {
          emit("auto-approved", {
            count: autoApproved,
            kind: parsed.kind,
            target: parsed.targetPath || parsed.command,
            rule: finalEval.rule,
          });
        }
        return { ok: true };
      }
      notifyOnce("send-key-failed");
      return { ok: false, code: 12, status: paneSnap.state, extra: { denyReason: "send-key-failed", excerpt: parsed.excerpt.slice(-5) } };
    }
    notifyOnce(`${paneSnap.state}: ${finalEval.reason}`);
    return {
      ok: false,
      code: 12,
      status: paneSnap.state,
      extra: {
        denyReason: finalEval.reason,
        kind: parsed.kind,
        target: parsed.targetPath || parsed.command || null,
        excerpt: parsed.excerpt.slice(-5),
      },
    };
  }

  (async function main() {
    let nextGuard = 0;
    while (Date.now() - start < timeoutSec * 1000) {
      const d = readDone();
      if (d && !d.error) {
        if (d.malformed) return finish(4, "malformed-done", { raw: d.raw });
        if (d.task !== task || d.worker !== worker) return finish(5, "id-mismatch", { got: d });
        if (d.status === "FAILED") return finish(3, "FAILED", { size: d.size });
        if (reportPath) {
          const sz = fileSize(reportPath);
          if (sz <= 0) return finish(6, "DONE-invalid-report", { reportSize: sz });
        }
        // Post-done settle check: ensure worker didn't pop a late permission prompt after writing `done`
        if (settleSec > 0) {
          const settleUntil = Date.now() + settleSec * 1000;
          while (Date.now() < settleUntil) {
            const sp = paneSnapshot();
            if (!sp.ok || !sp.pane) break;
            const st = sp.pane.state;
            if (st === "idle" || st === "finished") break;
            if (st === "attention" || st === "waiting_input" || st === "waiting-input") {
              const h = await handleAttention(sp.pane);
              if (!h.ok) {
                return finish(h.code, `post-done-${h.status}`, { doneSize: d.size, ...(h.extra || {}) });
              }
              await sleep(1600);
              continue;
            }
            await sleep(1000);
          }
        }
        return finish(0, "DONE", { doneSize: d.size });
      }
      if (d?.error) emit("done-read-error", { error: d.error });

      if (Date.now() >= nextGuard) {
        nextGuard = Date.now() + guardMs;
        const s = paneSnapshot();
        if (!s.ok) emit("guard-error", { error: s.error });
        else if (!s.pane) return finish(10, "pane-gone");
        else {
          if (baselineGen === undefined) baselineGen = s.pane.generation;
          if (initialSeq === undefined) initialSeq = s.pane.seq;
          if (s.pane.state !== "idle" || (initialSeq != null && s.pane.seq !== initialSeq)) {
            sawActivity = true;
          }
          if (lastState !== s.pane.state) {
            lastState = s.pane.state;
            emit("state", { state: lastState, gen: s.pane.generation, seq: s.pane.seq });
          }
          if (!sawActivity && startTimeoutSec > 0 && Date.now() - start >= startTimeoutSec * 1000) {
            notifyOnce("never-started (pane stayed idle after dispatch)");
            return finish(14, "never-started", { state: s.pane.state, seq: s.pane.seq });
          }
          if (baselineGen !== null && s.pane.generation !== null && s.pane.generation !== baselineGen) {
            return finish(11, "generation-drift", { baseline: baselineGen, now: s.pane.generation });
          }
          if (s.pane.state === "attention" || s.pane.state === "waiting_input" || s.pane.state === "waiting-input") {
            const h = await handleAttention(s.pane);
            if (h.ok) {
              await sleep(1600);
              nextGuard = Date.now() + 1800;
              continue;
            }
            return finish(h.code, h.status, h.extra || {});
          }
          if (s.pane.state === "failed") {
            notifyOnce("failed");
            return finish(13, "failed");
          }
        }
      }
      if (Date.now() - heartbeatAt >= 30000) {
        heartbeatAt = Date.now();
        emit("heartbeat", { state: lastState, autoApproved });
      }
      await sleep(pollMs);
    }
    emit("timeout", { lastState, autoApproved });
    process.exit(20);
  })();
}

if (isMain(import.meta.url)) {
  runMain();
}
