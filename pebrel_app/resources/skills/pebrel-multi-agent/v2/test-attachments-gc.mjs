import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { OrchStore } from "./db.mjs";
import { runGc } from "./gc.mjs";

const HOUR = 3_600_000;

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

test("GC keeps message references and active drafts, removes expired orphans, and ignores legacy Temp files", (t) => {
  const { root, bus, store, attachments } = busFixture(t);
  const referenced = writeAttachment(attachments, "paste-ref.png", { ageHours: 72, bytes: "a".repeat(40) });
  const absolute = writeAttachment(attachments, "paste-abs.png", { ageHours: 72, bytes: "b".repeat(30) });
  const orphan = writeAttachment(attachments, "paste-orphan.png", { ageHours: 72, bytes: "c".repeat(50) });
  const draft = writeAttachment(attachments, "paste-draft.png", { ageHours: 1, bytes: "d".repeat(20) });
  const temp = writeAttachment(attachments, ".paste-tmp.png.123.tmp", { ageHours: 72, bytes: "e".repeat(10) });
  const legacyDir = path.join(root, "temp-legacy");
  fs.mkdirSync(legacyDir, { recursive: true });
  const legacy = writeAttachment(legacyDir, "pebrel-chat-old.png", { ageHours: 72, bytes: "f".repeat(25) });

  sendWithAttachments(store, [".agent-bus/attachments/paste-ref.png"]);
  // A stored Windows absolute path (another machine root) still protects the
  // same hosted basename in this bus.
  sendWithAttachments(store, ["C:\\work\\proj\\.agent-bus\\attachments\\paste-abs.png"]);
  sendWithAttachments(store, [legacy]);

  assert.deepEqual(store.listAttachmentPaths().sort(), [
    ".agent-bus/attachments/paste-ref.png",
    legacy,
    "C:\\work\\proj\\.agent-bus\\attachments\\paste-abs.png",
  ].sort());

  const dry = runGc({ busDir: bus, store, policy: { offline: true }, dryRun: true });
  assert.equal(dry.dry_run, true);
  assert.deepEqual(dry.attachments.removed, ["attachments/paste-orphan.png"]);
  assert.deepEqual(dry.attachments.kept_referenced, [
    "attachments/paste-abs.png",
    "attachments/paste-ref.png",
  ]);
  assert.deepEqual(dry.attachments.kept_recent, ["attachments/paste-draft.png"]);
  assert.equal(dry.attachments.skipped_reason, null);
  assert.equal(fs.existsSync(orphan), true, "dry-run never deletes");

  const real = runGc({ busDir: bus, store, policy: { offline: true }, dryRun: false });
  assert.deepEqual(real.attachments.removed, ["attachments/paste-orphan.png"]);
  assert.equal(fs.existsSync(orphan), false, "expired orphan is collected");
  assert.equal(fs.existsSync(referenced), true, "message reference survives");
  assert.equal(fs.existsSync(absolute), true, "absolute reference survives");
  assert.equal(fs.existsSync(draft), true, "active draft inside the retention window survives");
  assert.equal(fs.existsSync(temp), true, "dotfile atomic-write temp is never collected");
  assert.equal(fs.existsSync(legacy), true, "legacy Temp path is outside the bus and untouched");
  assert.equal(real.attachments.reclaimed_bytes, 50);
  assert.ok(real.reclaimed_bytes >= 50);
  assert.deepEqual(real.v1_dirs_removed, []);
});

test("GC fails closed when the store cannot enumerate attachment references", (t) => {
  const { bus, attachments } = busFixture(t);
  const orphan = writeAttachment(attachments, "paste-orphan.png", { ageHours: 72 });
  const blindStore = { listRuns: () => [], listMembers: () => [] };
  const result = runGc({ busDir: bus, store: blindStore, policy: { offline: true }, dryRun: false });
  assert.equal(result.attachments.skipped_reason, "references_unavailable");
  assert.deepEqual(result.attachments.removed, []);
  assert.equal(fs.existsSync(orphan), true);
});

test("GC re-checks references right before deleting when a message lands mid-run", (t) => {
  const { bus, attachments } = busFixture(t);
  const orphan = writeAttachment(attachments, "paste-race.png", { ageHours: 72 });
  let reads = 0;
  const raceStore = {
    listRuns: () => [],
    listMembers: () => [],
    listAttachmentPaths: () => {
      reads += 1;
      // First read plans the deletion; the second read (execution) sees the
      // message that was stored while GC was planning.
      return reads >= 2 ? [".agent-bus/attachments/paste-race.png"] : [];
    },
  };
  const result = runGc({ busDir: bus, store: raceStore, policy: { offline: true }, dryRun: false });
  assert.equal(reads, 2);
  assert.deepEqual(result.attachments.removed, []);
  assert.deepEqual(result.attachments.kept_referenced, ["attachments/paste-race.png"]);
  assert.equal(fs.existsSync(orphan), true);
});

test("GC re-checks the retention cutoff right before deleting when a draft is touched mid-run", (t) => {
  const { bus, attachments } = busFixture(t);
  const orphan = writeAttachment(attachments, "paste-touched.png", { ageHours: 72 });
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
  assert.deepEqual(result.attachments.kept_recent, ["attachments/paste-touched.png"]);
  assert.equal(fs.existsSync(orphan), true);
});

test("attachment GC stays inside its own bus and honors a custom retention window", (t) => {
  const first = busFixture(t);
  const second = busFixture(t);
  const oldFirst = writeAttachment(first.attachments, "paste-old.png", { ageHours: 3 });
  const recentFirst = writeAttachment(first.attachments, "paste-recent.png", { ageHours: 0.25 });
  const otherProject = writeAttachment(second.attachments, "paste-old.png", { ageHours: 3 });

  const result = runGc({
    busDir: first.bus,
    store: first.store,
    policy: { offline: true, attachments_min_age_hours: 1 },
    dryRun: false,
  });
  assert.deepEqual(result.attachments.removed, ["attachments/paste-old.png"]);
  assert.deepEqual(result.attachments.kept_recent, ["attachments/paste-recent.png"]);
  assert.equal(result.policy.attachments_min_age_hours, 1);
  assert.equal(fs.existsSync(oldFirst), false);
  assert.equal(fs.existsSync(recentFirst), true);
  assert.equal(fs.existsSync(otherProject), true, "another project's bus is never touched");
});

test("the hosted attachments directory is never treated as a legacy V1 run directory", (t) => {
  const { bus, store, attachments } = busFixture(t);
  writeAttachment(attachments, "paste-old.png", { ageHours: 72 });
  const old = new Date(Date.now() - 72 * HOUR);
  fs.utimesSync(attachments, old, old);
  const result = runGc({ busDir: bus, store, policy: { offline: true }, dryRun: false });
  assert.deepEqual(result.v1_dirs_removed, []);
  assert.equal(fs.existsSync(attachments), true);
});
