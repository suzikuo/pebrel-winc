export function readRuns(db, limit = 50) {
  return db.prepare("SELECT * FROM runs ORDER BY updated_at DESC LIMIT ?").all(limit);
}

export function readJobs(db, runId = null) {
  const rows = runId
    ? db.prepare("SELECT * FROM jobs WHERE run_id = ? ORDER BY priority DESC, created_at ASC").all(String(runId))
    : db.prepare("SELECT * FROM jobs ORDER BY priority DESC, created_at ASC").all();
  return rows.map((row) => {
    let depends_on = [];
    try { if (row.depends_on_json) depends_on = JSON.parse(row.depends_on_json); } catch {}
    return { ...row, depends_on };
  });
}
