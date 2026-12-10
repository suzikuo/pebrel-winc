import fs from "node:fs";
import path from "node:path";
import { Readable } from "node:stream";
import { daemonMetaPath, readDaemonMeta, startDaemon } from "./orch-daemon.mjs";
import { PaneOwnership } from "./pane-ownership.mjs";

export const PROJECT_MOUNT_PREFIX = "/__orch/projects/";

export class ProjectMounts {
  #projects = new Map();
  #buses = new Map();
  #ownership;

  constructor({ claimsDir = null } = {}) {
    this.#ownership = new PaneOwnership(claimsDir);
  }

  get(id) { return this.#projects.get(id)?.context; }

  async mount(id, { root, bus, origin, runtimeHostDir, options = {} }) {
    const mounted = this.#projects.get(id);
    if (mounted) return mounted.ready;
    if (![root, bus].every((value) => typeof value === "string" && path.isAbsolute(value))) {
      throw new Error("invalid_local_mount_path");
    }
    const canonicalRoot = fs.realpathSync(root);
    const canonicalBus = fs.realpathSync(bus);
    if (process.platform === "win32" && [canonicalRoot, canonicalBus, root, bus].some((value) => value.startsWith("\\\\"))) {
      throw new Error("local_mount_requires_local_filesystem");
    }
    const key = process.platform === "win32" ? canonicalBus.toLowerCase() : canonicalBus;
    if (this.#buses.has(key)) throw new Error("bus_already_mounted");
    const url = `${origin}${PROJECT_MOUNT_PREFIX}${encodeURIComponent(id)}`;
    const entry = { key, context: null, ready: null };
    this.#projects.set(id, entry);
    this.#buses.set(key, id);
    entry.ready = this.#open(canonicalBus, canonicalRoot, url, id, runtimeHostDir, options).then((context) => {
      entry.context = context;
      return context;
    }).catch((error) => {
      this.#projects.delete(id);
      this.#buses.delete(key);
      throw error;
    });
    return entry.ready;
  }

  async #open(bus, root, url, id, runtimeHostDir, options) {
    const old = readDaemonMeta(bus);
    if (old?.url) {
      const health = await fetch(`${old.url}/health`, { signal: AbortSignal.timeout(800) }).catch(() => null);
      if (health?.ok) throw Object.assign(new Error("project_already_served"), { status: 409 });
    }
    const stateDir = path.dirname(daemonMetaPath(bus));
    const db = path.join(stateDir, "state.sqlite");
    fs.mkdirSync(stateDir, { recursive: true });
    for (const file of [stateDir, db, `${db}-wal`, `${db}-shm`]) {
      if (fs.lstatSync(file, { throwIfNoEntry: false })?.isSymbolicLink()) throw new Error("project_sqlite_symlink");
      if (process.platform === "win32" && fs.existsSync(file) && fs.realpathSync(file).startsWith("\\\\")) {
        throw new Error("project_sqlite_requires_local_filesystem");
      }
      if (process.platform === "linux" && fs.existsSync(file) && fs.statfsSync(file).type === 0x01021997) {
        throw new Error("project_sqlite_requires_local_filesystem");
      }
    }
    return startDaemon({ ...options, busDir: bus, projectRoot: root,
      mount: { url, id, paneOwnership: this.#ownership, runtimeHostDir } });
  }

  async unmount(id) {
    const entry = this.#projects.get(id);
    if (!entry) return false;
    try { await (await entry.ready).stop(); }
    finally {
      this.#projects.delete(id);
      this.#buses.delete(entry.key);
    }
    return true;
  }

  async stop() {
    await Promise.allSettled([...this.#projects.keys()].map((id) => this.unmount(id)));
  }
}

export function routeMountedProject(req, res, url, mounts) {
  if (!url.pathname.startsWith(PROJECT_MOUNT_PREFIX)) return false;
  const [id, ...rest] = url.pathname.slice(PROJECT_MOUNT_PREFIX.length).split("/");
  const project = mounts.get(decodeURIComponent(id));
  if (!project) {
    res.writeHead(404, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: false, error: "project_not_mounted" }));
    return true;
  }
  return project.handleRequest(req, res, `/${rest.join("/")}${url.search}`);
}

export async function mountedJson(project, route, { body, method }) {
  const req = Readable.from(body == null ? [] : [Buffer.from(JSON.stringify(body))]);
  req.method = method;
  req.headers = { authorization: `Bearer ${project.meta.token}` };
  let status, response;
  const res = {
    writeHead(value) { status = value; },
    end(value) { response = value; },
  };
  await project.handleRequest(req, res, route);
  return { status, data: response ? JSON.parse(response) : {} };
}
