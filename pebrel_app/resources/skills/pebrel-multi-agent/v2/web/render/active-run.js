// Shared "active run" selection, ported from Pebrel's Rust teams_panel/format.rs.
// Runs that must never claim the progress slot even when they carry the newest
// queued jobs (the backlog lane is a parking lot, not a delivery run).
const BACKLOG_RUN = "backlog-roadmap";

const FINISHED_STATES = new Set(["done", "completed", "failed", "error", "cancelled"]);

function jobActivity(job) {
  return String(job?.updated_at || job?.assigned_at || job?.created_at || "");
}

// Runs with unfinished work win, the most recently active one first; when every
// business run is finished the freshest one still describes the project. Array
// order is never trusted because the hub sorts jobs by priority.
export function selectActiveRun(jobs) {
  const perRun = new Map();
  for (const job of Array.isArray(jobs) ? jobs : []) {
    const runId = String(job?.run_id || "");
    if (!runId || runId === BACKLOG_RUN) continue;
    let entry = perRun.get(runId);
    if (!entry) {
      entry = { runId, pending: false, activity: "" };
      perRun.set(runId, entry);
    }
    if (!FINISHED_STATES.has(String(job?.state || ""))) entry.pending = true;
    const activity = jobActivity(job);
    if (activity > entry.activity) entry.activity = activity;
  }
  const freshest = (pending) => {
    let best = null;
    for (const entry of perRun.values()) {
      if (entry.pending !== pending) continue;
      if (!best || entry.activity > best.activity || (entry.activity === best.activity && entry.runId > best.runId)) {
        best = entry;
      }
    }
    return best;
  };
  return (freshest(true) || freshest(false))?.runId || null;
}

function emptyCounts() {
  return { total: 0, done: 0, running: 0, assigned: 0, queued: 0, review: 0, failed: 0, other: 0 };
}

// Aggregate ALL non-cancelled, non-archived jobs in the task pool into the
// buckets the overview and detail progress bars render.
export function runProgress(snapshot) {
  const archivedRuns = new Set(
    (Array.isArray(snapshot?.runs) ? snapshot.runs : [])
      .filter((r) => String(r?.state || "") === "archived")
      .map((r) => String(r.id || ""))
  );
  const jobs = (Array.isArray(snapshot?.jobs) ? snapshot.jobs : []).filter(
    (job) => String(job?.state || "") !== "cancelled" && !archivedRuns.has(String(job?.run_id || ""))
  );
  if (jobs.length === 0) return null;
  const runId = selectActiveRun(jobs);
  const counts = emptyCounts();
  for (const job of jobs) {
    const state = String(job?.state || "");
    if (state === "done" || state === "completed") counts.done += 1;
    else if (state === "running") counts.running += 1;
    else if (state === "assigned") counts.assigned += 1;
    else if (state === "queued") counts.queued += 1;
    else if (state === "review") counts.review += 1;
    else if (state === "failed" || state === "error") counts.failed += 1;
    else counts.other += 1;
  }
  counts.total = counts.done + counts.running + counts.assigned + counts.queued + counts.review + counts.failed + counts.other;
  const run = runId ? (Array.isArray(snapshot?.runs) ? snapshot.runs : []).find((item) => item?.id === runId) : null;
  const title = String(run?.title || "");
  const pct = counts.total > 0 ? Math.round((counts.done / counts.total) * 100) : 0;
  return {
    runId: runId || "all",
    title: "全部任务",
    activeRunTitle: title,
    ...counts,
    pct,
    live: counts.running + counts.assigned,
    label: title ? `全部任务 · 当前 ${runId} (${title})` : "全部任务",
  };
}
