import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { randomBytes, createHash } from "node:crypto";
import { spawn, execFileSync } from "node:child_process";
import { EventEmitter } from "node:events";
import { fileURLToPath } from "node:url";
import { isMain } from "../scripts/is-main.mjs";
import { PiAgentSession } from "./pi-agent-session.mjs";
import { AcpAgentSession } from "./acp-agent-session.mjs";
import {
  getCli,
  getAcpConfig,
  buildMemberArgs,
  normalizeCliName,
  permissionArgs,
  prepareWorkerAgent,
} from "../scripts/cli-catalog.mjs";
import { writeMcpConfigFile } from "./orch.mjs";

const pendingHosts = new Map();
const script = fileURLToPath(import.meta.url);
const hash = createHash('sha256');
for (const file of ['agent-runtime-host', 'provider-adapter', 'acp-agent-session', 'pi-agent-session', 'acp-client', 'pi-rpc-client', '../scripts/cli-catalog']) {
  hash.update(fs.readFileSync(new URL(`${file}.mjs`, import.meta.url), 'utf8').replace(/\r\n/g, '\n'));
}
export const hostIdentity = Object.freeze({ version: '2.8.23', fingerprint: hash.digest('hex') });
const compatible = value => value?.version === hostIdentity.version && value.fingerprint === hostIdentity.fingerprint;
const scriptDir = path.dirname(script);

const sameTarget = (a, b) =>
  Boolean(
    a &&
      b &&
      a.pane_id === b.pane_id &&
      a.window_id === b.window_id &&
      a.pebrel_process_id === b.pebrel_process_id &&
      a.pebrel_generation === b.pebrel_generation,
  );

const json = (res, status, body) => {
  res.writeHead(status, { "Content-Type": "application/json", "Cache-Control": "no-store" });
  res.end(JSON.stringify(body));
};

async function bodyOf(req) {
  const chunks = [];
  let length = 0;
  for await (const chunk of req) {
    length += chunk.length;
    if (length > 128 * 1024) throw new Error("request_too_large");
    chunks.push(chunk);
  }
  return JSON.parse(Buffer.concat(chunks));
}

function piLaunchOptions(member, sessionDir, project, env) {
  const args = ["--session-dir", sessionDir];
  const mcpConfig = fs.existsSync(path.join(project, "v2", "daemon.json"))
    ? writeMcpConfigFile(project, member.id, {
        transport: "stdio",
        registration: getCli("pi").mcp.registration,
        sessionKey: member.session_key,
      })
    : null;
  if (member.session_key) {
    args.push(...buildMemberArgs({ ...member, cli: "pi" }, { mcpConfig, platform: "linux" }).slice(1));
  } else {
    if (mcpConfig) args.push("--extension", mcpConfig);
    if (member.model && member.model !== "default") args.push("--model", member.model);
  }
  const bundled = path.join(
    path.dirname(process.execPath),
    "node_modules",
    "@earendil-works",
    "pi-coding-agent",
    "dist",
    "cli.js",
  );
  const configured = env.ORCH_PI_RPC_CLI || (fs.existsSync(bundled) ? bundled : null);
  if (configured) return { kind: "pi", executable: process.execPath, prefixArgs: [configured], args, env };
  return { kind: "pi", executable: process.platform === "win32" ? "pi.exe" : "pi", args, env };
}

function acpLaunchOptions(cli, member, project, env) {
  const acp = getAcpConfig(cli);
  const entry = getCli(cli);
  const command = acp.command || cli;
  const args = [...(acp.args || [])];
  if (acp.add_dir_flag && project) {
    args.push(acp.add_dir_flag, project);
  }
  if (acp.agent_flag && member.id && String(member.id).trim().toLowerCase() !== "lead") {
    const profileFile = prepareWorkerAgent(cli, member.id);
    if (profileFile) args.push(acp.agent_flag, path.basename(path.dirname(profileFile)));
  }
  const mcpServers = fs.existsSync(path.join(project, "v2", "daemon.json"))
    ? [
        {
          name: "pebrel-orch",
          command: process.execPath,
          args: [
            "--disable-warning=ExperimentalWarning",
            path.resolve(scriptDir, "orch-mcp.mjs"),
            "--bus",
            project,
            "--member",
            member.id,
          ],
          env: {
            ORCH_BUS_DIR: project,
            ORCH_MEMBER_ID: member.id,
            ...(member.session_key ? { ORCH_MEMBER_SESSION_KEY: member.session_key } : {}),
          },
        },
      ]
    : [];
  const perm = member.mode ? permissionArgs(cli, member.mode) : null;
  const resolvedMode = perm?.args?.length ? perm.args[perm.args.length - 1] : member.mode || null;
  return {
    kind: cli,
    command,
    args,
    env,
    useShell: Boolean(entry?.windows?.use_shell_for_spawn),
    mcpServers,
    protocolVersion: acp.protocol_version ?? 1,
    model: member.model || null,
    mode: resolvedMode,
    effort: member.effort || null,
  };
}

function buildLaunchOptions(member, sessionDir, project, env) {
  const cli = normalizeCliName(member.cli || "pi");
  if (cli === "pi") return piLaunchOptions(member, sessionDir, project, env);
  if (getAcpConfig(cli)) return acpLaunchOptions(cli, member, project, env);
  throw Object.assign(new Error("unsupported_runtime_adapter"), {
    code: "unsupported_runtime_adapter",
    status: 400,
  });
}

function defaultCreateSession(options) {
  if (options.kind === "pi") return new PiAgentSession(options);
  return new AcpAgentSession(options);
}

export async function startAgentRuntimeHost({
  dir,
  env = process.env,
  createSession = defaultCreateSession,
}) {
  const token = randomBytes(24).toString("hex");
  const projects = new Map();
  const finished = new EventEmitter();
  const revisions = new Map();
  const server = http.createServer(async (req, res) => {
    if (req.headers.authorization !== `Bearer ${token}`) return json(res, 401, { ok: false, error: "unauthorized" });
    if (req.url !== "/sessions" && req.url !== "/health") return json(res, 404, { ok: false, error: "not_found" });
    try {
      if (req.url === '/health' && req.method === 'GET') return json(res, 200, { ok: true, pid: process.pid, ...hostIdentity });
      if (req.url === '/health' && req.method === 'DELETE') {
        json(res, 200, { ok: true });
        void stop();
        return;
      }
      if (req.method !== "POST") return json(res, 404, { ok: false, error: "not_found" });
      const { project, member, action, target, previous, pane_id, cwd, since, id, text, context, ...input } =
        await bodyOf(req);
      if (typeof project !== "string" || !path.isAbsolute(project)) throw new Error("invalid_project_identity");
      let sessions = projects.get(project);
      if (action === 'wait_turn_finished') {
        const reply = () => json(res, 200, { ok: true, revision: revisions.get(project) ?? 0 });
        if (since !== (revisions.get(project) ?? 0)) return reply();
        const timer = setTimeout(reply, 20000);
        finished.once(project, reply);
        res.once('close', () => { clearTimeout(timer); finished.off(project, reply); });
        return;
      }
      if (action === "list") {
        const data = [...(sessions?.values() ?? [])]
          .filter((entry) => entry.session && (!input.bindings || entry.paneId != null ||
            entry.key === (input.bindings[entry.memberId] ?? null)))
          .map(({ session }) => {
            const snapshot = session.snapshot(Number.MAX_SAFE_INTEGER);
            if (input.active?.includes(snapshot.target.member_id)) snapshot.pane.turn_text = session.turnText;
            return snapshot;
          });
        return json(res, 200, { ok: true, sessions: data });
      }
      if (!member || typeof member.id !== "string" || !member.id) throw new Error("invalid_member_identity");
      if (action === "start") {
        const headless = target?.pane_id === null && target.window_id == null;
        if (!target || target.member_id !== member.id || (!headless && (!Number.isSafeInteger(target.pane_id) || !target.pebrel_generation))) {
          throw new Error("invalid_pane_binding");
        }
        if (!sessions) projects.set(project, (sessions = new Map()));
        const slot = member.session_key ? `${member.id}:${member.session_key}` : member.id;
        let entry = sessions.get(slot);
        if (entry) {
          const current = await entry.ready;
          if (current.state !== "exited") {
            if (!sameTarget(current.target, target)) {
              if (!sameTarget(current.target, previous)) {
                return json(res, 409, { ok: false, error: "rpc_session_already_bound" });
              }
              current.target = Object.freeze({ ...target });
              entry.paneId = target.pane_id;
            }
            return json(res, 200, { ok: true, session: current.snapshot(), created: false });
          }
        }
        const storage = createHash("sha256").update(JSON.stringify([project, slot])).digest("hex");
        const sessionDir = path.join(dir, "sessions", storage);
        fs.mkdirSync(sessionDir, { recursive: true, mode: 0o700 });
        const launch = buildLaunchOptions(member, sessionDir, project, env);
        const session = createSession({ target, cwd, member, project, ...launch });
        session.on?.('turn', ({ data }) => {
          if (data.phase !== 'end') return;
          revisions.set(project, (revisions.get(project) ?? 0) + 1);
          finished.emit(project);
        });
        entry = {
          memberId: member.id,
          key: member.session_key ?? null,
          paneId: target.pane_id,
          ready: session.ready().then(() => (entry.session = session)),
        };
        sessions.set(slot, entry);
        try {
          await entry.ready;
          return json(res, 200, { ok: true, session: session.snapshot(), created: true });
        } catch (error) {
          if (sessions.get(slot) === entry) sessions.delete(slot);
          await session.close();
          throw error;
        }
      }
      const entries = [...(sessions?.entries() ?? [])].filter(([, entry]) => entry.memberId === member.id);
      const [slot, entry] =
        entries.find(
          ([, item]) => (id == null || item.session?.id === id) && (pane_id == null || item.paneId === pane_id) &&
            (id != null || member.session_key === undefined || item.key === member.session_key),
        ) ?? [];
      const session = entry && (await entry.ready);
      if (!session) {
        return id && entries.length
          ? json(res, 409, { ok: false, error: "stale_agent_session" })
          : json(res, 404, { ok: false, error: "rpc_session_not_found" });
      }
      if (id !== session.id && action !== "snapshot") return json(res, 409, { ok: false, error: "stale_agent_session" });
      if (action === "snapshot") return json(res, 200, { ok: true, session: session.snapshot(since, input.limit, input.tail) });
      if (action === "close") {
        if (input.expected_seq != null && (session.pane.state_change_seq !== input.expected_seq ||
            session.pane.task_state !== 'running' || session.pane.waiting_permission)) {
          return json(res, 409, { ok: false, error: 'stale_agent_session' });
        }
        await session.close();
        if (sessions.get(slot) === entry) sessions.delete(slot);
        return json(res, 200, { ok: true });
      }
      if (action === "send_turn") await session.send_turn(text, context);
      else await session.control(action, { text, ...input });
      return json(res, 200, { ok: true, session: session.snapshot(Number.MAX_SAFE_INTEGER) });
    } catch (error) {
      return json(res, error.status ?? 400, {
        ok: false,
        error: error.code ?? error.message,
        uncertain: ["PI_RPC_TIMEOUT", "PI_RPC_TRANSPORT", "ACP_TIMEOUT", "ACP_TRANSPORT"].includes(error.code),
      });
    }
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  let shutdown;
  async function stop() {
    if (shutdown) return shutdown;
    shutdown = (async () => {
      const closed = new Promise(resolve => server.close(resolve));
      for (const project of finished.eventNames()) finished.emit(project);
      await Promise.allSettled(
        [...projects.values()].flatMap((sessions) =>
          [...sessions.values()].map(async (entry) => (await entry.ready).close()),
        ),
      );
      await closed;
    })();
    return shutdown;
  }
  return { meta: { token, url: `http://127.0.0.1:${server.address().port}`, ...hostIdentity }, stop };
}

// Old hosts predate authenticated shutdown. Verify both executable script and storage
// directory before signalling a process, never trust a PID supplied by metadata.
function retireLegacy(pid, dir) {
  if (!Number.isSafeInteger(pid) || pid <= 1 || pid === process.pid) return;
  const cmd = process.platform === 'win32'
    ? execFileSync('powershell.exe', ['-NoProfile', '-Command', `(Get-CimInstance Win32_Process -Filter 'ProcessId=${pid}').CommandLine`], { encoding: 'utf8', windowsHide: true, timeout: 5000 }).trim().replaceAll('"', '')
    : fs.readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0').filter(Boolean).join(' ');
  if (cmd.endsWith(` ${script} ${dir}`)) process.kill(pid, 'SIGTERM');
}

async function metadata(dir, injected) {
  try {
    const file = path.join(dir, 'host.json');
    const meta = injected && !fs.existsSync(file) ? injected : JSON.parse(fs.readFileSync(file, 'utf8'));
    if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(meta.url) || !/^[0-9a-f]{48}$/.test(meta.token)) return null;
    const response = await fetch(`${meta.url}/health`, {
      headers: { Authorization: `Bearer ${meta.token}` },
      signal: AbortSignal.timeout(300),
    });
    if (!response.ok) return null;
    const health = await response.json();
    if (compatible(meta) && compatible(health)) return meta;
    const stopped = await fetch(`${meta.url}/health`, { method: 'DELETE',
      headers: { Authorization: `Bearer ${meta.token}` }, signal: AbortSignal.timeout(1500) });
    if (!stopped.ok) retireLegacy(health.pid, dir);
    return null;
  } catch {
    return null;
  }
}

async function ensure(dir) {
  const active = await metadata(dir);
  if (active) return active;
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const child = spawn(process.execPath, [script, dir], { detached: true, stdio: "ignore", windowsHide: true });
  child.on("error", () => {});
  child.unref();
  for (let attempt = 0; attempt < 80; attempt++) {
    const started = await metadata(dir);
    if (started) return started;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error("agent_runtime_host_unavailable");
}

export class AgentRuntimeHostClient {
  constructor(dir, project) {
    this.dir = dir;
    this.project = project;
  }

  async command(action, fields = {}, signal) {
    let meta = action === 'start' ? (this.meta && await metadata(this.dir, this.meta)) : this.meta ?? (await metadata(this.dir));
    if (!meta && action === "list") return { ok: true, sessions: [] };
    if (!meta && action === "start") {
      if (!pendingHosts.has(this.dir)) {
        pendingHosts.set(
          this.dir,
          ensure(this.dir).finally(() => pendingHosts.delete(this.dir)),
        );
      }
      meta = await pendingHosts.get(this.dir);
    }
    if (!meta) return { ok: false, error: "agent_runtime_host_unavailable" };
    this.meta = meta;
    try {
      const response = await fetch(`${meta.url}/sessions`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${meta.token}` },
        body: JSON.stringify({ ...fields, project: this.project, action }),
        signal: signal ?? AbortSignal.timeout(35_000),
      });
      return await response.json();
    } catch {
      this.meta = null;
      return { ok: false, error: "agent_runtime_host_unreachable", uncertain: true };
    }
  }
}

export { startAgentRuntimeHost as startPiRuntimeHost, AgentRuntimeHostClient as PiRuntimeHostClient };

if (isMain(import.meta.url)) {
  const dir = process.argv[2];
  const host = await startAgentRuntimeHost({ dir });
  const temp = path.join(dir, `host-${process.pid}.tmp`);
  fs.writeFileSync(temp, JSON.stringify(host.meta), { mode: 0o600 });
  fs.renameSync(temp, path.join(dir, "host.json"));
  for (const signal of ["SIGINT", "SIGTERM"]) {
    process.once(signal, async () => {
      await host.stop();
      process.exit(0);
    });
  }
}
