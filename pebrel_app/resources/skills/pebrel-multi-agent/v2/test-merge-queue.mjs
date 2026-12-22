import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { OrchStore } from "./db.mjs";
import { useOrchTestFixture } from "./orch-test-fixture.mjs";

const orchFixture = useOrchTestFixture();

const git = (cwd, ...args) => execFileSync("git", ["-C", cwd, ...args], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();

function fixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "pebrel-merge-test-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const repo = path.join(root, "repo");
  const busDir = path.join(root, ".agent-bus");
  fs.mkdirSync(repo);
  fs.mkdirSync(path.join(busDir, "v2"), { recursive: true });
  git(repo, "init", "-b", "main");
  git(repo, "config", "user.name", "Merge Queue Test");
  git(repo, "config", "user.email", "merge-test@example.invalid");
  git(repo, "commit", "--allow-empty", "-m", "base");
  return { root, repo, busDir };
}

async function daemonFor({ root, busDir }) {
  return orchFixture.standalone({ busDir, projectRoot: root, port: 0, enablePebrel: false });
}

test("explicit completion cannot create an unclaimable merge item", async (t) => {
  const info = fixture(t);
  const daemon = await daemonFor(info);
  try {
    daemon.store.enqueueJob({ id: "missing-worktree", run_id: "run" });
    await assert.rejects(daemon.merge.completeJob("missing-worktree", {
      enqueue_merge: true, repo_root: info.repo, branch: "feature", worktree: path.join(info.root, "missing"),
    }), { code: "worktree_missing", status: 409 });
    assert.equal(daemon.store.getJob("missing-worktree").state, "queued");
    assert.deepEqual(daemon.store.listMergeQueue(), []);
  } finally {
    await daemon.stop();
  }
});

test("startup marks a legacy pending item failed and an exact reviewed commit can replace it", async (t) => {
  const info = fixture(t);
  const { root, repo, busDir } = info;
  const store = new OrchStore(path.join(busDir, "v2", "state.sqlite"));
  const legacy = store.db.prepare(`INSERT INTO merge_queue
    (run_id, job_id, member_id, branch, worktree, status, created_at, updated_at)
    VALUES ('run', 'sidebar', 'dev', 'feature', 'old-worktree', 'pending', '', '')`).run().lastInsertRowid;
  store.close();

  git(repo, "branch", "side");
  fs.writeFileSync(path.join(repo, "shared.txt"), "base update\n");
  git(repo, "add", "shared.txt");
  git(repo, "commit", "-m", "advance main");
  const side = path.join(root, "side");
  git(repo, "worktree", "add", side, "side");
  fs.writeFileSync(path.join(side, "shared.txt"), "incoming change\n");
  git(side, "add", "shared.txt");
  git(side, "commit", "-m", "side change with a conflict");

  const worktree = path.join(root, "feature");
  git(repo, "worktree", "add", "-b", "feature", worktree);
  assert.throws(() => git(worktree, "merge", "side"));
  fs.writeFileSync(path.join(worktree, "shared.txt"), "reviewed resolution\n");
  git(worktree, "add", "shared.txt");
  git(worktree, "commit", "-m", "reviewed merge resolution");
  const reviewed = git(worktree, "rev-parse", "HEAD");
  fs.writeFileSync(path.join(worktree, "later.txt"), "later\n");
  git(worktree, "add", "later.txt");
  git(worktree, "commit", "-m", "unreviewed change");

  const daemon = await daemonFor(info);
  try {
    const [old] = daemon.store.listMergeQueue();
    assert.equal(old.status, "failed");
    assert.equal(old.note, "merge_requires_reenqueue_with_reviewed_commit");
    await assert.rejects(daemon.merge.retry(legacy, { source_sha: reviewed }), { code: "merge_requires_reenqueue" });
    daemon.store.enqueueJob({ id: "sidebar", run_id: "run" });
    const { merge } = await daemon.merge.completeJob("sidebar", {
      enqueue_merge: true, repo_root: repo, member_id: "dev", branch: "feature", worktree,
      source_sha: reviewed.slice(0, 10), base_branch: "main",
    });
    assert.equal(merge.source_sha, reviewed);
    await daemon.mergeWorker.drain(repo);
    const [, processed] = daemon.store.listMergeQueue();
    assert.equal(processed.status, "merged", processed.note);
    assert.equal(git(repo, "rev-parse", "HEAD"), reviewed);
    assert.equal(fs.readFileSync(path.join(repo, "shared.txt"), "utf8"), "reviewed resolution\n");
    assert.equal(fs.existsSync(path.join(repo, "later.txt")), false);
  } finally {
    await daemon.stop();
  }
});
