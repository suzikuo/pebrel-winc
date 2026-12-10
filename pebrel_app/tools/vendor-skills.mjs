#!/usr/bin/env node
// Vendor the upstream `pebrel-multi-agent` skill (and re-hash the already
// vendored `pebrel-runtime`) into `pebrel_app/resources/skills`, regenerating
// `manifest.json` with sha256/len computed over LF-normalized bytes.
//
// This is the durable replacement for the one-off packaging script that let the
// vendored snapshot silently drift from upstream (QA P1-1). Run it before a
// release and keep the `--check` gate green in CI.
//
// Usage:
//   node pebrel_app/tools/vendor-skills.mjs                 # re-vendor from upstream
//   node pebrel_app/tools/vendor-skills.mjs --check         # read-only drift gate
//   node pebrel_app/tools/vendor-skills.mjs --src <dir> --dest <dir>
//   node pebrel_app/tools/vendor-skills.mjs --version 2.8.2 # multi-agent skill version
//
// Version policy: only the `pebrel-multi-agent` skill version is bumped by this
// tool (default 2.8.2) because the host (`official.rs` version_is_newer gate) and
// the WSL guest JS/PY sync scripts gate upgrades on that version. The top-level
// manifest version and the `pebrel-runtime` version are preserved from the
// existing manifest (default 2.8.0) so an unchanged runtime is never rewritten.
import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, "..", "..");

function parseArgs(argv) {
  const out = { check: false };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--check") {
      out.check = true;
      continue;
    }
    if (arg.startsWith("--")) {
      const eq = arg.indexOf("=");
      if (eq !== -1) {
        out[arg.slice(2, eq)] = arg.slice(eq + 1);
      } else {
        const key = arg.slice(2);
        const next = argv[i + 1];
        if (next && !next.startsWith("--")) {
          out[key] = next;
          i++;
        } else {
          out[key] = true;
        }
      }
    }
  }
  return out;
}

const opts = parseArgs(process.argv.slice(2));
const SRC = path.resolve(opts.src || "C:/Users/98027/.agents/skills/pebrel-multi-agent");
const DEST = path.resolve(opts.dest || path.join(REPO_ROOT, "pebrel_app", "resources", "skills"));
const DEST_SKILL = path.join(DEST, "pebrel-multi-agent");
const DEST_RUNTIME = path.join(DEST, "pebrel-runtime");
const MANIFEST_PATH = path.join(DEST, "manifest.json");

const DEFAULT_MULTI_VERSION = "2.8.8";

const EXCLUDED_FILE = (rel) =>
  rel === ".pebrel-managed" ||
  rel === "BACKLOG.md" ||
  rel === ".gitignore" ||
  rel.startsWith(".qoder/") ||
  rel.startsWith(".agent-bus/") ||
  rel.startsWith(".git/") ||
  rel.startsWith("node_modules/") ||
  /(^|\/)test-[^/]*\.mjs$/.test(rel) ||
  /\.bak-/.test(rel);

function include(rel) {
  if (EXCLUDED_FILE(rel)) return false;
  return (
    rel === "SKILL.md" ||
    rel === "team-templates.json" ||
    /^references\/[^/]+\.(?:json|md)$/.test(rel) ||
    (/^scripts\/[^/]+\.mjs$/.test(rel) && !rel.includes("/test-")) ||
    (/^v2\/[^/]+\.mjs$/.test(rel) && !rel.includes("/test-")) ||
    /^v2\/protocols\/[^/]+\.json$/.test(rel) ||
    rel.startsWith("v2/web/")
  );
}

// Fold CRLF to LF (drop the CR in every CRLF pair). Preserves lone CRs.
function lf(buf) {
  const out = [];
  for (let i = 0; i < buf.length; i++) {
    if (buf[i] === 0x0d && buf[i + 1] === 0x0a) continue;
    out.push(buf[i]);
  }
  return Buffer.from(out);
}

function walk(root, rel = "") {
  const dir = path.join(root, rel);
  const files = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const child = rel ? `${rel}/${entry.name}` : entry.name;
    if (entry.isSymbolicLink()) continue;
    if (entry.isDirectory()) files.push(...walk(root, child));
    else if (entry.isFile()) files.push(child);
  }
  return files;
}

function sha256(bytes) {
  return crypto.createHash("sha256").update(bytes).digest("hex");
}

function readLf(file) {
  return lf(fs.readFileSync(file));
}

// Map of rel -> { sha256, len } over LF bytes, keys inserted in sorted order so
// JSON.stringify yields a stable, diff-friendly manifest.
function filesMap(files) {
  const sorted = [...files].sort((a, b) => (a.rel < b.rel ? -1 : a.rel > b.rel ? 1 : 0));
  const map = {};
  for (const { rel, bytes } of sorted) {
    map[rel] = { sha256: sha256(bytes), len: bytes.length };
  }
  return map;
}

function readManifest() {
  try {
    return JSON.parse(fs.readFileSync(MANIFEST_PATH, "utf8"));
  } catch {
    return null;
  }
}

function skillEntry(manifest, name) {
  return (manifest?.skills || []).find((skill) => skill.name === name) || null;
}

function upstreamMultiAgent() {
  return walk(SRC)
    .filter(include)
    .map((rel) => ({ rel, bytes: readLf(path.join(SRC, rel)) }));
}

function removeEmptyDirs(dir) {
  if (!fs.existsSync(dir)) return;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.isDirectory()) removeEmptyDirs(path.join(dir, entry.name));
  }
  if (fs.readdirSync(dir).length === 0) fs.rmdirSync(dir);
}

// ---------------------------------------------------------------------------
// --check: read-only drift gate. Compares the upstream working tree, the
// manifest, and the on-disk vendored copies. Any missing/extra/hash/len drift
// exits 1. When upstream is unavailable (CI without the checkout) it SKIPs with
// exit 0 so the gate never reds a machine that legitimately lacks the source.
// ---------------------------------------------------------------------------
function runCheck() {
  if (!fs.existsSync(SRC) || !fs.statSync(SRC).isDirectory()) {
    console.log(`SKIP: upstream skill directory not available: ${SRC}`);
    process.exit(0);
  }

  const manifest = readManifest();
  if (!manifest) {
    console.error(`FAIL: manifest not found or invalid: ${MANIFEST_PATH}`);
    process.exit(1);
  }
  const multi = skillEntry(manifest, "pebrel-multi-agent");
  const runtime = skillEntry(manifest, "pebrel-runtime");
  if (!multi || !runtime) {
    console.error("FAIL: manifest is missing pebrel-multi-agent or pebrel-runtime");
    process.exit(1);
  }

  const upstream = new Map(upstreamMultiAgent().map((f) => [f.rel, f]));
  const problems = [];

  for (const [rel, file] of upstream) {
    const meta = multi.files[rel];
    if (!meta) {
      problems.push(`missing in manifest: ${rel}`);
      continue;
    }
    const want = { sha256: sha256(file.bytes), len: file.bytes.length };
    if (meta.sha256 !== want.sha256 || meta.len !== want.len) {
      problems.push(`upstream drift: ${rel} (sha ${meta.sha256.slice(0, 12)} -> ${want.sha256.slice(0, 12)}, len ${meta.len} -> ${want.len})`);
    }
  }
  for (const rel of Object.keys(multi.files)) {
    if (!upstream.has(rel)) problems.push(`extra in manifest (not in upstream): ${rel}`);
  }

  // On-disk vendored copies must match the manifest that build.rs embeds.
  for (const [rel, meta] of Object.entries(multi.files)) {
    const disk = path.join(DEST_SKILL, rel);
    if (!fs.existsSync(disk)) {
      problems.push(`missing on disk: pebrel-multi-agent/${rel}`);
      continue;
    }
    const bytes = readLf(disk);
    if (sha256(bytes) !== meta.sha256 || bytes.length !== meta.len) {
      problems.push(`disk/manifest mismatch: pebrel-multi-agent/${rel}`);
    }
  }
  for (const [rel, meta] of Object.entries(runtime.files)) {
    const disk = path.join(DEST_RUNTIME, rel);
    if (!fs.existsSync(disk)) {
      problems.push(`missing on disk: pebrel-runtime/${rel}`);
      continue;
    }
    const bytes = readLf(disk);
    if (sha256(bytes) !== meta.sha256 || bytes.length !== meta.len) {
      problems.push(`disk/manifest mismatch: pebrel-runtime/${rel}`);
    }
  }

  if (problems.length) {
    console.error(`FAIL: ${problems.length} drift(s) detected:`);
    for (const line of problems) console.error(`  - ${line}`);
    process.exit(1);
  }

  console.log(
    `OK: upstream ${upstream.size} multi-agent files match manifest and vendored tree ` +
      `(runtime ${Object.keys(runtime.files).length} files intact; multi-agent version ${multi.version})`,
  );
  process.exit(0);
}

// ---------------------------------------------------------------------------
// Default: re-vendor from upstream and regenerate manifest.json.
// ---------------------------------------------------------------------------
function runVendor() {
  if (!fs.existsSync(SRC) || !fs.statSync(SRC).isDirectory()) {
    console.error(`FAIL: upstream skill directory not available: ${SRC}`);
    process.exit(2);
  }

  const existing = readManifest();
  const multiVersion = opts.version || DEFAULT_MULTI_VERSION;
  const topVersion = opts["top-version"] || existing?.version || "2.8.0";
  const runtimeVersion =
    opts["runtime-version"] || skillEntry(existing, "pebrel-runtime")?.version || "2.8.0";

  // --- pebrel-multi-agent: copy upstream (LF-folded) and prune stale files. ---
  const copied = upstreamMultiAgent();
  fs.mkdirSync(DEST_SKILL, { recursive: true });
  for (const { rel, bytes } of copied) {
    const target = path.join(DEST_SKILL, rel);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, bytes);
  }
  const keep = new Set(copied.map((f) => f.rel));
  let pruned = 0;
  for (const rel of walk(DEST_SKILL)) {
    if (!keep.has(rel)) {
      fs.rmSync(path.join(DEST_SKILL, rel));
      pruned++;
    }
  }
  removeEmptyDirs(DEST_SKILL);

  // --- pebrel-runtime: re-fold LF in place and re-hash (content is upstream-identical). ---
  if (!fs.existsSync(DEST_RUNTIME)) {
    console.error(`FAIL: vendored runtime directory is missing: ${DEST_RUNTIME}`);
    process.exit(2);
  }
  const runtime = walk(DEST_RUNTIME)
    .filter((rel) => !EXCLUDED_FILE(rel))
    .map((rel) => {
      const target = path.join(DEST_RUNTIME, rel);
      const bytes = readLf(target);
      fs.writeFileSync(target, bytes);
      return { rel, bytes };
    });

  const manifest = {
    version: topVersion,
    skills: [
      { name: "pebrel-runtime", version: runtimeVersion, files: filesMap(runtime) },
      { name: "pebrel-multi-agent", version: multiVersion, files: filesMap(copied) },
    ],
  };
  fs.writeFileSync(MANIFEST_PATH, JSON.stringify(manifest, null, 2) + "\n");

  const all = [...copied, ...runtime];
  const total = all.reduce((sum, f) => sum + f.bytes.length, 0);
  const crlf = all.filter((f) => f.bytes.includes(0x0d)).map((f) => f.rel);
  console.log(
    JSON.stringify(
      {
        multi_agent_files: copied.length,
        runtime_files: runtime.length,
        pruned_stale_files: pruned,
        multi_agent_version: multiVersion,
        runtime_version: runtimeVersion,
        top_version: topVersion,
        bytes: total,
        crlf_remaining: crlf,
        largest: [...copied]
          .sort((a, b) => b.bytes.length - a.bytes.length)
          .slice(0, 8)
          .map((f) => [f.rel, f.bytes.length]),
      },
      null,
      2,
    ),
  );
}

if (opts.check) runCheck();
else runVendor();
