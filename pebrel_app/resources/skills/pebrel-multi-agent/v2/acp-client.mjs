import { spawn } from "node:child_process";

const DEFAULT_MAX_FRAME_BYTES = 32 * 1024 * 1024;
const STDERR_TAIL_BYTES = 8 * 1024;
const MAX_TIMER_MS = 2 ** 31 - 1;
const DEFAULT_PROMPT_TIMEOUT_MS = 30 * 60_000;

function positiveLimit(value, name, maximum = Number.MAX_SAFE_INTEGER) {
  if (!Number.isSafeInteger(value) || value < 1 || value > maximum) {
    throw new RangeError(`${name} must be an integer between 1 and ${maximum}`);
  }
  return value;
}

export function normalizeMcpEnv(env) {
  if (!env) return [];
  if (Array.isArray(env)) {
    return env
      .filter((item) => item && typeof item.name === "string" && item.value !== undefined)
      .map((item) => ({ name: item.name, value: String(item.value) }));
  }
  if (typeof env === "object") {
    return Object.entries(env)
      .filter(([, value]) => value !== undefined && value !== null)
      .map(([name, value]) => ({ name, value: String(value) }));
  }
  return [];
}

export function normalizeMcpServers(mcpServers = []) {
  if (!Array.isArray(mcpServers)) return [];
  return mcpServers.filter(Boolean).map((server) => {
    const out = { ...server };
    if (server.env !== undefined) out.env = normalizeMcpEnv(server.env);
    if (server.args !== undefined) out.args = Array.isArray(server.args) ? server.args.map(String) : [];
    return out;
  });
}

export class AcpError extends Error {
  constructor(code, message, { cause, rpcError, response, exit } = {}) {
    super(message, { cause });
    this.name = "AcpError";
    this.code = code;
    if (rpcError) this.rpcError = rpcError;
    if (response) this.response = response;
    if (exit) this.exit = exit;
  }
}

/**
 * Universal ACP (Agent Client Protocol) JSON-RPC 2.0 stdio client.
 * Handles bidirectional requests (e.g. session/request_permission) and
 * session/update notifications over newline-delimited JSON.
 */
export class AcpClient {
  #child;
  #nextId = 0;
  #pending = new Map();
  #listeners = new Set();
  #onRequest;
  #writes = Promise.resolve();
  #frame = [];
  #frameBytes = 0;
  #decoder = new TextDecoder("utf-8", { fatal: true });
  #stderr = Buffer.alloc(0);
  #requestTimeoutMs;
  #shutdownGraceMs;
  #maxFrameBytes;
  #reportListenerError;
  #closing = false;
  #exited = false;
  #stdinClosed = false;
  #stdoutEnded = false;
  #failure;
  #shutdownTimer;
  #resolveClosed;
  #closed = new Promise((resolve) => {
    this.#resolveClosed = resolve;
  });

  constructor({
    child,
    command = "agy",
    args = ["acp", "--stdio"],
    cwd,
    env,
    useShell = false,
    requestTimeoutMs = 30_000,
    shutdownGraceMs = 2_000,
    maxFrameBytes = DEFAULT_MAX_FRAME_BYTES,
    onRequest = null,
    onListenerError = (error) => process.emitWarning(error instanceof Error ? error : String(error)),
  } = {}) {
    this.#requestTimeoutMs = positiveLimit(requestTimeoutMs, "requestTimeoutMs", MAX_TIMER_MS);
    this.#shutdownGraceMs = positiveLimit(shutdownGraceMs, "shutdownGraceMs", MAX_TIMER_MS);
    this.#maxFrameBytes = positiveLimit(maxFrameBytes, "maxFrameBytes");
    this.#onRequest = onRequest;
    this.#reportListenerError = onListenerError;
    this.#child =
      child ??
      spawn(command, args, {
        cwd,
        env,
        stdio: ["pipe", "pipe", "pipe"],
        windowsHide: true,
        shell: Boolean(useShell && process.platform === "win32"),
      });

    const { stdin, stdout, stderr } = this.#child;
    for (const [name, stream] of Object.entries({ stdin, stdout, stderr })) {
      stream.on("error", (cause) => this.#fail("ACP_TRANSPORT", `ACP ${name} failed`, cause));
    }
    stdin.once("close", () => {
      this.#stdinClosed = true;
      this.#expectExit("stdin");
    });
    stdout.on("data", (chunk) => this.#read(chunk));
    stdout.once("end", () => this.#endOutput());
    stdout.once("close", () => this.#endOutput());
    stderr.on("data", (chunk) => {
      const tail = Buffer.concat([this.#stderr, Buffer.from(chunk).subarray(-STDERR_TAIL_BYTES)]);
      this.#stderr = tail.subarray(-STDERR_TAIL_BYTES);
    });
    this.#child.on("error", (cause) => this.#fail("ACP_TRANSPORT", "ACP subprocess failed", cause));
    this.#child.once("exit", () => {
      this.#exited = true;
      clearTimeout(this.#shutdownTimer);
    });
    this.#child.once("close", (code, signal) => this.#finish(code, signal));
  }

  get pid() {
    return this.#child.pid;
  }

  get closed() {
    return this.#closed;
  }

  setRequestHandler(handler) {
    this.#onRequest = handler;
  }

  subscribe(listener) {
    if (typeof listener !== "function") throw new TypeError("Expected an ACP event listener");
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  async request(method, params = {}, { timeoutMs = this.#requestTimeoutMs } = {}) {
    if (typeof method !== "string" || !method) throw new TypeError("Expected an ACP JSON-RPC method");
    positiveLimit(timeoutMs, "timeoutMs", MAX_TIMER_MS);
    this.#assertWritable();

    const id = ++this.#nextId;
    const line = JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n";
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.#pending.delete(id);
        reject(new AcpError("ACP_TIMEOUT", `ACP ${method} did not respond within ${timeoutMs} ms`));
      }, timeoutMs);
      timer.unref?.();
      this.#pending.set(id, { method, resolve, reject, timer });
      this.#enqueue(line, () => this.#pending.has(id)).catch((error) => {
        if (this.#pending.delete(id)) clearTimeout(timer);
        reject(error);
      });
    });
  }

  async notify(method, params = {}) {
    if (typeof method !== "string" || !method) throw new TypeError("Expected an ACP notification method");
    this.#assertWritable();
    return this.#enqueue(JSON.stringify({ jsonrpc: "2.0", method, params }) + "\n");
  }

  async respond(id, result = {}) {
    if (id === undefined || id === null || id === "") throw new TypeError("Expected a JSON-RPC request ID");
    this.#assertWritable();
    return this.#enqueue(JSON.stringify({ jsonrpc: "2.0", id, result }) + "\n");
  }

  async respondError(id, code, message, data) {
    if (id === undefined || id === null || id === "") throw new TypeError("Expected a JSON-RPC request ID");
    this.#assertWritable();
    const error = { code, message, ...(data !== undefined ? { data } : {}) };
    return this.#enqueue(JSON.stringify({ jsonrpc: "2.0", id, error }) + "\n");
  }

  initialize({ protocolVersion = 1, clientCapabilities, clientInfo, ...rest } = {}) {
    return this.request("initialize", {
      protocolVersion,
      clientCapabilities: clientCapabilities ?? {
        fs: { readTextFile: false, writeTextFile: false },
        terminal: false,
      },
      clientInfo: clientInfo ?? { name: "pebrel-orch", version: "2.0.0" },
      ...rest,
    });
  }

  newSession({ cwd, mcpServers = [], ...rest } = {}) {
    return this.request("session/new", {
      cwd,
      mcpServers: normalizeMcpServers(mcpServers),
      ...rest,
    });
  }

  prompt({ sessionId, text, prompt, timeoutMs = DEFAULT_PROMPT_TIMEOUT_MS } = {}) {
    const blocks = Array.isArray(prompt) ? prompt : [{ type: "text", text: String(text ?? "") }];
    return this.request("session/prompt", { sessionId, prompt: blocks }, { timeoutMs });
  }

  cancel(sessionId) {
    return this.notify("session/cancel", { sessionId });
  }

  setMode({ sessionId, modeId }) {
    return this.request("session/set_mode", { sessionId, modeId });
  }

  setModel({ sessionId, modelId }) {
    return this.request("session/set_model", { sessionId, modelId });
  }

  setConfigOption({ sessionId, configId, value }) {
    return this.request("session/set_config_option", { sessionId, configId, value });
  }

  closeSession(sessionId) {
    return this.request("session/close", { sessionId });
  }

  close() {
    if (!this.#closing && !this.#exited && !this.#failure) {
      this.#closing = true;
      this.#armShutdown(() => this.#terminate());
      void this.#writes
        .then(() => {
          if (!this.#exited && !this.#failure && !this.#stdinClosed) this.#child.stdin.end();
        })
        .catch((cause) => this.#fail("ACP_TRANSPORT", "Closing ACP stdin failed", cause));
    }
    return this.closed;
  }

  #assertWritable() {
    if (this.#failure) throw this.#failure;
    if (this.#closing || this.#exited || this.#stdinClosed || this.#stdoutEnded) {
      throw new AcpError("ACP_CLOSED", "ACP transport is closing or closed");
    }
  }

  #enqueue(line, shouldWrite = () => true) {
    const write = this.#writes.then(() => {
      if (!shouldWrite()) return;
      if (this.#failure) throw this.#failure;
      if (this.#exited || this.#stdinClosed || this.#stdoutEnded) {
        throw new AcpError("ACP_CLOSED", "ACP pipe is closed");
      }
      return new Promise((resolve, reject) => {
        this.#child.stdin.write(line, (error) => (error ? reject(error) : resolve()));
      }).catch((cause) => {
        throw this.#fail("ACP_TRANSPORT", "Writing to ACP stdin failed", cause);
      });
    });
    this.#writes = write.catch(() => {});
    return write;
  }

  #read(chunk) {
    if (this.#failure) return;
    const bytes = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
    let offset = 0;
    while (offset < bytes.length && !this.#failure) {
      const newline = bytes.indexOf(0x0a, offset);
      const end = newline < 0 ? bytes.length : newline;
      this.#frameBytes += end - offset;
      if (this.#frameBytes > this.#maxFrameBytes) {
        this.#fail("ACP_PROTOCOL", `ACP stdout record exceeded ${this.#maxFrameBytes} bytes`);
        return;
      }
      this.#frame.push(bytes.subarray(offset, end));
      if (newline < 0) return;

      const frame = Buffer.concat(this.#frame, this.#frameBytes);
      this.#frame = [];
      this.#frameBytes = 0;
      this.#receive(frame);
      offset = newline + 1;
    }
  }

  #receive(frame) {
    let record;
    try {
      const end = frame.at(-1) === 0x0d ? frame.length - 1 : frame.length;
      if (end === 0) return;
      record = JSON.parse(this.#decoder.decode(frame.subarray(0, end)));
      if (!record || typeof record !== "object" || Array.isArray(record)) {
        throw new TypeError("Record must be a JSON object");
      }
    } catch (cause) {
      this.#fail("ACP_PROTOCOL", "Malformed ACP stdout record", cause);
      return;
    }

    const hasId = record.id !== undefined && record.id !== null;
    const hasMethod = typeof record.method === "string" && record.method.length > 0;

    if (hasId && !hasMethod) {
      this.#receiveResponse(record);
      return;
    }

    if (hasId && hasMethod) {
      this.#receiveServerRequest(record);
      return;
    }

    if (hasMethod) {
      for (const listener of [...this.#listeners]) {
        try {
          Promise.resolve(listener(record)).catch(this.#reportListenerError);
        } catch (error) {
          this.#reportListenerError(error);
        }
      }
      return;
    }

    this.#fail("ACP_PROTOCOL", "ACP record missing method or id");
  }

  #receiveResponse(record) {
    const pending = this.#pending.get(record.id);
    if (!pending) return;
    this.#pending.delete(record.id);
    clearTimeout(pending.timer);
    if (record.error) {
      pending.reject(
        new AcpError("ACP_RPC_ERROR", record.error.message || `ACP ${pending.method} failed`, {
          rpcError: record.error,
          response: record,
        }),
      );
    } else {
      pending.resolve(record.result);
    }
  }

  #receiveServerRequest(record) {
    if (typeof this.#onRequest !== "function") {
      void this.respondError(record.id, -32601, `Method not implemented: ${record.method}`).catch(() => {});
      return;
    }
    try {
      Promise.resolve(this.#onRequest(record)).catch((err) => {
        this.#reportListenerError(err);
        void this.respondError(record.id, -32603, err?.message || "Internal error").catch(() => {});
      });
    } catch (err) {
      this.#reportListenerError(err);
      void this.respondError(record.id, -32603, err?.message || "Internal error").catch(() => {});
    }
  }

  #endOutput() {
    if (this.#stdoutEnded) return;
    this.#stdoutEnded = true;
    if (this.#frameBytes) this.#fail("ACP_PROTOCOL", "ACP stdout ended in the middle of a record");
    this.#expectExit("stdout");
  }

  #expectExit(pipe) {
    if (this.#closing || this.#exited || this.#failure || this.#shutdownTimer) return;
    this.#armShutdown(() => this.#fail("ACP_TRANSPORT", `ACP ${pipe} closed while the process was still running`));
  }

  #armShutdown(onTimeout) {
    clearTimeout(this.#shutdownTimer);
    this.#shutdownTimer = setTimeout(onTimeout, this.#shutdownGraceMs);
    this.#shutdownTimer.unref?.();
  }

  #terminate() {
    if (!this.#exited) this.#child.kill("SIGKILL");
  }

  #fail(code, message, cause) {
    if (!this.#failure) {
      this.#failure = new AcpError(code, message, { cause });
      this.#frame = [];
      this.#frameBytes = 0;
      this.#rejectPending(this.#failure);
      clearTimeout(this.#shutdownTimer);
      this.#terminate();
    }
    return this.#failure;
  }

  #rejectPending(error) {
    for (const { reject, timer } of this.#pending.values()) {
      clearTimeout(timer);
      reject(error);
    }
    this.#pending.clear();
  }

  #finish(code, signal) {
    this.#exited = true;
    this.#endOutput();
    clearTimeout(this.#shutdownTimer);
    const exit = Object.freeze({
      code,
      signal,
      error: this.#failure ?? null,
      stderr: this.#stderr.toString("utf8"),
    });
    const status = signal ? `signal ${signal}` : `code ${code}`;
    this.#rejectPending(this.#failure ?? new AcpError("ACP_EXIT", `ACP exited with ${status}`, { exit }));
    this.#listeners.clear();
    this.#resolveClosed(exit);
  }
}
