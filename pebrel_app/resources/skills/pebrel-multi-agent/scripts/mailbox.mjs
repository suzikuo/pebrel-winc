#!/usr/bin/env node
// File-mailbox helper: init task dirs, verify completion, append audit lines.
import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";

const NAME_RE = /^[A-Za-z0-9._-]+$/;

function fail(msg, code = 2) { console.error(msg); process.exit(code); }

function parseArgs(argv) {
  const out = { _: [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (!a.startsWith("--")) { out._.push(a); continue; }
    const m = a.match(/^--([^=]+)=(.*)$/);
    if (m) { out[m[1]] = m[2]; continue; }
    const key = a.slice(2);
    const next = argv[i + 1];
    if (next !== undefined && !next.startsWith("--")) { out[key] = next; i++; } else { out[key] = true; }
  }
  return out;
}

function checkName(name, label) {
  if (!name || !NAME_RE.test(name)) fail(`${label} must match ${NAME_RE}: got ${JSON.stringify(name)}`);
}

function readDone(donePath) {
  try {
    const st = fs.statSync(donePath);
    if (!st.size) return { error: "empty" };
    const raw = fs.readFileSync(donePath, "utf8").replace(/^\uFEFF/, "").trim();
    const first = raw.split(/\r?\n/)[0].trim();
    const m = first.match(/^([^:]+):([^:]+):(DONE|FAILED)$/);
    if (!m) return { malformed: true, raw: first };
    return { task: m[1].trim(), worker: m[2].trim(), status: m[3], size: st.size };
  } catch (e) {
    return { error: e.code === "ENOENT" ? "not-found" : e.message };
  }
}

function cmdInit(args) {
  const root = args.root ? path.resolve(String(args.root)) : null;
  if (!root) fail("init requires --root <repo>");
  const task = String(args.task ?? "");
  checkName(task, "task-id");
  const workers = String(args.workers ?? "").split(",").map((s) => s.trim()).filter(Boolean);
  workers.forEach((w) => checkName(w, "worker"));
  const taskDir = path.join(root, ".agent-bus", task);
  fs.mkdirSync(taskDir, { recursive: true });
  for (const w of workers) fs.mkdirSync(path.join(taskDir, w), { recursive: true });

  let excludePath = null;
  if (!args["no-exclude"]) {
    const r = spawnSync("git", ["-C", root, "rev-parse", "--git-path", "info/exclude"], { encoding: "utf8", windowsHide: true, timeout: 5000 });
    if (r.status === 0) {
      const rel = r.stdout.trim();
      excludePath = path.isAbsolute(rel) ? rel : path.join(root, rel);
      try {
        fs.mkdirSync(path.dirname(excludePath), { recursive: true });
        const cur = fs.existsSync(excludePath) ? fs.readFileSync(excludePath, "utf8") : "";
        if (!/^\s*\.agent-bus\/?\s*$/m.test(cur)) {
          fs.writeFileSync(excludePath, `${cur}${cur && !cur.endsWith("\n") ? "\n" : ""}.agent-bus/\n`, "utf8");
        }
      } catch (e) { excludePath = `error: ${e.message}`; }
    }
  }
  console.log(JSON.stringify({ ok: true, taskDir, workers, excludePath }, null, 2));
}

function cmdCheck(args) {
  const taskDir = args["task-dir"] ? path.resolve(String(args["task-dir"])) : null;
  if (!taskDir) fail("check requires --task-dir <dir>");
  const task = String(args.task ?? "");
  const worker = String(args.worker ?? "");
  checkName(task, "task-id");
  checkName(worker, "worker");
  const donePath = path.resolve(String(args.done ?? path.join(taskDir, "done")));
  const reportPath = path.resolve(String(args.report ?? path.join(taskDir, "report.md")));
  const out = { task, worker, donePath, reportPath };

  const d = readDone(donePath);
  if (d.error || d.malformed || d.task !== task || d.worker !== worker) {
    Object.assign(out, { ok: false, status: "incomplete", detail: d });
    console.log(JSON.stringify(out, null, 2));
    process.exit(d.malformed ? 4 : d.error === "empty" ? 4 : 7);
  }
  out.status = d.status;
  if (d.status === "FAILED") {
    Object.assign(out, { ok: false, detail: "worker reported FAILED" });
    console.log(JSON.stringify(out, null, 2));
    process.exit(3);
  }
  const size = (() => { try { return fs.statSync(reportPath).size; } catch { return -1; } })();
  out.reportBytes = size;
  if (size <= 0) {
    Object.assign(out, { ok: false, detail: "DONE requires report.md >0B" });
    console.log(JSON.stringify(out, null, 2));
    process.exit(6);
  }
  Object.assign(out, { ok: true });
  console.log(JSON.stringify(out, null, 2));
  process.exit(0);
}

function cmdAudit(args) {
  const taskDir = args["task-dir"] ? path.resolve(String(args["task-dir"])) : null;
  if (!taskDir) fail("audit requires --task-dir <dir>");
  let prompt = args["prompt-file"]
    ? fs.readFileSync(path.resolve(String(args["prompt-file"])), "utf8")
    : String(args.prompt ?? "");
  prompt = prompt.trim();
  if (!prompt) fail("audit requires --prompt or --prompt-file");
  const rule = String(args.rule ?? "pre-authorized");
  const esc = (s) => s.replace(/\\/g, "\\\\").replace(/"/g, '\\"').replace(/\r?\n/g, "\\n");
  const line = `${new Date().toISOString()} | pane=${args.pane ?? "?"} | gen=${args.generation ?? "?"} | prompt="${esc(prompt)}" | rule="${esc(rule)}"`;
  fs.mkdirSync(taskDir, { recursive: true });
  fs.appendFileSync(path.join(taskDir, "audit.log"), `${line}\n`, "utf8");
  console.log(JSON.stringify({ ok: true, line }, null, 2));
}

function cmdStatus(args) {
  const taskDir = args["task-dir"] ? path.resolve(String(args["task-dir"])) : null;
  if (!taskDir) fail("status requires --task-dir <dir>");
  const manifestPath = path.join(taskDir, "manifest.json");
  let manifest = null;
  try { manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8")); } catch {}

  const cli = process.env.PEBREL_CLI || process.env.NEBULA_CLI || "pebrel";
  const paneMap = new Map();
  try {
    const pr = spawnSync(cli, ["pane", "list"], { encoding: "utf8", timeout: 6000, windowsHide: true });
    if (pr.status === 0) {
      for (const p of JSON.parse(pr.stdout).result?.panes || []) {
        paneMap.set(Number(p.pane_id), p);
      }
    }
  } catch {}

  const workers = (manifest?.workers || []).map((w) => {
    const wid = String(w.id || "");
    const donePath = path.join(taskDir, wid, "done");
    const reportPath = path.join(taskDir, wid, "report.md");
    const d = readDone(donePath);
    const reportBytes = (() => { try { return fs.statSync(reportPath).size; } catch { return 0; } })();
    const pane = w.pane_id != null ? paneMap.get(Number(w.pane_id)) : null;
    return {
      id: wid,
      role: w.role || wid,
      role_tag: w.role_tag || null,
      state: w.state || "unknown",
      current_job: w.current_job || null,
      pane_id: w.pane_id ?? null,
      pane_state: pane?.task_state ?? null,
      pane_seq: pane?.state_change_seq ?? null,
      done: d.status || null,
      report_bytes: reportBytes,
    };
  });

  const payload = {
    ok: true,
    task_id: manifest?.task_id || path.basename(taskDir),
    mode: manifest?.mode || (Array.isArray(manifest?.jobs) && manifest.jobs.length > 0 ? "pool" : "direct"),
    workers,
  };
  if (Array.isArray(manifest?.jobs) && manifest.jobs.length > 0) {
    payload.jobs = summarizeJobs(taskDir, manifest.jobs);
  }
  console.log(JSON.stringify(payload, null, 2));
}

function summarizeJobs(taskDir, jobs) {
  const stateById = new Map();
  for (const j of jobs) stateById.set(String(j.id || ""), String(j.state || "queued"));
  return jobs.map((j) => {
    const jid = String(j.id || "");
    const doneRel = j.done || path.join("jobs", jid, "done");
    const reportRel = j.report || path.join("jobs", jid, "report.md");
    const briefRel = j.brief || path.join("jobs", jid, "brief.md");
    const donePath = path.isAbsolute(doneRel) ? doneRel : path.join(taskDir, doneRel);
    const reportPath = path.isAbsolute(reportRel) ? reportRel : path.join(taskDir, reportRel);
    const briefPath = path.isAbsolute(briefRel) ? briefRel : path.join(taskDir, briefRel);
    const d = readDone(donePath);
    const reportBytes = (() => { try { return fs.statSync(reportPath).size; } catch { return 0; } })();
    const briefBytes = (() => { try { return fs.statSync(briefPath).size; } catch { return 0; } })();
    const deps = Array.isArray(j.depends_on) ? j.depends_on : [];
    const effectiveState = d.status === "DONE" ? "done" : d.status === "FAILED" ? "failed" : j.state || "queued";
    const blocked =
      effectiveState === "queued" &&
      deps.length > 0 &&
      deps.some((dep) => !["done", "finished", "verified"].includes(String(stateById.get(dep) || "queued")));
    return {
      id: jid,
      title: j.title || jid,
      role: j.role || "dev",
      priority: j.priority ?? 100,
      state: blocked ? "blocked" : effectiveState,
      assigned_to: j.assigned_to || null,
      assigned_pane: j.assigned_pane ?? null,
      depends_on: deps,
      brief_bytes: briefBytes,
      report_bytes: reportBytes,
      done: d.status || null,
    };
  });
}

function writeJsonAtomic(filePath, obj) {
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  const tmp = `${filePath}.${process.pid}.tmp`;
  fs.writeFileSync(tmp, `${JSON.stringify(obj, null, 2)}\n`, "utf8");
  fs.renameSync(tmp, filePath);
}

function cmdJobAdd(args) {
  const taskDir = args["task-dir"] ? path.resolve(String(args["task-dir"])) : null;
  if (!taskDir) fail("job-add requires --task-dir <dir>");
  const jobId = String(args.id ?? "").trim();
  checkName(jobId, "job-id");
  const title = String(args.title || jobId).trim();
  const role = String(args.role || "dev").trim();
  const priority = args.priority != null ? Number(args.priority) : 100;
  const dependsOn = String(args.depends ?? args["depends-on"] ?? "")
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);

  const jobDir = path.join(taskDir, "jobs", jobId);
  fs.mkdirSync(jobDir, { recursive: true });

  const briefRel = String(args.brief || `jobs/${jobId}/brief.md`).replace(/\\/g, "/");
  const reportRel = String(args.report || `jobs/${jobId}/report.md`).replace(/\\/g, "/");
  const doneRel = String(args.done || `jobs/${jobId}/done`).replace(/\\/g, "/");

  const manifestPath = path.join(taskDir, "manifest.json");
  let manifest = null;
  try { manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8")); } catch {}
  if (!manifest || typeof manifest !== "object") {
    manifest = {
      task_id: path.basename(taskDir),
      title: path.basename(taskDir),
      mode: "pool",
      state: "running",
      workers: [],
      jobs: [],
    };
  }
  if (!manifest.mode) manifest.mode = "pool";
  if (!Array.isArray(manifest.jobs)) manifest.jobs = [];

  const idx = manifest.jobs.findIndex((j) => String(j.id || "") === jobId);
  const existing = idx >= 0 ? manifest.jobs[idx] : null;
  const entry = {
    id: jobId,
    title,
    role,
    priority: Number.isFinite(priority) ? priority : 100,
    brief: briefRel,
    report: reportRel,
    done: doneRel,
    depends_on: dependsOn,
    state: existing?.state && existing.state !== "queued" ? existing.state : "queued",
    assigned_to: existing?.assigned_to ?? null,
    assigned_pane: existing?.assigned_pane ?? null,
    assigned_at: existing?.assigned_at ?? null,
    completed_at: existing?.completed_at ?? null,
  };
  if (idx >= 0) manifest.jobs[idx] = entry;
  else manifest.jobs.push(entry);
  manifest.updated_at = new Date().toISOString();
  writeJsonAtomic(manifestPath, manifest);

  console.log(
    JSON.stringify(
      {
        ok: true,
        action: idx >= 0 ? "updated" : "added",
        job: entry,
        briefPath: path.join(taskDir, briefRel).replace(/\\/g, "/"),
        reportPath: path.join(taskDir, reportRel).replace(/\\/g, "/"),
        donePath: path.join(taskDir, doneRel).replace(/\\/g, "/"),
      },
      null,
      2,
    ),
  );
}

function cmdJobList(args) {
  const taskDir = args["task-dir"] ? path.resolve(String(args["task-dir"])) : null;
  if (!taskDir) fail("job-list requires --task-dir <dir>");
  const manifestPath = path.join(taskDir, "manifest.json");
  let manifest = null;
  try { manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8")); } catch {}
  const jobs = Array.isArray(manifest?.jobs) ? summarizeJobs(taskDir, manifest.jobs) : [];
  console.log(JSON.stringify({ ok: true, task_id: manifest?.task_id || path.basename(taskDir), count: jobs.length, jobs }, null, 2));
}

const argv = process.argv.slice(2);
const cmd = argv[0];
const args = parseArgs(argv.slice(1));
if (cmd === "init") cmdInit(args);
else if (cmd === "check") cmdCheck(args);
else if (cmd === "status") cmdStatus(args);
else if (cmd === "job-add") cmdJobAdd(args);
else if (cmd === "job-list") cmdJobList(args);
else if (cmd === "audit") cmdAudit(args);
else {
  console.error(`Usage:
  node mailbox.mjs init     --root <repo> --task <id> [--workers a,b] [--no-exclude]
  node mailbox.mjs check    --task-dir <dir> --task <id> --worker <name> [--report <path>] [--done <path>]
  node mailbox.mjs status   --task-dir <dir>
  node mailbox.mjs job-add  --task-dir <dir> --id <job-id> --title "<title>" [--role dev] [--priority 100] [--depends a,b]
  node mailbox.mjs job-list --task-dir <dir>
  node mailbox.mjs audit    --task-dir <dir> --pane <id> --generation <n> --prompt "<full prompt>" --rule "<rule>"

check exit codes: 0 DONE ok, 3 FAILED, 4 malformed/empty done, 6 DONE but report <=0B, 7 not complete.`);
  process.exit(2);
}