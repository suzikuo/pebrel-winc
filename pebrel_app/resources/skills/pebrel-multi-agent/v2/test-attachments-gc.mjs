import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { spawn } from "node:child_process";
import { OrchStore } from "./db.mjs";
import { runGc, withAttachmentsLock } from "./gc.mjs";

const GC_MODULE_URL = new URL("./gc.mjs", import.meta.url).href;

const HOUR = 3_600_000;

const REF_NAME = "paste-1111111111111111.png";
const ABS_NAME = "paste-2222222222222222.png";
const ORPHAN_NAME = "paste-3333333333333333.png";
const DRAFT_NAME = "paste-4444444444444444.png";
const ACTIVE_OLD_DRAFT_NAME = "paste-5555555555555555.png";
const STALE_HOLDER_NAME = "paste-6666666666666666.png";
const RACE_NAME = "paste-7777777777777777.png";
const TOUCHED_NAME = "paste-8888888888888888.png";
const OLD_CUSTOM_NAME = "paste-9999999999999999.jpg";
const RECENT_CUSTOM_NAME = "paste-aaaaaaaaaaaaaaaa.webp";
const REUSE_RACE_NAME = "paste-bbbbbbbbbbbbbbbb.png";

function busFixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "orch-attach-gc-"));
  const bus = path.join(root, ".agent-bus");
  const attachments = path.join(bus, "attachments");
  fs.mkdirSync(path.join(bus, "v2"), { recursive: true });
  fs.mkdirSync(attachments, { recursive: true });
  const store = new OrchStore(path.join(bus, "v2", "state.sqlite"));
  t.after(() => {
    try {
      store.close();
    } catch {}
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 6 });
  });
  return { root, bus, store, attachments };
}

function writeAttachment(dir, name, { ageHours = 0, bytes = "image-bytes" } = {}) {
  const file = path.join(dir, name);
  fs.writeFileSync(file, bytes);
  const when = new Date(Date.now() - ageHours * HOUR);
  fs.utimesSync(file, when, when);
  return file;
}

function writeDraftRefs(dir, holders) {
  fs.writeFileSync(path.join(dir, ".draft-refs.json"), JSON.stringify({ holders }));
}

function sendWithAttachments(store, attachments) {
  return store.sendMessage({
    thread_id: "general",
    from_id: "human",
    to_id: "all",
    kind: "chat",
    body: "[附件]",
    attachments,
  });
}

test("GC keeps message references, active drafts, and non-managed user files; removes expired managed orphans", (t) => {
  const { root, bus, store, attachments } = busFixture(t);
  const referenced = writeAttachment(attachments, REF_NAME, { ageHours: 72, bytes: "a".repeat(40) });
  const absolute = writeAttachment(attachments, ABS_NAME, { ageHours: 72, bytes: "b".repeat(30) });
  const orphan = writeAttachment(attachments, ORPHAN_NAME, { ageHours: 72, bytes: "c".repeat(50) });
  const draft = writeAttachment(attachments, DRAFT_NAME, { ageHours: 1, bytes: "d".repeat(20) });
  const temp = writeAttachment(attachments, `.${ORPHAN_NAME}.123.tmp`, { ageHours: 72, bytes: "e".repeat(10) });
  const notes = writeAttachment(attachments, "notes.txt", { ageHours: 72, bytes: "keep user notes" });
  const customImg = writeAttachment(attachments, "diagram.png", { ageHours: 72, bytes: "keep user img" });
  const badHex = writeAttachment(attachments, "paste-nothex.png", { ageHours: 72, bytes: "keep non-hosted" });
  const badExt = writeAttachment(attachments, "paste-0123456789abcdef.txt", { ageHours: 72, bytes: "keep txt" });
  const legacyDir = path.join(root, "temp-legacy");
  fs.mkdirSync(legacyDir, { recursive: true });
  const legacy = writeAttachment(legacyDir, "pebrel-chat-old.png", { ageHours: 72, bytes: "f".repeat(25) });

  sendWithAttachments(store, [`.agent-bus/attachments/${REF_NAME}`]);
  // A stored Windows absolute path (another machine root) still protects the
  // same hosted basename in this bus.
  sendWithAttachments(store, [`C:\\work\\proj\\.agent-bus\\attachments\\${ABS_NAME}`]);
  sendWithAttachments(store, [legacy]);

  assert.deepEqual(store.listAttachmentPaths().sort(), [
    `.agent-bus/attachments/${REF_NAME}`,
    legacy,
    `C:\\work\\proj\\.agent-bus\\attachments\\${ABS_NAME}`,
  ].sort());

  const dry = runGc({ busDir: bus, store, policy: { offline: true }, dryRun: true });
  assert.equal(dry.dry_run, true);
  assert.deepEqual(dry.attachments.removed, [`attachments/${ORPHAN_NAME}`]);
  assert.deepEqual(dry.attachments.kept_referenced, [
    `attachments/${REF_NAME}`,
    `attachments/${ABS_NAME}`,
  ].sort());
  assert.deepEqual(dry.attachments.kept_recent, [`attachments/${DRAFT_NAME}`]);
  assert.equal(dry.attachments.skipped_reason, null);
  assert.equal(fs.existsSync(orphan), true, "dry-run never deletes");

  const real = runGc({ busDir: bus, store, policy: { offline: true }, dryRun: false });
  assert.deepEqual(real.attachments.removed, [`attachments/${ORPHAN_NAME}`]);
  assert.equal(fs.existsSync(orphan), false, "expired managed orphan is collected");
  assert.equal(fs.existsSync(referenced), true, "message reference survives");
  assert.equal(fs.existsSync(absolute), true, "absolute reference survives");
  assert.equal(fs.existsSync(draft), true, "active draft inside the retention window survives");
  assert.equal(fs.existsSync(temp), true, "dotfile atomic-write temp is never collected");
  assert.equal(fs.existsSync(notes), true, "ordinary notes.txt is never deleted");
  assert.equal(fs.existsSync(customImg), true, "user-named diagram.png is never deleted");
  assert.equal(fs.existsSync(badHex), true, "non-hash paste-* name is never deleted");
  assert.equal(fs.existsSync(badExt), true, "non-image extension is never deleted");
  assert.equal(fs.existsSync(legacy), true, "legacy Temp path is outside the bus and untouched");
  assert.equal(real.attachments.reclaimed_bytes, 50);
  assert.ok(real.reclaimed_bytes >= 50);
  assert.deepEqual(real.v1_dirs_removed, []);
});

test("GC protects live and recoverable drafts past the mtime window via .draft-refs.json, and reclaims after release or expiry", (t) => {
  const { bus, store, attachments } = busFixture(t);
  const liveOld = writeAttachment(attachments, ACTIVE_OLD_DRAFT_NAME, { ageHours: 72, bytes: "x".repeat(16) });
  const staleHolderFile = writeAttachment(attachments, STALE_HOLDER_NAME, { ageHours: 72, bytes: "y".repeat(24) });
  const notes = writeAttachment(attachments, "notes.txt", { ageHours: 72, bytes: "keep" });

  writeDraftRefs(attachments, {
    "live-holder": {
      updated_at: Date.now() - 60_000,
      files: [`.agent-bus/attachments/${ACTIVE_OLD_DRAFT_NAME}`],
    },
    "dead-holder": {
      updated_at: Date.now() - 25 * HOUR,
      files: [STALE_HOLDER_NAME],
    },
  });

  const first = runGc({ busDir: bus, store, policy: { offline: true }, dryRun: false });
  assert.deepEqual(first.attachments.kept_recent, [`attachments/${ACTIVE_OLD_DRAFT_NAME}`]);
  assert.deepEqual(first.attachments.removed, [`attachments/${STALE_HOLDER_NAME}`]);
  assert.equal(fs.existsSync(liveOld), true, "active/stashed draft survives past 24h mtime window");
  assert.equal(fs.existsSync(staleHolderFile), false, "expired holder lease allows reclamation");
  assert.equal(fs.existsSync(notes), true, "ordinary file stays untouched");

  // Once the draft is removed/released from .draft-refs.json, the expired file
  // becomes collectible on the next GC run.
  writeDraftRefs(attachments, {});
  const second = runGc({ busDir: bus, store, policy: { offline: true }, dryRun: false });
  assert.deepEqual(second.attachments.removed, [`attachments/${ACTIVE_OLD_DRAFT_NAME}`]);
  assert.equal(fs.existsSync(liveOld), false);
});

test("GC fails closed when the store cannot enumerate message references or .draft-refs.json is corrupt", (t) => {
  const { bus, store, attachments } = busFixture(t);
  const orphan = writeAttachment(attachments, ORPHAN_NAME, { ageHours: 72 });
  const blindStore = { listRuns: () => [], listMembers: () => [] };
  const noRefs = runGc({ busDir: bus, store: blindStore, policy: { offline: true }, dryRun: false });
  assert.equal(noRefs.attachments.skipped_reason, "references_unavailable");
  assert.deepEqual(noRefs.attachments.removed, []);
  assert.equal(fs.existsSync(orphan), true);

  fs.writeFileSync(path.join(attachments, ".draft-refs.json"), "{not-valid-json");
  const corrupt = runGc({ busDir: bus, store, policy: { offline: true }, dryRun: false });
  assert.equal(corrupt.attachments.skipped_reason, "draft_refs_unavailable");
  assert.deepEqual(corrupt.attachments.removed, []);
  assert.equal(fs.existsSync(orphan), true);
});

test("GC re-checks message references right before deleting when a message lands mid-run", (t) => {
  const { bus, attachments } = busFixture(t);
  const orphan = writeAttachment(attachments, RACE_NAME, { ageHours: 72 });
  let reads = 0;
  const raceStore = {
    listRuns: () => [],
    listMembers: () => [],
    listAttachmentPaths: () => {
      reads += 1;
      // First read plans the deletion; the second read (execution) sees the
      // message that was stored while GC was planning.
      return reads >= 2 ? [`.agent-bus/attachments/${RACE_NAME}`] : [];
    },
  };
  const result = runGc({ busDir: bus, store: raceStore, policy: { offline: true }, dryRun: false });
  assert.equal(reads, 2);
  assert.deepEqual(result.attachments.removed, []);
  assert.deepEqual(result.attachments.kept_referenced, [`attachments/${RACE_NAME}`]);
  assert.equal(fs.existsSync(orphan), true);
});

test("GC re-checks .draft-refs.json right before deleting when an expired orphan is re-pasted mid-run", (t) => {
  const { bus, attachments } = busFixture(t);
  const orphan = writeAttachment(attachments, REUSE_RACE_NAME, { ageHours: 72 });
  let reads = 0;
  const reuseStore = {
    listRuns: () => [],
    listMembers: () => [],
    listAttachmentPaths: () => {
      reads += 1;
      if (reads >= 2) {
        writeDraftRefs(attachments, {
          "new-paste": {
            updated_at: Date.now(),
            files: [`.agent-bus/attachments/${REUSE_RACE_NAME}`],
          },
        });
      }
      return [];
    },
  };
  const result = runGc({ busDir: bus, store: reuseStore, policy: { offline: true }, dryRun: false });
  assert.equal(reads, 2);
  assert.deepEqual(result.attachments.removed, []);
  assert.deepEqual(result.attachments.kept_recent, [`attachments/${REUSE_RACE_NAME}`]);
  assert.equal(fs.existsSync(orphan), true);
});

test("GC re-checks the retention cutoff right before deleting when a draft is touched mid-run", (t) => {
  const { bus, attachments } = busFixture(t);
  const orphan = writeAttachment(attachments, TOUCHED_NAME, { ageHours: 72 });
  let reads = 0;
  const touchStore = {
    listRuns: () => [],
    listMembers: () => [],
    listAttachmentPaths: () => {
      reads += 1;
      if (reads >= 2) {
        // The app refreshes the draft lease while GC is planning.
        const now = new Date();
        fs.utimesSync(orphan, now, now);
      }
      return [];
    },
  };
  const result = runGc({ busDir: bus, store: touchStore, policy: { offline: true }, dryRun: false });
  assert.equal(reads, 2);
  assert.deepEqual(result.attachments.removed, []);
  assert.deepEqual(result.attachments.kept_recent, [`attachments/${TOUCHED_NAME}`]);
  assert.equal(fs.existsSync(orphan), true);
});

test("attachment GC stays inside its own bus and honors a custom retention window", (t) => {
  const first = busFixture(t);
  const second = busFixture(t);
  const oldFirst = writeAttachment(first.attachments, OLD_CUSTOM_NAME, { ageHours: 3 });
  const recentFirst = writeAttachment(first.attachments, RECENT_CUSTOM_NAME, { ageHours: 0.25 });
  const otherProject = writeAttachment(second.attachments, OLD_CUSTOM_NAME, { ageHours: 3 });

  const result = runGc({
    busDir: first.bus,
    store: first.store,
    policy: { offline: true, attachments_min_age_hours: 1 },
    dryRun: false,
  });
  assert.deepEqual(result.attachments.removed, [`attachments/${OLD_CUSTOM_NAME}`]);
  assert.deepEqual(result.attachments.kept_recent, [`attachments/${RECENT_CUSTOM_NAME}`]);
  assert.equal(result.policy.attachments_min_age_hours, 1);
  assert.equal(fs.existsSync(oldFirst), false);
  assert.equal(fs.existsSync(recentFirst), true);
  assert.equal(fs.existsSync(otherProject), true, "another project's bus is never touched");
});

test("the hosted attachments directory is never treated as a legacy V1 run directory", (t) => {
  const { bus, store, attachments } = busFixture(t);
  writeAttachment(attachments, ORPHAN_NAME, { ageHours: 72 });
  const old = new Date(Date.now() - 72 * HOUR);
  fs.utimesSync(attachments, old, old);
  const result = runGc({ busDir: bus, store, policy: { offline: true }, dryRun: false });
  assert.deepEqual(result.v1_dirs_removed, []);
  assert.equal(fs.existsSync(attachments), true);
});

test("GC re-reads .draft-refs.json per candidate under lock so a lease published after an earlier file still protects later files", (t) => {
  const { bus, attachments } = busFixture(t);
  const first = writeAttachment(attachments, "paste-cccccccccccccccc.png", { ageHours: 72 });
  const second = writeAttachment(attachments, "paste-dddddddddddddddd.png", { ageHours: 72 });
  let reads = 0;
  const interleavedStore = {
    listRuns: () => [],
    listMembers: () => [],
    listAttachmentPaths: () => {
      reads += 1;
      // Call 1: Phase 1 planning snapshot.
      // Call 2: Phase 3 candidate #1 inside lock (no lease yet).
      // Simulate the real interleaving right after candidate #1's snapshot:
      // a live holder atomically publishes a lease for candidate #2 BEFORE
      // candidate #2 enters Phase 3 verification.
      if (reads === 2) {
        writeDraftRefs(attachments, {
          "late-holder": {
            updated_at: Date.now(),
            files: [".agent-bus/attachments/paste-dddddddddddddddd.png"],
          },
        });
      }
      return [];
    },
  };
  const result = runGc({ busDir: bus, store: interleavedStore, policy: { offline: true }, dryRun: false });
  assert.equal(reads, 3);
  assert.deepEqual(result.attachments.removed, ["attachments/paste-cccccccccccccccc.png"]);
  assert.deepEqual(result.attachments.kept_recent, ["attachments/paste-dddddddddddddddd.png"]);
  assert.equal(fs.existsSync(first), false);
  assert.equal(fs.existsSync(second), true, "late live lease must protect candidate #2");
});

function spawnExitedPid() {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, ["-e", ""], { stdio: "ignore" });
    child.on("error", reject);
    child.on("exit", () => resolve(child.pid));
  });
}

test("GC skips deletion (fail-closed) when a slow live holder or unverified lock exists, and reclaims a dead same-host lock", async (t) => {
  const { bus, store, attachments } = busFixture(t);
  const lockedFile = writeAttachment(attachments, "paste-eeeeeeeeeeeeeeee.png", { ageHours: 72 });
  const g1 = path.join(attachments, ".attachments.lock.g.1");
  const g1Rel = path.join(attachments, ".attachments.lock.g.1.rel");

  // 1. Live slow holder aged 120s (> old 30s cutoff) MUST NOT be stolen.
  fs.writeFileSync(
    g1,
    JSON.stringify({
      pid: process.pid,
      host: os.hostname().toLowerCase(),
      platform: process.platform,
      token: "slow-live-holder",
      created_at: Date.now() - 120_000,
      gen: "1",
    }),
  );
  const busyLive = withAttachmentsLock(bus, () => "should-not-run", { timeoutMs: 80 });
  assert.equal(busyLive.acquired, false, "slow live holder must never be reclaimed by age");
  assert.equal(fs.existsSync(g1), true);
  assert.equal(fs.existsSync(g1Rel), false);
  assert.equal(fs.existsSync(lockedFile), true);

  // 2. Cross-host, cross-platform, and empty/corrupt lock payloads fail closed.
  const otherPlatform = process.platform === "win32" ? "linux" : "win32";
  for (const [label, body] of [
    [
      "cross-host",
      JSON.stringify({
        pid: 999999,
        host: "other-machine.local",
        platform: process.platform,
        token: "remote",
        created_at: Date.now() - 120_000,
        gen: "1",
      }),
    ],
    [
      "cross-platform",
      JSON.stringify({
        pid: 999999,
        host: os.hostname().toLowerCase(),
        platform: otherPlatform,
        token: "other-os",
        created_at: Date.now() - 120_000,
        gen: "1",
      }),
    ],
    ["empty", ""],
    ["corrupt", "{broken"],
  ]) {
    fs.writeFileSync(g1, body);
    const busy = withAttachmentsLock(bus, () => "should-not-run", { timeoutMs: 60 });
    assert.equal(busy.acquired, false, `${label} lock must fail closed`);
    assert.equal(fs.existsSync(g1), true, `${label} lock file must not be unlinked`);
  }

  // 3. Definitively dead holder on this same host + platform is reclaimed via g.2.
  const deadPid = await spawnExitedPid();
  fs.writeFileSync(
    g1,
    JSON.stringify({
      pid: deadPid,
      host: os.hostname().toLowerCase(),
      platform: process.platform,
      token: "dead-holder",
      created_at: Date.now() - 120_000,
      gen: "1",
    }),
  );
  const result = runGc({ busDir: bus, store, policy: { offline: true }, dryRun: false });
  assert.deepEqual(result.attachments.removed, ["attachments/paste-eeeeeeeeeeeeeeee.png"]);
  assert.equal(fs.existsSync(lockedFile), false);
  assert.equal(fs.existsSync(path.join(attachments, ".attachments.lock.g.2")), true);
  assert.equal(fs.existsSync(path.join(attachments, ".attachments.lock.g.2.rel")), true);
});

test("real subprocess crash before or after atomic hardlink publish never wedges the lock", async (t) => {
  const { bus, store, attachments } = busFixture(t);
  const orphan = writeAttachment(attachments, "paste-ffffffffffffffff.png", { ageHours: 72 });
  const runCrasher = (hookName) =>
    new Promise((resolve, reject) => {
      const code = `
        import { withAttachmentsLock } from ${JSON.stringify(GC_MODULE_URL)};
        withAttachmentsLock(process.argv[1], () => {}, {
          ${hookName}: () => process.exit(99),
        });
      `;
      const child = spawn(process.execPath, ["--input-type=module", "-e", code, bus], {
        stdio: ["ignore", "pipe", "pipe"],
      });
      let stderr = "";
      child.stderr.on("data", (chunk) => {
        stderr += String(chunk);
      });
      child.on("error", reject);
      child.on("exit", (exitCode) => resolve({ exitCode, stderr, pid: child.pid }));
    });

  // 1. Crash right after writing + fsyncing the stage file, BEFORE hardlink publish.
  const preCrash = await runCrasher("beforePublish");
  assert.equal(preCrash.exitCode, 99, preCrash.stderr);
  const genFilesAfterPreCrash = fs
    .readdirSync(attachments)
    .filter((name) => /^\.attachments\.lock\.g\.[1-9][0-9]*$/.test(name));
  assert.deepEqual(genFilesAfterPreCrash, [], "pre-publish crash must never expose a partial or 0-byte generation file");

  // A fresh process acquires cleanly right away.
  const afterPre = withAttachmentsLock(bus, () => "recovered-pre", { timeoutMs: 200 });
  assert.equal(afterPre.acquired, true);
  assert.equal(afterPre.value, "recovered-pre");

  // 2. Crash immediately AFTER hardlink publish (while holding g.2).
  const postCrash = await runCrasher("afterCreate");
  assert.equal(postCrash.exitCode, 99, postCrash.stderr);
  const g2Path = path.join(attachments, ".attachments.lock.g.2");
  const g2Payload = JSON.parse(fs.readFileSync(g2Path, "utf8"));
  assert.equal(g2Payload.pid, postCrash.pid, "published lock file must already contain complete owner metadata");
  assert.equal(g2Payload.host, os.hostname().toLowerCase());
  assert.equal(g2Payload.platform, process.platform);

  // Next GC run confirms the crashed owner PID is dead, reclaims via g.3, and collects the orphan.
  const gc = runGc({ busDir: bus, store, policy: { offline: true }, dryRun: false });
  assert.deepEqual(gc.attachments.removed, ["attachments/paste-ffffffffffffffff.png"]);
  assert.equal(fs.existsSync(orphan), false);
  assert.equal(fs.existsSync(path.join(attachments, ".attachments.lock.g.3.rel")), true);
});

test("reclaimer yields without touching disk when a newer generation fences its stale create", async (t) => {
  const { bus, attachments } = busFixture(t);
  const deadPid = await spawnExitedPid();
  const g1 = path.join(attachments, ".attachments.lock.g.1");
  const g2Rel = path.join(attachments, ".attachments.lock.g.2.rel");
  const g3 = path.join(attachments, ".attachments.lock.g.3");
  fs.writeFileSync(
    g1,
    JSON.stringify({
      pid: deadPid,
      host: os.hostname().toLowerCase(),
      platform: process.platform,
      token: "dead-g1",
      created_at: Date.now() - 120_000,
      gen: "1",
    }),
  );

  let entered = false;
  let injected = false;
  const res = withAttachmentsLock(
    bus,
    () => {
      entered = true;
    },
    {
      timeoutMs: 80,
      afterCreate: (gen) => {
        if (!injected) {
          injected = true;
          assert.equal(gen, 2n);
          // Simulate a second reclaimer fencing ahead with a live g.3 generation.
          fs.writeFileSync(
            g3,
            JSON.stringify({
              pid: process.pid,
              host: os.hostname().toLowerCase(),
              platform: process.platform,
              token: "winner-g3",
              created_at: Date.now(),
              gen: "3",
            }),
          );
        }
      },
    },
  );
  assert.equal(res.acquired, false, "fenced reclaimer must yield");
  assert.equal(entered, false, "fenced reclaimer must never enter critical section");
  assert.equal(fs.existsSync(g2Rel), false, "fenced reclaimer must not mark g.2 released");
  assert.equal(fs.existsSync(g3), true, "newer generation g.3 must remain untouched");
});

test("two independent processes updating .draft-refs.json under withAttachmentsLock lose zero holders", async (t) => {
  const { bus, attachments } = busFixture(t);
  const draftRefsPath = path.join(attachments, ".draft-refs.json");
  const script = `
    import fs from "node:fs";
    import path from "node:path";
    import { withAttachmentsLock } from ${JSON.stringify(GC_MODULE_URL)};
    const [busDir, prefix, countStr] = process.argv.slice(1);
    const refsPath = path.join(busDir, "attachments", ".draft-refs.json");
    const count = Number(countStr);
    for (let i = 0; i < count; i += 1) {
      const res = withAttachmentsLock(busDir, () => {
        let data = { holders: {} };
        try { data = JSON.parse(fs.readFileSync(refsPath, "utf8")); } catch {}
        data.holders = data.holders || {};
        data.holders[\`\${prefix}-\${i}\`] = {
          updated_at: Date.now(),
          files: [\`paste-\${String(i).padStart(16, prefix === "a" ? "a" : "b")}.png\`],
        };
        const tmp = path.join(busDir, "attachments", \`.draft-refs.\${prefix}-\${i}.tmp\`);
        fs.writeFileSync(tmp, JSON.stringify(data));
        fs.renameSync(tmp, refsPath);
      });
      if (!res.acquired) throw new Error("failed to acquire lock");
    }
  `;
  const runWorker = (prefix) =>
    new Promise((resolve, reject) => {
      const child = spawn(process.execPath, ["--input-type=module", "-e", script, bus, prefix, "12"], {
        stdio: ["ignore", "pipe", "pipe"],
      });
      let stderr = "";
      child.stderr.on("data", (chunk) => {
        stderr += String(chunk);
      });
      child.on("exit", (code) => {
        if (code === 0) resolve();
        else reject(new Error(`worker ${prefix} exited ${code}: ${stderr}`));
      });
    });

  await Promise.all([runWorker("a"), runWorker("b")]);
  const final = JSON.parse(fs.readFileSync(draftRefsPath, "utf8"));
  assert.equal(Object.keys(final.holders).length, 24, "all 24 updates from both processes must survive");
});
