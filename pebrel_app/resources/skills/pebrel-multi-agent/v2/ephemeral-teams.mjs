import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

function fail(message, status = 400) {
  throw Object.assign(new Error(message), { status });
}

// Only roots allocated by this Hub are eligible for recursive cleanup. Never
// derive a deletion path from a request, a project registration or team.json.
export function ephemeralTeams({ registry, mounts, mount, writeJson, summary, forget, invalidate }) {
  const owned = new Map();
  let stopping = false;

  async function dispose(entry) {
    const { project, root } = entry;
    await mounts.unmount(project.id);
    forget(project.id);
    await fs.promises.rm(root, { recursive: true, force: true, maxRetries: 5 });
    owned.delete(project.id);
    return { ok: true, project_id: project.id, disbanded: true };
  }

  function serialize(entry, operation) {
    const next = entry.pending.then(() => {
      if (!owned.has(entry.project.id)) fail('ephemeral_team_not_found', 404);
      return operation();
    });
    entry.pending = next.catch(() => {});
    return next;
  }

  async function update(entry, body) {
    const { project } = entry;
    const daemon = mounts.get(project.id);
    if (!daemon) fail('ephemeral_daemon_offline', 409);
    await daemon.updateEphemeralPanes(body);
    invalidate(project.id);
    return { ok: true, project_id: project.id, project: await summary(project, { force: true }) };
  }

  function create(body) {
    const max_rounds = body?.max_rounds ?? 3;
    if (!Number.isSafeInteger(max_rounds) || max_rounds < 1) fail('invalid_max_rounds');
    if (!Array.isArray(body?.panes) || !body.panes.length) fail('panes_required');
    const name = String(body.name ?? '').trim() || '⚡ 临时团队';
    const parent = path.join(os.tmpdir(), 'pebrel-ephemeral');
    fs.mkdirSync(parent, { recursive: true, mode: 0o700 });
    if (fs.lstatSync(parent).isSymbolicLink()) fail('invalid_ephemeral_root');
    const root = fs.mkdtempSync(path.join(parent, 'team-'));
    const id = path.basename(root);
    const project = { id, name, root, roots: [root], bus: path.join(root, '.agent-bus'), group: id, ephemeral: true };
    if (registry.projects.some(p => p.id === id)) {
      fs.rmdirSync(root);
      fail('project_id_conflict', 409);
    }
    const entry = { project, root, pending: Promise.resolve() };
    owned.set(id, entry);
    return serialize(entry, async () => {
      try {
        fs.mkdirSync(project.bus, { mode: 0o700 });
        writeJson(path.join(project.bus, 'team.json'), {
          team_name: name, group: id, ephemeral: true, max_rounds, members: [], worktree_policy: { enabled: false },
        });
        registry.projects.push(project);
        await mount(project);
        return await update(entry, { panes: body.panes });
      } catch (error) {
        await dispose(entry);
        throw error;
      }
    });
  }

  return {
    async request(method, id, panes, body) {
      if (stopping) fail('hub_stopping', 503);
      if (!id && method === 'POST') return create(body);
      const entry = owned.get(id);
      if (!entry) fail('ephemeral_team_not_found', 404);
      if (panes && method === 'POST') return serialize(entry, () => update(entry, body));
      if (!panes && method === 'DELETE') return serialize(entry, () => dispose(entry));
      fail('method_not_allowed', 405);
    },
    async stop() {
      stopping = true;
      await Promise.all([...owned.values()].map(async entry => {
        await entry.pending;
        if (owned.has(entry.project.id)) await dispose(entry);
      }));
    },
  };
}

export function durableRegistry(registry) {
  const transient = new Set(registry.projects.filter(p => p.ephemeral).map(p => p.id));
  return { ...registry, projects: registry.projects.filter(p => !p.ephemeral),
    daemons: registry.daemons.filter(d => !transient.has(d.project_id)) };
}
