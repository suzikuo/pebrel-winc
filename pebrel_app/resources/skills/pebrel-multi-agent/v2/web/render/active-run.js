// Keep the delivery-job filters in sync with Pebrel's Rust teams_panel/format.rs.
const BACKLOG_RUN = "backlog-roadmap";

function isBacklog(job) {
  return job?.run_id === BACKLOG_RUN || job?.role === "backlog";
}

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
    if (!runId || isBacklog(job)) continue;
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

// Count delivery work across eligible runs. Backlog stays visible even when
// its run is archived and has no effect on the completion percentage.
export function runProgress(snapshot) {
  const runs = Array.isArray(snapshot?.runs) ? snapshot.runs : [];
  const excludedRuns = new Set(
    runs.filter((run) => run?.state === "archived" || run?.state === "cancelled").map((run) => run.id)
  );
  const jobs = Array.isArray(snapshot?.jobs) ? snapshot.jobs : [];
  const deliveryJobs = jobs.filter((job) => job && job.state !== "cancelled" && !isBacklog(job) && !excludedRuns.has(job.run_id));
  const backlog = jobs.filter((job) => isBacklog(job) && job.state === "queued").length;
  if (deliveryJobs.length === 0 && backlog === 0) return null;
  const runId = selectActiveRun(deliveryJobs);
  const counts = emptyCounts();
  for (const job of deliveryJobs) {
    const state = String(job?.state || "");
    if (state === "done" || state === "completed") counts.done += 1;
    else if (state === "running") counts.running += 1;
    else if (state === "assigned") counts.assigned += 1;
    else if (state === "queued") counts.queued += 1;
    else if (state === "review") counts.review += 1;
    else if (state === "failed" || state === "error") counts.failed += 1;
    else counts.other += 1;
  }
  counts.total = deliveryJobs.length;
  const run = runs.find((item) => item?.id === runId);
  const title = String(run?.title || "");
  const pct = counts.total > 0 ? Math.round((counts.done / counts.total) * 100) : 0;
  return {
    runId: runId || "all",
    title: "运行进度",
    activeRunTitle: title,
    ...counts,
    backlog,
    pct,
    live: counts.running + counts.assigned,
    label: title ? `业务任务 · 当前 ${runId} (${title})` : "业务任务",
  };
}
