import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';

const DEFAULT_MAX_FRAME_BYTES = 32 * 1024 * 1024;
const STDERR_TAIL_BYTES = 8 * 1024;
const MAX_TIMER_MS = 2 ** 31 - 1;

function positiveLimit(value, name, maximum = Number.MAX_SAFE_INTEGER) {
  if (!Number.isSafeInteger(value) || value < 1 || value > maximum) {
    throw new RangeError(`${name} must be an integer between 1 and ${maximum}`);
  }
  return value;
}

export class PiRpcError extends Error {
  constructor(code, message, { cause, response, exit } = {}) {
    super(message, { cause });
    this.name = 'PiRpcError';
    this.code = code;
    if (response) this.response = response;
    if (exit) this.exit = exit;
  }
}

/** A single Pi process or an injected ChildProcess-compatible transport. */
export class PiRpcClient {
  #child;
  #idPrefix = randomUUID();
  #nextId = 0;
  #pending = new Map();
  #listeners = new Set();
  #writes = Promise.resolve();
  #frame = [];
  #frameBytes = 0;
  #decoder = new TextDecoder('utf-8', { fatal: true });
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
  #closed = new Promise((resolve) => { this.#resolveClosed = resolve; });

  constructor({
    child,
    executable = 'pi',
    prefixArgs = [],
    args = [],
    cwd,
    env,
    requestTimeoutMs = 30_000,
    shutdownGraceMs = 2_000,
    maxFrameBytes = DEFAULT_MAX_FRAME_BYTES,
    onListenerError = (error) => process.emitWarning(error instanceof Error ? error : String(error)),
  } = {}) {
    this.#requestTimeoutMs = positiveLimit(requestTimeoutMs, 'requestTimeoutMs', MAX_TIMER_MS);
    this.#shutdownGraceMs = positiveLimit(shutdownGraceMs, 'shutdownGraceMs', MAX_TIMER_MS);
    this.#maxFrameBytes = positiveLimit(maxFrameBytes, 'maxFrameBytes');
    this.#reportListenerError = onListenerError;
    this.#child = child ?? spawn(executable, [...prefixArgs, '--mode', 'rpc', ...args], {
      cwd,
      env,
      stdio: ['pipe', 'pipe', 'pipe'],
      windowsHide: true,
    });

    const { stdin, stdout, stderr } = this.#child;
    for (const [name, stream] of Object.entries({ stdin, stdout, stderr })) {
      stream.on('error', (cause) => this.#fail('PI_RPC_TRANSPORT', `Pi ${name} failed`, cause));
    }
    stdin.once('close', () => {
      this.#stdinClosed = true;
      this.#expectExit('stdin');
    });
    stdout.on('data', (chunk) => this.#read(chunk));
    stdout.once('end', () => this.#endOutput());
    stdout.once('close', () => this.#endOutput());
    stderr.on('data', (chunk) => {
      const tail = Buffer.concat([this.#stderr, Buffer.from(chunk).subarray(-STDERR_TAIL_BYTES)]);
      this.#stderr = tail.subarray(-STDERR_TAIL_BYTES);
    });
    this.#child.on('error', (cause) => this.#fail('PI_RPC_TRANSPORT', 'Pi subprocess failed', cause));
    this.#child.once('exit', () => {
      this.#exited = true;
      clearTimeout(this.#shutdownTimer);
    });
    this.#child.once('close', (code, signal) => this.#finish(code, signal));
  }

  get pid() { return this.#child.pid; }

  /** Resolves after the process closes and its diagnostics have drained. */
  get closed() {
    return this.#closed;
  }

  /** Delivers native stdout events in wire order. Subscribe before submitting a prompt. */
  subscribe(listener) {
    if (typeof listener !== 'function') throw new TypeError('Expected a Pi event listener');
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  async request(command, { timeoutMs = this.#requestTimeoutMs } = {}) {
    if (typeof command?.type !== 'string' || !command.type || command.type === 'extension_ui_response') {
      throw new TypeError('Expected a Pi RPC command');
    }
    positiveLimit(timeoutMs, 'timeoutMs', MAX_TIMER_MS);
    this.#assertWritable();

    const id = `${this.#idPrefix}:${++this.#nextId}`;
    const type = command.type;
    const line = JSON.stringify({ ...command, type, id }) + '\n';
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.#pending.delete(id);
        reject(new PiRpcError('PI_RPC_TIMEOUT', `Pi ${type} did not respond within ${timeoutMs} ms`));
      }, timeoutMs);
      this.#pending.set(id, { type, resolve, reject, timer });
      this.#enqueue(line, () => this.#pending.has(id)).catch((error) => {
        if (this.#pending.delete(id)) clearTimeout(timer);
        reject(error);
      });
    });
  }

  prompt(message, { images, streamingBehavior, timeoutMs } = {}) {
    return this.request({ type: 'prompt', message, images, streamingBehavior }, { timeoutMs });
  }

  steer(message, { images, timeoutMs } = {}) {
    return this.request({ type: 'steer', message, images }, { timeoutMs });
  }

  followUp(message, { images, timeoutMs } = {}) {
    return this.request({ type: 'follow_up', message, images }, { timeoutMs });
  }

  abort(options) {
    return this.request({ type: 'abort' }, options);
  }

  clearQueue(options) {
    return this.request({ type: 'clear_queue' }, options);
  }

  /** A write acknowledgment only. Pi does not send a command response for a dialog reply. */
  async respondToExtensionUI(id, fields) {
    if (typeof id !== 'string' || !id) throw new TypeError('Expected a Pi extension UI request ID');
    this.#assertWritable();
    return this.#enqueue(JSON.stringify({ ...fields, type: 'extension_ui_response', id }) + '\n');
  }

  /** Flush queued writes, close stdin, and kill Pi if it outlives the shutdown grace period. */
  close() {
    if (!this.#closing && !this.#exited && !this.#failure) {
      this.#closing = true;
      this.#armShutdown(() => this.#terminate());
      void this.#writes.then(() => {
        if (!this.#exited && !this.#failure && !this.#stdinClosed) this.#child.stdin.end();
      }).catch((cause) => this.#fail('PI_RPC_TRANSPORT', 'Closing Pi stdin failed', cause));
    }
    return this.closed;
  }

  #assertWritable() {
    if (this.#failure) throw this.#failure;
    if (this.#closing || this.#exited || this.#stdinClosed || this.#stdoutEnded) {
      throw new PiRpcError('PI_RPC_CLOSED', 'Pi RPC is closing or closed');
    }
  }

  #enqueue(line, shouldWrite = () => true) {
    const write = this.#writes.then(() => {
      if (!shouldWrite()) return;
      if (this.#failure) throw this.#failure;
      if (this.#exited || this.#stdinClosed || this.#stdoutEnded) {
        throw new PiRpcError('PI_RPC_CLOSED', 'Pi RPC pipe is closed');
      }
      // One write in flight. Its callback releases backpressure without serializing responses.
      return new Promise((resolve, reject) => {
        this.#child.stdin.write(line, (error) => error ? reject(error) : resolve());
      }).catch((cause) => { throw this.#fail('PI_RPC_TRANSPORT', 'Writing to Pi stdin failed', cause); });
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
        this.#fail('PI_RPC_PROTOCOL', `Pi stdout record exceeded ${this.#maxFrameBytes} bytes`);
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
      record = JSON.parse(this.#decoder.decode(frame.subarray(0, end)));
      if (typeof record?.type !== 'string' || !record.type) throw new TypeError('Missing record type');
    } catch (cause) {
      this.#fail('PI_RPC_PROTOCOL', 'Malformed Pi stdout record', cause);
      return;
    }

    if (record.type === 'response') {
      this.#receiveResponse(record);
      return;
    }
    for (const listener of [...this.#listeners]) {
      try {
        Promise.resolve(listener(record)).catch(this.#reportListenerError);
      } catch (error) {
        this.#reportListenerError(error);
      }
    }
  }

  #receiveResponse(record) {
    if (typeof record.id !== 'string' || typeof record.command !== 'string' || typeof record.success !== 'boolean') {
      this.#fail('PI_RPC_PROTOCOL', 'Uncorrelatable Pi command response');
      return;
    }
    const pending = this.#pending.get(record.id);
    if (!pending) return; // Includes late responses to requests that timed out locally.
    if (pending.type !== record.command) {
      this.#fail('PI_RPC_PROTOCOL', `Pi response command does not match ${pending.type}`);
      return;
    }
    this.#pending.delete(record.id);
    clearTimeout(pending.timer);
    if (record.success) pending.resolve(record);
    else pending.reject(new PiRpcError('PI_RPC_COMMAND', record.error ?? `Pi ${record.command} failed`, { response: record }));
  }

  #endOutput() {
    if (this.#stdoutEnded) return;
    this.#stdoutEnded = true;
    if (this.#frameBytes) this.#fail('PI_RPC_PROTOCOL', 'Pi stdout ended in the middle of a record');
    this.#expectExit('stdout');
  }

  #expectExit(pipe) {
    if (this.#closing || this.#exited || this.#failure || this.#shutdownTimer) return;
    // Normal exits may close a pipe before the child exit event.
    this.#armShutdown(() => this.#fail('PI_RPC_TRANSPORT', `Pi ${pipe} closed while the process was still running`));
  }

  #armShutdown(onTimeout) {
    clearTimeout(this.#shutdownTimer);
    this.#shutdownTimer = setTimeout(onTimeout, this.#shutdownGraceMs);
    this.#shutdownTimer.unref();
  }

  #terminate() {
    if (!this.#exited) this.#child.kill('SIGKILL');
  }

  #fail(code, message, cause) {
    if (!this.#failure) {
      this.#failure = new PiRpcError(code, message, { cause });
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
    const exit = Object.freeze({ code, signal, error: this.#failure ?? null, stderr: this.#stderr.toString('utf8') });
    const status = signal ? `signal ${signal}` : `code ${code}`;
    this.#rejectPending(this.#failure ?? new PiRpcError('PI_RPC_EXIT', `Pi exited with ${status}`, { exit }));
    this.#listeners.clear();
    this.#resolveClosed(exit);
  }
}
