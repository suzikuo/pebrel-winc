import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { spawnSync } from "node:child_process";
import { channelInfo, loadCatalog, modelEntries, normalizeCliName } from "../scripts/cli-catalog.mjs";
import { ensureGitExclude } from "../scripts/git-exclude.mjs";
import { APPROVAL_MODES, loadRoleTemplates } from "./orch-config.mjs";
import { parseWslUncPath } from "./project-paths.mjs";
import { linuxToWslUnc, wslDistro } from "./wsl-env.mjs";

const DEFAULT_TEMPLATE = "full-dev";
const OVERRIDES = ["cli", "model", "effort", "mode", "on_leave"];

function record(value) {
  return value != null && typeof value === "object" && !Array.isArray(value);
}

function fail(status, code, message = code, details) {
  throw Object.assign(new Error(message), { status, code, details });
}

function optionalText(value, field) {
  if (value === undefined) return undefined;
  if (typeof value !== "string" || !value.trim() || /[\0\r\n]/.test(value)) {
    fail(400, "invalid_request", `${field} must be a non-empty string`);
  }
  return value.trim();
}

export function listTeamTemplates() {
  const catalog = loadCatalog({ fresh: true });
  const templates = Object.entries(loadRoleTemplates()).map(([id, template]) => ({
    id,
    name: template.team_name,
    members: template.members.map(({ id, role, cli, model, effort, mode, on_leave }) => ({
      id, role, cli, model, effort, mode, on_leave: on_leave === true,
    })),
  }));
  const clis = Object.keys(catalog.clis).map((id) => ({
    id,
    models: [...new Set(["default", ...modelEntries(id).map((model) => model.id).filter(Boolean)])],
    supported_channels: channelInfo(id).supported_channels,
  }));
  return { ok: true, default_template: DEFAULT_TEMPLATE, templates, clis };
}

function defaultWslDistro() {
  const result = spawnSync("wsl.exe", ["--cd", "/", "--exec", "printenv", "WSL_DISTRO_NAME"], {
    encoding: "utf8", windowsHide: true, timeout: 8000,
  });
  return result.status === 0 ? result.stdout.trim() : null;
}

function resolveRoot(raw, distroHint) {
  const root = optionalText(raw, "root");
  if (!root) fail(400, "invalid_root", "root is required");
  const win = process.platform === "win32";
  const unc = parseWslUncPath(root);
  const posix = root.startsWith("/") && !root.startsWith("//");
  let diskRoot;
  let wsl = null;
  if (unc || (posix && (win || distroHint))) {
    if (unc && distroHint && unc.distro.toLowerCase() !== distroHint.toLowerCase()) {
      fail(400, "invalid_wsl_distro", "WSL distro does not match the UNC root");
    }
    const distro = unc?.distro || distroHint || defaultWslDistro();
    if (!distro || /[\\/:\0\r\n]/.test(distro) || distro === "." || distro === "..") {
      fail(400, "invalid_wsl_distro", "Use a WSL UNC path or choose an installed WSL distro");
    }
    if (!win && wslDistro()?.toLowerCase() !== distro.toLowerCase()) {
      fail(400, "invalid_wsl_distro", "The Hub cannot access this WSL distro");
    }
    const linuxRoot = path.posix.normalize(unc?.guest || root).replace(/\/$/, "") || "/";
    const linuxBus = path.posix.join(linuxRoot, ".agent-bus");
    const uncRoot = linuxToWslUnc(linuxRoot, distro);
    wsl = { distro, user: null, linux_root: linuxRoot, linux_bus: linuxBus, unc_root: uncRoot,
      unc_bus: linuxToWslUnc(linuxBus, distro) };
    diskRoot = win ? uncRoot : linuxRoot;
  } else {
    if (distroHint || !path.isAbsolute(root) || /^[\\/]{2}(?:[?.]|wsl\.localhost|wsl\$)(?:[\\/]|$)/i.test(root)
      || (win && !/^(?:[a-z]:[\\/]|[\\/]{2})/i.test(root))) {
      fail(400, "invalid_root", "root must be an absolute Windows or WSL directory");
    }
    diskRoot = path.resolve(root);
  }
  if (!fs.statSync(diskRoot, { throwIfNoEntry: false })?.isDirectory()) {
    fail(400, "invalid_root", `Project directory does not exist: ${root}`);
  }
  if (!wsl) diskRoot = fs.realpathSync(diskRoot);
  return { root: wsl?.unc_root || diskRoot, diskRoot, wsl };
}

function makeTeam(body, project, diskRoot, validateTeam) {
  const id = optionalText(body.template, "template") ?? DEFAULT_TEMPLATE;
  const templates = loadRoleTemplates();
  if (!Object.hasOwn(templates, id)) fail(400, "unknown_template", `Unknown team template: ${id}`);
  const template = templates[id];
  const catalog = loadCatalog({ fresh: true });
  const members = new Map(template.members.map((seat) => [seat.id, { ...seat }]));
  const approvalMode = optionalText(body.approval_mode, "approval_mode")?.toLowerCase() || "auto-safe";
  if (!APPROVAL_MODES.has(approvalMode)) fail(400, "invalid_team", "Unsupported approval mode");
  if (body.members !== undefined && !Array.isArray(body.members)) {
    fail(400, "invalid_members", "members must be an array of template member overrides");
  }
  const seen = new Set();
  for (const override of body.members || []) {
    if (!record(override) || !members.has(override.id) || seen.has(override.id)
      || Object.keys(override).some((key) => key !== "id" && !OVERRIDES.includes(key))) {
      fail(400, "invalid_members", "Each override must name a distinct template member and editable fields");
    }
    seen.add(override.id);
    const member = members.get(override.id);
    if (Object.hasOwn(override, "cli")) {
      const cli = normalizeCliName(optionalText(override.cli, "cli"), catalog);
      if (!Object.hasOwn(catalog.clis, cli)) fail(400, "invalid_members", `Unknown CLI: ${override.cli}`);
      if (cli !== normalizeCliName(member.cli, catalog)) {
        member.cli = cli;
        member.model = "default";
        delete member.effort;
        delete member.mode;
      }
    }
    for (const field of OVERRIDES.slice(1)) {
      if (!Object.hasOwn(override, field)) continue;
      if (field === "on_leave") {
        if (typeof override.on_leave !== "boolean") fail(400, "invalid_members", "on_leave must be a boolean");
        member.on_leave = override.on_leave;
      } else {
        member[field] = optionalText(override[field], field);
      }
    }
  }
  const team = { ...template, team_name: project.name, group: project.group,
    project: project.wsl?.linux_root || diskRoot, approval_mode: approvalMode,
    members: [...members.values()], updated_at: new Date().toISOString() };
  const errors = validateTeam(team);
  if (errors.length) fail(400, "invalid_team", "Invalid team configuration", errors);
  return team;
}

function existingRoster(teamPath, validateTeam) {
  const stat = fs.lstatSync(teamPath, { throwIfNoEntry: false });
  if (!stat) return null;
  if (stat.isFile()) {
    try {
      const team = JSON.parse(fs.readFileSync(teamPath, "utf8").replace(/^\uFEFF/, ""));
      if (!validateTeam(team).length) return team;
    } catch { /* Keep any existing roster on disk. */ }
  }
  fail(409, "team_conflict", `Existing team.json is not a valid roster: ${teamPath}`);
}

function createRoster(file, team) {
  const bytes = Buffer.from(`${JSON.stringify(team, null, 2)}\n`);
  const temp = `${file}.${crypto.randomUUID()}.tmp`;
  const tempFile = fs.openSync(temp, "wx", 0o644);
  try {
    try {
      fs.writeFileSync(tempFile, bytes);
    } finally {
      fs.closeSync(tempFile);
    }
    publishRoster(temp, file, bytes);
  } finally {
    fs.unlinkSync(temp);
  }
  return () => {
    if (fs.existsSync(file) && fs.readFileSync(file).equals(bytes)) fs.unlinkSync(file);
  };
}

function publishRoster(temp, file, bytes) {
  try {
    // A completed file takes the name in one operation and never replaces a roster.
    fs.linkSync(temp, file);
  } catch (error) {
    if (error.code === "EEXIST") fail(409, "team_conflict", "A team already exists at this root");
    // Some network filesystems, including WSL shares, lack hard-link support.
    if (!["ENOSYS", "ENOTSUP", "EOPNOTSUPP", "EPERM", "EXDEV", "EINVAL"].includes(error.code)) throw error;
    let fd;
    try {
      fd = fs.openSync(file, "wx", 0o644);
      fs.writeFileSync(fd, bytes);
    } catch (cause) {
      if (cause.code === "EEXIST") fail(409, "team_conflict", "A team already exists at this root");
      if (fd !== undefined) {
        fs.closeSync(fd);
        fd = undefined;
        fs.unlinkSync(file);
      }
      throw cause;
    } finally {
      if (fd !== undefined) fs.closeSync(fd);
    }
  }
}

export function handleProjectInit(body, { registry, saveRegistry, samePathKey, uniqueProjectId, slugify, validateTeam }) {
  try {
    if (!record(body) || (body.start_now !== undefined && typeof body.start_now !== "boolean")) {
      fail(400, "invalid_request", "Expected an object with an optional boolean start_now");
    }
    const pane = body.coordinator_pane_id;
    if (pane != null && (!Number.isSafeInteger(pane) || pane <= 0)) {
      fail(400, "invalid_request", "coordinator_pane_id must be a positive integer");
    }
    const { root, diskRoot, wsl } = resolveRoot(body.root, optionalText(body.wsl_distro, "wsl_distro"));
    const bus = path.join(diskRoot, ".agent-bus");
    const teamPath = path.join(bus, "team.json");
    const busStat = fs.lstatSync(bus, { throwIfNoEntry: false });
    if (busStat && !busStat.isDirectory()) fail(409, "team_conflict", ".agent-bus is not a directory");
    const existing = existingRoster(teamPath, validateTeam);
    const sameRoot = (other) => wsl || process.platform === "win32" ? samePathKey(other, root) : other === root;
    const registered = registry.projects.find((project) => sameRoot(project.root));
    const basename = (wsl ? path.posix.basename(wsl.linux_root) : path.basename(root)) || "project";
    const name = optionalText(body.name, "name") || basename;
    const requestedGroup = optionalText(body.group, "group");
    const group = (typeof existing?.group === "string" && existing.group.trim()) || requestedGroup || name;
    const roots = existing?.roots?.map((p) => wsl && p.startsWith("/") ? linuxToWslUnc(p, wsl.distro) : p);
    const project = registered || {
      id: uniqueProjectId(slugify(name), root, sameRoot), name, root, bus, group, roots: roots || [root],
      runtime: wsl ? "wsl" : "local", ...(wsl ? { wsl } : {}), added_at: new Date().toISOString(),
    };
    const team = existing || makeTeam(body, project, diskRoot, validateTeam);
    const previousTombstones = registry.ignored_roots;
    const created = !registered;
    const undo = [];
    try {
      undo.push(ensureGitExclude(diskRoot, wsl));
      if (!existing) {
        if (!busStat) {
          fs.mkdirSync(bus);
          undo.push(() => fs.rmdirSync(bus));
        }
        undo.push(createRoster(teamPath, team));
      }
      if (created) registry.projects.push(project);
      registry.ignored_roots = previousTombstones.filter((other) => !sameRoot(other));
      if (created || registry.ignored_roots.length !== previousTombstones.length) saveRegistry();
    } catch (err) {
      if (created && registry.projects.at(-1) === project) registry.projects.pop();
      registry.ignored_roots = previousTombstones;
      for (const revert of undo.reverse()) {
        try { revert(); } catch { /* Keep any side effect another writer now owns. */ }
      }
      throw err;
    }
    return { ok: true, project, created, team_initialized: !existing,
      startOptions: body.start_now ? { coordinator_pane_id: pane, spawn_coordinator: pane == null } : null };
  } catch (error) {
    const status = error.status || 500;
    return { ok: false, status, payload: { ok: false, error: error.status ? error.code : "project_init_failed",
      message: error.message, details: error.details } };
  }
}
