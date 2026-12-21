#!/usr/bin/env node
// P22-4a — MergeWorker serial merge engine (pure module, no daemon/MCP wiring).
//
// Consumes v2/merge_queue rows for one repo_root at a time:
//   Step 1  main repo branch/HEAD/dirty gate (waiting_clean_main polls)
//   Step 2  prepare the detached <repo>-wt/_merge slot
//   Step 3  git rebase <base_sha> inside the slot (main tree is never touched)
//   Step 4  verification gate (build-lock wrapped by default, 4KB truncated log)
//   Step 5  optimistic lock + `git merge --ff-only` into the main branch
//   Step 6  persist merged_sha, drop the per-job branch when safe, wake next item
//
// All side effects (process exec, notifications, time) are injected so the
// future daemon wiring job can reuse this untouched. No import-time work.

import fs from "node:fs";
import path from "node:path";
import { execFile } from "node:child_process";
import { fileURLToPath } from "node:url";

import { computeWorktreeLayout } from "./worktree.mjs";

const DEFAULT_BRANCH_PREFIX = "pebrel/";
const DEFAULT_CONTAINER_SUFFIX = "-wt";
const MERGE_SLOT_NAME = "_merge";
const VERIFY_OUTPUT_LIMIT = 4096;
const CONFLICT_BLOCK_LIMIT = 2048;
const CONFLICT_FILE_LIMIT = 5;
const CONFLICT_LINES_PER_FILE = 20;
const DEFAULT_CLEAN_MAIN_POLL_MS = 15_000;
const DEFAULT_VERIFY_TIMEOUT_MS = 300_000;
const DEFAULT_MAX_REBASE_ATTEMPTS = 2;

const MODULE_DIR = path.dirname(fileURLToPath(import.meta.url));

function isWindows() {
  return process.platform === "win32";
}

function samePath(a, b) {
  if (!a || !b) return false;
  const ra = path.resolve(String(a));
  const rb = path.resolve(String(b));
  return isWindows() ? ra.toLowerCase() === rb.toLowerCase() : ra === rb;
}

function safeFileSegment(text) {
  return (
    String(text ?? "")
      .replace(/[^a-zA-Z0-9._-]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 96) || "job"
  );
}

function tokenizeCommand(text) {
  const out = [];
  let cur = "";
  let quote = null;
  for (const ch of String(text)) {
    if (quote) {
      if (ch === quote) quote = null;
      else cur += ch;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      continue;
    }
    if (/\s/.test(ch)) {
      if (cur) {
        out.push(cur);
        cur = "";
      }
      continue;
    }
    cur += ch;
  }
  if (cur) out.push(cur);
  return out;
}

function tailTruncate(text, limit = VERIFY_OUTPUT_LIMIT) {
  const s = String(text ?? "");
  return s.length <= limit ? s : `…[truncated ${s.length - limit} chars]\n${s.slice(-limit)}`;
}

function compactCommandLabel(argv) {
  const shown = (Array.isArray(argv) ? argv : []).slice(0, 3).map(String);
  const extra = Array.isArray(argv) && argv.length > 3 ? ` …(+${argv.length - 3} args)` : "";
  return `${shown.join(" ")}${extra}`;
}

function branchPrefixOf(policy) {
  const raw = policy?.branch_prefix;
  if (!raw) return DEFAULT_BRANCH_PREFIX;
  const s = String(raw);
  return s.endsWith("/") ? s : `${s}/`;
}

function defaultRunCommand({ argv, cwd, env, timeoutMs = 120_000 } = {}) {
  return new Promise((resolve) => {
    if (!Array.isArray(argv) || argv.length === 0) {
      resolve({ code: 1, stdout: "", stderr: "empty_argv", timedOut: false });
      return;
    }
    const [cmd, ...args] = argv;
    execFile(
      cmd,
      args,
      {
        cwd: cwd || undefined,
        env: { ...process.env, ...(env || {}) },
        windowsHide: true,
        timeout: timeoutMs,
        maxBuffer: 16 * 1024 * 1024,
      },
      (err, stdout, stderr) => {
        const timedOut = Boolean(err && (err.killed || err.signal));
        const code = err ? (Number.isInteger(err.code) ? err.code : 1) : 0;
        resolve({ code, stdout: stdout || "", stderr: stderr || "", timedOut });
      },
    );
  });
}

// The reserved `_merge` slot is normalized away by computeWorktreeLayout (it is
// not a member id), so derive the container from a probe slot and swap the leaf.
export function mergeSlotPath(repoRoot, policy = {}) {
  if (!repoRoot) throw Object.assign(new Error("repo_root_required"), { code: "repo_root_required" });
  const probe = computeWorktreeLayout({ repoRoot, slotId: "merge", policy });
  const leaf = path.basename(probe.worktree).replace(/merge$/, MERGE_SLOT_NAME);
  return { container: path.dirname(probe.worktree), worktree: path.join(path.dirname(probe.worktree), leaf) };
}

function readConflictBlocks(slotPath, files) {
  const parts = [];
  let bytes = 0;
  for (const rel of files.slice(0, CONFLICT_FILE_LIMIT)) {
    let text;
    try {
      text = fs.readFileSync(path.join(slotPath, rel), "utf8");
    } catch {
      continue;
    }
    const picked = [];
    let inBlock = false;
    for (const line of text.split(/\r?\n/)) {
      if (!inBlock && line.startsWith("<<<<<<<")) inBlock = true;
      if (!inBlock) continue;
      picked.push(line);
      if (line.startsWith(">>>>>>>")) break;
      if (picked.length >= CONFLICT_LINES_PER_FILE) break;
    }
    if (picked.length === 0) continue;
    let block = picked.join("\n");
    const room = CONFLICT_BLOCK_LIMIT - bytes;
    if (room <= 40) break;
    const wrapped = `### ${rel}\n\`\`\`\n${block}\n\`\`\``;
    const chunk = wrapped.length <= room ? wrapped : `${wrapped.slice(0, room - 14)}\n…[裁剪]`;
    parts.push(chunk);
    bytes += chunk.length;
  }
  return { text: parts.join("\n\n"), bytes };
}

export class MergeWorker {
  constructor({
    db,
    policy = {},
    busRoot = null,
    runCommand = defaultRunCommand,
    log = null,
    onEvent = null,
    notifyMember = null,
    notifyPm = null,
    sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
    now = () => Date.now(),
    verifyCommands = null,
    verifyEnv = null,
    verifyTimeoutMs = null,
    maxRebaseAttempts = DEFAULT_MAX_REBASE_ATTEMPTS,
    maxRework = null,
    mainCleanPollMs = null,
    mainCleanPollMax = Infinity,
    buildLockPath = null,
  } = {}) {
    if (!db || typeof db.claimNextMergeItem !== "function") {
      throw Object.assign(new Error("db_required"), { code: "db_required" });
    }
    this.db = db;
    this.policy = policy || {};
    this.busRoot = busRoot;
    this._runCommand = runCommand || defaultRunCommand;
    this.log = log;
    this.onEvent = onEvent;
    this.notifyMember = notifyMember;
    this.notifyPm = notifyPm;
    this._sleep = sleep;
    this._now = now;
    this.verifyCommands = Array.isArray(verifyCommands) && verifyCommands.length ? verifyCommands : null;
    this.verifyEnv = verifyEnv || {};
    this.verifyTimeoutMs =
      verifyTimeoutMs != null && Number.isFinite(Number(verifyTimeoutMs))
        ? Number(verifyTimeoutMs)
        : policy?.verify_timeout_sec != null && Number.isFinite(Number(policy.verify_timeout_sec))
          ? Number(policy.verify_timeout_sec) * 1000
          : DEFAULT_VERIFY_TIMEOUT_MS;
    this.maxRebaseAttempts =
      Number.isFinite(Number(maxRebaseAttempts)) && Number(maxRebaseAttempts) > 0
        ? Number(maxRebaseAttempts)
        : DEFAULT_MAX_REBASE_ATTEMPTS;
    this.maxRework =
      maxRework != null && Number.isFinite(Number(maxRework))
        ? Number(maxRework)
        : policy?.max_rework != null && Number.isFinite(Number(policy.max_rework))
          ? Number(policy.max_rework)
          : 2;
    this.mainCleanPollMs =
      mainCleanPollMs != null && Number.isFinite(Number(mainCleanPollMs)) && Number(mainCleanPollMs) >= 0
        ? Number(mainCleanPollMs)
        : DEFAULT_CLEAN_MAIN_POLL_MS;
    this.mainCleanPollMax =
      mainCleanPollMax != null && Number.isFinite(Number(mainCleanPollMax))
        ? Number(mainCleanPollMax)
        : Infinity;
    this.buildLockPath = buildLockPath || path.resolve(MODULE_DIR, "..", "scripts", "build-lock.mjs");
    this._repoChains = new Map();
  }

  // ---------------- public API ----------------

  // One release/redeploy of the queue for a repo. Serialized per repo_root.
  async runOnce(repoRoot) {
    const repo = path.resolve(String(repoRoot));
    return this._withRepoLock(repo, () => this._runOnceLocked(repo));
  }

  // Drain every runnable item; stops early when the main repo is dirty.
  async drain(repoRoot) {
    const repo = path.resolve(String(repoRoot));
    return this._withRepoLock(repo, async () => {
      const processed = [];
      for (;;) {
        const item = await this._runOnceLocked(repo);
        if (!item) break;
        processed.push(item);
        if (item.status === "waiting_clean_main") break;
      }
      this._emit("merge.queue_idle", { repo_root: repo, processed: processed.length });
      return processed;
    });
  }

  // Fire-and-forget variant for the daemon to call without blocking its loop.
  kick(repoRoot) {
    return this.drain(repoRoot).catch((e) => {
      this._log({ level: "error", msg: "merge_worker_kick_failed", repo_root: String(repoRoot), error: String(e?.message || e) });
      return [];
    });
  }

  // ---------------- per-repo serialization ----------------

  async _withRepoLock(repo, fn) {
    const prev = this._repoChains.get(repo) || Promise.resolve();
    let release;
    const gate = new Promise((resolve) => {
      release = resolve;
    });
    this._repoChains.set(repo, gate);
    try {
      await prev.catch(() => {});
      return await fn();
    } finally {
      release();
      if (this._repoChains.get(repo) === gate) this._repoChains.delete(repo);
    }
  }

  // ---------------- queue intake ----------------

  async _runOnceLocked(repo) {
    let item = this.db.claimNextMergeItem(repo);
    if (!item) {
      const waiting = this.db.listMergeItems({ repoRoot: repo, status: "waiting_clean_main" });
      if (!waiting.length) return null;
      item = this.db.updateMergeItem(waiting[0].id, { status: "rebasing", note: "" });
    }
    try {
      return await this._processItem(item, repo);
    } catch (e) {
      return this._fail(item, "merge_worker_exception", {
        detail: String(e?.stack || e?.message || e),
        notify: true,
      });
    }
  }

  // ---------------- state machine ----------------

  async _processItem(claim, repo) {
    let item = claim;
    const policy = this.policy;
    const dirtyAction = policy.dirty_main_action || "block";
    const maxRounds = this.maxRebaseAttempts + 2;

    for (let round = 0; round < maxRounds; round += 1) {
      // ---- Step 1: main repo gate ----
      let main = await this._inspectMain(repo);
      if (!main.onBranch) {
        return this._fail(item, "main_repo_detached_head", { notify: true });
      }
      if (main.dirtyFiles.length > 0 && dirtyAction === "block") {
        item = await this._pauseForDirtyMain(item, repo, main);
        if (item.status === "waiting_clean_main") return item;
        main = await this._inspectMain(repo);
        if (!main.onBranch) return this._fail(item, "main_repo_detached_head", { notify: true });
      }
      const baseBranch = main.branch;
      if (item.base_branch !== "HEAD" && item.base_branch !== baseBranch) {
        return this._fail(item, "merge_target_branch_mismatch", { notify: true });
      }
      const baseSha = main.head;
      if (!baseSha) return this._fail(item, "main_repo_head_unresolved", { notify: true });

      item = this.db.updateMergeItem(item.id, {
        status: "rebasing",
        base_sha: baseSha,
        base_branch: baseBranch,
        completed_at: null,
        note: "",
      });
      this._emit("merge.rebasing", item);

      const sourceSha = await this._resolveSourceSha(repo, item);
      if (!sourceSha) return this._fail(item, "source_sha_unresolved", { notify: true });

      // ---- Step 2: prepare the _merge slot ----
      const slot = mergeSlotPath(repo, policy).worktree;
      const prep = await this._prepareMergeSlot(repo, slot, sourceSha);
      if (!prep.ok) {
        return this._fail(item, "merge_slot_prepare_failed", { detail: prep.error, notify: true });
      }

      // A fast-forward can land the reviewed tree verbatim, including merge resolutions.
      const canFastForward = await this._git(slot, ["merge-base", "--is-ancestor", baseSha, sourceSha]);
      if (canFastForward.code !== 0 && canFastForward.code !== 1) {
        return this._fail(item, "merge_ancestry_unreadable", { detail: canFastForward.stderr, notify: true });
      }
      if (canFastForward.code === 1) {
        const rebase = await this._git(slot, ["rebase", baseSha], { timeoutMs: 300_000 });
        if (rebase.code !== 0) {
          return this._handleRebaseFailure(item, repo, slot, {
            baseSha,
            baseBranch,
            stderr: rebase.stderr,
          });
        }
      }
      const rebasedSha = (await this._git(slot, ["rev-parse", "HEAD"])).stdout.trim();
      if (!rebasedSha) return this._fail(item, "rebased_sha_unresolved", { notify: true });

      // ---- Step 4: verification gate ----
      const plan = this._resolveVerifyPlan(item, repo);
      if (plan) {
        item = this.db.updateMergeItem(item.id, {
          status: "verifying",
          verify_cmd: plan.stored,
          verify_output: "",
        });
        this._emit("merge.verifying", item);
        const verdict = await this._runVerify(plan, slot);
        if (!verdict.ok) {
          return this._handleVerifyFailure(item, repo, { plan, verdict, baseSha, baseBranch });
        }
        item = this.db.updateMergeItem(item.id, { verify_output: tailTruncate(verdict.output) });
      }

      // ---- Step 5: optimistic lock + ff-only merge ----
      item = this.db.updateMergeItem(item.id, { status: "merging" });
      this._emit("merge.merging", item);
      let mainNow = await this._inspectMain(repo);
      if (!mainNow.onBranch) return this._fail(item, "main_repo_detached_head", { notify: true });
      if (mainNow.dirtyFiles.length > 0 && dirtyAction === "block") {
        item = await this._pauseForDirtyMain(item, repo, mainNow);
        if (item.status === "waiting_clean_main") return item;
        continue;
      }
      if (mainNow.branch !== baseBranch) {
        return this._fail(item, "merge_target_branch_mismatch", { notify: true });
      }
      if (mainNow.head !== baseSha) {
        if (Number(item.attempt_count) < this.maxRebaseAttempts) {
          item = this._bumpAttempt(item.id, "base_moved_retry");
          continue;
        }
        return this._fail(item, "base_branch_moving_too_fast", { notify: true });
      }
      const ff = await this._git(repo, ["merge", "--ff-only", rebasedSha], { timeoutMs: 120_000 });
      if (ff.code !== 0) {
        const after = await this._inspectMain(repo);
        if (after.onBranch && after.head !== baseSha && Number(item.attempt_count) < this.maxRebaseAttempts) {
          item = this._bumpAttempt(item.id, "ff_only_head_moved_retry");
          continue;
        }
        return this._fail(item, "ff_only_merge_failed", { detail: ff.stderr, notify: true });
      }

      // ---- Step 6: finish ----
      item = this.db.updateMergeItem(item.id, {
        status: "merged",
        merged_sha: rebasedSha,
        completed_at: new Date(this._now()).toISOString(),
        note: "",
      });
      this._emit("merge.merged", item);
      const branchCleanup = await this._cleanupJobBranch(repo, item);
      await this._safeNotify(this.notifyPm, {
        priority: "normal",
        kind: "merge_merged",
        job_id: item.job_id,
        run_id: item.run_id,
        merge_id: item.id,
        message: `[合入完成] job ${item.job_id} 已 ff-only 合入 ${baseBranch} @ ${rebasedSha.slice(0, 10)}`,
        branch_cleanup: branchCleanup,
      });
      return item;
    }
    return this._fail(item, "merge_retry_exhausted", { notify: true });
  }

  async _pauseForDirtyMain(item, repo, mainState) {
    const files = mainState.dirtyFiles.slice(0, 5).map((l) => l.trim());
    let row = this.db.updateMergeItem(item.id, {
      status: "waiting_clean_main",
      note: `main_dirty: ${files.join(", ")}`,
    });
    this._emit("merge.waiting_clean_main", row);
    await this._safeNotify(this.notifyPm, {
      priority: "normal",
      kind: "merge_waiting_clean_main",
      job_id: row.job_id,
      run_id: row.run_id,
      merge_id: row.id,
      message: `[合入暂停] 主仓存在未提交改动（${files.join(", ")}），${row.job_id} 等待主仓干净后再合入`,
    });
    for (let waited = 0; waited < this.mainCleanPollMax; waited += 1) {
      await this._sleep(this.mainCleanPollMs);
      const state = await this._inspectMain(repo);
      if (state.onBranch && state.dirtyFiles.length === 0) {
        return this.db.updateMergeItem(item.id, { status: "rebasing", note: "" });
      }
    }
    return row;
  }

  // ---------------- failure closed loops ----------------

  async _handleRebaseFailure(item, repo, slot, ctx) {
    const unmerged = await this._git(slot, ["diff", "--name-only", "--diff-filter=U"]);
    const files = unmerged.code === 0 ? unmerged.stdout.split(/\r?\n/).filter(Boolean) : [];
    const blocks = files.length ? readConflictBlocks(slot, files) : { text: "", bytes: 0 };
    await this._git(slot, ["rebase", "--abort"]);
    await this._git(slot, ["reset", "--hard", ctx.baseSha]);
    await this._git(slot, ["clean", "-fd"]);

    if (files.length === 0) {
      return this._fail(item, "rebase_failed", { detail: ctx.stderr, notify: true });
    }

    const attempt = Number(item.attempt_count) || 1;
    const summary = `rebase conflict on ${files.length} file(s): ${files.slice(0, CONFLICT_FILE_LIMIT).join(", ")}`;
    let row = this.db.updateMergeItem(item.id, {
      status: "conflict",
      conflict_files: files,
      conflict_summary: summary,
      verify_output: "",
    });
    this._emit("merge.conflict", row);
    const briefPath = this._writeBrief(
      row,
      `conflict-${safeFileSegment(row.job_id)}-${attempt}.md`,
      this._renderConflictBrief(row, { files, blocks, ctx, attempt }),
    );
    await this._routeRework(row, {
      stage: "conflict",
      briefPath,
      baseBranch: ctx.baseBranch,
      baseSha: ctx.baseSha,
      files,
    });
    row = this.db.updateMergeItem(row.id, { note: summary });
    return row;
  }

  async _handleVerifyFailure(item, repo, { plan, verdict, baseSha, baseBranch }) {
    const output = tailTruncate(verdict.output);
    const reason = verdict.timedOut ? "verify_timeout" : "verify_failed";
    let row = this.db.updateMergeItem(item.id, {
      status: "failed",
      verify_cmd: plan.stored,
      verify_output: output,
      note: reason,
      completed_at: new Date(this._now()).toISOString(),
    });
    this._emit("merge.failed", row);
    const attempt = Number(item.attempt_count) || 1;
    const briefPath = this._writeBrief(
      row,
      `verify-fail-${safeFileSegment(row.job_id)}-${attempt}.md`,
      this._renderVerifyFailBrief(row, { plan, verdict, reason, attempt, baseSha, baseBranch }),
    );
    await this._routeRework(row, { stage: "verify", briefPath, baseBranch, baseSha, files: [] });
    return row;
  }

  async _routeRework(row, info) {
    const conflictPolicy = this.policy.conflict_policy || "rework-dev";
    const attempt = Number(row.attempt_count) || 1;
    const escalate = conflictPolicy === "escalate-pm" || attempt >= this.maxRework;
    const briefNote = info.briefPath ? ` 修复单: ${info.briefPath}` : "";
    if (!escalate) {
      await this._safeNotify(this.notifyMember, {
        priority: "high",
        kind: "merge_rework",
        stage: info.stage,
        member_id: row.member_id,
        job_id: row.job_id,
        run_id: row.run_id,
        merge_id: row.id,
        branch: row.branch,
        worktree: row.worktree,
        preserve_worktree: true,
        brief_path: info.briefPath,
        message:
          `[合入退回] job ${row.job_id} ${info.stage === "conflict" ? "与基线冲突" : "门禁失败"}。` +
          `请在你的 worktree（${row.worktree || row.branch}）中 git rebase ${info.baseBranch} 修复后提交，` +
          `然后 merge_retry(id=${row.id}, source_sha=<新提交>) 重新入队。保留原 worktree/分支，勿重置。${briefNote}`,
      });
    }
    await this._safeNotify(this.notifyPm, {
      priority: escalate ? "high" : "normal",
      kind: escalate ? "merge_escalated" : "merge_rework_cc",
      stage: info.stage,
      job_id: row.job_id,
      run_id: row.run_id,
      merge_id: row.id,
      member_id: row.member_id,
      attempt,
      max_rework: this.maxRework,
      brief_path: info.briefPath,
      message: escalate
        ? `[合入升级] job ${row.job_id} 第 ${attempt} 次合入失败（${info.stage}），已超过自动退回上限，请协调处理。${briefNote}`
        : `[合入退回抄送] job ${row.job_id} ${info.stage} 失败已退回 ${row.member_id}（第 ${attempt}/${this.maxRework} 次）。${briefNote}`,
    });
  }

  _fail(item, reason, { detail = "", notify = false } = {}) {
    const patch = {
      status: "failed",
      note: reason,
      completed_at: new Date(this._now()).toISOString(),
    };
    if (detail) patch.verify_output = tailTruncate(detail);
    const row = this.db.updateMergeItem(item.id, patch);
    this._emit("merge.failed", row);
    if (notify) {
      void this._safeNotify(this.notifyPm, {
        priority: "high",
        kind: "merge_failed",
        job_id: row.job_id,
        run_id: row.run_id,
        merge_id: row.id,
        message: `[合入失败] job ${row.job_id}：${reason}`,
      });
    }
    return row;
  }

  // ---------------- git plumbing ----------------

  _git(cwd, args, { timeoutMs = 120_000, env = null } = {}) {
    const argv = cwd ? ["git", "-C", String(cwd), ...args] : ["git", ...args];
    return this._runCommand({ argv, cwd: cwd || undefined, env, timeoutMs }).then((r) => ({
      code: r.code,
      stdout: r.stdout || "",
      stderr: r.stderr || "",
      timedOut: Boolean(r.timedOut),
    }));
  }

  async _inspectMain(repo) {
    const sym = await this._git(repo, ["symbolic-ref", "--quiet", "--short", "HEAD"]);
    const onBranch = sym.code === 0 && sym.stdout.trim().length > 0;
    const head = await this._git(repo, ["rev-parse", "HEAD"]);
    const status = await this._git(repo, ["status", "--porcelain"]);
    return {
      onBranch,
      branch: onBranch ? sym.stdout.trim() : null,
      head: head.code === 0 ? head.stdout.trim() : "",
      dirtyFiles: status.code === 0 ? status.stdout.split(/\r?\n/).filter(Boolean) : [],
    };
  }

  async _resolveSourceSha(repo, item) {
    const candidate = String(item.source_sha || "");
    if (!/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/i.test(candidate)) return null;
    const r = await this._git(repo, ["rev-parse", "--verify", "--quiet", `${candidate}^{commit}`]);
    return r.code === 0 ? r.stdout.trim() : null;
  }

  async _listWorktrees(repo) {
    const r = await this._git(repo, ["worktree", "list", "--porcelain"]);
    if (r.code !== 0) return [];
    const entries = [];
    let cur = null;
    for (const line of r.stdout.split(/\r?\n/)) {
      if (!line.trim()) {
        if (cur?.path) entries.push(cur);
        cur = null;
        continue;
      }
      const sp = line.indexOf(" ");
      const key = sp === -1 ? line : line.slice(0, sp);
      const val = sp === -1 ? "" : line.slice(sp + 1);
      if (key === "worktree") {
        if (cur?.path) entries.push(cur);
        cur = { path: path.resolve(val) };
      } else if (!cur) {
        cur = {};
      } else if (key === "branch") {
        cur.branch = val.replace(/^refs\/heads\//, "");
      } else if (key === "detached") {
        cur.detached = true;
      }
    }
    if (cur?.path) entries.push(cur);
    return entries;
  }

  async _prepareMergeSlot(repo, slotPath, sourceSha) {
    fs.mkdirSync(path.dirname(slotPath), { recursive: true });
    let listed = await this._listWorktrees(repo);
    let entry = listed.find((w) => samePath(w.path, slotPath));
    if (entry && !fs.existsSync(slotPath)) {
      await this._git(repo, ["worktree", "prune"]);
      entry = null;
    }
    if (!entry) {
      if (fs.existsSync(slotPath)) {
        let leftovers = [];
        try {
          leftovers = fs.readdirSync(slotPath);
        } catch {
          leftovers = [];
        }
        if (leftovers.length > 0) {
          return { ok: false, error: `stale_merge_slot_dir: ${slotPath}` };
        }
        try {
          fs.rmdirSync(slotPath);
        } catch {
          /* ignore */
        }
      }
      let add = await this._git(repo, ["worktree", "add", "--detach", slotPath, sourceSha], { timeoutMs: 300_000 });
      if (add.code !== 0) {
        await this._git(repo, ["worktree", "prune"]);
        add = await this._git(repo, ["worktree", "add", "--detach", slotPath, sourceSha], { timeoutMs: 300_000 });
      }
      if (add.code !== 0) return { ok: false, error: add.stderr || add.stdout };
    } else {
      await this._git(slotPath, ["rebase", "--abort"]);
      await this._git(slotPath, ["reset", "--hard"]);
      await this._git(slotPath, ["clean", "-fd"]);
    }
    const co = await this._git(slotPath, ["checkout", "--detach", sourceSha]);
    if (co.code !== 0) return { ok: false, error: co.stderr || co.stdout };
    return { ok: true };
  }

  async _cleanupJobBranch(repo, item) {
    const branch = item?.branch ? String(item.branch) : "";
    const prefix = branchPrefixOf(this.policy);
    if (!branch || !branch.startsWith(prefix)) return { skipped: "not_managed_branch" };
    const exists = await this._git(repo, ["rev-parse", "--verify", "--quiet", `refs/heads/${branch}`]);
    if (exists.code !== 0) return { skipped: "missing" };
    const listed = await this._listWorktrees(repo);
    if (listed.some((w) => w.branch === branch)) return { skipped: "checked_out" };
    const del = await this._git(repo, ["branch", "-d", branch]);
    if (del.code !== 0) return { skipped: "not_merged", stderr: del.stderr };
    return { deleted: branch };
  }

  // ---------------- verification gate ----------------

  _sharedTarget(repo) {
    return this.policy.cargo_target_dir || path.join(repo, "target");
  }

  _resolveVerifyPlan(item, repo) {
    const withEnv = (extra) => ({ ...extra, ...this.verifyEnv });
    const cargoEnv = fs.existsSync(path.join(repo, "Cargo.toml"))
      ? { CARGO_TARGET_DIR: this._sharedTarget(repo) }
      : {};
    const rowCmd = String(item?.verify_cmd || "").trim();
    if (rowCmd.startsWith("argv:")) {
      // Worker-managed plan persisted verbatim as JSON so retries and daemon
      // restarts re-execute the exact argv instead of re-tokenizing a label.
      try {
        const argvList = JSON.parse(rowCmd.slice("argv:".length));
        if (Array.isArray(argvList) && argvList.length && argvList.every((a) => Array.isArray(a))) {
          return {
            label: argvList.map((a) => compactCommandLabel(a)).join(" && "),
            argvList,
            env: withEnv(cargoEnv),
            timeoutMs: this.verifyTimeoutMs,
            stored: rowCmd,
          };
        }
      } catch {
        /* fall through to plain-command handling */
      }
    }
    if (rowCmd) {
      return {
        label: rowCmd,
        argvList: [tokenizeCommand(rowCmd)],
        env: withEnv(cargoEnv),
        timeoutMs: this.verifyTimeoutMs,
        stored: rowCmd,
      };
    }
    if (this.verifyCommands) {
      return {
        label: this.verifyCommands.map((a) => compactCommandLabel(a)).join(" && "),
        argvList: this.verifyCommands,
        env: withEnv({}),
        timeoutMs: this.verifyTimeoutMs,
        stored: `argv:${JSON.stringify(this.verifyCommands)}`,
      };
    }
    const cfg = this.policy.verify_commands;
    if (cfg && typeof cfg === "object") {
      if (cfg.rust && fs.existsSync(path.join(repo, "Cargo.toml"))) {
        const argv = [
          process.execPath,
          this.buildLockPath,
          "--root",
          repo,
          "--max",
          "1",
          "--label",
          `merge:${item?.job_id || "job"}`,
          "--",
          ...tokenizeCommand(cfg.rust),
        ];
        return {
          label: `build-lock: ${cfg.rust}`,
          argvList: [argv],
          env: withEnv(cargoEnv),
          timeoutMs: this.verifyTimeoutMs,
          stored: `argv:${JSON.stringify([argv])}`,
        };
      }
      if (cfg.node && fs.existsSync(path.join(repo, "package.json"))) {
        const argv = tokenizeCommand(cfg.node);
        return {
          label: String(cfg.node),
          argvList: [argv],
          env: withEnv({}),
          timeoutMs: this.verifyTimeoutMs,
          stored: `argv:${JSON.stringify([argv])}`,
        };
      }
    }
    return null;
  }

  async _runVerify(plan, cwd) {
    const outputs = [];
    for (const argv of plan.argvList) {
      if (!Array.isArray(argv) || argv.length === 0) continue;
      const res = await this._runCommand({ argv, cwd, env: plan.env, timeoutMs: plan.timeoutMs });
      outputs.push([`$ ${argv.join(" ")}`, res.stdout || "", res.stderr || ""].filter(Boolean).join("\n"));
      if (res.timedOut) {
        return { ok: false, timedOut: true, code: null, output: outputs.join("\n---\n") };
      }
      if (res.code !== 0) {
        return { ok: false, timedOut: false, code: res.code, output: outputs.join("\n---\n") };
      }
    }
    return { ok: true, timedOut: false, code: 0, output: outputs.join("\n---\n") };
  }

  // ---------------- conflict briefs ----------------

  _writeBrief(row, filename, content) {
    if (!this.busRoot) return null;
    try {
      const dir = path.join(String(this.busRoot), "v2", "runs", safeFileSegment(row?.run_id || "unknown-run"));
      fs.mkdirSync(dir, { recursive: true });
      const file = path.join(dir, filename);
      fs.writeFileSync(file, content, "utf8");
      return file;
    } catch (e) {
      this._log({ level: "warn", msg: "merge_brief_write_failed", filename, error: String(e?.message || e) });
      return null;
    }
  }

  _renderConflictBrief(row, { files, blocks, ctx, attempt }) {
    const recent = this._recentMerged(row);
    return [
      `# 合入冲突修复单：${row.job_id}`,
      "",
      `- 运行: ${row.run_id} | 队列项: ${row.id} | 成员: ${row.member_id}`,
      `- 分支: ${row.branch || "(未记录)"}（worktree: ${row.worktree || "(未记录)"}）`,
      `- 目标基线: ${ctx.baseBranch}@${ctx.baseSha}`,
      `- 最近合入: ${recent || "(无记录)"}`,
      `- 尝试计数: ${attempt}（自动退回上限 ${this.maxRework}）`,
      "",
      "## 冲突文件",
      ...files.map((f) => `- ${f}`),
      "",
      "## 冲突摘要（abort 前抓取，前 5 文件 ≤2KB）",
      blocks.text || "(未能读取冲突块)",
      "",
      "## 修复步骤",
      `1. 在你的 worktree 中执行 \`git rebase ${ctx.baseBranch}\``,
      "2. 解决上述冲突并运行核心单元测试",
      "3. 执行 `git rebase --continue` 并提交",
      `4. 调用 \`merge_retry(id=${row.id}, source_sha=<最新提交>)\` 重新入队`,
      "",
    ].join("\n");
  }

  _renderVerifyFailBrief(row, { plan, verdict, reason, attempt, baseSha, baseBranch }) {
    const recent = this._recentMerged(row);
    return [
      `# 合入门禁失败修复单：${row.job_id}`,
      "",
      `- 运行: ${row.run_id} | 队列项: ${row.id} | 成员: ${row.member_id}`,
      `- 分支: ${row.branch || "(未记录)"}（worktree: ${row.worktree || "(未记录)"}）`,
      `- 目标基线: ${baseBranch}@${baseSha}`,
      `- 最近合入: ${recent || "(无记录)"}`,
      `- 尝试计数: ${attempt}（自动退回上限 ${this.maxRework}）`,
      `- 门禁命令: \`${plan.label}\``,
      `- 结果: ${reason}${verdict.timedOut ? "（超时熔断）" : `（退出码 ${verdict.code}）`}`,
      "",
      "## 门禁输出（最后 4KB）",
      "```",
      tailTruncate(verdict.output),
      "```",
      "",
      "## 修复步骤",
      `1. 在你的 worktree 中执行 \`git rebase ${baseBranch}\` 同步最新基线`,
      "2. 修复编译/测试失败并提交",
      `3. 调用 \`merge_retry(id=${row.id}, source_sha=<最新提交>)\` 重新入队`,
      "",
    ].join("\n");
  }

  _recentMerged(row) {
    try {
      const rows = this.db
        .listMergeItems({ repoRoot: row.repo_root, status: "merged" })
        .slice(-3)
        .map((r) => `${r.job_id}@${String(r.merged_sha || "").slice(0, 10)}`);
      return rows.join(", ");
    } catch {
      return "";
    }
  }

  // ---------------- plumbing helpers ----------------

  _bumpAttempt(id, note) {
    const ts = new Date(this._now()).toISOString();
    this.db.db
      .prepare("UPDATE merge_queue SET attempt_count = attempt_count + 1, note = ?, updated_at = ? WHERE id = ?")
      .run(String(note || ""), ts, id);
    const row = this.db.db.prepare("SELECT * FROM merge_queue WHERE id = ?").get(id);
    return this.db._normalizeMergeRow(row);
  }

  _emit(name, payload) {
    if (typeof this.onEvent !== "function") return;
    try {
      this.onEvent(name, payload);
    } catch (e) {
      this._log({ level: "warn", msg: "merge_event_handler_failed", event: name, error: String(e?.message || e) });
    }
  }

  async _safeNotify(fn, payload) {
    if (typeof fn !== "function") return;
    try {
      await fn(payload);
    } catch (e) {
      this._log({ level: "warn", msg: "merge_notify_failed", kind: payload?.kind, error: String(e?.message || e) });
    }
  }

  _log(entry) {
    if (typeof this.log !== "function") return;
    try {
      this.log(entry);
    } catch {
      /* logging must never break the worker */
    }
  }
}

// Startup recovery helper for the future daemon wiring: reset rows that were
// mid-flight when the process died, then scrub leftover _merge slot state.
export async function recoverStaleMergeItems(
  db,
  { policy = {}, runCommand = defaultRunCommand, log = null } = {},
) {
  if (!db || typeof db.requeueStaleMergeItems !== "function") {
    throw Object.assign(new Error("db_required"), { code: "db_required" });
  }
  const requeued = db.requeueStaleMergeItems();
  const repos = [...new Set(db.listMergeItems().map((r) => r.repo_root).filter(Boolean))];
  const cleanedSlots = [];
  for (const repo of repos) {
    const slot = mergeSlotPath(repo, policy).worktree;
    if (!fs.existsSync(slot)) continue;
    const git = (cwd, args) => runCommand({ argv: ["git", "-C", cwd, ...args], cwd, env: null, timeoutMs: 60_000 });
    await git(slot, ["rebase", "--abort"]);
    await git(slot, ["reset", "--hard"]);
    await git(slot, ["clean", "-fd"]);
    cleanedSlots.push(slot);
    if (typeof log === "function") {
      try {
        log({ level: "info", msg: "merge_slot_recovered", slot });
      } catch {
        /* ignore */
      }
    }
  }
  return { requeued, cleaned_slots: cleanedSlots };
}
