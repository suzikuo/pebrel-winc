import { EventEmitter } from "node:events";
import { readFile } from "node:fs/promises";
import { createConnection } from "node:net";
import os from "node:os";
import path from "node:path";

const PROTOCOL = "nebula.runtime";
const MAX_REPLY = 8 * 1024 * 1024;
const MAX_REQUEST = 128 * 1024;
const MAX_PENDING = 64;

function failure(code, message = code, uncertain = false) {
  return { ok: false, error: { code, message, uncertain } };
}

export async function resolveRuntimeEndpoint(env = process.env, platform = process.platform) {
  if (env.NEBULA_PANE_REMOTE === "1") return null;
  let value = env.PEBREL_RUNTIME_ENDPOINT;
  if (value == null || value === "resident") {
    const config = env.PEBREL_CONFIG_DIR || env.NEBULA_CONFIG_DIR || (platform === "win32"
      ? path.join(env.LOCALAPPDATA || env.APPDATA || os.homedir(), "PebrelWincNative")
      : platform === "darwin" ? path.join(os.homedir(), "Library", "Application Support", "Pebrel")
        : path.join(env.XDG_CONFIG_HOME || path.join(os.homedir(), ".config"), "pebrel"));
    try { value = await readFile(env.PEBREL_RUNTIME_PORT_FILE || path.join(config, "runtime.port"), "utf8"); }
    catch { return null; }
  }
  const [rawPort, token] = value.trim().split(/\s+/);
  const port = /^[0-9]{1,5}$/.test(rawPort) ? Number(rawPort) : 0;
  return port > 0 && port <= 65535 && /^[0-9a-f]{32}$/i.test(token ?? "") ? { port, token } : null;
}

export class PebrelRuntimeClient extends EventEmitter {
  constructor({ endpoint = resolveRuntimeEndpoint, connect = createConnection } = {}) {
    super();
    this.endpoint = endpoint;
    this.connectSocket = connect;
    this.pending = new Map();
    this.nextId = 0;
    this.revision = 0;
    this.confirmed = false;
  }

  open() {
    if (this.closed) return Promise.resolve(failure("runtime_connection_closed"));
    if (this.socket?.ready) return Promise.resolve({ ok: true });
    this.opening ??= this.connect().finally(() => { this.opening = null; });
    return this.opening;
  }

  async connect() {
    const endpoint = await this.endpoint();
    if (!endpoint || this.closed) return failure("runtime_endpoint_unavailable");
    const replaced = this.lastHost != null && (this.lastHost.token !== endpoint.token || this.lastHost.port !== endpoint.port);
    if (this.token !== endpoint.token || this.port !== endpoint.port) {
      this.revision = 0;
      this.token = endpoint.token;
      this.port = endpoint.port;
    }
    const socket = this.connectSocket({ host: "127.0.0.1", port: endpoint.port });
    this.socket = socket;
    socket.setNoDelay(true);
    socket.setEncoding("utf8");
    socket.setTimeout(8000, () => socket.destroy());
    socket.on("error", () => {});
    socket.once("close", () => {
      if (this.socket !== socket) return;
      this.socket = null;
      for (const [id, entry] of this.pending) {
        this.finish(id, failure("runtime_connection_lost", "Pebrel connection closed before the response", entry.mutation));
      }
      if (socket.authenticated) this.emit("disconnect");
    });
    let buffer = "";
    socket.on("data", (chunk) => {
      buffer += chunk;
      let newline;
      while ((newline = buffer.indexOf("\n")) !== -1) {
        if (newline > MAX_REPLY) { socket.destroy(); return; }
        const line = buffer.slice(0, newline);
        buffer = buffer.slice(newline + 1);
        let message;
        try { message = JSON.parse(line); }
        catch { socket.destroy(); return; }
        if (message?.protocol !== PROTOCOL || message.version !== 1) { socket.destroy(); return; }
        if (message.id != null) {
          const entry = this.pending.get(message.id);
          if (entry?.method === "runtime.connect" && message.ok) {
            socket.authenticated = message;
            this.confirmed = true;
            this.lastHost = endpoint;
            if (!message.result.resumed) this.revision = 0;
            this.emit("connect", { ...message.result, replaced });
            continue;
          }
          this.finish(message.id, message);
        } else if (socket.authenticated && message.event) {
          if (message.event === "runtime.snapshot") this.revision = message.revision;
          if (message.event === "runtime.synced") {
            socket.ready = true;
            this.finish(socket.authenticated.id, socket.authenticated);
          }
          this.emit("frame", message);
        }
      }
      if (buffer.length > MAX_REPLY) socket.destroy();
    });
    const connected = await this.write(socket, "runtime.connect", { since_revision: this.revision || null }, 5000, false);
    if (!connected.ok) socket.destroy();
    return connected;
  }

  finish(id, response) {
    const entry = this.pending.get(id);
    if (!entry) return;
    this.pending.delete(id);
    clearTimeout(entry.timer);
    entry.resolve(response);
  }

  write(socket, method, params, timeout, mutation) {
    if (this.pending.size >= MAX_PENDING) return Promise.resolve(failure("runtime_queue_full"));
    const id = String(++this.nextId);
    const frame = JSON.stringify({ protocol: PROTOCOL, version: 1, id, token: this.token, method, params }) + "\n";
    if (Buffer.byteLength(frame) > MAX_REQUEST) return Promise.resolve(failure("request_too_large"));
    if (socket.destroyed) return Promise.resolve(failure("runtime_connection_lost"));
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        this.finish(id, failure("runtime_request_timeout", "Pebrel did not respond before the deadline", mutation));
        if (method === "runtime.connect") socket.destroy();
      }, timeout);
      timer.unref();
      this.pending.set(id, { method, mutation, timer, resolve });
      socket.write(frame, (error) => { if (error) socket.destroy(); });
    });
  }

  async request(method, params = {}, { timeout = 8000, mutation = false } = {}) {
    const ready = await this.open();
    if (!ready.ok) return ready;
    return this.socket?.ready
      ? this.write(this.socket, method, params, timeout, mutation)
      : failure("runtime_connection_lost");
  }

  close() {
    this.closed = true;
    this.socket?.destroy();
  }
}
